//! Private loopback browser viewers. HTTP capabilities are never logged. WebRTC negotiates
//! H.264 and stereo Opus directly between local processes, without STUN/TURN or DNS.

mod ice;

use anyhow::{anyhow, ensure, Result};
use axum::{
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, Request, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use screencraft_control::{StreamMode, StreamProfile};
use screencraft_encode::{
    opus::{OpusEncoder, FRAME_SAMPLES},
    AudioConfig,
};
use std::{
    convert::Infallible,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{
    net::TcpListener,
    sync::{Mutex, OwnedSemaphorePermit, Semaphore},
    time::{self, Instant, MissedTickBehavior},
};
use uuid::Uuid;
use webrtc::{
    api::{
        interceptor_registry::register_default_interceptors,
        media_engine::{MediaEngine, MIME_TYPE_H264, MIME_TYPE_OPUS},
        setting_engine::SettingEngine,
        APIBuilder,
    },
    ice::{
        mdns::MulticastDnsMode,
        network_type::NetworkType,
        udp_mux::{UDPMux, UDPMuxDefault},
        udp_network::UDPNetwork,
    },
    interceptor::registry::Registry,
    media::Sample,
    peer_connection::{
        configuration::RTCConfiguration, peer_connection_state::RTCPeerConnectionState,
        sdp::session_description::RTCSessionDescription, RTCPeerConnection,
    },
    rtp_transceiver::{
        rtp_codec::{RTCRtpCodecCapability, RTCRtpCodecParameters, RTPCodecType},
        rtp_sender::RTCRtpSender,
    },
    track::track_local::{track_local_static_sample::TrackLocalStaticSample, TrackLocal},
};

use crate::{
    feed::{Feed, Picture},
    Video,
};

const SDP_LIMIT: usize = 128 * 1024;
const POLL: Duration = Duration::from_millis(50);
const MJPEG_LIMIT_FPS: u32 = 15;
const H264_FMTP: &str = "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f";
const OPUS_FMTP: &str = "minptime=10;useinbandfec=1;stereo=1;sprop-stereo=1";

const STYLE: &str = r#"
html{color-scheme:dark;font-family:system-ui,sans-serif;background:#101319}
body{margin:0;min-height:100vh;display:flex;flex-direction:column}
header{padding:14px 20px;display:flex;align-items:center;gap:12px;border-bottom:1px solid #29313e}
strong{font-size:15px;color:#eef3f8}#status{color:#a4b0bf;font-size:13px}
main{flex:1;display:grid;place-items:center;min-height:0}
video,img{display:block;max-width:100%;max-height:calc(100vh - 60px);object-fit:contain;background:#080a0e}
button{margin-left:auto;padding:6px 12px;color:#fff;background:#303e54;border:1px solid #54637a;border-radius:6px;cursor:pointer}
"#;

const WEBRTC_SCRIPT: &str = r#"
const status = document.getElementById('status');
const video = document.getElementById('view');
const sound = document.getElementById('sound');
const pc = new RTCPeerConnection({iceServers: []});
const stream = new MediaStream();
video.srcObject = stream;
pc.addTransceiver('video', {direction:'recvonly'});
pc.addTransceiver('audio', {direction:'recvonly'});
pc.ontrack = event => { stream.addTrack(event.track); video.play().catch(()=>{}); };
pc.onconnectionstatechange = () => {
    status.textContent = ({
        new:'Connecting…',connecting:'Connecting…',connected:'Live',
        disconnected:'Disconnected — reload to reconnect',failed:'Connection failed — reload to retry',
        closed:'Viewer closed'
    })[pc.connectionState] || pc.connectionState;
};
sound.onclick = () => {
    video.muted = !video.muted;
    sound.textContent = video.muted ? 'Enable audio' : 'Mute audio';
    video.play().catch(()=>{});
};
function waitForIce() {
    if (pc.iceGatheringState === 'complete') return Promise.resolve();
    return new Promise((resolve,reject) => {
        const timer = setTimeout(()=> {
            pc.removeEventListener('icegatheringstatechange',check);
            reject(new Error('ICE gathering timed out'));
        },8000);
        function check() {
            if (pc.iceGatheringState === 'complete') {
                clearTimeout(timer);
                pc.removeEventListener('icegatheringstatechange',check);
                resolve();
            }
        }
        pc.addEventListener('icegatheringstatechange',check);
        check();
    });
}
async function connect() {
    try {
        await pc.setLocalDescription(await pc.createOffer());
        await waitForIce();
        const reply = await fetch('offer',{
            method:'POST',headers:{'Content-Type':'application/json'},
            body:JSON.stringify(pc.localDescription)
        });
        if (reply.status === 409) throw new Error('Another viewer is connected');
        if (!reply.ok) throw new Error('Unable to connect');
        await pc.setRemoteDescription(await reply.json());
    } catch (error) {
        pc.close();
        status.textContent = error.message + ' — reload to retry';
    }
}
window.addEventListener('pagehide',()=>pc.close());
connect();
"#;

const MJPEG_SCRIPT: &str = r#"
const status = document.getElementById('status');
const image = document.getElementById('view');
image.onload=()=>{status.textContent='Live · video only';};
image.onerror=()=>{status.textContent='Disconnected — reload to reconnect';};
"#;

fn page_html(mode: StreamMode) -> String {
    let (media, button, script) = match mode {
        StreamMode::Webrtc => (
            r#"<video id="view" autoplay muted playsinline controls></video>"#,
            r#"<button id="sound" type="button">Enable audio</button>"#,
            WEBRTC_SCRIPT,
        ),
        _ => (
            r#"<img id="view" alt="Live screen" src="mjpeg">"#,
            "",
            MJPEG_SCRIPT,
        ),
    };
    format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>ScreenCraft live</title><style>{STYLE}</style></head>
<body><header><strong>ScreenCraft live</strong><span id="status">Connecting…</span>
{button}</header><main>{media}</main><script>{script}</script></body></html>"#
    )
}

#[derive(Clone)]
struct Viewer {
    config: Arc<StreamProfile>,
    feed: Arc<Feed>,
    host: Arc<str>,
    limit: Arc<Semaphore>,
    stopping: Arc<AtomicBool>,
    active_peer: Arc<Mutex<Option<Arc<Peer>>>>,
}

impl Viewer {
    fn stopped(&self) -> bool {
        self.stopping.load(Ordering::Acquire) || self.feed.stopped()
    }
    async fn wait_stopped(&self) {
        while !self.stopped() {
            time::sleep(POLL).await;
        }
    }
}

struct Peer {
    pc: Arc<RTCPeerConnection>,
    mux: Arc<UDPMuxDefault>,
    closing: AtomicBool,
}
impl Peer {
    async fn close(&self) {
        if !self.closing.swap(true, Ordering::AcqRel) {
            let _ = self.pc.close().await;
            let _ = self.mux.close().await;
        }
    }
}

async fn remove_peer(state: &Viewer, peer: &Arc<Peer>) {
    peer.close().await;
    let mut slot = state.active_peer.lock().await;
    if slot.as_ref().is_some_and(|p| Arc::ptr_eq(p, peer)) {
        *slot = None;
    }
}

fn host_allowed(headers: &HeaderMap, host: &str) -> bool {
    headers.get(header::HOST).and_then(|v| v.to_str().ok()) == Some(host)
}
fn origin_allowed(headers: &HeaderMap, host: &str) -> bool {
    match headers.get(header::ORIGIN) {
        None => true,
        Some(value) => value.to_str().is_ok_and(|s| s == format!("http://{host}")),
    }
}

async fn local_only(State(state): State<Viewer>, request: Request, next: Next) -> Response {
    let mut response = if host_allowed(request.headers(), &state.host) {
        next.run(request).await
    } else {
        StatusCode::FORBIDDEN.into_response()
    };
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(
        "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src 'self'; connect-src 'self'; media-src 'self' blob:; frame-ancestors 'none'",
    ));
    response
}

async fn page(State(state): State<Viewer>) -> Html<String> {
    Html(page_html(state.config.mode))
}

fn jpeg(picture: &Picture) -> Result<Vec<u8>> {
    let rgb: Vec<u8> = picture
        .bgra
        .chunks_exact(4)
        .flat_map(|p| [p[2], p[1], p[0]])
        .collect();
    let mut encoded = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut encoded, 80).encode(
        &rgb,
        picture.width,
        picture.height,
        image::ExtendedColorType::Rgb8,
    )?;
    Ok(encoded)
}

async fn mjpeg(State(state): State<Viewer>) -> Response {
    if state.stopped() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let Ok(permit) = state.limit.clone().try_acquire_owned() else {
        return StatusCode::CONFLICT.into_response();
    };
    let frames = async_stream::stream! {
        let _permit = permit;
        let mut ticks = time::interval(Duration::from_secs_f64(1.0 / f64::from(state.config.fps.clamp(1, MJPEG_LIMIT_FPS))));
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        while !state.stopped() {
            ticks.tick().await;
            if !state.feed.ready() {
                continue;
            }
            let picture = state.feed.video();
            let encoded = tokio::task::spawn_blocking(move || jpeg(&picture)).await;
            let Ok(Ok(encoded)) = encoded else { break };
            if state.stopped() { break; }
            let header = format!("--frame\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n", encoded.len());
            let mut chunk = Vec::with_capacity(header.len() + encoded.len() + 2);
            chunk.extend_from_slice(header.as_bytes());
            chunk.extend_from_slice(&encoded);
            chunk.extend_from_slice(b"\r\n");
            yield Ok::<Bytes, Infallible>(Bytes::from(chunk));
        }
    };
    let mut response = Response::new(Body::from_stream(frames));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("multipart/x-mixed-replace; boundary=frame"),
    );
    response
}

fn h264_capability() -> RTCRtpCodecCapability {
    RTCRtpCodecCapability {
        mime_type: MIME_TYPE_H264.into(),
        clock_rate: 90_000,
        sdp_fmtp_line: H264_FMTP.into(),
        ..Default::default()
    }
}
fn opus_capability() -> RTCRtpCodecCapability {
    RTCRtpCodecCapability {
        mime_type: MIME_TYPE_OPUS.into(),
        clock_rate: 48_000,
        channels: 2,
        sdp_fmtp_line: OPUS_FMTP.into(),
        ..Default::default()
    }
}

async fn new_peer(addresses: ice::LocalAddresses, address: std::net::IpAddr) -> Result<Arc<Peer>> {
    let mut media = MediaEngine::default();
    media.register_codec(
        RTCRtpCodecParameters {
            capability: h264_capability(),
            payload_type: 102,
            ..Default::default()
        },
        RTPCodecType::Video,
    )?;
    media.register_codec(
        RTCRtpCodecParameters {
            capability: opus_capability(),
            payload_type: 111,
            ..Default::default()
        },
        RTPCodecType::Audio,
    )?;
    let interceptors = register_default_interceptors(Registry::new(), &mut media)?;
    let mux = ice::mux(addresses, address).await?;
    let mut settings = SettingEngine::default();
    settings.set_lite(true);
    settings.set_ice_multicast_dns_mode(MulticastDnsMode::Disabled);
    settings.set_network_types(vec![NetworkType::Udp4]);
    settings.set_include_loopback_candidate(true);
    settings.set_ip_filter(Box::new(move |ip| ip == address));
    settings.set_udp_network(UDPNetwork::Muxed(mux.clone()));
    let api = APIBuilder::new()
        .with_media_engine(media)
        .with_interceptor_registry(interceptors)
        .with_setting_engine(settings)
        .build();
    match api
        .new_peer_connection(RTCConfiguration {
            ice_servers: Vec::new(),
            ..Default::default()
        })
        .await
    {
        Ok(pc) => Ok(Arc::new(Peer {
            pc: Arc::new(pc),
            mux,
            closing: AtomicBool::new(false),
        })),
        Err(e) => {
            let _ = mux.close().await;
            Err(e.into())
        }
    }
}

struct Tracks {
    video: Arc<TrackLocalStaticSample>,
    audio: Arc<TrackLocalStaticSample>,
    video_sender: Arc<RTCRtpSender>,
    audio_sender: Arc<RTCRtpSender>,
}

async fn negotiate(peer: &Peer, sdp: String) -> Result<(RTCSessionDescription, Tracks)> {
    // Attach the tracks before applying a recvonly offer. Otherwise webrtc-rs
    // creates empty transceivers for the offer and never binds the added tracks.
    let video = Arc::new(TrackLocalStaticSample::new(
        h264_capability(),
        "video".into(),
        "screencraft".into(),
    ));
    let audio = Arc::new(TrackLocalStaticSample::new(
        opus_capability(),
        "audio".into(),
        "screencraft".into(),
    ));
    let video_sender = peer
        .pc
        .add_track(video.clone() as Arc<dyn TrackLocal + Send + Sync>)
        .await?;
    let audio_sender = peer
        .pc
        .add_track(audio.clone() as Arc<dyn TrackLocal + Send + Sync>)
        .await?;
    peer.pc
        .set_remote_description(RTCSessionDescription::offer(sdp)?)
        .await?;
    let mut gathered = peer.pc.gathering_complete_promise().await;
    let answer = peer.pc.create_answer(None).await?;
    peer.pc.set_local_description(answer).await?;
    let _ = gathered.recv().await;
    let answer = peer
        .pc
        .local_description()
        .await
        .ok_or_else(|| anyhow!("No local answer"))?;
    Ok((
        answer,
        Tracks {
            video,
            audio,
            video_sender,
            audio_sender,
        },
    ))
}

async fn offer(State(state): State<Viewer>, headers: HeaderMap, body: Bytes) -> Response {
    if state.stopped() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    if !origin_allowed(&headers, &state.host) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(permit) = state.limit.clone().try_acquire_owned() else {
        return StatusCode::CONFLICT.into_response();
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some(sdp) = value.get("sdp").and_then(|s| s.as_str()) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if value.get("type").and_then(|s| s.as_str()) != Some("offer") || sdp.len() > SDP_LIMIT {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let addresses = ice::local_addresses().await;
    let sdp = ice::local_offer(sdp, &addresses);
    // One concrete candidate avoids sharing a receive queue between several
    // ICE candidates on hosts with VPN, Hyper-V and other virtual NICs.
    let fallback = || {
        addresses
            .iter()
            .copied()
            .filter(|ip| match ip {
                std::net::IpAddr::V4(a) => {
                    !a.is_loopback() && !a.is_link_local() && !a.is_unspecified()
                }
                _ => false,
            })
            .min()
    };
    let address = sdp
        .lines()
        .filter(|l| l.starts_with("a=candidate:"))
        .filter_map(|l| {
            l.split_ascii_whitespace()
                .nth(4)?
                .parse::<std::net::IpAddr>()
                .ok()
        })
        .find(|a| addresses.contains(a))
        .or_else(fallback)
        .unwrap_or_else(|| std::net::Ipv4Addr::LOCALHOST.into());
    let Ok(peer) = new_peer(addresses, address).await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    *state.active_peer.lock().await = Some(peer.clone());
    let result = tokio::select! {
        result = time::timeout(Duration::from_secs(12), negotiate(&peer, sdp)) => result.ok().and_then(Result::ok),
        _ = state.wait_stopped() => None,
    };
    let Some((answer, tracks)) = result else {
        remove_peer(&state, &peer).await;
        return StatusCode::BAD_REQUEST.into_response();
    };
    tokio::spawn(run_peer(state, peer, tracks, permit));
    Json(answer).into_response()
}

fn disconnected(peer: &Peer) -> bool {
    matches!(
        peer.pc.connection_state(),
        RTCPeerConnectionState::Failed
            | RTCPeerConnectionState::Disconnected
            | RTCPeerConnectionState::Closed
    )
}

async fn wait_connection(state: &Viewer, peer: &Peer) -> bool {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if state.stopped() || disconnected(peer) || Instant::now() >= deadline {
            return false;
        }
        if peer.pc.connection_state() == RTCPeerConnectionState::Connected {
            return true;
        }
        time::sleep(POLL).await;
    }
}

async fn drain_rtcp(sender: Arc<RTCRtpSender>) {
    while sender.read_rtcp().await.is_ok() {}
}

async fn video_frames(state: Viewer, track: Arc<TrackLocalStaticSample>) -> Result<()> {
    let fps = state.config.fps.clamp(1, 30);
    let period = Duration::from_secs_f64(1.0 / f64::from(fps));
    let mut encoder =
        tokio::task::block_in_place(|| Video::new(&state.config, &state.feed.video()))?;
    let mut ticks = time::interval(period);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let start = Instant::now();
    let mut next_slot = 0u64;
    while !state.stopped() {
        ticks.tick().await;
        let due = (start.elapsed().as_micros() * u128::from(fps) / 1_000_000) as u64;
        let slot = due.max(next_slot);
        let picture = state.feed.video();
        let packets = tokio::task::block_in_place(|| -> Result<Vec<Vec<u8>>> {
            let packets = encoder.encode(&picture, (slot * 1_000_000 / u64::from(fps)) as i64)?;
            packets
                .iter()
                .map(|packet| encoder.annex_b(packet))
                .collect()
        })?;
        // A late capture skipped time, not RTP packets. Advancing packet IDs here
        // triggers NACK storms and stalls receivers waiting for nonexistent data.
        let elapsed = slot.saturating_sub(next_slot).min(u64::from(u16::MAX)) as u32 + 1;
        for (i, data) in packets.into_iter().enumerate() {
            track
                .write_sample(&Sample {
                    data: Bytes::from(data),
                    duration: if i == 0 { period * elapsed } else { period },
                    ..Default::default()
                })
                .await?;
        }
        next_slot = slot + 1;
    }
    Ok(())
}

async fn audio_frames(state: Viewer, track: Arc<TrackLocalStaticSample>) -> Result<()> {
    let period = Duration::from_millis(20);
    let mut encoder = OpusEncoder::new(&AudioConfig {
        channels: 2,
        sample_rate: 48_000,
        bitrate_kbps: 128,
    })?;
    let mut ticks = time::interval(period);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    while !state.stopped() {
        ticks.tick().await;
        let pcm = state.feed.audio(FRAME_SAMPLES);
        let data = encoder.encode(&pcm)?;
        track
            .write_sample(&Sample {
                data: Bytes::from(data),
                duration: period,
                ..Default::default()
            })
            .await?;
    }
    Ok(())
}

async fn run_peer(state: Viewer, peer: Arc<Peer>, tracks: Tracks, _permit: OwnedSemaphorePermit) {
    let video_rtcp = tokio::spawn(drain_rtcp(tracks.video_sender));
    let audio_rtcp = tokio::spawn(drain_rtcp(tracks.audio_sender));
    if wait_connection(&state, &peer).await {
        let mut video = tokio::spawn(video_frames(state.clone(), tracks.video));
        let mut audio = tokio::spawn(audio_frames(state.clone(), tracks.audio));
        let ended = async {
            while !state.stopped() && !disconnected(&peer) {
                time::sleep(POLL).await;
            }
        };
        tokio::select! {
            _ = &mut video => {},
            _ = &mut audio => {},
            _ = ended => {},
        }
        video.abort();
        audio.abort();
    }
    remove_peer(&state, &peer).await;
    video_rtcp.abort();
    audio_rtcp.abort();
}

/// Serve one optional browser viewer until the recording feed stops. The generated private
/// capability URL is emitted only through the established worker control notification.
pub async fn serve(config: &StreamProfile, feed: Arc<Feed>) -> Result<()> {
    ensure!(
        matches!(config.mode, StreamMode::Mjpeg | StreamMode::Webrtc),
        "Invalid viewer mode"
    );
    ensure!(feed.ready(), "Viewer needs a captured frame");
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
    let host: Arc<str> = format!("127.0.0.1:{}", listener.local_addr()?.port()).into();
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let prefix = format!("/{token}/");
    let state = Viewer {
        config: Arc::new(config.clone()),
        feed,
        host: host.clone(),
        limit: Arc::new(Semaphore::new(1)),
        stopping: Arc::new(AtomicBool::new(false)),
        active_peer: Arc::new(Mutex::new(None)),
    };
    let app = Router::new().route(&prefix, get(page));
    let app = match config.mode {
        StreamMode::Mjpeg => app.route(&format!("{prefix}mjpeg"), get(mjpeg)),
        StreamMode::Webrtc => app.route(&format!("{prefix}offer"), post(offer)),
        _ => unreachable!(),
    }
    .layer(DefaultBodyLimit::max(SDP_LIMIT))
    .layer(middleware::from_fn_with_state(state.clone(), local_only))
    .with_state(state.clone());
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let mut server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await
    });
    crate::notify(serde_json::json!({"state":"live","viewer":format!("http://{host}{prefix}")}));
    let result = tokio::select! {
        _ = state.wait_stopped() => None,
        result = &mut server => Some(result),
    };
    state.stopping.store(true, Ordering::Release);
    let _ = shutdown_tx.send(());
    let peer = state.active_peer.lock().await.clone();
    if let Some(peer) = peer {
        let _ = time::timeout(Duration::from_secs(3), peer.close()).await;
    }
    if let Some(result) = result {
        result??;
    } else if let Ok(result) = time::timeout(Duration::from_secs(3), &mut server).await {
        result??;
    } else {
        server.abort();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(windows, target_os = "macos"))]
    #[tokio::test(flavor = "multi_thread", worker_threads = 3)]
    async fn recvonly_offer_receives_both_rtp_tracks() -> Result<()> {
        use webrtc::rtp_transceiver::{
            rtp_transceiver_direction::RTCRtpTransceiverDirection, RTCRtpTransceiverInit,
        };
        let address: std::net::IpAddr = std::net::Ipv4Addr::LOCALHOST.into();
        let mut settings = SettingEngine::default();
        settings.set_network_types(vec![NetworkType::Udp4]);
        settings.set_include_loopback_candidate(true);
        settings.set_ice_multicast_dns_mode(MulticastDnsMode::Disabled);
        settings.set_ip_filter(Box::new(move |ip| ip == address));
        let mut media = MediaEngine::default();
        media.register_default_codecs()?;
        let client = APIBuilder::new()
            .with_setting_engine(settings)
            .with_media_engine(media)
            .build()
            .new_peer_connection(RTCConfiguration::default())
            .await?;
        let (tx, mut rx) = tokio::sync::mpsc::channel(2);
        client.on_track(Box::new(move |track, _, _| {
            let tx = tx.clone();
            Box::pin(async move {
                if let Ok((packet, _)) = track.read_rtp().await {
                    if !packet.payload.is_empty() {
                        let _ = tx.send(track.kind()).await;
                    }
                }
            })
        }));
        for kind in [RTPCodecType::Video, RTPCodecType::Audio] {
            client
                .add_transceiver_from_kind(
                    kind,
                    Some(RTCRtpTransceiverInit {
                        direction: RTCRtpTransceiverDirection::Recvonly,
                        send_encodings: vec![],
                    }),
                )
                .await?;
        }
        let mut gathered = client.gathering_complete_promise().await;
        client
            .set_local_description(client.create_offer(None).await?)
            .await?;
        let _ = time::timeout(Duration::from_secs(5), gathered.recv()).await?;
        let peer = new_peer(Arc::new([address].into()), address).await?;
        let offer = client.local_description().await.unwrap();
        let (answer, tracks) =
            time::timeout(Duration::from_secs(5), negotiate(&peer, offer.sdp)).await??;
        client.set_remote_description(answer).await?;
        let feed = Arc::new(Feed::new());
        let mut pic = vec![b'V'];
        pic.extend((64u32 * 48 * 4).to_le_bytes());
        pic.extend(0u64.to_le_bytes());
        pic.extend(64u32.to_le_bytes());
        pic.extend(48u32.to_le_bytes());
        pic.extend([10, 30, 220, 255].repeat(64 * 48));
        feed.read(&pic[..], 640)?;
        let limit = Arc::new(Semaphore::new(1));
        let state = Viewer {
            config: Arc::new(StreamProfile::default()),
            feed: feed.clone(),
            host: "localhost".into(),
            limit: limit.clone(),
            stopping: Arc::new(AtomicBool::new(false)),
            active_peer: Arc::new(Mutex::new(Some(peer.clone()))),
        };
        let worker = tokio::spawn(run_peer(state, peer, tracks, limit.acquire_owned().await?));
        let result = time::timeout(Duration::from_secs(10), async {
            [rx.recv().await, rx.recv().await]
        })
        .await;
        feed.stop();
        client.close().await?;
        time::timeout(Duration::from_secs(5), worker).await??;
        let got = result?;
        assert!(
            got.contains(&Some(RTPCodecType::Video)) && got.contains(&Some(RTPCodecType::Audio))
        );
        Ok(())
    }

    #[test]
    fn page_does_not_embed_capability_or_external_services() {
        let rtc = page_html(StreamMode::Webrtc);
        assert!(rtc.contains("iceServers: []"));
        assert!(rtc.contains("fetch('offer'"));
        assert!(rtc.contains("Enable audio"));
        assert!(!rtc.contains("https://"));
        let mjpeg = page_html(StreamMode::Mjpeg);
        assert!(mjpeg.contains("src=\"mjpeg\""));
        assert!(!mjpeg.contains("RTCPeerConnection"));
    }

    #[test]
    fn host_and_origin_must_match_local_listener() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:3456"));
        assert!(host_allowed(&headers, "127.0.0.1:3456"));
        assert!(!host_allowed(&headers, "127.0.0.1:3457"));
        assert!(origin_allowed(&headers, "127.0.0.1:3456"));
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://127.0.0.1:3456"),
        );
        assert!(origin_allowed(&headers, "127.0.0.1:3456"));
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://example.invalid"),
        );
        assert!(!origin_allowed(&headers, "127.0.0.1:3456"));
    }

    #[test]
    fn jpeg_contains_real_picture() {
        let picture = Picture {
            width: 64,
            height: 48,
            bgra: [10, 20, 220, 255].repeat(64 * 48),
        };
        let encoded = jpeg(&picture).unwrap();
        assert_eq!(&encoded[..2], &[0xff, 0xd8]);
        let image = image::load_from_memory(&encoded).unwrap().to_rgb8();
        assert_eq!(image.dimensions(), (64, 48));
        let pixel = image.get_pixel(32, 24).0;
        assert!(pixel[0] > 200 && pixel[1] < 40 && pixel[2] < 40);
    }
}

//! RTMP client. Only the publisher process resolves the stream key.
use anyhow::{bail, ensure, Result};
use rml_rtmp::{
    handshake::{Handshake, HandshakeProcessResult, PeerType},
    sessions::{
        ClientSession, ClientSessionConfig, ClientSessionEvent as Event,
        ClientSessionResult as Action, PublishRequestType,
    },
    time::RtmpTimestamp,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_native_tls::{native_tls, TlsConnector};
use url::Url;

trait Transport: AsyncRead + AsyncWrite + Unpin {}
impl<T: AsyncRead + AsyncWrite + Unpin> Transport for T {}

pub struct Rtmp {
    wire: Box<dyn Transport>,
    session: ClientSession,
    publishing: bool,
    headers: bool,
}

impl Rtmp {
    pub async fn connect(url: &Url) -> Result<Self> {
        let tls = url.scheme() == "rtmps";
        let port = url.port().unwrap_or(if tls { 443 } else { 1935 });
        let host = url.host_str().unwrap().trim_matches(['[', ']']);
        let socket = TcpStream::connect((host, port)).await?;
        socket.set_nodelay(true)?;
        let mut wire: Box<dyn Transport> = if tls {
            let client = TlsConnector::from(native_tls::TlsConnector::new()?);
            Box::new(client.connect(host, socket).await?)
        } else {
            Box::new(socket)
        };
        let mut hs = Handshake::new(PeerType::Client);
        wire.write_all(&hs.generate_outbound_p0_and_p1()?).await?;
        let mut buf = [0; 8192];
        let tail = loop {
            let n = wire.read(&mut buf).await?;
            ensure!(n != 0);
            match hs.process_bytes(&buf[..n])? {
                HandshakeProcessResult::InProgress { response_bytes } => {
                    wire.write_all(&response_bytes).await?
                }
                HandshakeProcessResult::Completed {
                    response_bytes,
                    remaining_bytes,
                } => {
                    wire.write_all(&response_bytes).await?;
                    break remaining_bytes;
                }
            }
        };
        let (app, name) = url.path()[1..].split_once('/').unwrap();
        let mut key = name.to_string();
        if let Some(q) = url.query() {
            key.push('?');
            key.push_str(q);
        }
        let mut cfg = ClientSessionConfig::new();
        cfg.tc_url = Some(format!("{}/{app}", &url[..url::Position::BeforePath]));
        let (mut session, mut actions) = ClientSession::new(cfg)?;
        actions.push(session.request_connection(app.to_owned())?);
        actions.extend(session.handle_input(&tail)?);
        let mut out = Self {
            wire,
            session,
            publishing: false,
            headers: false,
        };
        out.actions(actions, &key).await?;
        while !out.publishing {
            out.receive(&key, std::time::Duration::from_secs(5)).await?;
        }
        Ok(out)
    }
    async fn actions(&mut self, actions: Vec<Action>, key: &str) -> Result<()> {
        let mut queue = std::collections::VecDeque::from(actions);
        while let Some(action) = queue.pop_front() {
            match action {
                Action::OutboundResponse(packet) => self.wire.write_all(&packet.bytes).await?,
                Action::RaisedEvent(Event::ConnectionRequestAccepted) => {
                    ensure!(!key.is_empty());
                    queue.push_back(
                        self.session
                            .request_publishing(key.to_owned(), PublishRequestType::Live)?,
                    );
                }
                Action::RaisedEvent(Event::PublishRequestAccepted) => self.publishing = true,
                Action::RaisedEvent(Event::ConnectionRequestRejected { .. }) => {
                    bail!("connection rejected")
                }
                Action::RaisedEvent(Event::UnhandleableOnStatusCode { code })
                    if code.contains("Failed")
                        || code.contains("BadName")
                        || code.ends_with("Stop") =>
                {
                    bail!("publishing rejected")
                }
                _ => {}
            }
        }
        Ok(())
    }
    pub async fn receive(&mut self, key: &str, wait: std::time::Duration) -> Result<()> {
        let mut buf = [0; 8192];
        let Ok(n) = tokio::time::timeout(wait, self.wire.read(&mut buf)).await else {
            return Ok(());
        };
        let n = n?;
        ensure!(n > 0);
        let actions = self.session.handle_input(&buf[..n])?;
        self.actions(actions, key).await
    }
    async fn send(&mut self, video: bool, ms: u32, data: Vec<u8>) -> Result<()> {
        let ts = RtmpTimestamp::new(ms);
        let packet = if video {
            self.session.publish_video_data(data.into(), ts, false)?
        } else {
            self.session.publish_audio_data(data.into(), ts, false)?
        };
        self.actions(vec![packet], "").await
    }
    pub async fn video(&mut self, ms: u32, key: bool, avcc: &[u8], data: &[u8]) -> Result<()> {
        if !self.headers {
            ensure!(key && !avcc.is_empty());
            self.send(true, ms, [&[0x17, 0, 0, 0, 0][..], avcc].concat())
                .await?;
            self.headers = true;
        }
        self.send(
            true,
            ms,
            [&[if key { 0x17 } else { 0x27 }, 1, 0, 0, 0][..], data].concat(),
        )
        .await
    }
    pub async fn audio(&mut self, ms: u32, data: &[u8]) -> Result<()> {
        // AudioSpecificConfig: AAC-LC, 48 kHz, stereo.
        if ms == 0 {
            self.send(false, 0, vec![0xaf, 0, 0x11, 0x90]).await?;
        }
        self.send(false, ms, [&[0xaf, 1][..], data].concat()).await
    }
}

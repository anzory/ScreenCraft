use crate::feed::Picture;
use anyhow::Result;
use screencraft_control::{StreamMode, StreamProfile};
use screencraft_encode::{h264, mp4read, Packet, VideoCodec, VideoConfig, VideoEncoder};

pub struct Video(Box<dyn VideoEncoder>);
impl Video {
    pub fn new(c: &StreamProfile, picture: &Picture) -> Result<Self> {
        let baseline = c.mode == StreamMode::Webrtc;
        let fps = if baseline { c.fps.min(30) } else { c.fps };
        let mut cfg = VideoConfig::new(VideoCodec::H264, picture.width, picture.height, fps);
        cfg.bitrate_kbps = c.bitrate_kbps;
        cfg.validate()?;
        #[cfg(windows)]
        let encoder = Box::new(screencraft_encode::mf::MfH264Encoder::with_profile(
            &cfg, baseline,
        )?);
        #[cfg(target_os = "macos")]
        let encoder = Box::new(
            screencraft_encode::hw_videotoolbox::VtH264Encoder::with_profile(&cfg, baseline)?,
        );
        #[cfg(not(any(windows, target_os = "macos")))]
        let encoder = screencraft_encode::create_video_encoder(&cfg)?;
        Ok(Self(encoder))
    }
    pub fn encode(&mut self, frame: &Picture, pts_us: i64) -> Result<Vec<Packet>> {
        Ok(self.0.encode(&frame.i420(), pts_us)?)
    }
    pub fn avcc(&self) -> Vec<u8> {
        self.0.extradata()
    }
    pub fn annex_b(&self, packet: &Packet) -> Result<Vec<u8>> {
        let (length, params) = mp4read::parse_avcc(&self.avcc())?;
        Ok(h264::avcc_to_annexb(
            &packet.data,
            length,
            packet.key.then_some(&params),
        ))
    }
}

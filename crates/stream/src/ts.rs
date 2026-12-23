//! Single-program MPEG-TS over SRT. The video PID carries the 90 kHz PCR.
use anyhow::{ensure, Result};
use bytes::Bytes;
use futures::SinkExt;
use srt_tokio::SrtSocket;
use std::time::Instant;
use url::Url;

pub struct Sender {
    socket: SrtSocket,
    mux: Mux,
}

impl Sender {
    pub async fn connect(url: &Url) -> Result<Self> {
        let target = &url[url::Position::BeforeHost..url::Position::AfterPort];
        let socket = SrtSocket::builder().call(target, None).await?;
        Ok(Self {
            socket,
            mux: Mux::default(),
        })
    }
    pub async fn send(&mut self, video: bool, key: bool, us: u64, payload: &[u8]) -> Result<()> {
        let bytes = self.mux.encode(video, key, us, payload)?;
        for chunk in bytes.chunks(7 * 188) {
            self.socket
                .feed((Instant::now(), Bytes::copy_from_slice(chunk)))
                .await?;
        }
        self.socket.flush().await?;
        Ok(())
    }
}

#[derive(Default)]
struct Mux {
    // Continuity counters for PAT, PMT, H264, AAC respectively.
    counters: [u8; 4],
    tables_at: Option<u64>,
}

fn crc(data: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for &b in data {
        crc ^= (b as u32) << 24;
        for _ in 0..8 {
            crc = (crc << 1) ^ if crc >> 31 == 1 { 0x04c11db7 } else { 0 };
        }
    }
    crc
}

impl Mux {
    fn header(&mut self, track: usize, start: bool, adaptation: bool) -> [u8; 4] {
        let pid = [0u16, 0x1000, 0x100, 0x101][track];
        let n = self.counters[track];
        self.counters[track] = (n + 1) & 15;
        [
            0x47,
            (pid >> 8) as u8 | if start { 64 } else { 0 },
            pid as u8,
            if adaptation { 0x30 } else { 0x10 } | n,
        ]
    }
    fn table(&mut self, out: &mut Vec<u8>, track: usize, data: &[u8]) {
        let end = out.len() + 188;
        out.extend(self.header(track, true, false));
        out.push(0);
        out.extend(data);
        out.extend(crc(data).to_be_bytes());
        out.resize(end, 0xff);
    }
    fn encode(&mut self, video: bool, key: bool, us: u64, payload: &[u8]) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        if self
            .tables_at
            .is_none_or(|t| us.saturating_sub(t) >= 100_000)
            || key
        {
            self.table(&mut out, 0, &[0, 0xb0, 13, 0, 1, 0xc1, 0, 0, 0, 1, 0xf0, 0]);
            self.table(
                &mut out,
                1,
                &[
                    2, 0xb0, 23, 0, 1, 0xc1, 0, 0, 0xe1, 0, 0xf0, 0, 0x1b, 0xe1, 0, 0xf0, 0, 0x0f,
                    0xe1, 1, 0xf0, 0,
                ],
            );
            self.tables_at = Some(us);
        }
        let clock = us * 9 / 100;
        let pts = clock + 9000;
        let mut pes = vec![
            0,
            0,
            1,
            if video { 0xe0 } else { 0xc0 },
            0,
            0,
            0x80,
            0x80,
            5,
            0x21 | ((pts >> 29) as u8 & 14),
            (pts >> 22) as u8,
            ((pts >> 14) as u8) | 1,
            (pts >> 7) as u8,
            ((pts << 1) as u8) | 1,
        ];
        if video {
            pes.extend([0, 0, 0, 1, 9, 0xf0]); // access unit delimiter
        } else {
            let len = payload.len() + 7;
            ensure!(len < 8192);
            pes[4..6].copy_from_slice(&((len + 8) as u16).to_be_bytes());
            // ADTS, AAC-LC stereo, 48 kHz, variable bit rate.
            pes.extend([
                0xff,
                0xf1,
                0x4c,
                0x80 | (len >> 11) as u8,
                (len >> 3) as u8,
                ((len << 5) as u8) | 31,
                0xfc,
            ]);
        }
        pes.extend(payload);
        let mut rest = &pes[..];
        let mut start = true;
        while !rest.is_empty() {
            let pcr = start && video;
            let len = rest.len().min(if pcr { 176 } else { 184 });
            let gap = 184 - len;
            let end = out.len() + 188;
            out.extend(self.header(if video { 2 } else { 3 }, start, gap != 0));
            if gap > 0 {
                out.push((gap - 1) as u8);
            }
            if gap > 1 {
                out.push(if pcr {
                    if key {
                        0x50
                    } else {
                        0x10
                    }
                } else {
                    0
                });
            }
            if pcr {
                out.extend(((clock >> 1) as u32).to_be_bytes());
                out.extend([((clock << 7) as u8) | 0x7e, 0]);
            }
            out.resize(end - len, 0xff);
            out.extend(&rest[..len]);
            rest = &rest[len..];
            start = false;
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tables_and_continuity() {
        let mut mux = Mux::default();
        let data = mux.encode(true, true, 0, &[1; 400]).unwrap();
        assert_eq!(data.len(), 5 * 188);
        assert_eq!(crc(&data[5..21]), 0);
        assert_eq!(crc(&data[193..219]), 0);
        for (i, p) in data.chunks(188).skip(2).enumerate() {
            assert_eq!(p[0], 0x47);
            assert_eq!((p[3] & 15) as usize, i);
        }
        let audio = mux.encode(false, false, 1, &[2; 128]).unwrap();
        assert_eq!(audio.len(), 188);
        assert!(audio.ends_with(&[2; 128]));
    }
}

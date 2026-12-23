//! The app timestamps both tracks in stereo sample frames on the same 48 kHz clock.
use anyhow::{bail, ensure, Result};
use image::{imageops, RgbaImage};
use std::{
    io::Read,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};

pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

impl Picture {
    pub fn i420(&self) -> screencraft_encode::I420 {
        use screencraft_encode::color::{to_i420, PixelOrder};
        to_i420(
            &self.bgra,
            self.width,
            self.height,
            self.width as usize * 4,
            PixelOrder::Bgra,
            4,
        )
    }
}

const HORIZON: u64 = 96000;
struct State {
    picture: Option<Arc<Picture>>,
    unread: bool,
    dropped: u64,
    latest: u64,
    cursor: u64,
    mix: Vec<f32>,
}

pub struct Feed {
    state: Mutex<State>,
    closed: AtomicBool,
}

impl Feed {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(State {
                picture: None,
                unread: false,
                dropped: 0,
                latest: 0,
                cursor: 0,
                mix: vec![0.; HORIZON as usize * 2],
            }),
            closed: AtomicBool::new(false),
        }
    }
    pub fn stop(&self) {
        self.closed.store(true, Ordering::Release);
    }
    pub fn stopped(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
    pub fn ready(&self) -> bool {
        self.state.lock().unwrap().picture.is_some()
    }
    pub fn dropped(&self) -> u64 {
        self.state.lock().unwrap().dropped
    }
    pub fn video(&self) -> Arc<Picture> {
        let mut s = self.state.lock().unwrap();
        s.unread = false;
        s.picture.as_ref().unwrap().clone()
    }
    pub fn resync(&self) {
        let mut s = self.state.lock().unwrap();
        s.mix.fill(0.);
        s.cursor = s.latest;
    }
    pub fn audio(&self, frames: usize) -> Vec<f32> {
        let mut s = self.state.lock().unwrap();
        if s.latest.saturating_sub(s.cursor) > 24_000 {
            s.cursor = s.latest - 4800;
            s.mix.fill(0.);
        }
        let mut samples = Vec::with_capacity(frames * 2);
        for _ in 0..frames {
            let i = (s.cursor % HORIZON) as usize * 2;
            for x in &mut s.mix[i..i + 2] {
                samples.push(x.clamp(-1., 1.));
                *x = 0.;
            }
            s.cursor += 1;
        }
        samples
    }

    pub fn read(&self, mut pipe: impl Read, max_side: u32) -> Result<()> {
        let mut size = None;
        loop {
            let mut h = [0u8; 21];
            if pipe.read(&mut h[..1])? == 0 {
                return Ok(());
            }
            pipe.read_exact(&mut h[1..])?;
            let n = u32::from_le_bytes(h[1..5].try_into()?) as usize;
            let pts = u64::from_le_bytes(h[5..13].try_into()?);
            let a = u32::from_le_bytes(h[13..17].try_into()?);
            let b = u32::from_le_bytes(h[17..].try_into()?);
            ensure!(pts < u64::MAX / 2);
            match h[0] {
                b'V' => ensure!(
                    a > 0
                        && b > 0
                        && a <= 32768
                        && b <= 32768
                        && n <= 256 * 1024 * 1024
                        && n as u64 == 4 * a as u64 * b as u64
                ),
                b'A' => ensure!(n % 8 == 0 && n <= HORIZON as usize * 8 && a <= 100 && b == 0),
                _ => bail!("unexpected packet"),
            }
            let mut data = vec![0u8; n];
            pipe.read_exact(&mut data)?;
            if h[0] == b'V' {
                let (width, height) = *size.get_or_insert_with(|| {
                    let longest = a.max(b);
                    let scale = |v: u32| (v * longest.min(max_side) / longest & !1).max(2);
                    (scale(a), scale(b))
                });
                if (width, height) != (a, b) {
                    // Channels are scaled independently, leaving the pixels in BGRA order.
                    let original = RgbaImage::from_raw(a, b, data).unwrap();
                    data =
                        imageops::resize(&original, width, height, imageops::FilterType::Triangle)
                            .into_raw();
                }
                let mut s = self.state.lock().unwrap();
                if s.picture.is_none() {
                    s.cursor = pts;
                }
                if s.unread {
                    s.dropped += 1;
                }
                s.picture = Some(Arc::new(Picture {
                    width,
                    height,
                    bgra: data,
                }));
                s.unread = true;
                s.latest = pts;
            } else {
                let mut s = self.state.lock().unwrap();
                if s.picture.is_none() {
                    continue;
                }
                for (idx, bytes) in data.chunks_exact(8).enumerate() {
                    let t = pts + idx as u64;
                    if t < s.cursor || t - s.cursor >= HORIZON {
                        continue;
                    }
                    for (ch, bytes) in bytes.chunks_exact(4).enumerate() {
                        let x = f32::from_le_bytes(bytes.try_into()?);
                        if x.is_finite() {
                            s.mix[(t % HORIZON) as usize * 2 + ch] += x * (a as f32 / 100.);
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn packet(k: u8, t: u64, a: u32, b: u32, data: &[u8]) -> Vec<u8> {
        [
            &[k][..],
            &(data.len() as u32).to_le_bytes(),
            &t.to_le_bytes(),
            &a.to_le_bytes(),
            &b.to_le_bytes(),
            data,
        ]
        .concat()
    }
    #[test]
    fn bounded_clock_mix_and_replacement() {
        let feed = Feed::new();
        let pixels = packet(b'V', HORIZON - 1, 4, 2, &[8; 32]);
        let pcm: Vec<_> = [1f32, -1., 0.25, 0.5]
            .into_iter()
            .flat_map(f32::to_le_bytes)
            .collect();
        let block = packet(b'A', HORIZON - 1, 75, 0, &pcm);
        let future = packet(b'A', 2 * HORIZON - 1, 100, 0, &pcm);
        feed.read(
            [&pixels[..], &pixels, &block, &block, &future]
                .concat()
                .as_slice(),
            2,
        )
        .unwrap();
        assert_eq!(feed.dropped(), 1);
        assert_eq!(feed.video().bgra, vec![8; 16]);
        assert_eq!(feed.audio(3), vec![1., -1., 0.375, 0.75, 0., 0.]);
        feed.read(&block[..], 2).unwrap();
        assert_eq!(feed.audio(2), [0.; 4]);
    }
    #[test]
    fn bad_or_truncated_packets() {
        let feed = Feed::new();
        let pkt = packet(b'V', 0, 2, 2, &[0; 16]);
        for i in 1..pkt.len() {
            assert!(feed.read(&pkt[..i], 64).is_err());
        }
        for p in [
            packet(b'X', 0, 0, 0, &[]),
            packet(b'V', 0, u32::MAX, u32::MAX, &[]),
            packet(b'A', 0, 101, 0, &[0; 8]),
        ] {
            assert!(feed.read(&p[..], 64).is_err());
        }
    }
}

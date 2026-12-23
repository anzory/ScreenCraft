//! Cooperative fixed-size frame publishing for applications on their own private Win32
//! desktop. The SDK never discovers windows or switches desktops. A host must explicitly
//! supply stable HWNDs belonging to its own process and keep their UI threads responsive.
//! Win32 PrintWindow is synchronous and may block indefinitely if the host stops painting.

use std::fmt;

pub const HEADER_SIZE: usize = 64;
pub const MAX_PIXELS: u64 = 8_847_360;
pub const MAGIC: [u8; 8] = *b"SCPRIV01";
const BACKGROUND: [u8; 4] = [0x23, 0x19, 0x15, 0xff];
const UNPAINTED: [u8; 4] = [0xbd, 0x2b, 0xe7, 0xa7];

#[derive(Debug)]
pub enum PublishError {
    Invalid(String),
    Permission(String),
    IncompleteFrame(String),
    MutexTimeout,
    Win32(&'static str, std::io::Error),
}

impl fmt::Display for PublishError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(s) | Self::Permission(s) | Self::IncompleteFrame(s) => f.write_str(s),
            Self::MutexTimeout => f.write_str("Desktop publisher mutex wait timed out"),
            Self::Win32(operation, error) => write!(f, "{operation}: {error}"),
        }
    }
}

impl std::error::Error for PublishError {}

pub type Result<T> = std::result::Result<T, PublishError>;

fn invalid(message: impl Into<String>) -> PublishError {
    PublishError::Invalid(message.into())
}
fn permission(message: impl Into<String>) -> PublishError {
    PublishError::Permission(message.into())
}
fn incomplete(message: impl Into<String>) -> PublishError {
    PublishError::IncompleteFrame(message.into())
}

fn validate_size(width: u32, height: u32) -> Result<usize> {
    if !(64..=4096).contains(&width)
        || !(64..=4096).contains(&height)
        || width % 2 != 0
        || height % 2 != 0
    {
        return Err(invalid(
            "Canvas dimensions must be even integers from 64 to 4096",
        ));
    }
    let pixels = u64::from(width) * u64::from(height);
    if pixels > MAX_PIXELS {
        return Err(invalid("Canvas exceeds 8,847,360 pixels"));
    }
    Ok(pixels as usize * 4)
}

fn desktop_allowed(current: &str, input: &str) -> Result<()> {
    let current = current.to_lowercase();
    if current.is_empty()
        || input.is_empty()
        || current == input.to_lowercase()
        || matches!(current.as_str(), "default" | "winlogon" | "disconnect")
    {
        return Err(permission(
            "Publisher requires its own non-input Win32 desktop",
        ));
    }
    Ok(())
}

fn header(
    width: u32,
    height: u32,
    pid: u32,
    sequence: u64,
    ticks: u64,
    active: bool,
) -> [u8; HEADER_SIZE] {
    let mut bytes = [0; HEADER_SIZE];
    bytes[..8].copy_from_slice(&MAGIC);
    bytes[8..12].copy_from_slice(&width.to_le_bytes());
    bytes[12..16].copy_from_slice(&height.to_le_bytes());
    bytes[16..20].copy_from_slice(&(width * 4).to_le_bytes());
    bytes[20..24].copy_from_slice(&pid.to_le_bytes());
    bytes[24..32].copy_from_slice(&sequence.to_le_bytes());
    bytes[32..40].copy_from_slice(&ticks.to_le_bytes());
    bytes[40..44].copy_from_slice(&u32::from(active).to_le_bytes());
    bytes
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

impl Rect {
    fn dimensions(self) -> Result<(usize, usize)> {
        let w = i64::from(self.right) - i64::from(self.left);
        let h = i64::from(self.bottom) - i64::from(self.top);
        if w <= 0
            || h <= 0
            || w > i64::from(i32::MAX)
            || h > i64::from(i32::MAX)
            || w as u64 * h as u64 > MAX_PIXELS
        {
            return Err(invalid("Registered window exceeds the render size limit"));
        }
        Ok((w as usize, h as usize))
    }

    fn clip(self, width: u32, height: u32) -> Option<Self> {
        let r = Self {
            left: self.left.max(0),
            top: self.top.max(0),
            right: self.right.min(width as i32),
            bottom: self.bottom.min(height as i32),
        };
        (r.left < r.right && r.top < r.bottom).then_some(r)
    }
}

fn blit(
    canvas: &mut [u8],
    canvas_width: u32,
    rect: Rect,
    clipped: Rect,
    source: &[u8],
) -> Result<()> {
    let (width, height) = rect.dimensions()?;
    if source.len() != width * height * 4 {
        return Err(incomplete(
            "Rendered window did not provide a complete BGRA buffer",
        ));
    }
    let row_size = (clipped.right - clipped.left) as usize * 4;
    for y in clipped.top..clipped.bottom {
        let src = ((i64::from(y) - i64::from(rect.top)) as usize * width
            + (i64::from(clipped.left) - i64::from(rect.left)) as usize)
            * 4;
        let dst = (y as usize * canvas_width as usize + clipped.left as usize) * 4;
        for (src_pixel, dst_pixel) in source[src..src + row_size]
            .chunks_exact(4)
            .zip(canvas[dst..dst + row_size].chunks_exact_mut(4))
        {
            if src_pixel == UNPAINTED {
                return Err(incomplete(
                    "PrintWindow left unpainted pixels in the visible window",
                ));
            }
            dst_pixel[..3].copy_from_slice(&src_pixel[..3]);
            dst_pixel[3] = 255;
        }
    }
    Ok(())
}

#[cfg(windows)]
mod publisher;
#[cfg(windows)]
mod win;
#[cfg(windows)]
pub use publisher::DesktopPublisher;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canvas_limits_and_wire_header() {
        assert_eq!(validate_size(4096, 2160).unwrap(), MAX_PIXELS as usize * 4);
        for (w, h) in [(0, 64), (65, 64), (64, 63), (4098, 64), (4096, 4096)] {
            assert!(validate_size(w, h).is_err());
        }
        let h = header(160, 100, 123, 42, 4567, true);
        assert_eq!(&h[..8], b"SCPRIV01");
        assert_eq!(u32::from_le_bytes(h[8..12].try_into().unwrap()), 160);
        assert_eq!(u32::from_le_bytes(h[16..20].try_into().unwrap()), 640);
        assert_eq!(u32::from_le_bytes(h[20..24].try_into().unwrap()), 123);
        assert_eq!(u64::from_le_bytes(h[24..32].try_into().unwrap()), 42);
        assert_eq!(u64::from_le_bytes(h[32..40].try_into().unwrap()), 4567);
        assert_eq!(&h[40..44], &[1, 0, 0, 0]);
        assert_eq!(&h[44..], &[0; 20]);
    }

    #[test]
    fn desktop_boundaries() {
        assert!(desktop_allowed("OwnFixture", "Default").is_ok());
        for name in ["", "Default", "wInLoGoN", "Disconnect", "ACTIVE"] {
            assert!(desktop_allowed(name, "active").is_err());
        }
    }

    #[test]
    fn clipping_order_and_alpha() {
        let mut canvas = BACKGROUND.repeat(16);
        let r = Rect {
            left: -2,
            top: -1,
            right: 3,
            bottom: 2,
        };
        let source: Vec<u8> = (0..3)
            .flat_map(|y| (0..5).flat_map(move |x| [x, y, 100, 0]))
            .collect();
        let clip = r.clip(4, 4).unwrap();
        assert_eq!(
            clip,
            Rect {
                left: 0,
                top: 0,
                right: 3,
                bottom: 2
            }
        );
        blit(&mut canvas, 4, r, clip, &source).unwrap();
        assert_eq!(&canvas[..4], &[2, 1, 100, 255]);
        assert_eq!(&canvas[12..16], &BACKGROUND);
        let front = Rect {
            left: 1,
            top: 1,
            right: 5,
            bottom: 3,
        };
        blit(
            &mut canvas,
            4,
            front,
            front.clip(4, 4).unwrap(),
            &[10, 20, 200, 1].repeat(8),
        )
        .unwrap();
        assert_eq!(&canvas[20..24], &[10, 20, 200, 255]);
        assert_eq!(&canvas[16..20], &[2, 2, 100, 255]);
        assert_eq!(&canvas[60..64], &BACKGROUND);
    }

    #[test]
    fn invalid_or_unpainted_window_does_not_pass() {
        let r = Rect {
            left: 0,
            top: 0,
            right: 2,
            bottom: 2,
        };
        let mut canvas = BACKGROUND.repeat(4);
        assert!(matches!(
            blit(&mut canvas, 2, r, r, &UNPAINTED.repeat(4)),
            Err(PublishError::IncompleteFrame(_))
        ));
        assert!(blit(&mut canvas, 2, r, r, &[0; 4]).is_err());
        assert!(Rect {
            left: -10,
            top: -5,
            right: -1,
            bottom: 4
        }
        .clip(4, 4)
        .is_none());
    }
}

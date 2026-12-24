use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const SIZE: i32 = 24;
const BYTES: usize = (SIZE * SIZE * 4) as usize;

pub(super) fn rgba(hwnd: HWND) -> Option<Vec<u8>> {
    // Class icons can be obtained without sending a message to another process.
    unsafe {
        let icon = [GCLP_HICONSM, GCLP_HICON].into_iter().find_map(|index| {
            #[cfg(target_pointer_width = "64")]
            let handle = GetClassLongPtrW(hwnd, index);
            #[cfg(target_pointer_width = "32")]
            let handle = GetClassLongW(hwnd, index) as usize;
            (handle != 0).then_some(HICON(handle as *mut _))
        })?;
        let icon = CopyIcon(icon).ok()?;
        let rgba = render(icon);
        let _ = DestroyIcon(icon);
        rgba
    }
}

unsafe fn render(icon: HICON) -> Option<Vec<u8>> {
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.0.is_null() {
            return None;
        }
        let mut pixels = std::ptr::null_mut();
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: SIZE,
                biHeight: -SIZE,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let Ok(bitmap) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut pixels, None, 0)
        else {
            let _ = DeleteDC(dc);
            return None;
        };
        let bitmap = HGDIOBJ(bitmap.0);
        let previous = SelectObject(dc, bitmap);
        let result = if previous.0.is_null() || pixels.is_null() {
            None
        } else {
            // Rendering over black and white works with both alpha icons and legacy
            // icons that DrawIconEx composites using an AND/XOR mask.
            let draw = |background, target: &mut [u8; BYTES]| -> Option<()> {
                std::ptr::write_bytes(pixels.cast::<u8>(), background, BYTES);
                DrawIconEx(dc, 0, 0, icon, SIZE, SIZE, 0, None, DI_NORMAL).ok()?;
                if !GdiFlush().as_bool() {
                    return None;
                }
                std::ptr::copy_nonoverlapping(pixels.cast::<u8>(), target.as_mut_ptr(), BYTES);
                Some(())
            };
            let mut black = [0; BYTES];
            let mut white = [0; BYTES];
            draw(0, &mut black)
                .and_then(|_| draw(255, &mut white))
                .map(|_| rgba_from_renders(&black, &white))
        };
        if !previous.0.is_null() {
            SelectObject(dc, previous);
        }
        let _ = DeleteObject(bitmap);
        let _ = DeleteDC(dc);
        result
    }
}

fn rgba_from_renders(black: &[u8], white: &[u8]) -> Vec<u8> {
    black
        .chunks_exact(4)
        .zip(white.chunks_exact(4))
        .flat_map(|(black, white)| {
            let uncovered = (0..3).map(|i| white[i].saturating_sub(black[i])).min().unwrap();
            let alpha = 255 - uncovered;
            let channel = |i: usize| {
                if alpha == 0 { 0 } else {
                    let alpha = u16::from(alpha);
                    ((u16::from(black[i]) * 255 + alpha / 2) / alpha).min(255) as u8
                }
            };
            [channel(2), channel(1), channel(0), alpha]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_icon_recovers_straight_rgba() {
        let black = [0, 0, 0, 0, 20, 40, 100, 0, 0, 0, 128, 0];
        let white = [255, 255, 255, 0, 20, 40, 100, 0, 127, 127, 255, 0];
        assert_eq!(
            rgba_from_renders(&black, &white),
            [0, 0, 0, 0, 100, 40, 20, 255, 255, 0, 0, 128]
        );
    }
}

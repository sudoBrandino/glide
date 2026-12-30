//! Host cursor shapes → Win32 HCURSOR (CreateIconIndirect from straight-alpha BGRA),
//! optionally rescaled to the view scale.

pub use crate::viewer::session::CursorImage;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Build an HCURSOR. Windows expects a 32bpp DIB with straight (non-premultiplied) alpha
/// for icons/cursors, which is exactly what the protocol sends.
pub fn create_cursor(img: &CursorImage) -> Option<HCURSOR> {
    if img.w == 0 || img.h == 0 || img.bgra.len() < (img.w * img.h * 4) as usize {
        return None;
    }
    unsafe {
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: img.w as i32,
                biHeight: -(img.h as i32), // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let color = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        std::ptr::copy_nonoverlapping(img.bgra.as_ptr(), bits as *mut u8, (img.w * img.h * 4) as usize);
        // Monochrome AND mask: all zero (the alpha channel decides transparency).
        let mask_bytes = vec![0u8; (img.w.div_ceil(16) * 2 * img.h) as usize];
        let mask = CreateBitmap(img.w as i32, img.h as i32, 1, 1, Some(mask_bytes.as_ptr() as *const _));
        let ii = ICONINFO {
            fIcon: false.into(),
            xHotspot: img.hot_x,
            yHotspot: img.hot_y,
            hbmMask: mask,
            hbmColor: color,
        };
        let icon = CreateIconIndirect(&ii).ok();
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mask.into());
        icon.map(|h| HCURSOR(h.0))
    }
}

pub fn destroy_cursor(c: HCURSOR) {
    unsafe {
        let _ = DestroyCursor(c);
    }
}

//! Anchor the resource dialog's controls to its edges. Always scale the original rectangles,
//! so repeated resizing and monitor changes cannot accumulate rounding errors.
use super::*;
use windows::Win32::Graphics::Gdi::{CreateBitmap, RedrawWindow, RDW_ALLCHILDREN, RDW_INVALIDATE, RDW_ERASE};
use windows::Win32::Graphics::Gdi::{CreateFontIndirectW, DeleteObject, GetObjectW, MapWindowPoints, HFONT, HGDIOBJ, LOGFONTW};

pub(super) struct Layout {
    dpi: i32,
    window: POINT,
    client: POINT,
    controls: Vec<(i32, RECT)>,
    font: LOGFONTW,
    heading: Cell<HFONT>,
    styled_dpi: Cell<i32>,
}

impl Drop for Layout {
    fn drop(&mut self) {
        // The dialog and all its children have gone by the time manage() drops the context.
        unsafe {
            let _ = DeleteObject(self.heading.get().into());
        }
    }
}

impl Layout {
    pub(super) unsafe fn capture(h: HWND) -> Self {
        let mut outer = RECT::default();
        let mut inner = RECT::default();
        let _ = GetWindowRect(h, &mut outer);
        let _ = GetClientRect(h, &mut inner);
        let mut controls = Vec::new();
        for id in [
            IDC_CN_REFRESH,
            IDC_CN_ADD,
            IDC_CN_SEARCH,
            IDC_CN_CLEAR,
            IDC_CN_FAVORITES,
            IDC_CN_LIST,
            IDC_CN_EMPTY,
            IDC_CN_HINT,
            IDC_CN_STATUS,
            IDC_CN_FAVORITE,
            IDC_CN_MORE,
            IDC_CN_VIEWONLY,
            IDOK.0,
            IDC_CN_DIVIDER,
            IDC_CN_THIS,
            IDC_CN_SHARING,
            IDC_CN_ORG,
            IDCANCEL.0,
        ] {
            let mut rect = RECT::default();
            if GetWindowRect(item(h, id), &mut rect).is_ok() {
                let mut corners = [POINT { x: rect.left, y: rect.top }, POINT { x: rect.right, y: rect.bottom }];
                MapWindowPoints(None, Some(h), &mut corners);
                controls.push((id, RECT { left: corners[0].x, top: corners[0].y, right: corners[1].x, bottom: corners[1].y }));
            }
        }
        let mut font = LOGFONTW::default();
        let base = HGDIOBJ(send(h, WM_GETFONT, 0, 0) as *mut _);
        GetObjectW(base, std::mem::size_of::<LOGFONTW>() as i32, Some((&mut font as *mut LOGFONTW).cast()));
        Self {
            dpi: GetDpiForWindow(h).max(96) as i32,
            window: POINT { x: outer.right - outer.left, y: outer.bottom - outer.top },
            client: POINT { x: inner.right, y: inner.bottom },
            controls,
            font,
            heading: Cell::default(),
            styled_dpi: Cell::new(0),
        }
    }

    pub(super) unsafe fn minimum(&self, h: HWND) -> POINT {
        let dpi = GetDpiForWindow(h).max(96) as i32;
        POINT { x: self.window.x * dpi / self.dpi, y: self.window.y * dpi / self.dpi }
    }

    pub(super) unsafe fn resize(&self, h: HWND) {
        let mut area = RECT::default();
        if GetClientRect(h, &mut area).is_err() || area.bottom == 0 {
            return;
        }
        let dpi = GetDpiForWindow(h).max(96) as i32;
        let scale = |v: i32| (v * dpi + self.dpi / 2) / self.dpi;
        let dx = (area.right - scale(self.client.x)).max(0);
        let dy = (area.bottom - scale(self.client.y)).max(0);
        for &(id, r) in &self.controls {
            let (x, y, grow_x, grow_y) = match id {
                IDC_CN_SEARCH => (0, 0, dx, 0),
                IDC_CN_REFRESH | IDC_CN_ADD | IDC_CN_CLEAR | IDC_CN_FAVORITES => (dx, 0, 0, 0),
                IDC_CN_LIST => (0, 0, dx, dy),
                IDC_CN_EMPTY | IDC_CN_HINT => (0, dy / 2, dx, 0),
                IDC_CN_STATUS | IDC_CN_SHARING | IDC_CN_DIVIDER => (0, dy, dx, 0),
                IDC_CN_FAVORITE | IDC_CN_MORE | IDC_CN_THIS => (0, dy, 0, 0),
                _ => (dx, dy, 0, 0),
            };
            let _ = SetWindowPos(
                item(h, id),
                None,
                scale(r.left) + x,
                scale(r.top) + y,
                scale(r.right - r.left) + grow_x,
                scale(r.bottom - r.top) + grow_y,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOCOPYBITS,
            );
        }
        if self.styled_dpi.replace(dpi) != dpi {
            let mut font = self.font;
            font.lfHeight = font.lfHeight * 5 * dpi / (3 * self.dpi);
            font.lfWeight = 600;
            let title = CreateFontIndirectW(&font);
            if !title.is_invalid() {
                for id in [IDC_CN_HEADING, IDC_CN_EMPTY] {
                    send(item(h, id), WM_SETFONT, title.0 as usize, 1);
                }
                let old = self.heading.replace(title);
                if !old.is_invalid() {
                    let _ = DeleteObject(old.into());
                }
            }
            device_icons(list(h), dpi);
        }
        let lv = list(h);
        let mut rc = RECT::default();
        let _ = GetClientRect(lv, &mut rc);
        let available = (rc.right - GetSystemMetricsForDpi(SM_CXVSCROLL, dpi as u32)).max(200);
        for (i, pct) in [29, 29, 27, 15].into_iter().enumerate() {
            send(lv, LVM_SETCOLUMNWIDTH, i, (available * pct / 100) as isize);
        }
        let _ = RedrawWindow(Some(h), None, None, RDW_INVALIDATE | RDW_ALLCHILDREN | RDW_ERASE);
    }
}

// The list owns the attached image list (no LVS_SHAREIMAGELISTS). A DPI change replaces it.
unsafe fn device_icons(lv: HWND, dpi: i32) {
    let side = 40 * dpi / 96;
    let images = ImageList_Create(side, side, ILC_COLOR32, 3, 0);
    if images.is_invalid() {
        return;
    }
    // Saved, Tailscale and organization computers. The group text also identifies the source.
    for accent in [[59, 130, 246], [13, 148, 136], [123, 92, 220]] {
        let pixels = monitor(side, accent);
        let bitmap = CreateBitmap(side, side, 1, 32, Some(pixels.as_ptr().cast()));
        if bitmap.is_invalid() {
            let _ = ImageList_Destroy(Some(images));
            return;
        }
        let pos = ImageList_Add(images, bitmap, None);
        let _ = DeleteObject(bitmap.into());
        if pos < 0 {
            let _ = ImageList_Destroy(Some(images));
            return;
        }
    }
    let old = HIMAGELIST(send(lv, LVM_SETIMAGELIST, LVSIL_SMALL as usize, images.0));
    if !old.is_invalid() {
        let _ = ImageList_Destroy(Some(old));
    }
}

// Draw a small display at the monitor's actual DPI. Sample four times per axis for smooth
// corners. CreateBitmap takes the premultiplied BGRA rows from top to bottom.
fn monitor(side: i32, accent: [u32; 3]) -> Vec<u32> {
    let mut pixels = Vec::with_capacity((side * side) as usize);
    for y in 0..side {
        for x in 0..side {
            let mut sum = [0u32; 4];
            for sy in 0..4 {
                for sx in 0..4 {
                    let u = ((x * 4 + sx) as f32 + 0.5) * 10.0 / side as f32;
                    let v = ((y * 4 + sy) as f32 + 0.5) * 10.0 / side as f32;
                    let dx = (u - 20.0).abs();
                    let dy = (v - 18.0).abs();
                    let corner = (dx - 11.0).max(0.0).hypot((dy - 7.0).max(0.0));
                    let rgb = if corner <= 1.5 {
                        let t = ((u + v) * 4.0) as u32;
                        std::array::from_fn(|i| (accent[i] * (256 - t) + [20, 184, 166][i] * t) / 256)
                    } else if corner <= 3.0 || (dx <= 2.0 && (28.0..31.0).contains(&v)) || (dx <= 7.0 && (31.0..33.0).contains(&v)) {
                        [58, 72, 93]
                    } else {
                        continue;
                    };
                    for i in 0..3 {
                        sum[i] += rgb[i];
                    }
                    sum[3] += 255;
                }
            }
            let [r, g, b, a] = sum.map(|c| c / 16);
            pixels.push((a << 24) | (r << 16) | (g << 8) | b);
        }
    }
    pixels
}

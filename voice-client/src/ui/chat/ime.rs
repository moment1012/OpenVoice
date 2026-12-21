//! The native edit owns input, selection, commits and undo. Paint only the
//! uncommitted string, leaving keyboard profile, conversion and candidates to Windows.
use super::*;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows_sys::Win32::UI::{
    Controls::{EM_GETMARGINS, EM_GETSEL, EM_POSFROMCHAR},
    Input::Ime::*,
};

pub(super) struct Apartment;
impl Apartment {
    pub(super) unsafe fn enter() -> Option<Self> {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED)
            .ok()
            .ok()
            .map(|_| Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe {
            CoUninitialize();
        }
    }
}

// GWLP_USERDATA is zero outside composition. Balance only our own HideCaret call.
pub(super) unsafe fn start(h: HWND) {
    if GetWindowLongPtrW(h, GWLP_USERDATA) != 0 {
        return;
    }
    SetWindowLongPtrW(h, GWLP_USERDATA, 1);
    let ctx = ImmGetContext(h);
    if !ctx.is_null() {
        let mut form = CANDIDATEFORM {
            dwStyle: CFS_EXCLUDE,
            ..Default::default()
        };
        if GetCaretPos(&mut form.ptCurrentPos) != 0 && GetClientRect(h, &mut form.rcArea) != 0 {
            ImmSetCandidateWindow(ctx, &form);
        }
        ImmReleaseContext(h, ctx);
    }
}

pub(super) unsafe fn finish(h: HWND) {
    let old = SetWindowLongPtrW(h, GWLP_USERDATA, 0);
    if old == 2 {
        ShowCaret(h);
    }
    if old != 0 {
        InvalidateRect(h, null(), 0);
    }
}

unsafe fn preedit(h: HWND) -> Option<(Vec<u16>, usize)> {
    let ctx = ImmGetContext(h);
    if ctx.is_null() {
        return None;
    }
    let bytes = ImmGetCompositionStringW(ctx, GCS_COMPSTR, null_mut(), 0);
    let mut buf = vec![0u16; (bytes.clamp(0, 8192) / 2) as usize];
    let read = ImmGetCompositionStringW(
        ctx,
        GCS_COMPSTR,
        buf.as_mut_ptr().cast(),
        (buf.len() * 2) as _,
    );
    let cursor = ImmGetCompositionStringW(ctx, GCS_CURSORPOS, null_mut(), 0);
    ImmReleaseContext(h, ctx);
    if read <= 0 || read as usize > buf.len() * 2 {
        return None;
    }
    buf.truncate(read as usize / 2);
    let pos = (cursor as usize).min(buf.len());
    Some((buf, pos))
}

unsafe fn extent(dc: HDC, s: &[u16]) -> SIZE {
    let mut size = SIZE::default();
    GetTextExtentPoint32W(dc, s.as_ptr(), s.len() as _, &mut size);
    size
}

// The caller paints the ordinary edit surface once. No opaque glyph rectangles.
unsafe fn draw_line(dc: HDC, area: RECT, anchor: POINT, parts: [&[u16]; 3], cursor: usize) {
    let saved = SaveDC(dc);
    IntersectClipRect(dc, area.left, area.top, area.right, area.bottom);
    SetBkMode(dc, TRANSPARENT as i32);
    let [before, pending, after] = parts;
    let size = extent(dc, pending);
    let offset = extent(dc, &pending[..cursor]).cx;
    let width = (area.right - area.left - 1).max(0);
    let x = anchor
        .x
        .min(area.left + width - size.cx.min(width))
        .max(area.left)
        .min(area.left + width - offset);
    let y = anchor.y;
    for (s, left, color) in [
        (before, x - extent(dc, before).cx, TEXT),
        (pending, x, ACCENT_TEXT),
        (after, x + size.cx, TEXT),
    ] {
        if !s.is_empty() {
            SetTextColor(dc, color);
            TextOutW(dc, left, y, s.as_ptr(), s.len() as _);
        }
    }
    SetDCBrushColor(dc, TEXT);
    let caret = RECT {
        left: x + offset,
        top: y,
        right: x + offset + 1,
        bottom: y + size.cy,
    };
    FillRect(dc, &caret, GetStockObject(DC_BRUSH) as _);
    RestoreDC(dc, saved);
}

pub(super) unsafe fn paint(h: HWND) -> bool {
    if GetWindowLongPtrW(h, GWLP_USERDATA) == 0 || GetFocus() != h {
        return false;
    }
    let Some((pending, cursor)) = preedit(h) else {
        return false;
    };
    let mut anchor = POINT::default();
    if GetCaretPos(&mut anchor) == 0 {
        return false;
    }
    let mut buf = [0u16; 1001];
    let n = GetWindowTextW(h, buf.as_mut_ptr(), buf.len() as _) as usize;
    let sel = SendMessageW(h, EM_GETSEL, 0, 0) as u32;
    let start = ((sel & 0xffff) as usize).min(n);
    let end = ((sel >> 16) as usize).clamp(start, n);
    if start != end {
        let pos = SendMessageW(h, EM_POSFROMCHAR, start, 0);
        if pos != -1 {
            anchor.x = pos as i16 as i32;
        }
    }
    let margins = SendMessageW(h, EM_GETMARGINS, 0, 0) as u32;
    let font = SendMessageW(h, WM_GETFONT, 0, 0);
    if GetWindowLongPtrW(h, GWLP_USERDATA) == 1 && HideCaret(h) != 0 {
        SetWindowLongPtrW(h, GWLP_USERDATA, 2);
    }
    let mut ps = PAINTSTRUCT::default();
    let dc = BeginPaint(h, &mut ps);
    let mut area = RECT::default();
    GetClientRect(h, &mut area);
    SetDCBrushColor(dc, WELL);
    FillRect(dc, &area, GetStockObject(DC_BRUSH) as _);
    area.left += (margins & 0xffff) as i32;
    area.right -= (margins >> 16) as i32;
    let old = SelectObject(dc, font as _);
    draw_line(
        dc,
        area,
        anchor,
        [&buf[..start], &pending, &buf[end..n]],
        cursor,
    );
    SelectObject(dc, old);
    EndPaint(h, &ps);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preedit_text_preserves_underlying_pixels() {
        unsafe {
            let screen = GetDC(null_mut());
            let dc = CreateCompatibleDC(screen);
            let bmp = CreateCompatibleBitmap(screen, 240, 32);
            let old = SelectObject(dc, bmp);
            let area = RECT {
                left: 0,
                top: 0,
                right: 240,
                bottom: 32,
            };
            let word: Vec<u16> = "wo'shu".encode_utf16().collect();
            let size = extent(dc, &word);
            assert!(size.cx > 0 && size.cy > 0);
            for bg in [WELL, 0x432115] {
                SetDCBrushColor(dc, bg);
                FillRect(dc, &area, GetStockObject(DC_BRUSH) as _);
                SetBkMode(dc, OPAQUE as _);
                SetBkColor(dc, 0xffffff);
                draw_line(
                    dc,
                    area,
                    POINT { x: 8, y: 2 },
                    [&[], &word, &[]],
                    word.len(),
                );
                let mut unchanged = 0;
                for y in 2..2 + size.cy {
                    for x in 8..8 + size.cx {
                        let pixel = GetPixel(dc, x, y);
                        assert_ne!(pixel, 0xffffff);
                        unchanged += i32::from(pixel == bg);
                    }
                }
                assert!(unchanged > size.cx * size.cy / 3 && unchanged < size.cx * size.cy);
            }
            SelectObject(dc, old);
            DeleteObject(bmp);
            DeleteDC(dc);
            ReleaseDC(null_mut(), screen);
        }
    }
}

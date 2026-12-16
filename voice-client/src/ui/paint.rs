//! Paint with stock GDI objects. The native controls still own focus, text,
//! keyboard navigation, hit testing and accessibility.
use super::*;
use windows_sys::Win32::UI::{Controls::ODS_NOFOCUSRECT, Input::KeyboardAndMouse::IsWindowEnabled};
use windows_sys::Win32::{
    Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE},
    UI::Controls::{CDDS_PREPAINT, CDRF_SKIPDEFAULT, NMCUSTOMDRAW, TBM_GETTHUMBRECT},
};

const fn rgb(hex: u32) -> u32 {
    (hex & 255) << 16 | (hex & 0xff00) | hex >> 16
}
pub(super) const BG: u32 = rgb(0x10151d);
pub(super) const CARD: u32 = rgb(0x19212c);
pub(super) const PANEL: u32 = rgb(0x253141);
pub(super) const TEXT: u32 = rgb(0xf0f5fb);
pub(super) const SUB: u32 = rgb(0xa0aec1);
pub(super) const MINT: u32 = rgb(0x64e5bf);
const TEAL: u32 = rgb(0x163c39);
const RED: u32 = rgb(0xff9e9e);
const ROSE: u32 = rgb(0x442731);
const RULE: u32 = rgb(0x303d4e);
const DIM: u32 = rgb(0x8290a3);
fn rect(x: i32, y: i32, w: i32, h: i32) -> RECT {
    RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}
unsafe fn fill(dc: HDC, r: RECT, color: u32) {
    SetDCBrushColor(dc, color);
    FillRect(dc, &r, GetStockObject(DC_BRUSH));
}
unsafe fn rounded(dc: HDC, r: RECT, radius: i32, color: u32) {
    let pen = SelectObject(dc, GetStockObject(NULL_PEN));
    let brush = SelectObject(dc, GetStockObject(DC_BRUSH));
    SetDCBrushColor(dc, color);
    RoundRect(
        dc,
        r.left,
        r.top,
        r.right + 1,
        r.bottom + 1,
        2 * radius,
        2 * radius,
    );
    SelectObject(dc, brush);
    SelectObject(dc, pen);
}
unsafe fn label(dc: HDC, mut r: RECT, s: &str, color: u32, align: u32) {
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, color);
    DrawTextW(
        dc,
        wide(s).as_ptr(),
        -1,
        &mut r,
        align | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
    );
}
pub(super) unsafe fn caption(win: HWND) {
    for (attr, v) in [
        (DWMWA_USE_IMMERSIVE_DARK_MODE, 1u32),
        (DWMWA_CAPTION_COLOR, BG),
    ] {
        // Older Windows builds keep the system caption.
        DwmSetWindowAttribute(win, attr as u32, std::ptr::from_ref(&v).cast(), 4);
    }
}
pub(super) unsafe fn background(win: HWND, dc: HDC) {
    let mut area = RECT::default();
    GetClientRect(win, &mut area);
    fill(dc, area, BG);
    let dpi = crate::compat::dpi(win);
    let px = |n| n * dpi / 96;
    let visible = |id| {
        let c = GetDlgItem(win, id);
        !c.is_null() && GetWindowLongW(c, GWL_STYLE) as u32 & WS_VISIBLE != 0
    };
    if visible(JOIN as i32) {
        fill(dc, rect(px(24), px(509), px(360), px(1)), RULE);
    }
    if visible(7) {
        rounded(dc, rect(px(20), px(140), px(368), px(251)), px(14), CARD);
        fill(dc, rect(px(36), px(178), px(336), px(1)), RULE);
    } else if visible(21) {
        for (id, y) in [(21, 177), (22, 249), (23, 321)] {
            if !visible(id) {
                continue;
            }
            let mut field = rect(px(24), px(y), px(360), px(40));
            rounded(
                dc,
                field,
                px(9),
                if GetFocus() == GetDlgItem(win, id) {
                    MINT
                } else {
                    RULE
                },
            );
            InflateRect(&mut field, -px(1), -px(1));
            rounded(dc, field, px(8), PANEL);
        }
    }
}
pub(super) unsafe fn button(d: &DRAWITEMSTRUCT) {
    let dc = d.hDC;
    let s = text(d.hwndItem);
    let id = d.CtlID as usize;
    let r = d.rcItem;
    let dpi = crate::compat::dpi(d.hwndItem);
    let px = |v| v * dpi / 96;
    let panel = matches!(id, PREV | NEXT);
    let bg = if panel { CARD } else { BG };
    let selected = s.starts_with('●');
    let (mut face, fg) = if d.itemState & ODS_DISABLED != 0 {
        (if panel { CARD } else { rgb(0x1c2530) }, DIM)
    } else if matches!(s.as_str(), "停止共享" | "停止观看" | "停止监听") {
        (rgb(0x3b3120), rgb(0xffca76))
    } else if s == "退出频道" || s == "解除闭麦" {
        (ROSE, RED)
    } else if matches!(id, JOIN | LOGIN | UPDATE) || s == "观看" {
        (MINT, BG)
    } else if selected || id == SHARE {
        (TEAL, MINT)
    } else if id == LOGOUT {
        (BG, SUB)
    } else {
        (PANEL, TEXT)
    };
    if d.itemState & ODS_SELECTED != 0 {
        face = if fg == BG { rgb(0x48c29e) } else { RULE };
    }
    fill(dc, r, bg);
    rounded(
        dc,
        r,
        px(if id == JOIN || id == LOGIN || id == MUTE {
            12
        } else {
            8
        }),
        face,
    );
    let font = SelectObject(dc, SendMessageW(d.hwndItem, WM_GETFONT, 0, 0) as _);
    if id == SHIELD {
        let cx = r.right / 2;
        let cy = r.bottom / 2;
        let brush = SelectObject(dc, GetStockObject(DC_BRUSH) as _);
        let pen = SelectObject(dc, GetStockObject(NULL_PEN) as _);
        for (size, color) in [(9, MINT), (7, face)] {
            let points = [
                (0, -10),
                (9, -6),
                (8, 3),
                (5, 7),
                (0, 11),
                (-5, 7),
                (-8, 3),
                (-9, -6),
            ]
            .map(|(x, y)| POINT {
                x: cx + px(x * size) / 9,
                y: cy + px(y * size) / 9,
            });
            SetDCBrushColor(dc, color);
            Polygon(dc, points.as_ptr(), 8);
        }
        SelectObject(dc, brush);
        SelectObject(dc, pen);
    } else if id == GEAR && s == "音频设置" {
        gear(dc, r, face);
    } else if matches!(id, MIC | SPEAKER) {
        label(
            dc,
            rect(px(14), 0, r.right - px(50), r.bottom),
            s.trim_start_matches("▾  "),
            fg,
            DT_LEFT,
        );
        label(
            dc,
            rect(r.right - px(34), 0, px(22), r.bottom),
            "▾",
            SUB,
            DT_CENTER,
        );
    } else {
        label(
            dc,
            rect(
                r.left + px(6),
                r.top,
                r.right - r.left - px(12),
                r.bottom - r.top,
            ),
            s.trim_start_matches("● "),
            fg,
            DT_CENTER,
        );
    }
    SelectObject(dc, font);
    if d.itemState & ODS_FOCUS != 0 && d.itemState & ODS_NOFOCUSRECT == 0 {
        let center = (r.left + r.right) / 2;
        rounded(
            dc,
            rect(center - px(9), r.bottom - px(5), px(18), px(2)),
            px(1),
            fg,
        );
    }
}
pub(super) unsafe fn slider(n: &NMCUSTOMDRAW) -> LRESULT {
    if n.dwDrawStage != CDDS_PREPAINT {
        return 0;
    }
    let win = n.hdr.hwndFrom;
    let dc = n.hdc;
    let mut thumb = RECT::default();
    let mut r = RECT::default();
    GetClientRect(win, &mut r);
    SendMessageW(
        win,
        TBM_GETTHUMBRECT,
        0,
        std::ptr::from_mut(&mut thumb) as isize,
    );
    if thumb.right <= thumb.left {
        return 0;
    }
    let x = (thumb.left + thumb.right) / 2;
    let y = r.bottom / 2;
    let radius = (r.bottom / 4).min(x).min(r.right - x).max(1);
    let h = (r.bottom / 14).max(1);
    let pad = (thumb.right - thumb.left) / 2;
    fill(dc, r, if n.hdr.idFrom >= BASE { CARD } else { BG });
    rounded(dc, rect(pad, y - h, r.right - 2 * pad, h * 2), h, RULE);
    let enabled = IsWindowEnabled(win) != 0;
    if enabled && x > pad {
        rounded(dc, rect(pad, y - h, x - pad, h * 2), h, MINT);
    }
    rounded(
        dc,
        rect(x - radius, y - radius, 2 * radius, 2 * radius),
        radius,
        if !enabled {
            DIM
        } else if GetFocus() == win {
            MINT
        } else {
            TEXT
        },
    );
    if GetFocus() == win {
        DrawFocusRect(dc, &r);
    }
    CDRF_SKIPDEFAULT as _
}

unsafe fn wave(dc: HDC, x: i32, y: i32, unit: i32, color: u32) {
    for (i, height) in [3, 6, 10, 5, 8, 4, 2].into_iter().enumerate() {
        rounded(
            dc,
            rect(
                x + (i as i32 - 3) * unit * 2,
                y - height * unit / 2,
                unit,
                height * unit,
            ),
            unit / 2,
            color,
        );
    }
}

// Subclass only the painted text. The window text remains available to screen readers.
pub(super) unsafe extern "system" fn display(
    win: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    if msg == WM_ERASEBKGND {
        return 1;
    }
    if msg != WM_PAINT {
        return DefSubclassProc(win, msg, w, l);
    }
    let mut ps = PAINTSTRUCT::default();
    let dc = BeginPaint(win, &mut ps);
    let mut r = RECT::default();
    GetClientRect(win, &mut r);
    let dpi = crate::compat::dpi(win);
    let px = |n| n * dpi / 96;
    let font = SelectObject(dc, SendMessageW(win, WM_GETFONT, 0, 0) as _);
    let s = text(win);
    let mid = r.bottom / 2;
    fill(dc, r, if id == 24 || id >= BASE { CARD } else { BG });
    match id {
        1 => {
            wave(dc, px(13), mid, px(2), MINT);
            r.left = px(37);
            label(dc, r, &s, TEXT, DT_LEFT);
        }
        9 if !s.is_empty() => {
            let mut m = r;
            DrawTextW(
                dc,
                wide(&s).as_ptr(),
                -1,
                &mut m,
                DT_SINGLELINE | DT_NOPREFIX | DT_CALCRECT,
            );
            let text_w = (m.right - m.left).min(r.right - px(22)).max(0);
            let bars_x = (r.right - text_w - px(20)).max(0);
            for i in 0..3 {
                let h = px(4 + 3 * i);
                rounded(
                    dc,
                    rect(bars_x + px(i * 5), mid + px(5) - h, px(3), h),
                    px(1),
                    MINT,
                );
            }
            r.left = bars_x + px(16);
            label(dc, r, &s, MINT, DT_RIGHT);
        }
        9 => (),
        35 => {
            let db = s
                .split_whitespace()
                .nth(1)
                .and_then(|n| n.parse::<i32>().ok());
            let lit = db.map_or(0, |n| (60 + n.clamp(-60, 0)) * 16 / 60);
            label(dc, rect(0, 0, px(64), r.bottom), "输入电平", SUB, DT_LEFT);
            for i in 0..16 {
                let color = if i >= lit {
                    RULE
                } else if i >= 15 {
                    RED
                } else if i >= 13 {
                    rgb(0xffca76)
                } else {
                    MINT
                };
                rounded(
                    dc,
                    rect(px(68 + i * 5), mid - px(6), px(3), px(12)),
                    px(1),
                    color,
                );
            }
            if data != 0 {
                SelectObject(dc, data as _);
            }
            r.left = px(152);
            label(
                dc,
                r,
                s.trim_start_matches("输入电平").trim(),
                if db.is_some() { TEXT } else { SUB },
                DT_RIGHT,
            );
        }
        _ => {
            if let Some((name, state)) = s.rsplit_once("  ·  ") {
                let color = if state == "闭麦" { RED } else { MINT };
                rounded(dc, rect(0, mid - px(4), px(8), px(8)), px(4), color);
                label(
                    dc,
                    rect(px(16), 0, r.right - px(66), r.bottom),
                    name,
                    TEXT,
                    DT_LEFT,
                );
                if data != 0 {
                    SelectObject(dc, data as _);
                }
                r.left = r.right - px(46);
                label(dc, r, state, color, DT_RIGHT);
            } else {
                if data != 0 {
                    SelectObject(dc, data as _);
                }
                wave(dc, r.right / 2, mid - px(18), px(3), MINT);
                r.top += px(39);
                label(dc, r, &s, SUB, DT_CENTER);
            }
        }
    }
    SelectObject(dc, font);
    EndPaint(win, &ps);
    0
}

#[test]
#[ignore = "requires a visible Win32 desktop"]
fn fast_slider_repaints_skipped_pixels() {
    use windows_sys::Win32::UI::Controls::TB_THUMBTRACK;
    unsafe {
        crate::compat::init_dpi();
        InitCommonControlsEx(&INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_BAR_CLASSES,
        });
        let instance = GetModuleHandleW(null());
        let class = wide("SliderPaintTest");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: instance,
            lpszClassName: class.as_ptr(),
            ..Default::default()
        };
        assert_ne!(RegisterClassW(&wc), 0);
        let parent = CreateWindowExW(
            0,
            class.as_ptr(),
            null(),
            WS_POPUP | WS_VISIBLE | WS_CLIPCHILDREN,
            100,
            100,
            340,
            100,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        assert!(!parent.is_null());
        for (id, width, height) in [(BASE + 1, 256, 25), (INPUT, 204, 28)] {
            let child = CreateWindowExW(
                0,
                wide("msctls_trackbar32").as_ptr(),
                null(),
                WS_CHILD | WS_VISIBLE | TBS_NOTICKS,
                10,
                10,
                width,
                height,
                parent,
                id as _,
                instance,
                null(),
            );
            assert!(!child.is_null());
            SendMessageW(child, TBM_SETRANGEMAX, 1, 200);
            UpdateWindow(child);
            for pos in [200, 0, 175, 25, 200, 0] {
                // Set the real thumb position but leave the center in the
                // previous color, as if only the two ends were repainted.
                SendMessageW(child, TBM_SETPOS, 1, pos);
                UpdateWindow(child);
                let dc = GetDC(child);
                let old = if pos > 100 { RULE } else { MINT };
                fill(dc, rect(width / 4, height / 2, width / 2, 1), old);
                ReleaseDC(child, dc);
                ValidateRect(child, null());
                InvalidateRect(child, &rect(0, 0, 16, height), 0);
                InvalidateRect(child, &rect(width - 16, 0, 16, height), 0);
                SendMessageW(parent, WM_HSCROLL, TB_THUMBTRACK as usize, child as isize);
                UpdateWindow(child);
                let dc = GetDC(child);
                let expected = if pos > 100 { MINT } else { RULE };
                let bad =
                    (width / 4..3 * width / 4).find(|&x| GetPixel(dc, x, height / 2) != expected);
                ReleaseDC(child, dc);
                assert!(bad.is_none(), "slider {id} at {pos}: stale pixel {bad:?}");
            }
            DestroyWindow(child);
        }
        DestroyWindow(parent);
        UnregisterClassW(class.as_ptr(), instance);
    }
}

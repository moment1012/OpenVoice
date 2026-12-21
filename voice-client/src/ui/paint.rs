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

// Keep neutral surfaces separate from live, mute and broadcast indicators.
pub(crate) const SHELL: u32 = rgb(0x0d0d0d);
pub(crate) const BG: u32 = rgb(0x191919);
pub(super) const SURFACE: u32 = rgb(0x262626);
const SURFACE_PRESS: u32 = rgb(0x383838);
pub(super) const WELL: u32 = rgb(0x111111);
const RULE: u32 = rgb(0x393939);
const DIVIDER: u32 = rgb(0x292929);
pub(crate) const TEXT: u32 = rgb(0xf5f5f5);
pub(crate) const SUB: u32 = rgb(0xb0b0b0);
const DIM: u32 = rgb(0x818181);
const DIM_MUTED: u32 = rgb(0x696969);
const DISABLED_BG: u32 = rgb(0x171717);
const DISABLED_BORDER: u32 = rgb(0x303030);

pub(super) const ACCENT: u32 = rgb(0xf0f0f0);
const ACCENT_PRESS: u32 = rgb(0xc8c8c8);
const ACCENT_BG: u32 = rgb(0x363636);
const ACCENT_PRESS_BG: u32 = rgb(0x484848);
pub(super) const ACCENT_TEXT: u32 = rgb(0xe8e8e8);

pub(super) const LIVE: u32 = rgb(0x4ec68e);
pub(super) const LIVE_LOCKED: u32 = rgb(0x78b899);
const LIVE_LOCKED_BG: u32 = rgb(0x182620);

pub(super) const DANGER: u32 = rgb(0xff8f85);
pub(super) const DANGER_BG: u32 = rgb(0x3a1b19);
const DANGER_PRESS: u32 = rgb(0x4d2421);

const STOP_FG: u32 = rgb(0xf8f8f8);
const STOP_BG: u32 = rgb(0x343434);
const STOP_PRESS: u32 = rgb(0x454545);

const TRACK: u32 = rgb(0x404040);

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

unsafe fn outlined(dc: HDC, r: RECT, radius: i32, border: u32, face: u32, stroke: i32) {
    rounded(dc, r, radius, border);
    let mut inner = r;
    InflateRect(&mut inner, -stroke, -stroke);
    if inner.right > inner.left && inner.bottom > inner.top {
        rounded(dc, inner, (radius - stroke).max(0), face);
    }
}

unsafe fn focus_ring(dc: HDC, r: RECT, radius: i32, color: u32) {
    let pen = SelectObject(dc, GetStockObject(DC_PEN));
    let brush = SelectObject(dc, GetStockObject(NULL_BRUSH));
    SetDCPenColor(dc, color);
    RoundRect(dc, r.left, r.top, r.right, r.bottom, 2 * radius, 2 * radius);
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

unsafe fn measure_w(dc: HDC, s: &str) -> i32 {
    let mut m = RECT::default();
    DrawTextW(
        dc,
        wide(s).as_ptr(),
        -1,
        &mut m,
        DT_SINGLELINE | DT_NOPREFIX | DT_CALCRECT,
    );
    (m.right - m.left).max(0)
}

unsafe fn poly(dc: HDC, pts: &[POINT], color: u32) {
    let pen = SelectObject(dc, GetStockObject(NULL_PEN));
    let brush = SelectObject(dc, GetStockObject(DC_BRUSH));
    SetDCBrushColor(dc, color);
    Polygon(dc, pts.as_ptr(), pts.len() as i32);
    SelectObject(dc, brush);
    SelectObject(dc, pen);
}

// Crisp geometric 3-bar acoustic tuning monogram.
unsafe fn draw_brand_mark(dc: HDC, cx: i32, cy: i32, unit: i32, color: u32) {
    let u = unit.max(1);
    let w = (u * 3 / 2).max(2);
    let step = w + u.max(2);
    let r = (w / 2).max(1);
    for (offset, h) in [(-1, 4 * u), (0, 7 * u), (1, 5 * u)] {
        rounded(
            dc,
            rect(cx + offset * step - w / 2, cy - h / 2, w, h),
            r,
            color,
        );
    }
}

unsafe fn draw_mic(
    dc: HDC,
    cx: i32,
    cy: i32,
    px: impl Fn(i32) -> i32,
    fg: u32,
    bg: u32,
    muted: bool,
) {
    let stroke = px(1).max(1);
    // Symmetric U-shaped cradle ring
    rounded(dc, rect(cx - px(5), cy - px(2), px(10), px(7)), px(5), fg);
    rounded(
        dc,
        rect(
            cx - px(5) + stroke,
            cy - px(4),
            (px(10) - stroke * 2).max(2),
            px(8),
        ),
        px(4),
        bg,
    );
    fill(dc, rect(cx - px(6), cy - px(5), px(12), px(4)), bg);
    // Symmetric capsule
    rounded(dc, rect(cx - px(2), cy - px(7), px(4), px(9)), px(2), fg);
    // Stem + base
    fill(dc, rect(cx - px(1), cy + px(5), px(2).max(1), px(3)), fg);
    rounded(
        dc,
        rect(cx - px(3), cy + px(7), px(6), px(2).max(1)),
        px(1),
        fg,
    );
    if muted {
        let s = px(6);
        let k = stroke.max(2);
        let knock = [
            POINT {
                x: cx - s - k,
                y: cy - s + k,
            },
            POINT {
                x: cx - s + k,
                y: cy - s - k,
            },
            POINT {
                x: cx + s + k,
                y: cy + s - k,
            },
            POINT {
                x: cx + s - k,
                y: cy + s + k,
            },
        ];
        poly(dc, &knock, bg);
        let w = stroke.max(1);
        let slash = [
            POINT {
                x: cx - s,
                y: cy - s + w,
            },
            POINT {
                x: cx - s + w,
                y: cy - s,
            },
            POINT {
                x: cx + s,
                y: cy + s - w,
            },
            POINT {
                x: cx + s - w,
                y: cy + s,
            },
        ];
        poly(dc, &slash, fg);
    }
}

unsafe fn draw_speaker(dc: HDC, cx: i32, cy: i32, px: impl Fn(i32) -> i32, fg: u32) {
    let cone = [
        POINT {
            x: cx - px(6),
            y: cy - px(2),
        },
        POINT {
            x: cx - px(3),
            y: cy - px(2),
        },
        POINT {
            x: cx + px(1),
            y: cy - px(6),
        },
        POINT {
            x: cx + px(1),
            y: cy + px(6),
        },
        POINT {
            x: cx - px(3),
            y: cy + px(2),
        },
        POINT {
            x: cx - px(6),
            y: cy + px(2),
        },
    ];
    poly(dc, &cone, fg);
    let w = px(2).max(1);
    rounded(dc, rect(cx + px(3), cy - px(2), w, px(5)), w / 2, fg);
    rounded(dc, rect(cx + px(6), cy - px(4), w, px(9)), w / 2, fg);
}

unsafe fn draw_screen(
    dc: HDC,
    cx: i32,
    cy: i32,
    px: impl Fn(i32) -> i32,
    fg: u32,
    bg: u32,
    active: bool,
) {
    let stroke = px(1).max(1);
    outlined(
        dc,
        rect(cx - px(7), cy - px(6), px(14), px(10)),
        px(2),
        fg,
        bg,
        stroke,
    );
    fill(dc, rect(cx - px(1), cy + px(4), px(2).max(1), px(2)), fg);
    fill(dc, rect(cx - px(4), cy + px(6), px(8), stroke), fg);
    if active {
        rounded(dc, rect(cx - px(2), cy - px(3), px(4), px(4)), px(1), fg);
    } else {
        let arrow = [
            POINT {
                x: cx,
                y: cy - px(4),
            },
            POINT {
                x: cx + px(3),
                y: cy,
            },
            POINT {
                x: cx + px(1),
                y: cy,
            },
            POINT {
                x: cx + px(1),
                y: cy + px(2),
            },
            POINT {
                x: cx - px(1),
                y: cy + px(2),
            },
            POINT {
                x: cx - px(1),
                y: cy,
            },
            POINT {
                x: cx - px(3),
                y: cy,
            },
        ];
        poly(dc, &arrow, fg);
    }
}

unsafe fn draw_watch(
    dc: HDC,
    cx: i32,
    cy: i32,
    px: impl Fn(i32) -> i32,
    fg: u32,
    bg: u32,
    active: bool,
) {
    let stroke = px(1).max(1);
    outlined(
        dc,
        rect(cx - px(7), cy - px(5), px(14), px(10)),
        px(2),
        fg,
        bg,
        stroke,
    );
    if active {
        rounded(dc, rect(cx - px(2), cy - px(2), px(4), px(4)), px(1), fg);
    } else {
        let play = [
            POINT {
                x: cx - px(2),
                y: cy - px(3),
            },
            POINT {
                x: cx + px(3),
                y: cy,
            },
            POINT {
                x: cx - px(2),
                y: cy + px(3),
            },
        ];
        poly(dc, &play, fg);
    }
}

unsafe fn draw_chat_icon(dc: HDC, cx: i32, cy: i32, px: impl Fn(i32) -> i32, fg: u32, bg: u32) {
    let stroke = px(1).max(1);
    rounded(dc, rect(cx - px(6), cy - px(5), px(12), px(8)), px(2), fg);
    let tail = [
        POINT {
            x: cx - px(4),
            y: cy + px(2),
        },
        POINT {
            x: cx - px(4),
            y: cy + px(6),
        },
        POINT {
            x: cx,
            y: cy + px(2),
        },
    ];
    poly(dc, &tail, fg);
    fill(dc, rect(cx - px(3), cy - px(2), px(6), stroke), bg);
    fill(dc, rect(cx - px(3), cy + px(0), px(4), stroke), bg);
}

unsafe fn draw_headphone(dc: HDC, cx: i32, cy: i32, px: impl Fn(i32) -> i32, fg: u32, bg: u32) {
    let stroke = px(2).max(1);
    rounded(dc, rect(cx - px(6), cy - px(6), px(12), px(10)), px(6), fg);
    rounded(
        dc,
        rect(
            cx - px(6) + stroke,
            cy - px(6) + stroke,
            (px(12) - stroke * 2).max(2),
            px(10),
        ),
        px(4),
        bg,
    );
    fill(dc, rect(cx - px(7), cy + px(1), px(14), px(6)), bg);
    rounded(dc, rect(cx - px(6), cy - px(1), px(3), px(6)), px(1), fg);
    rounded(dc, rect(cx + px(3), cy - px(1), px(3), px(6)), px(1), fg);
}

unsafe fn draw_sliders(dc: HDC, cx: i32, cy: i32, px: impl Fn(i32) -> i32, fg: u32) {
    let h = px(1).max(1);
    fill(dc, rect(cx - px(6), cy - px(3), px(12), h), fg);
    rounded(dc, rect(cx - px(3), cy - px(5), px(3), px(5)), px(1), fg);
    fill(dc, rect(cx - px(6), cy + px(2), px(12), h), fg);
    rounded(dc, rect(cx + px(1), cy + px(0), px(3), px(5)), px(1), fg);
}

unsafe fn draw_shield(dc: HDC, cx: i32, cy: i32, px: impl Fn(i32) -> i32, fg: u32, bg: u32) {
    let pts = |scale: i32| {
        [
            (0, -8),
            (7, -5),
            (6, 2),
            (4, 6),
            (0, 9),
            (-4, 6),
            (-6, 2),
            (-7, -5),
        ]
        .map(|(x, y)| POINT {
            x: cx + px(x * scale) / 9,
            y: cy + px(y * scale) / 9,
        })
    };
    poly(dc, &pts(9), fg);
    poly(dc, &pts(7), bg);
    let d = px(2).max(2);
    let diamond = [
        POINT { x: cx, y: cy - d },
        POINT { x: cx + d, y: cy },
        POINT { x: cx, y: cy + d },
        POINT { x: cx - d, y: cy },
    ];
    poly(dc, &diamond, fg);
}

#[derive(Clone, Copy)]
enum Chevron {
    Down,
    Left,
}

unsafe fn draw_chevron(dc: HDC, cx: i32, cy: i32, px: impl Fn(i32) -> i32, fg: u32, dir: Chevron) {
    let t = px(1).max(1);
    let pts = match dir {
        Chevron::Down => [
            POINT {
                x: cx - px(4),
                y: cy - px(2),
            },
            POINT {
                x: cx,
                y: cy + px(2),
            },
            POINT {
                x: cx + px(4),
                y: cy - px(2),
            },
            POINT {
                x: cx + px(4),
                y: cy - px(2) + t + 1,
            },
            POINT {
                x: cx,
                y: cy + px(2) + t + 1,
            },
            POINT {
                x: cx - px(4),
                y: cy - px(2) + t + 1,
            },
        ],
        Chevron::Left => [
            POINT {
                x: cx + px(2),
                y: cy - px(4),
            },
            POINT {
                x: cx - px(2),
                y: cy,
            },
            POINT {
                x: cx + px(2),
                y: cy + px(4),
            },
            POINT {
                x: cx + px(2) + t + 1,
                y: cy + px(4),
            },
            POINT {
                x: cx - px(2) + t + 1,
                y: cy,
            },
            POINT {
                x: cx + px(2) + t + 1,
                y: cy - px(4),
            },
        ],
    };
    poly(dc, &pts, fg);
}

unsafe fn draw_join_mark(
    dc: HDC,
    cx: i32,
    cy: i32,
    px: impl Fn(i32) -> i32,
    fg: u32,
    leaving: bool,
) {
    let stroke = px(2).max(1);
    if leaving {
        // Exit bracket + rightward arrow
        fill(dc, rect(cx - px(5), cy - px(5), stroke, px(10)), fg);
        fill(dc, rect(cx - px(5), cy - px(5), px(5), stroke), fg);
        fill(dc, rect(cx - px(5), cy + px(5) - stroke, px(5), stroke), fg);
        fill(dc, rect(cx - px(1), cy - stroke / 2, px(4), stroke), fg);
        let head = [
            POINT {
                x: cx + px(2),
                y: cy - px(3),
            },
            POINT {
                x: cx + px(6),
                y: cy,
            },
            POINT {
                x: cx + px(2),
                y: cy + px(3),
            },
        ];
        poly(dc, &head, fg);
    } else {
        // Live acoustic play / enter chevron
        let tri = [
            POINT {
                x: cx - px(4),
                y: cy - px(5),
            },
            POINT {
                x: cx + px(5),
                y: cy,
            },
            POINT {
                x: cx - px(4),
                y: cy + px(5),
            },
        ];
        poly(dc, &tri, fg);
    }
}

unsafe fn draw_toggle(dc: HDC, r: RECT, px: impl Fn(i32) -> i32, on: bool, disabled: bool) {
    let w = px(32);
    let h = px(18);
    let x = r.right - px(12) - w;
    let y = (r.top + r.bottom - h) / 2;
    let track_bg = if disabled {
        DISABLED_BORDER
    } else if on {
        LIVE
    } else {
        TRACK
    };
    rounded(dc, rect(x, y, w, h), h / 2, track_bg);
    let pad = px(2).max(2);
    let knob = h - pad * 2;
    let kx = if on { x + w - pad - knob } else { x + pad };
    let knob_fg = if disabled {
        DIM
    } else if on {
        SHELL
    } else {
        SUB
    };
    rounded(dc, rect(kx, y + pad, knob, knob), knob / 2, knob_fg);
}

pub(crate) unsafe fn caption(win: HWND) {
    for (attr, v) in [
        (DWMWA_USE_IMMERSIVE_DARK_MODE, 1u32),
        (DWMWA_CAPTION_COLOR, SHELL),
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
    let stroke = px(1).max(1);
    let visible = |id| {
        let c = GetDlgItem(win, id);
        !c.is_null() && GetWindowLongW(c, GWL_STYLE) as u32 & WS_VISIBLE != 0
    };

    let console_w = px(CONSOLE_W).min(area.right);
    let work_x = px(WORK_X).min(area.right);
    let header_h = px(HEADER_H);
    let footer_y = px(FOOTER_Y);
    let audio = visible(MIC as i32);

    // Left fixed voice console (or login brand panel) in SHELL.
    fill(dc, rect(0, 0, console_w, area.bottom), SHELL);
    fill(dc, rect(console_w, 0, stroke, area.bottom), RULE);

    // Right workspace + chat shared top header & bottom status strip in SHELL.
    if area.right > work_x {
        fill(dc, rect(work_x, 0, area.right - work_x, header_h), SHELL);
        fill(
            dc,
            rect(work_x, header_h, area.right - work_x, stroke),
            RULE,
        );
        fill(
            dc,
            rect(
                work_x,
                footer_y,
                area.right - work_x,
                area.bottom - footer_y,
            ),
            SHELL,
        );
        fill(
            dc,
            rect(work_x, footer_y, area.right - work_x, stroke),
            RULE,
        );
    }

    if visible(JOIN as i32) {
        // Draw in the gaps, so no child button owns a separator.
        let line = |y| fill(dc, rect(px(8), px(y), px(CONSOLE_W - 16), stroke), RULE);
        if visible(SHARE as i32) {
            line(61);
            if visible(WATCH as i32) {
                line(115);
            }
            line(169);
        }
        // Frame the empty space between chat and the bottom tools.
        line(223);
        if visible(SHIELD as i32) {
            line(277);
        }
        line(331);
    }
    // Chat drawer right extension.
    if visible(chat::HISTORY as i32) {
        let cx = area.right - px(CHAT_W);
        let cw = area.right - cx - stroke;
        fill(dc, rect(cx, 0, stroke, area.bottom), RULE);
        // Compose dock + status footer unified in SHELL.
        fill(
            dc,
            rect(cx + stroke, px(310), cw, area.bottom - px(310)),
            SHELL,
        );
        fill(dc, rect(cx + stroke, px(310), cw, stroke), RULE);
        fill(
            dc,
            rect(cx + px(15), footer_y, (cw - px(30)).max(0), stroke),
            DIVIDER,
        );
        // Recessed history well border.
        outlined(
            dc,
            rect(cx + px(14), px(56), (cw - px(28)).max(0), px(246)),
            px(4),
            RULE,
            WELL,
            stroke,
        );
    }

    let wx = px(WORK_INNER_X);
    let ww = px(if audio { AUDIO_INNER_W } else { WORK_INNER_W });

    // Right workspace page-specific structural chrome.
    if audio {
        // Audio settings page
        fill(dc, rect(wx, px(173), ww, stroke), RULE);
        fill(
            dc,
            rect(wx + px(68), px(181), px(AUDIO_INNER_W - 68), px(30)),
            WELL,
        );
        fill(dc, rect(wx, px(251), ww, stroke), RULE);
    } else if visible(7) {
        // Channel roster structural rules
        fill(dc, rect(wx, px(82), ww, stroke), DIVIDER);
        if visible(PEER_SLIDER as i32) {
            let bar = GetDlgItem(win, PEER_SLIDER as i32);
            let mut br = RECT::default();
            if GetWindowRect(bar, &mut br) != 0 {
                let mut tl = POINT {
                    x: br.left,
                    y: br.top,
                };
                let mut rb = POINT {
                    x: br.right,
                    y: br.bottom,
                };
                ScreenToClient(win, &mut tl);
                ScreenToClient(win, &mut rb);
                fill(
                    dc,
                    rect(wx, tl.y - stroke, ww, (rb.y - tl.y) + stroke * 2),
                    WELL,
                );
            }
        } else if visible(BASE as i32) {
            let font = SelectObject(dc, SendMessageW(GetDlgItem(win, 3), WM_GETFONT, 0, 0) as _);
            label(
                dc,
                rect(wx, px(332), ww, px(20)),
                "右键调音量，点麦克风静音或恢复",
                SUB,
                DT_LEFT,
            );
            SelectObject(dc, font);
        }
    } else if visible(22) {
        // Login / Register input wells aligned to actual native edit rects.
        for id in [21, 22, 23] {
            if !visible(id) {
                continue;
            }
            let edit = GetDlgItem(win, id);
            let mut er = RECT::default();
            if GetWindowRect(edit, &mut er) == 0 {
                continue;
            }
            let mut tl = POINT {
                x: er.left,
                y: er.top,
            };
            let mut rb = POINT {
                x: er.right,
                y: er.bottom,
            };
            ScreenToClient(win, &mut tl);
            ScreenToClient(win, &mut rb);
            let well = RECT {
                left: tl.x - px(6),
                top: tl.y - px(7),
                right: rb.x + px(6),
                bottom: rb.y + px(7),
            };
            outlined(
                dc,
                well,
                px(4),
                if GetFocus() == edit { ACCENT } else { RULE },
                WELL,
                stroke,
            );
        }
    }
}

pub(super) unsafe fn edit_background(win: HWND, dc: HDC) {
    let mut area = RECT::default();
    GetClientRect(win, &mut area);
    fill(dc, area, BG);
    let dpi = crate::compat::dpi(win);
    let px = |n| n * dpi / 96;
    let stroke = px(1).max(1);
    let rows = if GetDlgItem(win, 101).is_null() { 1 } else { 4 };
    for i in 0..rows {
        let y = 18 + i * 40;
        let focused = GetFocus() == GetDlgItem(win, 100 + i);
        outlined(
            dc,
            rect(px(240), px(y), px(200), px(32)),
            px(4),
            if focused { ACCENT } else { RULE },
            WELL,
            stroke,
        );
    }
    fill(
        dc,
        rect(
            0,
            px(24 + 40 * rows),
            area.right,
            area.bottom - px(24 + 40 * rows),
        ),
        SHELL,
    );
    fill(dc, rect(0, px(24 + 40 * rows), area.right, stroke), RULE);
}

pub(crate) unsafe fn close_background(win: HWND, dc: HDC) {
    let mut area = RECT::default();
    GetClientRect(win, &mut area);
    fill(dc, area, BG);
    let dpi = crate::compat::dpi(win);
    let px = |n| n * dpi / 96;
    let stroke = px(1).max(1);
    outlined(
        dc,
        rect(px(20), px(20), px(36), px(36)),
        px(6),
        RULE,
        WELL,
        stroke,
    );
    draw_brand_mark(dc, px(38), px(38), px(2), ACCENT);
    fill(dc, rect(0, px(94), area.right, area.bottom - px(94)), SHELL);
    fill(dc, rect(0, px(94), area.right, stroke), RULE);
}

// Keep the native popup's capture, keyboard navigation and cancellation.
// Menu entries own their text. Item data is only the anchor control ID.
pub(super) unsafe fn choices(
    parent: HWND,
    id: usize,
    items: &[String],
    selected: usize,
) -> Option<usize> {
    let menu = CreatePopupMenu();
    if menu.is_null() {
        return None;
    }
    let brush = CreateSolidBrush(SURFACE);
    let style = MENUINFO {
        cbSize: size_of::<MENUINFO>() as _,
        fMask: MIM_BACKGROUND | MIM_STYLE,
        dwStyle: MNS_NOCHECK,
        hbrBack: brush,
        ..Default::default()
    };
    SetMenuInfo(menu, &style);
    for (i, text) in items.iter().enumerate() {
        let mut caption = wide(text);
        let entry = MENUITEMINFOW {
            cbSize: size_of::<MENUITEMINFOW>() as _,
            fMask: MIIM_DATA | MIIM_FTYPE | MIIM_STRING | MIIM_ID | MIIM_STATE,
            fType: MFT_OWNERDRAW,
            fState: if i == selected {
                MFS_CHECKED
            } else {
                MFS_UNCHECKED
            },
            wID: i as u32 + 1,
            dwItemData: id,
            dwTypeData: caption.as_mut_ptr(),
            ..Default::default()
        };
        InsertMenuItemW(menu, i as u32, 1, &entry);
    }
    let mut r = RECT::default();
    GetWindowRect(GetDlgItem(parent, id as i32), &mut r);
    let gap = 3 * crate::compat::dpi(parent) / 96;
    let cmd = TrackPopupMenu(
        menu,
        TPM_RETURNCMD,
        r.left,
        r.bottom + gap,
        0,
        parent,
        null(),
    );
    DestroyMenu(menu);
    DeleteObject(brush);
    (cmd as usize).checked_sub(1).filter(|i| *i < items.len())
}

pub(super) unsafe fn measure_choice(
    win: HWND,
    m: &mut windows_sys::Win32::UI::Controls::MEASUREITEMSTRUCT,
) {
    let mut r = RECT::default();
    GetClientRect(GetDlgItem(win, m.itemData as i32), &mut r);
    let dpi = crate::compat::dpi(win);
    let width = if matches!(m.itemData, WATCH | SHARE) {
        240 * dpi / 96
    } else {
        r.right
    };
    // The native popup adds its own gutter and outer edge.
    m.itemWidth = (width - (18 * dpi + 48) / 96).max(1) as u32;
    m.itemHeight = (32 * dpi / 96) as u32;
}

pub(super) unsafe fn choice(win: HWND, d: &DRAWITEMSTRUCT) {
    use windows_sys::Win32::UI::Controls::ODS_CHECKED;
    let dc = d.hDC;
    let r = d.rcItem;
    let dpi = crate::compat::dpi(win);
    let px = |v| v * dpi / 96;
    let checked = d.itemState & ODS_CHECKED != 0;
    let hot = d.itemState & ODS_SELECTED != 0;
    fill(dc, r, if hot { SURFACE_PRESS } else { SURFACE });
    let mut buf = [0u16; 512];
    let mut data = MENUITEMINFOW {
        cbSize: size_of::<MENUITEMINFOW>() as _,
        fMask: MIIM_STRING,
        dwTypeData: buf.as_mut_ptr(),
        cch: buf.len() as _,
        ..Default::default()
    };
    if GetMenuItemInfoW(d.hwndItem as HMENU, d.itemID, 0, &mut data) == 0 {
        return;
    }
    let name = String::from_utf16_lossy(&buf[..data.cch as usize]);
    let anchor = GetDlgItem(win, d.itemData as i32);
    let font = SelectObject(dc, SendMessageW(anchor, WM_GETFONT, 0, 0) as _);
    if checked {
        let x = r.left + px(14);
        let y = (r.top + r.bottom) / 2;
        poly(
            dc,
            &[(-6, 0), (-4, -2), (-1, 1), (5, -5), (6, -3), (-1, 4)].map(|(i, j)| POINT {
                x: x + px(i),
                y: y + px(j),
            }),
            LIVE,
        );
    }
    let mut line = r;
    line.left += px(28);
    line.right -= px(10);
    let mut title = name.as_str();
    if d.itemData == CHANNEL {
        if let Some((channel, occupancy)) = name.rsplit_once("   ") {
            title = channel;
            label(dc, line, occupancy, SUB, DT_RIGHT);
            line.right -= measure_w(dc, occupancy) + px(10);
        }
    }
    label(
        dc,
        line,
        title,
        if checked || hot { TEXT } else { ACCENT_TEXT },
        DT_LEFT,
    );
    SelectObject(dc, font);
}

pub(crate) unsafe fn button(d: &DRAWITEMSTRUCT) {
    let dc = d.hDC;
    let s = text(d.hwndItem);
    let id = d.CtlID as usize;
    let r = d.rcItem;
    let dpi = crate::compat::dpi(d.hwndItem);
    let px = |v| v * dpi / 96;
    let stroke = px(1).max(1);

    if id == MUTE || (PEER_MUTE..COUNT).contains(&id) {
        let off = s == "取消成员静音" || s == "解除闭麦";
        let pressed = d.itemState & ODS_SELECTED != 0;
        let focused = d.itemState & ODS_FOCUS != 0 && d.itemState & ODS_NOFOCUSRECT == 0;
        let (face, fg) = if d.itemState & ODS_DISABLED != 0 {
            (BG, DIM)
        } else if off {
            (if pressed { DANGER_PRESS } else { BG }, DANGER)
        } else {
            (
                if pressed { SURFACE_PRESS } else { BG },
                if id == MUTE { LIVE } else { TEXT },
            )
        };
        fill(dc, r, face);
        if focused {
            let mut fr = r;
            InflateRect(&mut fr, -px(2), -px(2));
            focus_ring(dc, fr, px(2), ACCENT);
        }
        draw_mic(
            dc,
            (r.left + r.right) / 2,
            (r.top + r.bottom) / 2,
            px,
            fg,
            face,
            off,
        );
        return;
    }

    let is_segment = matches!(id, OFF | MANUAL);
    let bg = if is_segment {
        WELL
    } else if matches!(
        id,
        UPDATE
            | SHIELD
            | GEAR
            | LOGOUT
            | REGISTER
            | CHANNEL
            | DISPLAY_ID
            | SYSTEM_CHECK
            | SHARE
            | WATCH
            | CHAT
            | MONITOR
            | JOIN
            | MUTE
            | chat::OLDER
            | chat::LATEST
            | chat::COMPOSE
            | chat::SEND
    ) || matches!(id as i32, IDCANCEL | IDOK | IDYES | IDNO)
    {
        SHELL
    } else {
        BG
    };

    let selected = s.starts_with('●');
    let disabled = d.itemState & ODS_DISABLED != 0;
    let rail = matches!(id, JOIN | SHARE | WATCH | CHAT | SHIELD | GEAR | UPDATE);
    let (mut face, fg) = if rail {
        let ink = match id {
            _ if disabled => DIM,
            JOIN if s == "退出频道" => DANGER,
            SHARE if matches!(s.as_str(), "停止共享" | "停止测试") => LIVE,
            _ if d.itemState & ODS_SELECTED != 0 => SUB,
            _ => TEXT,
        };
        (SHELL, ink)
    } else if disabled && selected {
        (LIVE_LOCKED_BG, LIVE_LOCKED)
    } else if disabled {
        if is_segment {
            (bg, DIM_MUTED)
        } else {
            (DISABLED_BG, DIM)
        }
    } else if id == chat::COMPOSE {
        (WELL, SUB)
    } else if matches!(s.as_str(), "停止监听") {
        (STOP_BG, STOP_FG)
    } else if matches!(
        s.as_str(),
        "封禁" | "删除频道" | "撤销邀请码" | "转让服主" | "关闭应用"
    ) {
        (DANGER_BG, DANGER)
    } else if matches!(id, LOGIN | chat::SEND)
        || matches!(
            s.as_str(),
            "生成并复制邀请码"
                | "编辑服务器设置"
                | "初始化服务器"
                | "新建频道"
                | "保存"
                | "最小化到托盘"
        )
    {
        (ACCENT, SHELL)
    } else if id == ECHO {
        (SURFACE, TEXT)
    } else if selected || s == "解除封禁" {
        (ACCENT_BG, ACCENT_TEXT)
    } else if is_segment {
        (WELL, SUB)
    } else if id == LOGOUT {
        (SHELL, SUB)
    } else {
        (SURFACE, TEXT)
    };

    let pressed = !disabled && d.itemState & ODS_SELECTED != 0;
    if pressed && !rail {
        face = if fg == SHELL {
            ACCENT_PRESS
        } else if face == ACCENT_BG {
            ACCENT_PRESS_BG
        } else if face == DANGER_BG {
            DANGER_PRESS
        } else if face == STOP_BG {
            STOP_PRESS
        } else {
            SURFACE_PRESS
        };
    }

    // Single flat fill. Presses never move the icon or its label.
    fill(dc, r, face);

    let font = SelectObject(dc, SendMessageW(d.hwndItem, WM_GETFONT, 0, 0) as _);
    let cy = (r.top + r.bottom) / 2;
    let cx = (r.left + r.right) / 2;

    if rail {
        let iy = r.top + px(14);
        let title = match id {
            JOIN => {
                let leaving = s == "退出频道";
                draw_join_mark(dc, cx, iy, px, fg, leaving);
                if leaving {
                    "退出"
                } else {
                    "进入"
                }
            }
            SHARE => {
                let active = matches!(s.as_str(), "停止共享" | "停止测试");
                draw_screen(dc, cx, iy, px, fg, face, active);
                if active {
                    "停止"
                } else if s == "本机测试" {
                    "测试"
                } else {
                    "共享"
                }
            }
            WATCH => {
                let active = s == "停止观看";
                draw_watch(dc, cx, iy, px, fg, face, active);
                if active {
                    "停止"
                } else if s.starts_with("切换") {
                    "切换"
                } else {
                    "观看"
                }
            }
            SHIELD => {
                draw_shield(dc, cx, iy, px, fg, face);
                "管理"
            }
            GEAR => {
                if s == "返回" {
                    draw_chevron(dc, cx, iy, px, fg, Chevron::Left);
                    "返回"
                } else {
                    draw_sliders(dc, cx, iy, px, fg);
                    "音频"
                }
            }
            UPDATE => {
                draw_chevron(dc, cx, iy, px, fg, Chevron::Down);
                fill(dc, rect(cx - px(6), iy + px(6), px(12), stroke), fg);
                "更新"
            }
            _ => {
                if let Some(n) = s
                    .strip_prefix("文字聊天  (")
                    .and_then(|n| n.strip_suffix(')'))
                {
                    let n = if n.len() > 2 { "99+" } else { n };
                    let w = (measure_w(dc, n) + px(8)).max(px(18));
                    let badge = rect(cx - w / 2, iy - px(9), w, px(18));
                    rounded(dc, badge, px(9), ACCENT);
                    label(dc, badge, n, SHELL, DT_CENTER);
                } else {
                    draw_chat_icon(dc, cx, iy, px, fg, face);
                }
                if s == "收起聊天" {
                    "收起"
                } else {
                    "聊天"
                }
            }
        };
        label(
            dc,
            rect(r.left, r.top + px(23), r.right - r.left, px(21)),
            title,
            fg,
            DT_CENTER,
        );
    } else if id == ECHO {
        let on = selected;
        label(
            dc,
            rect(
                r.left + px(14),
                r.top,
                r.right - r.left - px(64),
                r.bottom - r.top,
            ),
            "系统回声消除",
            fg,
            DT_LEFT,
        );
        draw_toggle(dc, r, px, on, disabled);
    } else if matches!(id, MIC | SPEAKER) {
        let clean = s.trim_start_matches("▾  ");
        let (kind, dev) = clean.split_once("  ·  ").unwrap_or((clean, ""));
        if id == MIC {
            draw_mic(dc, r.left + px(16), cy, px, SUB, face, false);
        } else {
            draw_speaker(dc, r.left + px(16), cy, px, SUB);
        }
        let kind_w = measure_w(dc, kind);
        label(
            dc,
            rect(r.left + px(30), r.top, kind_w + px(4), r.bottom - r.top),
            kind,
            SUB,
            DT_LEFT,
        );
        if !dev.is_empty() {
            let dev_x = r.left + px(38) + kind_w;
            label(
                dc,
                rect(
                    dev_x,
                    r.top,
                    (r.right - px(30) - dev_x).max(0),
                    r.bottom - r.top,
                ),
                dev,
                fg,
                DT_LEFT,
            );
        }
        draw_chevron(dc, r.right - px(16), cy, px, SUB, Chevron::Down);
    } else if id == CHANNEL {
        let clean = s.trim_end_matches("  ▾");
        label(
            dc,
            rect(
                r.left + px(12),
                r.top,
                r.right - r.left - px(34),
                r.bottom - r.top,
            ),
            clean,
            fg,
            DT_LEFT,
        );
        draw_chevron(dc, r.right - px(16), cy, px, SUB, Chevron::Down);
    } else if id == MONITOR {
        let caption = if s == "停止监听" {
            "停止"
        } else {
            "监听"
        };
        let tw = measure_w(dc, caption);
        let gap = px(5);
        let icon_w = px(12);
        let start_x = cx - (icon_w + gap + tw) / 2;
        draw_headphone(dc, start_x + icon_w / 2, cy, px, fg, face);
        label(
            dc,
            rect(start_x + icon_w + gap, r.top, tw + px(4), r.bottom - r.top),
            caption,
            fg,
            DT_LEFT,
        );
    } else if id == chat::COMPOSE {
        label(
            dc,
            rect(
                r.left + px(10),
                r.top,
                r.right - r.left - px(18),
                r.bottom - r.top,
            ),
            &s,
            fg,
            DT_LEFT,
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
        let mut fr = r;
        InflateRect(&mut fr, -px(2), -px(2));
        if fr.right > fr.left && fr.bottom > fr.top {
            let ring = if fg == SHELL { SHELL } else { ACCENT };
            focus_ring(dc, fr, px(2), ring);
        }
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
    if matches!(n.hdr.idFrom, ROSTER_SCROLL | chat::SCROLL) {
        // Keep native mouse capture and keyboard handling. Only paint the thumb.
        fill(
            dc,
            r,
            if n.hdr.idFrom == chat::SCROLL {
                WELL
            } else {
                BG
            },
        );
        let width = (r.right / 2).max(2);
        // The native thumb rectangle can lag a range change until the next drag.
        let last =
            SendMessageW(win, windows_sys::Win32::UI::Controls::TBM_GETRANGEMAX, 0, 0).max(1);
        let pos = SendMessageW(win, TBM_GETPOS, 0, 0).clamp(0, last);
        let height = (r.right * 3 / 2).min(r.bottom);
        let top = ((r.bottom - height) as isize * pos / last) as i32;
        let ink = if GetFocus() == win {
            DIM
        } else {
            rgb(0x5c5c5c)
        };
        rounded(
            dc,
            rect((r.right - width) / 2, top, width, height),
            width / 2,
            ink,
        );
        return CDRF_SKIPDEFAULT as _;
    }
    if thumb.right <= thumb.left {
        return 0;
    }
    let x = (thumb.left + thumb.right) / 2;
    let y = r.bottom / 2;
    let radius = (r.bottom / 4).min(x).min(r.right - x).max(1);
    let h = (r.bottom / 14).max(1);
    let pad = (thumb.right - thumb.left) / 2;
    fill(dc, r, if n.hdr.idFrom >= BASE { WELL } else { BG });
    rounded(dc, rect(pad, y - h, r.right - 2 * pad, h * 2), h, TRACK);
    let enabled = IsWindowEnabled(win) != 0;
    if enabled && x > pad {
        rounded(dc, rect(pad, y - h, x - pad, h * 2), h, ACCENT);
    }
    let focused = GetFocus() == win;
    rounded(
        dc,
        rect(x - radius, y - radius, 2 * radius, 2 * radius),
        radius,
        if !enabled {
            DIM
        } else if focused {
            ACCENT
        } else {
            TEXT
        },
    );
    if enabled && radius >= 4 {
        let dot = (radius / 3).max(1);
        rounded(dc, rect(x - dot, y - dot, 2 * dot, 2 * dot), dot, SHELL);
    }
    CDRF_SKIPDEFAULT as _
}

// Compose the background, bars and digits together, including when the
// reading shrinks or clears. No persistent bitmap or refresh timer.
unsafe fn draw_latency(target: HDC, area: RECT, s: &str, dpi: i32) {
    let px = |n| n * dpi / 96;
    let mid = area.bottom / 2;
    let draw = |dc: HDC| {
        let mut r = area;
        fill(dc, r, SHELL);
        if !s.is_empty() {
            let text_w = measure_w(dc, s).min(r.right - px(24)).max(0);
            let bars_x = (r.right - text_w - px(24)).max(0);
            for i in 0..4 {
                let h = px(3 + 3 * i);
                rounded(
                    dc,
                    rect(bars_x + px(i * 4), mid + px(6) - h, px(2).max(2), h),
                    px(1),
                    LIVE,
                );
            }
            r.left = bars_x + px(18);
            label(dc, r, s, LIVE, DT_RIGHT);
        }
    };
    let buffer = CreateCompatibleDC(target);
    let mut copied = false;
    if !buffer.is_null() {
        let bitmap = CreateCompatibleBitmap(target, area.right, area.bottom);
        if !bitmap.is_null() {
            let old = SelectObject(buffer, bitmap);
            if !old.is_null() {
                SelectObject(buffer, GetCurrentObject(target, OBJ_FONT as u32));
                draw(buffer);
                copied = BitBlt(target, 0, 0, area.right, area.bottom, buffer, 0, 0, SRCCOPY) != 0;
                SelectObject(buffer, old);
            }
            DeleteObject(bitmap);
        }
        DeleteDC(buffer);
    }
    if !copied {
        draw(target);
    }
}

/// Only the top-right latency reading (control 9) bypasses STATIC's own
/// WM_SETTEXT handling. It changes several times a second.
fn defers_text_paint(id: usize) -> bool {
    id == 9
}

#[test]
fn only_latency_defers_text_paint() {
    assert!(defers_text_paint(9));
    for id in [1, 24, BASE, PEER_SLIDER - 1] {
        assert!(!defers_text_paint(id), "control {id}");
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
    if (BASE..PEER_SLIDER).contains(&id) && matches!(msg, WM_RBUTTONUP | WM_CONTEXTMENU) {
        PostMessageW(
            GetParent(win),
            MEMBER_MENU,
            id,
            GetWindowLongPtrW(win, GWLP_USERDATA),
        );
        return 0;
    }
    let mut ps = PAINTSTRUCT::default();
    let dc = match msg {
        WM_ERASEBKGND => return 1,
        WM_SETTEXT if !defers_text_paint(id) => return DefSubclassProc(win, msg, w, l),
        WM_SETTEXT | WM_UPDATEUISTATE => {
            // STATIC can draw plain system text synchronously on a new reading
            // or Alt. Keep the accessible text, but use only our custom paint.
            let result = DefWindowProcW(win, msg, w, l);
            InvalidateRect(win, null(), 0);
            return result;
        }
        WM_PRINTCLIENT if w != 0 => w as HDC,
        WM_PAINT => BeginPaint(win, &mut ps),
        _ => return DefSubclassProc(win, msg, w, l),
    };
    let saved = SaveDC(dc);
    let mut r = RECT::default();
    GetClientRect(win, &mut r);
    let dpi = crate::compat::dpi(win);
    let px = |n| n * dpi / 96;
    let stroke = px(1).max(1);
    let font = SelectObject(dc, SendMessageW(win, WM_GETFONT, 0, 0) as _);
    let s = text(win);
    let mid = r.bottom / 2;
    if id != 9 {
        fill(dc, r, if id == 1 { SHELL } else { BG });
    }
    match id {
        1 => draw_brand_mark(dc, r.right / 2, mid, px(4), ACCENT),
        9 => draw_latency(dc, r, &s, dpi),
        _ => {
            if let Some((raw_name, state)) = s.rsplit_once("  ·  ") {
                let muted = state == "闭麦";
                let color = if muted { DANGER } else { LIVE };
                // Status dot centered at px(12) for clean alignment and Alt-key repaint tests.
                rounded(dc, rect(px(8), mid - px(4), px(8), px(8)), px(4), color);
                if muted {
                    fill(dc, rect(px(10), mid - stroke / 2, px(4), stroke), BG);
                }
                let (name, is_live) = if let Some(clean) = raw_name.strip_suffix("（直播中）")
                {
                    (clean.to_owned(), true)
                } else if raw_name.contains("（直播中）") {
                    (raw_name.replace("（直播中）", ""), true)
                } else {
                    (raw_name.to_owned(), false)
                };
                // The crossed-out mic indicates local mute. Keep the full label for accessibility.
                let name = name.strip_suffix("（已静音）").unwrap_or(&name);
                let right_reserve = if is_live { px(90) } else { px(40) };
                label(
                    dc,
                    rect(
                        px(24),
                        0,
                        (r.right - px(24) - right_reserve).max(0),
                        r.bottom,
                    ),
                    name,
                    TEXT,
                    DT_LEFT,
                );
                if data != 0 {
                    SelectObject(dc, data as _);
                }
                if is_live {
                    let red = rgb(0xff635e);
                    rounded(
                        dc,
                        rect(r.right - px(82), mid - px(3), px(6), px(6)),
                        px(3),
                        red,
                    );
                    label(
                        dc,
                        rect(r.right - px(72), 0, px(34), r.bottom),
                        "直播",
                        red,
                        DT_LEFT,
                    );
                }
                label(
                    dc,
                    rect(r.right - px(36), 0, px(32), r.bottom),
                    state,
                    color,
                    DT_RIGHT,
                );
                // Crisp horizontal row divider
                fill(dc, rect(0, r.bottom - stroke, r.right, stroke), DIVIDER);
            } else if r.bottom >= px(96) {
                draw_brand_mark(dc, r.right / 2, mid - px(24), px(3), ACCENT);
                label(
                    dc,
                    rect(px(16), mid + px(6), r.right - px(32), px(24)),
                    &s,
                    TEXT,
                    DT_CENTER,
                );
                if data != 0 {
                    SelectObject(dc, data as _);
                }
                label(
                    dc,
                    rect(px(16), mid + px(30), r.right - px(32), px(20)),
                    "点击左侧「进入」加入语音频道",
                    SUB,
                    DT_CENTER,
                );
            } else {
                rounded(dc, rect(px(8), mid - px(4), px(8), px(8)), px(4), LIVE);
                label(
                    dc,
                    rect(px(24), 0, (r.right - px(28)).max(0), r.bottom),
                    &s,
                    TEXT,
                    DT_LEFT,
                );
                fill(dc, rect(0, r.bottom - stroke, r.right, stroke), DIVIDER);
            }
        }
    }
    SelectObject(dc, font);
    RestoreDC(dc, saved);
    if msg == WM_PAINT {
        EndPaint(win, &ps);
    }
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
        for (id, width, height) in [(PEER_SLIDER, 248, 28), (INPUT, 214, 28)] {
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
            SetFocus(child);
            SendMessageW(child, TBM_SETRANGEMAX, 1, 200);
            UpdateWindow(child);
            for pos in [200, 0, 175, 25, 200, 0] {
                // Set the real thumb position but leave the center in the
                // previous color, as if only the two ends were repainted.
                SendMessageW(child, TBM_SETPOS, 1, pos);
                UpdateWindow(child);
                let dc = GetDC(child);
                let bg = if id == PEER_SLIDER { WELL } else { BG };
                assert!(
                    (0..width).all(|x| GetPixel(dc, x, 0) == bg),
                    "unexpected slider focus border"
                );
                let old = if pos > 100 { TRACK } else { ACCENT };
                fill(dc, rect(width / 4, height / 2, width / 2, 1), old);
                ReleaseDC(child, dc);
                ValidateRect(child, null());
                InvalidateRect(child, &rect(0, 0, 16, height), 0);
                InvalidateRect(child, &rect(width - 16, 0, 16, height), 0);
                SendMessageW(parent, WM_HSCROLL, TB_THUMBTRACK as usize, child as isize);
                UpdateWindow(child);
                let dc = GetDC(child);
                let expected = if pos > 100 { ACCENT } else { TRACK };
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

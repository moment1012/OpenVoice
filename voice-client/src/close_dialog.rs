use crate::{settings::Close, ui::paint, wide};
use std::ptr::{null, null_mut};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::LibraryLoader::GetModuleHandleW,
    UI::{Controls::DRAWITEMSTRUCT, WindowsAndMessaging::*},
};

const DWLP_MSGRESULT: i32 = 0;
const LINE_PRIMARY: i32 = 10;
const LINE_HINT: i32 = 11;

// Empty standard dialog template followed by zero menu, class and title.
#[repr(C, align(4))]
struct Template {
    header: DLGTEMPLATE,
    empty: [u16; 3],
}
pub unsafe fn choose(parent: HWND, font: WPARAM) -> Option<Close> {
    let template = Template {
        header: DLGTEMPLATE {
            style: WS_CAPTION
                | WS_POPUP
                | WS_SYSMENU
                | WS_CLIPCHILDREN
                | (DS_MODALFRAME | DS_CENTER) as u32,
            dwExtendedStyle: 0,
            cdit: 0,
            x: 0,
            y: 0,
            cx: 220,
            cy: 90,
        },
        empty: [0; 3],
    };
    match DialogBoxIndirectParamW(
        GetModuleHandleW(null()),
        &template.header,
        parent,
        Some(dialog),
        font as isize,
    ) {
        6 => Some(Close::Tray),
        7 => Some(Close::Exit),
        _ => None,
    }
}
unsafe extern "system" fn dialog(win: HWND, msg: u32, w: WPARAM, l: LPARAM) -> isize {
    match msg {
        WM_INITDIALOG => {
            paint::caption(win);
            SetWindowTextW(win, wide("关闭窗口时").as_ptr());
            let dpi = crate::compat::dpi(win);
            let px = |n: i32| n * dpi / 96;
            let mut r = RECT {
                left: 0,
                top: 0,
                right: px(424),
                bottom: px(154),
            };
            AdjustWindowRectEx(
                &mut r,
                GetWindowLongW(win, GWL_STYLE) as u32,
                0,
                GetWindowLongW(win, GWL_EXSTYLE) as u32,
            );
            let (width, height) = (r.right - r.left, r.bottom - r.top);
            let mut p = RECT::default();
            GetWindowRect(GetParent(win), &mut p);
            SetWindowPos(
                win,
                null_mut(),
                (p.left + p.right - width) / 2,
                (p.top + p.bottom - height) / 2,
                width,
                height,
                SWP_NOZORDER,
            );
            let add = |id: i32, s: &str, x: i32, y: i32, width: i32, h: i32| {
                let (class, style) = if matches!(id, LINE_PRIMARY | LINE_HINT) {
                    ("STATIC", 0x80)
                } else {
                    ("BUTTON", WS_TABSTOP | BS_OWNERDRAW as u32)
                };
                let c = CreateWindowExW(
                    0,
                    wide(class).as_ptr(),
                    wide(s).as_ptr(),
                    WS_CHILD | WS_VISIBLE | style,
                    px(x),
                    px(y),
                    px(width),
                    px(h),
                    win,
                    id as _,
                    GetModuleHandleW(null()),
                    null(),
                );
                SendMessageW(c, WM_SETFONT, l as usize, 1);
            };
            add(
                LINE_PRIMARY,
                "最小化到托盘会保持通话和监听，关闭应用会退出频道。",
                68,
                18,
                336,
                40,
            );
            add(
                LINE_HINT,
                "将记住你的选择，可在托盘右键菜单中更改。",
                68,
                60,
                336,
                22,
            );
            add(IDYES, "最小化到托盘", 20, 106, 152, 36);
            add(IDNO, "关闭应用", 182, 106, 118, 36);
            add(IDCANCEL, "取消", 310, 106, 94, 36);
            1
        }
        WM_ERASEBKGND => {
            paint::close_background(win, w as HDC);
            SetWindowLongPtrW(win, DWLP_MSGRESULT, 1);
            1
        }
        WM_DRAWITEM if l != 0 => {
            paint::button(&*(l as *const DRAWITEMSTRUCT));
            1
        }
        WM_CTLCOLORDLG => {
            let dc = w as HDC;
            SetBkColor(dc, paint::BG);
            SetDCBrushColor(dc, paint::BG);
            GetStockObject(DC_BRUSH) as _
        }
        WM_CTLCOLORSTATIC => {
            let dc = w as HDC;
            let id = GetDlgCtrlID(l as HWND);
            SetTextColor(
                dc,
                if id == LINE_PRIMARY {
                    paint::TEXT
                } else {
                    paint::SUB
                },
            );
            SetBkColor(dc, paint::BG);
            SetDCBrushColor(dc, paint::BG);
            GetStockObject(DC_BRUSH) as _
        }
        WM_COMMAND if matches!((w & 65535) as i32, IDYES | IDNO | IDCANCEL) => {
            EndDialog(win, (w & 65535) as isize);
            1
        }
        WM_CLOSE => {
            EndDialog(win, IDCANCEL as isize);
            1
        }
        _ => 0,
    }
}

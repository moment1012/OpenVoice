use super::*;
use windows_sys::Win32::{Graphics::Gdi::*, System::LibraryLoader::GetModuleHandleW};

#[repr(C, align(4))]
struct Template {
    header: DLGTEMPLATE,
    empty: [u16; 3],
}
struct View {
    body: Vec<u16>,
    flags: u32,
    plan: u32,
    font: HFONT,
    finished: bool,
}
const LINKS: [(u32, &str, &str); 4] = [
    (
        MIC | OUTPUT | LOOPBACK | STOPPED | SERVICE,
        "声音设置",
        "ms-settings:sound",
    ),
    (PRIVACY, "麦克风权限", "ms-settings:privacy-microphone"),
    (MEDIA | DECODE, "可选功能", "ms-settings:optionalfeatures"),
    (
        GPU | ENCODE | CAPTURE | OLD_CAPTURE | OLD_SOUND,
        "系统更新",
        "ms-settings:windowsupdate",
    ),
];
pub(super) fn show(flags: u32, plan: u32, result: &str, finished: bool) -> bool {
    let mut text = format!("{result}{}", report(flags));
    if plan != 0 {
        text.push_str("\n点击一键修复将请求管理员权限");
        if plan & STOPPED != 0 {
            text.push_str("，启动 Windows 音频服务")
        }
        if plan & MEDIA != 0 {
            text.push_str("，通过 Windows 安装媒体功能包（需联网，之后请重启）")
        }
        text.push('。');
    }
    let mut view = View {
        body: wide(&text.replace('\n', "\r\n")),
        flags,
        plan,
        font: null_mut(),
        finished,
    };
    let template = Template {
        header: DLGTEMPLATE {
            style: WS_CAPTION | WS_POPUP | WS_SYSMENU | (DS_MODALFRAME | DS_CENTER) as u32,
            dwExtendedStyle: 0,
            cdit: 0,
            x: 0,
            y: 0,
            cx: 300,
            cy: 150,
        },
        empty: [0; 3],
    };
    unsafe {
        let answer = DialogBoxIndirectParamW(
            GetModuleHandleW(null()),
            &template.header,
            null_mut(),
            Some(dialog),
            std::ptr::from_mut(&mut view) as isize,
        );
        if !view.font.is_null() {
            DeleteObject(view.font);
        }
        answer == IDYES as isize && plan != 0
    }
}

unsafe extern "system" fn dialog(win: HWND, msg: u32, w: WPARAM, l: LPARAM) -> isize {
    match msg {
        WM_INITDIALOG => {
            let v = &mut *(l as *mut View);
            SetWindowTextW(
                win,
                wide(if v.finished {
                    "系统复检结果"
                } else {
                    "系统环境自检"
                })
                .as_ptr(),
            );
            let dpi = crate::compat::dpi(win);
            let px = |n: i32| n * dpi / 96;
            v.font = CreateFontW(
                -px(15),
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                1,
                0,
                0,
                5,
                0,
                windows_sys::w!("Microsoft YaHei UI"),
            );
            let mut bounds = RECT {
                right: px(500),
                bottom: px(314),
                ..Default::default()
            };
            AdjustWindowRectEx(
                &mut bounds,
                GetWindowLongW(win, GWL_STYLE) as u32,
                0,
                GetWindowLongW(win, GWL_EXSTYLE) as u32,
            );
            let (width, height) = (bounds.right - bounds.left, bounds.bottom - bounds.top);
            SetWindowPos(
                win,
                null_mut(),
                (GetSystemMetrics(SM_CXSCREEN) - width) / 2,
                (GetSystemMetrics(SM_CYSCREEN) - height) / 2,
                width,
                height,
                SWP_NOZORDER,
            );
            let add = |id: i32, label: *const u16, x, y, width, height| {
                let (class, style) = if id == 0 {
                    (
                        "EDIT",
                        WS_VSCROLL | (ES_READONLY | ES_MULTILINE | ES_AUTOVSCROLL) as u32,
                    )
                } else {
                    ("BUTTON", WS_TABSTOP)
                };
                let c = CreateWindowExW(
                    0,
                    wide(class).as_ptr(),
                    label,
                    WS_CHILD | WS_VISIBLE | style,
                    px(x),
                    px(y),
                    px(width),
                    px(height),
                    win,
                    id as _,
                    GetModuleHandleW(null()),
                    null(),
                );
                SendMessageW(c, WM_SETFONT, v.font as _, 1);
            };
            add(0, v.body.as_ptr(), 18, 16, 464, 184);
            let mut x = 18;
            for (i, (mask, title, _)) in LINKS.iter().enumerate() {
                if mask & v.flags != 0 {
                    add(100 + i as i32, wide(title).as_ptr(), x, 210, 110, 32);
                    x += 118
                }
            }
            add(
                IDCANCEL,
                wide(if v.finished || v.flags == 0 {
                    "完成"
                } else {
                    "暂时跳过"
                })
                .as_ptr(),
                364,
                260,
                118,
                36,
            );
            if v.plan != 0 {
                add(IDYES, wide("一键修复").as_ptr(), 236, 260, 118, 36);
            }
            1
        }
        WM_COMMAND => {
            let id = (w & 65535) as i32;
            if matches!(id, IDCANCEL | IDYES) {
                EndDialog(win, id as isize);
            } else if let Some((_, _, uri)) = LINKS.get((id - 100) as usize) {
                if ShellExecuteW(
                    win,
                    windows_sys::w!("open"),
                    wide(uri).as_ptr(),
                    null(),
                    null(),
                    SW_SHOWNORMAL,
                ) as isize
                    <= 32
                {
                    MessageBoxW(
                        win,
                        wide("无法打开设置，请从 Windows 设置手动进入对应页面。").as_ptr(),
                        wide("系统自检").as_ptr(),
                        MB_OK,
                    );
                }
            }
            1
        }
        WM_CLOSE => {
            EndDialog(win, IDCANCEL as isize);
            1
        }
        _ => 0,
    }
}

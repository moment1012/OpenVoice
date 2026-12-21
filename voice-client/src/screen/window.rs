// A modal Win32 sizing loop must never block decoding or audio playback.
use super::sound::VOLUME;
use std::{
    ptr::{null, null_mut},
    sync::{mpsc, OnceLock},
    thread,
};
use windows_sys::w;
use windows_sys::Win32::UI::Controls::{TBM_SETPOS, TBM_SETRANGEMAX, TBS_NOTICKS};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows_sys::Win32::{
    Foundation::*, Graphics::Gdi::*, System::LibraryLoader::GetModuleHandleW,
    UI::WindowsAndMessaging::*,
};
const BAR: i32 = 40;
const STYLE: u32 = WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN;
// Each viewer runs its own message loop on a dedicated thread.
thread_local! {
    static HIDDEN:std::cell::Cell<bool>=const{std::cell::Cell::new(false)};
    static SAVED: std::cell::Cell<Option<WINDOWPLACEMENT>>=const {std::cell::Cell::new(None)};
}
fn fullscreen() -> bool {
    SAVED.get().is_some()
}
unsafe fn toggle(win: HWND) {
    KillTimer(win, 5);
    HIDDEN.set(false);
    SetCursor(LoadCursorW(null_mut(), IDC_ARROW));
    if let Some(old) = SAVED.take() {
        SetWindowLongW(win, GWL_STYLE, (STYLE | WS_VISIBLE) as i32);
        SetWindowPlacement(win, &old);
        SetWindowPos(
            win,
            null_mut(),
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOSIZE | SWP_NOMOVE | SWP_NOZORDER,
        );
        for id in 2..=5 {
            ShowWindow(GetDlgItem(win, id), SW_SHOW);
        }
    } else {
        let mut old = WINDOWPLACEMENT {
            length: size_of::<WINDOWPLACEMENT>() as _,
            ..Default::default()
        };
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as _,
            ..Default::default()
        };
        if GetWindowPlacement(win, &mut old) == 0
            || GetMonitorInfoW(MonitorFromWindow(win, MONITOR_DEFAULTTONEAREST), &mut info) == 0
        {
            return;
        }
        if IsZoomed(win) != 0 {
            ShowWindow(win, SW_RESTORE);
        }
        SAVED.set(Some(old));
        SetTimer(win, 5, 2000, None);
        SetFocus(win);
        for id in 2..=5 {
            ShowWindow(GetDlgItem(win, id), SW_HIDE);
        }
        SetWindowLongW(
            win,
            GWL_STYLE,
            (WS_POPUP | WS_VISIBLE | WS_CLIPCHILDREN) as i32,
        );
        let r = info.rcMonitor;
        SetWindowPos(
            win,
            HWND_TOP,
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            SWP_FRAMECHANGED,
        );
    }
    layout(win);
}
unsafe fn volume_label(win: HWND) {
    SetWindowTextW(
        GetDlgItem(win, 2),
        crate::wide(&format!("共享音量 {}%", VOLUME.percent())).as_ptr(),
    );
}
const FRAME: *const u16 = w!("VoiceShareWindow");
const VIDEO: *const u16 = w!("VoiceShareVideo");
const BADGE: *const u16 = w!("VoiceShareFps");
const STATS: u32 = WM_APP + 131;
const FINISH: u32 = WM_APP + 130;

// Owned, click-through overlay stays above the DXGI surface without modifying video frames.
unsafe extern "system" fn badge_proc(win: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg != WM_PAINT {
        return video(win, msg, w, l);
    }
    let mut ps = PAINTSTRUCT::default();
    let dc = BeginPaint(win, &mut ps);
    let mut rect = RECT::default();
    GetClientRect(win, &mut rect);
    FillRect(dc, &rect, GetStockObject(BLACK_BRUSH) as _);
    SetTextColor(dc, 0x00cafc82);
    SetBkMode(dc, TRANSPARENT as _);
    let old = SelectObject(dc, GetStockObject(DEFAULT_GUI_FONT));
    let value = GetWindowLongPtrW(win, GWLP_USERDATA);
    let mut label = if value == 0 {
        crate::wide("— FPS")
    } else {
        crate::wide(&format!("{:.1} FPS", (value - 1) as f64 / 10.0))
    };
    DrawTextW(
        dc,
        label.as_mut_ptr(),
        -1,
        &mut rect,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
    );
    SelectObject(dc, old);
    EndPaint(win, &ps);
    0
}
unsafe fn layout(win: HWND) {
    let badge = GetWindowLongPtrW(win, GWLP_USERDATA) as HWND;
    if IsIconic(win) != 0 || IsWindowVisible(win) == 0 {
        if !badge.is_null() {
            ShowWindow(badge, SW_HIDE);
        }
        return;
    }
    let child = GetDlgItem(win, 1);
    let mut r = RECT::default();
    if child.is_null() || GetClientRect(win, &mut r) == 0 || r.right <= 0 || r.bottom <= 0 {
        return;
    }
    if !fullscreen() {
        r.bottom = (r.bottom - BAR).max(1);
        MoveWindow(GetDlgItem(win, 2), 10, r.bottom + 10, 120, 24, 1);
        MoveWindow(GetDlgItem(win, 3), 132, r.bottom + 6, r.right - 314, 28, 1);
        MoveWindow(GetDlgItem(win, 5), r.right - 174, r.bottom + 5, 88, 30, 1);
        MoveWindow(GetDlgItem(win, 4), r.right - 80, r.bottom + 5, 72, 30, 1);
    }
    let (x, y, w, h) = super::fit::fit(r.right, r.bottom);
    MoveWindow(child, x, y, w, h, 1);
    let mut pt = POINT {
        x: x + w - 90,
        y: y + 10,
    };
    if !badge.is_null() && ClientToScreen(win, &mut pt) != 0 {
        SetWindowPos(
            badge,
            HWND_TOP,
            pt.x,
            pt.y,
            80,
            26,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
}
unsafe extern "system" fn video(win: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // Let the frame handle mouse input, including clicks on the video itself.
    if msg == WM_NCHITTEST {
        return HTTRANSPARENT as isize;
    }
    DefWindowProcW(win, msg, w, l)
}
type Cap = std::sync::Arc<std::sync::atomic::AtomicU8>;
thread_local! { static LIMIT: Cap = Cap::default(); }

unsafe fn select_rate(win: HWND) {
    let menu = CreatePopupMenu();
    if menu.is_null() {
        return;
    }
    let current = LIMIT.with(|v| v.load(std::sync::atomic::Ordering::Relaxed));
    let caps = voice_server::screen::CAPS;
    let labels = ["原画", "20 Mbps", "12 Mbps", "8 Mbps", "4 Mbps"];
    for (i, c) in caps.iter().enumerate() {
        let title: Vec<u16> = labels[i].encode_utf16().chain([0]).collect();
        AppendMenuW(
            menu,
            if *c == current { MF_CHECKED } else { 0 },
            i + 1,
            title.as_ptr(),
        );
    }
    let mut pt = POINT::default();
    GetCursorPos(&mut pt);
    let cmd = TrackPopupMenu(
        menu,
        TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
        pt.x,
        pt.y,
        0,
        win,
        null(),
    );
    DestroyMenu(menu);
    if cmd > 0 && cmd <= caps.len() as i32 {
        let i = cmd as usize - 1;
        LIMIT.with(|v| v.store(caps[i], std::sync::atomic::Ordering::Release));
        let title: Vec<u16> = format!("{} ▾", labels[i])
            .encode_utf16()
            .chain([0])
            .collect();
        SetWindowTextW(GetDlgItem(win, 5), title.as_ptr());
    }
}

unsafe extern "system" fn frame(win: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEMOVE if fullscreen() => {
            if HIDDEN.replace(false) {
                SetCursor(LoadCursorW(null_mut(), IDC_ARROW));
            }
            SetTimer(win, 5, 2000, None);
            0
        }
        WM_TIMER if w == 5 => {
            KillTimer(win, 5);
            let mut pt = POINT::default();
            if fullscreen()
                && GetForegroundWindow() == win
                && GetCursorPos(&mut pt) != 0
                && (WindowFromPoint(pt) == win || WindowFromPoint(pt) == GetDlgItem(win, 1))
            {
                HIDDEN.set(true);
                SetCursor(null_mut());
            }
            0
        }
        WM_SETCURSOR if fullscreen() && HIDDEN.get() => {
            SetCursor(null_mut());
            1
        }
        WM_COMMAND if w == 5 => {
            select_rate(win);
            0
        }
        WM_CONTEXTMENU if fullscreen() => {
            select_rate(win);
            0
        }
        WM_COMMAND if w == 4 => {
            toggle(win);
            0
        }
        WM_HSCROLL if l != 0 && l as HWND == GetDlgItem(win, 3) => {
            VOLUME.set(SendMessageW(l as HWND, WM_USER, 0, 0) as u8);
            volume_label(win);
            0
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            SetTextColor(w as HDC, 0xffffff);
            SetBkColor(w as HDC, 0);
            GetStockObject(BLACK_BRUSH) as isize
        }
        WM_LBUTTONDBLCLK if fullscreen() => {
            toggle(win);
            0
        }
        WM_NCHITTEST if fullscreen() => HTCLIENT as isize,
        WM_NCHITTEST => {
            let hit = DefWindowProcW(win, msg, w, l);
            if hit == HTCLIENT as isize {
                let mut pt = POINT {
                    x: l as i16 as i32,
                    y: (l >> 16) as i16 as i32,
                };
                let mut r = RECT::default();
                ScreenToClient(win, &mut pt);
                GetClientRect(win, &mut r);
                if pt.y >= r.bottom - BAR {
                    return hit;
                }
                HTCAPTION as isize
            } else {
                hit
            }
        }
        STATS => {
            let badge = GetWindowLongPtrW(win, GWLP_USERDATA) as HWND;
            SetWindowLongPtrW(badge, GWLP_USERDATA, w as isize + 1);
            InvalidateRect(badge, null(), 0);
            let title = crate::wide(&format!("频道直播  ·  近 1 秒缺失 {l} 个音视频单元"));
            SetWindowTextW(win, title.as_ptr());
            0
        }
        WM_MOVE | WM_SIZE => {
            layout(win);
            0
        }
        WM_GETMINMAXINFO => {
            let limits = &mut *(l as *mut MINMAXINFO);
            limits.ptMinTrackSize = POINT { x: 412, y: 228 };
            0
        }
        WM_DPICHANGED => {
            let r = &*(l as *const RECT);
            SetWindowPos(
                win,
                null_mut(),
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            0
        }
        // Keep the HWND alive until the renderer has released its swap chain.
        WM_CLOSE => {
            ShowWindow(win, SW_HIDE);
            layout(win);
            0
        }
        FINISH => {
            DestroyWindow(win);
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(win, msg, w, l),
    }
}
unsafe fn create() -> windows_core::Result<(HWND, HWND)> {
    let instance = GetModuleHandleW(null());
    static REGISTERED: OnceLock<bool> = OnceLock::new();
    if !REGISTERED.get_or_init(|| {
        let mut class = WNDCLASSW {
            hInstance: instance,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(frame),
            lpszClassName: FRAME,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: GetStockObject(BLACK_BRUSH) as _,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return false;
        }
        class.lpfnWndProc = Some(video);
        class.lpszClassName = VIDEO;
        class.hbrBackground = null_mut();
        if RegisterClassW(&class) == 0 {
            return false;
        }
        class.lpfnWndProc = Some(badge_proc);
        class.lpszClassName = BADGE;
        RegisterClassW(&class) != 0
    }) {
        return Err(super::fail("观看窗口注册失败"));
    }
    let style = STYLE;
    let mut rect = RECT {
        right: 960,
        bottom: 540 + BAR,
        ..Default::default()
    };
    AdjustWindowRect(&mut rect, style, 0);
    let parent = CreateWindowExW(
        0,
        FRAME,
        w!("OpenVoice · 频道直播"),
        style,
        CW_USEDEFAULT,
        CW_USEDEFAULT,
        rect.right - rect.left,
        rect.bottom - rect.top,
        null_mut(),
        null_mut(),
        instance,
        null(),
    );
    if parent.is_null() {
        return Err(windows_core::Error::from_win32());
    }
    for (id, class, text, flags) in [
        (2, w!("STATIC"), w!(""), 0),
        (3, w!("msctls_trackbar32"), w!("共享音量"), TBS_NOTICKS),
        (4, w!("BUTTON"), w!("全屏"), 0),
        (5, w!("BUTTON"), w!("原画 ▾"), 0),
    ] {
        let ctl = CreateWindowExW(
            0,
            class,
            text,
            WS_VISIBLE | WS_CHILD | flags,
            0,
            0,
            0,
            0,
            parent,
            id as HMENU,
            instance,
            null(),
        );
        if ctl.is_null() {
            let e = windows_core::Error::from_win32();
            DestroyWindow(parent);
            return Err(e);
        }
        SendMessageW(
            ctl,
            WM_SETFONT,
            GetStockObject(DEFAULT_GUI_FONT) as usize,
            0,
        );
    }
    volume_label(parent);
    let slider = GetDlgItem(parent, 3);
    SendMessageW(slider, TBM_SETRANGEMAX, 0, 200);
    SendMessageW(slider, TBM_SETPOS, 1, VOLUME.percent() as isize);
    let view = CreateWindowExW(
        0,
        VIDEO,
        null(),
        WS_VISIBLE | WS_CHILD,
        0,
        0,
        960,
        540,
        parent,
        1usize as HMENU,
        instance,
        null(),
    );
    if view.is_null() {
        let e = windows_core::Error::from_win32();
        DestroyWindow(parent);
        return Err(e);
    }
    let badge = CreateWindowExW(
        WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
        BADGE,
        null(),
        WS_POPUP,
        0,
        0,
        80,
        26,
        parent,
        null_mut(),
        instance,
        null(),
    );
    if badge.is_null() || SetLayeredWindowAttributes(badge, 0, 215, LWA_ALPHA) == 0 {
        let e = windows_core::Error::from_win32();
        DestroyWindow(parent);
        return Err(e);
    }
    SetWindowLongPtrW(parent, GWLP_USERDATA, badge as isize);
    ShowWindow(parent, SW_SHOW);
    layout(parent);
    Ok((parent, view))
}
pub struct Viewer {
    cap: Cap,
    frame: usize,
    pub surface: usize,
}
impl Viewer {
    pub fn open() -> windows_core::Result<Self> {
        let (tx, rx) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("screen-window".into())
            .spawn(move || unsafe {
                let (parent, view) = match create() {
                    Ok(pair) => pair,
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        return;
                    }
                };
                if tx
                    .send(Ok(Self {
                        cap: LIMIT.with(Clone::clone),
                        frame: parent as usize,
                        surface: view as usize,
                    }))
                    .is_err()
                {
                    DestroyWindow(parent);
                    return;
                }
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                    if msg.message == WM_KEYDOWN
                        && (msg.wParam == 0x7a || (msg.wParam == 0x1b && fullscreen()))
                    {
                        if msg.lParam & (1 << 30) == 0 {
                            toggle(parent);
                        }
                        continue;
                    }
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            })?;
        rx.recv().map_err(|_| super::fail("观看窗口启动失败"))?
    }
    pub fn stats(&self, fps: f64, missed: u32) {
        unsafe {
            PostMessageW(
                self.frame as HWND,
                STATS,
                (fps * 10.).round() as usize,
                missed as isize,
            );
        }
    }
    pub fn cap(&self) -> u8 {
        self.cap.load(std::sync::atomic::Ordering::Acquire)
    }
    pub fn visible(&self) -> bool {
        unsafe { IsWindowVisible(self.frame as HWND) != 0 }
    }
}
impl Drop for Viewer {
    fn drop(&mut self) {
        unsafe {
            PostMessageW(self.frame as HWND, FINISH, 0, 0);
        }
    }
}

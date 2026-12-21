//! Reading history never starts the IME. Only the disposable input process edits text.
mod ime;
use super::*;
use std::{
    io::{Read, Write},
    process::{Child, Stdio},
};
use voice_server::chat_wire::{self, Answer, Line, Query, PAGE};
use windows::Win32::UI::Controls::RichEdit as rich;
use windows_sys::Win32::{
    System::LibraryLoader::{LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32},
    UI::Controls::{
        EM_GETFIRSTVISIBLELINE, EM_LIMITTEXT, EM_LINESCROLL, EM_SETREADONLY, EM_SETSEL,
    },
};

pub(super) const HISTORY: usize = 310;
pub(super) const EDITOR: usize = 311;
pub(super) const SEND: usize = 312;
pub(super) const OLDER: usize = 313;
pub(super) const LATEST: usize = 314;
pub(super) const TITLE: usize = 315;
pub(super) const STATUS: usize = 316;
pub(super) const COMPOSE: usize = 317;
pub(super) const SCROLL: usize = 318;
const LIMIT: usize = 200;
#[derive(Default)]
pub(super) struct Chat {
    head: Option<u64>,
    unread: u64,
    panel: Option<Panel>,
}
struct Panel {
    library: HMODULE,
    width: i32,
    title: HWND,
    history: HWND,
    bar: HWND,
    status: HWND,
    send: HWND,
    older: HWND,
    latest: HWND,
    compose: HWND,
    input: Option<Child>,
    rows: Vec<Line>,
    job: Option<(Op, Receiver<Answer>)>,
    refresh: bool,
    end: bool,
    browsing: bool,
}
#[derive(Clone, Copy, PartialEq)]
enum Op {
    Latest,
    Older,
    Send,
}
fn request(a: Account, q: Query) -> Answer {
    let ws = a.screen()?;
    let mut packet = b"CHAT5".to_vec();
    serde_json::to_writer(&mut packet, &q).map_err(|_| "消息格式无效")?;
    ws.send(&packet)?;
    let bytes = ws.receive()?;
    if bytes.len() > 256 * 1024 {
        return Err("消息过长".into());
    }
    serde_json::from_slice(&bytes).map_err(|_| "服务器未返回有效聊天记录".to_string())?
}
impl Chat {
    // Change only the main pane. Move the open drawer intact, including its
    // editor anchor, and remember the new width to restore when it closes.
    pub(super) unsafe fn fit_workspace(&mut self, win: HWND, width: i32) -> bool {
        let mut client = RECT::default();
        GetClientRect(win, &mut client);
        let drawer = if self.panel.is_some() {
            CHAT_W * crate::compat::dpi(win) / 96
        } else {
            0
        };
        let dx = width + drawer - client.right;
        if dx == 0 || client.right == 0 {
            return false;
        }
        let mut outer = RECT::default();
        GetWindowRect(win, &mut outer);
        let target = outer.right - outer.left + dx;
        if let Some(panel) = &mut self.panel {
            for control in panel.controls() {
                let mut point = POINT::default();
                ClientToScreen(control, &mut point);
                ScreenToClient(win, &mut point);
                SetWindowPos(
                    control,
                    null_mut(),
                    point.x + dx,
                    point.y,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            panel.width = target - drawer;
        }
        resize(win, target);
        true
    }

    pub(super) unsafe fn wheel(&self, msg: &MSG) -> bool {
        let Some(p) = &self.panel else { return false };
        let hit = WindowFromPoint(msg.pt);
        if hit != p.history && hit != p.bar {
            return false;
        }
        SendMessageW(p.history, WM_MOUSEWHEEL, msg.wParam, msg.lParam);
        true
    }

    // Editor and scroll events can be queued just before a channel change.
    pub(super) fn accept(&self, id: usize, source: isize) -> bool {
        self.panel.as_ref().is_some_and(|p| match id {
            SEND => source > 0 && p.editor() as isize == source,
            OLDER => p.history as isize == source,
            _ => false,
        })
    }
    pub(super) fn caption(&self) -> String {
        if self.panel.is_some() {
            "收起聊天".into()
        } else if self.unread > 0 {
            format!("文字聊天  ({})", self.unread)
        } else {
            "文字聊天".into()
        }
    }
    pub(super) fn notice(&mut self, head: u64) -> bool {
        let last = self.head.replace(head);
        if last == Some(head) {
            return false;
        }
        if let Some(panel) = &mut self.panel {
            if panel.rows.last().is_none_or(|row| row.id < head) {
                panel.refresh = true;
            }
        } else if let Some(last) = last {
            self.unread = self.unread.saturating_add(head.saturating_sub(last));
        }
        true
    }
    pub(super) unsafe fn reset(&mut self, win: HWND) {
        self.close(win);
        self.head = None;
        self.unread = 0;
    }
    unsafe fn close(&mut self, win: HWND) {
        if let Some(p) = self.panel.take() {
            let width = p.width;
            drop(p);
            resize(win, width);
        }
    }
    pub(super) unsafe fn toggle(&mut self, win: HWND, a: &Account) -> Result<(), &'static str> {
        if self.panel.is_some() {
            self.close(win);
            return Ok(());
        }
        let mut p = Panel::open(
            win,
            a.channels
                .get(a.channel)
                .and_then(|c| c["name"].as_str())
                .unwrap_or("语音频道"),
        )?;
        p.start(a, Op::Latest, Query::Before(0));
        self.unread = 0;
        self.panel = Some(p);
        Ok(())
    }
    pub(super) unsafe fn action(&mut self, id: usize, a: &Account) {
        let Some(p) = self.panel.as_mut() else { return };
        if id == COMPOSE || (id == SEND && p.input.is_none()) {
            if let Err(e) = p.begin_input() {
                set(p.status, &format!("启动输入框失败 · {e}"));
            }
            return;
        }
        if p.job.is_some() {
            return;
        }
        match id {
            SEND => {
                let editor = p.editor() as isize;
                if editor <= 0 {
                    return;
                }
                if GetForegroundWindow() == GetParent(p.compose) {
                    let _ = p.begin_input();
                }
                let Some(s) = read_editor(editor as HWND) else {
                    set(p.status, "输入框无响应，请重试");
                    return;
                };
                if !chat_wire::valid(&s) {
                    set(p.status, "请输入 1 至 500 字的单行文字");
                    return;
                }
                p.start(a, Op::Send, Query::Say(s));
            }
            OLDER if !p.end => {
                if let Some(r) = p.rows.first() {
                    p.start(a, Op::Older, Query::Before(r.id))
                }
            }
            LATEST => p.start(a, Op::Latest, Query::Before(0)),
            _ => (),
        }
    }
    pub(super) unsafe fn poll(&mut self, a: &Account) {
        let Some(p) = self.panel.as_mut() else { return };
        if p.input
            .as_mut()
            .is_some_and(|c| matches!(c.try_wait(), Ok(Some(_))))
        {
            p.input = None;
            RemovePropW(p.compose, EDITOR_PROP);
            set(p.compose, "点击输入消息…");
            set(p.status, "输入进程已结束，点击输入区重试");
        }
        if let Some((op, rx)) = &p.job {
            let response = match rx.try_recv() {
                Ok(r) => r,
                Err(TryRecvError::Empty) => return,
                Err(_) => Err("聊天请求中断".into()),
            };
            let op = *op;
            p.job = None;
            let edit = p.editor() as isize;
            if op == Op::Send && edit > 0 {
                lock_editor(edit as _, false);
            }
            EnableWindow(p.send, 1);
            match response {
                Ok(rows) => {
                    if op == Op::Send {
                        if edit > 0 {
                            write_editor(edit as _, "");
                        }
                        p.refresh = true;
                        p.browsing = false;
                    } else {
                        p.apply(rows, op);
                    }
                }
                Err(e) => {
                    p.refresh = false;
                    set(p.status, &format!("未完成 · {e}"));
                }
            }
        }
        if p.refresh && p.job.is_none() {
            p.refresh = false;
            if p.browsing {
                set(p.status, "收到新消息，点击「最新」查看");
            } else {
                p.start(a, Op::Latest, Query::Before(0));
            }
        }
    }
}
unsafe fn resize(win: HWND, width: i32) {
    let mut r = RECT::default();
    GetWindowRect(win, &mut r);
    SetWindowPos(
        win,
        null_mut(),
        0,
        0,
        width,
        r.bottom - r.top,
        SWP_NOMOVE | SWP_NOACTIVATE | SWP_NOZORDER,
    );
}
impl Panel {
    unsafe fn open(win: HWND, name: &str) -> Result<Self, &'static str> {
        let library = LoadLibraryExW(
            windows_sys::w!("msftedit.dll"),
            null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        );
        if library.is_null() {
            return Err("无法加载 Windows 文本控件");
        }
        let dpi = crate::compat::dpi(win);
        let px = |v: i32| v * dpi / 96;
        let mut r = RECT::default();
        GetWindowRect(win, &mut r);
        let width = r.right - r.left;
        let mut client = RECT::default();
        GetClientRect(win, &mut client);
        let origin = client.right;
        let font = SendMessageW(GetDlgItem(win, MONITOR as i32), WM_GETFONT, 0, 0) as usize;
        let title_font = SendMessageW(GetDlgItem(win, 7), WM_GETFONT, 0, 0) as usize;
        let add = |id: usize, s: &str, dx, y, w, h| {
            let (name, style) = match id {
                HISTORY => (
                    "RICHEDIT50W",
                    WS_TABSTOP | (ES_READONLY | ES_MULTILINE | ES_AUTOVSCROLL) as u32,
                ),
                SCROLL => (
                    "msctls_trackbar32",
                    TBS_NOTICKS | windows_sys::Win32::UI::Controls::TBS_VERT,
                ),
                SEND | OLDER | LATEST | COMPOSE => ("BUTTON", WS_TABSTOP | BS_OWNERDRAW as u32),
                _ => ("STATIC", 0x4200 | 0x80),
            };
            let c = CreateWindowExW(
                0,
                wide(name).as_ptr(),
                wide(s).as_ptr(),
                WS_CHILD | WS_VISIBLE | style,
                origin + px(dx),
                px(y),
                px(w),
                px(h),
                win,
                id as _,
                GetModuleHandleW(null()),
                null(),
            );
            let f = if id == TITLE && title_font != 0 {
                title_font
            } else {
                font
            };
            SendMessageW(c, WM_SETFONT, f, 0);
            c
        };
        let p = Self {
            library,
            width,
            title: add(TITLE, &format!("#  {name}"), 15, 7, 166, 32),
            older: add(OLDER, "更早", 187, 8, 58, 30),
            latest: add(LATEST, "最新", 251, 8, 58, 30),
            history: add(HISTORY, "", 15, 57, 282, 244),
            bar: add(SCROLL, "滚动聊天记录", 297, 57, 12, 244),
            status: add(STATUS, "正在加载…", 15, FOOTER_Y + 2, 294, 30),
            send: add(SEND, "发送", 241, 318, 68, 32),
            compose: add(COMPOSE, "点击输入消息…", 15, 318, 218, 32),
            input: None,
            rows: Vec::new(),
            job: None,
            refresh: false,
            end: false,
            browsing: false,
        };
        if p.controls().iter().any(|w| w.is_null()) {
            return Err("无法创建聊天控件");
        }
        let h = p.history;
        SendMessageW(h, rich::EM_SETBKGNDCOLOR, 0, WELL as _);
        SendMessageW(h, rich::EM_AUTOURLDETECT, 1, 0);
        SendMessageW(h, rich::EM_SETEVENTMASK, 0, rich::ENM_LINK as _);
        SendMessageW(h, EM_LIMITTEXT, 512 * 1024, 0);
        SendMessageW(h, EM_SETMARGINS, 3, (px(10) * 65537) as _);
        SendMessageW(p.bar, TBM_SETPAGESIZE, 0, 1);
        ShowWindow(p.bar, SW_HIDE);
        SetWindowSubclass(h, Some(scroll), 1, p.bar as usize);
        resize(win, width + px(CHAT_W));
        Ok(p)
    }
    fn editor(&self) -> HWND {
        let Some(child) = self.input.as_ref() else {
            return null_mut();
        };
        unsafe {
            let h = GetPropW(self.compose, EDITOR_PROP) as HWND;
            let mut pid = 0;
            if !h.is_null() && GetWindowThreadProcessId(h, &mut pid) != 0 && pid == child.id() {
                h
            } else {
                null_mut()
            }
        }
    }
    unsafe fn begin_input(&mut self) -> std::io::Result<()> {
        if let Some(child) = &self.input {
            let edit = self.editor();
            if !edit.is_null() {
                AllowSetForegroundWindow(child.id());
                PostMessageW(edit, OPEN_EDITOR, 0, 0);
            }
            return Ok(());
        }
        #[cfg(not(test))]
        let mut child = crate::image::spawn("--chat-editor", |c| {
            c.stdin(Stdio::piped());
        })?;
        #[cfg(test)]
        let mut child = std::process::Command::new(std::env::var_os("VOICE_TEST_EXE").unwrap())
            .arg("--chat-editor")
            .stdin(Stdio::piped())
            .spawn()?;
        AllowSetForegroundWindow(child.id());
        let pipe = child.stdin.as_mut().unwrap();
        pipe.write_all(&(self.compose as usize).to_le_bytes())?;
        pipe.write_all(&std::process::id().to_le_bytes())?;
        set(self.compose, "继续输入消息…");
        self.input = Some(child);
        Ok(())
    }
    fn controls(&self) -> [HWND; 8] {
        [
            self.history,
            self.bar,
            self.compose,
            self.title,
            self.status,
            self.send,
            self.older,
            self.latest,
        ]
    }
    unsafe fn start(&mut self, a: &Account, op: Op, q: Query) {
        let a = a.clone();
        let (tx, rx) = mpsc::channel();
        if op == Op::Send {
            lock_editor(self.editor(), true);
        }
        EnableWindow(self.send, 0);
        if op == Op::Latest {
            self.refresh = false
        }
        set(
            self.status,
            if op == Op::Send {
                "正在发送…"
            } else {
                "正在加载…"
            },
        );
        self.job = Some((op, rx));
        thread::spawn(move || {
            let _ = tx.send(request(a, q));
        });
    }
    unsafe fn apply(&mut self, mut rows: Vec<Line>, op: Op) {
        use std::fmt::Write;
        let h = self.history;
        let prepended = rows.len();
        let first = SendMessageW(h, EM_GETFIRSTVISIBLELINE, 0, 0);
        let older = op == Op::Older;
        self.browsing = older;
        self.end = rows.len() < PAGE;
        if older {
            rows.append(&mut self.rows);
            rows.truncate(LIMIT);
        } else if !self.rows.is_empty()
            && rows
                .first()
                .zip(self.rows.last())
                .is_some_and(|(l, r)| l.id <= r.id + 1)
        {
            let split = rows[0].id;
            self.rows.retain(|r| r.id < split);
            self.rows.append(&mut rows);
            rows = std::mem::take(&mut self.rows);
            if rows.len() > LIMIT {
                rows.drain(..rows.len() - LIMIT);
            }
        }
        self.rows = rows;
        let mut body = String::new();
        let mut boundary = 0;
        let mut headers = Vec::with_capacity(self.rows.len());
        let mut units = 0usize;
        for (i, l) in self.rows.iter().enumerate() {
            if i == prepended {
                boundary = units;
            }
            let stamp = format!("  ·  {}", clock(l.time));
            let name_len = l.name.encode_utf16().filter(|&c| c != 10).count();
            let stamp_len = stamp.encode_utf16().filter(|&c| c != 10).count();
            headers.push((units, name_len, stamp_len));
            let _ = write!(body, "{}{}\r\n{}\r\n\r\n", l.name, stamp, l.text);
            let text_len = l.text.encode_utf16().filter(|&c| c != 10).count();
            units += name_len + stamp_len + 1 + text_len + 2;
        }
        let empty = body.is_empty();
        if empty {
            body.push_str("还没有聊天记录。")
        }
        SendMessageW(h, WM_SETREDRAW, 0, 0);
        set(h, &body);
        let base_format = rich::CHARFORMATW {
            cbSize: size_of::<rich::CHARFORMATW>() as u32,
            dwMask: rich::CFM_COLOR | rich::CFM_BOLD,
            crTextColor: windows::Win32::Foundation::COLORREF(if empty { SUB } else { TEXT }),
            ..Default::default()
        };
        SendMessageW(
            h,
            rich::EM_SETCHARFORMAT,
            rich::SCF_ALL as _,
            std::ptr::from_ref(&base_format) as _,
        );
        let name_format = rich::CHARFORMATW {
            cbSize: size_of::<rich::CHARFORMATW>() as u32,
            dwMask: rich::CFM_COLOR | rich::CFM_BOLD,
            dwEffects: rich::CFE_BOLD,
            crTextColor: windows::Win32::Foundation::COLORREF(ACCENT_TEXT),
            ..Default::default()
        };
        let meta_format = rich::CHARFORMATW {
            cbSize: size_of::<rich::CHARFORMATW>() as u32,
            dwMask: rich::CFM_COLOR | rich::CFM_BOLD,
            crTextColor: windows::Win32::Foundation::COLORREF(SUB),
            ..Default::default()
        };
        for (start, name_len, stamp_len) in headers {
            if name_len > 0 {
                SendMessageW(h, EM_SETSEL, start, (start + name_len) as _);
                SendMessageW(
                    h,
                    rich::EM_SETCHARFORMAT,
                    rich::SCF_SELECTION as _,
                    std::ptr::from_ref(&name_format) as _,
                );
            }
            if stamp_len > 0 {
                SendMessageW(
                    h,
                    EM_SETSEL,
                    start + name_len,
                    (start + name_len + stamp_len) as _,
                );
                SendMessageW(
                    h,
                    rich::EM_SETCHARFORMAT,
                    rich::SCF_SELECTION as _,
                    std::ptr::from_ref(&meta_format) as _,
                );
            }
        }
        // Measure the actual last viewport after wrapping and formatting. During
        // an older-page load this temporary move is hidden by WM_SETREDRAW.
        SendMessageW(h, WM_VSCROLL, SB_BOTTOM as _, 0);
        let last = SendMessageW(h, EM_GETFIRSTVISIBLELINE, 0, 0);
        SendMessageW(self.bar, TBM_SETRANGEMAX, 1, last);
        ShowWindow(self.bar, if last > 0 { SW_SHOW } else { SW_HIDE });
        if older {
            let offset = SendMessageW(
                h,
                windows_sys::Win32::UI::Controls::EM_LINEFROMCHAR,
                boundary,
                0,
            );
            let current = SendMessageW(h, EM_GETFIRSTVISIBLELINE, 0, 0);
            SendMessageW(h, EM_LINESCROLL, 0, first + offset - current);
        } else {
            let end = GetWindowTextLengthW(h) as usize;
            SendMessageW(h, EM_SETSEL, end, end as _);
            SendMessageW(h, windows_sys::Win32::UI::Controls::EM_SCROLLCARET, 0, 0);
            SendMessageW(h, WM_VSCROLL, SB_BOTTOM as _, 0);
        }
        SendMessageW(h, WM_SETREDRAW, 1, 0);
        sync_history(h, self.bar);
        InvalidateRect(h, null(), 1);
        EnableWindow(self.older, (!self.end) as i32);
        set(
            self.status,
            if self.end {
                "已到最早记录  ·  保留 30 天"
            } else {
                "上滚加载更早记录  ·  保留 30 天"
            },
        );
    }
}
fn clock(secs: u64) -> String {
    use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    let t = secs.saturating_add(11644473600).saturating_mul(10000000);
    let ft = FILETIME {
        dwLowDateTime: t as u32,
        dwHighDateTime: (t >> 32) as u32,
    };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    unsafe {
        if FileTimeToSystemTime(&ft, &mut utc) == 0
            || SystemTimeToTzSpecificLocalTime(null(), &utc, &mut local) == 0
        {
            return String::new();
        }
    }
    format!(
        "{:02}-{:02}  {:02}:{:02}",
        local.wMonth, local.wDay, local.wHour, local.wMinute
    )
}
impl Drop for Panel {
    fn drop(&mut self) {
        unsafe {
            let editor = self.editor();
            if let Some(mut child) = self.input.take() {
                if !editor.is_null() {
                    PostMessageW(editor, WM_CLOSE, 0, 0);
                }
                RemovePropW(self.compose, EDITOR_PROP);
                drop(child.stdin.take());
                // Do not block the UI if the editor is still starting.
                thread::spawn(move || {
                    for _ in 0..25 {
                        if matches!(child.try_wait(), Ok(Some(_))) {
                            return;
                        }
                        thread::sleep(Duration::from_millis(20));
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                });
            }
            for h in self.controls() {
                if IsWindow(h) != 0 {
                    DestroyWindow(h);
                }
            }
            FreeLibrary(self.library);
        }
    }
}
// GetWindowText cannot read a control owned by a different process.
unsafe fn read_editor(h: HWND) -> Option<String> {
    let mut buf = [0u16; 1001];
    let mut n = 0;
    if SendMessageTimeoutW(
        h,
        WM_GETTEXT,
        buf.len(),
        buf.as_mut_ptr() as _,
        SMTO_ABORTIFHUNG,
        500,
        &mut n,
    ) == 0
    {
        return None;
    }
    Some(String::from_utf16_lossy(buf.get(..n)?))
}
unsafe fn write_editor(h: HWND, value: &str) {
    SendMessageTimeoutW(
        h,
        WM_SETTEXT,
        0,
        wide(value).as_ptr() as _,
        SMTO_ABORTIFHUNG,
        500,
        null_mut(),
    );
}
unsafe fn lock_editor(h: HWND, locked: bool) {
    SendMessageTimeoutW(
        h,
        EM_SETREADONLY,
        locked as usize,
        0,
        SMTO_ABORTIFHUNG,
        500,
        null_mut(),
    );
}

const EDITOR_PROP: *const u16 = windows_sys::w!("Voice.Chat.Editor");
const OPEN_EDITOR: u32 = WM_APP + 73;

// Both the top-level window and its edit belong to the editor thread. Giving
// this popup a parent *or owner* would attach its keyboard queue to the channel
// thread, which intentionally runs with ImmDisableIME.
unsafe extern "system" fn host_proc(host: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_ACTIVATE if w & 0xffff == WA_INACTIVE as usize => {
            ShowWindow(host, SW_HIDE);
            return 0;
        }
        WM_SETFOCUS => {
            let edit = GetDlgItem(host, EDITOR as i32);
            if !edit.is_null() {
                SetFocus(edit);
            }
            return 0;
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT => {
            let dc = w as HDC;
            SetTextColor(dc, TEXT);
            SetBkColor(dc, WELL);
            SetDCBrushColor(dc, WELL);
            return GetStockObject(DC_BRUSH) as _;
        }
        WM_NCDESTROY => PostQuitMessage(0),
        _ => (),
    }
    DefWindowProcW(host, msg, w, l)
}

unsafe fn present(compose: HWND, host: HWND, edit: HWND) {
    let mut r = RECT::default();
    if IsWindowVisible(compose) == 0
        || IsIconic(GetParent(compose)) != 0
        || GetWindowRect(compose, &mut r) == 0
    {
        return;
    }
    SetWindowPos(
        host,
        HWND_TOP,
        r.left,
        r.top,
        r.right - r.left,
        r.bottom - r.top,
        SWP_SHOWWINDOW,
    );
    SetWindowPos(
        edit,
        null_mut(),
        0,
        0,
        r.right - r.left,
        r.bottom - r.top,
        SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
    );
    SetForegroundWindow(host);
    SetFocus(edit);
}

unsafe extern "system" fn input_proc(
    h: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    match msg {
        WM_IME_SETCONTEXT => {
            use windows_sys::Win32::UI::Input::Ime::ISC_SHOWUICOMPOSITIONWINDOW;
            return DefSubclassProc(h, msg, w, l & !(ISC_SHOWUICOMPOSITIONWINDOW as isize));
        }
        WM_IME_STARTCOMPOSITION => {
            ime::start(h);
            return 0;
        }
        WM_IME_COMPOSITION => {
            use windows_sys::Win32::UI::Input::Ime::{GCS_COMPSTR, GCS_RESULTSTR};
            // Let EDIT commit results exactly once. The preview is never part
            // of WM_GETTEXT, clipboard, undo history, or the outgoing message.
            let result = if l & GCS_RESULTSTR as isize != 0 {
                ime::finish(h);
                DefSubclassProc(h, msg, w, GCS_RESULTSTR as isize)
            } else {
                0
            };
            if l & GCS_COMPSTR as isize != 0 {
                ime::start(h);
            }
            InvalidateRect(h, null(), 0);
            return result;
        }
        WM_IME_ENDCOMPOSITION => {
            ime::finish(h);
            return 0;
        }
        WM_KILLFOCUS => ime::finish(h),
        WM_PAINT if ime::paint(h) => return 0,
        WM_CLOSE => {
            DestroyWindow(GetParent(h));
            return 0;
        }
        _ => (),
    }
    DefSubclassProc(h, msg, w, l)
}
pub(crate) fn run_editor() {
    let mut pipe = std::io::stdin().lock();
    let mut anchor = [0u8; size_of::<usize>()];
    let mut pid = [0u8; 4];
    if pipe.read_exact(&mut anchor).is_err() || pipe.read_exact(&mut pid).is_err() {
        return;
    }
    let compose = usize::from_le_bytes(anchor) as HWND;
    let mut owner = 0;
    unsafe {
        crate::compat::init_dpi();
        let parent = GetParent(compose);
        if parent.is_null()
            || GetWindowThreadProcessId(parent, &mut owner) == 0
            || owner != u32::from_le_bytes(pid)
            || GetDlgItem(parent, COMPOSE as i32) != compose
        {
            return;
        }
        let _apartment = ime::Apartment::enter();
        let dpi = crate::compat::dpi(parent);
        let px = |v: i32| v * dpi / 96;
        let class = WNDCLASSW {
            lpfnWndProc: Some(host_proc),
            hInstance: GetModuleHandleW(null()),
            lpszClassName: windows_sys::w!("VoiceChatInput"),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return;
        }
        let host = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class.lpszClassName,
            null(),
            WS_POPUP | WS_CLIPCHILDREN,
            0,
            0,
            px(218),
            px(32),
            null_mut(),
            null_mut(),
            class.hInstance,
            null(),
        );
        if host.is_null() {
            return;
        }
        let h = CreateWindowExW(
            0,
            windows_sys::w!("EDIT"),
            null(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | ES_AUTOHSCROLL as u32,
            0,
            0,
            px(218),
            px(32),
            host,
            EDITOR as _,
            GetModuleHandleW(null()),
            null(),
        );
        if h.is_null() || SetWindowSubclass(h, Some(input_proc), 1, 0) == 0 {
            DestroyWindow(host);
            return;
        }
        let font = CreateFontW(
            -px(14),
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            1,
            4,
            0,
            6,
            0,
            windows_sys::w!("Microsoft YaHei UI"),
        );
        SendMessageW(h, WM_SETFONT, font as _, 1);
        SendMessageW(h, EM_LIMITTEXT, 1000, 0);
        SendMessageW(h, EM_SETMARGINS, 3, (px(8) * 65537) as _);
        if SetPropW(compose, EDITOR_PROP, h) == 0 {
            DestroyWindow(host);
            DeleteObject(font);
            return;
        }
        // An unowned window isn't destroyed with the channel. EOF also covers
        // an abrupt parent exit and closure during startup.
        drop(pipe);
        let target = host as usize;
        thread::spawn(move || {
            let _ = std::io::stdin().lock().read_exact(&mut [0]);
            PostMessageW(target as HWND, WM_CLOSE, 0, 0);
        });
        present(compose, host, h);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            if msg.hwnd == h && msg.message == OPEN_EDITOR {
                present(compose, host, h);
                continue;
            }
            if msg.hwnd == h
                && msg.message == WM_KEYDOWN
                && matches!(msg.wParam, 13 | 27)
                && !composing(h)
            {
                if msg.wParam == 13 {
                    PostMessageW(parent, ACTION, SEND, h as _);
                } else {
                    ShowWindow(host, SW_HIDE);
                    SetForegroundWindow(parent);
                }
                continue;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        DeleteObject(font);
    }
}
unsafe fn composing(h: HWND) -> bool {
    // The candidate window can still be active when GCS_COMPSTR is empty.
    if GetWindowLongPtrW(h, GWLP_USERDATA) != 0 {
        return true;
    }
    use windows_sys::Win32::UI::Input::Ime::{
        ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext, GCS_COMPSTR,
    };
    let ctx = ImmGetContext(h);
    if ctx.is_null() {
        return false;
    }
    let active = ImmGetCompositionStringW(ctx, GCS_COMPSTR, null_mut(), 0) > 0;
    ImmReleaseContext(h, ctx);
    active
}
unsafe fn sync_history(h: HWND, bar: HWND) {
    let first = SendMessageW(h, EM_GETFIRSTVISIBLELINE, 0, 0);
    if SendMessageW(bar, TBM_GETPOS, 0, 0) != first {
        SendMessageW(bar, TBM_SETPOS, 1, first);
        InvalidateRect(bar, null(), 0);
    }
}

pub(super) unsafe fn drag_history(parent: HWND, bar: HWND) {
    let h = GetDlgItem(parent, HISTORY as i32);
    if h.is_null() {
        return;
    }
    let target = SendMessageW(bar, TBM_GETPOS, 0, 0);
    let first = SendMessageW(h, EM_GETFIRSTVISIBLELINE, 0, 0);
    if target != first {
        SendMessageW(h, EM_LINESCROLL, 0, target - first);
        if target == 0 {
            PostMessageW(parent, ACTION, OLDER, h as _);
        }
    }
    InvalidateRect(bar, null(), 0);
}

unsafe extern "system" fn scroll(
    win: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    _: usize,
    data: usize,
) -> LRESULT {
    let result = DefSubclassProc(win, msg, w, l);
    if matches!(
        msg,
        WM_MOUSEWHEEL | WM_VSCROLL | WM_KEYDOWN | WM_PAINT | EM_LINESCROLL
    ) {
        sync_history(win, data as HWND);
    }
    if (msg == WM_MOUSEWHEEL && ((w >> 16) as i16) > 0
        || msg == WM_VSCROLL && (w & 0xffff) != SB_BOTTOM as usize)
        && SendMessageW(win, EM_GETFIRSTVISIBLELINE, 0, 0) == 0
    {
        PostMessageW(GetParent(win), ACTION, OLDER, win as _);
    }
    result
}
pub(super) unsafe fn link(l: LPARAM) -> LRESULT {
    let e = (l as *const rich::ENLINK).read_unaligned();
    let n = e.chrg.cpMax.saturating_sub(e.chrg.cpMin);
    if e.msg != WM_LBUTTONUP || !(1..=1024).contains(&n) {
        return 0;
    }
    let mut buf = vec![0u16; n as usize + 1];
    let mut range = rich::TEXTRANGEW {
        chrg: e.chrg,
        lpstrText: windows_core::PWSTR(buf.as_mut_ptr()),
    };
    let got = SendMessageW(
        e.nmhdr.hwndFrom.0,
        rich::EM_GETTEXTRANGE,
        0,
        std::ptr::from_mut(&mut range) as _,
    );
    if got != n as isize {
        return 0;
    }
    let url = String::from_utf16_lossy(&buf[..n as usize]);
    if (url.starts_with("https://") || url.starts_with("http://"))
        && !url.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        ShellExecuteW(
            e.nmhdr.hwndFrom.0,
            windows_sys::w!("open"),
            buf.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        );
    }
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe fn pump(mut done: impl FnMut() -> bool) {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(4);
        let mut msg = MSG::default();
        while !done() {
            assert!(std::time::Instant::now() < until, "editor timeout");
            while PeekMessageW(&mut msg, null_mut(), 0, ACTION - 1, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[test]
    fn preedit_keeps_candidates_but_suppresses_system_composition_background() {
        use windows_sys::Win32::UI::Input::Ime::{
            ISC_SHOWUIALL, ISC_SHOWUIALLCANDIDATEWINDOW, ISC_SHOWUIGUIDELINE,
        };
        // Observe exactly what the native edit will receive, without starting a real IME.
        unsafe extern "system" fn observe(
            h: HWND,
            msg: u32,
            w: WPARAM,
            l: LPARAM,
            _: usize,
            _: usize,
        ) -> LRESULT {
            if msg == WM_IME_SETCONTEXT {
                return l;
            }
            DefSubclassProc(h, msg, w, l)
        }
        unsafe {
            let edit = CreateWindowExW(
                0,
                windows_sys::w!("EDIT"),
                null(),
                WS_POPUP,
                0,
                0,
                240,
                32,
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            );
            assert!(!edit.is_null());
            assert_ne!(SetWindowSubclass(edit, Some(observe), 2, 0), 0);
            assert_ne!(SetWindowSubclass(edit, Some(input_proc), 1, 0), 0);
            let flags = SendMessageW(edit, WM_IME_SETCONTEXT, 1, ISC_SHOWUIALL as isize);
            DestroyWindow(edit);
            assert_eq!(
                flags as u32,
                ISC_SHOWUIALLCANDIDATEWINDOW | ISC_SHOWUIGUIDELINE
            );
        }
    }

    #[test]
    fn chat_window_pages_chinese_enter_and_cleanup() {
        if std::env::var_os("VOICE_TEST_EXE").is_none() {
            return;
        }
        unsafe {
            use windows_sys::Win32::{
                System::Threading::GetCurrentThreadId, UI::Input::Ime::ImmDisableIME,
            };
            ImmDisableIME(GetCurrentThreadId());
            let win = CreateWindowExW(
                0,
                windows_sys::w!("STATIC"),
                null(),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                40,
                40,
                640,
                430,
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            );
            assert!(!win.is_null());
            let mut chat = Chat::default();
            chat.notice(90);
            chat.notice(93);
            assert_eq!(chat.unread, 3);
            for _ in 0..2 {
                let mut p = Panel::open(win, "频道甲").unwrap();
                assert!(p.input.is_none());
                assert!(p.editor().is_null());
                use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetKeyboardLayout;
                let layout = GetKeyboardLayout(0);
                p.begin_input().unwrap();
                pump(|| !p.editor().is_null());
                let edit = p.editor();
                use windows_sys::Win32::System::Threading::{
                    OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
                };
                let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, p.input.as_ref().unwrap().id());
                assert!(!handle.is_null());
                assert!(IsWindow(edit) != 0);
                let host = GetAncestor(edit, GA_ROOT);
                assert_ne!(host, win);
                assert!(GetWindow(host, GW_OWNER).is_null());
                let tid = GetWindowThreadProcessId(edit, null_mut());
                assert_eq!(GetWindowThreadProcessId(host, null_mut()), tid);
                let focused = || {
                    let mut info = GUITHREADINFO {
                        cbSize: size_of::<GUITHREADINFO>() as _,
                        ..Default::default()
                    };
                    GetGUIThreadInfo(tid, &mut info) != 0
                        && info.hwndFocus == edit
                        && GetForegroundWindow() == host
                };
                pump(focused);
                // Exercise the normal edit message path without WM_SETTEXT.
                PostMessageW(edit, WM_KEYDOWN, b'A' as usize, 1);
                PostMessageW(edit, WM_KEYUP, b'A' as usize, 1);
                pump(|| read_editor(edit).is_some_and(|s| s.eq_ignore_ascii_case("a")));
                PostMessageW(edit, WM_IME_CHAR, '中' as usize, 1);
                pump(|| read_editor(edit).is_some_and(|s| s.contains('中')));
                PostMessageW(edit, WM_KEYDOWN, 27, 0);
                pump(|| IsWindowVisible(host) == 0);
                SetWindowPos(win, null_mut(), 65, 45, 0, 0, SWP_NOSIZE | SWP_NOZORDER);
                p.begin_input().unwrap();
                pump(focused);
                assert_eq!(GetKeyboardLayout(0), layout);
                assert!(read_editor(edit).unwrap().contains('中'));
                let (mut a, mut b) = (RECT::default(), RECT::default());
                GetWindowRect(p.compose, &mut a);
                GetWindowRect(edit, &mut b);
                assert_eq!(
                    (a.left, a.top, a.right, a.bottom),
                    (b.left, b.top, b.right, b.bottom)
                );
                lock_editor(edit, true);
                lock_editor(edit, false);

                // Use a character as a queue fence after a candidate-selection Enter.
                // No chat action may precede it, even without a real IME in Wine.
                PostMessageW(edit, WM_IME_STARTCOMPOSITION, 0, 0);
                PostMessageW(edit, WM_KEYDOWN, 13, 0);
                PostMessageW(edit, WM_IME_ENDCOMPOSITION, 0, 0);
                PostMessageW(edit, WM_CHAR, '字' as usize, 0);
                pump(|| read_editor(edit).is_some_and(|s| s.contains('字')));
                let mut pending = MSG::default();
                assert_eq!(
                    PeekMessageW(&mut pending, win, ACTION, ACTION, PM_NOREMOVE),
                    0
                );
                write_editor(edit, "测试中文 https://example.com");
                assert_eq!(read_editor(edit).unwrap(), "测试中文 https://example.com");
                let hist = p.history;
                let width = p.width;
                assert_eq!(GetWindowLongPtrW(hist, GWL_STYLE) & WS_VSCROLL as isize, 0);
                assert_eq!(IsWindowVisible(p.bar), 0);
                for start in [201, 151, 101, 51, 1] {
                    p.apply(
                        (start..start + 50)
                            .map(|id| Line {
                                id,
                                time: 1700000000,
                                user: 1,
                                name: "甲".into(),
                                text: format!("中文消息 {id}"),
                            })
                            .collect(),
                        if start == 201 { Op::Latest } else { Op::Older },
                    );
                    if start == 201 {
                        let max = SendMessageW(
                            p.bar,
                            windows_sys::Win32::UI::Controls::TBM_GETRANGEMAX,
                            0,
                            0,
                        );
                        assert!(max > 0);
                        assert_eq!(SendMessageW(p.bar, TBM_GETPOS, 0, 0), max);
                    }
                }
                assert_eq!(p.rows.len(), 200);
                assert_eq!(p.rows[0].id, 1);
                assert!(text(hist).contains("中文消息 200"));
                let scrollbar = p.bar;
                assert_ne!(IsWindowVisible(scrollbar), 0);
                SendMessageW(scrollbar, TBM_SETPOS, 1, 6);
                drag_history(win, scrollbar);
                assert_eq!(SendMessageW(hist, EM_GETFIRSTVISIBLELINE, 0, 0), 6);
                SendMessageW(hist, WM_MOUSEWHEEL, 120 << 16, 0);
                let line = SendMessageW(hist, EM_GETFIRSTVISIBLELINE, 0, 0);
                assert!(line < 6);
                assert_eq!(SendMessageW(scrollbar, TBM_GETPOS, 0, 0), line);
                chat.panel = Some(p);
                let mut before = RECT::default();
                GetWindowRect(hist, &mut before);
                let mut client = RECT::default();
                GetClientRect(win, &mut client);
                let dpi = crate::compat::dpi(win);
                let collapsed = client.right - CHAT_W * dpi / 96;
                let extra = AUDIO_EXTRA * dpi / 96;
                assert!(chat.fit_workspace(win, collapsed + extra));
                assert!(!chat.fit_workspace(win, collapsed + extra));
                let mut moved = RECT::default();
                GetWindowRect(hist, &mut moved);
                assert_eq!(moved.left, before.left + extra);
                assert_eq!(moved.right, before.right + extra);
                assert_eq!(SendMessageW(hist, EM_GETFIRSTVISIBLELINE, 0, 0), line);
                assert!(chat.fit_workspace(win, collapsed));
                GetWindowRect(hist, &mut moved);
                assert_eq!(moved.left, before.left);
                assert!(chat.fit_workspace(win, collapsed + extra));
                PostMessageW(edit, WM_KEYDOWN, 13, 0);
                let mut msg = MSG::default();
                pump(|| PeekMessageW(&mut msg, win, ACTION, ACTION, PM_REMOVE) != 0);
                assert!(chat.accept(msg.wParam, msg.lParam));
                assert_eq!(msg.wParam, SEND);
                chat.reset(win);
                assert!(!chat.accept(SEND, edit as _));
                assert_eq!(chat.unread, 0);
                assert_eq!(IsWindow(hist), 0);
                assert_eq!(IsWindow(scrollbar), 0);
                pump(|| IsWindow(edit) == 0 && WaitForSingleObject(handle, 0) == WAIT_OBJECT_0);
                CloseHandle(handle);
                let mut r = RECT::default();
                GetWindowRect(win, &mut r);
                assert_eq!(r.right - r.left, width + extra);
                assert!(chat.fit_workspace(win, collapsed));
                GetWindowRect(win, &mut r);
                assert_eq!(r.right - r.left, width);
            }
            DestroyWindow(win);
        }
    }
}

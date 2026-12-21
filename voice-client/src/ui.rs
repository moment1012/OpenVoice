use crate::screen::Remote;
use crate::{
    api::{Account, EXPIRED},
    audio::{Call, Notice},
    close_dialog,
    settings::{Close, Settings},
    wide,
};
use std::rc::Rc;
use std::{
    ptr::{null, null_mut},
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
    time::{Duration, Instant},
};
use voice_client::volume::{GainMode, MAX_GATE, MAX_PERCENT};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::{
        LibraryLoader::GetModuleHandleW,
        SystemServices::{SS_NOTIFY, SS_OWNERDRAW},
    },
    UI::{
        Controls::{
            InitCommonControlsEx, DRAWITEMSTRUCT, EM_SETMARGINS, ICC_BAR_CLASSES,
            INITCOMMONCONTROLSEX, ODS_DISABLED, ODS_FOCUS, ODS_SELECTED, TBM_SETPAGESIZE,
            TBM_SETPOS, TBM_SETRANGEMAX, TBS_NOTICKS,
        },
        Input::KeyboardAndMouse::{EnableWindow, GetFocus, SetFocus},
        Shell::*,
        WindowsAndMessaging::*,
    },
};

const TRAY: u32 = WM_APP + 1;
const SLIDE: u32 = WM_APP + 3;
const TBM_GETPOS: u32 = WM_USER;
const INPUT: usize = 26;
const OUTPUT: usize = 27;
const THRESHOLD: usize = 28;
const UPDATE: usize = 25;
const SHARE: usize = 40;
const WATCH: usize = 41;
mod owner;
const SHIELD: usize = 42;
const GEAR: usize = 36;
const FIXED: usize = 37;
const FIXED_LABEL: usize = 38;
const FIXED_VALUE: usize = 39;
const ROSTER_SCROLL: usize = 43;
const OFF: usize = 45;
const MANUAL: usize = 46;
const MODE_LABEL: usize = 47;
const MIC: usize = 49;
const SPEAKER: usize = 50;
const ECHO: usize = 51;
const REGISTER: usize = 52;
const DISPLAY_ID: usize = 54;
const SYSTEM_CHECK: usize = 53;
const CHANNEL: usize = 55;
const BASE: usize = 56;
const ROWS: usize = 5;
const PEER_SLIDER: usize = BASE + ROWS;
const PEER_VALUE: usize = PEER_SLIDER + 1;
const PEER_MUTE: usize = PEER_SLIDER + 2;
const COUNT: usize = PEER_MUTE + ROWS;
const TOGGLE_PEER: u32 = WM_APP + 83;
const MIC_X: i32 = WORK_INNER_X + WORK_INNER_W - 28;
const MEMBER_W: i32 = WORK_INNER_W - 34;
const MEMBER_MENU: u32 = WM_APP + 82;
const SETTINGS: usize = 18;
const CLOSE_REQUEST: usize = 19;
const ACTION: u32 = WM_APP + 2;
// Tray actions share the ACTION queue with child control ids. Keep them above
// every control id (21 is a login edit), so neither can alias the other.
const HIDE_TO_TRAY: usize = 0x7f00;
const RESTORE_WINDOW: usize = 0x7f01;
const LOGIN: usize = 10;
const JOIN: usize = 11;
const MUTE: usize = 12;
const LOGOUT: usize = 13;
const EXIT: usize = 14;
const MONITOR: usize = 15;
const MENU: usize = 16;
const INSTALL_TRAY: usize = 17;
const SETTINGS_TITLE: usize = 48;
const OPUS_LICENSE: usize = COUNT;
const FONT_LABEL: usize = 0;
const FONT_INPUT: usize = 1;
const FONT_TITLE: usize = 2;
const FONT_PRIMARY: usize = 3;
const FONT_SECTION: usize = 4;
const FONT_BUTTON: usize = 5;
const FONT_NUM: usize = 6;
pub(super) const MAIN_W: i32 = WORK_X + 247;
const AUDIO_EXTRA: i32 = 60;
const AUDIO_INNER_W: i32 = WORK_INNER_W + AUDIO_EXTRA;
pub(super) const MAIN_H: i32 = 392;
pub(super) const CONSOLE_W: i32 = 52;
const RAIL_X: i32 = (CONSOLE_W - 48) / 2;
pub(super) const WORK_X: i32 = CONSOLE_W + 1;
pub(super) const WORK_W: i32 = MAIN_W - WORK_X;
pub(super) const WORK_INNER_X: i32 = WORK_X + 8;
pub(super) const WORK_INNER_W: i32 = WORK_W - 20;
pub(super) const HEADER_H: i32 = 46;
pub(super) const FOOTER_Y: i32 = MAIN_H - 34;
pub(super) const CHAT_W: i32 = 324;
mod chat;
pub(crate) use chat::run_editor;
const CHAT: usize = 35;
pub(crate) mod paint;
use paint::{ACCENT_TEXT, BG, LIVE, SHELL, SUB, TEXT, WELL};
unsafe fn text(win: HWND) -> String {
    let mut buf = vec![0; GetWindowTextLengthW(win) as usize + 1];
    let n = GetWindowTextW(win, buf.as_mut_ptr(), buf.len() as i32);
    String::from_utf16_lossy(&buf[..n as usize])
}
unsafe fn set(win: HWND, s: &str) {
    SetWindowTextW(win, wide(s).as_ptr());
    InvalidateRect(win, null(), 1);
}
unsafe extern "system" fn proc(win: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg >= 0xc000 && msg == RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()) {
        PostMessageW(win, ACTION, INSTALL_TRAY, 0);
        return 0;
    }
    match msg {
        TRAY => {
            match l as u32 {
                WM_LBUTTONUP => {
                    PostMessageW(win, ACTION, RESTORE_WINDOW, 0);
                }
                WM_RBUTTONUP | WM_CONTEXTMENU => {
                    PostMessageW(win, ACTION, MENU, 0);
                }
                _ => {}
            }
            0
        }
        WM_CLOSE => {
            PostMessageW(win, ACTION, CLOSE_REQUEST, 0);
            0
        }
        WM_VSCROLL if l != 0 && GetDlgCtrlID(l as HWND) as usize == chat::SCROLL => {
            chat::drag_history(win, l as HWND);
            0
        }
        WM_HSCROLL | WM_VSCROLL if l != 0 => {
            // Native trackbars may dirty only the two thumb positions. Our
            // filled track changes between them too. Coalesce rapid moves
            // into the next paint of this control without erasing it first.
            let slider = l as HWND;
            InvalidateRect(slider, null(), 0);
            PostMessageW(win, SLIDE, GetDlgCtrlID(slider) as usize, 0);
            0
        }
        WM_COMMAND
            if matches!(w & 65535, 21..=23)
                && matches!((w >> 16) as u32, EN_SETFOCUS | EN_KILLFOCUS) =>
        {
            InvalidateRect(win, null(), 1);
            0
        }
        WM_COMMAND if (w >> 16) == 0 => {
            let id = w & 65535;
            if (PEER_MUTE..COUNT).contains(&id) && l != 0 {
                // Bind the click to this participant even if the roster changes before dispatch.
                PostMessageW(
                    win,
                    TOGGLE_PEER,
                    id,
                    GetWindowLongPtrW(l as HWND, GWLP_USERDATA),
                );
            } else {
                PostMessageW(win, ACTION, id, 0);
            }
            0
        }
        WM_ERASEBKGND => {
            paint::background(win, w as HDC);
            1
        }
        WM_NOTIFY if l != 0 => {
            use windows_sys::Win32::UI::Controls::{NMCUSTOMDRAW, NMHDR, NM_CUSTOMDRAW};
            let hdr = &*(l as *const NMHDR);
            let id = hdr.idFrom;
            if id == chat::HISTORY && hdr.code == windows::Win32::UI::Controls::RichEdit::EN_LINK {
                return chat::link(l);
            }
            if hdr.code == NM_CUSTOMDRAW
                && (matches!(
                    id,
                    INPUT | OUTPUT | THRESHOLD | FIXED | ROSTER_SCROLL | chat::SCROLL
                ) || id == PEER_SLIDER)
            {
                return paint::slider(&*(l as *const NMCUSTOMDRAW));
            }
            DefWindowProcW(win, msg, w, l)
        }
        WM_MEASUREITEM if l != 0 && w == 0 => {
            paint::measure_choice(
                win,
                &mut *(l as *mut windows_sys::Win32::UI::Controls::MEASUREITEMSTRUCT),
            );
            1
        }
        WM_DRAWITEM if l != 0 => {
            let item = &*(l as *const DRAWITEMSTRUCT);
            if item.CtlType == windows_sys::Win32::UI::Controls::ODT_MENU {
                paint::choice(win, item);
            } else if item.CtlType == windows_sys::Win32::UI::Controls::ODT_STATIC {
                // STATIC asks to draw synchronously on WM_SETTEXT. Keep the
                // previous complete row until paint::display handles WM_PAINT.
                InvalidateRect(item.hwndItem, null(), 0);
            } else {
                paint::button(item);
            }
            1
        }
        WM_CTLCOLORBTN | WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT => {
            let dc = w as HDC;
            let id = GetDlgCtrlID(l as HWND) as usize;
            let color = match id {
                21..=23 | chat::EDITOR | PEER_VALUE => WELL,
                SETTINGS_TITLE
                | 2
                | 8
                | 9
                | chat::TITLE
                | chat::STATUS
                | GEAR
                | JOIN
                | SHARE
                | CHAT
                | WATCH
                | SHIELD
                | CHANNEL
                | DISPLAY_ID
                | SYSTEM_CHECK
                | LOGOUT
                | MONITOR => SHELL,
                _ => BG,
            };
            SetTextColor(
                dc,
                match id {
                    9 => LIVE,
                    29..=31 | FIXED_VALUE | PEER_VALUE => ACCENT_TEXT,
                    3..=6 | 8 | 32..=34 | FIXED_LABEL | MODE_LABEL | chat::STATUS => SUB,
                    _ => TEXT,
                },
            );
            SetBkColor(dc, color);
            SetDCBrushColor(dc, color);
            GetStockObject(DC_BRUSH) as _
        }
        WM_SIZE if w == SIZE_MINIMIZED as usize => {
            PostMessageW(win, ACTION, HIDE_TO_TRAY, 0);
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(win, msg, w, l),
    }
}
unsafe fn icon(instance: HINSTANCE, size: i32) -> HICON {
    // Resource 101 is also the icon used by Explorer for the executable.
    LoadImageW(
        instance,
        101usize as *const u16,
        IMAGE_ICON,
        size,
        size,
        LR_DEFAULTCOLOR,
    )
}
type LoginResult = Result<Account, String>;
/// How `clear_channel` treats a running share or watch session.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Sharing {
    /// Leaving or ended: drop the session.
    Stop,
    /// Reconnecting: keep the session paused until the roster returns.
    Pause,
}
struct Ui {
    checking: Option<std::process::Child>,
    owner_job: Option<owner::Job>,
    invitation: Option<String>,
    dedicated: Option<voice_client::dedicated::Dedicated>,
    refresh: Instant,
    heartbeat: Option<Receiver<Result<Vec<serde_json::Value>, String>>>,

    picker: Option<(Rc<Remote>, u64)>,
    screen: Option<Rc<Remote>>,
    online: bool,
    win: HWND,
    controls: [HWND; COUNT],
    threshold_fonts: [HFONT; 2],
    configuring: bool,
    registering: bool,
    #[cfg(feature = "memory-diag")]
    diagnostic: Option<(Instant, DiagnosticStep)>,
    #[cfg(feature = "memory-diag")]
    diagnostic_subscribed: bool,
    manual_reason: Option<String>,
    updates: crate::update::windows::Updates,
    peers: Vec<(u32, String, bool)>,
    own: Option<(u32, String, bool)>,
    menus: Option<Receiver<Result<Vec<serde_json::Value>, String>>>,
    rename: Option<Receiver<std::result::Result<Option<String>, String>>>,
    names: Option<Receiver<voice_client::Names>>,
    switch: Option<usize>,
    presence: Option<Receiver<Option<voice_server::chat_wire::Feed>>>,
    live: Vec<voice_server::chat_wire::Broadcast>,
    offset: usize,
    wheel_delta: i32,
    expanded: Option<u32>,
    restore_volume: [u8; 256],
    latency: crate::Latency,
    settings: Settings,
    changed: Option<std::time::Instant>,
    chat: chat::Chat,
    tray: NOTIFYICONDATAW,
    tray_present: bool,
    monitoring: bool,
    preview: Option<Call>,
    account: Option<Account>,
    pending: Option<Receiver<LoginResult>>,
    call: Option<Call>,
    muted: bool,
    leaving: bool,
    local: bool,
}
#[cfg(feature = "memory-diag")]
enum DiagnosticStep {
    Restore(Account),
    Updates,
    Settled,
}
impl Ui {
    unsafe fn manual_login(&mut self, reason: String) {
        self.manual_reason = Some(reason);
        DestroyWindow(self.win);
    }

    #[cfg(feature = "memory-diag")]
    unsafe fn diagnostic_tick(&mut self) {
        if !matches!(self.diagnostic,Some((when,_)) if Instant::now()>=when) {
            return;
        }
        match self.diagnostic.take().unwrap().1 {
            DiagnosticStep::Restore(a) => self.login(move || a.restore()),
            DiagnosticStep::Updates => {
                crate::memory::stage("updates_begin");
                self.updates = crate::update::windows::Updates::start(false);
                self.diagnostic = Some((
                    Instant::now() + Duration::from_secs(3),
                    DiagnosticStep::Settled,
                ));
            }
            DiagnosticStep::Settled => crate::memory::stage("updates_after_3s"),
        }
    }

    unsafe fn label(&self, id: usize, s: &str) {
        if id == 24 {
            let c = self.controls[id];
            let dpi = crate::compat::dpi(self.win);
            let px = |n| n * dpi / 96;
            let height = if self.own.is_some() || self.online {
                32
            } else {
                248
            };
            let mut r = RECT::default();
            GetClientRect(c, &mut r);
            if r.bottom != px(height) {
                SetWindowPos(
                    c,
                    null_mut(),
                    0,
                    0,
                    px(if height == 32 { MEMBER_W } else { WORK_INNER_W }),
                    px(height),
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
        if id == 9 {
            // The latency subclass schedules its own non-erasing paint.
            if text(self.controls[id]) != s {
                SetWindowTextW(self.controls[id], wide(s).as_ptr());
            }
            return;
        }
        set(self.controls[id], s)
    }
    unsafe fn save(&self) {
        if self.settings.save().is_err() {
            self.label(8, "设置未能保存，当前会话仍然有效");
        }
    }
    unsafe fn display_latency(&mut self, d: Option<Duration>) {
        self.latency.update(d, Instant::now());
        self.label(9, &self.latency.label());
    }
    unsafe fn device_menu(&mut self, selection: Option<usize>) {
        let Ok(choices) = crate::audio::enumerate() else {
            self.label(8, "无法获取音频设备，请重新打开设置");
            return;
        };
        for (i, list) in choices.iter().enumerate() {
            let id = MIC + i;
            let selected = &self.settings.devices[i];
            if selection == Some(id) {
                let names: Vec<_> = list.iter().map(|(_, name)| name.clone()).collect();
                let active = list
                    .iter()
                    .position(|(key, _)| key == selected)
                    .unwrap_or(usize::MAX);
                if let Some(index) = self.choices_menu(id, &names, active) {
                    if let Some((key, _)) = list.get(index) {
                        if key != selected {
                            self.settings.devices[i] = key.clone();
                            self.save();
                            if let Some(c) = self.call.as_ref().or(self.preview.as_ref()) {
                                c.select(self.settings.devices.clone());
                            }
                        }
                    }
                }
            }
            let name = list
                .iter()
                .find(|(key, _)| *key == self.settings.devices[i])
                .map_or("设备不在线，点击更换", |(_, n)| n.as_str());
            let kind = if i == 0 { "麦克风" } else { "扬声器" };
            self.label(id, &format!("▾  {kind}  ·  {name}"));
        }
    }
    unsafe fn echo_label(&self) {
        self.label(
            ECHO,
            if self
                .settings
                .levels
                .echo
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                "● 系统回声消除 · 开"
            } else {
                "系统回声消除 · 关"
            },
        );
    }
    unsafe fn gain_controls(&self) {
        let v = &self.settings.levels;
        let mode = v.mode();
        for (id, choice, name) in [
            (OFF, GainMode::Off, "关闭"),
            (MANUAL, GainMode::Manual, "手动"),
        ] {
            let marker = if choice == mode { "● " } else { "" };
            self.label(id, &format!("{marker}{name}"));
        }
        let manual = mode == GainMode::Manual;
        for &control in &self.controls[FIXED..=FIXED_VALUE] {
            ShowWindow(control, SW_SHOW);
            EnableWindow(control, manual as i32);
        }
        if manual {
            self.label(FIXED_VALUE, &format!("+{} dB", v.fixed()));
        } else {
            self.label(FIXED_VALUE, "—");
        }
        SendMessageW(self.controls[FIXED], TBM_SETPOS, 1, v.fixed() as isize);
    }
    unsafe fn choose_stream(&mut self) {
        let Some(a) = &self.account else { return };
        let watching = self
            .screen
            .as_ref()
            .filter(|s| !s.publish)
            .map(|s| s.host.get());
        let streams: Vec<_> = self.live.iter().filter(|v| v.host != a.id).collect();
        let mut names: Vec<_> = streams
            .iter()
            .map(|s| format!("{}  ·  {}", s.room, s.name))
            .collect();
        let selected = streams.iter().position(|s| Some(s.host) == watching);
        if watching.is_some() {
            names.push("停止观看".to_string())
        }
        let index = if names.len() == 1
            || watching.is_some() && streams.len() == 1 && selected.is_some()
        {
            if watching.is_some() {
                streams.len()
            } else {
                0
            }
        } else {
            let Some(i) = self.choices_menu(WATCH, &names, selected.unwrap_or(usize::MAX)) else {
                return;
            };
            i
        };
        let Some(stream) = streams.get(index) else {
            self.screen = None;
            self.label(8, "已停止观看");
            self.screen_controls();
            return;
        };
        if Some(stream.host) == watching {
            return;
        }
        let worker = match crate::screen::Remote::new(false) {
            Ok(w) => w,
            Err(e) => {
                self.label(8, &format!("无法启动观看 · {e}"));
                return;
            }
        };
        self.screen = None;
        if worker.start(a, None, &self.peers, stream.host).is_err() {
            self.label(8, "无法连接观看进程");
        } else {
            self.screen = Some(worker);
            self.label(8, "正在连接共享服务器…");
        }
        self.screen_controls();
    }
    unsafe fn screen_controls(&self) {
        self.chat_button();
        let shown = self.account.is_some() && !self.local;
        let active = shown && self.online && !self.leaving;
        for id in [SHARE, WATCH] {
            let own = self
                .screen
                .as_ref()
                .is_some_and(|s| s.publish == (id == SHARE));
            ShowWindow(self.controls[id], if shown { SW_SHOW } else { SW_HIDE });
            EnableWindow(
                self.controls[id],
                (active
                    && (own || self.picker.is_none())
                    && (own
                        || id == WATCH
                            && (self
                                .live
                                .iter()
                                .any(|s| self.account.as_ref().is_some_and(|a| s.host != a.id))
                                || self.screen.is_some())
                        || id == SHARE && crate::compat::PUBLISH.picture && self.screen.is_none()))
                    as i32,
            );
            self.label(
                id,
                match (id == SHARE, own) {
                    (true, true) => "停止共享",
                    (false, true) if self.live.len() > 1 => "切换观看",
                    (false, true) => "停止观看",
                    (true, false) if !crate::compat::PUBLISH.picture => "系统仅可观看",
                    (true, false) => "共享屏幕",
                    _ if self.screen.is_some() => "切换",
                    _ => "观看",
                },
            );
        }
    }
    fn member_label(&self, id: u32, name: &str, muted: bool, own: bool) -> String {
        let live = if self.live.iter().any(|v| v.host == id) {
            "（直播中）"
        } else {
            ""
        };
        let me = if own { "（我）" } else { "" };
        let status = if muted { "闭麦" } else { "在线" };
        format!("{name}{live}{me}  ·  {status}")
    }
    unsafe fn scroll_to(&mut self, offset: usize) {
        let next = offset.min(self.peers.len().saturating_sub(ROWS));
        if next != self.offset && !self.configuring {
            self.offset = next;
            let expanded = self.expanded.take().is_some();
            self.draw_roster();
            if expanded {
                InvalidateRect(self.win, null(), 1);
            }
        }
    }
    unsafe fn scroll_wheel(&mut self, delta: i16) {
        // Precision wheels and touchpads may send a fraction of a detent.
        self.wheel_delta += i32::from(delta);
        let steps = self.wheel_delta / WHEEL_DELTA as i32;
        self.wheel_delta %= WHEEL_DELTA as i32;
        self.scroll_to(self.offset.saturating_add_signed(-steps as isize));
    }
    unsafe fn render_peers(&mut self) {
        self.screen_controls();
        if let Some(s) = &self.screen {
            s.roster(&self.peers)
        }
        self.draw_roster();
    }
    unsafe fn draw_roster(&mut self) {
        let visible = self.account.is_some() && !self.configuring;
        if let Some((id, name, _)) = &self.own {
            self.label(24, &self.member_label(*id, name, self.muted, true));
        } else if self.online {
            self.label(24, "已加入频道");
        }
        let len = self.peers.len();
        let limit = len.saturating_sub(ROWS);
        self.offset = self.offset.min(limit);
        let bar = self.controls[ROSTER_SCROLL];
        if visible && limit > 0 {
            if SendMessageW(bar, windows_sys::Win32::UI::Controls::TBM_GETRANGEMAX, 0, 0)
                != limit as isize
            {
                SendMessageW(bar, TBM_SETRANGEMAX, 1, limit as isize);
            }
            SendMessageW(bar, TBM_SETPOS, 1, self.offset as isize);
            ShowWindow(bar, SW_SHOW);
        } else {
            self.wheel_delta = 0;
            ShowWindow(bar, SW_HIDE);
        }
        let was_expanded = self.expanded;
        let rows = &self.peers[self.offset..len.min(self.offset + ROWS)];
        let index = self
            .expanded
            .and_then(|id| rows.iter().position(|r| r.0 == id));
        if !visible || index.is_none() || self.leaving {
            self.expanded = None;
        }
        let dpi = crate::compat::dpi(self.win);
        let px = |v: i32| v * dpi / 96;
        let place = |id: usize, y: i32| {
            let x = match id {
                MUTE | PEER_MUTE..COUNT => MIC_X,
                PEER_SLIDER => WORK_INNER_X + 10,
                PEER_VALUE => WORK_INNER_X + WORK_INNER_W - 63,
                _ => WORK_INNER_X,
            };
            SetWindowPos(
                self.controls[id],
                null_mut(),
                px(x),
                px(y),
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        };
        if visible {
            place(
                MUTE,
                if self.online || self.own.is_some() {
                    88
                } else {
                    54
                },
            );
        } else {
            ShowWindow(self.controls[MUTE], SW_HIDE);
        }
        let mut y = 120;
        for i in 0..ROWS {
            let control = BASE + i;
            if let Some((id, name, muted)) = rows.get(i).filter(|_| visible) {
                let zero = self
                    .settings
                    .levels
                    .peer(*id)
                    .is_some_and(|v| v.percent() == 0);
                let muted_name;
                let caption = if zero {
                    muted_name = format!("{name}（已静音）");
                    &muted_name
                } else {
                    name
                };
                SetWindowLongPtrW(self.controls[control], GWLP_USERDATA, *id as isize);
                self.label(control, &self.member_label(*id, caption, *muted, false));
                place(control, y);
                let mic = PEER_MUTE + i;
                SetWindowLongPtrW(self.controls[mic], GWLP_USERDATA, *id as isize);
                self.label(
                    mic,
                    if zero {
                        "取消成员静音"
                    } else {
                        "静音该成员"
                    },
                );
                EnableWindow(self.controls[mic], (self.online && !self.leaving) as i32);
                place(mic, y + 3);
                y += 34;
                if Some(*id) == self.expanded {
                    for c in [PEER_SLIDER, PEER_VALUE] {
                        place(c, y + 2);
                    }
                    y += 32;
                }
            } else {
                ShowWindow(self.controls[control], SW_HIDE);
                ShowWindow(self.controls[PEER_MUTE + i], SW_HIDE);
            }
        }
        if let Some(peer) = self.expanded {
            let p = self.settings.levels.peer(peer).map_or(100, |v| v.percent());
            self.peer_readout(p);
        } else {
            for id in [PEER_SLIDER, PEER_VALUE] {
                ShowWindow(self.controls[id], SW_HIDE);
            }
        }
        if was_expanded != self.expanded || self.expanded.is_some() {
            let roster = RECT {
                left: px(WORK_X),
                top: px(HEADER_H),
                right: px(MAIN_W),
                bottom: px(FOOTER_Y),
            };
            InvalidateRect(self.win, &roster, 1);
        }
    }
    unsafe fn member_menu(&mut self, id: usize, peer: u32) {
        if !(BASE..PEER_SLIDER).contains(&id)
            || !self.online
            || self.leaving
            || self
                .peers
                .get(self.offset + id - BASE)
                .is_none_or(|r| r.0 != peer)
        {
            return;
        }
        self.expanded = if self.expanded == Some(peer) {
            None
        } else {
            Some(peer)
        };
        self.render_peers();
        InvalidateRect(self.win, null(), 1);
    }
    unsafe fn peer_readout(&self, p: u8) {
        let slider = self.controls[PEER_SLIDER];
        if SendMessageW(slider, TBM_GETPOS, 0, 0) != p as isize {
            SendMessageW(slider, TBM_SETPOS, 1, p as isize);
            InvalidateRect(slider, null(), 0);
        }
        self.label(PEER_VALUE, &format!("{p}%"));
    }
    unsafe fn toggle_peer(&mut self, control: usize, peer: u32) {
        if !self.online
            || self.leaving
            || !(PEER_MUTE..COUNT).contains(&control)
            || IsWindowVisible(self.controls[control]) == 0
            || self
                .peers
                .get(self.offset + control - PEER_MUTE)
                .is_none_or(|r| r.0 != peer)
        {
            return;
        }
        self.peer_volume(peer, None);
    }
    unsafe fn peer_volume(&mut self, peer: u32, value: Option<u8>) {
        let Some(level) = self.settings.levels.peer(peer) else {
            return;
        };
        let old = level.percent();
        let last = &mut self.restore_volume[peer as usize - 1];
        if old > 0 {
            *last = old;
        }
        let p = value.unwrap_or(if old == 0 { *last } else { 0 });
        if old == p {
            return;
        }
        self.settings.set_peer(peer, p);
        self.changed = Some(Instant::now());
        if self.expanded == Some(peer) {
            self.peer_readout(p);
        }
        if (old == 0) != (p == 0) {
            self.render_peers();
        }
    }
    unsafe fn slide(&mut self, id: usize) {
        if id >= COUNT {
            return;
        }
        let pos = SendMessageW(self.controls[id], TBM_GETPOS, 0, 0);
        if id == ROSTER_SCROLL {
            self.scroll_to(pos as usize);
            return;
        }
        let p = pos as u8;
        if id == PEER_SLIDER {
            if let Some(peer) = self.expanded {
                self.peer_volume(peer, Some(p));
            }
            return;
        }
        if id == FIXED {
            let v = &self.settings.levels;
            if !self.configuring || v.mode() != GainMode::Manual {
                return;
            }
            v.set_fixed(p);
            self.gain_controls();
            self.changed = Some(Instant::now());
            return;
        }
        if !(INPUT..=THRESHOLD).contains(&id) {
            return;
        }

        let levels = &self.settings.levels;
        match id {
            INPUT => levels.input.set(p),
            OUTPUT => levels.output.set(p),
            _ => levels.set_threshold(p),
        }
        let label = if id == THRESHOLD {
            let db = levels.threshold_db();
            let font = self.threshold_fonts[usize::from(db.is_some())];
            SendMessageW(self.controls[id + 3], WM_SETFONT, font as usize, 0);
            db.map_or_else(|| "关闭".into(), |db| format!("{db} dB"))
        } else {
            format!("{p}%")
        };
        self.label(id + 3, &label);
        self.changed = Some(std::time::Instant::now());
    }
    /// Channel state shared by leaving, reconnecting and a closed call. The
    /// share session is released first, then the pending picker.
    unsafe fn clear_channel(&mut self, sharing: Sharing) {
        match sharing {
            Sharing::Stop => self.screen = None,
            Sharing::Pause => {
                if let Some(s) = &self.screen {
                    s.pause();
                    // The paused worker survives, so cancel its open picker.
                    if let Some((worker, id)) = &self.picker {
                        worker.cancel(*id);
                    }
                }
            }
        }
        self.picker = None;
        self.online = false;
        self.names = None;
        self.presence = None;
        self.live.clear();
        self.chat.reset(self.win);
        self.own = None;
    }
    fn can_update(&self) -> bool {
        self.pending.is_none() && !self.leaving && self.owner_job.is_none()
    }
    unsafe fn chat_button(&self) {
        EnableWindow(
            self.controls[CHAT],
            (self.online && !self.leaving && !self.local) as i32,
        );
        self.label(CHAT, &self.chat.caption());
    }
    unsafe fn update_button(&self) {
        let ready = self.updates.ready();
        ShowWindow(
            self.controls[1],
            if self.account.is_none() {
                SW_SHOW
            } else {
                SW_HIDE
            },
        );
        let was_ready = GetWindowLongW(self.controls[UPDATE], GWL_STYLE) as u32 & WS_VISIBLE != 0;
        ShowWindow(self.controls[UPDATE], if ready { SW_SHOW } else { SW_HIDE });
        if ready != was_ready {
            InvalidateRect(self.win, null(), 1);
        }
        EnableWindow(self.controls[UPDATE], (self.can_update()) as i32);
    }
    unsafe fn show(&mut self) {
        let logged = self.account.is_some();
        let owner = self.account.as_ref().is_some_and(Account::owner);
        self.configuring &= logged;
        // ShowWindow can paint each new child over the previous page before
        // fit_workspace resizes the frame. Present only the finished layout.
        // WM_SETREDRAW(TRUE) would also unhide a window parked in the tray.
        let switching = IsWindowVisible(self.win) != 0
            && IsIconic(self.win) == 0
            && ((IsWindowVisible(self.controls[MIC]) != 0) != self.configuring);
        if switching {
            SendMessageW(self.win, WM_SETREDRAW, 0, 0);
        }
        self.layout_page(logged, owner);
        if switching {
            SendMessageW(self.win, WM_SETREDRAW, 1, 0);
            RedrawWindow(
                self.win,
                null(),
                null_mut(),
                RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_ALLCHILDREN | RDW_UPDATENOW,
            );
        }
    }

    unsafe fn layout_page(&mut self, logged: bool, owner: bool) {
        ShowWindow(self.controls[SHIELD], if owner { SW_SHOW } else { SW_HIDE });
        EnableWindow(self.controls[SHIELD], self.owner_job.is_none() as i32);

        self.registering &= !logged;
        let multiple = self.account.as_ref().is_some_and(|a| a.channels.len() > 1);
        ShowWindow(
            self.controls[CHANNEL],
            if multiple && !self.configuring {
                SW_SHOW
            } else {
                SW_HIDE
            },
        );
        EnableWindow(
            self.controls[CHANNEL],
            (!self.leaving && self.menus.is_none()) as i32,
        );
        if let Some(a) = &self.account {
            if multiple {
                self.label(
                    CHANNEL,
                    &format!(
                        "{}  ▾",
                        a.channels[a.channel]["name"].as_str().unwrap_or("频道")
                    ),
                );
            }
        } else {
            self.heartbeat = None;
            self.menus = None;
            self.names = None;
            self.switch = None;
        }
        for id in [4, 5, 6, 21, 22, 23, LOGIN, REGISTER] {
            if self.controls[id].is_null() {
                continue;
            }
            let hide = logged || (id == REGISTER && self.local);
            ShowWindow(self.controls[id], if hide { SW_HIDE } else { SW_SHOW });
            EnableWindow(
                self.controls[id],
                (self.pending.is_none()
                    && self.owner_job.is_none()
                    && !((self.local || self.registering || self.dedicated.is_some()) && id == 21))
                    as i32,
            );
        }
        self.update_button();
        self.chat_button();
        ShowWindow(
            self.controls[2],
            if self.configuring || (logged && multiple) {
                SW_HIDE
            } else {
                SW_SHOW
            },
        );
        ShowWindow(self.controls[3], if logged { SW_HIDE } else { SW_SHOW });
        ShowWindow(
            self.controls[SETTINGS_TITLE],
            if self.configuring { SW_SHOW } else { SW_HIDE },
        );
        for id in [JOIN, GEAR, CHAT] {
            ShowWindow(self.controls[id], if logged { SW_SHOW } else { SW_HIDE });
        }
        for id in [7, 9, 24] {
            ShowWindow(
                self.controls[id],
                if logged && !self.configuring {
                    SW_SHOW
                } else {
                    SW_HIDE
                },
            );
        }
        for id in (26..=34).chain([
            OFF,
            MANUAL,
            MODE_LABEL,
            MIC,
            SPEAKER,
            ECHO,
            SYSTEM_CHECK,
            DISPLAY_ID,
            MONITOR,
            LOGOUT,
        ]) {
            ShowWindow(
                self.controls[id],
                if self.configuring { SW_SHOW } else { SW_HIDE },
            );
        }
        if self.configuring {
            self.echo_label();
            self.gain_controls();
        } else {
            for &control in &self.controls[FIXED..=FIXED_VALUE] {
                ShowWindow(control, SW_HIDE);
            }
        }
        self.render_peers();
        InvalidateRect(self.win, null(), 1);
        let dpi = crate::compat::dpi(self.win);
        let px = |n: i32| n * dpi / 96;
        let extra = if self.configuring { AUDIO_EXTRA } else { 0 };
        if self.chat.fit_workspace(self.win, px(MAIN_W + extra)) {
            SetWindowPos(
                self.controls[8],
                null_mut(),
                0,
                0,
                px(WORK_INNER_W + extra),
                px(30),
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
            InvalidateRect(self.win, null(), 1);
        }
        if logged {
            SetWindowPos(
                self.controls[GEAR],
                null_mut(),
                px(RAIL_X),
                px(if owner { 280 } else { 334 }),
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
            self.label(
                GEAR,
                if self.configuring {
                    "返回"
                } else {
                    "音频设置"
                },
            );
            self.label(
                2,
                if self.configuring {
                    "音频设置"
                } else {
                    "语音频道"
                },
            );
            self.label(
                JOIN,
                if self.call.is_some() {
                    "退出频道"
                } else {
                    "进入频道"
                },
            );
            self.label(MUTE, if self.muted { "解除闭麦" } else { "闭麦" });
            self.label(
                MONITOR,
                if self.monitoring {
                    "停止监听"
                } else {
                    "监听麦克风"
                },
            );
            EnableWindow(self.controls[MONITOR], (!self.leaving) as i32);
            EnableWindow(self.controls[JOIN], (!self.leaving) as i32);
            EnableWindow(self.controls[MUTE], (!self.leaving) as i32);
            EnableWindow(
                self.controls[LOGOUT],
                (self.call.is_none() && self.owner_job.is_none()) as i32,
            );
            if self.call.is_none() && !self.online {
                self.counts(None);
                self.label(24, "进入频道后显示在线成员");
            }
        } else {
            self.label(
                2,
                if self.registering {
                    "注册账号"
                } else {
                    "登录"
                },
            );
            self.label(
                3,
                if self.registering {
                    "已验证邀请，请创建账号"
                } else {
                    if self.dedicated.is_some() {
                        "专属服务器 · 登录或注册新账号"
                    } else {
                        "登录服务器或粘贴邀请码注册"
                    }
                },
            );
            if !self.controls[LOGIN].is_null() && !self.local {
                self.label(
                    REGISTER,
                    if self.registering {
                        "返回登录"
                    } else {
                        if self.dedicated.is_some() {
                            "注册账号"
                        } else {
                            "粘贴邀请码"
                        }
                    },
                );
                self.label(
                    LOGIN,
                    if self.registering {
                        "注册并登录"
                    } else {
                        "登录并记住账号"
                    },
                );
                self.label(
                    6,
                    if self.registering {
                        "密码（6–12 个字符）"
                    } else {
                        "密码"
                    },
                );
            }
        }
        InvalidateRect(self.win, null(), 1);
    }
    unsafe fn login(&mut self, work: impl FnOnce() -> LoginResult + Send + 'static) {
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        self.show();
        thread::spawn(move || {
            let _ = tx.send(work());
        });
    }
    unsafe fn start_voice(&mut self, a: Account, resume: bool) {
        self.preview = None;
        #[cfg(feature = "memory-diag")]
        crate::memory::mark("join_requested");
        self.call = Some(Call::start(
            Some((a, resume)),
            self.muted,
            self.monitoring,
            self.settings.levels.clone(),
            self.settings.devices.clone(),
        ));
        self.display_latency(None);
        self.label(8, "正在连接语音频道…");
        self.label(24, "等待服务器响应");
    }

    unsafe fn action(&mut self, id: usize) {
        match id {
            CHANNEL if !self.leaving && self.menus.is_none() && self.account.is_some() => {
                let a = self.account.clone().unwrap();
                let (tx, rx) = mpsc::channel();
                self.menus = Some(rx);
                EnableWindow(self.controls[CHANNEL], 0);
                thread::spawn(move || {
                    let _ = tx.send(a.fetch_channels());
                });
            }
            ECHO if self.configuring => {
                self.settings
                    .levels
                    .echo
                    .fetch_xor(true, std::sync::atomic::Ordering::Relaxed);
                self.echo_label();
                self.save();
            }
            MIC | SPEAKER if self.configuring => self.device_menu(Some(id)),
            DISPLAY_ID if self.configuring && self.rename.is_none() && !self.local => {
                let Some(a) = self.account.clone() else {
                    return;
                };
                let font = SendMessageW(self.controls[3], WM_GETFONT, 0, 0) as usize;
                let bold = SendMessageW(self.controls[GEAR], WM_GETFONT, 0, 0) as usize;
                let win = self.win as usize;
                let (tx, rx) = mpsc::channel();
                self.rename = Some(rx);
                // The auto-login UI thread disables the IME. A temporary dialog
                // thread keeps Chinese input available without a resident IME.
                thread::spawn(move || {
                    let input = owner::edit(
                        win as HWND,
                        font,
                        bold,
                        "修改展示 ID",
                        ["展示 ID（1–16 字，登录名不变）", "", "", ""],
                        [a.name.clone(), String::new(), String::new(), String::new()],
                    );
                    let answer = input
                        .map(|[value, ..]| {
                            a.request("me", &serde_json::json!({"display":value}).to_string())
                                .and_then(|v| {
                                    v["name"]
                                        .as_str()
                                        .map(str::to_owned)
                                        .ok_or_else(|| "修改失败".into())
                                })
                        })
                        .transpose();
                    let _ = tx.send(answer);
                });
            }
            SYSTEM_CHECK if self.account.is_some() && self.checking.is_none() => {
                match crate::health::manual() {
                    Ok(child) => {
                        self.checking = Some(child);
                        EnableWindow(self.controls[SYSTEM_CHECK], 0);
                        self.label(SYSTEM_CHECK, "检测中");
                    }
                    Err(e) => self.label(8, &format!("无法启动系统自检 · {e}")),
                }
            }
            GEAR if self.account.is_some() => {
                self.configuring = !self.configuring;
                if self.configuring {
                    self.device_menu(None);
                }
                self.show();
                SetFocus(self.controls[GEAR]);
            }
            OFF | MANUAL if self.configuring => {
                self.settings.levels.set_mode(if id == MANUAL {
                    GainMode::Manual
                } else {
                    GainMode::Off
                });
                self.gain_controls();
                self.changed = Some(Instant::now());
            }
            SHIELD if self.account.as_ref().is_some_and(Account::owner) => {
                self.manage(serde_json::json!({"action":"status"}))
            }
            REGISTER
                if self.account.is_none()
                    && self.owner_job.is_none()
                    && self.pending.is_none()
                    && !self.local
                    && !self.controls[REGISTER].is_null() =>
            {
                if !self.registering {
                    if let Some(p) = &self.dedicated {
                        let ep = p.endpoint.clone();
                        let grant = p.grant.clone();
                        self.job(move || {
                            let v = ep.request(
                                "check",
                                "",
                                0,
                                &serde_json::json!({"invite":grant}).to_string(),
                            )?;
                            if v["owner"] != false {
                                return Err("专属邀请无效".into());
                            }
                            Ok(owner::Reply::Checked(ep.scope(), ep.addr(), false))
                        });
                    } else {
                        self.paste();
                    }
                    return;
                }
                self.registering = false;
                self.invitation = None;
                self.label(23, "");
                self.label(8, "");
                self.show();
                SetFocus(
                    self.controls[if text(self.controls[22]).is_empty() {
                        22
                    } else {
                        23
                    }],
                );
            }
            LOGIN
                if self.account.is_none() && self.pending.is_none() && self.owner_job.is_none() =>
            {
                if self.controls[21].is_null() {
                    return;
                }
                let host = self
                    .dedicated
                    .as_ref()
                    .map(|p| p.endpoint.scope())
                    .or_else(|| self.invitation.clone())
                    .unwrap_or_else(|| text(self.controls[21]).trim().to_owned());
                let name = text(self.controls[22]).trim().to_owned();
                let pass = text(self.controls[23]);
                if host.is_empty() || name.is_empty() || pass.is_empty() {
                    self.label(8, "请填写服务器、用户名和密码");
                    return;
                }
                let invite = if self.registering {
                    if name.chars().count() > 32
                        || !name
                            .chars()
                            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
                    {
                        self.label(8, "用户名限 1–32 个字母、汉字、数字、下划线或短横线");
                        SetFocus(self.controls[22]);
                        return;
                    }
                    if !(6..=12).contains(&pass.chars().count()) {
                        self.label(8, "密码需为 6–12 个字符");
                        SetFocus(self.controls[23]);
                        return;
                    }
                    Some(
                        self.dedicated
                            .as_ref()
                            .map(|p| p.grant.clone())
                            .unwrap_or_default(),
                    )
                } else {
                    None
                };
                self.label(23, "");
                self.label(
                    8,
                    if self.registering {
                        "正在注册…"
                    } else {
                        "正在登录…"
                    },
                );
                self.login(move || Account::authenticate(host, name, pass, invite));
            }
            LOGOUT if self.rename.is_none() && self.call.is_none() && self.owner_job.is_none() => {
                self.preview = None;
                self.monitoring = false;
                self.tip();
                if let Some(a) = self.account.take() {
                    if !self.local {
                        Account::forget();
                    }
                    self.label(8, "正在注销…");
                    self.login(move || {
                        Err(if a.logout() {
                            "已退出登录"
                        } else {
                            "已清除本机登录，服务端注销未确认"
                        }
                        .into())
                    });
                }
            }
            CHAT if self.online && !self.leaving => {
                if let Some(a) = &self.account {
                    if let Err(e) = self.chat.toggle(self.win, a) {
                        self.label(8, e)
                    }
                    self.chat_button();
                }
            }
            chat::COMPOSE | chat::SEND | chat::OLDER | chat::LATEST
                if self.online && !self.leaving =>
            {
                if let Some(a) = &self.account {
                    self.chat.action(id, a)
                }
            }
            WATCH
                if self.online
                    && !self.leaving
                    && !self.local
                    && self.screen.as_ref().is_none_or(|s| !s.publish) =>
            {
                self.choose_stream();
            }
            SHARE | WATCH if self.online && !self.leaving && !self.local => {
                if let Some(s) = &self.screen {
                    if s.publish == (id == SHARE) {
                        self.screen = None;
                        self.picker = None;
                        self.label(8, "共享连接已停止");
                    } else if s.publish && id == WATCH && self.picker.is_none() {
                        match s.pick(self.win as isize) {
                            Ok(p) => {
                                self.picker = Some((s.clone(), p));
                                self.label(8, "选择新的共享画面");
                            }
                            Err(e) => self.label(8, &format!("无法切换 · {e}")),
                        }
                    }
                } else if let Some(a) = &self.account {
                    if self.picker.is_some() {
                        return;
                    }
                    if id == SHARE {
                        let cap = &a.channels[a.channel];
                        let choices = [[72u8, 30u8], [72, 60], [108, 30], [108, 60]]
                            .into_iter()
                            .filter(|q| {
                                u64::from(q[0]) * 10 <= cap["height"].as_u64().unwrap_or(720)
                                    && u64::from(q[1]) <= cap["fps"].as_u64().unwrap_or(30)
                            })
                            .collect::<Vec<_>>();
                        let labels = choices
                            .iter()
                            .map(|q| format!("{}p   {} FPS", u16::from(q[0]) * 10, q[1]))
                            .collect::<Vec<_>>();
                        let selected = choices.iter().position(|q| q == &a.quality).unwrap_or(0);
                        let Some(i) = self.choices_menu(SHARE, &labels, selected) else {
                            return;
                        };
                        let audio = if crate::compat::PUBLISH.sound {
                            vec!["共享系统声音（排除通话）".into(), "仅共享画面".into()]
                        } else {
                            vec!["仅画面（系统无法排除通话）".into()]
                        };
                        let Some(sound) = self.choices_menu(
                            SHARE,
                            &audio,
                            usize::from(crate::compat::PUBLISH.sound && !a.system_sound),
                        ) else {
                            return;
                        };
                        let limits = crate::upload::LIMITS;
                        let labels = limits
                            .iter()
                            .map(|&v| format!("视频总码率上限 · {}", crate::upload::label(v)))
                            .collect::<Vec<_>>();
                        let selected = limits.iter().position(|&v| v == a.upload_mbps).unwrap_or(0);
                        let Some(rate) = self.choices_menu(SHARE, &labels, selected) else {
                            return;
                        };
                        let a = self.account.as_mut().unwrap();
                        a.upload_mbps = limits[rate];
                        a.system_sound = crate::compat::PUBLISH.sound && sound == 0;
                        a.quality = choices[i];
                        match Remote::new(true)
                            .and_then(|s| s.pick(self.win as isize).map(|id| (s, id)))
                        {
                            Ok(p) => {
                                self.picker = Some(p);
                                self.label(8, "请选择共享窗口或显示器");
                            }
                            Err(e) => self.label(8, &format!("无法选择窗口 · {e}")),
                        }
                    }
                }
                self.screen_controls();
            }
            JOIN if !self.leaving => {
                if self.call.is_some() {
                    self.clear_channel(Sharing::Stop);
                    #[cfg(feature = "memory-diag")]
                    crate::memory::mark("leave_requested");
                    self.leaving = true;
                    if let Some(call) = &self.call {
                        call.stop();
                    }
                    self.display_latency(None);
                    self.label(8, "正在退出…");
                } else if let Some(a) = &self.account {
                    self.start_voice(a.clone(), false);
                }
                self.show();
                self.tip();
            }
            MONITOR if self.account.is_some() && !self.leaving => {
                self.monitoring = !self.monitoring;
                if let Some(c) = &self.call {
                    c.monitor(self.monitoring);
                } else if self.monitoring {
                    // A preview has no account or transport, and is always send-muted.
                    self.preview = Some(Call::start(
                        None,
                        true,
                        true,
                        self.settings.levels.clone(),
                        self.settings.devices.clone(),
                    ));
                } else {
                    self.preview = None;
                }
                self.show();
                self.label(
                    8,
                    match (self.monitoring, self.call.is_some(), self.muted) {
                        (true, false, _) => "本地监听 B4 降噪效果 · 未加入频道",
                        (true, true, true) => "监听中 · 已闭麦，仅自己可听见",
                        (true, true, false) => "监听中 · 麦克风已开启",
                        (false, true, true) => "已停止监听 · 已闭麦",
                        (false, true, false) => "已停止监听 · 麦克风已开启",
                        (false, false, _) => "已停止监听",
                    },
                );
                self.tip();
            }
            MUTE if self.account.is_some() && !self.leaving => {
                self.muted = !self.muted;
                if let Some(c) = &self.call {
                    c.toggle()
                }
                self.show();
                self.label(
                    8,
                    if self.muted {
                        "已闭麦"
                    } else if self.call.is_some() {
                        "麦克风已开启"
                    } else {
                        "加入频道时开启麦克风"
                    },
                );
                self.tip();
            }
            SETTINGS | CLOSE_REQUEST => {
                if id == SETTINGS || self.settings.close == Close::Ask {
                    if IsWindowVisible(self.win) == 0 {
                        self.action(RESTORE_WINDOW);
                    }
                    let Some(choice) = close_dialog::choose(
                        self.win,
                        SendMessageW(self.controls[8], WM_GETFONT, 0, 0) as usize,
                    ) else {
                        return;
                    };
                    self.settings.close = choice;
                    self.save();
                }
                if id == CLOSE_REQUEST {
                    match self.settings.close {
                        Close::Tray => self.action(HIDE_TO_TRAY),
                        Close::Exit => self.action(EXIT),
                        Close::Ask => {}
                    }
                }
            }
            UPDATE if self.updates.ready() => {
                if !self.can_update() {
                    return;
                }
                if self.call.is_some() || self.monitoring {
                    let msg = if self.call.is_some() {
                        "更新会短暂中断通话。登录恢复后将尝试重入原频道并保留闭麦状态。共享、观看和监听会停止，需手动重新开启。现在更新吗？"
                    } else {
                        "更新会停止麦克风监听并重启客户端。现在更新吗？"
                    };
                    if MessageBoxW(
                        self.win,
                        wide(msg).as_ptr(),
                        wide("立即更新").as_ptr(),
                        MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION,
                    ) != IDYES
                        || !self.can_update()
                    {
                        return;
                    }
                }
                let call = self.account.as_ref().filter(|_| self.call.is_some());
                if self.updates.request_restart(call, self.muted) {
                    self.action(EXIT)
                }
            }
            EXIT => {
                DestroyWindow(self.win);
            }
            OPUS_LICENSE => {
                MessageBoxW(
                    self.win,
                    wide(include_str!("../Opus-COPYING.txt")).as_ptr(),
                    wide("Opus · BSD-3-Clause").as_ptr(),
                    MB_OK,
                );
            }
            MENU => self.menu(),
            INSTALL_TRAY => {
                self.tray_present = false;
                self.tip();
                if !self.tray_present && IsWindowVisible(self.win) == 0 {
                    self.action(RESTORE_WINDOW);
                }
            }
            HIDE_TO_TRAY => {
                self.tip();
                if self.tray_present {
                    ShowWindow(self.win, SW_HIDE);
                }
            }
            RESTORE_WINDOW => {
                ShowWindow(self.win, SW_RESTORE);
                self.show();
                SetForegroundWindow(self.win);
            }
            _ => {}
        }
    }
    unsafe fn tip(&mut self) {
        let state = if self.call.is_none() {
            "未加入频道"
        } else if self.muted {
            "已闭麦"
        } else {
            "麦克风开启"
        };
        let s = wide(&format!(
            "OpenVoice · {state}{}",
            if self.monitoring { " · 监听中" } else { "" }
        ));
        self.tray.szTip[..s.len()].copy_from_slice(&s);
        if !self.tray_present || Shell_NotifyIconW(NIM_MODIFY, &self.tray) == 0 {
            self.tray_present = Shell_NotifyIconW(NIM_ADD, &self.tray) != 0;
        }
    }
    unsafe fn menu(&mut self) {
        let m = CreatePopupMenu();
        if m.is_null() {
            return;
        }
        AppendMenuW(m, MF_STRING, RESTORE_WINDOW, wide("显示窗口").as_ptr());
        AppendMenuW(m, MF_SEPARATOR, 0, null());
        let flags = if self.leaving || self.account.is_none() {
            MF_GRAYED
        } else {
            MF_STRING
        };
        AppendMenuW(
            m,
            flags,
            JOIN,
            wide(if self.call.is_some() {
                "退出频道"
            } else {
                "加入频道"
            })
            .as_ptr(),
        );
        AppendMenuW(
            m,
            flags,
            MUTE,
            wide(if self.muted { "解除闭麦" } else { "闭麦" }).as_ptr(),
        );
        AppendMenuW(
            m,
            flags,
            MONITOR,
            wide(if self.monitoring {
                "停止监听"
            } else {
                "监听麦克风"
            })
            .as_ptr(),
        );
        AppendMenuW(m, MF_SEPARATOR, 0, null());
        AppendMenuW(
            m,
            MF_GRAYED,
            0,
            wide(&format!(
                "v{} · {}",
                crate::update::VERSION,
                self.updates.status
            ))
            .as_ptr(),
        );
        if self.updates.ready() {
            let can_install = self.can_update();
            AppendMenuW(
                m,
                if can_install { MF_STRING } else { MF_GRAYED },
                UPDATE,
                wide("立即更新并重启").as_ptr(),
            );
        }
        AppendMenuW(m, MF_STRING, SETTINGS, wide("关闭窗口时…").as_ptr());
        AppendMenuW(m, MF_STRING, OPUS_LICENSE, wide("Opus 开源许可").as_ptr());
        AppendMenuW(m, MF_STRING, EXIT, wide("关闭应用").as_ptr());
        let mut p = POINT::default();
        GetCursorPos(&mut p);
        SetForegroundWindow(self.win);
        let id = TrackPopupMenu(
            m,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            p.x,
            p.y,
            0,
            self.win,
            null(),
        );
        DestroyMenu(m);
        PostMessageW(self.win, WM_NULL, 0, 0);
        if id > 0 {
            self.action(id as usize);
        }
    }
    unsafe fn choices_menu(&self, id: usize, items: &[String], selected: usize) -> Option<usize> {
        paint::choices(self.win, id, items, selected)
    }
    unsafe fn counts(&self, members: Option<usize>) {
        let Some(a) = &self.account else { return };
        let Some(c) = a.channels.get(a.channel) else {
            return;
        };
        let n = members
            .map(|n| n as u64)
            .unwrap_or_else(|| c["online"].as_u64().unwrap_or_default());
        self.label(
            7,
            &format!(
                "全服 {}/{}  ·  频道 {}",
                c["server_online"], c["server_limit"], n
            ),
        );
    }
    unsafe fn tick(&mut self) {
        if self
            .checking
            .as_mut()
            .is_some_and(|p| !matches!(p.try_wait(), Ok(None)))
        {
            self.checking = None;
            self.label(SYSTEM_CHECK, "自检");
            EnableWindow(self.controls[SYSTEM_CHECK], 1);
        }
        self.owner_tick();
        if !self.local
            && self.heartbeat.is_none()
            && self.refresh.elapsed() >= Duration::from_secs(25)
        {
            if let Some(a) = self.account.clone() {
                let (tx, rx) = mpsc::channel();
                self.heartbeat = Some(rx);
                self.refresh = Instant::now();
                thread::spawn(move || {
                    let _ = tx.send(a.fetch_channels());
                });
            }
        }
        if let Some(result) = self.heartbeat.as_ref().and_then(|r| r.try_recv().ok()) {
            self.heartbeat = None;
            match result {
                Ok(list) => {
                    if let Some(a) = self.account.as_mut() {
                        if a.channel >= list.len() {
                            self.picker = None;
                            self.screen = None;
                            a.channel = 0;
                        }
                        {
                            let changed = a.channels != list;
                            a.channels = list;
                            if changed {
                                self.show();
                            }
                            self.counts(self.online.then_some(self.peers.len() + 1));
                        }
                    }
                }
                Err(e) if (e == EXPIRED || e == "服务器在线人数已满") && self.call.is_none() =>
                {
                    self.account = None;
                    self.manual_login(e);
                    return;
                }
                Err(e) => {
                    self.label(8, &e);
                }
            }
        }
        if let Some(result) = self.menus.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.menus = None;
            EnableWindow(self.controls[CHANNEL], 1);
            match result {
                Ok(channels) if self.account.is_some() && !self.configuring && !self.leaving => {
                    let current = self.account.as_ref().unwrap().channel;
                    let labels = channels
                        .iter()
                        .map(|c| {
                            format!(
                                "{}   {}/{}",
                                c["name"].as_str().unwrap_or("?"),
                                c["online"],
                                c["capacity"]
                            )
                        })
                        .collect::<Vec<_>>();
                    if let Some(i) = self.choices_menu(CHANNEL, &labels, current) {
                        if current != i {
                            if channels[i]["occupied_by_me"] != true
                                && channels[i]["online"].as_u64()
                                    >= channels[i]["capacity"].as_u64()
                            {
                                self.label(8, "频道已满");
                            } else {
                                self.account.as_mut().unwrap().channels = channels;
                                if self.call.is_some() {
                                    self.switch = Some(i);
                                    self.action(JOIN);
                                } else {
                                    self.account.as_mut().unwrap().channel = i;
                                    self.action(JOIN);
                                }
                            }
                        }
                    }
                }
                Err(e) => self.label(8, &e),
                _ => (),
            }
        }
        if let Some(result) = self.rename.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.rename = None;
            match result {
                Ok(Some(name)) => {
                    if let Some(a) = &mut self.account {
                        a.name.clone_from(&name);
                    }
                    if let Some((_, own, _)) = &mut self.own {
                        *own = name;
                    }
                    self.render_peers();
                    self.label(8, "展示 ID 已修改，登录用户名不变");
                }
                Err(e) => self.label(8, &e),
                _ => (),
            }
        }
        if let Some(map) = self.names.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.names = None;
            for (id, name, _) in &mut self.peers {
                if let Some(new) = map.get(id) {
                    name.clone_from(new);
                }
            }
            self.render_peers();
        }
        #[cfg(feature = "memory-diag")]
        self.diagnostic_tick();
        #[cfg(feature = "memory-diag")]
        crate::memory::state(
            self.online,
            self.muted,
            self.monitoring,
            self.settings
                .levels
                .echo
                .load(std::sync::atomic::Ordering::Relaxed),
            self.screen.is_some(),
        );
        if let Some(feed) = self.presence.as_ref().and_then(|rx| rx.try_iter().last()) {
            if let Some(feed) = feed {
                let mut renamed = false;
                for (id, name, _) in self.peers.iter_mut().chain(self.own.iter_mut()) {
                    if let Some(alias) = feed.aliases.get(id).filter(|v| *v != name) {
                        name.clone_from(alias);
                        renamed = true;
                    }
                }
                if let Some(a) = &mut self.account {
                    if let Some(n) = feed.aliases.get(&a.id) {
                        a.name.clone_from(n);
                    }
                }
                if renamed {
                    self.render_peers();
                }
                if self.chat.notice(feed.head) {
                    self.chat_button();
                }
                if self.screen.as_ref().is_some_and(|s| {
                    !s.publish && !feed.streams.iter().any(|v| v.host == s.host.get())
                }) {
                    self.screen = None;
                    self.label(8, "直播已结束");
                }
                if self.live != feed.streams {
                    self.live = feed.streams;
                    self.render_peers();
                }
            } else if !self.live.is_empty() {
                self.live.clear();
                self.render_peers();
            }
        }
        if let Some(a) = &self.account {
            self.chat.poll(a);
        }
        if let Some(result) = self.picker.as_ref().and_then(|(p, id)| p.poll(*id)) {
            let (worker, id) = self.picker.take().unwrap();
            let mut confirmed = false;
            if let Ok(Some(title)) = &result {
                if self.online && !self.leaving {
                    let sound = if self.account.as_ref().is_some_and(|a| a.system_sound) {
                        "包含其他应用的声音，排除本客户端通话。"
                    } else {
                        "仅共享画面。"
                    };
                    let text = format!(
                        "共享「{title}」？服务器内所有成员均可观看（需加入语音频道）。\n\n{sound}"
                    );
                    confirmed = MessageBoxW(
                        self.win,
                        wide(&text).as_ptr(),
                        wide("确认共享").as_ptr(),
                        MB_YESNO | MB_DEFBUTTON2 | MB_ICONINFORMATION,
                    ) == IDYES;
                }
            }
            if !confirmed {
                worker.cancel(id);
                self.label(
                    8,
                    if let Err(reason) = &result {
                        reason.as_str()
                    } else if self.screen.is_some() {
                        "已取消切换，原共享继续"
                    } else {
                        "已取消共享"
                    },
                );
            } else if let Some(s) = &self.screen {
                if !Rc::ptr_eq(s, &worker) || s.switch(id).is_err() {
                    self.label(8, "切换失败，保留原画面");
                }
            } else if let Some(a) = &self.account {
                if worker.start(a, Some(id), &self.peers, 0).is_ok() {
                    self.screen = Some(worker);
                    self.label(8, "正在连接共享服务器…");
                } else {
                    self.label(8, "共享进程启动失败，请重试");
                }
            }
            self.screen_controls();
        }
        if let Some(s) = &self.screen {
            while let Ok(status) = s.status.try_recv() {
                self.label(8, &status);
            }
            let msg = match s.done.try_recv() {
                Ok(Ok(())) => Some("共享已结束".to_owned()),
                Ok(Err(e)) => Some(e),
                Err(TryRecvError::Disconnected) => Some("共享线程已停止".to_owned()),
                _ => None,
            };
            if let Some(msg) = msg {
                self.picker = None;
                self.screen = None;
                self.label(8, &msg);
                self.screen_controls();
            }
        }
        #[cfg(feature = "memory-diag")]
        if let Some(title) = crate::memory::title() {
            set(self.win, &title);
        }
        if self.updates.poll() {
            self.update_button();
            set(self.win, &format!("OpenVoice · {}", self.updates.status));
        }
        if self.call.is_some() && self.latency.expire(Instant::now()) {
            self.label(9, "");
        }
        let volume = crate::screen::VOLUME.percent();
        if self.settings.share_volume != volume {
            self.settings.share_volume = volume;
            self.changed = Some(Instant::now());
        }
        if self.changed.is_some_and(|t| t.elapsed().as_millis() >= 400) {
            self.save();
            self.changed = None;
        }
        if let Some(rx) = &self.pending {
            let result = match rx.try_recv() {
                Ok(x) => x,
                Err(TryRecvError::Empty) => return,
                Err(_) => Err("登录任务中断".into()),
            };
            self.pending = None;
            match result {
                Ok(a) => {
                    #[cfg(feature = "memory-diag")]
                    crate::memory::stage("login_response");

                    if !self.local && !self.controls[21].is_null() {
                        self.account = Some(a);
                        self.manual_login(String::new());
                        return;
                    }
                    let saved = self.local || a.save();
                    #[cfg(feature = "memory-diag")]
                    crate::memory::stage("credentials_saved");
                    self.restore_volume.fill(100);
                    self.settings.select(&a.endpoint.scope(), a.id);
                    if !self.controls[21].is_null() {
                        self.label(21, &a.host);
                    }
                    self.refresh = Instant::now();
                    let first = a.owner() && a.title().is_empty();
                    self.invitation = None;
                    self.account = Some(a);
                    if first {
                        PostMessageW(self.win, ACTION, SHIELD, 0);
                    }
                    #[cfg(feature = "memory-diag")]
                    {
                        crate::memory::stage("login_ready");
                        if !self.local && !self.diagnostic_subscribed {
                            self.diagnostic_subscribed = true;
                            self.diagnostic = Some((
                                Instant::now() + Duration::from_secs(2),
                                DiagnosticStep::Updates,
                            ));
                        }
                    }

                    self.display_latency(None);
                    self.label(
                        8,
                        if self.muted {
                            "当前已闭麦 · 建议佩戴耳机"
                        } else if saved {
                            "B4 降噪已启用  ·  建议佩戴耳机"
                        } else {
                            "已登录，无法保存登录凭据"
                        },
                    );
                }
                Err(e) => {
                    if e == EXPIRED && !self.local {
                        Account::forget();
                    }
                    if self.controls[21].is_null() {
                        self.manual_login(e);
                        return;
                    }
                    self.label(8, &e);
                }
            }
            self.show();
            if self.controls[21].is_null() {
                if let Some(muted) = self
                    .account
                    .as_mut()
                    .and_then(crate::update::windows::rejoin)
                {
                    self.muted = muted;
                    if let Some(a) = self.account.clone() {
                        self.start_voice(a, true);
                        self.show();
                        self.tip();
                    }
                }
            }
            SetFocus(self.controls[if self.account.is_some() { JOIN } else { 22 }]);
        }
        if let Some(c) = &self.preview {
            let error = match c.rx.try_recv() {
                Ok(Notice::Device(s)) => {
                    self.label(8, &s);
                    None
                }
                Ok(Notice::End(e)) => Some(e),
                Err(TryRecvError::Disconnected) => Some("监听线程已停止".to_owned()),
                _ => None,
            };
            if let Some(e) = error {
                self.preview = None;
                self.monitoring = false;
                self.show();
                self.tip();
                self.label(8, &e);
            }
        }
        while let Some(call) = &self.call {
            let notice = match call.rx.try_recv() {
                Ok(x) => x,
                Err(TryRecvError::Empty) => break,
                Err(_) => Notice::End("音频线程已停止".into()),
            };
            match notice {
                Notice::Device(s) => self.label(8, &s),
                Notice::Latency(d) => {
                    if !self.leaving {
                        self.display_latency(Some(d));
                    }
                }
                Notice::Status(s) => {
                    self.clear_channel(Sharing::Pause);
                    self.display_latency(None);
                    self.peers.clear();
                    self.render_peers();
                    self.counts(None);
                    self.label(24, "正在恢复连接");
                    self.label(8, &s);
                }
                Notice::Roster(members, names) => {
                    #[cfg(feature = "memory-diag")]
                    if !self.online {
                        crate::memory::stage("channel_ready");
                    }
                    self.online = !self.leaving;
                    if self.online && !self.local && self.presence.is_none() {
                        self.presence = self.account.clone().map(crate::screen::presence);
                    }
                    self.counts(Some(members.len()));
                    let mut names = names;
                    for (id, name, _) in &self.peers {
                        names.entry(*id).or_insert_with(|| name.clone());
                    }
                    if self.online && members.keys().any(|id| !names.contains_key(id)) {
                        if let Some(a) = self.account.clone() {
                            let (tx, rx) = mpsc::channel();
                            self.names = Some(rx);
                            thread::spawn(move || {
                                let _ = tx.send(a.names().unwrap_or_default());
                            });
                        }
                    }
                    self.peers.clear();
                    for (id, muted) in members {
                        let name = names
                            .get(&id)
                            .cloned()
                            .unwrap_or_else(|| format!("用户 {id}"));

                        if self.account.as_ref().is_some_and(|a| a.id == id) {
                            self.own = Some((id, name, muted));
                        } else {
                            self.peers.push((id, name, muted));
                        }
                    }
                    self.render_peers();
                    if self.online {
                        if let Some(s) = &self.screen {
                            s.resume();
                        }
                    }
                    self.label(
                        8,
                        if self.muted {
                            "已连接  ·  已闭麦"
                        } else {
                            "已连接  ·  麦克风开启  ·  B4 降噪"
                        },
                    );
                    self.tip();
                }
                Notice::End(s) => {
                    #[cfg(feature = "memory-diag")]
                    crate::memory::stage("channel_closed");

                    self.clear_channel(Sharing::Stop);
                    self.call = None;
                    self.display_latency(None);
                    self.peers.clear();
                    self.render_peers();
                    self.monitoring = false;
                    self.leaving = false;
                    self.offset = 0;
                    self.wheel_delta = 0;
                    if let Some(i) = self.switch.take().filter(|_| s != EXPIRED) {
                        if let Some(a) = self.account.as_mut() {
                            a.channel = i;
                            self.action(JOIN);
                            return;
                        }
                    }
                    if s == EXPIRED {
                        self.account = None;
                        if !self.local {
                            Account::forget();
                        }
                    }
                    if s == EXPIRED && self.controls[21].is_null() {
                        self.manual_login(s);
                        return;
                    }
                    self.label(8, &s);
                    self.show();
                    self.tip();
                }
            }
        }
    }
}
struct Manual {
    signed_in: Option<Account>,
    host: String,
    reason: String,
    updates: crate::update::windows::Updates,
    #[cfg(feature = "memory-diag")]
    subscribed: bool,
}

/// Local test roles and the startup probe skip update startup and saved credentials.
fn interactive_mode(mode: Option<&str>) -> bool {
    !matches!(
        mode,
        Some("--local-speaker" | "--local-listener" | "--check-startup")
    )
}

/// Footer text of a local test window: its role, and that no login is saved.
fn local_status(listener: bool) -> &'static str {
    if listener {
        "本机测试 · 收听端 · 不保存凭据"
    } else {
        "本机测试 · 发言端 · 不保存凭据"
    }
}

pub fn run() {
    let interactive = interactive_mode(std::env::args().nth(1).as_deref());
    if interactive {
        crate::update::windows::startup();
    }
    #[cfg(feature = "memory-diag")]
    crate::memory::stage("credentials_begin");
    let mut saved = interactive.then(Account::saved).flatten();
    #[cfg(feature = "memory-diag")]
    crate::memory::stage("credentials_read");
    let mut fallback = None;
    loop {
        // A login form gets its own short-lived input thread. A channel never
        // inherits that thread's IME state or hidden login controls.
        let next = thread::spawn(move || {
            if saved.is_some() {
                use windows_sys::Win32::{
                    System::Threading::GetCurrentThreadId, UI::Input::Ime::ImmDisableIME,
                };
                let _disabled = unsafe { ImmDisableIME(GetCurrentThreadId()) != 0 };
                #[cfg(feature = "memory-diag")]
                crate::memory::stage(if _disabled {
                    "ime_disabled"
                } else {
                    "ime_disable_failed"
                });
            } else {
                #[cfg(feature = "memory-diag")]
                crate::memory::stage("interactive_login");
            }
            run_window(saved, &mut fallback);
            fallback
        })
        .join()
        .expect("voice UI");
        let Some(mut handoff) = next else { return };
        saved = handoff.signed_in.take();
        fallback = Some(handoff);
    }
}
fn run_window(saved: Option<Account>, fallback: &mut Option<Manual>) {
    let automatic = saved.is_some();
    let host = saved.as_ref().map(|a| a.host.clone()).unwrap_or_default();
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { windows::Win32::System::Com::CoUninitialize() }
        }
    }
    unsafe {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
        let _apartment = CoInitializeEx(None, COINIT_APARTMENTTHREADED)
            .ok()
            .ok()
            .map(|_| Apartment);
        crate::compat::init_dpi();
        let common = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_BAR_CLASSES,
        };
        InitCommonControlsEx(&common);
        let dpi = crate::compat::system_dpi();
        let px = |n: i32| n * dpi / 96;
        let instance = GetModuleHandleW(null());
        let class = wide("OpenVoiceV1");
        let app_icon = icon(instance, GetSystemMetrics(SM_CXICON));
        let small_icon = icon(instance, GetSystemMetrics(SM_CXSMICON));
        let brush = CreateSolidBrush(BG);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            hIconSm: small_icon,
            lpfnWndProc: Some(proc),
            hInstance: instance,
            hIcon: app_icon,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: brush,
            lpszClassName: class.as_ptr(),
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let style = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
        let mut r = RECT {
            left: 0,
            top: 0,
            right: px(MAIN_W),
            bottom: px(MAIN_H),
        };
        AdjustWindowRect(&mut r, style, 0);
        let win = CreateWindowExW(
            0,
            class.as_ptr(),
            wide(if cfg!(feature = "memory-diag") {
                "OpenVoice · 内存诊断"
            } else {
                "OpenVoice"
            })
            .as_ptr(),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            r.right - r.left,
            r.bottom - r.top,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        if win.is_null() {
            if std::env::args().nth(1).as_deref() == Some("--check-startup") {
                std::process::exit(1);
            }
            MessageBoxW(
                null_mut(),
                wide("窗口初始化失败").as_ptr(),
                wide("OpenVoice").as_ptr(),
                MB_ICONERROR,
            );
            return;
        }
        paint::caption(win);
        let font_px = |n: i32| (n * dpi + 48) / 96;
        let fonts = [
            (13, 400, "Microsoft YaHei UI"),
            (14, 400, "Microsoft YaHei UI"),
            (20, 700, "Microsoft YaHei UI"),
            (15, 700, "Microsoft YaHei UI"),
            (13, 700, "Microsoft YaHei UI"),
            (13, 600, "Microsoft YaHei UI"),
            (13, 600, "Segoe UI"),
        ]
        .map(|(size, weight, face)| {
            CreateFontW(
                -font_px(size),
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                1,
                4,
                0,
                6,
                0,
                wide(face).as_ptr(),
            )
        });
        let local_name = std::env::args().nth(1).and_then(|arg| match arg.as_str() {
            "--local-speaker" => Some("speaker"),
            "--local-listener" => Some("listener"),
            _ => None,
        });
        let probe = std::env::args().nth(1).as_deref() == Some("--check-startup");
        let mut ui = Ui {
            checking: None,
            win,
            owner_job: None,
            invitation: None,
            dedicated: if local_name.is_none() {
                crate::api::dedicated()
            } else {
                None
            },
            controls: [null_mut(); COUNT],
            threshold_fonts: [fonts[FONT_BUTTON], fonts[FONT_NUM]],
            configuring: false,
            registering: false,
            #[cfg(feature = "memory-diag")]
            diagnostic: None,
            #[cfg(feature = "memory-diag")]
            diagnostic_subscribed: false,
            manual_reason: None,
            updates: crate::update::windows::Updates::start(
                cfg!(test)
                    || cfg!(feature = "memory-diag")
                    || fallback.is_some()
                    || local_name.is_some()
                    || probe,
            ),
            picker: None,
            screen: None,
            online: false,
            peers: Vec::new(),
            own: None,
            refresh: Instant::now(),
            heartbeat: None,
            menus: None,
            rename: None,
            names: None,
            switch: None,
            presence: None,
            live: Vec::new(),
            offset: 0,
            wheel_delta: 0,
            expanded: None,
            restore_volume: [100; 256],
            latency: crate::Latency::default(),
            settings: Settings::load(local_name.unwrap_or("settings")),
            changed: None,
            chat: Default::default(),
            tray: NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: win,
                uID: 1,
                uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
                uCallbackMessage: TRAY,
                hIcon: small_icon,
                ..Default::default()
            },
            tray_present: false,
            monitoring: false,
            preview: None,
            account: None,
            pending: None,
            call: None,
            muted: local_name == Some("listener"),
            local: local_name.is_some(),
            leaving: false,
        };
        crate::screen::VOLUME.set(ui.settings.share_volume);
        let mut add = |id: usize, s: &str, x, y, w, h, font: usize| {
            if automatic && matches!(id, 4..=6 | 21..=23 | LOGIN | REGISTER) {
                return;
            }
            let (class, flags) = match id {
                CHAT | SHIELD | CHANNEL | SHARE | WATCH | UPDATE | ECHO | MIC | SPEAKER
                | REGISTER | LOGIN | JOIN | MUTE | MONITOR | LOGOUT | GEAR | DISPLAY_ID
                | SYSTEM_CHECK | OFF | MANUAL => ("BUTTON", WS_TABSTOP | BS_OWNERDRAW as u32),
                INPUT | OUTPUT | THRESHOLD | FIXED => {
                    ("msctls_trackbar32", WS_TABSTOP | TBS_NOTICKS)
                }
                21..=23 => (
                    "EDIT",
                    WS_TABSTOP
                        | ES_AUTOHSCROLL as u32
                        | if id == 23 { ES_PASSWORD as u32 } else { 0 },
                ),
                ROSTER_SCROLL => (
                    "msctls_trackbar32",
                    WS_TABSTOP | TBS_NOTICKS | windows_sys::Win32::UI::Controls::TBS_VERT,
                ),
                PEER_SLIDER => ("msctls_trackbar32", WS_TABSTOP | TBS_NOTICKS),
                8 => ("STATIC", 0x80),
                29..=31 | FIXED_VALUE => ("STATIC", 0x0282),
                PEER_VALUE => ("STATIC", 0x0282),
                PEER_MUTE..COUNT => ("BUTTON", WS_TABSTOP | BS_OWNERDRAW as u32),
                1 | 24 => ("STATIC", SS_OWNERDRAW),
                x if (BASE..PEER_SLIDER).contains(&x) => ("STATIC", SS_OWNERDRAW | SS_NOTIFY),
                _ => ("STATIC", 0x4280),
            };
            let c = CreateWindowExW(
                0,
                wide(class).as_ptr(),
                wide(s).as_ptr(),
                WS_CHILD | WS_VISIBLE | flags,
                px(x),
                px(y),
                px(w),
                px(h),
                win,
                id as _,
                instance,
                null(),
            );
            if probe && c.is_null() {
                std::process::exit(1);
            }
            SendMessageW(c, WM_SETFONT, fonts[font] as usize, 1);
            if matches!(id, 21..=23) {
                SendMessageW(c, EM_SETMARGINS, 3, (px(9) * 65537) as isize);
            }
            if id == ROSTER_SCROLL {
                SendMessageW(c, TBM_SETPAGESIZE, 0, 1);
            }
            if id == FIXED || id == PEER_SLIDER {
                SendMessageW(
                    c,
                    TBM_SETRANGEMAX,
                    0,
                    match id {
                        FIXED => 24,
                        _ => 200,
                    },
                );
                SendMessageW(c, TBM_SETPAGESIZE, 0, if id >= BASE { 10 } else { 2 });
            }
            if matches!(id, 1 | 9 | 24) || (BASE..PEER_SLIDER).contains(&id) {
                let aux = match id {
                    24 => fonts[FONT_LABEL] as usize,
                    x if x >= BASE => fonts[FONT_LABEL] as usize,
                    _ => 0,
                };
                SetWindowSubclass(c, Some(paint::display), id, aux);
            }
            ui.controls[id] = c;
        };
        // Square action rail. The account and server are not repeated in the channel view.
        add(1, "", RAIL_X, 10, 48, 48, FONT_PRIMARY);
        add(3, "", WORK_INNER_X, 328, WORK_INNER_W, 22, FONT_LABEL);
        add(JOIN, "进入频道", RAIL_X, 10, 48, 48, FONT_BUTTON);
        add(SHARE, "共享屏幕", RAIL_X, 64, 48, 48, FONT_BUTTON);
        add(WATCH, "观看", RAIL_X, 118, 48, 48, FONT_BUTTON);
        add(CHAT, "文字聊天", RAIL_X, 172, 48, 48, FONT_BUTTON);
        add(UPDATE, "立即更新并重启", RAIL_X, 226, 48, 48, FONT_BUTTON);
        add(GEAR, "音频设置", RAIL_X, 280, 48, 48, FONT_BUTTON);
        add(SHIELD, "服主管理", RAIL_X, 334, 48, 48, FONT_BUTTON);
        add(
            REGISTER,
            "粘贴邀请码",
            WORK_INNER_X + WORK_INNER_W - 120,
            8,
            120,
            30,
            FONT_BUTTON,
        );
        add(
            MONITOR,
            "监听麦克风",
            WORK_INNER_X + AUDIO_INNER_W - 185,
            8,
            75,
            30,
            FONT_BUTTON,
        );
        add(
            LOGOUT,
            "注销",
            WORK_INNER_X + AUDIO_INNER_W - 48,
            8,
            48,
            30,
            FONT_BUTTON,
        );
        add(
            2,
            "登录",
            WORK_INNER_X,
            7,
            WORK_INNER_W - 131,
            32,
            FONT_TITLE,
        );
        add(
            CHANNEL,
            "频道",
            WORK_INNER_X,
            7,
            WORK_INNER_W - 90,
            32,
            FONT_BUTTON,
        );
        add(
            9,
            "",
            WORK_INNER_X + WORK_INNER_W - 84,
            11,
            84,
            24,
            FONT_NUM,
        );
        add(
            SETTINGS_TITLE,
            "音频",
            WORK_INNER_X,
            7,
            AUDIO_INNER_W - 237,
            32,
            FONT_TITLE,
        );
        add(
            DISPLAY_ID,
            "改 ID",
            WORK_INNER_X + AUDIO_INNER_W - 235,
            8,
            46,
            30,
            FONT_BUTTON,
        );
        add(
            SYSTEM_CHECK,
            "自检",
            WORK_INNER_X + AUDIO_INNER_W - 104,
            8,
            50,
            30,
            FONT_BUTTON,
        );

        // Login / Register workspace (right side, aligned to WORK_INNER_X)
        for (i, name) in ["服务器地址", "用户名", "密码"].into_iter().enumerate() {
            let y = 62 + 68 * i as i32;
            add(4 + i, name, WORK_INNER_X, y, WORK_INNER_W, 20, FONT_LABEL);
            add(
                21 + i,
                "",
                WORK_INNER_X + 6,
                y + 29,
                WORK_INNER_W - 12,
                20,
                FONT_INPUT,
            );
        }
        add(
            LOGIN,
            "登录并记住账号",
            WORK_INNER_X,
            276,
            WORK_INNER_W,
            44,
            FONT_PRIMARY,
        );

        // Channel roster workspace (right side)
        add(7, "频道成员", WORK_INNER_X, 54, MEMBER_W, 24, FONT_SECTION);
        add(
            ROSTER_SCROLL,
            "滚动成员列表",
            MAIN_W - 12,
            120,
            12,
            ROWS as i32 * 34,
            FONT_LABEL,
        );
        add(24, "", WORK_INNER_X, 86, MEMBER_W, 32, FONT_BUTTON);
        add(MUTE, "闭麦", MIC_X, 88, 28, 28, FONT_BUTTON);
        for i in 0..ROWS {
            let y = 120 + 34 * i as i32;
            add(BASE + i, "", WORK_INNER_X, y, MEMBER_W, 34, FONT_BUTTON);
            add(
                PEER_MUTE + i,
                "静音该成员",
                MIC_X,
                y + 3,
                28,
                28,
                FONT_BUTTON,
            );
        }
        add(
            PEER_SLIDER,
            "成员音量",
            WORK_INNER_X + 10,
            156,
            WORK_INNER_W - 79,
            28,
            FONT_LABEL,
        );
        add(
            PEER_VALUE,
            "",
            WORK_INNER_X + WORK_INNER_W - 63,
            156,
            56,
            28,
            FONT_NUM,
        );

        // Audio settings workspace (right side)
        add(
            MIC,
            "麦克风",
            WORK_INNER_X,
            58,
            AUDIO_INNER_W,
            32,
            FONT_LABEL,
        );
        add(
            SPEAKER,
            "扬声器",
            WORK_INNER_X,
            96,
            AUDIO_INNER_W,
            32,
            FONT_LABEL,
        );
        add(
            ECHO,
            "● 系统回声消除 · 开",
            WORK_INNER_X,
            134,
            AUDIO_INNER_W,
            32,
            FONT_BUTTON,
        );
        add(
            MODE_LABEL,
            "增益模式",
            WORK_INNER_X,
            181,
            64,
            30,
            FONT_LABEL,
        );
        let half = (AUDIO_INNER_W - 77) / 2;
        add(OFF, "关闭", WORK_INNER_X + 71, 184, half, 24, FONT_BUTTON);
        add(
            MANUAL,
            "手动",
            WORK_INNER_X + 74 + half,
            184,
            half,
            24,
            FONT_BUTTON,
        );
        add(
            FIXED_LABEL,
            "固定增益",
            WORK_INNER_X,
            217,
            64,
            28,
            FONT_LABEL,
        );
        add(
            FIXED,
            "固定增益",
            WORK_INNER_X + 68,
            217,
            AUDIO_INNER_W - 123,
            28,
            FONT_LABEL,
        );
        add(
            FIXED_VALUE,
            "",
            WORK_INNER_X + AUDIO_INNER_W - 51,
            217,
            51,
            28,
            FONT_NUM,
        );
        for (row, (id, name)) in [
            (THRESHOLD, "输入阈值"),
            (INPUT, "输入音量"),
            (OUTPUT, "输出音量"),
        ]
        .into_iter()
        .enumerate()
        {
            let y = 259 + row as i32 * 32;
            add(id + 6, name, WORK_INNER_X, y, 64, 28, FONT_LABEL);
            add(
                id,
                name,
                WORK_INNER_X + 68,
                y,
                AUDIO_INNER_W - 123,
                28,
                FONT_LABEL,
            );
            add(
                id + 3,
                "",
                WORK_INNER_X + AUDIO_INNER_W - 51,
                y,
                51,
                28,
                FONT_NUM,
            );
        }

        add(
            8,
            "",
            WORK_INNER_X,
            FOOTER_Y + 2,
            WORK_INNER_W,
            30,
            FONT_LABEL,
        );
        for (id, value) in (INPUT..=THRESHOLD).zip(ui.settings.levels.values()) {
            let c = ui.controls[id];
            let max = if id == THRESHOLD {
                MAX_GATE
            } else {
                MAX_PERCENT
            };
            SendMessageW(c, TBM_SETRANGEMAX, 0, max as isize);
            SendMessageW(c, TBM_SETPAGESIZE, 0, if id == THRESHOLD { 5 } else { 10 });
            SendMessageW(c, TBM_SETPOS, 1, value as isize);
            ui.slide(id);
        }
        #[cfg(test)]
        if std::env::var_os("VOICE_TEST_MEMBERS").is_some() {
            member_controls(&mut ui);
            DestroyWindow(win);
            return;
        }
        if probe {
            std::process::exit(0);
        }
        #[cfg(feature = "memory-diag")]
        crate::memory::stage("ui_ready");
        ui.render_peers();
        ui.changed = None;
        ui.show();
        if let Some(name) = local_name {
            ui.label(21, "127.0.0.1");
            ui.label(22, name);
            ui.label(LOGIN, "登录本机测试账号");
            ui.label(8, local_status(ui.muted));
            // Control 1 paints only the brand mark. Its text stays for screen readers.
            ui.label(
                1,
                if ui.muted {
                    "本机测试    /    收听端"
                } else {
                    "本机测试    /    发言端"
                },
            );
            EnableWindow(ui.controls[21], 0);
        } else if let Some(a) = saved {
            if let Some(m) = fallback.take() {
                ui.updates = m.updates;
                #[cfg(feature = "memory-diag")]
                {
                    ui.diagnostic_subscribed = m.subscribed;
                }
                // Already authenticated. No second login or credential read.
                let (tx, rx) = mpsc::channel();
                let _ = tx.send(Ok(a));
                ui.pending = Some(rx);
                ui.tick();
            } else {
                #[cfg(not(feature = "memory-diag"))]
                {
                    ui.label(8, "正在恢复登录…");
                    ui.login(move || a.restore());
                }
                #[cfg(feature = "memory-diag")]
                {
                    ui.label(8, "V3 · 正在测量窗口占用…");
                    ui.diagnostic = Some((
                        Instant::now() + Duration::from_secs(2),
                        DiagnosticStep::Restore(a),
                    ));
                }
                ui.label(2, "自动登录");
            }
        } else if let Some(m) = fallback.take() {
            ui.label(21, &m.host);
            ui.label(8, &m.reason);
            ui.updates = m.updates;
            #[cfg(feature = "memory-diag")]
            {
                ui.diagnostic_subscribed = m.subscribed;
            }
        } else if let Some(p) = &ui.dedicated {
            ui.label(21, &p.endpoint.addr());
            ui.label(8, "首次使用请点「注册账号」，已有账号可直接登录");
        } else {
            #[cfg(feature = "memory-diag")]
            ui.label(8, "V3 · 请登录后重新启动以测试自动登录");
            #[cfg(not(feature = "memory-diag"))]
            ui.label(8, "请填写服务器地址或点击「粘贴邀请码」");
        }
        #[cfg(feature = "memory-diag")]
        crate::memory::stage("controls_ready");
        ui.tip();
        #[cfg(feature = "memory-diag")]
        crate::memory::stage("tray_ready");
        ShowWindow(win, SW_SHOW);
        #[cfg(feature = "memory-diag")]
        crate::memory::stage("window_shown");
        if automatic {
            SetFocus(win);
        } else {
            SetFocus(
                ui.controls[if ui.local {
                    23
                } else if ui.dedicated.is_some() {
                    22
                } else {
                    21
                }],
            );
        }
        #[cfg(feature = "memory-diag")]
        crate::memory::stage("window_focus");
        SetTimer(win, 1, 60, None);

        let mut m = MSG::default();
        while GetMessageW(&mut m, null_mut(), 0, 0) > 0 {
            match m.message {
                WM_MOUSEWHEEL if ui.chat.wheel(&m) => {}
                WM_MOUSEWHEEL
                    if !ui.configuring
                        && ui.peers.len() > ROWS
                        && WindowFromPoint(m.pt) != ui.controls[PEER_SLIDER]
                        && {
                            let mut point = m.pt;
                            ScreenToClient(win, &mut point);
                            (px(WORK_X)..px(MAIN_W)).contains(&point.x)
                                && (px(HEADER_H)..px(FOOTER_Y)).contains(&point.y)
                        } =>
                {
                    ui.scroll_wheel((m.wParam >> 16) as i16)
                }
                WM_KEYDOWN if m.wParam == 27 && ui.configuring => ui.action(GEAR),
                ACTION if m.lParam == 0 || ui.chat.accept(m.wParam, m.lParam) => {
                    ui.action(m.wParam)
                }
                TOGGLE_PEER => ui.toggle_peer(m.wParam, m.lParam as u32),
                MEMBER_MENU => ui.member_menu(m.wParam, m.lParam as u32),
                WM_KEYDOWN if m.wParam == 27 && ui.expanded.is_some() => {
                    ui.expanded = None;
                    ui.render_peers();
                }
                SLIDE => ui.slide(m.wParam),
                WM_TIMER if m.hwnd == win => ui.tick(),
                TRAY => {
                    DispatchMessageW(&m);
                }
                WM_KEYDOWN if m.wParam == 27 && ui.registering => ui.action(REGISTER),
                WM_KEYDOWN if m.wParam == 13 && ui.account.is_none() => {
                    ui.action(if GetFocus() == ui.controls[REGISTER] {
                        REGISTER
                    } else {
                        LOGIN
                    })
                }
                WM_KEYDOWN if m.wParam == 13 && GetFocus() == ui.controls[JOIN] => ui.action(JOIN),

                _ => {
                    // Mouse clicks keep focus for shortcuts, without a focus cue.
                    if m.message == WM_LBUTTONDOWN || (m.message == WM_KEYDOWN && m.wParam == 9) {
                        let action = if m.message == WM_LBUTTONDOWN {
                            UIS_SET
                        } else {
                            UIS_CLEAR
                        };
                        SendMessageW(
                            win,
                            WM_CHANGEUISTATE,
                            (action | UISF_HIDEFOCUS << 16) as _,
                            0,
                        );
                    }
                    if IsDialogMessageW(win, &m) == 0 {
                        TranslateMessage(&m);
                        DispatchMessageW(&m);
                    }
                }
            }
        }
        ui.picker = None;
        ui.screen = None;
        if ui.changed.is_some() || ui.settings.share_volume != crate::screen::VOLUME.percent() {
            ui.settings.share_volume = crate::screen::VOLUME.percent();
            let _ = ui.settings.save();
        }
        if let Some(call) = ui.call.take().or_else(|| ui.preview.take()) {
            call.stop();
            let until = std::time::Instant::now() + std::time::Duration::from_millis(350);
            while let Ok(n) = call
                .rx
                .recv_timeout(until.saturating_duration_since(std::time::Instant::now()))
            {
                if matches!(n, Notice::End(_)) {
                    break;
                }
            }
        }
        if let Some(reason) = ui.manual_reason.take() {
            *fallback = Some(Manual {
                signed_in: if automatic { None } else { ui.account.take() },
                host,
                reason,
                updates: ui.updates,
                #[cfg(feature = "memory-diag")]
                subscribed: ui.diagnostic_subscribed
                    && !matches!(ui.diagnostic, Some((_, DiagnosticStep::Updates))),
            });
        } else {
            ui.updates.finish();
        }

        Shell_NotifyIconW(NIM_DELETE, &ui.tray);
        UnregisterClassW(class.as_ptr(), instance);
        DestroyIcon(small_icon);
        DestroyIcon(app_icon);
        DeleteObject(brush);
        for f in fonts {
            DeleteObject(f);
        }
    }
}

#[cfg(test)]
static MEMBER_CONTROLS_DONE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

// Opens real windows on the interactive desktop. Run explicitly with:
//   VOICE_TEST_MEMBERS=1 cargo test member_volume_controls -- --ignored
#[test]
#[ignore = "needs an interactive Win32 desktop and VOICE_TEST_MEMBERS=1"]
fn member_volume_controls() {
    assert!(
        std::env::var_os("VOICE_TEST_MEMBERS").is_some(),
        "set VOICE_TEST_MEMBERS=1, otherwise run_window starts the full client"
    );
    run_window(None, &mut None);
    assert!(
        MEMBER_CONTROLS_DONE.load(std::sync::atomic::Ordering::Relaxed),
        "member control checks did not run"
    );
}

#[test]
fn command_line_modes() {
    for mode in ["--local-speaker", "--local-listener", "--check-startup"] {
        assert!(!interactive_mode(Some(mode)), "{mode}");
    }
    for mode in [None, Some(""), Some("--unknown")] {
        assert!(interactive_mode(mode), "{mode:?}");
    }
}

#[test]
fn local_status_names_role_and_storage() {
    for (listener, role) in [(true, "收听端"), (false, "发言端")] {
        let s = local_status(listener);
        assert!(s.contains(role) && s.contains("不保存"), "{s}");
    }
}

#[test]
fn tray_actions_are_not_control_ids() {
    assert_ne!(HIDE_TO_TRAY, RESTORE_WINDOW);
    for id in [HIDE_TO_TRAY, RESTORE_WINDOW] {
        // Above every main-window child id, and still a valid menu id.
        assert!(id > chat::SCROLL, "{id}");
        assert!(id <= u16::MAX as usize, "{id}");
    }
}

#[cfg(test)]
unsafe fn member_controls(ui: &mut Ui) {
    let a = Account::for_screen(crate::screen_ipc::Login {
        host: format!("127.0.0.1:47443#{}", "ab".repeat(32)),
        id: 12,
        token: "dd".repeat(32),
        channel: 0,
        quality: [72, 30],
        sound: true,
        upload_mbps: 0,
    })
    .unwrap();
    ui.account = Some(a);
    ui.settings.select("test.invalid", 12);
    ui.online = true;
    ui.own = Some((12, "我".into(), false));
    ui.peers = (1..=10).map(|n| (n, format!("用户{n}"), n == 2)).collect();
    ui.show();
    ui.render_peers();
    assert!(text(ui.controls[24]).contains("在线"));
    ShowWindow(ui.win, SW_SHOW);
    // Alt toggles keyboard cues. Both normal repaint and a device-context
    // repaint must still draw the member status markers.
    let markers = [
        (ui.controls[24], 12, paint::LIVE),
        (ui.controls[BASE], 12, paint::LIVE),
    ];
    for action in [UIS_SET, UIS_CLEAR, UIS_SET, UIS_CLEAR] {
        SendMessageW(
            ui.win,
            WM_CHANGEUISTATE,
            (action | UISF_HIDEACCEL << 16) as _,
            0,
        );
        for (h, x, expected) in markers {
            let mut r = RECT::default();
            GetClientRect(h, &mut r);
            UpdateWindow(h);
            let x = x * crate::compat::dpi(h) / 96;
            let y = r.bottom / 2;
            let dc = GetDC(h);
            let visible = GetPixel(dc, x, y);
            let mem = CreateCompatibleDC(dc);
            let bitmap = CreateCompatibleBitmap(dc, r.right, r.bottom);
            let old = SelectObject(mem, bitmap);
            SendMessageW(h, WM_PRINTCLIENT, mem as _, PRF_CLIENT as _);
            let printed = GetPixel(mem, x, y);
            SelectObject(mem, old);
            DeleteObject(bitmap);
            DeleteDC(mem);
            ReleaseDC(h, dc);
            assert_eq!(
                visible,
                expected,
                "Alt repaint lost marker on {}",
                GetDlgCtrlID(h)
            );
            assert_eq!(
                printed,
                expected,
                "alternate paint lost marker on {}",
                GetDlgCtrlID(h)
            );
        }
    }
    // A synchronous plain STATIC paint would erase the green dot until WM_PAINT.
    for id in [24, BASE] {
        let h = ui.controls[id];
        let original = text(h);
        let mut r = RECT::default();
        GetClientRect(h, &mut r);
        ui.label(id, "新昵称  ·  在线");
        let dc = GetDC(h);
        let marker = GetPixel(dc, 12 * crate::compat::dpi(h) / 96, r.bottom / 2);
        ReleaseDC(h, dc);
        assert_eq!(marker, paint::LIVE, "member text update erased marker {id}");
        assert_eq!(text(h), "新昵称  ·  在线");
        ui.label(id, &original);
        UpdateWindow(h);
    }
    let bar = ui.controls[PEER_SLIDER];
    let mic = ui.controls[PEER_MUTE + 1];
    assert_ne!(IsWindowVisible(mic), 0);
    let mut r = RECT::default();
    GetWindowRect(ui.controls[JOIN], &mut r);
    assert_eq!(r.right - r.left, r.bottom - r.top);
    assert_eq!(IsWindowVisible(ui.controls[MONITOR]), 0);
    assert_eq!(IsWindowVisible(ui.controls[LOGOUT]), 0);
    for id in [1, 3] {
        assert_eq!(IsWindowVisible(ui.controls[id]), 0);
    }
    SendMessageW(ui.controls[MUTE], BM_CLICK, 0, 0);
    let mut action = MSG::default();
    assert_ne!(
        PeekMessageW(&mut action, ui.win, ACTION, ACTION, PM_REMOVE),
        0
    );
    assert_eq!(action.wParam, MUTE);
    ui.action(action.wParam);
    assert!(ui.muted);
    assert!(text(ui.controls[24]).ends_with("闭麦"));
    ui.action(MUTE);
    assert!(!ui.muted);
    ui.toggle_peer(PEER_MUTE + 1, 2);
    assert_eq!(ui.settings.levels.peer(2).unwrap().percent(), 0);
    assert_eq!(IsWindowVisible(bar), 0);
    ui.toggle_peer(PEER_MUTE + 1, 2);
    assert_eq!(IsWindowVisible(bar), 0);
    let click = |ui: &mut Ui, row: usize| {
        let h = ui.controls[BASE + row];
        assert_ne!(SendMessageW(h, WM_NCHITTEST, 0, 0), HTTRANSPARENT as isize);
        SendMessageW(h, WM_RBUTTONUP, 0, 0);
        let mut msg = MSG::default();
        assert_ne!(
            PeekMessageW(&mut msg, ui.win, MEMBER_MENU, MEMBER_MENU, PM_REMOVE),
            0
        );
        ui.member_menu(msg.wParam, msg.lParam as u32);
    };
    click(ui, 1);
    assert_ne!(IsWindowVisible(bar), 0);
    assert_ne!(IsWindowVisible(mic), 0);
    let bounds = |h| {
        let mut r = RECT::default();
        GetWindowRect(h, &mut r);
        r
    };
    assert!(bounds(mic).left >= bounds(ui.controls[BASE + 1]).right);
    assert!(bounds(bar).top >= bounds(ui.controls[BASE + 1]).bottom);
    assert!(bounds(bar).bottom <= bounds(ui.controls[BASE + 2]).top);
    SendMessageW(bar, TBM_SETPOS, 1, 167);
    ui.slide(PEER_SLIDER);
    ui.toggle_peer(PEER_MUTE, 1);
    assert_eq!(text(ui.controls[PEER_VALUE]), "167%");
    ui.toggle_peer(PEER_MUTE, 1);
    SendMessageW(mic, BM_CLICK, 0, 0);
    let mut e = MSG::default();
    assert_ne!(
        PeekMessageW(&mut e, ui.win, TOGGLE_PEER, TOGGLE_PEER, PM_REMOVE),
        0
    );
    assert_eq!(e.wParam, PEER_MUTE + 1);
    ui.toggle_peer(e.wParam, e.lParam as u32);
    assert_eq!(text(ui.controls[PEER_VALUE]), "0%");
    assert_eq!(ui.settings.levels.peer(2).unwrap().percent(), 0);
    assert_eq!(ui.settings.levels.peer(1).unwrap().percent(), 100);
    assert!(!ui.muted);
    click(ui, 0);
    assert_eq!(text(ui.controls[PEER_VALUE]), "100%");
    click(ui, 1);
    ui.toggle_peer(PEER_MUTE + 1, 2);
    assert_eq!(ui.settings.levels.peer(2).unwrap().percent(), 167);
    click(ui, 1);
    assert_eq!(IsWindowVisible(bar), 0);
    click(ui, 3);
    assert!(bounds(bar).bottom < bounds(ui.controls[8]).top);
    let scroll = ui.controls[ROSTER_SCROLL];
    assert_ne!(IsWindowVisible(scroll), 0);
    let own_y = bounds(ui.controls[MUTE]).top;
    ui.scroll_wheel(-60);
    assert_eq!(ui.offset, 0);
    ui.scroll_wheel(-60);
    assert_eq!(ui.offset, 1);
    assert!(text(ui.controls[BASE]).contains("用户2"));
    assert_eq!(bounds(ui.controls[MUTE]).top, own_y);
    ui.scroll_wheel(-1200);
    assert_eq!(ui.offset, 5);
    ui.scroll_wheel(120);
    assert_eq!(ui.offset, 4);
    SendMessageW(scroll, TBM_SETPOS, 1, 3);
    ui.slide(ROSTER_SCROLL);
    assert_eq!(ui.offset, 3);
    assert!(text(ui.controls[BASE]).contains("用户4"));
    ui.scroll_wheel(-120);
    assert_eq!(IsWindowVisible(bar), 0);
    ui.toggle_peer(PEER_MUTE, 1);
    assert_eq!(ui.settings.levels.peer(5).unwrap().percent(), 100);
    ui.member_menu(BASE, 1);
    assert!(ui.expanded.is_none());
    click(ui, ROWS - 1);
    assert!(bounds(bar).bottom < bounds(ui.controls[8]).top);
    ui.peers.truncate(ROWS);
    ui.render_peers();
    assert_eq!(ui.offset, 0);
    assert_eq!(IsWindowVisible(scroll), 0);
    ui.peers.clear();
    ui.render_peers();
    assert_eq!(IsWindowVisible(bar), 0);
    assert_eq!(IsWindowVisible(ui.controls[PEER_MUTE]), 0);
    // A synchronous STATIC repaint would briefly show plain text before
    // WM_PAINT. Until then the previous complete reading must stay visible.
    let latency = ui.controls[9];
    let mut area = RECT::default();
    GetClientRect(latency, &mut area);
    let dc = GetDC(latency);
    let pixels = || {
        (0..area.bottom)
            .flat_map(|y| (0..area.right).map(move |x| GetPixel(dc, x, y)))
            .collect::<Vec<_>>()
    };
    UpdateWindow(latency);
    let mut last = pixels();
    for reading in ["9 ms", "123 ms", "17 ms", ""] {
        ui.label(9, reading);
        assert_eq!(text(latency), reading);
        assert!(pixels() == last, "unexpected intermediate latency repaint");
        UpdateWindow(latency);
        let next = pixels();
        assert!(next != last);
        assert!(next.iter().all(|c| c & 255 < 180), "white latency text");
        assert_eq!(next.contains(&paint::LIVE), !reading.is_empty());
        ui.label(9, reading);
        assert_eq!(GetUpdateRect(latency, null_mut(), 0), 0);
        last = next;
    }
    ReleaseDC(latency, dc);
    let channel_rect = bounds(ui.win);
    let rail = bounds(ui.controls[GEAR]);
    let extra = AUDIO_EXTRA * crate::compat::dpi(ui.win) / 96;
    ui.configuring = true;
    ui.show();
    for id in [MIC, SPEAKER, INPUT, OUTPUT, THRESHOLD] {
        assert_eq!(
            GetUpdateRect(ui.controls[id], null_mut(), 0),
            0,
            "unfinished audio control {id}"
        );
    }
    for id in [MONITOR, SYSTEM_CHECK, LOGOUT] {
        assert_ne!(IsWindowVisible(ui.controls[id]), 0);
    }
    assert!(bounds(ui.controls[SYSTEM_CHECK]).right <= bounds(ui.controls[LOGOUT]).left);
    assert_eq!(IsWindowVisible(ui.controls[MUTE]), 0);
    ui.show();
    let audio_rect = bounds(ui.win);
    assert_eq!(audio_rect.left, channel_rect.left);
    assert_eq!(audio_rect.right, channel_rect.right + extra);
    assert_eq!(audio_rect.bottom, channel_rect.bottom);
    assert_eq!(bounds(ui.controls[GEAR]).left, rail.left);
    assert!(bounds(ui.controls[MIC]).right > channel_rect.right);
    assert!(bounds(ui.controls[LOGOUT]).right <= audio_rect.right);
    ui.action(GEAR);
    assert_eq!(bounds(ui.win).right, channel_rect.right);
    assert!(bounds(ui.controls[8]).right <= channel_rect.right);
    for id in [MUTE, SHARE, CHAT, JOIN] {
        assert_eq!(
            GetUpdateRect(ui.controls[id], null_mut(), 0),
            0,
            "unfinished channel control {id}"
        );
    }
    ShowWindow(ui.win, SW_HIDE);
    for audio in [true, false] {
        ui.configuring = audio;
        ui.show();
        assert_eq!(IsWindowVisible(ui.win), 0, "must stay in tray");
    }
    // Reconnecting and leaving clear the same channel state.
    for sharing in [Sharing::Pause, Sharing::Stop] {
        ui.online = true;
        ui.own = Some((12, "我".into(), false));
        ui.clear_channel(sharing);
        assert!(!ui.online, "{sharing:?}");
        assert!(ui.own.is_none() && ui.live.is_empty(), "{sharing:?}");
        assert!(ui.names.is_none() && ui.presence.is_none(), "{sharing:?}");
        assert!(ui.screen.is_none() && ui.picker.is_none(), "{sharing:?}");
    }
    // Tray actions share the ACTION queue but never name a child control.
    for id in [HIDE_TO_TRAY, RESTORE_WINDOW] {
        assert!(GetDlgItem(ui.win, id as i32).is_null(), "tray action {id}");
    }
    let mut stale = MSG::default();
    while PeekMessageW(&mut stale, ui.win, ACTION, ACTION, PM_REMOVE) != 0 {}
    SendMessageW(ui.win, WM_SIZE, SIZE_MINIMIZED as usize, 0);
    let mut hide = MSG::default();
    assert_ne!(
        PeekMessageW(&mut hide, ui.win, ACTION, ACTION, PM_REMOVE),
        0
    );
    assert_eq!(hide.wParam, HIDE_TO_TRAY);
    SendMessageW(ui.win, TRAY, 0, WM_LBUTTONUP as isize);
    let mut restore = MSG::default();
    assert_ne!(
        PeekMessageW(&mut restore, ui.win, ACTION, ACTION, PM_REMOVE),
        0
    );
    assert_eq!(restore.wParam, RESTORE_WINDOW);
    ui.action(restore.wParam);
    assert_ne!(IsWindowVisible(ui.win), 0, "tray click restores the window");
    MEMBER_CONTROLS_DONE.store(true, std::sync::atomic::Ordering::Relaxed);
}

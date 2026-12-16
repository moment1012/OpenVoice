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
    System::LibraryLoader::GetModuleHandleW,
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
const PREV: usize = 43;
const NEXT: usize = 44;
const OFF: usize = 45;
const MANUAL: usize = 46;
const MODE_LABEL: usize = 47;
const MIC: usize = 49;
const SPEAKER: usize = 50;
const ECHO: usize = 51;
const REGISTER: usize = 52;
const SYSTEM_CHECK: usize = 53;
const CHANNEL: usize = 55;
const BASE: usize = 56;
const ROWS: usize = 3;
const COUNT: usize = BASE + 3 * ROWS;
const SETTINGS: usize = 18;
const CLOSE_REQUEST: usize = 19;
const ACTION: u32 = WM_APP + 2;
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
mod paint;
use paint::{BG, CARD, MINT, PANEL, SUB, TEXT};
unsafe fn text(win: HWND) -> String {
    let mut buf = vec![0; GetWindowTextLengthW(win) as usize + 1];
    let n = GetWindowTextW(win, buf.as_mut_ptr(), buf.len() as i32);
    String::from_utf16_lossy(&buf[..n as usize])
}
unsafe fn set(win: HWND, s: &str) {
    SetWindowTextW(win, wide(s).as_ptr());
    InvalidateRect(win, null(), 1);
}
unsafe fn gear(dc: HDC, r: RECT, background: u32) {
    let cx = (r.left + r.right) / 2;
    let cy = (r.top + r.bottom) / 2;
    let radius = (r.bottom - r.top) as f32 * 0.33;
    let points: [POINT; 32] = std::array::from_fn(|i| {
        let a = (i as f32 + 0.5) * std::f32::consts::TAU / 32.;
        let len = radius * if i % 4 == 0 || i % 4 == 3 { 1. } else { 0.74 };
        POINT {
            x: cx + (len * a.cos()).round() as i32,
            y: cy + (len * a.sin()).round() as i32,
        }
    });
    let pen = SelectObject(dc, GetStockObject(NULL_PEN));
    let brush = SelectObject(dc, GetStockObject(DC_BRUSH));
    SetDCBrushColor(dc, TEXT);
    Polygon(dc, points.as_ptr(), points.len() as i32);
    SetDCBrushColor(dc, background);
    let hole = (radius * 0.35).round() as i32;
    Ellipse(dc, cx - hole, cy - hole, cx + hole + 1, cy + hole + 1);
    SelectObject(dc, brush);
    SelectObject(dc, pen);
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
                    PostMessageW(win, ACTION, 21, 0);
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
        WM_HSCROLL if l != 0 => {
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
            PostMessageW(win, ACTION, w & 65535, 0);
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
            if hdr.code == NM_CUSTOMDRAW
                && (matches!(id, INPUT | OUTPUT | THRESHOLD | FIXED)
                    || (BASE..COUNT).contains(&id) && (id - BASE) % 3 == 1)
            {
                return paint::slider(&*(l as *const NMCUSTOMDRAW));
            }
            DefWindowProcW(win, msg, w, l)
        }
        WM_DRAWITEM if l != 0 => {
            paint::button(&*(l as *const DRAWITEMSTRUCT));
            1
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT => {
            let dc = w as HDC;
            let id = GetDlgCtrlID(l as HWND);
            let color = match id as usize {
                21..=23 => PANEL,
                7 | 24 | BASE.. => CARD,
                _ => BG,
            };
            SetTextColor(
                dc,
                match id as usize {
                    9 | 29..=31 | FIXED_VALUE => MINT,
                    3..=6 | 8 | 32..=34 | FIXED_LABEL | MODE_LABEL | BASE.. => SUB,
                    _ => TEXT,
                },
            );
            SetBkColor(dc, color);
            SetDCBrushColor(dc, color);
            GetStockObject(DC_BRUSH) as _
        }
        WM_SIZE if w == SIZE_MINIMIZED as usize => {
            PostMessageW(win, ACTION, 20, 0);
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
    names: Option<Receiver<voice_client::Names>>,
    switch: Option<usize>,
    presence: Option<Receiver<u32>>,
    live: Option<u32>,
    offset: usize,
    latency: crate::Latency,
    settings: Settings,
    changed: Option<std::time::Instant>,
    meter: Option<i16>,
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
                28
            } else {
                198
            };
            let mut r = RECT::default();
            GetClientRect(c, &mut r);
            if r.bottom != px(height) {
                SetWindowPos(
                    c,
                    null_mut(),
                    0,
                    0,
                    px(336),
                    px(height),
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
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
                let menu = CreatePopupMenu();
                if menu.is_null() {
                    return;
                }
                for (index, (key, name)) in list.iter().enumerate() {
                    let flags = if key == selected {
                        MF_CHECKED
                    } else {
                        MF_STRING
                    };
                    AppendMenuW(
                        menu,
                        flags,
                        index + 1,
                        wide(&name.replace('&', "&&")).as_ptr(),
                    );
                }
                let mut rect = RECT::default();
                GetWindowRect(self.controls[id], &mut rect);
                let cmd = TrackPopupMenu(
                    menu,
                    TPM_RETURNCMD,
                    rect.left,
                    rect.bottom,
                    0,
                    self.win,
                    null(),
                );
                DestroyMenu(menu);
                if cmd > 0 {
                    if let Some((key, _)) = list.get(cmd as usize - 1) {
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
    fn watch_target(&self) -> Option<u32> {
        self.live
            .filter(|host| self.peers.iter().any(|(id, _, _)| id == host))
    }
    unsafe fn screen_controls(&self) {
        let active = self.online && !self.leaving && !self.configuring && !self.local;
        for id in [SHARE, WATCH] {
            let own = self
                .screen
                .as_ref()
                .is_some_and(|s| s.publish == (id == SHARE));
            ShowWindow(self.controls[id], if active { SW_SHOW } else { SW_HIDE });
            EnableWindow(
                self.controls[id],
                ((own || self.picker.is_none())
                    && (own
                        || id == WATCH && (self.watch_target().is_some() || self.screen.is_some())
                        || id == SHARE && crate::compat::PUBLISH.picture && self.screen.is_none()))
                    as i32,
            );
            self.label(
                id,
                match (id == SHARE, own) {
                    (true, true) => "停止共享",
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
        let live = if self.live == Some(id) {
            "（直播中）"
        } else {
            ""
        };
        let me = if own { "（我）" } else { "" };
        let status = if muted { "闭麦" } else { "在线" };
        format!("{name}{live}{me}  ·  {status}")
    }
    unsafe fn render_peers(&mut self) {
        self.screen_controls();
        if let Some(s) = &self.screen {
            s.roster(&self.peers)
        }
        let visible = self.account.is_some() && !self.configuring;
        if let Some((id, name, muted)) = &self.own {
            self.label(24, &self.member_label(*id, name, *muted, true));
        } else if self.online {
            self.label(24, "已加入频道");
        }
        let len = self.peers.len();
        if self.offset >= len {
            self.offset = len.saturating_sub(1) / ROWS * ROWS;
        }
        for id in [PREV, NEXT] {
            ShowWindow(
                self.controls[id],
                if visible && len > ROWS {
                    SW_SHOW
                } else {
                    SW_HIDE
                },
            );
        }
        EnableWindow(self.controls[PREV], (self.offset > 0) as i32);
        EnableWindow(self.controls[NEXT], (self.offset + ROWS < len) as i32);
        for i in 0..ROWS {
            let base = BASE + 3 * i;
            let row = self.peers.get(i + self.offset);
            for &control in &self.controls[base..base + 3] {
                ShowWindow(
                    control,
                    if visible && row.is_some() {
                        SW_SHOW
                    } else {
                        SW_HIDE
                    },
                );
            }
            if let Some((id, name, muted)) = row {
                self.label(base, &self.member_label(*id, name, *muted, false));
                let p = self
                    .settings
                    .levels
                    .peer(*id)
                    .map_or(100, |level| level.percent());
                SendMessageW(self.controls[base + 1], TBM_SETPOS, 1, p as isize);
                self.label(base + 2, &format!("{p}%"));
            }
        }
    }
    unsafe fn slide(&mut self, id: usize) {
        if id >= COUNT {
            return;
        }
        let p = SendMessageW(self.controls[id], TBM_GETPOS, 0, 0) as u8;
        if id >= BASE && (id - BASE) % 3 == 1 {
            if let Some(&(peer, _, _)) = self.peers.get(self.offset + (id - BASE) / 3) {
                self.settings.set_peer(peer, p);
                self.label(id + 1, &format!("{p}%"));
                self.changed = Some(Instant::now());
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
    fn can_update(&self) -> bool {
        self.pending.is_none() && !self.leaving && self.owner_job.is_none()
    }
    unsafe fn update_button(&self) {
        let ready = self.updates.ready();
        ShowWindow(
            self.controls[1],
            if !self.configuring && !ready {
                SW_SHOW
            } else {
                SW_HIDE
            },
        );
        ShowWindow(
            self.controls[UPDATE],
            if !self.configuring && ready {
                SW_SHOW
            } else {
                SW_HIDE
            },
        );
        EnableWindow(self.controls[UPDATE], (self.can_update()) as i32);
    }
    unsafe fn show(&mut self) {
        let logged = self.account.is_some();
        let owner = self.account.as_ref().is_some_and(Account::owner);
        ShowWindow(
            self.controls[SHIELD],
            if owner && !self.configuring {
                SW_SHOW
            } else {
                SW_HIDE
            },
        );
        EnableWindow(self.controls[SHIELD], self.owner_job.is_none() as i32);
        if !self.local {
            let title = self
                .account
                .as_ref()
                .map(Account::title)
                .filter(|s| !s.is_empty())
                .unwrap_or("OpenVoice");
            self.label(1, title);
        }
        self.configuring &= logged;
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
        for id in [2, 3] {
            ShowWindow(
                self.controls[id],
                if self.configuring || (id == 2 && multiple) {
                    SW_HIDE
                } else {
                    SW_SHOW
                },
            );
        }
        ShowWindow(
            self.controls[SETTINGS_TITLE],
            if self.configuring { SW_SHOW } else { SW_HIDE },
        );
        ShowWindow(
            self.controls[LOGOUT],
            if logged && !self.configuring {
                SW_SHOW
            } else {
                SW_HIDE
            },
        );
        for id in [JOIN, MUTE, MONITOR, GEAR, 35] {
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
        for id in (26..=34).chain([OFF, MANUAL, MODE_LABEL, MIC, SPEAKER, ECHO, SYSTEM_CHECK]) {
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
        if logged {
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
            if self.call.is_none() {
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
                        "登录已有服务器，或粘贴邀请码注册"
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
                let dpi = crate::compat::dpi(self.win);
                SetWindowPos(
                    self.controls[LOGIN],
                    null_mut(),
                    24 * dpi / 96,
                    389 * dpi / 96,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
    }
    unsafe fn login(&mut self, work: impl FnOnce() -> LoginResult + Send + 'static) {
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        self.show();
        thread::spawn(move || {
            let _ = tx.send(work());
        });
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
            PREV | NEXT if self.account.is_some() => {
                if id == PREV {
                    self.offset = self.offset.saturating_sub(ROWS);
                } else if self.offset + ROWS < self.peers.len() {
                    self.offset += ROWS;
                }
                self.render_peers();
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
            SYSTEM_CHECK if self.account.is_some() && self.checking.is_none() => {
                match crate::health::manual() {
                    Ok(child) => {
                        self.checking = Some(child);
                        EnableWindow(self.controls[SYSTEM_CHECK], 0);
                        self.label(SYSTEM_CHECK, "检测中");
                    }
                    Err(_) => self.label(8, "无法启动系统自检，请检查客户端文件"),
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
            SHIELD if !self.configuring => self.manage(serde_json::json!({"action":"status"})),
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
            LOGOUT if self.call.is_none() && self.owner_job.is_none() => {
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
                        let a = self.account.as_mut().unwrap();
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
                    } else if let Some(host) = self.watch_target() {
                        let Ok(worker) = Remote::new(false) else {
                            self.label(8, "无法启动观看进程");
                            return;
                        };
                        if worker.start(a, None, &self.peers, host).is_err() {
                            self.label(8, "无法连接观看进程");
                            return;
                        }
                        self.screen = Some(worker);
                        self.label(8, "正在连接共享服务器…");
                    }
                }
                self.screen_controls();
            }
            JOIN if !self.leaving => {
                if let Some(call) = &self.call {
                    self.screen = None;
                    self.picker = None;
                    self.online = false;
                    self.names = None;
                    self.presence = None;
                    self.live = None;
                    self.own = None;
                    #[cfg(feature = "memory-diag")]
                    crate::memory::mark("leave_requested");
                    self.leaving = true;
                    call.stop();
                    self.display_latency(None);
                    self.label(8, "正在退出…");
                } else if let Some(a) = &self.account {
                    self.preview = None;
                    #[cfg(feature = "memory-diag")]
                    crate::memory::mark("join_requested");
                    self.call = Some(Call::start(
                        Some(a.clone()),
                        self.muted,
                        self.monitoring,
                        self.settings.levels.clone(),
                        self.settings.devices.clone(),
                    ));
                    self.display_latency(None);
                    self.label(8, "正在连接语音频道…");
                    self.label(24, "等待服务器响应");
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
                        "入会时开启麦克风"
                    },
                );
                self.tip();
            }
            SETTINGS | CLOSE_REQUEST => {
                if id == SETTINGS || self.settings.close == Close::Ask {
                    if IsWindowVisible(self.win) == 0 {
                        self.action(21);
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
                        Close::Tray => self.action(20),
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
                    self.action(21);
                }
            }
            20 => {
                self.tip();
                if self.tray_present {
                    ShowWindow(self.win, SW_HIDE);
                }
            }
            21 => {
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
        AppendMenuW(m, MF_STRING, 21, wide("显示窗口").as_ptr());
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
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return None;
        }
        for (i, label) in items.iter().enumerate() {
            AppendMenuW(
                menu,
                if i == selected { MF_CHECKED } else { MF_STRING },
                i + 1,
                wide(&label.replace('&', "&&")).as_ptr(),
            );
        }
        let mut r = RECT::default();
        GetWindowRect(self.controls[id], &mut r);
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD, r.left, r.bottom, 0, self.win, null());
        DestroyMenu(menu);
        (cmd as usize).checked_sub(1).filter(|i| *i < items.len())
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
                            if channels[i]["online"].as_u64() >= channels[i]["capacity"].as_u64() {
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
        if let Some(id) = self.presence.as_ref().and_then(|rx| rx.try_iter().last()) {
            let live = (id != 0).then_some(id);
            if live != self.live {
                self.live = live;
                self.render_peers();
            }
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
                    let text = format!("共享「{title}」给当前及随后加入的频道成员？\n\n{sound}");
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
        let meter = self.settings.levels.take_peak_db();
        if meter != self.meter {
            self.meter = meter;
            self.label(
                35,
                &meter.map_or_else(
                    || "输入电平    —".into(),
                    |db| format!("输入电平    {db} dBFS"),
                ),
            );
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

                    let saved = self.local || a.save();
                    #[cfg(feature = "memory-diag")]
                    crate::memory::stage("credentials_saved");
                    self.settings.select(&a.endpoint.scope(), a.id);
                    self.label(3, &format!("{}  ·  {}", a.name, a.host));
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
                    self.action(JOIN);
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
                    if let Some(s) = &self.screen {
                        s.pause();
                        if let Some((worker, id)) = &self.picker {
                            worker.cancel(*id);
                        }
                    }
                    self.picker = None;
                    self.online = false;
                    self.names = None;
                    self.presence = None;
                    self.live = None;
                    self.own = None;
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

                    self.screen = None;
                    self.picker = None;
                    self.online = false;
                    self.names = None;
                    self.presence = None;
                    self.live = None;
                    self.own = None;
                    self.call = None;
                    self.display_latency(None);
                    self.peers.clear();
                    self.render_peers();
                    self.monitoring = false;
                    self.leaving = false;
                    self.offset = 0;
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
    host: String,
    reason: String,
    updates: crate::update::windows::Updates,
    #[cfg(feature = "memory-diag")]
    subscribed: bool,
}

pub fn run() {
    if !matches!(
        std::env::args().nth(1).as_deref(),
        Some("--local-speaker" | "--local-listener" | "--check-startup")
    ) {
        crate::update::windows::startup();
    }
    let mut fallback = None;
    if !matches!(
        std::env::args().nth(1).as_deref(),
        Some("--local-speaker" | "--local-listener" | "--check-startup")
    ) {
        #[cfg(feature = "memory-diag")]
        crate::memory::stage("credentials_begin");
        let saved = Account::saved();
        #[cfg(feature = "memory-diag")]
        crate::memory::stage("credentials_read");
        if let Some(a) = saved {
            // IME suppression lasts for the thread. Keep the original thread for
            // interactive login after an expired session, failed restore or logout.
            fallback = thread::spawn(move || {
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
                let mut manual = None;
                run_window(Some(a), &mut manual);
                manual
            })
            .join()
            .expect("voice UI");
            if fallback.is_none() {
                return;
            }
        }
    }
    #[cfg(feature = "memory-diag")]
    crate::memory::stage("interactive_login");
    run_window(None, &mut fallback);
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
            right: px(408),
            bottom: px(562),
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
            (14, 400, "Microsoft YaHei UI"),
            (15, 400, "Microsoft YaHei UI"),
            (24, 700, "Microsoft YaHei UI"),
            (16, 700, "Microsoft YaHei UI"),
            (15, 700, "Microsoft YaHei UI"),
            (14, 700, "Microsoft YaHei UI"),
            (14, 600, "Segoe UI"),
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
                cfg!(feature = "memory-diag")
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
            names: None,
            switch: None,
            presence: None,
            live: None,
            offset: 0,
            latency: crate::Latency::default(),
            settings: Settings::load(local_name.unwrap_or("settings")),
            changed: None,
            meter: None,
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
                SHIELD | CHANNEL | SHARE | WATCH | UPDATE | ECHO | MIC | SPEAKER | REGISTER
                | LOGIN | JOIN | MUTE | MONITOR | LOGOUT | GEAR | SYSTEM_CHECK | OFF | MANUAL
                | PREV | NEXT => ("BUTTON", WS_TABSTOP | BS_OWNERDRAW as u32),
                INPUT | OUTPUT | THRESHOLD | FIXED => {
                    ("msctls_trackbar32", WS_TABSTOP | TBS_NOTICKS)
                }
                21..=23 => (
                    "EDIT",
                    WS_TABSTOP
                        | ES_AUTOHSCROLL as u32
                        | if id == 23 { ES_PASSWORD as u32 } else { 0 },
                ),
                x if x >= BASE && (x - BASE) % 3 == 1 => {
                    ("msctls_trackbar32", WS_TABSTOP | TBS_NOTICKS)
                }
                8 => ("STATIC", 0x80),
                29..=31 | FIXED_VALUE => ("STATIC", 0x0282),
                x if x >= BASE && (x - BASE) % 3 == 2 => ("STATIC", 0x0282),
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
            if id == FIXED || (id >= BASE && (id - BASE) % 3 == 1) {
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
            if matches!(id, 1 | 9 | 24 | 35) || id >= BASE && (id - BASE).is_multiple_of(3) {
                let aux = match id {
                    35 => fonts[FONT_NUM] as usize,
                    24 => fonts[FONT_LABEL] as usize,
                    x if x >= BASE => fonts[FONT_LABEL] as usize,
                    _ => 0,
                };
                SetWindowSubclass(c, Some(paint::display), id, aux);
            }
            ui.controls[id] = c;
        };
        add(UPDATE, "立即更新并重启", 24, 16, 180, 32, FONT_BUTTON);
        add(1, "OpenVoice", 24, 16, 180, 32, FONT_PRIMARY);
        add(2, "登录", 24, 60, 156, 38, FONT_TITLE);
        add(CHANNEL, "频道", 24, 62, 156, 34, FONT_BUTTON);
        add(SHARE, "共享屏幕", 188, 62, 102, 34, FONT_BUTTON);
        add(WATCH, "观看", 298, 62, 86, 34, FONT_BUTTON);
        add(3, "", 24, 101, 258, 25, FONT_LABEL);
        add(9, "", 288, 101, 96, 25, FONT_NUM);
        for (i, name) in ["服务器地址", "用户名", "密码"].into_iter().enumerate() {
            let y = 149 + 72 * i as i32;
            add(4 + i, name, 24, y, 360, 24, FONT_LABEL);
            add(21 + i, "", 30, y + 37, 348, 24, FONT_INPUT);
        }
        add(LOGIN, "登录并记住账号", 24, 389, 360, 48, FONT_PRIMARY);
        add(REGISTER, "粘贴邀请码", 264, 62, 120, 34, FONT_BUTTON);
        add(SYSTEM_CHECK, "自检", 320, 16, 64, 32, FONT_BUTTON);
        add(LOGOUT, "注销", 320, 16, 64, 32, FONT_LABEL);
        add(SHIELD, "服主管理", 210, 16, 36, 32, FONT_BUTTON);
        add(GEAR, "音频设置", 254, 16, 58, 32, FONT_BUTTON);
        add(SETTINGS_TITLE, "音频设置", 24, 14, 200, 38, FONT_TITLE);
        add(MIC, "麦克风", 24, 62, 360, 36, FONT_LABEL);
        add(SPEAKER, "扬声器", 24, 106, 360, 36, FONT_LABEL);
        add(ECHO, "● 系统回声消除 · 开", 24, 150, 360, 34, FONT_BUTTON);
        add(7, "频道成员", 36, 144, 192, 30, FONT_SECTION);
        add(PREV, "上一页", 236, 145, 64, 28, FONT_LABEL);
        add(NEXT, "下一页", 308, 145, 64, 28, FONT_LABEL);
        add(MODE_LABEL, "增益模式", 24, 196, 78, 34, FONT_LABEL);
        add(OFF, "关闭", 108, 196, 134, 34, FONT_BUTTON);
        add(MANUAL, "手动", 250, 196, 134, 34, FONT_BUTTON);
        add(FIXED_LABEL, "固定增益", 24, 241, 78, 28, FONT_LABEL);
        add(FIXED, "固定增益", 106, 241, 204, 28, FONT_LABEL);
        add(FIXED_VALUE, "", 314, 241, 70, 28, FONT_NUM);
        for i in 0..ROWS {
            let id = BASE + i * 3;
            let y = 215 + 57 * i as i32;
            add(id, "", 36, y, 336, 25, FONT_BUTTON);
            add(id + 1, "成员音量", 48, y + 25, 256, 25, FONT_LABEL);
            add(id + 2, "", 308, y + 25, 64, 25, FONT_NUM);
        }
        add(MONITOR, "监听麦克风", 266, 404, 118, 34, FONT_BUTTON);
        add(24, "", 36, 183, 336, 28, FONT_BUTTON);
        add(35, "输入电平    —", 24, 404, 234, 34, FONT_LABEL);
        for (row, (id, name)) in [
            (THRESHOLD, "输入阈值"),
            (INPUT, "输入音量"),
            (OUTPUT, "输出音量"),
        ]
        .into_iter()
        .enumerate()
        {
            let y = 279 + row as i32 * 38;
            add(id + 6, name, 24, y, 78, 28, FONT_LABEL);
            add(id, name, 106, y, 204, 28, FONT_LABEL);
            add(id + 3, "", 314, y, 70, 28, FONT_NUM);
        }
        add(JOIN, "进入频道", 24, 452, 226, 48, FONT_PRIMARY);
        add(MUTE, "闭麦", 262, 452, 122, 48, FONT_PRIMARY);
        add(8, "", 24, 515, 360, 44, FONT_LABEL);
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
            ui.label(8, "测试模式 · 不保存登录凭据");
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
                WM_MOUSEWHEEL
                    if !ui.configuring && ui.peers.len() > ROWS && {
                        let mut point = m.pt;
                        ScreenToClient(win, &mut point);
                        (px(146)..px(390)).contains(&point.y)
                    } =>
                {
                    ui.action(if (m.wParam >> 16) as i16 > 0 {
                        PREV
                    } else {
                        NEXT
                    })
                }
                WM_KEYDOWN if m.wParam == 27 && ui.configuring => ui.action(GEAR),
                ACTION => ui.action(m.wParam),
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

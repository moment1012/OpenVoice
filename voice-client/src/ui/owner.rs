//! Native modal editor. All TLS operations run off the window thread.
use super::*;
use serde_json::{json, Value};
use windows_sys::Win32::System::{DataExchange::*, Memory::*};
const DWLP_MSGRESULT: i32 = 0;
const DM_SETDEFID: u32 = WM_USER + 1;
#[repr(C, align(4))]
struct Template {
    header: DLGTEMPLATE,
    empty: [u16; 3],
}
struct Form<'a> {
    title: &'a str,
    labels: [&'a str; 4],
    values: [String; 4],
    font: usize,
    button_font: usize,
}
pub(super) unsafe fn edit(
    parent: HWND,
    font: usize,
    button_font: usize,
    title: &str,
    labels: [&str; 4],
    values: [String; 4],
) -> Option<[String; 4]> {
    let t = Template {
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
            cx: 250,
            cy: 150,
        },
        empty: [0; 3],
    };
    let mut form = Form {
        title,
        labels,
        values,
        font,
        button_font,
    };
    let r = DialogBoxIndirectParamW(
        GetModuleHandleW(null()),
        &t.header,
        parent,
        Some(dialog),
        std::ptr::addr_of_mut!(form) as isize,
    );
    (r == IDOK as isize).then_some(form.values)
}
unsafe extern "system" fn dialog(win: HWND, msg: u32, w: WPARAM, l: LPARAM) -> isize {
    match msg {
        WM_INITDIALOG => {
            SetWindowLongPtrW(win, GWLP_USERDATA, l);
            let f = &*(l as *const Form);
            paint::caption(win);
            set(win, f.title);
            let dpi = crate::compat::dpi(win);
            let px = |n: i32| n * dpi / 96;
            let rows = if f.labels[1].is_empty() { 1 } else { 4 };
            let mut r = RECT {
                left: 0,
                top: 0,
                right: px(460),
                bottom: px(84 + rows * 40),
            };
            AdjustWindowRectEx(
                &mut r,
                GetWindowLongW(win, GWL_STYLE) as _,
                0,
                GetWindowLongW(win, GWL_EXSTYLE) as _,
            );
            let (width, height) = (r.right - r.left, r.bottom - r.top);
            GetWindowRect(GetParent(win), &mut r);
            SetWindowPos(
                win,
                null_mut(),
                (r.left + r.right - width) / 2,
                (r.top + r.bottom - height) / 2,
                width,
                height,
                SWP_NOZORDER,
            );
            let add = |id: i32, class: &str, s: &str, x, y, width, height, style, font| {
                let c = CreateWindowExW(
                    0,
                    wide(class).as_ptr(),
                    wide(s).as_ptr(),
                    WS_VISIBLE | WS_CHILD | style,
                    px(x),
                    px(y),
                    px(width),
                    px(height),
                    win,
                    id as _,
                    GetModuleHandleW(null()),
                    null(),
                );
                SendMessageW(c, WM_SETFONT, font, 1);
                c
            };
            for i in 0..rows as usize {
                let y = 18 + i as i32 * 40;
                add(0, "STATIC", f.labels[i], 20, y, 212, 32, 0x4280, f.font);
                let field = add(
                    100 + i as i32,
                    "EDIT",
                    &f.values[i],
                    246,
                    y + 5,
                    188,
                    22,
                    WS_TABSTOP | ES_AUTOHSCROLL as u32,
                    f.font,
                );
                SendMessageW(field, EM_SETMARGINS, 3, (px(4) * 65537) as isize);
            }
            add(
                IDCANCEL,
                "BUTTON",
                "取消",
                20,
                36 + rows * 40,
                112,
                36,
                WS_TABSTOP | BS_OWNERDRAW as u32,
                f.button_font,
            );
            add(
                IDOK,
                "BUTTON",
                "保存",
                142,
                36 + rows * 40,
                298,
                36,
                WS_TABSTOP | BS_OWNERDRAW as u32,
                f.button_font,
            );
            SendMessageW(win, DM_SETDEFID, IDOK as usize, 0);
            1
        }
        WM_ERASEBKGND => {
            paint::edit_background(win, w as HDC);
            SetWindowLongPtrW(win, DWLP_MSGRESULT, 1);
            1
        }
        WM_DRAWITEM if l != 0 => {
            paint::button(&*(l as *const DRAWITEMSTRUCT));
            1
        }
        WM_CTLCOLORDLG => {
            let dc = w as HDC;
            SetBkColor(dc, BG);
            SetDCBrushColor(dc, BG);
            GetStockObject(DC_BRUSH) as _
        }
        WM_CTLCOLORSTATIC => {
            let dc = w as HDC;
            SetTextColor(dc, SUB);
            SetBkColor(dc, BG);
            SetDCBrushColor(dc, BG);
            GetStockObject(DC_BRUSH) as _
        }
        WM_CTLCOLOREDIT => {
            let dc = w as HDC;
            SetTextColor(dc, TEXT);
            SetBkColor(dc, WELL);
            SetDCBrushColor(dc, WELL);
            GetStockObject(DC_BRUSH) as _
        }
        WM_COMMAND
            if matches!((w & 65535) as i32, 100..=103)
                && matches!((w >> 16) as u32, EN_SETFOCUS | EN_KILLFOCUS) =>
        {
            InvalidateRect(win, null(), 1);
            1
        }
        WM_COMMAND if (w >> 16) == 0 && matches!((w & 65535) as i32, IDOK | IDCANCEL) => {
            let id = (w & 65535) as i32;
            if id == IDOK {
                let f = &mut *(GetWindowLongPtrW(win, GWLP_USERDATA) as *mut Form);
                f.values = std::array::from_fn(|i| {
                    text(GetDlgItem(win, 100 + i as i32)).trim().to_owned()
                });
                if f.labels[1].is_empty() {
                    let name = &f.values[0];
                    if !(1..=16).contains(&name.chars().count())
                        || !name
                            .chars()
                            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
                    {
                        MessageBoxW(
                            win,
                            wide("展示 ID 限 1–16 个汉字、字母、数字、横线或下划线。").as_ptr(),
                            wide(f.title).as_ptr(),
                            MB_OK,
                        );
                        return 1;
                    }
                } else if !(1..=24).contains(&f.values[0].chars().count())
                    || f.values[1..].iter().any(|s| s.parse::<u64>().is_err())
                {
                    MessageBoxW(
                        win,
                        wide("名称限 1–24 字，其他三项请填写非负整数。").as_ptr(),
                        wide(f.title).as_ptr(),
                        MB_OK,
                    );
                    return 1;
                }
            }
            EndDialog(win, id as isize);
            1
        }
        WM_CLOSE => {
            EndDialog(win, IDCANCEL as isize);
            1
        }
        _ => 0,
    }
}
// Only copy invitations after an explicit owner action.
const UNICODE: u32 = 13;
struct Clipboard;
impl Drop for Clipboard {
    fn drop(&mut self) {
        unsafe {
            CloseClipboard();
        }
    }
}
unsafe fn paste_code(win: HWND) -> Option<String> {
    if OpenClipboard(win) == 0 {
        return None;
    }
    let _guard = Clipboard;
    let h = GetClipboardData(UNICODE);
    if h.is_null() {
        return None;
    }
    let n = (GlobalSize(h) / 2).min(461);
    let p = GlobalLock(h) as *const u16;
    if p.is_null() {
        return None;
    }
    let data = std::slice::from_raw_parts(p, n);
    let result = data
        .iter()
        .position(|v| *v == 0)
        .and_then(|end| String::from_utf16(&data[..end]).ok());
    GlobalUnlock(h);
    result.map(|s| s.trim().to_owned())
}
unsafe fn copy_code(win: HWND, s: &str) -> bool {
    let data = wide(s);
    if OpenClipboard(win) == 0 {
        return false;
    }
    let _guard = Clipboard;
    let h = GlobalAlloc(GMEM_MOVEABLE, data.len() * 2);
    if h.is_null() {
        return false;
    }
    let p = GlobalLock(h) as *mut u16;
    if !p.is_null() {
        std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
        GlobalUnlock(h);
        if EmptyClipboard() != 0 && !SetClipboardData(UNICODE, h).is_null() {
            return true;
        }
    }
    GlobalFree(h);
    false
}
unsafe fn folder(win: HWND) -> Option<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let title = wide("选择专属客户端保存目录（请保留生成的文件名）");
    let mut display = [0u16; 260];
    let picker = BROWSEINFOW {
        hwndOwner: win,
        pszDisplayName: display.as_mut_ptr(),
        lpszTitle: title.as_ptr(),
        ulFlags: BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE,
        ..Default::default()
    };
    let item = SHBrowseForFolderW(&picker);
    if item.is_null() {
        return None;
    }
    let mut buf = [0u16; 260];
    let ok = SHGetPathFromIDListW(item, buf.as_mut_ptr());
    windows_sys::Win32::System::Com::CoTaskMemFree(item.cast());
    if ok == 0 {
        return None;
    }
    Some(std::ffi::OsString::from_wide(&buf[..buf.iter().position(|v| *v == 0)?]).into())
}
pub(super) enum Reply {
    Checked(String, String, bool),
    Menu(Value),
    Copied(String),
    Done(String),
}
pub(super) type Job = Receiver<Result<Reply, String>>;
impl Ui {
    pub(super) unsafe fn paste(&mut self) {
        let code = paste_code(self.win).unwrap_or_default();
        if voice_server::invitation::decode(&code).is_none() {
            self.label(8, "请先复制完整的 VOICE- 邀请码");
            return;
        }
        self.job(move || {
            let (ep, t) = voice_client::wire::Endpoint::parse(&code)?;
            let v = ep.request("check", "", 0, &json!({"invite":t}).to_string())?;
            Ok(Reply::Checked(code, ep.addr(), v["owner"] == true))
        });
    }
    pub(super) unsafe fn job(
        &mut self,
        work: impl FnOnce() -> Result<Reply, String> + Send + 'static,
    ) {
        let (tx, rx) = mpsc::channel();
        self.owner_job = Some(rx);
        self.show();
        self.label(8, "正在核对服务器…");
        thread::spawn(move || {
            let _ = tx.send(work());
        });
    }
    pub(super) unsafe fn manage(&mut self, v: Value) {
        if self.owner_job.is_some() {
            return;
        }
        let Some(a) = self.account.clone().filter(Account::owner) else {
            return;
        };
        if v["action"] == "package" {
            use voice_client::dedicated::{export, filename};
            let Some(dir) = folder(self.win) else { return };
            self.job(move || {
                let sample =
                    filename(&a.endpoint, &"00".repeat(32)).ok_or("地址过长，请改用普通邀请码")?;
                if dir.join(sample).as_os_str().len() > 250 {
                    return Err("路径过长，请选择更短的保存目录".into());
                }
                let reply = a.request("owner", &v.to_string())?;
                let id = reply["id"].as_str().ok_or("缺少邀请编号")?;
                let name = filename(&a.endpoint, reply["token"].as_str().unwrap_or(""))
                    .ok_or("专属邀请无效")?;
                if crate::image::Image::open()
                    .and_then(|source| export(&source.path, &dir, &name))
                    .is_err()
                {
                    let revoked = a
                        .request(
                            "owner",
                            &json!({"action":"revoke_package","package":id}).to_string(),
                        )
                        .is_ok();
                    return Err(if revoked {
                        "保存失败，已撤销本次邀请"
                    } else {
                        "保存失败，请在专属邀请列表中核对并撤销"
                    }
                    .into());
                }
                Ok(Reply::Done(format!(
                    "已保存 OpenVoice-{}…exe · 请保留文件名转发",
                    &name[10..20]
                )))
            });
            return;
        }
        self.job(move || {
            let reply = a.request("owner", &v.to_string())?;
            match v["action"].as_str() {
                Some("status") => Ok(Reply::Menu(reply)),
                Some("invite") => {
                    let s = voice_server::invitation::encode(
                        &a.endpoint.addr(),
                        a.endpoint.pin.as_deref().unwrap_or(""),
                        reply["token"].as_str().unwrap_or(""),
                    )
                    .ok_or("邀请码生成失败")?;
                    Ok(Reply::Copied(s))
                }
                Some("transfer") => Ok(Reply::Done("服主已转让，旧邀请码已撤销".into())),
                _ => Ok(Reply::Done("服务器设置已更新".into())),
            }
        });
    }
    pub(super) unsafe fn owner_tick(&mut self) {
        let Some(r) = self.owner_job.as_ref().and_then(|rx| match rx.try_recv() {
            Ok(v) => Some(v),
            Err(TryRecvError::Disconnected) => Some(Err("管理任务中断".into())),
            _ => None,
        }) else {
            return;
        };
        self.owner_job = None;
        self.show();
        match r {
            Err(e) => self.label(8, &e),
            Ok(Reply::Checked(code, addr, owner)) => {
                self.invitation = Some(code);
                self.registering = true;
                self.label(21, &addr);
                self.label(22, "");
                self.label(23, "");
                self.show();
                self.label(
                    8,
                    if owner {
                        "已核对服务器身份 · 注册唯一服主"
                    } else {
                        "已核对服务器身份 · 注册普通账号"
                    },
                );
                SetFocus(self.controls[22]);
            }
            Ok(Reply::Menu(v)) => {
                self.label(8, "服主管理");
                if let Some(cmd) = self.owner_menu(&v) {
                    self.manage(cmd)
                }
            }
            Ok(Reply::Copied(s)) => {
                if !copy_code(self.win, &s) {
                    self.label(8, "复制失败，请重新生成")
                } else {
                    self.label(8, "新邀请码已复制，旧码已失效")
                }
            }
            Ok(Reply::Done(s)) => {
                self.label(8, &s);
                self.heartbeat = None;
                self.refresh = Instant::now() - Duration::from_secs(26);
            }
        }
    }
    unsafe fn owner_menu(&self, v: &Value) -> Option<Value> {
        let choose = |items: Vec<String>| self.choices_menu(SHIELD, &items, usize::MAX);
        let confirm = |s: &str| {
            MessageBoxW(
                self.win,
                wide(s).as_ptr(),
                wide("服主管理").as_ptr(),
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
            ) == IDYES
        };
        let font = SendMessageW(self.controls[3], WM_GETFONT, 0, 0) as usize;
        let button_font = SendMessageW(self.controls[GEAR], WM_GETFONT, 0, 0) as usize;
        let initial = v["name"] == "";
        let i = if initial {
            0
        } else {
            choose(vec![
                "服务器名称与资源".into(),
                "生成并复制邀请码（旧码失效）".into(),
                "撤销邀请码".into(),
                "成员管理与服主转让".into(),
                "频道管理".into(),
                "查看资源用量".into(),
                "生成专属客户端 EXE".into(),
                "查看或撤销专属邀请".into(),
            ])?
        };
        let number = |s: &str| s.parse::<u64>().ok();
        match i {
            0 => {
                let r = &v["resources"];
                let [name, b, m, n] = edit(
                    self.win,
                    font,
                    button_font,
                    if initial {
                        "初始化你的服务器"
                    } else {
                        "服务器设置"
                    },
                    [
                        "服务器名称",
                        "公网出口带宽（Mbps）",
                        "每月流量（GB，0 不限）",
                        "最大在线人数（1–256）",
                    ],
                    [
                        v["name"].as_str()?.into(),
                        r["bandwidth_mbps"].to_string(),
                        r["monthly_traffic_gb"].to_string(),
                        r["max_online_users"].to_string(),
                    ],
                )?;
                Some(
                    json!({"action":"configure","config":{"name":name,"resources":{"bandwidth_mbps":number(&b)?,"monthly_traffic_gb":number(&m)?,"max_online_users":number(&n)?}}}),
                )
            }
            1 => Some(json!({"action":"invite"})),
            2 => confirm("撤销当前邀请码？已经注册的成员不受影响。")
                .then(|| json!({"action":"revoke"})),
            3 => {
                let users = v["users"]
                    .as_array()?
                    .iter()
                    .filter(|u| u["owner"] == false)
                    .collect::<Vec<_>>();
                if users.is_empty() {
                    self.label(8, "还没有普通成员");
                    return None;
                }
                let u = users[choose(
                    users
                        .iter()
                        .map(|u| {
                            format!(
                                "{} · {}",
                                u["name"].as_str().unwrap_or(""),
                                if u["enabled"] == false {
                                    "已封禁"
                                } else if u["online"] == true {
                                    "在线"
                                } else {
                                    "离线"
                                }
                            )
                        })
                        .collect(),
                )?];
                let ops = if u["enabled"] == true {
                    vec![
                        ("踢出并注销", "kick"),
                        ("封禁", "ban"),
                        ("转让唯一服主", "transfer"),
                    ]
                } else {
                    vec![("解除封禁", "enable")]
                };
                let (label, op) = ops[choose(ops.iter().map(|p| p.0.to_owned()).collect())?];
                confirm(&format!(
                    "确定对「{}」执行「{}」？",
                    u["name"].as_str()?,
                    label
                ))
                .then(|| json!({"action":op,"id":u["id"]}))
            }
            4 => {
                let channels = v["channels"].as_array()?;
                let mut labels: Vec<_> = channels
                    .iter()
                    .map(|c| {
                        format!(
                            "{}   {}/{}",
                            c["name"].as_str().unwrap_or(""),
                            c["online"],
                            c["capacity"]
                        )
                    })
                    .collect();
                if channels.len() < 32 {
                    labels.push("＋ 添加频道".into())
                }
                let index = choose(labels)?;
                let default = json!({"name":"","capacity":32,"height":1080,"fps":60});
                let c = channels.get(index).unwrap_or(&default);
                if index != 0 && c["online"].as_u64().unwrap_or(0) > 0 {
                    self.label(8, "请在频道无人时编辑");
                    return None;
                }
                if index + 1 == channels.len()
                    && index > 0
                    && choose(vec!["编辑频道".into(), "删除末尾频道".into()])? == 1
                {
                    return confirm("确定删除该空频道？")
                        .then(|| json!({"action":"channel","index":index,"channel":null}));
                }
                let [name, n, h, f] = edit(
                    self.win,
                    font,
                    button_font,
                    "频道设置",
                    [
                        "频道名称",
                        "频道人数（1–32）",
                        "最高分辨率（720 / 1080）",
                        "最高帧率（30 / 60）",
                    ],
                    [
                        c["name"].as_str()?.into(),
                        c["capacity"].to_string(),
                        c["height"].to_string(),
                        c["fps"].to_string(),
                    ],
                )?;
                Some(
                    json!({"action":"channel","index":index,"channel":{"name":name,"capacity":number(&n)?,"height":number(&h)?,"fps":number(&f)?}}),
                )
            }
            6 => {
                let hours = [1, 24, 72, 168, 720][choose(vec![
                    "有效 1 小时".into(),
                    "有效 24 小时".into(),
                    "有效 3 天".into(),
                    "有效 7 天".into(),
                    "有效 30 天".into(),
                ])?];
                let limits = [1, 2, 3, 5, 10, 20, 32, 50, 100, 256];
                let limit =
                    limits[choose(limits.iter().map(|n| format!("允许 {n} 人注册")).collect())?];
                Some(json!({"action":"package","hours":hours,"limit":limit}))
            }
            7 => {
                let items = v["packages"].as_array()?;
                if items.is_empty() {
                    self.label(8, "没有有效的专属邀请");
                    return None;
                }
                let labels = items
                    .iter()
                    .map(|item| {
                        format!(
                            "{}  ·  余 {} 人  ·  约 {} 小时",
                            item["id"]
                                .as_str()
                                .unwrap_or("")
                                .chars()
                                .take(10)
                                .collect::<String>(),
                            item["left"],
                            item["hours"]
                        )
                    })
                    .collect();
                let item = &items[choose(labels)?];
                confirm("撤销这份专属客户端的注册邀请？已注册账号仍可登录。")
                    .then(|| json!({"action":"revoke_package","package":item["id"]}))
            }
            _ => {
                let msg = format!(
                    "在线 {} 人　共享 {} 路　观看 {} 人\nCPU {}%　内存 {}%\n本月已用 {:.3} GB",
                    v["online"],
                    v["shares"],
                    v["viewers"],
                    v["cpu"],
                    v["memory"],
                    v["used"].as_f64()? / 1e9
                );
                MessageBoxW(
                    self.win,
                    wide(&msg).as_ptr(),
                    wide("服务器资源").as_ptr(),
                    MB_OK,
                );
                None
            }
        }
    }
}

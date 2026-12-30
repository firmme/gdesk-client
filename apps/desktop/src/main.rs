#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
use anyhow::Result;
use ed25519_dalek::SigningKey;
use futures_util::{SinkExt, StreamExt};
use protocol::*;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{sync::mpsc, time::timeout};
use tokio_tungstenite::{connect_async, tungstenite::Message};
mod admin;
#[cfg(windows)]
mod app_window_windows;
#[cfg(windows)]
mod virtual_driver;
mod assist;
mod audio;
mod audit;
mod autostart;
mod clipboard;
#[cfg(windows)]
mod desktop;
#[cfg(windows)]
mod dxgi;
mod files;
mod files_ui;
mod gestures;
mod headless;
#[cfg(windows)]
mod touchpad_win;
#[cfg_attr(target_os = "macos", path = "macos/identity.rs")]
mod identity;
#[cfg_attr(target_os = "macos", path = "macos/instance.rs")]
mod instance;
mod mapping;
mod layout_journal;
mod net;
mod port_forward;
mod port_forward_ui;
mod port_notice;
mod power;
mod preferences;
mod privacy_screen;
mod operation_log;
#[cfg(windows)]
mod remote_lock;
mod punch;
mod renderer;
#[cfg_attr(target_os = "macos", path = "macos/service.rs")]
mod service;
mod shortcuts;
mod terminal;
mod terminal_ui;
mod tools;
mod ui;
mod updates;
#[cfg(any(windows, test))]
#[path = "../../../crates/mobile-controller/src/host_nut.rs"]
mod host_nut;
#[cfg(test)]
#[path = "../../../crates/mobile-controller/src/nut.rs"]
mod nut;
mod video;
mod window_picker;
const APP_NAME: &str = "GDesk";
use protocol::endpoints::{COORDINATOR as URL, HOST};
#[derive(Clone)]
struct Switch {
    peer: String,
    affected: Vec<(String, String)>,
}
fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Desktop => "远程桌面",
        Kind::Assist => "远程协助",
        Kind::Files => "文件",
        Kind::Terminal => "终端",
        Kind::Tcp => "端口映射",
        Kind::Benchmark => "测速",
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
enum AppIntent {
    Picker,
    Scan,
    Open(String),
}

#[derive(Clone)]
enum AppCatalogState {
    Loading,
    Ready { apps: std::sync::Arc<[protocol::app_window::CatalogApp]>, truncated: bool },
    Error(String),
}

#[derive(Clone)]
struct RestartWait {
    peer: String,
    account: i64,
    until: Instant,
    earliest: Instant,
    original_version: Option<String>,
    saw_offline: bool,
    view_only:bool,
    app:Option<AppIntent>,
}
impl RestartWait {
    fn new(peer: String, account: i64, original_version: Option<String>,view_only:bool,app:Option<AppIntent>) -> Self {
        let now=Instant::now();
        Self { peer, account, until:now+Duration::from_secs(30),
            earliest:now+Duration::from_secs(5), original_version, saw_offline:false,view_only,app }
    }
    fn ready(&mut self, peer: Option<&Device>, now: Instant) -> bool {
        let Some(peer)=peer.filter(|p|p.online && !p.controller_only() && !p.is_android_host()) else {
            self.saw_offline=true;return false;
        };
        now>=self.earliest && (self.saw_offline || peer.app_version!=self.original_version
            || now>=self.earliest+Duration::from_secs(10))
    }
}
#[test]
fn update_reconnect_waits_for_restart_and_rejects_controller_only() {
    let mut w=RestartWait::new("peer".into(),1,Some("0.6.11".into()),false,None);
    let mut p=Device {id:"peer".into(),name:"PC".into(),online:true,role:Some("mac".into()),machine:None,
        last_seen:None,last_ip:None,app_version:Some("0.6.11".into()),form_factor:None,permissions:None, desktop_session: None};
    assert!(!w.ready(Some(&p),w.earliest));
    assert!(!w.ready(None,w.earliest));
    p.role=Some("ios".into());assert!(!w.ready(Some(&p),w.earliest));
    p.role=Some("mac".into());p.app_version=Some("0.6.12".into());
    assert!(w.ready(Some(&p),w.earliest));
}
#[derive(Default)]
struct Model {
    clipboard_staged: clipboard::PublishedFiles,
    updates: updates::Updates,
    account_ready: bool,
    feature_permissions_supported: bool,
    feature_patch_supported: bool,
    cross_assist_supported: bool,
    self_permissions: FeaturePermissions,
    audit: audit::Model,
    user: Option<i64>,
    providers: Vec<String>,
    auth_url: Option<String>,
    awaiting_pin: bool,
    auth_error: String,
    assist: assist::Access,
    codes: HashMap<String, String>,
    benchmarks: HashMap<String, String>,
    preference_writer: Option<std::sync::mpsc::SyncSender<()>>,
    preferences: preferences::Store,
    request_ids_supported: bool,
    pending_ids: HashMap<String, u64>,
    pending_viewports: HashMap<String, [u32; 3]>,
    session_viewports: HashMap<String, [u32; 3]>,
    app_window_pending: HashMap<String, AppIntent>,
    app_window_requests: HashMap<String, AppIntent>,
    app_unlock_peer: Option<(String, AppIntent)>,
    pending_app_switch: Option<(String, AppIntent, Instant)>,
    app_catalogs: HashMap<String, AppCatalogState>,
    desktop_request_pending: std::collections::HashSet<String>,
    app_window_sessions: std::collections::HashSet<String>,
    controller: Option<(String, String)>,
    switch: Option<Switch>,
    failure: Option<String>,
    pending: HashMap<String, Instant>,
    pending_android_control: std::collections::HashSet<String>,
    android_control_sessions: std::collections::HashSet<String>,
    pending_kind: HashMap<String, Kind>,
    outbound_sessions: HashMap<String, (String, Kind)>,
    focus_requests: std::collections::HashSet<String>,
    permit: admin::Permit,
    unattended: admin::Unattended,
    host_power: Option<power::Awake>,
    panels: HashMap<String, tools::PanelRef>,
    peers: Vec<Device>,
    session_peers: HashMap<String, String>,
    sessions: HashMap<String, String>,
    cancellations: HashMap<String, tokio::sync::oneshot::Sender<()>>,
    live_links: HashMap<String, (quinn::Connection, Kind, bool)>,
    updating_host: bool,
    restart_wait: HashMap<String, RestartWait>,
    reconnect_watch: std::collections::HashSet<String>,
    log: Vec<String>,
    online: bool,
    revoked: bool,
}
const REVOKED: &str = "此设备的访问权限已被管理员撤销，已停止自动重连。请联系管理员核对设备 ID。";
type Shared = Arc<Mutex<Model>>;
pub(crate) fn observed_peer_ip(state: &Shared, peer: &str) -> Option<std::net::IpAddr> {
    state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peers
        .iter()
        .find(|d| d.online && d.id == peer)
        .and_then(|d| d.last_ip.as_ref()?.parse().ok())
}
fn note(state: &Shared, text: impl Into<String>) {
    let text = format!("{} {}", operation_log::timestamp(), text.into());
    eprintln!("{text}");
    let dump = {
        let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
        s.log.push(text);
        if s.log.len() > 40 {
            s.log.remove(0);
        }
        if std::env::args().any(|x| x == "--diagnostic") {
            let text=s.log.join("\n");
            let mut start=text.len().saturating_sub(1024*1024);
            while !text.is_char_boundary(start) { start+=1; }
            Some(("diagnostic.log", text[start..].to_owned()))
        } else {
            None
        }
    };
    if let Some((file, content)) = dump {
        let _ = std::fs::write(identity::home().join(file), content);
    }
}
fn trace(tag: &str, val: u64) {
    use std::io::Write;
    static LOG: std::sync::OnceLock<Option<(Instant, Mutex<std::io::BufWriter<std::fs::File>>)>> =
        std::sync::OnceLock::new();
    if let Some((start, file)) = LOG.get_or_init(|| {
        if !std::env::args().any(|a| a == "--frame-stats") {
            return None;
        }
        let f = std::fs::File::create(identity::home().join("frame-stats.csv")).ok()?;
        Some((Instant::now(), Mutex::new(std::io::BufWriter::new(f))))
    }) {
        let mut out = file.lock().unwrap();
        let _ = writeln!(out, "{},{},{}", start.elapsed().as_micros(), tag, val);
        if matches!(tag, "delay" | "paused" | "blocked" | "cpu") || tag.starts_with("clipboard-") {
            let _ = out.flush();
        }
    }
}
fn interactive_admin() -> bool {
    #[cfg(target_os = "macos")]
    {
        false
    }
    #[cfg(windows)]
    {
        admin::elevated() && !service::is_host() && !desktop::is_system()
    }
}
// Device presentation metadata is never used for identity, role or authorization.
pub(crate) fn device_form_factor() -> Option<&'static str> {
    static KIND: std::sync::OnceLock<Option<&'static str>> = std::sync::OnceLock::new();
    *KIND.get_or_init(|| {
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::SystemInformation::GetSystemFirmwareTable;
            let size = unsafe { GetSystemFirmwareTable(0x52534D42, 0, std::ptr::null_mut(), 0) };
            if !(8..=1_048_576).contains(&size) { return None; }
            let mut bytes = vec![0u8; size as usize];
            if unsafe { GetSystemFirmwareTable(0x52534D42, 0, bytes.as_mut_ptr().cast(), size) } != size { return None; }
            smbios_form_factor(&bytes[8..])
        }
        #[cfg(target_os = "macos")]
        {
            let result = std::process::Command::new("/usr/sbin/system_profiler").args(["SPHardwareDataType", "-json"]).output().ok()?;
            if !result.status.success() { return None; }
            let v: serde_json::Value = serde_json::from_slice(&result.stdout).ok()?;
            let name = v["SPHardwareDataType"][0]["machine_name"].as_str()?.to_ascii_lowercase();
            if name.contains("macbook") { Some("macbook") }
            else if name.contains("mac mini") { Some("macmini") }
            else if name.contains("mac") { Some("mac_desktop") }
            else { None }
        }
    })
}

#[cfg(windows)]
fn smbios_form_factor(table: &[u8]) -> Option<&'static str> {
    let mut i=0usize;
    while i+4<=table.len() {
        let kind=table[i];
        let len=table[i+1] as usize;
        if len<4 || i+len>table.len() { return None; }
        if kind==3 && len>=6 {
            return match table[i+5] & 0x7f {
                8|9|10|14|31|32 => Some("win_laptop"),
                3|4|5|6|7|13|15|16|17|23|24|34|35|36 => Some("win_desktop"),
                _ => None
            };
        }
        let tail=&table[i+len..];
        i += len + tail.windows(2).position(|p|p==[0,0])? + 2;
    }
    None
}

#[cfg(windows)]
#[test]
fn hardware_form_factor_uses_chassis_not_hostname() {
    assert_eq!(smbios_form_factor(&[3,6,0,0,0,9,0,0]),Some("win_laptop"));
    assert_eq!(smbios_form_factor(&[3,6,0,0,0,3,0,0]),Some("win_desktop"));
    assert_eq!(smbios_form_factor(&[3,6,0,0,0,0,0,0]),None);
    assert_eq!(smbios_form_factor(&[3,9,0,0,0,9]),None);
}

fn main() -> Result<()> {
    #[cfg(windows)]
    if audio::restore_helper() { return Ok(()); }
    #[cfg(windows)]
    if std::env::args().any(|a|a=="--test-audio-output") { return audio::test_loopback(); }
    #[cfg(windows)]
    if std::env::args().any(|a|a=="--test-audio-crash") { return audio::test_crash_restore(); }
    #[cfg(windows)]
    if std::env::args().any(|a|a=="--test-audio-crash-child") { return audio::test_crash_child(); }
    #[cfg(windows)]
    virtual_driver::helper();
    #[cfg(windows)]
    service::maintenance_helper();
    #[cfg(windows)]
    service::auto_update_helper();
    if std::env::args().any(|arg| arg == "--version") {
        println!("GDesk {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    // Set Per-Monitor V2 DPI awareness before any service/headless/network code
    // runs so GetSystemMetrics and DXGI desktop coordinates always share the
    // same physical pixel space (including in --service-host mode without GUI).
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::UI::HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
        };
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    #[cfg(windows)]
    if let Some(pipe) = service::app_worker::mode() {
        return service::app_worker::run(&pipe);
    }
    #[cfg(target_os="macos")]
    if std::env::args().nth(1).as_deref() == Some("--headless-display-owner") {
        return headless::helper();
    }
    #[cfg(target_os="macos")]
    if updates::probe_mode() { return Ok(()); }
    if updates::helper_mode() {
        return Ok(());
    }
    #[cfg(windows)]
    if std::env::args().any(|a| a == "--install-service") {
        return service::install_with_feedback();
    }
    #[cfg(windows)]
    if std::env::args().any(|a| a == "--service") {
        return service::run_service();
    }
    let diag = std::env::args().any(|x| x == "--diagnostic");
    #[cfg(target_os="macos")]
    let handed_key=updates::receive_key(URL)?;
    #[cfg(target_os="macos")]
    let Some(_instance) = ({
        let until=Instant::now()+Duration::from_secs(5);
        loop {
            let lock=instance::acquire(diag)?;
            if lock.is_some() || handed_key.is_none() || Instant::now()>=until {break lock;}
            std::thread::sleep(Duration::from_millis(100));
        }
    }) else {updates::instance_error();return Ok(());};
    #[cfg(windows)]
    let Some(_instance) = instance::acquire(diag)? else {return Ok(());};
    let rt = tokio::runtime::Runtime::new()?;
    let _guard = rt.enter();
    if !diag && !service::is_host() {
        std::thread::spawn(|| loop {
            while video::app::app_desktop_state() != protocol::app_window::DesktopState::Ready {
                std::thread::sleep(Duration::from_secs(2));
            }
            #[cfg(windows)]
            app_window_windows::recover_layouts();
            #[cfg(target_os = "macos")]
            video::recover_layouts();
            // Cheap journal scan; active sessions hold their leases.
            std::thread::sleep(Duration::from_secs(30));
        });
    }
    #[cfg(target_os="macos")]
    if updates::preflight()? { return Ok(()); }
    #[cfg(target_os="macos")]
    let key = Arc::new(match handed_key {Some(key)=>{updates::authorize_in_background(URL);key},None=>identity::load(URL)?});
    #[cfg(windows)]
    let key = Arc::new(identity::load(URL)?);
    #[cfg(target_os="macos")]
    updates::remember_key(key.clone());
    if !diag { headless::start(); }
    let id = hex::encode(key.verifying_key());
    let state = Shared::default();
    let system_log = operation_log::Context::system();
    operation_log::record(system_log.as_ref(), "app_start", "success", Default::default());
    if !diag && !service::is_host() {
        let disabled = std::fs::read(identity::home().join("disable-updates.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(false);
        {
            let mut m = state.lock().unwrap();
            m.updates.disabled = disabled;
            m.updates.route = updates::Route::load();
            m.updates.source = updates::Source::load();
        }
        let failure = updates::take_failure();
        if let Some(ref message) = failure {
            state.lock().unwrap().updates.status = message.clone();
        }
        if !disabled && failure.is_none() {
            updates::check(&state);
        }
    }
    if !diag && !service::is_host() && !interactive_admin() {
        {
            let mut model = state.lock().unwrap();
            model.assist = assist::Access::load();
            model.preferences = preferences::Store::load();
        }
        match admin::Unattended::load() {
            Ok(policy) => state.lock().unwrap().set_unattended(policy),
            Err(e) => note(&state, format!("无人值守未启用：读取设置失败 ({e})")),
        }
    }
    if service::is_host() {
        #[cfg(windows)]
        rt.spawn(service::app_worker::recover_on_startup());
        #[cfg(windows)]
        rt.spawn(service::watch_update_restart(state.clone()));

        let guard = power::Awake::request(false);
        if guard.is_none() {
            note(&state, "无法阻止系统自动睡眠");
        }
        state.lock().unwrap().host_power = guard;
    }
    let (tx, mut rx) = mpsc::channel(64);
    let view = state.clone();
    #[cfg(windows)]
    let name = std::env::var("COMPUTERNAME")?;
    #[cfg(target_os = "macos")]
    let name = service::computer_name();
    note(&state, format!("{name} {id}"));
    let name = identity::display_identity(&name, URL);
    let task = rt.spawn(async move {
        let mut offline_logged=false;
        loop {
            let res = run(&name, key.clone(), &view, &mut rx, diag).await;
            let was_online = view.lock().unwrap().online;
            if was_online || !offline_logged || res.is_ok() {
                operation_log::record(system_log.as_ref(), "coordination_disconnect",
                    if res.is_err() { "failed" } else { "revoked" }, Default::default());
            }
            offline_logged=true;
            {
                let mut v = view.lock().unwrap();
                v.permit.cancel();
                v.online = false;
                v.account_ready = false;
                v.feature_permissions_supported = false;
                v.feature_patch_supported = false;
                v.self_permissions = FeaturePermissions::default();
                v.audit = audit::Model::default();
                if res.is_err() && (!v.outbound_sessions.is_empty() || !v.pending.is_empty()) {
                    let names=target_names(&v,v.outbound_sessions.values().map(|(id,_)|id.as_str())
                        .chain(v.pending.keys().map(String::as_str)));
                    v.failure=Some(format!("{names}：协调连接中断，远程会话已结束。"));
                }
                v.peers.clear();
                v.cancellations.clear();
                v.live_links.clear();v.reconnect_watch.clear();
                if res.is_ok() { v.restart_wait.clear(); }
                v.sessions.clear();
                v.controller = None;
                v.request_ids_supported = false;
                v.pending_ids.clear();
                v.pending_viewports.clear();
                v.session_viewports.clear();
                v.pending.clear();
                v.pending_kind.clear();
                v.app_window_pending.clear();
                v.app_window_requests.clear();
                v.app_catalogs.clear();
                v.app_unlock_peer = None;
                v.pending_app_switch = None;
                v.desktop_request_pending.clear();
                v.app_window_sessions.clear();
                v.outbound_sessions.clear();
                v.pending_android_control.clear();
                v.android_control_sessions.clear();
                v.focus_requests.clear();
                v.codes.clear();
                v.switch = None;
                v.session_peers.clear();
                v.panels.clear();
                v.revoked = res.is_ok();
            }
            if let Err(e) = res {
                note(&view, format!("断线 {e}"))
            } else {
                note(&view, REVOKED);
                break;
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    });
    if service::is_host() {
        #[cfg(windows)]
        service::control_notice(state.clone());
        rt.block_on(std::future::pending::<()>());
    } else if diag {
        rt.block_on(async {
            let args: Vec<_> = std::env::args().collect();
            let preview = args.get(3).is_some_and(|s| s == "--first-frame");
            let mut sent = false;
            let mut sample = None;
            let mut started = false;
            let mut first_count = 0;
            let start = Instant::now();
            while start.elapsed().as_secs()
                < std::env::var("UH_SECONDS")
                    .ok()
                    .and_then(|x| x.parse().ok())
                    .unwrap_or(900)
            {
                if state.lock().unwrap().revoked {
                    break;
                }
                if let Some(target) = args.get(2)
                    && !sent
                {
                    let p = state
                        .lock()
                        .unwrap()
                        .peers
                        .iter()
                        .find(|p| p.online && !p.controller_only() && p.name.eq_ignore_ascii_case(target))
                        .cloned();
                    if let Some(p) = p {
                        sent = true;
                        sample = Some(Instant::now());
                        let _ = tx
                            .send(Msg::Open {
                                request_id: None,
                                peer: p.id,
                                kind: if preview {
                                    Kind::Desktop
                                } else {
                                    Kind::Benchmark
                                },
                            })
                            .await;
                    }
                }
                if preview && sent {
                    let panel = state.lock().unwrap().panels.values().next().cloned();
                    if let Some(p) = panel {
                        let image = {
                            let mut panel = p.lock().unwrap();
                            panel.frame.take()
                        };
                        if !started {
                            let Some(img) = image else {
                                tokio::time::sleep(Duration::from_millis(5)).await;
                                continue;
                            };
                            note(
                                &state,
                                format!(
                                    "首帧 {}×{}，从发起连接 {} ms",
                                    img.size[0],
                                    img.size[1],
                                    sample.unwrap().elapsed().as_millis()
                                ),
                            );
                            first_count = p.lock().unwrap().decoded;
                            sample = Some(Instant::now());
                        }
                        started = true;
                        if sample.unwrap().elapsed().as_secs() >= 6 {
                            let (info, count) = {
                                let panel = p.lock().unwrap();
                                (panel.info.clone(), panel.decoded)
                            };
                            let elapsed = sample.unwrap().elapsed().as_secs_f64();
                            note(
                                &state,
                                format!(
                                    "连续解码 {info} · {elapsed:.2}s 平均 {:.2} FPS",
                                    (count - first_count) as f64 / elapsed
                                ),
                            );
                            break;
                        }
                    }
                }
                if sent
                    && state
                        .lock()
                        .unwrap()
                        .log
                        .iter()
                        .any(|m| m.contains("Mbps") || m.contains("失败"))
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(if preview { 10 } else { 200 })).await;
            }
            let sessions: Vec<_> = state.lock().unwrap().sessions.keys().cloned().collect();
            for sid in sessions {
                let _ = tx.send(Msg::Stop(sid)).await;
            }
            for _ in 0..60 {
                if state.lock().unwrap().sessions.is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
    } else {
        let writer = preferences::start_writer(&state)?;
        let result = ui::show(state.clone(), tx, id, task.abort_handle());
        state.lock().unwrap().preference_writer.take();
        let _ = writer.join();
        task.abort();
        drop(_guard);
        rt.shutdown_timeout(Duration::from_secs(2));
        return result;
    }
    task.abort();
    let _ = rt.block_on(task);
    Ok(())
}
fn remove_session(state: &Shared, sid: &str) -> Option<String> {
    let mut v = state.lock().unwrap();
    if let Some(cancel) = v.cancellations.remove(sid) {
        let _ = cancel.send(());
    }
    if v.controller.as_ref().is_some_and(|(id, _)| id == sid) {
        v.controller = None;
    }
    v.live_links.remove(sid);
    v.panels.remove(sid);
    v.outbound_sessions.remove(sid);
    v.session_viewports.remove(sid);
    v.app_window_sessions.remove(sid);
    v.android_control_sessions.remove(sid);
    v.app_window_requests.remove(sid);
    v.focus_requests.remove(sid);
    v.session_peers.remove(sid);
    v.sessions.remove(sid)
}

fn session_hint(reason: &str) -> &'static str {
    if reason.contains("协助") {
        "协助未建立，请检查验证码、对端开关及客户端版本。"
    } else if reason.contains("对端授权") {
        "对端授权未通过或已超时，请重试并让对方在 GDesk 中确认。"
    } else if reason.contains("录屏") {
        "屏幕采集未授权，请在对端 Mac 的「诊断 → 连接前检查」开启录屏权限。"
    } else if reason.contains("仅直连") {
        "仅直连未能建立，没有改用中继。可在设备详情改为自动或仅中继后重试。"
    } else if reason.contains("仅中继") {
        "仅中继未能建立，没有改用直连。请检查网络，或更改连接线路后重试。"
    } else if reason.contains("超时") {
        "建立连接超时，请检查双方网络与设备在线状态。"
    } else if reason.contains("FFmpeg") || reason.contains("ffmpeg") {
        "视频初始化失败，请在「诊断」中检查 FFmpeg。"
    } else if reason.contains("启动") {
        "会话启动失败，请检查双方版本和网络后重试。"
    } else {
        "会话中断，请在对端确认连接请求、访问权限与网络状态。"
    }
}
impl Model {
    fn track_request(&mut self, key: String, kind: Kind, id: Option<u64>) {
        self.pending.insert(key.clone(), Instant::now());
        self.pending_kind.insert(key.clone(), kind);
        if let Some(id) = id { self.pending_ids.insert(key, id); }
    }

    fn matches_request(&self, key: &str, kind: Kind, id: Option<u64>) -> bool {
        self.pending_kind.get(key) == Some(&kind)
            && self.pending.contains_key(key)
            && self.pending_ids.get(key).copied() == id
    }

    fn clear_request(&mut self, key: &str, reason: &str) {
        self.pending.remove(key);
        self.pending_kind.remove(key);
        self.pending_ids.remove(key);
        self.pending_viewports.remove(key);
        self.pending_android_control.remove(key);
        self.desktop_request_pending.remove(key);
        self.reconnect_watch.remove(key);
        self.codes.remove(key);
        if self.app_window_pending.remove(key) == Some(AppIntent::Scan)
            && matches!(self.app_catalogs.get(key), Some(AppCatalogState::Loading))
        {
            self.app_catalogs.insert(key.into(), AppCatalogState::Error(reason.into()));
        }
    }
}

#[test]
fn pending_replies_are_scoped_and_late_attempts_are_rejected() {
    let mut m = Model::default();
    m.track_request("a".into(), Kind::Files, Some(1));
    m.track_request("b".into(), Kind::Desktop, Some(2));
    m.app_window_pending.insert("b".into(), AppIntent::Scan);
    m.clear_request("a", "offline");
    assert!(m.matches_request("b", Kind::Desktop, Some(2)));
    assert!(m.app_window_pending.get("b") == Some(&AppIntent::Scan));
    m.clear_request("b", "timeout");
    m.track_request("b".into(), Kind::Desktop, Some(3));
    assert!(!m.matches_request("b", Kind::Desktop, Some(2)));
    assert!(!m.matches_request("b", Kind::Desktop, None));
    assert!(!m.matches_request("b", Kind::Terminal, Some(3)));
}

fn target_names<'a>(model: &Model, peers: impl Iterator<Item = &'a str>) -> String {
    let mut names: Vec<_> = peers.map(|id| model.peers.iter().find(|d| d.id == id)
        .map(|d| d.name.clone())
        .unwrap_or_else(|| id.strip_prefix("assist:").map(str::to_owned)
            .unwrap_or_else(|| assist::machine(id)))).collect();
    names.sort(); names.dedup();
    if names.is_empty() { "协调服务".into() } else { names.join("、") }
}
#[test]
fn connection_failure_target_names_are_stable_and_deduplicated() {
    let mut model=Model::default();
    model.peers=serde_json::from_value(serde_json::json!([
        {"id":"one","name":"GUI7","online":true},
        {"id":"two","name":"MacBook","online":true}
    ])).unwrap();
    assert_eq!(target_names(&model,["one","two","one"].into_iter()),"GUI7、MacBook");
    assert_eq!(target_names(&model,["assist:ABCD1234ABCD"].into_iter()),"ABCD1234ABCD");
    assert_eq!(target_names(&model,std::iter::empty()),"协调服务");
    let state=Arc::new(Mutex::new(model));
    state.lock().unwrap().sessions.insert("a".into(),"GUI7 · 远程桌面 · 正在连接…".into());
    peer_stopped(&state,"a");
    assert!(state.lock().unwrap().failure.as_deref().unwrap().starts_with("GUI7"));
}
fn peer_stopped(state: &Shared, sid: &str) {
    if let Some(label) = remove_session(state, sid) {
        if label.ends_with(" · 远程协助 · 正在连接…") {
            state.lock().unwrap().failure = Some(format!("{label}：{}", session_hint("协助")));
        } else if label.ends_with("正在连接…") {
            state.lock().unwrap().failure =
                Some(format!("{label}：会话启动中断，请检查对端是否在线并确认访问请求。"));
        }
        note(
            state,
            format!("连接失败或已中断，对端离线或会话被取消 · {label}"),
        );
    }
}

#[cfg(windows)]
fn windows_inbound(model: &Model, host: bool, peer: &str, kind: Kind, confirm_only: bool) -> bool {
    if !host || !model.online || !model.account_ready || model.user.is_none() || model.revoked {
        return false;
    }
    if kind == Kind::Assist || confirm_only {
        return kind == Kind::Assist && confirm_only;
    }
    model.peers.iter().any(|d| d.online && d.id == peer)
}

#[cfg(all(test, windows))]
#[test]
fn windows_only_accepts_bound_service_requests() {
    let mut model = Model { online: true, account_ready: true, user: Some(1), ..Default::default() };
    model.peers.push(Device {
        id: "controller".into(), role: Some("ctrl".into()), online: true, name: "PC".into(),
        machine: None, last_seen: None, last_ip: None, app_version: None, form_factor: None, permissions: None, desktop_session: None,
    });
    for kind in [Kind::Desktop, Kind::Files, Kind::Terminal, Kind::Tcp, Kind::Benchmark] {
        assert!(!windows_inbound(&model, false, "controller", kind, false));
        assert!(windows_inbound(&model, true, "controller", kind, false));
        assert!(!windows_inbound(&model, true, "unknown", kind, false));
        assert!(!windows_inbound(&model, true, "unknown", kind, true));
    }
    assert!(!windows_inbound(&model, false, "unknown", Kind::Assist, true));
    assert!(!windows_inbound(&model, true, "controller", Kind::Assist, false));
    assert!(windows_inbound(&model, true, "unknown", Kind::Assist, true));
    model.user = None;
    assert!(!windows_inbound(&model, true, "unknown", Kind::Assist, true));
    assert!(!windows_inbound(&model, true, "controller", Kind::Desktop, false));
}

struct Tasks(tokio::task::JoinSet<()>);
struct Revoked;
async fn run(
    name: &str,
    key: Arc<SigningKey>,
    state: &Shared,
    cmd: &mut mpsc::Receiver<Msg>,
    diag: bool,
) -> Result<Revoked> {
    let (mut ws, _) = connect_async(format!("{URL}/v1/ws")).await?;
    let (out, mut outgoing) = mpsc::channel(128);
    let mut tick = tokio::time::interval(Duration::from_secs(3));
    tick.reset();
    let mut last = Instant::now();
    let mut tasks = Tasks(tokio::task::JoinSet::new());
    let mut handles = HashMap::<String, (mpsc::Sender<Msg>, String, bool)>::new();
    let mut audit_supported = false;
    let mut feishu_toggle_supported = false;
    let mut perms_supported = false;
    let mut lan_supported=false;
    let mut lan_hints=Vec::new();
    let mut probes=net::ProbeTasks::default();
    let mut next_lan_check=Instant::now();
    loop {
        let m = tokio::select! {
        _=tick.tick()=>{
            anyhow::ensure!(last.elapsed().as_secs()<12,"协调服务超时");
            if lan_supported && Instant::now()>=next_lan_check {
                next_lan_check=Instant::now()+Duration::from_secs(9);
                let current=net::local_lan_ips();
                if current!=lan_hints {probes.clear();lan_hints=current;Msg::LanHints(lan_hints.clone())}else{Msg::Ping}
            }else{Msg::Ping}
        }
        Some(m)=cmd.recv()=>m,
        Some(m)=outgoing.recv()=>m,
        Some(_)=tasks.0.join_next()=>continue,
        frame=ws.next()=>{
        let t = match frame {
            Some(Ok(Message::Text(t))) => t,
            Some(Ok(Message::Ping(payload))) => {
                last = Instant::now();
                let _ = timeout(Duration::from_secs(2), ws.send(Message::Pong(payload))).await;
                continue;
            }
            Some(Ok(Message::Pong(_))) => {
                last = Instant::now();
                continue;
            }
            _ => anyhow::bail!("连接关闭"),
        };
        last=Instant::now();
        match serde_json::from_str::<Msg>(&t)?{
        Msg::Challenge(nonce)=>{
            lan_supported=supports_lan_fast(&nonce);
            lan_hints=net::local_lan_ips();
            audit_supported = supports_connection_audit(&nonce);
            feishu_toggle_supported = supports_feishu_toggle(&nonce);
            perms_supported = supports_feature_permissions(&nonce);
            let mut v = state.lock().unwrap();
            v.audit.supported = audit_supported;
            v.audit.feishu_toggle_supported = feishu_toggle_supported;
            v.feature_permissions_supported = perms_supported;
            v.feature_patch_supported = supports_feature_patch(&nonce);
            v.request_ids_supported = supports_request_ids(&nonce);
            v.cross_assist_supported = supports_cross_assist(&nonce);
            Msg::Hello{id:hex::encode(key.verifying_key()),name:name.into(),sig:sign(&key,&format!("udphole/1/{nonce}/{name}")),version:1,app_version:Some(env!("CARGO_PKG_VERSION").into()),form_factor:device_form_factor().map(str::to_owned),assistance:true,controller_roster:true,desktop_presence:true,lan_hints:lan_supported.then(||lan_hints.clone()),lan_probe:supports_lan_probe(&nonce)&&!diag&&!interactive_admin(),cross_assist:!interactive_admin() && !diag}
        },
        Msg::Account{user,providers}=>{
            let mut v=state.lock().unwrap();
            if v.account_ready || v.user!=user {v.awaiting_pin=false;v.auth_error.clear();}
            if v.user != user {
                probes.clear();
                v.audit.records=None;
                v.audit.feishu_configured=None;
                v.audit.feishu_prefs=None;
                v.audit.feishu_status.clear();
            }
            v.account_ready=true;v.user=user;v.providers=providers;
            #[cfg(target_os="macos")]
            if v.online { updates::mark_online(); }
            if perms_supported {
                let _ = out.try_send(Msg::SubscribePermissions);
            }
            if feishu_toggle_supported && let Some(user)=user && v.audit.feishu_prefs.is_none() {
                Msg::SubscribeFeishu { user }
            } else {continue}
        }
        Msg::SelfPermissions(perms)=>{
            if perms_supported {
                state.lock().unwrap().self_permissions = perms;
            }
            continue
        }
        Msg::ConnectionAudit{records,feishu_configured}=>{
            let mut v=state.lock().unwrap();
            if audit_supported && v.user.is_some(){
                v.audit.records=Some(records);
                v.audit.feishu_configured=Some(feishu_configured);
            }
            continue
        }
        Msg::FeishuStatus{configured,error}=>{
            let mut v=state.lock().unwrap();
            if audit_supported && v.user.is_some(){
                if let Some(enabled)=configured{v.audit.feishu_configured=Some(enabled);}
                v.audit.feishu_status=error.unwrap_or_else(||{
                    if configured == Some(true) {"已保存飞书通知".into()} else {"已关闭飞书通知".into()}
                });
            }
            continue
        }
        Msg::AccountFeishu{user,state:prefs}=>{
            let mut v=state.lock().unwrap();
            if feishu_toggle_supported && v.user==Some(user) {
                v.audit.feishu_prefs=Some(prefs);
                v.audit.feishu_status.clear();
            }
            continue
        }
        Msg::AccountFeishuError{user,message}=>{
            let mut v=state.lock().unwrap();
            if feishu_toggle_supported && v.user==Some(user) {v.audit.feishu_status=message;}
            continue
        }
        Msg::AuthUrl(url)=>{
            if url.starts_with("https://gdeskapi.gblg.fun/auth/start/"){
                let mut v=state.lock().unwrap();v.auth_url=Some(url);v.awaiting_pin=true;v.auth_error.clear();
            }
            continue
        }
        Msg::AuthError(error)=>{state.lock().unwrap().auth_error=error;continue}
        Msg::Revoked=>return Ok(Revoked),
        Msg::Peers(p)=>{note(state,format!("设备列表更新，同账号设备 {} 台，在线 {} 台",p.len(),p.iter().filter(|x|x.online).count()));
        handles.retain(|sid,(_,peer,confirm_only)| {
            if *confirm_only {return true;}
            let online=p.iter().any(|d| d.id==*peer && d.online);
            if !online {peer_stopped(state,sid);}
            online
        });
        let mut v=state.lock().unwrap();v.peers=p;if v.online{continue} v.online=true;
        operation_log::record(operation_log::Context::system().as_ref(), "coordination_connect", "success", Default::default());
        #[cfg(target_os="macos")]
        if v.account_ready { updates::mark_online(); }
        #[cfg(windows)]
        if service::is_host() && let Some((ticket,transfer))=service::pairing_ticket(){
            if transfer {Msg::ClaimServiceTransfer(ticket)}else{Msg::ClaimService(ticket)}
        }else{Msg::AccountStatus}
        #[cfg(target_os="macos")]
        {Msg::AccountStatus}
        },
        Msg::LanProbe{sid,peer,caller}=>{
            let allowed={let v=state.lock().unwrap();v.user.is_some()&&v.peers.iter().any(|d|d.id==peer&&d.online)&&matches!(v.preferences.route(&peer).wire(),"auto"|"direct")};
            if allowed&&!diag&&!interactive_admin(){probes.start(sid,peer,caller,key.clone(),out.clone());}
            continue
        }
        Msg::Prepare{sid,peer,kind,caller,ticket,confirm_only,lan_fast,lan_preferred,request_id}=>{
        let request_key = if confirm_only { assist_pending_key(&assist::machine(&peer)) } else { peer.clone() };
        let cross_valid = !confirm_only || (kind == Kind::Assist
            && !interactive_admin() && !diag
            && {
                let m = state.lock().unwrap();
                m.user.is_some() && (!caller || m.pending.contains_key(&assist_pending_key(&assist::machine(&peer))))
            });
        // Reject before creating session state, NAT probes or UI prompts.
        let updating=state.lock().unwrap().updating_host;
        #[cfg(windows)]
        let reject = !cross_valid || updating || if caller {
            interactive_admin()
        } else {
            !windows_inbound(&state.lock().unwrap(), service::is_host(), &peer, kind, confirm_only)
        };
        #[cfg(target_os="macos")]
        let reject = !cross_valid || updating || (!caller && ((kind == Kind::Assist && !state.lock().unwrap().assist.enabled())
            || (diag && kind != Kind::Benchmark)));
        let session_log = {
            let model = state.lock().unwrap();
            operation_log::Context::session(kind, caller, &sid,
                model.peers.iter().find(|d|d.id==peer).map(|d|d.name.as_str()))
        };
        if reject {
            operation_log::record(session_log.as_ref(), "connect", "denied", Default::default());
            Msg::Closed(sid)
        } else {
        let code;
        let (tx,rx)=mpsc::channel(8);let v=state.clone();let id=sid.clone();let done=out.clone();
        let route=std::env::var("UH_ROUTE").unwrap_or_else(|_| {
            if caller {state.lock().unwrap().preferences.route(&peer).wire().into()} else {"auto".into()}
        });
        let r=net::Request{sid:sid.clone(),peer,ticket,kind,caller,key:key.clone(),out:out.clone(),route,lan_fast,lan_preferred};
        let (cancel,stop)=tokio::sync::oneshot::channel();
        handles.insert(sid.clone(),(tx,r.peer.clone(),confirm_only));
        {
            let mut model=state.lock().unwrap();
            if caller && !diag && !model.matches_request(&request_key, kind, request_id) {
                handles.remove(&sid);
                let _ = out.try_send(Msg::Closed(sid));
                continue;
            }
            code = if caller && kind == Kind::Assist { model.codes.remove(&r.peer) } else { None };
            model.cancellations.insert(sid.clone(),cancel);
            model.session_peers.insert(sid.clone(),r.peer.clone());
            if caller {
                let name = if confirm_only { assist::machine(&r.peer) } else {
                    model.peers.iter().find(|d|d.id==r.peer).map(|d|d.name.clone()).unwrap_or_else(||r.peer.clone())
                };
                model.pending_ids.remove(&request_key);
                if let Some(viewport) = model.pending_viewports.remove(&request_key) {
                    model.session_viewports.insert(sid.clone(), viewport);
                }
                if kind.is_desktop() && model.pending_android_control.remove(&request_key) {
                    model.android_control_sessions.insert(sid.clone());
                }
                let app_intent = if kind == Kind::Desktop {
                    model.desktop_request_pending.remove(&r.peer);
                    model.app_window_pending.remove(&r.peer)
                } else {
                    None
                };
                let feature = match app_intent.as_ref() {
                    Some(AppIntent::Scan) => "扫描应用",
                    Some(_) => "远程应用",
                    None => kind_name(kind),
                };
                if let Some(intent) = app_intent {
                    model.app_window_sessions.insert(sid.clone());
                    model.app_window_requests.insert(sid.clone(), intent);
                }
                let label=format!("{name} · {feature} · 正在连接…");
                model.pending.remove(&request_key);
                model.pending_kind.remove(&request_key);
                model.outbound_sessions.insert(sid.clone(), (r.peer.clone(), kind));
                model.sessions.insert(sid,label);
            }
        }
        tasks.0.spawn(async move{
        let scan_peer = {
            let model = v.lock().unwrap();
            if caller && model.app_window_requests.get(&id) == Some(&AppIntent::Scan) {
                model.session_peers.get(&id).cloned()
            } else {
                None
            }
        };
        // Drop the session before acknowledging Stop. The coordinator remains responsive
        // while Windows releases capture, decoder and input resources.
        let app_peer = {
            let model = v.lock().unwrap();
            model.app_window_requests.get(&id)
                .zip(model.session_peers.get(&id))
                .map(|(intent, peer)| (peer.clone(), intent.clone()))
        };
        let mut history = operation_log::Span::start(session_log, "connect", Default::default());
        let (res, stopped)=tokio::select!{biased; _=stop=>(Ok(()),true),result=session(r,rx,&v,code,audit_supported,confirm_only,&mut history)=>(result,false)};
        history.finish(if stopped { "cancelled" } else if res.is_err() { "failed" } else { "closed" });
        let removed=remove_session(&v,&id);
        let locked = removed.is_some() && res.as_ref().err()
            .and_then(|e| e.downcast_ref::<video::AppDesktopUnavailable>())
            .is_some_and(|e| e.state == protocol::app_window::DesktopState::Locked);
        if locked && let Some(peer) = app_peer {
            let mut model = v.lock().unwrap();
            if model.user.is_some() && !model.revoked {
                model.app_unlock_peer = Some(peer);
            }
        }
        if let Some(peer) = &scan_peer {
            let mut model = v.lock().unwrap();
            if matches!(model.app_catalogs.get(peer), Some(AppCatalogState::Loading)) {
                let message = if let Err(e) = &res {
                    let detail = e.to_string();
                    if detail.starts_with("远程应用：") { detail } else { "扫描应用失败，请检查连接和被控端版本。".into() }
                } else {
                    "扫描应用已结束，未收到应用列表。".into()
                };
                model.app_catalogs.insert(peer.clone(), AppCatalogState::Error(message));
            }
        }
        if let Err(e)=res{
            if caller && removed.is_some() && scan_peer.is_none() && !locked {
                let reason = e.to_string();
                let hint = if reason.starts_with("远程应用：") {
                    reason
                } else if kind==Kind::Assist && reason.contains("对端授权") {
                    session_hint("协助").into()
                } else {
                    session_hint(&reason).into()
                };
                v.lock().unwrap().failure=Some(format!("{}：{hint}", removed.as_deref().unwrap_or("远程设备")));
            }
            note(&v,format!("会话失败 {e:#}"))
        }
        let _=done.send(Msg::Closed(id)).await;
        });
        continue}
        }
        Msg::DesktopDisconnected(sid)=>{
            // Signal the direct data plane too. If a mobile caller observes
            // QUIC closing before its coordinator message, it still knows
            // this was deliberate and will not attempt a network retry.
            let conn=state.lock().unwrap().live_links.get(&sid).map(|(c,_,_)|c.clone());
            if let Some(c)=conn { c.close(0u32.into(),protocol::DESKTOP_DISCONNECT_REASON); }
            handles.remove(&sid);
            peer_stopped(state,&sid);
            continue
        }
        Msg::Stop(sid)=>{
            handles.remove(&sid);
            peer_stopped(state,&sid);
            continue
        }
        m@Msg::Route{..}|m@Msg::LanOffer{..}|m@Msg::LanResult{..}|m@Msg::Start(_)=>{let sid=match &m{Msg::Start(s)|Msg::Route{sid:s,..}|Msg::LanOffer{sid:s,..}|Msg::LanResult{sid:s,..}=>s,_=>unreachable!()};
        if sid.starts_with("probe-"){probes.deliver(sid,m.clone());continue}
        if let Some((ch,_,_))=handles.get(sid){let _=ch.try_send(m);}continue}
        Msg::Conflict{peer,affected,request_id}=>{
            let mut v=state.lock().unwrap();
            if !v.matches_request(&peer,Kind::Desktop,request_id) { continue; }
            v.pending_ids.remove(&peer);
            v.pending_viewports.remove(&peer);
            v.pending.remove(&peer);
            v.pending_kind.remove(&peer);
            v.pending_android_control.remove(&peer);
            v.desktop_request_pending.remove(&peer);
            if let Some(intent) = v.app_window_pending.remove(&peer) {
                let message = "远程应用与现有会话冲突，请断开后重试。".to_owned();
                if intent == AppIntent::Scan {
                    v.app_catalogs.insert(peer.clone(), AppCatalogState::Error(message));
                } else {
                    v.failure = Some(message);
                }
            } else {
                v.switch=Some(Switch{peer,affected});
            }
            continue
        }
        error @ (Msg::Error(_) | Msg::RequestError { .. })=>{
            let mut v=state.lock().unwrap();
            let (key, e) = match error {
                Msg::RequestError { request_id, message } => {
                    let Some(key) = v.pending_ids.iter().find_map(|(key, id)| (*id == request_id).then(|| key.clone())) else { continue };
                    (Some(key), message)
                }
                // Legacy hubs cannot identify which concurrent request failed.
                Msg::Error(message) => {
                    let key = if !v.request_ids_supported && v.pending.len() == 1 {
                        v.pending.keys().next().cloned()
                    } else { None };
                    (key, message)
                }
                _ => unreachable!(),
            };
            let request_targets = target_names(&v, key.as_deref().into_iter());
            if let Some(key) = key { v.clear_request(&key, "扫描应用请求失败，请重试。"); }
            let hint:String=match e.as_str(){
                "等待旧桌面断开超时"=>"切换超时，请在原被控端断开桌面并检查网络后重试。".into(),
                "客户端版本不兼容"=>"请先更新双方客户端再使用远程协助或端口映射。".into(),
                "远程协助桌面忙"=>"该桌面正在使用或存在控制冲突，请结束原连接后再试。".into(),
                "设备不可用"=>"设备验证失败，请确认双方登录了同一账号。".into(),
                _ if e.starts_with("协助设备不可用") || e.starts_with("协助请求频繁") || e.starts_with("请先登录再发起") => e.clone(),
                "会话过多"=>"连接数已达上限，请在设备详情断开空闲会话后重试。".into(),
                "目标设备未开放文件管理权限"=>"目标设备未开放文件管理权限，请在设备权限设置中开启。".into(),
                "目标设备未开放终端权限"=>"目标设备未开放终端权限，请在设备权限设置中开启。".into(),
                "目标设备未开放端口映射权限"=>"目标设备未开放端口映射权限，请在设备权限设置中开启。".into(),
                "无权修改此设备的功能权限"=>"无权修改此设备的功能权限。".into(),
                _ if e.contains("离线")=>"对端已离线，请在目标设备启动服务或客户端后重试。".into(),
                _ if e.contains("自己")=>"不能连接本机，请选择另一台设备。".into(),
                _ if e.contains("切换")=>"桌面正在切换，请稍后重试。".into(),
                _=>"协调服务未能建立连接，请检查设备授权与版本，详见诊断。".into(),
            };
            v.failure=Some(format!("{request_targets}：{hint}"));
            drop(v);note(state,e);continue
        }
        _=>continue
        }}};
        if !audit_supported
            && matches!(
                m,
                Msg::GetConnectionAudit | Msg::ConnectionOpened(_) | Msg::SetFeishuWebhook { .. }
            )
        {
            continue;
        }
        if !feishu_toggle_supported
            && matches!(m, Msg::SubscribeFeishu { .. } | Msg::ChangeFeishu { .. })
        {
            continue;
        }
        if !perms_supported
            && matches!(
                m,
                Msg::SubscribePermissions | Msg::SetDevicePermissions { .. } | Msg::SetDeviceFeature { .. }
            )
        {
            continue;
        }
        if matches!(m, Msg::SetDeviceFeature { .. }) && !state.lock().unwrap().feature_patch_supported {
            continue;
        }
        if let Msg::Stop(sid) = &m {
            remove_session(state, sid);
            handles.remove(sid);
        }
        if let Msg::Closed(sid) = &m {
            handles.remove(sid);
        }
        timeout(
            Duration::from_secs(4),
            ws.send(Message::Text(serde_json::to_string(&m)?.into())),
        )
        .await??;
    }
}
fn assist_pending_key(machine: &str) -> String {
    format!("assist:{machine}")
}

async fn session(
    r: net::Request,
    mut rx: mpsc::Receiver<Msg>,
    v: &Shared,
    code: Option<String>,
    audit_supported: bool,
    confirm_only: bool,
    history: &mut operation_log::Span,
) -> Result<()> {
    let needs_consent = !service::is_host() && !r.caller && r.kind != Kind::Benchmark && r.kind != Kind::Tcp;
    let mut consent_guard = if needs_consent && r.kind.is_desktop() {
        Some(
            admin::DESKTOP
                .try_lock()
                .map_err(|_| anyhow::anyhow!("已有连接正在等待确认或使用本机"))?,
        )
    } else {
        None
    };
    let link = timeout(Duration::from_secs(12), net::connect(&r, &mut rx, v))
        .await
        .map_err(|_| {
            anyhow::anyhow!(match r.route.as_str() {
                "direct" | "public" => "仅直连超时",
                "relay" | "udp" | "ws" => "仅中继超时",
                _ => "连接超时，请检查对端是否在线",
            })
        })?
        .map_err(|err| match r.route.as_str() {
            "direct" | "public" => err.context("仅直连未建立"),
            "relay" | "udp" | "ws" => err.context("仅中继未建立"),
            _ => err,
        })?;
    tokio::select! {
        _ = link.conn.closed() => anyhow::bail!("连接失败，对端已断开"),
        result = timeout(Duration::from_secs(8), async {
            r.out.send(Msg::Ready(r.sid.clone())).await?;
            anyhow::ensure!(matches!(rx.recv().await, Some(Msg::Start(id)) if id == r.sid), "会话启动失败");
            Ok::<_, anyhow::Error>(())
        }) => result.map_err(|_| anyhow::anyhow!("等待会话启动超时"))??,
    }
    let allow_unattended = |model: &Model| {
        let authorized_group_peer = model.online
            && !model.revoked
            && model.peers.iter().any(|p| p.online && p.id == r.peer)
            && model.cancellations.contains_key(&r.sid);
        model
            .unattended
            .allows(r.kind, r.caller, authorized_group_peer)
    };
    let assisted = r.kind == Kind::Assist;
    #[cfg(windows)]
    if service::is_host() && !r.caller && assisted {
        if !confirm_only || service::app_worker::authorize_assist(&link.conn, &r.peer).await.is_err() {
            link.conn.close(1u32.into(), b"consent");
            anyhow::bail!("远程协助未获授权");
        }
    }
    let verified = if assisted && !confirm_only {
        match assist::exchange(&link.conn, r.caller, code, v).await {
            Ok(ok) => ok,
            Err(e) => {
                link.conn.close(1u32.into(), b"consent");
                return Err(e);
            }
        }
    } else {
        false
    };
    let unattended = needs_consent && !confirm_only && allow_unattended(&v.lock().unwrap());
    #[cfg(target_os = "macos")]
    if (verified || unattended) && r.kind.is_desktop() {
        if !service::screen_access() {
            link.conn.close(2u32.into(), b"screen");
            anyhow::bail!("被控 Mac 尚未授权 GDesk 录屏");
        }
    }
    if needs_consent && !unattended && !verified {
        if consent_guard.is_none() {
            consent_guard = Some(
                admin::DESKTOP
                    .try_lock()
                    .map_err(|_| anyhow::anyhow!("已有连接正在等待确认或使用本机"))?,
            );
        }
        if let Err(e) = admin::authorize(v, &r.peer, r.kind, &link.conn).await {
            link.conn.close(1u32.into(), b"consent");
            return Err(e);
        }
    }
    let label = format!(
        "{:?} {} · {} · {} ms",
        r.kind,
        if r.caller { "发起" } else { "接入" },
        link.path,
        link.conn.rtt().as_millis()
    );
    let peer_name = v
        .lock()
        .unwrap()
        .peers
        .iter()
        .find(|d| d.id == r.peer)
        .map(|d| d.name.clone())
        .unwrap_or_else(|| assist::machine(&r.peer));
    let label = if verified {
        format!("{peer_name} · {label} · 验证码协助")
    } else if unattended {
        format!("{peer_name} · {label} · 无人值守")
    } else {
        format!("{peer_name} · {label}")
    };
    note(v, &label);
    {
        let mut model = v.lock().unwrap();
        anyhow::ensure!(model.cancellations.contains_key(&r.sid), "连接已取消");
        anyhow::ensure!(
            !unattended || allow_unattended(&model),
            "无人值守授权已变更"
        );
        if !r.caller && r.kind.is_desktop() {
            anyhow::ensure!(!assisted || (service::is_host() && confirm_only) || model.assist.enabled(), "远程协助已关闭");
            model.controller = Some((r.sid.clone(), peer_name.clone()));
        }
        model.sessions.insert(
            r.sid.clone(),
            format!(
                "{peer_name} · {} · {} · {}",
                kind_name(r.kind),
                if r.caller { "发起" } else { "接入" },
                match link.path.split(' ').next() {
                    Some("udp") => "UDP Relay",
                    Some("ws") => "WebSocket Relay",
                    _ => net::PathBadge::from_remote(link.conn.remote_address()).label(),
                }
            ),
        );
    }
    if !r.kind.is_desktop() {
        drop(consent_guard.take());
    }
    let c = &link.conn;
    {
        let mut m=v.lock().unwrap();
        anyhow::ensure!(!m.updating_host, "被控端正在更新");
        m.live_links.insert(r.sid.clone(), (c.clone(), r.kind, r.caller));
    }
    // Record only the recognized route family, never a socket address.
    let route = match link.path.split(' ').next() {
        Some("udp") => "udp_relay",
        Some("ws") => "websocket_relay",
        _ => match net::PathBadge::from_remote(link.conn.remote_address()).label() {
            "LAN" => "lan",
            "P2P" => "p2p", "Relay" => "relay",
            _ => "direct",
        },
    };
    history.connected(operation_log::Detail { route: Some(route), ..Default::default() });
    let result = match r.kind {
        Kind::Benchmark => {
            if r.caller {
                let start = Instant::now();
                let mut tx = c.open_uni().await?;
                let buf = vec![0x5a; 65536];
                for _ in 0..64 {
                    tx.write_all(&buf).await?;
                }
                tx.finish()?;
                let hash = c.accept_uni().await?.read_to_end(32).await?;
                anyhow::ensure!(hash == blake3::hash(&vec![0x5a; 4194304]).as_bytes());
                let result = format!(
                    "上传 {:.2} Mbps   ·   延迟 {} ms",
                    33.554432 / start.elapsed().as_secs_f64(),
                    c.rtt().as_millis()
                );
                v.lock()
                    .unwrap()
                    .benchmarks
                    .insert(r.peer.clone(), result.clone());
                note(v, result);
            } else {
                let bytes = c.accept_uni().await?.read_to_end(4194304).await?;
                let mut tx = c.open_uni().await?;
                tx.write_all(blake3::hash(&bytes).as_bytes()).await?;
                tx.finish()?;
                let _ = tx.stopped().await?;
            }
            Ok(())
        }
        #[cfg(windows)]
        Kind::Assist if service::is_host() => tokio::select! {
            result = tools::run(&r, c, v, audit_supported) => result,
            _ = async {
                while service::app_worker::unlocked_owner() {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            } => {
                c.close(1u32.into(), b"consent");
                anyhow::bail!("协助用户已离开桌面")
            }
        },
        _ => tools::run(&r, c, v, audit_supported).await,
    };
    if matches!(c.close_reason(), Some(quinn::ConnectionError::ApplicationClosed(close))
        if close.reason.as_ref()==protocol::DESKTOP_DISCONNECT_REASON) {
        return Ok(());
    }
    let planned=matches!(c.close_reason(), Some(quinn::ConnectionError::ApplicationClosed(close)) if close.reason.as_ref()==protocol::UPDATE_RESTART_REASON);
    if planned && r.caller && r.kind==Kind::Desktop && !confirm_only {
        let eligible={
            let m=v.lock().unwrap();
            // Never auto-reconnect an assistance session, Android host, privacy
            // or lock-on-disconnect session, or an explicitly stopped session.
            let peer=m.peers.iter().find(|d|d.id==r.peer && !d.is_android_host());
            let panel=m.panels.get(&r.sid).cloned();
            (m.user,peer.cloned(),panel,m.cancellations.contains_key(&r.sid))
        };
        if let (Some(account),Some(peer),Some(panel),true)=eligible {
            let p=panel.lock().unwrap();
            let only=p.view_only;
            let app=if p.app_window{p.app_intent.clone().filter(|a|matches!(a,AppIntent::Open(_)))}else{None};
            let safe=p.owner_desktop && !p.privacy_screen_active && !p.privacy_screen_pending && !p.lock_on_disconnect
                && !p.clip_bulk_busy && p.decoded>0;
            drop(p);
            if safe {
                let mut m=v.lock().unwrap();
                if m.user==Some(account) && m.cancellations.contains_key(&r.sid) && !m.revoked {
                    m.restart_wait.insert(r.peer.clone(), RestartWait::new(r.peer.clone(),account,peer.app_version,only,app));
                    return Ok(());
                }
            }
        }
    }
    // Allow the encrypted close marker to reach the caller before the
    // coordinator's generic Stop arrives.
    let updating=v.lock().unwrap().updating_host;
    if !r.caller && updating {tokio::time::sleep(Duration::from_millis(900)).await;}
    result
}

#[cfg(test)]
mod tests;

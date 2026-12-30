use super::*;
use quinn::{Connection, RecvStream, SendStream};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
#[derive(Serialize, Deserialize, Debug, Default, Copy, Clone, PartialEq, Eq)]
pub enum ColorMode {
    Gray,
    Indexed,
    High,
    #[default]
    True,
}
impl ColorMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Gray => "黑白",
            Self::Indexed => "256 色",
            Self::High => "高彩",
            Self::True => "真彩",
        }
    }
    #[cfg(windows)]
    pub fn levels(self) -> [u32; 3] {
        match self {
            Self::Indexed => [7, 7, 3],
            Self::High => [31, 63, 31],
            _ => [255, 255, 255],
        }
    }
}
#[derive(Serialize, Deserialize, Debug, Clone)]
pub enum Action {
    #[serde(skip)]
    ChooseAppWindow(protocol::app_window::Selection),
    #[serde(skip)]
    UnlockAppDesktop,
    #[serde(skip)]
    Upload(Vec<PathBuf>, String),
    FileRoot,
    List(String),
    Get(String, String),
    Put(String, String),
    Create(String),
    Rename(String, String),
    Delete(String),
    Text(String),
    AppText(String),
    AndroidAccess(protocol::AndroidAccess),
    AndroidNavigation(protocol::AndroidNavigation),
    AndroidText(String),
    AppRecoverFocus,
    InputFocus(u64, u64), // request id, capture epoch (0 for desktop)
    SwitchWindow(Option<protocol::app_window::Selection>),
    SwitchApp { id: String, viewport: Option<protocol::app_window::Viewport> },
    #[serde(skip)]
    ListWindows(u64),
    AppViewport(protocol::app_window::Viewport),
    ParkForApp { privacy: bool, lock_after: bool },
    AppScoped { epoch: u64, action: Box<Action> },
    Key(u16, bool),
    Move(Position),
    PointerMode {
        seq: u64,
        relative: bool,
    },
    Button(u8, bool, Position),
    Wheel(i32, Position),
    Scroll(i32, i32, Position),
    Release,
    Screen(u32),
    DisplayOptions(u32),
    SetDisplayMode { index: u32, target: Option<[u32; 3]> },
    Mode(crate::video::Settings),
    Refresh,
    Color(ColorMode),
    Sound(bool),
    SoundMode { enabled: bool, both: bool },
    PrivacyScreen(bool),
    LockOnDisconnect(bool),
    WatchClipboardCopy(u64),
    Clipboard(String),
    Copy,
    CtrlAltDel,
    Map(u16, u16),
    FileV2(crate::files::Request),
}
#[derive(Serialize, Deserialize, Debug, Clone, Copy, Default)]
pub struct Position {
    pub seq: u64,
    #[serde(default)]
    pub relative: bool,
    pub x: u16,
    pub y: u16,
}
impl Panel {
    pub(crate) fn resume_clipboard(&mut self) {
        self.clipboard_writes = Default::default();
        self.clip_closed = false;
        self.clip_copy = Default::default();
        self.clip_request = None;
        self.clip_bulk_request = None;
        self.clip_bulk_busy = false;
        self.clip_bulk_remote = false;
        self.paste_ready = None;
        self.paste_wait = None;
    }

    pub(crate) fn resume_desktop(&mut self) {
        self.app_window = false;
        self.app_parked = false;
        self.app_park_requested = false;
        self.app_window_title = None;
        self.app_window_interactive = false;
        self.app_focus_recovery = false;
        self.audio_playback = false;
        self.live_app_mode = false;
        self.app_text_input = false;
        self.app_presented_epoch = None;
        self.app_min_epoch = 0;
        self.app_motion = None;
        self.app_intent = None;
        self.direct_window = None;
        self.remote_desktop_state = None;
        self.selected_screen = None;
        self.display_options_supported = false;
        self.display_options.clear();
        self.display_requests.clear();
        self.switching = true;
        self.awaiting_switch = false;
        self.frame = None;
        self.video.blocked = false;
        self.video.paused = false;
        self.video.started = None;
        self.view_only = self.profile.watch;
        self.resume_clipboard();
    }
}

#[derive(Default)]
pub struct Panel {
    pub(crate) log_context: Option<crate::operation_log::Context>,
    pub app_window: bool,
    pub app_handoff: bool,
    pub hot_switch: bool,
    pub switching: bool,
    pub awaiting_switch: bool,
    pub switch_notice: Option<(std::time::Instant, String)>,
    pub app_viewport: Option<protocol::app_window::Viewport>,
    pub direct_window: Option<protocol::app_window::Selection>,
    pub picker_id: u64,
    pub picker: Option<protocol::app_window::Offer>,
    pub picker_error: bool,
    pub app_min_epoch: u64,
    pub app_waiting_unlock: bool,
    pub app_parked: bool,
    pub app_park_denied: bool,
    pub app_park_requested: bool,
    pub app_switch_intent: Option<crate::AppIntent>,
    pub lock_on_disconnect_confirmed: Option<bool>,
    pub(crate) app_intent: Option<AppIntent>,
    pub app_windows: Option<protocol::app_window::Offer>,
    pub app_window_title: Option<String>,
    pub app_window_interactive: bool,
    pub app_text_input: bool,
    pub app_focus_recovery: bool,
    pub audio_playback: bool,
    pub live_app_mode: bool,
    pub app_presented_epoch: Option<u64>,
    pub app_motion: Option<tokio::sync::watch::Sender<(u64, Position)>>,
    pub profile: preferences::Profile,
    pub monitor_target: Option<[u32; 3]>,
    pub automatic_resolution: bool,
    pub clipboard: u8,
    // Never inherit another partner's clipboard setting; keep only this accepted session's choice.
    pub assist_clipboard_opt_in: bool,
    pub(crate) clipboard_writes: crate::clipboard::WriteGate,
    pub clip_baseline: Option<u32>,
    pub clip_closed: bool,
    pub clip_files: bool,
    pub clip_lazy: bool,
    pub clip_bulk: bool,
    pub clip_bulk_remote: bool,
    pub(crate) clip_copy: crate::clipboard::CopyFlow,
    pub clip_bulk_request: Option<crate::clipboard::Request>,
    pub clip_bulk_busy: bool,
    pub clip_bulk_bytes: u64,
    pub clip_bulk_epoch: u64,
    pub paste_ready: Option<u32>,
    pub paste_wait: Option<u32>,
    pub clip_request: Option<crate::clipboard::Request>,
    pub enhanced: bool,
    pub mac_host: bool,
    pub windows_host: bool,
    pub android_host: bool,
    pub android_grant: protocol::AndroidGrant,
    pub view_only: bool,
    pub clip_status: String,
    pub video: crate::video::Status,
    pub controls: Option<mpsc::UnboundedSender<Action>>,
    pub motion: Option<tokio::sync::watch::Sender<Position>>,
    pub repaint: Option<(eframe::egui::Context, eframe::egui::ViewportId)>,
    pub tx: Option<mpsc::Sender<Action>>,
    pub opened: Option<crate::audit::Opened>,
    pub kind: Option<Kind>,
    pub requested_kind: Option<Kind>,
    pub output: String,
    pub file_root: Option<String>,
    pub entries: Vec<(String, bool, u64)>,
    pub files: Option<Arc<Mutex<crate::files::FileSessionState>>>,
    pub terminal: Option<Arc<Mutex<crate::terminal::TermSessionState>>>,
    pub ports: Option<Arc<Mutex<crate::port_forward::PortSessionState>>>,
    pub frame: Option<crate::renderer::Frame>,
    pub spare: Option<crate::renderer::Frame>,
    pub decoded: u64,
    pub info: String,
    pub screens: Vec<(u32, String)>,
    pub selected_screen: Option<u32>,
    pub display_options_supported: bool,
    pub display_options: std::collections::BTreeMap<u32, crate::video::DisplayOptions>,
    pub display_requests: std::collections::BTreeMap<u32, std::time::Instant>,
    pub owner_desktop: bool,
    pub privacy_screen_supported: bool,
    pub privacy_screen_allowed: bool,
    pub privacy_screen_active: bool,
    pub privacy_screen_pending: bool,
    pub privacy_screen_error: Option<String>,
    pub lock_on_disconnect: bool,
    pub remote_desktop_state: Option<protocol::app_window::DesktopState>,
}
impl Panel {
    pub(crate) fn record_display_options(&mut self,options:crate::video::DisplayOptions)->bool {
        if !self.display_options_supported || !self.screens.iter().any(|s|s.0==options.index){return false;}
        self.display_requests.remove(&options.index);
        self.display_options.insert(options.index,options);
        true
    }
    /// The hub local session kind (not a peer capability bit) is set only after
    /// the consent/code flow. Clipboard sharing never grants the owner-only controls.
    pub(crate) fn can_share_clipboard(&self) -> bool {
        !self.android_host && (self.owner_desktop || self.requested_kind == Some(Kind::Assist))
    }

    fn remembered_clipboard(&self) -> (u8, bool) {
        if self.android_host || self.view_only || self.clip_closed || !self.enhanced {
            return (0, false);
        }
        if self.requested_kind == Some(Kind::Assist) && self.assist_clipboard_opt_in {
            return (crate::clipboard::TEXT, self.clip_files);
        }
        if self.requested_kind != Some(Kind::Desktop) {
            return (0, false);
        }
        (
            self.profile.clipboard_flags,
            self.clip_files && self.profile.clipboard_files_on_paste,
        )
    }

    pub fn apply_clipboard_preference(&mut self) {
        (self.clipboard, self.clip_lazy) = self.remembered_clipboard();
        self.clip_request = None;
        self.clip_baseline = (self.clipboard != 0 || self.clip_lazy)
            .then(crate::clipboard::sequence);
    }
}

#[test]
fn assistance_clipboard_is_session_opt_in_and_view_only_stops_sync() {
    let mut p = Panel {
        enhanced: true,
        clip_files: true,
        requested_kind: Some(Kind::Desktop),
        profile: preferences::Profile {
            clipboard_flags: crate::clipboard::TEXT,
            clipboard_files_on_paste: true,
            ..Default::default()
        },
        ..Default::default()
    };
    assert_eq!(p.remembered_clipboard(), (crate::clipboard::TEXT, true));
    p.clip_files = false;
    assert_eq!(p.remembered_clipboard(), (crate::clipboard::TEXT, false));
    p.view_only = true;
    assert_eq!(p.remembered_clipboard(), (0, false));
    p.view_only = false;
    p.requested_kind = Some(Kind::Assist);
    assert_eq!(p.remembered_clipboard(), (0, false));
    assert!(p.can_share_clipboard());
    assert!(!p.owner_desktop);
    p.assist_clipboard_opt_in = true;
    p.clip_files = true;
    assert_eq!(p.remembered_clipboard(), (crate::clipboard::TEXT, true));
    p.view_only = true;
    assert_eq!(p.remembered_clipboard(), (0, false));
    p.view_only = false;
    assert_eq!(p.remembered_clipboard(), (crate::clipboard::TEXT, true));
    p.requested_kind = Some(Kind::Files);
    assert!(!p.can_share_clipboard());
}
pub type PanelRef = Arc<Mutex<Panel>>;

fn owner_desktop(model: &crate::Model, kind: Kind, peer: &str) -> bool {
    kind == Kind::Desktop
        && model.online
        && !model.revoked
        && model.account_ready
        && model.user.is_some()
        && model.peers.iter().any(|device| device.id == peer && device.online)
}

#[test]
fn privacy_features_require_signed_in_own_desktop_and_not_assistance() {
    let mut model = crate::Model {
        online: true,
        account_ready: true,
        user: Some(1),
        peers: vec![Device {
            id: "own-device".into(),
            name: "PC".into(),
            online: true,
            machine: None,
            role: None,
            last_seen: None,
            last_ip: None,
            app_version: None,
            form_factor: None,
            permissions: None, desktop_session: None,
        }],
        ..Default::default()
    };
    assert!(owner_desktop(&model, Kind::Desktop, "own-device"));
    assert!(!owner_desktop(&model, Kind::Assist, "own-device"));
    assert!(!owner_desktop(&model, Kind::Assist, "other-device"));
    assert!(!owner_desktop(&model, Kind::Desktop, "other-device"));
    assert!(!owner_desktop(&model, Kind::Files, "own-device"));
    model.peers[0].online = false;
    assert!(!owner_desktop(&model, Kind::Desktop, "own-device"));
    model.peers[0].online = true;
    model.user = None;
    assert!(!owner_desktop(&model, Kind::Desktop, "own-device"));
}
pub async fn write<T: Serialize>(s: &mut SendStream, v: &T) -> Result<()> {
    let b = serde_json::to_vec(v)?;
    anyhow::ensure!(b.len() <= 4_194_304);
    s.write_u32(b.len() as _).await?;
    s.write_all(&b).await?;
    Ok(())
}
pub async fn read<T: serde::de::DeserializeOwned>(s: &mut RecvStream) -> Result<T> {
    let n = s.read_u32().await? as usize;
    anyhow::ensure!(n <= 4_194_304);
    let mut b = vec![0; n];
    s.read_exact(&mut b).await?;
    Ok(serde_json::from_slice(&b)?)
}
pub async fn run(
    r: &net::Request,
    c: &Connection,
    state: &Shared,
    audit_supported: bool,
) -> Result<()> {
    let p = PanelRef::default();
    let (tx, mut rx) = mpsc::channel(512);
    {
        let mut panel = p.lock().unwrap();
        panel.tx = Some(tx);
        panel.requested_kind = Some(r.kind);
        panel.log_context = {
            let model = state.lock().unwrap();
            crate::operation_log::Context::session(r.kind, r.caller, &r.sid,
                model.peers.iter().find(|d| d.id == r.peer).map(|d| d.name.as_str()))
        };
        // This uses the hub's same-account roster, not peer-advertised video flags.
        panel.owner_desktop = owner_desktop(&state.lock().unwrap(), r.kind, &r.peer);
        if audit_supported && !r.caller {
            panel.opened = Some(crate::audit::Opened {
                sid: r.sid.clone(),
                tx: r.out.clone(),
            });
        }
        panel.kind = Some(if r.kind.is_desktop() {
            Kind::Desktop
        } else {
            r.kind
        });
        if r.caller && r.kind.is_desktop() {
            let mut model = state.lock().unwrap();
            panel.android_host = model.peers.iter().any(|d| d.id == r.peer && d.is_android_host());
            if let Some(target) = model.peers.iter().find(|d| d.id == r.peer) {
                panel.mac_host = target.role.as_deref() == Some("mac");
                panel.windows_host = matches!(target.role.as_deref(), Some("svc" | "host" | "windows")) && !panel.android_host;
            }
            if model.android_control_sessions.remove(&r.sid) {
                panel.android_grant.request(protocol::AndroidAccess::Control);
            }
            panel.app_window = model.app_window_sessions.contains(&r.sid);
            panel.app_intent = model.app_window_requests.get(&r.sid).cloned();
            panel.profile = model.preferences.profile(&r.peer);
            if model.reconnect_watch.remove(&r.peer){panel.profile.watch=true;}
            panel.automatic_resolution = model.preferences.automatic_resolution(&r.peer);
            panel.profile.mode = Some(model.preferences.video_mode(
                &r.peer,
                c.remote_address().ip().is_loopback(),
            ));
            panel.monitor_target = model.session_viewports.remove(&r.sid).filter(|_| panel.profile.match_remote_display).map(|target|preferences::display_density_target(target,panel.profile.display_density));
            panel.view_only = panel.app_window || panel.profile.watch;
        }
    }
    let scan = p.lock().unwrap().app_intent == Some(AppIntent::Scan);
    if r.caller && !scan {
        state
            .lock()
            .unwrap()
            .panels
            .insert(r.sid.clone(), p.clone());
    }
    if scan {
        let mode = {
            let panel = p.lock().unwrap();
            anyhow::ensure!(r.caller && panel.owner_desktop, "远程应用：只能扫描同账号设备上的应用。");
            panel.profile.mode.unwrap_or_default()
        };
        let result = crate::video::scan_app_catalog(c, mode).await;
        match result {
            Ok(catalog) => {
                state.lock().unwrap().app_catalogs.insert(r.peer.clone(), AppCatalogState::Ready { apps: catalog.apps.into(), truncated: catalog.truncated });
                return Ok(());
            }
            Err(e) => return Err(e),
        }
    }
    let work = async {
        #[cfg(windows)]
        if !r.caller && crate::service::is_host()
            && matches!(r.kind, Kind::Files | Kind::Terminal | Kind::Tcp)
        {
            let trusted = crate::port_forward::trusted_tool_peer(&state.lock().unwrap(), r);
            let result = crate::service::app_worker::tools(c, &p, r.kind, &r.peer, trusted).await;
            if result.is_err() {
                c.close(3u32.into(), b"user-session");
            }
            return result;
        }
        match r.kind {
            Kind::Tcp => tcp(r, c, &p, &mut rx, state).await,
            Kind::Terminal => terminal(r.caller, c, &p, &mut rx).await,
            Kind::Files => files(r.caller, c, &p, &mut rx).await,
            Kind::Desktop | Kind::Assist => {
                let (controls, mut input) = mpsc::unbounded_channel();
                p.lock().unwrap().controls = Some(controls);
                crate::video::run(r.caller, c, &p, &mut input, state, &r.sid).await
            }
            _ => unreachable!(),
        }
    };
    let result = if !r.caller && r.kind.is_desktop() {
        work.await
    } else {
        tokio::select! {biased;reason=c.closed()=>Err(reason.into()),res=work=>res}
    };
    if let Some(quinn::ConnectionError::ApplicationClosed(close)) = c.close_reason() {
        match (close.error_code.into_inner(), close.reason.as_ref()) {
            (0, b"stop") => return Ok(()),
            (1, b"consent") => anyhow::bail!("对端授权未通过"),
            (3, b"user-session") => anyhow::bail!("请确认被控端已由绑定的 Windows 用户登录并解锁"),
            (2, b"screen") => anyhow::bail!("对端尚未授权录屏"),
            _ => {}
        }
    }
    result
}
pub fn entries(dir: &str) -> Result<Vec<(String, bool, u64)>> {
    let mut items = Vec::new();
    for item in std::fs::read_dir(dir)?.flatten().take(10000) {
        if let Ok(m) = item.metadata() {
            items.push((
                item.file_name().to_string_lossy().into_owned(),
                m.is_dir(),
                m.len(),
            ))
        }
    }
    items.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    Ok(items)
}
async fn digest(file: &mut tokio::fs::File, n: u64) -> Result<blake3::Hasher> {
    let mut h = blake3::Hasher::new();
    let mut left = n;
    let mut buf = vec![0; 262144];
    while left > 0 {
        let count = (left as usize).min(buf.len());
        file.read_exact(&mut buf[..count]).await?;
        h.update(&buf[..count]);
        left -= count as u64;
    }
    Ok(h)
}
async fn send_file(path: &str, s: &mut SendStream, b: &mut RecvStream) -> Result<()> {
    let mut f = tokio::fs::File::open(path).await?;
    let size = f.metadata().await?.len();
    write(s, &size).await?;
    let (offset, hash): (u64, String) = read(b).await?;
    anyhow::ensure!(offset <= size);
    let mut h = digest(&mut f, offset).await?;
    anyhow::ensure!(h.finalize().to_hex().as_str() == hash, "部分文件不匹配");
    let mut buf = vec![0; 262144];
    let mut left = size - offset;
    while left > 0 {
        let n = (left as usize).min(buf.len());
        f.read_exact(&mut buf[..n]).await?;
        h.update(&buf[..n]);
        s.write_all(&buf[..n]).await?;
        left -= n as u64;
    }
    s.write_all(h.finalize().as_bytes()).await?;
    anyhow::ensure!(read::<bool>(b).await?);
    Ok(())
}
async fn recv_file(path: &str, s: &mut SendStream, b: &mut RecvStream) -> Result<()> {
    let size: u64 = read(b).await?;
    let part = format!("{path}.udphole-part");
    anyhow::ensure!(!Path::new(path).try_exists()?, "目标已存在");
    let mut f = tokio::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(&part)
        .await?;
    let offset = f.metadata().await?.len();
    anyhow::ensure!(offset <= size);
    let mut h = digest(&mut f, offset).await?;
    write(s, &(offset, h.finalize().to_hex().to_string())).await?;
    let mut left = size - offset;
    let mut buf = vec![0; 262144];
    while left > 0 {
        let n = (left as usize).min(buf.len());
        b.read_exact(&mut buf[..n]).await?;
        h.update(&buf[..n]);
        f.write_all(&buf[..n]).await?;
        left -= n as u64;
    }
    let mut hash = [0; 32];
    b.read_exact(&mut hash).await?;
    anyhow::ensure!(&hash == h.finalize().as_bytes(), "BLAKE3 校验失败");
    f.sync_all().await?;
    drop(f);
    tokio::fs::hard_link(&part, path).await?;
    tokio::fs::remove_file(part).await?;
    write(s, &true).await?;
    Ok(())
}
// Legacy viewers always open C:\ first and use Windows separators.
#[cfg(target_os = "macos")]
fn mac_file_request(a: Action) -> Action {
    fn path(raw: String) -> String {
        if let Some(tail) = raw
            .strip_prefix("C:")
            .filter(|s| s.starts_with(['/', '\\']))
        {
            tail.replace('\\', "/")
        } else {
            raw
        }
    }
    use Action::*;
    match a {
        List(p) => List(path(p)),
        Get(p, d) => Get(path(p), d),
        Put(s, p) => Put(s, path(p)),
        Create(p) => Create(path(p)),
        Rename(s, d) => Rename(path(s), path(d)),
        Delete(p) => Delete(path(p)),
        other => other,
    }
}
pub(crate) async fn serve_file_stream(cache: crate::files::DirectoryCache, mut s: SendStream, mut b: RecvStream, log: Option<crate::operation_log::Context>) -> Result<()> {
    use Action::*;
    let a: Action = read(&mut b).await?;
    if let FileV2(req) = a {
        return crate::files::serve_v2(cache, req, s, b, log).await;
    }
    #[cfg(target_os = "macos")]
    let a = mac_file_request(a);
    let event = match &a {
        Get(..) => Some("download"),
        Put(..) => Some("upload"),
        Create(..) => Some("mkdir"),
        Rename(..) => Some("rename"),
        Delete(..) => Some("delete"),
        _ => None,
    };
    let mut history = event.map(|e| crate::operation_log::Span::start(log, e, Default::default()));
    match a {
        FileRoot => write(&mut s, &if cfg!(windows) { "C:\\" } else { "/" }).await?,
        List(dir) => write(&mut s, &entries(&dir)?).await?,
        Get(path, _) => send_file(&path, &mut s, &mut b).await?,
        Put(_, path) => recv_file(&path, &mut s, &mut b).await?,
        Create(path) => {
            if let Err(e) = tokio::fs::create_dir(&path).await
                && (e.kind() != std::io::ErrorKind::AlreadyExists
                    || !regular_directory(&tokio::fs::symlink_metadata(path).await?))
            {
                return Err(e.into());
            }
            write(&mut s, &true).await?
        }
        Rename(src, dst) => {
            anyhow::ensure!(!Path::new(&dst).try_exists()?);
            tokio::fs::rename(src, dst).await?;
            write(&mut s, &true).await?
        }
        Delete(path) => {
            if Path::new(&path).is_dir() {
                tokio::fs::remove_dir(path).await?
            } else {
                tokio::fs::remove_file(path).await?
            }
            write(&mut s, &true).await?
        }
        _ => anyhow::bail!("文件请求无效"),
    }
    s.finish()?;
    if let Some(history) = &mut history { history.finish("success"); }
    Ok(())
}
fn regular_directory(meta: &std::fs::Metadata) -> bool {
    meta.is_dir() && !is_link(meta)
}
#[cfg(target_os = "macos")]
fn is_link(meta: &std::fs::Metadata) -> bool {
    meta.is_symlink()
}
#[cfg(windows)]
fn is_link(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    meta.file_attributes() & 0x400 != 0
}

// Traverse iteratively, only after the receiver has acknowledged each folder.
// A failed or existing file must not prevent siblings from resuming.
async fn upload(c: &Connection, p: &PanelRef, roots: Vec<PathBuf>, dir: String) -> Result<()> {
    let mut stack: Vec<_> = roots.into_iter().map(|path| (path, dir.clone())).collect();
    let (mut done, mut failed) = (0, 0);
    let mut error = String::new();
    while let Some((path, parent)) = stack.pop() {
        let result: Result<()> = async {
            let name = path
                .file_name()
                .ok_or_else(|| anyhow::anyhow!("不能上传根目录"))?;
            let name = name
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("路径编码无效"))?;
            anyhow::ensure!(
                parent.starts_with('/') || !name.contains(['\\', ':']),
                "Windows 文件名无效"
            );
            let dst = remote_join(&parent, name);
            let meta = tokio::fs::symlink_metadata(&path).await?;
            anyhow::ensure!(!is_link(&meta), "跳过链接或重解析点");
            let (mut s, mut b) = c.open_bi().await?;
            s.set_priority(-10)?;
            if regular_directory(&meta) {
                write(&mut s, &Action::Create(dst.clone())).await?;
                anyhow::ensure!(read::<bool>(&mut b).await?);
                let mut entries = tokio::fs::read_dir(&path).await?;
                while let Some(entry) = entries.next_entry().await? {
                    stack.push((entry.path(), dst.clone()));
                }
            } else {
                anyhow::ensure!(meta.is_file());
                let src = path
                    .to_str()
                    .ok_or_else(|| anyhow::anyhow!("路径编码无效"))?;
                write(&mut s, &Action::Put(String::new(), dst)).await?;
                send_file(src, &mut s, &mut b).await?;
            }
            s.finish()?;
            Ok(())
        }
        .await;
        match result {
            Ok(()) => done += 1,
            Err(e) => {
                failed += 1;
                error = format!("{}：{e}", path.display());
            }
        }
        p.lock().unwrap().output = format!("已上传 {done} 项，失败或跳过 {failed} 项  {error}");
        if c.close_reason().is_some() {
            anyhow::bail!("连接已关闭")
        }
    }
    let (mut s, mut b) = c.open_bi().await?;
    write(&mut s, &Action::List(dir)).await?;
    let list = read(&mut b).await?;
    p.lock().unwrap().entries = list;
    Ok(())
}

// A legacy Windows host closes the request stream on an unknown action.
async fn file_root(c: &Connection) -> Result<String> {
    let (mut tx, mut rx) = c.open_bi().await?;
    write(&mut tx, &Action::FileRoot).await?;
    tx.finish()?;
    let root: String = read(&mut rx).await?;
    anyhow::ensure!(matches!(root.as_str(), "/" | "C:\\"));
    Ok(root)
}

pub fn remote_join(dir: &str, name: &str) -> String {
    let sep = if dir.starts_with('/') { '/' } else { '\\' };
    if dir.ends_with(sep) {
        format!("{dir}{name}")
    } else {
        format!("{dir}{sep}{name}")
    }
}

pub fn remote_parent(dir: &str) -> Option<String> {
    let sep = if dir.starts_with('/') { '/' } else { '\\' };
    let path = dir.trim_end_matches(sep);
    let (parent, _) = path.rsplit_once(sep)?;
    if parent.is_empty() || parent.ends_with(':') {
        Some(format!("{parent}{sep}"))
    } else {
        Some(parent.into())
    }
}

pub(crate) async fn handle_legacy_file_action(
    c: &Connection,
    p: &PanelRef,
    a: Action,
) -> Result<()> {
    if matches!(a, Action::FileRoot) {
        p.lock().unwrap().file_root = Some(file_root(c).await.unwrap_or_else(|_| "C:\\".into()));
        return Ok(());
    }
    if let Action::Upload(paths, dir) = a {
        if let Err(e) = upload(c, p, paths, dir).await {
            p.lock().unwrap().output = format!("上传中断 {e}");
        }
        return Ok(());
    }
    let result: Result<()> = async {
        let (mut s, mut b) = c.open_bi().await?;
        s.set_priority(-10)?;
        write(&mut s, &a).await?;
        match a {
            Action::List(_) => {
                let entries = read(&mut b).await?;
                p.lock().unwrap().entries = entries;
            }
            Action::Put(path, _) => send_file(&path, &mut s, &mut b).await?,
            Action::Get(_, path) => recv_file(&path, &mut s, &mut b).await?,
            _ => anyhow::ensure!(read::<bool>(&mut b).await?),
        }
        s.finish()?;
        Ok(())
    }
    .await;
    p.lock().unwrap().output = match result {
        Ok(()) => "操作完成".into(),
        Err(e) => format!("操作失败 {e}"),
    };
    Ok(())
}

pub(crate) async fn files(
    caller: bool,
    c: &Connection,
    p: &PanelRef,
    rx: &mut mpsc::Receiver<Action>,
) -> Result<()> {
    if !caller {
        anyhow::ensure!(!crate::service::is_host(), "文件管理必须在用户会话中运行");
        return crate::files::run_host(c, p).await;
    }
    crate::files::run_controller(c, p, rx).await
}
pub(crate) async fn terminal(
    caller: bool,
    c: &Connection,
    p: &PanelRef,
    rx: &mut mpsc::Receiver<Action>,
) -> Result<()> {
    if caller {
        crate::terminal::run_controller(c, p, rx).await
    } else {
        anyhow::ensure!(!crate::service::is_host(), "终端必须在用户会话中运行");
        crate::terminal::run_host(c, p).await
    }
}
pub fn rules() -> HashMap<String, Vec<u16>> {
    std::fs::read(identity::home().join("mappings.json"))
        .ok()
        .and_then(|x| serde_json::from_slice(&x).ok())
        .unwrap_or_default()
}
pub(crate) async fn forward(
    stream: tokio::net::TcpStream,
    mut tx: SendStream,
    mut rx: RecvStream,
) -> Result<()> {
    let (mut a, mut b) = stream.into_split();
    tokio::try_join!(
        async {
            tokio::io::copy(&mut a, &mut tx).await?;
            tx.finish()?;
            Ok::<_, anyhow::Error>(())
        },
        async {
            tokio::io::copy(&mut rx, &mut b).await?;
            b.shutdown().await?;
            Ok(())
        }
    )?;
    Ok(())
}
async fn tcp(
    r: &net::Request,
    c: &Connection,
    p: &PanelRef,
    rx: &mut mpsc::Receiver<Action>,
    state: &Shared,
) -> Result<()> {
    if r.caller {
        crate::port_forward::run_controller(r, c, p, rx).await
    } else {
        crate::port_forward::run_host(r, c, p, state).await
    }
}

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
    Upload(Vec<PathBuf>, String),
    FileRoot,
    List(String),
    Get(String, String),
    Put(String, String),
    Create(String),
    Rename(String, String),
    Delete(String),
    Text(String),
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
    Mode(crate::video::Settings),
    Refresh,
    Color(ColorMode),
    Sound(bool),
    Clipboard(String),
    Copy,
    CtrlAltDel,
    Map(u16, u16),
}
#[derive(Serialize, Deserialize, Debug, Clone, Copy, Default)]
pub struct Position {
    pub seq: u64,
    #[serde(default)]
    pub relative: bool,
    pub x: u16,
    pub y: u16,
}
#[derive(Default)]
pub struct Panel {
    pub profile: preferences::Profile,
    pub clipboard: u8,
    pub clip_baseline: Option<u32>,
    pub clip_closed: bool,
    pub clip_files: bool,
    pub clip_lazy: bool,
    pub paste_ready: Option<u32>,
    pub paste_wait: Option<u32>,
    pub clip_request: Option<crate::clipboard::Request>,
    pub enhanced: bool,
    pub mac_host: bool,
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
    pub frame: Option<crate::renderer::Frame>,
    pub spare: Option<crate::renderer::Frame>,
    pub decoded: u64,
    pub info: String,
    pub screens: Vec<(u32, String)>,
    pub selected_screen: Option<u32>,
}
pub type PanelRef = Arc<Mutex<Panel>>;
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
            let model = state.lock().unwrap();
            panel.profile = model.preferences.profile(&r.peer);
            let match_monitor = panel.profile.fit_viewport;
            if let Some(mode) = &mut panel.profile.mode {
                // Never replay the physical monitor from saved preferences.
                mode.monitor = None;
                if match_monitor && let Some(bounds) = model.connecting_viewport {
                    *mode = mode.monitor(bounds);
                }
            }
            panel.view_only = panel.profile.watch;
        }
    }
    if r.caller {
        state
            .lock()
            .unwrap()
            .panels
            .insert(r.sid.clone(), p.clone());
    }
    let work = async {
        match r.kind {
            Kind::Tcp => tcp(r, c, &p, &mut rx, state).await,
            Kind::Terminal => terminal(r.caller, c, &p, &mut rx).await,
            Kind::Files => files(r.caller, c, &p, &mut rx).await,
            Kind::Desktop | Kind::Assist => {
                let (controls, mut input) = mpsc::unbounded_channel();
                p.lock().unwrap().controls = Some(controls);
                crate::video::run(r.caller, c, &p, &mut input).await
            }
            _ => unreachable!(),
        }
    };
    let result = tokio::select! {biased;reason=c.closed()=>Err(reason.into()),res=work=>res};
    if let Some(quinn::ConnectionError::ApplicationClosed(close)) = c.close_reason() {
        match (close.error_code.into_inner(), close.reason.as_ref()) {
            (0, b"stop") => return Ok(()),
            (1, b"consent") => anyhow::bail!("对端授权未通过"),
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
async fn serve_file(mut s: SendStream, mut b: RecvStream) -> Result<()> {
    use Action::*;
    let a: Action = read(&mut b).await?;
    #[cfg(target_os = "macos")]
    let a = mac_file_request(a);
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

pub(crate) async fn files(
    caller: bool,
    c: &Connection,
    p: &PanelRef,
    rx: &mut mpsc::Receiver<Action>,
) -> Result<()> {
    if !caller {
        // The file feature is ready after the enclosing session has authorized access.
        crate::audit::opened(p).await;
        loop {
            let (s, b) = c.accept_bi().await?;
            let _ = serve_file(s, b).await;
        }
    }
    while let Some(a) = rx.recv().await {
        if matches!(a, Action::FileRoot) {
            p.lock().unwrap().file_root =
                Some(file_root(c).await.unwrap_or_else(|_| "C:\\".into()));
            continue;
        }
        if let Action::Upload(paths, dir) = a {
            if let Err(e) = upload(c, p, paths, dir).await {
                p.lock().unwrap().output = format!("上传中断 {e}");
            }
            continue;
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
    }
    Ok(())
}
struct ChildGuard(Box<dyn portable_pty::Child + Send + Sync>);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
    }
}
pub(crate) async fn terminal(
    caller: bool,
    c: &Connection,
    p: &PanelRef,
    rx: &mut mpsc::Receiver<Action>,
) -> Result<()> {
    if caller {
        let (mut s, mut b) = c.open_bi().await?;
        s.write_all(b"P").await?;
        let mut screen = vt100::Parser::new(36, 120, 2048);
        let mut buf = [0; 8192];
        loop {
            tokio::select! {
            Some(Action::Text(t))=rx.recv()=>s.write_all(t.as_bytes()).await?,
            n=b.read(&mut buf)=>{let Some(n)=n? else{break};if buf[..n].windows(4).any(|w|w==b"\x1b[6n"){s.write_all(b"\x1b[1;1R").await?;}screen.process(&buf[..n]);p.lock().unwrap().output=screen.screen().contents();}
            }
        }
        return Ok(());
    }
    use portable_pty::*;
    use std::io::{Read, Write};
    let (mut s, mut b) = c.accept_bi().await?;
    let mode = b.read_u8().await?;
    let pair = native_pty_system().openpty(PtySize {
        rows: 36,
        cols: 120,
        pixel_width: 0,
        pixel_height: 0,
    })?;
    #[cfg(windows)]
    let command = {
        let program = if mode == b'C' {
            "cmd.exe"
        } else {
            "WindowsPowerShell/v1.0/powershell.exe"
        };
        let exe = PathBuf::from(std::env::var("SystemRoot")?)
            .join("System32")
            .join(program);
        let mut command = CommandBuilder::new(exe);
        if mode != b'C' {
            command.args(["-NoLogo", "-NoProfile"]);
        }
        command
    };
    #[cfg(target_os = "macos")]
    let command = {
        let mut command = CommandBuilder::new(if mode == b'C' { "/bin/sh" } else { "/bin/zsh" });
        command.arg("-l");
        command.env("TERM", "xterm-256color");
        command.cwd(std::env::var_os("HOME").ok_or_else(|| anyhow::anyhow!("缺少 HOME"))?);
        command
    };
    let _guard = ChildGuard(pair.slave.spawn_command(command)?);
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader()?;
    let mut writer = pair.master.take_writer()?;
    crate::audit::opened(p).await;
    let (tx, mut stdout) = mpsc::channel(32);
    std::thread::spawn(move || {
        let mut buf = [0; 8192];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 || tx.blocking_send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let mut buf = [0; 8192];
    loop {
        tokio::select! {
        data=stdout.recv()=>if let Some(bytes)=data{s.write_all(&bytes).await?}else{break},
        n=b.read(&mut buf)=>if let Some(n)=n?{writer.write_all(&buf[..n])?;writer.flush()?}else{break}
        }
    }
    Ok(())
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
    let mut jobs = tokio::task::JoinSet::new();
    if r.caller {
        let Some(Action::Map(local, remote)) = rx.recv().await else {
            return Ok(());
        };
        anyhow::ensure!(local > 0 && remote > 0);
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", local)).await?;
        p.lock().unwrap().output = "等待目标设备确认端口…".into();
        let mut request = c.open_uni().await?;
        request.write_u16(remote).await?;
        request.finish()?;
        let allowed = timeout(Duration::from_secs(70), async {
            c.accept_uni()
                .await?
                .read_u16()
                .await
                .map_err(anyhow::Error::from)
        })
        .await??;
        anyhow::ensure!(allowed == remote, "对端授权未通过");
        p.lock().unwrap().output = format!("127.0.0.1:{local} → 对端 {remote}");
        loop {
            let (stream, _) = listener.accept().await?;
            while jobs.try_join_next().is_some() {}
            if jobs.len() >= 128 {
                continue;
            }
            let c = c.clone();
            jobs.spawn(async move {
                let (mut tx, rx) = c.open_bi().await?;
                tx.write_u16(remote).await?;
                forward(stream, tx, rx).await
            });
        }
    } else {
        let allowed = timeout(Duration::from_secs(120), async {
            c.accept_uni()
                .await?
                .read_u16()
                .await
                .map_err(anyhow::Error::from)
        })
        .await??;
        anyhow::ensure!(allowed > 0);
        if service::is_host() {
            anyhow::ensure!(
                rules()
                    .get(&r.peer)
                    .is_some_and(|ports| ports.contains(&allowed)),
                "端口未获授权"
            );
        } else {
            let _guard = admin::DESKTOP
                .try_lock()
                .map_err(|_| anyhow::anyhow!("正在使用本机"))?;
            admin::authorize_port(state, &r.peer, Kind::Tcp, c, Some(allowed)).await?;
        }
        let mut reply = c.open_uni().await?;
        reply.write_u16(allowed).await?;
        reply.finish()?;
        crate::audit::opened(p).await;
        loop {
            let (tx, mut rx) = c.accept_bi().await?;
            while jobs.try_join_next().is_some() {}
            if jobs.len() >= 128 {
                continue;
            }
            jobs.spawn(async move {
                let port = timeout(Duration::from_secs(5), rx.read_u16()).await??;
                anyhow::ensure!(port == allowed);
                let stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await?;
                forward(stream, tx, rx).await
            });
        }
    }
}

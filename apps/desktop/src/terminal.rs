//! Interactive multi-tab PTY/ConPTY terminal protocol v2 with resize, clean process-tree teardown, and backpressure.
use crate::tools::{self, Action, PanelRef};
use anyhow::{Result, anyhow, bail, ensure};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use quinn::{Connection, RecvStream, SendStream};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{Semaphore, mpsc},
};

pub const TERM_PROTOCOL_VERSION: u16 = 2;
const STREAM_CONTROL: u8 = b'V';
const STREAM_TAB_V2: u8 = b'T';
const FRAME_DATA: u8 = 1;
const FRAME_RESIZE: u8 = 2;
const FRAME_CLOSE: u8 = 3;
const FRAME_EXIT: u8 = 4;
const MAX_FRAME_LEN: usize = 65_536;
const MAX_TABS_PER_SESSION: usize = 16;
const SCROLLBACK_LINES: usize = 4000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellOption {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
enum ControlReq {
    Hello { version: u16 },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
enum ControlResp {
    Welcome {
        version: u16,
        platform: String,
        default_shell: String,
        shells: Vec<ShellOption>,
    },
    Error(String),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct OpenTabReq {
    shell_id: String,
    rows: u16,
    cols: u16,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
enum OpenTabResp {
    Started { shell_label: String },
    Error(String),
}

#[derive(Clone, Debug)]
struct ResolvedShell {
    option: ShellOption,
    program: PathBuf,
    args: Vec<String>,
}

fn resolved_shells() -> Vec<ResolvedShell> {
    #[cfg(windows)]
    {
        let mut shells = Vec::new();
        let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let sys32 = PathBuf::from(&sys_root).join("System32");

        // PowerShell 7 (pwsh) if installed
        let pwsh_candidates = [
            PathBuf::from(r"C:\Program Files\PowerShell\7\pwsh.exe"),
            PathBuf::from(r"C:\Program Files\PowerShell\7-preview\pwsh.exe"),
        ];
        if let Some(pwsh) = pwsh_candidates.into_iter().find(|p| p.is_file()) {
            shells.push(ResolvedShell {
                option: ShellOption {
                    id: "pwsh".into(),
                    label: "PowerShell 7".into(),
                },
                program: pwsh,
                args: vec!["-NoLogo".into()],
            });
        }

        let win_ps = sys32.join(r"WindowsPowerShell\v1.0\powershell.exe");
        if win_ps.is_file() {
            shells.push(ResolvedShell {
                option: ShellOption {
                    id: "powershell".into(),
                    label: "Windows PowerShell".into(),
                },
                program: win_ps,
                args: vec!["-NoLogo".into()],
            });
        }

        let cmd = sys32.join("cmd.exe");
        if cmd.is_file() {
            shells.push(ResolvedShell {
                option: ShellOption {
                    id: "cmd".into(),
                    label: "命令提示符 (CMD)".into(),
                },
                program: cmd,
                args: Vec::new(),
            });
        }

        let git_bash = PathBuf::from(r"C:\Program Files\Git\bin\bash.exe");
        if git_bash.is_file() {
            shells.push(ResolvedShell {
                option: ShellOption {
                    id: "git-bash".into(),
                    label: "Git Bash".into(),
                },
                program: git_bash,
                args: vec!["--login".into(), "-i".into()],
            });
        }

        shells
    }
    #[cfg(target_os = "macos")]
    {
        let mut shells = Vec::new();
        let mut add = |id: &str, label: &str, path: &str, args: &[&str]| {
            let p = PathBuf::from(path);
            if p.is_file() && !shells.iter().any(|s: &ResolvedShell| s.option.id == id) {
                shells.push(ResolvedShell {
                    option: ShellOption {
                        id: id.into(),
                        label: label.into(),
                    },
                    program: p,
                    args: args.iter().map(|a| (*a).to_owned()).collect(),
                });
            }
        };
        add("zsh", "Zsh (/bin/zsh)", "/bin/zsh", &["-l"]);
        add("bash", "Bash (/bin/bash)", "/bin/bash", &["-l"]);
        add("sh", "POSIX sh (/bin/sh)", "/bin/sh", &["-l"]);
        if Path::new("/opt/homebrew/bin/fish").is_file() {
            add("fish", "Fish", "/opt/homebrew/bin/fish", &["-l"]);
        }
        shells
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let mut shells = Vec::new();
        for (id, label, path) in [
            ("bash", "Bash", "/bin/bash"),
            ("zsh", "Zsh", "/bin/zsh"),
            ("sh", "sh", "/bin/sh"),
        ] {
            let p = PathBuf::from(path);
            if p.is_file() {
                shells.push(ResolvedShell {
                    option: ShellOption {
                        id: id.into(),
                        label: label.into(),
                    },
                    program: p,
                    args: vec!["-l".into()],
                });
            }
        }
        shells
    }
}

pub fn available_shells() -> Vec<ShellOption> {
    resolved_shells().into_iter().map(|s| s.option).collect()
}

fn find_shell(shell_id: &str) -> Result<ResolvedShell> {
    let list = resolved_shells();
    if let Some(found) = list.iter().find(|s| s.option.id == shell_id) {
        return Ok(found.clone());
    }
    list.into_iter()
        .next()
        .ok_or_else(|| anyhow!("当前系统未找到可用 shell"))
}

struct ProcessTreeGuard {
    child: Box<dyn portable_pty::Child + Send + Sync>,
    pid: Option<u32>,
}

impl ProcessTreeGuard {
    fn new(child: Box<dyn portable_pty::Child + Send + Sync>) -> Self {
        let pid = child.process_id();
        Self { child, pid }
    }
}

impl Drop for ProcessTreeGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.pid {
            kill_process_tree(pid);
        }
        let _ = self.child.kill();
        let _ = self.child.try_wait();
    }
}

fn kill_process_tree(pid: u32) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let taskkill = std::env::var_os("SystemRoot")
            .map(|r| std::path::PathBuf::from(r).join(r"System32\taskkill.exe"))
            .unwrap_or_else(|| std::path::PathBuf::from("taskkill.exe"));
        let _ = std::process::Command::new(taskkill)
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    #[cfg(unix)]
    {
        unsafe {
            let pgid = -(pid as libc::pid_t);
            libc::kill(pgid, libc::SIGHUP);
            libc::kill(pgid, libc::SIGKILL);
        }
    }
}

async fn write_frame(s: &mut SendStream, kind: u8, payload: &[u8]) -> Result<()> {
    ensure!(payload.len() <= MAX_FRAME_LEN, "终端帧过大");
    let mut header = [0u8; 5];
    header[0] = kind;
    header[1..5].copy_from_slice(&(payload.len() as u32).to_be_bytes());
    s.write_all(&header).await?;
    if !payload.is_empty() {
        s.write_all(payload).await?;
    }
    Ok(())
}

// Keep the in-flight read inside the stream. Losing a select branch must
// never drop a partially consumed header or payload.
fn frames(b: &mut RecvStream) -> impl futures_util::Stream<Item = Result<Option<(u8, Vec<u8>)>>> {
    futures_util::stream::unfold(b, |b| async move { Some((read_frame(b).await, b)) })
}

async fn read_frame(b: &mut RecvStream) -> Result<Option<(u8, Vec<u8>)>> {
    let mut header = [0u8; 5];
    match b.read_exact(&mut header).await {
        Ok(()) => {}
        Err(quinn::ReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let kind = header[0];
    let len = u32::from_be_bytes([header[1], header[2], header[3], header[4]]) as usize;
    ensure!(len <= MAX_FRAME_LEN, "终端帧长度无效");
    let mut buf = vec![0u8; len];
    if len > 0 {
        b.read_exact(&mut buf).await?;
    }
    Ok(Some((kind, buf)))
}

fn build_shell_command(resolved: &ResolvedShell) -> CommandBuilder {
    let mut cmd = CommandBuilder::new(&resolved.program);
    for arg in &resolved.args {
        cmd.arg(arg);
    }
    #[cfg(windows)]
    {
        if let Ok(home) = std::env::var("USERPROFILE")
            && Path::new(&home).is_dir()
        {
            cmd.cwd(home);
        }
        cmd.env("TERM", "xterm-256color");
        cmd.env("PYTHONIOENCODING", "utf-8");
    }
    #[cfg(not(windows))]
    {
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        if std::env::var_os("LANG").is_none() {
            cmd.env("LANG", "en_US.UTF-8");
        }
        if let Some(home) = std::env::var_os("HOME") {
            cmd.cwd(home);
        }
    }
    cmd
}

async fn serve_control(mut s: SendStream, mut b: RecvStream) -> Result<()> {
    let req: ControlReq = tools::read(&mut b).await?;
    match req {
        ControlReq::Hello { version } => {
            if version != TERM_PROTOCOL_VERSION {
                tools::write(
                    &mut s,
                    &ControlResp::Error(format!(
                        "终端协议版本不兼容（本端 v{TERM_PROTOCOL_VERSION}，对端 v{version}）"
                    )),
                )
                .await?;
            } else {
                let shells = available_shells();
                let default_shell = shells
                    .first()
                    .map(|s| s.id.clone())
                    .unwrap_or_default();
                let resp = ControlResp::Welcome {
                    version: TERM_PROTOCOL_VERSION,
                    platform: crate::files::local_platform().into(),
                    default_shell,
                    shells,
                };
                tools::write(&mut s, &resp).await?;
            }
        }
    }
    s.finish()?;
    Ok(())
}

async fn serve_v2_tab(mut s: SendStream, mut b: RecvStream, log: Option<crate::operation_log::Context>) -> Result<()> {
    let mut history = crate::operation_log::Span::start(log, "tab", Default::default());
    let _ = s.set_priority(-5);
    let req: OpenTabReq = tools::read(&mut b).await?;
    let rows = req.rows.clamp(4, 200);
    let cols = req.cols.clamp(16, 400);
    let resolved = match find_shell(&req.shell_id) {
        Ok(sh) => sh,
        Err(e) => {
            tools::write(&mut s, &OpenTabResp::Error(e.to_string())).await?;
            history.finish("failed");
            s.finish()?;
            return Ok(());
        }
    };

    let pair = match native_pty_system().openpty(PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    }) {
        Ok(pair) => pair,
        Err(e) => {
            tools::write(&mut s, &OpenTabResp::Error(format!("无法创建 PTY：{e}"))).await?;
            history.finish("failed");
            s.finish()?;
            return Ok(());
        }
    };

    let cmd = build_shell_command(&resolved);
    let child = match pair.slave.spawn_command(cmd) {
        Ok(child) => child,
        Err(e) => {
            tools::write(
                &mut s,
                &OpenTabResp::Error(format!("无法启动 shell：{}", e)),
            )
            .await?;
            history.finish("failed");
            s.finish()?;
            return Ok(());
        }
    };
    let mut guard = ProcessTreeGuard::new(child);
    drop(pair.slave);

    let mut reader = pair.master.try_clone_reader()?;
    let mut writer = pair.master.take_writer()?;
    let master = pair.master;

    tools::write(
        &mut s,
        &OpenTabResp::Started {
            shell_label: resolved.option.label,
        },
    )
    .await?;

    history.record("tab_open", "success", Default::default());
    // Bounded stdout channel provides backpressure so flood output never balloons memory or stalls desktop!
    let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(64);
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 || out_tx.blocking_send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });

    // Dedicated writer thread so PTY stdin writes never block Tokio runtime.
    let (in_tx, mut in_rx) = mpsc::channel::<Vec<u8>>(128);
    std::thread::spawn(move || {
        while let Some(bytes) = in_rx.blocking_recv() {
            if writer.write_all(&bytes).is_err() || writer.flush().is_err() {
                break;
            }
        }
    });

    let incoming = frames(&mut b);
    tokio::pin!(incoming);
    loop {
        tokio::select! {
            chunk = out_rx.recv() => {
                match chunk {
                    Some(bytes) => {
                        if write_frame(&mut s, FRAME_DATA, &bytes).await.is_err() {
                            break;
                        }
                    }
                    None => {
                        let code = guard
                            .child
                            .try_wait()
                            .ok()
                            .flatten()
                            .map(|st| st.exit_code() as i32)
                            .unwrap_or(0);
                        let _ = write_frame(&mut s, FRAME_EXIT, &code.to_be_bytes()).await;
                        break;
                    }
                }
            }
            Some(frame) = futures_util::StreamExt::next(&mut incoming) => {
                match frame {
                    Ok(Some((FRAME_DATA, bytes))) => {
                        if in_tx.send(bytes).await.is_err() {
                            break;
                        }
                    }
                    Ok(Some((FRAME_RESIZE, payload))) if payload.len() == 4 => {
                        let r = u16::from_be_bytes([payload[0], payload[1]]).clamp(4, 200);
                        let c = u16::from_be_bytes([payload[2], payload[3]]).clamp(16, 400);
                        let _ = master.resize(PtySize {
                            rows: r,
                            cols: c,
                            pixel_width: 0,
                            pixel_height: 0,
                        });
                    }
                    Ok(Some((FRAME_CLOSE, _))) | Ok(None) | Err(_) => {
                        break;
                    }
                    _ => {}
                }
            }
        }
    }

    history.finish("closed");
    drop(in_tx);
    drop(master);
    drop(guard);
    let _ = s.finish();
    Ok(())
}

async fn serve_legacy_pty(mode: u8, mut s: SendStream, mut b: RecvStream, log: Option<crate::operation_log::Context>) -> Result<()> {
    let mut history = crate::operation_log::Span::start(log, "tab", Default::default());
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
        command.cwd(std::env::var_os("HOME").ok_or_else(|| anyhow!("缺少 HOME"))?);
        command
    };
    #[cfg(not(any(windows, target_os = "macos")))]
    let command = {
        let mut command = CommandBuilder::new("/bin/sh");
        command.env("TERM", "xterm-256color");
        command
    };

    let _guard = ProcessTreeGuard::new(pair.slave.spawn_command(command)?);
    history.record("tab_open", "success", Default::default());
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader()?;
    let mut writer = pair.master.take_writer()?;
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
            data = stdout.recv() => if let Some(bytes) = data { s.write_all(&bytes).await? } else { break },
            n = b.read(&mut buf) => if let Some(n) = n? { writer.write_all(&buf[..n])?; writer.flush()? } else { break },
        }
    }
    history.finish("closed");
    Ok(())
}

pub async fn run_host(c: &Connection, p: &PanelRef) -> Result<()> {
    crate::audit::opened(p).await;
    let log = p.lock().unwrap().log_context.clone();
    let tab_sem = Arc::new(Semaphore::new(MAX_TABS_PER_SESSION));
    let mut tasks = tokio::task::JoinSet::new();
    let res: Result<()> = loop {
        tokio::select! {
            biased;
            reason = c.closed() => break Err(reason.into()),
            accepted = c.accept_bi() => {
                let (s, mut b) = match accepted {
                    Ok(pair) => pair,
                    Err(e) => break Err(e.into()),
                };
                let sem = tab_sem.clone();
                let log = log.clone();
                tasks.spawn(async move {
                    let Ok(first) = b.read_u8().await else { return };
                    match first {
                        STREAM_CONTROL => {
                            let _ = serve_control(s, b).await;
                        }
                        STREAM_TAB_V2 => {
                            let Ok(_permit) = sem.acquire_owned().await else { return };
                            let _ = serve_v2_tab(s, b, log).await;
                        }
                        mode => {
                            let Ok(_permit) = sem.acquire_owned().await else { return };
                            let _ = serve_legacy_pty(mode, s, b, log).await;
                        }
                    }
                });
                while tasks.try_join_next().is_some() {}
            }
        }
    };
    // Abort every spawned tab task so every ProcessTreeGuard drops immediately!
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    res
}

// ---------- Controller-side multi-tab state & worker ----------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TabStatus {
    Connecting,
    Running,
    Exited(i32),
    Disconnected(String),
}

pub enum TabMsg {
    Input(Vec<u8>),
    Close,
}

pub struct TermTab {
    pub id: u64,
    pub title: String,
    pub status: TabStatus,
    pub rows: u16,
    pub cols: u16,
    pub parser: Arc<Mutex<vt100::Parser>>,
    resize: tokio::sync::watch::Sender<(u16, u16)>,
    pub tx: Option<mpsc::Sender<TabMsg>>,
    pub version: u64,
}

#[derive(Debug)]
pub enum TermCmd {
    OpenTab {
        shell_id: String,
        rows: u16,
        cols: u16,
    },
    CloseTab {
        tab_id: u64,
    },
    Input {
        tab_id: u64,
        bytes: Vec<u8>,
    },
    Resize {
        tab_id: u64,
        rows: u16,
        cols: u16,
    },
}

#[derive(Default)]
pub struct TermSessionState {
    pub ready: bool,
    pub incompatible: Option<String>,
    pub disconnected: Option<String>,
    pub remote_platform: String,
    pub shells: Vec<ShellOption>,
    pub default_shell: String,
    pub tabs: Vec<TermTab>,
    pub active_tab: Option<u64>,
    pub cmd_tx: Option<mpsc::Sender<TermCmd>>,
    pub input_warning: bool,
}

static NEXT_TAB_ID: AtomicU64 = AtomicU64::new(1);

async fn handshake_v2(c: &Connection) -> Result<ControlResp> {
    let (mut s, mut b) = c.open_bi().await?;
    s.write_u8(STREAM_CONTROL).await?;
    tools::write(
        &mut s,
        &ControlReq::Hello {
            version: TERM_PROTOCOL_VERSION,
        },
    )
    .await?;
    s.finish()?;
    let resp: ControlResp = tools::read(&mut b).await?;
    Ok(resp)
}

pub async fn run_controller(
    c: &Connection,
    p: &PanelRef,
    legacy_rx: &mut mpsc::Receiver<Action>,
) -> Result<()> {
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<TermCmd>(256);
    let state = Arc::new(Mutex::new(TermSessionState {
        cmd_tx: Some(cmd_tx.clone()),
        ..Default::default()
    }));
    p.lock().unwrap().terminal = Some(state.clone());

    let welcome = tokio::time::timeout(Duration::from_secs(8), handshake_v2(c)).await;
    let default_shell = match welcome {
        Ok(Ok(ControlResp::Welcome {
            version,
            platform,
            default_shell,
            shells,
        })) if version == TERM_PROTOCOL_VERSION => {
            {
                let mut st = state.lock().unwrap();
                st.ready = true;
                st.remote_platform = platform;
                st.default_shell = default_shell.clone();
                st.shells = shells;
            }
            default_shell
        }
        Ok(Ok(ControlResp::Error(msg))) => {
            state.lock().unwrap().incompatible = Some(msg);
            return Ok(());
        }
        Ok(Ok(_)) | Ok(Err(_)) => {
            state.lock().unwrap().incompatible = Some(format!(
                "对端客户端版本较旧，不支持新版交互式终端协议（v{TERM_PROTOCOL_VERSION}），请升级对端 GDesk。"
            ));
            return Ok(());
        }
        Err(_) => {
            state.lock().unwrap().disconnected =
                Some("等待对端终端握手超时，请检查网络连接或对端确认状态。".into());
            bail!("终端握手超时");
        }
    };

    // Open initial tab automatically
    let _ = cmd_tx.try_send(TermCmd::OpenTab {
        shell_id: default_shell,
        rows: 30,
        cols: 100,
    });

    let mut tab_tasks = tokio::task::JoinSet::new();
    let mut tab_handles: HashMap<u64, tokio::task::AbortHandle> = HashMap::new();

    let res: Result<()> = loop {
        tokio::select! {
            biased;
            reason = c.closed() => break Err(reason.into()),
            legacy = legacy_rx.recv() => {
                let Some(a) = legacy else { break Ok(()) };
                if let Action::Text(text) = a {
                    let active = state.lock().unwrap().active_tab;
                    if let Some(tab_id) = active {
                        if cmd_tx.try_send(TermCmd::Input { tab_id, bytes: text.into_bytes() }).is_err() {
                            state.lock().unwrap().input_warning = true;
                        }
                    }
                }
            }
            cmd = cmd_rx.recv() => {
                let Some(cmd) = cmd else { break Ok(()) };
                match cmd {
                    TermCmd::OpenTab { shell_id, rows, cols } => {
                        let rows = rows.clamp(6, 200);
                        let cols = cols.clamp(20, 400);
                        let tab_id = NEXT_TAB_ID.fetch_add(1, Ordering::Relaxed);
                        let (in_tx, in_rx) = mpsc::channel::<TabMsg>(256);
                        let (resize, sizes) = tokio::sync::watch::channel((rows, cols));
                        let parser = Arc::new(Mutex::new(vt100::Parser::new(rows, cols, SCROLLBACK_LINES)));
                        let title = {
                            let mut st = state.lock().unwrap();
                            let label = st
                                .shells
                                .iter()
                                .find(|s| s.id == shell_id)
                                .map(|s| s.label.clone())
                                .unwrap_or_else(|| shell_id.clone());
                            st.tabs.push(TermTab {
                                id: tab_id,
                                title: label.clone(),
                                status: TabStatus::Connecting,
                                rows,
                                cols,
                                parser: parser.clone(),
                                resize,
                                tx: Some(in_tx),
                                version: 0,
                            });
                            st.active_tab = Some(tab_id);
                            label
                        };
                        let conn = c.clone();
                        let st_arc = state.clone();
                        let panel_mirror = p.clone();
                        let handle = tab_tasks.spawn(async move {
                            run_controller_tab(
                                conn,
                                st_arc,
                                panel_mirror,
                                tab_id,
                                shell_id,
                                title,
                                rows,
                                cols,
                                parser,
                                in_rx,
                                sizes,
                            )
                            .await;
                        });
                        tab_handles.insert(tab_id, handle);
                    }
                    TermCmd::CloseTab { tab_id } => {
                        let tx_to_close = {
                            let mut st = state.lock().unwrap();
                            let tx = st.tabs.iter_mut().find(|t| t.id == tab_id).and_then(|t| t.tx.take());
                            st.tabs.retain(|t| t.id != tab_id);
                            if st.active_tab == Some(tab_id) {
                                st.active_tab = st.tabs.last().map(|t| t.id);
                            }
                            tx
                        };
                        if let Some(tx) = tx_to_close {
                            let _ = tx.try_send(TabMsg::Close);
                        }
                        if let Some(h) = tab_handles.remove(&tab_id) {
                            // Give FRAME_CLOSE a brief moment, or let task exit cleanly when tx closes.
                            tokio::spawn(async move {
                                tokio::time::sleep(Duration::from_millis(120)).await;
                                h.abort();
                            });
                        }
                    }
                    TermCmd::Input { tab_id, bytes } => {
                        let tx = {
                            let st = state.lock().unwrap();
                            st.tabs
                                .iter()
                                .find(|t| t.id == tab_id && t.status == TabStatus::Running)
                                .and_then(|t| t.tx.clone())
                        };
                        let sent = if let Some(tx) = tx {
                            tx.send_timeout(TabMsg::Input(bytes), Duration::from_secs(2)).await.is_ok()
                        } else { false };
                        if !sent { state.lock().unwrap().input_warning = true; }
                    }
                    TermCmd::Resize { tab_id, rows, cols } => {
                        let rows = rows.clamp(6, 200);
                        let cols = cols.clamp(20, 400);
                        let st = state.lock().unwrap();
                        if let Some(tab) = st.tabs.iter().find(|t| t.id == tab_id) {
                            tab.resize.send_replace((rows, cols));
                        }
                    }
                }
            }
            Some(_) = tab_tasks.join_next(), if !tab_tasks.is_empty() => {}
        }
    };

    tab_tasks.abort_all();
    {
        let mut st = state.lock().unwrap();
        st.disconnected = Some("终端连接已断开（不会自动重放未完成命令）".into());
        for tab in &mut st.tabs {
            tab.tx = None;
            if matches!(tab.status, TabStatus::Connecting | TabStatus::Running) {
                tab.status = TabStatus::Disconnected("连接已断开".into());
            }
        }
    }
    res
}

#[allow(clippy::too_many_arguments)]
async fn run_controller_tab(
    c: Connection,
    state: Arc<Mutex<TermSessionState>>,
    panel: PanelRef,
    tab_id: u64,
    shell_id: String,
    _title: String,
    rows: u16,
    cols: u16,
    parser: Arc<Mutex<vt100::Parser>>,
    mut in_rx: mpsc::Receiver<TabMsg>,
    mut sizes: tokio::sync::watch::Receiver<(u16, u16)>,
) {
    let log = panel.lock().unwrap().log_context.clone();
    let mut history = crate::operation_log::Span::start(log, "tab", Default::default());
    let setup: Result<(SendStream, RecvStream, String)> = async {
        let (mut s, mut b) = c.open_bi().await?;
        let _ = s.set_priority(-5);
        s.write_u8(STREAM_TAB_V2).await?;
        tools::write(
            &mut s,
            &OpenTabReq {
                shell_id,
                rows,
                cols,
            },
        )
        .await?;
        match tools::read::<OpenTabResp>(&mut b).await? {
            OpenTabResp::Started { shell_label } => Ok((s, b, shell_label)),
            OpenTabResp::Error(e) => bail!("{e}"),
        }
    }
    .await;

    let (mut s, mut b, shell_label) = match setup {
        Ok(v) => v,
        Err(e) => {
            history.finish("failed");
            let mut st = state.lock().unwrap();
            if let Some(tab) = st.tabs.iter_mut().find(|t| t.id == tab_id) {
                tab.tx = None;
                tab.status = TabStatus::Disconnected(format!("启动失败：{e}"));
            }
            return;
        }
    };

    {
        let mut st = state.lock().unwrap();
        if let Some(tab) = st.tabs.iter_mut().find(|t| t.id == tab_id) {
            tab.title = shell_label;
            tab.status = TabStatus::Running;
        }
    }

    history.record("tab_open", "success", Default::default());
    let mut exit_status: Option<TabStatus> = None;

    let incoming = frames(&mut b);
    tokio::pin!(incoming);
    loop {
        tokio::select! {
            Ok(()) = sizes.changed() => {
                let (rows, cols) = *sizes.borrow_and_update();
                let mut payload = [0u8; 4];
                payload[0..2].copy_from_slice(&rows.to_be_bytes());
                payload[2..4].copy_from_slice(&cols.to_be_bytes());
                if write_frame(&mut s, FRAME_RESIZE, &payload).await.is_err() {
                    exit_status = Some(TabStatus::Disconnected("调整尺寸失败".into()));
                    break;
                }
                let mut st = state.lock().unwrap();
                if let Some(tab) = st.tabs.iter_mut().find(|t| t.id == tab_id) {
                    tab.rows = rows;
                    tab.cols = cols;
                    tab.parser.lock().unwrap().screen_mut().set_size(rows, cols);
                }
            }
            msg = in_rx.recv() => {
                match msg {
                    Some(TabMsg::Input(bytes)) => {
                        for chunk in bytes.chunks(MAX_FRAME_LEN) {
                            if write_frame(&mut s, FRAME_DATA, chunk).await.is_err() {
                                exit_status = Some(TabStatus::Disconnected("写入失败，连接已断开".into()));
                                break;
                            }
                        }
                        if exit_status.is_some() {
                            break;
                        }
                    }
                    Some(TabMsg::Close) | None => {
                        let _ = write_frame(&mut s, FRAME_CLOSE, &[]).await;
                        let _ = s.finish();
                        history.finish("closed");
                        return;
                    }
                }
            }
            Some(frame) = futures_util::StreamExt::next(&mut incoming) => {
                match frame {
                    Ok(Some((FRAME_DATA, bytes))) => {
                        let dsr_reply = {
                            let mut p = parser.lock().unwrap();
                            p.process(&bytes);
                            let dsr = if bytes.windows(4).any(|w| w == b"\x1b[6n") {
                                let (r, col) = p.screen().cursor_position();
                                Some(format!("\x1b[{};{}R", r + 1, col + 1))
                            } else {
                                None
                            };
                            dsr
                        };
                        if let Some(reply) = dsr_reply {
                            let _ = write_frame(&mut s, FRAME_DATA, reply.as_bytes()).await;
                        }
                        {
                            let mut st = state.lock().unwrap();
                            if let Some(tab) = st.tabs.iter_mut().find(|t| t.id == tab_id) {
                                tab.version = tab.version.wrapping_add(1);
                            }
                        }
                    }
                    Ok(Some((FRAME_EXIT, payload))) => {
                        let code = if payload.len() == 4 {
                            i32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]])
                        } else {
                            0
                        };
                        exit_status = Some(TabStatus::Exited(code));
                        break;
                    }
                    Ok(None) => {
                        exit_status = Some(TabStatus::Disconnected("远端终端已关闭".into()));
                        break;
                    }
                    Err(e) => {
                        exit_status = Some(TabStatus::Disconnected(format!("连接中断：{e}")));
                        break;
                    }
                    _ => {}
                }
            }
        }
    }

    let _ = s.finish();
    history.finish(match &exit_status { Some(TabStatus::Exited(_)) => "closed", _ => "interrupted" });
    let final_status = exit_status.unwrap_or_else(|| TabStatus::Disconnected("已断开".into()));
    let mut st = state.lock().unwrap();
    if let Some(tab) = st.tabs.iter_mut().find(|t| t.id == tab_id) {
        tab.tx = None;
        tab.status = final_status;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal_ui::encode_key;
    use eframe::egui::{Key, Modifiers};

    #[test]
    fn key_encoding_and_shell_discovery() {
        let shells = available_shells();
        assert!(!shells.is_empty());
        assert_eq!(encode_key(Key::C, Modifiers::CTRL, false), Some(vec![0x03]));
        assert_eq!(encode_key(Key::Tab, Modifiers::NONE, false), Some(vec![b'\t']));
        assert_eq!(encode_key(Key::Tab, Modifiers::SHIFT, false), Some(b"\x1b[Z".to_vec()));
        assert_eq!(encode_key(Key::ArrowUp, Modifiers::NONE, false), Some(b"\x1b[A".to_vec()));
        assert_eq!(encode_key(Key::ArrowUp, Modifiers::NONE, true), Some(b"\x1bOA".to_vec()));
    }

    #[tokio::test]
    async fn fragmented_frame_survives_competing_events() -> Result<()> {
        use futures_util::StreamExt;
        let (_a, _b, client, host) = crate::tests::pair().await?;
        let mut sender = client.open_uni().await?;
        sender.write_all(&[FRAME_DATA, 0]).await?;
        let mut recv = host.accept_uni().await?;
        let stream = frames(&mut recv);
        tokio::pin!(stream);
        for chunk in [&[0u8, 0, 3, 1][..], &[2, 3]] {
            assert!(tokio::time::timeout(Duration::from_millis(20), stream.next()).await.is_err());
            sender.write_all(chunk).await?;
        }
        sender.finish()?;
        let next = tokio::time::timeout(Duration::from_secs(2), stream.next()).await?;
        assert_eq!(next.unwrap()?, Some((FRAME_DATA, vec![1, 2, 3])));
        Ok(())
    }

    fn pid_is_alive(pid: u32) -> bool {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let out = std::process::Command::new("tasklist")
                .args(["/FI", &format!("PID eq {pid}"), "/NH"])
                .creation_flags(CREATE_NO_WINDOW)
                .output();
            out.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains(&pid.to_string()))
        }
        #[cfg(unix)]
        {
            unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
        }
    }

    #[tokio::test]
    async fn interactive_terminal_ctrl_c_resize_chinese_ansi_tabs_and_cleanup() -> Result<()> {
        let (_a, _b, caller, host) = crate::tests::pair().await?;
        let log_dir = tempfile::tempdir()?;
        let host_log = log_dir.path().join("host.log");
        let ctrl_log = log_dir.path().join("controller.log");
        let host_panel = PanelRef::default();
        host_panel.lock().unwrap().log_context = Some(crate::operation_log::Context::test(host_log.clone(), "terminal", "host"));
        let hp = host_panel.clone();
        let host_task = tokio::spawn(async move { run_host(&host, &hp).await });

        let ctrl_panel = PanelRef::default();
        ctrl_panel.lock().unwrap().log_context = Some(crate::operation_log::Context::test(ctrl_log.clone(), "terminal", "controller"));
        let cp = ctrl_panel.clone();
        let (_ltx, mut lrx) = mpsc::channel(4);
        let caller_conn = caller.clone();
        let ctrl_task = tokio::spawn(async move { run_controller(&caller_conn, &cp, &mut lrx).await });

        // Wait for initial tab to become Running
        let (state, tab1) = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(st) = ctrl_panel.lock().unwrap().terminal.clone() {
                    let guard = st.lock().unwrap();
                    if guard.ready
                        && let Some(t) = guard.tabs.first()
                        && t.status == TabStatus::Running
                    {
                        return (st.clone(), t.id);
                    }
                }
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        })
        .await?;

        let cmd_tx = state.lock().unwrap().cmd_tx.clone().unwrap();

        // Helper to wait for text on a tab's vt100 screen
        let wait_text = |tab_id: u64, needle: &'static str| {
            let state = state.clone();
            async move {
                tokio::time::timeout(Duration::from_secs(12), async {
                    loop {
                        let contents = {
                            let st = state.lock().unwrap();
                            st.tabs
                                .iter()
                                .find(|t| t.id == tab_id)
                                .map(|t| t.parser.lock().unwrap().screen().contents())
                                .unwrap_or_default()
                        };
                        if contents.contains(needle) {
                            return contents;
                        }
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                })
                .await
            }
        };

        // Wait briefly for initial shell prompt initialization
        tokio::time::sleep(Duration::from_millis(800)).await;

        // 1. Test Resize (cols=132, rows=42)
        cmd_tx.try_send(TermCmd::Resize {
            tab_id: tab1,
            rows: 42,
            cols: 132,
        })?;
        tokio::time::sleep(Duration::from_millis(250)).await;

        let size_cmd = if cfg!(windows) {
            "Write-Output (\"SZ=\" + $Host.UI.RawUI.WindowSize.Width + \"x\" + $Host.UI.RawUI.WindowSize.Height + \" MYPID=\" + $PID)\r"
        } else {
            "echo \"SZ=$(tput cols)x$(tput lines) MYPID=$$\"\r"
        };
        cmd_tx.try_send(TermCmd::Input {
            tab_id: tab1,
            bytes: size_cmd.as_bytes().to_vec(),
        })?;
        let screen_txt = wait_text(tab1, "SZ=132x42").await?;
        let pid_str = screen_txt
            .rsplit("MYPID=")
            .next()
            .and_then(|s| s.split_whitespace().next())
            .unwrap_or("");
        let shell_pid: u32 = pid_str
            .trim()
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect::<String>()
            .parse()
            .unwrap_or_else(|e| panic!("failed to parse PID from {screen_txt:?}: {e}"));
        assert!(pid_is_alive(shell_pid), "shell pid {shell_pid} should be running");

        // 2. Test Chinese UTF-8 + ANSI color output
        let ansi_cmd = if cfg!(windows) {
            "Write-Output \"$([char]27)[32m中文终端测试OK$([char]27)[0m\"\r"
        } else {
            "printf '\\033[32m中文终端测试OK\\033[0m\\n'\r"
        };
        cmd_tx.try_send(TermCmd::Input {
            tab_id: tab1,
            bytes: ansi_cmd.as_bytes().to_vec(),
        })?;
        wait_text(tab1, "中文终端测试OK").await?;

        // 3. Test interactive long command interrupted by Ctrl+C (\x03)
        let loop_start = std::time::Instant::now();
        let loop_cmd = if cfg!(windows) {
            "Write-Output ('WAIT_' + 'START'); Start-Sleep -Seconds 30; Write-Output ('NEVER_' + 'REACHED')\r"
        } else {
            "echo WAIT_\"START\"; sleep 30; echo NEVER_\"REACHED\"\r"
        };
        cmd_tx.try_send(TermCmd::Input {
            tab_id: tab1,
            bytes: loop_cmd.as_bytes().to_vec(),
        })?;
        wait_text(tab1, "WAIT_START").await?;
        tokio::time::sleep(Duration::from_millis(250)).await;
        // Send Ctrl+C!
        cmd_tx.try_send(TermCmd::Input {
            tab_id: tab1,
            bytes: vec![0x03],
        })?;
        tokio::time::sleep(Duration::from_millis(400)).await;
        let after_cmd = if cfg!(windows) {
            "Write-Output ('AFTER_' + 'CTRL_C_OK')\r"
        } else {
            "echo AFTER_\"CTRL_C_OK\"\r"
        };
        cmd_tx.try_send(TermCmd::Input {
            tab_id: tab1,
            bytes: after_cmd.as_bytes().to_vec(),
        })?;
        let after_txt = wait_text(tab1, "AFTER_CTRL_C_OK").await?;
        assert!(loop_start.elapsed() < Duration::from_secs(10));
        assert!(!after_txt.contains("NEVER_REACHED"));

        // 4. Open a second independent tab (e.g. cmd on Windows or sh on Unix)
        let second_shell = if cfg!(windows) { "cmd" } else { "sh" };
        cmd_tx.try_send(TermCmd::OpenTab {
            shell_id: second_shell.into(),
            rows: 24,
            cols: 80,
        })?;
        let tab2 = tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                let guard = state.lock().unwrap();
                if guard.tabs.len() == 2 && guard.tabs[1].status == TabStatus::Running {
                    return guard.tabs[1].id;
                }
                drop(guard);
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        })
        .await?;
        assert_ne!(tab1, tab2);

        // 5. Close tab1 -> verify remote shell PID is actually terminated!
        cmd_tx.try_send(TermCmd::CloseTab { tab_id: tab1 })?;
        tokio::time::timeout(Duration::from_secs(6), async {
            while pid_is_alive(shell_pid) {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await?;
        assert!(!pid_is_alive(shell_pid), "closed tab shell process must be cleaned up");

        // 6. Close connection (simulating disconnect/revocation) -> remaining tab transitions to Disconnected!
        caller.close(0u32.into(), b"stop");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if state.lock().unwrap().disconnected.is_some() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        })
        .await?;
        let st = state.lock().unwrap();
        assert!(st.disconnected.is_some());
        assert!(st.tabs.iter().all(|t| t.tx.is_none()));
        drop(st);

        ctrl_task.abort();
        host_task.abort();
        for path in [host_log, ctrl_log] {
            let log = std::fs::read_to_string(path)?;
            let entries: Vec<serde_json::Value> = log.lines().map(serde_json::from_str).collect::<std::result::Result<_, _>>()?;
            assert_eq!(entries.iter().filter(|e| e["event"] == "tab_open" && e["result"] == "success").count(), 2, "{log}");
            assert!(entries.iter().any(|e| e["event"] == "tab" && matches!(e["result"].as_str(), Some("closed" | "interrupted"))));
            for private in ["Write-Output", "MYPID", "WAIT_START", "AFTER_CTRL_C_OK", "Start-Sleep", "echo"] {
                assert!(!log.contains(private), "{log}");
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn incompatible_legacy_terminal_host_reports_error_clearly() -> Result<()> {
        let (_a, _b, caller, host) = crate::tests::pair().await?;
        let legacy_host = tokio::spawn(async move {
            if let Ok((mut s, mut b)) = host.accept_bi().await {
                let _ = b.read_u8().await;
                let _ = s.write_all(b"Microsoft Windows [Version 10.0]\r\nC:\\>").await;
                let _ = s.finish();
            }
        });
        let ctrl_panel = PanelRef::default();
        let cp = ctrl_panel.clone();
        let (_ltx, mut lrx) = mpsc::channel(4);
        let caller_conn = caller.clone();
        let ctrl_task = tokio::spawn(async move { run_controller(&caller_conn, &cp, &mut lrx).await });

        let msg = tokio::time::timeout(Duration::from_secs(4), async {
            loop {
                if let Some(st) = ctrl_panel.lock().unwrap().terminal.clone()
                    && let Some(err) = st.lock().unwrap().incompatible.clone()
                {
                    return err;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await?;
        assert!(
            msg.contains("版本较旧") || msg.contains("不兼容"),
            "unexpected message: {msg}"
        );
        ctrl_task.abort();
        legacy_host.abort();
        Ok(())
    }
}


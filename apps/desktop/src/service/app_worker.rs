use crate::{
    desktop,
    tools::{PanelRef, read, write},
    video::{self, Settings},
};
use anyhow::{Context, Result, ensure};
use protocol::app_window::{CatalogRequest, Hello, Ready};
use quinn::{Connection, Endpoint, RecvStream, SendStream};
use std::{
    fs, io,
    os::windows::io::AsRawHandle,
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions},
    task::JoinSet,
    time::{sleep, timeout},
};
use windows_sys::Win32::{
    Foundation::*,
    Security::{self, Authorization::*, *},
    Storage::FileSystem::{CreateDirectoryW, SECURITY_IDENTIFICATION},
    System::{Environment::*, Pipes::GetNamedPipeClientProcessId, RemoteDesktop::*, Threading::*},
};

const PREFIX: &str = r"\\.\pipe\GDesk-Scoped-";
const SERVER_NAME: &str = "app-worker.local";
const STARTUP: Duration = Duration::from_secs(7);
static WORKERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(12);
static RECOVER_LAYOUTS: tokio::sync::Notify = tokio::sync::Notify::const_new();

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

struct Descriptor(PSECURITY_DESCRIPTOR);
impl Descriptor {
    fn new(sddl: &str) -> Result<Self> {
        let mut descriptor = null_mut();
        win(unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                desktop::wide(sddl).as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        })?;
        Ok(Self(descriptor))
    }
    fn attrs(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0,
            bInheritHandle: 0,
        }
    }
}
impl Drop for Descriptor {
    fn drop(&mut self) {
        unsafe {
            LocalFree(self.0);
        }
    }
}

fn win(ok: i32) -> io::Result<()> {
    if ok != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn user_sid(token: HANDLE) -> Result<String> {
    let mut buf = [0usize; 64];
    let mut bytes = 0;
    win(unsafe {
        Security::GetTokenInformation(
            token,
            TokenUser,
            buf.as_mut_ptr().cast(),
            size_of_val(&buf) as u32,
            &mut bytes,
        )
    })?;
    let user = unsafe { &*buf.as_ptr().cast::<TOKEN_USER>() };
    let mut sid = null_mut();
    win(unsafe { ConvertSidToStringSidW(user.User.Sid, &mut sid) })?;
    let result = unsafe { windows::core::PCWSTR(sid).to_string() };
    unsafe {
        LocalFree(sid.cast());
    }
    Ok(result?)
}

fn current_token() -> Result<Handle> {
    let mut token = null_mut();
    win(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) })?;
    Ok(Handle(token))
}

pub(super) fn current_user_sid() -> Result<String> {
    user_sid(current_token()?.0)
}

pub(crate) fn accepts_window_process(pid: u32) -> bool {
    static WORKER: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let Some(owner) = WORKER.get_or_init(|| mode().map(|_| current_user_sid().unwrap_or_default()))
    else {
        return true;
    };
    if owner.is_empty() {
        return false;
    }
    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if raw.is_null() {
        return false;
    }
    let process = Handle(raw);
    let mut token = null_mut();
    if unsafe { OpenProcessToken(process.0, TOKEN_QUERY, &mut token) } == 0 {
        return false;
    }
    let token = Handle(token);
    ordinary(token.0) && user_sid(token.0).is_ok_and(|sid| &sid == owner)
}

fn ordinary(token: HANDLE) -> bool {
    let mut elevation = TOKEN_ELEVATION::default();
    let mut bytes = 0;
    let ok = unsafe {
        Security::GetTokenInformation(
            token,
            TokenElevation,
            (&mut elevation as *mut TOKEN_ELEVATION).cast(),
            size_of_val(&elevation) as u32,
            &mut bytes,
        )
    };
    ok != 0 && elevation.TokenIsElevated == 0
}

fn valid_sid(sid: &str) -> bool {
    sid.len() <= 184
        && (sid.starts_with("S-1-5-21-") || sid.starts_with("S-1-12-1-"))
        && sid[2..]
            .split('-')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}

pub(super) fn stage(build: &Path, binary: &Path, ffmpeg: &Path, sid: &str) -> Result<()> {
    ensure!(valid_sid(sid), "Unsupported Windows owner identity");
    let dir = build.join("app-worker");
    let descriptor = Descriptor::new(&format!(
        "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;GRGX;;;{sid})"
    ))?;
    win(unsafe {
        CreateDirectoryW(
            desktop::wide(&dir.to_string_lossy()).as_ptr(),
            &descriptor.attrs(),
        )
    })?;
    for (source, name) in [(binary, "gdesk-app-worker.exe"), (ffmpeg, "ffmpeg.exe")] {
        io::copy(
            &mut fs::File::open(source)?,
            &mut fs::File::create_new(dir.join(name))?,
        )?;
    }
    fs::write(build.join("app-owner"), sid)?;
    Ok(())
}

fn configuration() -> Result<(String, PathBuf)> {
    let exe = std::env::current_exe()?;
    let dir = exe.parent().context("Invalid service directory")?;
    let sid = fs::read_to_string(dir.join("app-owner"))
        .context("请用新版 GDesk 从本机更新 Windows 服务")?;
    let worker = dir.join("app-worker/gdesk-app-worker.exe");
    ensure!(
        valid_sid(&sid) && worker.is_file(),
        "Windows 服务缺少远程应用组件，请更新服务"
    );
    Ok((sid, worker))
}

pub(crate) fn owner_sid() -> Option<String> {
    configuration().ok().map(|(sid, _)| sid)
}

pub(crate) fn configured() -> bool {
    configuration().is_ok()
}

fn active_user(expected: &str) -> Result<Handle> {
    use protocol::app_window::DesktopState::Ready;
    ensure!(desktop::app_desktop_state() == Ready, "请先解锁 Windows");
    owner_token(expected)
}

fn owner_token(expected: &str) -> Result<Handle> {
    let mut session = 0;
    win(unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) })?;
    ensure!(session != 0, "Windows 桌面尚未就绪");
    let mut token = null_mut();
    win(unsafe { WTSQueryUserToken(session, &mut token) })?;
    let token = Handle(token);
    ensure!(
        user_sid(token.0)? == expected,
        "当前 Windows 登录账号与安装 GDesk 服务的账号不一致"
    );
    ensure!(ordinary(token.0), "远程应用需要普通权限的 Windows 用户会话");
    Ok(token)
}

fn login_id(token: &Handle) -> Result<(u32, i32)> {
    let mut stats = TOKEN_STATISTICS::default();
    let mut size = 0;
    win(unsafe {
        Security::GetTokenInformation(
            token.0,
            TokenStatistics,
            (&mut stats as *mut TOKEN_STATISTICS).cast(),
            size_of::<TOKEN_STATISTICS>() as u32,
            &mut size,
        )
    })?;
    Ok((stats.AuthenticationId.LowPart, stats.AuthenticationId.HighPart))
}

pub(crate) fn unlocked_owner() -> bool {
    configuration().is_ok_and(|(sid, _)| active_user(&sid).is_ok())
}

/// Scope a synchronous clipboard file operation to the same unlocked, ordinary
/// Windows account that approved assistance. Do not await or spawn inside it.
pub(crate) fn with_assist_user<T>(operation: impl FnOnce(HANDLE) -> Result<T>) -> Result<T> {
    struct Revert;
    impl Drop for Revert {
        fn drop(&mut self) {
            // A pooled thread must never continue running under a stale identity.
            if unsafe { RevertToSelf() } == 0 { std::process::abort(); }
        }
    }
    let (sid, _) = configuration()?;
    let token = active_user(&sid)?;
    win(unsafe { ImpersonateLoggedOnUser(token.0) })?;
    let _revert = Revert;
    operation(token.0)
}

pub(crate) fn assist_clipboard_staging(prefix: &str) -> Result<tempfile::TempDir> {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};
    use windows::Win32::{
        Foundation::HANDLE as UserHandle,
        System::Com::CoTaskMemFree,
        UI::Shell::{FOLDERID_LocalAppData, KF_FLAG_DEFAULT, SHGetKnownFolderPath},
    };
    with_assist_user(|token| {
        let path = unsafe {
            let raw = SHGetKnownFolderPath(&FOLDERID_LocalAppData, KF_FLAG_DEFAULT, UserHandle(token as isize))?;
            let dir = PathBuf::from(OsString::from_wide(raw.as_wide()));
            CoTaskMemFree(Some(raw.0.cast()));
            dir.join("Temp")
        };
        fs::create_dir_all(&path)?;
        Ok(tempfile::Builder::new().prefix(prefix).tempdir_in(path)?)
    })
}

fn pipe_name(value: &str) -> bool {
    value
        .strip_prefix(PREFIX)
        .is_some_and(|suffix| suffix.len() == 32 && suffix.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub(crate) fn mode() -> Option<String> {
    std::env::args().find_map(|a| a.strip_prefix("--scoped-app-worker=").map(str::to_owned))
}

struct Child {
    handle: usize,
    id: u32,
    recover_layout: bool,
}
impl Drop for Child {
    fn drop(&mut self) {
        let handle = self.handle;
        let recover_layout = self.recover_layout;
        // Allow an in-flight mode change, asynchronous placement restore and
        // output removal to complete on cancellation, including during startup.
        std::thread::spawn(move || unsafe {
            let handle = handle as HANDLE;
            if WaitForSingleObject(handle, 10000) == WAIT_TIMEOUT {
                let _ = TerminateProcess(handle, 1);
                let _ = WaitForSingleObject(handle, 5000);
            }
            CloseHandle(handle);
            if recover_layout { RECOVER_LAYOUTS.notify_one(); }
        });
    }
}

fn spawn(token: &Handle, executable: &Path, pipe: &str) -> Result<Child> {
    let exe = desktop::wide(&executable.to_string_lossy());
    let mut cmd = desktop::wide(&format!(
        r#""{}" --scoped-app-worker={pipe}"#,
        executable.display()
    ));
    let dir = desktop::wide(
        &executable
            .parent()
            .context("Missing app worker directory")?
            .to_string_lossy(),
    );
    let mut desk = desktop::wide(r"winsta0\default");
    let info = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        lpDesktop: desk.as_mut_ptr(),
        ..Default::default()
    };
    let mut process = PROCESS_INFORMATION::default();
    let mut environment = null_mut();
    win(unsafe { CreateEnvironmentBlock(&mut environment, token.0, 0) })?;
    let result = win(unsafe {
        CreateProcessAsUserW(
            token.0,
            exe.as_ptr(),
            cmd.as_mut_ptr(),
            null(),
            null(),
            0,
            CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
            environment,
            dir.as_ptr(),
            &info,
            &mut process,
        )
    });
    unsafe {
        DestroyEnvironmentBlock(environment);
    }
    result.context("无法用普通 Windows 用户权限打开远程应用组件")?;
    unsafe {
        CloseHandle(process.hThread);
    }
    Ok(Child {
        handle: process.hProcess as usize,
        id: process.dwProcessId,
        recover_layout: false,
    })
}

pub(crate) struct Worker {
    connection: Connection,
    _endpoint: Endpoint,
    _pipe: NamedPipeServer,
    _child: Option<Child>,
    _permit: tokio::sync::SemaphorePermit<'static>,
    proof: [u8; 32],
}

pub(crate) async fn connect() -> Result<Worker> {
    Ok(connect_for(false).await?.0)
}

async fn connect_for(keep_on_lock: bool) -> Result<(Worker, Option<(String, (u32, i32))>)> {
    let permit = WORKERS
        .try_acquire()
        .context("用户会话助手繁忙，请稍后再试")?;
    let (sid, exe) = configuration()?;
    let name = format!("{PREFIX}{:032x}", rand::random::<u128>());
    let (mut pipe, child, login) = {
        let (token, login) = if keep_on_lock {
            ensure!(desktop::interactive_user_present(), "Windows 用户会话不可用");
            let token = owner_token(&sid)?;
            let login = Some(login_id(&token)?);
            (token, login)
        } else {
            (active_user(&sid)?, None)
        };
        let sd = Descriptor::new(&format!("O:SYD:P(A;;GA;;;SY)(A;;GRGW;;;{sid})"))?;
        let mut attrs = sd.attrs();
        let pipe = unsafe {
            ServerOptions::new()
                .first_pipe_instance(true)
                .max_instances(1)
                .reject_remote_clients(true)
                .create_with_security_attributes_raw(
                    &name,
                    (&mut attrs as *mut SECURITY_ATTRIBUTES).cast(),
                )
        }?;
        (pipe, spawn(&token, &exe, &name)?, login)
    };
    let (connection, endpoint, proof) = authorize_worker(&mut pipe, child.id).await?;
    Ok((Worker {
        connection,
        _endpoint: endpoint,
        _pipe: pipe,
        _child: Some(child),
        _permit: permit,
        proof,
    }, login.map(|id| (sid, id))))
}

async fn authorize_worker(
    pipe: &mut NamedPipeServer,
    expected_pid: u32,
) -> Result<(Connection, Endpoint, [u8; 32])> {
    timeout(STARTUP, async {
        loop {
            pipe.connect().await?;
            let mut pid = 0;
            if unsafe { GetNamedPipeClientProcessId(pipe.as_raw_handle().cast(), &mut pid) } != 0
                && pid == expected_pid
            {
                break;
            }
            pipe.disconnect()?;
        }
        let proof = rand::random::<[u8; 32]>();
        pipe.write_all(&proof).await?;
        let port = pipe.read_u16().await?;
        let cert_len = pipe.read_u16().await? as usize;
        ensure!(
            (1..=8192).contains(&cert_len),
            "Invalid local worker certificate"
        );
        let mut cert = vec![0; cert_len];
        pipe.read_exact(&mut cert).await?;
        let mut trust = rustls::RootCertStore::empty();
        trust.add(cert.into())?;
        let mut endpoint = Endpoint::client("127.0.0.1:0".parse()?)?;
        // The worker link is a separate QUIC connection. A static window
        // produces no video or ACK traffic, even while the phone is online.
        let mut transport = quinn::TransportConfig::default();
        transport.keep_alive_interval(Some(Duration::from_secs(5)));
        let mut client = quinn::ClientConfig::with_root_certificates(Arc::new(trust))?;
        client.transport_config(Arc::new(transport));
        endpoint.set_default_client_config(client);
        let connection = endpoint
            .connect(([127, 0, 0, 1], port).into(), SERVER_NAME)?
            .await?;
        Ok::<_, anyhow::Error>((connection, endpoint, proof))
    })
    .await
    .context("启动远程应用组件超时")?
}

async fn relay(mut source: RecvStream, mut dest: SendStream) -> Result<()> {
    tokio::io::copy(&mut source, &mut dest).await?;
    dest.finish()?;
    Ok(())
}

// A worker resets its old video stream on every geometry change. Converting
// that reset to FIN would queue stale frames and retransmissions ahead of
// the next IDR on controllers that consume one stream at a time.
async fn relay_video(mut source: RecvStream, mut dest: SendStream) -> Result<()> {
    match tokio::io::copy(&mut source, &mut dest).await {
        Ok(_) => dest.finish()?,
        Err(error) => {
            let _ = dest.reset(0u32.into());
            return Err(error.into());
        }
    }
    Ok(())
}

fn end_of_app(reply: &serde_json::Value) -> bool {
    reply.get("AppEnded").and_then(serde_json::Value::as_bool) == Some(true)
}

#[derive(serde::Serialize, serde::Deserialize)]
enum Task {
    Application,
    Picker,
    CatalogPicker,
    Recover,
    Files,
    TrustedFiles,
    Terminal,
    Ports(crate::port_forward::TcpHostPolicy, Option<Vec<u16>>),
    Assist(String),
    TrustedPorts(crate::port_forward::TcpHostPolicy, Option<Vec<u16>>),
}

impl Task {
    fn runs_without_input_desktop(&self) -> bool {
        matches!(self, Self::TrustedPorts(..) | Self::TrustedFiles)
    }
}

pub(crate) async fn confirm(message: String) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    let (tx, rx) = tokio::sync::oneshot::channel();
    // A cancelled worker must exit even if the modal dialog is still open.
    std::thread::spawn(move || {
        let answer = unsafe {
            MessageBoxW(null_mut(), desktop::wide(&message).as_ptr(),
                desktop::wide("GDesk · 请求授权").as_ptr(),
                MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING | MB_TOPMOST | MB_SETFOREGROUND)
        };
        let _ = tx.send(answer == IDYES);
    });
    matches!(timeout(Duration::from_secs(45), rx).await, Ok(Ok(true)))
}

async fn start(worker: &Worker, task: Task) -> Result<(SendStream, RecvStream)> {
    let (mut tx, rx) = worker.connection.open_bi().await?;
    tx.write_all(&worker.proof).await?;
    write(&mut tx, &task).await?;
    Ok((tx, rx))
}

// The service account has a different profile and must never replay a
// user's placement journal itself. Wait for that user's interactive worker.
pub(crate) async fn recover_on_startup() {
    if !configured() { return; }
    let mut failures = 0u32;
    loop {
        while !unlocked_owner() { sleep(Duration::from_secs(3)).await; }
        let recover = async {
            let worker = connect().await?;
            let (_tx, mut rx) = start(&worker, Task::Recover).await?;
            read::<bool>(&mut rx).await
        };
        if matches!(timeout(Duration::from_secs(20), recover).await, Ok(Ok(true))) {
            failures = 0;
            RECOVER_LAYOUTS.notified().await;
        } else {
            failures = failures.saturating_add(1);
            let delay = if failures <= 3 { 5 } else { 120 };
            tokio::select! {
                _ = sleep(Duration::from_secs(delay)) => {},
                _ = RECOVER_LAYOUTS.notified() => {},
            }
        }
    }
}

pub(crate) async fn picker(remote: &mut SendStream,catalog:bool) -> Result<()> {
    let worker = connect().await?;
    let (_tx, mut rx) = start(&worker, if catalog {Task::CatalogPicker}else{Task::Picker}).await?;
    let mut first = true;
    while let Ok(packet) = read::<protocol::app_window::PickerUpdate>(&mut rx).await {
        ensure!(unlocked_owner());
        write(remote, &packet).await?;
        remote.set_priority(-4)?;
        first = false;
    }
    ensure!(!first);
    Ok(())
}

pub(crate) async fn authorize_assist(remote: &Connection, peer: &str) -> Result<()> {
    let worker = connect().await?;
    let (_tx, mut rx) = start(&worker, Task::Assist(crate::assist::machine(peer))).await?;
    let allowed = tokio::select! {
        result = timeout(Duration::from_secs(50), read::<bool>(&mut rx)) => result??,
        _ = remote.closed() => false,
    };
    ensure!(allowed && unlocked_owner(), "未批准远程协助");
    Ok(())
}

pub(crate) async fn tools(remote: &Connection, panel: &PanelRef, kind: protocol::Kind, peer: &str, trusted: bool) -> Result<()> {
    use protocol::Kind;
    let task = match kind {
        Kind::Files if trusted => Task::TrustedFiles,
        Kind::Files => Task::Files,
        Kind::Terminal => Task::Terminal,
        Kind::Tcp => {
            let policy = crate::port_forward::TcpHostPolicy::load();
            let ports = crate::tools::rules().remove(peer);
            if trusted { Task::TrustedPorts(policy, ports) } else { Task::Ports(policy, ports) }
        },
        _ => anyhow::bail!("未知用户会话请求"),
    };
    let (worker, login) = connect_for(task.runs_without_input_desktop()).await?;
    bridge(worker, remote, panel, task, || match &login {
        Some((sid, expected)) => {
            desktop::interactive_user_present()
                && owner_token(sid)
                    .and_then(|token| login_id(&token))
                    .is_ok_and(|current| &current == expected)
        }
        None => unlocked_owner(),
    }).await
}

async fn bridge(mut worker: Worker, remote: &Connection, panel: &PanelRef, task: Task, owner_available: impl Fn() -> bool) -> Result<()> {
    ensure!(owner_available(), "Windows 用户会话不可用");
    let (_tx, mut rx) = start(&worker, task).await?;
    // The authenticated first stream carries only the task and audit signal.
    // Mirror each subsequent bidirectional stream independently, including FINs.
    let mut streams = JoinSet::new();
    let mut opened = false;
    let mut check = tokio::time::interval(Duration::from_millis(500));
    loop {
        tokio::select! {
            _ = check.tick() => ensure!(owner_available(), "Windows 用户会话不可用"),
            _ = worker._pipe.read_u8() => anyhow::bail!("用户会话助手已退出"),
            _ = worker.connection.closed() => anyhow::bail!("用户会话已结束"),
            _ = remote.closed() => return Ok(()),
            result = rx.read_u8(), if !opened => {
                ensure!(result? == 1);
                opened = true;
                crate::audit::opened(panel).await;
            }
            pair = remote.accept_bi(), if streams.len() < 128 => {
                let (to_remote, from_remote) = pair?;
                let (to_local, from_local) = worker.connection.open_bi().await?;
                streams.spawn(async move {
                    tokio::try_join!(relay(from_remote, to_local), relay(from_local, to_remote))
                });
            }
            _ = streams.join_next(), if !streams.is_empty() => {}
        }
    }
}

async fn serve_tools(c: &Connection, panel: &PanelRef, mut tx: SendStream, task: Task) -> Result<()> {
    let (events, mut rx) = tokio::sync::mpsc::channel(1);
    {
        let category = match &task {
            Task::Files | Task::TrustedFiles => "files",
            Task::Terminal => "terminal",
            Task::Ports(..) | Task::TrustedPorts(..) => "port_forward",
            _ => "unknown",
        };
        let mut panel = panel.lock().unwrap();
        panel.log_context = crate::operation_log::Context::worker(category);
        panel.opened = Some(crate::audit::Opened { sid: String::new(), tx: events });
    }
    let run = async {
        match task {
            Task::Files | Task::TrustedFiles => crate::files::run_host(c, panel).await,
            Task::Terminal => crate::terminal::run_host(c, panel).await,
            Task::Ports(policy, ports) => crate::port_forward::worker_host(c, panel, policy, ports, false).await,
            Task::TrustedPorts(policy, ports) => crate::port_forward::worker_host(c, panel, policy, ports, true).await,
            _ => anyhow::bail!("Invalid worker task"),
        }
    };
    tokio::pin!(run);
    tokio::select! {
        result = &mut run => result,
        Some(_) = rx.recv() => {
            tx.write_all(&[1]).await?;
            run.await
        }
    }
}

impl Worker {
    pub(crate) async fn forward(
        mut self,
        remote: &Connection,
        panel: &PanelRef,
        mut send: SendStream,
        receive: RecvStream,
        request: &Hello<Settings>,
        handoff_log: Option<&crate::Shared>,
    ) -> Result<()> {
        let (mut out, mut incoming) = self.connection.open_bi().await.context("远程应用：打开本地应用进程连接失败")?;
        out.write_all(&self.proof).await.context("远程应用：本地应用进程握手发送失败")?;
        // Recover after the actual helper exits, even if the remote stream
        // is cancelled or the helper crashes.
        if let Some(child) = self._child.as_mut() { child.recover_layout = true; }
        write(&mut out, &Task::Application).await?;
        write(&mut out, request).await.context("远程应用：向本地应用进程转交请求失败")?;
        // Preserve the host's original notification timing: opening a session
        // does not wait for its first encoded frame.
        let first = tokio::select! {
            first = timeout(Duration::from_secs(25), read(&mut incoming)) => first,
            _ = remote.closed() => return Ok(()),
        };
        let first: serde_json::Value = match first {
            Ok(Ok(first)) => first,
            status => {
                let detail = match status {
                    Ok(Err(error)) => format!("本地应用进程未返回响应：{error:#}"),
                    Err(_) => "等待本地应用进程响应超时".to_owned(),
                    Ok(Ok(_)) => unreachable!(),
                };
                if let Some(state) = handoff_log {
                    crate::note(state, format!("远程应用切换：{detail}"));
                }
                write(&mut send, &protocol::app_window::CatalogError {
                    error: detail,
                    desktop_state: None,
                }).await?;
                send.finish()?;
                let _ = timeout(Duration::from_secs(2), send.stopped()).await;
                return Ok(());
            }
        };
        if let Some(state) = handoff_log {
            crate::note(state, "远程应用切换：收到本地应用进程响应");
        }
        if !matches!(&request.catalog, Some(CatalogRequest::Scan))
            && serde_json::from_value::<Ready>(first.clone()).is_ok_and(|r| !r.title.is_empty())
        {
            crate::audit::opened(panel).await;
        }
        write(&mut send, &first).await.context("远程应用：向主控端返回首条响应失败")?;
        if let Some(state) = handoff_log {
            crate::note(state, "远程应用切换：已将响应交给原连接发送");
        }
        let media = async {
            let mut active = JoinSet::<Result<()>>::new();
            loop {
                tokio::select! {
                    bi = self.connection.accept_bi(), if active.len() < 8 => {
                        let (local_ack, local_video) = bi?;
                        let (video, ack) = remote.open_bi().await?;
                        video.set_priority(-2)?;
                        active.spawn(async move {
                            tokio::select! {
                                result = relay_video(local_video, video) => result,
                                result = relay(ack, local_ack) => result,
                            }
                        });
                    }
                    result = active.join_next(), if !active.is_empty() => {
                        if let Some(Err(panic)) = result { return Err(panic.into()); }
                    }
                }
            }
        };
        let replies = async {
            let mut input = incoming;
            let mut output = send;
            while let Ok(reply) = read::<serde_json::Value>(&mut input).await {
                if !matches!(&request.catalog, Some(CatalogRequest::Scan))
                    && serde_json::from_value::<Ready>(reply.clone())
                        .is_ok_and(|r| !r.title.is_empty())
                {
                    crate::audit::opened(panel).await;
                }
                write(&mut output, &reply).await?;
                if end_of_app(&reply) {
                    // This is a terminal control reply. Finish the remote
                    // stream now; don't wait on any media relay or EOF.
                    break;
                }
            }
            output.finish()?;
            let _ = timeout(Duration::from_secs(2), output.stopped()).await;
            Ok::<_, anyhow::Error>(())
        };
        let audio = async {
            while let Ok(packet) = self.connection.read_datagram().await {
                if (5..=1100).contains(&packet.len()) { let _ = remote.send_datagram(packet); }
            }
            Ok::<(), anyhow::Error>(())
        };
        let input = relay(receive, out);
        tokio::pin!(input, replies, media, audio);
        let mut input_done = false;
        let side_exit = loop {
            let result = tokio::select! {
                biased;
                result = &mut replies => return result,
                _ = remote.closed() => return Ok(()),
                result = &mut input, if !input_done => {
                    input_done = true;
                    if result.is_ok() { continue; }
                    result
                },
                // The worker owns the other end for its whole lifetime. A
                // process exit can otherwise leave QUIC waiting for idle timeout.
                _ = self._pipe.read_u8(), if self._child.is_some() => Err(anyhow::anyhow!("远程应用组件已退出")),
                result = &mut media => result,
                result = &mut audio => result,
            };
            break result;
        };
        // A local capture stream or media connection can end before the
        // ordered control stream delivers the final AppEnded notification.
        // Drain it briefly instead of discarding the terminal reply.
        match timeout(Duration::from_secs(2), &mut replies).await {
            Ok(result) => result,
            Err(_) => side_exit,
        }
    }
}

pub(crate) fn run(name: &str) -> Result<()> {
    ensure!(
        pipe_name(name) && ordinary(current_token()?.0),
        "Invalid app worker startup"
    );
    tokio::runtime::Runtime::new()?.block_on(async {
        let mut pipe = ClientOptions::new()
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(name)?;
        let mut proof = [0; 32];
        timeout(STARTUP, pipe.read_exact(&mut proof)).await??;
        let cert = rcgen::generate_simple_self_signed(vec![SERVER_NAME.to_owned()])?;
        let der = cert.cert.der().clone();
        let key = rustls::pki_types::PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der());
        let server = quinn::ServerConfig::with_single_cert(vec![der.clone()], key.into())?;
        let endpoint = Endpoint::server(server, "127.0.0.1:0".parse()?)?;
        pipe.write_u16(endpoint.local_addr()?.port()).await?;
        pipe.write_u16(der.len().try_into()?).await?;
        pipe.write_all(der.as_ref()).await?;
        let serve = async {
            let (connection, tx, mut rx) = timeout(STARTUP, async {
                let connection = endpoint
                    .accept()
                    .await
                    .context("Missing local app worker controller")?
                    .await?;
                let (tx, mut rx) = connection.accept_bi().await?;
                let mut presented = [0; 32];
                rx.read_exact(&mut presented).await?;
                ensure!(presented == proof, "Unrecognized app worker controller");
                Ok::<_, anyhow::Error>((connection, tx, rx))
            })
            .await??;
            let panel = PanelRef::default();
            let task = timeout(STARTUP, read::<Task>(&mut rx)).await??;
            let keep_on_lock = task.runs_without_input_desktop();
            let run = async { match task {
                Task::Recover => {
                    let complete = tokio::task::block_in_place(crate::app_window_windows::recover_layouts);
                    let mut tx = tx;
                    write(&mut tx, &complete).await?;
                    tx.finish()?;
                    let _ = timeout(Duration::from_secs(2), tx.stopped()).await;
                    Ok(())
                }
                Task::Picker | Task::CatalogPicker => {
                    let mut tx = tx;
                    if matches!(task,Task::CatalogPicker){video::app::picker_catalog(&mut tx).await?;}
                    else{video::app::list_windows(&mut tx).await?;}
                    tx.finish()?;
                    let _ = timeout(Duration::from_secs(2), tx.stopped()).await;
                    Ok(())
                }
                Task::Application => {
                    tokio::task::block_in_place(crate::app_window_windows::recover_layouts);
                    let request = read::<Hello<Settings>>(&mut rx).await?;
                    video::app::host_inner(&connection, &panel, tx, rx, request, true).await
                }
                Task::Assist(machine) => {
                    let allow = confirm(format!("设备 {machine} 请求远程协助。允许对方在本次会话中查看屏幕、控制键鼠和访问剪贴板（文字、图片、已复制的文件）？仅在确认对方身份后同意。")).await;
                    let mut tx = tx;
                    write(&mut tx, &allow).await?;
                    tx.finish()?;
                    let _ = timeout(Duration::from_secs(2), tx.stopped()).await;
                    Ok(())
                }
                task => serve_tools(&connection, &panel, tx, task).await,
            }};
            let result = if keep_on_lock {
                // The service still validates the original login and owns the worker pipe.
                // Trusted background tasks never capture or inject input.
                run.await
            } else {
                tokio::select! {
                    biased;
                    _ = async {
                        while desktop::app_desktop_state() == protocol::app_window::DesktopState::Ready {
                            sleep(Duration::from_millis(100)).await;
                        }
                    } => Ok(()),
                    r = run => r,
                }
            };
            drop(connection);
            let _ = timeout(Duration::from_secs(1), endpoint.wait_idle()).await;
            result
        };
        tokio::select! {
            r = serve => r,
            _ = pipe.read_u8() => Ok(()),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_forward_and_files_allow_only_trusted_background_tasks_when_locked() {
        for task in [Task::Application, Task::Files, Task::Terminal,
            Task::Ports(Default::default(), Some(vec![5900])), Task::Assist("peer".into())] {
            assert!(!task.runs_without_input_desktop());
        }
        assert!(Task::TrustedPorts(Default::default(), None).runs_without_input_desktop());
        assert!(Task::TrustedFiles.runs_without_input_desktop());
    }

    #[test]
    #[ignore = "fixture started by native_catalog_crosses_the_worker_bridge"]
    fn native_worker_fixture() -> Result<()> {
        run(&std::env::var("GDESK_TEST_WORKER_PIPE")?)
    }

    async fn synthetic_worker() -> Result<Worker> { synthetic_worker_with_virtual(false).await }

    async fn synthetic_worker_with_virtual(virtual_output: bool) -> Result<Worker> {
        let name = format!("{PREFIX}{:032x}", rand::random::<u128>());
        let mut pipe = ServerOptions::new()
            .first_pipe_instance(true)
            .reject_remote_clients(true)
            .create(&name)?;
        // A separate normal-user process, using the shipping pipe and app handler.
        use std::os::windows::process::CommandExt;
        let child = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "service::app_worker::tests::native_worker_fixture",
                "--ignored",
                "--nocapture",
            ])
            .env("GDESK_TEST_WORKER_PIPE", &name)
            .envs((!virtual_output).then_some(("GDESK_TEST_NO_VIRTUAL_WINDOW", "1")))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::inherit())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
        use std::os::windows::io::IntoRawHandle;
        let id = child.id();
        let child = Child {
            handle: child.into_raw_handle() as usize,
            id,
            recover_layout: false,
        };
        let (connection, endpoint, proof) = authorize_worker(&mut pipe, id).await?;
        Ok(Worker {
            connection,
            _endpoint: endpoint,
            _pipe: pipe,
            _child: Some(child),
            _permit: WORKERS.acquire().await?,
            proof,
        })
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires an unlocked ordinary Windows user session"]
    async fn native_tools_use_user_worker() -> Result<()> {
        use serde_json::{Value, json};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        for task in [
            Task::Files, Task::TrustedFiles, Task::Terminal, Task::Ports(Default::default(), Some(vec![port])),
            Task::TrustedPorts(crate::port_forward::TcpHostPolicy {
                denied_ports: vec![80], ..Default::default()
            }, None),
        ] {
            let worker = synthetic_worker().await?;
            let (_a, _b, controller, host) = crate::tests::pair().await?;
            let files = matches!(task, Task::Files | Task::TrustedFiles);
            let ports = matches!(task, Task::Ports(..) | Task::TrustedPorts(..));
            let panel = PanelRef::default();
            let viewer = async {
                for _ in 0..if files { 3 } else { 1 } {
                    let (mut tx, mut rx) = controller.open_bi().await?;
                    if files {
                        write(&mut tx, &"FileRoot").await?;
                        tx.finish()?;
                        assert_eq!(read::<String>(&mut rx).await?, "C:\\");
                    } else {
                        tx.write_all(if ports { b"PFV2" } else { b"V" }).await?;
                        write(&mut tx, &json!({"Hello":{"version":2}})).await?;
                        assert!(read::<Value>(&mut rx).await?.get("Welcome").is_some());
                        if ports {
                            write(&mut tx, &json!({"AuthorizeRule":{"rule_id":"test","name":"",
                                "target_host":"127.0.0.1","target_port":80}})).await?;
                            assert!(read::<Value>(&mut rx).await?.get("Denied").is_some());
                            write(&mut tx, &json!({"AuthorizeRule":{"rule_id":"local","name":"",
                                "target_host":"127.0.0.1","target_port":port}})).await?;
                            assert!(read::<Value>(&mut rx).await?.get("Authorized").is_some());
                            let (mut data, mut reply) = controller.open_bi().await?;
                            data.write_all(b"PFD2").await?;
                            write(&mut data, &json!({"rule_id":"local"})).await?;
                            let (mut socket, _) = listener.accept().await?;
                            assert_eq!(read::<String>(&mut reply).await?, "Connected");
                            data.write_all(b"ping").await?;
                            let mut bytes = [0; 4];
                            socket.read_exact(&mut bytes).await?;
                            assert_eq!(&bytes, b"ping");
                            socket.write_all(b"pong").await?;
                            reply.read_exact(&mut bytes).await?;
                            assert_eq!(&bytes, b"pong");
                        }
                    }
                }
                Ok::<_, anyhow::Error>(())
            };
            tokio::select! {
                result = timeout(Duration::from_secs(8), viewer) => result??,
                result = bridge(worker, &host, &panel, task, || true) => anyhow::bail!("worker ended early: {result:?}"),
            }
        }
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires an unlocked interactive Windows test desktop"]
    async fn native_catalog_crosses_the_worker_bridge() -> Result<()> {
        ensure!(
            desktop::app_desktop_state() == protocol::app_window::DesktopState::Ready,
            "test needs the normal desktop"
        );
        let (_a, _b, controller, host) = crate::tests::pair().await?;
        let mut picker = Hello::new(Settings::default());
        picker.window_art = true;
        picker.focus_recovery = true;
        for request in [
            Hello::scan(Settings::default()),
            Hello::open(Settings::default(), "invalid-id".into()),
            Hello::new(Settings::default()),
            picker,
        ] {
            let worker = synthetic_worker().await?;
            let scan = matches!(request.catalog, Some(CatalogRequest::Scan));
            let pick = request.catalog.is_none();
            let with_art = request.window_art;
            let panel = PanelRef::default();
            let viewer = async {
                let (mut tx, mut rx) = controller.open_bi().await?;
                write(&mut tx, &request).await?;
                if !pick { tx.finish()?; }
                if scan {
                    let catalog: protocol::app_window::Catalog = read(&mut rx).await?;
                    assert!(!catalog.apps.is_empty());
                    for app in catalog.apps {
                        assert!(app.validate());
                    }
                } else if pick {
                    let offer: protocol::app_window::Offer = timeout(Duration::from_secs(10), read(&mut rx)).await.with_context(|| format!("picker did not return an offer (with_art={with_art})"))??;
                    assert_eq!(offer.single_app, protocol::app_window::VERSION);
                    assert!(offer.windows.len() <= protocol::app_window::MAX_WINDOWS);
                    eprintln!("native picker returned {} windows", offer.windows.len());
                    tx.finish()?;
                } else {
                    let error: protocol::app_window::CatalogError = read(&mut rx).await?;
                    assert!(error.error.contains("应用标识"));
                }
                Ok::<_, anyhow::Error>(())
            };
            let broker = async {
                let (out, mut incoming) = host.accept_bi().await?;
                let parsed: Hello<Settings> = read(&mut incoming).await?;
                worker.forward(&host, &panel, out, incoming, &parsed, None).await
            };
            timeout(Duration::from_secs(15), async {
                tokio::try_join!(viewer, broker)
            })
            .await??;
        }
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "creates and closes only its own synthetic window; needs an unlocked interactive Windows desktop"]
    async fn native_closed_window_ends_session_through_worker_bridge() -> Result<()> {
        use protocol::app_window::{Offer, Selection};
        ensure!(desktop::app_desktop_state() == protocol::app_window::DesktopState::Ready, "test needs normal Windows desktop");
        let (fixture, target) = crate::app_window_windows::tests::spawn_test_window("blue")?;
        let worker = synthetic_worker().await?;
        let (_a, _b, controller, host) = crate::tests::pair().await?;
        let mut request = Hello::new(Settings::default());
        request.focus_recovery = true;
        let panel = PanelRef::default();
        let viewer = async {
            let (mut input, mut replies) = controller.open_bi().await?;
            write(&mut input, &request).await?;
            let offer: Offer = read(&mut replies).await?;
            let selection = Selection { id: target.id, pid: target.pid };
            assert!(offer.accepts(selection), "synthetic fixture was not offered");
            write(&mut input, &selection).await?;
            let ready: Ready = read(&mut replies).await?;
            assert_eq!(ready.title, target.title);
            assert!(ready.focus_recovery && !ready.virtual_display);
            drop(fixture);
            loop {
                let reply: serde_json::Value = read(&mut replies).await?;
                if end_of_app(&reply) {
                    assert!(replies.read_to_end(0).await?.is_empty());
                    break;
                }
            }
            Ok::<_, anyhow::Error>(())
        };
        let broker = async {
            let (tx, mut rx) = host.accept_bi().await?;
            let hello: Hello<Settings> = read(&mut rx).await?;
            worker.forward(&host, &panel, tx, rx, &hello, None).await
        };
        timeout(Duration::from_secs(15), async { tokio::try_join!(viewer, broker) }).await??;
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires an unlocked Windows desktop with an idle MttVDD"]
    async fn native_worker_cancellation_restores_before_reconnect() -> Result<()> {
        use protocol::app_window::{Offer, Selection, Viewport};
        use crate::app_window_windows::{refresh_root, test_mobile_mode, tests::spawn_test_window};
        let (_fixture, target) = spawn_test_window("layout")?;
        ensure!(test_mobile_mode().is_none(), "MttVDD in use");
        for exit in ["disconnect", "connection lost", "cancel during startup"] {
            let worker = synthetic_worker_with_virtual(true).await?;
            let (_a, _b, controller, host) = crate::tests::pair().await?;
            let mut request = Hello::new(Settings::default());
            request.focus_recovery = true;
            request.viewport = Some(Viewport {
                width: 384, height: 822, width_px: Some(1260),
                height_px: Some(2696), density_dpi: Some(525),
            });
            let panel = PanelRef::default();
            let viewer = async {
                let (mut input, mut replies) = controller.open_bi().await?;
                write(&mut input, &request).await?;
                let offer: Offer = read(&mut replies).await?;
                let selected = Selection { id: target.id, pid: target.pid };
                ensure!(offer.accepts(selected));
                write(&mut input, &selected).await?;
                if exit == "cancel during startup" {
                    while test_mobile_mode().is_none() { sleep(Duration::from_millis(10)).await; }
                } else {
                    let ready: Ready = read(&mut replies).await?;
                    assert!(ready.virtual_display);
                    assert!(!refresh_root(&target).unwrap().same_target(&target));
                }
                if exit == "disconnect" {
                    input.finish()?;
                    while read::<serde_json::Value>(&mut replies).await.is_ok() {}
                } else {
                    controller.close(0u32.into(), b"test disconnect");
                }
                Ok::<_, anyhow::Error>(())
            };
            let broker = async {
                let (tx, mut rx) = host.accept_bi().await?;
                let hello: Hello<Settings> = read(&mut rx).await?;
                let result = worker.forward(&host, &panel, tx, rx, &hello, None).await;
                if exit == "disconnect" { result?; }
                Ok::<_, anyhow::Error>(())
            };
            timeout(Duration::from_secs(15), async { tokio::try_join!(viewer, broker) }).await??;
            timeout(Duration::from_secs(5), async {
                while test_mobile_mode().is_some()
                    || !refresh_root(&target).is_some_and(|w| w.same_target(&target)) {
                    sleep(Duration::from_millis(30)).await;
                }
            }).await.with_context(|| format!("failed to restore after {exit}"))?;
            eprintln!("{exit}: original frame restored and session display gone");
        }
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires a Windows desktop with an idle MttVDD and FFmpeg"]
    async fn native_mobile_rotation_and_close_through_worker_bridge() -> Result<()> {
        use protocol::app_window::{Offer, Selection, Viewport};
        use crate::app_window_windows::test_mobile_mode;
        let (fixture, target) = crate::app_window_windows::tests::spawn_test_window("layout")?;
        let worker = synthetic_worker_with_virtual(true).await?;
        let (_a, _b, controller, host) = crate::tests::pair().await?;
        let phone = |w: u16, h: u16| Viewport {
            width: (u32::from(w) * 160 / 525) as u16,
            height: (u32::from(h) * 160 / 525) as u16,
            width_px: Some(w), height_px: Some(h), density_dpi: Some(525),
        };
        let mut request = Hello::new(Settings::default());
        request.focus_recovery = true;
        request.viewport = Some(phone(1260, 2696));
        let panel = PanelRef::default();
        let viewer = async {
            let (mut input, mut replies) = controller.open_bi().await?;
            write(&mut input, &request).await?;
            let offer: Offer = read(&mut replies).await?;
            let selection = Selection { id: target.id, pid: target.pid };
            assert!(offer.accepts(selection));
            write(&mut input, &selection).await?;
            let ready: Ready = read(&mut replies).await?;
            assert!(ready.viewport_updates && ready.virtual_display);
            let mut previous = 0;
            let mut streams = Vec::new();
            for [width, height] in [[1260, 2696], [2696, 1260], [1260, 2696]] {
                let size = phone(width, height);
                if previous != 0 {
                    write(&mut input, &serde_json::json!({"AppViewport":size})).await?;
                }
                loop {
                    // Hardware encoder fallback can open a stream without a frame.
                    let (mut ack, mut media) = tokio::select! {
                        media = controller.accept_bi() => media?,
                        _ = sleep(Duration::from_secs(8)) => anyhow::bail!("no video for {size:?}"),
                    };
                    let Ok(header) = read::<Settings>(&mut media).await else { continue };
                    let mut magic = [0; 25];
                    if media.read_exact(&mut magic).await.is_err() { continue; }
                    assert_eq!(&magic, b"nut/multimedia container\0");
                    let epoch = header.app_epoch.unwrap();
                    if header.app_viewport != Some([width.into(), height.into(), 525]) {
                        // A late work-area correction can precede the next
                        // viewport request on a different QUIC stream.
                        assert!(epoch > previous);
                        continue;
                    }
                    assert!(epoch > previous);
                    let window = crate::app_window_windows::refresh_root(&target).unwrap();
                    let display = test_mobile_mode().unwrap();
                    let fit = header.fit.unwrap();
                    eprintln!("epoch {epoch}: display {display:?}, window {}x{}, encode {}x{}, dpi {:?}",
                        window.width, window.height, fit.width, fit.height, header.app_dpi);
                    assert_eq!(display[0] > display[1], width > height);
                    assert_eq!(header.source_size, Some([window.width, window.height]));
                    assert_eq!(fit.width > fit.height, width > height);
                    crate::app_window_windows::tests::assert_fills_work_area(&window, size)?;
                    ack.write_u8(1).await?;
                    streams.push((ack, media));
                    previous = epoch;
                    break;
                }
            }
            drop(fixture);
            loop {
                let reply: serde_json::Value = read(&mut replies).await?;
                if end_of_app(&reply) { break; }
            }
            assert_eq!(test_mobile_mode(), None);
            Ok::<_, anyhow::Error>(())
        };
        let broker = async {
            let (tx, mut rx) = host.accept_bi().await?;
            let hello: Hello<Settings> = read(&mut rx).await?;
            worker.forward(&host, &panel, tx, rx, &hello, None).await
        };
        timeout(Duration::from_secs(30), async { tokio::try_join!(viewer, broker) }).await??;
        Ok(())
    }

    #[tokio::test]
    async fn rotation_propagates_video_reset_instead_of_fin() -> Result<()> {
        let (_a, _b, controller, host) = crate::tests::pair().await?;
        let (_c, _d, broker, worker) = crate::tests::pair().await?;
        let (mut media, _ack) = worker.open_bi().await?;
        media.write_all(b"old").await?;
        let (_reply, local) = broker.accept_bi().await?;
        let (remote, _feedback) = host.open_bi().await?;
        let viewer = async {
            let (_ack, mut video) = controller.accept_bi().await?;
            let mut prefix = [0; 3];
            video.read_exact(&mut prefix).await?;
            media.reset(0u32.into())?;
            assert!(matches!(video.read(&mut prefix).await, Err(quinn::ReadError::Reset(_))));
            Ok::<_, anyhow::Error>(())
        };
        let (sent, received) = timeout(Duration::from_secs(3), async {
            tokio::join!(relay_video(local, remote), viewer)
        }).await?;
        assert!(sent.is_err());
        received
    }

    #[tokio::test]
    async fn media_and_input_share_existing_controller_connection() -> Result<()> {
        let (_a, _b, controller, host) = crate::tests::pair().await?;
        let (endpoint, _local, broker_side, worker_side) = crate::tests::pair().await?;
        let pipe = ServerOptions::new()
            .first_pipe_instance(true)
            .create(format!("{PREFIX}{:032x}", rand::random::<u128>()))?;
        let proof = [42; 32];
        let worker = Worker {
            connection: broker_side,
            _endpoint: endpoint,
            _pipe: pipe,
            _child: None,
            _permit: WORKERS.acquire().await?,
            proof,
        };
        let request = Hello::new(Settings::default());
        let panel = PanelRef::default();
        let viewer = async {
            let (mut send, mut control) = controller.open_bi().await?;
            write(&mut send, &request).await?;
            let reply: Ready = read(&mut control).await?;
            assert_eq!(reply.title, "Scoped test");
            let (mut ack, mut video) = controller.accept_bi().await?;
            let mode: Settings = read(&mut video).await?;
            assert!(mode.app_media);
            let mut frame = [0; 11];
            video.read_exact(&mut frame).await?;
            assert_eq!(&frame, b"video frame");
            ack.write_all(b"ack").await?;
            write(&mut send, &serde_json::json!({"input":"event"})).await?;
            let stopped: serde_json::Value = read(&mut control).await?;
            assert!(end_of_app(&stopped));
            assert!(control.read_to_end(0).await?.is_empty());
            Ok::<_, anyhow::Error>(())
        };
        let bridge = async {
            let (send, mut receive) = host.accept_bi().await?;
            let request: Hello<Settings> = read(&mut receive).await?;
            worker.forward(&host, &panel, send, receive, &request, None).await
        };
        let helper = async {
            let (mut control, mut events) = worker_side.accept_bi().await?;
            let mut supplied = [0; 32];
            events.read_exact(&mut supplied).await?;
            assert_eq!(supplied, proof);
            assert!(matches!(read::<Task>(&mut events).await?, Task::Application));
            assert!(read::<Hello<Settings>>(&mut events).await?.supported());
            write(
                &mut control,
                &Ready {
                    hot_switch: false, catalog_switch: false, single_app: protocol::app_window::VERSION,
                    title: "Scoped test".into(),
                    interactive: true,
                    text_input: true,
                    focus_recovery: true,
                    viewport_updates: false, live_mode: false, audio_playback: false, virtual_display: false,
                },
            )
            .await?;
            let (mut media, mut ack) = worker_side.open_bi().await?;
            write(
                &mut media,
                &Settings {
                    app_media: true,
                    ..Settings::default()
                },
            )
            .await?;
            media.write_all(b"video frame").await?;
            assert_eq!(
                read::<serde_json::Value>(&mut events).await?,
                serde_json::json!({"input":"event"})
            );
            let mut acknowledged = [0; 3];
            ack.read_exact(&mut acknowledged).await?;
            assert_eq!(&acknowledged, b"ack");
            write(&mut control, &serde_json::json!({"AppEnded":true})).await?;
            // The worker must receive EOS on its terminal control stream
            // even if the worker has not itself sent a FIN yet.
            let _ = timeout(Duration::from_secs(1), control.stopped()).await;
            Ok::<_, anyhow::Error>(())
        };
        timeout(Duration::from_secs(5), async {
            tokio::try_join!(viewer, bridge, helper)
        })
        .await??;
        Ok(())
    }

    #[test]
    fn owner_and_pipe_inputs_cannot_escape_installation_boundaries() {
        assert!(valid_sid("S-1-5-21-123-456-789-1001"));
        for invalid in ["S-1-5-18", "S-1-5-21-1)(A;;GA;;;WD", "S-1-5-21--1"] {
            assert!(!valid_sid(invalid));
        }
        assert!(pipe_name(&format!("{PREFIX}{:032x}", 1)));
        assert!(!pipe_name(
            r"\\remote\pipe\GDesk-Scoped-00000000000000000000000000000000"
        ));
    }
}

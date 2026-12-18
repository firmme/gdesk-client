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
static WORKERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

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
    let process = Handle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) });
    if process.0.is_null() {
        return false;
    }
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

pub(crate) fn configured() -> bool {
    configuration().is_ok()
}

fn active_user(expected: &str) -> Result<Handle> {
    use protocol::app_window::DesktopState::Ready;
    ensure!(desktop::app_desktop_state() == Ready, "请先解锁 Windows");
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

pub(crate) fn unlocked_owner() -> bool {
    configuration().is_ok_and(|(sid, _)| active_user(&sid).is_ok())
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
}
impl Drop for Child {
    fn drop(&mut self) {
        let handle = self.handle;
        // Give the worker time to release held input after the control pipe closes.
        std::thread::spawn(move || unsafe {
            let handle = handle as HANDLE;
            if WaitForSingleObject(handle, 1500) == WAIT_TIMEOUT {
                let _ = TerminateProcess(handle, 1);
            }
            CloseHandle(handle);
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
    let permit = WORKERS
        .try_acquire()
        .context("正在打开其他远程应用，请稍后再试")?;
    let (sid, exe) = configuration()?;
    let name = format!("{PREFIX}{:032x}", rand::random::<u128>());
    let (mut pipe, child) = {
        let token = active_user(&sid)?;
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
        (pipe, spawn(&token, &exe, &name)?)
    };
    let (connection, endpoint, proof) = authorize_worker(&mut pipe, child.id).await?;
    Ok(Worker {
        connection,
        _endpoint: endpoint,
        _pipe: pipe,
        _child: Some(child),
        _permit: permit,
        proof,
    })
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
        endpoint.set_default_client_config(quinn::ClientConfig::with_root_certificates(Arc::new(
            trust,
        ))?);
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

impl Worker {
    pub(crate) async fn forward(
        self,
        remote: &Connection,
        panel: &PanelRef,
        mut send: SendStream,
        receive: RecvStream,
        request: &Hello<Settings>,
        handoff_log: Option<&crate::Shared>,
    ) -> Result<()> {
        let (mut out, mut incoming) = self.connection.open_bi().await.context("远程应用：打开本地应用进程连接失败")?;
        out.write_all(&self.proof).await.context("远程应用：本地应用进程握手发送失败")?;
        write(&mut out, request).await.context("远程应用：向本地应用进程转交请求失败")?;
        // Preserve the host's original notification timing: opening a session
        // does not wait for its first encoded frame.
        let first: serde_json::Value = match timeout(Duration::from_secs(25), read(&mut incoming)).await {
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
                                result = relay(local_video, video) => result,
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
            }
            output.finish()?;
            let _ = timeout(Duration::from_secs(2), output.stopped()).await;
            Ok::<_, anyhow::Error>(())
        };
        let input = relay(receive, out);
        tokio::pin!(input, replies, media);
        let mut input_done = false;
        loop {
            tokio::select! {
                result = &mut replies => return result,
                result = &mut input, if !input_done => { result?; input_done = true; },
                result = &mut media => return result,
            }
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
            let request = read::<Hello<Settings>>(&mut rx).await?;
            let panel = PanelRef::default();
            let result = video::app::host_inner(&connection, &panel, tx, rx, request, true).await;
            endpoint.wait_idle().await;
            result
        };
        tokio::select! {
            r = serve => r,
            _ = pipe.read_u8() => Ok(()),
            _ = async {
                while desktop::app_desktop_state() == protocol::app_window::DesktopState::Ready {
                    sleep(Duration::from_millis(100)).await;
                }
            } => Ok(()),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "fixture started by native_catalog_crosses_the_worker_bridge"]
    fn native_worker_fixture() -> Result<()> {
        run(&std::env::var("GDESK_TEST_WORKER_PIPE")?)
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
            };
            let (connection, endpoint, proof) = authorize_worker(&mut pipe, id).await?;
            let worker = Worker {
                connection,
                _endpoint: endpoint,
                _pipe: pipe,
                _child: Some(child),
                _permit: WORKERS.acquire().await?,
                proof,
            };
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
            let stopped: String = read(&mut control).await?;
            assert_eq!(stopped, "done");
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
            assert!(read::<Hello<Settings>>(&mut events).await?.supported());
            write(
                &mut control,
                &Ready {
                    single_app: protocol::app_window::VERSION,
                    title: "Scoped test".into(),
                    interactive: true,
                    text_input: true,
                    focus_recovery: true,
                    viewport_updates: false, virtual_display: false,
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
            write(&mut control, &"done".to_owned()).await?;
            control.finish()?;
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

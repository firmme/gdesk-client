//! TCP forward port mapping v2 (local listener -> policy-checked remote target, presets, telemetry, and clean teardown).
use crate::{
    Shared, admin, identity, net, preferences, service,
    tools::{self, Action, PanelRef},
};
use anyhow::{Result, anyhow, bail, ensure};
use protocol::Kind;
use quinn::{Connection, RecvStream, SendStream};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    io::ErrorKind,
    net::{IpAddr, Ipv4Addr},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::mpsc,
    time::timeout,
};

pub const PF_PROTOCOL_VERSION: u16 = 2;
const MAGIC_CONTROL: &[u8; 4] = b"PFV2";
const MAGIC_DATA: &[u8; 4] = b"PFD2";
const MAX_CONNS_PER_RULE: usize = 128;
const REMOTE_CONNECT_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ListenScope {
    #[default]
    Loopback,
    AllInterfaces,
}

impl ListenScope {
    pub fn address(self) -> Ipv4Addr {
        match self {
            Self::Loopback => Ipv4Addr::LOCALHOST,
            Self::AllInterfaces => Ipv4Addr::UNSPECIFIED,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortPreset {
    pub id: String,
    pub name: String,
    /// Local listen port (`0` = auto-assign an available port).
    pub local_port: u16,
    #[serde(default)]
    pub listen_scope: ListenScope,
    /// Target host reachable from the controlled device (default `"127.0.0.1"`).
    pub remote_host: String,
    pub remote_port: u16,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PresetStore {
    pub peers: HashMap<String, Vec<PortPreset>>,
}

impl PresetStore {
    pub fn load() -> Self {
        std::fs::read(identity::home().join("port_presets.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        preferences::save("port_presets.json", self)
    }

    pub fn for_peer(&self, peer: &str) -> Vec<PortPreset> {
        self.peers.get(peer).cloned().unwrap_or_default()
    }

    pub fn set_for_peer(&mut self, peer: &str, presets: Vec<PortPreset>) {
        self.peers.insert(peer.to_owned(), presets);
    }
}

/// Host-side TCP forwarding access policy (loaded from `tcp_policy.json` if present).
/// Default policy strictly allows loopback targets (`127.0.0.1`, `localhost`, `::1`) only.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TcpHostPolicy {
    pub allow_lan: bool,
    pub allowed_hosts: Vec<String>,
    pub allowed_ports: Vec<u16>,
    pub denied_ports: Vec<u16>,
}

impl TcpHostPolicy {
    pub fn load() -> Self {
        std::fs::read(identity::home().join("tcp_policy.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn summary(&self) -> String {
        if self.allow_lan {
            "被控端策略：允许本机回环与局域网目标".into()
        } else if !self.allowed_hosts.is_empty() {
            format!(
                "被控端策略：允许本机回环及白名单主机（{} 项）",
                self.allowed_hosts.len()
            )
        } else {
            "被控端策略：仅允许访问被控端本机回环目标 (127.0.0.1 / localhost)".into()
        }
    }

    pub fn check_target(&self, host: &str, port: u16) -> Result<()> {
        ensure!(port > 0, "目标端口无效（须为 1–65535）");
        let h = host.trim();
        ensure!(
            !h.is_empty()
                && h.len() <= 253
                && !h.chars().any(|c| c.is_whitespace() || c.is_control()),
            "目标主机地址格式无效"
        );
        if self.denied_ports.contains(&port) {
            bail!("目标端口 {port} 已被被控端策略禁止");
        }
        if !self.allowed_ports.is_empty() && !self.allowed_ports.contains(&port) {
            bail!("目标端口 {port} 不在被控端允许的端口白名单内");
        }
        let is_loopback = h.eq_ignore_ascii_case("localhost")
            || h.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback());
        if is_loopback {
            return Ok(());
        }
        if self
            .allowed_hosts
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(h))
        {
            return Ok(());
        }
        if self.allow_lan
            && let Ok(IpAddr::V4(v4)) = h.parse::<IpAddr>()
            && v4.is_private()
        {
            return Ok(());
        }
        bail!("被控端访问策略拒绝目标 {h}:{port}（默认仅允许访问被控端本机回环地址）")
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
enum ControlReq {
    Hello {
        version: u16,
    },
    AuthorizeRule {
        rule_id: String,
        name: String,
        target_host: String,
        target_port: u16,
    },
    RevokeRule {
        rule_id: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
enum ControlResp {
    Welcome {
        version: u16,
        platform: String,
        policy_summary: String,
    },
    Authorized {
        rule_id: String,
    },
    Denied {
        rule_id: String,
        reason: String,
    },
    Revoked {
        rule_id: String,
    },
    Error(String),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct DataConnectReq {
    rule_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum DataConnectResp {
    Connected,
    ConnectionRefused(String),
    Timeout(String),
    PolicyDenied(String),
    OtherError(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ErrorKindTag {
    LocalPortInUse,
    RemoteRefused,
    RemoteTimeout,
    PolicyDenied,
    Disconnected,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForwardError {
    pub kind: ErrorKindTag,
    pub message: String,
}

impl ForwardError {
    pub fn label(&self) -> &'static str {
        match self.kind {
            ErrorKindTag::LocalPortInUse => "本地端口占用",
            ErrorKindTag::RemoteRefused => "远端拒绝连接",
            ErrorKindTag::RemoteTimeout => "连接超时",
            ErrorKindTag::PolicyDenied => "策略或授权拒绝",
            ErrorKindTag::Disconnected => "连接已断开",
            ErrorKindTag::Other => "转发错误",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuleStatus {
    Stopped,
    Authorizing,
    Running { effective_port: u16 },
    Error(ForwardError),
    Disconnected(String),
}

pub struct RuleMetrics {
    pub active_conns: AtomicU64,
    pub total_conns: AtomicU64,
    pub bytes_tx: AtomicU64,
    pub bytes_rx: AtomicU64,
}

impl Default for RuleMetrics {
    fn default() -> Self {
        Self {
            active_conns: AtomicU64::new(0),
            total_conns: AtomicU64::new(0),
            bytes_tx: AtomicU64::new(0),
            bytes_rx: AtomicU64::new(0),
        }
    }
}

#[derive(Clone)]
pub struct RuleRuntime {
    pub preset: PortPreset,
    pub status: RuleStatus,
    pub last_conn_error: Option<ForwardError>,
    pub metrics: Arc<RuleMetrics>,
}

impl RuleRuntime {
    pub fn new(preset: PortPreset) -> Self {
        Self {
            preset,
            status: RuleStatus::Stopped,
            last_conn_error: None,
            metrics: Arc::new(RuleMetrics::default()),
        }
    }
}

pub enum PortCmd {
    StartRule { rule_id: String },
    StopRule { rule_id: String },
    UpsertPreset(PortPreset),
    DeletePreset { rule_id: String },
}

#[derive(Default)]
pub struct PortSessionState {
    pub peer_id: String,
    pub ready: bool,
    pub incompatible: Option<String>,
    pub disconnected: Option<String>,
    pub remote_platform: String,
    pub policy_summary: String,
    pub rules: Vec<RuleRuntime>,
    pub cmd_tx: Option<mpsc::UnboundedSender<PortCmd>>,
}

impl PortSessionState {
    pub(crate) fn has_running_rules(&self) -> bool {
        self.disconnected.is_none()
            && self.rules.iter().any(|r| matches!(r.status, RuleStatus::Running { .. }))
    }
}

async fn forward_counted(
    stream: TcpStream,
    mut tx: SendStream,
    mut rx: RecvStream,
    metrics: Option<Arc<RuleMetrics>>,
) -> Result<()> {
    let (mut tcp_r, mut tcp_w) = stream.into_split();
    let m1 = metrics.clone();
    let m2 = metrics;
    tokio::try_join!(
        async move {
            let mut buf = vec![0u8; 32 * 1024];
            loop {
                let n = tcp_r.read(&mut buf).await?;
                if n == 0 {
                    break;
                }
                tx.write_all(&buf[..n]).await?;
                if let Some(m) = &m1 {
                    m.bytes_tx.fetch_add(n as u64, Ordering::Relaxed);
                }
            }
            tx.finish()?;
            Ok::<_, anyhow::Error>(())
        },
        async move {
            let mut buf = vec![0u8; 32 * 1024];
            loop {
                let Some(n) = rx.read(&mut buf).await? else {
                    break;
                };
                if n == 0 {
                    break;
                }
                tcp_w.write_all(&buf[..n]).await?;
                if let Some(m) = &m2 {
                    m.bytes_rx.fetch_add(n as u64, Ordering::Relaxed);
                }
            }
            tcp_w.shutdown().await?;
            Ok(())
        }
    )?;
    Ok(())
}

// ---------- Host side (v2 + legacy fallback for old tests/clients) ----------

pub(crate) fn trusted_tool_peer(model: &crate::Model, request: &net::Request) -> bool {
    matches!(request.kind, Kind::Tcp | Kind::Files)
        && !request.caller
        && model.online
        && model.account_ready
        && model.user.is_some()
        && !model.revoked
        && model.self_permissions.allows(request.kind)
        && model.cancellations.contains_key(&request.sid)
        && model.peers.iter().any(|device| device.online && device.id == request.peer)
}

pub async fn run_host(
    r: &net::Request,
    c: &Connection,
    p: &PanelRef,
    state: &Shared,
) -> Result<()> {
    ensure!(!service::is_host(), "端口映射必须在用户会话中运行");
    run_host_with_policy(
        r,
        c,
        p,
        state,
        TcpHostPolicy::load(),
        REMOTE_CONNECT_TIMEOUT,
    )
    .await
}

pub(crate) async fn run_host_with_policy(
    r: &net::Request,
    c: &Connection,
    p: &PanelRef,
    state: &Shared,
    policy: TcpHostPolicy,
    connect_timeout: Duration,
) -> Result<()> {
    // Distinguish Port Forward v2 (opens bi-stream with "PFV2") from legacy (opens uni-stream with u16).
    let first = tokio::select! {
        biased;
        reason = c.closed() => return Err(reason.into()),
        bi = c.accept_bi() => FirstStream::Bi(bi?),
        uni = c.accept_uni() => FirstStream::Uni(uni?),
    };

    match first {
        FirstStream::Uni(uni) => serve_legacy_tcp_host(uni, r, c, p, state).await,
        FirstStream::Bi((s, mut b)) => {
            let mut magic = [0u8; 4];
            b.read_exact(&mut magic).await?;
            ensure!(&magic == MAGIC_CONTROL, "未知端口映射协议魔数");
            serve_v2_host(s, b, c, p, PortAccess::Interactive(state, r), policy, connect_timeout).await
        }
    }
}

enum FirstStream {
    Bi((SendStream, RecvStream)),
    Uni(RecvStream),
}

async fn serve_legacy_tcp_host(
    mut first_uni: RecvStream,
    r: &net::Request,
    c: &Connection,
    p: &PanelRef,
    state: &Shared,
) -> Result<()> {
    let mut jobs = tokio::task::JoinSet::new();
    let allowed = timeout(Duration::from_secs(120), first_uni.read_u16()).await??;
    ensure!(allowed > 0);
    if service::is_host() {
        ensure!(
            tools::rules()
                .get(&r.peer)
                .is_some_and(|ports| ports.contains(&allowed)),
            "端口未获授权"
        );
    } else {
        let _guard = admin::DESKTOP
            .try_lock()
            .map_err(|_| anyhow!("正在使用本机"))?;
        admin::authorize_port(state, &r.peer, Kind::Tcp, c, Some(allowed)).await?;
    }
    let mut reply = c.open_uni().await?;
    reply.write_u16(allowed).await?;
    reply.finish()?;
    crate::audit::opened(p).await;
    loop {
        let (tx, mut rx) = c.accept_bi().await?;
        while jobs.try_join_next().is_some() {}
        if jobs.len() >= MAX_CONNS_PER_RULE {
            continue;
        }
        jobs.spawn(async move {
            let port = timeout(Duration::from_secs(5), rx.read_u16()).await??;
            ensure!(port == allowed);
            let stream = TcpStream::connect(("127.0.0.1", port)).await?;
            tools::forward(stream, tx, rx).await
        });
    }
}

enum PortAccess<'a> {
    Interactive(&'a Shared, &'a net::Request),
    #[cfg(windows)]
    Worker { ports: Option<Vec<u16>>, trusted: bool },
}

#[cfg(windows)]
pub(crate) async fn worker_host(c: &Connection, p: &PanelRef, policy: TcpHostPolicy, ports: Option<Vec<u16>>, trusted: bool) -> Result<()> {
    let (s, mut b) = c.accept_bi().await?;
    let mut magic = [0; 4];
    b.read_exact(&mut magic).await?;
    ensure!(&magic == MAGIC_CONTROL, "未知端口映射协议");
    serve_v2_host(s, b, c, p, PortAccess::Worker { ports, trusted }, policy, REMOTE_CONNECT_TIMEOUT).await
}

async fn serve_v2_host(
    mut ctrl_s: SendStream,
    mut ctrl_b: RecvStream,
    c: &Connection,
    p: &PanelRef,
    access: PortAccess<'_>,
    policy: TcpHostPolicy,
    connect_timeout: Duration,
) -> Result<()> {
    use crate::operation_log::{Detail, record};
    let log = p.lock().unwrap().log_context.clone();
    // First message must be Hello
    let hello: ControlReq = tools::read(&mut ctrl_b).await?;
    match hello {
        ControlReq::Hello { version } if version == PF_PROTOCOL_VERSION => {
            tools::write(
                &mut ctrl_s,
                &ControlResp::Welcome {
                    version: PF_PROTOCOL_VERSION,
                    platform: crate::files::local_platform().into(),
                    policy_summary: policy.summary(),
                },
            )
            .await?;
        }
        ControlReq::Hello { version } => {
            tools::write(
                &mut ctrl_s,
                &ControlResp::Error(format!(
                    "端口映射协议版本不兼容（本端 v{PF_PROTOCOL_VERSION}，对端 v{version}）"
                )),
            )
            .await?;
            ctrl_s.finish()?;
            return Ok(());
        }
        _ => {
            tools::write(&mut ctrl_s, &ControlResp::Error("无效的握手消息".into())).await?;
            ctrl_s.finish()?;
            return Ok(());
        }
    }

    let authorized: Arc<Mutex<HashMap<String, (String, u16)>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let mut data_jobs = tokio::task::JoinSet::new();

    // Run control-stream authorization concurrently with data-stream accept_bi so a
    // 60s user confirmation prompt never starves already-authorized port mappings.
    let auth_ctrl = authorized.clone();
    let control_loop = async {
        while let Ok(req) = tools::read::<ControlReq>(&mut ctrl_b).await {
            match req {
                ControlReq::AuthorizeRule {
                    rule_id,
                    name,
                    target_host,
                    target_port,
                } => {
                    let detail = Detail { remote_port: Some(target_port), ..Detail::default() };
                    let policy_check = policy.check_target(&target_host, target_port);
                    if let Err(e) = policy_check {
                        record(log.as_ref(), "authorize", "denied", detail);
                        let _ = tools::write(
                            &mut ctrl_s,
                            &ControlResp::Denied {
                                rule_id,
                                reason: e.to_string(),
                            },
                        )
                        .await;
                        continue;
                    }
                    match &access {
                        #[cfg(windows)]
                        PortAccess::Worker { ports, trusted } => {
                            let allowed = match ports {
                                Some(ports) => ports.contains(&target_port),
                                None if *trusted => true,
                                None => {
                                    crate::service::app_worker::confirm(format!(
                                        "允许同账号设备在本次连接中访问 {target_host}:{target_port}？"
                                    ))
                                    .await
                                }
                            };
                            if !allowed {
                                record(log.as_ref(), "authorize", "denied", detail);
                                tools::write(
                                    &mut ctrl_s,
                                    &ControlResp::Denied {
                                        rule_id,
                                        reason: format!("未授权目标端口 {target_port}"),
                                    },
                                )
                                .await?;
                                continue;
                            }
                        }
                        PortAccess::Interactive(state, request) => {
                            let trusted = trusted_tool_peer(&state.lock().unwrap(), request);
                            if !trusted {
                                let label = if name.trim().is_empty() {
                                    format!("{target_host}:{target_port}")
                                } else {
                                    format!("{target_host}:{target_port}（{name}）")
                                };
                                let lock = admin::DESKTOP.try_lock();
                                let auth_res = match lock {
                                    Ok(_guard) => {
                                        admin::authorize_port_target(
                                            state,
                                            &request.peer,
                                            Kind::Tcp,
                                            c,
                                            Some(target_port),
                                            Some(label),
                                        )
                                        .await
                                    }
                                    Err(_) => Err(anyhow!("目标设备当前正忙，无法确认端口映射")),
                                };
                                if let Err(e) = auth_res {
                                    record(log.as_ref(), "authorize", "denied", detail);
                                    let _ = tools::write(
                                        &mut ctrl_s,
                                        &ControlResp::Denied {
                                            rule_id,
                                            reason: e.to_string(),
                                        },
                                    )
                                    .await;
                                    continue;
                                }
                            }
                        }
                    }
                    let entry = (target_host, target_port);
                    let previous = auth_ctrl
                        .lock()
                        .unwrap()
                        .insert(rule_id.clone(), entry.clone());
                    crate::audit::opened(p).await;
                    tools::write(&mut ctrl_s, &ControlResp::Authorized { rule_id }).await?;
                    if previous.as_ref() != Some(&entry) {
                        record(log.as_ref(), "authorize", "success", detail);
                        crate::port_notice::opened(&entry.0, entry.1);
                    }
                }
                ControlReq::RevokeRule { rule_id } => {
                    let removed = auth_ctrl.lock().unwrap().remove(&rule_id);
                    if let Some((_, port)) = removed {
                        record(log.as_ref(), "revoke", "success", Detail { remote_port: Some(port), ..Detail::default() });
                    }
                    tools::write(&mut ctrl_s, &ControlResp::Revoked { rule_id }).await?;
                }
                ControlReq::Hello { .. } => {}
            }
        }
        Ok::<(), anyhow::Error>(())
    };

    let data_loop = async {
        loop {
            let (mut tx, mut rx) = c.accept_bi().await?;
            while data_jobs.try_join_next().is_some() {}
            if data_jobs.len() >= MAX_CONNS_PER_RULE * 4 {
                let _ = tx.reset(1u32.into());
                continue;
            }
            let auth_map = authorized.clone();
            data_jobs.spawn(async move {
                let mut magic = [0u8; 4];
                if rx.read_exact(&mut magic).await.is_err() || &magic != MAGIC_DATA {
                    return;
                }
                let Ok(req) = tools::read::<DataConnectReq>(&mut rx).await else {
                    return;
                };
                let target = auth_map.lock().unwrap().get(&req.rule_id).cloned();
                let Some((host, port)) = target else {
                    let _ = tools::write(
                        &mut tx,
                        &DataConnectResp::PolicyDenied("映射规则未授权或已停止".into()),
                    )
                    .await;
                    let _ = tx.finish();
                    return;
                };
                let dial = timeout(connect_timeout, TcpStream::connect((host.as_str(), port))).await;
                match dial {
                    Ok(Ok(stream)) => {
                        if tools::write(&mut tx, &DataConnectResp::Connected)
                            .await
                            .is_err()
                        {
                            return;
                        }
                        let _ = forward_counted(stream, tx, rx, None).await;
                    }
                    Ok(Err(e)) if e.kind() == ErrorKind::ConnectionRefused => {
                        let _ = tools::write(
                            &mut tx,
                            &DataConnectResp::ConnectionRefused(format!(
                                "远端目标 {host}:{port} 拒绝连接（目标服务未启动或未监听）"
                            )),
                        )
                        .await;
                        let _ = tx.finish();
                    }
                    Ok(Err(e)) if e.kind() == ErrorKind::TimedOut => {
                        let _ = tools::write(
                            &mut tx,
                            &DataConnectResp::Timeout(format!("连接远端目标 {host}:{port} 超时")),
                        )
                        .await;
                        let _ = tx.finish();
                    }
                    Err(_) => {
                        let _ = tools::write(
                            &mut tx,
                            &DataConnectResp::Timeout(format!(
                                "连接远端目标 {host}:{port} 超时（{} 秒）",
                                connect_timeout.as_secs()
                            )),
                        )
                        .await;
                        let _ = tx.finish();
                    }
                    Ok(Err(e)) => {
                        let _ = tools::write(
                            &mut tx,
                            &DataConnectResp::OtherError(format!(
                                "连接远端目标 {host}:{port} 失败：{e}"
                            )),
                        )
                        .await;
                        let _ = tx.finish();
                    }
                }
            });
        }
    };

    let res: Result<()> = tokio::select! {
        biased;
        reason = c.closed() => Err(reason.into()),
        r = control_loop => r,
        r = data_loop => r,
    };

    data_jobs.abort_all();
    while data_jobs.join_next().await.is_some() {}
    res
}

// ---------- Controller side (loopback-only listener manager, presets, telemetry, clean port release) ----------

pub async fn run_controller(
    r: &net::Request,
    c: &Connection,
    p: &PanelRef,
    legacy_rx: &mut mpsc::Receiver<Action>,
) -> Result<()> {
    let presets = PresetStore::load().for_peer(&r.peer);
    run_controller_with_presets(r, c, p, legacy_rx, presets, true).await
}

pub(crate) async fn run_controller_with_presets(
    r: &net::Request,
    c: &Connection,
    p: &PanelRef,
    legacy_rx: &mut mpsc::Receiver<Action>,
    initial_presets: Vec<PortPreset>,
    persist_presets: bool,
) -> Result<()> {
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<PortCmd>();
    let state = Arc::new(Mutex::new(PortSessionState {
        peer_id: r.peer.clone(),
        rules: initial_presets.into_iter().map(RuleRuntime::new).collect(),
        cmd_tx: Some(cmd_tx.clone()),
        ..Default::default()
    }));
    p.lock().unwrap().ports = Some(state.clone());

    // Open persistent control bi-stream and perform v2 handshake.
    let handshake: Result<(SendStream, RecvStream, String, String)> =
        timeout(Duration::from_secs(5), async {
            let (mut s, mut b) = c.open_bi().await?;
            s.write_all(MAGIC_CONTROL).await?;
            tools::write(
                &mut s,
                &ControlReq::Hello {
                    version: PF_PROTOCOL_VERSION,
                },
            )
            .await?;
            match tools::read::<ControlResp>(&mut b).await? {
                ControlResp::Welcome {
                    version,
                    platform,
                    policy_summary,
                } if version == PF_PROTOCOL_VERSION => Ok((s, b, platform, policy_summary)),
                ControlResp::Error(msg) => bail!("{msg}"),
                _ => bail!("协议响应无效"),
            }
        })
        .await
        .map_err(|_| anyhow!("对端未响应新版端口映射握手"))?;

    let (mut ctrl_s, mut ctrl_b) = match handshake {
        Ok((s, b, platform, policy_summary)) => {
            let mut st = state.lock().unwrap();
            st.ready = true;
            st.remote_platform = platform;
            st.policy_summary = policy_summary;
            (s, b)
        }
        Err(e) => {
            state.lock().unwrap().incompatible = Some(format!(
                "对端客户端版本较旧或不兼容，不支持新版端口映射协议（v{PF_PROTOCOL_VERSION}）：{e}。请升级对端 GDesk。"
            ));
            // Do not silently degrade! Wait until session closes.
            let _ = c.closed().await;
            return Ok(());
        }
    };

    // Dedicated cancel-safe control response reader so per-command timeouts never
    // corrupt framing on ctrl_b and stale Revoked frames cannot desync StartRule.
    let (resp_tx, mut resp_rx) = mpsc::unbounded_channel::<ControlResp>();
    let reader_task = tokio::spawn(async move {
        while let Ok(resp) = tools::read::<ControlResp>(&mut ctrl_b).await {
            if resp_tx.send(resp).is_err() {
                break;
            }
        }
    });

    async fn wait_for_rule_resp(
        resp_rx: &mut mpsc::UnboundedReceiver<ControlResp>,
        rule_id: &str,
        dur: Duration,
    ) -> std::result::Result<Option<ControlResp>, tokio::time::error::Elapsed> {
        timeout(dur, async {
            while let Some(resp) = resp_rx.recv().await {
                let matches_rule = match &resp {
                    ControlResp::Authorized { rule_id: id }
                    | ControlResp::Denied { rule_id: id, .. }
                    | ControlResp::Revoked { rule_id: id } => id == rule_id,
                    ControlResp::Error(_) => true,
                    ControlResp::Welcome { .. } => false,
                };
                if matches_rule {
                    return Some(resp);
                }
            }
            None
        })
        .await
    }

    let mut listeners: HashMap<String, tokio::task::JoinHandle<()>> = HashMap::new();

    let res: Result<()> = loop {
        tokio::select! {
            biased;
            reason = c.closed() => break Err(reason.into()),
            legacy = legacy_rx.recv() => {
                if legacy.is_none() {
                    break Ok(());
                }
            }
            cmd = cmd_rx.recv() => {
                let Some(cmd) = cmd else { break Ok(()) };
                match cmd {
                    PortCmd::UpsertPreset(preset) => {
                        let mut st = state.lock().unwrap();
                        if let Some(existing) = st.rules.iter_mut().find(|x| x.preset.id == preset.id) {
                            if !matches!(existing.status, RuleStatus::Running { .. } | RuleStatus::Authorizing) {
                                existing.preset = preset;
                                existing.status = RuleStatus::Stopped;
                                existing.last_conn_error = None;
                            }
                        } else {
                            st.rules.push(RuleRuntime::new(preset));
                        }
                        if persist_presets {
                            let all: Vec<_> = st.rules.iter().map(|x| x.preset.clone()).collect();
                            let peer = st.peer_id.clone();
                            drop(st);
                            let mut store = PresetStore::load();
                            store.set_for_peer(&peer, all);
                            let _ = store.save();
                        }
                    }
                    PortCmd::DeletePreset { rule_id } => {
                        let detail = state.lock().unwrap().rules.iter().find(|r| r.preset.id == rule_id)
                            .map(|r| crate::operation_log::Detail { local_port: Some(r.preset.local_port), remote_port: Some(r.preset.remote_port), ..Default::default() });
                        let log = p.lock().unwrap().log_context.clone();
                        if let Some(detail) = detail {
                            crate::operation_log::record(log.as_ref(), "delete_rule", "requested", detail);
                        }
                        if let Some(handle) = listeners.remove(&rule_id) {
                            handle.abort();
                            let _ = tools::write(&mut ctrl_s, &ControlReq::RevokeRule { rule_id: rule_id.clone() }).await;
                            let _ = wait_for_rule_resp(&mut resp_rx, &rule_id, Duration::from_secs(2)).await;
                        }
                        let mut st = state.lock().unwrap();
                        st.rules.retain(|x| x.preset.id != rule_id);
                        if persist_presets {
                            let all: Vec<_> = st.rules.iter().map(|x| x.preset.clone()).collect();
                            let peer = st.peer_id.clone();
                            drop(st);
                            let mut store = PresetStore::load();
                            store.set_for_peer(&peer, all);
                            let _ = store.save();
                        }
                        if let Some(detail) = detail {
                            crate::operation_log::record(log.as_ref(), "delete_rule", "success", detail);
                        }
                    }
                    PortCmd::StopRule { rule_id } => {
                        let detail = state.lock().unwrap().rules.iter().find(|r| r.preset.id == rule_id)
                            .map(|r| crate::operation_log::Detail { local_port: Some(r.preset.local_port), remote_port: Some(r.preset.remote_port), ..Default::default() });
                        let log = p.lock().unwrap().log_context.clone();
                        if let Some(detail) = detail {
                            crate::operation_log::record(log.as_ref(), "stop_rule", "requested", detail);
                        }
                        if let Some(handle) = listeners.remove(&rule_id) {
                            handle.abort();
                            let _ = handle.await;
                        }
                        let _ = tools::write(&mut ctrl_s, &ControlReq::RevokeRule { rule_id: rule_id.clone() }).await;
                        let _ = wait_for_rule_resp(&mut resp_rx, &rule_id, Duration::from_secs(2)).await;
                        let mut st = state.lock().unwrap();
                        if let Some(rule) = st.rules.iter_mut().find(|x| x.preset.id == rule_id) {
                            rule.status = RuleStatus::Stopped;
                            // Allocate fresh metrics so late ActiveConnGuard drops on the aborted
                            // listener never race or underflow active_conns.
                            rule.metrics = Arc::new(RuleMetrics::default());
                        }
                        drop(st);
                        if let Some(detail) = detail {
                            crate::operation_log::record(log.as_ref(), "stop_rule", "success", detail);
                        }
                    }
                    PortCmd::StartRule { rule_id } => {
                        use crate::operation_log::{Detail, Span};
                        if listeners.contains_key(&rule_id) {
                            continue;
                        }
                        let preset_and_metrics = {
                            let mut st = state.lock().unwrap();
                            let Some(rule) = st.rules.iter_mut().find(|x| x.preset.id == rule_id) else {
                                continue;
                            };
                            rule.last_conn_error = None;
                            rule.status = RuleStatus::Authorizing;
                            rule.metrics = Arc::new(RuleMetrics::default());
                            (rule.preset.clone(), rule.metrics.clone())
                        };
                        let (preset, metrics) = preset_and_metrics;
                        let mut history = Span::start(p.lock().unwrap().log_context.clone(), "start_rule",
                            Detail { local_port: Some(preset.local_port), remote_port: Some(preset.remote_port), ..Detail::default() });
                        if preset.remote_port == 0 || preset.remote_host.trim().is_empty() {
                            history.finish("failed");
                            let mut st = state.lock().unwrap();
                            if let Some(rule) = st.rules.iter_mut().find(|x| x.preset.id == rule_id) {
                                rule.status = RuleStatus::Error(ForwardError {
                                    kind: ErrorKindTag::Other,
                                    message: "目标主机和目标端口（1–65535）不能为空".into(),
                                });
                            }
                            continue;
                        }

                        // Reserve the endpoint first; traffic is only forwarded after authorization.
                        let local_address = preset.listen_scope.address();
                        let listener = match TcpListener::bind((local_address, preset.local_port)).await {
                            Ok(l) => l,
                            Err(e) => {
                                history.finish("failed");
                                let err = if e.kind() == ErrorKind::AddrInUse {
                                    ForwardError {
                                        kind: ErrorKindTag::LocalPortInUse,
                                        message: format!(
                                            "本地端口 {} 已被占用，请更换本地端口或停止占用该端口的程序",
                                            preset.local_port
                                        ),
                                    }
                                } else {
                                    ForwardError {
                                        kind: ErrorKindTag::Other,
                                        message: format!("无法监听 {local_address}:{}：{e}", preset.local_port),
                                    }
                                };
                                let mut st = state.lock().unwrap();
                                if let Some(rule) = st.rules.iter_mut().find(|x| x.preset.id == rule_id) {
                                    rule.status = RuleStatus::Error(err);
                                }
                                continue;
                            }
                        };
                        let effective_port = listener.local_addr().map(|a| a.port()).unwrap_or(preset.local_port);

                        // Step 2: Request host policy validation + authorization
                        if let Err(e) = tools::write(
                            &mut ctrl_s,
                            &ControlReq::AuthorizeRule {
                                rule_id: rule_id.clone(),
                                name: preset.name.clone(),
                                target_host: preset.remote_host.clone(),
                                target_port: preset.remote_port,
                            },
                        ).await {
                            history.finish("failed");
                            drop(listener);
                            let mut st = state.lock().unwrap();
                            if let Some(rule) = st.rules.iter_mut().find(|x| x.preset.id == rule_id) {
                                rule.status = RuleStatus::Error(ForwardError {
                                    kind: ErrorKindTag::Disconnected,
                                    message: format!("发送授权请求失败：{e}"),
                                });
                            }
                            continue;
                        }

                        let auth_reply = wait_for_rule_resp(
                            &mut resp_rx,
                            &rule_id,
                            Duration::from_secs(70),
                        )
                        .await;

                        match auth_reply {
                            Ok(Some(ControlResp::Authorized { rule_id: authorized_id })) if authorized_id == rule_id => {
                                history.record("listening", "success", Detail { local_port: Some(effective_port), remote_port: Some(preset.remote_port), ..Detail::default() });
                                history.finish("success");
                                {
                                    let mut st = state.lock().unwrap();
                                    if let Some(rule) = st.rules.iter_mut().find(|x| x.preset.id == rule_id) {
                                        rule.status = RuleStatus::Running { effective_port };
                                    }
                                }
                                let conn = c.clone();
                                let st_arc = state.clone();
                                let rid = rule_id.clone();
                                let handle = tokio::spawn(async move {
                                    run_listener_loop(listener, conn, st_arc, rid, metrics).await;
                                });
                                listeners.insert(rule_id, handle);
                            }
                            Ok(Some(ControlResp::Denied { reason, .. })) => {
                                history.finish("denied");
                                drop(listener);
                                let mut st = state.lock().unwrap();
                                if let Some(rule) = st.rules.iter_mut().find(|x| x.preset.id == rule_id) {
                                    rule.status = RuleStatus::Error(ForwardError {
                                        kind: ErrorKindTag::PolicyDenied,
                                        message: reason,
                                    });
                                }
                            }
                            Err(_) => {
                                history.finish("timeout");
                                drop(listener);
                                let mut st = state.lock().unwrap();
                                if let Some(rule) = st.rules.iter_mut().find(|x| x.preset.id == rule_id) {
                                    rule.status = RuleStatus::Error(ForwardError {
                                        kind: ErrorKindTag::RemoteTimeout,
                                        message: "等待被控端授权端口映射超时".into(),
                                    });
                                }
                            }
                            Ok(None) | Ok(Some(_)) => {
                                history.finish("failed");
                                drop(listener);
                                let mut st = state.lock().unwrap();
                                if let Some(rule) = st.rules.iter_mut().find(|x| x.preset.id == rule_id) {
                                    rule.status = RuleStatus::Error(ForwardError {
                                        kind: ErrorKindTag::Disconnected,
                                        message: "被控端断开或响应异常".into(),
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
    };

    reader_task.abort();
    // Disconnect or authorization revocation -> immediately abort EVERY listener and await drop so local ports are released NOW!
    for (_, handle) in listeners.drain() {
        handle.abort();
        let _ = handle.await;
    }
    {
        let mut st = state.lock().unwrap();
        st.disconnected = Some("端口映射已断开，本地监听已关闭".into());
        for rule in &mut st.rules {
            rule.metrics = Arc::new(RuleMetrics::default());
            if matches!(
                rule.status,
                RuleStatus::Running { .. } | RuleStatus::Authorizing
            ) {
                rule.status = RuleStatus::Disconnected("已断开，本地监听已释放".into());
            }
        }
    }
    res
}

struct ActiveConnGuard(Arc<RuleMetrics>);
impl Drop for ActiveConnGuard {
    fn drop(&mut self) {
        let mut cur = self.0.active_conns.load(Ordering::Relaxed);
        while cur > 0 {
            match self.0.active_conns.compare_exchange_weak(
                cur,
                cur - 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(next) => cur = next,
            }
        }
    }
}

async fn run_listener_loop(
    listener: TcpListener,
    conn: Connection,
    state: Arc<Mutex<PortSessionState>>,
    rule_id: String,
    metrics: Arc<RuleMetrics>,
) {
    let mut conns = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _ = conn.closed() => break,
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else { break };
                while conns.try_join_next().is_some() {}
                if conns.len() >= MAX_CONNS_PER_RULE {
                    drop(stream);
                    continue;
                }
                let c = conn.clone();
                let st = state.clone();
                let rid = rule_id.clone();
                let m = metrics.clone();
                conns.spawn(async move {
                    m.total_conns.fetch_add(1, Ordering::Relaxed);
                    m.active_conns.fetch_add(1, Ordering::Relaxed);
                    let _guard = ActiveConnGuard(m.clone());
                    let open = async {
                        let (mut tx, mut rx) = c.open_bi().await?;
                        tx.write_all(MAGIC_DATA).await?;
                        tools::write(&mut tx, &DataConnectReq { rule_id: rid.clone() }).await?;
                        let resp: DataConnectResp =
                            timeout(Duration::from_secs(12), tools::read(&mut rx)).await??;
                        Ok::<_, anyhow::Error>((tx, rx, resp))
                    }
                    .await;
                    match open {
                        Ok((tx, rx, DataConnectResp::Connected)) => {
                            {
                                let mut s = st.lock().unwrap();
                                if let Some(r) = s.rules.iter_mut().find(|x| x.preset.id == rid) {
                                    r.last_conn_error = None;
                                }
                            }
                            let _ = forward_counted(stream, tx, rx, Some(m)).await;
                        }
                        Ok((_, _, DataConnectResp::ConnectionRefused(msg))) => {
                            let mut s = st.lock().unwrap();
                            if let Some(r) = s.rules.iter_mut().find(|x| x.preset.id == rid) {
                                r.last_conn_error = Some(ForwardError {
                                    kind: ErrorKindTag::RemoteRefused,
                                    message: msg,
                                });
                            }
                        }
                        Ok((_, _, DataConnectResp::Timeout(msg))) => {
                            let mut s = st.lock().unwrap();
                            if let Some(r) = s.rules.iter_mut().find(|x| x.preset.id == rid) {
                                r.last_conn_error = Some(ForwardError {
                                    kind: ErrorKindTag::RemoteTimeout,
                                    message: msg,
                                });
                            }
                        }
                        Ok((_, _, DataConnectResp::PolicyDenied(msg))) => {
                            let mut s = st.lock().unwrap();
                            if let Some(r) = s.rules.iter_mut().find(|x| x.preset.id == rid) {
                                r.last_conn_error = Some(ForwardError {
                                    kind: ErrorKindTag::PolicyDenied,
                                    message: msg,
                                });
                            }
                        }
                        Ok((_, _, DataConnectResp::OtherError(msg))) => {
                            let mut s = st.lock().unwrap();
                            if let Some(r) = s.rules.iter_mut().find(|x| x.preset.id == rid) {
                                r.last_conn_error = Some(ForwardError {
                                    kind: ErrorKindTag::Other,
                                    message: msg,
                                });
                            }
                        }
                        Err(e) => {
                            let mut s = st.lock().unwrap();
                            if let Some(r) = s.rules.iter_mut().find(|x| x.preset.id == rid) {
                                r.last_conn_error = Some(ForwardError {
                                    kind: ErrorKindTag::Disconnected,
                                    message: format!("转发通道异常：{e}"),
                                });
                            }
                        }
                    }
                });
            }
        }
    }
    conns.abort_all();
    drop(listener);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;

    #[test]
    fn host_policy_defaults_to_loopback_and_enforces_rules() {
        let def = TcpHostPolicy::default();
        assert!(def.check_target("127.0.0.1", 8080).is_ok());
        assert!(def.check_target("localhost", 3000).is_ok());
        assert!(def.check_target("::1", 8000).is_ok());
        assert!(def.check_target("127.0.0.1", 0).is_err());
        assert!(def.check_target("8.8.8.8", 80).is_err());
        assert!(def.check_target("192.168.1.10", 80).is_err());

        let custom = TcpHostPolicy {
            allow_lan: true,
            allowed_hosts: vec!["internal.example".into()],
            allowed_ports: vec![80, 8080],
            denied_ports: vec![22],
        };
        assert!(custom.check_target("192.168.1.10", 80).is_ok());
        assert!(custom.check_target("internal.example", 8080).is_ok());
        assert!(custom.check_target("192.168.1.10", 22).is_err());
        assert!(custom.check_target("127.0.0.1", 9000).is_err());
        assert!(custom.check_target("8.8.8.8", 80).is_err());
    }

    #[tokio::test]
    async fn tcp_forward_http_service_port_conflict_refused_and_disconnect_release() -> Result<()> {
        let (_a, _b, caller, host) = crate::tests::pair().await?;

        // 1. Start a real test HTTP server on host loopback
        let http_listener = TcpListener::bind("127.0.0.1:0").await?;
        let http_port = http_listener.local_addr()?.port();
        let http_server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = http_listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut req = [0u8; 1024];
                    let _ = sock.read(&mut req).await;
                    let body = "GDesk HTTP OK 2026";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });

        // Pick a closed unused port for ConnectionRefused test
        let closed_port = {
            let tmp = TcpListener::bind("127.0.0.1:0").await?;
            tmp.local_addr()?.port()
        };

        // Pick an occupied local port for LocalPortInUse conflict test
        let occupied_listener = TcpListener::bind("127.0.0.1:0").await?;
        let occupied_port = occupied_listener.local_addr()?.port();

        let make_req = |caller_flag: bool| net::Request {
            sid: "pf-test".into(),
            peer: "peer-1".into(),
            ticket: String::new(),
            caller: caller_flag,
            kind: Kind::Tcp,
            key: Arc::new(SigningKey::generate(&mut rand::rngs::OsRng)),
            out: mpsc::channel(4).0,
            route: String::new(), lan_fast: false, lan_preferred: None,
        };

        let host_req = make_req(false);
        let host_state = Shared::default();
        {
            let mut model = host_state.lock().unwrap();
            assert!(!trusted_tool_peer(&model, &host_req));
            model.online = true;
            model.account_ready = true;
            model.user = Some(1);
            model.peers.push(protocol::Device {
                id: host_req.peer.clone(),
                name: "test peer".into(),
                online: true,
                machine: None,
                role: None,
                last_seen: None,
                last_ip: None,
                app_version: None,
                form_factor: None,
                permissions: None, desktop_session: None,
            });
            model.cancellations.insert(host_req.sid.clone(), tokio::sync::oneshot::channel().0);
            assert!(trusted_tool_peer(&model, &host_req));
            assert!(!trusted_tool_peer(&model, &make_req(true)));
            model.self_permissions.tcp = false;
            assert!(!trusted_tool_peer(&model, &host_req));
            model.self_permissions.tcp = true;
            model.revoked = true;
            assert!(!trusted_tool_peer(&model, &host_req));
            model.revoked = false;
        }
        let log_dir = tempfile::tempdir()?;
        let host_log = log_dir.path().join("host.log");
        let ctrl_log = log_dir.path().join("controller.log");
        let host_panel = PanelRef::default();
        host_panel.lock().unwrap().log_context = Some(crate::operation_log::Context::test(host_log.clone(), "port_forward", "host"));
        let hp = host_panel.clone();
        let hs2 = host_state.clone();
        let host_task = tokio::spawn(async move {
            run_host_with_policy(
                &host_req,
                &host,
                &hp,
                &hs2,
                TcpHostPolicy::default(),
                Duration::from_secs(5),
            )
            .await
        });

        let ctrl_req = make_req(true);
        let ctrl_panel = PanelRef::default();
        ctrl_panel.lock().unwrap().log_context = Some(crate::operation_log::Context::test(ctrl_log.clone(), "port_forward", "controller"));
        let cp = ctrl_panel.clone();
        let (_ltx, mut lrx) = mpsc::channel(4);
        let caller_conn = caller.clone();
        let ctrl_task = tokio::spawn(async move {
            run_controller_with_presets(&ctrl_req, &caller_conn, &cp, &mut lrx, vec![], false).await
        });

        // Wait for v2 handshake
        let state = timeout(Duration::from_secs(5), async {
            loop {
                if let Some(st) = ctrl_panel.lock().unwrap().ports.clone()
                    && st.lock().unwrap().ready
                {
                    return st;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await?;
        let cmd_tx = state.lock().unwrap().cmd_tx.clone().unwrap();

        // 2. Test HTTP service mapping (auto-assigned local loopback port)
        cmd_tx.send(PortCmd::UpsertPreset(PortPreset {
            id: "http".into(),
            name: "测试 HTTP 服务".into(),
            local_port: 0,
            listen_scope: ListenScope::Loopback,
            remote_host: "127.0.0.1".into(),
            remote_port: http_port,
        }))?;
        cmd_tx.send(PortCmd::StartRule {
            rule_id: "http".into(),
        })?;

        let effective_port = timeout(Duration::from_secs(5), async {
            loop {
                let status = state
                    .lock()
                    .unwrap()
                    .rules
                    .iter()
                    .find(|r| r.preset.id == "http")
                    .map(|r| r.status.clone());
                if let Some(RuleStatus::Running { effective_port }) = status {
                    return effective_port;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await?;
        assert!(effective_port > 0);

        // Perform real HTTP request through mapped loopback address
        let mut client = TcpStream::connect(("127.0.0.1", effective_port)).await?;
        client
            .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await?;
        let mut response = Vec::new();
        timeout(Duration::from_secs(4), client.read_to_end(&mut response)).await??;
        let resp_str = String::from_utf8_lossy(&response);
        assert!(
            resp_str.contains("GDesk HTTP OK 2026"),
            "unexpected HTTP response: {resp_str}"
        );
        // Verify telemetry recorded traffic and connection count
        tokio::time::sleep(Duration::from_millis(50)).await;
        {
            let st = state.lock().unwrap();
            let rule = st.rules.iter().find(|r| r.preset.id == "http").unwrap();
            assert!(rule.metrics.total_conns.load(Ordering::Relaxed) >= 1);
            assert!(rule.metrics.bytes_tx.load(Ordering::Relaxed) > 0);
            assert!(rule.metrics.bytes_rx.load(Ordering::Relaxed) > 0);
        }

        // 3. Test local port conflict (AddrInUse)
        cmd_tx.send(PortCmd::UpsertPreset(PortPreset {
            id: "conflict".into(),
            name: "端口冲突测试".into(),
            local_port: occupied_port,
            listen_scope: ListenScope::Loopback,
            remote_host: "127.0.0.1".into(),
            remote_port: http_port,
        }))?;
        cmd_tx.send(PortCmd::StartRule {
            rule_id: "conflict".into(),
        })?;
        let conflict_err = timeout(Duration::from_secs(4), async {
            loop {
                let status = state
                    .lock()
                    .unwrap()
                    .rules
                    .iter()
                    .find(|r| r.preset.id == "conflict")
                    .map(|r| r.status.clone());
                if let Some(RuleStatus::Error(err)) = status {
                    return err;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await?;
        assert_eq!(conflict_err.kind, ErrorKindTag::LocalPortInUse);
        assert!(conflict_err.message.contains("已被占用"));

        // 4. Test host policy denial (non-loopback target blocked by default policy)
        cmd_tx.send(PortCmd::UpsertPreset(PortPreset {
            id: "policy".into(),
            name: "公网目标拒绝".into(),
            local_port: 0,
            listen_scope: ListenScope::Loopback,
            remote_host: "8.8.8.8".into(),
            remote_port: 80,
        }))?;
        cmd_tx.send(PortCmd::StartRule {
            rule_id: "policy".into(),
        })?;
        let policy_err = timeout(Duration::from_secs(4), async {
            loop {
                let status = state
                    .lock()
                    .unwrap()
                    .rules
                    .iter()
                    .find(|r| r.preset.id == "policy")
                    .map(|r| r.status.clone());
                if let Some(RuleStatus::Error(err)) = status {
                    return err;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await?;
        assert_eq!(policy_err.kind, ErrorKindTag::PolicyDenied);

        // 5. Test Remote ConnectionRefused classification
        cmd_tx.send(PortCmd::UpsertPreset(PortPreset {
            id: "refused".into(),
            name: "拒绝连接测试".into(),
            local_port: 0,
            listen_scope: ListenScope::Loopback,
            remote_host: "127.0.0.1".into(),
            remote_port: closed_port,
        }))?;
        cmd_tx.send(PortCmd::StartRule {
            rule_id: "refused".into(),
        })?;
        let refused_local = timeout(Duration::from_secs(5), async {
            loop {
                let status = state
                    .lock()
                    .unwrap()
                    .rules
                    .iter()
                    .find(|r| r.preset.id == "refused")
                    .map(|r| r.status.clone());
                if let Some(RuleStatus::Running { effective_port }) = status {
                    return effective_port;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await?;
        let _ = TcpStream::connect(("127.0.0.1", refused_local)).await;
        let conn_err = timeout(Duration::from_secs(4), async {
            loop {
                let err = state
                    .lock()
                    .unwrap()
                    .rules
                    .iter()
                    .find(|r| r.preset.id == "refused")
                    .and_then(|r| r.last_conn_error.clone());
                if let Some(err) = err {
                    return err;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await?;
        assert_eq!(conn_err.kind, ErrorKindTag::RemoteRefused);

        // 6. Test disconnect / revocation IMMEDIATELY releases the local TCP listening port!
        caller.close(0u32.into(), b"stop");
        timeout(Duration::from_secs(4), async {
            loop {
                if state.lock().unwrap().disconnected.is_some() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await?;
        // Re-binding effective_port on 127.0.0.1 MUST succeed now!
        let rebound = TcpListener::bind(("127.0.0.1", effective_port)).await;
        assert!(
            rebound.is_ok(),
            "local port {effective_port} was NOT released after disconnect!"
        );
        drop(rebound);
        drop(occupied_listener);

        http_server.abort();
        ctrl_task.abort();
        host_task.abort();
        let host_events = std::fs::read_to_string(host_log)?;
        let ctrl_events = std::fs::read_to_string(ctrl_log)?;
        let host: Vec<serde_json::Value> = host_events.lines().map(serde_json::from_str).collect::<std::result::Result<_, _>>()?;
        let ctrl: Vec<serde_json::Value> = ctrl_events.lines().map(serde_json::from_str).collect::<std::result::Result<_, _>>()?;
        assert!(host.iter().any(|e| e["event"] == "authorize" && e["result"] == "success" && e["remote_port"] == http_port));
        assert!(host.iter().any(|e| e["event"] == "authorize" && e["result"] == "denied"));
        assert!(ctrl.iter().any(|e| e["event"] == "listening" && e["result"] == "success" && e["local_port"] == effective_port));
        assert!(ctrl.iter().any(|e| e["event"] == "start_rule" && e["result"] == "failed"));
        assert!(ctrl.iter().any(|e| e["event"] == "start_rule" && e["result"] == "denied"));
        for log in [host_events, ctrl_events] {
            assert!(!log.contains("GDesk HTTP OK 2026"));
            assert!(!log.contains("127.0.0.1"));
            assert!(!log.contains("8.8.8.8"));
        }
        Ok(())
    }

    #[tokio::test]
    async fn incompatible_legacy_tcp_host_reports_clear_error() -> Result<()> {
        let (_a, _b, caller, host) = crate::tests::pair().await?;
        // Legacy host resets unknown bi-stream
        let legacy = tokio::spawn(async move {
            if let Ok((mut s, _)) = host.accept_bi().await {
                let _ = s.reset(1u32.into());
            }
        });
        let req = net::Request {
            sid: "legacy".into(),
            peer: "old-peer".into(),
            ticket: String::new(),
            caller: true,
            kind: Kind::Tcp,
            key: Arc::new(SigningKey::generate(&mut rand::rngs::OsRng)),
            out: mpsc::channel(4).0,
            route: String::new(), lan_fast: false, lan_preferred: None,
        };
        let panel = PanelRef::default();
        let cp = panel.clone();
        let (_ltx, mut lrx) = mpsc::channel(4);
        let ctrl_task = tokio::spawn(async move {
            run_controller_with_presets(&req, &caller, &cp, &mut lrx, vec![], false).await
        });

        let msg = timeout(Duration::from_secs(4), async {
            loop {
                if let Some(st) = panel.lock().unwrap().ports.clone()
                    && let Some(err) = st.lock().unwrap().incompatible.clone()
                {
                    return err;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await?;
        assert!(
            msg.contains("不兼容") || msg.contains("版本较旧"),
            "got: {msg}"
        );
        ctrl_task.abort();
        legacy.abort();
        Ok(())
    }
}

#[test]
fn listener_scope_defaults_to_loopback_and_rejects_unknown_values() {
    let mut json = serde_json::json!({
        "id":"test", "name":"Test", "local_port":0, "remote_host":"127.0.0.1", "remote_port":80
    });
    let old: PortPreset = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(old.listen_scope.address(), Ipv4Addr::LOCALHOST);
    json["listen_scope"] = serde_json::json!("all_interfaces");
    let wide: PortPreset = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(wide.listen_scope.address(), Ipv4Addr::UNSPECIFIED);
    assert_eq!(
        serde_json::to_value(wide).unwrap()["listen_scope"],
        "all_interfaces"
    );
    json["listen_scope"] = serde_json::json!("192.0.2.1");
    assert!(serde_json::from_value::<PortPreset>(json).is_err());
}

#[test]
fn link_local_metadata_ip_is_blocked_even_when_lan_allowed() {
    let lan = TcpHostPolicy {
        allow_lan: true,
        ..Default::default()
    };
    let strict = TcpHostPolicy::default();
    assert!(lan.check_target("169.254.169.254", 80).is_err());
    assert!(lan.check_target("169.254.1.1", 80).is_err());
    assert!(lan.check_target("192.168.1.10", 80).is_ok());
    assert!(strict.check_target("192.168.1.10", 80).is_err());
}

#[test]
fn active_conn_guard_saturates_at_zero() {
    let metrics = Arc::new(RuleMetrics::default());
    {
        let _guard = ActiveConnGuard(metrics.clone());
    }
    assert_eq!(metrics.active_conns.load(Ordering::Relaxed), 0);
    metrics.active_conns.store(1, Ordering::Relaxed);
    {
        let _guard = ActiveConnGuard(metrics.clone());
    }
    assert_eq!(metrics.active_conns.load(Ordering::Relaxed), 0);
}

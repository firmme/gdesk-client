//! Android TCP Forward Port Mapping v2 controller: loopback-only listener, telemetry, categorized errors, and immediate port release.
use super::{Event, read, write};
use anyhow::{Result, bail};
use quinn::{Connection, RecvStream, SendStream};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::ErrorKind,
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

const PF_PROTOCOL_VERSION: u16 = 2;
const MAGIC_CONTROL: &[u8; 4] = b"PFV2";
const MAGIC_DATA: &[u8; 4] = b"PFD2";
const MAX_CONNS_PER_RULE: usize = 128;

struct RuleMetrics {
    active: AtomicU64,
    total: AtomicU64,
    tx_bytes: AtomicU64,
    rx_bytes: AtomicU64,
}

impl Default for RuleMetrics {
    fn default() -> Self {
        Self {
            active: AtomicU64::new(0),
            total: AtomicU64::new(0),
            tx_bytes: AtomicU64::new(0),
            rx_bytes: AtomicU64::new(0),
        }
    }
}

struct ActiveGuard(Arc<RuleMetrics>);
impl Drop for ActiveGuard {
    fn drop(&mut self) {
        let mut cur = self.0.active.load(Ordering::Relaxed);
        while cur > 0 {
            match self.0.active.compare_exchange_weak(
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

struct RuleEntry {
    id: String,
    name: String,
    local_port: u16,
    effective_port: u16,
    remote_host: String,
    remote_port: u16,
    status: String,
    error_kind: Option<String>,
    error_msg: Option<String>,
    conn_error_kind: Option<String>,
    conn_error_msg: Option<String>,
    metrics: Arc<RuleMetrics>,
}

impl RuleEntry {
    fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "local_port": self.local_port,
            "effective_port": self.effective_port,
            "remote_host": self.remote_host,
            "remote_port": self.remote_port,
            "status": self.status,
            "error_kind": self.error_kind,
            "error_msg": self.error_msg,
            "conn_error_kind": self.conn_error_kind,
            "conn_error_msg": self.conn_error_msg,
            "active_conns": self.metrics.active.load(Ordering::Relaxed),
            "total_conns": self.metrics.total.load(Ordering::Relaxed),
            "bytes_tx": self.metrics.tx_bytes.load(Ordering::Relaxed),
            "bytes_rx": self.metrics.rx_bytes.load(Ordering::Relaxed),
        })
    }
}

async fn forward_counted(
    stream: TcpStream,
    mut tx: SendStream,
    mut rx: RecvStream,
    metrics: Arc<RuleMetrics>,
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
                m1.tx_bytes.fetch_add(n as u64, Ordering::Relaxed);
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
                m2.rx_bytes.fetch_add(n as u64, Ordering::Relaxed);
            }
            tcp_w.shutdown().await?;
            Ok(())
        }
    )?;
    Ok(())
}

fn format_rules_event(rules: &Arc<Mutex<HashMap<String, RuleEntry>>>) -> String {
    let list: Vec<Value> = rules.lock().unwrap().values().map(RuleEntry::to_json).collect();
    format!("portState {}", Value::Array(list))
}

fn emit_rules(rules: &Arc<Mutex<HashMap<String, RuleEntry>>>, ev_tx: &mpsc::UnboundedSender<String>) {
    let _ = ev_tx.send(format_rules_event(rules));
}

fn resp_rule_id(v: &Value) -> Option<&str> {
    v.get("Authorized")
        .or_else(|| v.get("Denied"))
        .or_else(|| v.get("Revoked"))
        .and_then(|obj| obj.get("rule_id"))
        .and_then(Value::as_str)
}

async fn wait_for_rule_resp(
    ctrl_rx: &mut mpsc::Receiver<Result<Value>>,
    expected_id: &str,
    limit: Duration,
) -> std::result::Result<Result<Value>, tokio::time::error::Elapsed> {
    timeout(limit, async {
        loop {
            match ctrl_rx.recv().await {
                Some(Ok(v)) => {
                    if let Some(id) = resp_rule_id(&v) {
                        if id == expected_id {
                            return Ok(v);
                        }
                        continue;
                    }
                    return Ok(v);
                }
                Some(Err(e)) => return Err(e),
                None => bail!("控制流已关闭"),
            }
        }
    })
    .await
}

pub async fn run(
    c: &Connection,
    mut actions: mpsc::Receiver<String>,
    event: &Event<'_>,
) -> Result<()> {
    let handshake = timeout(Duration::from_secs(5), async {
        let (mut s, mut b) = c.open_bi().await?;
        s.write_all(MAGIC_CONTROL).await?;
        write(
            &mut s,
            &json!({"Hello": {"version": PF_PROTOCOL_VERSION}}).to_string(),
        )
        .await?;
        let resp = read(&mut b).await?;
        if let Some(w) = resp.get("Welcome")
            && w["version"].as_u64() == Some(u64::from(PF_PROTOCOL_VERSION))
        {
            return Ok::<_, anyhow::Error>((s, b, w.clone()));
        }
        if let Some(err) = resp.get("Error").and_then(Value::as_str) {
            bail!("{err}");
        }
        bail!("协议响应无效");
    })
    .await;

    let (mut ctrl_s, mut ctrl_b) = match handshake {
        Ok(Ok((s, b, welcome))) => {
            event(&format!("portReady {welcome}"), &[])?;
            (s, b)
        }
        Ok(Err(_)) => {
            if let Some(quinn::ConnectionError::ApplicationClosed(close)) = c.close_reason()
                && close.reason.as_ref() == b"consent"
            {
                bail!("对端未授权或协助验证码无效");
            }
            event(
                &format!(
                    "portIncompatible 对端客户端版本较旧，不支持端口映射（需 v{PF_PROTOCOL_VERSION}），请更新对端 GDesk。"
                ),
                &[],
            )?;
            return Ok(());
        }
        Err(_) => {
            event(
                &format!(
                    "portIncompatible 对端未响应端口映射握手，请更新对端 GDesk。"
                ),
                &[],
            )?;
            return Ok(());
        }
    };

    let (ctrl_tx, mut ctrl_rx) = mpsc::channel::<Result<Value>>(32);
    let ctrl_reader = tokio::spawn(async move {
        loop {
            let res = read(&mut ctrl_b).await;
            let stop = res.is_err();
            if ctrl_tx.send(res).await.is_err() || stop {
                break;
            }
        }
    });

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<String>();
    let rules: Arc<Mutex<HashMap<String, RuleEntry>>> = Arc::new(Mutex::new(HashMap::new()));
    let mut listeners: HashMap<String, tokio::task::JoinHandle<()>> = HashMap::new();
    let mut telemetry_tick = tokio::time::interval(Duration::from_millis(600));
    let mut last_sent_state = String::new();

    let res: Result<()> = loop {
        tokio::select! {
            biased;
            reason = c.closed() => break Err(reason.into()),
            Some(msg) = ev_rx.recv() => {
                if msg.starts_with("portState ") {
                    if msg == last_sent_state {
                        continue;
                    }
                    last_sent_state = msg.clone();
                }
                event(&msg, &[])?;
            }
            _ = telemetry_tick.tick(), if !listeners.is_empty() => {
                emit_rules(&rules, &ev_tx);
            }
            line = actions.recv() => {
                let Some(line) = line else { break Ok(()) };
                let Ok(cmd) = serde_json::from_str::<Value>(&line) else { continue };
                match cmd["op"].as_str().unwrap_or("") {
                    "stop" => {
                        let id = cmd["rule_id"].as_str().unwrap_or("").to_owned();
                        if let Some(h) = listeners.remove(&id) {
                            h.abort();
                            let _ = h.await;
                        }
                        let _ = write(&mut ctrl_s, &json!({"RevokeRule": {"rule_id": id}}).to_string()).await;
                        let _ = wait_for_rule_resp(&mut ctrl_rx, &id, Duration::from_secs(2)).await;
                        if let Some(r) = rules.lock().unwrap().get_mut(&id) {
                            r.status = "stopped".into();
                            r.effective_port = 0;
                            r.metrics = Arc::new(RuleMetrics::default());
                        }
                        emit_rules(&rules, &ev_tx);
                    }
                    "start" => {
                        let id = cmd["rule_id"].as_str().unwrap_or("").to_owned();
                        if id.is_empty() || listeners.contains_key(&id) {
                            continue;
                        }
                        let name = cmd["name"].as_str().unwrap_or("TCP 映射").to_owned();
                        let local_port = cmd["local_port"].as_u64().unwrap_or(0) as u16;
                        let remote_host = cmd["remote_host"].as_str().unwrap_or("127.0.0.1").trim().to_owned();
                        let remote_port = cmd["remote_port"].as_u64().unwrap_or(0) as u16;

                        let metrics = Arc::new(RuleMetrics::default());
                        rules.lock().unwrap().insert(
                            id.clone(),
                            RuleEntry {
                                id: id.clone(),
                                name: name.clone(),
                                local_port,
                                effective_port: 0,
                                remote_host: remote_host.clone(),
                                remote_port,
                                status: "authorizing".into(),
                                error_kind: None,
                                error_msg: None,
                                conn_error_kind: None,
                                conn_error_msg: None,
                                metrics: metrics.clone(),
                            },
                        );
                        emit_rules(&rules, &ev_tx);

                        if remote_port == 0 || remote_host.is_empty() {
                            if let Some(r) = rules.lock().unwrap().get_mut(&id) {
                                r.status = "error".into();
                                r.error_kind = Some("other".into());
                                r.error_msg = Some("目标主机和端口（1–65535）不能为空".into());
                            }
                            emit_rules(&rules, &ev_tx);
                            continue;
                        }

                        // Strictly bind loopback 127.0.0.1 only
                        let listener = match TcpListener::bind(("127.0.0.1", local_port)).await {
                            Ok(l) => l,
                            Err(e) => {
                                let (ek, msg) = if e.kind() == ErrorKind::AddrInUse {
                                    (
                                        "local_port_in_use",
                                        format!("本地端口 {local_port} 已被占用，请更换本地端口"),
                                    )
                                } else {
                                    ("other", format!("无法监听 127.0.0.1:{local_port}：{e}"))
                                };
                                if let Some(r) = rules.lock().unwrap().get_mut(&id) {
                                    r.status = "error".into();
                                    r.error_kind = Some(ek.into());
                                    r.error_msg = Some(msg);
                                }
                                emit_rules(&rules, &ev_tx);
                                continue;
                            }
                        };
                        let effective_port = listener.local_addr().map(|a| a.port()).unwrap_or(local_port);

                        if let Err(e) = write(
                            &mut ctrl_s,
                            &json!({
                                "AuthorizeRule": {
                                    "rule_id": id,
                                    "name": name,
                                    "target_host": remote_host,
                                    "target_port": remote_port,
                                }
                            })
                            .to_string(),
                        )
                        .await
                        {
                            drop(listener);
                            if let Some(r) = rules.lock().unwrap().get_mut(&id) {
                                r.status = "error".into();
                                r.error_kind = Some("disconnected".into());
                                r.error_msg = Some(format!("发送授权请求失败：{e}"));
                            }
                            emit_rules(&rules, &ev_tx);
                            continue;
                        }

                        match wait_for_rule_resp(&mut ctrl_rx, &id, Duration::from_secs(70)).await {
                            Ok(Ok(reply)) if reply.get("Authorized").is_some() => {
                                if let Some(r) = rules.lock().unwrap().get_mut(&id) {
                                    r.status = "running".into();
                                    r.effective_port = effective_port;
                                }
                                emit_rules(&rules, &ev_tx);
                                let conn = c.clone();
                                let rmap = rules.clone();
                                let ev = ev_tx.clone();
                                let rid = id.clone();
                                let handle = tokio::spawn(async move {
                                    listener_loop(listener, conn, rmap, ev, rid, metrics).await;
                                });
                                listeners.insert(id, handle);
                            }
                            Ok(Ok(reply)) if reply.get("Denied").is_some() => {
                                drop(listener);
                                let reason = reply["Denied"]["reason"]
                                    .as_str()
                                    .unwrap_or("被控端拒绝了此端口映射")
                                    .to_owned();
                                if let Some(r) = rules.lock().unwrap().get_mut(&id) {
                                    r.status = "error".into();
                                    r.error_kind = Some("policy_denied".into());
                                    r.error_msg = Some(reason);
                                }
                                emit_rules(&rules, &ev_tx);
                            }
                            Err(_) => {
                                drop(listener);
                                if let Some(r) = rules.lock().unwrap().get_mut(&id) {
                                    r.status = "error".into();
                                    r.error_kind = Some("remote_timeout".into());
                                    r.error_msg = Some("等待被控端确认端口映射超时".into());
                                }
                                emit_rules(&rules, &ev_tx);
                            }
                            _ => {
                                drop(listener);
                                if let Some(r) = rules.lock().unwrap().get_mut(&id) {
                                    r.status = "error".into();
                                    r.error_kind = Some("disconnected".into());
                                    r.error_msg = Some("被控端断开或响应异常".into());
                                }
                                emit_rules(&rules, &ev_tx);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    };

    ctrl_reader.abort();
    // Immediately abort and drop ALL listeners so local loopback ports are released now!
    for (_, handle) in listeners.drain() {
        handle.abort();
        let _ = handle.await;
    }
    {
        let mut map = rules.lock().unwrap();
        for r in map.values_mut() {
            r.metrics = Arc::new(RuleMetrics::default());
            if r.status == "running" || r.status == "authorizing" {
                r.status = "disconnected".into();
                r.effective_port = 0;
            }
        }
    }
    let _ = event(&format_rules_event(&rules), &[]);
    let _ = event("portDisconnected 端口映射已断开，本地端口已释放", &[]);
    res
}

async fn listener_loop(
    listener: TcpListener,
    conn: Connection,
    rules: Arc<Mutex<HashMap<String, RuleEntry>>>,
    ev_tx: mpsc::UnboundedSender<String>,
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
                let rmap = rules.clone();
                let ev = ev_tx.clone();
                let rid = rule_id.clone();
                let m = metrics.clone();
                conns.spawn(async move {
                    m.total.fetch_add(1, Ordering::Relaxed);
                    m.active.fetch_add(1, Ordering::Relaxed);
                    let _guard = ActiveGuard(m.clone());
                    let open = async {
                        let (mut tx, mut rx) = c.open_bi().await?;
                        tx.write_all(MAGIC_DATA).await?;
                        write(&mut tx, &json!({"rule_id": rid}).to_string()).await?;
                        let resp = timeout(Duration::from_secs(12), read(&mut rx)).await??;
                        Ok::<_, anyhow::Error>((tx, rx, resp))
                    }
                    .await;
                    match open {
                        Ok((tx, rx, resp)) if resp == Value::String("Connected".into()) => {
                            if let Some(r) = rmap.lock().unwrap().get_mut(&rid) {
                                r.conn_error_kind = None;
                                r.conn_error_msg = None;
                            }
                            let _ = forward_counted(stream, tx, rx, m).await;
                        }
                        Ok((_, _, resp)) => {
                            let (kind, msg) = if let Some(m) = resp.get("ConnectionRefused").and_then(Value::as_str) {
                                ("remote_refused", m.to_owned())
                            } else if let Some(m) = resp.get("Timeout").and_then(Value::as_str) {
                                ("remote_timeout", m.to_owned())
                            } else if let Some(m) = resp.get("PolicyDenied").and_then(Value::as_str) {
                                ("policy_denied", m.to_owned())
                            } else if let Some(m) = resp.get("OtherError").and_then(Value::as_str) {
                                ("other", m.to_owned())
                            } else {
                                ("other", "远端连接失败".into())
                            };
                            if let Some(r) = rmap.lock().unwrap().get_mut(&rid) {
                                r.conn_error_kind = Some(kind.into());
                                r.conn_error_msg = Some(msg);
                            }
                            emit_rules(&rmap, &ev);
                        }
                        Err(e) => {
                            if let Some(r) = rmap.lock().unwrap().get_mut(&rid) {
                                r.conn_error_kind = Some("disconnected".into());
                                r.conn_error_msg = Some(format!("转发通道异常：{e}"));
                            }
                            emit_rules(&rmap, &ev);
                        }
                    }
                });
            }
        }
    }
    conns.abort_all();
    drop(listener);
}

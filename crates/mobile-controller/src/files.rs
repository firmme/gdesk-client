//! Android Remote Files v2 controller: full-directory paging/sorting, streaming transfers (no 64 MiB cap),
//! conflict resolution (Skip/Overwrite/SaveAs), atomic partial files, and verified BLAKE3 resume.
use super::{Event, read, write};
use anyhow::{Result, bail, ensure};
use quinn::Connection;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    sync::{mpsc, oneshot, watch},
    time::timeout,
};

const FILES_PROTOCOL_VERSION: u16 = 2;
const STREAM_CHUNK: usize = 256 * 1024;
const PART_SUFFIX: &str = ".gdesk-part";
const PART_META_SUFFIX: &str = ".gdesk-part.meta";

static NEXT_JOB_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone)]
struct TransferJob {
    id: u64,
    upload: bool,
    src_path: String,
    dst_path: String,
    display_name: String,
    rel_path: String,
    is_batch: bool,
    total_bytes: u64,
    done_bytes: u64,
    speed_bps: f64,
    status: String,
    error: Option<String>,
    note: Option<String>,
    final_path: Option<String>,
    conflict_info: Option<Value>,
    conflict_mode: String,
    batch: Arc<Mutex<Option<String>>>,
    save_as_name: Option<String>,
    cancelled: watch::Sender<bool>,
}

impl TransferJob {
    fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "direction": if self.upload { "upload" } else { "download" },
            "display_name": self.display_name,
            "total_bytes": self.total_bytes,
            "done_bytes": self.done_bytes,
            "speed_bps": self.speed_bps,
            "status": self.status,
            "error": self.error,
            "note": self.note,
            "final_path": self.final_path,
            "conflict": self.conflict_info,
        })
    }
}

fn system_time_to_unix_secs(time: SystemTime) -> Option<i64> {
    match time.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_secs()).ok(),
        Err(e) => i64::try_from(e.duration().as_secs()).ok().map(|s| -s),
    }
}

fn system_time_to_unix_ns(time: SystemTime) -> Option<i128> {
    match time.duration_since(UNIX_EPOCH) {
        Ok(d) => i128::try_from(d.as_nanos()).ok(),
        Err(e) => i128::try_from(e.duration().as_nanos()).ok().map(|s| -s),
    }
}

fn part_paths(dst: &Path) -> (PathBuf, PathBuf) {
    let mut part = dst.as_os_str().to_os_string();
    part.push(PART_SUFFIX);
    let mut meta = dst.as_os_str().to_os_string();
    meta.push(PART_META_SUFFIX);
    (PathBuf::from(part), PathBuf::from(meta))
}

fn suggest_save_as_name(original: &str, attempt: usize) -> String {
    if let Some((stem, ext)) = original.rsplit_once('.')
        && !stem.is_empty()
        && !ext.is_empty()
    {
        format!("{stem} ({attempt}).{ext}")
    } else {
        format!("{original} ({attempt})")
    }
}

fn find_unique_local_path(dst: &Path) -> PathBuf {
    let parent = dst.parent().unwrap_or_else(|| Path::new("."));
    let name = dst.file_name().and_then(|s| s.to_str()).unwrap_or("file");
    for i in 1..10_000 {
        let candidate = parent.join(suggest_save_as_name(name, i));
        if !candidate.exists() {
            return candidate;
        }
    }
    parent.join(format!("{name}.{}", protocol::token()))
}

fn path_join_remote(dir: &str, name: &str, platform: &str) -> String {
    if platform == "windows" {
        let d = dir.trim_end_matches(['\\', '/']);
        if d.ends_with(':') {
            format!("{d}\\{name}")
        } else if d.is_empty() {
            name.to_owned()
        } else {
            format!("{d}\\{name}")
        }
    } else if dir == "/" {
        format!("/{name}")
    } else {
        format!("{}/{name}", dir.trim_end_matches('/'))
    }
}

async fn hash_prefix(file: &mut tokio::fs::File, n: u64) -> Result<blake3::Hasher> {
    file.seek(std::io::SeekFrom::Start(0)).await?;
    let mut h = blake3::Hasher::new();
    let mut left = n;
    let mut buf = vec![0u8; STREAM_CHUNK];
    while left > 0 {
        let count = (left as usize).min(buf.len());
        file.read_exact(&mut buf[..count]).await?;
        h.update(&buf[..count]);
        left -= count as u64;
    }
    Ok(h)
}

async fn rpc_v2(c: &Connection, req: Value, priority: i32) -> Result<Value> {
    let (mut s, mut b) = c.open_bi().await?;
    let _ = s.set_priority(priority);
    write(&mut s, &json!({"FileV2": req}).to_string()).await?;
    s.finish()?;
    let reply = read(&mut b).await?;
    if let Some(ok) = reply.get("Ok") {
        Ok(ok.clone())
    } else if let Some(err) = reply.get("Err").and_then(Value::as_str) {
        bail!("{err}")
    } else {
        bail!("协议响应无效")
    }
}

// IDs increase with enqueue order. Index by ID so progress events don't scan the queue.
type Jobs = Arc<Mutex<BTreeMap<u64, TransferJob>>>;

fn emit_queue(jobs: &Jobs, ev_tx: &mpsc::UnboundedSender<String>) {
    let list = jobs.lock().unwrap();
    let arr: Vec<Value> = list.values().map(TransferJob::to_json).collect();
    let _ = ev_tx.send(format!("fileTransfers {}", Value::Array(arr)));
}

fn emit_job(jobs: &Jobs, ev_tx: &mpsc::UnboundedSender<String>, id: u64) {
    if let Some(job) = jobs.lock().unwrap().get(&id) {
        let _ = ev_tx.send(format!("fileJob {}", job.to_json()));
    }
}

pub async fn run(
    c: &Connection,
    mut actions: mpsc::Receiver<String>,
    event: &Event<'_>,
) -> Result<()> {
    let handshake = timeout(
        Duration::from_secs(10),
        rpc_v2(c, json!({"Handshake": {"version": FILES_PROTOCOL_VERSION}}), 0),
    )
    .await;

    let (remote_platform, remote_home) = match handshake {
        Ok(Ok(info)) => {
            let platform = info["platform"].as_str().unwrap_or("unix").to_owned();
            let home = info["home"].as_str().unwrap_or("/").to_owned();
            event(&format!("fileReady {info}"), &[])?;
            (platform, home)
        }
        Ok(Err(_)) => {
            if let Some(quinn::ConnectionError::ApplicationClosed(close)) = c.close_reason()
                && close.reason.as_ref() == b"consent"
            {
                bail!("对端未授权或协助验证码无效");
            }
            event(
                &format!(
                    "fileIncompatible 对端客户端版本较旧，不支持新版文件协议（v{FILES_PROTOCOL_VERSION}），请升级对端 GDesk。"
                ),
                &[],
            )?;
            return Ok(());
        }
        Err(_) => {
            event(
                &format!(
                    "fileIncompatible 对端未响应新版文件协议握手（v{FILES_PROTOCOL_VERSION}），请升级对端 GDesk。"
                ),
                &[],
            )?;
            return Ok(());
        }
    };

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<String>();
    let jobs = Jobs::default();
    let pending_conflicts: Arc<Mutex<HashMap<u64, oneshot::Sender<(String, Option<String>, bool)>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let (xfer_tx, mut xfer_rx) = mpsc::unbounded_channel::<u64>();

    // Android requests its saved sort on fileReady. iOS expects an automatic home page.
    #[cfg(not(target_os = "android"))]
    {
        let init_dir = remote_home.clone();
        let init_conn = c.clone();
        let init_ev = ev_tx.clone();
        tokio::spawn(async move {
            match rpc_v2(
                &init_conn,
                json!({
                    "ListPage": {
                        "dir": init_dir,
                        "sort": {"column": "Name", "ascending": true},
                        "offset": 0,
                        "limit": 200
                    }
                }),
                0,
            )
            .await
            {
                Ok(mut page) => {
                    page["append"] = json!(false);
                    let _ = init_ev.send(format!("filePage {page}"));
                }
                Err(e) => {
                    let _ = init_ev.send(format!("fileError {e}"));
                }
            }
        });
    }

    // Dedicated background transfer worker
    let w_conn = c.clone();
    let w_jobs = jobs.clone();
    let w_conflicts = pending_conflicts.clone();
    let w_ev = ev_tx.clone();
    let worker = tokio::spawn(async move {
        let mut q = VecDeque::new();
        while let Some(id) = xfer_rx.recv().await {
            q.push_back(id);
            while let Ok(next) = xfer_rx.try_recv() {
                q.push_back(next);
            }
            while let Some(job_id) = q.pop_front() {
                run_transfer_job(&w_conn, &w_jobs, &w_conflicts, &w_ev, job_id).await;
                while let Ok(next) = xfer_rx.try_recv() {
                    q.push_back(next);
                }
            }
        }
    });

    let mut op_tasks = tokio::task::JoinSet::new();
    let res: Result<()> = loop {
        tokio::select! {
            biased;
            reason = c.closed() => {
                let _ = event("fileDisconnected 远程连接已断开，进行中的传输已停止（未完成文件未覆盖原文件）", &[]);
                break Err(reason.into());
            }
            Some(msg) = ev_rx.recv() => event(&msg, &[])?,
            line = actions.recv() => {
                let Some(line) = line else { break Ok(()) };
                let Ok(cmd) = serde_json::from_str::<Value>(&line) else { continue };
                match cmd["op"].as_str().unwrap_or("") {
                    "list" => {
                        let dir = cmd["dir"].as_str().unwrap_or(&remote_home).to_owned();
                        let col = cmd["column"].as_str().unwrap_or("Name").to_owned();
                        let asc = cmd["ascending"].as_bool().unwrap_or(true);
                        let offset = cmd["offset"].as_u64().unwrap_or(0) as usize;
                        let limit = cmd["limit"].as_u64().unwrap_or(200) as usize;
                        let request = cmd["request"].as_u64();
                        let append = cmd["append"].as_bool().unwrap_or(false);
                        let conn = c.clone();
                        let ev = ev_tx.clone();
                        op_tasks.spawn(async move {
                            match rpc_v2(
                                &conn,
                                json!({
                                    "ListPage": {
                                        "dir": dir,
                                        "sort": {"column": col, "ascending": asc},
                                        "offset": offset,
                                        "limit": limit
                                    }
                                }),
                                0,
                            ).await {
                                Ok(mut page) => {
                                    page["append"] = json!(append);
                                    if let Some(id) = request { page["request"] = json!(id); }
                                    let _ = ev.send(format!("filePage {page}"));
                                }
                                Err(e) => {
                                    let msg = match request {
                                        Some(id) => format!("fileListError {id} {e}"),
                                        None => format!("fileError {e}"),
                                    };
                                    let _ = ev.send(msg);
                                }
                            }
                        });
                    }
                    "mkdir" => {
                        let path = cmd["path"].as_str().unwrap_or("").to_owned();
                        let conn = c.clone();
                        let ev = ev_tx.clone();
                        op_tasks.spawn(async move {
                            match rpc_v2(&conn, json!({"Mkdir": {"path": path}}), 0).await {
                                Ok(_) => { let _ = ev.send("fileNotice 已创建文件夹".into()); }
                                Err(e) => { let _ = ev.send(format!("fileError {e}")); }
                            }
                        });
                    }
                    "rename" => {
                        let src = cmd["src"].as_str().unwrap_or("").to_owned();
                        let dst = cmd["dst"].as_str().unwrap_or("").to_owned();
                        let conn = c.clone();
                        let ev = ev_tx.clone();
                        op_tasks.spawn(async move {
                            match rpc_v2(&conn, json!({"Rename": {"src": src, "dst": dst}}), 0).await {
                                Ok(_) => { let _ = ev.send("fileNotice 重命名成功".into()); }
                                Err(e) => { let _ = ev.send(format!("fileError {e}")); }
                            }
                        });
                    }
                    "delete" => {
                        let paths: Vec<String> = cmd["paths"]
                            .as_array()
                            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
                            .unwrap_or_default();
                        let conn = c.clone();
                        let ev = ev_tx.clone();
                        op_tasks.spawn(async move {
                            let mut ok = 0usize;
                            let mut err = None;
                            for path in paths {
                                match rpc_v2(&conn, json!({"Delete": {"path": path, "recursive": true}}), 0).await {
                                    Ok(_) => ok += 1,
                                    Err(e) => err = Some(e.to_string()),
                                }
                            }
                            match err {
                                None => { let _ = ev.send(format!("fileNotice 已删除 {ok} 项")); }
                                Some(e) => { let _ = ev.send(format!("fileError 已删除 {ok} 项，部分失败：{e}")); }
                            }
                        });
                    }
                    "upload" => {
                        let mkdirs: Vec<String> = cmd["mkdirs"]
                            .as_array()
                            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
                            .unwrap_or_default();
                        let items: Vec<Value> = cmd["items"].as_array().cloned().unwrap_or_default();
                        let batch = Arc::new(Mutex::new(None));
                        let conflict_mode = cmd["conflict"].as_str().unwrap_or("Ask").to_owned();
                        let conn = c.clone();
                        let jobs_ref = jobs.clone();
                        let xtx = xfer_tx.clone();
                        let ev = ev_tx.clone();
                        op_tasks.spawn(async move {
                            for d in mkdirs {
                                let _ = rpc_v2(&conn, json!({"Mkdir": {"path": d}}), -10).await;
                            }
                            let mut ids = Vec::new();
                            {
                                let mut list = jobs_ref.lock().unwrap();
                                for item in items {
                                    let local = item["local"].as_str().unwrap_or("").to_owned();
                                    let remote = item["remote"].as_str().unwrap_or("").to_owned();
                                    let name = item["name"].as_str().unwrap_or("file").to_owned();
                                    let size = std::fs::metadata(&local).map(|m| m.len()).unwrap_or(0);
                                    let id = NEXT_JOB_ID.fetch_add(1, Ordering::Relaxed);
                                    ids.push(id);
                                    list.insert(id, TransferJob {
                                        id,
                                        upload: true,
                                        src_path: local,
                                        dst_path: remote,
                                        display_name: name,
                                        rel_path: String::new(),
                                        is_batch: false,
                                        total_bytes: size,
                                        done_bytes: 0,
                                        speed_bps: 0.0,
                                        status: "queued".into(),
                                        error: None,
                                        note: None,
                                        final_path: None,
                                        conflict_info: None,
                                        conflict_mode: conflict_mode.clone(),
                                        batch: batch.clone(),
                                        save_as_name: None,
                                        cancelled: watch::channel(false).0,
                                    });
                                }
                            }
                            emit_queue(&jobs_ref, &ev);
                            for id in ids {
                                let _ = xtx.send(id);
                            }
                        });
                    }
                    "download" => {
                        let items: Vec<Value> = cmd["items"].as_array().cloned().unwrap_or_default();
                        let local_dir = PathBuf::from(cmd["local_dir"].as_str().unwrap_or(""));
                        // Optional controller-local correlation; this field is never sent over QUIC.
                        let request = cmd["request"].as_str().filter(|s| s.len() <= 64).map(str::to_owned);
                        let is_batch = cmd["is_batch"].as_bool().unwrap_or(items.len() > 1);
                        let batch = Arc::new(Mutex::new(None));
                        let conflict_mode = cmd["conflict"].as_str().unwrap_or("Ask").to_owned();
                        let conn = c.clone();
                        let plat = remote_platform.clone();
                        let jobs_ref = jobs.clone();
                        let xtx = xfer_tx.clone();
                        let ev = ev_tx.clone();
                        op_tasks.spawn(async move {
                            let mut ids = Vec::new();
                            for item in items {
                                let remote = item["remote"].as_str().unwrap_or("").to_owned();
                                let is_dir = item["is_dir"].as_bool().unwrap_or(false);
                                let leaf = item["name"].as_str().unwrap_or("file").to_owned();
                                if let Err(e) = protocol::validate_leaf_name(&leaf, true) {
                                    let _ = ev.send(format!("fileError 拒绝不安全的文件名「{leaf}」：{e}"));
                                    continue;
                                }
                                let first_id = ids.len();
                                let mut empty_dirs: Vec<Vec<String>> = Vec::new();
                                let mut failed = false;
                                if is_dir {
                                    match rpc_v2(&conn, json!({"WalkTree": {"path": remote}}), -10).await {
                                        Ok(tree) => {
                                            if let Some(arr) = tree.as_array() {
                                                if let Err(e) = std::fs::create_dir_all(local_dir.join(&leaf)) {
                                                    let _ = ev.send(format!("fileError 无法创建接收目录：{e}"));
                                                    failed = true;
                                                }
                                                let mut list = jobs_ref.lock().unwrap();
                                                for node in arr {
                                                    let segs: Vec<String> = node["rel_path"]
                                                        .as_array()
                                                        .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
                                                        .unwrap_or_default();
                                                    if segs
                                                        .iter()
                                                        .any(|s| protocol::validate_leaf_name(s, true).is_err())
                                                    {
                                                        failed = true;
                                                        let _ = ev.send("fileError 远端返回了非法相对路径，已跳过".into());
                                                        continue;
                                                    }
                                                    if node["is_dir"].as_bool().unwrap_or(false) {
                                                        let mut d = local_dir.join(&leaf);
                                                        for s in &segs { d.push(s); }
                                                        if let Err(e) = std::fs::create_dir_all(&d) {
                                                            let _ = ev.send(format!("fileError 无法创建接收子目录：{e}"));
                                                            failed = true;
                                                        } else if request.is_some() {
                                                            empty_dirs.push(segs);
                                                        }
                                                        continue;
                                                    }
                                                    if segs.is_empty() {
                                                        continue;
                                                    }
                                                    let mut r_src = remote.clone();
                                                    let mut l_dst = local_dir.join(&leaf);
                                                    for s in &segs {
                                                        r_src = path_join_remote(&r_src, s, &plat);
                                                        l_dst.push(s);
                                                    }
                                                    let rel = format!("{leaf}/{}", segs.join("/"));
                                                    let id = NEXT_JOB_ID.fetch_add(1, Ordering::Relaxed);
                                                    ids.push(id);
                                                    list.insert(id, TransferJob {
                                                        id,
                                                        upload: false,
                                                        src_path: r_src,
                                                        dst_path: l_dst.to_string_lossy().into_owned(),
                                                        display_name: rel.clone(),
                                                        rel_path: rel,
                                                        is_batch: true,
                                                        total_bytes: node["size"].as_u64().unwrap_or(0),
                                                        done_bytes: 0,
                                                        speed_bps: 0.0,
                                                        status: "queued".into(),
                                                        error: None,
                                                        note: None,
                                                        final_path: None,
                                                        conflict_info: None,
                                                        conflict_mode: conflict_mode.clone(),
                                                        batch: batch.clone(),
                                                        save_as_name: None,
                                                        cancelled: watch::channel(false).0,
                                                    });
                                                }
                                            } else {
                                                failed = true;
                                                let _ = ev.send("fileError 对端返回的目录内容无效".into());
                                            }
                                        }
                                        Err(e) => {
                                            failed = true;
                                            let _ = ev.send(format!("fileError 展开远端目录失败：{e}"));
                                        }
                                    }
                                } else {
                                    let l_dst = local_dir.join(&leaf);
                                    let id = NEXT_JOB_ID.fetch_add(1, Ordering::Relaxed);
                                    ids.push(id);
                                    jobs_ref.lock().unwrap().insert(id, TransferJob {
                                        id,
                                        upload: false,
                                        src_path: remote,
                                        dst_path: l_dst.to_string_lossy().into_owned(),
                                        display_name: leaf.clone(),
                                        rel_path: leaf.clone(),
                                        is_batch,
                                        total_bytes: item["size"].as_u64().unwrap_or(0),
                                        done_bytes: 0,
                                        speed_bps: 0.0,
                                        status: "queued".into(),
                                        error: None,
                                        note: None,
                                        final_path: None,
                                        conflict_info: None,
                                        conflict_mode: conflict_mode.clone(),
                                        batch: batch.clone(),
                                        save_as_name: None,
                                        cancelled: watch::channel(false).0,
                                    });
                                }
                                if is_dir && let Some(req) = request.as_ref() {
                                    let payload = json!({"request": req, "name": leaf, "ids": &ids[first_id..],
                                                         "directories": empty_dirs, "failed": failed});
                                    let _ = ev.send(format!("fileDownloadQueued {payload}"));
                                }
                            }
                            emit_queue(&jobs_ref, &ev);
                            for id in ids {
                                let _ = xtx.send(id);
                            }
                        });
                    }
                    "conflict" => {
                        let id = cmd["job_id"].as_u64().unwrap_or(0);
                        let decision = cmd["decision"].as_str().unwrap_or("Skip").to_owned();
                        let save_as = cmd["save_as"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
                        let apply_all = cmd["apply_all"].as_bool().unwrap_or(false);
                        if let Some(tx) = pending_conflicts.lock().unwrap().remove(&id) {
                            let _ = tx.send((decision, save_as, apply_all));
                        }
                    }
                    "cancel" => {
                        let id = cmd["job_id"].as_u64().unwrap_or(0);
                        if let Some(tx) = pending_conflicts.lock().unwrap().remove(&id) {
                            let _ = tx.send(("Cancel".into(), None, false));
                        }
                        {
                            let mut list = jobs.lock().unwrap();
                            if let Some(j) = list.get_mut(&id) {
                                j.cancelled.send_replace(true);
                                if j.status == "queued" {
                                    j.status = "cancelled".into();
                                }
                            }
                        }
                        emit_job(&jobs, &ev_tx, id);
                    }
                    "retry" => {
                        let id = cmd["job_id"].as_u64().unwrap_or(0);
                        let requeue = {
                            let mut list = jobs.lock().unwrap();
                            if let Some(j) = list.get_mut(&id)
                                && (j.status == "failed" || j.status == "cancelled")
                            {
                                j.cancelled.send_replace(false);
                                j.batch = Arc::default();
                                j.status = "queued".into();
                                j.error = None;
                                j.note = None;
                                j.speed_bps = 0.0;
                                true
                            } else {
                                false
                            }
                        };
                        if requeue {
                            emit_job(&jobs, &ev_tx, id);
                            let _ = xfer_tx.send(id);
                        }
                    }
                    "clear_finished" => {
                        jobs.lock().unwrap().retain(|_, j| {
                            j.status == "queued" || j.status == "running" || j.status == "conflict"
                        });
                        emit_queue(&jobs, &ev_tx);
                    }
                    _ => {}
                }
            }
            Some(_) = op_tasks.join_next(), if !op_tasks.is_empty() => {}
        }
    };

    worker.abort();
    op_tasks.abort_all();
    res
}

async fn run_transfer_job(
    c: &Connection,
    jobs: &Jobs,
    pending_conflicts: &Arc<Mutex<HashMap<u64, oneshot::Sender<(String, Option<String>, bool)>>>>,
    ev_tx: &mpsc::UnboundedSender<String>,
    job_id: u64,
) {
    let snapshot = {
        let mut list = jobs.lock().unwrap();
        let Some(j) = list.get_mut(&job_id) else {
            return;
        };
        if j.status != "queued" {
            return;
        }
        if *j.cancelled.borrow() {
            j.status = "cancelled".into();
            return;
        }
        j.status = "running".into();
        j.error = None;
        j.conflict_info = None;
        j.clone()
    };
    emit_job(jobs, ev_tx, job_id);

    let batch_conflict = &snapshot.batch;
    let effective_conflict = batch_conflict
        .lock()
        .unwrap()
        .clone()
        .unwrap_or_else(|| snapshot.conflict_mode.clone());

    let result = if snapshot.upload {
        execute_upload(
            c,
            jobs,
            pending_conflicts,
            batch_conflict,
            ev_tx,
            &snapshot,
            effective_conflict,
        )
        .await
    } else {
        execute_download(
            c,
            jobs,
            pending_conflicts,
            batch_conflict,
            ev_tx,
            &snapshot,
            effective_conflict,
        )
        .await
    };

    let mut download_ready_event = None;
    {
        let mut list = jobs.lock().unwrap();
        if let Some(j) = list.get_mut(&job_id) {
            j.speed_bps = 0.0;
            j.conflict_info = None;
            match result {
                Ok(Outcome::Completed { final_path, note }) => {
                    j.done_bytes = j.total_bytes;
                    j.status = "completed".into();
                    j.final_path = Some(final_path.clone());
                    if note.is_some() {
                        j.note = note;
                    }
                    if !j.upload {
                        download_ready_event = Some(format!(
                            "fileDownloadReady {}",
                            json!({
                                "job_id": j.id,
                                "display_name": j.display_name,
                                "local_path": final_path,
                                "rel_path": j.rel_path,
                                "is_batch": j.is_batch,
                            })
                        ));
                    }
                }
                Ok(Outcome::Skipped) => {
                    j.status = "skipped".into();
                }
                Ok(Outcome::Cancelled) => {
                    j.status = "cancelled".into();
                }
                Err(e) => {
                    if *j.cancelled.borrow() {
                        j.status = "cancelled".into();
                    } else {
                        j.status = "failed".into();
                        j.error = Some(e.to_string());
                    }
                }
            }
        }
    }
    emit_job(jobs, ev_tx, job_id);
    if let Some(ev) = download_ready_event {
        let _ = ev_tx.send(ev);
    }
}

enum Outcome {
    Completed {
        final_path: String,
        note: Option<String>,
    },
    Skipped,
    Cancelled,
}

async fn wait_conflict(
    jobs: &Jobs,
    pending_conflicts: &Arc<Mutex<HashMap<u64, oneshot::Sender<(String, Option<String>, bool)>>>>,
    batch_conflict: &Arc<Mutex<Option<String>>>,
    ev_tx: &mpsc::UnboundedSender<String>,
    job_id: u64,
    info: Value,
) -> (String, Option<String>) {
    let (tx, rx) = oneshot::channel();
    {
        let mut pending = pending_conflicts.lock().unwrap();
        pending.insert(job_id, tx);
        let mut list = jobs.lock().unwrap();
        if let Some(j) = list.get_mut(&job_id) {
            if *j.cancelled.borrow() {
                pending.remove(&job_id);
                return ("Cancel".into(), None);
            }
            j.status = "conflict".into();
            j.conflict_info = Some(info);
        }
    }
    emit_job(jobs, ev_tx, job_id);

    let (decision, save_as, apply_all) = rx.await.unwrap_or(("Cancel".into(), None, false));
    if apply_all && matches!(decision.as_str(), "Skip" | "Overwrite" | "SaveAs") {
        *batch_conflict.lock().unwrap() = Some(decision.clone());
    }
    {
        let mut list = jobs.lock().unwrap();
        if let Some(j) = list.get_mut(&job_id) {
            j.status = "running".into();
            j.conflict_info = None;
        }
    }
    emit_job(jobs, ev_tx, job_id);
    (decision, save_as)
}

async fn execute_upload(
    c: &Connection,
    jobs: &Jobs,
    pending_conflicts: &Arc<Mutex<HashMap<u64, oneshot::Sender<(String, Option<String>, bool)>>>>,
    batch_conflict: &Arc<Mutex<Option<String>>>,
    ev_tx: &mpsc::UnboundedSender<String>,
    snapshot: &TransferJob,
    initial_conflict: String,
) -> Result<Outcome> {
    let mut conflict = initial_conflict;
    let mut save_as_name = snapshot.save_as_name.clone();

    loop {
        if *snapshot.cancelled.borrow() {
            return Ok(Outcome::Cancelled);
        }
        let mut file = tokio::fs::File::open(&snapshot.src_path).await?;
        let meta = file.metadata().await?;
        let size = meta.len();
        let modified_ns = meta.modified().ok().and_then(system_time_to_unix_ns);
        {
            let mut list = jobs.lock().unwrap();
            if let Some(j) = list.get_mut(&snapshot.id) {
                j.total_bytes = size;
            }
        }

        let (mut s, mut b) = tokio::select! {
            biased;
            _ = wait_transfer_cancel(&snapshot.cancelled) => return Ok(Outcome::Cancelled),
            result = c.open_bi() => result?,
        };
        let _ = s.set_priority(-10);
        // Cancel before committing the verified hash. If the hash has already
        // been sent, wait for the peer's definitive result instead of falsely
        // claiming that a committed remote file was undone.
        macro_rules! upload_io {
            ($io:expr) => {
                tokio::select! {
                    biased;
                    _ = wait_transfer_cancel(&snapshot.cancelled) => {
                        let _ = s.reset(1u32.into());
                        let _ = b.stop(1u32.into());
                        return Ok(Outcome::Cancelled);
                    }
                    result = $io => result?,
                }
            };
        }
        let request = json!({
            "FileV2": {
                "PutFile": {
                    "dst": snapshot.dst_path,
                    "size": size,
                    "modified_ns": modified_ns,
                    "conflict": conflict,
                    "save_as_name": save_as_name,
                }
            }
        }).to_string();
        upload_io!(write(&mut s, &request));
        let reply = upload_io!(read(&mut b));
        if reply == Value::String("Skipped".into()) {
            let _ = s.finish();
            return Ok(Outcome::Skipped);
        }
        if let Some(err) = reply.get("Err").and_then(Value::as_str) {
            let _ = s.finish();
            bail!("{err}");
        }
        if let Some(conf) = reply.get("Conflict") {
            let _ = s.finish();
            let (dec, custom) = wait_conflict(
                jobs,
                pending_conflicts,
                batch_conflict,
                ev_tx,
                snapshot.id,
                conf.clone(),
            )
            .await;
            match dec.as_str() {
                "Skip" => return Ok(Outcome::Skipped),
                "Cancel" => return Ok(Outcome::Cancelled),
                "Overwrite" => conflict = "Overwrite".into(),
                "SaveAs" => {
                    conflict = "SaveAs".into();
                    save_as_name = custom;
                }
                _ => return Ok(Outcome::Cancelled),
            }
            continue;
        }
        let Some(ready) = reply.get("Ready") else {
            bail!("远端上传响应无效");
        };
        let resume_offset = ready["resume_offset"].as_u64().unwrap_or(0);
        let resume_hash = ready["resume_hash"].as_str().map(str::to_owned);
        let mut note = ready["restarted_note"].as_str().map(str::to_owned);

        let (start_offset, mut hasher) =
            if resume_offset > 0 && resume_offset <= size && resume_hash.is_some() {
                let h = upload_io!(hash_prefix(&mut file, resume_offset));
                if Some(h.finalize().to_hex().to_string()) == resume_hash {
                    let resume = json!({"Resume": {"offset": resume_offset}}).to_string();
                    upload_io!(write(&mut s, &resume));
                    note = Some(format!("已校验断点，从 {resume_offset} B 续传"));
                    (resume_offset, h)
                } else {
                    let reason = "源文件已变化，校验不匹配，已从头重试".to_owned();
                    let restart = json!({"Restart": {"reason": reason}}).to_string();
                    upload_io!(write(&mut s, &restart));
                    file.seek(std::io::SeekFrom::Start(0)).await?;
                    note = Some(reason);
                    (0, blake3::Hasher::new())
                }
            } else {
                let resume = json!({"Resume": {"offset": 0}}).to_string();
                upload_io!(write(&mut s, &resume));
                (0, blake3::Hasher::new())
            };

        file.seek(std::io::SeekFrom::Start(start_offset)).await?;
        let mut done = start_offset;
        let mut left = size - start_offset;
        let mut buf = vec![0u8; STREAM_CHUNK];
        let start_at = Instant::now();
        let mut last_emit = start_at;
        let mut sent_bytes = 0u64;

        {
            let mut list = jobs.lock().unwrap();
            if let Some(j) = list.get_mut(&snapshot.id) {
                j.done_bytes = done;
                j.note = note.clone();
            }
        }
        emit_job(jobs, ev_tx, snapshot.id);

        while left > 0 {
            let n = (left as usize).min(buf.len());
            upload_io!(file.read_exact(&mut buf[..n]));
            hasher.update(&buf[..n]);
            upload_io!(s.write_all(&buf[..n]));
            left -= n as u64;
            done += n as u64;
            sent_bytes += n as u64;
            if last_emit.elapsed().as_millis() >= 180 || left == 0 {
                let speed = sent_bytes as f64 / start_at.elapsed().as_secs_f64().max(0.001);
                {
                    let mut list = jobs.lock().unwrap();
                    if let Some(j) = list.get_mut(&snapshot.id) {
                        j.done_bytes = done;
                        j.speed_bps = speed;
                    }
                }
                emit_job(jobs, ev_tx, snapshot.id);
                last_emit = Instant::now();
            }
        }

        if *snapshot.cancelled.borrow() {
            let _ = s.reset(1u32.into());
            let _ = b.stop(1u32.into());
            return Ok(Outcome::Cancelled);
        }
        let hash = hasher.finalize();
        // From this point the verified file may be committed remotely; wait
        // for the definitive response instead of reporting a false rollback.
        s.write_all(hash.as_bytes()).await?;
        s.finish()?;
        let fin = read(&mut b).await?;
        if let Some(path) = fin.get("Ok").and_then(Value::as_str) {
            return Ok(Outcome::Completed {
                final_path: path.to_owned(),
                note,
            });
        }
        bail!(
            "{}",
            fin.get("Err").and_then(Value::as_str).unwrap_or("上传校验失败")
        );
    }
}

// A peer can pause mid-chunk or never send its next reply. A per-job watch
// wakes the transfer immediately; cancelling must not require another packet.
async fn wait_transfer_cancel(cancel: &watch::Sender<bool>) {
    let mut rx = cancel.subscribe();
    let _ = rx.wait_for(|v| *v).await;
}

async fn execute_download(
    c: &Connection,
    jobs: &Jobs,
    pending_conflicts: &Arc<Mutex<HashMap<u64, oneshot::Sender<(String, Option<String>, bool)>>>>,
    batch_conflict: &Arc<Mutex<Option<String>>>,
    ev_tx: &mpsc::UnboundedSender<String>,
    snapshot: &TransferJob,
    initial_conflict: String,
) -> Result<Outcome> {
    let mut target = PathBuf::from(&snapshot.dst_path);
    if let Some(parent) = target.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let mut overwrite = false;
    if target.try_exists().unwrap_or(false) {
        match initial_conflict.as_str() {
            "Skip" => return Ok(Outcome::Skipped),
            "Overwrite" => overwrite = true,
            "SaveAs" => target = find_unique_local_path(&target),
            _ => {
                let meta = tokio::fs::symlink_metadata(&target).await.ok();
                let suggested = find_unique_local_path(&target)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("copy")
                    .to_owned();
                let (dec, custom) = wait_conflict(
                    jobs,
                    pending_conflicts,
                    batch_conflict,
                    ev_tx,
                    snapshot.id,
                    json!({
                        "existing_size": meta.as_ref().map(|m| m.len()),
                        "existing_modified": meta.as_ref().and_then(|m| m.modified().ok()).and_then(system_time_to_unix_secs),
                        "suggested_name": suggested,
                    }),
                )
                .await;
                match dec.as_str() {
                    "Skip" => return Ok(Outcome::Skipped),
                    "Cancel" => return Ok(Outcome::Cancelled),
                    "Overwrite" => overwrite = true,
                    "SaveAs" => {
                        if let Some(name) = custom
                            && let Some(parent) = target.parent()
                        {
                            protocol::validate_leaf_name(&name, true)?;
                            target = parent.join(name);
                            if target.try_exists().unwrap_or(false) {
                                target = find_unique_local_path(&target);
                            }
                        } else {
                            target = find_unique_local_path(&target);
                        }
                    }
                    _ => return Ok(Outcome::Cancelled),
                }
            }
        }
    }

    if *snapshot.cancelled.borrow() {
        return Ok(Outcome::Cancelled);
    }

    let (mut s, mut b) = tokio::select! {
        biased;
        _ = wait_transfer_cancel(&snapshot.cancelled) => return Ok(Outcome::Cancelled),
        result = c.open_bi() => result?,
    };
    let _ = s.set_priority(-10);
    macro_rules! stop_unstaged_on_cancel {
        ($io:expr) => {
            tokio::select! {
                biased;
                _ = wait_transfer_cancel(&snapshot.cancelled) => {
                    let _ = s.reset(1u32.into());
                    let _ = b.stop(1u32.into());
                    return Ok(Outcome::Cancelled);
                }
                result = $io => result?,
            }
        };
    }
    let request = json!({"FileV2": {"GetFile": {"src": snapshot.src_path}}}).to_string();
    stop_unstaged_on_cancel!(write(&mut s, &request));
    let init = stop_unstaged_on_cancel!(read(&mut b));
    let meta = if let Some(ok) = init.get("Ok") {
        ok
    } else {
        bail!(
            "{}",
            init.get("Err").and_then(Value::as_str).unwrap_or("远端打开文件失败")
        );
    };
    let size = meta["size"].as_u64().unwrap_or(0);
    let modified_ns = meta["modified_ns"].as_i64().map(i128::from);
    {
        let mut list = jobs.lock().unwrap();
        if let Some(j) = list.get_mut(&snapshot.id) {
            j.total_bytes = size;
        }
    }

    let (part_path, meta_path) = part_paths(&target);
    let mut note = None;
    let mut resume_offset = 0u64;
    let mut resume_hash = None;
    let mut resume_hasher: Option<blake3::Hasher> = None;

    let mut part_file = if part_path.try_exists().unwrap_or(false) {
        let stored: Option<Value> = tokio::fs::read(&meta_path)
            .await
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok());
        let part_len = tokio::fs::metadata(&part_path).await.map(|m| m.len()).unwrap_or(0);
        let matches = stored.as_ref().is_some_and(|m| {
            m["src_size"].as_u64() == Some(size)
                && modified_ns.is_some()
                && m["src_modified_ns"].as_i64().map(i128::from) == modified_ns
        });
        if matches && part_len > 0 && part_len <= size {
            let mut f = tokio::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&part_path)
                .await?;
            let h = hash_prefix(&mut f, part_len).await?;
            resume_offset = part_len;
            resume_hash = Some(h.finalize().to_hex().to_string());
            resume_hasher = Some(h);
            f
        } else {
            let _ = tokio::fs::remove_file(&part_path).await;
            let _ = tokio::fs::remove_file(&meta_path).await;
            if part_len > 0 {
                note = Some("无法校验源文件和偏移量，已从头重试".into());
            }
            let f = tokio::fs::OpenOptions::new()
                .create(true)
                .truncate(true)
                .read(true)
                .write(true)
                .open(&part_path)
                .await?;
            let _ = tokio::fs::write(
                &meta_path,
                json!({"src_size": size, "src_modified_ns": modified_ns.map(|n| n as i64)}).to_string(),
            )
            .await;
            f
        }
    } else {
        let f = tokio::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&part_path)
            .await?;
        let _ = tokio::fs::write(
            &meta_path,
            json!({"src_size": size, "src_modified_ns": modified_ns.map(|n| n as i64)}).to_string(),
        )
        .await;
        f
    };

    // Only an explicit cancel removes the staged download. Ordinary network
    // failure keeps the existing verified-resume metadata for a future retry.
    macro_rules! cancel_staged {
        () => {{
            drop(part_file);
            let _ = tokio::fs::remove_file(&part_path).await;
            let _ = tokio::fs::remove_file(&meta_path).await;
            let _ = s.reset(1u32.into());
            let _ = b.stop(1u32.into());
            return Ok(Outcome::Cancelled);
        }};
    }
    macro_rules! staged_io {
        ($io:expr) => {
            tokio::select! {
                biased;
                _ = wait_transfer_cancel(&snapshot.cancelled) => cancel_staged!(),
                result = $io => result?,
            }
        };
    }
    let resume_request = json!([resume_offset, resume_hash]).to_string();
    staged_io!(write(&mut s, &resume_request));
    let decision = staged_io!(read(&mut b));
    let (start_offset, mut hasher) = if let Some(res) = decision.get("Resume") {
        let off = res["offset"].as_u64().unwrap_or(0);
        ensure!(off <= size && off <= resume_offset, "对端续传偏移无效");
        if off > 0 {
            let h = if off == resume_offset
                && let Some(cached) = resume_hasher.take()
            {
                cached
            } else {
                hash_prefix(&mut part_file, off).await?
            };
            part_file.seek(std::io::SeekFrom::Start(off)).await?;
            note = Some(format!("已校验断点，从 {off} B 续传"));
            (off, h)
        } else {
            part_file.set_len(0).await?;
            part_file.seek(std::io::SeekFrom::Start(0)).await?;
            (0, blake3::Hasher::new())
        }
    } else if let Some(restart) = decision.get("Restart") {
        part_file.set_len(0).await?;
        part_file.seek(std::io::SeekFrom::Start(0)).await?;
        note = Some(
            restart["reason"]
                .as_str()
                .unwrap_or("源文件已变化，已从头重试")
                .to_owned(),
        );
        (0, blake3::Hasher::new())
    } else {
        bail!("对端断点响应无效");
    };

    {
        let mut list = jobs.lock().unwrap();
        if let Some(j) = list.get_mut(&snapshot.id) {
            j.done_bytes = start_offset;
            j.note = note.clone();
        }
    }
    emit_job(jobs, ev_tx, snapshot.id);

    let mut done = start_offset;
    let mut left = size
        .checked_sub(start_offset)
        .ok_or_else(|| anyhow::anyhow!("文件大小与续传偏移不匹配"))?;
    let mut buf = vec![0u8; STREAM_CHUNK];
    let start_at = Instant::now();
    let mut last_emit = start_at;
    let mut recv_bytes = 0u64;

    while left > 0 {
        let n = (left as usize).min(buf.len());
        staged_io!(b.read_exact(&mut buf[..n]));
        hasher.update(&buf[..n]);
        // Finish the local 256 KiB write rather than abandoning a blocking
        // filesystem task with an open handle (notably on Windows).
        part_file.write_all(&buf[..n]).await?;
        left -= n as u64;
        done += n as u64;
        recv_bytes += n as u64;
        if last_emit.elapsed().as_millis() >= 180 || left == 0 {
            let speed = recv_bytes as f64 / start_at.elapsed().as_secs_f64().max(0.001);
            {
                let mut list = jobs.lock().unwrap();
                if let Some(j) = list.get_mut(&snapshot.id) {
                    j.done_bytes = done;
                    j.speed_bps = speed;
                }
            }
            emit_job(jobs, ev_tx, snapshot.id);
            last_emit = Instant::now();
        }
    }

    let mut expected = [0u8; 32];
    staged_io!(b.read_exact(&mut expected));
    if &expected != hasher.finalize().as_bytes() {
        drop(part_file);
        let _ = tokio::fs::remove_file(&part_path).await;
        let _ = tokio::fs::remove_file(&meta_path).await;
        let _ = write(&mut s, "false").await;
        bail!("BLAKE3 校验失败");
    }
    part_file.sync_all().await?;
    if *snapshot.cancelled.borrow() {
        cancel_staged!();
    }
    drop(part_file);
    let _ = tokio::fs::remove_file(&meta_path).await;
    if !overwrite {
        ensure!(!target.try_exists()?, "目标文件已存在");
    }
    tokio::fs::rename(&part_path, &target).await?;
    let _ = write(&mut s, "true").await;
    let _ = s.finish();

    Ok(Outcome::Completed {
        final_path: target.to_string_lossy().into_owned(),
        note,
    })
}

//! Foreground Android clipboard bulk transport; never reads the system clipboard.
use super::*;
use std::path::{Path, PathBuf};

const IDLE: Duration = Duration::from_secs(20);
const LIMIT: u64 = 2 * 1024 * 1024 * 1024;
const CHUNK: usize = 64 * 1024;
const MAGIC: &[u8; 4] = b"GCF1";
pub(crate) enum Job {
    Fetch(PathBuf),
    Inline(u8, Vec<u8>),
    Files(Vec<(String, PathBuf)>),
}

fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 255
        && !s.ends_with(['.', ' '])
        && !s.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
        && !s.chars().any(char::is_control)
        && {
            let stem = s
                .split('.')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_uppercase();
            !matches!(
                stem.as_str(),
                "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
            ) && !["COM", "LPT"].iter().any(|&p| {
                stem.strip_prefix(p).is_some_and(|n| {
                    matches!(
                        n,
                        "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                    )
                })
            })
        }
}

struct Staging {
    paths: Vec<PathBuf>,
    published: bool,
}
impl Drop for Staging {
    fn drop(&mut self) {
        if !self.published {
            for p in &self.paths {
                let _ = std::fs::remove_file(p);
            }
        }
    }
}

pub(crate) async fn run(
    c: &quinn::Connection,
    mut jobs: mpsc::Receiver<(u64, Job)>,
    mut cancel: tokio::sync::watch::Receiver<u64>,
    event: &Event<'_>,
) {
    let mut control = None;
    while let Some((epoch, job)) = jobs.recv().await {
        if control.is_none() {
            match opt_in(c).await {
                Ok(streams) => control = Some(streams),
                Err(_) => {
                    let _ = event("media 6", "剪贴板协商失败，请重试".as_bytes());
                    continue;
                }
            }
        }
        let result = tokio::select! {
            biased;
            _ = cancel.wait_for(|current| *current != epoch) => None,
            r = timeout(Duration::from_secs(3600), transfer(c, job, event)) => Some(r),
        };
        match result {
            Some(Ok(Ok(()))) => {}
            None => { let _ = event("media 6", "已取消剪贴板传输".as_bytes()); }
            _ => { let _ = event("media 6", "剪贴板传输失败或超时，请重试".as_bytes()); }
        }
    }
}

async fn transfer(c: &quinn::Connection, job: Job, event: &Event<'_>) -> Result<()> {
    let relay = c.remote_address().ip().is_loopback();
    let rate = if relay { 0.75 } else { 3.0 } * 1024.0 * 1024.0;
    let mut progress = Progress::new(event);
    let (mut tx, mut rx) = timeout(IDLE, c.open_bi()).await??;
    tx.set_priority(-8)?;
    timeout(
        IDLE,
        tx.write_u8(if matches!(&job, Job::Fetch(_)) { 2 } else { 1 }),
    )
    .await??;
    ensure!(timeout(IDLE, rx.read_u8()).await?? == 1);
    match job {
        Job::Fetch(root) => {
            tx.finish()?;
            match timeout(IDLE, rx.read_u8()).await?? {
                32 => receive_files(&mut rx, &root, event, &mut progress).await?,
                kind @ (1 | 2) => {
                    let n = timeout(IDLE, rx.read_u32()).await?? as usize;
                    ensure!(n <= if kind == 1 { 300000 } else { 32 * 1024 * 1024 });
                    let mut bytes = vec![0; n];
                    for part in bytes.chunks_mut(CHUNK) {
                        timeout(IDLE, rx.read_exact(part)).await??;
                        progress.add(part.len());
                    }
                    ensure!(timeout(IDLE, rx.read_chunk(1, true)).await??.is_none());
                    event(&format!("media {}", 8 | kind), &bytes)?;
                }
                _ => anyhow::bail!("Unsupported clipboard payload"),
            }
        }
        Job::Inline(kind, data) => {
            ensure!(matches!(kind, 1 | 2) && data.len() <= 8 * 1024 * 1024);
            timeout(IDLE, tx.write_u8(kind)).await??;
            timeout(IDLE, tx.write_u32(data.len() as u32)).await??;
            for part in data.chunks(CHUNK) {
                paced(&mut tx, part, rate).await?;
                progress.add(part.len());
            }
            tx.finish()?;
            ensure!(timeout(IDLE, rx.read_u8()).await?? == 2);
            event("media 6", "已发送剪贴板".as_bytes())?;
        }
        Job::Files(files) => {
            ensure!((1..=128).contains(&files.len()));
            // Java passes its own exclusively-created, private cache files, never provider paths.
            let mut opened = Vec::with_capacity(files.len());
            let mut total = 0;
            for (name, path) in files {
                ensure!(
                    valid_name(&name)
                        && path.is_absolute()
                        && tokio::fs::symlink_metadata(&path).await?.is_file()
                );
                let f = tokio::fs::File::open(path).await?;
                let len = f.metadata().await?.len();
                total = bounded(total, len)?;
                opened.push((name, f, len));
            }
            timeout(IDLE, tx.write_u8(32)).await??;
            timeout(IDLE, tx.write_all(MAGIC)).await??;
            timeout(IDLE, tx.write_u16(opened.len() as u16)).await??;
            let mut buf = vec![0; CHUNK];
            for (name, mut file, len) in opened {
                timeout(IDLE, tx.write_u16(name.len() as u16)).await??;
                timeout(IDLE, tx.write_u64(len)).await??;
                timeout(IDLE, tx.write_all(name.as_bytes())).await??;
                let mut left = len;
                while left > 0 {
                    let n = left.min(CHUNK as u64) as usize;
                    timeout(IDLE, file.read_exact(&mut buf[..n])).await??;
                    paced(&mut tx, &buf[..n], rate).await?;
                    progress.add(n);
                    left -= n as u64;
                }
                ensure!(file.read(&mut buf[..1]).await? == 0);
            }
            timeout(IDLE, tx.write_all(MAGIC)).await??;
            tx.finish()?;
            ensure!(timeout(IDLE, rx.read_u8()).await?? == 2);
            event("media 6", "已发送剪贴板文件".as_bytes())?;
        }
    }
    Ok(())
}

struct Progress<'a, 'b> {
    event: &'a Event<'b>,
    bytes: u64,
    next: tokio::time::Instant,
}
impl<'a, 'b> Progress<'a, 'b> {
    fn new(event: &'a Event<'b>) -> Self {
        Self { event, bytes: 0, next: tokio::time::Instant::now() }
    }
    fn add(&mut self, n: usize) {
        self.bytes += n as u64;
        let now = tokio::time::Instant::now();
        if now >= self.next {
            let _ = (self.event)(&format!("clip-progress {}", self.bytes), &[]);
            self.next = now + Duration::from_millis(400);
        }
    }
}

async fn paced(tx: &mut quinn::SendStream, bytes: &[u8], rate: f64) -> Result<()> {
    tokio::time::sleep(Duration::from_secs_f64(bytes.len() as f64 / rate)).await;
    timeout(IDLE, tx.write_all(bytes)).await??;
    Ok(())
}

fn bounded(total: u64, len: u64) -> Result<u64> {
    let sum = total
        .checked_add(len)
        .ok_or_else(|| anyhow::anyhow!("Clipboard size overflow"))?;
    ensure!(sum <= LIMIT);
    Ok(sum)
}

async fn receive_files(rx: &mut quinn::RecvStream, root: &Path, event: &Event<'_>, progress: &mut Progress<'_, '_>) -> Result<()> {
    use tokio::io::AsyncWriteExt;
    ensure!(root.is_absolute());
    tokio::fs::create_dir_all(root).await?;
    ensure!(tokio::fs::symlink_metadata(root).await?.is_dir());
    let cached = received_cache_bytes(root).await?;
    let mut marker = [0; 4];
    timeout(IDLE, rx.read_exact(&mut marker)).await??;
    ensure!(&marker == MAGIC);
    let count = timeout(IDLE, rx.read_u16()).await??;
    ensure!((1..=128).contains(&count));
    let mut guard = Staging {
        paths: Vec::new(),
        published: false,
    };
    let mut records = Vec::new();
    let mut names = std::collections::HashSet::new();
    let mut buf = vec![0; CHUNK];
    let mut total = 0;
    for _ in 0..count {
        let n = timeout(IDLE, rx.read_u16()).await?? as usize;
        let len = timeout(IDLE, rx.read_u64()).await??;
        total = bounded(total, len)?;
        bounded(cached, total)?;
        ensure!((1..=255).contains(&n));
        timeout(IDLE, rx.read_exact(&mut buf[..n])).await??;
        let name = std::str::from_utf8(&buf[..n])?.to_owned();
        ensure!(valid_name(&name) && names.insert(name.clone()));
        let id = hex::encode(rand::random::<[u8; 16]>());
        let path = root.join(&id);
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        guard.paths.push(path);
        let mut file = tokio::fs::File::from_std(file);
        let mut left = len;
        while left > 0 {
            let n = left.min(CHUNK as u64) as usize;
            timeout(IDLE, rx.read_exact(&mut buf[..n])).await??;
            timeout(IDLE, file.write_all(&buf[..n])).await??;
            progress.add(n);
            left -= n as u64;
        }
        timeout(IDLE, file.flush()).await??;
        records.push((id, name));
    }
    timeout(IDLE, rx.read_exact(&mut marker)).await??;
    ensure!(&marker == MAGIC && timeout(IDLE, rx.read_chunk(1, true)).await??.is_none());
    event("media 41", &serde_json::to_vec(&records)?)?;
    guard.published = true;
    Ok(())
}

async fn received_cache_bytes(root: &Path) -> Result<u64> {
    let mut entries = tokio::fs::read_dir(root).await?;
    let mut used = 0u64;
    while let Some(entry) = entries.next_entry().await? {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.len() != 32 || !name.bytes().all(|b| b.is_ascii_hexdigit())
            || !entry.file_type().await?.is_file()
        {
            continue;
        }
        let info = entry.metadata().await?;
        let expired = info.modified().ok().and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > Duration::from_secs(86_400));
        if !expired || tokio::fs::remove_file(entry.path()).await.is_err() {
            used = used.saturating_add(info.len());
        }
    }
    Ok(used)
}

#[test]
fn bulk_names_and_limits() {
    assert!(valid_name("文件.png"));
    for name in ["..", "./x", "a:b", "CON.txt", "LPT¹.txt", "a."] {
        assert!(!valid_name(name));
    }
    assert_eq!(bounded(LIMIT - 1, 1).unwrap(), LIMIT);
    assert!(bounded(LIMIT, 1).is_err() && bounded(u64::MAX, 1).is_err());
}

static OUT: Mutex<Option<(i64, Job)>> = Mutex::new(None);

pub(crate) fn clear(id: i64) {
    OUT.lock().unwrap().take_if(|entry| entry.0 == id);
}
pub(crate) fn take(id: i64) -> Option<Job> {
    OUT.lock()
        .unwrap()
        .take_if(|entry| entry.0 == id)
        .map(|v| v.1)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fun_gblg_udphole_Main_queueClipboardBulk(
    env: JNIEnv,
    _: JObject,
    id: i64,
    kind: i32,
    data: JByteArray,
) -> u8 {
    let limit = if kind == 2 {
        8 * 1024 * 1024
    } else {
        256 * 1024
    };
    if !matches!(env.get_array_length(&data), Ok(n) if n>0 && n<=limit) {
        return 0;
    }
    let Ok(data) = env.convert_byte_array(&data) else {
        return 0;
    };
    let job = match kind {
        0 => {
            let Ok(path) = String::from_utf8(data) else {
                return 0;
            };
            Job::Fetch(PathBuf::from(path))
        }
        1 | 2 => Job::Inline(kind as u8, data),
        32 => {
            let Ok(items) = serde_json::from_slice::<Vec<(String, PathBuf)>>(&data) else {
                return 0;
            };
            if !(1..=128).contains(&items.len()) {
                return 0;
            }
            Job::Files(items)
        }
        _ => return 0,
    };
    let active = ACTIVE.lock().unwrap();
    let Some((generation, tx)) = &*active else {
        return 0;
    };
    if *generation != id {
        return 0;
    }
    let mut out = OUT.lock().unwrap();
    if out.is_some() {
        return 0;
    }
    *out = Some((id, job));
    if tx.try_send(format!("clip-bulk {id}")).is_err() {
        *out = None;
        return 0;
    }
    1
}

async fn opt_in(c: &quinn::Connection) -> Result<(quinn::SendStream, quinn::RecvStream)> {
    let (mut tx, mut rx) = timeout(IDLE, c.open_bi()).await??;
    tx.set_priority(-2)?;
    timeout(IDLE, tx.write_all(b"CLP1")).await??;
    let mut hello = [0; 4];
    timeout(IDLE, rx.read_exact(&mut hello)).await??;
    ensure!(&hello == b"CLP1");
    // Explicit actions only: FILES opt-in, never text/image background sync.
    timeout(IDLE, tx.write_all(&[0, 0, 0, 0, 1, 32])).await??;
    Ok((tx, rx))
}

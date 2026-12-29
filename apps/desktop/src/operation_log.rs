//! Bounded, local-only operational history. Never put arbitrary error text,
//! protocol payloads, filenames, commands, credentials or remote addresses here.
use std::{fs::{self, File, OpenOptions}, io::{self, Read, Seek, SeekFrom, Write}, path::{Path, PathBuf}, time::Instant};

const MAX_BYTES: u64 = 1024 * 1024;
const BACKUPS: usize = 2;

pub(crate) fn timestamp() -> String {
    let now = time::OffsetDateTime::now_utc();
    format!("{}T{:02}:{:02}:{:02}.{:03}Z", now.date(), now.hour(), now.minute(), now.second(), now.millisecond())
}

#[derive(Clone, Debug)]
pub(crate) struct Context {
    path: PathBuf,
    side: &'static str,
    kind: &'static str,
    session: Option<String>,
    peer: Option<String>,
}

#[derive(Clone, Copy, Default, serde::Serialize)]
pub(crate) struct Detail {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub route: Option<&'static str>,
}

pub(crate) fn category(kind: protocol::Kind) -> &'static str {
    match kind {
        protocol::Kind::Desktop => "desktop",
        protocol::Kind::Assist => "assist",
        protocol::Kind::Files => "files",
        protocol::Kind::Terminal => "terminal",
        protocol::Kind::Tcp => "port_forward",
        protocol::Kind::Benchmark => "benchmark",
    }
}

fn peer_name(peer: &str) -> Option<String> {
    // A known device display name only; do not log an assist code, public key,
    // IP address, unknown peer id, URL or arbitrary path-like label.
    let trimmed = peer.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 48
        || trimmed.parse::<std::net::IpAddr>().is_ok()
        || !trimmed.chars().any(char::is_alphabetic)
        || !trimmed.chars().all(|c| c.is_alphanumeric() || matches!(c, ' ' | '_' | '-' | '.' | '(' | ')')) {
        return None;
    }
    Some(trimmed.to_owned())
}

fn correlation(sid: &str) -> String {
    blake3::hash(sid.as_bytes()).to_hex()[..16].to_owned()
}

#[derive(serde::Serialize)]
struct Entry<'a> {
    time: String,
    side: &'static str,
    category: &'static str,
    event: &'static str,
    result: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    session: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    peer: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    elapsed_ms: Option<u64>,
    #[serde(flatten)]
    detail: Detail,
}

impl Context {
    pub(crate) fn session(kind: protocol::Kind, caller: bool, sid: &str, peer: Option<&str>) -> Option<Self> {
        Self::production(if caller { "controller" } else { "host" }, category(kind), Some(correlation(sid)), peer.and_then(peer_name))
    }

    #[cfg(windows)]
    pub(crate) fn worker(kind: &'static str) -> Option<Self> {
        // A Windows user-context worker is a separate process, under the
        // interactive user's data directory. No ticket or pipe proof is logged.
        Self::production("host_worker", kind, Some(format!("{:016x}", rand::random::<u64>())), None)
    }

    pub(crate) fn system() -> Option<Self> {
        Self::production(if crate::service::is_host() { "host" } else { "client" }, "system", None, None)
    }

    fn production(side: &'static str, kind: &'static str, session: Option<String>, peer: Option<String>) -> Option<Self> {
        // Test harnesses inject a temp-directory context explicitly. Never write
        // to installed GDesk records while testing a protocol session.
        if cfg!(test) { return None; }
        let file = if crate::service::is_host() { "service.log" } else { "client.log" };
        Some(Self { path: crate::identity::home().join(file), side, kind, session, peer })
    }

    #[cfg(test)]
    pub(crate) fn test(path: PathBuf, kind: &'static str, side: &'static str) -> Self {
        Self { path, kind, side, session: Some("test".into()), peer: Some("Notebook".into()) }
    }

    pub(crate) fn write(&self, event: &'static str, result: &'static str, detail: Detail) {
        self.write_elapsed(event, result, detail, None);
    }

    fn write_elapsed(&self, event: &'static str, result: &'static str, detail: Detail, elapsed_ms: Option<u64>) {
        let entry = Entry {
            time: timestamp(), side: self.side, category: self.kind, event, result,
            session: self.session.as_deref(), peer: self.peer.as_deref(), elapsed_ms, detail,
        };
        // Failure to write a log is deliberately non-fatal to an operation.
        if let Ok(mut line) = serde_json::to_vec(&entry) {
            line.push(b'\n');
            let _ = append(&self.path, &line, MAX_BYTES, BACKUPS);
        }
    }
}

pub(crate) fn record(ctx: Option<&Context>, event: &'static str, result: &'static str, detail: Detail) {
    if let Some(ctx) = ctx { ctx.write(event, result, detail); }
}

pub(crate) fn status(ok: bool) -> &'static str { if ok { "success" } else { "failed" } }

/// Each accepted operation gets a final record even when its task is cancelled.
/// Only metadata of the operation is recorded, never input, output or errors.
pub(crate) struct Span {
    context: Option<Context>,
    event: &'static str,
    detail: Detail,
    started: Instant,
    finished: bool,
}

impl Span {
    pub(crate) fn start(context: Option<Context>, event: &'static str, detail: Detail) -> Self {
        record(context.as_ref(), event, "started", detail);
        Self { context, event, detail, started: Instant::now(), finished: false }
    }

    pub(crate) fn record(&self, event: &'static str, result: &'static str, detail: Detail) {
        record(self.context.as_ref(), event, result, detail);
    }

    pub(crate) fn connected(&mut self, detail: Detail) {
        self.record("connect", "success", detail);
        self.event = "disconnect";
        self.detail = detail;
    }

    pub(crate) fn finish(&mut self, result: &'static str) {
        if !self.finished {
            self.finished = true;
            if let Some(ctx) = &self.context {
                ctx.write_elapsed(self.event, result, self.detail, Some(self.started.elapsed().as_millis().min(u64::MAX as u128) as u64));
            }
        }
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        self.finish("interrupted");
    }
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

fn safe_file(path: &Path, append: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).create(true).append(append).write(!append);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Do not follow a reparse point (symlink) at a log or lock file.
        options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("not a regular log file"));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(io::Error::other("reparse point"));
        }
    }
    Ok(file)
}

fn append(path: &Path, line: &[u8], cap: u64, backups: usize) -> io::Result<()> {
    if line.len() as u64 > cap || backups == 0 { return Err(io::Error::other("invalid log limit")); }
    let parent = path.parent().ok_or_else(|| io::Error::other("no log directory"))?;
    fs::create_dir_all(parent)?;
    // Windows service/UI/workers may overlap. A separate OS file lock protects
    // the entire rotate+append, and is automatically released on process exit.
    // Do not block a session on a stalled/misconfigured log writer.
    static WRITERS: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _writer = WRITERS.lock().unwrap_or_else(|e| e.into_inner());
    let lock = safe_file(&sibling(path, ".lock"), false)?;
    let mut locked = false;
    for _ in 0..8 {
        if lock.try_lock().is_ok() { locked = true; break; }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    if !locked { return Err(io::Error::other("log busy")); }
    let mut file = safe_file(path, true)?;
    let length = file.metadata()?.len();
    let mut first = [0u8; 1];
    if length != 0 {
        file.seek(SeekFrom::Start(0))?;
        file.read_exact(&mut first)?;
    }
    // Leave a previous pre-structured service.log intact as one rotated backup.
    if length.saturating_add(line.len() as u64) > cap || (length != 0 && first != [b'{']) {
        drop(file);
        let oldest = sibling(path, &format!(".{backups}"));
        match fs::remove_file(&oldest) {
            Ok(()) => {},
            Err(e) if e.kind() == io::ErrorKind::NotFound => {},
            Err(e) => return Err(e),
        }
        for n in (1..backups).rev() {
            let from = sibling(path, &format!(".{n}"));
            let to = sibling(path, &format!(".{}", n + 1));
            match fs::rename(from, to) {
                Ok(()) => {},
                Err(e) if e.kind() == io::ErrorKind::NotFound => {},
                Err(e) => return Err(e),
            }
        }
        fs::rename(path, sibling(path, ".1"))?;
        file = safe_file(path, true)?;
    }
    file.write_all(line)?;
    // Keep rotation and append inside the lock guard lifetime.
    drop(file);
    drop(lock);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operation_rotation_is_bounded_and_preserves_recent_records() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("client.log");
        for i in 0..30 {
            append(&path, format!("{{{i:02}}}\n").as_bytes(), 15, 2)?;
        }
        for suffix in ["", ".1", ".2"] {
            assert!(fs::metadata(sibling(&path, suffix))?.len() <= 15);
        }
        assert!(fs::read_to_string(&path)?.contains("{29}"));
        assert!(!sibling(&path, ".3").exists());
        Ok(())
    }

    #[test]
    fn operation_log_connection_lifecycle_and_legacy_migration() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("service.log");
        fs::write(&path, b"legacy diagnostics\n")?;
        let log = Context::test(path.clone(), "desktop", "host");
        let mut span = Span::start(Some(log.clone()), "connect", Detail::default());
        span.connected(Detail { route: Some("lan"), ..Detail::default() });
        span.finish("closed");
        let mut rejected = Span::start(Some(log), "connect", Detail::default());
        rejected.finish("failed");
        let records = fs::read_to_string(&path)?;
        let lines: Vec<serde_json::Value> = records.lines().map(serde_json::from_str).collect::<Result<_, _>>()?;
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[0]["event"], "connect");
        assert_eq!(lines[0]["result"], "started");
        assert_eq!(lines[1]["event"], "connect");
        assert_eq!(lines[1]["route"], "lan");
        assert_eq!(lines[2]["event"], "disconnect");
        assert_eq!(lines[2]["result"], "closed");
        assert_eq!(lines[4]["event"], "connect");
        assert_eq!(lines[4]["result"], "failed");
        assert_eq!(fs::read(sibling(&path, ".1"))?, b"legacy diagnostics\n");
        Ok(())
    }

    #[test]
    fn operation_log_parallel_writes_are_complete_and_bounded() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("client.log");
        let log = Context::test(path.clone(), "files", "host");
        std::thread::scope(|scope| {
            for _ in 0..4 {
                let log = log.clone();
                scope.spawn(move || {
                    for _ in 0..20 {
                        log.write("upload", "success", Detail::default());
                    }
                });
            }
        });
        let records = fs::read_to_string(&path)?;
        assert_eq!(records.lines().count(), 80);
        for line in records.lines() { let _: serde_json::Value = serde_json::from_str(line)?; }
        Ok(())
    }
    #[test]
    fn operation_records_safe_fields_and_cancellation_only() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("client.log");
        let log = Context::test(path.clone(), "files", "controller");
        {
            let mut job = Span::start(Some(log.clone()), "upload", Detail { bytes: Some(20), ..Default::default() });
            job.finish("success");
        }
        drop(Span::start(Some(log), "download", Detail::default()));
        let rows: Vec<serde_json::Value> = fs::read_to_string(path)?.lines()
            .map(serde_json::from_str).collect::<Result<_, _>>()?;
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[1]["result"], "success");
        assert_eq!(rows[1]["bytes"], 20);
        assert_eq!(rows[3]["result"], "interrupted");
        for row in rows {
            assert!(row["time"].as_str().is_some_and(|s|s.contains('T') && s.ends_with('Z')));
            assert_eq!(row["peer"], "Notebook");
        }
        assert_eq!(peer_name("我的 MacBook-Air").as_deref(), Some("我的 MacBook-Air"));
        for bad in ["C:\\secret", "password=123", "abc\nlog", "127.0.0.1", "0123456789"] {
            assert_eq!(peer_name(bad), None);
        }
        Ok(())
    }
}

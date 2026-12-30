//! WinSCP-style dual-pane file manager protocol v2, sorting, metadata, and streaming transfers.
use crate::{
    preferences,
    tools::{self, Action, PanelRef},
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use quinn::{Connection, RecvStream, SendStream};
use serde::{Deserialize, Serialize};
use std::{
    cmp::Ordering,
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering as AtomicOrdering},
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    sync::{Semaphore, mpsc, oneshot},
};

pub const FILES_PROTOCOL_VERSION: u16 = 2;
pub const DEFAULT_PAGE_SIZE: usize = 200;
const STREAM_CHUNK: usize = 256 * 1024;
const PART_SUFFIX: &str = ".gdesk-part";
const PART_META_SUFFIX: &str = ".gdesk-part.meta";
const MAX_WALK_ITEMS: usize = 50_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SortColumn {
    #[default]
    Name,
    Size,
    Kind,
    Modified,
    Extension,
    Created,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SortSpec {
    pub column: SortColumn,
    pub ascending: bool,
}

impl Default for SortSpec {
    fn default() -> Self {
        Self {
            column: SortColumn::Name,
            ascending: true,
        }
    }
}

impl SortSpec {
    pub fn toggle(&mut self, column: SortColumn) {
        if self.column == column {
            self.ascending = !self.ascending;
        } else {
            self.column = column;
            self.ascending = match column {
                SortColumn::Modified | SortColumn::Created | SortColumn::Size => false,
                _ => true,
            };
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FileCategory {
    Folder,
    Image,
    Video,
    Audio,
    Pdf,
    Document,
    Spreadsheet,
    Presentation,
    Archive,
    Code,
    Executable,
    Generic,
}

impl FileCategory {
    pub fn label(self) -> &'static str {
        match self {
            Self::Folder => "文件夹",
            Self::Image => "图片",
            Self::Video => "视频",
            Self::Audio => "音频",
            Self::Pdf => "PDF",
            Self::Document => "文档",
            Self::Spreadsheet => "表格",
            Self::Presentation => "演示",
            Self::Archive => "压缩包",
            Self::Code => "代码",
            Self::Executable => "可执行文件",
            Self::Generic => "文件",
        }
    }
}

pub fn file_extension(name: &str, is_dir: bool) -> &str {
    if is_dir {
        return "";
    }
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return "";
    };
    if stem.is_empty() || ext.is_empty() {
        ""
    } else {
        ext
    }
}

pub fn classify_name(is_dir: bool, name: &str) -> FileCategory {
    if is_dir {
        return FileCategory::Folder;
    }
    let lower_name = name.to_ascii_lowercase();
    if matches!(
        lower_name.as_str(),
        "makefile" | "dockerfile" | "cmakelists.txt"
    ) {
        return FileCategory::Code;
    }
    let ext = file_extension(name, false).to_ascii_lowercase();
    if ext.is_empty() {
        return FileCategory::Generic;
    }
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "svg" | "ico" | "heic" | "heif"
        | "tif" | "tiff" | "raw" | "psd" | "avif" => FileCategory::Image,
        "mp4" | "mkv" | "avi" | "mov" | "wmv" | "flv" | "webm" | "m4v" | "mpeg" | "mpg"
        | "ts" | "3gp" => FileCategory::Video,
        "mp3" | "wav" | "flac" | "aac" | "ogg" | "m4a" | "wma" | "opus" | "aiff" | "mid"
        | "midi" => FileCategory::Audio,
        "pdf" => FileCategory::Pdf,
        "doc" | "docx" | "txt" | "md" | "markdown" | "rtf" | "odt" | "pages" | "log" | "tex"
        | "epub" | "wps" => FileCategory::Document,
        "xls" | "xlsx" | "csv" | "ods" | "numbers" | "tsv" | "xlsm" | "xlsb" => {
            FileCategory::Spreadsheet
        }
        "ppt" | "pptx" | "odp" | "key" | "pps" | "ppsx" => FileCategory::Presentation,
        "zip" | "rar" | "7z" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "lz4" | "cab"
        | "dmg" | "iso" | "pkg" | "deb" | "rpm" => FileCategory::Archive,
        "rs" | "py" | "js" | "mjs" | "cjs" | "jsx" | "tsx" | "c" | "h" | "cpp" | "cc" | "cxx"
        | "hpp" | "cs" | "java" | "go" | "rb" | "php" | "sh" | "bash" | "zsh" | "ps1" | "bat"
        | "cmd" | "html" | "htm" | "css" | "scss" | "less" | "json" | "toml" | "yaml" | "yml"
        | "xml" | "sql" | "swift" | "kt" | "kts" | "m" | "mm" | "lua" | "r" | "dart" | "vue"
        | "svelte" | "gradle" | "cmake" | "ini" | "cfg" | "conf" | "env" => FileCategory::Code,
        "exe" | "msi" | "dll" | "com" | "scr" | "app" | "bin" | "elf" | "dylib" | "so"
        | "appimage" | "run" | "apk" | "ipa" => FileCategory::Executable,
        _ => FileCategory::Generic,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub name: String,
    pub is_dir: bool,
    #[serde(default)]
    pub is_symlink: bool,
    #[serde(default)]
    pub size: Option<u64>,
    #[serde(default)]
    pub modified: Option<i64>,
    #[serde(default)]
    pub created: Option<i64>,
}

impl FileEntry {
    pub fn extension(&self) -> &str {
        file_extension(&self.name, self.is_dir)
    }

    pub fn category(&self) -> FileCategory {
        classify_name(self.is_dir, &self.name)
    }

    pub fn type_label(&self) -> &'static str {
        self.category().label()
    }
}

/// Natural filename comparison: `"文件2"` < `"文件10"`, case-insensitive with exact tiebreaker.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut ai = a.char_indices().peekable();
    let mut bi = b.char_indices().peekable();
    let mut tie = Ordering::Equal;

    while let (Some(&(_, ac)), Some(&(_, bc))) = (ai.peek(), bi.peek()) {
        if ac.is_ascii_digit() && bc.is_ascii_digit() {
            let a_start = ai.peek().unwrap().0;
            while ai.peek().is_some_and(|(_, c)| c.is_ascii_digit()) {
                ai.next();
            }
            let a_end = ai.peek().map_or(a.len(), |(idx, _)| *idx);

            let b_start = bi.peek().unwrap().0;
            while bi.peek().is_some_and(|(_, c)| c.is_ascii_digit()) {
                bi.next();
            }
            let b_end = bi.peek().map_or(b.len(), |(idx, _)| *idx);

            let a_run = &a[a_start..a_end];
            let b_run = &b[b_start..b_end];
            let a_trim = a_run.trim_start_matches('0');
            let b_trim = b_run.trim_start_matches('0');

            match a_trim.len().cmp(&b_trim.len()).then_with(|| a_trim.cmp(b_trim)) {
                Ordering::Equal => {
                    if tie == Ordering::Equal {
                        tie = a_run.len().cmp(&b_run.len());
                    }
                }
                ord => return ord,
            }
        } else {
            ai.next();
            bi.next();
            let al = ac.to_lowercase();
            let bl = bc.to_lowercase();
            match al.cmp(bl) {
                Ordering::Equal => {
                    if tie == Ordering::Equal {
                        tie = ac.cmp(&bc);
                    }
                }
                ord => return ord,
            }
        }
    }

    ai.peek()
        .is_some()
        .cmp(&bi.peek().is_some())
        .then(tie)
}

pub fn sort_entries(entries: &mut [FileEntry], spec: SortSpec) {
    entries.sort_by(|a, b| {
        // Directories always precede files.
        let dir_ord = b.is_dir.cmp(&a.is_dir);
        if dir_ord != Ordering::Equal {
            return dir_ord;
        }
        let primary = match spec.column {
            SortColumn::Name => natural_cmp(&a.name, &b.name),
            SortColumn::Size => match (a.size, b.size) {
                (Some(sa), Some(sb)) => {
                    let o = sa.cmp(&sb);
                    return if spec.ascending { o } else { o.reverse() }
                        .then_with(|| natural_cmp(&a.name, &b.name));
                }
                (Some(_), None) => return Ordering::Less,
                (None, Some(_)) => return Ordering::Greater,
                (None, None) => return natural_cmp(&a.name, &b.name),
            },
            SortColumn::Kind => a.type_label().cmp(b.type_label()),
            SortColumn::Modified => match (a.modified, b.modified) {
                (Some(ta), Some(tb)) => {
                    let o = ta.cmp(&tb);
                    return if spec.ascending { o } else { o.reverse() }
                        .then_with(|| natural_cmp(&a.name, &b.name));
                }
                (Some(_), None) => return Ordering::Less,
                (None, Some(_)) => return Ordering::Greater,
                (None, None) => return natural_cmp(&a.name, &b.name),
            },
            SortColumn::Created => match (a.created, b.created) {
                (Some(ta), Some(tb)) => {
                    let o = ta.cmp(&tb);
                    return if spec.ascending { o } else { o.reverse() }
                        .then_with(|| natural_cmp(&a.name, &b.name));
                }
                (Some(_), None) => return Ordering::Less,
                (None, Some(_)) => return Ordering::Greater,
                (None, None) => return natural_cmp(&a.name, &b.name),
            },
            SortColumn::Extension => a
                .extension()
                .to_ascii_lowercase()
                .cmp(&b.extension().to_ascii_lowercase()),
        };
        let ordered = if spec.ascending {
            primary
        } else {
            primary.reverse()
        };
        ordered.then_with(|| natural_cmp(&a.name, &b.name))
    });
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

pub fn format_size(size: Option<u64>) -> String {
    let Some(bytes) = size else {
        return "—".into();
    };
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut val = bytes as f64;
    let mut idx = 0;
    while val >= 1024.0 && idx + 1 < UNITS.len() {
        val /= 1024.0;
        idx += 1;
    }
    if idx == 0 {
        format!("{bytes} B")
    } else if val >= 100.0 {
        format!("{val:.0} {}", UNITS[idx])
    } else if val >= 10.0 {
        format!("{val:.1} {}", UNITS[idx])
    } else {
        format!("{val:.2} {}", UNITS[idx])
    }
}

pub fn format_speed(bps: f64) -> String {
    if !bps.is_finite() || bps <= 0.0 {
        return "0 B/s".into();
    }
    format!("{}/s", format_size(Some(bps as u64)))
}

pub fn format_time(ts: Option<i64>) -> String {
    let Some(unix) = ts else {
        return "—".into();
    };
    let local = time::OffsetDateTime::from_unix_timestamp(unix)
        .ok()
        .and_then(|instant| {
            let offset = time::UtcOffset::local_offset_at(instant).ok()?;
            instant.checked_to_offset(offset)
        });
    match local {
        Some(d) => format!(
            "{} {:02}:{:02}:{:02}",
            d.date(),
            d.hour(),
            d.minute(),
            d.second()
        ),
        None => "—".into(),
    }
}

#[cfg(target_os = "macos")]
fn is_link(meta: &std::fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

#[cfg(windows)]
fn is_link(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    meta.file_type().is_symlink() || (meta.file_attributes() & 0x400 != 0)
}

#[cfg(not(any(windows, target_os = "macos")))]
fn is_link(meta: &std::fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

pub fn local_platform() -> &'static str {
    if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "unix"
    }
}

pub fn local_home() -> String {
    std::env::var(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| if cfg!(windows) { "C:\\" } else { "/" }.into())
}

pub fn initial_browse_directory(home: &str, platform: &str, roots: &[String]) -> String {
    if !home.trim().is_empty() {
        return home.to_owned();
    }
    let default_root = if platform == "windows" { "C:\\" } else { "/" };
    roots
        .iter()
        .find(|root| root.eq_ignore_ascii_case(default_root))
        .or_else(|| roots.first())
        .cloned()
        .unwrap_or_else(|| default_root.into())
}

#[test]
fn initial_browse_directory_prefers_home_and_falls_back_to_roots() {
    assert_eq!(initial_browse_directory(r"D:\Profiles\g", "windows", &[]), r"D:\Profiles\g");
    assert_eq!(initial_browse_directory("/Users/g", "macos", &[]), "/Users/g");
    let windows_roots = ["D:\\", "C:\\"].map(String::from);
    assert_eq!(initial_browse_directory("", "windows", &windows_roots), "C:\\");
    assert_eq!(initial_browse_directory("", "windows", &windows_roots[..1]), "D:\\");
    let mac_roots = ["/Volumes", "/"].map(String::from);
    assert_eq!(initial_browse_directory("", "macos", &mac_roots), "/");
    assert_eq!(initial_browse_directory("", "windows", &[]), "C:\\");
    assert_eq!(initial_browse_directory("", "macos", &[]), "/");
}

pub fn local_roots() -> Vec<String> {
    #[cfg(windows)]
    {
        let mut out = Vec::new();
        for c in b'A'..=b'Z' {
            let root = format!("{}:\\", c as char);
            if Path::new(&root).exists() {
                out.push(root);
            }
        }
        if out.is_empty() {
            out.push("C:\\".into());
        }
        out
    }
    #[cfg(not(windows))]
    {
        let mut out = vec!["/".to_owned()];
        if Path::new("/Volumes").is_dir() {
            out.push("/Volumes".to_owned());
        }
        out
    }
}

/// A real path resolved by the machine which owns it, not guessed from the peer's OS.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileLocation {
    pub label: String,
    pub path: String,
    #[serde(default)]
    pub volume: bool,
}

fn volume_location(root: &str, platform: &str) -> FileLocation {
    let label = if platform == "windows" {
        format!("本地磁盘 ({})", root.trim_end_matches(['\\', '/']))
    } else if root == "/" {
        "系统磁盘".to_owned()
    } else if root == "/Volumes" {
        "其他磁盘".to_owned()
    } else {
        root.to_owned()
    };
    FileLocation { label, path: root.to_owned(), volume: true }
}

/// Preserve disk/home shortcuts when talking to an older v2 peer. Do not invent
/// paths that might be redirected (e.g. OneDrive Documents) on that machine.
pub fn fallback_locations(home: &str, platform: &str, roots: &[String]) -> Vec<FileLocation> {
    let mut out: Vec<_> = roots.iter().map(|root| volume_location(root, platform)).collect();
    if !home.is_empty() && !out.iter().any(|p| p.path == home) {
        out.push(FileLocation{ label: "主目录".into(), path: home.to_owned(), volume: false });
    }
    out
}

#[cfg(windows)]
fn resolved_known_folders() -> Vec<(&'static str, PathBuf)> {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};
    use windows::Win32::{System::Com::CoTaskMemFree, UI::Shell::*};
    let folders = [
        ("文档", FOLDERID_Documents),
        ("桌面", FOLDERID_Desktop),
        ("图片", FOLDERID_Pictures),
        ("视频", FOLDERID_Videos),
        ("音乐", FOLDERID_Music),
        ("下载", FOLDERID_Downloads),
    ];
    folders.into_iter().filter_map(|(label, id)| unsafe {
        let raw = SHGetKnownFolderPath(&id, KF_FLAG_DEFAULT, None).ok()?;
        let path = PathBuf::from(OsString::from_wide(raw.as_wide()));
        CoTaskMemFree(Some(raw.0.cast()));
        path.is_dir().then_some((label, path))
    }).collect()
}

#[cfg(not(windows))]
fn resolved_known_folders() -> Vec<(&'static str, PathBuf)> {
    let home = PathBuf::from(local_home());
    let video = if cfg!(target_os = "macos") { "Movies" } else { "Videos" };
    [("文档", "Documents"), ("桌面", "Desktop"), ("图片", "Pictures"),
     ("视频", video), ("音乐", "Music"), ("下载", "Downloads")]
        .into_iter().filter_map(|(label, name)| {
            let path = home.join(name);
            path.is_dir().then_some((label, path))
        }).collect()
}

#[cfg(windows)]
fn actual_volume_label(root: &str) -> Option<String> {
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetVolumeInformationW};
    let wide: Vec<u16> = root.encode_utf16().chain(Some(0)).collect();
    let mut label = [0u16; 261];
    // Avoid slow network and removable disk probes; the generic drive shortcut remains.
    let ok = unsafe { GetDriveTypeW(wide.as_ptr()) == 3 &&
        GetVolumeInformationW(wide.as_ptr(), label.as_mut_ptr(), label.len() as u32,
            std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(),
            std::ptr::null_mut(), 0) != 0 };
    if !ok { return None; }
    let end = label.iter().position(|&c| c == 0).unwrap_or(label.len());
    let name = String::from_utf16_lossy(&label[..end]);
    (!name.trim().is_empty()).then(|| format!("{} ({})", name, root.trim_end_matches(['\\', '/'])))
}

pub fn local_locations(home: &str, roots: &[String]) -> Vec<FileLocation> {
    let mut out = fallback_locations(home, local_platform(), roots);
    #[cfg(windows)]
    for location in &mut out {
        if location.volume && let Some(label) = actual_volume_label(&location.path) {
            location.label = label;
        }
    }
    #[cfg(target_os = "macos")]
    if let Ok(entries) = std::fs::read_dir("/Volumes") {
        let mut mounted: Vec<_> = entries.flatten().filter_map(|e| {
            // The system volume's /Volumes alias is a symlink; keep "/" as
            // the single entry for it. Don't traverse the mounted volume.
            if !e.file_type().ok()?.is_dir() { return None; }
            let label = e.file_name().into_string().ok()?;
            let path = e.path().into_os_string().into_string().ok()?;
            Some(FileLocation { label, path, volume: true })
        }).collect();
        mounted.sort_by(|a, b| a.label.cmp(&b.label));
        out.extend(mounted);
    }
    for (label, path) in resolved_known_folders() {
        let Some(path) = path.to_str() else { continue };
        if !out.iter().any(|p| p.path == path) {
            out.push(FileLocation { label: label.into(), path: path.into(), volume: false });
        }
    }
    out
}

#[test]
fn locations_legacy_handshake_and_real_paths() {
    let legacy = r#"{"version":2,"platform":"windows","home":"C:\\Users\\g","roots":["C:\\","D:\\"]}"#;
    let h: HandshakeResponse = serde_json::from_str(legacy).unwrap();
    assert!(h.locations.is_empty());
    let fallback = fallback_locations(&h.home, &h.platform, &h.roots);
    assert_eq!(fallback.len(), 3);
    assert!(fallback[0].volume);
    let roots = local_roots();
    let list = local_locations(&local_home(), &roots);
    for (label, path) in resolved_known_folders() {
        assert!(list.iter().any(|p| p.path == path.to_string_lossy()), "missing {label}");
    }
    let h = HandshakeResponse { version: 2, platform: local_platform().into(),
        home: local_home(), roots, locations: list.clone() };
    let roundtrip: HandshakeResponse = serde_json::from_str(&serde_json::to_string(&h).unwrap()).unwrap();
    assert_eq!(roundtrip.locations, list);
}

pub fn path_join_for_platform(dir: &str, name: &str, platform: &str) -> String {
    if platform == "windows" {
        let dir = dir.trim_end_matches(['\\', '/']);
        if dir.ends_with(':') {
            format!("{dir}\\{name}")
        } else if dir.is_empty() {
            name.to_owned()
        } else {
            format!("{dir}\\{name}")
        }
    } else {
        if dir == "/" {
            format!("/{name}")
        } else {
            format!("{}/{name}", dir.trim_end_matches('/'))
        }
    }
}

pub fn path_parent_for_platform(dir: &str, platform: &str) -> Option<String> {
    if platform == "windows" {
        let trimmed = dir.trim_end_matches(['\\', '/']);
        if trimmed.len() <= 2 && trimmed.ends_with(':') {
            return None;
        }
        let (parent, _) = trimmed.rsplit_once(['\\', '/'])?;
        if parent.ends_with(':') {
            Some(format!("{parent}\\"))
        } else if parent.is_empty() {
            None
        } else {
            Some(parent.to_owned())
        }
    } else {
        let trimmed = dir.trim_end_matches('/');
        if trimmed.is_empty() {
            return None;
        }
        let (parent, _) = trimmed.rsplit_once('/')?;
        if parent.is_empty() {
            Some("/".into())
        } else {
            Some(parent.to_owned())
        }
    }
}

pub fn validate_leaf_name(name: &str, target_platform: &str) -> Result<()> {
    protocol::validate_leaf_name(name, target_platform == "windows")
}

pub fn suggest_save_as_name(original: &str, attempt: usize) -> String {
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
    let name = dst
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    for i in 1..10_000 {
        let candidate = parent.join(suggest_save_as_name(name, i));
        if !candidate.exists() {
            return candidate;
        }
    }
    parent.join(format!("{name}.{}", protocol::token()))
}

// Each pane or host session owns one sorted snapshot. A first page always refreshes it.
#[derive(Default, Clone)]
pub(crate) struct DirectoryCache(Arc<Mutex<Option<DirectorySnapshot>>>);

struct DirectorySnapshot {
    dir: String,
    sort: SortSpec,
    modified: Option<SystemTime>,
    entries: Arc<Vec<FileEntry>>,
}

impl DirectoryCache {
    pub fn list(&self, dir: &str, sort: SortSpec, offset: usize, limit: usize) -> Result<PageResponse> {
        let modified = std::fs::metadata(dir)?.modified().ok();
        let cached = self.0.lock().unwrap().as_ref()
            .filter(|s| offset > 0 && s.dir == dir && s.sort == sort && s.modified == modified)
            .map(|s| s.entries.clone());
        let all = if let Some(entries) = cached {
            entries
        } else {
            let entries = Arc::new(read_sorted_directory(dir, sort)?);
            *self.0.lock().unwrap() = Some(DirectorySnapshot {
                dir: dir.into(), sort, modified, entries: entries.clone(),
            });
            entries
        };
        let total = all.len();
        let start = offset.min(total);
        let end = (start + limit.clamp(1, 2000)).min(total);
        Ok(PageResponse {
            dir: dir.into(), total, offset: start, has_more: end < total,
            entries: all[start..end].to_vec(),
        })
    }
}

#[test]
fn paging_reuses_snapshot_until_refresh() -> Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path().to_str().unwrap();
    let cache = DirectoryCache::default();
    for name in ["one", "two"] { std::fs::write(root.path().join(name), b"")?; }
    let first = cache.list(dir, SortSpec::default(), 0, 1)?;
    let snapshot = cache.0.lock().unwrap().as_ref().unwrap().entries.clone();
    let second = cache.list(dir, SortSpec::default(), 1, 1)?;
    assert_ne!(first.entries[0].name, second.entries[0].name);
    assert!(Arc::ptr_eq(&snapshot, &cache.0.lock().unwrap().as_ref().unwrap().entries));
    std::fs::write(root.path().join("three"), b"")?;
    assert_eq!(cache.list(dir, SortSpec::default(), 0, 1)?.total, 3);
    Ok(())
}

#[cfg(test)]
fn list_directory_page(dir: &str, sort: SortSpec, offset: usize, limit: usize) -> Result<PageResponse> {
    DirectoryCache::default().list(dir, sort, offset, limit)
}

fn read_sorted_directory(dir: &str, sort: SortSpec) -> Result<Vec<FileEntry>> {
    let mut all = Vec::new();
    let rd = std::fs::read_dir(dir).with_context(|| format!("无法打开目录：{dir}"))?;
    for item in rd.flatten() {
        let name = item.file_name().to_string_lossy().into_owned();
        if name.ends_with(PART_SUFFIX) || name.ends_with(PART_META_SUFFIX) {
            continue;
        }
        // Strictly symlink_metadata: never follow symlinks, never open files, never recurse into dirs.
        let Ok(meta) = std::fs::symlink_metadata(item.path()) else {
            continue;
        };
        let symlink = is_link(&meta);
        let is_dir = meta.is_dir() && (!symlink || cfg!(windows));
        let size = if is_dir || symlink {
            None
        } else {
            Some(meta.len())
        };
        let modified = meta.modified().ok().and_then(system_time_to_unix_secs);
        let created = meta.created().ok().and_then(system_time_to_unix_secs);
        all.push(FileEntry {
            name,
            is_dir,
            is_symlink: symlink,
            size,
            modified,
            created,
        });
    }
    sort_entries(&mut all, sort);
    Ok(all)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HandshakeResponse {
    pub version: u16,
    pub platform: String,
    pub home: String,
    pub roots: Vec<String>,
    #[serde(default)]
    pub locations: Vec<FileLocation>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PageResponse {
    pub dir: String,
    pub total: usize,
    pub offset: usize,
    pub has_more: bool,
    pub entries: Vec<FileEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TreeItem {
    pub rel_path: Vec<String>,
    pub is_dir: bool,
    pub size: u64,
    pub modified_ns: Option<i128>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConflictMode {
    #[default]
    Ask,
    Skip,
    Overwrite,
    SaveAs,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Request {
    Handshake {
        version: u16,
    },
    ListPage {
        dir: String,
        sort: SortSpec,
        offset: usize,
        limit: usize,
    },
    Mkdir {
        path: String,
    },
    Rename {
        src: String,
        dst: String,
    },
    Delete {
        path: String,
        recursive: bool,
    },
    WalkTree {
        path: String,
    },
    PutFile {
        dst: String,
        size: u64,
        modified_ns: Option<i128>,
        conflict: ConflictMode,
        #[serde(default)]
        save_as_name: Option<String>,
    },
    GetFile {
        src: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum WireResult<T> {
    Ok(T),
    Err(String),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
enum PutInitReply {
    Ready {
        final_path: String,
        resume_offset: u64,
        resume_hash: Option<String>,
        restarted_note: Option<String>,
    },
    Conflict {
        existing_size: Option<u64>,
        existing_modified: Option<i64>,
        suggested_name: String,
    },
    Skipped,
    Err(String),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
enum ResumeDecision {
    Resume { offset: u64 },
    Restart { reason: String },
    Abort,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct GetInitMeta {
    size: u64,
    modified_ns: Option<i128>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PartMeta {
    src_size: u64,
    src_modified_ns: Option<i128>,
}

fn part_paths(dst: &Path) -> (PathBuf, PathBuf) {
    let mut part = dst.as_os_str().to_os_string();
    part.push(PART_SUFFIX);
    let mut meta = dst.as_os_str().to_os_string();
    meta.push(PART_META_SUFFIX);
    (PathBuf::from(part), PathBuf::from(meta))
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

async fn commit_part_file(part: &Path, meta: &Path, dst: &Path, overwrite: bool) -> Result<()> {
    if overwrite {
        // Replace in-place. Never move a directory aside to make room for a file.
        match tokio::fs::symlink_metadata(dst).await {
            Ok(info) => ensure!(info.is_file() && !is_link(&info), "不能覆盖目录或链接"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        tokio::fs::rename(part, dst).await?;
    } else {
        // Atomic create without overwriting existing file.
        match tokio::fs::hard_link(part, dst).await {
            Ok(()) => {
                let _ = tokio::fs::remove_file(part).await;
            }
            Err(_) => {
                ensure!(!dst.try_exists()?, "目标文件已存在");
                tokio::fs::rename(part, dst).await?;
            }
        }
    }
    let _ = tokio::fs::remove_file(meta).await;
    Ok(())
}

#[tokio::test]
async fn overwrite_keeps_directories_and_replaces_regular_files() -> Result<()> {
    let root = tempfile::tempdir()?;
    let dst = root.path().join("target");
    let (part, meta) = part_paths(&dst);
    std::fs::create_dir(&dst)?;
    std::fs::write(dst.join("keep"), b"safe")?;
    std::fs::write(&part, b"new")?;
    assert!(commit_part_file(&part, &meta, &dst, true).await.is_err());
    assert_eq!(std::fs::read(dst.join("keep"))?, b"safe");
    let file = dst.join("keep");
    commit_part_file(&part, &meta, &file, true).await?;
    assert_eq!(std::fs::read(file)?, b"new");
    Ok(())
}

async fn prepare_receiver_part(
    dst: &Path,
    src_size: u64,
    src_modified_ns: Option<i128>,
) -> Result<(
    tokio::fs::File,
    u64,
    Option<String>,
    Option<blake3::Hasher>,
    Option<String>,
)> {
    let (part, meta_path) = part_paths(dst);
    let mut restarted_note = None;
    let mut resume_offset = 0u64;
    let mut resume_hash = None;

    if part.try_exists().unwrap_or(false) {
        let stored_meta: Option<PartMeta> = tokio::fs::read(&meta_path)
            .await
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok());
        let part_len = tokio::fs::metadata(&part).await.map(|m| m.len()).unwrap_or(0);
        let meta_matches = stored_meta.as_ref().is_some_and(|m| {
            m.src_size == src_size
                && m.src_modified_ns.is_some()
                && m.src_modified_ns == src_modified_ns
        });
        if meta_matches && part_len > 0 && part_len <= src_size {
            let mut f = tokio::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&part)
                .await?;
            let h = hash_prefix(&mut f, part_len).await?;
            resume_offset = part_len;
            resume_hash = Some(h.finalize().to_hex().to_string());
            return Ok((f, resume_offset, resume_hash, Some(h), None));
        } else {
            // Cannot verify source & offset -> discard partial file and restart cleanly from 0.
            let _ = tokio::fs::remove_file(&part).await;
            let _ = tokio::fs::remove_file(&meta_path).await;
            if part_len > 0 {
                restarted_note = Some("无法校验源文件和偏移量，已从头重试".into());
            }
        }
    }

    let f = tokio::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .read(true)
        .write(true)
        .open(&part)
        .await?;
    let meta = PartMeta {
        src_size,
        src_modified_ns,
    };
    let _ = tokio::fs::write(&meta_path, serde_json::to_vec(&meta)?).await;
    Ok((f, resume_offset, resume_hash, None, restarted_note))
}

fn walk_local_tree(root: &Path, progress: Option<&Preparation>) -> Result<Vec<TreeItem>> {
    let mut out = Vec::new();
    let mut stack: Vec<(PathBuf, Vec<String>)> = vec![(root.to_path_buf(), Vec::new())];
    while let Some((cur, rel)) = stack.pop() {
        if let Some(p) = progress {
            ensure!(!*p.cancel.borrow(), "已取消");
            p.scanned.fetch_add(1, AtomicOrdering::Relaxed);
        }
        ensure!(out.len() < MAX_WALK_ITEMS, "目录项过多（超过 {MAX_WALK_ITEMS} 项）");
        let meta = std::fs::symlink_metadata(&cur)?;
        if is_link(&meta) {
            continue;
        }
        if meta.is_dir() {
            if !rel.is_empty() {
                out.push(TreeItem {
                    rel_path: rel.clone(),
                    is_dir: true,
                    size: 0,
                    modified_ns: meta.modified().ok().and_then(system_time_to_unix_ns),
                });
            }
            let mut children: Vec<_> = std::fs::read_dir(&cur)?.flatten().collect();
            children.sort_by(|a, b| {
                natural_cmp(
                    &b.file_name().to_string_lossy(),
                    &a.file_name().to_string_lossy(),
                )
            });
            for entry in children {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.ends_with(PART_SUFFIX) || name.ends_with(PART_META_SUFFIX) {
                    continue;
                }
                let mut child_rel = rel.clone();
                child_rel.push(name);
                stack.push((entry.path(), child_rel));
            }
        } else if meta.is_file() {
            out.push(TreeItem {
                rel_path: rel,
                is_dir: false,
                size: meta.len(),
                modified_ns: meta.modified().ok().and_then(system_time_to_unix_ns),
            });
        }
    }
    Ok(out)
}

/// Host handler for Files v2 requests (`Action::FileV2(Request)`).
pub(crate) async fn serve_v2(cache: DirectoryCache, req: Request, mut s: SendStream, mut b: RecvStream, log: Option<crate::operation_log::Context>) -> Result<()> {
    use crate::operation_log::{Detail, Span, status};
    let event = match &req {
        Request::Mkdir { .. } => Some(("mkdir", Detail::default())),
        Request::Rename { .. } => Some(("rename", Detail::default())),
        Request::Delete { .. } => Some(("delete", Detail::default())),
        Request::PutFile { size, .. } => Some(("upload", Detail { bytes: Some(*size), ..Detail::default() })),
        Request::GetFile { .. } => Some(("download", Detail::default())),
        _ => None,
    };
    let mut history = event.map(|(e, detail)| Span::start(log, e, detail));
    let mut finish_log = |result| { if let Some(h) = &mut history { h.finish(result); } };
    if matches!(req, Request::Mkdir { .. } | Request::Rename { .. }
        | Request::Delete { .. } | Request::PutFile { .. })
    {
        cache.0.lock().unwrap().take();
    }
    match req {
        Request::Handshake { version } => {
            if version != FILES_PROTOCOL_VERSION {
                tools::write(
                    &mut s,
                    &WireResult::<HandshakeResponse>::Err(format!(
                        "文件协议版本不兼容（本端 v{FILES_PROTOCOL_VERSION}，对端 v{version}）"
                    )),
                )
                .await?;
            } else {
                let resp = tokio::task::spawn_blocking(|| {
                    let home = local_home();
                    let roots = local_roots();
                    let locations = local_locations(&home, &roots);
                    HandshakeResponse { version: FILES_PROTOCOL_VERSION,
                        platform: local_platform().into(), home, roots, locations }
                }).await?;
                tools::write(&mut s, &WireResult::Ok(resp)).await?;
            }
        }
        Request::ListPage {
            dir,
            sort,
            offset,
            limit,
        } => {
            let res = tokio::task::spawn_blocking(move || cache.list(&dir, sort, offset, limit))
                .await
                .unwrap_or_else(|e| Err(anyhow!("{e}")));
            match res {
                Ok(page) => tools::write(&mut s, &WireResult::Ok(page)).await?,
                Err(e) => tools::write(&mut s, &WireResult::<PageResponse>::Err(e.to_string())).await?,
            }
        }
        Request::Mkdir { path } => {
            let res: Result<()> = async {
                match tokio::fs::create_dir_all(&path).await {
                    Ok(()) => Ok(()),
                    Err(e) => Err(e.into()),
                }
            }
            .await;
            finish_log(status(res.is_ok()));
            match res {
                Ok(()) => tools::write(&mut s, &WireResult::Ok(true)).await?,
                Err(e) => tools::write(&mut s, &WireResult::<bool>::Err(e.to_string())).await?,
            }
        }
        Request::Rename { src, dst } => {
            let res: Result<()> = async {
                ensure!(!Path::new(&dst).try_exists()?, "目标名称已存在");
                tokio::fs::rename(&src, &dst).await?;
                Ok(())
            }
            .await;
            finish_log(status(res.is_ok()));
            match res {
                Ok(()) => tools::write(&mut s, &WireResult::Ok(true)).await?,
                Err(e) => tools::write(&mut s, &WireResult::<bool>::Err(e.to_string())).await?,
            }
        }
        Request::Delete { path, recursive } => {
            let res: Result<()> = async {
                let meta = tokio::fs::symlink_metadata(&path).await?;
                if is_link(&meta) {
                    if cfg!(windows) && meta.is_dir() {
                        tokio::fs::remove_dir(&path).await?;
                    } else {
                        tokio::fs::remove_file(&path).await?;
                    }
                } else if meta.is_dir() {
                    if recursive {
                        tokio::fs::remove_dir_all(&path).await?;
                    } else {
                        tokio::fs::remove_dir(&path).await?;
                    }
                } else {
                    tokio::fs::remove_file(&path).await?;
                }
                Ok(())
            }
            .await;
            finish_log(status(res.is_ok()));
            match res {
                Ok(()) => tools::write(&mut s, &WireResult::Ok(true)).await?,
                Err(e) => tools::write(&mut s, &WireResult::<bool>::Err(e.to_string())).await?,
            }
        }
        Request::WalkTree { path } => {
            let res = tokio::task::spawn_blocking(move || walk_local_tree(Path::new(&path), None))
                .await
                .unwrap_or_else(|e| Err(anyhow!("{e}")));
            match res {
                Ok(items) => tools::write(&mut s, &WireResult::Ok(items)).await?,
                Err(e) => tools::write(&mut s, &WireResult::<Vec<TreeItem>>::Err(e.to_string())).await?,
            }
        }
        Request::PutFile {
            dst,
            size,
            modified_ns,
            conflict,
            save_as_name,
        } => {
            let mut target = PathBuf::from(&dst);
            if let Some(custom_name) = save_as_name
                && !custom_name.is_empty()
            {
                if let Err(e) = validate_leaf_name(&custom_name, local_platform()) {
                    finish_log("failed");
                    tools::write(&mut s, &PutInitReply::Err(e.to_string())).await?;
                    s.finish()?;
                    return Ok(());
                }
                if let Some(parent) = target.parent() {
                    target = parent.join(custom_name);
                }
            }
            if let Some(parent) = target.parent() {
                if let Err(e) = tokio::fs::create_dir_all(parent).await {
                    finish_log("failed");
                    tools::write(&mut s, &PutInitReply::Err(format!("无法创建目录：{e}"))).await?;
                    s.finish()?;
                    return Ok(());
                }
            }
            let exists = target.try_exists().unwrap_or(false);
            let mut overwrite = false;
            if exists {
                match conflict {
                    ConflictMode::Ask => {
                        finish_log("conflict");
                        let meta = tokio::fs::symlink_metadata(&target).await.ok();
                        let existing_size = meta.as_ref().map(|m| m.len());
                        let existing_modified = meta
                            .as_ref()
                            .and_then(|m| m.modified().ok())
                            .and_then(system_time_to_unix_secs);
                        let suggested = find_unique_local_path(&target)
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("copy")
                            .to_owned();
                        tools::write(
                            &mut s,
                            &PutInitReply::Conflict {
                                existing_size,
                                existing_modified,
                                suggested_name: suggested,
                            },
                        )
                        .await?;
                        s.finish()?;
                        return Ok(());
                    }
                    ConflictMode::Skip => {
                        finish_log("skipped");
                        tools::write(&mut s, &PutInitReply::Skipped).await?;
                        s.finish()?;
                        return Ok(());
                    }
                    ConflictMode::SaveAs => {
                        target = find_unique_local_path(&target);
                    }
                    ConflictMode::Overwrite => {
                        overwrite = true;
                    }
                }
            }

            let (mut part_file, resume_offset, resume_hash, resume_hasher, restarted_note) =
                match prepare_receiver_part(&target, size, modified_ns).await {
                    Ok(v) => v,
                    Err(e) => {
                        finish_log("failed");
                        tools::write(&mut s, &PutInitReply::Err(e.to_string())).await?;
                        s.finish()?;
                        return Ok(());
                    }
                };
            let final_path_str = target.to_string_lossy().into_owned();
            tools::write(
                &mut s,
                &PutInitReply::Ready {
                    final_path: final_path_str.clone(),
                    resume_offset,
                    resume_hash,
                    restarted_note,
                },
            )
            .await?;

            let decision: ResumeDecision = tools::read(&mut b).await?;
            let (part_path, meta_path) = part_paths(&target);
            let mut hasher = match decision {
                ResumeDecision::Abort => {
                    finish_log("cancelled");
                    drop(part_file);
                    let _ = tokio::fs::remove_file(&part_path).await;
                    let _ = tokio::fs::remove_file(&meta_path).await;
                    s.finish()?;
                    return Ok(());
                }
                ResumeDecision::Resume { offset } => {
                    ensure!(offset == resume_offset && offset <= size, "续传偏移量不匹配");
                    part_file.seek(std::io::SeekFrom::Start(offset)).await?;
                    match resume_hasher {
                        Some(h) if offset == resume_offset => h,
                        _ => hash_prefix(&mut part_file, offset).await?,
                    }
                }
                ResumeDecision::Restart { .. } => {
                    part_file.set_len(0).await?;
                    part_file.seek(std::io::SeekFrom::Start(0)).await?;
                    let meta = PartMeta {
                        src_size: size,
                        src_modified_ns: modified_ns,
                    };
                    let _ = tokio::fs::write(&meta_path, serde_json::to_vec(&meta)?).await;
                    blake3::Hasher::new()
                }
            };
            let start_offset = match decision {
                ResumeDecision::Resume { offset } => offset,
                _ => 0,
            };
            let mut left = size.checked_sub(start_offset).context("无效续传偏移量")?;
            let mut buf = vec![0u8; STREAM_CHUNK];
            while left > 0 {
                let n = (left as usize).min(buf.len());
                b.read_exact(&mut buf[..n]).await?;
                hasher.update(&buf[..n]);
                part_file.write_all(&buf[..n]).await?;
                left -= n as u64;
            }
            let mut expected_hash = [0u8; 32];
            b.read_exact(&mut expected_hash).await?;
            if &expected_hash != hasher.finalize().as_bytes() {
                finish_log("failed");
                drop(part_file);
                let _ = tokio::fs::remove_file(&part_path).await;
                let _ = tokio::fs::remove_file(&meta_path).await;
                tools::write(&mut s, &WireResult::<String>::Err("BLAKE3 校验失败".into())).await?;
                s.finish()?;
                return Ok(());
            }
            part_file.sync_all().await?;
            drop(part_file);
            if let Err(e) = commit_part_file(&part_path, &meta_path, &target, overwrite).await {
                finish_log("failed");
                tools::write(&mut s, &WireResult::<String>::Err(e.to_string())).await?;
            } else {
                finish_log("success");
                tools::write(&mut s, &WireResult::Ok(final_path_str)).await?;
            }
        }
        Request::GetFile { src } => {
            let meta = match tokio::fs::symlink_metadata(&src).await {
                Ok(m) => m,
                Err(e) => {
                    finish_log("failed");
                    tools::write(&mut s, &WireResult::<GetInitMeta>::Err(e.to_string())).await?;
                    s.finish()?;
                    return Ok(());
                }
            };
            if is_link(&meta) || !meta.is_file() {
                finish_log("failed");
                tools::write(
                    &mut s,
                    &WireResult::<GetInitMeta>::Err("仅支持下载普通文件".into()),
                )
                .await?;
                s.finish()?;
                return Ok(());
            }
            let size = meta.len();
            let modified_ns = meta.modified().ok().and_then(system_time_to_unix_ns);
            let mut file = match tokio::fs::File::open(&src).await {
                Ok(f) => f,
                Err(e) => {
                    finish_log("failed");
                    tools::write(&mut s, &WireResult::<GetInitMeta>::Err(e.to_string())).await?;
                    s.finish()?;
                    return Ok(());
                }
            };
            tools::write(&mut s, &WireResult::Ok(GetInitMeta { size, modified_ns })).await?;

            let (req_offset, req_hash): (u64, Option<String>) = tools::read(&mut b).await?;
            let mut start_offset = 0u64;
            let mut hasher = blake3::Hasher::new();
            let decision = if req_offset > 0 && req_offset <= size && req_hash.is_some() {
                let h = hash_prefix(&mut file, req_offset).await?;
                if Some(h.finalize().to_hex().to_string()) == req_hash {
                    start_offset = req_offset;
                    hasher = h;
                    ResumeDecision::Resume { offset: req_offset }
                } else {
                    file.seek(std::io::SeekFrom::Start(0)).await?;
                    ResumeDecision::Restart {
                        reason: "源文件已变化，校验不匹配，已从头重试".into(),
                    }
                }
            } else if req_offset > 0 {
                ResumeDecision::Restart {
                    reason: "无法校验源文件和偏移量，已从头重试".into(),
                }
            } else {
                ResumeDecision::Resume { offset: 0 }
            };
            tools::write(&mut s, &decision).await?;
            file.seek(std::io::SeekFrom::Start(start_offset)).await?;
            let mut left = size - start_offset;
            let mut buf = vec![0u8; STREAM_CHUNK];
            while left > 0 {
                let n = (left as usize).min(buf.len());
                file.read_exact(&mut buf[..n]).await?;
                hasher.update(&buf[..n]);
                s.write_all(&buf[..n]).await?;
                left -= n as u64;
            }
            s.write_all(hasher.finalize().as_bytes()).await?;
            let ok: bool = tools::read(&mut b).await.unwrap_or(false);
            finish_log(status(ok));
        }
    }
    s.finish()?;
    Ok(())
}

// ---------- Controller-side state, transfer queue, and preferences ----------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferDirection {
    Upload,
    Download,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransferStatus {
    Queued,
    Running,
    Verifying,
    Saving,
    AwaitingConflict {
        existing_size: Option<u64>,
        existing_modified: Option<i64>,
        suggested_name: String,
    },
    Completed {
        final_path: String,
    },
    Skipped,
    Cancelled,
    Failed(String),
}

#[derive(Clone, Debug)]
pub enum ConflictDecision {
    Skip,
    Overwrite,
    SaveAs(Option<String>),
    Cancel,
}

#[derive(Clone, Debug)]
pub struct TransferItem {
    pub id: u64,
    pub direction: TransferDirection,
    pub src_path: String,
    pub dst_path: String,
    pub display_name: String,
    pub total_bytes: u64,
    pub done_bytes: u64,
    pub speed_bps: f64,
    pub status: TransferStatus,
    pub note: Option<String>,
    pub conflict_mode: ConflictMode,
    // Only items from a single enqueue operation share this choice.
    batch: Arc<Mutex<Option<ConflictMode>>>,
    pub size_known: bool,
    pub save_as_name: Option<String>,
    pub cancelled: tokio::sync::watch::Sender<bool>,
}

impl TransferItem {
    fn cancel(&mut self) {
        if matches!(self.status, TransferStatus::Queued | TransferStatus::Running
            | TransferStatus::Verifying | TransferStatus::AwaitingConflict { .. }) {
            self.cancelled.send_replace(true);
            if matches!(self.status, TransferStatus::Queued) {
                self.status = TransferStatus::Cancelled;
            }
        }
    }

    pub fn progress(&self) -> f32 {
        if self.total_bytes == 0 {
            if matches!(self.status, TransferStatus::Completed { .. }) {
                1.0
            } else {
                0.0
            }
        } else {
            (self.done_bytes as f64 / self.total_bytes as f64).clamp(0.0, 1.0) as f32
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct FileUiPrefs {
    pub show_extension: bool,
    pub show_created: bool,
    /// Column widths: [Name, Size, Kind, Modified, Extension, Created]
    pub col_widths: [f32; 6],
    pub local_sort: SortSpec,
    pub remote_sort: SortSpec,
    pub split_ratio: f32,
}

impl Default for FileUiPrefs {
    fn default() -> Self {
        Self {
            show_extension: false,
            show_created: false,
            col_widths: [210.0, 82.0, 76.0, 146.0, 70.0, 146.0],
            local_sort: SortSpec::default(),
            remote_sort: SortSpec::default(),
            split_ratio: 0.5,
        }
    }
}

impl FileUiPrefs {
    pub fn load() -> Self {
        let mut p: Self = std::fs::read(crate::identity::home().join("files_prefs.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        for w in &mut p.col_widths {
            *w = w.clamp(48.0, 600.0);
        }
        p.split_ratio = p.split_ratio.clamp(0.25, 0.75);
        p
    }

    pub fn save(&self) {
        let _ = preferences::save("files_prefs.json", self);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageMode {
    Navigate,
    Refresh,
    Append,
}

#[derive(Debug)]
pub enum FileCmd {
    ListPage {
        dir: String,
        sort: SortSpec,
        offset: usize,
        limit: usize,
        mode: PageMode,
    },
    Mkdir {
        path: String,
        refresh_dir: String,
        sort: SortSpec,
    },
    Rename {
        src: String,
        dst: String,
        refresh_dir: String,
        sort: SortSpec,
    },
    DeleteBatch {
        paths: Vec<String>,
        refresh_dir: String,
        sort: SortSpec,
    },
    EnqueueUpload {
        local_paths: Vec<PathBuf>,
        remote_dir: String,
        conflict: ConflictMode,
    },
    EnqueueDownload {
        remote_items: Vec<(String, bool, Option<u64>)>,
        local_dir: PathBuf,
        conflict: ConflictMode,
    },
    ResolveConflict {
        job_id: u64,
        decision: ConflictDecision,
        apply_all: bool,
    },
    RetryTransfer {
        job_id: u64,
    },
    ClearFinished,
}

#[derive(Clone)]
pub struct Preparation {
    pub label: &'static str,
    pub scanned: Arc<AtomicU64>,
    pub cancel: tokio::sync::watch::Sender<bool>,
}

impl Preparation {
    fn new(label: &'static str) -> Self {
        Self { label, scanned: Arc::default(), cancel: tokio::sync::watch::channel(false).0 }
    }
}

#[derive(Default)]
pub struct FileSessionState {
    pub(crate) log_context: Option<crate::operation_log::Context>,
    pub ready: bool,
    pub incompatible: Option<String>,
    pub disconnected: Option<String>,
    pub remote_platform: String,
    pub remote_home: String,
    pub remote_roots: Vec<String>,
    pub remote_locations: Vec<FileLocation>,
    pub remote_dir: String,
    pub remote_entries: Arc<Vec<FileEntry>>,
    pub remote_total: usize,
    pub remote_has_more: bool,
    pub remote_loading: bool,
    pub preparing: Option<Preparation>,
    pub remote_error: Option<String>,
    pub remote_sort: SortSpec,
    pub transfers: Arc<Vec<TransferItem>>,
    pub status: String,
    pub cmd_tx: Option<mpsc::UnboundedSender<FileCmd>>,
    pub local_refresh_nonce: u64,
}

impl FileSessionState {
    // Do not queue cancellation behind an unrelated, potentially slow directory RPC.
    pub fn cancel_transfer(&mut self, id: u64) {
        if let Some(job) = Arc::make_mut(&mut self.transfers).iter_mut().find(|j| j.id == id) {
            job.cancel();
        }
    }
}

static NEXT_JOB_ID: AtomicU64 = AtomicU64::new(1);

async fn rpc_v2<T: serde::de::DeserializeOwned>(
    c: &Connection,
    req: &Request,
    priority: i32,
) -> Result<T> {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let (mut s, mut b) = c.open_bi().await?;
        let _ = s.set_priority(priority);
        tools::write(&mut s, &Action::FileV2(req.clone())).await?;
        s.finish()?;
        let res: WireResult<T> = tools::read(&mut b).await?;
        match res {
            WireResult::Ok(v) => Ok(v),
            WireResult::Err(msg) => bail!("{msg}"),
        }
    }).await.context("文件操作超时，请刷新确认结果")?
}

pub async fn run_host(c: &Connection, p: &PanelRef) -> Result<()> {
    crate::audit::opened(p).await;
    let cache = DirectoryCache::default();
    let log = p.lock().unwrap().log_context.clone();
    let sem = Arc::new(Semaphore::new(8));
    let mut tasks = tokio::task::JoinSet::new();
    loop {
        let (s, b) = c.accept_bi().await?;
        let permit = sem.clone().acquire_owned().await?;
        let cache = cache.clone();
        let log = log.clone();
        tasks.spawn(async move {
            let _permit = permit;
            let _ = tools::serve_file_stream(cache, s, b, log).await;
        });
        while tasks.try_join_next().is_some() {}
    }
}

pub async fn run_controller(
    c: &Connection,
    p: &PanelRef,
    legacy_rx: &mut mpsc::Receiver<Action>,
) -> Result<()> {
    use crate::operation_log::{Detail, record, status};
    let log = p.lock().unwrap().log_context.clone();
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<FileCmd>();
    let state = Arc::new(Mutex::new(FileSessionState {
        cmd_tx: Some(cmd_tx.clone()),
        log_context: log.clone(),
        remote_sort: FileUiPrefs::load().remote_sort,
        ..Default::default()
    }));
    p.lock().unwrap().files = Some(state.clone());

    // Handshake with host to verify Files v2 compatibility (never silently degrade).
    let handshake = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        rpc_v2::<HandshakeResponse>(
            c,
            &Request::Handshake {
                version: FILES_PROTOCOL_VERSION,
            },
            0,
        ),
    )
    .await;

    let remote_platform = match handshake {
        Ok(Ok(info)) => {
            let initial_sort = state.lock().unwrap().remote_sort;
            let initial_dir = initial_browse_directory(&info.home, &info.platform, &info.roots);
            {
                let mut st = state.lock().unwrap();
                st.ready = true;
                st.remote_platform = info.platform.clone();
                st.remote_home = info.home.clone();
                st.remote_locations = if info.locations.is_empty() {
                    fallback_locations(&info.home, &info.platform, &info.roots)
                } else { info.locations };
                st.remote_roots = info.roots;
                st.remote_dir = initial_dir.clone();
                st.status = "已连接".into();
            }
            p.lock().unwrap().file_root = Some(initial_dir.clone());
            let _ = cmd_tx.send(FileCmd::ListPage {
                dir: initial_dir,
                sort: initial_sort,
                offset: 0,
                limit: DEFAULT_PAGE_SIZE,
                mode: PageMode::Refresh,
            });
            info.platform
        }
        Ok(Err(e)) => {
            let msg = format!(
                "对端客户端版本不兼容，不支持新版文件协议（v{FILES_PROTOCOL_VERSION}）：{e}。请升级对端 GDesk。"
            );
            {
                let mut st = state.lock().unwrap();
                st.incompatible = Some(msg.clone());
                st.status = msg;
            }
            // Keep serving legacy actions if any test/caller uses them, until connection ends.
            while let Some(a) = legacy_rx.recv().await {
                tools::handle_legacy_file_action(c, p, a).await?;
            }
            return Ok(());
        }
        Err(_) => {
            let msg = "等待对端文件服务握手超时，请检查网络连接或对端确认状态。".to_owned();
            let mut st = state.lock().unwrap();
            st.disconnected = Some(msg.clone());
            st.status = msg;
            bail!("文件服务握手超时");
        }
    };

    // Dedicated transfer queue channel so large file transfers never block browsing/sorting!
    let (xfer_tx, mut xfer_rx) = mpsc::unbounded_channel::<u64>();
    let pending_conflicts: Arc<Mutex<std::collections::HashMap<u64, oneshot::Sender<(ConflictDecision, bool)>>>> =
        Arc::new(Mutex::new(std::collections::HashMap::new()));

    // Spawn dedicated background transfer worker.
    let worker_conn = c.clone();
    let worker_state = state.clone();
    let worker_conflicts = pending_conflicts.clone();
    let worker_cmd_tx = cmd_tx.clone();
    let worker_log = log.clone();
    // Dropping the controller (including a losing select branch) cancels the worker.
    let mut transfer_tasks = tokio::task::JoinSet::new();
    transfer_tasks.spawn(async move {
        let mut queue = VecDeque::new();
        while let Some(job_id) = xfer_rx.recv().await {
            queue.push_back(job_id);
            while let Ok(next_id) = xfer_rx.try_recv() {
                queue.push_back(next_id);
            }
            while let Some(id) = queue.pop_front() {
                run_transfer_job(
                    &worker_conn,
                    &worker_state,
                    &worker_conflicts,
                    id,
                    worker_log.clone(),
                )
                .await;
                while let Ok(next_id) = xfer_rx.try_recv() {
                    queue.push_back(next_id);
                }
            }
            // Refresh remote & local panes after batch completes.
            let (dir, sort) = {
                let mut st = worker_state.lock().unwrap();
                st.local_refresh_nonce += 1;
                (st.remote_dir.clone(), st.remote_sort)
            };
            if !dir.is_empty() {
                let _ = worker_cmd_tx.send(FileCmd::ListPage {
                    dir,
                    sort,
                    offset: 0,
                    limit: DEFAULT_PAGE_SIZE,
                    mode: PageMode::Refresh,
                });
            }
        }
    });

    // Keep preparations ordered, without blocking navigation, cancellation or conflict replies.
    let (prep_tx, mut prep_rx) = mpsc::channel::<FileCmd>(16);
    let prep_conn = c.clone();
    let prep_state = state.clone();
    let prep_platform = remote_platform.clone();
    let ready_tx = xfer_tx.clone();
    transfer_tasks.spawn(async move {
        while let Some(cmd) = prep_rx.recv().await {
            let label = if matches!(cmd, FileCmd::EnqueueUpload { .. }) { "上传" } else { "下载" };
            let progress = Preparation::new(label);
            let mut stop = progress.cancel.subscribe();
            prep_state.lock().unwrap().preparing = Some(progress.clone());
            let expand = async {
                match cmd {
                    FileCmd::EnqueueUpload { local_paths, remote_dir, conflict } =>
                        expand_uploads(&prep_conn, &local_paths, &remote_dir, &prep_platform, conflict, &progress).await,
                    FileCmd::EnqueueDownload { remote_items, local_dir, conflict } =>
                        expand_downloads(&prep_conn, &remote_items, &local_dir, &prep_platform, conflict, &progress).await,
                    _ => unreachable!(),
                }
            };
            let result = tokio::select! {
                biased;
                _ = stop.wait_for(|v| *v) => None,
                jobs = expand => Some(jobs),
            };
            let mut st = prep_state.lock().unwrap();
            st.preparing = None;
            if *progress.cancel.borrow() {
                st.status = format!("已取消准备{label}");
                continue;
            }
            match result {
                Some(Ok(items)) => {
                    st.status = format!("已加入 {} 个{label}任务", items.len());
                    let transfers = Arc::make_mut(&mut st.transfers);
                    for item in items {
                        let id = item.id;
                        transfers.push(item);
                        let _ = ready_tx.send(id);
                    }
                }
                Some(Err(err)) => st.status = format!("准备{label}失败：{err}"),
                None => {}
            }
        }
    });

    let res: Result<()> = async {
        loop {
            tokio::select! {
                legacy = legacy_rx.recv() => {
                    let Some(a) = legacy else { break };
                    tools::handle_legacy_file_action(c, p, a).await?;
                }
                cmd = cmd_rx.recv() => {
                    let Some(cmd) = cmd else { break };
                    match cmd {
                        FileCmd::ListPage { dir, sort, offset, limit, mode } => {
                            {
                                let mut st = state.lock().unwrap();
                                // A queued refresh or next page can outlive the directory it belongs to.
                                if mode != PageMode::Navigate && dir != st.remote_dir {
                                    continue;
                                }
                                if mode == PageMode::Append
                                    && (sort != st.remote_sort || offset != st.remote_entries.len())
                                {
                                    continue;
                                }
                                st.remote_loading = true;
                                st.remote_error = None;
                            }
                            match rpc_v2::<PageResponse>(
                                c,
                                &Request::ListPage { dir: dir.clone(), sort, offset, limit },
                                0,
                            ).await {
                                Ok(page) => {
                                    let mut st = state.lock().unwrap();
                                    st.remote_loading = false;
                                    st.remote_dir = page.dir;
                                    st.remote_sort = sort;
                                    st.remote_total = page.total;
                                    st.remote_has_more = page.has_more;
                                    if mode == PageMode::Append {
                                        Arc::make_mut(&mut st.remote_entries).extend(page.entries);
                                    } else {
                                        st.remote_entries = Arc::new(page.entries);
                                    }
                                    st.status = format!("远端目录共 {} 项（已加载 {} 项）", st.remote_total, st.remote_entries.len());
                                }
                                Err(e) => {
                                    let mut st = state.lock().unwrap();
                                    st.remote_loading = false;
                                    st.remote_error = Some(e.to_string());
                                    st.status = format!("读取远端目录失败：{e}");
                                }
                            }
                        }
                        FileCmd::Mkdir { path, refresh_dir, sort } => {
                            let result = rpc_v2::<bool>(c, &Request::Mkdir { path }, 0).await;
                            record(log.as_ref(), "mkdir", status(result.is_ok()), Detail::default());
                            match result {
                                Ok(_) => {
                                    state.lock().unwrap().status = "已新建远端文件夹".into();
                                    let _ = cmd_tx.send(FileCmd::ListPage {
                                        dir: refresh_dir,
                                        sort,
                                        offset: 0,
                                        limit: DEFAULT_PAGE_SIZE,
                                        mode: PageMode::Refresh,
                                    });
                                }
                                Err(e) => {
                                    state.lock().unwrap().status = format!("新建文件夹失败：{e}");
                                }
                            }
                        }
                        FileCmd::Rename { src, dst, refresh_dir, sort } => {
                            let result = rpc_v2::<bool>(c, &Request::Rename { src, dst }, 0).await;
                            record(log.as_ref(), "rename", status(result.is_ok()), Detail::default());
                            match result {
                                Ok(_) => {
                                    state.lock().unwrap().status = "远端重命名成功".into();
                                    let _ = cmd_tx.send(FileCmd::ListPage {
                                        dir: refresh_dir,
                                        sort,
                                        offset: 0,
                                        limit: DEFAULT_PAGE_SIZE,
                                        mode: PageMode::Refresh,
                                    });
                                }
                                Err(e) => {
                                    state.lock().unwrap().status = format!("重命名失败：{e}");
                                }
                            }
                        }
                        FileCmd::DeleteBatch { paths, refresh_dir, sort } => {
                            let count = paths.len();
                            let mut ok_count = 0usize;
                            let mut err_msg = None;
                            for path in paths {
                                match rpc_v2::<bool>(c, &Request::Delete { path, recursive: true }, 0).await {
                                    Ok(_) => ok_count += 1,
                                    Err(e) => err_msg = Some(e.to_string()),
                                }
                            }
                            record(log.as_ref(), "delete", status(err_msg.is_none()), Detail { count: Some(count), ..Detail::default() });
                            {
                                let mut st = state.lock().unwrap();
                                st.status = match err_msg {
                                    None => format!("已删除 {ok_count} 项"),
                                    Some(e) => format!("已删除 {ok_count} 项，部分失败：{e}"),
                                };
                            }
                            let _ = cmd_tx.send(FileCmd::ListPage {
                                dir: refresh_dir,
                                sort,
                                offset: 0,
                                limit: DEFAULT_PAGE_SIZE,
                                mode: PageMode::Refresh,
                            });
                        }
                        cmd @ (FileCmd::EnqueueUpload { .. } | FileCmd::EnqueueDownload { .. }) => {
                            if prep_tx.try_send(cmd).is_err() {
                                state.lock().unwrap().status = "准备队列已满，请稍后重试".into();
                            }
                        }
                        FileCmd::ResolveConflict { job_id, decision, apply_all } => {
                            if let Some(tx) = pending_conflicts.lock().unwrap().remove(&job_id) {
                                let _ = tx.send((decision, apply_all));
                            }
                        }
                        FileCmd::RetryTransfer { job_id } => {
                            let requeue = {
                                let mut st = state.lock().unwrap();
                                if let Some(job) = Arc::make_mut(&mut st.transfers).iter_mut().find(|j| j.id == job_id) {
                                    if matches!(job.status, TransferStatus::Failed(_) | TransferStatus::Cancelled) {
                                        job.cancelled.send_replace(false);
                                        job.batch = Arc::default();
                                        job.status = TransferStatus::Queued;
                                        job.speed_bps = 0.0;
                                        job.note = None;
                                        true
                                    } else {
                                        false
                                    }
                                } else {
                                    false
                                }
                            };
                            if requeue {
                                let _ = xfer_tx.send(job_id);
                            }
                        }
                        FileCmd::ClearFinished => {
                            let mut st = state.lock().unwrap();
                            Arc::make_mut(&mut st.transfers).retain(|j| {
                                !matches!(j.status, TransferStatus::Completed { .. } | TransferStatus::Skipped)
                            });
                        }
                    }
                }
            }
        }
        Ok(())
    }
    .await;

    transfer_tasks.shutdown().await;
    {
        let mut st = state.lock().unwrap();
        if let Some(prep) = st.preparing.take() { prep.cancel.send_replace(true); }
        st.disconnected = Some("文件会话已断开".into());
        for job in Arc::make_mut(&mut st.transfers) {
            if matches!(
                job.status,
                TransferStatus::Queued
                    | TransferStatus::Running
                    | TransferStatus::Verifying
                    | TransferStatus::Saving
                    | TransferStatus::AwaitingConflict { .. }
            ) {
                job.cancelled.send_replace(true);
                job.status = TransferStatus::Failed("连接已断开".into());
            }
        }
    }
    res
}

async fn expand_uploads(
    c: &Connection,
    local_paths: &[PathBuf],
    remote_dir: &str,
    remote_platform: &str,
    conflict: ConflictMode,
    progress: &Preparation,
) -> Result<Vec<TransferItem>> {
    let batch = Arc::new(Mutex::new(None));
    let mut items = Vec::new();
    for root in local_paths {
        let name = root
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| anyhow!("不能上传根目录或非法编码路径"))?;
        validate_leaf_name(name, remote_platform)?;
        let meta = tokio::fs::symlink_metadata(root).await?;
        if is_link(&meta) {
            continue;
        }
        let remote_root = path_join_for_platform(remote_dir, name, remote_platform);
        if meta.is_dir() {
            rpc_v2::<bool>(c, &Request::Mkdir { path: remote_root.clone() }, -10).await?;
            let root_clone = root.clone();
            let scan = progress.clone();
            let tree = tokio::task::spawn_blocking(move || walk_local_tree(&root_clone, Some(&scan)))
                .await
                .unwrap_or_else(|e| Err(anyhow!("{e}")))?;
            let mut levels = std::collections::BTreeMap::<usize, Vec<String>>::new();
            for node in tree {
                let mut r_dst = remote_root.clone();
                let mut l_src = root.clone();
                for seg in &node.rel_path {
                    validate_leaf_name(seg, remote_platform)?;
                    r_dst = path_join_for_platform(&r_dst, seg, remote_platform);
                    l_src.push(seg);
                }
                if node.is_dir {
                    levels.entry(node.rel_path.len()).or_default().push(r_dst);
                } else {
                    let display = format!("{name}/{}", node.rel_path.join("/"));
                    items.push(TransferItem {
                        id: NEXT_JOB_ID.fetch_add(1, AtomicOrdering::Relaxed),
                        direction: TransferDirection::Upload,
                        src_path: l_src.to_string_lossy().into_owned(),
                        dst_path: r_dst,
                        display_name: display,
                        total_bytes: node.size,
                        size_known: true,
                        batch: batch.clone(),
                        done_bytes: 0,
                        speed_bps: 0.0,
                        status: TransferStatus::Queued,
                        note: None,
                        conflict_mode: conflict,
                        save_as_name: None,
                        cancelled: tokio::sync::watch::channel(false).0,
                    });
                }
            }
            // Parent levels must exist first. Leave host stream capacity for interactive operations.
            use futures_util::{StreamExt, TryStreamExt};
            for paths in levels.into_values() {
                futures_util::stream::iter(paths).map(Ok::<_, anyhow::Error>)
                    .try_for_each_concurrent(4, |path| async move {
                        rpc_v2::<bool>(c, &Request::Mkdir { path }, -10).await?;
                        Ok(())
                    }).await?;
            }
        } else if meta.is_file() {
            items.push(TransferItem {
                id: NEXT_JOB_ID.fetch_add(1, AtomicOrdering::Relaxed),
                direction: TransferDirection::Upload,
                src_path: root.to_string_lossy().into_owned(),
                dst_path: remote_root,
                display_name: name.to_owned(),
                total_bytes: meta.len(),
                size_known: true,
                batch: batch.clone(),
                done_bytes: 0,
                speed_bps: 0.0,
                status: TransferStatus::Queued,
                note: None,
                conflict_mode: conflict,
                save_as_name: None,
                cancelled: tokio::sync::watch::channel(false).0,
            });
        }
    }
    Ok(items)
}

async fn expand_downloads(
    c: &Connection,
    remote_items: &[(String, bool, Option<u64>)],
    local_dir: &Path,
    remote_platform: &str,
    conflict: ConflictMode,
    progress: &Preparation,
) -> Result<Vec<TransferItem>> {
    let batch = Arc::new(Mutex::new(None));
    let mut items = Vec::new();
    let local_plat = local_platform();
    for (remote_path, is_dir, size) in remote_items {
        let leaf = remote_path
            .rsplit(['/', '\\'])
            .find(|s| !s.is_empty())
            .ok_or_else(|| anyhow!("无效远端路径：{remote_path}"))?;
        validate_leaf_name(leaf, local_plat)?;
        let local_root = local_dir.join(leaf);
        if *is_dir {
            tokio::fs::create_dir_all(&local_root).await?;
            let tree = rpc_v2::<Vec<TreeItem>>(
                c,
                &Request::WalkTree {
                    path: remote_path.clone(),
                },
                -10,
            )
            .await?;
            for node in tree {
                progress.scanned.fetch_add(1, AtomicOrdering::Relaxed);
                let mut r_src = remote_path.clone();
                let mut l_dst = local_root.clone();
                for seg in &node.rel_path {
                    validate_leaf_name(seg, local_plat)?;
                    r_src = path_join_for_platform(&r_src, seg, remote_platform);
                    l_dst.push(seg);
                }
                if node.is_dir {
                    tokio::fs::create_dir_all(&l_dst).await?;
                } else {
                    let display = format!("{leaf}/{}", node.rel_path.join("/"));
                    items.push(TransferItem {
                        id: NEXT_JOB_ID.fetch_add(1, AtomicOrdering::Relaxed),
                        direction: TransferDirection::Download,
                        src_path: r_src,
                        dst_path: l_dst.to_string_lossy().into_owned(),
                        display_name: display,
                        total_bytes: node.size,
                        size_known: true,
                        batch: batch.clone(),
                        done_bytes: 0,
                        speed_bps: 0.0,
                        status: TransferStatus::Queued,
                        note: None,
                        conflict_mode: conflict,
                        save_as_name: None,
                        cancelled: tokio::sync::watch::channel(false).0,
                    });
                }
            }
        } else {
            items.push(TransferItem {
                id: NEXT_JOB_ID.fetch_add(1, AtomicOrdering::Relaxed),
                direction: TransferDirection::Download,
                src_path: remote_path.clone(),
                dst_path: local_root.to_string_lossy().into_owned(),
                display_name: leaf.to_owned(),
                total_bytes: size.unwrap_or_default(),
                size_known: size.is_some(),
                batch: batch.clone(),
                done_bytes: 0,
                speed_bps: 0.0,
                status: TransferStatus::Queued,
                note: None,
                conflict_mode: conflict,
                save_as_name: None,
                cancelled: tokio::sync::watch::channel(false).0,
            });
        }
    }
    Ok(items)
}

// Serialize the commit boundary with cancel_transfer under the same state lock.
fn advance_transfer(state: &Mutex<FileSessionState>, id: u64, status: TransferStatus) -> bool {
    let mut st = state.lock().unwrap();
    let Some(job) = Arc::make_mut(&mut st.transfers).iter_mut().find(|j| j.id == id) else {
        return false;
    };
    if *job.cancelled.borrow() { return false; }
    job.status = status;
    true
}

async fn run_transfer_job(
    c: &Connection,
    state: &Arc<Mutex<FileSessionState>>,
    pending_conflicts: &Arc<
        Mutex<std::collections::HashMap<u64, oneshot::Sender<(ConflictDecision, bool)>>>,
    >,
    job_id: u64,
    log: Option<crate::operation_log::Context>,
) {
    let snapshot = {
        let mut st = state.lock().unwrap();
        let Some(job) = Arc::make_mut(&mut st.transfers).iter_mut().find(|j| j.id == job_id) else {
            return;
        };
        // Cancel + retry can leave the original ID in the queue.
        if !matches!(job.status, TransferStatus::Queued) {
            return;
        }
        if *job.cancelled.borrow() {
            job.status = TransferStatus::Cancelled;
            return;
        }
        job.status = TransferStatus::Running;
        job.clone()
    };

    let action = match snapshot.direction { TransferDirection::Upload => "upload", TransferDirection::Download => "download" };
    let mut history = crate::operation_log::Span::start(log, action, crate::operation_log::Detail { bytes: Some(snapshot.total_bytes), ..Default::default() });

    let batch_conflict = &snapshot.batch;
    let effective_conflict = batch_conflict
        .lock()
        .unwrap()
        .unwrap_or(snapshot.conflict_mode);

    let mut stop = snapshot.cancelled.subscribe();
    let mut staged = None;
    let transfer = async {
        match snapshot.direction {
            TransferDirection::Upload => execute_upload(
                c, state, pending_conflicts, batch_conflict, job_id, &snapshot, effective_conflict,
            ).await,
            TransferDirection::Download => execute_download(
                c, state, pending_conflicts, batch_conflict, job_id, &snapshot, effective_conflict,
                &mut staged,
            ).await,
        }
    };
    let result = tokio::select! {
        biased;
        _ = stop.wait_for(|v| *v) => Ok(TransferOutcome::Cancelled),
        result = transfer => result,
    };
    if *snapshot.cancelled.borrow() {
        pending_conflicts.lock().unwrap().remove(&job_id);
        if let Some((part, meta)) = staged {
            let _ = tokio::fs::remove_file(part).await;
            let _ = tokio::fs::remove_file(meta).await;
        }
    }

    history.finish(match &result {
        Ok(TransferOutcome::Completed { .. }) => "success",
        Ok(TransferOutcome::Skipped) => "skipped",
        Ok(TransferOutcome::Cancelled) => "cancelled",
        Err(_) if *snapshot.cancelled.borrow() => "cancelled",
        Err(_) => "failed",
    });
    let mut st = state.lock().unwrap();
    if let Some(job) = Arc::make_mut(&mut st.transfers).iter_mut().find(|j| j.id == job_id) {
        job.speed_bps = 0.0;
        match result {
            Ok(TransferOutcome::Completed { final_path, note }) => {
                job.done_bytes = job.total_bytes;
                job.status = TransferStatus::Completed { final_path };
                if note.is_some() {
                    job.note = note;
                }
            }
            Ok(TransferOutcome::Skipped) => {
                job.status = TransferStatus::Skipped;
            }
            Ok(TransferOutcome::Cancelled) => {
                job.status = TransferStatus::Cancelled;
            }
            Err(e) => {
                if *job.cancelled.borrow() {
                    job.status = TransferStatus::Cancelled;
                } else {
                    job.status = TransferStatus::Failed(e.to_string());
                }
            }
        }
    }
}

enum TransferOutcome {
    Completed {
        final_path: String,
        note: Option<String>,
    },
    Skipped,
    Cancelled,
}

async fn wait_conflict_decision(
    state: &Arc<Mutex<FileSessionState>>,
    pending_conflicts: &Arc<
        Mutex<std::collections::HashMap<u64, oneshot::Sender<(ConflictDecision, bool)>>>,
    >,
    batch_conflict: &Arc<Mutex<Option<ConflictMode>>>,
    job_id: u64,
    existing_size: Option<u64>,
    existing_modified: Option<i64>,
    suggested_name: String,
) -> (ConflictDecision, bool) {
    let (tx, rx) = oneshot::channel();
    {
        let mut pending = pending_conflicts.lock().unwrap();
        pending.insert(job_id, tx);
        let mut st = state.lock().unwrap();
        if let Some(job) = Arc::make_mut(&mut st.transfers).iter_mut().find(|j| j.id == job_id) {
            if *job.cancelled.borrow() {
                pending.remove(&job_id);
                return (ConflictDecision::Cancel, false);
            }
            job.status = TransferStatus::AwaitingConflict {
                existing_size,
                existing_modified,
                suggested_name,
            };
        }
    }
    let (decision, apply_all) = rx.await.unwrap_or((ConflictDecision::Cancel, false));
    if apply_all {
        let mode = match &decision {
            ConflictDecision::Skip => Some(ConflictMode::Skip),
            ConflictDecision::Overwrite => Some(ConflictMode::Overwrite),
            ConflictDecision::SaveAs(_) => Some(ConflictMode::SaveAs),
            ConflictDecision::Cancel => None,
        };
        if let Some(m) = mode {
            *batch_conflict.lock().unwrap() = Some(m);
        }
    }
    {
        let mut st = state.lock().unwrap();
        if let Some(job) = Arc::make_mut(&mut st.transfers).iter_mut().find(|j| j.id == job_id) {
            job.status = TransferStatus::Running;
        }
    }
    (decision, apply_all)
}

async fn execute_upload(
    c: &Connection,
    state: &Arc<Mutex<FileSessionState>>,
    pending_conflicts: &Arc<
        Mutex<std::collections::HashMap<u64, oneshot::Sender<(ConflictDecision, bool)>>>,
    >,
    batch_conflict: &Arc<Mutex<Option<ConflictMode>>>,
    job_id: u64,
    snapshot: &TransferItem,
    initial_conflict: ConflictMode,
) -> Result<TransferOutcome> {
    let mut conflict = initial_conflict;
    let mut save_as_name = snapshot.save_as_name.clone();

    loop {
        if *snapshot.cancelled.borrow() {
            return Ok(TransferOutcome::Cancelled);
        }
        let mut file = tokio::fs::File::open(&snapshot.src_path).await?;
        let meta = file.metadata().await?;
        let size = meta.len();
        let modified_ns = meta.modified().ok().and_then(system_time_to_unix_ns);
        {
            let mut st = state.lock().unwrap();
            if let Some(job) = Arc::make_mut(&mut st.transfers).iter_mut().find(|j| j.id == job_id) {
                job.total_bytes = size;
            }
        }

        let (mut s, mut b) = c.open_bi().await?;
        let _ = s.set_priority(-10);
        tools::write(
            &mut s,
            &Action::FileV2(Request::PutFile {
                dst: snapshot.dst_path.clone(),
                size,
                modified_ns,
                conflict,
                save_as_name: save_as_name.clone(),
            }),
        )
        .await?;

        let reply: PutInitReply = tools::read(&mut b).await?;
        match reply {
            PutInitReply::Skipped => {
                let _ = s.finish();
                return Ok(TransferOutcome::Skipped);
            }
            PutInitReply::Err(msg) => {
                let _ = s.finish();
                bail!("{msg}");
            }
            PutInitReply::Conflict {
                existing_size,
                existing_modified,
                suggested_name,
            } => {
                let _ = s.finish();
                let (decision, _) = wait_conflict_decision(
                    state,
                    pending_conflicts,
                    batch_conflict,
                    job_id,
                    existing_size,
                    existing_modified,
                    suggested_name,
                )
                .await;
                match decision {
                    ConflictDecision::Skip => return Ok(TransferOutcome::Skipped),
                    ConflictDecision::Cancel => return Ok(TransferOutcome::Cancelled),
                    ConflictDecision::Overwrite => conflict = ConflictMode::Overwrite,
                    ConflictDecision::SaveAs(custom) => {
                        conflict = ConflictMode::SaveAs;
                        save_as_name = custom;
                    }
                }
                continue;
            }
            PutInitReply::Ready {
                final_path: _,
                resume_offset,
                resume_hash,
                restarted_note,
            } => {
                let mut note = restarted_note;
                let (start_offset, mut hasher) =
                    if resume_offset > 0 && resume_offset <= size && resume_hash.is_some() {
                        let h = hash_prefix(&mut file, resume_offset).await?;
                        if Some(h.finalize().to_hex().to_string()) == resume_hash {
                            tools::write(&mut s, &ResumeDecision::Resume { offset: resume_offset })
                                .await?;
                            note = Some(format!("已校验断点，从 {} 续传", format_size(Some(resume_offset))));
                            (resume_offset, h)
                        } else {
                            let reason = "源文件已变化，校验不匹配，已从头重试".to_owned();
                            tools::write(&mut s, &ResumeDecision::Restart { reason: reason.clone() })
                                .await?;
                            file.seek(std::io::SeekFrom::Start(0)).await?;
                            note = Some(reason);
                            (0, blake3::Hasher::new())
                        }
                    } else {
                        tools::write(&mut s, &ResumeDecision::Resume { offset: 0 }).await?;
                        (0, blake3::Hasher::new())
                    };

                file.seek(std::io::SeekFrom::Start(start_offset)).await?;
                let mut done = start_offset;
                let mut left = size - start_offset;
                let mut buf = vec![0u8; STREAM_CHUNK];
                let start_instant = Instant::now();
                let mut last_tick = start_instant;
                let mut bytes_since_start = 0u64;

                {
                    let mut st = state.lock().unwrap();
                    if let Some(job) = Arc::make_mut(&mut st.transfers).iter_mut().find(|j| j.id == job_id) {
                        job.done_bytes = done;
                        job.note = note.clone();
                    }
                }

                while left > 0 {
                    if *snapshot.cancelled.borrow() {
                        let _ = s.reset(1u32.into());
                        return Ok(TransferOutcome::Cancelled);
                    }
                    let n = (left as usize).min(buf.len());
                    file.read_exact(&mut buf[..n]).await?;
                    hasher.update(&buf[..n]);
                    s.write_all(&buf[..n]).await?;
                    left -= n as u64;
                    done += n as u64;
                    bytes_since_start += n as u64;
                    if last_tick.elapsed().as_millis() >= 100 || left == 0 {
                        let elapsed = start_instant.elapsed().as_secs_f64().max(0.001);
                        let speed = bytes_since_start as f64 / elapsed;
                        let mut st = state.lock().unwrap();
                        if let Some(job) = Arc::make_mut(&mut st.transfers).iter_mut().find(|j| j.id == job_id) {
                            job.done_bytes = done;
                            job.speed_bps = speed;
                        }
                        last_tick = Instant::now();
                    }
                }

                // Sending the digest authorizes the remote to publish the upload.
                if !advance_transfer(state, job_id, TransferStatus::Saving) {
                    return Ok(TransferOutcome::Cancelled);
                }
                s.write_all(hasher.finalize().as_bytes()).await?;
                s.finish()?;
                let finish: WireResult<String> = tools::read(&mut b).await?;
                match finish {
                    WireResult::Ok(p) => {
                        return Ok(TransferOutcome::Completed {
                            final_path: p,
                            note,
                        });
                    }
                    WireResult::Err(msg) => bail!("{msg}"),
                }
            }
        }
    }
}

async fn execute_download(
    c: &Connection,
    state: &Arc<Mutex<FileSessionState>>,
    pending_conflicts: &Arc<
        Mutex<std::collections::HashMap<u64, oneshot::Sender<(ConflictDecision, bool)>>>,
    >,
    batch_conflict: &Arc<Mutex<Option<ConflictMode>>>,
    job_id: u64,
    snapshot: &TransferItem,
    initial_conflict: ConflictMode,
    staged: &mut Option<(PathBuf, PathBuf)>,
) -> Result<TransferOutcome> {
    let mut conflict = initial_conflict;
    let mut target = PathBuf::from(&snapshot.dst_path);
    if let Some(custom) = &snapshot.save_as_name
        && !custom.is_empty()
    {
        validate_leaf_name(custom, local_platform())?;
        if let Some(parent) = target.parent() {
            target = parent.join(custom);
        }
    }
    if let Some(parent) = target.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    let mut overwrite = false;
    if target.try_exists().unwrap_or(false) {
        match conflict {
            ConflictMode::Skip => return Ok(TransferOutcome::Skipped),
            ConflictMode::Overwrite => overwrite = true,
            ConflictMode::SaveAs => target = find_unique_local_path(&target),
            ConflictMode::Ask => {
                let meta = tokio::fs::symlink_metadata(&target).await.ok();
                let existing_size = meta.as_ref().map(|m| m.len());
                let existing_modified = meta
                    .as_ref()
                    .and_then(|m| m.modified().ok())
                    .and_then(system_time_to_unix_secs);
                let suggested = find_unique_local_path(&target)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("copy")
                    .to_owned();
                let (decision, _) = wait_conflict_decision(
                    state,
                    pending_conflicts,
                    batch_conflict,
                    job_id,
                    existing_size,
                    existing_modified,
                    suggested,
                )
                .await;
                match decision {
                    ConflictDecision::Skip => return Ok(TransferOutcome::Skipped),
                    ConflictDecision::Cancel => return Ok(TransferOutcome::Cancelled),
                    ConflictDecision::Overwrite => {
                        conflict = ConflictMode::Overwrite;
                        overwrite = true;
                    }
                    ConflictDecision::SaveAs(custom) => {
                        if let Some(name) = custom.filter(|s| !s.is_empty()) {
                            validate_leaf_name(&name, local_platform())?;
                            if let Some(parent) = target.parent() {
                                target = parent.join(name);
                            }
                            if target.try_exists().unwrap_or(false) {
                                target = find_unique_local_path(&target);
                            }
                        } else {
                            target = find_unique_local_path(&target);
                        }
                    }
                }
            }
        }
    }
    let _ = conflict;

    if *snapshot.cancelled.borrow() {
        return Ok(TransferOutcome::Cancelled);
    }

    let (mut s, mut b) = c.open_bi().await?;
    let _ = s.set_priority(-10);
    tools::write(
        &mut s,
        &Action::FileV2(Request::GetFile {
            src: snapshot.src_path.clone(),
        }),
    )
    .await?;

    let init: WireResult<GetInitMeta> = tools::read(&mut b).await?;
    let meta = match init {
        WireResult::Ok(m) => m,
        WireResult::Err(msg) => bail!("{msg}"),
    };
    {
        let mut st = state.lock().unwrap();
        if let Some(job) = Arc::make_mut(&mut st.transfers).iter_mut().find(|j| j.id == job_id) {
            job.total_bytes = meta.size;
            job.size_known = true;
        }
    }

    let (mut part_file, resume_offset, resume_hash, resume_hasher, mut note) =
        prepare_receiver_part(&target, meta.size, meta.modified_ns).await?;
    *staged = Some(part_paths(&target));
    tools::write(&mut s, &(resume_offset, resume_hash)).await?;

    let decision: ResumeDecision = tools::read(&mut b).await?;
    let (part_path, meta_path) = part_paths(&target);
    let (start_offset, mut hasher) = match decision {
        ResumeDecision::Resume { offset } if offset > 0 => {
            ensure!(
                offset <= meta.size && offset <= resume_offset,
                "对端返回的续传偏移量非法"
            );
            let h = match resume_hasher {
                Some(h) if offset == resume_offset => h,
                _ => hash_prefix(&mut part_file, offset).await?,
            };
            part_file.seek(std::io::SeekFrom::Start(offset)).await?;
            note = Some(format!("已校验断点，从 {} 续传", format_size(Some(offset))));
            (offset, h)
        }
        ResumeDecision::Restart { reason } => {
            part_file.set_len(0).await?;
            part_file.seek(std::io::SeekFrom::Start(0)).await?;
            let pm = PartMeta {
                src_size: meta.size,
                src_modified_ns: meta.modified_ns,
            };
            let _ = tokio::fs::write(&meta_path, serde_json::to_vec(&pm)?).await;
            note = Some(reason);
            (0, blake3::Hasher::new())
        }
        _ => {
            part_file.seek(std::io::SeekFrom::Start(0)).await?;
            (0, blake3::Hasher::new())
        }
    };

    {
        let mut st = state.lock().unwrap();
        if let Some(job) = Arc::make_mut(&mut st.transfers).iter_mut().find(|j| j.id == job_id) {
            job.done_bytes = start_offset;
            job.note = note.clone();
        }
    }

    let mut done = start_offset;
    let mut left = meta.size.checked_sub(start_offset).context("无效续传偏移量")?;
    let mut buf = vec![0u8; STREAM_CHUNK];
    let start_instant = Instant::now();
    let mut last_tick = start_instant;
    let mut bytes_since_start = 0u64;

    while left > 0 {
        let n = (left as usize).min(buf.len());
        b.read_exact(&mut buf[..n]).await?;
        hasher.update(&buf[..n]);
        part_file.write_all(&buf[..n]).await?;
        left -= n as u64;
        done += n as u64;
        bytes_since_start += n as u64;
        if last_tick.elapsed().as_millis() >= 100 || left == 0 {
            let elapsed = start_instant.elapsed().as_secs_f64().max(0.001);
            let speed = bytes_since_start as f64 / elapsed;
            let mut st = state.lock().unwrap();
            if let Some(job) = Arc::make_mut(&mut st.transfers).iter_mut().find(|j| j.id == job_id) {
                job.done_bytes = done;
                job.speed_bps = speed;
            }
            last_tick = Instant::now();
        }
    }

    if !advance_transfer(state, job_id, TransferStatus::Verifying) {
        return Ok(TransferOutcome::Cancelled);
    }
    let mut expected_hash = [0u8; 32];
    b.read_exact(&mut expected_hash).await?;
    if &expected_hash != hasher.finalize().as_bytes() {
        drop(part_file);
        let _ = tokio::fs::remove_file(&part_path).await;
        let _ = tokio::fs::remove_file(&meta_path).await;
        let _ = tools::write(&mut s, &false).await;
        bail!("BLAKE3 校验失败");
    }
    part_file.sync_all().await?;
    drop(part_file);
    if !advance_transfer(state, job_id, TransferStatus::Saving) {
        return Ok(TransferOutcome::Cancelled);
    }
    commit_part_file(&part_path, &meta_path, &target, overwrite).await?;
    let _ = tools::write(&mut s, &true).await;
    let _ = s.finish();

    Ok(TransferOutcome::Completed {
        final_path: target.to_string_lossy().into_owned(),
        note,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn natural_sort_and_all_icon_categories_and_missing_fields() {
        let mut names = vec![
            "文件10.txt",
            "文件2.txt",
            "文件1.txt",
            "文件20.txt",
            "Photo_9.png",
            "Photo_10.png",
        ];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(
            names,
            vec![
                "Photo_9.png",
                "Photo_10.png",
                "文件1.txt",
                "文件2.txt",
                "文件10.txt",
                "文件20.txt"
            ]
        );

        let samples = [
            (true, "我的文件夹", FileCategory::Folder),
            (false, "截图.png", FileCategory::Image),
            (false, "演示.mp4", FileCategory::Video),
            (false, "录音.flac", FileCategory::Audio),
            (false, "手册.pdf", FileCategory::Pdf),
            (false, "纪要.docx", FileCategory::Document),
            (false, "财务.xlsx", FileCategory::Spreadsheet),
            (false, "汇报.pptx", FileCategory::Presentation),
            (false, "归档.tar.gz", FileCategory::Archive),
            (false, "main.rs", FileCategory::Code),
            (false, "setup.exe", FileCategory::Executable),
            (false, "readme.unknownext", FileCategory::Generic),
        ];
        for (is_dir, name, expected) in samples {
            assert_eq!(classify_name(is_dir, name), expected, "sample {name}");
        }

        assert_eq!(format_size(None), "—");
        assert_eq!(format_time(None), "—");
        assert!(!format_time(Some(1_767_225_600)).contains("UTC"));
    }

    #[test]
    fn cross_page_sorting_covers_entire_mixed_directory() -> Result<()> {
        let dir = tempfile::tempdir()?;
        // Create 3 folders and 240 files (> DEFAULT_PAGE_SIZE=200)
        for name in ["目录10", "目录2", "目录1"] {
            let sub = dir.path().join(name);
            std::fs::create_dir(&sub)?;
            // Put large file inside folder to confirm directory size is NEVER recursively scanned.
            std::fs::write(sub.join("inside.bin"), vec![1u8; 64 * 1024])?;
        }
        for i in 1..=235 {
            let name = format!("文件{i}.txt");
            let size = if i == 235 {
                90_000
            } else if i == 1 {
                5
            } else {
                (i as usize) * 10
            };
            std::fs::write(dir.path().join(name), vec![b'a'; size])?;
        }
        // Mixed types on the directory
        std::fs::write(dir.path().join("zzz_巨无霸.zip"), vec![b'z'; 120_000])?;
        std::fs::write(dir.path().join("报表.xlsx"), b"csv")?;
        std::fs::write(dir.path().join("幻灯.pptx"), b"ppt")?;
        std::fs::write(dir.path().join("脚本.py"), b"print(1)")?;
        std::fs::write(dir.path().join("应用.exe"), b"MZ")?;

        // 1. Default page 1 (limit 50): directories first in natural order, then files in natural order
        let p1 = list_directory_page(
            dir.path().to_str().unwrap(),
            SortSpec::default(),
            0,
            50,
        )?;
        assert_eq!(p1.total, 243);
        assert!(p1.has_more);
        assert_eq!(p1.entries.len(), 50);
        assert_eq!(p1.entries[0].name, "目录1");
        assert_eq!(p1.entries[1].name, "目录2");
        assert_eq!(p1.entries[2].name, "目录10");
        assert!(p1.entries[0].is_dir && p1.entries[0].size.is_none());

        // Find 文件2.txt and 文件10.txt across pages -> 文件2 MUST come before 文件10
        let all_name_sorted = list_directory_page(
            dir.path().to_str().unwrap(),
            SortSpec::default(),
            0,
            300,
        )?;
        let pos2 = all_name_sorted
            .entries
            .iter()
            .position(|e| e.name == "文件2.txt")
            .unwrap();
        let pos10 = all_name_sorted
            .entries
            .iter()
            .position(|e| e.name == "文件10.txt")
            .unwrap();
        assert!(pos2 < pos10);

        // 2. Cross-page Size DESC sort with small page limit (50):
        // zzz_巨无霸.zip (120000 B) and 文件235.txt (90000 B) MUST appear right after the 3 dirs on page 1!
        let size_desc = list_directory_page(
            dir.path().to_str().unwrap(),
            SortSpec {
                column: SortColumn::Size,
                ascending: false,
            },
            0,
            50,
        )?;
        assert_eq!(size_desc.entries[3].name, "zzz_巨无霸.zip");
        assert_eq!(size_desc.entries[3].size, Some(120_000));
        assert_eq!(size_desc.entries[4].name, "文件235.txt");
        assert_eq!(size_desc.entries[4].size, Some(90_000));

        // 3. Modified time ascending & descending sort by actual numeric timestamp
        let mut synthetic = vec![
            FileEntry {
                name: "old.txt".into(),
                is_dir: false,
                is_symlink: false,
                size: Some(10),
                modified: Some(1_700_000_000),
                created: None,
            },
            FileEntry {
                name: "new.txt".into(),
                is_dir: false,
                is_symlink: false,
                size: Some(10),
                modified: Some(1_760_000_000),
                created: None,
            },
            FileEntry {
                name: "missing.txt".into(),
                is_dir: false,
                is_symlink: false,
                size: Some(10),
                modified: None,
                created: None,
            },
        ];
        sort_entries(
            &mut synthetic,
            SortSpec {
                column: SortColumn::Modified,
                ascending: true,
            },
        );
        assert_eq!(synthetic[0].name, "old.txt");
        assert_eq!(synthetic[1].name, "new.txt");
        assert_eq!(synthetic[2].name, "missing.txt");

        sort_entries(
            &mut synthetic,
            SortSpec {
                column: SortColumn::Modified,
                ascending: false,
            },
        );
        assert_eq!(synthetic[0].name, "new.txt");
        assert_eq!(synthetic[1].name, "old.txt");
        assert_eq!(synthetic[2].name, "missing.txt");
        Ok(())
    }

    #[test]
    fn cross_platform_paths_and_leaf_validation() {
        assert_eq!(
            path_join_for_platform("/Users/alice", "项目文档", "macos"),
            "/Users/alice/项目文档"
        );
        assert_eq!(
            path_parent_for_platform("/Users/alice/项目文档", "macos").as_deref(),
            Some("/Users/alice")
        );
        assert_eq!(
            path_join_for_platform("C:\\Users\\bob", "项目文档", "windows"),
            "C:\\Users\\bob\\项目文档"
        );
        assert_eq!(
            path_parent_for_platform("C:\\Users", "windows").as_deref(),
            Some("C:\\")
        );
        assert!(validate_leaf_name("中文报告 2026.pdf", "windows").is_ok());
        assert!(validate_leaf_name("中文报告 2026.pdf", "macos").is_ok());
        assert!(validate_leaf_name("bad:name.txt", "windows").is_err());
        assert!(validate_leaf_name("bad:name.txt", "macos").is_ok());
        assert!(validate_leaf_name("../escape", "macos").is_err());
    }

    #[tokio::test]
    async fn v2_bidirectional_chinese_dir_transfer_conflicts_and_verified_resume() -> Result<()> {
        let (_a, _b, caller, host) = crate::tests::pair().await?;
        let root = tempfile::tempdir()?;
        let local_src = root.path().join("local_src");
        let remote_dir = root.path().join("remote_dir");
        let local_dl = root.path().join("local_dl");
        std::fs::create_dir_all(local_src.join("中文目录/子目录"))?;
        std::fs::create_dir_all(&remote_dir)?;
        std::fs::create_dir_all(&local_dl)?;

        let payload_a = vec![0x42u8; 600_000];
        let payload_b = b"hello chinese file content".to_vec();
        std::fs::write(local_src.join("中文目录/文件2.bin"), &payload_a)?;
        std::fs::write(local_src.join("中文目录/子目录/说明10.txt"), &payload_b)?;

        let log_dir = tempfile::tempdir()?;
        let host_log = log_dir.path().join("host.log");
        let ctrl_log = log_dir.path().join("controller.log");
        let host_panel = PanelRef::default();
        host_panel.lock().unwrap().log_context = Some(crate::operation_log::Context::test(host_log.clone(), "files", "host"));
        let hp = host_panel.clone();
        let host_task = tokio::spawn(async move { run_host(&host, &hp).await });

        let ctrl_panel = PanelRef::default();
        ctrl_panel.lock().unwrap().log_context = Some(crate::operation_log::Context::test(ctrl_log.clone(), "files", "controller"));
        let cp = ctrl_panel.clone();
        let (_ltx, mut lrx) = mpsc::channel(4);
        let ctrl_task = tokio::spawn(async move { run_controller(&caller, &cp, &mut lrx).await });

        // Wait for v2 handshake
        let state = tokio::time::timeout(Duration::from_secs(4), async {
            loop {
                if let Some(st) = ctrl_panel.lock().unwrap().files.clone()
                    && st.lock().unwrap().ready
                {
                    return st;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await?;
        let cmd_tx = state.lock().unwrap().cmd_tx.clone().unwrap();

        // 1. Pre-create a verified partial file for 文件2.bin to test verified resume!
        let remote_folder = remote_dir.join("中文目录");
        std::fs::create_dir_all(&remote_folder)?;
        let remote_file_a = remote_folder.join("文件2.bin");
        let (part_a, meta_a) = part_paths(&remote_file_a);
        let src_meta_a = std::fs::metadata(local_src.join("中文目录/文件2.bin"))?;
        std::fs::write(&part_a, &payload_a[..200_000])?;
        std::fs::write(
            &meta_a,
            serde_json::to_vec(&PartMeta {
                src_size: src_meta_a.len(),
                src_modified_ns: src_meta_a.modified().ok().and_then(system_time_to_unix_ns),
            })?,
        )?;
        // Final file must NOT exist while partial exists
        assert!(!remote_file_a.exists());

        // Upload 中文目录 -> remote_dir
        cmd_tx.send(FileCmd::EnqueueUpload {
            local_paths: vec![local_src.join("中文目录")],
            remote_dir: remote_dir.to_string_lossy().into_owned(),
            conflict: ConflictMode::Ask,
        })?;

        // Wait for both upload jobs to finish
        tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                let done = {
                    let st = state.lock().unwrap();
                    st.transfers.len() == 2
                        && st
                            .transfers
                            .iter()
                            .all(|j| matches!(j.status, TransferStatus::Completed { .. }))
                };
                if done {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        })
        .await?;

        assert_eq!(std::fs::read(&remote_file_a)?, payload_a);
        assert!(!part_a.exists());
        assert_eq!(
            std::fs::read(remote_dir.join("中文目录/子目录/说明10.txt"))?,
            payload_b
        );
        // Confirm verified resume note was recorded on 文件2.bin
        let resumed_note = state
            .lock()
            .unwrap()
            .transfers
            .iter()
            .find(|j| j.display_name.contains("文件2.bin"))
            .and_then(|j| j.note.clone())
            .unwrap_or_default();
        assert!(resumed_note.contains("续传"), "got note: {resumed_note}");

        // 2. Test Conflict Handling (Skip, SaveAs, Overwrite)
        // Re-upload 说明10.txt with Ask -> expect AwaitingConflict -> choose SaveAs!
        let new_content = b"updated content v2".to_vec();
        std::fs::write(local_src.join("中文目录/子目录/说明10.txt"), &new_content)?;
        cmd_tx.send(FileCmd::EnqueueUpload {
            local_paths: vec![local_src.join("中文目录/子目录/说明10.txt")],
            remote_dir: remote_dir.join("中文目录/子目录").to_string_lossy().into_owned(),
            conflict: ConflictMode::Ask,
        })?;
        let conflict_id = tokio::time::timeout(Duration::from_secs(4), async {
            loop {
                if let Some(j) = state
                    .lock()
                    .unwrap()
                    .transfers
                    .iter()
                    .find(|j| matches!(j.status, TransferStatus::AwaitingConflict { .. }))
                {
                    return j.id;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await?;
        cmd_tx.send(FileCmd::ResolveConflict {
            job_id: conflict_id,
            decision: ConflictDecision::SaveAs(None),
            apply_all: false,
        })?;
        tokio::time::timeout(Duration::from_secs(4), async {
            loop {
                if state
                    .lock()
                    .unwrap()
                    .transfers
                    .iter()
                    .find(|j| j.id == conflict_id)
                    .is_some_and(|j| matches!(j.status, TransferStatus::Completed { .. }))
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await?;
        // Original untouched, SaveAs sibling created!
        assert_eq!(
            std::fs::read(remote_dir.join("中文目录/子目录/说明10.txt"))?,
            payload_b
        );
        assert_eq!(
            std::fs::read(remote_dir.join("中文目录/子目录/说明10 (1).txt"))?,
            new_content
        );

        // 3. Test Download with corrupted/mismatched partial file -> must NOT blindly resume, must restart from 0!
        let dl_target = local_dl.join("中文目录/文件2.bin");
        std::fs::create_dir_all(dl_target.parent().unwrap())?;
        let (dl_part, dl_meta) = part_paths(&dl_target);
        std::fs::write(&dl_part, vec![0x99u8; 50_000])?; // wrong bytes!
        std::fs::write(&dl_meta, b"corrupt")?;

        cmd_tx.send(FileCmd::EnqueueDownload {
            remote_items: vec![(remote_dir.join("中文目录").to_string_lossy().into_owned(), true, None)],
            local_dir: local_dl.clone(),
            conflict: ConflictMode::Overwrite,
        })?;
        tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                let all_done = {
                    let st = state.lock().unwrap();
                    let dl_jobs: Vec<_> = st
                        .transfers
                        .iter()
                        .filter(|j| j.direction == TransferDirection::Download)
                        .collect();
                    dl_jobs.len() == 3
                        && dl_jobs
                            .iter()
                            .all(|j| matches!(j.status, TransferStatus::Completed { .. }))
                };
                if all_done {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        })
        .await?;
        assert_eq!(std::fs::read(&dl_target)?, payload_a);
        assert!(!dl_part.exists());
        let restart_note = state
            .lock()
            .unwrap()
            .transfers
            .iter()
            .find(|j| j.direction == TransferDirection::Download && j.display_name.contains("文件2.bin"))
            .and_then(|j| j.note.clone())
            .unwrap_or_default();
        assert!(restart_note.contains("从头"), "expected restart note, got: {restart_note}");

        ctrl_task.abort();
        host_task.abort();
        for path in [host_log, ctrl_log] {
            let log = std::fs::read_to_string(path)?;
            let entries: Vec<serde_json::Value> = log.lines().map(serde_json::from_str).collect::<std::result::Result<_, _>>()?;
            for event in ["upload", "download"] {
                assert!(entries.iter().any(|e| e["event"] == event && e["result"] == "success"), "log missing {event}: {log}");
            }
            assert!(!log.contains("hello chinese file content"));
            assert!(!log.contains("local_src"));
            assert!(!log.contains("remote_dir"));
        }
        Ok(())
    }

    #[tokio::test]
    async fn stalled_directory_preparation_allows_browsing_retry_and_cancel() -> Result<()> {
        let (_a, _b, caller, host) = crate::tests::pair().await?;
        let panel = PanelRef::default();
        let (_keep, mut legacy) = mpsc::channel(1);
        let root = tempfile::tempdir()?;
        let scenario = async {
            let (mut s, mut b) = host.accept_bi().await?;
            let _: Action = tools::read(&mut b).await?;
            tools::write(&mut s, &WireResult::Ok(HandshakeResponse {
                version: FILES_PROTOCOL_VERSION, platform: "unix".into(), home: "/home".into(),
                roots: vec![], locations: vec![],
            })).await?;
            s.finish()?;
            let (mut s, mut b) = host.accept_bi().await?;
            let _: Action = tools::read(&mut b).await?;
            let page = PageResponse {
                dir: "/home".into(), total: 0, offset: 0, has_more: false, entries: vec![],
            };
            tools::write(&mut s, &WireResult::Ok(page.clone())).await?;
            s.finish()?;
            let state = panel.lock().unwrap().files.clone().unwrap();
            let tx = state.lock().unwrap().cmd_tx.clone().unwrap();
            tx.send(FileCmd::EnqueueDownload {
                remote_items: vec![("/home/slow".into(), true, None)],
                local_dir: root.path().to_owned(), conflict: ConflictMode::Ask,
            })?;
            let (_hold, mut tree) = host.accept_bi().await?;
            assert!(matches!(tools::read::<Action>(&mut tree).await?, Action::FileV2(Request::WalkTree { .. })));
            for fail in [true, false] {
                let sort = state.lock().unwrap().remote_sort;
                tx.send(FileCmd::ListPage {
                    dir: "/home".into(), sort, offset: 0, limit: 200, mode: PageMode::Append,
                })?;
                let (mut s, mut b) = host.accept_bi().await?;
                assert!(matches!(tools::read::<Action>(&mut b).await?, Action::FileV2(Request::ListPage { .. })));
                let reply = if fail { WireResult::Err("retry".into()) } else { WireResult::Ok(page.clone()) };
                tools::write(&mut s, &reply).await?;
                s.finish()?;
                loop {
                    let ready = {
                        let st = state.lock().unwrap();
                        !st.remote_loading && st.remote_error.is_some() == fail
                    };
                    if ready { break; }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }
            state.lock().unwrap().preparing.as_ref().unwrap().cancel.send_replace(true);
            while state.lock().unwrap().preparing.is_some() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert!(state.lock().unwrap().transfers.is_empty());
            Ok::<_, anyhow::Error>(())
        };
        tokio::select! {
            res = run_controller(&caller, &panel, &mut legacy) => { res?; bail!("early controller exit") },
            result = tokio::time::timeout(Duration::from_secs(5), scenario) => result?,
        }
    }

    #[tokio::test]
    async fn cancelled_directory_scan_stops_before_building_a_batch() -> Result<()> {
        let root = tempfile::tempdir()?;
        let progress = Preparation::new("上传");
        progress.cancel.send_replace(true);
        assert!(walk_local_tree(root.path(), Some(&progress)).is_err());
        assert_eq!(progress.scanned.load(AtomicOrdering::Relaxed), 0);
        Ok(())
    }

    #[tokio::test]
    async fn cancel_while_waiting_for_final_digest_keeps_original_and_removes_parts() -> Result<()> {
        let (_a, _b, caller, host) = crate::tests::pair().await?;
        let folder = tempfile::tempdir()?;
        let target = folder.path().join("first");
        std::fs::write(&target, b"original")?;
        let jobs = expand_downloads(&caller, &[("first".into(), false, Some(3))],
            folder.path(), "unix", ConflictMode::Overwrite, &Preparation::new("下载")).await?;
        let id = jobs[0].id;
        let state = Arc::new(Mutex::new(FileSessionState {
            transfers: Arc::new(jobs), ..Default::default()
        }));
        let server = async {
            let (mut s, mut b) = host.accept_bi().await?;
            let _: Action = tools::read(&mut b).await?;
            tools::write(&mut s, &WireResult::Ok(GetInitMeta {size:3, modified_ns:None})).await?;
            let _: (u64, Option<String>) = tools::read(&mut b).await?;
            tools::write(&mut s, &ResumeDecision::Resume {offset:0}).await?;
            s.write_all(b"new").await?;
            loop {
                if matches!(state.lock().unwrap().transfers[0].status, TransferStatus::Verifying) { break; }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            state.lock().unwrap().cancel_transfer(id);
            let _ = s.write_all(blake3::hash(b"new").as_bytes()).await;
            Ok::<_, anyhow::Error>(())
        };
        let conflicts = Arc::default();
        let task = run_transfer_job(&caller, &state, &conflicts, id, None);
        let (_, result) = tokio::time::timeout(Duration::from_secs(4), async {
            tokio::join!(task, server)
        }).await?;
        result?;
        assert!(matches!(state.lock().unwrap().transfers[0].status, TransferStatus::Cancelled));
        assert_eq!(std::fs::read(&target)?, b"original");
        let (part, meta) = part_paths(&target);
        assert!(!part.exists() && !meta.exists());
        Ok(())
    }

    #[tokio::test]
    async fn cancellation_interrupts_stalled_receive_and_respects_commit_boundary() -> Result<()> {
        let (_a, _b, caller, _host) = crate::tests::pair().await?;
        let folder = tempfile::tempdir()?;
        let target = folder.path().join("first");
        std::fs::write(&target, b"original")?;
        let jobs = expand_downloads(&caller, &[("first".into(), false, None)],
            folder.path(), "unix", ConflictMode::Overwrite, &Preparation::new("下载")).await?;
        let id = jobs[0].id;
        let state = Arc::new(Mutex::new(FileSessionState {
            transfers: Arc::new(jobs), ..Default::default()
        }));
        let conflicts = Arc::default();
        let task = run_transfer_job(&caller, &state, &conflicts, id, None);
        tokio::pin!(task);
        assert!(tokio::time::timeout(Duration::from_millis(40), &mut task).await.is_err());
        state.lock().unwrap().cancel_transfer(id);
        tokio::time::timeout(Duration::from_secs(1), task).await?;
        assert!(!advance_transfer(&state, id, TransferStatus::Saving));
        assert_eq!(std::fs::read(target)?, b"original");
        let mut st = state.lock().unwrap();
        let job = &mut Arc::make_mut(&mut st.transfers)[0];
        assert!(matches!(job.status, TransferStatus::Cancelled));
        job.cancelled.send_replace(false);
        job.status = TransferStatus::Saving;
        job.cancel();
        assert!(!*job.cancelled.borrow());
        Ok(())
    }

    #[tokio::test]
    async fn conflicts_are_scoped_to_one_enqueue_and_stale_queue_ids_are_ignored() -> Result<()> {
        let (_a, _b, caller, _host) = crate::tests::pair().await?;
        let folder = tempfile::tempdir()?;
        let files = [("first".into(), false, Some(77)), ("second".into(), false, None)];
        let progress = Preparation::new("下载");
        let expand = || expand_downloads(&caller, &files, folder.path(), "unix", ConflictMode::Ask, &progress);
        let mut first = expand().await?;
        let second = expand().await?;
        *first[0].batch.lock().unwrap() = Some(ConflictMode::Overwrite);
        assert!(matches!(*first[1].batch.lock().unwrap(), Some(ConflictMode::Overwrite)));
        assert!(second[0].batch.lock().unwrap().is_none());
        assert!(first[0].size_known && first[0].total_bytes == 77 && !first[1].size_known);
        let id = first[0].id;
        first[0].status = TransferStatus::Completed { final_path: "first".into() };
        let state = Arc::new(Mutex::new(FileSessionState {
            transfers: Arc::new(first), ..Default::default()
        }));
        tokio::time::timeout(Duration::from_secs(1),
            run_transfer_job(&caller, &state, &Arc::default(), id, None)).await?;
        assert!(matches!(state.lock().unwrap().transfers[0].status, TransferStatus::Completed { .. }));
        Ok(())
    }

    #[tokio::test]
    async fn incompatible_legacy_host_reports_clear_error_without_silent_degrade() -> Result<()> {
        let (_a, _b, caller, host) = crate::tests::pair().await?;
        // Simulate an old host that resets/closes stream on unknown Action::FileV2
        let legacy_host = tokio::spawn(async move {
            if let Ok((mut s, mut b)) = host.accept_bi().await {
                let mut buf = [0u8; 16];
                let _ = b.read(&mut buf).await;
                let _ = s.reset(1u32.into());
            }
        });
        let ctrl_panel = PanelRef::default();
        let cp = ctrl_panel.clone();
        let (_ltx, mut lrx) = mpsc::channel(4);
        let ctrl_task = tokio::spawn(async move { run_controller(&caller, &cp, &mut lrx).await });

        let msg = tokio::time::timeout(Duration::from_secs(4), async {
            loop {
                if let Some(st) = ctrl_panel.lock().unwrap().files.clone()
                    && let Some(err) = st.lock().unwrap().incompatible.clone()
                {
                    return err;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await?;
        assert!(msg.contains("不兼容"), "unexpected message: {msg}");
        ctrl_task.abort();
        legacy_host.abort();
        Ok(())
    }
}


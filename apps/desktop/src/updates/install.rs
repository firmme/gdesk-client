use super::Available;
use anyhow::{Context, Result, bail, ensure};
use semver::Version;
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
#[cfg(target_os = "macos")]
#[path = "mac_handoff.rs"]
pub(super) mod mac_handoff;

const PREFIX: &str = ".gdesk-update-";
const APPLY: &str = "--gdesk-apply-update";
const STARTED: &str = "--gdesk-update-started";
#[cfg(target_os = "macos")]
const LAUNCH_SERVICES: &str = "--gdesk-launch-services";
const MAX_ENTRY: u64 = 128 * 1024 * 1024;
#[cfg(windows)]
const PAYLOAD: &str = "GDesk.exe";
#[cfg(target_os = "macos")]
const PAYLOAD: &str = "GDesk.app";
#[cfg(windows)]
const OLD: &str = "previous.exe";
#[cfg(target_os = "macos")]
const OLD: &str = PAYLOAD;

fn allowed() -> bool {
    if crate::service::is_host() {
        return false;
    }
    #[cfg(windows)]
    if crate::service::is_service_mode() || crate::admin::elevated() {
        return false;
    }
    #[cfg(target_os = "macos")]
    if unsafe { libc::geteuid() } == 0 {
        return false;
    }
    true
}
fn target() -> Result<PathBuf> {
    let exe = std::env::current_exe()?.canonicalize()?;
    #[cfg(windows)]
    {
        Ok(exe)
    }
    #[cfg(target_os = "macos")]
    {
        let app = exe.ancestors().nth(3).context("未从 GDesk.app 启动")?;
        ensure!(
            app.extension() == Some(OsStr::new("app"))
                && exe == app.join("Contents/MacOS/GDesk")
                && !app.to_string_lossy().contains("/AppTranslocation/"),
            "请先把 GDesk.app 放到「应用程序」再更新"
        );
        Ok(app.to_owned())
    }
}
fn regular(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file())
}
fn stage_for(stage: &Path, target: &Path) -> bool {
    let parent = target.parent();
    parent.is_some()
        && stage.parent() == parent
        && stage
            .file_name()
            .and_then(OsStr::to_str)
            .is_some_and(|n| n.starts_with(PREFIX))
        && fs::symlink_metadata(stage).is_ok_and(|m| m.file_type().is_dir())
        && stage.canonicalize().is_ok_and(|p| p == stage)
}

pub struct Stage {
    pub dir: tempfile::TempDir,
    target: PathBuf,
}
pub struct Staged {
    stage: Stage,
    version: Version,
    fingerprint: String,
}
impl Stage {
    pub fn new() -> Result<Self> {
        ensure!(
            allowed(),
            "请从普通用户的客户端更新，不要从管理员或服务进程更新"
        );
        let target = target()?;
        let mut builder = tempfile::Builder::new();
        builder.prefix(PREFIX);
        #[cfg(target_os="macos")]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let dir = builder.tempdir_in(target.parent().context("无安装目录")?)
            .context("应用所在目录不可写；请移到可写的安装目录")?;
        Ok(Self { dir, target })
    }
    pub fn unpack(self, a: Available) -> Result<Staged> {
        let payload = unpack_zip(&self.dir.path().join("download.zip"), self.dir.path())?;
        let fingerprint = validate(&payload, &a.version)?;
        fs::remove_file(self.dir.path().join("download.zip"))?;
        Ok(Staged {
            stage: self,
            version: a.version,
            fingerprint,
        })
    }
}

#[cfg(windows)]
fn entry_path(name: &str, _dir: bool) -> Result<Option<&str>> {
    ensure!(name == PAYLOAD && !_dir, "ZIP 仅允许包含 GDesk.exe");
    Ok(Some(name))
}

#[cfg(target_os = "macos")]
fn entry_path(name: &str, dir: bool) -> Result<Option<&str>> {
    if name == "__MACOSX/" || name.starts_with("__MACOSX/") {
        return Ok(None);
    }
    // Older ditto archives may store AppleDouble sidecars alongside bundle
    // entries. They are not required for the sealed bundle; never extract them.
    if !dir
        && matches!(
            name,
            "GDesk.app/._Contents"
                | "GDesk.app/Contents/._Info.plist"
                | "GDesk.app/Contents/.__CodeSignature"
                | "GDesk.app/Contents/._MacOS"
                | "GDesk.app/Contents/._Resources"
                | "GDesk.app/Contents/_CodeSignature/._CodeResources"
                | "GDesk.app/Contents/MacOS/._GDesk"
                | "GDesk.app/Contents/Resources/._GDesk.icns"
        )
    {
        return Ok(None);
    }
    if dir {
        ensure!(
            matches!(
                name,
                "GDesk.app/"
                    | "GDesk.app/Contents/"
                    | "GDesk.app/Contents/MacOS/"
                    | "GDesk.app/Contents/Resources/"
                    | "GDesk.app/Contents/_CodeSignature/"
            ),
            "应用包包含意外目录"
        );
        return Ok(None);
    }
    ensure!(
        matches!(
            name,
            "GDesk.app/Contents/Info.plist"
                | "GDesk.app/Contents/MacOS/GDesk"
                | "GDesk.app/Contents/Resources/GDesk.icns"
                | "GDesk.app/Contents/_CodeSignature/CodeResources"
        ),
        "应用包含意外文件"
    );
    Ok(Some(name))
}

fn unpack_zip(zip: &Path, root: &Path) -> Result<PathBuf> {
    let mut bundle = zip::ZipArchive::new(File::open(zip)?)?;
    ensure!(bundle.len() <= 24, "更新包包含意外数量的文件");
    let mut total = 0;
    for i in 0..bundle.len() {
        let entry = bundle.by_index(i)?;
        let Some(name) = entry_path(entry.name(), entry.is_dir())? else {
            continue;
        };
        ensure!(
            entry
                .unix_mode()
                .is_none_or(|m| m & 0o170000 == 0 || m & 0o170000 == 0o100000),
            "更新包包含非普通文件"
        );
        let path = root.join(name);
        #[cfg(target_os = "macos")]
        let executable = name == "GDesk.app/Contents/MacOS/GDesk";
        let size = entry.size();
        total += size.min(MAX_ENTRY + 1);
        ensure!(total <= MAX_ENTRY, "解压后的更新包过大");
        fs::create_dir_all(path.parent().unwrap())?;
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(if executable { 0o755 } else { 0o644 });
        }
        let mut out = options.open(path)?;
        let actual = io::copy(&mut std::io::Read::take(entry, size + 1), &mut out)?;
        ensure!(actual == size, "解压大小与声明不符");
        out.sync_all()?;
    }
    Ok(root.join(PAYLOAD))
}

fn hash(path: &Path) -> Result<String> {
    let mut d = Sha256::new();
    io::copy(&mut File::open(path)?, &mut d)?;
    Ok(hex::encode(d.finalize()))
}
#[cfg(windows)]
fn validate(path: &Path, _version: &Version) -> Result<String> {
    use std::io::{Read, Seek, SeekFrom};
    ensure!(regular(path), "缺少 GDesk.exe");
    let mut f = File::open(path)?;
    let mut hdr = [0u8; 64];
    f.read_exact(&mut hdr)?;
    ensure!(&hdr[..2] == b"MZ", "更新包不是有效的 Windows 程序");
    let offset = u32::from_le_bytes(hdr[60..64].try_into()?);
    f.seek(SeekFrom::Start(u64::from(offset)))?;
    let mut pe = [0u8; 6];
    f.read_exact(&mut pe)?;
    ensure!(pe == *b"PE\0\0\x64\x86", "更新包不是 Windows x64");
    hash(path)
}
#[cfg(target_os = "macos")]
fn validate(path: &Path, version: &Version) -> Result<String> {
    let binary = path.join("Contents/MacOS/GDesk");
    let plist = path.join("Contents/Info.plist");
    ensure!(
        fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_dir())
            && regular(&binary)
            && regular(&plist),
        "更新包中没有完整的 GDesk.app"
    );
    let requirement = r#"=identifier "fun.gblg.udphole" and certificate leaf = H"489423f80aafe25506c67570ad2d6087ff1fa930""#;
    let signed = Command::new("/usr/bin/codesign")
        .args(["--verify", "--deep", "--strict", "-R", requirement])
        .arg(path)
        .output()?;
    ensure!(signed.status.success(), "新版的 macOS 固定签名验证失败");
    let v = Command::new("/usr/libexec/PlistBuddy")
        .args(["-c", "Print CFBundleShortVersionString"])
        .arg(plist)
        .output()?;
    ensure!(
        v.status.success() && String::from_utf8_lossy(&v.stdout).trim() == version.to_string(),
        "应用包版本与发布版本不一致"
    );
    hash(&binary)
}

impl Staged {
    pub fn launch(self) -> Result<()> {
        let target = &self.stage.target;
        let stage = self.stage.dir.path().canonicalize()?;
        ensure!(stage_for(&stage, target), "更新暂存目录无效");
        let runner = std::env::current_exe()?;
        #[cfg(windows)]
        let runner = {
            let copy = stage.join("runner.exe");
            fs::copy(runner, &copy)?;
            copy
        };
        let mut command = quiet(&runner);
        command.arg(APPLY)
            .arg(std::process::id().to_string())
            .arg(&stage)
            .arg(target)
            .arg(self.version.to_string())
            .arg(&self.fingerprint);
        #[cfg(windows)]
        command.spawn().context("启动更新程序失败")?;
        #[cfg(target_os = "macos")]
        mac_handoff::spawn_helper(command, &stage)?;
        let _ = self.stage.dir.keep();
        Ok(())
    }
}

fn quiet(exe: &Path) -> Command {
    let mut c = Command::new(exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x08000000);
    }
    c.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    c
}

#[cfg(windows)]
fn wait_for_parent(pid: u32) -> Result<()> {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, WAIT_OBJECT_0},
        System::Threading::{OpenProcess, WaitForSingleObject},
    };
    let h = unsafe { OpenProcess(0x0010_0000, 0, pid) };
    if h.is_null() {
        let e = io::Error::last_os_error();
        if e.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
            return Ok(());
        }
        return Err(e.into());
    }
    let state = unsafe { WaitForSingleObject(h, 20_000) };
    unsafe {
        CloseHandle(h);
    }
    ensure!(state == WAIT_OBJECT_0, "旧版没有退出，未替换程序");
    Ok(())
}
#[cfg(target_os = "macos")]
fn wait_for_parent(pid: u32) -> Result<()> {
    let pid = i32::try_from(pid)?;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if unsafe { libc::kill(pid, 0) } != 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::ESRCH) {
                return Ok(());
            }
            return Err(error.into());
        }
        ensure!(Instant::now() < deadline, "旧版没有退出，未替换程序");
        thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(windows)]
fn replace(target: &Path, stage: &Path) -> Result<()> {
    let previous = stage.join(OLD);
    fs::copy(target, &previous)?;
    OpenOptions::new().write(true).open(&previous)?.sync_all()?;
    fs::rename(stage.join(PAYLOAD), target)?;
    Ok(())
}
#[cfg(windows)]
fn rollback(target: &Path, stage: &Path) -> Result<()> {
    fs::rename(stage.join(OLD), target)?;
    Ok(())
}
#[cfg(target_os = "macos")]
fn swap(target: &Path, payload: &Path) -> Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let lhs = std::ffi::CString::new(target.as_os_str().as_bytes())?;
    let rhs = std::ffi::CString::new(payload.as_os_str().as_bytes())?;
    if unsafe { libc::renamex_np(lhs.as_ptr(), rhs.as_ptr(), libc::RENAME_SWAP) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error().into())
    }
}
#[cfg(target_os = "macos")]
fn replace(target: &Path, stage: &Path) -> Result<()> {
    swap(target, &stage.join(PAYLOAD))
}
#[cfg(target_os = "macos")]
fn rollback(target: &Path, stage: &Path) -> Result<()> {
    swap(target, &stage.join(OLD))
}

#[cfg(windows)]
fn executable(target: &Path) -> PathBuf {
    target.to_owned()
}

#[cfg(target_os = "macos")]
fn mac_launch(target: &Path, stage: Option<&Path>, wait: bool) -> Command {
    let mut command = quiet(Path::new("/usr/bin/open"));
    if wait { command.arg("-W"); }
    command.args(["-n", "-a"]).arg(target);
    if let Some(stage) = stage {
        command.args(["--args", STARTED]).arg(stage).arg(LAUNCH_SERVICES);
    }
    command
}

fn reopen(target: &Path) {
    #[cfg(windows)]
    let _ = quiet(&executable(target)).spawn();
    #[cfg(target_os = "macos")]
    let _ = mac_launch(target, None, false).spawn();
}

#[cfg(target_os = "macos")]
pub(crate) fn relaunch_legacy_update(
    ready_to_close: impl FnOnce() + Send + 'static,
) {
    if std::env::args_os().any(|arg| arg == LAUNCH_SERVICES) { return; }
    let Ok(app) = target() else { return };
    let parent = unsafe { libc::getppid() };
    let pid = std::process::id();
    thread::spawn(move || {
        // Older updaters exec the binary directly. Let them acknowledge this
        // startup before performing a single normal LaunchServices restart.
        if parent > 1 && wait_for_parent(parent as u32).is_err() { return; }
        let child = quiet(Path::new("/bin/sh"))
            .args(["-c", r#"n=0; while kill -0 "$1" 2>/dev/null; do n=$((n+1)); [ "$n" -lt 200 ] || exit 1; sleep 0.1; done; exec /usr/bin/open -n -a "$2""#, "gdesk-relaunch"])
            .arg(pid.to_string()).arg(app).spawn();
        if child.is_ok() { ready_to_close(); }
    });
}

fn failure_path() -> PathBuf {
    crate::identity::home().join("update-result.txt")
}
pub fn take_failure() -> Option<String> {
    let path = failure_path();
    let message = fs::read_to_string(&path).ok()?;
    let _ = fs::remove_file(path);
    Some(message)
}

pub fn helper_mode() -> bool {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(OsStr::new(APPLY)) {
        return false;
    }
    let result = (|| {
        ensure!(allowed(), "不允许提权更新");
        let pid: u32 = args
            .next()
            .and_then(|s| s.to_str()?.parse().ok())
            .context("无效进程")?;
        ensure!(pid > 1 && pid != std::process::id(), "无效进程");
        let stage = PathBuf::from(args.next().context("缺少更新目录")?);
        let dest = PathBuf::from(args.next().context("缺少安装路径")?);
        let version = Version::parse(
            args.next()
                .and_then(|s| s.into_string().ok())
                .as_deref()
                .context("缺少版本")?,
        )?;
        let fingerprint = args
            .next()
            .and_then(|s| s.into_string().ok())
            .context("缺少文件校验值")?;
        #[cfg(target_os="macos")]
        let grants = {
            let flag = |arg: Option<std::ffi::OsString>| -> Result<bool> {
                match arg.as_deref() { Some(s) if s=="1"=>Ok(true),Some(s) if s=="0"=>Ok(false),_=>bail!("更新权限参数无效") }
            };
            (flag(args.next())?,flag(args.next())?)
        };
        ensure!(
            stage_for(&stage, &dest)
                && version > Version::parse(super::CURRENT)?
                && args.next().is_none(),
            "更新参数无效"
        );
        #[cfg(windows)]
        ensure!(
            std::env::current_exe()?.canonicalize()? == stage.join("runner.exe")
                && regular(&dest)
                && dest
                    .extension()
                    .is_some_and(|s| s.eq_ignore_ascii_case("exe"))
                && dest.canonicalize()? == dest
                && hash(&dest)? == hash(&stage.join("runner.exe"))?,
            "安装路径不是正在更新的 GDesk 客户端"
        );
        #[cfg(target_os = "macos")]
        ensure!(target()? == dest, "安装路径不是正在更新的 GDesk.app");
        ensure!(
            validate(&stage.join(PAYLOAD), &version)? == fingerprint,
            "暂存文件校验不一致"
        );
        #[cfg(target_os="macos")]
        return mac_handoff::apply(pid, &stage, &dest, &version, &fingerprint, grants);
        #[cfg(windows)]
        {
        wait_for_parent(pid)?;
        if let Err(e) = replace(&dest, &stage) {
            let _ = fs::write(failure_path(), format!("更新未安装 · {e}"));
            reopen(&dest);
            return Err(e);
        }
        let ready = stage.join("ready");
        #[cfg(target_os = "macos")]
        let mut rollback_safe = true;
        let started = (|| {
            #[cfg(windows)]
            let mut child = quiet(&executable(&dest))
                .arg(STARTED)
                .arg(&stage)
                .spawn()
                .context("新版程序无法启动")?;
            #[cfg(target_os = "macos")]
            let mut child = mac_launch(&dest, Some(&stage), true)
                .spawn().context("新版程序无法通过 LaunchServices 启动")?;
            #[cfg(target_os = "macos")]
            { rollback_safe = false; }
            let deadline = Instant::now() + Duration::from_secs(22);
            loop {
                if regular(&ready) {
                    #[cfg(target_os = "macos")]
                    {
                        // Terminate the open -W waiter, not the launched app.
                        let _ = child.kill();
                        let _ = child.wait();
                    }
                    return Ok(());
                }
                if child.try_wait()?.is_some() {
                    #[cfg(target_os = "macos")]
                    { rollback_safe = true; }
                    bail!("新版启动后退出");
                }
                if Instant::now() >= deadline {
                    child.kill()?;
                    child.wait()?;
                    bail!("新版启动超时");
                }
                thread::sleep(Duration::from_millis(100));
            }
        })();
        if let Err(e) = started {
            #[cfg(target_os = "macos")]
            if !rollback_safe {
                // open -W may time out even while the new app is still
                // starting. Do not swap out a potentially running bundle.
                let _ = fs::write(failure_path(), format!("新版启动未确认，旧版仍保存在更新暂存目录 · {e}"));
                return Err(e);
            }
            rollback(&dest, &stage).context("启动失败且无法自动还原，旧版仍保存在更新暂存目录")?;
            let _ = fs::write(failure_path(), format!("更新失败，已还原旧版 · {e}"));
            reopen(&dest);
            return Err(e);
        }
        Ok(())
        }
    })();
    if let Err(e) = result {
        if !failure_path().exists() {
            let _ = fs::write(failure_path(), format!("更新失败 · {e:#}"));
        }
    }
    true
}

// A newly started UI acknowledges readiness. Delay cleanup until the updater's
// executable is no longer mapped by Windows; retain rollback data on failure.
pub fn started() -> bool {
    #[cfg(target_os="macos")]
    if mac_handoff::is_handoff() { return false; }
    static MARKED: std::sync::Once = std::sync::Once::new();
    let mut updated = false;
    MARKED.call_once(|| {
        let mut args = std::env::args_os().skip(1);
        if args.next().as_deref() != Some(OsStr::new(STARTED)) {
            return;
        }
        let Some(stage) = args.next().map(PathBuf::from) else {
            return;
        };
        let Ok(dest) = target() else {
            return;
        };
        if !stage_for(&stage, &dest) {
            return;
        }
        let Ok(mark) = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(stage.join("ready"))
        else {
            return;
        };
        drop(mark);
        updated = true;
        thread::spawn(move || {
            thread::sleep(Duration::from_secs(3));
            if stage_for(&stage, &dest) && regular(&stage.join("ready")) {
                for _ in 0..20 {
                    if fs::remove_dir_all(&stage).is_ok() || !stage.exists() {
                        break;
                    }
                    thread::sleep(Duration::from_millis(250));
                }
            }
        });
    });
    updated
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "macos")]
    #[test]
    fn update_relaunch_uses_launchservices_and_marks_origin() {
        let command = mac_launch(Path::new("/Applications/GDesk.app"), Some(Path::new("/Applications/.gdesk-update-test")), true);
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(command.get_program(), "/usr/bin/open");
        assert_eq!(args, ["-W", "-n", "-a", "/Applications/GDesk.app", "--args", STARTED, "/Applications/.gdesk-update-test", LAUNCH_SERVICES]);
    }

    #[test]
    fn path_policy_blocks_zip_traversal() {
        for path in [
            "../GDesk.exe",
            "/GDesk.exe",
            "C:\\fake\\GDesk.exe",
            "GDesk.app/Contents/MacOS/../../../elsewhere",
        ] {
            assert!(entry_path(path, false).is_err());
        }
    }
    #[test]
    fn release_archive_smoke() {
        let Some(path) = std::env::var_os("GDESK_UPDATE_TEST_ARCHIVE") else {
            return;
        };
        let version = std::env::var("GDESK_UPDATE_TEST_VERSION")
            .unwrap()
            .parse()
            .unwrap();
        let temp = tempfile::tempdir().unwrap();
        let unpacked = unpack_zip(Path::new(&path), temp.path()).unwrap();
        validate(&unpacked, &version).unwrap();
    }

    #[test]
    fn extraction_never_writes_parent() {
        use std::io::Write;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("stage");
        fs::create_dir(&root).unwrap();
        let archive = temp.path().join("broken.zip");
        let mut w = zip::ZipWriter::new(File::create(&archive).unwrap());
        w.start_file("../escaped.exe", zip::write::SimpleFileOptions::default())
            .unwrap();
        w.write_all(b"must not write outside staging").unwrap();
        w.finish().unwrap();
        assert!(unpack_zip(&archive, &root).is_err());
        assert!(!temp.path().join("escaped.exe").exists());
    }

    #[test]
    fn replace_and_restore() {
        let tmp = tempfile::tempdir().unwrap();
        let stage = tmp.path().join(".gdesk-update-test");
        fs::create_dir(&stage).unwrap();
        let target = tmp.path().join(PAYLOAD);
        fs::write(&target, b"original").unwrap();
        fs::write(stage.join(PAYLOAD), b"replacement").unwrap();
        replace(&target, &stage).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"replacement");
        rollback(&target, &stage).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"original");
    }
}

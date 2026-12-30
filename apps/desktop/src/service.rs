//! Windows Service manager (`--service`) and interactive SYSTEM host (`--service-host`).
//! Running as a LocalSystem service allows spawning the host inside the active
//! interactive session with SYSTEM privileges so UAC and Winlogon (lock/logon)
//! desktops can be captured and controlled without interruption.
use crate::desktop::wide;
use anyhow::{Context, Result};
use std::{
    path::PathBuf,
    ptr::{null, null_mut},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    time::Duration,
};
use windows_sys::Win32::UI::{Shell::*, WindowsAndMessaging::*};
use windows_sys::Win32::{
    Foundation::*,
    Storage::FileSystem::DELETE,
    Security::*,
    System::{RemoteDesktop::*, Services::*, Threading::*},
};

const SERVICE_NAME: &str = "UDPHole";
const DISPLAY_NAME: &str = "GDesk Remote Desktop Service";
const DESCRIPTION: &str = "GDesk remote desktop host with UAC and logon screen support.";
const MAXIMUM_ALLOWED: u32 = 0x0200_0000;
const INVALID_SESSION: u32 = 0xFFFF_FFFF;

static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);
static STATUS_HANDLE: AtomicUsize = AtomicUsize::new(0);

pub fn is_host() -> bool {
    static VALUE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *VALUE.get_or_init(|| std::env::args().any(|a| a == "--service-host"))
}

pub fn is_service_mode() -> bool {
    is_host() || std::env::args().any(|a| a == "--service")
}

pub fn data_dir() -> PathBuf {
    std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"))
        .join("UDPHole")
}

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn upgrade_from(command: &str, current: &str) -> Option<String> {
    let exe = command
        .trim()
        .strip_suffix("--service")?
        .trim()
        .trim_matches('"');
    let stem = std::path::Path::new(exe)
        .file_stem()?
        .to_str()?
        .to_ascii_lowercase();
    let Some(version) = stem
        .strip_prefix("udphole-")
        .and_then(|s| semver::Version::parse(s).ok())
    else {
        return Some("旧版（无版本号）".to_owned());
    };
    (version < semver::Version::parse(current).ok()?).then(|| format!("v{version}"))
}

#[test]
fn version_check() {
    let check = |name: &str| {
        upgrade_from(
            &format!(r#""C:\Program Files\UDPHole\{name}.exe" --service"#),
            "0.10.0",
        )
    };
    assert_eq!(check("UDPHole-0.9.1").as_deref(), Some("v0.9.1"));
    assert!(check("UDPHole").is_some());
    assert!(check("UDPHole-0.10.0").is_none());
    assert!(check("UDPHole-0.11.0").is_none());
}

pub fn status() -> String {
    unsafe {
        let scm = OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT);
        if scm.is_null() {
            return "无法查询".into();
        }
        let svc = OpenServiceW(scm, wide(SERVICE_NAME).as_ptr(), SERVICE_QUERY_STATUS);
        let err = GetLastError();
        CloseServiceHandle(scm);
        if svc.is_null() {
            return if err == ERROR_SERVICE_DOES_NOT_EXIST {
                "未安装"
            } else {
                "无法查询"
            }
            .into();
        }
        let mut s = SERVICE_STATUS::default();
        let ok = QueryServiceStatus(svc, &mut s);
        CloseServiceHandle(svc);
        if ok == 0 {
            return "无法查询".into();
        }
        match s.dwCurrentState {
            SERVICE_RUNNING => match startup_notice() {
                Ok(None) => "运行中",
                Ok(Some(_)) => "运行中 · 服务版本待更新",
                Err(_) => "运行中 · 无法检查版本",
            },
            SERVICE_STOPPED => "已停止",
            SERVICE_START_PENDING => "启动中",
            SERVICE_STOP_PENDING => "停止中",
            SERVICE_PAUSED => "已暂停",
            _ => "状态切换中",
        }
        .into()
    }
}

pub fn startup_notice() -> Result<Option<String>> {
    unsafe {
        let scm = OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT);
        if scm.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        let svc = OpenServiceW(scm, wide(SERVICE_NAME).as_ptr(), SERVICE_QUERY_CONFIG);
        let err = GetLastError();
        CloseServiceHandle(scm);
        if svc.is_null() {
            if err == ERROR_SERVICE_DOES_NOT_EXIST {
                return Ok(Some(format!("未安装 Windows 服务。是否安装 v{VERSION}？")));
            }
            return Err(std::io::Error::from_raw_os_error(err as i32).into());
        }
        let config = service_config(svc);
        CloseServiceHandle(svc);
        let (command, _) = config?;
        let Some(old) = upgrade_from(&command, VERSION) else {
            return Ok(None);
        };
        Ok(Some(format!(
            "当前服务为{old}。是否升级到 v{VERSION}？升级将重启服务并断开服务上的连接。"
        )))
    }
}

mod ffmpeg;
pub(crate) mod app_worker;
pub use ffmpeg::{find_ffmpeg, install_ffmpeg_with_winget};

pub fn pairing_ticket() -> Option<(String, bool)> {
    let path = std::env::current_exe().ok()?.with_file_name("pairing");
    let ticket = std::fs::read_to_string(&path).ok()?;
    std::fs::remove_file(path).ok()?;
    Some(match ticket.strip_prefix("transfer:") {
        Some(ticket) => (ticket.to_owned(), true),
        None => (ticket, false),
    })
}
const TRANSFER_ACCOUNT: &str = "--transfer-service-account";

pub fn request_install(source: Result<PathBuf>, ticket: &str, transfer: bool) -> Result<()> {
    let exe = std::env::current_exe()?;
    let source = source.or_else(|e| ffmpeg::choose(&e))?;
    let owner = app_worker::current_user_sid()?;
    let transfer_arg = if transfer { TRANSFER_ACCOUNT } else { "" };

    let result = unsafe {
        ShellExecuteW(
            null_mut(),
            wide("runas").as_ptr(),
            wide(
                exe.to_str()
                    .ok_or_else(|| anyhow::anyhow!("程序路径无效"))?,
            )
            .as_ptr(),
            wide(&format!(
                r#"--install-service --feedback {transfer_arg} --pair={ticket} --app-owner={owner} --ffmpeg "{}""#,
                source.display()
            ))
            .as_ptr(),
            null(),
            SW_SHOWNORMAL,
        )
    };
    anyhow::ensure!(
        result as isize > 32,
        "已取消或无法启动安装程序，仍可使用普通模式。"
    );
    Ok(())
}

pub fn install_with_feedback() -> Result<()> {
    let result = install();
    if std::env::args().any(|a| a == "--feedback") {
        let (text, icon) = match &result {
            Ok(()) => (
                format!(
                    "服务 v{VERSION} 已启动。FFmpeg 编码验证通过。请在账号设备列表中核对服务绑定状态。"
                ),
                MB_ICONINFORMATION,
            ),
            Err(e) => (format!("服务安装失败：{e:#}"), MB_ICONERROR),
        };
        unsafe {
            MessageBoxW(
                null_mut(),
                wide(&text).as_ptr(),
                wide("GDesk 服务").as_ptr(),
                MB_OK | icon,
            );
        }
    }
    result
}

fn program_files_service_root() -> Result<PathBuf> {
    let mut path = [0u16; 260];
    let hr = unsafe {
        SHGetFolderPathW(null_mut(), CSIDL_PROGRAM_FILES as i32, null_mut(), 0, path.as_mut_ptr())
    };
    anyhow::ensure!(hr == 0, "无法定位 Program Files ({hr})");
    Ok(PathBuf::from(String::from_utf16(
        &path[..path.iter().position(|&c| c == 0).context("Program Files 路径过长")?],
    )?).join("UDPHole"))
}

fn create_build_dir() -> Result<PathBuf> {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::{Security::Authorization::*, Storage::FileSystem::CreateDirectoryW};
    let dir = program_files_service_root()?;
    std::fs::create_dir_all(&dir)?;
    anyhow::ensure!(
        std::fs::symlink_metadata(&dir)?.file_attributes()
            & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
            == 0,
        "服务目录不能是重解析点"
    );
    // Create a fresh directory atomically. Never overwrite a prior service image.
    let build = dir.join(format!("{VERSION}-{:032x}", rand::random::<u128>()));
    unsafe {
        let mut descriptor = null_mut();
        let acl = wide("O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)");
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            acl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        ) == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        let attrs = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let ok = CreateDirectoryW(
            wide(build.to_str().context("服务路径无效")?).as_ptr(),
            &attrs,
        );
        let err = std::io::Error::last_os_error();
        LocalFree(descriptor);
        if ok == 0 {
            return Err(err.into());
        }
    }
    Ok(build)
}

fn stage_binary(build: &std::path::Path, source: &std::path::Path) -> Result<PathBuf> {
    use std::fs::File;
    let target = build.join(format!("UDPHole-{VERSION}.exe"));
    let media = build.join("ffmpeg.exe");
    // Create new files with the destination ACL, without importing source permissions.
    for (from, to) in [
        (std::env::current_exe()?, &target),
        (source.to_owned(), &media),
    ] {
        std::io::copy(&mut File::open(&from)?, &mut File::create_new(to)?)
            .with_context(|| format!("复制 {} 失败", from.display()))?;
    }
    ffmpeg::probe(&media).context("FFmpeg H.264 编码失败")?;
    Ok(target)
}

fn stage(build: &std::path::Path, source: &std::path::Path) -> Result<PathBuf> {
    let target = stage_binary(build, source)?;
    let media = build.join("ffmpeg.exe");
    if let Some(ticket) =
        std::env::args().find_map(|a| a.strip_prefix("--pair=").map(str::to_owned))
    {
        anyhow::ensure!(ticket.len() == 64 && ticket.bytes().all(|b| b.is_ascii_hexdigit()));
        let staged = if std::env::args().any(|a| a == TRANSFER_ACCOUNT) {
            format!("transfer:{ticket}")
        } else { ticket };
        std::fs::write(build.join("pairing"), staged)?;
        if let Some(owner) = std::env::args().find_map(|a| a.strip_prefix("--app-owner=").map(str::to_owned)) {
            app_worker::stage(build, &target, &media, &owner)?;
        }
    }
    Ok(target)
}

fn service_binary() -> Result<PathBuf> {
    let mut args = std::env::args_os();
    let source = if args.any(|a| a == "--ffmpeg") {
        ffmpeg::resolve(&PathBuf::from(
            args.next().context("找不到 FFmpeg，请提供完整路径")?,
        ))?
    } else {
        find_ffmpeg()?
    };
    let build = create_build_dir().context("无法创建受保护的服务目录")?;
    let result = stage(&build, &source);
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&build);
    }
    result
}

fn stop_for_update(svc: SC_HANDLE) -> Result<()> {
    unsafe {
        let mut status = SERVICE_STATUS::default();
        for _ in 0..100 {
            if QueryServiceStatus(svc, &mut status) == 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            match status.dwCurrentState {
                SERVICE_STOPPED => return Ok(()),
                SERVICE_STOP_PENDING | SERVICE_START_PENDING => {}
                _ => {
                    if ControlService(svc, SERVICE_CONTROL_STOP, &mut status) == 0 {
                        return Err(std::io::Error::last_os_error().into());
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    anyhow::bail!("等待旧服务停止超时")
}

fn service_config(svc: SC_HANDLE) -> Result<(String, u32)> {
    // QueryServiceConfigW returns at most 8 KiB, including the path string.
    let mut buf = [0u64; 1024];
    let config = buf.as_mut_ptr().cast::<QUERY_SERVICE_CONFIGW>();
    let mut needed = 0;
    unsafe {
        if QueryServiceConfigW(svc, config, size_of_val(&buf) as u32, &mut needed) == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok((
            windows::core::PCWSTR((*config).lpBinaryPathName).to_string()?,
            (*config).dwStartType,
        ))
    }
}

fn configure(svc: SC_HANDLE, bin: &[u16], start_type: u32) -> Result<()> {
    unsafe {
        if ChangeServiceConfigW(
            svc,
            SERVICE_NO_CHANGE,
            start_type,
            SERVICE_NO_CHANGE,
            bin.as_ptr(),
            null(),
            null_mut(),
            null(),
            null(),
            null(),
            null(),
        ) == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    Ok(())
}

fn service_state(svc: SC_HANDLE) -> Result<u32> {
    let mut status = SERVICE_STATUS::default();
    if unsafe { QueryServiceStatus(svc, &mut status) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(status.dwCurrentState)
}

fn start_and_wait(svc: SC_HANDLE) -> Result<()> {
    if unsafe { StartServiceW(svc, 0, null()) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    for _ in 0..100 {
        match service_state(svc)? {
            SERVICE_RUNNING => return Ok(()),
            SERVICE_START_PENDING => std::thread::sleep(Duration::from_millis(100)),
            state => anyhow::bail!("服务启动异常 (状态 {state})"),
        }
    }
    anyhow::bail!("等待服务启动超时")
}

fn update_target(start_type: u32, running: bool, preserve_state: bool) -> Result<(u32, bool)> {
    anyhow::ensure!(
        !(preserve_state && running && start_type == SERVICE_DISABLED),
        "当前服务已禁用但仍在运行，未自动停止，请到诊断手动更新"
    );
    Ok(if preserve_state { (start_type, running) } else { (SERVICE_AUTO_START, true) })
}

#[test]
fn automatic_service_upgrade_preserves_start_mode_and_does_not_restart_a_stopped_service() {
    assert_eq!(update_target(SERVICE_AUTO_START, false, true).unwrap(), (SERVICE_AUTO_START, false));
    assert_eq!(update_target(SERVICE_DEMAND_START, true, true).unwrap(), (SERVICE_DEMAND_START, true));
    assert_eq!(update_target(SERVICE_DISABLED, false, true).unwrap(), (SERVICE_DISABLED, false));
    assert!(update_target(SERVICE_DISABLED, true, true).is_err());
    assert_eq!(update_target(SERVICE_DISABLED, false, false).unwrap(), (SERVICE_AUTO_START, true));
}

// Only prune completed, older, app-owned build directories following a
// successful SCM change. Keep the actual previous image as rollback, skip
// reparses/unknown contents and never touch a newer/concurrent staging dir.
fn prune_service_builds(root: &std::path::Path, active: &std::path::Path,
                       previous: &std::path::Path) -> Result<usize> {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    use std::fs;
    let clean_dir = |p: &std::path::Path| {
        fs::symlink_metadata(p).is_ok_and(|m| m.is_dir()
            && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)
    };
    let clean_file = |p: &std::path::Path| {
        fs::symlink_metadata(p).is_ok_and(|m| m.is_file()
            && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)
    };
    anyhow::ensure!(clean_dir(root) && active.parent() == Some(root) && clean_dir(active));
    let cutoff = fs::metadata(active)?.created()?;
    let mut count = 0;
    for candidate in fs::read_dir(root)?.flatten() {
        let dir = candidate.path();
        if dir == active || dir == previous || !clean_dir(&dir) { continue; }
        let name = candidate.file_name();
        let Some((version, nonce)) = name.to_str().and_then(|s| s.rsplit_once('-')) else { continue };
        if nonce.len() != 32 || !nonce.bytes().all(|b| b.is_ascii_hexdigit())
            || semver::Version::parse(version).is_err() { continue; }
        if !fs::metadata(&dir).and_then(|m| m.created()).is_ok_and(|t| t < cutoff) { continue; }
        let exe = dir.join(format!("UDPHole-{version}.exe"));
        if !clean_file(&exe) { continue; }
        let media = dir.join("ffmpeg.exe");
        if !clean_file(&media) { continue; }
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        let mut files=Vec::new();
        let mut workers=None;
        let mut valid=true;
        for entry in entries {
            let Ok(entry)=entry else { valid=false; break; };
            let path=entry.path();
            let n=entry.file_name();
            if path==exe || path==media || n=="pairing" || n=="app-owner" {
                if !clean_file(&path){valid=false;break;}
                files.push(path);
            }else if n=="app-worker" && clean_dir(&path) {
                let Ok(children)=fs::read_dir(&path) else {valid=false;break;};
                let mut known=Vec::new();
                for child in children {
                    let Ok(child)=child else {valid=false;break;};
                    let child_name=child.file_name();
                    if (child_name!="gdesk-app-worker.exe" && child_name!="ffmpeg.exe")
                        || !clean_file(&child.path()) {valid=false;break;}
                    known.push(child.path());
                }
                workers=Some((path,known));
            } else {valid=false;break;}
        }
        if !valid {continue;}
        // An old process may still use a build: Windows rejects opening an
        // executable in use for writes with exclusive sharing. Skip intact.
        use std::os::windows::fs::OpenOptionsExt;
        if files.iter().filter(|p| p.extension().is_some_and(|e| e=="exe"))
            .chain(workers.iter().flat_map(|(_,paths)|paths.iter()))
            .any(|p| fs::OpenOptions::new().write(true).share_mode(0).open(p).is_err()) { continue; }
        // Explicit file list; no recursive delete on stale or untrusted dirs.
        if let Some((path,known))=workers {
            if known.iter().any(|p|fs::remove_file(p).is_err()) || fs::remove_dir(path).is_err() {continue;}
        }
        if files.iter().any(|p|fs::remove_file(p).is_err()) {continue;}
        if fs::remove_dir(&dir).is_ok(){count+=1;}
    }
    Ok(count)
}

#[test]
fn obsolete_service_build_cleanup_preserves_current_previous_and_unknown() -> Result<()> {
    let root=tempfile::tempdir()?;
    let make=|version:&str,id:u32| -> Result<PathBuf> {
        let dir=root.path().join(format!("{version}-{id:032x}"));
        std::fs::create_dir(&dir)?;
        std::fs::write(dir.join(format!("UDPHole-{version}.exe")),b"test")?;
        std::fs::write(dir.join("ffmpeg.exe"),b"test")?;
        Ok(dir)
    };
    let stale=make("0.1.0",1)?;
    let unexpected=make("0.1.1",2)?;
    std::fs::write(unexpected.join("user-data"),b"do not delete")?;
    let previous=make("0.1.2",3)?;
    std::thread::sleep(Duration::from_millis(50));
    let active=make("0.1.3",4)?;
    std::thread::sleep(Duration::from_millis(50));
    let future=make("0.1.3",5)?;
    assert_eq!(prune_service_builds(root.path(),&active,&previous)?,1);
    assert!(!stale.exists());
    assert!(active.exists() && previous.exists() && unexpected.exists() && future.exists());
    Ok(())
}

const RESTART_NOTICE: &str = "gdesk-update-restart";
fn restart_timestamp() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis()
}
fn publish_update_restart(command:&str)->Option<PathBuf>{
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    let root=program_files_service_root().ok()?;
    let exe=protected_existing_service(command,&root,VERSION)?;
    let dir=exe.parent()?;
    for path in [root.as_path(),dir,exe.as_path()] {
        if std::fs::symlink_metadata(path).ok()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {return None;}
    }
    let path=dir.join(RESTART_NOTICE);
    // Never follow/overwrite an existing path. The notice is not confidential.
    use std::io::Write;
    let mut file=std::fs::OpenOptions::new().write(true).create_new(true).open(&path).ok()?;
    if write!(file,"{}",restart_timestamp()).and_then(|_|file.sync_all()).is_err(){
        drop(file);let _=std::fs::remove_file(&path);return None;
    }
    drop(file);
    // The old host observes the notice and informs peers before SCM stops it.
    std::thread::sleep(Duration::from_millis(1800));
    Some(path)
}
pub(crate) async fn watch_update_restart(state:crate::Shared){
    let Ok(exe)=std::env::current_exe() else{return;};
    let Some(dir)=exe.parent() else{return;};
    let path=dir.join(RESTART_NOTICE);
    let mut seen=None;
    loop {
        let stamp=std::fs::read_to_string(&path).ok().and_then(|s|s.parse::<u128>().ok())
            .filter(|stamp|restart_timestamp().saturating_sub(*stamp)<10000);
        if let Some(stamp)=stamp {
            if seen!=Some(stamp){seen=Some(stamp);crate::updates::announce_restart(&state);}
        }else if seen.take().is_some(){
            // If SCM declined to stop the service, return to normal operation.
            state.lock().unwrap().updating_host=false;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

fn update_service(svc: SC_HANDLE, bin: &[u16], preserve_state: bool) -> Result<()> {
    let (old, start_type) = service_config(svc)?;
    let running = match service_state(svc)? {
        SERVICE_RUNNING => true,
        SERVICE_STOPPED => false,
        _ => anyhow::bail!("旧服务正在切换状态或已暂停，请稍后重试"),
    };
    let (target_start_type, target_running) = update_target(start_type, running, preserve_state)?;
    if running {
        // Only an actual administrator-authorized service upgrade can create the
        // notice in the old protected installation. Ordinary service Stop does not.
        let marker=publish_update_restart(&old);
        let stopped=stop_for_update(svc).context("无法停止旧服务");
        if let Some(marker)=marker {let _=std::fs::remove_file(marker);}
        stopped?;
    }
    let change = configure(svc, bin, target_start_type).context("更新服务配置失败");
    let changed = change.is_ok();
    if let Err(error) = change.and_then(|_| {
        if target_running {
            start_and_wait(svc).context("启动新服务失败")?;
        }
        Ok(())
    }) {
        let rollback = || -> Result<()> {
            if changed {
                configure(svc, &wide(&old), start_type)?;
                stop_for_update(svc)?;
            }
            if running {
                start_and_wait(svc)?;
            }
            Ok(())
        };
        rollback().with_context(|| format!("{error:#}，恢复旧服务失败"))?;
        return Err(error.context("已恢复旧服务"));
    }
    // Best effort after the new binary is confirmed. Cleanup must not turn
    // a successful upgrade into a failed one.
    if let Ok(root)=program_files_service_root() {
        let active_cmd=String::from_utf16_lossy(&bin[..bin.iter().position(|&c|c==0).unwrap_or(bin.len())]);
        let configured=service_config(svc).ok().map(|x|x.0);
        let image_dir=|command:&str| -> Option<PathBuf> {
            if !owns_command(command,&root) {return None;}
            let path=command.trim().strip_prefix('"')?.strip_suffix("\" --service")?;
            std::path::Path::new(path).parent().map(std::path::Path::to_path_buf)
        };
        if configured.as_deref()==Some(active_cmd.as_str())
            && let (Some(active),Some(previous))=(image_dir(&active_cmd),image_dir(&old))
        {
            let _=prune_service_builds(&root,&active,&previous);
        }
    }
    Ok(())
}

fn install() -> Result<()> {
    anyhow::ensure!(
        crate::admin::elevated(),
        "安装服务需要管理员权限，请以管理员身份运行后重试"
    );
    if std::env::args().any(|a| a == TRANSFER_ACCOUNT) {
        anyhow::ensure!(crate::virtual_driver::maintenance_available(false),
            "请在 Windows 本机确认切换服务账号");
        let root = program_files_service_root()?;
        anyhow::ensure!(service_command()?.is_some_and(|cmd| owns_command(&cmd, &root)),
            "未找到已安装的 GDesk 服务，无法切换账号");
    }
    let exe = service_binary()?;
    let bin = format!("\"{}\" --service", exe.display());
    let name = crate::desktop::wide(SERVICE_NAME);
    let display = crate::desktop::wide(DISPLAY_NAME);
    let bin_w = crate::desktop::wide(&bin);
    let mut desc_w = crate::desktop::wide(DESCRIPTION);

    unsafe {
        let scm = OpenSCManagerW(null(), null(), SC_MANAGER_ALL_ACCESS);
        anyhow::ensure!(
            !scm.is_null(),
            "打开服务管理器失败: {}",
            std::io::Error::last_os_error()
        );
        let mut svc = OpenServiceW(scm, name.as_ptr(), SERVICE_ALL_ACCESS);
        let result = if svc.is_null() {
            let err = GetLastError();
            if err != ERROR_SERVICE_DOES_NOT_EXIST {
                CloseServiceHandle(scm);
                return Err(std::io::Error::from_raw_os_error(err as i32).into());
            }
            svc = CreateServiceW(
                scm,
                name.as_ptr(),
                display.as_ptr(),
                SERVICE_ALL_ACCESS,
                SERVICE_WIN32_OWN_PROCESS,
                SERVICE_AUTO_START,
                SERVICE_ERROR_NORMAL,
                bin_w.as_ptr(),
                null(),
                null_mut(),
                null(),
                null(),
                null(),
            );
            if svc.is_null() {
                let err = std::io::Error::last_os_error();
                CloseServiceHandle(scm);
                anyhow::bail!("创建服务失败: {err}");
            }
            let result = start_and_wait(svc).context("启动服务失败");
            if result.is_err() {
                let _ = stop_for_update(svc);
                DeleteService(svc);
            }
            result
        } else {
            update_service(svc, &bin_w, false)
        };
        if result.is_ok() {
            let desc = SERVICE_DESCRIPTIONW {
                lpDescription: desc_w.as_mut_ptr(),
            };
            ChangeServiceConfig2W(svc, SERVICE_CONFIG_DESCRIPTION, (&raw const desc).cast());
        }
        CloseServiceHandle(svc);
        CloseServiceHandle(scm);
        if result.is_err()
            && let Some(dir) = exe.parent()
        {
            let _ = std::fs::remove_dir_all(dir);
        }
        result
    }
}

#[derive(Clone, Copy)]
enum Maintenance {
    AllowSas,
    Start,
    Stop,
    Uninstall,
}

impl Maintenance {
    fn flag(self) -> &'static str {
        match self {
            Self::AllowSas => "--allow-service-sas",
            Self::Start => "--start-service",
            Self::Stop => "--stop-service",
            Self::Uninstall => "--uninstall-service",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::AllowSas => "允许服务发送 Ctrl+Alt+Del",
            Self::Start => "启动服务",
            Self::Stop => "停止服务",
            Self::Uninstall => "卸载服务",
        }
    }

    fn warning(self) -> &'static str {
        match self {
            Self::AllowSas => "这会修改本机 Windows 登录策略，允许所有系统服务模拟 Ctrl+Alt+Del。卸载后策略仍保留。是否继续？",
            Self::Start => "启动本机 GDesk 服务？Windows 可能要求管理员确认。",
            Self::Stop => "停止本机 GDesk 服务会断开后台服务上的连接（这些连接可能不在当前会话列表里），暂时关闭无人值守。服务仍保留，重启 Windows 时会按原设置启动。请确认当前可以在本机操作。继续停止？",
            Self::Uninstall => "卸载本机 GDesk 服务会断开后台服务上的连接（这些连接可能不在当前会话列表里）并关闭无人值守。客户端和设备身份数据会保留。请确认当前可以在本机操作。继续卸载？",
        }
    }
}

fn owns_command(command: &str, root: &std::path::Path) -> bool {
    let Some(exe) = command.trim().strip_prefix('"').and_then(|s| s.strip_suffix("\" --service")) else {
        return false;
    };
    let path = std::path::Path::new(exe);
    use std::path::Component;
    if path.components().any(|part| matches!(part, Component::ParentDir | Component::CurDir)) {
        return false;
    }
    let Some(relative) = path.to_str().zip(root.to_str()).and_then(|(path, root)| {
        path.to_ascii_lowercase().strip_prefix(&format!("{}\\", root.to_ascii_lowercase())).map(str::to_owned)
    }) else {
        return false;
    };
    let parts: Vec<_> = relative.split('\\').collect();
    let valid_exe = |name: &str| name == "udphole.exe"
        || name.strip_prefix("udphole-").and_then(|s| s.strip_suffix(".exe"))
            .is_some_and(|v| semver::Version::parse(v).is_ok());
    match parts.as_slice() {
        [name] => valid_exe(name),
        [build, name] => valid_exe(name) && build.rsplit_once('-').is_some_and(|(version, nonce)| {
            nonce.len() == 32 && nonce.bytes().all(|b| b.is_ascii_hexdigit())
                && semver::Version::parse(version).is_ok()
        }),
        _ => false,
    }
}

fn manage_service(action: Maintenance) -> Result<()> {
    anyhow::ensure!(crate::admin::elevated(), "需要管理员权限");
    let root = program_files_service_root()?;
    let rights = SERVICE_QUERY_CONFIG | SERVICE_QUERY_STATUS | match action {
        Maintenance::AllowSas => 0,
        Maintenance::Start => SERVICE_START,
        Maintenance::Stop => SERVICE_STOP,
        Maintenance::Uninstall => SERVICE_STOP | DELETE,
    };
    unsafe {
        let scm = OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT);
        anyhow::ensure!(!scm.is_null(), "打开服务管理器失败：{}", std::io::Error::last_os_error());
        let svc = OpenServiceW(scm, wide(SERVICE_NAME).as_ptr(), rights);
        let error = GetLastError();
        CloseServiceHandle(scm);
        if svc.is_null() {
            if error == ERROR_SERVICE_DOES_NOT_EXIST && matches!(action, Maintenance::Uninstall) {
                return Ok(());
            }
            return Err(std::io::Error::from_raw_os_error(error as i32).into());
        }
        let result = (|| {
            let (command, _) = service_config(svc)?;
            anyhow::ensure!(owns_command(&command, &root), "服务路径与 GDesk 安装不匹配，未做更改");
            match action {
                Maintenance::AllowSas => crate::desktop::allow_service_sas()?,
                Maintenance::Start if service_state(svc)? != SERVICE_RUNNING => start_and_wait(svc)?,
                Maintenance::Start => {}
                Maintenance::Stop => stop_for_update(svc)?,
                Maintenance::Uninstall => {
                    stop_for_update(svc)?;
                    if DeleteService(svc) == 0 {
                        return Err(std::io::Error::last_os_error().into());
                    }
                }
            }
            Ok(())
        })();
        CloseServiceHandle(svc);
        result
    }
}

pub fn maintenance_helper() {
    let Some(flag) = std::env::args().nth(1) else { return };
    let Some(action) = [Maintenance::Start, Maintenance::Stop, Maintenance::Uninstall, Maintenance::AllowSas]
        .into_iter().find(|action| action.flag() == flag) else { return };
    let result = manage_service(action);
    if let Err(error) = result {
        unsafe {
            MessageBoxW(null_mut(), wide(&format!("{}失败：{error:#}", action.label())).as_ptr(),
                wide("GDesk 服务").as_ptr(), MB_OK | MB_ICONERROR);
        }
        std::process::exit(1);
    }
    std::process::exit(0);
}

static MAINTENANCE_UI: std::sync::Mutex<(bool, String, Option<Maintenance>)> =
    std::sync::Mutex::new((false, String::new(), None));

pub(crate) fn maintenance_busy() -> bool {
    MAINTENANCE_UI.try_lock().map_or(true, |state| state.0)
}

pub fn maintenance_controls(ui: &mut eframe::egui::Ui, status: &str, has_sessions: bool) {
    let local = crate::virtual_driver::maintenance_available(has_sessions);
    let running = status.starts_with("运行中") || status == "已暂停";
    let stopped = status == "已停止";
    let mut state = MAINTENANCE_UI.lock().unwrap();
    let mut confirmed_action = None;
    ui.horizontal_wrapped(|ui| {
        for (candidate, shown) in [
            (Maintenance::AllowSas, (running || stopped) && matches!(crate::desktop::sas_policy(), Ok(None))),
            (Maintenance::Start, stopped),
            (Maintenance::Stop, running),
            (Maintenance::Uninstall, running || stopped),
        ] {
            if shown && ui.add_enabled(local && !state.0, eframe::egui::Button::new(candidate.label())).clicked() {
                state.2 = Some(candidate);
            }
        }
    });
    if let Some(pending) = state.2 {
        ui.colored_label(eframe::egui::Color32::from_rgb(162, 61, 31), pending.warning());
        ui.horizontal(|ui| {
            if ui.button("确认执行").clicked() {
                confirmed_action = Some(pending);
                state.2 = None;
            }
            if ui.button("取消").clicked() {
                state.2 = None;
            }
        });
    }
    if (running || stopped) && !local {
        ui.weak("断开当前会话后可在本机操作服务。");
    }
    if let Some(action) = confirmed_action {
        state.0 = true;
        state.1 = "请在本机确认管理员提示。".into();
        let ctx = ui.ctx().clone();
        if let Err(error) = std::thread::Builder::new().name("gdesk-service-maintenance".into()).spawn(move || {
            let result = std::env::current_exe().map_err(anyhow::Error::from)
                .and_then(|path| crate::virtual_driver::run_elevated(&path, action.flag()));
            let message = match result {
                Ok(0) => format!("{}操作已完成。", action.label()),
                Ok(_) => format!("{}未完成，请查看管理员提示。", action.label()),
                Err(e) => format!("{e:#}"),
            };
            let mut st = MAINTENANCE_UI.lock().unwrap();
            st.0 = false;
            st.1 = message;
            ctx.request_repaint();
        }) {
            state.0 = false;
            state.1 = format!("无法启动服务操作：{error}");
        }
    }
    if !state.1.is_empty() {
        ui.weak(&state.1);
    }
}

#[test]
fn maintenance_requires_gdesk_service_command() {
    let root = std::path::Path::new(r"C:\Program Files\UDPHole");
    assert!(owns_command(r#""C:\Program Files\UDPHole\0.5.11-0123456789abcdef0123456789abcdef\UDPHole-0.5.11.exe" --service"#, root));
    for command in [
        r#""C:\Program Files\UDPHoleBackup\UDPHole.exe" --service"#,
        r#""C:\Program Files\UDPHole\..\Other\UDPHole.exe" --service"#,
        r#""C:\Program Files\UDPHole\other.exe" --service"#,
        r#""C:\Program Files\UDPHole\UDPHole.exe" --service --extra"#,
    ] {
        assert!(!owns_command(command, root), "{command}");
    }
}
const AUTO_UPDATE: &str = "--update-existing-service";
const AUTO_UPDATE_FALLBACK: &str = "可在「诊断 → 安装或更新服务」手动更新。";

fn protected_existing_service(command: &str, root: &std::path::Path, version: &str) -> Option<PathBuf> {
    if !owns_command(command, root) || upgrade_from(command, version).is_none() {
        return None;
    }
    let binary = command.trim().strip_prefix('"')?.strip_suffix("\" --service")?;
    let path = PathBuf::from(binary);
    // Only releases staged in the version+nonce directory used by GDesk have
    // its admin-only ACL. Legacy or third-party installations stay manual.
    let grandparent = path.parent()?.parent()?.to_str()?;
    grandparent.eq_ignore_ascii_case(root.to_str()?).then_some(path)
}

fn service_command() -> Result<Option<String>> {
    unsafe {
        let scm = OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT);
        anyhow::ensure!(!scm.is_null(), "无法查询 Windows 服务控制管理器");
        let svc = OpenServiceW(scm, wide(SERVICE_NAME).as_ptr(), SERVICE_QUERY_CONFIG);
        let status = GetLastError();
        CloseServiceHandle(scm);
        if svc.is_null() {
            if status == ERROR_SERVICE_DOES_NOT_EXIST {
                return Ok(None);
            }
            return Err(std::io::Error::from_raw_os_error(status as i32).into());
        }
        let result = service_config(svc).map(|(command, _)| Some(command));
        CloseServiceHandle(svc);
        result
    }
}

fn reserve_auto_attempt(root: &std::path::Path, version: &str) -> Result<bool> {
    let version = semver::Version::parse(version)?;
    let dir = root.join("service-update-attempts");
    std::fs::create_dir_all(&dir)?;
    match std::fs::OpenOptions::new().write(true).create_new(true).open(dir.join(version.to_string())) {
        Ok(file) => {
            file.sync_all()?;
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn auto_update_installed_service() -> Result<bool> {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    anyhow::ensure!(crate::admin::elevated(), "更新 Windows 服务需要管理员权限");
    let root = program_files_service_root()?;
    unsafe {
        let scm = OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT);
        anyhow::ensure!(!scm.is_null(), "无法打开 Windows 服务控制管理器");
        let svc = OpenServiceW(scm, wide(SERVICE_NAME).as_ptr(),
            SERVICE_QUERY_CONFIG | SERVICE_QUERY_STATUS | SERVICE_CHANGE_CONFIG | SERVICE_START | SERVICE_STOP);
        let status = GetLastError();
        CloseServiceHandle(scm);
        if svc.is_null() {
            if status == ERROR_SERVICE_DOES_NOT_EXIST {
                return Ok(false);
            }
            return Err(std::io::Error::from_raw_os_error(status as i32).into());
        }
        let result = (|| {
            let (command, _) = service_config(svc)?;
            let Some(previous) = protected_existing_service(&command, &root, VERSION) else {
                return Ok(false);
            };
            let previous_dir = previous.parent().context("服务目录无效")?;
            let source = previous_dir.join("ffmpeg.exe");
            for path in [&root, previous_dir, &previous, &source] {
                anyhow::ensure!(
                    std::fs::symlink_metadata(path)?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
                    "现有服务文件包含重解析点"
                );
            }
            let owner_path = previous_dir.join("app-owner");
            let owner = match std::fs::symlink_metadata(&owner_path) {
                Ok(meta) => {
                    anyhow::ensure!(meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
                        && meta.len() <= 184, "现有服务的用户配置无效");
                    std::fs::read_to_string(owner_path)?
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => anyhow::bail!("旧服务没有绑定 Windows 用户，请使用绑定用户手动更新"),
                Err(error) => return Err(error.into()),
            };
            let build = create_build_dir().context("无法创建受保护的服务目录")?;
            let staged = (|| {
                let exe = stage_binary(&build, &source)?;
                app_worker::stage(&build, &exe, &build.join("ffmpeg.exe"), &owner)?;
                Ok::<_, anyhow::Error>(exe)
            })();
            let exe = match staged {
                Ok(exe) => exe,
                Err(error) => {
                    // Nothing has pointed the SCM to this fresh staging path.
                    let _ = std::fs::remove_dir_all(&build);
                    return Err(error);
                }
            };
            // Never create an absent service, switch identities, or re-enable
            // a service the user stopped or disabled.
            let (still_configured, _) = service_config(svc)?;
            anyhow::ensure!(still_configured == command, "服务配置刚刚发生变化，请手动更新");
            update_service(svc, &wide(&format!("\"{}\" --service", exe.display())), true)?;
            Ok(true)
        })();
        CloseServiceHandle(svc);
        result
    }
}

pub fn auto_update_helper() {
    if std::env::args().nth(1).as_deref() != Some(AUTO_UPDATE) {
        return;
    }
    match auto_update_installed_service() {
        Ok(true) => std::process::exit(0),
        Ok(false) => std::process::exit(2),
        Err(error) => {
            unsafe {
                MessageBoxW(null_mut(), wide(&format!(
                    "现有 GDesk 服务未更新：{error:#}\n{AUTO_UPDATE_FALLBACK}"
                )).as_ptr(), wide("GDesk 服务").as_ptr(), MB_OK | MB_ICONERROR);
            }
            std::process::exit(1);
        }
    }
}

pub fn start_automatic_update(ctx: &eframe::egui::Context, shared: crate::Shared) {
    if crate::admin::elevated() || crate::desktop::is_system() || is_service_mode() {
        return;
    }
    let preparatory = || -> Result<bool> {
        let Some(command) = service_command()? else { return Ok(false) };
        if protected_existing_service(&command, &program_files_service_root()?, VERSION).is_none() {
            return Ok(false);
        }
        reserve_auto_attempt(&crate::identity::home(), VERSION)
    };
    match preparatory() {
        Ok(false) => return,
        Err(error) => {
            crate::note(&shared, format!("无法检查或记录自动服务更新：{error:#}。{AUTO_UPDATE_FALLBACK}"));
            return;
        }
        Ok(true) => {}
    }
    *MAINTENANCE_UI.lock().unwrap() = (
        true,
        "客户端已更新。请确认 Windows 管理员提示；同意后将更新现有服务，正在使用服务的连接会断开。".into(),
        None,
    );
    let ctx = ctx.clone();
    let status = shared.clone();
    if let Err(error) = std::thread::Builder::new().name("gdesk-service-auto-update".into()).spawn(move || {
        let result = std::env::current_exe().map_err(anyhow::Error::from)
            .and_then(|path| crate::virtual_driver::run_elevated(&path, AUTO_UPDATE));
        let message = match result {
            Ok(0) => format!("Windows 服务已更新到 v{VERSION}。"),
            Ok(2) => "没有需要自动更新的 GDesk 服务。".into(),
            Err(error) if error.downcast_ref::<std::io::Error>().is_some_and(|error|
                error.raw_os_error() == Some(ERROR_CANCELLED as i32)) =>
                format!("已取消管理员授权。{AUTO_UPDATE_FALLBACK}"),
            Ok(_) | Err(_) => format!("Windows 服务未自动更新。{AUTO_UPDATE_FALLBACK}"),
        };
        *MAINTENANCE_UI.lock().unwrap() = (false, message.clone(), None);
        crate::note(&shared, message);
        ctx.request_repaint();
    }) {
        let message = format!("无法启动自动服务更新：{error}。{AUTO_UPDATE_FALLBACK}");
        *MAINTENANCE_UI.lock().unwrap() = (false, message.clone(), None);
        crate::note(&status, message);
    }
}

#[test]
fn automatic_service_update_claims_only_one_attempt_per_version() {
    let home = tempfile::tempdir().unwrap();
    assert!(reserve_auto_attempt(home.path(), "0.5.12").unwrap());
    assert!(home.path().join("service-update-attempts/0.5.12").is_file());
    // Even if the user denies UAC, the durable marker is already reserved.
    assert!(!reserve_auto_attempt(home.path(), "0.5.12").unwrap());
    assert!(reserve_auto_attempt(home.path(), "0.5.13").unwrap());
}

#[test]
fn automatic_service_update_only_accepts_older_protected_installations() {
    let root = std::path::Path::new(r"C:\Program Files\UDPHole");
    let older = r#""C:\Program Files\UDPHole\0.5.11-0123456789abcdef0123456789abcdef\UDPHole-0.5.11.exe" --service"#;
    assert!(protected_existing_service(older, root, "0.5.12").is_some());
    assert!(protected_existing_service(older, root, "0.5.11").is_none());
    assert!(protected_existing_service(older, root, "0.5.10").is_none());
    let legacy = r#""C:\Program Files\UDPHole\UDPHole.exe" --service"#;
    assert!(protected_existing_service(legacy, root, "0.5.12").is_none());
    let unrelated = r#""C:\Windows\System32\anything.exe" --service"#;
    assert!(protected_existing_service(unrelated, root, "0.5.12").is_none());
}

pub fn run_service() -> Result<()> {
    let mut name = crate::desktop::wide(SERVICE_NAME);
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: name.as_mut_ptr(),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW {
            lpServiceName: null_mut(),
            lpServiceProc: None,
        },
    ];
    let ok = unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) != 0 };
    anyhow::ensure!(
        ok,
        "StartServiceCtrlDispatcherW 失败: {}",
        std::io::Error::last_os_error()
    );
    Ok(())
}

fn set_status(state: u32, exit_code: u32) {
    let handle = STATUS_HANDLE.load(Ordering::Acquire) as SERVICE_STATUS_HANDLE;
    if handle.is_null() {
        return;
    }
    let controls = if state == SERVICE_RUNNING {
        SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN | SERVICE_ACCEPT_SESSIONCHANGE
    } else {
        0
    };
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: controls,
        dwWin32ExitCode: exit_code,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: 3000,
    };
    unsafe {
        SetServiceStatus(handle, &status);
    }
}

unsafe extern "system" fn service_control_handler(
    control: u32,
    _event_type: u32,
    _event_data: *mut core::ffi::c_void,
    _context: *mut core::ffi::c_void,
) -> u32 {
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            STOP_REQUESTED.store(true, Ordering::Release);
            set_status(SERVICE_STOP_PENDING, NO_ERROR);
            NO_ERROR
        }
        SERVICE_CONTROL_INTERROGATE | SERVICE_CONTROL_SESSIONCHANGE => NO_ERROR,
        _ => ERROR_CALL_NOT_IMPLEMENTED,
    }
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut *mut u16) {
    STOP_REQUESTED.store(false, Ordering::Release);
    let name = crate::desktop::wide(SERVICE_NAME);
    let handle = unsafe {
        RegisterServiceCtrlHandlerExW(name.as_ptr(), Some(service_control_handler), null_mut())
    };
    if handle.is_null() {
        return;
    }
    STATUS_HANDLE.store(handle as usize, Ordering::Release);
    set_status(SERVICE_START_PENDING, NO_ERROR);
    set_status(SERVICE_RUNNING, NO_ERROR);

    supervise_host();

    set_status(SERVICE_STOPPED, NO_ERROR);
}

fn active_session_id() -> Option<u32> {
    unsafe {
        let console = WTSGetActiveConsoleSessionId();
        let mut sessions: *mut WTS_SESSION_INFOW = null_mut();
        let mut count = 0u32;
        if WTSEnumerateSessionsW(WTS_CURRENT_SERVER_HANDLE, 0, 1, &mut sessions, &mut count) != 0
            && !sessions.is_null()
        {
            let slice = std::slice::from_raw_parts(sessions, count as usize);
            let mut active_any = None;
            let mut console_active = false;
            for s in slice {
                if s.SessionId == 0 {
                    continue;
                }
                if s.State == WTSActive {
                    if s.SessionId == console {
                        console_active = true;
                        break;
                    }
                    if active_any.is_none() {
                        active_any = Some(s.SessionId);
                    }
                }
            }
            WTSFreeMemory(sessions.cast());
            if console_active {
                return Some(console);
            }
            if let Some(id) = active_any {
                return Some(id);
            }
        }
        (console != INVALID_SESSION).then_some(console)
    }
}

fn spawn_host_in_session(session_id: u32) -> Result<HANDLE> {
    let exe = std::env::current_exe()?;
    let exe_dir = exe.parent().map(PathBuf::from).unwrap_or_default();
    let exe_w = crate::desktop::wide(&exe.to_string_lossy());
    let mut cmd_w = crate::desktop::wide(&format!("\"{}\" --service-host", exe.display()));
    let dir_w = crate::desktop::wide(&exe_dir.to_string_lossy());
    let mut desktop_w = crate::desktop::wide("winsta0\\default");

    unsafe {
        let mut token = null_mut();
        anyhow::ensure!(
            OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut token) != 0,
            "OpenProcessToken 失败: {}",
            std::io::Error::last_os_error()
        );
        let mut dup = null_mut();
        let dup_ok = DuplicateTokenEx(
            token,
            MAXIMUM_ALLOWED,
            null(),
            SecurityIdentification,
            TokenPrimary,
            &mut dup,
        ) != 0;
        CloseHandle(token);
        anyhow::ensure!(
            dup_ok,
            "DuplicateTokenEx 失败: {}",
            std::io::Error::last_os_error()
        );

        let set_ok = SetTokenInformation(
            dup,
            TokenSessionId,
            (&raw const session_id).cast(),
            size_of::<u32>() as u32,
        ) != 0;
        if !set_ok {
            let err = std::io::Error::last_os_error();
            CloseHandle(dup);
            anyhow::bail!("SetTokenInformation(TokenSessionId) 失败: {err}");
        }

        let si = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            lpDesktop: desktop_w.as_mut_ptr(),
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();
        let ok = CreateProcessAsUserW(
            dup,
            exe_w.as_ptr(),
            cmd_w.as_mut_ptr(),
            null(),
            null(),
            0,
            CREATE_NO_WINDOW,
            null(),
            if dir_w.len() > 1 {
                dir_w.as_ptr()
            } else {
                null()
            },
            &si,
            &mut pi,
        ) != 0;
        let err = std::io::Error::last_os_error();
        CloseHandle(dup);
        anyhow::ensure!(ok, "CreateProcessAsUserW 失败: {err}");
        CloseHandle(pi.hThread);
        Ok(pi.hProcess)
    }
}

fn terminate_child(child: HANDLE) {
    unsafe {
        let _ = TerminateProcess(child, 0);
        WaitForSingleObject(child, 2000);
        CloseHandle(child);
    }
}

fn supervise_host() {
    let mut current: Option<(u32, HANDLE)> = None;
    while !STOP_REQUESTED.load(Ordering::Acquire) {
        let desired = active_session_id();
        if let Some((sid, child)) = current {
            let exited = unsafe { WaitForSingleObject(child, 300) } == WAIT_OBJECT_0;
            if exited {
                unsafe {
                    CloseHandle(child);
                }
                current = None;
                std::thread::sleep(Duration::from_millis(800));
                continue;
            }
            if desired.is_some_and(|d| d != sid) {
                terminate_child(child);
                current = None;
                continue;
            }
        } else if let Some(sid) = desired {
            match spawn_host_in_session(sid) {
                Ok(child) => current = Some((sid, child)),
                Err(_) => std::thread::sleep(Duration::from_secs(1)),
            }
        } else {
            std::thread::sleep(Duration::from_millis(500));
        }
    }
    if let Some((_, child)) = current {
        terminate_child(child);
    }
}

// The service host runs on WinSta0\Default even when no foreground app is
// running. Keep its notification independent of the capture/input threads.
mod control_notice;
pub(crate) fn control_notice(state: crate::Shared) { control_notice::run(state); }

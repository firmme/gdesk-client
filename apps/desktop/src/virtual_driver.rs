//! Local-only diagnostics. The portable controller has no unattended install
//! switch. Use its matching signed driver release for the native SetupAPI path.
use crate::desktop::wide;
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    ptr::{null, null_mut},
    sync::Mutex,
    time::Duration,
};
use windows_sys::Win32::{
    Devices::DeviceAndDriverInstallation::*,
    Foundation::{CloseHandle, ERROR_NO_MORE_ITEMS, GetLastError, WAIT_OBJECT_0},
    System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject},
    UI::{Shell::*, WindowsAndMessaging::*},
};

const HARDWARE: &str = r"Root\MttVDD";
const RELEASE: &str =
    "https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/download/26.12.3";
const CONTROL: &str = "VirtualDriverControl-2.0.1-x64.exe";
const CONTROL_SHA: &str = "875b905fdc1b4b589f99bf96cdfa31cb3b813e7755738645326cee80e275f1cc";
const DRIVER: &str = "VirtualDisplayDriver-x64.Driver.Only.zip";
const DRIVER_SHA: &str = "9238068c6288e05445381e7bfb111d71e1a554d44f5f9293d5156d181c83c066";
const INSTALL: &str = "--install-virtual-display";

async fn download(asset: &str, expected: &str, limit: usize) -> Result<Vec<u8>> {
    let mut response = reqwest::Client::builder()
        .https_only(true)
        .timeout(Duration::from_secs(240))
        .build()?
        .get(format!("{RELEASE}/{asset}"))
        .send()
        .await?
        .error_for_status()?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(bytes.len() + chunk.len() <= limit, "下载文件过大");
        bytes.extend_from_slice(&chunk);
    }
    ensure!(
        hex::encode(Sha256::digest(&bytes)) == expected,
        "SHA-256 校验失败，已取消"
    );
    Ok(bytes)
}

struct Devices(HDEVINFO);
impl Drop for Devices {
    fn drop(&mut self) {
        if self.0 != -1 {
            unsafe {
                SetupDiDestroyDeviceInfoList(self.0);
            }
        }
    }
}

fn checked(ok: i32) -> Result<()> {
    if ok == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

fn installed() -> Result<bool> {
    unsafe {
        let list = Devices(SetupDiGetClassDevsW(
            &GUID_DEVCLASS_DISPLAY,
            null(),
            null_mut(),
            DIGCF_PRESENT,
        ));
        ensure!(list.0 != -1, "无法查询显示适配器");
        let mut node = SP_DEVINFO_DATA::default();
        node.cbSize = size_of_val(&node) as _;
        for n in 0.. {
            if SetupDiEnumDeviceInfo(list.0, n, &mut node) == 0 {
                ensure!(GetLastError() == ERROR_NO_MORE_ITEMS, "枚举显示适配器失败");
                break;
            }
            let mut ids = [0u16; 2048];
            if SetupDiGetDeviceRegistryPropertyW(
                list.0,
                &node,
                SPDRP_HARDWAREID,
                null_mut(),
                ids.as_mut_ptr().cast(),
                size_of_val(&ids) as _,
                null_mut(),
            ) != 0
                && ids
                    .split(|&v| v == 0)
                    .take_while(|v| !v.is_empty())
                    .any(|id| {
                        let id = String::from_utf16_lossy(id);
                        id.eq_ignore_ascii_case(HARDWARE) || id.eq_ignore_ascii_case("MttVDD")
                    })
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

async fn install() -> Result<bool> {
    ensure!(
        cfg!(target_arch = "x86_64") && crate::admin::elevated(),
        "需要 x64 Windows 和管理员权限"
    );
    let bytes = download(DRIVER, DRIVER_SHA, 512 * 1024).await?;
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes))?;
    // Stage only the pinned INF and its two files in an admin-only location.
    let mut folder = [0u16; 260];
    ensure!(
        unsafe {
            SHGetFolderPathW(
                null_mut(),
                CSIDL_PROGRAM_FILES as _,
                null_mut(),
                0,
                folder.as_mut_ptr(),
            )
        } == 0,
        "无法定位 Program Files"
    );
    let dir = tempfile::Builder::new()
        .prefix("GDesk-VDD-")
        .tempdir_in(String::from_utf16(
            &folder[..folder.iter().position(|&v| v == 0).unwrap_or(folder.len())],
        )?)?;
    for name in ["MttVDD.inf", "MttVDD.cat", "MttVDD.dll"] {
        let mut file = std::fs::File::create_new(dir.path().join(name))?;
        std::io::copy(&mut zip.by_name(name)?, &mut file)?;
    }
    let inf = wide(
        dir.path()
            .join("MttVDD.inf")
            .to_str()
            .context("驱动路径无效")?,
    );
    let mut hardware = wide(HARDWARE);
    hardware.push(0); // REG_MULTI_SZ
    if installed()? {
        return Ok(false);
    }
    unsafe {
        let list = Devices(SetupDiCreateDeviceInfoList(
            &GUID_DEVCLASS_DISPLAY,
            null_mut(),
        ));
        ensure!(list.0 != -1, "创建设备列表失败");
        let mut node = SP_DEVINFO_DATA::default();
        node.cbSize = size_of_val(&node) as _;
        checked(SetupDiCreateDeviceInfoW(
            list.0,
            wide("Display").as_ptr(),
            &GUID_DEVCLASS_DISPLAY,
            null(),
            null_mut(),
            DICD_GENERATE_ID,
            &mut node,
        ))?;
        checked(SetupDiSetDeviceRegistryPropertyW(
            list.0,
            &mut node,
            SPDRP_HARDWAREID,
            hardware.as_ptr().cast(),
            (hardware.len() * 2) as _,
        ))?;
        checked(SetupDiCallClassInstaller(DIF_REGISTERDEVICE, list.0, &node))?;
        let mut reboot = 0;
        if let Err(error) = checked(UpdateDriverForPlugAndPlayDevicesW(
            null_mut(),
            hardware.as_ptr(),
            inf.as_ptr(),
            0,
            &mut reboot,
        )) {
            SetupDiCallClassInstaller(DIF_REMOVE, list.0, &node);
            return Err(error.context("Windows 未接受驱动"));
        }
        Ok(reboot != 0)
    }
}

pub fn helper() {
    if std::env::args_os().nth(1).as_deref() != Some(std::ffi::OsStr::new(INSTALL)) {
        return;
    }
    let result = tokio::runtime::Runtime::new()
        .map_err(anyhow::Error::from)
        .and_then(|rt| rt.block_on(install()));
    let code = match result {
        Ok(false) => 0,
        Ok(true) => 3010,
        Err(error) => {
            unsafe {
                MessageBoxW(
                    null_mut(),
                    wide(&format!("虚拟屏安装失败：{error:#}")).as_ptr(),
                    wide("GDesk").as_ptr(),
                    MB_ICONERROR,
                );
            }
            1
        }
    };
    std::process::exit(code);
}

fn run_elevated(path: &std::path::Path, parameters: &str) -> Result<u32> {
    let exe = wide(path.to_str().context("程序路径无效")?);
    let args = wide(parameters);
    let verb = wide("runas");
    unsafe {
        let mut info = SHELLEXECUTEINFOW::default();
        info.cbSize = size_of_val(&info) as _;
        info.lpVerb = verb.as_ptr();
        info.lpFile = exe.as_ptr();
        info.lpParameters = args.as_ptr();
        info.nShow = SW_SHOWNORMAL;
        info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC;
        checked(ShellExecuteExW(&mut info)).context("未启动程序，请确认 UAC")?;
        let mut code = 1;
        let waited = WaitForSingleObject(info.hProcess, INFINITE) == WAIT_OBJECT_0
            && GetExitCodeProcess(info.hProcess, &mut code) != 0;
        CloseHandle(info.hProcess);
        ensure!(waited, "未能确认运行结果");
        Ok(code)
    }
}

fn request_install() -> Result<String> {
    let code = run_elevated(&std::env::current_exe()?, INSTALL)?;
    match code {
        0 => Ok("驱动已安装。若未检测到扩展屏，请在显示设置中选择「扩展」。".into()),
        3010 => Ok("驱动已安装，请重启 Windows。".into()),
        _ => anyhow::bail!("未完成安装，可使用 Virtual Driver Control 检查。"),
    }
}

fn launch_control() -> Result<String> {
    let bytes = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(download(CONTROL, CONTROL_SHA, 120 * 1024 * 1024))?;
    // The signed NSIS portable executable requires elevation. A direct
    // CreateProcess from a normal GDesk process would fail with error 740.
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join(CONTROL);
    std::fs::write(&path, &bytes)?;
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&path)?;
    let mut hash = Sha256::new();
    std::io::copy(&mut file, &mut hash)?;
    ensure!(
        hex::encode(hash.finalize()) == CONTROL_SHA,
        "便携版校验失败"
    );
    drop(bytes);
    STATUS.lock().unwrap().message = "请确认 UAC，在 Virtual Driver Control 中管理虚拟屏…".into();
    let code = run_elevated(&path, "")?;
    ensure!(code == 0, "控制面板退出码 {code}");
    Ok("Virtual Driver Control 已退出。".into())
}

#[derive(Default)]
struct Status {
    busy: bool,
    message: String,
    detected: Option<(std::time::Instant, bool, bool)>,
}
static STATUS: Mutex<Status> = Mutex::new(Status {
    busy: false,
    message: String::new(),
    detected: None,
});

pub fn diagnostics(ui: &mut eframe::egui::Ui) {
    use eframe::egui::Button;
    ui.separator();
    ui.strong("远程应用 · 虚拟屏");
    if !cfg!(target_arch = "x86_64") {
        ui.label("一键安装仅支持 Windows 10 / 11 x64。");
        return;
    }
    let mut state = STATUS.lock().unwrap();
    if state
        .detected
        .is_none_or(|(time, ..)| time.elapsed() > Duration::from_secs(3))
    {
        state.detected = Some((
            std::time::Instant::now(),
            installed().unwrap_or(false),
            crate::app_window_windows::virtual_monitor().is_some(),
        ));
    }
    let (_, present, active) = state.detected.unwrap();
    ui.label(if active {
        "已检测到虚拟扩展屏，远程应用将优先使用。"
    } else if present {
        "已安装驱动，请启用非主屏的扩展显示器。"
    } else {
        "未检测到虚拟屏，将使用原窗口。安装需确认 UAC，屏幕可能短暂闪烁。"
    });
    let install = ui
        .add_enabled(
            !state.busy && !present && !active,
            Button::new("一键安装虚拟屏驱动"),
        )
        .clicked();
    let manage = ui
        .add_enabled(
            !state.busy,
            Button::new("下载并打开 Virtual Driver Control · x64 便携版"),
        )
        .clicked();
    if install || manage {
        state.busy = true;
        state.message = if install {
            "正在安装签名驱动，请确认系统提示…"
        } else {
            "正在下载并校验便携版…"
        }
        .into();
        let ctx = ui.ctx().clone();
        // The portable controller can stay in the tray indefinitely. Waiting
        // for it must not hold up shutdown of GDesk's Tokio runtime.
        if let Err(error) = std::thread::Builder::new()
            .name("gdesk-vdd".into())
            .spawn(move || {
                let result = if install {
                    request_install()
                } else {
                    launch_control()
                };
                *STATUS.lock().unwrap() = Status {
                    message: result.unwrap_or_else(|e| format!("{e:#}")),
                    ..Default::default()
                };
                ctx.request_repaint();
            })
        {
            state.busy = false;
            state.message = error.to_string();
        }
    }
    ui.weak(&state.message);
    ui.ctx().request_repaint_after(Duration::from_secs(3));
}

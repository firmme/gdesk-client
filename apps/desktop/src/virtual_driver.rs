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
    Devices::{DeviceAndDriverInstallation::*, Properties::{DEVPKEY_Device_DriverInfPath, DEVPROP_TYPE_STRING}},
    Foundation::{CloseHandle, ERROR_NOT_FOUND, ERROR_NO_MORE_ITEMS, GetLastError, WAIT_OBJECT_0},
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
const UNINSTALL: &str = "--uninstall-virtual-display";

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

fn display_nodes(flags: u32) -> Result<(Devices, Vec<SP_DEVINFO_DATA>)> {
    unsafe {
        let list = Devices(SetupDiGetClassDevsW(
            &GUID_DEVCLASS_DISPLAY,
            null(),
            null_mut(),
            flags,
        ));
        ensure!(list.0 != -1, "无法查询显示设备");
        let mut matching = Vec::new();
        for n in 0.. {
            let mut node = SP_DEVINFO_DATA::default();
            node.cbSize = size_of_val(&node) as _;
            if SetupDiEnumDeviceInfo(list.0, n, &mut node) == 0 {
                ensure!(GetLastError() == ERROR_NO_MORE_ITEMS, "枚举显示设备失败");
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
                && ids.split(|&v| v == 0).take_while(|id| !id.is_empty()).any(|id| {
                    let id = String::from_utf16_lossy(id);
                    id.eq_ignore_ascii_case(HARDWARE) || id.eq_ignore_ascii_case("MttVDD")
                })
            {
                matching.push(node);
            }
        }
        Ok((list, matching))
    }
}

fn installed() -> Result<bool> {
    Ok(!display_nodes(DIGCF_PRESENT)?.1.is_empty())
}

pub(crate) fn adapter_interfaces() -> Result<Vec<String>> {
    let (list, nodes) = display_nodes(DIGCF_PRESENT)?;
    let mut adapters = Vec::new();
    for node in nodes {
        let mut buffer = [0u16; 256];
        checked(unsafe {
            SetupDiGetDeviceInstanceIdW(list.0, &node, buffer.as_mut_ptr(), buffer.len() as _, null_mut())
        })?;
        let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
        let id = String::from_utf16(&buffer[..len])?;
        if !id.is_empty() {
            adapters.push(format!(r"\\?\{}#{{", id.replace(char::from(92), "#").to_ascii_uppercase()));
        }
    }
    Ok(adapters)
}
fn is_published_inf(name: &str) -> bool {
    name.to_ascii_lowercase().strip_prefix("oem")
        .and_then(|s| s.strip_suffix(".inf"))
        .is_some_and(|number| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
}

fn published_inf(list: &Devices, node: &SP_DEVINFO_DATA) -> Result<Option<String>> {
    let mut buffer = [0u16; 260];
    let mut kind = 0;
    unsafe {
        let ok = SetupDiGetDevicePropertyW(
            list.0, node, &DEVPKEY_Device_DriverInfPath, &mut kind, buffer.as_mut_ptr().cast(),
            size_of_val(&buffer) as _, null_mut(), 0,
        );
        if ok == 0 && GetLastError() == ERROR_NOT_FOUND {
            // An unbound root device can remain after a failed installation.
            return Ok(None);
        }
        checked(ok).context("无法确认虚拟屏设备使用的驱动包")?;
        ensure!(kind == DEVPROP_TYPE_STRING, "驱动包名称格式无效");
        let name = String::from_utf16(&buffer[..buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len())])?;
        ensure!(is_published_inf(&name), "驱动包名称不是 Windows 第三方 INF，未删除");
        let mut store_path = [0u16; 1024];
        checked(SetupGetInfDriverStoreLocationW(
            wide(&name).as_ptr(), null(), null(), store_path.as_mut_ptr(),
            store_path.len() as _, null_mut(),
        )).context("无法定位 Windows 驱动包，未删除")?;
        let store_path = String::from_utf16(&store_path[..store_path.iter().position(|&c| c == 0).unwrap_or(store_path.len())])?;
        ensure!(std::path::Path::new(&store_path).file_name().and_then(|s| s.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("MttVDD.inf")), "该设备使用的不是 MttVDD 驱动，未删除");
        Ok(Some(name.to_ascii_lowercase()))
    }
}

fn uninstall() -> Result<bool> {
    ensure!(cfg!(target_arch = "x86_64") && crate::admin::elevated(), "需要 x64 Windows 和管理员权限");
    let (list, nodes) = display_nodes(0)?;
    let packages = nodes.iter().map(|node| published_inf(&list, node)).collect::<Result<Vec<_>>>()?;
    let mut needs_reboot = false;
    unsafe {
        for node in &nodes {
            let mut reboot = 0;
            checked(DiUninstallDevice(null_mut(), list.0, node, 0, &mut reboot))
                .context("Windows 未移除 MttVDD 设备")?;
            needs_reboot |= reboot != 0;
        }
        // No force flag: Windows refuses to remove any INF still used by another device.
        for package in packages.into_iter().flatten().collect::<std::collections::BTreeSet<_>>() {
            if let Err(error) = checked(SetupUninstallOEMInfW(wide(&package).as_ptr(), 0, null_mut())) {
                return Err(error.context(if needs_reboot {
                    "设备已请求移除；请重启后通过 Virtual Driver Control 检查剩余驱动包"
                } else {
                    "设备已移除，但驱动包仍被占用或无法移除；请用 Virtual Driver Control 检查"
                }));
            }
        }
    }
    Ok(needs_reboot)
}

#[test]
fn only_accepts_published_oem_inf_names() {
    assert!(is_published_inf("OEM123.inf"));
    for invalid in ["oem.inf", "MttVDD.inf", "oem1.inf.bak", r"..\oem1.inf", "oem-1.inf"] {
        assert!(!is_published_inf(invalid));
    }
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
    // A custom driver configuration belongs to the local user.
    let _ = configure_modes();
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
    let flag = std::env::args_os().nth(1);
    let (result, operation) = match flag.as_deref().and_then(|flag| flag.to_str()) {
        Some(INSTALL) => (tokio::runtime::Runtime::new()
            .map_err(anyhow::Error::from)
            .and_then(|rt| rt.block_on(install())), "安装"),
        Some(MODES) => (configure_modes(), "配置"),
        Some(UNINSTALL) => (uninstall(), "卸载"),
        _ => return,
    };
    let code = match result {
        Ok(false) => 0,
        Ok(true) => 3010,
        Err(error) => {
            unsafe {
                MessageBoxW(
                    null_mut(),
                    wide(&format!("虚拟屏驱动{operation}失败：{error:#}")).as_ptr(),
                    wide("GDesk").as_ptr(),
                    MB_ICONERROR,
                );
            }
            1
        }
    };
    std::process::exit(code);
}

pub(crate) fn run_elevated(path: &std::path::Path, parameters: &str) -> Result<u32> {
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
    let was_installed = installed().unwrap_or(true);
    let code = run_elevated(&std::env::current_exe()?, INSTALL)?;
    match code {
        0 => {
            if !was_installed && let Err(error) = crate::app_window_windows::disconnect_idle_virtual_output() {
                return Ok(format!("驱动已安装。未能关闭闲置虚拟屏：{error}"));
            }
            Ok("驱动已安装。远程应用连接时会自动启用虚拟屏。".into())
        }
        3010 => Ok("驱动已安装，请重启 Windows。".into()),
        _ => anyhow::bail!("未完成安装，可使用 Virtual Driver Control 检查。"),
    }
}

pub(crate) fn maintenance_available(has_sessions: bool) -> bool {
    !has_sessions && !crate::desktop::is_system()
        && unsafe { GetSystemMetrics(SM_REMOTESESSION) } == 0
}

fn request_uninstall() -> Result<String> {
    match run_elevated(&std::env::current_exe()?, UNINSTALL)? {
        0 => Ok("MttVDD 虚拟屏驱动已卸载。".into()),
        3010 => Ok("MttVDD 驱动卸载已提交，请重启 Windows。".into()),
        _ => anyhow::bail!("卸载未完成，请查看管理员提示。"),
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingDriverAction {
    Disconnect,
    Uninstall,
}

#[derive(Default)]
struct Status {
    busy: bool,
    probing: bool,
    message: String,
    detected: Option<(std::time::Instant, bool, bool, bool)>,
    pending_confirm: Option<PendingDriverAction>,
}
static STATUS: Mutex<Status> = Mutex::new(Status {
    busy: false,
    probing: false,
    message: String::new(),
    detected: None,
    pending_confirm: None,
});

pub fn diagnostics(ui: &mut eframe::egui::Ui, has_sessions: bool) {
    use eframe::egui::Button;
    ui.separator();
    ui.strong("虚拟屏驱动");
    if !cfg!(target_arch = "x86_64") {
        ui.label("一键安装仅支持 Windows 10 / 11 x64。");
        return;
    }
    let mut state = STATUS.lock().unwrap();
    if !state.probing
        && state
            .detected
            .is_none_or(|(time, ..)| time.elapsed() > Duration::from_secs(3))
    {
        state.probing = true;
        let ctx = ui.ctx().clone();
        let _ = std::thread::Builder::new()
            .name("gdesk-vdd-probe".into())
            .spawn(move || {
                let res = (
                    std::time::Instant::now(),
                    installed().unwrap_or(false),
                    crate::app_window_windows::virtual_monitor().is_some(),
                    crate::app_window_windows::spare_virtual_output(),
                );
                let mut st = STATUS.lock().unwrap();
                st.detected = Some(res);
                st.probing = false;
                ctx.request_repaint();
            });
    }
    let (_, present, active, spare) = state.detected.unwrap_or((std::time::Instant::now(), false, false, false));
    ui.label(if state.detected.is_none() {
        "正在检测虚拟屏驱动状态…"
    } else if spare {
        "虚拟屏已就绪，远程应用将自动使用。"
    } else if active {
        "虚拟屏已开启，可断开闲置虚拟屏。"
    } else if present {
        "虚拟屏当前为主屏，无法单独用于远程应用。请在驱动工具中新增一块副屏。"
    } else {
        "未安装虚拟屏驱动（单应用将回退原窗口模式）。"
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
            Button::new("打开虚拟屏管理工具"),
        )
        .clicked();
    let local = maintenance_available(has_sessions);
    let configure = present && !managed_modes() && ui.add_enabled(!state.busy && local,
        Button::new("扩展虚拟屏至 5K")).clicked();
    let mut disconnect = false;
    let mut uninstall = false;
    if ui
        .add_enabled(!state.busy && active && local, Button::new("断开闲置虚拟屏"))
        .clicked()
    {
        state.pending_confirm = Some(PendingDriverAction::Disconnect);
    }
    if ui
        .add_enabled(!state.busy && present && local, Button::new("卸载虚拟屏驱动"))
        .clicked()
    {
        state.pending_confirm = Some(PendingDriverAction::Uninstall);
    }
    if let Some(pending) = state.pending_confirm {
        let prompt = match pending {
            PendingDriverAction::Disconnect => "断开闲置扩展虚拟屏？（窗口将移回主屏，不卸载驱动）",
            PendingDriverAction::Uninstall => "确认卸载 MttVDD 虚拟屏驱动？（可能中断当前虚拟屏连接，请确保仍有实体显示器）",
        };
        ui.colored_label(eframe::egui::Color32::from_rgb(162, 61, 31), prompt);
        ui.horizontal(|ui| {
            if ui.button("确认").clicked() {
                match pending {
                    PendingDriverAction::Disconnect => disconnect = true,
                    PendingDriverAction::Uninstall => uninstall = true,
                }
                state.pending_confirm = None;
            }
            if ui.button("取消").clicked() {
                state.pending_confirm = None;
            }
        });
    }
    if present && !local {
        ui.weak("断开当前会话后可在本机操作驱动。");
    }
    if install || manage || uninstall || disconnect || configure {
        state.busy = true;
        state.message = if configure { "正在配置显示模式…" } else if install {
            "正在安装签名驱动，请确认系统提示…"
        } else if disconnect {
            "正在断开闲置虚拟屏…"
        } else if uninstall {
            "正在卸载 MttVDD，请确认管理员提示。"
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
                let result = if configure {
                    std::env::current_exe().map_err(anyhow::Error::from).and_then(|exe| match run_elevated(&exe,MODES)? {
                        0 | 3010 => Ok("已配置显示模式，请重启 Windows 后使用。".into()),
                        _ => anyhow::bail!("未修改驱动配置"),
                    })
                } else if install {
                    request_install()
                } else if disconnect {
                    crate::app_window_windows::disconnect_idle_virtual_output().map(|closed|
                        if closed { "虚拟屏已断开，驱动仍保留。".into() } else { "没有需要断开的虚拟屏。".into() })
                } else if uninstall {
                    request_uninstall()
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

// Driver 26.12.3 reads VDDPATH/option.txt at adapter startup. Preserve the
// built-in modes and add real scanout timings, without touching custom XML.
const VDD_KEY: &str = r"SOFTWARE\MikeTheTech\VirtualDisplayDriver";
const MODES: &str = "--configure-virtual-modes";

fn driver_path() -> anyhow::Result<std::path::PathBuf> {
    let mut buf = [0u16; 260];
    ensure!(
        unsafe {
            SHGetFolderPathW(
                null_mut(),
                CSIDL_PROGRAM_FILES as _,
                null_mut(),
                0,
                buf.as_mut_ptr(),
            )
        } == 0,
        "无法定位 Program Files"
    );
    Ok(std::path::PathBuf::from(String::from_utf16(
        &buf[..buf.iter().position(|v| *v == 0).context("路径无效")?],
    )?)
    .join("GDesk Virtual Display"))
}

fn configured_path() -> Result<Option<std::path::PathBuf>> {
    use windows_sys::Win32::System::Registry::*;
    let mut buf = [0u16; 260];
    let mut len = size_of_val(&buf) as u32;
    let code = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            wide(VDD_KEY).as_ptr(),
            wide("VDDPATH").as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            buf.as_mut_ptr().cast(),
            &mut len,
        )
    };
    if code == 2 {
        return Ok(None);
    }
    ensure!(code == 0, "无法读取驱动路径");
    Ok(Some(
        String::from_utf16(&buf[..buf.iter().position(|v| *v == 0).context("路径无效")?])?.into(),
    ))
}

pub(crate) fn managed_modes() -> bool {
    matches!((driver_path(),configured_path()),(Ok(dir),Ok(Some(path))) if dir==path && dir.join("option.txt").is_file())
}

fn driver_modes() -> String {
    let mut data = String::from("1\r\n");
    for (w, h) in [
        (800, 600),
        (1280, 720),
        (1366, 768),
        (1920, 1080),
        (1920, 1200),
        (2240, 1400),
        (2560, 1440),
        (2560, 1600),
        (2560, 1664),
        (2880, 1800),
        (3024, 1964),
        (3440, 1440),
        (3456, 2234),
        (3840, 2160),
        (3840, 2400),
        (5120, 2880),
    ] {
        for hz in [30, 60, 90, 120, 144, 165] {
            data.push_str(&format!("{w},{h},{hz}\r\n"));
        }
    }
    data
}

fn configure_modes() -> Result<bool> {
    use std::io::Write;
    use windows_sys::Win32::System::Registry::*;
    ensure!(crate::admin::elevated(), "需要管理员权限");
    if managed_modes() {
        return Ok(false);
    }
    let default = std::path::Path::new(r"C:\VirtualDisplayDriver");
    ensure!(
        configured_path()?.is_none()
            && !default.join("vdd_settings.xml").try_exists()?
            && !default.join("option.txt").try_exists()?,
        "已保留现有驱动配置，请在管理工具中添加 5120 × 2880"
    );
    let dir = driver_path()?;
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("option.txt");
    if !path.try_exists()? {
        let mut file = tempfile::NamedTempFile::new_in(&dir)?;
        file.write_all(driver_modes().as_bytes())?;
        file.as_file().sync_all()?;
        file.persist_noclobber(&path)?;
    }
    ensure!(
        std::fs::read_to_string(path)? == driver_modes()
            && !dir.join("vdd_settings.xml").try_exists()?,
        "已保留现有自定义模式"
    );
    let value = wide(dir.to_str().context("路径无效")?);
    ensure!(
        unsafe {
            RegSetKeyValueW(
                HKEY_LOCAL_MACHINE,
                wide(VDD_KEY).as_ptr(),
                wide("VDDPATH").as_ptr(),
                REG_SZ,
                value.as_ptr().cast(),
                (value.len() * 2) as u32,
            )
        } == 0,
        "无法写入驱动模式路径"
    );
    Ok(true)
}

#[test]
fn native_modes_include_all_headless_presets() {
    for timing in [
        "1920,1080,60",
        "2560,1440,60",
        "3840,2160,60",
        "5120,2880,60",
    ] {
        assert!(driver_modes().lines().any(|line| line == timing));
    }
}

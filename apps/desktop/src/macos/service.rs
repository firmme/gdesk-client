use std::path::PathBuf;

pub fn is_host() -> bool {
    false
}

pub fn computer_name() -> String {
    std::process::Command::new("/usr/sbin/scutil")
        .args(["--get", "ComputerName"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| {
            String::from_utf8_lossy(&out.stdout)
                .trim()
                .replace('|', "-")
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Mac".into())
}

pub fn find_ffmpeg() -> anyhow::Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let dirs = std::env::var_os("PATH").unwrap_or_default();
    [
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
    ]
    .into_iter()
    .chain(std::env::split_paths(&dirs).filter(|p| p.is_absolute()))
    .map(|dir| dir.join("ffmpeg"))
    .find(|p| {
        p.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })
    .ok_or_else(|| anyhow::anyhow!("未找到 FFmpeg，请运行 brew install ffmpeg"))
}

// Only ask for system permission on an explicit local click. Recheck when
// returning from Settings, including after a rebuild with a new signature.
pub fn screen_access() -> bool {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    static LAST: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap();
    if let Some((when, ok)) = *last
        && when.elapsed() < Duration::from_secs(1)
    {
        return ok;
    }
    let ok = core_graphics::access::ScreenCaptureAccess.preflight();
    *last = Some((Instant::now(), ok));
    if !ok { record_screen_capture(false); }
    ok
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ScreenStatus { Denied, Unverified, Verified }

static ACTUAL_CAPTURE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

pub fn record_screen_capture(success: bool) {
    ACTUAL_CAPTURE.store(if success { 1 } else { 2 }, std::sync::atomic::Ordering::Relaxed);
}

pub fn record_screen_unverified() {
    let _ = ACTUAL_CAPTURE.compare_exchange(1, 0, std::sync::atomic::Ordering::Relaxed, std::sync::atomic::Ordering::Relaxed);
}

pub fn screen_status() -> ScreenStatus {
    if !screen_access() { return ScreenStatus::Denied; }
    match ACTUAL_CAPTURE.load(std::sync::atomic::Ordering::Relaxed) {
        1 => ScreenStatus::Verified,
        2 => ScreenStatus::Denied,
        _ => ScreenStatus::Unverified,
    }
}

pub fn screen_settings(ui: &mut eframe::egui::Ui) {
    if ui.button("打开屏幕录制设置").clicked() {
        if !screen_access() { let _ = core_graphics::access::ScreenCaptureAccess.request(); }
        let _ = std::process::Command::new("/usr/bin/open")
            .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture")
            .spawn();
    }
}

unsafe extern "C" {
    fn uh_accessibility(prompt: bool) -> bool;
    fn uh_install_reopen_handler();
}

pub fn install_reopen_handler() {
    unsafe { uh_install_reopen_handler() };
}
#[derive(Default)]
pub struct Checks {
    open: bool,
    lan: String,
    sound: Option<std::thread::JoinHandle<&'static str>>,
    screen_test: Option<std::thread::JoinHandle<&'static str>>,
    screen_result: String,
    result: String,
    finder_error: String,
}

fn lan_test() -> std::io::Result<()> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0")?;
    socket.set_multicast_ttl_v4(1)?;
    socket.send_to(b"UDPHole LAN test", "239.255.42.99:45678")?;
    Ok(())
}

fn local_network_setting_supported() -> bool {
    static SUPPORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        std::process::Command::new("/usr/bin/sw_vers")
            .arg("-productVersion")
            .output()
            .ok()
            .filter(|out| out.status.success())
            .and_then(|out| {
                String::from_utf8_lossy(&out.stdout)
                    .split('.')
                    .next()?
                    .trim()
                    .parse::<u32>()
                    .ok()
            })
            .is_none_or(|major| major >= 15)
    })
}

pub fn accessibility() -> bool {
    unsafe { uh_accessibility(false) }
}

impl Checks {
    pub fn show(&mut self, ctx: &eframe::egui::Context) {
        use eframe::egui;
        let mut open = self.open;
        egui::Window::new("连接前检查")
            .open(&mut open)
            .resizable(false)
            .vscroll(true)
            .default_width(440.)
            .show(ctx, |ui| self.contents(ui));
        self.open = open;
    }
    fn contents(&mut self, ui: &mut eframe::egui::Ui) {
        use eframe::egui;
        ui.heading("允许其他设备控制这台 Mac");
        ui.label("每次接入仍需在本机单独确认。只控制其他设备可跳过以下两项。");
        ui.separator();
        if unsafe { uh_accessibility(false) } {
            ui.label("✓ 辅助功能已授权 · 接收远端键鼠");
        } else {
            ui.label("辅助功能未授权 · 接收远端键鼠");
            ui.horizontal_wrapped(|ui|{
                    if ui.button("申请辅助功能").clicked(){unsafe{uh_accessibility(true)};}
                    if ui.button("打开辅助功能设置").clicked(){
                        let _=std::process::Command::new("/usr/bin/open").arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility").spawn();
                    }
                    if ui.button("在访达显示 GDesk.app").clicked(){
                        self.finder_error=show_app().err().map(|e|e.to_string()).unwrap_or_default();
                    }
                });
            ui.weak("先申请权限，再在系统设置中勾选 GDesk，返回后自动复查。");
            if !self.finder_error.is_empty() {
                ui.label(&self.finder_error);
            }
        }
        ui.separator();
        let screen = screen_status();
        ui.label(match screen {
            ScreenStatus::Verified => "✓ 屏幕录制已验证",
            ScreenStatus::Unverified => "系统已授权 · 尚未验证实际采集",
            ScreenStatus::Denied => "屏幕录制未授权或系统拒绝采集",
        });
        if screen != ScreenStatus::Verified {
            screen_settings(ui);
            ui.label("请允许 GDesk 录制屏幕，按系统提示退出并重新打开应用。");
        }
        if self.screen_test.as_ref().is_some_and(|t| t.is_finished()) {
            self.screen_result = self.screen_test.take().unwrap().join().unwrap_or("测试失败").into();
        }
        if ui.add_enabled(self.screen_test.is_none(), egui::Button::new("测试屏幕采集")).clicked() {
            self.screen_result = "正在检测…".into();
            self.screen_test = Some(std::thread::spawn(crate::video::test_screen));
        }
        if !self.screen_result.is_empty() { ui.label(&self.screen_result); }
        if self.screen_test.is_some() { ui.ctx().request_repaint_after(std::time::Duration::from_millis(100)); }
        ui.weak("播放声音后可测试系统音频采集（约 5 秒）。");
        if self.sound.as_ref().is_some_and(|t| t.is_finished()) {
            self.result = self
                .sound
                .take()
                .unwrap()
                .join()
                .unwrap_or("测试失败")
                .into();
        }
        if ui
            .add_enabled(
                screen != ScreenStatus::Denied && self.sound.is_none(),
                egui::Button::new("测试系统声音"),
            )
            .clicked()
        {
            self.result = "正在检测…".into();
            self.sound = Some(std::thread::spawn(crate::video::test_sound));
        }
        if !self.result.is_empty() {
            ui.label(&self.result);
        }
        ui.separator();
        ui.heading("局域网访问 · 直连");
        let supported = local_network_setting_supported();
        if supported {
            ui.weak("局域网直连需开启「系统设置 → 隐私与安全性 → 本地网络 → GDesk」。");
            ui.horizontal_wrapped(|ui| {
                if ui.button("打开系统设置").clicked()
                    && let Err(e) = std::process::Command::new("/usr/bin/open")
                        .args(["-b", "com.apple.systempreferences"])
                        .spawn()
                {
                    self.lan = format!("无法打开系统设置：{e}");
                }
                ui.hyperlink_to(
                    "Apple 操作说明",
                    "https://support.apple.com/guide/mac-help/mchla4f49138/mac",
                );
            });
        } else {
            ui.weak("macOS 15 以下无需单独授权本地网络。");
        }
        if ui.button("测试局域网").clicked() {
            self.lan = match lan_test() {
                Ok(()) => "已发送局域网探测包，若弹出权限提示请允许。".into(),
                Err(e) => format!("测试失败：{e}"),
            };
        }
        if !self.lan.is_empty() {
            ui.weak(&self.lan);
        }
    }

    pub fn button(&mut self, ui: &mut eframe::egui::Ui) {
        if ui.button("连接前检查").clicked() {
            self.open = true;
        }
    }
}

fn show_app() -> std::io::Result<()> {
    let exe = std::env::current_exe()?;
    let app = exe
        .ancestors()
        .find(|p| p.extension().is_some_and(|e| e == "app"))
        .ok_or_else(|| std::io::Error::other("当前运行的是独立程序，请打开打包后的 GDesk.app"))?;
    std::process::Command::new("/usr/bin/open")
        .arg("-R")
        .arg(app)
        .spawn()?;
    Ok(())
}

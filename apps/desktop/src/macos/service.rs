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
    ok
}

pub fn screen_settings(ui: &mut eframe::egui::Ui) {
    if ui.button("打开屏幕录制设置").clicked()
        && !core_graphics::access::ScreenCaptureAccess.request()
    {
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
            ui.label("先申请，再在设置里启用 GDesk。列表中没有时点「＋」，选择访达中的 GDesk.app。返回后自动复查。");
            if !self.finder_error.is_empty() {
                ui.label(&self.finder_error);
            }
        }
        ui.separator();
        let screen = screen_access();
        ui.label(if screen {
            "✓ 屏幕录制已授权"
        } else {
            "屏幕录制未授权"
        });
        if !screen {
            screen_settings(ui);
            ui.label("请允许 GDesk 录制屏幕，按系统提示退出并重新打开应用。");
        }
        ui.label("声音来自系统播放，无需麦克风。请在其他应用播放声音后测试，采样 5 秒，仅在本机检测音量。");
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
                screen && self.sound.is_none(),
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
            ui.label("需在参与局域网直连的 Mac 上允许 GDesk。未授权时可试用中继。");
            ui.label("系统设置 → 隐私与安全性 → 本地网络 → GDesk");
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
            ui.weak("如果列表没有 GDesk，可先点击下方测试，允许系统提示。");
        } else {
            ui.label("macOS 15 以下没有单独的「本地网络」开关。");
        }
        ui.weak("只在测试按钮点击后发送一次本地组播，用于触发可能的授权提示。");
        if ui.button("测试局域网").clicked() {
            self.lan = match lan_test() {
                Ok(()) => "本机已提交测试包；不代表系统已授权，也不代表对端可达。".into(),
                Err(e) => format!("测试未通（{e}），请检查局域网连接和系统设置。"),
            };
        }
        ui.label(if self.lan.is_empty() {
            if supported {
                "权限状态：请以系统设置为准"
            } else {
                "尚未测试"
            }
        } else {
            &self.lan
        });
        ui.separator();
        ui.label("剪贴板同步可选，无需辅助功能。连接后在「剪贴板」菜单中测试，系统可能单独询问粘贴权限。");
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

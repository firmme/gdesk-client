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
        ui.heading("局域网直连 · 双方");
        ui.label("测试会发送一次本地组播，系统可能询问是否允许访问局域网。");
        if ui.button("测试局域网").clicked() {
            self.lan = match lan_test() {
                Ok(()) => "测试包已提交，无法据此确认授权或对端可达。".into(),
                Err(e) => format!("测试未通（{e}），请检查网络和系统设置，无法确定是否拒绝授权。"),
            };
        }
        ui.label(if self.lan.is_empty() {
            "尚未测试"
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

use std::path::PathBuf;
use std::sync::{Mutex, Once, atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering}};
use std::time::{Duration, Instant};

#[path = "screen_check.rs"]
mod screen_check;
pub(crate) use screen_check::{ResultKind, ScreenStatus, Ticket};
use screen_check::{Environment, Monitor};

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

static SCREEN: Mutex<Monitor> = Mutex::new(Monitor::new());
static POLLED: Mutex<Option<Instant>> = Mutex::new(None);
static WAKE: AtomicBool = AtomicBool::new(false);
static SETTINGS: AtomicU8 = AtomicU8::new(0);
static FRAME_EPOCH: AtomicU64 = AtomicU64::new(1);

pub(crate) fn frame_epoch() -> u64 { FRAME_EPOCH.load(Ordering::Acquire) }

pub(crate) fn record_screen_capture(success: bool) {
    SCREEN.lock().unwrap_or_else(|e| e.into_inner()).real_capture(success);
    if !success { FRAME_EPOCH.fetch_add(1, Ordering::AcqRel); }
}

pub(crate) fn screen_status() -> ScreenStatus {
    SCREEN.lock().unwrap_or_else(|e| e.into_inner()).status
}

pub(crate) fn probe_current(ticket: Ticket) -> bool {
    SCREEN.lock().unwrap_or_else(|e| e.into_inner()).current(ticket)
}

#[unsafe(no_mangle)]
extern "C" fn gd_screen_check_did_wake() { WAKE.store(true, Ordering::Release); }

fn environment() -> Environment {
    use core_graphics::display::CGDisplay;
    if !screen_access() { return Environment::NotGranted; }
    if crate::video::app::app_desktop_state() != protocol::app_window::DesktopState::Ready {
        return Environment::NoDesktop;
    }
    // A secondary display can stay awake while the main one is sleeping.
    let usable = |d: &CGDisplay| d.id != 0 && d.is_active() && d.is_online() && !d.is_asleep();
    let main = CGDisplay::main();
    if usable(&main) { return Environment::Ready(main.id); }
    CGDisplay::active_displays().unwrap_or_default().into_iter().map(CGDisplay::new)
        .find(usable).map_or(Environment::NoDesktop, |d| Environment::Ready(d.id))
}

fn observe(monitor: &mut Monitor, condition: Environment, now: Instant, refresh: bool) {
    if monitor.observe(condition, now, refresh) { FRAME_EPOCH.fetch_add(1, Ordering::AcqRel); }
}

// Driven by the root GUI, including the sign-in screen. Poll only cheap OS
// status. The bounded single-frame test runs off the UI thread; only a status
// notification returns to egui and no pixels are saved or transmitted.
pub(crate) fn update_screen_check(ctx: &eframe::egui::Context, explicit: bool) {
    static OBSERVERS: Once = Once::new();
    OBSERVERS.call_once(|| unsafe { gd_install_screen_check_observers() });
    let now = Instant::now();
    let focus = ctx.input(|i| i.viewport().focused);
    if focus == Some(false) {
        let _ = SETTINGS.compare_exchange(1, 2, Ordering::AcqRel, Ordering::Relaxed);
    }
    let returned = focus == Some(true) && SETTINGS.compare_exchange(2, 0, Ordering::AcqRel, Ordering::Relaxed).is_ok();
    let refresh = explicit || returned || WAKE.swap(false, Ordering::AcqRel);
    {
        let mut polled = POLLED.lock().unwrap_or_else(|e| e.into_inner());
        if !refresh && polled.is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(1)) { return; }
        *polled = Some(now);
    }
    let condition = environment();
    let ticket = {
        let mut m = SCREEN.lock().unwrap_or_else(|e| e.into_inner());
        observe(&mut m, condition, now, refresh);
        m.begin(now, crate::video::capture_busy())
    };
    let Some(ticket) = ticket else { return; };
    let ui = ctx.clone();
    if std::thread::Builder::new().name("gdesk-screen-check".into()).spawn(move || {
        let result = crate::video::test_screen(ticket);
        // Sleep/lock, revocation or a display unplug can race the SCK reply.
        let latest = environment();
        let now = Instant::now();
        let mut m = SCREEN.lock().unwrap_or_else(|e| e.into_inner());
        if m.current(ticket) { observe(&mut m, latest, now, false); }
        m.finish(ticket, result, now);
        drop(m);
        ui.request_repaint();
    }).is_err() {
        SCREEN.lock().unwrap_or_else(|e| e.into_inner()).finish(ticket, ResultKind::Unavailable, now);
    }
}

pub fn screen_settings(ui: &mut eframe::egui::Ui) {
    if ui.button("打开屏幕录制设置").clicked() {
        if !screen_access() { let _ = core_graphics::access::ScreenCaptureAccess.request(); }
        if std::process::Command::new("/usr/bin/open")
            .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture")
            .spawn().is_ok() { SETTINGS.store(1, Ordering::Release); }
    }
}

unsafe extern "C" {
    fn gd_install_screen_check_observers();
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
            ui.weak("先申请权限，再在系统设置中勾选 GDesk，返回后自动复查。");
            if !self.finder_error.is_empty() {
                ui.label(&self.finder_error);
            }
        }
        ui.separator();
        let screen = screen_status();
        ui.label(screen.label());
        match screen {
            ScreenStatus::Denied => {
                screen_settings(ui);
                ui.weak("在系统设置中开启屏幕录制；若系统要求重新打开 GDesk，请按提示操作。");
            }
            ScreenStatus::Unverified => { ui.weak("系统已授权，但本次未取得有效首帧；可以重新检测。"); }
            ScreenStatus::NoDesktop => { ui.weak("桌面恢复后会自动检测，无需重新授权。"); }
            _ => {}
        }
        if ui.add_enabled(!matches!(screen, ScreenStatus::Checking | ScreenStatus::NoDesktop)
            && !crate::video::capture_busy() && screen_access(), egui::Button::new("测试屏幕采集")).clicked() {
            update_screen_check(ui.ctx(), true);
        }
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

#[cfg(test)]
mod native_screen_check {
    use super::*;
    #[test]
    #[ignore = "requires a granted, locked or display-sleeping Mac"]
    fn locked_startup_is_not_denied_and_never_starts_a_stream() {
        assert_eq!(environment(), Environment::NoDesktop);
        let ctx = eframe::egui::Context::default();
        let _ = ctx.run(Default::default(), |ctx| update_screen_check(ctx, false));
        assert_eq!(screen_status(), ScreenStatus::NoDesktop);
        assert!(SCREEN.lock().unwrap().begin(Instant::now() + Duration::from_secs(999), false).is_none());
        eprintln!("macOS grant present: reported waiting for desktop; no SCStream requested");
    }
    // Run on a Mac with an existing screen recording grant for this process's
    // responsible application. Never prompt, edit TCC, or connect to a remote host.
    #[test]
    #[ignore = "requires an awake Mac with an existing screen recording grant"]
    fn automatic_egui_startup_verifies_without_manual_action_or_remote_session() {
        assert!(matches!(environment(), Environment::Ready(_)), "requires a granted, unlocked desktop: {:?}", environment());
        let ctx = eframe::egui::Context::default();
        let start = Instant::now();
        loop {
            let _ = ctx.run(Default::default(), |ctx| update_screen_check(ctx, false));
            if screen_status() == ScreenStatus::Verified { break; }
            assert!(start.elapsed() < Duration::from_secs(7), "startup status: {:?}", screen_status());
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(!crate::video::capture_busy());
        assert!(SCREEN.lock().unwrap().begin(Instant::now() + Duration::from_secs(999), false).is_none());
        eprintln!("startup first-frame verified in {:?}; no remote session and no repeat capture", start.elapsed());
    }
}

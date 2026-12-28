use super::{Config, mac_mode};
use anyhow::Result;
use std::{
    fs,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const CONFIG: &str = "headless.json";
const HINT: &str = "headless-monitor.json";
fn load<T: serde::de::DeserializeOwned>(name: &str) -> Option<T> {
    serde_json::from_slice(&fs::read(crate::identity::home().join(name)).ok()?).ok()
}
pub(super) fn config() -> Config {
    load(CONFIG).unwrap_or_default()
}
pub(super) fn save_config(config: Config) -> Result<()> {
    crate::preferences::save(CONFIG, &config)
}
pub(super) fn hint() -> Option<[u32; 3]> {
    load(HINT)
}
pub(super) fn save_hint(hint: [u32; 3]) -> Result<()> {
    crate::preferences::save(HINT, &hint)
}

unsafe extern "C" {
    fn gd_headless_probe(w: u32, h: u32, scale: u32) -> i32;
    fn gd_headless_update(enabled: bool, w: u32, h: u32, scale: u32) -> i32;
    fn gd_headless_set_mode(display: u32, w: u32, h: u32, scale: u32) -> i32;
    fn gd_headless_actual(out: *mut u32) -> bool;
}

fn probe(target: [u32; 3]) -> i32 {
    let [w, h, scale] = mac_mode(target);
    unsafe { gd_headless_probe(w, h, scale) }
}

pub(super) fn ready(target: [u32; 3]) -> Option<bool> {
    match probe(target) {
        3 => Some(true),
        1 => Some(false),
        _ => None,
    }
}

#[derive(Default)]
pub(super) struct Manager {
    last_spawn: Option<Instant>,
}

impl Manager {
    pub(super) fn poll(&mut self, enabled: bool, target: [u32; 3]) -> Result<Option<String>> {
        let mut state = probe(target);
        if !enabled || state == 1 {
            return Ok(None);
        }
        if state == 0
            && self
                .last_spawn
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(10))
        {
            std::thread::sleep(Duration::from_millis(250));
            if probe(target) == 0 {
                self.last_spawn = Some(Instant::now());
                let mut child = Command::new(std::env::current_exe()?)
                    .arg("--headless-display-owner")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()?;
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
            }
            state = probe(target);
        }
        let [w, h, scale] = mac_mode(target);
        match state {
            3 => Ok(Some(format!(
                "GDesk Virtual Display · {} × {} · {}×",
                w * scale,
                h * scale,
                scale
            ))),
            2 => {
                let mut actual = [0u32; 4];
                let read = unsafe { gd_headless_actual(actual.as_mut_ptr()) };
                Ok(Some(if read {
                    format!("虚拟主屏尚未达到目标：实际 {} × {} 像素 / {} × {} 点，目标 {} × {} · {}×",
                        actual[2], actual[3], actual[0], actual[1], w * scale, h * scale, scale)
                } else {
                    "虚拟主屏尚未达到目标，等待系统显示模式稳定。".into()
                }))
            },
            1 => Ok(None),
            0 => anyhow::bail!("等待 WindowServer 创建虚拟主屏"),
            _ => anyhow::bail!("无法读取显示器配置"),
        }
    }
}

// A process-scoped CGVirtualDisplay cannot be transferred to a new binary.
// Hold it across replacement, watch the existing GUI instance lock for a
// successor, and release it if GDesk has really quit or crashed.
pub(crate) fn helper() -> Result<()> {
    let home = crate::identity::home();
    let lock = fs::File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(home.join("headless-owner.lock"))?;
    if lock.try_lock().is_err() {
        return Ok(());
    }
    let instance = fs::File::open(home.join("instance.lock"))?;
    let mut seen = Instant::now();

    loop {
        if instance.try_lock_shared().is_ok() {
            instance.unlock()?;
            if seen.elapsed() > Duration::from_secs(180) {
                return Ok(());
            }
        } else {
            seen = Instant::now();
        }
        let config = config();
        let [w, h, scale] = mac_mode(config.target(hint()));
        let delay = match unsafe { gd_headless_update(config.enabled, w, h, scale) } {
            0 => return Ok(()),
            1 => 0.6,
            _ => 3.0,
        };
        // Service main-queue callbacks from WindowServer while idle.
        let start = Instant::now();
        unsafe extern "C" {
            fn CFRunLoopRunInMode(mode: *const std::ffi::c_void, seconds: f64, one: u8) -> i32;
            static kCFRunLoopDefaultMode: *const std::ffi::c_void;
        }
        unsafe {
            CFRunLoopRunInMode(kCFRunLoopDefaultMode, delay, 0);
        }
        // A fresh run loop without sources can return immediately.
        std::thread::sleep(Duration::from_secs_f64(delay).saturating_sub(start.elapsed()));
    }
}

// A mode transaction process must not own the display. WindowServer can
// retain the display for tens of seconds when the owner itself sets modes.
// Native side checks the exact lone GDesk primary identity before mutation.
pub(crate) fn set_mode_helper() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(2).collect();
    anyhow::ensure!(args.len() == 4, "invalid virtual display mode request");
    let [display, w, h, scale] = [args[0].parse()?, args[1].parse()?, args[2].parse()?, args[3].parse()?];
    let result = unsafe { gd_headless_set_mode(display, w, h, scale) };
    anyhow::ensure!(result == 0, "virtual primary mode transaction failed: {result}");
    Ok(())
}

//! The host owns the primary display. Session-scoped mode guards and app
//! outputs must never acquire it, even across a desktop/app handoff.
use serde::{Deserialize, Serialize};
use std::{
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

#[cfg(target_os = "macos")]
#[path = "macos/headless.rs"]
mod platform;
#[cfg(windows)]
#[path = "headless_windows.rs"]
mod platform;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Preset {
    #[default]
    Adaptive,
    Standard,
    Balanced,
    High,
    Ultra,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Config {
    enabled: bool,
    preset: Preset,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: true,
            preset: Preset::Adaptive,
        }
    }
}

impl Preset {
    const ALL: [Self; 5] = [
        Self::Adaptive,
        Self::Standard,
        Self::Balanced,
        Self::High,
        Self::Ultra,
    ];
    fn label(self) -> &'static str {
        match self {
            Self::Adaptive => "自适应 · 匹配主控屏幕",
            Self::Standard => "标准 · 1920 × 1080",
            Self::Balanced => "均衡 · 2560 × 1440",
            Self::High => "高清 · 3840 × 2160",
            Self::Ultra => "超清 · 5120 × 2880",
        }
    }

    // Always physical pixels. The transport's Fit, bitrate and frame rate
    // are deliberately absent. Keep the last valid target between sessions.
    fn target(self, hint: Option<[u32; 3]>) -> [u32; 3] {
        match self {
            Self::Standard => [1920, 1080, 100],
            Self::Balanced => [2560, 1440, 150],
            Self::Ultra => [5120, 2880, 200],
            Self::High => [3840, 2160, 200],
            Self::Adaptive => hint.filter(valid).unwrap_or([3840, 2160, 200]),
        }
    }
}

fn valid(&[w, h, pct]: &[u32; 3]) -> bool {
    (640..=5120).contains(&w)
        && (480..=5120).contains(&h)
        && w * h <= 5120 * 2880
        && (100..=500).contains(&pct)
}

#[cfg(any(target_os = "macos", test))]
fn mac_mode([w, h, pct]: [u32; 3]) -> [u32; 3] {
    let retina = pct >= 150 && w >= 1280 && h >= 960 && w % 2 == 0 && h % 2 == 0;
    if retina { [w / 2, h / 2, 2] } else { [w, h, 1] }
}

static ACTIVE: AtomicBool = AtomicBool::new(false);
static STATUS: Mutex<Option<String>> = Mutex::new(None);
static WORKER: OnceLock<std::thread::Thread> = OnceLock::new();

pub(crate) fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

pub(crate) fn start() {
    let _ = std::thread::Builder::new()
        .name("gdesk-headless".into())
        .spawn(|| {
            let _ = WORKER.set(std::thread::current());
            let mut manager = platform::Manager::default();
            loop {
                let config = platform::config();
                let target = config.preset.target(platform::hint());
                let result = manager.poll(config.enabled, target);
                let status = match result {
                    Ok(value) => {
                        ACTIVE.store(value.is_some(), Ordering::Release);
                        value
                    }
                    Err(error) => Some(format!("无屏检测 · {error}")),
                };
                *STATUS.lock().unwrap() = status;
                std::thread::park_timeout(Duration::from_secs(2));
            }
        });
}

// Wake the manager before enumeration. On a normal host the first poll is
// read-only. Wait only for pending topology work, never on the capture path.
pub(crate) async fn prepare(hint: Option<[u32; 3]>) {
    let Some(worker) = WORKER.get() else { return };
    let worker = worker.clone();
    let _ = tokio::task::spawn_blocking(move || {
        let config = platform::config();
        if !config.enabled {
            return;
        }
        if config.preset == Preset::Adaptive
            && let Some(target) = hint.filter(valid)
            && platform::hint() != Some(target)
        {
            if let Err(e) = platform::save_hint(target) {
                eprintln!("GDesk: {e}");
            }
        }
        worker.unpark();
        let target = config.preset.target(platform::hint());
        for _ in 0..35 {
            if let Some(managed) = platform::ready(target) {
                ACTIVE.store(managed, Ordering::Release);
                break;
            }
            std::thread::sleep(Duration::from_millis(75));
        }
    })
    .await;
}

#[cfg(target_os = "macos")]
pub(crate) use platform::helper;

pub(crate) fn settings(ui: &mut eframe::egui::Ui) {
    static CONFIG: OnceLock<Mutex<Config>> = OnceLock::new();
    let mut config = CONFIG
        .get_or_init(|| Mutex::new(platform::config()))
        .lock()
        .unwrap();
    let mut next = *config;
    ui.checkbox(&mut next.enabled, "无屏虚拟显示器");
    ui.ctx().request_repaint_after(Duration::from_secs(2));
    ui.add_enabled_ui(next.enabled, |ui| {
        eframe::egui::ComboBox::from_id_salt("headless-mode")
            .selected_text(next.preset.label())
            .show_ui(ui, |ui| {
                for preset in Preset::ALL {
                    ui.selectable_value(&mut next.preset, preset, preset.label());
                }
            });
    });
    if next != *config {
        match platform::save_config(next) {
            Ok(()) => {
                *config = next;
                if let Some(worker) = WORKER.get() {
                    worker.unpark();
                }
            }
            Err(error) => *STATUS.lock().unwrap() = Some(format!("保存失败 · {error}")),
        }
    }
    ui.weak("无有效物理屏时创建 GDesk Virtual Display，断开后保留。自适应沿用上次主控分辨率，首次默认 4K。传输画质单独设置。");
    #[cfg(windows)]
    ui.weak("需要 MttVDD 驱动。仅剩虚拟主屏时，关闭后会等待物理屏接入再移除。");
    if let Some(status) = STATUS.lock().unwrap().as_ref() {
        ui.label(status);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn host_defaults_and_native_modes() {
        let config: Config = serde_json::from_str("{}").unwrap();
        assert!(config.enabled);
        assert_eq!(config.preset, Preset::Adaptive);
        let modes = Preset::ALL.map(|p| p.target(Some([3024, 1964, 200])));
        assert_eq!(
            modes,
            [
                [3024, 1964, 200],
                [1920, 1080, 100],
                [2560, 1440, 150],
                [3840, 2160, 200],
                [5120, 2880, 200]
            ]
        );
        for target in modes {
            let [w, h, scale] = mac_mode(target);
            assert_eq!([w * scale, h * scale], [target[0], target[1]]);
        }
        assert_eq!(mac_mode(modes[3]), [1920, 1080, 2]);
        assert_eq!(mac_mode(modes[4]), [2560, 1440, 2]);
    }

    #[test]
    fn untrusted_targets_cannot_request_unbounded_modes() {
        for bad in [
            [0, 0, 0],
            [u32::MAX, 2160, 100],
            [5120, 5120, 200],
            [1920, 1080, 501],
        ] {
            assert!(!valid(&bad));
            assert_eq!(
                Preset::Adaptive.target(Some(bad)),
                Preset::High.target(None)
            );
        }
    }
}

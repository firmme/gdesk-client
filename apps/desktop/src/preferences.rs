use super::*;
use serde::{Deserialize, Serialize};

pub fn save(name: &str, value: &impl Serialize) -> Result<()> {
    use std::io::Write;
    let dir = identity::home();
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(name);
    let tmp = path.with_file_name(format!(".{name}-{}.tmp", token()));
    let bytes = serde_json::to_vec(value)?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    let written = file.write_all(&bytes).and_then(|_| file.sync_all());
    drop(file);
    let result = written.and_then(|_| std::fs::rename(&tmp, &path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    Ok(result?)
}

#[derive(Copy, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    pub mode: Option<video::Settings>,
    #[serde(alias = "fit_viewport")]
    pub match_remote_display: bool,
    pub match_remote_window: bool,
    pub display_density: u16,
    pub clipboard_flags: u8,
    pub clipboard_files_on_paste: bool,
    pub watch: bool,
    pub stats: bool,
    pub layout: u8,
    pub sound: bool,
    pub sound_both: bool,
    pub zoom: bool,
    pub arrow: bool,
    pub privacy_screen: bool,
    pub lock_on_disconnect: bool,
    pub color: tools::ColorMode,
    pub mouse: ui::MousePolicy,
    pub gain: Option<f32>,
}

impl Default for Profile {
    fn default()->Self {
        Self { mode:None, match_remote_display:true, match_remote_window:false, display_density:0, clipboard_flags:0,
            clipboard_files_on_paste:false, watch:false, stats:true, layout:1, sound:true, sound_both:false,
            zoom:true, arrow:true, privacy_screen:false, lock_on_disconnect:false,
            color:Default::default(),mouse:Default::default(),gain:None }
    }
}


#[test]
fn display_density_keeps_native_pixels() {
    assert_eq!(display_density_target([1206,2622,300],125),[1206,2622,125]);
    assert_eq!(display_density_target([2622,1206,200],0),[2622,1206,200]);
    assert_eq!(display_density_target([2622,1206,200],99),[2622,1206,200]);
}
pub const DISPLAY_DENSITIES: [u16; 8] = [0,100,125,150,175,200,250,300];
pub fn display_density_percent(setting:u16,native:u32)->u32 {
    if setting != 0 && DISPLAY_DENSITIES.contains(&setting) { u32::from(setting) }
    else { native.clamp(100,500) }
}
pub fn display_density_target(mut target:[u32;3],setting:u16)->[u32;3]{
    target[2]=display_density_percent(setting,target[2]);
    target
}
pub fn display_density_label(setting:u16)->String {
    if setting==0 { "自动".into() } else { format!("{setting}%") }
}

macro_rules! profile_overrides {
    ($($field:ident: $ty:ty),+ $(,)?) => {
        #[derive(Clone, Default, Serialize, Deserialize)]
        #[serde(default)]
        pub struct ProfileOverrides {
            #[serde(skip_serializing_if = "VideoOverrides::is_empty")]
            video: VideoOverrides,
            #[serde(skip_serializing_if = "Option::is_none")]
            gain: Option<f32>,
            $(#[serde(skip_serializing_if = "Option::is_none")] $field: Option<$ty>,)+
        }

        impl Profile {
            // Merge only controls the user actually changed. Do not copy the
            // session's forced read-only/app/permission state into its profile.
            pub fn apply_session_delta(&mut self, before: Profile, after: Profile) {
                $(if before.$field != after.$field { self.$field = after.$field; })+
                if before.gain.unwrap_or(1.) != after.gain.unwrap_or(1.) { self.gain = after.gain; }
            }
        }
        impl ProfileOverrides {
            fn apply(&self, mut base: Profile) -> Profile {
                $(if let Some(value) = self.$field { base.$field = value; })+
                if let Some(gain) = self.gain {
                    base.gain = (gain != 1.).then_some(gain);
                }
                base
            }

            fn record(&mut self, before: Profile, after: Profile) -> bool {
                let mut changed = false;
                $(if before.$field != after.$field {
                    self.$field = Some(after.$field);
                    changed = true;
                })+
                if before.gain.unwrap_or(1.) != after.gain.unwrap_or(1.) {
                    self.gain = Some(after.gain.unwrap_or(1.));
                    changed = true;
                }
                changed
            }
        }
    };
}

profile_overrides! {
    match_remote_display: bool,
    match_remote_window: bool,
    display_density: u16,
    clipboard_flags: u8,
    clipboard_files_on_paste: bool,
    watch: bool,
    stats: bool,
    layout: u8,
    sound: bool,
    sound_both: bool,
    zoom: bool,
    arrow: bool,
    privacy_screen: bool,
    lock_on_disconnect: bool,
    color: tools::ColorMode,
    mouse: ui::MousePolicy,
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct VideoOverrides {
    // Preset and its aspect-fit metadata describe a single setting.
    #[serde(skip_serializing_if = "Option::is_none")]
    resolution: Option<(u8, Option<video::Fit>)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fps: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rate: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hevc: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target_cursor: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    native_gpu_policy: Option<video::NativeGpuPolicy>,
}

impl VideoOverrides {
    fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    fn apply(&self, mut mode: video::Settings) -> video::Settings {
        if let Some((size, fit)) = self.resolution {
            let candidate = video::Settings { size, fit, ..mode };
            if candidate.checked().is_ok() {
                mode = candidate;
            }
        }
        if let Some(fps) = self.fps.filter(|fps| video::FPS.contains(fps)) {
            mode.fps = fps;
        }
        if let Some(rate) = self.rate.filter(|rate| (1..=150).contains(rate)) {
            mode.rate = rate;
        }
        mode.hevc = self.hevc.unwrap_or(mode.hevc);
        mode.target_cursor = self.target_cursor.unwrap_or(mode.target_cursor);
        let policy = self.native_gpu_policy.unwrap_or(mode.controller_gpu_policy());
        mode.with_gpu_policy(policy)
    }

    fn record(&mut self, before: video::Settings, after: video::Settings) -> bool {
        let mut changed = false;
        if (before.size, before.fit) != (after.size, after.fit) {
            self.resolution = Some((after.size, after.fit));
            changed = true;
        }
        macro_rules! record {
            ($($field:ident),+) => {
                $(if before.$field != after.$field {
                    self.$field = Some(after.$field);
                    changed = true;
                })+
            };
        }
        record!(fps, rate, hevc, target_cursor);
        if before.controller_gpu_policy() != after.controller_gpu_policy() {
            self.native_gpu_policy = Some(after.controller_gpu_policy());
            changed = true;
        }
        changed
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RouteChoice {
    #[default]
    Auto,
    Direct,
    Relay,
}
impl RouteChoice {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Direct, Self::Relay];
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "自动选择",
            Self::Direct => "仅 LAN/P2P",
            Self::Relay => "仅 Relay",
        }
    }
    pub fn wire(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Direct => "direct",
            Self::Relay => "relay",
        }
    }
}
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Store {
    // Invert the persisted flag so existing installations remain borderless.
    pub framed_remote_windows: bool,
    pub defaults: Profile,
    #[serde(rename = "device_overrides")]
    pub devices: HashMap<String, ProfileOverrides>,
    pub routes: HashMap<String, RouteChoice>,
    pub default_route: RouteChoice,
}
impl Store {
    pub fn load() -> Self {
        std::fs::read(identity::home().join("connections.json"))
            .ok()
            .and_then(|bytes| Self::from_json(&bytes).ok())
            .unwrap_or_default()
    }

    fn from_json(bytes: &[u8]) -> serde_json::Result<Self> {
        #[derive(Deserialize)]
        struct LegacyDevices {
            #[serde(default)]
            devices: HashMap<String, Profile>,
        }

        let mut store: Self = serde_json::from_slice(bytes)?;
        let legacy: LegacyDevices = serde_json::from_slice(bytes)?;
        normalize_profile(&mut store.defaults);
        let base = store.default_profile();
        for (id, mut old) in legacy.devices {
            if store.devices.contains_key(&id) {
                continue;
            }
            normalize_profile(&mut old);
            let edits = old
                .mode
                .zip(base.mode)
                .map(|(after, before)| (connection_preset(before), connection_preset(after)));
            store.record(&id, base, old, edits);
            if let Some(mode) = old.mode.filter(|_| base.mode.is_none()) {
                // With no remembered automatic baseline, preserve legacy video values.
                let mode = connection_preset(mode);
                store.devices.entry(id).or_default().video = VideoOverrides {
                    resolution: Some((mode.size, mode.fit)),
                    fps: Some(mode.fps),
                    rate: Some(mode.rate),
                    hevc: Some(mode.hevc),
                    target_cursor: Some(mode.target_cursor),
                    native_gpu_policy: mode.native_gpu_policy.or(mode.native_gpu.then_some(video::NativeGpuPolicy::Experimental)),
                };
            }
        }
        for overrides in store.devices.values_mut() {
            if overrides.clipboard_flags.is_some() || overrides.clipboard_files_on_paste.is_some() {
                let enabled = opted_in(
                    overrides.clipboard_flags.unwrap_or_default(),
                    overrides.clipboard_files_on_paste.unwrap_or_default(),
                );
                overrides.clipboard_flags = Some(if enabled { clipboard::TEXT } else { 0 });
                overrides.clipboard_files_on_paste = Some(enabled);
            }
            overrides.gain = overrides.gain.filter(|g| (0.25..=4.).contains(g));
        }
        Ok(store)
    }

    pub fn route(&self, id: &str) -> RouteChoice {
        self.routes.get(id).copied().unwrap_or(self.default_route)
    }

    fn default_profile(&self) -> Profile {
        Profile {
            clipboard_flags: 0,
            clipboard_files_on_paste: false,
            ..self.defaults
        }
    }

    pub fn profile(&self, id: &str) -> Profile {
        let base = self.default_profile();
        self.devices.get(id).map_or(base, |edits| edits.apply(base))
    }

    pub fn automatic_resolution(&self, id: &str) -> bool {
        self.defaults.mode.is_none() && self.devices.get(id).is_none_or(|edits| edits.video.resolution.is_none())
    }

    pub fn video_mode(&self, id: &str, relay: bool) -> video::Settings {
        let mode = connection_preset(self.defaults.mode.unwrap_or_else(|| {
            if relay {
                video::Settings::relay()
            } else {
                video::Settings::default()
            }
        }));
        let mode = mode.with_gpu_policy(mode.controller_gpu_policy());
        self.devices
            .get(id)
            .map_or(mode, |edits| edits.video.apply(mode))
    }

    pub fn record(
        &mut self,
        id: &str,
        before: Profile,
        after: Profile,
        video: Option<(video::Settings, video::Settings)>,
    ) -> bool {
        use std::collections::hash_map::Entry;
        let update = |edits: &mut ProfileOverrides| {
            let profile = edits.record(before, after);
            let video = video.is_some_and(|(before, after)| edits.video.record(before, after));
            profile || video
        };
        match self.devices.entry(id.into()) {
            Entry::Occupied(mut entry) => update(entry.get_mut()),
            Entry::Vacant(entry) => {
                let mut edits = ProfileOverrides::default();
                if !update(&mut edits) {
                    return false;
                }
                entry.insert(edits);
                true
            }
        }
    }
}

fn opted_in(flags: u8, files: bool) -> bool {
    flags & (clipboard::TEXT | clipboard::IMAGE) != 0 || files
}

fn normalize_profile(p: &mut Profile) {
    if p.layout > 2 { p.layout = 1; }
    p.mode = p
        .mode
        .map(|m| m.with_monitor(None))
        .filter(|m| m.checked().is_ok());
    // Preserve per-device opt-in, including the legacy text-only preference.
    p.clipboard_flags = if opted_in(p.clipboard_flags, p.clipboard_files_on_paste) {
        clipboard::TEXT
    } else {
        0
    };
    p.clipboard_files_on_paste = p.clipboard_flags != 0;
    p.gain = p.gain.filter(|g| (0.25..=4.).contains(g));
}

fn connection_preset(mode: video::Settings) -> video::Settings {
    if mode.fit.is_none() && mode.size <= 11 {
        mode.preset(mode.size)
    } else {
        mode
    }
}

impl Model {
    pub fn save_preferences(&mut self) {
        // A queued signal already covers the latest values in the model.
        if let Some(tx) = &self.preference_writer
            && let Err(std::sync::mpsc::TrySendError::Disconnected(_)) = tx.try_send(())
        {
            self.failure = Some("连接设置保存失败，请重新启动客户端".into());
        }
    }
}

pub fn start_writer(state: &Shared) -> Result<std::thread::JoinHandle<()>> {
    spawn_writer(state, |snapshot| save("connections.json", snapshot))
}

fn spawn_writer(state: &Shared, write: impl Fn(&Store) -> Result<()> + Send + 'static)
    -> Result<std::thread::JoinHandle<()>>
{
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let model = state.clone();
    let worker = std::thread::Builder::new().name("connection-settings".into()).spawn(move || {
        while rx.recv().is_ok() {
            // Disconnect on shutdown ends the debounce immediately and flushes the last snapshot.
            while rx.recv_timeout(std::time::Duration::from_millis(300)).is_ok() {}
            let snapshot = model.lock().unwrap().preferences.clone();
            if let Err(e) = write(&snapshot) {
                model.lock().unwrap().failure = Some(format!("连接设置保存失败 · {e}"));
            }
        }
    })?;
    state.lock().unwrap().preference_writer = Some(tx);
    Ok(worker)
}

#[test]
fn settings_coalesce_and_flush_on_shutdown() {
    let model = Shared::default();
    let (tx, rx) = std::sync::mpsc::channel();
    let worker = spawn_writer(&model, move |s| { tx.send(s.defaults.gain)?; Ok(()) }).unwrap();
    {
        let mut state = model.lock().unwrap();
        for i in 1..=20 {
            state.preferences.defaults.gain = Some(i as f32 / 10.);
            state.save_preferences();
        }
        state.preference_writer.take();
    }
    worker.join().unwrap();
    assert_eq!(rx.iter().collect::<Vec<_>>(), vec![Some(2.)]);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reload(store: &Store) -> Store {
        Store::from_json(&serde_json::to_vec(store).unwrap()).unwrap()
    }

    #[test]
    fn native_remote_window_chrome_preference_persists() {
        assert!(!Store::default().framed_remote_windows);
        assert!(!Store::from_json(b"{}").unwrap().framed_remote_windows);
        let mut store = Store::default();
        store.framed_remote_windows = true;
        assert!(reload(&store).framed_remote_windows);
        store.framed_remote_windows = false;
        assert!(!reload(&store).framed_remote_windows);
    }

    #[test]
    fn device_changes_only_override_modified_fields() {
        let mut store = Store::default();
        let before = store.profile("a");
        assert!(!store.record("a", before, before, None));
        let watched = Profile {
            watch: true,
            ..before
        };
        assert!(store.record("a", before, watched, None));
        assert!(store.record(
            "a",
            watched,
            Profile {
                clipboard_flags: clipboard::TEXT,
                ..watched
            },
            None
        ));
        store.defaults.sound = true;
        store.defaults.zoom = true;
        store.defaults.clipboard_flags = clipboard::TEXT;
        let mut store = reload(&store);
        let a = store.profile("a");
        assert!(a.watch && a.sound && a.zoom);
        assert_eq!(a.clipboard_flags, clipboard::TEXT);
        let b = store.profile("b");
        assert!(!b.watch && b.sound && b.zoom);
        assert_eq!(b.clipboard_flags, 0);

        assert!(store.record("a", a, Profile { sound: false, ..a }, None));
        assert!(!reload(&store).profile("a").sound);
        store.devices.remove("a");
        assert!(store.profile("a").sound);
        assert!(!store.profile("a").watch);
    }

    #[test]
    fn session_delta_remembers_only_explicit_changes_for_the_selected_device() {
        let mut store=Store::default();
        let original=store.profile("mac");
        let before=Profile { watch:true, ..original }; // forced live state, not a user setting
        let after=Profile { sound:false, stats:false, privacy_screen:true, layout:2, ..before };
        let mut local=original;
        local.apply_session_delta(before,after);
        assert!(!local.watch && !local.sound && !local.stats && local.privacy_screen);
        assert_eq!(local.layout,2);
        let mode=store.video_mode("mac",false);
        let changed=video::Settings {rate:7,..mode};
        assert!(store.record("mac",before,after,Some((mode,changed))));
        let restored=reload(&store);
        assert_eq!(restored.profile("mac").layout,2);
        assert!(restored.profile("mac").privacy_screen && !restored.profile("mac").watch);
        assert_eq!(restored.video_mode("mac",false).rate,7);
        assert!(restored.profile("other").sound && !restored.profile("other").privacy_screen);
        assert_eq!(restored.profile("other").layout,1);
        assert_eq!(Store::from_json(b"{}").unwrap().profile("mac").layout,1);
    }

    #[test]
    fn migrate_clipboard_single_switch_preserves_device_consent() {
        let bytes = serde_json::to_vec(&serde_json::json!({
            "defaults": { "clipboard_flags": clipboard::TEXT },
            "device_overrides": {
                "text_only": { "clipboard_flags": clipboard::TEXT },
                "explicit_off": { "clipboard_flags": 0, "clipboard_files_on_paste": false },
                "legacy_files": { "clipboard_files_on_paste": true },
                "unconfigured": { "watch": true }
            },
            "devices": {
                "snapshot": { "clipboard_flags": clipboard::TEXT }
            }
        }))
        .unwrap();
        let store = reload(&Store::from_json(&bytes).unwrap());
        for id in ["text_only", "legacy_files", "snapshot"] {
            let profile = store.profile(id);
            assert_eq!(profile.clipboard_flags, clipboard::TEXT, "{id}");
            assert!(profile.clipboard_files_on_paste, "{id}");
        }
        for id in ["explicit_off", "unconfigured", "new_device"] {
            let profile = store.profile(id);
            assert_eq!(profile.clipboard_flags, 0, "{id}");
            assert!(!profile.clipboard_files_on_paste, "{id}");
        }
    }

    #[test]
    fn video_fields_follow_manual_and_adaptive_defaults_independently() {
        let mut store = Store::default();
        let profile = store.profile("a");
        let mode = store.video_mode("a", false);
        assert!(store.automatic_resolution("a"));
        let resolution = mode.preset(2);
        assert!(store.record("a", profile, profile, Some((mode, resolution))));
        assert!(!reload(&store).automatic_resolution("a"));
        assert!(store.automatic_resolution("b"));
        let relay = reload(&store).video_mode("a", true);
        assert_eq!(relay.fps, video::Settings::relay().fps);
        assert_eq!(relay.rate, video::Settings::relay().rate);
        assert_eq!(relay.size, resolution.size);

        store.defaults.mode = Some(video::Settings {
            fps: 30,
            rate: 5,
            hevc: true,
            ..mode
        });
        assert!(!store.automatic_resolution("b"));
        let a = reload(&store).video_mode("a", false);
        assert_eq!((a.size, a.fps, a.rate, a.hevc), (2, 30, 5, true));
        assert!(!store.record(
            "b",
            profile,
            profile,
            Some((mode, mode.with_monitor(Some([1, 1, 100]))))
        ));
        assert!(store.record(
            "a",
            profile,
            profile,
            Some((a, video::Settings { hevc: false, ..a }))
        ));
        assert!(!reload(&store).video_mode("a", false).hevc);
    }

    #[test]
    fn gpu_policy_default_and_explicit_off_survive_reload() {
        use video::NativeGpuPolicy::*;
        let mut store = Store::default();
        let profile = store.profile("intel");
        let mode = store.video_mode("intel", false);
        assert_eq!(mode.gpu_policy(), AutoIntel);
        assert!(store.record("intel", profile, profile, Some((mode, mode.with_gpu_policy(Compatible)))));
        let reloaded = reload(&store);
        assert_eq!(reloaded.video_mode("intel", false).gpu_policy(), Compatible);
        assert_eq!(reloaded.video_mode("other", false).gpu_policy(), AutoIntel);
        store.defaults.mode = Some(mode.with_gpu_policy(Experimental));
        assert_eq!(reload(&store).video_mode("intel", false).gpu_policy(), Compatible);
        assert_eq!(reload(&store).video_mode("other", false).gpu_policy(), Experimental);
    }

    #[test]
    fn migrate_legacy_snapshots_and_keep_route_overrides() {
        let quality = video::Settings::default().preset(5);
        let old = video::Settings { fps: 30, ..quality };
        let bytes = serde_json::to_vec(&serde_json::json!({
            "defaults": { "sound": true, "mode": quality },
            "devices": {
                "a": { "watch": true, "sound": true, "mode": old }
            },
            "routes": { "a": "Auto" },
            "default_route": "Relay"
        }))
        .unwrap();
        let mut store = Store::from_json(&bytes).unwrap();
        store.defaults.sound = false;
        store.defaults.mode = Some(video::Settings { rate: 8, ..quality });
        let store = reload(&store);
        assert!(store.profile("a").watch);
        assert!(!store.profile("a").sound);
        let a = store.video_mode("a", false);
        assert_eq!((a.fps, a.rate), (30, 8));
        assert_eq!(store.route("a"), RouteChoice::Auto);
        assert_eq!(store.route("b"), RouteChoice::Relay);
    }
}

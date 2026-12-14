use super::*;
use serde::{Deserialize, Serialize};

pub fn save(name: &str, value: &impl Serialize) -> Result<()> {
    let path = identity::home().join(name);
    let tmp = path.with_extension(format!("{}.tmp", token()));
    std::fs::write(&tmp, serde_json::to_vec(value)?)?;
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(tmp);
        return Err(e.into());
    }
    Ok(())
}

#[derive(Default, Copy, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    pub mode: Option<video::Settings>,
    pub fit_viewport: bool,
    pub watch: bool,
    pub stats: bool,
    pub sound: bool,
    pub zoom: bool,
    pub arrow: bool,
    pub color: tools::ColorMode,
    pub mouse: ui::MousePolicy,
    pub gain: Option<f32>,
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
            Self::Direct => "仅直连",
            Self::Relay => "仅中继",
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
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Store {
    pub defaults: Profile,
    pub devices: HashMap<String, Profile>,
    pub routes: HashMap<String, RouteChoice>,
}
impl Store {
    pub fn load() -> Self {
        let mut s: Self = std::fs::read(identity::home().join("connections.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        for p in s.devices.values_mut().chain([&mut s.defaults]) {
            p.mode = p.mode.filter(|m| m.checked().is_ok());
            p.gain = p.gain.filter(|g| (0.25..=4.).contains(g));
        }
        s
    }
    pub fn route(&self, id: &str) -> RouteChoice {
        self.routes.get(id).copied().unwrap_or_default()
    }
    pub fn profile(&self, id: &str) -> Profile {
        self.devices.get(id).copied().unwrap_or(self.defaults)
    }
}
impl Model {
    pub fn save_preferences(&mut self) {
        if let Err(e) = save("connections.json", &self.preferences) {
            self.failure = Some(format!("连接设置保存失败 · {e}"));
        }
    }
}

#[test]
fn devices_override_defaults_until_reset() {
    let mut store = Store::default();
    store.defaults.watch = true;
    store.routes.insert("a".into(), RouteChoice::Relay);
    let mut p = store.profile("a");
    p.mode = Some(video::Settings::relay());
    p.watch = false;
    store.devices.insert("a".into(), p);
    let mut restored: Store = serde_json::from_slice(&serde_json::to_vec(&store).unwrap()).unwrap();
    assert!(restored.profile("a") == p);
    assert!(restored.profile("b").watch);
    assert_eq!(restored.route("a"), RouteChoice::Relay);
    assert_eq!(restored.route("b"), RouteChoice::Auto);
    restored.devices.remove("a");
    assert!(restored.profile("a") == restored.defaults);
}

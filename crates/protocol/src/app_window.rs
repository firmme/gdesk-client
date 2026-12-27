use serde::{Deserialize, Serialize};

pub const VERSION: u8 = 1;
pub const MARKER: &str = "single-app";
pub const CATALOG_MARKER: &str = "single-app-catalog";
pub const MAX_WINDOWS: usize = 128;
pub const MAX_APPS: usize = 96;
pub const MAX_SCAN_APPS: usize = 1024;
pub const MAX_ICON_BYTES: usize = 2048;
pub const MAX_WINDOW_ART: usize = 8;
pub const MAX_PREVIEW_BYTES: usize = 48 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum CatalogRequest {
    Scan,
    Open { id: String },
}

/// Distinct markers prevent old hosts from falling back to desktop video or the window picker.
#[derive(Debug, Serialize, Deserialize)]
pub struct Hello<T> {
    pub size: String,
    pub single_app: u8,
    pub settings: T,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog: Option<CatalogRequest>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub window_art: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub full_catalog: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub focus_recovery: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub choose_on_open: bool,
    /// Usable controller area in logical units with optional pixel and density metrics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewport: Option<Viewport>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wait_for_unlock: bool,
    /// Viewer understands epoch-bound soft keyboard hints after a click.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keyboard_hints: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub input_focus_hints: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hot_switch: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<Selection>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Viewport {
    pub width: u16,
    pub height: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width_px: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height_px: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub density_dpi: Option<u16>,
}

impl Viewport {
    pub const fn logical(width: u16, height: u16) -> Self {
        Self { width, height, width_px: None, height_px: None, density_dpi: None }
    }

    pub fn physical(self) -> Option<[u32; 2]> {
        let [w, h] = [self.width_px?, self.height_px?].map(u32::from);
        (w <= 8192 && h <= 8192 && w >= 160 && h >= 120).then_some([w, h])
    }

    /// Fit the phone's aspect ratio within a real available work area.
    pub fn fit_window(self, limit: [u32; 2]) -> [u32; 2] {
        let [w, h] = self.physical().unwrap_or([self.width.into(), self.height.into()]);
        let [lw, lh] = limit;
        if w == 0 || h == 0 { return [0, 0]; }
        let (w, h, lw, lh) = (u64::from(w), u64::from(h), u64::from(lw), u64::from(lh));
        if lw * h <= lh * w {
            [lw as u32, ((lw * h + w / 2) / w) as u32]
        } else {
            [((lh * w + h / 2) / h) as u32, lh as u32]
        }
    }

    pub fn valid(&self) -> bool {
        (160..=2048).contains(&self.width) && (120..=2048).contains(&self.height)
            && match (self.width_px, self.height_px, self.density_dpi) {
                (None, None, None) => true,
                (Some(_), Some(_), Some(dpi @ 72..=960)) => {
                    self.physical().is_some_and(|[w, h]| {
                        let dpi = u32::from(dpi);
                        // Allow for rounding and legacy logical-size clamping.
                        let logical = |px: u32, min: u32| ((px * 160 + dpi / 2) / dpi).clamp(min, 2048);
                        logical(w, 160).abs_diff(u32::from(self.width)) <= 2
                            && logical(h, 120).abs_diff(u32::from(self.height)) <= 2
                    })
                }
                _ => false,
            }
    }
}

impl<T> Hello<T> {
    pub fn new(settings: T) -> Self {
        Self {
            size: MARKER.into(),
            single_app: VERSION,
            settings,
            catalog: None,
            window_art: false,
            full_catalog: false,
            focus_recovery: false,
            choose_on_open: false,
            viewport: None,
            wait_for_unlock: false,
            keyboard_hints: false,
            input_focus_hints: false,
            hot_switch: false,
            selection: None,
        }
    }

    pub fn scan(settings: T) -> Self {
        Self {
            size: CATALOG_MARKER.into(),
            catalog: Some(CatalogRequest::Scan),
            ..Self::new(settings)
        }
    }

    pub fn open(settings: T, id: String) -> Self {
        Self {
            size: CATALOG_MARKER.into(),
            catalog: Some(CatalogRequest::Open { id }),
            ..Self::new(settings)
        }
    }

    pub fn supported(&self) -> bool {
        self.single_app == VERSION
            && match &self.catalog {
                None => self.size == MARKER,
                Some(_) => self.size == CATALOG_MARKER,
            }
    }
}

/// The single-app stream remains scoped unless the viewer explicitly requests
/// a temporary desktop. Polling also keeps an idle QUIC connection alive.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UnlockChoice {
    Wait,
    RemoteDesktop,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnlockStatus {
    pub awaiting_unlock: bool,
}

pub fn valid_catalog_id(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogApp {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_png: Option<String>,
}

impl CatalogApp {
    /// Drop malformed icons before decoding, also bound icon dimensions at the decode site.
    pub fn validate(&self) -> bool {
        valid_catalog_id(&self.id)
            && !self.name.trim().is_empty()
            && self.name.chars().count() <= 128
            && !self.name.chars().any(char::is_control)
            && self.icon_png.as_ref().is_none_or(|icon| {
                icon.len() <= MAX_ICON_BYTES * 2
                    && icon.len().is_multiple_of(2)
                    && icon.starts_with("89504e470d0a1a0a")
                    && icon.bytes().all(|c| c.is_ascii_hexdigit())
            })
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Catalog {
    pub single_app: u8,
    pub apps: Vec<CatalogApp>,
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopState {
    Ready,
    Locked,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct CatalogError {
    pub error: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_state: Option<DesktopState>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppWindow {
    pub id: u64,
    pub pid: u32,
    pub title: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Offer {
    pub single_app: u8,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub async_art: bool,
    pub windows: Vec<AppWindow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub art: Vec<WindowArt>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WindowArt {
    pub id: u64,
    pub pid: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_png: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_png: Option<String>,
}

impl WindowArt {
    pub fn sanitize(&mut self) {
        fn png(value: &mut Option<String>, limit: usize) {
            if value.as_ref().is_some_and(|s| {
                s.len() > limit * 2 || !s.len().is_multiple_of(2)
                    || !s.starts_with("89504e470d0a1a0a") || !s.bytes().all(|b| b.is_ascii_hexdigit())
            }) { *value = None; }
        }
        png(&mut self.icon_png, MAX_ICON_BYTES);
        png(&mut self.preview_png, MAX_PREVIEW_BYTES);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Selection {
    pub id: u64,
    pub pid: u32,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Ready {
    pub single_app: u8,
    pub title: String,
    pub interactive: bool,
    #[serde(default)]
    pub text_input: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub focus_recovery: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub viewport_updates: bool,
    #[serde(default)]
    pub live_mode: bool,
    #[serde(default)]
    pub audio_playback: bool,
    /// The selected document was placed on an extended virtual display.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub virtual_display: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hot_switch: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub catalog_switch: bool,
}

pub fn valid_app_text(text: &str) -> bool {
    !text.is_empty() && text.len() <= 1024 && text.encode_utf16().count() <= 256
        && !text.chars().any(char::is_control)
}

/// A fresh picker stream publishes window metadata before any previews.
#[derive(Debug, Serialize, Deserialize)]
pub enum PickerUpdate {
    Catalog(Vec<CatalogApp>),
    Windows(Vec<AppWindow>),
    Art(Vec<WindowArt>),
    Unavailable,
}

impl Offer {
    pub fn merge_art(&mut self, updates: Vec<WindowArt>) {
        for mut item in updates.into_iter().take(MAX_WINDOW_ART) {
            if self.accepts(Selection { id: item.id, pid: item.pid }) {
                item.sanitize();
                self.art.retain(|a| (a.id, a.pid) != (item.id, item.pid));
                self.art.push(item);
            }
        }
    }

    pub fn accepts(&self, selection: Selection) -> bool {
        self.single_app == VERSION
            && self
                .windows
                .iter()
                .any(|w| w.id == selection.id && w.pid == selection.pid)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn desktop_state_errors_are_backward_compatible() {
        let legacy: CatalogError = serde_json::from_str(r#"{"error":"unavailable"}"#).unwrap();
        assert_eq!(legacy.desktop_state, None);
        let locked: CatalogError =
            serde_json::from_str(r#"{"error":"locked","desktop_state":"locked"}"#).unwrap();
        assert_eq!(locked.desktop_state, Some(DesktopState::Locked));
        let future: CatalogError =
            serde_json::from_str(r#"{"error":"busy","desktop_state":"new_state"}"#).unwrap();
        assert_eq!(future.desktop_state, Some(DesktopState::Unknown));
        assert_eq!(serde_json::to_value(legacy).unwrap(), serde_json::json!({"error":"unavailable"}));
    }

    use super::*;

    #[test]
    fn catalog_marker_is_incompatible_with_old_single_app_requests() {
        let request = Hello::open(0, "a".repeat(64));
        let json = serde_json::to_value(&request).unwrap();
        assert_eq!(json["size"], CATALOG_MARKER);
        assert_eq!(json["catalog"]["action"], "open");
        let old_request: Hello<i32> = serde_json::from_value(serde_json::json!({
            "size": MARKER, "single_app": VERSION, "settings": 0
        }))
        .unwrap();
        assert!(old_request.supported());
        assert!(!old_request.keyboard_hints);
        assert!(serde_json::to_value(&old_request).unwrap().get("keyboard_hints").is_none());
        assert!(old_request.catalog.is_none());
        let mut mixed = request;
        mixed.size = MARKER.into();
        assert!(!mixed.supported());
    }

    #[test]
    fn viewport_preserves_legacy_shape_and_validates_phone_metrics() {
        let legacy = Viewport::logical(360, 740);
        let value = serde_json::json!({"width": 360, "height": 740});
        assert_eq!(serde_json::from_value::<Viewport>(value.clone()).unwrap(), legacy);
        assert_eq!(serde_json::to_value(legacy).unwrap(), value);
        let phone = Viewport { width_px: Some(1080), height_px: Some(2220),
            density_dpi: Some(480), ..legacy };
        assert!(phone.valid());
        assert_eq!(phone.physical(), Some([1080, 2220]));
        assert!(!Viewport { density_dpi: Some(0), ..phone }.valid());
        assert!(!Viewport { height_px: Some(9000), ..phone }.valid());
        assert!(!Viewport { width_px: None, ..phone }.valid());
        assert!(!Viewport { width_px: Some(2000), ..phone }.valid());
    }

    #[test]
    fn picker_art_is_optional_and_bounded() {
        let offer: Offer = serde_json::from_value(serde_json::json!({
            "single_app": VERSION, "windows": []
        })).unwrap();
        assert!(offer.art.is_empty());
        assert!(serde_json::to_value(offer).unwrap().get("art").is_none());
        let mut art = WindowArt {
            id: 1, pid: 9,
            icon_png: Some("89504e470d0a1a0a".into()),
            preview_png: Some(format!("89504e470d0a1a0a{}", "00".repeat(MAX_PREVIEW_BYTES))),
        };
        art.sanitize();
        assert!(art.icon_png.is_some());
        assert!(art.preview_png.is_none());
        let mut request = Hello::scan(0);
        assert!(serde_json::to_value(&request).unwrap().get("full_catalog").is_none());
        request.full_catalog = true;
        assert_eq!(serde_json::to_value(&request).unwrap()["full_catalog"], true);
    }

    #[test]
    fn catalog_validates_opaque_ids_and_bounds_icons() {
        let png = "89504e470d0a1a0a";
        let mut app = CatalogApp {
            id: "0".repeat(64),
            name: "Notepad".into(),
            icon_png: Some(format!("{png}{}", "11".repeat(MAX_ICON_BYTES - 8))),
        };
        assert!(app.validate());
        app.icon_png = Some("11".repeat(16));
        assert!(!app.validate());
        app.icon_png = Some(format!("{png}{}", "11".repeat(MAX_ICON_BYTES - 7)));
        assert!(!app.validate());
        app.icon_png = None;
        app.id = r"C:\App.exe".into();
        assert!(!app.validate());
    }
}

#[test]
fn phone_window_keeps_physical_aspect_when_the_driver_has_no_exact_mode() {
    let portrait = Viewport { width: 360, height: 760, width_px: Some(1080),
        height_px: Some(2280), density_dpi: Some(480) };
    assert_eq!(portrait.fit_window([1080, 1920]), [909, 1920]);
    let landscape = Viewport { width: portrait.height, height: portrait.width,
        width_px: portrait.height_px, height_px: portrait.width_px, ..portrait };
    assert_eq!(landscape.fit_window([1920, 1080]), [1920, 909]);
    assert_eq!(portrait.fit_window([1080, 2280]), [1080, 2280]);
}

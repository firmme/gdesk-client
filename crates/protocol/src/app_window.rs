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

#[derive(Debug, Serialize, Deserialize)]
pub struct CatalogError {
    pub error: String,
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
}

pub fn valid_app_text(text: &str) -> bool {
    !text.is_empty() && text.len() <= 1024 && text.encode_utf16().count() <= 256
        && !text.chars().any(char::is_control)
}

impl Offer {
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
        assert!(old_request.catalog.is_none());
        let mut mixed = request;
        mixed.size = MARKER.into();
        assert!(!mixed.supported());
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
        let mut app = CatalogApp {
            id: "0".repeat(64),
            name: "Notepad".into(),
            icon_png: Some("11".repeat(MAX_ICON_BYTES)),
        };
        assert!(app.validate());
        app.icon_png = Some("11".repeat(MAX_ICON_BYTES + 1));
        assert!(!app.validate());
        app.icon_png = None;
        app.id = r"C:\App.exe".into();
        assert!(!app.validate());
    }
}

use serde::{Deserialize, Serialize};

pub const VERSION: u8 = 1;
pub const MARKER: &str = "single-app";
pub const CATALOG_MARKER: &str = "single-app-catalog";
pub const MAX_WINDOWS: usize = 128;
pub const MAX_APPS: usize = 96;
pub const MAX_ICON_BYTES: usize = 2048;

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
}

impl<T> Hello<T> {
    pub fn new(settings: T) -> Self {
        Self {
            size: MARKER.into(),
            single_app: VERSION,
            settings,
            catalog: None,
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

#[derive(Debug, Serialize, Deserialize)]
pub struct Offer {
    pub single_app: u8,
    pub windows: Vec<AppWindow>,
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

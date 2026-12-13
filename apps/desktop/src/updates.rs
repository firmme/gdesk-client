use super::*;
use semver::Version;
use serde::Deserialize;

pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
const API: &str = "https://api.github.com/repos/firmme/gdesk-client/releases/latest";
const DOWNLOAD: &str = "https://github.com/firmme/gdesk-client/releases/download";
const ASSET: &str = if cfg!(windows) {
    "GDesk-Windows-x64.zip"
} else if cfg!(target_arch = "aarch64") {
    "GDesk-macOS-arm64.zip"
} else {
    "GDesk-macOS-x64.zip"
};

#[derive(Default)]
pub struct Updates {
    pub disabled: bool,
    pub checking: bool,
    pub status: String,
    pub available: Option<(String, String)>,
    pub prompt: bool,
}
#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}
#[derive(Deserialize)]
struct Asset {
    name: String,
}
fn select(r: Release) -> Result<Option<(String, String)>> {
    let v = Version::parse(r.tag_name.trim_start_matches('v'))?;
    if r.draft || r.prerelease || !v.pre.is_empty() || v <= Version::parse(CURRENT)? {
        return Ok(None);
    }
    anyhow::ensure!(
        r.tag_name == format!("v{v}") && r.assets.iter().any(|a| a.name == ASSET),
        "当前平台安装包尚未发布"
    );
    Ok(Some((v.to_string(), format!("{DOWNLOAD}/v{v}/{ASSET}"))))
}
async fn latest() -> Result<Option<(String, String)>> {
    let response = reqwest::Client::builder()
        .user_agent(concat!("GDesk/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(12))
        .build()?
        .get(API)
        .send()
        .await?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        anyhow::bail!("尚无公开正式版")
    }
    select(response.error_for_status()?.json().await?)
}
pub fn check(state: &Shared) {
    {
        let mut m = state.lock().unwrap();
        if m.updates.checking {
            return;
        }
        m.updates.checking = true;
        m.updates.status = "正在检查…".into();
    }
    let state = state.clone();
    tokio::spawn(async move {
        let result = latest().await;
        let mut m = state.lock().unwrap();
        let u = &mut m.updates;
        u.checking = false;
        u.available = None;
        u.prompt = false;
        match result {
            Ok(Some((version, url))) => {
                u.status = format!("发现新版本 v{version}");
                u.available = Some((version, url));
                u.prompt = true;
            }
            Ok(None) => u.status = "已是最新版本".into(),
            Err(e) => u.status = format!("检查更新失败 · {e}"),
        }
    });
}
#[test]
fn release_selection() {
    let make = |v: &str, name: &str| Release {
        tag_name: v.into(),
        draft: false,
        prerelease: false,
        assets: vec![Asset { name: name.into() }],
    };
    assert!(select(make("v0.3.0", ASSET)).unwrap().is_none());
    assert!(select(make("v9.0.0-rc.1", ASSET)).unwrap().is_none());
    assert!(select(make("v9.0.0", "other")).is_err());
    assert!(select(make("v9.0.0", "GDesk-Windows-x64.exe")).is_err());
    assert!(
        select(make("v9.0.0", ASSET))
            .unwrap()
            .unwrap()
            .1
            .ends_with(ASSET)
    );
}

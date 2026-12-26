use super::*;
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

mod install;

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
const MAX_PACKAGE: u64 = 128 * 1024 * 1024;
const ROUTE_FILE: &str = "update-route.json";
const SOURCE_FILE: &str = "update-source.json";
const MIRROR_HOST: &str = "github.212900.xyz";
const MIRROR_API: &str = "https://github.212900.xyz/repos/firmme/gdesk-client/releases/latest";
const MIRROR_DOWNLOAD: &str = "https://github.212900.xyz/firmme/gdesk-client/releases/download";

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    #[default]
    GitHub,
    Cloudflare,
}
impl Source {
    pub fn load() -> Self {
        let value = std::fs::read(identity::home().join(SOURCE_FILE)).ok();
        Self::parse(value.as_deref())
    }
    fn parse(value: Option<&[u8]>) -> Self { value.and_then(|b| serde_json::from_slice(b).ok()).unwrap_or_default() }
    pub fn save(self) -> Result<()> { preferences::save(SOURCE_FILE, &self) }
    fn api(self) -> &'static str { match self { Self::GitHub => API, Self::Cloudflare => MIRROR_API } }
    fn download(self) -> &'static str { match self { Self::GitHub => DOWNLOAD, Self::Cloudflare => MIRROR_DOWNLOAD } }
    fn allows_redirect(self, url: &reqwest::Url) -> bool {
        url.scheme() == "https" && url.username().is_empty() && url.password().is_none()
            && url.port().is_none_or(|p| p == 443) && match self {
                Self::Cloudflare => url.host_str() == Some(MIRROR_HOST),
                Self::GitHub => matches!(url.host_str(), Some("github.com" | "api.github.com" | "release-assets.githubusercontent.com" | "objects.githubusercontent.com")),
            }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Route {
    #[default]
    Direct,
    SystemProxy,
}

impl Route {
    pub fn load() -> Self {
        let value = std::fs::read(identity::home().join(ROUTE_FILE)).ok();
        Self::parse(value.as_deref())
    }

    fn parse(value: Option<&[u8]>) -> Self {
        value
            .and_then(|bytes| serde_json::from_slice(bytes).ok())
            .unwrap_or_default()
    }

    pub fn save(self) -> Result<()> {
        preferences::save(ROUTE_FILE, &self)
    }
}

#[derive(Default)]
pub struct Updates {
    pub disabled: bool,
    pub route: Route,
    pub source: Source,
    pub checking: bool,
    pub installing: bool,
    pub restart: bool,
    pub status: String,
    pub available: Option<Available>,
    pub prompt: bool,
}

#[derive(Clone)]
pub struct Available {
    version: Version,
    url: String,
    size: u64,
    digest: [u8; 32],
    source: Source,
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
    size: u64,
    digest: Option<String>,
}
fn select(r: Release, source: Source) -> Result<Option<Available>> {
    let v = Version::parse(r.tag_name.trim_start_matches('v'))?;
    if r.draft || r.prerelease || !v.pre.is_empty() || v <= Version::parse(CURRENT)? {
        return Ok(None);
    }
    anyhow::ensure!(r.tag_name == format!("v{v}"), "无效的发布版本");
    let mut matches = r.assets.into_iter().filter(|a| a.name == ASSET);
    let a = matches
        .next()
        .ok_or_else(|| anyhow::anyhow!("当前平台安装包尚未发布"))?;
    anyhow::ensure!(
        matches.next().is_none() && a.size > 0 && a.size <= MAX_PACKAGE,
        "安装包信息无效"
    );
    let mut digest = [0; 32];
    hex::decode_to_slice(
        a.digest
            .as_deref()
            .and_then(|d| d.strip_prefix("sha256:"))
            .ok_or_else(|| anyhow::anyhow!("发布未提供 SHA-256 校验值"))?,
        &mut digest,
    )?;
    let url = format!("{}/v{v}/{ASSET}", source.download());
    Ok(Some(Available {
        version: v,
        url,
        size: a.size,
        digest,
        source,
    }))
}
fn client(route: Route, source: Source) -> Result<reqwest::Client> {
    let builder = reqwest::Client::builder();
    let builder = match route {
        Route::Direct => builder.no_proxy(),
        Route::SystemProxy => builder,
    };
    Ok(builder
        .user_agent(concat!("GDesk/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(12))
        .timeout(Duration::from_secs(180))
        .redirect(reqwest::redirect::Policy::custom(move |a| {
            if a.previous().len() <= 5 && source.allows_redirect(a.url()) {
                a.follow()
            } else {
                a.error("拒绝非当前更新渠道的地址")
            }
        }))
        .build()?)
}
async fn latest(route: Route, source: Source) -> Result<Option<Available>> {
    let mut response = client(route, source)?
        .get(source.api())
        .timeout(Duration::from_secs(15))
        .send()
        .await?
        .error_for_status()?;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        anyhow::ensure!(body.len() + chunk.len() <= 2 * 1024 * 1024, "发布数据过大");
        body.extend_from_slice(&chunk);
    }
    select(serde_json::from_slice(&body)?, source)
}
pub fn check(state: &Shared) {
    let (route, source) = {
        let mut m = state.lock().unwrap();
        if m.updates.checking || m.updates.installing || m.updates.restart {
            return;
        }
        m.updates.checking = true;
        m.updates.status = "正在检查…".into();
        (m.updates.route, m.updates.source)
    };
    let state = state.clone();
    tokio::spawn(async move {
        let result = latest(route, source).await;
        let mut m = state.lock().unwrap();
        let u = &mut m.updates;
        u.checking = false;
        u.available = None;
        u.prompt = false;
        match result {
            Ok(Some(a)) => {
                u.status = format!("发现新版本 v{}", a.version);
                u.available = Some(a);
                u.prompt = true;
            }
            Ok(None) => u.status = "已是最新版本".into(),
            Err(e) => u.status = format!("检查更新失败 · {e}"),
        }
    });
}

async fn download(
    a: &Available,
    stage: &std::path::Path,
    state: &Shared,
    route: Route,
) -> Result<()> {
    use tokio::io::AsyncWriteExt;
    let mut response = client(route, a.source)?
        .get(&a.url)
        .send()
        .await?
        .error_for_status()?;
    anyhow::ensure!(
        response.content_length().is_none_or(|n| n == a.size),
        "安装包大小与发布信息不符"
    );
    let mut f = tokio::fs::File::create(stage.join("download.zip")).await?;
    let mut size = 0;
    let mut shown = 0;
    let mut digest = Sha256::new();
    while let Some(chunk) = response.chunk().await? {
        size += chunk.len() as u64;
        anyhow::ensure!(size <= a.size, "安装包超出声明大小");
        f.write_all(&chunk).await?;
        digest.update(&chunk);
        let percent = size * 100 / a.size;
        if percent > shown {
            shown = percent;
            state.lock().unwrap().updates.status = format!("正在下载 v{} · {percent}%", a.version);
        }
    }
    f.sync_all().await?;
    let calculated: [u8; 32] = digest.finalize().into();
    anyhow::ensure!(
        size == a.size && calculated == a.digest,
        "安装包 SHA-256 或大小校验失败"
    );
    Ok(())
}

fn ready_to_restart(m: &Model) -> bool {
    m.pending.is_empty() && m.cancellations.keys().all(|sid|m.live_links.contains_key(sid)) && m.sessions.keys().all(|sid|
        m.live_links.get(sid).is_some_and(|(_,kind,caller)| *kind==Kind::Desktop && !caller))
        && m.panels.keys().all(|sid|m.live_links.get(sid).is_some_and(|(_,kind,caller)| *kind==Kind::Desktop && !caller))
}
/// QUIC application close is authenticated by the existing session. It never
/// grants control on the next connection; all normal authorization runs again.
pub(crate) fn announce_restart(state: &Shared) {
    let links={
        let mut m=state.lock().unwrap();
        m.updating_host=true;
        m.live_links.values().filter(|(_,kind,caller)| *kind==Kind::Desktop && !caller)
            .map(|(c,_,_)|c.clone()).collect::<Vec<_>>()
    };
    for link in links {link.close(42u32.into(),protocol::UPDATE_RESTART_REASON);}
}

#[test]
fn updater_waits_for_tools_and_outgoing_sessions_but_not_inbound_desktop() {
    let mut m=Model::default();
    assert!(ready_to_restart(&m));
    m.pending.insert("request".into(),Instant::now());
    assert!(!ready_to_restart(&m));
    m.pending.clear();
    m.sessions.insert("preparing".into(),"initializing".into());
    assert!(!ready_to_restart(&m));
}


pub fn start(state: &Shared) {
    let (a, route) = {
        let mut m = state.lock().unwrap();
        if m.updates.installing || m.updates.checking || m.updates.restart {
            return;
        }
        m.updates.prompt = false;
        let Some(a) = m.updates.available.clone() else {
            return;
        };
        m.updates.installing = true;
        m.updates.status = format!("准备下载 v{}", a.version);
        (a, m.updates.route)
    };
    let state = state.clone();
    tokio::spawn(async move {
        let result = async {
            let stage = install::Stage::new()?;
            download(&a, stage.dir.path(), &state, route).await?;
            state.lock().unwrap().updates.status = "正在验证更新包…".into();
            let stage = tokio::task::spawn_blocking(move || stage.unpack(a)).await??;
            let deadline=Instant::now()+Duration::from_secs(600);
            loop {
                {
                    let mut m=state.lock().unwrap();
                    if ready_to_restart(&m) {m.updating_host=true;break;}
                    m.updates.status="更新已下载，等待文件、工具或主控会话结束后重启…".into();
                }
                anyhow::ensure!(Instant::now()<deadline,"更新等待超时，请稍后重试");
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            // Launch and validate the installer first. A failed launch never
            // disconnects a working remote session.
            tokio::task::spawn_blocking(move || stage.launch()).await??;
            announce_restart(&state);
            state.lock().unwrap().updates.status="更新已验证，正在自动重启，主控端将等待重连…".into();
            tokio::time::sleep(Duration::from_millis(1000)).await;
            state.lock().unwrap().updates.restart = true;
            Ok::<_, anyhow::Error>(())
        }
        .await;
        let mut m = state.lock().unwrap();
        m.updates.installing = false;
        if result.is_err() {m.updating_host=false;}
        m.updates.status = match result {
            Ok(()) => "正在重启以完成更新…".into(),
            Err(e) => format!("更新未安装 · {e}"),
        };
    });
}

#[tokio::test]
async fn authenticated_update_close_reaches_only_inbound_desktop_caller() -> Result<()> {
    let (_a,_b,host,caller)=crate::tests::pair().await?;
    let state=Shared::default();
    state.lock().unwrap().live_links.insert("ordinary".into(),(host,Kind::Desktop,false));
    let (_c,_d,assistance,helper)=crate::tests::pair().await?;
    state.lock().unwrap().live_links.insert("assist".into(),(assistance,Kind::Assist,false));
    announce_restart(&state);
    let closed=timeout(Duration::from_secs(2),caller.closed()).await?;
    assert!(matches!(closed,quinn::ConnectionError::ApplicationClosed(close) if close.reason.as_ref()==protocol::UPDATE_RESTART_REASON));
    assert!(helper.close_reason().is_none());
    assert!(state.lock().unwrap().updating_host);
    Ok(())
}

pub use install::{helper_mode, started, take_failure};
#[cfg(target_os = "macos")]
pub(crate) use install::relaunch_legacy_update;
#[cfg(target_os="macos")]
pub(crate) use install::mac_handoff::{receive_key, authorize_in_background, instance_error, is_update_handoff, remember_key, mark_online, preflight, probe_mode, take_committed_relaunch};

#[test]
fn release_selection() {
    let make = |v: &str, name: &str, digest: Option<String>| Release {
        tag_name: v.into(),
        draft: false,
        prerelease: false,
        assets: vec![Asset {
            name: name.into(),
            size: 3,
            digest,
        }],
    };
    let digest = || Some(format!("sha256:{}", "ab".repeat(32)));
    assert!(select(make("v0.3.0", ASSET, digest()), Source::GitHub).unwrap().is_none());
    assert!(
        select(make("v9.0.0-rc.1", ASSET, digest()), Source::GitHub)
            .unwrap()
            .is_none()
    );
    assert!(select(make("v9.0.0", "GDesk-Windows-x64.exe", digest()), Source::GitHub).is_err());
    assert!(select(make("v9.0.0", ASSET, None), Source::GitHub).is_err());
    assert!(
        select(make("v9.0.0", ASSET, digest()), Source::GitHub)
            .unwrap()
            .unwrap()
            .url
            .ends_with(ASSET)
    );
}

#[test]
fn update_route_preference_defaults_and_round_trips() {
    assert_eq!(Route::parse(None), Route::Direct);
    assert_eq!(Route::parse(Some(b"not json")), Route::Direct);
    for route in [Route::Direct, Route::SystemProxy] {
        let json = serde_json::to_vec(&route).unwrap();
        assert_eq!(Route::parse(Some(&json)), route);
    }
}

#[test]
fn update_download_routes() {
    const CHILD: &str = "GDESK_UPDATE_PROXY_TEST_CHILD";
    const PACKAGE: &[u8] = b"update bytes";

    if let Ok(url) = std::env::var(CHILD) {
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let stage = tempfile::tempdir().unwrap();
            let state = Shared::default();
            let available = Available {
                version: Version::new(99, 0, 0),
                size: PACKAGE.len() as u64,
                digest: Sha256::digest(PACKAGE).into(),
                source: Source::GitHub,
                url,
            };
            download(&available, stage.path(), &state, Route::Direct)
                .await
                .unwrap();
            assert_eq!(
                std::fs::read(stage.path().join("download.zip")).unwrap(),
                PACKAGE
            );
            download(&available, stage.path(), &state, Route::SystemProxy)
                .await
                .unwrap();
            assert_eq!(
                std::fs::read(stage.path().join("download.zip")).unwrap(),
                PACKAGE
            );
        });
        return;
    }

    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
    };
    let serve = || {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header).unwrap() == 0 || header == "\r\n" {
                    break;
                }
            }
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                PACKAGE.len()
            )
            .unwrap();
            stream.write_all(PACKAGE).unwrap();
            tx.send(request).unwrap();
        });
        (addr, rx)
    };
    let (origin, direct) = serve();
    let (proxy, proxied) = serve();
    let url = format!("http://{origin}/package");
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    let proxy = format!("http://{proxy}");
    let output = child
        .args(["--exact", "updates::update_download_routes", "--nocapture"])
        .env(CHILD, &url)
        .env("http_proxy", &proxy)
        .env("HTTP_PROXY", &proxy)
        .env("no_proxy", "unused.invalid")
        .env("NO_PROXY", "unused.invalid")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        direct.recv_timeout(Duration::from_secs(2)).unwrap(),
        "GET /package HTTP/1.1\r\n"
    );
    assert_eq!(
        proxied.recv_timeout(Duration::from_secs(2)).unwrap(),
        format!("GET {url} HTTP/1.1\r\n")
    );
}

#[test]
fn update_source_is_independent_and_restricts_redirects() {
    assert_eq!(Source::parse(None), Source::GitHub);
    assert_eq!(Source::parse(Some(b"bad")), Source::GitHub);
    for source in [Source::GitHub, Source::Cloudflare] { assert_eq!(Source::parse(Some(&serde_json::to_vec(&source).unwrap())), source); }
    let mirror = reqwest::Url::parse(MIRROR_API).unwrap();
    let github = reqwest::Url::parse(API).unwrap();
    assert!(Source::Cloudflare.allows_redirect(&mirror));
    assert!(!Source::Cloudflare.allows_redirect(&github));
    assert!(Source::GitHub.allows_redirect(&github));
    assert!(!Source::GitHub.allows_redirect(&mirror));
    assert!(!Source::Cloudflare.allows_redirect(&reqwest::Url::parse("https://github.212900.xyz.evil.test/a").unwrap()));
    let release=Release{tag_name:"v9.0.0".into(),draft:false,prerelease:false,assets:vec![Asset{name:ASSET.into(),size:1,digest:Some(format!("sha256:{}","ab".repeat(32)))}]};
    let a=select(release,Source::Cloudflare).unwrap().unwrap();
    assert_eq!(a.url,format!("{MIRROR_DOWNLOAD}/v9.0.0/{ASSET}"));
    assert_eq!(a.source,Source::Cloudflare);
}

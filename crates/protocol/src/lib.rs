use anyhow::Result;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};

pub mod app_window;
/// Android grants last only for the current projection. Never derive a grant from a roster or a request.
#[derive(Serialize, Deserialize, Debug, Default, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all="lowercase")]
pub enum AndroidAccess { #[default] View, Control }

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all="lowercase")]
pub enum AndroidNavigation { Back, Home, Recents }

#[derive(Debug, Default, Clone, Copy)]
pub struct AndroidGrant {
    requested: AndroidAccess,
    allowed: bool,
}
impl AndroidGrant {
    pub fn request(&mut self, mode: AndroidAccess) {
        self.requested = mode;
        self.allowed = false;
    }
    pub fn reply(&mut self, mode: AndroidAccess) {
        self.allowed = self.requested == AndroidAccess::Control && mode == AndroidAccess::Control;
        if !self.allowed { self.requested = AndroidAccess::View; }
    }
    pub fn controls(self) -> bool { self.allowed }
    pub fn requested(self) -> AndroidAccess { self.requested }
}

#[test]
fn android_control_requires_a_live_request_and_matching_approval() {
    use AndroidAccess::*;
    let mut grant = AndroidGrant::default();
    grant.reply(Control);
    assert!(!grant.controls());
    grant.request(Control);
    assert!(!grant.controls());
    grant.reply(Control);
    assert!(grant.controls());
    grant.reply(View);
    assert!(!grant.controls());
    grant.request(Control);
    grant.request(View);
    grant.reply(Control);
    assert!(!grant.controls());
}
pub mod endpoints;
/// Marker in the otherwise opaque challenge understood by existing clients.
pub const CONNECTION_AUDIT_MARKER: &str = "audit1:";
pub const FEISHU_TOGGLE_MARKER: &str = "audit1:feishu2:";
pub const FEATURE_PERMS_MARKER: &str = "audit1:feishu2:perms1:";
pub const CROSS_ASSIST_MARKER: &str = "audit1:feishu2:perms1:assist2:";
pub const DESKTOP_PRESENCE_MARKER: &str = "audit1:feishu2:perms1:assist2:presence1:";
pub const LAN_FAST_MARKER: &str = "audit1:feishu2:perms1:assist2:presence1:lan1:";
pub const LAN_PROBE_MARKER: &str = "audit1:feishu2:perms1:assist2:presence1:lan1:probe1:";
pub const FEATURE_PATCH_SUFFIX: &str = "patch1:";
pub const REQUEST_ID_SUFFIX: &str = "req1:";
pub fn supports_request_ids(challenge: &str) -> bool {
    challenge.strip_prefix(LAN_PROBE_MARKER)
        .and_then(|s| s.strip_prefix(FEATURE_PATCH_SUFFIX))
        .is_some_and(|s| s.starts_with(REQUEST_ID_SUFFIX))
}
pub fn supports_feature_patch(challenge: &str) -> bool {
    challenge.strip_prefix(LAN_PROBE_MARKER).is_some_and(|s| s.starts_with(FEATURE_PATCH_SUFFIX))
}
pub fn supports_lan_probe(challenge: &str) -> bool { challenge.starts_with(LAN_PROBE_MARKER) }
pub fn supports_lan_fast(challenge: &str) -> bool { challenge.starts_with(LAN_FAST_MARKER) }
/// Ephemeral interface hints only; never authorize a connection using an address.
pub fn clean_lan_hints(mut ips: Vec<std::net::Ipv4Addr>) -> Vec<std::net::Ipv4Addr> {
    ips.retain(|ip| ip.is_private());
    ips.sort_unstable(); ips.dedup(); ips.truncate(12); ips
}
pub fn same_lan_hint(a: &[std::net::Ipv4Addr], b: &[std::net::Ipv4Addr]) -> bool {
    a.iter().any(|x| x.is_private() && b.iter().any(|y|
        y.is_private() && x.octets()[..3] == y.octets()[..3]))
}
pub fn supports_desktop_presence(challenge: &str) -> bool {
    challenge.starts_with(DESKTOP_PRESENCE_MARKER)
}

pub fn supports_cross_assist(challenge: &str) -> bool {
    challenge.starts_with(CROSS_ASSIST_MARKER)
}

pub fn supports_feishu_toggle(challenge: &str) -> bool {
    challenge.starts_with(FEISHU_TOGGLE_MARKER)
}
pub fn supports_connection_audit(challenge: &str) -> bool {
    challenge.starts_with(CONNECTION_AUDIT_MARKER)
}
pub fn supports_feature_permissions(challenge: &str) -> bool {
    challenge.starts_with(FEATURE_PERMS_MARKER)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FeaturePermissions {
    pub files: bool,
    pub terminal: bool,
    pub tcp: bool,
}

impl Default for FeaturePermissions {
    fn default() -> Self {
        Self {
            files: true,
            terminal: true,
            tcp: true,
        }
    }
}

impl FeaturePermissions {
    pub fn allows(self, kind: Kind) -> bool {
        match kind {
            Kind::Files => self.files,
            Kind::Terminal => self.terminal,
            Kind::Tcp => self.tcp,
            Kind::Desktop | Kind::Assist | Kind::Benchmark => true,
        }
    }
}

/// Source dimensions included in legacy display labels, when disclosed.
pub fn display_size_hint(label: &str) -> Option<[u32; 2]> {
    let (_, size) = label.rsplit_once(" · ")?;
    let (w, h) = size.split_once('×')?;
    valid_display_size([w.trim().parse().ok()?, h.trim().parse().ok()?])
}

pub fn valid_display_size(size: [u32; 2]) -> Option<[u32; 2]> {
    size.iter().all(|n| (1..=32768).contains(n)).then_some(size)
}

#[test]
fn display_size_hint_requires_real_dimensions() {
    assert_eq!(display_size_hint("屏幕 2 · 1080×1920"), Some([1080, 1920]));
    assert_eq!(display_size_hint("Display"), None);
    assert_eq!(display_size_hint("Display · 0×1920"), None);
    assert_eq!(display_size_hint("Display · 1073741824×1920"), None);
}

pub fn token() -> String {
    hex::encode(rand::random::<[u8; 32]>())
}
pub fn hello_proof(nonce: &str, name: &str) -> String {
    format!("udphole/1/{nonce}/{name}")
}
pub fn sign(k: &SigningKey, msg: &str) -> String {
    hex::encode(k.sign(msg.as_bytes()).to_bytes())
}

/// Validate a single path segment (leaf filename) against path traversal and OS-reserved names.
pub fn validate_leaf_name(name: &str, windows_rules: bool) -> Result<()> {
    anyhow::ensure!(!name.is_empty(), "名称不能为空");
    anyhow::ensure!(name != "." && name != "..", "无效名称");
    anyhow::ensure!(name.len() <= 255, "文件名过长");
    anyhow::ensure!(!name.contains(['/', '\\']), "名称不能包含路径分隔符");
    anyhow::ensure!(!name.chars().any(char::is_control), "名称包含非法控制字符");
    if windows_rules {
        anyhow::ensure!(
            !name.contains([':', '*', '?', '"', '<', '>', '|']),
            "Windows 文件名不能包含 : * ? \" < > |"
        );
        anyhow::ensure!(!name.ends_with(['.', ' ']), "Windows 文件名不能以空格或点结尾");
        let stem = name
            .split('.')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_uppercase();
        let reserved = matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || ["COM", "LPT"].iter().any(|p| {
            stem.strip_prefix(p).is_some_and(|n| {
                (n.len() == 1 && n.as_bytes()[0].is_ascii_digit())
                    || matches!(n, "¹" | "²" | "³")
            })
        });
        anyhow::ensure!(!reserved, "文件名属于 Windows 系统保留名称");
    }
    Ok(())
}

/// Cross-platform strict check for clipboard flat filenames.
pub fn is_safe_clipboard_filename(name: &str) -> bool {
    validate_leaf_name(name, true).is_ok()
}
pub fn verify(id: &str, msg: &str, sig: &str) -> Result<()> {
    let mut bytes = [0; 32];
    hex::decode_to_slice(id, &mut bytes)?;
    VerifyingKey::from_bytes(&bytes)?
        .verify_strict(msg.as_bytes(), &Signature::from_slice(&hex::decode(sig)?)?)?;
    Ok(())
}
/// Account-scoped, server-observed remote desktop session. The session ID is
/// an exact-match handle for ending this session, never a credential.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct DesktopPresence {
    pub sid: String,
    pub local: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub online: bool,
    // Untrusted display hints. Authentication and authorization always use id.
    #[serde(default)]
    pub machine: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    /// Server-observed last activity in Unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<i64>,
    /// Server-observed public/peer address, never sourced from a client hint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_ip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub form_factor: Option<String>,
    /// Server-enforced feature permissions for inbound sessions to this device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<FeaturePermissions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_session: Option<DesktopPresence>,
}
impl Device {
    /// A UI capability, not authority. An older hub may return the unparsed signed name.
    pub fn is_android_host(&self) -> bool {
        self.role.as_deref() == Some("android-host") || self.role.is_none() &&
            self.name.strip_prefix("Android|android-host|").is_some_and(|s|
                s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
    }
    pub fn controller_only(&self) -> bool {
        // Older hubs forward Android's fixed Hello name without a role.
        matches!(self.role.as_deref(), Some("android" | "ios" | "mobile" | "ctrl" | "win" | "ui"))
            || (self.role.is_none() && self.name == "Android")
    }
}

#[test]
fn mobile_is_not_a_host() {
    let mut d = Device {
        id: String::new(),
        name: "Android".into(),
        online: true,
        machine: None,
        role: None,
        last_seen: None,
        last_ip: None,
        app_version: None,
        form_factor: None,
        permissions: None, desktop_session: None,
    };
    assert!(d.controller_only());
    for role in ["win", "ctrl", "ui"] {
        d.role = Some(role.into());
        assert!(d.controller_only());
    }
    d.role = Some("svc".into());
    assert!(!d.controller_only());
    d.name = "Phone".into();
    d.role = Some("android".into());
    assert!(d.controller_only());
    d.role = None;
    assert!(!d.controller_only());
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum Kind {
    Assist,
    Desktop,
    Files,
    Terminal,
    Tcp,
    Benchmark,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConnectionRecord {
    pub caller: String,
    pub target: String,
    pub kind: Kind,
    pub started: i64,
    pub opened: Option<i64>,
    pub ended: Option<i64>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FeishuWebhook(pub Option<String>);

impl std::fmt::Debug for FeishuWebhook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FeishuWebhook([redacted])")
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct FeishuPrefs {
    pub has_webhook: bool,
    pub enabled: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum FeishuChange {
    Save(FeishuWebhook),
    Enable(bool),
    Remove,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Msg {
    Challenge(String),
    Hello {
        id: String,
        name: String,
        sig: String,
        version: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        app_version: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        form_factor: Option<String>,
        #[serde(default)]
        assistance: bool,
        #[serde(default)]
        cross_assist: bool,
        #[serde(default)]
        controller_roster: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        desktop_presence: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lan_hints: Option<Vec<std::net::Ipv4Addr>>,
        #[serde(default, skip_serializing_if = "is_false")]
        lan_probe: bool,
    },
    PairService(String),
    ClaimService(String),
    PairServiceTransfer(String),
    ClaimServiceTransfer(String),
    AccountStatus,
    Authorize {
        provider: String,
        delete: bool,
    },
    ConfirmAccount(String),
    Logout,
    RemoveDevice(String),
    Account {
        user: Option<i64>,
        providers: Vec<String>,
    },
    AuthUrl(String),
    AuthError(String),
    Peers(Vec<Device>),
    Open {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<u64>,
        peer: String,
        kind: Kind,
    },
    OpenAssist {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<u64>,
        machine: String,
    },
    Connect {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<u64>,
        peer: String,
        replace: Vec<String>,
    },
    Conflict {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<u64>,
        peer: String,
        affected: Vec<(String, String)>,
    },
    Prepare {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<u64>,
        sid: String,
        peer: String,
        kind: Kind,
        caller: bool,
        ticket: String,
        #[serde(default, skip_serializing_if = "is_false")]
        confirm_only: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        lan_fast: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lan_preferred: Option<std::net::Ipv4Addr>,
    },
    /// Replaced only when local interface addresses change.
    LanHints(Vec<std::net::Ipv4Addr>),
    /// Background transport verification only; never creates an application session.
    LanProbe { sid: String, peer: String, caller: bool },
    LanProbeDone { sid: String, peer_ip: Option<std::net::Ipv4Addr> },
    LanOffer { sid: String, cert: String, addresses: Vec<std::net::SocketAddr>, sig: String },
    LanResult { sid: String, ok: bool },
    Route {
        sid: String,
        cert: String,
        addresses: Vec<std::net::SocketAddr>,
        sig: String,
    },
    Ready(String),
    Start(String),
    /// Sent by the authenticated host after feature initialization, not simply transport Ready.
    ConnectionOpened(String),
    GetConnectionAudit,
    ConnectionAudit {
        records: Vec<ConnectionRecord>,
        #[serde(default)]
        feishu_configured: bool,
    },
    SetFeishuWebhook {
        user: i64,
        webhook: FeishuWebhook,
    },
    FeishuStatus {
        configured: Option<bool>,
        error: Option<String>,
    },
    SubscribeFeishu {
        user: i64,
    },
    ChangeFeishu {
        user: i64,
        change: FeishuChange,
    },
    AccountFeishu {
        user: i64,
        state: FeishuPrefs,
    },
    AccountFeishuError {
        user: i64,
        message: String,
    },
    SubscribePermissions,
    SelfPermissions(FeaturePermissions),
    SetDeviceFeature { device: String, kind: Kind, enabled: bool },
    SetDevicePermissions {
        device: String,
        permissions: FeaturePermissions,
    },
    /// Ends an exact, already opened desktop session on a device owned by
    /// the authenticated requester. Not a general-purpose Stop override.
    DisconnectDesktop { device: String, sid: String },
    /// Explicit account-owner termination (only sent to capable clients).
    /// Unlike transport interruption this must not trigger auto-reconnect.
    DesktopDisconnected(String),
    Stop(String),
    Closed(String),
    RequestError { request_id: u64, message: String },
    Error(String),
    Revoked,
    Ping,
    Pong,
}
fn is_false(value: &bool) -> bool {
    !*value
}

/// Sent only by the authenticated peer before a verified desktop binary update.
pub const UPDATE_RESTART_REASON: &[u8] = b"gdesk-update-restart-v1";
pub const UPDATE_RESTART_STATUS: &str = "被控端正在更新，等待重新连接";
/// Authenticated coordinator or peer initiated a user-confirmed device-page stop.
pub const DESKTOP_DISCONNECT_REASON: &[u8] = b"gdesk-user-disconnect-v1";
pub const DESKTOP_DISCONNECT_STATUS: &str = "已在设备页断开远程连接";
pub fn proof(sid: &str, cert: &str, addresses: &[std::net::SocketAddr]) -> String {
    format!("udphole/1/{sid}/{cert}/{addresses:?}")
}
#[derive(Clone, Serialize, Debug)]
pub struct Session {
    pub sid: String,
    pub from: String,
    pub to: String,
    pub kind: Kind,
    pub active: bool,
}
impl Kind {
    pub fn is_desktop(self) -> bool {
        matches!(self, Self::Desktop | Self::Assist)
    }
}
impl Session {
    pub fn has(&self, id: &str) -> bool {
        self.from == id || self.to == id
    }
    pub fn other(&self, id: &str) -> Option<&str> {
        if self.from == id {
            Some(&self.to)
        } else if self.to == id {
            Some(&self.from)
        } else {
            None
        }
    }
}
pub fn conflicts<'a>(
    from: &str,
    to: &str,
    kind: Kind,
    sessions: impl Iterator<Item = &'a Session>,
) -> Result<Vec<String>, &'static str> {
    if from == to {
        return Err("不能连接自己");
    }
    if !kind.is_desktop() {
        return Ok(vec![]);
    }
    // A desktop has at most one controller. Follow parents from the caller
    // to find a cycle, cutting only the edge entering the caller.
    let mut parents = std::collections::HashMap::new();
    for s in sessions.filter(|s| s.kind.is_desktop()) {
        parents.insert(s.to.as_str(), s);
    }
    let mut affected = vec![];
    if let Some(old) = parents.get(to) {
        affected.push(old.sid.clone());
    }
    let mut cursor = from;
    for _ in 0..parents.len() {
        let Some(edge) = parents.get(cursor) else {
            break;
        };
        if edge.from == to {
            affected.push(parents[from].sid.clone());
            break;
        }
        cursor = &edge.from;
    }
    affected.sort();
    Ok(affected)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn arbitration() {
        let list = ["b", "c"].map(|x| Session {
            sid: x.into(),
            from: "a".into(),
            to: x.into(),
            kind: Kind::Desktop,
            active: true,
        });
        let check = |a, b| conflicts(a, b, Kind::Desktop, list.iter());
        assert!(check("a", "d").unwrap().is_empty());
        assert!(check("b", "d").unwrap().is_empty());
        assert_eq!(check("d", "b").unwrap(), ["b"]);
        assert!(check("d", "a").unwrap().is_empty());
        assert_eq!(check("b", "a").unwrap(), ["b"]);
        assert!(
            conflicts("b", "c", Kind::Files, list.iter())
                .unwrap()
                .is_empty()
        );
    }
    #[test]
    fn challenge_replay() {
        let k = SigningKey::generate(&mut rand::rngs::OsRng);
        let id = hex::encode(k.verifying_key());
        let sig = sign(&k, "a");
        assert!(verify(&id, "a", &sig).is_ok());
        assert!(verify(&id, "b", &sig).is_err());
    }

    #[test]
    fn leaf_name_validation_blocks_traversal_and_reserved_names() {
        assert!(validate_leaf_name("报告 2026.pdf", true).is_ok());
        for bad in [
            "", ".", "..", "a/b", "a\\b", "../x", "/etc/passwd", "a\0b",
            "a:b", "CON", "con.txt", "NUL", "LPT1", "COM¹.txt", "LPT³", "a.", "a ",
        ] {
            assert!(validate_leaf_name(bad, true).is_err(), "accepted: {bad:?}");
        }
        assert!(validate_leaf_name("a:b", false).is_ok());
        assert!(validate_leaf_name("../x", false).is_err());
        assert!(validate_leaf_name("/abs", false).is_err());
    }
}

#[test]
fn feishu_capability_is_additive_and_opaque_to_legacy_clients() {
    assert!(!supports_feishu_toggle("legacy"));
    assert!(!supports_feishu_toggle("audit1:existing-opaque-nonce"));
    let nonce = format!("{FEISHU_TOGGLE_MARKER}{}", token());
    assert!(supports_connection_audit(&nonce));
    assert!(supports_feishu_toggle(&nonce));
    assert!(!supports_feature_permissions(&nonce));
    let perms_nonce = format!("{FEATURE_PERMS_MARKER}{}", token());
    assert!(supports_connection_audit(&perms_nonce));
    assert!(supports_feishu_toggle(&perms_nonce));
    assert!(supports_feature_permissions(&perms_nonce));
}

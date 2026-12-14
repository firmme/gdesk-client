use super::*;
use security_framework::passwords::{get_generic_password, set_generic_password};
use std::{fs, io::Write, os::unix::fs::OpenOptionsExt, path::PathBuf};

const KEYCHAIN: &str = "fun.gblg.udphole.device";

fn stored_id<'a>(record: &'a serde_json::Value, endpoint: &str) -> Result<&'a str> {
    anyhow::ensure!(
        record["server"]
            .as_str()
            .is_some_and(|stored| protocol::endpoints::same_identity_namespace(stored, endpoint)),
        "身份与服务器不匹配"
    );
    record["id"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("身份损坏"))
}

pub fn home() -> PathBuf {
    std::env::var_os("UDPHOLE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").expect("缺少 HOME"))
                .join("Library/Application Support/UDPHole")
        })
}

pub fn load(url: &str) -> Result<SigningKey> {
    let path = home().join("auth.json");
    if path.try_exists()? {
        let doc: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
        let id = stored_id(&doc, url)?;
        let bytes = get_generic_password(KEYCHAIN, id)?;
        let key = SigningKey::from_bytes(bytes.as_slice().try_into()?);
        anyhow::ensure!(id == hex::encode(key.verifying_key()), "钥匙串身份不匹配");
        return Ok(key);
    }
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    let id = hex::encode(key.verifying_key());
    set_generic_password(KEYCHAIN, &id, key.as_bytes())?;
    // Use a rollback-compatible namespace without rewriting existing records.
    let server = protocol::endpoints::identity_namespace(url);
    let doc = serde_json::json!({"id":id,"server":server});
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(&serde_json::to_vec_pretty(&doc)?)?;
    f.sync_all()?;
    Ok(key)
}

// A Mac has one foreground identity per profile and no system service.
pub fn machine_id(server: &str) -> Option<String> {
    let doc: serde_json::Value =
        serde_json::from_slice(&fs::read(home().join("auth.json")).ok()?).ok()?;
    let id = doc["id"].as_str()?;
    Some(machine_hint(server, id))
}
fn machine_hint(server: &str, id: &str) -> String {
    let server = protocol::endpoints::identity_namespace(server);
    blake3::hash(format!("udphole/{server}/{id}").as_bytes()).to_hex()[..32].to_owned()
}

#[test]
fn old_keychain_record_and_group_hint_are_valid_after_alias_change() {
    let old = "wss://udphole.gblg.fun";
    let new = protocol::endpoints::COORDINATOR;
    let id = "test-keychain-entry";
    let record = serde_json::json!({"id":id,"server":old});
    assert_eq!(stored_id(&record, new).unwrap(), id);
    assert_eq!(stored_id(&record, old).unwrap(), id);
    assert_eq!(machine_hint(new, id), machine_hint(old, id));
    assert_eq!(
        machine_hint(new, id),
        blake3::hash(format!("udphole/{old}/{id}").as_bytes()).to_hex()[..32]
    );
    assert!(stored_id(&record, "wss://custom.example.test").is_err());
    let custom = serde_json::json!({"id":id,"server":"wss://custom.example.test"});
    assert_eq!(stored_id(&custom, "wss://custom.example.test").unwrap(), id);
    assert!(stored_id(&custom, new).is_err());
}

pub fn display_identity(name: &str, server: &str) -> String {
    let name = &name[..name.floor_char_boundary(128 - "|mac|".len() - 32)];
    machine_id(server).map_or_else(|| name.into(), |id| format!("{name}|mac|{id}"))
}

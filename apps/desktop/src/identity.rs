use anyhow::Result;
use ed25519_dalek::SigningKey;
use std::{
    fs,
    path::{Path, PathBuf},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{Foundation::LocalFree, Security::Cryptography::*};
// A display hint only. Never use this value to authorize a peer.
pub fn machine_id(server: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::*;
    let mut buf = [0u16; 128];
    let mut bytes = size_of_val(&buf) as u32;
    let ok = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            crate::desktop::wide(r"SOFTWARE\Microsoft\Cryptography").as_ptr(),
            crate::desktop::wide("MachineGuid").as_ptr(),
            RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY,
            null_mut(),
            buf.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if ok != 0 || bytes < 4 {
        return None;
    }
    let guid = String::from_utf16_lossy(&buf[..bytes as usize / 2 - 1]);
    Some(machine_hint(server, &guid))
}

fn machine_hint(server: &str, guid: &str) -> String {
    let server = protocol::endpoints::identity_namespace(server);
    let hash = blake3::hash(format!("udphole/{server}/{guid}").as_bytes()).to_hex();
    hash[..32].to_owned()
}
pub fn display_identity(name: &str, server: &str) -> String {
    let machine = machine_id(server).unwrap_or_else(|| {
        // Keep the role explicit even when MachineGuid cannot be read.
        machine_hint(server, name)
    });
    // Only advertise the new entry after the protected user worker has been staged.
    let role = if !crate::service::is_host() {
        "ctrl"
    } else if crate::service::app_worker::configured() {
        "host"
    } else {
        "svc"
    };
    format!("{name}|{role}|{machine}")
}

pub fn home() -> PathBuf {
    std::env::var_os("UDPHOLE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            if crate::service::is_service_mode() {
                crate::service::data_dir()
            } else {
                std::env::var_os("APPDATA")
                    .or_else(|| std::env::var_os("LOCALAPPDATA"))
                    .map(PathBuf::from)
                    .or_else(|| {
                        std::env::var_os("USERPROFILE")
                            .map(|p| PathBuf::from(p).join("AppData").join("Roaming"))
                    })
                    .unwrap_or_else(std::env::temp_dir)
                    .join("UDPHole")
            }
        })
}
fn protect(data: &[u8], encrypt: bool) -> Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len() as _,
        pbData: data.as_ptr() as _,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        let ok = if encrypt {
            CryptProtectData(
                &input,
                null(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let bytes = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData as _);
        Ok(bytes)
    }
}
pub fn load(url: &str) -> Result<SigningKey> {
    load_from(&home(), url)
}

fn load_from(dir: &Path, url: &str) -> Result<SigningKey> {
    fs::create_dir_all(dir)?;
    let path = dir.join("auth.json");
    if path.try_exists()? {
        let v: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
        if let Some(saved) = v["server"].as_str() {
            anyhow::ensure!(
                protocol::endpoints::same_identity_namespace(saved, url),
                "本地身份属于其他服务器，请检查配置目录"
            );
        }
        let k = SigningKey::from_bytes(
            &protect(&hex::decode(v["protected"].as_str().unwrap_or(""))?, false)?
                .try_into()
                .map_err(|_| anyhow::anyhow!("身份损坏"))?,
        );
        anyhow::ensure!(v["id"] == hex::encode(k.verifying_key()));
        return Ok(k);
    }
    let k = SigningKey::generate(&mut rand::rngs::OsRng);
    let server = protocol::endpoints::identity_namespace(url);
    let doc = serde_json::json!({"id":hex::encode(k.verifying_key()),"server":server,"protected":hex::encode(protect(k.as_bytes(),true)?)});
    use std::io::Write;
    let mut f = fs::File::create_new(path)?;
    f.write_all(&serde_json::to_vec_pretty(&doc)?)?;
    f.sync_all()?;
    Ok(k)
}

#[test]
fn stock_alias_preserves_existing_dpapi_key_and_machine_group_in_both_locations() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let old = "wss://udphole.gblg.fun";
    let new = protocol::endpoints::COORDINATOR;
    let ids = ["foreground", "service"].map(|profile| -> Result<String> {
        let dir = tmp.path().join(profile);
        let before = load_from(&dir, old)?;
        let auth = dir.join("auth.json");
        let original = fs::read(&auth)?;
        let after = load_from(&dir, new)?;
        assert_eq!(before.verifying_key(), after.verifying_key());
        assert_eq!(fs::read(&auth)?, original);
        assert_eq!(load_from(&dir, old)?.verifying_key(), after.verifying_key());
        Ok(hex::encode(after.verifying_key()))
    });
    let [foreground, service] = ids;
    assert_ne!(foreground?, service?);
    let guid = "synthetic-machine-guid";
    assert_eq!(machine_hint(old, guid), machine_hint(new, guid));
    assert_eq!(
        machine_hint(new, guid),
        blake3::hash(format!("udphole/{old}/{guid}").as_bytes()).to_hex()[..32]
    );
    let fresh = tmp.path().join("fresh");
    let new_key = load_from(&fresh, new)?;
    let record: serde_json::Value = serde_json::from_slice(&fs::read(fresh.join("auth.json"))?)?;
    assert_eq!(record["server"], old);
    assert_eq!(
        load_from(&fresh, old)?.verifying_key(),
        new_key.verifying_key()
    );
    Ok(())
}

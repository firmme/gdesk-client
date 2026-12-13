use anyhow::Result;
use ed25519_dalek::SigningKey;
use std::{
    fs,
    path::PathBuf,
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
    let hash = blake3::hash(format!("udphole/{server}/{guid}").as_bytes()).to_hex();
    Some(hash[..32].to_owned())
}
pub fn display_identity(name: &str, server: &str) -> String {
    let Some(machine) = machine_id(server) else {
        return name.into();
    };
    let role = if crate::service::is_host() {
        "svc"
    } else {
        "win"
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
                PathBuf::from(std::env::var_os("APPDATA").unwrap()).join("UDPHole")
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
    let dir = home();
    fs::create_dir_all(&dir)?;
    let path = dir.join("auth.json");
    if path.try_exists()? {
        let v: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
        let k = SigningKey::from_bytes(
            &protect(&hex::decode(v["protected"].as_str().unwrap_or(""))?, false)?
                .try_into()
                .map_err(|_| anyhow::anyhow!("身份损坏"))?,
        );
        anyhow::ensure!(v["id"] == hex::encode(k.verifying_key()));
        return Ok(k);
    }
    let k = SigningKey::generate(&mut rand::rngs::OsRng);
    let doc = serde_json::json!({"id":hex::encode(k.verifying_key()),"server":url,"protected":hex::encode(protect(k.as_bytes(),true)?)});
    use std::io::Write;
    let mut f = fs::File::create_new(path)?;
    f.write_all(&serde_json::to_vec_pretty(&doc)?)?;
    f.sync_all()?;
    Ok(k)
}

// The interactive SYSTEM host and the foreground client share the bound
// user's settings. Before logon use the last copy in the service profile.
use super::Config;
use crate::{app_window_windows::monitor::primary, desktop::wide};
use anyhow::Result;
use serde::{Serialize, de::DeserializeOwned};
use std::{ptr::null_mut, sync::OnceLock};
use windows_sys::Win32::System::Registry::*;

const KEY: &str = r"Software\GDesk\Headless";

struct Hive(HKEY);
impl Drop for Hive {
    fn drop(&mut self) {
        unsafe {
            RegCloseKey(self.0);
        }
    }
}
fn user(write: bool) -> Option<Hive> {
    let mut key = null_mut();
    let (root, sid) = if crate::service::is_host() {
        static OWNER: OnceLock<Option<String>> = OnceLock::new();
        (
            HKEY_USERS,
            OWNER
                .get_or_init(crate::service::app_worker::owner_sid)
                .as_deref()?,
        )
    } else {
        (HKEY_CURRENT_USER, "")
    };
    let access = if write {
        KEY_CREATE_SUB_KEY | KEY_SET_VALUE
    } else {
        KEY_READ
    };
    (unsafe { RegOpenKeyExW(root, wide(sid).as_ptr(), 0, access, &mut key) } == 0)
        .then_some(Hive(key))
}

fn read<T: DeserializeOwned>(key: HKEY, name: &str) -> Option<T> {
    let mut bytes = [0u8; 2048];
    let mut size = bytes.len() as u32;
    let status = unsafe {
        RegGetValueW(
            key,
            wide(KEY).as_ptr(),
            wide(name).as_ptr(),
            RRF_RT_REG_BINARY,
            null_mut(),
            bytes.as_mut_ptr().cast(),
            &mut size,
        )
    };
    (status == 0)
        .then(|| serde_json::from_slice(&bytes[..size as usize]).ok())
        .flatten()
}
fn write(key: HKEY, name: &str, bytes: &[u8]) -> Result<()> {
    let status = unsafe {
        RegSetKeyValueW(
            key,
            wide(KEY).as_ptr(),
            wide(name).as_ptr(),
            REG_BINARY,
            bytes.as_ptr().cast(),
            bytes.len() as u32,
        )
    };
    if status != 0 {
        return Err(std::io::Error::from_raw_os_error(status as i32).into());
    }
    Ok(())
}
fn load<T: DeserializeOwned + Serialize + PartialEq>(name: &str) -> Option<T> {
    if let Some(value) = user(false).and_then(|h| read::<T>(h.0, name)) {
        if crate::service::is_host() && read::<T>(HKEY_CURRENT_USER, name).as_ref() != Some(&value)
        {
            let _ = write(HKEY_CURRENT_USER, name, &serde_json::to_vec(&value).ok()?);
        }
        return Some(value);
    }
    read(HKEY_CURRENT_USER, name)
}
fn save(name: &str, value: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    if crate::service::is_host() {
        if let Some(h) = user(true) {
            write(h.0, name, &bytes)?;
        }
    }
    write(HKEY_CURRENT_USER, name, &bytes)
}
pub(super) fn config() -> Config {
    load("Config").unwrap_or_default()
}
pub(super) fn save_config(config: Config) -> Result<()> {
    save("Config", &config)
}
pub(super) fn hint() -> Option<[u32; 3]> {
    load("Monitor")
}
pub(super) fn save_hint(hint: [u32; 3]) -> Result<()> {
    save("Monitor", &hint)
}

#[derive(Default)]
pub(super) struct Manager {
    state: primary::State,
    desktop: String,
}

impl Manager {
    pub(super) fn poll(&mut self, enabled: bool, target: [u32; 3]) -> Result<Option<String>> {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_REMOTESESSION};
        if unsafe { GetSystemMetrics(SM_REMOTESESSION) } != 0 {
            return Ok(None);
        }
        if crate::desktop::sync_thread_desktop(&mut self.desktop)? {
            self.state = primary::State::default();
        }
        let owned: Option<String> = load::<Option<String>>("Output").flatten();
        self.state
            .poll(enabled, target, owned, |path| save("Output", &path))
    }
}

pub(super) fn ready(target: [u32; 3]) -> Option<bool> {
    primary::ready(target)
}

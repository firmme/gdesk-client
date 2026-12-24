use anyhow::Result;
use std::path::Path;

pub const ARG: &str = "--autostart";

#[cfg(any(target_os = "macos", test))]
const MACOS_LABEL: &str = "fun.gblg.udphole.autostart";

#[cfg(windows)]
const WINDOWS_RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg(windows)]
const WINDOWS_VALUE_NAME: &str = "GDesk";

pub fn is_autostart() -> bool {
    std::env::args().any(|arg| arg == ARG)
}

pub fn supported() -> bool {
    #[cfg(windows)]
    {
        !crate::service::is_host() && !crate::admin::elevated() && !crate::desktop::is_system()
    }
    #[cfg(target_os = "macos")]
    {
        unsafe { libc::geteuid() != 0 }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        false
    }
}

#[cfg(any(windows, test))]
fn format_windows_command(exe: &Path) -> Result<String> {
    let raw = exe
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("程序路径包含无法识别的字符"))?;
    let path = raw.strip_prefix(r"\\?\").unwrap_or(raw);
    anyhow::ensure!(
        !path.is_empty() && !path.contains('"') && !path.chars().any(|c| c.is_control()),
        "程序路径无效，无法配置开机自启"
    );
    Ok(format!("\"{path}\" {ARG}"))
}

#[cfg(any(target_os = "macos", test))]
fn escape_xml(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(any(target_os = "macos", test))]
fn render_launch_agent_plist(exe: &str) -> String {
    let escaped = escape_xml(exe);
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{MACOS_LABEL}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{escaped}</string>
        <string>{ARG}</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <false/>
    <key>LimitLoadToSessionType</key>
    <string>Aqua</string>
    <key>ProcessType</key>
    <string>Interactive</string>
</dict>
</plist>
"#
    )
}

#[cfg(any(target_os = "macos", test))]
fn validate_macos_executable(path: &Path) -> Result<String> {
    let text = path
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("程序路径包含无法识别的字符"))?;
    anyhow::ensure!(
        !text.is_empty() && !text.chars().any(|c| c.is_control()),
        "程序路径无效，无法配置开机自启"
    );
    anyhow::ensure!(
        !text.contains("/AppTranslocation/"),
        "请先把 GDesk.app 移到「应用程序」目录后再开启开机自启"
    );
    Ok(text.to_owned())
}

#[cfg(windows)]
pub fn enabled() -> bool {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::{
        Foundation::ERROR_SUCCESS,
        System::Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, REG_SZ, RegCloseKey, RegOpenKeyExW,
            RegQueryValueExW,
        },
    };
    if !supported() {
        return false;
    }
    let key_name = crate::desktop::wide(WINDOWS_RUN_KEY);
    let value_name = crate::desktop::wide(WINDOWS_VALUE_NAME);
    let mut key: HKEY = null_mut();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            key_name.as_ptr(),
            0,
            KEY_QUERY_VALUE,
            &mut key,
        )
    };
    if status != ERROR_SUCCESS {
        return false;
    }
    let mut ty = 0u32;
    let mut bytes = 0u32;
    let query = unsafe {
        RegQueryValueExW(
            key,
            value_name.as_ptr(),
            null(),
            &mut ty,
            null_mut(),
            &mut bytes,
        )
    };
    unsafe { RegCloseKey(key) };
    query == ERROR_SUCCESS && ty == REG_SZ && bytes > 2
}

#[cfg(windows)]
pub fn set_enabled(enable: bool) -> Result<()> {
    use anyhow::Context;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
        System::Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
            RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW,
        },
    };
    anyhow::ensure!(supported(), "仅普通用户客户端支持配置开机自启");
    let key_name = crate::desktop::wide(WINDOWS_RUN_KEY);
    let value_name = crate::desktop::wide(WINDOWS_VALUE_NAME);
    if enable {
        let exe = std::env::current_exe().context("无法获取当前程序路径")?;
        let command = format_windows_command(&exe)?;
        let data = crate::desktop::wide(&command);
        let mut key: HKEY = null_mut();
        let status = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                key_name.as_ptr(),
                0,
                null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                null(),
                &mut key,
                null_mut(),
            )
        };
        if status != ERROR_SUCCESS {
            return Err(std::io::Error::from_raw_os_error(status as i32))
                .context("无法打开开机自启注册表项");
        }
        let write = unsafe {
            RegSetValueExW(
                key,
                value_name.as_ptr(),
                0,
                REG_SZ,
                data.as_ptr().cast(),
                (data.len() * std::mem::size_of::<u16>()) as u32,
            )
        };
        unsafe { RegCloseKey(key) };
        if write != ERROR_SUCCESS {
            return Err(std::io::Error::from_raw_os_error(write as i32))
                .context("无法写入开机自启配置");
        }
        Ok(())
    } else {
        let mut key: HKEY = null_mut();
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                key_name.as_ptr(),
                0,
                KEY_SET_VALUE,
                &mut key,
            )
        };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        if status != ERROR_SUCCESS {
            return Err(std::io::Error::from_raw_os_error(status as i32))
                .context("无法打开开机自启注册表项");
        }
        let delete = unsafe { RegDeleteValueW(key, value_name.as_ptr()) };
        unsafe { RegCloseKey(key) };
        if delete != ERROR_SUCCESS && delete != ERROR_FILE_NOT_FOUND {
            return Err(std::io::Error::from_raw_os_error(delete as i32))
                .context("无法移除开机自启配置");
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
fn launch_agent_path() -> Result<std::path::PathBuf> {
    let home = std::env::var_os("HOME").ok_or_else(|| anyhow::anyhow!("无法定位用户目录"))?;
    Ok(std::path::PathBuf::from(home)
        .join("Library")
        .join("LaunchAgents")
        .join(format!("{MACOS_LABEL}.plist")))
}

#[cfg(target_os = "macos")]
pub fn enabled() -> bool {
    supported() && launch_agent_path().is_ok_and(|path| path.is_file())
}

#[cfg(target_os = "macos")]
pub fn set_enabled(enable: bool) -> Result<()> {
    use anyhow::Context;
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    anyhow::ensure!(supported(), "仅普通用户客户端支持配置开机自启");
    let path = launch_agent_path()?;
    if !enable {
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err).context("无法移除开机自启配置"),
        }
    } else {
        let exe = std::env::current_exe().context("无法获取当前程序路径")?;
        let canonical = exe.canonicalize().unwrap_or(exe);
        let exe_text = validate_macos_executable(&canonical)?;
        let plist = render_launch_agent_plist(&exe_text);
        let dir = path
            .parent()
            .ok_or_else(|| anyhow::anyhow!("LaunchAgents 目录无效"))?;
        std::fs::create_dir_all(dir).context("无法创建 LaunchAgents 目录")?;
        let tmp = dir.join(format!(".{MACOS_LABEL}-{}.tmp", crate::token()));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o644)
            .open(&tmp)
            .context("无法创建开机自启配置文件")?;
        let written = file
            .write_all(plist.as_bytes())
            .and_then(|_| file.sync_all());
        drop(file);
        let result = written.and_then(|_| std::fs::rename(&tmp, &path));
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result.context("无法写入开机自启配置")
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn enabled() -> bool {
    false
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn set_enabled(_enable: bool) -> Result<()> {
    anyhow::bail!("当前平台暂不支持开机自启")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_command_quotes_path_and_strips_verbatim_prefix() {
        let cmd =
            format_windows_command(Path::new(r"\\?\C:\Program Files\GDesk\GDesk.exe")).unwrap();
        assert_eq!(cmd, r#""C:\Program Files\GDesk\GDesk.exe" --autostart"#);
        assert!(format_windows_command(Path::new(r#"C:\bad"path\GDesk.exe"#)).is_err());
        assert!(format_windows_command(Path::new("C:\\bad\npath\\GDesk.exe")).is_err());
    }

    #[test]
    fn macos_plist_escapes_xml_and_rejects_translocation() {
        let plist = render_launch_agent_plist("/Applications/GDesk & Co/GDesk.app/Contents/MacOS/GDesk");
        assert!(plist.contains("<string>fun.gblg.udphole.autostart</string>"));
        assert!(plist.contains("<string>/Applications/GDesk &amp; Co/GDesk.app/Contents/MacOS/GDesk</string>"));
        assert!(plist.contains("<string>--autostart</string>"));
        assert!(plist.contains("<key>RunAtLoad</key>\n    <true/>"));
        assert!(plist.contains("<key>KeepAlive</key>\n    <false/>"));
        assert!(validate_macos_executable(Path::new(
            "/private/var/folders/xx/T/AppTranslocation/1234/d/GDesk.app/Contents/MacOS/GDesk"
        ))
        .is_err());
        assert!(validate_macos_executable(Path::new(
            "/Applications/GDesk.app/Contents/MacOS/GDesk"
        ))
        .is_ok());
    }
}

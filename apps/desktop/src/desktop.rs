//! Windows input desktop tracking and Secure Attention Sequence (Ctrl+Alt+Del).
//! Threads that capture frames or inject input must have no windows so
//! `SetThreadDesktop` can follow transitions between `Default` and `Winlogon`.
use std::ptr::null_mut;
use windows_sys::Win32::{
    Foundation::*,
    System::{LibraryLoader::*, StationsAndDesktops::*},
};

const MAXIMUM_ALLOWED: u32 = 0x0200_0000;

/// Report the host's interactive session, not the supervisor's service session.
pub(crate) fn app_desktop_state() -> protocol::app_window::DesktopState {
    use protocol::app_window::DesktopState::{Locked, Ready, Unknown};
    match interactive_session() {
        Some((true, _)) => Locked,
        Some((false, false)) if input_name().is_ok_and(|name| name.eq_ignore_ascii_case("Default")) => Ready,
        _ => Unknown,
    }
}

pub(crate) fn interactive_user_present() -> bool {
    interactive_session().is_some_and(|(_, fallback)| !fallback)
}

fn interactive_session() -> Option<(bool, bool)> {
    use windows_sys::Win32::System::{
        RemoteDesktop::*,
        Threading::GetCurrentProcessId,
    };

    unsafe {
        let mut session = 0;
        if ProcessIdToSessionId(GetCurrentProcessId(), &mut session) == 0 {
            return None;
        }
        let console_fallback = session == 0 && crate::service::is_host();
        if console_fallback {
            session = WTSGetActiveConsoleSessionId();
        }
        if session == 0 || session == u32::MAX {
            return None;
        }
        let mut buffer = null_mut();
        let mut bytes = 0;
        if WTSQuerySessionInformationW(
            WTS_CURRENT_SERVER_HANDLE,
            session,
            WTSSessionInfoEx,
            &mut buffer,
            &mut bytes,
        ) == 0 || buffer.is_null()
        {
            return None;
        }
        let state = if bytes as usize >= size_of::<WTSINFOEXW>() {
            let info = &*buffer.cast::<WTSINFOEXW>();
            if info.Level == 1 {
                let detail = &info.Data.WTSInfoExLevel1;
                if detail.SessionId != session
                    || detail.SessionState != WTSActive
                    || detail.UserName[0] == 0
                {
                    None
                } else if detail.SessionFlags == WTS_SESSIONSTATE_LOCK as i32 {
                    Some((true, console_fallback))
                } else if detail.SessionFlags == WTS_SESSIONSTATE_UNLOCK as i32
                {
                    Some((false, console_fallback))
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        WTSFreeMemory(buffer.cast());
        state
    }
}

/// Observe desktop switches without changing a Tokio worker's thread desktop.
pub fn input_name() -> std::io::Result<String> {
    unsafe {
        let desk = OpenInputDesktop(0, 0, MAXIMUM_ALLOWED);
        if desk.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let name = desktop_name(desk);
        CloseDesktop(desk);
        if name.is_empty() {
            return Err(std::io::Error::other("无法读取输入桌面"));
        }
        Ok(name)
    }
}

/// Attach the current thread to the active input desktop if it changed.
/// Returns `Ok(true)` when switched to a different desktop, `Ok(false)` when
/// unchanged, and `Err` when the active desktop cannot be opened (e.g. UAC
/// or Winlogon without SYSTEM privilege).
pub fn sync_thread_desktop(current: &mut String) -> std::io::Result<bool> {
    unsafe {
        let desk = OpenInputDesktop(0, 0, MAXIMUM_ALLOWED);
        if desk.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let name = desktop_name(desk);
        if !current.is_empty() && *current == name {
            CloseDesktop(desk);
            return Ok(false);
        }
        let ok = SetThreadDesktop(desk) != 0;
        let err = std::io::Error::last_os_error();
        CloseDesktop(desk);
        if !ok {
            return Err(err);
        }
        *current = name;
        Ok(true)
    }
}

unsafe fn desktop_name(desk: HDESK) -> String {
    let mut buf = [0u16; 128];
    let mut needed = 0u32;
    let ok = unsafe {
        GetUserObjectInformationW(
            desk,
            UOI_NAME,
            buf.as_mut_ptr().cast(),
            (buf.len() * size_of::<u16>()) as u32,
            &mut needed,
        )
    };
    if ok == 0 || needed < 2 {
        return String::new();
    }
    let len = (needed as usize / size_of::<u16>()).min(buf.len());
    let end = buf[..len].iter().position(|&c| c == 0).unwrap_or(len);
    String::from_utf16_lossy(&buf[..end])
}

const SAS_POLICY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System";

pub fn sas_policy() -> std::io::Result<Option<u32>> {
    use windows_sys::Win32::{Foundation::ERROR_FILE_NOT_FOUND, System::Registry::*};
    let mut value = 0u32;
    let mut size = 4;
    let status = unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, wide(SAS_POLICY).as_ptr(), wide("SoftwareSASGeneration").as_ptr(),
            RRF_RT_REG_DWORD, null_mut(), (&raw mut value).cast(), &mut size)
    };
    match status {
        0 => Ok(Some(value)),
        ERROR_FILE_NOT_FOUND => Ok(None),
        _ => Err(std::io::Error::from_raw_os_error(status as i32)),
    }
}

// Called only from the explicit, locally confirmed service maintenance action.
pub fn allow_service_sas() -> anyhow::Result<()> {
    use windows_sys::Win32::System::Registry::*;
    anyhow::ensure!(sas_policy()?.is_none(), "已有 Windows 安全策略，请联系管理员");
    let value = 1u32;
    let status = unsafe {
        RegSetKeyValueW(HKEY_LOCAL_MACHINE, wide(SAS_POLICY).as_ptr(), wide("SoftwareSASGeneration").as_ptr(),
            REG_DWORD, (&raw const value).cast(), 4)
    };
    if status != 0 { return Err(std::io::Error::from_raw_os_error(status as i32).into()); }
    Ok(())
}

/// Trigger Secure Attention Sequence (Ctrl+Alt+Del). Requires SYSTEM/service
/// privilege or SoftwareSASGeneration policy on Windows.
pub fn send_sas() -> bool {
    if !is_system() || !matches!(sas_policy(), Ok(Some(1 | 3))) {
        return false;
    }
    type SendSasFn = unsafe extern "system" fn(i32);
    let dll = wide("sas.dll");
    unsafe {
        let module = LoadLibraryExW(dll.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if module.is_null() {
            return false;
        }
        let proc = GetProcAddress(module, c"SendSAS".as_ptr().cast());
        let ok = if let Some(func) = proc {
            let send_sas: SendSasFn = std::mem::transmute(func);
            send_sas(0);
            true
        } else {
            false
        };
        FreeLibrary(module);
        ok
    }
}

/// Returns true if the current process runs as `NT AUTHORITY\SYSTEM`.
pub fn is_system() -> bool {
    use windows_sys::Win32::{
        Security::*,
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };
    static VALUE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *VALUE.get_or_init(|| unsafe {
        let mut token = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut needed = 0u32;
        GetTokenInformation(token, TokenUser, null_mut(), 0, &mut needed);
        if needed == 0 {
            CloseHandle(token);
            return false;
        }
        let words = (needed as usize).div_ceil(std::mem::size_of::<usize>());
        let mut buf = vec![0usize; words];
        let ok = GetTokenInformation(
            token,
            TokenUser,
            buf.as_mut_ptr().cast(),
            needed,
            &mut needed,
        ) != 0;
        CloseHandle(token);
        if !ok {
            return false;
        }
        let user = &*(buf.as_ptr().cast::<TOKEN_USER>());
        let mut sys_sid = [0u8; 68];
        let mut sid_size = sys_sid.len() as u32;
        if CreateWellKnownSid(
            WinLocalSystemSid,
            null_mut(),
            sys_sid.as_mut_ptr().cast(),
            &mut sid_size,
        ) == 0
        {
            return false;
        }
        EqualSid(user.User.Sid, sys_sid.as_mut_ptr().cast()) != 0
    })
}

/// Encode a Rust string as a null-terminated UTF-16 vector for Win32 APIs.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

//! Windows input desktop tracking and Secure Attention Sequence (Ctrl+Alt+Del).
//! Threads that capture frames or inject input must have no windows so
//! `SetThreadDesktop` can follow transitions between `Default` and `Winlogon`.
use std::ptr::null_mut;
use windows_sys::Win32::{
    Foundation::*,
    System::{LibraryLoader::*, StationsAndDesktops::*},
};

const MAXIMUM_ALLOWED: u32 = 0x0200_0000;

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

/// Trigger Secure Attention Sequence (Ctrl+Alt+Del). Requires SYSTEM/service
/// privilege or SoftwareSASGeneration policy on Windows.
pub fn send_sas() -> bool {
    type SendSasFn = unsafe extern "system" fn(i32);
    let dll: Vec<u16> = "sas.dll\0".encode_utf16().collect();
    unsafe {
        let module = LoadLibraryW(dll.as_ptr());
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
        let mut buf = vec![0u8; needed as usize];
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

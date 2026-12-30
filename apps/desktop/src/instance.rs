use anyhow::Result;
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    os::windows::fs::OpenOptionsExt,
    path::Path,
    time::Duration,
};
use windows_sys::Win32::{Foundation::*, UI::WindowsAndMessaging::*};

// The open handle, not the PID written in the file, owns the lock.
// Windows releases it even if the previous instance crashed.
fn claim(path: &Path) -> std::io::Result<File> {
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .share_mode(1) // FILE_SHARE_READ: allow reading the owner, deny other writers.
        .open(path)?;
    writeln!(file, "{}", std::process::id())?;
    Ok(file)
}

pub(crate) const LIGHT_TITLE: &str = "GDesk background";
pub(crate) const LIGHT_WAKE: u32 = WM_APP + 0x423;

struct Search {
    pid: u32,
    window: HWND,
    lightweight: bool,
}
unsafe extern "system" fn find_main(hwnd: HWND, param: LPARAM) -> i32 {
    unsafe {
        let search = &mut *(param as *mut Search);
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == search.pid {
            let mut title = [0; 32];
            let n = GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32);
            // Keep activating a legacy front end until it has been replaced.
            if [crate::APP_NAME, "UDPHole"]
                .into_iter()
                .any(|brand| title[..n as usize].iter().copied().eq(brand.encode_utf16()))
            {
                search.window = hwnd;
                search.lightweight = false;
                return 0;
            }
            if title[..n as usize].iter().copied().eq(LIGHT_TITLE.encode_utf16()) {
                search.window = hwnd;
                search.lightweight = true;
                // Prefer the ordinary root if it still exists during a transition.
            }
        }
    }
    1
}

fn activate(pid: u32, only_if_hidden: bool) -> bool {
    let mut search = Search {
        pid,
        window: std::ptr::null_mut(),
        lightweight: false,
    };
    unsafe {
        EnumWindows(Some(find_main), (&raw mut search) as LPARAM);
        let hwnd = search.window;
        if hwnd.is_null() {
            return false;
        }
        if search.lightweight {
            return PostMessageW(hwnd, LIGHT_WAKE, 0, 0) != 0;
        }
        if only_if_hidden && IsWindowVisible(hwnd) != 0 && IsIconic(hwnd) == 0 {
            return true;
        }
        if IsIconic(hwnd) != 0 {
            ShowWindowAsync(hwnd, SW_RESTORE);
        } else if IsWindowVisible(hwnd) == 0 {
            ShowWindowAsync(hwnd, SW_SHOW);
        }
        if SetForegroundWindow(hwnd) == 0 {
            FlashWindow(hwnd, 1);
        }
    }
    true
}

// Restore only our own hidden/minimized UI. Never decides the permission prompt.
pub(crate) fn wake_for_consent() {
    let _ = activate(std::process::id(), true);
}

pub fn acquire(diag: bool) -> Result<Option<File>> {
    let dir = crate::identity::home();
    fs::create_dir_all(&dir)?;
    let path = dir.join("instance.lock");
    for _ in 0..40 {
        match claim(&path) {
            Ok(file) => return Ok(Some(file)),
            Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) => {}
            Err(e) => return Err(e.into()),
        }
        if diag || crate::service::is_host() {
            anyhow::bail!("该身份已有实例正在运行，请先退出后再试");
        }
        if let Some(pid) = fs::read_to_string(&path)
            .ok()
            .and_then(|s| s.trim().parse().ok())
            && activate(pid, false)
        {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    unsafe {
        MessageBoxW(std::ptr::null_mut(),crate::desktop::wide("该身份已在运行，但未找到主窗口。请等待程序启动或退出。若一直没有窗口，请检查任务管理器中的 GDesk 或旧版 UDPHole 进程。").as_ptr(),crate::desktop::wide("GDesk · 已在运行").as_ptr(), MB_OK | MB_ICONINFORMATION);
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lock_excludes_writers_and_recovers() {
        let path = std::env::temp_dir().join(crate::token());
        let first = claim(&path).unwrap();
        assert_eq!(
            claim(&path).unwrap_err().raw_os_error(),
            Some(ERROR_SHARING_VIOLATION as i32)
        );
        assert_eq!(
            fs::read_to_string(&path).unwrap().trim(),
            std::process::id().to_string()
        );
        drop(first);
        drop(claim(&path).unwrap());
        fs::remove_file(path).unwrap();
    }
}

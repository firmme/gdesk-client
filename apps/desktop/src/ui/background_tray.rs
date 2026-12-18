//! Windows per-user background mode. It keeps the original GUI process and
//! authenticated connection; no service, additional login or elevated helper.
use eframe::egui;
use std::{cell::Cell, rc::Rc};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
    UI::{
        Shell::{
            DefSubclassProc, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
            RemoveWindowSubclass, SetWindowSubclass, Shell_NotifyIconW,
        },
        WindowsAndMessaging::*,
    },
};

const CALLBACK: u32 = WM_APP + 0x421;
const SUBCLASS: usize = 0x474454;
const TRAY_ICON: u32 = 1;
const OPEN: usize = 1;
const EXIT: usize = 2;
const SETTINGS: &str = "keep-background.json";

struct TrayState {
    icon: Cell<bool>,
    quitting: Cell<bool>,
    taskbar_created: u32,
}

pub(super) struct Background {
    hwnd: HWND,
    tray: Rc<TrayState>,
    enabled: bool,
    subclassed: bool,
}

fn keep_running(enabled: bool, quitting: bool, is_regular_client: bool) -> bool {
    enabled && !quitting && is_regular_client
}

impl Background {
    pub(super) fn new(cc: &eframe::CreationContext<'_>) -> Self {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let hwnd = cc
            .window_handle()
            .ok()
            .and_then(|handle| match handle.as_raw() {
                RawWindowHandle::Win32(handle) => Some(handle.hwnd.get() as HWND),
                _ => None,
            })
            .unwrap_or(std::ptr::null_mut());
        let enabled = std::fs::read(crate::identity::home().join(SETTINGS))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<bool>(&bytes).ok())
            .unwrap_or(false);
        let taskbar_created =
            unsafe { RegisterWindowMessageW(windows_sys::core::w!("TaskbarCreated")) };
        Self {
            hwnd,
            tray: Rc::new(TrayState {
                icon: Cell::new(false),
                quitting: Cell::new(false),
                taskbar_created,
            }),
            enabled,
            subclassed: false,
        }
    }

    pub(super) fn settings(&mut self, ui: &mut egui::Ui) -> anyhow::Result<()> {
        if self.hwnd.is_null() || !regular_client() {
            return Ok(());
        }
        let mut enabled = self.enabled;
        let changed = ui
            .checkbox(&mut enabled, "关闭主窗口后留在通知区域")
            .changed();
        ui.weak("继续响应自己的设备的远程应用连接。从托盘菜单点「退出」可彻底关闭。");
        if changed {
            crate::preferences::save(SETTINGS, &enabled)?;
            self.enabled = enabled;
            if !enabled {
                remove_icon(self.hwnd, &self.tray);
            }
        }
        Ok(())
    }

    /// A close is only intercepted when a usable native tray icon exists.
    pub(super) fn keep_on_close(&mut self) -> bool {
        if self.hwnd.is_null()
            || !keep_running(self.enabled, self.tray.quitting.get(), regular_client())
        {
            return false;
        }
        if !self.subclassed {
            let context = Rc::as_ptr(&self.tray) as usize;
            self.subclassed =
                unsafe { SetWindowSubclass(self.hwnd, Some(tray_callback), SUBCLASS, context) }
                    != 0;
        }
        self.subclassed && add_icon(self.hwnd, &self.tray)
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        if self.subclassed {
            remove_icon(self.hwnd, &self.tray);
            unsafe { RemoveWindowSubclass(self.hwnd, Some(tray_callback), SUBCLASS) };
        }
    }
}

fn regular_client() -> bool {
    !crate::service::is_host() && !crate::admin::elevated() && !crate::desktop::is_system()
}

fn icon_data(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: CALLBACK,
        ..Default::default()
    };
    for (to, from) in data.szTip.iter_mut().zip("GDesk".encode_utf16()) {
        *to = from;
    }
    unsafe {
        // These icons are borrowed from the eframe window class or the system.
        data.hIcon = GetClassLongPtrW(hwnd, GCLP_HICON) as _;
        if data.hIcon.is_null() {
            data.hIcon = LoadIconW(std::ptr::null_mut(), IDI_APPLICATION);
        }
    }
    data
}

fn add_icon(hwnd: HWND, state: &TrayState) -> bool {
    if !state.icon.get() {
        let data = icon_data(hwnd);
        state
            .icon
            .set(!data.hIcon.is_null() && unsafe { Shell_NotifyIconW(NIM_ADD, &data) } != 0);
    }
    state.icon.get()
}

fn remove_icon(hwnd: HWND, state: &TrayState) {
    if state.icon.replace(false) {
        unsafe { Shell_NotifyIconW(NIM_DELETE, &icon_data(hwnd)) };
    }
}

fn restore(hwnd: HWND) {
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindowAsync(hwnd, SW_RESTORE);
        } else if IsWindowVisible(hwnd) == 0 {
            ShowWindowAsync(hwnd, SW_SHOW);
        }
        if SetForegroundWindow(hwnd) == 0 {
            FlashWindow(hwnd, 1);
        }
    }
}

fn menu(hwnd: HWND, state: &TrayState) {
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            restore(hwnd);
            return;
        }
        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        AppendMenuW(menu, MF_STRING, OPEN, windows_sys::core::w!("打开 GDesk"));
        AppendMenuW(menu, MF_STRING, EXIT, windows_sys::core::w!("退出"));
        let _ = SetForegroundWindow(hwnd);
        let choice = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
            at.x,
            at.y,
            0,
            hwnd,
            std::ptr::null(),
        ) as usize;
        let _ = DestroyMenu(menu);
        let _ = PostMessageW(hwnd, WM_NULL, 0, 0);
        match choice {
            OPEN => restore(hwnd),
            EXIT => {
                state.quitting.set(true);
                restore(hwnd);
                let _ = PostMessageW(hwnd, WM_CLOSE, 0, 0);
            }
            _ => {}
        }
    }
}

unsafe extern "system" fn tray_callback(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _: usize,
    context: usize,
) -> LRESULT {
    // A native menu can run a nested message loop. Keep state alive even if
    // that loop destroys the window before the callback returns.
    let state = unsafe {
        let pointer = context as *const TrayState;
        Rc::increment_strong_count(pointer);
        Rc::from_raw(pointer)
    };
    if message == CALLBACK && wparam == TRAY_ICON as usize {
        match lparam as u32 {
            WM_LBUTTONUP | WM_LBUTTONDBLCLK => restore(hwnd),
            WM_RBUTTONUP | WM_CONTEXTMENU => menu(hwnd, &state),
            _ => {}
        }
        return 0;
    }
    if message == state.taskbar_created && message != 0 && state.icon.replace(false) {
        // Explorer can restart while the main window is hidden.
        if !add_icon(hwnd, &state) {
            restore(hwnd);
        }
    }
    if message == WM_NCDESTROY {
        remove_icon(hwnd, &state);
        unsafe { RemoveWindowSubclass(hwnd, Some(tray_callback), SUBCLASS) };
    }
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires a Windows Explorer notification area in the current interactive session"]
    fn windows_tray_icon_reopens_the_same_window() -> anyhow::Result<()> {
        struct TestWindow(HWND);
        impl Drop for TestWindow {
            fn drop(&mut self) {
                unsafe { DestroyWindow(self.0) };
            }
        }
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                windows_sys::core::w!("STATIC"),
                windows_sys::core::w!("GDesk tray self-test"),
                WS_POPUP,
                4,
                4,
                96,
                40,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        anyhow::ensure!(!hwnd.is_null(), "could not create a synthetic root window");
        let _window = TestWindow(hwnd);
        let mut background = Background {
            hwnd,
            tray: Rc::new(TrayState {
                icon: Cell::new(false),
                quitting: Cell::new(false),
                taskbar_created: 0,
            }),
            enabled: true,
            subclassed: false,
        };
        anyhow::ensure!(
            background.keep_on_close(),
            "Explorer tray unavailable or not an ordinary user process"
        );
        unsafe {
            SendMessageW(hwnd, CALLBACK, TRAY_ICON as usize, WM_LBUTTONUP as LPARAM);
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(600);
            let mut msg = MSG::default();
            while IsWindowVisible(hwnd) == 0 && std::time::Instant::now() < deadline {
                while PeekMessageW(&mut msg, hwnd, 0, 0, PM_REMOVE) != 0 {
                    DispatchMessageW(&msg);
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            anyhow::ensure!(
                IsWindowVisible(hwnd) != 0,
                "tray click did not show the original HWND"
            );
        }
        background.tray.quitting.set(true);
        assert!(!background.keep_on_close());
        Ok(())
    }

    #[test]
    fn background_is_opt_in_and_never_swallow_an_explicit_exit() {
        assert!(keep_running(true, false, true));
        assert!(!keep_running(false, false, true));
        assert!(!keep_running(true, true, true));
        assert!(!keep_running(true, false, false));
    }
}

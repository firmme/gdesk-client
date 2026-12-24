//! Non-activating local stop control. Win32 buttons notify their parent with
//! WM_COMMAND/BN_CLICKED (including keyboard/UI Automation's invoke). Many
//! messages are sent synchronously, so peeking for a queued mouse-up is not a
//! reliable cancellation signal.
use super::*;
use windows_sys::Win32::{
    System::LibraryLoader::GetModuleHandleW, UI::Input::KeyboardAndMouse::GetCapture,
};

const BUTTON_ID: i32 = 1001;
const CLASS: &str = "GDeskControlNoticeHost";
struct Notice(HWND);

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_MOUSEACTIVATE => MA_NOACTIVATE as _,
            WM_COMMAND
                if w as u16 == BUTTON_ID as u16
                    && (w >> 16) as u16 == BN_CLICKED as u16
                    && l != 0
                    && l as HWND == GetDlgItem(hwnd, BUTTON_ID) =>
            {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 1);
                0
            }
            WM_CLOSE => {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 1);
                0
            }
            _ => DefWindowProcW(hwnd, msg, w, l),
        }
    }
}
impl Notice {
    fn open(name: &str, show: bool) -> Option<Self> {
        unsafe {
            let instance = GetModuleHandleW(null());
            let class = wide(CLASS);
            // May be called again for successive sessions; class registration is process-wide.
            if RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(proc),
                hInstance: instance,
                lpszClassName: class.as_ptr(),
                ..Default::default()
            }) == 0
                && GetLastError() != ERROR_CLASS_ALREADY_EXISTS
            {
                return None;
            }
            let title = wide("GDesk 远程访问");
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                20,
                50,
                312,
                34,
                null_mut(),
                null_mut(),
                instance,
                null(),
            );
            if hwnd.is_null() {
                return None;
            }
            let notice = Self(hwnd);
            let name: String = name.chars().filter(|c| !c.is_control()).take(9).collect();
            let text = wide(&format!(
                "{} 正在控制本机  ·  断开",
                name.replace('&', "&&")
            ));
            let b = CreateWindowExW(
                0,
                wide("BUTTON").as_ptr(),
                text.as_ptr(),
                WS_CHILD | WS_VISIBLE | BS_PUSHBUTTON as u32,
                0,
                0,
                312,
                34,
                hwnd,
                BUTTON_ID as usize as _,
                instance,
                null(),
            );
            if b.is_null() {
                return None;
            }
            if show {
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
            Some(notice)
        }
    }
    fn invoked(&self) -> bool {
        unsafe { GetWindowLongPtrW(self.0, GWLP_USERDATA) != 0 }
    }
    fn in_use(&self) -> bool {
        unsafe {
            let child = GetDlgItem(self.0, BUTTON_ID);
            if !child.is_null() && GetCapture() == child {
                return true;
            }
            let mut p = POINT::default();
            GetCursorPos(&mut p) != 0
                && matches!(WindowFromPoint(p),h if h==self.0 || (!child.is_null()&&h==child))
        }
    }
}
impl Drop for Notice {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.0);
        }
    }
}

pub(super) fn run(state: crate::Shared) {
    std::thread::spawn(move || unsafe {
        let mut current = None;
        let mut window: Option<Notice> = None;
        let mut started = std::time::Instant::now();
        loop {
            let active = state.lock().unwrap().controller.clone();
            if current != active {
                // Discard any stale action with its own old HWND, never apply it
                // to the session which has just taken its place.
                window = None;
                current = active;
                started = std::time::Instant::now();
                if let Some((sid, name)) = &current {
                    window = Notice::open(name, true);
                    if window.is_none() {
                        crate::note(&state, "无法显示控制提示，已断开桌面");
                        crate::remove_session(&state, sid);
                    }
                }
            }
            // First dispatch queued clicks, and only then consider timeout.
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if let Some(notice) = &window {
                if notice.invoked() {
                    if let Some((sid, _)) = &current {
                        crate::remove_session(&state, sid);
                    }
                    window = None;
                } else if started.elapsed() >= Duration::from_secs(10) && !notice.in_use() {
                    window = None;
                }
            }
            std::thread::sleep(Duration::from_millis(if window.is_some() {
                16
            } else {
                150
            }));
        }
    });
}

#[test]
fn native_stop_accepts_button_invoke_and_sent_close_without_polling_mouse_up() {
    for close in [false, true] {
        let n = Notice::open("GDesk QA", false).expect("test-owned hidden notification window");
        unsafe {
            let b = GetDlgItem(n.0, BUTTON_ID);
            assert!(!b.is_null());
            SendMessageW(n.0, WM_COMMAND, BUTTON_ID as _, 0); // not a notification from our button
            assert!(!n.invoked());
            if close {
                SendMessageW(n.0, WM_CLOSE, 0, 0);
            } else {
                SendMessageW(b, BM_CLICK, 0, 0);
            }
            assert!(n.invoked(), "native action not delivered (close={close})");
        }
    }
}

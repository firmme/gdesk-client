pub(crate) fn opened(target: &str, port: u16) {
    #[cfg(all(any(windows, target_os = "macos"), not(test)))]
    {
        let target: String = target.chars().filter(|c| !c.is_control()).take(100).collect();
        platform::post(format!("远端设备已开启端口映射：{target}:{port}"));
    }
    #[cfg(any(test, not(any(windows, target_os = "macos"))))]
    let _ = (target, port);
}

#[cfg(target_os = "macos")]
pub(crate) fn request_permission() {
    unsafe extern "C" {
        fn gd_port_notice_permission();
    }
    unsafe { gd_port_notice_permission() };
}

#[cfg(all(target_os = "macos", not(test)))]
mod platform {
    pub(super) fn post(body: String) {
        unsafe extern "C" {
            fn gd_port_notice_post(body: *const std::ffi::c_char);
        }
        if let Ok(body) = std::ffi::CString::new(body) {
            unsafe { gd_port_notice_post(body.as_ptr()) };
        }
    }
}

#[cfg(all(windows, not(test)))]
mod platform {
    use std::{ptr::null_mut, sync::{OnceLock, mpsc}, time::Duration};
    use windows_sys::Win32::{
        UI::{
            Shell::{NIF_ICON, NIF_INFO, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY,
                NOTIFYICONDATAW, Shell_NotifyIconW},
            WindowsAndMessaging::*,
        },
    };

    pub(super) fn post(body: String) {
        static QUEUE: OnceLock<mpsc::SyncSender<String>> = OnceLock::new();
        let queue = QUEUE.get_or_init(|| {
            let (tx, rx) = mpsc::sync_channel(16);
            let _ = std::thread::Builder::new().name("gdesk-port-notice".into()).spawn(move || {
                while let Ok(body) = rx.recv() {
                    unsafe { notify(body, &rx) };
                }
            });
            tx
        });
        let _ = queue.try_send(body);
    }

    fn copy_wide(buf: &mut [u16], text: &str) {
        let end = buf.len() - 1;
        buf.fill(0);
        for (dest, unit) in buf[..end].iter_mut().zip(text.encode_utf16()) {
            *dest = unit;
        }
    }

    unsafe fn notify(mut body: String, rx: &mpsc::Receiver<String>) {
        unsafe {
            let hwnd = CreateWindowExW(0, windows_sys::core::w!("STATIC"), windows_sys::core::w!("GDesk"),
                WS_POPUP, 0, 0, 0, 0, null_mut(), null_mut(), null_mut(), null_mut());
            if hwnd.is_null() {
                return;
            }
            let mut data = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: hwnd,
                uID: 1,
                uFlags: NIF_ICON | NIF_TIP,
                hIcon: LoadIconW(null_mut(), IDI_APPLICATION),
                dwInfoFlags: NIIF_INFO,
                ..Default::default()
            };
            copy_wide(&mut data.szTip, "GDesk");
            if Shell_NotifyIconW(NIM_ADD, &data) != 0 {
                loop {
                    data.uFlags = NIF_INFO;
                    copy_wide(&mut data.szInfoTitle, "GDesk · 端口映射");
                    copy_wide(&mut data.szInfo, &body);
                    Shell_NotifyIconW(NIM_MODIFY, &data);
                    match rx.recv_timeout(Duration::from_secs(12)) {
                        Ok(next) => body = next,
                        Err(_) => break,
                    }
                }
                Shell_NotifyIconW(NIM_DELETE, &data);
            }
            DestroyWindow(hwnd);
        }
    }
}

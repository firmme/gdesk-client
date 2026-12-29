//! Privacy screen ("隐私屏"): covers every physical monitor on the controlled
//! host with a fullscreen topmost notice ("正在远程控制") while excluding the
//! overlay from screen capture (Windows `WDA_EXCLUDEFROMCAPTURE`, macOS
//! ScreenCaptureKit `excludingWindows`). Remote input passes through to the
//! underlying desktop; a physical local shortcut locks and ends the session.
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::watch;

/// Tag placed on remotely injected events so the local exit handler
/// ignores input coming from the remote controller.
pub const REMOTE_INPUT_TAG: usize = 0x4744_534B;

/// Lock the local workstation / screen after a remote session ends.
pub fn lock_screen() -> Result<()> {
    lock_screen_with_origin(true)
}

fn lock_screen_with_origin(remote: bool) -> Result<()> {
    #[cfg(target_os = "macos")]
    let _ = remote;
    #[cfg(windows)]
    {
        #[link(name = "user32")]
        unsafe extern "system" {
            fn LockWorkStation() -> windows_sys::core::BOOL;
        }
        let marker = remote.then(|| crate::remote_lock::Attempt::begin("disconnect")).flatten();
        if unsafe { LockWorkStation() } == 0 {
            let error = std::io::Error::last_os_error();
            if let Some(marker) = marker { marker.cancel(); }
            return Err(error.into());
        }

        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn uh_lock_screen() -> bool;
        }
        if unsafe { uh_lock_screen() } {
            Ok(())
        } else {
            anyhow::bail!("无法锁定 macOS 屏幕")
        }
    }
}

/// The local emergency exit must lock even if the viewer's lock preference is off.
pub async fn lock_for_local_exit() -> Result<()> {
    lock_and_wait(false).await
}

pub async fn lock_for_remote_exit() -> Result<()> {
    lock_and_wait(true).await
}

async fn lock_and_wait(remote: bool) -> Result<()> {
    lock_screen_with_origin(remote)?;
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::RemoteDesktop::*;
        fn locked() -> bool {
            unsafe {
                let mut bytes = 0;
                let mut buffer = std::ptr::null_mut();
                if WTSQuerySessionInformationW(
                    std::ptr::null_mut(),
                    WTS_CURRENT_SESSION,
                    WTSSessionInfoEx,
                    &mut buffer,
                    &mut bytes,
                ) == 0 || buffer.is_null()
                {
                    return false;
                }
                let result = bytes as usize >= std::mem::size_of::<WTSINFOEXW>() && {
                    let info = &*buffer.cast::<WTSINFOEXW>();
                    info.Level == 1
                        && info.Data.WTSInfoExLevel1.SessionFlags == WTS_SESSIONSTATE_LOCK as i32
                };
                WTSFreeMemory(buffer.cast());
                result
            }
        }
        let until = tokio::time::Instant::now() + Duration::from_secs(3);
        while !locked() {
            anyhow::ensure!(tokio::time::Instant::now() < until, "Windows 未确认已锁屏");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MonitorRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub primary: bool,
}

/// Overlay background RGB color (dark slate `#0F172A`).
/// Deliberately non-black so occlusion verification can distinguish a leaked
/// overlay (`#0F172A`) from a `WDA_MONITOR`-style black block (`#000000`).
const OVERLAY_R: u8 = 15;
const OVERLAY_G: u8 = 23;
const OVERLAY_B: u8 = 42;

/// BT.709 limited-range YUV approximation of `(OVERLAY_R, OVERLAY_G, OVERLAY_B)`.
/// Matches `capture.hlsl`:
///   Y = 16 + (0.2126*R + 0.7152*G + 0.0722*B) * (219/255)
///   U = 128 + (-0.1146*R - 0.3854*G + 0.5000*B) * (224/255)
///   V = 128 + (0.5000*R - 0.4542*G - 0.0458*B) * (224/255)
const OVERLAY_Y: u8 = 35;
const OVERLAY_U: u8 = 137;
const OVERLAY_V: u8 = 124;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrameOcclusionStats {
    pub black_ratio: f32,
    pub overlay_ratio: f32,
}

/// Compute the fraction of pixels in a packed NV12/I420-like frame (Y plane
/// `w*h` followed by interleaved UV plane `w*h/2`, matching `dxgi.rs` and
/// `macos/video.rs`) that look like pure black (`Y <= 18, U/V ≈ 128`) or the
/// privacy overlay's background color.
pub fn analyze_nv12_frame(frame: &[u8], w: usize, h: usize) -> Option<FrameOcclusionStats> {
    let y_len = w.checked_mul(h)?;
    let uv_len = w.checked_mul(h / 2)?;
    if w < 2 || h < 2 || frame.len() < y_len + uv_len {
        return None;
    }
    let y_plane = &frame[..y_len];
    let uv_plane = &frame[y_len..y_len + uv_len];
    let step_x = (w / 64).max(2) & !1;
    let step_y = (h / 36).max(2) & !1;
    let mut total = 0u32;
    let mut black = 0u32;
    let mut overlay = 0u32;
    let mut row = 0;
    while row < h {
        let mut col = 0;
        let uv_row = (row / 2) * w;
        while col < w {
            let y = y_plane[row * w + col];
            let uv_idx = uv_row + (col & !1);
            let u = uv_plane[uv_idx];
            let v = uv_plane[uv_idx + 1];
            total += 1;
            if y <= 18 && u.abs_diff(128) <= 4 && v.abs_diff(128) <= 4 {
                black += 1;
            }
            if y.abs_diff(OVERLAY_Y) <= 6
                && u.abs_diff(OVERLAY_U) <= 6
                && v.abs_diff(OVERLAY_V) <= 6
            {
                overlay += 1;
            }
            col += step_x;
        }
        row += step_y;
    }
    if total == 0 {
        return None;
    }
    Some(FrameOcclusionStats {
        black_ratio: black as f32 / total as f32,
        overlay_ratio: overlay as f32 / total as f32,
    })
}

#[test]
fn privacy_sampling_does_not_retain_raw_buffers() {
    use std::sync::Arc;
    let w = 1920;
    let h = 1080;
    let mut data = vec![128; w * h * 3 / 2];
    data[..w*h].fill(16);
    let frame = Arc::new(data);
    let (tx, rx) = watch::channel(None);
    tx.send_replace(analyze_nv12_frame(&frame, w, h));
    assert_eq!(Arc::strong_count(&frame), 1);
    assert!(rx.borrow().unwrap().black_ratio > 0.99);
    assert!(Arc::try_unwrap(frame).is_ok());
}

#[test]
#[ignore = "synthetic raw-buffer allocation and privacy sampling A/B"]
fn privacy_buffer_reuse_benchmark() {
    use std::{hint::black_box, sync::Arc, time::Instant};
    let w = 3840;
    let h = 2160;
    let size = w*h*3/2;
    for retain_full in [true, false] {
        let mut next = vec![128u8; size];
        let mut last = Arc::new(vec![128u8; size]);
        let mut mirror = Some(last.clone());
        let mut allocations = 0;
        let start = Instant::now();
        for i in 0..180 {
            next.fill((i % 200 + 16) as u8);
            let new = Arc::new(std::mem::take(&mut next));
            let old = std::mem::replace(&mut last, new);
            if retain_full {
                // The old watch value still references the previous frame
                // when the capture producer attempts to reclaim it.
                next = Arc::try_unwrap(old).unwrap_or_else(|_| {
                    allocations += 1;
                    vec![0; size]
                });
                mirror = Some(last.clone());
                black_box(&mirror);
            } else {
                mirror = None;
                black_box(analyze_nv12_frame(&last, w, h));
                next = Arc::try_unwrap(old).unwrap_or_else(|_| {
                    allocations += 1;
                    vec![0; size]
                });
            }
            black_box(&next);
        }
        black_box(mirror);
        eprintln!("{}: {} new buffers; {:.1} MiB allocated; {} ms", if retain_full {"raw-frame mirror"} else {"stats only"}, allocations, (size*allocations) as f64 / 1048576., start.elapsed().as_millis());
    }
}

/// Evaluate whether enabling the privacy overlay caused the captured stream to
/// turn into a black block or capture the overlay itself.
pub fn verify_nv12_not_occluded(
    before: Option<FrameOcclusionStats>,
    after: Option<FrameOcclusionStats>,
) -> Result<()> {
    let Some(after) = after else {
        return Ok(());
    };
    let before = before.unwrap_or_default();
    if after.black_ratio >= 0.95 && before.black_ratio < 0.90 {
        anyhow::bail!("隐私屏校验失败：DXGI 采集到黑屏遮挡，已自动取消");
    }
    if after.overlay_ratio >= 0.75 && before.overlay_ratio < 0.50 {
        anyhow::bail!("隐私屏校验失败：遮罩窗口被采集进视频流，已自动取消");
    }
    Ok(())
}

/// Evaluate RGB probe points sampled before and after showing the overlay.
pub fn verify_rgb_probes_not_occluded(before: &[[u8; 3]], after: &[[u8; 3]]) -> Result<()> {
    if after.is_empty() || before.len() != after.len() {
        return Ok(());
    }
    let is_black = |p: &[u8; 3]| p[0] <= 2 && p[1] <= 2 && p[2] <= 2;
    let is_overlay = |p: &[u8; 3]| {
        p[0].abs_diff(OVERLAY_R) <= 4
            && p[1].abs_diff(OVERLAY_G) <= 4
            && p[2].abs_diff(OVERLAY_B) <= 4
    };
    let total = after.len() as f32;
    let before_black = before.iter().filter(|p| is_black(p)).count() as f32 / total;
    let after_black = after.iter().filter(|p| is_black(p)).count() as f32 / total;
    if after_black >= 0.95 && before_black < 0.90 {
        anyhow::bail!("隐私屏校验失败：采集画面出现黑块，已自动取消");
    }
    let before_overlay = before.iter().filter(|p| is_overlay(p)).count() as f32 / total;
    let after_overlay = after.iter().filter(|p| is_overlay(p)).count() as f32 / total;
    if after_overlay >= 0.75 && before_overlay < 0.50 {
        anyhow::bail!("隐私屏校验失败：采集画面包含遮罩提示，已自动取消");
    }
    Ok(())
}

/// Active privacy screen guard. Dropping it immediately removes all overlays.
pub struct Guard {
    #[cfg(windows)]
    inner: Option<win::Active>,
    #[cfg(target_os = "macos")]
    inner: Option<mac::Active>,
    loss_rx: watch::Receiver<Option<String>>,
}

impl Guard {
    /// Fires if the overlay is forcibly lost at runtime (e.g. a newly attached
    /// monitor could not be covered cleanly).
    pub fn loss_receiver(&self) -> watch::Receiver<Option<String>> {
        self.loss_rx.clone()
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        #[cfg(windows)]
        if let Some(active) = self.inner.take() {
            active.close();
        }
        #[cfg(target_os = "macos")]
        if let Some(active) = self.inner.take() {
            active.close();
        }
    }
}

/// Enable the privacy screen across all physical monitors.
///
/// Sampled capture statistics let Windows verify the live DXGI stream
/// without retaining a second full raw frame.
pub async fn enable(
    on_disconnect: Arc<dyn Fn() + Send + Sync>,
    latest_frame: Option<watch::Receiver<Option<FrameOcclusionStats>>>,
) -> Result<Guard> {
    #[cfg(windows)]
    {
        win::enable(on_disconnect, latest_frame).await
    }
    #[cfg(target_os = "macos")]
    {
        let _ = latest_frame;
        mac::enable(on_disconnect).await
    }
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::ptr::{null, null_mut};
    use std::sync::{OnceLock, mpsc as std_mpsc};
    use windows_sys::Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
        UI::WindowsAndMessaging::*,
    };

    use std::cell::Cell;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey,
    };

    const WM_LOCAL_STOP: u32 = WM_APP + 2;
    const HOTKEYS: [(u32, &str); 3] = [(0x79, "F10"), (0x7A, "F11"), (0x7B, "F12")];
    const HOLD: Duration = Duration::from_secs(3);

    #[derive(Clone, Copy, Default)]
    struct Keys {
        key: u32,
        held: u8,
        escape: Option<Instant>,
    }

    impl Keys {
        fn event(&mut self, key: u32, down: bool, flags: u32, extra: usize, now: Instant) -> bool {
            if flags & (LLKHF_INJECTED | LLKHF_LOWER_IL_INJECTED) != 0 || extra == REMOTE_INPUT_TAG {
                return false;
            }
            let bit = match key {
                0xA2 => 1, 0xA3 => 2, 0xA4 => 4, 0xA5 => 8, _ => 0,
            };
            if down { self.held |= bit; } else { self.held &= !bit; }
            if key == 0x1B {
                if down { self.escape.get_or_insert(now); } else { self.escape = None; }
            }
            down && self.key != 0 && key == self.key && self.held & 3 != 0 && self.held & 12 != 0
        }
    }

    thread_local! {
        static KEYS: Cell<Keys> = Cell::new(Keys::default());
        static SHORTCUT: Cell<Option<&'static str>> = const { Cell::new(None) };
    }

    unsafe extern "system" fn key_hook(code: i32, msg: WPARAM, data: LPARAM) -> LRESULT {
        if code == HC_ACTION as i32 {
            let key = unsafe { &*(data as *const KBDLLHOOKSTRUCT) };
            let down = msg == WM_KEYDOWN as WPARAM || msg == WM_SYSKEYDOWN as WPARAM;
            let stop = KEYS.with(|state| {
                let mut keys = state.get();
                let stop = keys.event(key.vkCode, down, key.flags, key.dwExtraInfo, Instant::now());
                state.set(keys);
                stop
            });
            if stop {
                unsafe { PostThreadMessageW(GetCurrentThreadId(), WM_LOCAL_STOP, 0, 0); }
                return 1;
            }
        }
        unsafe { CallNextHookEx(null_mut(), code, msg, data) }
    }

    struct ExitKeys {
        hook: HHOOK,
        reserved: bool,
    }

    impl ExitKeys {
        fn install() -> Result<Self> {
            let selected = HOTKEYS.iter().find(|&&(key, _)| unsafe {
                RegisterHotKey(null_mut(), 1, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, key) != 0
            });
            SHORTCUT.set(selected.map(|&(_, label)| label));
            KEYS.set(Keys { key: selected.map_or(0, |&(key, _)| key), ..Keys::default() });
            let hook = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(key_hook), GetModuleHandleW(null()), 0) };
            let guard = Self { hook, reserved: selected.is_some() };
            anyhow::ensure!(!hook.is_null(), "无法启用本机退出键：{}", std::io::Error::last_os_error());
            Ok(guard)
        }
    }

    impl Drop for ExitKeys {
        fn drop(&mut self) {
            unsafe {
                if !self.hook.is_null() { UnhookWindowsHookEx(self.hook); }
                if self.reserved { UnregisterHotKey(null_mut(), 1); }
            }
        }
    }

    #[test]
    fn privacy_exit_accepts_only_physical_keys() {
        let now = Instant::now();
        let mut keys = Keys { key: 0x7A, ..Default::default() };
        keys.event(0xA2, true, LLKHF_INJECTED, 0, now);
        keys.event(0xA4, true, LLKHF_INJECTED, 0, now);
        assert!(!keys.event(0x7A, true, 0, 0, now));
        keys.event(0xA2, true, 0, 0, now);
        keys.event(0xA4, true, 0, 0, now);
        assert!(!keys.event(0x7A, true, 0, REMOTE_INPUT_TAG, now));
        assert!(!keys.event(0x7A, true, LLKHF_INJECTED, 0, now));
        assert!(keys.event(0x7A, true, 0, 0, now));
        keys.event(0x1B, true, LLKHF_INJECTED, 0, now);
        assert!(keys.escape.is_none());
        keys.event(0x1B, true, 0, 0, now);
        keys.event(0x1B, true, 0, 0, now + Duration::from_secs(1));
        assert_eq!(keys.escape, Some(now));
        keys.event(0x1B, false, 0, 0, now + HOLD);
        assert!(keys.escape.is_none());
    }


    const WM_PRIVACY_CLOSE: u32 = WM_APP + 1;
    const NOTICE_WIDTH: i32 = 420;
    const NOTICE_HEIGHT: i32 = 44;

    const OVERLAY_CLASS: &str = "GDeskPrivacyOverlayWindow";
    const NOTICE_CLASS: &str = "GDeskPrivacyExitNotice";

    struct OverlayState {
        monitors: Vec<MonitorRect>,
        overlays: Vec<HWND>,
        exit_notice: HWND,
        on_disconnect: Arc<dyn Fn() + Send + Sync>,
        disconnected: Arc<AtomicBool>,
        loss_tx: watch::Sender<Option<String>>,
    }

    pub(super) struct Active {
        thread_id: u32,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl Active {
        pub(super) fn close(mut self) {
            unsafe {
                PostThreadMessageW(self.thread_id, WM_PRIVACY_CLOSE, 0, 0);
            }
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }

    pub fn enumerate_monitors() -> Result<Vec<MonitorRect>> {
        unsafe extern "system" fn callback(
            hmon: HMONITOR,
            _hdc: HDC,
            _rect: *mut RECT,
            lparam: LPARAM,
        ) -> windows_sys::core::BOOL {
            let list = unsafe { &mut *(lparam as *mut Vec<MonitorRect>) };
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if unsafe { GetMonitorInfoW(hmon, &mut info) } != 0 {
                let r = info.rcMonitor;
                let w = r.right - r.left;
                let h = r.bottom - r.top;
                if w > 0 && h > 0 {
                    list.push(MonitorRect {
                        x: r.left,
                        y: r.top,
                        w,
                        h,
                        primary: (info.dwFlags & MONITORINFOF_PRIMARY) != 0,
                    });
                }
            }
            1
        }
        let mut monitors: Vec<MonitorRect> = Vec::new();
        let ok = unsafe {
            EnumDisplayMonitors(
                null_mut(),
                null_mut(),
                Some(callback),
                (&mut monitors as *mut Vec<MonitorRect>) as LPARAM,
            )
        };
        anyhow::ensure!(ok != 0 && !monitors.is_empty(), "未检测到可用实体显示器");
        monitors.sort_by_key(|m| (!m.primary, m.x, m.y));
        Ok(monitors)
    }

    fn colorref(r: u8, g: u8, b: u8) -> u32 {
        (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
    }

    fn ensure_classes() -> Result<()> {
        static REGISTERED: OnceLock<std::result::Result<(), String>> = OnceLock::new();
        let res = REGISTERED.get_or_init(|| unsafe {
            let hinst = GetModuleHandleW(null());
            let overlay_name = crate::desktop::wide(OVERLAY_CLASS);
            let overlay_wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(overlay_wnd_proc),
                hInstance: hinst,
                hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                lpszClassName: overlay_name.as_ptr(),
                ..Default::default()
            };
            if RegisterClassExW(&overlay_wc) == 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() != Some(ERROR_CLASS_ALREADY_EXISTS as i32) {
                    return Err(format!("注册隐私屏窗口类失败: {err}"));
                }
            }

            let notice_name = crate::desktop::wide(NOTICE_CLASS);
            let notice_wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(notice_wnd_proc),
                hInstance: hinst,
                hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                lpszClassName: notice_name.as_ptr(),
                ..Default::default()
            };
            if RegisterClassExW(&notice_wc) == 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() != Some(ERROR_CLASS_ALREADY_EXISTS as i32) {
                    return Err(format!("注册退出提示类失败: {err}"));
                }
            }
            Ok(())
        });
        res.clone().map_err(anyhow::Error::msg)
    }

    unsafe extern "system" fn overlay_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe {
            match msg {
                WM_NCHITTEST => HTTRANSPARENT as LRESULT,
                WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
                WM_ERASEBKGND => 1,
                WM_PAINT => {
                    let mut ps = PAINTSTRUCT::default();
                    let hdc = BeginPaint(hwnd, &mut ps);
                    if !hdc.is_null() {
                        let mut rc = RECT::default();
                        GetClientRect(hwnd, &mut rc);
                        let bg = CreateSolidBrush(colorref(OVERLAY_R, OVERLAY_G, OVERLAY_B));
                        FillRect(hdc, &rc, bg);
                        DeleteObject(bg as _);

                        let w = rc.right - rc.left;
                        let h = rc.bottom - rc.top;
                        let cx = rc.left + w / 2;
                        let cy = rc.top + h / 2;

                        // Subtle center card
                        let card_w = 520.min(w - 48).max(260);
                        let card_h = 220;
                        let card_brush = CreateSolidBrush(colorref(30, 41, 59));
                        let card_pen = CreatePen(PS_SOLID, 1, colorref(51, 65, 85));
                        let old_brush = SelectObject(hdc, card_brush as _);
                        let old_pen = SelectObject(hdc, card_pen as _);
                        RoundRect(
                            hdc,
                            cx - card_w / 2,
                            cy - card_h / 2 - 12,
                            cx + card_w / 2,
                            cy + card_h / 2 + 24,
                            18,
                            18,
                        );
                        SelectObject(hdc, old_brush);
                        SelectObject(hdc, old_pen);
                        DeleteObject(card_brush as _);
                        DeleteObject(card_pen as _);

                        SetBkMode(hdc, TRANSPARENT as i32);

                        let font_name = crate::desktop::wide("Microsoft YaHei UI");
                        let title_font = CreateFontW(
                            -34,
                            0,
                            0,
                            0,
                            FW_BOLD as i32,
                            0,
                            0,
                            0,
                            DEFAULT_CHARSET as u32,
                            OUT_DEFAULT_PRECIS as u32,
                            CLIP_DEFAULT_PRECIS as u32,
                            CLEARTYPE_QUALITY as u32,
                            FF_DONTCARE as u32,
                            font_name.as_ptr(),
                        );
                        let old_font = SelectObject(hdc, title_font as _);
                        SetTextColor(hdc, colorref(248, 250, 252));
                        let mut title_rc = RECT {
                            left: cx - card_w / 2 + 24,
                            top: cy - 86,
                            right: cx + card_w / 2 - 24,
                            bottom: cy - 34,
                        };
                        let title = crate::desktop::wide("正在远程控制");
                        DrawTextW(
                            hdc,
                            title.as_ptr(),
                            -1,
                            &mut title_rc,
                            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                        );
                        SelectObject(hdc, old_font);
                        DeleteObject(title_font as _);

                        let sub_font = CreateFontW(
                            -16,
                            0,
                            0,
                            0,
                            FW_NORMAL as i32,
                            0,
                            0,
                            0,
                            DEFAULT_CHARSET as u32,
                            OUT_DEFAULT_PRECIS as u32,
                            CLIP_DEFAULT_PRECIS as u32,
                            CLEARTYPE_QUALITY as u32,
                            FF_DONTCARE as u32,
                            font_name.as_ptr(),
                        );
                        let old_font = SelectObject(hdc, sub_font as _);
                        SetTextColor(hdc, colorref(148, 163, 184));
                        let mut sub_rc = RECT {
                            left: cx - card_w / 2 + 24,
                            top: cy - 28,
                            right: cx + card_w / 2 - 24,
                            bottom: cy + 28,
                        };
                        let sub = crate::desktop::wide(
                            "隐私屏已开启 · 断开远程后本地桌面将立即恢复",
                        );
                        DrawTextW(
                            hdc,
                            sub.as_ptr(),
                            -1,
                            &mut sub_rc,
                            DT_CENTER | DT_WORDBREAK,
                        );
                        SelectObject(hdc, old_font);
                        DeleteObject(sub_font as _);
                    }
                    EndPaint(hwnd, &ps);
                    0
                }
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            }
        }
    }

    unsafe extern "system" fn notice_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe {
            match msg {
                WM_NCHITTEST => HTTRANSPARENT as LRESULT,
                WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
                WM_ERASEBKGND => 1,
                WM_PAINT => {
                    let mut ps = PAINTSTRUCT::default();
                    let hdc = BeginPaint(hwnd, &mut ps);
                    if !hdc.is_null() {
                        let mut rc = RECT::default();
                        GetClientRect(hwnd, &mut rc);
                        let bg = CreateSolidBrush(colorref(51, 65, 85));
                        let pen = CreatePen(PS_SOLID, 1, colorref(71, 85, 105));
                        let old_b = SelectObject(hdc, bg as _);
                        let old_p = SelectObject(hdc, pen as _);
                        RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, 10, 10);
                        SelectObject(hdc, old_b);
                        SelectObject(hdc, old_p);
                        DeleteObject(bg as _);
                        DeleteObject(pen as _);

                        SetBkMode(hdc, TRANSPARENT as i32);
                        SetTextColor(hdc, colorref(255, 255, 255));
                        let font_name = crate::desktop::wide("Microsoft YaHei UI");
                        let font = CreateFontW(
                            -17,
                            0,
                            0,
                            0,
                            FW_SEMIBOLD as i32,
                            0,
                            0,
                            0,
                            DEFAULT_CHARSET as u32,
                            OUT_DEFAULT_PRECIS as u32,
                            CLIP_DEFAULT_PRECIS as u32,
                            CLEARTYPE_QUALITY as u32,
                            FF_DONTCARE as u32,
                            font_name.as_ptr(),
                        );
                        let old_font = SelectObject(hdc, font as _);
                        let text = SHORTCUT.get().map_or_else(
                            || "本机长按 Esc 3 秒结束远程并锁屏".to_owned(),
                            |key| format!("本机 Ctrl + Alt + {key} 或长按 Esc 3 秒结束远程并锁屏"),
                        );
                        let label = crate::desktop::wide(&text);
                        DrawTextW(
                            hdc,
                            label.as_ptr(),
                            -1,
                            &mut rc,
                            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                        );
                        SelectObject(hdc, old_font);
                        DeleteObject(font as _);
                    }
                    EndPaint(hwnd, &ps);
                    0
                }
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            }
        }
    }

    unsafe fn apply_exclude_from_capture(hwnd: HWND) -> Result<()> {
        unsafe {
            if SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) == 0 {
                let err = std::io::Error::last_os_error();
                anyhow::bail!("设置 WDA_EXCLUDEFROMCAPTURE 失败: {err}");
            }
            let mut affinity = 0u32;
            if GetWindowDisplayAffinity(hwnd, &mut affinity) == 0
                || affinity != WDA_EXCLUDEFROMCAPTURE
            {
                anyhow::bail!("系统未确认 WDA_EXCLUDEFROMCAPTURE（实际值 {affinity:#x}）");
            }
            Ok(())
        }
    }

    unsafe fn destroy_all(overlays: &mut Vec<HWND>, exit_notice: &mut HWND) {
        unsafe {
            if !exit_notice.is_null() {
                DestroyWindow(*exit_notice);
                *exit_notice = null_mut();
            }
            for hwnd in overlays.drain(..) {
                if !hwnd.is_null() {
                    DestroyWindow(hwnd);
                }
            }
        }
    }

    unsafe fn create_all_windows(monitors: &[MonitorRect]) -> Result<(Vec<HWND>, HWND)> {
        unsafe {
            anyhow::ensure!(!monitors.is_empty(), "未检测到可用实体显示器");
            let hinst = GetModuleHandleW(null());
            let overlay_class = crate::desktop::wide(OVERLAY_CLASS);
            let notice_class = crate::desktop::wide(NOTICE_CLASS);
            let title = crate::desktop::wide("GDesk 隐私屏");
            let mut overlays = Vec::with_capacity(monitors.len());
            let mut exit_notice = null_mut();

            let build = (|| -> Result<()> {
                for m in monitors {
                    let hwnd = CreateWindowExW(
                        WS_EX_TOPMOST
                            | WS_EX_TOOLWINDOW
                            | WS_EX_NOACTIVATE
                            | WS_EX_LAYERED
                            | WS_EX_TRANSPARENT,
                        overlay_class.as_ptr(),
                        title.as_ptr(),
                        WS_POPUP,
                        m.x,
                        m.y,
                        m.w,
                        m.h,
                        null_mut(),
                        null_mut(),
                        hinst,
                        null(),
                    );
                    if hwnd.is_null() {
                        anyhow::bail!("创建隐私屏遮罩窗口失败: {}", std::io::Error::last_os_error());
                    }
                    overlays.push(hwnd);
                    if SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA) == 0 {
                        anyhow::bail!("设置遮罩不透明度失败: {}", std::io::Error::last_os_error());
                    }
                    // Set WDA_EXCLUDEFROMCAPTURE *before* showing so the overlay
                    // never flashes into the video stream.
                    apply_exclude_from_capture(hwnd)?;
                }

                let primary = monitors
                    .iter()
                    .find(|m| m.primary)
                    .copied()
                    .unwrap_or(monitors[0]);
                let bx = primary.x + (primary.w - NOTICE_WIDTH) / 2;
                let by = primary.y + primary.h / 2 + 44;
                let notice = CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT,
                    notice_class.as_ptr(),
                    crate::desktop::wide("结束远程").as_ptr(),
                    WS_POPUP,
                    bx,
                    by,
                    NOTICE_WIDTH,
                    NOTICE_HEIGHT,
                    null_mut(),
                    null_mut(),
                    hinst,
                    null(),
                );
                if notice.is_null() {
                    anyhow::bail!("创建退出提示失败: {}", std::io::Error::last_os_error());
                }
                exit_notice = notice;
                anyhow::ensure!(SetLayeredWindowAttributes(notice, 0, 255, LWA_ALPHA) != 0, "无法启用退出提示穿透");
                apply_exclude_from_capture(notice)?;

                // Show and verify every monitor is covered.
                for (&hwnd, m) in overlays.iter().zip(monitors.iter()) {
                    if SetWindowPos(
                        hwnd,
                        HWND_TOPMOST,
                        m.x,
                        m.y,
                        m.w,
                        m.h,
                        SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    ) == 0
                    {
                        anyhow::bail!("显示隐私屏遮罩失败: {}", std::io::Error::last_os_error());
                    }
                    UpdateWindow(hwnd);
                    let mut actual = RECT::default();
                    if IsWindowVisible(hwnd) == 0 || GetWindowRect(hwnd, &mut actual) == 0 {
                        anyhow::bail!("隐私屏遮罩未能覆盖显示器");
                    }
                    if actual.left != m.x
                        || actual.top != m.y
                        || actual.right - actual.left != m.w
                        || actual.bottom - actual.top != m.h
                    {
                        anyhow::bail!("隐私屏遮罩尺寸与显示器不一致");
                    }
                }
                if SetWindowPos(
                    exit_notice,
                    HWND_TOPMOST,
                    bx,
                    by,
                    NOTICE_WIDTH,
                    NOTICE_HEIGHT,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                ) == 0
                {
                    anyhow::bail!("显示退出提示失败: {}", std::io::Error::last_os_error());
                }
                UpdateWindow(exit_notice);
                Ok(())
            })();

            if let Err(e) = build {
                destroy_all(&mut overlays, &mut exit_notice);
                return Err(e);
            }
            Ok((overlays, exit_notice))
        }
    }

    /// Sample a small grid of screen pixels across every monitor using BitBlt
    /// (`SRCCOPY | CAPTUREBLT`). DWM honors `WDA_EXCLUDEFROMCAPTURE` here too,
    /// giving an extra multi-monitor sanity check even when DXGI is only
    /// actively streaming one monitor.
    pub fn sample_screen_probes(monitors: &[MonitorRect]) -> Vec<[u8; 3]> {
        unsafe {
            let screen_dc = GetDC(null_mut());
            if screen_dc.is_null() {
                return Vec::new();
            }
            let mem_dc = CreateCompatibleDC(screen_dc);
            if mem_dc.is_null() {
                ReleaseDC(null_mut(), screen_dc);
                return Vec::new();
            }
            let bmp = CreateCompatibleBitmap(screen_dc, 1, 1);
            if bmp.is_null() {
                DeleteDC(mem_dc);
                ReleaseDC(null_mut(), screen_dc);
                return Vec::new();
            }
            let old = SelectObject(mem_dc, bmp);
            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: 1,
                    biHeight: -1,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut out = Vec::new();
            let mut pixel = [0u8; 4];
            for m in monitors {
                for &fy in &[0.12_f32, 0.25, 0.78, 0.90] {
                    for &fx in &[0.12_f32, 0.30, 0.70, 0.88] {
                        let px = m.x + ((m.w as f32) * fx) as i32;
                        let py = m.y + ((m.h as f32) * fy) as i32;
                        if BitBlt(mem_dc, 0, 0, 1, 1, screen_dc, px, py, SRCCOPY | CAPTUREBLT) != 0
                            && GetDIBits(
                                mem_dc,
                                bmp,
                                0,
                                1,
                                pixel.as_mut_ptr().cast(),
                                &mut bmi,
                                DIB_RGB_COLORS,
                            ) != 0
                        {
                            out.push([pixel[2], pixel[1], pixel[0]]);
                        }
                    }
                }
            }
            SelectObject(mem_dc, old);
            DeleteObject(bmp);
            DeleteDC(mem_dc);
            ReleaseDC(null_mut(), screen_dc);
            out
        }
    }

    pub(super) async fn enable(
        on_disconnect: Arc<dyn Fn() + Send + Sync>,
        latest_frame: Option<watch::Receiver<Option<FrameOcclusionStats>>>,
    ) -> Result<Guard> {
        ensure_classes()?;
        let monitors = enumerate_monitors()?;
        let before_probes = sample_screen_probes(&monitors);
        let before_stats = latest_frame.as_ref().and_then(|rx| *rx.borrow());

        let (ready_tx, ready_rx) = std_mpsc::sync_channel::<Result<u32>>(1);
        let (loss_tx, loss_rx) = watch::channel(None);
        let disconnected = Arc::new(AtomicBool::new(false));
        let monitors_for_thread = monitors.clone();

        let handle = std::thread::Builder::new()
            .name("gdesk-privacy-screen".into())
            .spawn(move || unsafe {
                let tid = GetCurrentThreadId();
                // Force creation of the thread's message queue before signaling ready.
                let mut init_msg = MSG::default();
                PeekMessageW(&mut init_msg, null_mut(), WM_USER, WM_USER, PM_NOREMOVE);

                let _keys = match ExitKeys::install() {
                    Ok(keys) => keys,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                let created = create_all_windows(&monitors_for_thread);
                let (overlays, exit_notice) = match created {
                    Ok(v) => v,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                let _ = ready_tx.send(Ok(tid));

                let mut state = OverlayState {
                    monitors: monitors_for_thread,
                    overlays,
                    exit_notice,
                    on_disconnect,
                    disconnected,
                    loss_tx,
                };

                let mut last_check = Instant::now();
                'pump: loop {
                    let mut msg = MSG::default();
                    while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                        if msg.message == WM_QUIT || msg.message == WM_PRIVACY_CLOSE {
                            break 'pump;
                        }
                        if msg.message == WM_LOCAL_STOP {
                            if !state.disconnected.swap(true, Ordering::SeqCst) {
                                (state.on_disconnect)();
                            }
                            break 'pump;
                        }
                        if msg.message == WM_DISPLAYCHANGE {
                            last_check = Instant::now() - Duration::from_secs(1);
                        }
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }

                    if KEYS.get().escape.is_some_and(|since| since.elapsed() >= HOLD) {
                        if !state.disconnected.swap(true, Ordering::SeqCst) {
                            (state.on_disconnect)();
                        }
                        break 'pump;
                    }
                    if last_check.elapsed() >= Duration::from_millis(500) {
                        last_check = Instant::now();
                        match enumerate_monitors() {
                            Ok(current) if current != state.monitors => {
                                destroy_all(&mut state.overlays, &mut state.exit_notice);
                                match create_all_windows(&current) {
                                    Ok((new_overlays, new_notice)) => {
                                        state.monitors = current;
                                        state.overlays = new_overlays;
                                        state.exit_notice = new_notice;
                                    }
                                    Err(e) => {
                                        state.loss_tx.send_replace(Some(format!(
                                            "显示器拓扑变化后无法覆盖全部屏幕：{e}"
                                        )));
                                        break 'pump;
                                    }
                                }
                            }
                            Err(e) => {
                                state
                                    .loss_tx
                                    .send_replace(Some(format!("显示器状态异常：{e}")));
                                break 'pump;
                            }
                            _ => {}
                        }
                    }

                    let wait_ms = if KEYS.get().escape.is_some() {
                        50
                    } else {
                        500u32.saturating_sub(last_check.elapsed().as_millis().min(500) as u32)
                    };
                    MsgWaitForMultipleObjects(0, null(), 0, wait_ms.max(1), QS_ALLINPUT);
                }

                destroy_all(&mut state.overlays, &mut state.exit_notice);
            })?;

        let thread_id = match ready_rx.recv() {
            Ok(Ok(tid)) => tid,
            Ok(Err(e)) => {
                let _ = handle.join();
                return Err(e);
            }
            Err(_) => {
                let _ = handle.join();
                anyhow::bail!("隐私屏线程意外退出");
            }
        };

        let active = Active {
            thread_id,
            handle: Some(handle),
        };
        let guard = Guard {
            inner: Some(active),
            loss_rx,
        };

        // Allow DWM + DXGI to compose and deliver frames after the overlay is shown,
        // then verify neither DXGI nor DWM capture saw a black block or the overlay.
        tokio::time::sleep(Duration::from_millis(180)).await;

        let after_stats = latest_frame.as_ref().and_then(|rx| *rx.borrow());
        verify_nv12_not_occluded(before_stats, after_stats)?;

        let after_probes = sample_screen_probes(&monitors);
        verify_rgb_probes_not_occluded(&before_probes, &after_probes)?;

        Ok(guard)
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use std::ffi::{CStr, c_char, c_void};

    unsafe extern "C" {
        fn uh_privacy_enable(
            on_disconnect: extern "C" fn(*mut c_void),
            on_loss: extern "C" fn(*mut c_void),
            ctx: *mut c_void,
            remote_tag: i64,
            err_buf: *mut c_char,
            err_len: usize,
        ) -> bool;
        fn uh_privacy_disable();
    }

    // A cancelled capture may leave its blocking AppKit call in flight.
    // Keep the native callback slot exclusive through teardown.
    static SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

    struct CallbackBox {
        on_disconnect: Arc<dyn Fn() + Send + Sync>,
        disconnected: AtomicBool,
        loss_tx: watch::Sender<Option<String>>,
    }

    extern "C" fn disconnect_trampoline(ctx: *mut c_void) {
        if ctx.is_null() {
            return;
        }
        let cb = unsafe { &*(ctx as *const CallbackBox) };
        if !cb.disconnected.swap(true, Ordering::SeqCst) {
            (cb.on_disconnect)();
        }
    }

    extern "C" fn loss_trampoline(ctx: *mut c_void) {
        if let Some(cb) = unsafe { (ctx as *const CallbackBox).as_ref() } {
            cb.loss_tx.send_replace(Some(
                "无法确认 macOS 隐私屏仍完整覆盖当前桌面".into(),
            ));
        }
    }

    #[cfg(test)]
    #[test]
    fn native_loss_notifies_watch_without_dispatching_emergency_exit() {
        let (loss_tx, mut loss_rx) = watch::channel(None);
        let invoked = Arc::new(AtomicBool::new(false));
        let signal = invoked.clone();
        let mut cb = CallbackBox {
            on_disconnect: Arc::new(move || signal.store(true, Ordering::SeqCst)),
            disconnected: AtomicBool::new(false),
            loss_tx,
        };
        loss_trampoline((&mut cb as *mut CallbackBox).cast());
        assert!(loss_rx.has_changed().unwrap());
        assert!(loss_rx.borrow_and_update().is_some());
        assert!(!invoked.load(Ordering::SeqCst));
    }

    pub(super) struct Active {
        cb_ptr: *mut CallbackBox,
        _slot: tokio::sync::SemaphorePermit<'static>,
    }

    unsafe impl Send for Active {}

    impl Active {
        pub(super) fn close(self) {
            unsafe {
                uh_privacy_disable();
                if !self.cb_ptr.is_null() {
                    drop(Box::from_raw(self.cb_ptr));
                }
            }
        }
    }

    pub(super) async fn enable(on_disconnect: Arc<dyn Fn() + Send + Sync>) -> Result<Guard> {
        let (loss_tx, loss_rx) = watch::channel(None);
        let cb = Box::new(CallbackBox {
            on_disconnect,
            disconnected: AtomicBool::new(false),
            loss_tx,
        });
        let slot = SLOT.try_acquire().map_err(|_| anyhow::anyhow!("隐私屏仍在使用中，请稍后重试"))?;
        tokio::task::spawn_blocking(move || {
            let cb_ptr = Box::into_raw(cb);
            let mut err_buf = [0 as c_char; 256];
            let ok = unsafe {
                uh_privacy_enable(
                    disconnect_trampoline,
                    loss_trampoline,
                    cb_ptr.cast(),
                    REMOTE_INPUT_TAG as i64,
                    err_buf.as_mut_ptr(),
                    err_buf.len(),
                )
            };
            if ok {
                // Return the guard itself so dropping a cancelled task's result
                // also closes its windows and frees the callback context.
                Ok(Guard {
                    inner: Some(Active { cb_ptr, _slot: slot }),
                    loss_rx,
                })
            } else {
                unsafe {
                    drop(Box::from_raw(cb_ptr));
                }
                let msg = unsafe { CStr::from_ptr(err_buf.as_ptr()) }
                    .to_string_lossy()
                    .into_owned();
                Err(anyhow::anyhow!(if msg.is_empty() {
                    "开启 macOS 隐私屏失败".to_owned()
                } else {
                    msg
                }))
            }
        })
        .await?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_solid_nv12(w: usize, h: usize, y: u8, u: u8, v: u8) -> Vec<u8> {
        let mut buf = vec![y; w * h];
        let uv_len = w * (h / 2);
        buf.resize(w * h + uv_len, 0);
        for chunk in buf[w * h..].chunks_exact_mut(2) {
            chunk[0] = u;
            chunk[1] = v;
        }
        buf
    }

    #[test]
    fn occlusion_detector_catches_black_block_and_overlay_leak() {
        let desktop = make_solid_nv12(128, 72, 180, 120, 130);
        let black = make_solid_nv12(128, 72, 16, 128, 128);
        let overlay = make_solid_nv12(128, 72, OVERLAY_Y, OVERLAY_U, OVERLAY_V);

        let before = analyze_nv12_frame(&desktop, 128, 72);
        let after_ok = analyze_nv12_frame(&desktop, 128, 72);
        let after_black = analyze_nv12_frame(&black, 128, 72);
        let after_overlay = analyze_nv12_frame(&overlay, 128, 72);

        assert!(verify_nv12_not_occluded(before, after_ok).is_ok());
        assert!(verify_nv12_not_occluded(before, after_black).is_err());
        assert!(verify_nv12_not_occluded(before, after_overlay).is_err());
    }

    #[test]
    fn rgb_probe_detector_catches_black_and_overlay() {
        let desktop = vec![[200, 210, 220]; 16];
        let black = vec![[0, 0, 0]; 16];
        let overlay = vec![[OVERLAY_R, OVERLAY_G, OVERLAY_B]; 16];
        assert!(verify_rgb_probes_not_occluded(&desktop, &desktop).is_ok());
        assert!(verify_rgb_probes_not_occluded(&desktop, &black).is_err());
        assert!(verify_rgb_probes_not_occluded(&desktop, &overlay).is_err());
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires an interactive Windows desktop with DXGI Desktop Duplication"]
    fn dxgi_capture_excludes_windows_privacy_overlay() -> Result<()> {
        let rt = tokio::runtime::Runtime::new()?;
        rt.block_on(async {
            let (tx, mut rx) = watch::channel((Instant::now(), Arc::new(Vec::new())));
            let worker = std::thread::spawn(move || {
                crate::dxgi::run(
                    0,
                    (0, 0, 0, 0),
                    crate::video::Settings::relay(),
                    crate::tools::ColorMode::True,
                    tx,
                )
            });

            // Wait for an initial real desktop frame from DXGI.
            let start = Instant::now();
            while !worker.is_finished()
                && !rx.has_changed().unwrap_or(false)
                && start.elapsed() < Duration::from_secs(4)
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let initial = rx.borrow_and_update().1.clone();
            anyhow::ensure!(
                initial.len() == 1280 * 720 * 3 / 2,
                "DXGI 未能采集到初始帧"
            );

            let (frame_tx, frame_rx) = watch::channel(analyze_nv12_frame(&initial, 1280, 720));
            drop(initial);
            let forwarder = tokio::spawn(async move {
                while rx.changed().await.is_ok() {
                    let stats = analyze_nv12_frame(&rx.borrow_and_update().1, 1280, 720);
                    if frame_tx.send(stats).is_err() {
                        break;
                    }
                }
            });

            let guard = enable(Arc::new(|| {}), Some(frame_rx)).await?;
            // Keep overlay briefly to ensure no delayed frame is occluded, then drop.
            tokio::time::sleep(Duration::from_millis(150)).await;
            drop(guard);
            forwarder.abort();
            drop(worker);
            Ok(())
        })
    }
}

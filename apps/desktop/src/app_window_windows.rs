//! Windows single-window capture. WGC is bound to the selected HWND; there is
//! deliberately no DXGI desktop / GDI fallback.
#[path = "app_catalog_windows.rs"]
mod catalog;
use anyhow::{Result, anyhow, ensure};
pub use catalog::{open_app, scan_catalog};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::watch;
use windows::{
    Foundation::TypedEventHandler,
    Graphics::{
        Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession},
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
    },
    Win32::{
        Foundation::{HMODULE, HWND as CaptureHwnd},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_HARDWARE,
            Direct3D11::*,
            Dxgi::{Common::DXGI_FORMAT_B8G8R8A8_UNORM, IDXGIDevice},
        },
        System::WinRT::{
            Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
            Graphics::Capture::IGraphicsCaptureItemInterop,
            RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize,
        },
    },
    core::{Interface, factory},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, FILETIME, HWND, LPARAM, POINT, RECT},
    Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
    System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    UI::{
        HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
        WindowsAndMessaging::{
            EnumWindows, GA_ROOT, GW_OWNER, GWL_EXSTYLE, GetAncestor, GetCursorPos,
            GetForegroundWindow, GetShellWindow, GetWindow, GetWindowLongW, GetWindowTextW,
            GetWindowThreadProcessId, IsIconic, IsWindowVisible, SetForegroundWindow,
            WS_EX_TOOLWINDOW, WindowFromPoint,
        },
    },
};
use windows_sys::core::BOOL;

#[derive(Clone, Debug)]
pub struct Window {
    pub id: u64,
    pub pid: u32,
    pub title: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    thread: u32,
    process_start: u64,
}

struct PhysicalDpi(windows_sys::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT);
impl PhysicalDpi {
    fn enter() -> Result<Self> {
        let previous =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        ensure!(
            !previous.is_null(),
            "physical window coordinates unavailable"
        );
        Ok(Self(previous))
    }
}
impl Drop for PhysicalDpi {
    fn drop(&mut self) {
        unsafe {
            SetThreadDpiAwarenessContext(self.0);
        }
    }
}

fn default_desktop() -> bool {
    crate::desktop::input_name().is_ok_and(|name| name.eq_ignore_ascii_case("Default"))
}

fn process_start(pid: u32) -> Option<u64> {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let mut created: FILETIME = std::mem::zeroed();
        let mut exited: FILETIME = std::mem::zeroed();
        let mut kernel: FILETIME = std::mem::zeroed();
        let mut user: FILETIME = std::mem::zeroed();
        let ok = GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user);
        CloseHandle(process);
        (ok != 0)
            .then_some((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
    }
}

fn snapshot(hwnd: HWND, title: bool) -> Option<Window> {
    unsafe {
        if hwnd.is_null()
            || hwnd == GetShellWindow()
            || IsWindowVisible(hwnd) == 0
            || IsIconic(hwnd) != 0
            || !GetWindow(hwnd, GW_OWNER).is_null()
            || (GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW) != 0
        {
            return None;
        }
        let mut cloaked: u32 = 0;
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED as u32,
            (&mut cloaked as *mut u32).cast(),
            4,
        ) < 0
            || cloaked != 0
        {
            return None;
        }
        let mut pid = 0;
        let thread = GetWindowThreadProcessId(hwnd, &mut pid);
        if thread == 0 || pid == 0 || pid == std::process::id() {
            return None;
        }
        let process_start = process_start(pid)?;
        let mut rect: RECT = std::mem::zeroed();
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
            (&mut rect as *mut RECT).cast(),
            std::mem::size_of::<RECT>() as u32,
        ) < 0
        {
            return None;
        }
        let width = rect.right.checked_sub(rect.left)?;
        let height = rect.bottom.checked_sub(rect.top)?;
        if !(64..=8192).contains(&width) || !(64..=8192).contains(&height) {
            return None;
        }
        let title = if title {
            let mut name = [0u16; 256];
            let len = GetWindowTextW(hwnd, name.as_mut_ptr(), name.len() as i32);
            if len <= 0 {
                return None;
            }
            let name = String::from_utf16_lossy(&name[..len as usize]);
            let name = name.trim();
            if name.is_empty() {
                return None;
            }
            name.to_owned()
        } else {
            String::new()
        };
        Some(Window {
            id: hwnd as usize as u64,
            pid,
            title,
            x: rect.left,
            y: rect.top,
            width: width as u32,
            height: height as u32,
            thread,
            process_start,
        })
    }
}

pub fn list() -> Result<Vec<Window>> {
    ensure!(
        default_desktop(),
        "single-window capture requires the normal user desktop"
    );
    let _dpi = PhysicalDpi::enter()?;
    unsafe extern "system" fn visit(hwnd: HWND, state: LPARAM) -> BOOL {
        let windows = unsafe { &mut *(state as *mut Vec<Window>) };
        if let Some(w) = snapshot(hwnd, true) {
            windows.push(w);
        }
        i32::from(windows.len() < 128)
    }
    let mut windows = Vec::new();
    let enumerated =
        unsafe { EnumWindows(Some(visit), (&mut windows as *mut Vec<Window>) as LPARAM) };
    ensure!(
        enumerated != 0 || windows.len() == 128,
        "unable to enumerate the user desktop"
    );
    Ok(windows)
}

pub fn resolve(id: u64, pid: u32) -> Result<Window> {
    ensure!(
        default_desktop(),
        "single-window capture requires the normal user desktop"
    );
    let _dpi = PhysicalDpi::enter()?;
    snapshot(id as usize as HWND, true)
        .filter(|w| w.pid == pid)
        .ok_or_else(|| anyhow!("selected window is no longer available"))
}

impl Window {
    fn same_identity(&self, current: &Self) -> bool {
        self.id == current.id
            && self.pid == current.pid
            && self.thread == current.thread
            && self.process_start == current.process_start
    }

    fn same_geometry(&self, current: &Self) -> bool {
        self.width == current.width
            && self.height == current.height
            && self.x == current.x
            && self.y == current.y
    }

    fn current(&self) -> Option<Self> {
        snapshot(self.id as usize as HWND, false).filter(|w| self.same_identity(w))
    }
}

/// Best-effort focus for an explicitly selected window; respect Windows foreground policy.
pub fn try_activate(target: &Window) -> bool {
    if !default_desktop() {
        return false;
    }
    let Ok(_dpi) = PhysicalDpi::enter() else {
        return false;
    };
    if !target.current().is_some_and(|w| target.same_geometry(&w)) {
        return false;
    }
    let hwnd = target.id as usize as HWND;
    unsafe { GetForegroundWindow() == hwnd || SetForegroundWindow(hwnd) != 0 }
}

/// No input into covered content or a different foreground window. Check this
/// at injection time, on the input thread. It is not an input-isolation boundary.
pub fn allows_input(target: &Window, at: Option<(i32, i32)>) -> bool {
    if !default_desktop() {
        return false;
    }
    let Ok(_dpi) = PhysicalDpi::enter() else {
        return false;
    };
    let hwnd = target.id as usize as HWND;
    unsafe {
        if GetForegroundWindow() != hwnd
            || !target
                .current()
                .is_some_and(|current| target.same_geometry(&current))
        {
            return false;
        }
        let Some((x, y)) = at else { return true };
        let p = POINT { x, y };
        let inside = i64::from(x) >= i64::from(target.x)
            && i64::from(y) >= i64::from(target.y)
            && i64::from(x) < i64::from(target.x) + i64::from(target.width)
            && i64::from(y) < i64::from(target.y) + i64::from(target.height);
        inside && GetAncestor(WindowFromPoint(p), GA_ROOT) == hwnd
    }
}

/// Use for a wheel/button operation when the protocol omits its physical point.
pub fn allows_pointer_at_cursor(target: &Window) -> bool {
    let Ok(_dpi) = PhysicalDpi::enter() else {
        return false;
    };
    let mut p = POINT { x: 0, y: 0 };
    unsafe { GetCursorPos(&mut p) != 0 && allows_input(target, Some((p.x, p.y))) }
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() }
    }
}

pub fn capture(
    target: Window,
    width: usize,
    height: usize,
    fps: u32,
    tx: watch::Sender<(Instant, Arc<Vec<u8>>)>,
) -> Result<()> {
    ensure!(
        width > 0
            && height > 0
            && width <= 8192
            && height <= 8192
            && width.is_multiple_of(2)
            && height.is_multiple_of(2),
        "invalid NV12 dimensions"
    );
    ensure!(
        default_desktop(),
        "single-window capture requires the normal user desktop"
    );
    let _dpi = PhysicalDpi::enter()?;
    ensure!(
        target.current().is_some_and(|w| target.same_geometry(&w)),
        "selected window changed"
    );
    unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
    let _apartment = Apartment;
    ensure!(
        GraphicsCaptureSession::IsSupported()?,
        "Windows Graphics Capture is unavailable"
    );
    let mut device = None;
    let mut context = None;
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
    }
    let device = device.ok_or_else(|| anyhow!("D3D11 device unavailable"))?;
    let context = context.ok_or_else(|| anyhow!("D3D11 context unavailable"))?;
    let dxgi: IDXGIDevice = device.cast()?;
    let wgc_device: IDirect3DDevice =
        unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? }.cast()?;
    let interop: IGraphicsCaptureItemInterop = factory::<GraphicsCaptureItem, _>()?;
    let item: GraphicsCaptureItem =
        unsafe { interop.CreateForWindow(CaptureHwnd(target.id as isize))? };
    let size = item.Size()?;
    ensure!(
        size.Width == target.width as i32 && size.Height == target.height as i32,
        "capture coordinates do not match window bounds"
    );
    let invalid = Arc::new(AtomicBool::new(false));
    let signal = invalid.clone();
    let closed = item.Closed(&TypedEventHandler::new(move |_, _| {
        signal.store(true, Ordering::Release);
        Ok(())
    }))?;
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
        &wgc_device,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        2,
        size,
    )?;
    let session = pool.CreateCaptureSession(&item)?;
    // Unsupported on early WGC versions. The window-only source remains in force.
    let _ = session.SetIsCursorCaptureEnabled(false);
    session.StartCapture()?;
    let result = (|| {
        let interval = Duration::from_secs_f64(1.0 / f64::from(fps.clamp(1, 60)));
        let mut stage = None;
        let mut next = vec![0; width * height * 3 / 2];
        let mut first = false;
        while !tx.is_closed() {
            let tick = Instant::now();
            ensure!(
                !invalid.load(Ordering::Acquire)
                    && default_desktop()
                    && target.current().is_some_and(|w| target.same_geometry(&w)),
                "selected window was closed, moved, resized, minimized, or left the normal desktop"
            );
            match pool.TryGetNextFrame() {
                Ok(frame) => {
                    let content = frame.ContentSize()?;
                    ensure!(
                        content.Width == size.Width && content.Height == size.Height,
                        "selected window dimensions changed"
                    );
                    let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
                    let texture: ID3D11Texture2D = unsafe { access.GetInterface()? };
                    unsafe {
                        if stage.is_none() {
                            let mut desc = D3D11_TEXTURE2D_DESC::default();
                            texture.GetDesc(&mut desc);
                            ensure!(
                                desc.Width == target.width
                                    && desc.Height == target.height
                                    && desc.Format == DXGI_FORMAT_B8G8R8A8_UNORM,
                                "capture texture geometry does not match selected window"
                            );
                            desc.Usage = D3D11_USAGE_STAGING;
                            desc.BindFlags = 0;
                            desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                            desc.MiscFlags = 0;
                            device.CreateTexture2D(&desc, None, Some(&mut stage))?;
                        }
                        let stage = stage
                            .as_ref()
                            .ok_or_else(|| anyhow!("staging texture unavailable"))?;
                        context.CopyResource(stage, &texture);
                        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                        context.Map(stage, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
                        let pitch = mapped.RowPitch as usize;
                        let valid = !mapped.pData.is_null() && pitch >= target.width as usize * 4;
                        if valid {
                            let data = std::slice::from_raw_parts(
                                mapped.pData.cast(),
                                pitch * target.height as usize,
                            );
                            nv12(
                                data,
                                pitch,
                                target.width as usize,
                                target.height as usize,
                                &mut next,
                                width,
                                height,
                            );
                        }
                        context.Unmap(stage, 0);
                        ensure!(valid, "invalid capture texture mapping");
                    }
                    frame.Close()?;
                    ensure!(
                        !invalid.load(Ordering::Acquire)
                            && default_desktop()
                            && target.current().is_some_and(|w| target.same_geometry(&w)),
                        "selected window changed"
                    );
                    if !first || tx.borrow().1.as_ref() != &next {
                        first = true;
                        let old = tx.send_replace((tick, Arc::new(next))).1;
                        next = Arc::try_unwrap(old).unwrap_or_default();
                        next.resize(width * height * 3 / 2, 0);
                    }
                }
                // A free-threaded frame pool has no frame when pixels are unchanged.
                Err(error) if error.code().0 == 0 => {}
                Err(error) => return Err(error.into()),
            }
            std::thread::sleep(interval.saturating_sub(tick.elapsed()));
        }
        Ok(())
    })();
    let _ = session.Close();
    let _ = pool.Close();
    let _ = item.RemoveClosed(closed);
    result
}

pub async fn picker_art(list: Vec<Window>) -> Vec<protocol::app_window::WindowArt> {
    use protocol::app_window::{MAX_PREVIEW_BYTES, MAX_WINDOW_ART, WindowArt};
    let mut items = Vec::new();
    for window in list.into_iter().take(MAX_WINDOW_ART) {
        let (id, pid) = (window.id, window.pid);
        let (w, h) = if window.width * 80 >= window.height * 128 {
            (128, ((window.height * 128 / window.width) as usize & !1).max(2))
        } else {
            (((window.width * 80 / window.height) as usize & !1).max(2), 80)
        };
        let (tx, mut rx) = watch::channel((Instant::now(), Arc::new(Vec::new())));
        let worker = std::thread::Builder::new().name("gdesk-window-preview".into())
            .spawn(move || capture(window, w, h, 30, tx));
        let preview_png = if worker.is_ok()
            && tokio::time::timeout(Duration::from_millis(450), rx.changed()).await.is_ok_and(|r| r.is_ok())
        {
            let nv = rx.borrow().1.clone();
            let mut png = Vec::new();
            use image::{ImageEncoder, codecs::png::PngEncoder};
            if nv.len() == w*h*3/2 &&
                PngEncoder::new(&mut png).write_image(&preview_rgb(&nv,w,h),w as u32,h as u32,image::ExtendedColorType::Rgb8).is_ok()
                && png.len() <= MAX_PREVIEW_BYTES { Some(hex::encode(png)) } else { None }
        } else { None };
        drop(rx);
        let icon_png = tokio::time::timeout(Duration::from_millis(200),
            tokio::task::spawn_blocking(move || catalog::process_icon(pid)))
            .await.ok().and_then(Result::ok).flatten();
        items.push(WindowArt { id, pid, icon_png, preview_png });
    }
    items
}

fn preview_rgb(data: &[u8], w: usize, h: usize) -> Vec<u8> {
    let mut rgb = Vec::with_capacity(w*h*3);
    for y in 0..h {
        for x in 0..w {
            let luma = i32::from(data[y*w+x]).saturating_sub(16).max(0);
            let uv = w*h + y/2*w + x/2*2;
            let u = i32::from(data[uv])-128;
            let v = i32::from(data[uv+1])-128;
            for c in [298*luma+459*v, 298*luma-55*u-136*v, 298*luma+541*u] {
                rgb.push(((c+128)>>8).clamp(0,255) as u8);
            }
        }
    }
    rgb
}

/// Downsample to the transport resolution and convert BGRA into limited-range
/// BT.709 NV12. Chroma averages the four sampled pixels.
fn nv12(src: &[u8], pitch: usize, sw: usize, sh: usize, dst: &mut [u8], w: usize, h: usize) {
    let (luma, uv) = dst.split_at_mut(w * h);
    for y in (0..h).step_by(2) {
        let row0 = y * sh / h * pitch;
        let row1 = (y + 1) * sh / h * pitch;
        for x in (0..w).step_by(2) {
            let col0 = x * sw / w * 4;
            let col1 = (x + 1) * sw / w * 4;
            let mut sum = [0; 3];
            for (sy, dy) in [(row0, y), (row1, y + 1)] {
                for (sx, dx) in [(col0, x), (col1, x + 1)] {
                    let i = sy + sx;
                    let (b, g, r) = (
                        i32::from(src[i]),
                        i32::from(src[i + 1]),
                        i32::from(src[i + 2]),
                    );
                    luma[dy * w + dx] =
                        (((47 * r + 157 * g + 16 * b + 128) >> 8) + 16).clamp(16, 235) as u8;
                    sum[0] += r;
                    sum[1] += g;
                    sum[2] += b;
                }
            }
            let [r, g, b] = sum;
            let i = y / 2 * w + x;
            uv[i] = (((-26 * r - 87 * g + 113 * b + 512) >> 10) + 128).clamp(16, 240) as u8;
            uv[i + 1] = (((112 * r - 102 * g - 10 * b + 512) >> 10) + 128).clamp(16, 240) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_only_window_content_not_texture_row_padding() {
        let src = [
            255, 255, 255, 255, 255, 255, 255, 255, 0, 0, 0, 0, 255, 255, 255, 255, 255, 255, 255,
            255, 0, 0, 0, 0,
        ];
        let mut out = [0; 6];
        nv12(&src, 12, 2, 2, &mut out, 2, 2);
        assert_eq!(out, [235, 235, 235, 235, 128, 128]);
    }

    struct TestWindow(std::process::Child);
    impl Drop for TestWindow {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn spawn_test_window(role: &str) -> Result<(TestWindow, Window)> {
        use std::process::{Command, Stdio};
        let mut helper = TestWindow(
            Command::new(std::env::current_exe()?)
                .args([
                    "--exact",
                    "app_window_windows::tests::wgc_test_window",
                    "--ignored",
                ])
                .env("GDESK_WGC_TEST_ROLE", role)
                .stdout(Stdio::null())
                .spawn()?,
        );
        let pid = helper.0.id();
        let limit = Instant::now() + Duration::from_secs(5);
        while Instant::now() < limit {
            if let Some(win) = list()?.into_iter().find(|w| w.pid == pid) {
                return Ok((helper, win));
            }
            ensure!(
                helper.0.try_wait()?.is_none(),
                "synthetic window helper terminated"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        anyhow::bail!("synthetic window is not visible to this interactive session")
    }

    #[tokio::test]
    #[ignore = "opens an isolated synthetic window on an interactive Windows desktop"]
    async fn picker_produces_target_only_preview() -> Result<()> {
        let (_red, window) = spawn_test_window("red")?;
        let (_blue, _) = spawn_test_window("blue")?;
        let id = window.id;
        let art = picker_art(vec![window]).await;
        ensure!(art.len() == 1 && art[0].id == id, "missing preview metadata");
        let bytes = hex::decode(art[0].preview_png.as_deref().ok_or_else(|| anyhow!("missing preview PNG"))?)?;
        let rgb = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)?.into_rgb8();
        ensure!(rgb.width() <= 128 && rgb.height() <= 80, "unbounded preview");
        let p = rgb.get_pixel(rgb.width()/2,rgb.height()/2).0;
        ensure!(p[0] > 195 && p[1] < 60 && p[2] < 60, "preview picked the wrong window");
        Ok(())
    }

    #[test]
    #[ignore = "opens two small no-activation windows on an interactive Windows desktop"]
    fn wgc_keeps_selected_pixels_when_covered() -> Result<()> {
        let (red, selected) = spawn_test_window("red")?;
        let (_blue, cover) = spawn_test_window("blue")?;
        ensure!(
            selected.same_geometry(&cover),
            "smoke-test windows must overlap"
        );
        let (send, receive) = watch::channel((Instant::now(), Arc::new(Vec::new())));
        let (done, worker) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send(capture(selected, 320, 220, 30, send));
        });
        let limit = Instant::now() + Duration::from_secs(8);
        let pixels = loop {
            let pixels = receive.borrow().1.clone();
            if !pixels.is_empty() {
                break pixels;
            }
            if let Ok(result) = worker.try_recv() {
                result?;
                anyhow::bail!("capture stopped before emitting a frame");
            }
            ensure!(
                Instant::now() < limit,
                "capture emitted no frame before timeout"
            );
            std::thread::sleep(Duration::from_millis(30));
        };
        let luma = pixels[110 * 320 + 160];
        let chroma = 320 * 220 + 55 * 320 + 160;
        ensure!(
            (61..=65).contains(&luma) && pixels[chroma + 1] >= 235,
            "the capture did not contain the selected red window: Y={luma}, V={}",
            pixels[chroma + 1]
        );
        drop(red);
        let result = worker.recv_timeout(Duration::from_secs(3))?;
        ensure!(
            result.is_err(),
            "selection should fail closed when the window closes"
        );
        Ok(())
    }

    #[test]
    #[ignore = "helper subprocess for wgc_keeps_selected_pixels_when_covered"]
    fn wgc_test_window() -> Result<()> {
        use windows_sys::Win32::{
            Graphics::Gdi::CreateSolidBrush, System::LibraryLoader::GetModuleHandleW,
            UI::WindowsAndMessaging::*,
        };
        let Ok(role) = std::env::var("GDESK_WGC_TEST_ROLE") else {
            return Ok(());
        };
        let _dpi = PhysicalDpi::enter()?;
        unsafe extern "system" fn procedure(window: HWND, msg: u32, w: usize, l: isize) -> isize {
            unsafe { DefWindowProcW(window, msg, w, l) }
        }
        unsafe {
            let class = crate::desktop::wide("GDeskWgcCaptureSmoke");
            let title = crate::desktop::wide(&format!("GDesk capture smoke ({role})"));
            let instance = GetModuleHandleW(std::ptr::null());
            let brush = CreateSolidBrush(if role == "red" { 0x0000ff } else { 0xff0000 });
            let class_desc = WNDCLASSW {
                lpfnWndProc: Some(procedure),
                hInstance: instance,
                hbrBackground: brush,
                lpszClassName: class.as_ptr(),
                ..std::mem::zeroed()
            };
            ensure!(
                RegisterClassW(&class_desc) != 0,
                "register synthetic window class"
            );
            let window = CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOPMOST,
                class.as_ptr(),
                title.as_ptr(),
                WS_POPUP | WS_VISIBLE,
                90,
                130,
                320,
                220,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                instance,
                std::ptr::null(),
            );
            ensure!(!window.is_null(), "create synthetic window");
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        Ok(())
    }
}

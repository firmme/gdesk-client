//! WGC captures the selected HWND, or its exact crop on an extended VDD output.
//! An unavailable VDD source can only fall back to the selected HWND.
#[path = "app_catalog_windows.rs"]
mod catalog;
#[path = "virtual_monitor.rs"]
pub(crate) mod monitor;
pub use monitor::AppScreen;
pub(crate) use monitor::{disconnect_idle_virtual_output, spare_virtual_output};
pub use monitor::virtual_monitor;
use anyhow::{Result, anyhow, ensure};
pub use catalog::{AmbiguousAppWindows, open_app, scan_catalog};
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
            EnumWindows, GA_ROOT, GW_OWNER, GWL_EXSTYLE, GetAncestor,
            GetForegroundWindow, GetLastActivePopup, GetShellWindow, GetWindow, GetWindowLongW,
            GetWindowTextW,
            GetWindowPlacement, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
            SW_RESTORE, SetForegroundWindow, ShowWindowAsync, WINDOWPLACEMENT,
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

fn snapshot_window(hwnd: HWND, title: bool, owned: bool, minimized: bool) -> Option<Window> {
    unsafe {
        if hwnd.is_null()
            || hwnd == GetShellWindow()
            || IsWindowVisible(hwnd) == 0
            || (!minimized && IsIconic(hwnd) != 0)
            || (!owned && (!GetWindow(hwnd, GW_OWNER).is_null()
                || (GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW) != 0))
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
        if !crate::service::app_worker::accepts_window_process(pid) { return None; }
        let process_start = process_start(pid)?;
        let iconic = IsIconic(hwnd) != 0;
        let mut rect: RECT = std::mem::zeroed();
        if minimized && iconic {
            let mut placement: WINDOWPLACEMENT = std::mem::zeroed();
            placement.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
            if GetWindowPlacement(hwnd, &mut placement) == 0 {
                return None;
            }
            // Picker dimensions only; recompute physical geometry after restore.
            rect = placement.rcNormalPosition;
        } else if DwmGetWindowAttribute(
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

pub(crate) fn picker_label(window: &Window) -> String {
    match catalog::process_name(window.pid) {
        Some(name) if !window.title.to_lowercase().contains(&name.to_lowercase()) =>
            format!("{name} · {}", window.title),
        _ => window.title.clone(),
    }
}

pub fn list() -> Result<Vec<Window>> {
    list_windows(true)
}

fn list_visible() -> Result<Vec<Window>> {
    list_windows(false)
}

fn list_windows(minimized: bool) -> Result<Vec<Window>> {
    ensure!(
        default_desktop(),
        "single-window capture requires the normal user desktop"
    );
    let _dpi = PhysicalDpi::enter()?;
    struct List {
        windows: Vec<Window>,
        minimized: bool,
    }
    unsafe extern "system" fn visit(hwnd: HWND, state: LPARAM) -> BOOL {
        let list = unsafe { &mut *(state as *mut List) };
        if let Some(w) = snapshot_window(hwnd, true, false, list.minimized) {
            list.windows.push(w);
        }
        i32::from(list.windows.len() < 128)
    }
    let mut list = List { windows: Vec::new(), minimized };
    let enumerated =
        unsafe { EnumWindows(Some(visit), (&mut list as *mut List) as LPARAM) };
    let windows = list.windows;
    ensure!(
        enumerated != 0 || windows.len() == 128,
        "unable to enumerate the user desktop"
    );
    Ok(windows)
}

impl Window {
    fn same_identity(&self, current: &Self) -> bool {
        self.id == current.id
            && self.pid == current.pid
            && self.thread == current.thread
            && self.process_start == current.process_start
    }

    pub fn same_target(&self, current: &Self) -> bool {
        self.same_identity(current) && self.same_geometry(current)
    }

    fn same_geometry(&self, current: &Self) -> bool {
        self.width == current.width
            && self.height == current.height
            && self.x == current.x
            && self.y == current.y
    }

}

fn root_is_live(root: &Window) -> bool {
    snapshot_window(root.id as usize as HWND, false, false, true)
        .is_some_and(|current| root.same_identity(&current))
}

fn owned_by(
    root: u64,
    first: u64,
    mut owner_in_process: impl FnMut(u64) -> Option<u64>,
) -> bool {
    let mut current = first;
    for _ in 0..16 {
        if current == root {
            return true;
        }
        let Some(owner) = owner_in_process(current) else { return false };
        if owner == 0 || owner == current {
            return false;
        }
        current = owner;
    }
    false
}

/// A separate top-level window belongs to the scope only through an unbroken,
/// same-process owner chain. Equal executable names or PIDs alone are not enough.
fn scoped_window(root: &Window, hwnd: HWND) -> Option<Window> {
    if hwnd as usize as u64 == root.id {
        let candidate = snapshot_window(hwnd, false, false, false)?;
        return root.same_identity(&candidate).then(|| Window {
            title: root.title.clone(),
            ..candidate
        });
    }
    if !root_is_live(root) {
        return None;
    }
    let candidate = snapshot_window(hwnd, false, true, false)?;
    if candidate.pid != root.pid || candidate.process_start != root.process_start {
        return None;
    }
    let in_scope = owned_by(root.id, candidate.id, |id| unsafe {
        let window = id as usize as HWND;
        let mut pid = 0;
        let thread = GetWindowThreadProcessId(window, &mut pid);
        (thread != 0 && pid == root.pid).then(|| GetWindow(window, GW_OWNER) as usize as u64)
    });
    if !in_scope {
        return None;
    }
    Some(Window {
        title: root.title.clone(),
        ..candidate
    })
}

pub fn scoped_foreground(root: &Window) -> Option<Window> {
    if !default_desktop() {
        return None;
    }
    let _dpi = PhysicalDpi::enter().ok()?;
    let hwnd = unsafe { GetForegroundWindow() };
    let candidate = scoped_window(root, hwnd)?;
    (default_desktop() && unsafe { GetForegroundWindow() } == hwnd).then_some(candidate)
}

/// Restore only the already-authorized window. Windows can refuse a foreground
/// change. Never synthesize input, attach input queues, or repeatedly steal focus.
pub fn restore_and_activate(root: &Window) -> Option<Window> {
    if let Some(current) = scoped_foreground(root) {
        return Some(current);
    }
    if !default_desktop() {
        return None;
    }
    let _dpi = PhysicalDpi::enter().ok()?;
    let hwnd = root.id as usize as HWND;
    if !root_is_live(root) {
        return None;
    }
    if unsafe { IsIconic(hwnd) } != 0 {
        if unsafe { ShowWindowAsync(hwnd, SW_RESTORE) } == 0 {
            return None;
        }
        for _ in 0..24 {
            if !default_desktop() || !root_is_live(root) {
                return None;
            }
            if unsafe { IsIconic(hwnd) } == 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
    if let Some(current) = scoped_foreground(root) {
        return Some(current);
    }
    if !default_desktop() {
        return None;
    }
    // A disabled owner can still have a visible same-process modal. Try that
    // modal first, but never follow LastActivePopup to an unrelated process.
    let popup = unsafe { GetLastActivePopup(hwnd) };
    let target = scoped_window(root, popup).or_else(|| scoped_window(root, hwnd))?;
    if !default_desktop() {
        return None;
    }
    unsafe { SetForegroundWindow(target.id as usize as HWND) };
    scoped_foreground(root)
}

pub fn window_hidden(root: &Window) -> bool {
    unsafe { IsWindowVisible(root.id as usize as HWND) == 0 }
}

pub fn window_ended(root: &Window) -> bool {
    let mut pid = 0;
    let thread = unsafe { GetWindowThreadProcessId(root.id as usize as HWND, &mut pid) };
    thread != root.thread || pid != root.pid
        || process_start(pid).is_some_and(|started| started != root.process_start)
}

pub fn refresh_root(root: &Window) -> Option<Window> {
    if !default_desktop() {
        return None;
    }
    let _dpi = PhysicalDpi::enter().ok()?;
    scoped_window(root, root.id as usize as HWND)
}

pub fn on_virtual_monitor(target: &Window) -> bool {
    use windows_sys::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONULL};
    virtual_monitor().is_some_and(|monitor| unsafe {
        MonitorFromWindow(target.id as usize as HWND, MONITOR_DEFAULTTONULL) == monitor
    })
}

pub fn window_dpi(target: &Window) -> u32 {
    let _dpi = PhysicalDpi::enter().ok();
    let dpi = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForWindow(target.id as usize as HWND) };
    if (96..=768).contains(&dpi) { dpi } else { 96 }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct PlacementRecord {
    id: u64,
    pid: u32,
    thread: u32,
    start: u64,
    flags: u32,
    show: u32,
    normal: [i32; 4],
    min: [i32; 2],
    max: [i32; 2],
    device: Option<[u16; 32]>,
}

fn monitor_name(monitor: windows_sys::Win32::Graphics::Gdi::HMONITOR) -> Option<[u16; 32]> {
    use windows_sys::Win32::Graphics::Gdi::*;
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as _;
    (unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo) } != 0).then_some(info.szDevice)
}

impl PlacementRecord {
    fn new(root: &Window, p: WINDOWPLACEMENT) -> Self {
        use windows_sys::Win32::Graphics::Gdi::*;
        let r = p.rcNormalPosition;
        let device = monitor_name(unsafe { MonitorFromWindow(root.id as usize as HWND, MONITOR_DEFAULTTONULL) });
        Self {
            id: root.id, pid: root.pid, thread: root.thread, start: root.process_start,
            flags: p.flags, show: p.showCmd, normal: [r.left, r.top, r.right, r.bottom],
            min: [p.ptMinPosition.x, p.ptMinPosition.y], max: [p.ptMaxPosition.x, p.ptMaxPosition.y], device,
        }
    }

    fn placement(&self) -> WINDOWPLACEMENT {
        use windows_sys::Win32::Graphics::Gdi::*;
        let [left, top, right, bottom] = self.normal;
        let mut p = WINDOWPLACEMENT {
            length: size_of::<WINDOWPLACEMENT>() as _,
            flags: self.flags | windows_sys::Win32::UI::WindowsAndMessaging::WPF_ASYNCWINDOWPLACEMENT,
            showCmd: self.show,
            ptMinPosition: POINT { x: self.min[0], y: self.min[1] },
            ptMaxPosition: POINT { x: self.max[0], y: self.max[1] },
            rcNormalPosition: RECT { left, top, right, bottom },
        };
        let at = unsafe { MonitorFromRect(&p.rcNormalPosition, MONITOR_DEFAULTTONULL) };
        if at.is_null() || self.device.is_some_and(|name| monitor_name(at) != Some(name)) {
            let primary = unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) };
            let mut info = MONITORINFO::default();
            info.cbSize = size_of::<MONITORINFO>() as _;
            if unsafe { GetMonitorInfoW(primary, &mut info) } != 0 {
                let area = info.rcWork;
                let w = right.saturating_sub(left).min(area.right - area.left);
                let h = bottom.saturating_sub(top).min(area.bottom - area.top);
                let x = (area.right - area.left - w) / 2;
                let y = (area.bottom - area.top - h) / 2;
                p.rcNormalPosition = RECT { left: x, top: y, right: x+w, bottom: y+h };
                p.ptMaxPosition = POINT { x: -1, y: -1 };
            }
        }
        p
    }

    fn restore(&self) -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::IsZoomed;
        let Ok(_dpi) = PhysicalDpi::enter() else { return false };
        let root = Window { id: self.id, pid: self.pid, thread: self.thread, process_start: self.start,
            title: String::new(), width: 0, height: 0, x: 0, y: 0 };
        let original = self.placement();
        let hwnd=self.id as usize as HWND;
        // A maximized HWND may not follow rcNormalPosition back across a
        // per-monitor DPI boundary until it leaves the maximized state.
        // Restore first, then set the exact original show state/rectangle.
        if let Some(current)=read_placement(&root) {
            if !placement_matches(&current,&original) && unsafe{IsZoomed(hwnd)}!=0 {
                unsafe{ShowWindowAsync(hwnd,SW_RESTORE);}
                for _ in 0..30 {
                    if !root_is_live(&root){return true;}
                    if unsafe{IsZoomed(hwnd)}==0{break;}
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }
        let mut stable = 0;
        for attempt in 0..120 {
            let Some(current) = read_placement(&root) else {
                return process_start(self.pid) != Some(self.start)
                    || unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(self.id as usize as HWND) } == 0;
            };
            if placement_matches(&current, &original) {
                stable += 1;
                if stable >= 3 { return true; }
            } else {
                stable = 0;
                if attempt % 12 == 0 {
                    unsafe {
                        windows_sys::Win32::UI::WindowsAndMessaging::SetWindowPlacement(
                            self.id as usize as HWND, &original);
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }
}

pub(crate) fn recover_layouts() -> bool {
    let windows = crate::layout_journal::recover("window", |record: PlacementRecord| record.restore());
    // Try to restore windows first. Even if an application refuses to move,
    // removing its orphaned output lets Windows relocate it to a real display.
    // Keep the failed placement journal for a later retry.
    let output = monitor::recover_output();
    windows && output
}

struct SavedPlacement {
    root: Window,
    original: PlacementRecord,
    lease: crate::layout_journal::Lease,
    // None means Windows accepted an asynchronous mutation, but the target
    // state was unavailable or unsettled. Cleanup still owes a restore.
    expected: Option<WINDOWPLACEMENT>,
}

fn read_placement(root: &Window) -> Option<WINDOWPLACEMENT> {
    let _dpi = PhysicalDpi::enter().ok()?;
    let hwnd = root.id as usize as HWND;
    let mut pid = 0;
    let thread = unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    if thread != root.thread || pid != root.pid || process_start(pid) != Some(root.process_start) {
        return None;
    }
    let mut placement = WINDOWPLACEMENT::default();
    placement.length = size_of::<WINDOWPLACEMENT>() as u32;
    (unsafe { GetWindowPlacement(hwnd, &mut placement) } != 0).then_some(placement)
}

fn placement_matches(a: &WINDOWPLACEMENT, b: &WINDOWPLACEMENT) -> bool {
    a.showCmd == b.showCmd
        && a.rcNormalPosition.left == b.rcNormalPosition.left
        && a.rcNormalPosition.top == b.rcNormalPosition.top
        && a.rcNormalPosition.right == b.rcNormalPosition.right
        && a.rcNormalPosition.bottom == b.rcNormalPosition.bottom
}

// Own only a virtual output that this session brought online.
#[derive(Default)]
pub struct AppLayout {
    saved: Option<SavedPlacement>,
    detached: bool,
    virtual_screen: Option<isize>,
    work_area: Option<[i32; 4]>,
    visible: Option<(i32, i32, u32, u32)>,
    virtual_initialized: bool,
    grew_output: bool,
    own_output: Option<monitor::SessionOutput>,
}

impl AppLayout {
    pub fn app_screen(&self) -> Option<AppScreen> {
        let full = self.own_output.as_ref()?.screen()?;
        // A later WM_DPICHANGED or minimum-size adjustment can move the actual
        // DWM frame after fitting. Never silently turn a clipped window into
        // a successful full-display capture with unrelated coordinates.
        let win = self.saved.as_ref().and_then(|saved| refresh_root(&saved.root));
        let (x, y, w, h) = win.map(|w| (w.x, w.y, w.width, w.height)).or(self.visible)?;
        full.window_region(x, y, w, h)
    }

    pub fn has_virtual_output(&self) -> bool {
        self.own_output.is_some()
    }

    pub fn placed_on_app_screen(&self, target: &Window) -> bool {
        self.on_owned_output(target)
    }

    // Explorer may recreate the taskbar well after the driver reports its
    // final mode. Compare the work area used for the last SetWindowPos with
    // the one the compositor is using now.
    pub fn work_area_changed(&self) -> bool {
        use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITORINFO};
        let (Some(screen), Some(previous)) = (self.virtual_screen, self.work_area) else {
            return false;
        };
        let Ok(_dpi) = PhysicalDpi::enter() else { return false };
        let mut info = MONITORINFO::default();
        info.cbSize = size_of::<MONITORINFO>() as u32;
        if unsafe { GetMonitorInfoW(screen as _, &mut info) } == 0 { return false; }
        let r = info.rcWork;
        previous != [r.left, r.top, r.right, r.bottom]
    }

    fn on_owned_output(&self, root: &Window) -> bool {
        use windows_sys::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONULL};
        self.own_output.as_ref().and_then(|output| output.monitor()).is_some_and(|monitor| {
            unsafe { MonitorFromWindow(root.id as usize as HWND, MONITOR_DEFAULTTONULL) == monitor }
        })
    }

    fn prepare_virtual_output(&mut self) {
        #[cfg(test)]
        if std::env::var_os("GDESK_TEST_NO_VIRTUAL_WINDOW").is_some() { return; }
        if !self.virtual_initialized {
            self.own_output = monitor::SessionOutput::open();
            self.virtual_screen = self.own_output.as_ref().and_then(|output| output.monitor())
                .map(|monitor| monitor as isize);
            self.virtual_initialized = true;
        }
    }
    fn before_mutation(&mut self, root: &Window) -> Option<WINDOWPLACEMENT> {
        if self.detached {
            return None;
        }
        let current = read_placement(root)?;
        if self.saved.as_ref().is_some_and(|saved| {
            !saved.root.same_identity(root)
                || (saved.expected.as_ref().is_some_and(|last| !placement_matches(last, &current))
                    && !self.on_owned_output(root))
        }) {
            // Outside our output, a local move takes precedence. On it,
            // WM_DPICHANGED and work area updates can arrive after SetWindowPos.
            if let Some(saved) = self.saved.take() { saved.lease.clear(); }
            self.detached = true;
            return None;
        }
        Some(current)
    }

    fn track_mutation(&mut self, root: &Window, original: WINDOWPLACEMENT) -> bool {
        if let Some(saved) = &mut self.saved {
            saved.expected = None;
        } else {
            let original = PlacementRecord::new(root, original);
            let Ok(lease) = crate::layout_journal::Lease::save("window", &original) else { return false };
            self.saved = Some(SavedPlacement { root: root.clone(), original, lease, expected: None });
        }
        true
    }

    fn settle(&mut self, root: &Window, before: &WINDOWPLACEMENT) -> bool {
        let mut last = None;
        let mut stable = 0;
        // Let both the asynchronous HWND operation and a consequent
        // WM_DPICHANGED settle. Don't accept the first changed geometry.
        for _ in 0..20 {
            // The second fit remeasures any late per-monitor DPI correction.
            std::thread::sleep(Duration::from_millis(if self.virtual_screen.is_some() { 8 } else { 15 }));
            let Some(current) = read_placement(root) else { return false };
            let frame = refresh_root(root);
            stable = if last.as_ref().is_some_and(|(p, w): &(WINDOWPLACEMENT, Window)| {
                placement_matches(p, &current) && frame.as_ref().is_some_and(|f| w.same_target(f))
            }) { stable + 1 } else { 0 };
            if !placement_matches(before, &current) && stable >= 3 {
                if let Some(saved) = &mut self.saved {
                    saved.expected = Some(current);
                }
                return true;
            }
            last = frame.map(|w| (current, w));
        }
        false
    }

    pub fn activate(&mut self, root: &Window) -> Option<Window> {
        if !default_desktop() || !root_is_live(root) {
            return None;
        }
        let _dpi = PhysicalDpi::enter().ok()?;
        if unsafe { IsIconic(root.id as usize as HWND) } == 0 {
            return restore_and_activate(root);
        }
        let before = self.before_mutation(root)?;
        // restore_and_activate may have accepted ShowWindowAsync even when
        // foreground activation fails; cleanup must still restore show state.
        if !self.track_mutation(root, before) { return None; }
        let active = restore_and_activate(root);
        if let Some(after) = read_placement(root).filter(|after| !placement_matches(&before, after)) {
            if let Some(saved) = &mut self.saved {
                saved.expected = Some(after);
            }
        }
        active
    }

    pub fn start(&mut self, root: &Window, viewport: Option<protocol::app_window::Viewport>) {
        if !default_desktop() || !root_is_live(root) { return; }
        let Some(before) = self.before_mutation(root) else { return };
        if !self.track_mutation(root, before) { return; }
        let fallback_pixels = viewport.and_then(|v| physical_fallback_pixels(root,v));
        self.prepare_virtual_output();
        if let Some(size) = viewport {
            self.fit(root, size);
        } else if self.virtual_screen.is_some() {
            let dpi = window_dpi(root).max(96);
            self.fit(root, protocol::app_window::Viewport::logical(
                (root.width * 96 / dpi).clamp(160, 2048) as _,
                (root.height * 96 / dpi).clamp(120, 2048) as _,
            ));
        }
        let inadequate_virtual = self.app_screen().zip(viewport.zip(fallback_pixels))
            .is_some_and(|(screen,(v,fallback))| prefer_real_monitor_for_detail([screen.view[2],screen.view[3]], v, fallback));
        if self.has_virtual_output() && (self.app_screen().is_none() || inadequate_virtual) && self.saved.is_some() && !self.detached {
            // If the driver's advertised modes cannot contain this window,
            // fall back to its original display and native window capture.
            // Do this before the first stream/Ready message, while the saved
            // layout and virtual output are exclusively owned by this session.
            if inadequate_virtual {
                eprintln!("GDesk: virtual display has insufficient pixels; using native window capture");
            }
            if !self.restore(){return;}
            self.virtual_screen = None;
            drop(self.own_output.take());
            self.virtual_initialized = false;
            let _ = self.activate(root);
            if let Some(size) = viewport { self.fit(root, size); }
        }
    }

    pub fn fit(&mut self, root: &Window, viewport: protocol::app_window::Viewport) {
        if !viewport.valid() || !default_desktop() || !root_is_live(root) { return; }
        let Ok(_dpi) = PhysicalDpi::enter() else { return };
        let old_work=self.work_area.take();
        if self.own_output.is_some() {
            let Some(previous) = self.before_mutation(root) else { return };
            // Snapshot before the display change. The system can reposition
            // the HWND while changing modes, before we ask it to move.
            if !self.track_mutation(root, previous) { return; }
            let output = self.own_output.as_mut().unwrap();
            let fitted=output.fit(viewport);
            self.virtual_screen = output.monitor().map(|monitor| monitor as isize);
            if !fitted {
                eprintln!("GDesk: requested virtual display orientation unavailable; preserving last valid layout");
                self.work_area=old_work;
                // Do not move an application to a failed or unverified mode.
                if self.app_screen().is_none(){
                    if !self.restore(){return;}
                    drop(self.own_output.take());
                    self.virtual_initialized=false;
                    self.virtual_screen=None;
                }else if let Some(saved)=&mut self.saved{
                    saved.expected=read_placement(root);
                }
                return;
            }
            if self.virtual_screen.is_none() { return; }
            if read_placement(root).is_some_and(|p| !placement_matches(&p, &previous)) {
                self.track_mutation(root, previous);
            }
        }
        self.fit_once(root, viewport);
        // After crossing displays, Windows may apply WM_DPICHANGED and resize
        // the frame. Recompute from the window's actual destination DPI and
        // borders, including when the first fit followed an owned dialog.
        if self.virtual_screen.is_some() {
            self.fit_once(root, viewport);
            self.keep_visible_on_output(root);
            // Display changes and WinUI DPI/layout notifications can arrive after
            // the first two asynchronous SetWindowPos calls. Retry only while
            // the actual target frame is outside the newly negotiated output.
            for _ in 0..4 {
                if self.app_screen().is_some() { break; }
                std::thread::sleep(Duration::from_millis(100));
                self.fit_once(root, viewport);
                self.keep_visible_on_output(root);
            }
            // Some native windows refuse our requested geometry because their
            // minimum client size is larger. Accommodate the observed frame
            // using a larger virtual mode before publishing the capture region.
            if let Some(minimum) = self.overflow_minimum(root)
                && self.own_output.as_mut().is_some_and(|out| out.fit_at_least(viewport, minimum))
            {
                self.grew_output = true;
                self.virtual_screen = self.own_output.as_ref().and_then(|out| out.monitor()).map(|m| m as isize);
                if self.virtual_screen.is_some() {
                    self.fit_once(root, viewport);
                    self.fit_once(root, viewport);
                    self.keep_visible_on_output(root);
                }
            }
            // Windows' normal restored frame has invisible resize margins.
            // A native maximize uses the real destination work area and avoids
            // leaving narrow wallpaper strips on a dedicated virtual display.
            self.maximize_on_owned_output(root,viewport);
            self.visible = refresh_root(root).map(|w| (w.x, w.y, w.width, w.height));
        }
        if let Some(saved) = &mut self.saved {
            saved.expected = read_placement(root);
        }
    }

    fn maximize_on_owned_output(&mut self,root:&Window,viewport:protocol::app_window::Viewport) {
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
        if !self.has_virtual_output() || !self.on_owned_output(root) || self.detached
            || !default_desktop() || !root_is_live(root) {return;}
        let hwnd=root.id as usize as HWND;
        let style=unsafe{GetWindowLongW(hwnd,GWL_STYLE)} as u32;
        if !can_native_maximize(style,unsafe{IsWindowEnabled(hwnd)}!=0) {return;}
        if unsafe{IsZoomed(hwnd)}!=0 {return;}
        let Some(before)=self.before_mutation(root) else{return;};
        if !self.track_mutation(root,before){return;}
        unsafe{ShowWindowAsync(hwnd,SW_MAXIMIZE);}
        // Wait for the target's native max state *on the owned output*. A
        // slow/special application remains supported by the existing fit path.
        for _ in 0..18 {
            std::thread::sleep(Duration::from_millis(15));
            if !root_is_live(root){return;}
            if unsafe{IsZoomed(hwnd)}!=0 && self.on_owned_output(root) && self.app_screen().is_some(){
                if let Some(saved)=self.saved.as_mut(){saved.expected=read_placement(root);}
                return;
            }
        }
        // A shell/app that maximizes to another display is not a valid
        // dedicated virtual screen. Revert the attempted max state and fit.
        if unsafe{IsZoomed(hwnd)}!=0 {
            unsafe{ShowWindowAsync(hwnd,SW_RESTORE);}
            self.settle(root,&before);
        }
        if let Some(saved)=self.saved.as_mut(){saved.expected=read_placement(root);}
        self.fit_once(root,viewport);
        self.keep_visible_on_output(root);
    }

    fn keep_visible_on_output(&mut self, root: &Window) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowRect, SetWindowPos, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER};
        let Some(full) = self.own_output.as_ref().and_then(|out| out.screen()) else { return };
        let Some(win) = refresh_root(root) else { return };
        let [left, top, right, bottom] = self.work_area.filter(|[l,t,r,b]|
            r.saturating_sub(*l).max(0) as u32 >= win.width && b.saturating_sub(*t).max(0) as u32 >= win.height
        ).unwrap_or([full.x, full.y, full.x + full.width as i32, full.y + full.height as i32]);
        if win.width > full.width || win.height > full.height { return; }
        let x = win.x.clamp(left, right - win.width as i32);
        let y = win.y.clamp(top, bottom - win.height as i32);
        if x == win.x && y == win.y { return; }
        let Ok(_dpi) = PhysicalDpi::enter() else { return };
        let Some(before) = self.before_mutation(root) else { return };
        let hwnd = root.id as usize as HWND;
        let mut outer = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut outer) } == 0 { return; }
        if !self.track_mutation(root, before) { return; }
        if unsafe { SetWindowPos(hwnd, std::ptr::null_mut(), outer.left + x - win.x, outer.top + y - win.y,
            0, 0, SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_NOSIZE | SWP_ASYNCWINDOWPOS) } != 0 {
            self.settle(root, &before);
        }
    }

    fn overflow_minimum(&self, root: &Window) -> Option<[u32; 2]> {
        let full = self.own_output.as_ref()?.screen()?;
        let win = refresh_root(root)?;
        let [l,t,r,b] = self.work_area?;
        if full.window_region(win.x, win.y, win.width, win.height).is_some()
            && win.x >= l && win.y >= t && win.x.saturating_add(win.width as i32) <= r
            && win.y.saturating_add(win.height as i32) <= b { return None; }
        let _dpi = PhysicalDpi::enter().ok()?;
        let mut outer = RECT::default();
        if unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect(root.id as usize as HWND, &mut outer) } == 0 {
            return None;
        }
        let work_w = r.saturating_sub(l).max(0) as u32;
        let work_h = b.saturating_sub(t).max(0) as u32;
        let outer_w = outer.right.saturating_sub(outer.left).max(0) as u32;
        let outer_h = outer.bottom.saturating_sub(outer.top).max(0) as u32;
        let minimum = [
            full.width.max(outer_w.saturating_add(full.width.saturating_sub(work_w))),
            full.height.max(outer_h.saturating_add(full.height.saturating_sub(work_h))),
        ];
        (minimum != [full.width, full.height]).then_some(minimum)
    }

    fn fit_once(&mut self, root: &Window, viewport: protocol::app_window::Viewport) {
        use windows_sys::Win32::{
            Graphics::Gdi::{GetMonitorInfoW, MONITORINFO, MonitorFromWindow, MONITOR_DEFAULTTONEAREST},
            UI::WindowsAndMessaging::*,
        };
        if !viewport.valid() || !default_desktop() {
            return;
        }
        let Ok(_dpi) = PhysicalDpi::enter() else { return };
        let Some(before) = self.before_mutation(root) else { return };
        let Some(mut current) = refresh_root(root) else { return };
        let hwnd = root.id as usize as HWND;
        let destination = if let Some(pinned) = self.virtual_screen {
            let Some(monitor) = self.own_output.as_ref().and_then(|output| output.monitor())
                .filter(|&monitor| monitor as isize == pinned) else {
                return;
            };
            Some(monitor)
        } else {
            None
        };
        unsafe {
            let resizable = GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_THICKFRAME != 0;
            if (!resizable && destination.is_none())
                || windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled(hwnd) == 0
            {
                return;
            }
            let mut info = MONITORINFO::default();
            info.cbSize = size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(destination.unwrap_or_else(|| MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST)), &mut info) == 0 {
                return;
            }
            let area = info.rcWork;
            if destination.is_some() {
                self.work_area = Some([area.left, area.top, area.right, area.bottom]);
            }
            let dpi = window_dpi(root) as i32;
            let bounds = [
                (area.right - area.left).max(0) as u32,
                (area.bottom - area.top).max(0) as u32,
            ];
            let logical = [
                ((i32::from(viewport.width) * dpi + 48) / 96) as u32,
                ((i32::from(viewport.height) * dpi + 48) / 96) as u32,
            ];
            // If a virtual output is unavailable, the physical monitor cannot
            // negotiate a separate DPI. Fit the actual controller pixels (not
            // its Retina logical points) into the existing monitor work area.
            // Otherwise a 2360x1640 iPad at 300% requests a ~786x547 HWND.
            let limits = window_fit_limits(viewport, bounds, logical, destination.is_some());
            let mut previous = before;
            if IsZoomed(hwnd) != 0 {
                if !self.track_mutation(root, before) { return; }
                if ShowWindowAsync(hwnd, SW_RESTORE) == 0 {
                    return;
                }
                if !self.settle(root, &before) || IsZoomed(hwnd) != 0 {
                    return;
                }
                let Some(observed) = self.before_mutation(root) else { return };
                previous = observed;
                let Some(restored) = refresh_root(root) else { return };
                current = restored;
            }
            let mut outer = RECT::default();
            if GetWindowRect(hwnd, &mut outer) == 0 || !default_desktop() || !root_is_live(root) {
                return;
            }
            // Keep the invisible resize margins within the work area too.
            // The shell otherwise clamps the outer rect after WM_DISPLAYCHANGE.
            let limits = if destination.is_some() && resizable {
                let margins = [
                    (outer.right - outer.left - current.width as i32).max(0) as u32,
                    (outer.bottom - outer.top - current.height as i32).max(0) as u32,
                ];
                [
                    limits[0].min(bounds[0].saturating_sub(margins[0])),
                    limits[1].min(bounds[1].saturating_sub(margins[1])),
                ]
            } else { limits };
            // An owned virtual screen is already negotiated for the controller
            // aspect. Fill its available work area rather than applying another
            // aspect fit to the window (which left unused strips on that screen).
            // Ordinary windows on a physical monitor retain the old fit policy.
            let [width,height]=window_fit_size(viewport,limits,destination.is_some()).map(|n|n as i32);
            if width < 64 || height < 64 { return; }
            let (x, y) = if destination.is_some() {
                (area.left + current.x - outer.left, area.top + current.y - outer.top)
            } else {
                (current.x.clamp(area.left, area.right - width), current.y.clamp(area.top, area.bottom - height))
            };
            let (outer_x, outer_y) = (x + outer.left - current.x, y + outer.top - current.y);
            let (outer_width, outer_height) = (
                width + outer.right - outer.left - current.width as i32,
                height + outer.bottom - outer.top - current.height as i32,
            );
            if outer_x == outer.left && outer_y == outer.top
                && (!resizable || (outer_width == outer.right - outer.left
                    && outer_height == outer.bottom - outer.top))
            {
                return;
            }
            if !self.track_mutation(root, before) { return; }
            if SetWindowPos(hwnd, std::ptr::null_mut(),
                outer_x, outer_y, outer_width, outer_height,
                SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_ASYNCWINDOWPOS
                    | if resizable { 0 } else { SWP_NOSIZE }) == 0
            {
                return;
            }
            self.settle(root, &previous);
        }
    }
}

fn can_native_maximize(style:u32,enabled:bool)->bool{
    use windows_sys::Win32::UI::WindowsAndMessaging::{WS_MAXIMIZEBOX,WS_THICKFRAME};
    enabled && style&WS_MAXIMIZEBOX!=0 && style&WS_THICKFRAME!=0
}

#[test]
fn maximize_only_resizable_enabled_windows(){
    use windows_sys::Win32::UI::WindowsAndMessaging::{WS_MAXIMIZEBOX,WS_THICKFRAME};
    assert!(can_native_maximize(WS_MAXIMIZEBOX|WS_THICKFRAME,true));
    assert!(!can_native_maximize(WS_MAXIMIZEBOX,true));
    assert!(!can_native_maximize(WS_THICKFRAME,true));
    assert!(!can_native_maximize(WS_MAXIMIZEBOX|WS_THICKFRAME,false));
}

fn physical_fallback_pixels(root:&Window, viewport:protocol::app_window::Viewport)->Option<[u32;2]> {
    use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITORINFO, MonitorFromWindow, MONITOR_DEFAULTTONEAREST};
    let _dpi=PhysicalDpi::enter().ok()?;
    let requested=viewport.physical()?;
    let mut info=MONITORINFO{cbSize:size_of::<MONITORINFO>() as u32,..Default::default()};
    let monitor=unsafe{MonitorFromWindow(root.id as usize as HWND,MONITOR_DEFAULTTONEAREST)};
    if monitor.is_null() || unsafe{GetMonitorInfoW(monitor,&mut info)}==0{return None}
    let area=info.rcWork;
    let bounds=[(area.right-area.left).max(0) as u32,(area.bottom-area.top).max(0) as u32];
    Some(viewport.fit_window([bounds[0].min(requested[0]),bounds[1].min(requested[1])]))
}
fn prefer_real_monitor_for_detail(virtual_pixels:[u32;2],viewport:protocol::app_window::Viewport,real:[u32;2])->bool {
    let Some(wanted)=viewport.physical() else{return false};
    let short=virtual_pixels[0].min(virtual_pixels[1]) as u64;
    let requested=wanted[0].min(wanted[1]) as u64;
    let fallback=real[0].min(real[1]) as u64;
    // Preserve dedicated virtual output whenever it is usable. If the driver
    // rejected high-res modes (e.g. 800x600 fallback on Retina), use the
    // already available real monitor only if it offers materially more detail.
    short*100<requested*60 && fallback*100>=short*135
}
#[test]
fn low_resolution_virtual_display_prefers_readable_real_window() {
    let v=protocol::app_window::Viewport { width:787,height:547,width_px:Some(2360),height_px:Some(1640),density_dpi:Some(480) };
    assert!(prefer_real_monitor_for_detail([784,544],v,[2360,1640]));
    assert!(!prefer_real_monitor_for_detail([1920,1080],v,[2360,1640]));
    assert!(!prefer_real_monitor_for_detail([784,544],v,[800,600]));
}
fn window_fit_limits(viewport: protocol::app_window::Viewport, bounds:[u32;2], logical:[u32;2], owned:bool)->[u32;2] {
    let requested = viewport.physical().unwrap_or(logical);
    if owned { bounds } else { [bounds[0].min(requested[0]), bounds[1].min(requested[1])] }
}
#[test]
fn retina_window_fallback_uses_physical_pixels_not_logical_size() {
    let v=protocol::app_window::Viewport { width:787,height:547,width_px:Some(2360),height_px:Some(1640),density_dpi:Some(480) };
    assert!(v.valid());
    let bounds=[1920,1032];
    let limits=window_fit_limits(v,bounds,[787,547],false);
    assert_eq!(limits,bounds);
    assert_eq!(window_fit_size(v,limits,false),[1485,1032]);
}
fn window_fit_size(viewport: protocol::app_window::Viewport, limits:[u32;2], owned:bool)->[u32;2] {
    if owned { limits } else { viewport.fit_window(limits) }
}
#[test]
#[ignore = "uses a disposable real Chrome window, no user browser profile"]
fn native_real_ipad_chrome_fallback() -> Result<()> {
    let title=std::env::var("GDESK_REAL_WINDOW_TITLE")?;
    ensure!(title.starts_with("GDesk-Real-Acceptance-"));
    let root=list()?.into_iter().find(|w| w.title.contains(&title)
        && catalog::process_name(w.pid).is_some_and(|n|n.to_ascii_lowercase().contains("chrome")))
        .ok_or_else(||anyhow!("Disposable Chrome window unavailable"))?;
    let placement=read_placement(&root).ok_or_else(||anyhow!("Original placement unavailable"))?;
    let viewport=protocol::app_window::Viewport { width:787,height:547,width_px:Some(2360),height_px:Some(1640),density_dpi:Some(480) };
    {
        let mut layout=AppLayout::default();
        let _=layout.activate(&root);
        layout.fit_once(&root,viewport);
        let current=refresh_root(&root).ok_or_else(||anyhow!("Chrome window disappeared"))?;
        println!("REAL Chrome iPad fallback: {}x{} => {}x{}",root.width,root.height,current.width,current.height);
        ensure!(current.width>1100 && current.height>760,"Actual Chrome still too small");
        ensure!(current.width.abs_diff((current.height as u64*2360/1640) as u32)<20,"Actual Chrome aspect mismatch");
    }
    let mut restored=false;
    for _ in 0..30{
        if read_placement(&root).is_some_and(|p|placement_matches(&placement,&p)){restored=true;break;}
        std::thread::sleep(Duration::from_millis(50));
    }
    if !restored {
        let r=placement.rcNormalPosition;
        let current=read_placement(&root).map(|p| (p.showCmd,[p.rcNormalPosition.left,p.rcNormalPosition.top,p.rcNormalPosition.right,p.rcNormalPosition.bottom]));
        anyhow::bail!("Chrome placement was not restored: original={:?}, actual={current:?}",(placement.showCmd,[r.left,r.top,r.right,r.bottom]));
    }
    Ok(())
}
#[test]
#[ignore = "moves a disposable real Chrome window to an available virtual screen"]
fn native_real_ipad_chrome_virtual() -> Result<()> {
    let title=std::env::var("GDESK_REAL_WINDOW_TITLE")?;
    ensure!(title.starts_with("GDesk-Real-Acceptance-"));
    let root=list()?.into_iter().find(|w| w.title.contains(&title)
        && catalog::process_name(w.pid).is_some_and(|n|n.to_ascii_lowercase().contains("chrome")))
        .ok_or_else(||anyhow!("Disposable Chrome window unavailable"))?;
    let placement=read_placement(&root).ok_or_else(||anyhow!("Original placement unavailable"))?;
    let viewport=protocol::app_window::Viewport { width:915,height:636,width_px:Some(2746),height_px:Some(1908),density_dpi:Some(480) };
    ensure!(viewport.valid());
    {
        let mut layout=AppLayout::default();
        let _=layout.activate(&root);
        layout.start(&root,Some(viewport));
        for v in [viewport,protocol::app_window::Viewport{width:787,height:547,width_px:Some(2360),height_px:Some(1640),density_dpi:Some(480)}]{
            layout.fit(&root,v);
            let current=refresh_root(&root).ok_or_else(||anyhow!("Chrome window disappeared"))?;
            let output=layout.app_screen();
            println!("REAL Chrome iPad viewport={:?} virtual={} window={}x{} dpi={} screen={:?}",v.physical(),layout.has_virtual_output(),current.width,current.height,window_dpi(&current),output.map(|s|(s.width,s.height,s.view)));
            ensure!(current.width>1100 && current.height>760,"Virtual display fallback still too blurry");
            if layout.has_virtual_output(){
                ensure!(layout.placed_on_app_screen(&root),"Chrome not on owned virtual output");
                ensure!(unsafe{windows_sys::Win32::UI::WindowsAndMessaging::IsZoomed(root.id as usize as HWND)}!=0,
                    "Resizable Chrome was not natively maximized on the virtual screen");
            }
        }
    }
    let mut restored=false;
    for _ in 0..30{
        if read_placement(&root).is_some_and(|p|placement_matches(&placement,&p)){restored=true;break;}
        std::thread::sleep(Duration::from_millis(50));
    }
    if !restored {
        let r=placement.rcNormalPosition;
        let current=read_placement(&root).map(|p| (p.showCmd,[p.rcNormalPosition.left,p.rcNormalPosition.top,p.rcNormalPosition.right,p.rcNormalPosition.bottom]));
        anyhow::bail!("Chrome placement was not restored: original={:?}, actual={current:?}",(placement.showCmd,[r.left,r.top,r.right,r.bottom]));
    }
    Ok(())
}
#[test]
fn owned_virtual_output_fills_work_area_not_double_aspect_fit() {
    let viewport=protocol::app_window::Viewport::logical(390,844);
    assert_eq!(window_fit_size(viewport,[1080,2300],true),[1080,2300]);
    assert_ne!(window_fit_size(viewport,[1080,2300],false),[1080,2300]);
}
impl Drop for AppLayout {
    fn drop(&mut self) {
        // The display topology can move the window again after the first
        // rollback. On final teardown verify the saved state once more
        // after the dedicated display is gone, before clearing its lease.
        if let Some(saved)=self.saved.take(){
            let _=saved.original.restore();
            drop(self.own_output.take());
            if saved.original.restore(){saved.lease.clear();}
        }
    }
}

impl AppLayout {
    pub fn restore(&mut self) -> bool {
        self.detached = false;
        self.visible = None;
        self.work_area = None;
        if std::mem::take(&mut self.grew_output) && let Some(output) = &mut self.own_output {
            // The next window may fit the original phone-sized mode again.
            output.invalidate_fit();
        }
        let Some(saved) = self.saved.take() else { return true };
        if saved.original.restore() { saved.lease.clear(); return true; }
        // When the display and DPI change races the original placement,
        // release only our owned output and retry on the settled desktop.
        self.virtual_screen=None;
        self.virtual_initialized=false;
        drop(self.own_output.take());
        std::thread::sleep(Duration::from_millis(150));
        if saved.original.restore(){saved.lease.clear();true}else{self.saved=Some(saved);false}
    }
}

/// No input into covered content or a different foreground window. Check this
/// at injection time, on the input thread. It is not an input-isolation boundary.
pub fn allows_scoped_input(root: &Window, target: &Window, at: Option<(i32, i32)>) -> bool {
    if !default_desktop() {
        return false;
    }
    let Ok(_dpi) = PhysicalDpi::enter() else {
        return false;
    };
    let hwnd = target.id as usize as HWND;
    unsafe {
        if GetForegroundWindow() != hwnd
            || !scoped_window(root, hwnd).is_some_and(|current| target.same_target(&current))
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

// The full virtual display is the scope. Keyboard follows focus on that
// screen; pointer coordinates never cross into another display.
pub fn allows_screen_input(screen: AppScreen, at: Option<(i32, i32)>) -> bool {
    use windows_sys::Win32::Graphics::Gdi::{MonitorFromPoint, MonitorFromWindow, MONITOR_DEFAULTTONULL};
    if !default_desktop() || !screen.still_current() { return false; }
    let Ok(_dpi) = PhysicalDpi::enter() else { return false; };
    unsafe {
        if let Some((x, y)) = at {
            let point = POINT { x, y };
            return screen.contains(x, y)
                && MonitorFromPoint(point, MONITOR_DEFAULTTONULL) as isize == screen.monitor;
        }
        let hwnd = GetForegroundWindow();
        let mut bounds = RECT::default();
        !hwnd.is_null()
            && MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL) as isize == screen.monitor
            && DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS as u32,
                (&mut bounds as *mut RECT).cast(), size_of_val(&bounds) as u32) == 0
            && bounds.right > bounds.left && bounds.bottom > bounds.top
            && screen.contains(bounds.left, bounds.top)
            && screen.contains(bounds.right - 1, bounds.bottom - 1)
    }
}

pub fn allows_input(target: &Window, at: Option<(i32, i32)>) -> bool {
    allows_scoped_input(target, target, at)
}

// Modern WinUI/RichEdit and browser editors may not expose a Win32
// caret. Ask UIA for the active text range's geometry only; never GetText,
// GetValue, Select or ScrollIntoView. Moving endpoints of a range object
// is a read-only local selection of geometry, not an edit to the document.
fn uia_caret_rect(element:&windows::Win32::UI::Accessibility::IUIAutomationElement)->Option<[f64;4]> {
    use windows::Win32::{Foundation::BOOL,UI::Accessibility::{
        IUIAutomationTextPattern2,IUIAutomationTextPattern,IUIAutomationTextRange,
        UIA_TextPattern2Id,UIA_TextPatternId,TextPatternRangeEndpoint_Start,TextPatternRangeEndpoint_End,TextUnit_Character},
        System::{Com::SAFEARRAY,Ole::{SafeArrayDestroy,SafeArrayGetDim,SafeArrayGetElemsize,SafeArrayGetLBound,SafeArrayGetUBound,SafeArrayGetElement,SafeArrayGetVartype},Variant::VT_R8}};
    fn bounds(range:&IUIAutomationTextRange,last:bool)->Option<[f64;4]> {
        unsafe {
            let a=range.GetBoundingRectangles().ok()?;
            if a.is_null(){return None}
            struct Array(*mut SAFEARRAY);
            impl Drop for Array {fn drop(&mut self){let _=unsafe{SafeArrayDestroy(self.0)};}}
            let _guard=Array(a);
            if SafeArrayGetDim(a)!=1 || SafeArrayGetElemsize(a)!=8
                || SafeArrayGetVartype(a).is_ok_and(|t|t!=VT_R8){return None}
            let lo=SafeArrayGetLBound(a,1).ok()?;
            let hi=SafeArrayGetUBound(a,1).ok()?;
            let n=i64::from(hi)-i64::from(lo)+1;
            if n<4 || n%4!=0 || n>1024{return None}
            let start=if last{hi-3}else{lo};
            let mut r=[0f64;4];
            for (i,x) in r.iter_mut().enumerate(){
                SafeArrayGetElement(a,&(start+i as i32),(x as *mut f64).cast()).ok()?;
            }
            if !r.iter().all(|v|v.is_finite()) || r[2]<0. || r[3]<=0.{return None}
            r[2]=r[2].max(1.);
            Some(r)
        }
    }
    unsafe {
        let range=element.GetCurrentPatternAs::<IUIAutomationTextPattern2>(UIA_TextPattern2Id).ok()
            .and_then(|pattern|{let mut active=BOOL(0);let r=pattern.GetCaretRange(&mut active).ok()?;active.as_bool().then_some(r)})
            .or_else(||{
                let pattern=element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId).ok()?;
                let ranges=pattern.GetSelection().ok()?;
                if ranges.Length().ok()?!=1{return None}
                let r=ranges.GetElement(0).ok()?;
                // Collapse the range object to the end without changing the actual selection.
                r.MoveEndpointByRange(TextPatternRangeEndpoint_Start,&r,TextPatternRangeEndpoint_End).ok()?;
                Some(r)
            })?;
        if let Some(r)=bounds(&range,false){return Some(r)}
        // Some providers return no rectangles for a degenerate caret. Ask
        // for the adjacent character's bounds, never its text.
        let prev=range.Clone().ok()?;
        if prev.MoveEndpointByUnit(TextPatternRangeEndpoint_Start,TextUnit_Character,-1).ok().is_some_and(|n|n<0)
            && let Some(r)=bounds(&prev,true){return Some(r)}
        let next=range.Clone().ok()?;
        if next.MoveEndpointByUnit(TextPatternRangeEndpoint_End,TextUnit_Character,1).ok().is_some_and(|n|n>0){return bounds(&next,false)}
        None
    }
}

// Read-only global physical pixel geometry. Verify the same foreground
// root before and after UI Automation. Prefer the caret (a tiny target),
// then the focused editable control, without reading its value.
pub(crate) fn input_focus_rect()->Option<[f64;4]> {
    use windows::Win32::{System::Com::{CoInitializeEx,CoUninitialize,CoCreateInstance,CLSCTX_INPROC_SERVER,COINIT_MULTITHREADED},
        UI::Accessibility::{CUIAutomation,IUIAutomation,IUIAutomationValuePattern,UIA_ValuePatternId,UIA_EditControlTypeId,UIA_ComboBoxControlTypeId}};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetGUIThreadInfo,GUITHREADINFO};
    use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
    if !default_desktop(){return None}
    let _dpi=PhysicalDpi::enter().ok()?;
    let hwnd=unsafe{GetForegroundWindow()};
    if hwnd.is_null(){return None}
    let to_rect=|l:i32,t:i32,r:i32,b:i32| {
        let w=(i64::from(r)-i64::from(l)) as f64;
        let h=(i64::from(b)-i64::from(t)) as f64;
        (h>0. && w>=0.).then_some([f64::from(l),f64::from(t),w.max(1.),h])
    };
    let caret=unsafe{
        let mut info=GUITHREADINFO{cbSize:size_of_val(&GUITHREADINFO::default()) as u32,..Default::default()};
        if GetGUIThreadInfo(0,&mut info)!=0 && !info.hwndCaret.is_null()
            && GetAncestor(info.hwndCaret,GA_ROOT)==hwnd {
            let mut l=POINT{x:info.rcCaret.left,y:info.rcCaret.top};
            let mut r=POINT{x:info.rcCaret.right,y:info.rcCaret.bottom};
            if ClientToScreen(info.hwndCaret,&mut l)!=0 && ClientToScreen(info.hwndCaret,&mut r)!=0 {to_rect(l.x,l.y,r.x,r.y)}else{None}
        }else{None}
    };
    let automation=(||unsafe{
        CoInitializeEx(None,COINIT_MULTITHREADED).ok().ok()?;
        struct Com;impl Drop for Com{fn drop(&mut self){unsafe{CoUninitialize()}}}
        let _com=Com;
        let uia:IUIAutomation=CoCreateInstance(&CUIAutomation,None,CLSCTX_INPROC_SERVER).ok()?;
        let el=uia.GetFocusedElement().ok()?;
        if !el.CurrentHasKeyboardFocus().ok()?.as_bool() || !el.CurrentIsEnabled().ok()?.as_bool() {return None}
        // Secure inputs carry no focus metadata.
        if el.CurrentIsPassword().ok()?.as_bool(){return Some(None)}
        let native=el.CurrentNativeWindowHandle().ok()?;
        if native.0!=0 && GetAncestor(native.0 as HWND,GA_ROOT)!=hwnd {return None}
        let kind=el.CurrentControlType().ok()?;
        let editable=kind==UIA_EditControlTypeId || kind==UIA_ComboBoxControlTypeId
            || el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId).ok()
                .and_then(|p|p.CurrentIsReadOnly().ok()).is_some_and(|v|!v.as_bool());
        if !editable && caret.is_none(){return Some(None)}
        let field=el.CurrentBoundingRectangle().ok().and_then(|r|to_rect(r.left,r.top,r.right,r.bottom));
        let focused=caret.or_else(||uia_caret_rect(&el)).or(field);
        Some(focused)
    })();
    if !default_desktop() || unsafe{GetForegroundWindow()}!=hwnd{return None}
    // UIA unavailable: a real caret is still a useful geometry-only fallback.
    automation.unwrap_or(caret)
}

pub fn text_focused(root: &Window, target: &Window) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetGUIThreadInfo, GUITHREADINFO};
    let mut info = GUITHREADINFO::default();
    info.cbSize = size_of_val(&info) as _;
    let hwnd = target.id as usize as HWND;
    allows_scoped_input(root, target, None) && unsafe {
        GetGUIThreadInfo(target.thread, &mut info) != 0 && info.hwndActive == hwnd
            && !info.hwndCaret.is_null() && !info.hwndFocus.is_null()
            && GetAncestor(info.hwndFocus, GA_ROOT) == hwnd && GetAncestor(info.hwndCaret, GA_ROOT) == hwnd
    }
}

pub fn post_text(target: &Window, text: &str) -> bool {
    post_scoped_text(target, target, text)
}

pub fn post_scoped_text(scope: &Window, target: &Window, text: &str) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GUITHREADINFO, GetGUIThreadInfo};
    if !protocol::app_window::valid_app_text(text) || !allows_scoped_input(scope, target, None) {
        return false;
    }
    let root = target.id as usize as HWND;
    // Chromium/WebView and WinUI editors may live in a child input site or
    // a separate GUI queue. Posting WM_CHAR can succeed without the actual
    // editor receiving text. Use the same native Unicode injection as the
    // complete desktop, while keeping the exact authorized foreground root.
    let focus = || unsafe {
        if !allows_scoped_input(scope, target, None) {
            return None;
        }
        let mut info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..std::mem::zeroed()
        };
        if GetGUIThreadInfo(0, &mut info) == 0
            || info.hwndActive.is_null()
            || GetAncestor(info.hwndActive, GA_ROOT) != root
            || info.hwndFocus.is_null()
            || GetAncestor(info.hwndFocus, GA_ROOT) != root
        {
            return None;
        }
        Some(info.hwndFocus)
    };
    let Some(hwnd) = focus() else { return false };
    // Recheck the focus immediately before one ordered UTF-16 input batch.
    // No auto-activation, clipboard mutation or replay on partial failure.
    crate::video::send_unicode_text(text, || focus() == Some(hwnd))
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
    capture_source(&target, &target, width, height, fps, &tx, None)
}

pub fn capture_scoped(
    root: Window,
    target: Window,
    screen: Option<AppScreen>,
    width: usize,
    height: usize,
    fps: u32,
    tx: watch::Sender<(Instant, Arc<Vec<u8>>)>,
) -> Result<()> {
    capture_source(&root, &target, width, height, fps, &tx, screen)
}

fn capture_source(
    root: &Window, target: &Window, width: usize, height: usize, fps: u32,
    tx: &watch::Sender<(Instant, Arc<Vec<u8>>)>, screen: Option<AppScreen>,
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
        screen.map_or_else(
            || scoped_window(root, target.id as usize as HWND).is_some_and(|w| target.same_target(&w)),
            |display| display.still_current() && root_is_live(root)),
        "selected window changed"
    );
    // windows 0.54 caches agile WGC activation factories for the process
    // lifetime. Keep the MTA alive for exactly that lifetime, including gaps
    // between picker previews and restarted capture threads.
    use windows::Win32::System::Com::{CoIncrementMTAUsage, CO_MTA_USAGE_COOKIE};
    static MTA: std::sync::OnceLock<windows::core::Result<CO_MTA_USAGE_COOKIE>> = std::sync::OnceLock::new();
    MTA.get_or_init(|| unsafe { CoIncrementMTAUsage() }).clone()?;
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
    let item: GraphicsCaptureItem = if let Some(region) = screen {
        use windows::Win32::Graphics::Gdi::HMONITOR;
        unsafe { interop.CreateForMonitor(HMONITOR(region.monitor))? }
    } else {
        unsafe { interop.CreateForWindow(CaptureHwnd(target.id as isize))? }
    };
    let (sw, sh) = screen.map_or((target.width, target.height), |r| (r.width, r.height));
    let size = item.Size()?;
    ensure!(
        size.Width == sw as i32 && size.Height == sh as i32,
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
    // All application viewers draw their own pointer, including virtual displays.
    let _ = session.SetIsCursorCaptureEnabled(false);
    // Geometry can settle before DWM has composed the newly moved window.
    // Synchronize the compositor before opening the first monitor generation
    // so the decoder does not acknowledge a stale desktop frame.
    if screen.is_some() {
        let _ = unsafe { windows_sys::Win32::Graphics::Dwm::DwmFlush() };
        let _ = unsafe { windows_sys::Win32::Graphics::Dwm::DwmFlush() };
    }
    session.StartCapture()?;
    let result = (|| {
        let interval = Duration::from_secs_f64(1.0 / f64::from(fps.clamp(1, 60)));
        let mut stage = None;
        let mut next = vec![0; width * height * 3 / 2];
        let [_, _, source_w, source_h] = screen.map_or([0, 0, sw, sh], |s| s.view);
        let mut scaler = Nv12Scale::new(source_w as usize, source_h as usize, width, height);
        let mut first = false;
        let started = Instant::now();
        while !tx.is_closed() {
            let tick = Instant::now();
            ensure!(screen.is_none() || first || started.elapsed() < Duration::from_secs(2),
                "虚拟屏未返回首帧");
            ensure!(
                !invalid.load(Ordering::Acquire)
                    && default_desktop()
                    && screen.map_or_else(
                        || scoped_window(root, target.id as usize as HWND)
                            .is_some_and(|w| target.same_target(&w)),
                        |display| display.still_current() && root_is_live(root)),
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
                                desc.Width == sw
                                    && desc.Height == sh
                                    && desc.Format == DXGI_FORMAT_B8G8R8A8_UNORM,
                                "capture texture geometry does not match selected window"
                            );
                            desc.Width = sw;
                            desc.Height = sh;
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
                        let valid = !mapped.pData.is_null() && pitch >= sw as usize * 4;
                        if valid {
                            let data = std::slice::from_raw_parts(
                                mapped.pData.cast(),
                                pitch * sh as usize,
                            );
                            let [x, y, w, h] = screen.map_or([0, 0, sw, sh], |s| s.view);
                            scaler.convert(
                                &data[y as usize * pitch + x as usize * 4..],
                                pitch,
                                w as usize,
                                h as usize,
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
                            && screen.map_or_else(
                                || scoped_window(root, target.id as usize as HWND)
                                    .is_some_and(|w| target.same_target(&w)),
                                |display| display.still_current() && root_is_live(root)),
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
    const PICKER_BUDGET: Duration = Duration::from_millis(2500);
    let deadline = tokio::time::Instant::now() + PICKER_BUDGET;
    let (items_tx, mut items_rx) = tokio::sync::mpsc::channel(MAX_WINDOW_ART);
    // Optional preview work must never hold up the window selection.
    let previews = tokio::spawn(async move {
        for window in list.into_iter().take(MAX_WINDOW_ART) {
            if items_tx.is_closed() || tokio::time::Instant::now() >= deadline {
                break;
            }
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
            if items_tx.try_send(WindowArt { id, pid, icon_png, preview_png }).is_err() {
                break;
            }
        }
    });
    let mut items = Vec::new();
    while let Ok(Some(item)) = tokio::time::timeout_at(deadline, items_rx.recv()).await {
        items.push(item);
    }
    previews.abort();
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

// Center-aligned bilinear sampling avoids dropping thin font strokes when the
// encoder size is a non-integer reduction of the actual DWM window/crop.
// Build the coordinate tables once per capture generation, not per frame.
// Keep the original zero-resize conversion fast path for pixel-exact capture.
#[derive(Clone, Copy)]
struct ScaleTap {
    lo: usize,
    hi: usize,
    weight: u32,
}

fn scale_taps(src: usize, dst: usize) -> Vec<ScaleTap> {
    (0..dst).map(|i| {
        let coordinate = (((2 * i + 1) as i64 * src as i64 * 128) / dst as i64 - 128)
            .clamp(0, (src.saturating_sub(1) * 256) as i64) as usize;
        let lo = coordinate / 256;
        ScaleTap { lo, hi: (lo + 1).min(src - 1), weight: (coordinate % 256) as u32 }
    }).collect()
}

struct Nv12Scale {
    axes: Option<(Vec<ScaleTap>, Vec<ScaleTap>)>,
    horizontal: [Vec<u32>; 2],
    output: [Vec<u32>; 2],
    #[cfg(target_arch = "x86_64")]
    simd_cols: Option<(Vec<i32>, Vec<i32>, Vec<u32>)>,
}

#[inline]
fn blend_bgr(a: u32, b: u32, t: u32) -> u32 {
    // Independent packed red/blue lanes and a green lane. Eight-bit weights
    // avoid floating point and preserve exact colors at pixel centers.
    let inv = 256 - t;
    let rb = (((a & 0x00ff00ff) * inv + (b & 0x00ff00ff) * t + 0x00800080) >> 8) & 0x00ff00ff;
    let g = (((a & 0x0000ff00) * inv + (b & 0x0000ff00) * t + 0x00008000) >> 8) & 0x0000ff00;
    rb | g
}

#[inline]
fn pixel(src: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(src[i..i+4].try_into().unwrap()) & 0x00ffffff
}

fn horizontal_row(src: &[u8], pitch: usize, row: usize, cols: &[ScaleTap], dst: &mut [u32]) {
    let base = row*pitch;
    for (tap, out) in cols.iter().zip(dst) {
        *out = blend_bgr(pixel(src,base+tap.lo*4),pixel(src,base+tap.hi*4),tap.weight);
    }
}

#[cfg(target_arch = "x86_64")]
mod avx_scale {
    use super::{ScaleTap, blend_bgr, pixel};
    use std::arch::x86_64::*;

    #[target_feature(enable = "avx2")]
    unsafe fn mix(a: __m256i, b: __m256i, t: __m256i) -> __m256i {
        let inv=_mm256_sub_epi32(_mm256_set1_epi32(256),t);
        let rbmask=_mm256_set1_epi32(0x00ff00ff);
        let gmask=_mm256_set1_epi32(0x0000ff00);
        let lane=|mask,round| {
            let v=_mm256_add_epi32(
                _mm256_add_epi32(_mm256_mullo_epi32(_mm256_and_si256(a,mask),inv),
                    _mm256_mullo_epi32(_mm256_and_si256(b,mask),t)),_mm256_set1_epi32(round));
            _mm256_and_si256(_mm256_srli_epi32::<8>(v),mask)
        };
        _mm256_or_si256(lane(rbmask,0x00800080),lane(gmask,0x00008000))
    }

    // Indices originate from the bounded scaler taps; the frame mapping was
    // checked by the capture loop. Only complete eight-pixel groups are read.
    #[target_feature(enable = "avx2")]
    pub unsafe fn horizontal(src:&[u8],pitch:usize,row:usize,cols:&[ScaleTap],
        indices:&(Vec<i32>,Vec<i32>,Vec<u32>),out:&mut [u32]) {
        let base=row*pitch;
        let (lo,hi,weights)=indices;
        let n=out.len()/8*8;
        for x in (0..n).step_by(8) {
            let a=unsafe {_mm256_loadu_si256(lo.as_ptr().add(x).cast())};
            let b=unsafe {_mm256_loadu_si256(hi.as_ptr().add(x).cast())};
            let t=unsafe {_mm256_loadu_si256(weights.as_ptr().add(x).cast())};
            let ptr=unsafe {src.as_ptr().add(base).cast::<i32>()};
            let a=unsafe {_mm256_i32gather_epi32::<4>(ptr,a)};
            let b=unsafe {_mm256_i32gather_epi32::<4>(ptr,b)};
            let blended=unsafe {mix(a,b,t)};
            unsafe {_mm256_storeu_si256(out.as_mut_ptr().add(x).cast(),blended)};
        }
        for x in n..out.len() {
            let tap=cols[x];
            out[x]=blend_bgr(pixel(src,base+tap.lo*4),pixel(src,base+tap.hi*4),tap.weight);
        }
    }

    #[target_feature(enable = "avx2")]
    pub unsafe fn vertical(a:&[u32],b:&[u32],t:u32,out:&mut[u32]) {
        let n=out.len()/8*8;
        let weights=_mm256_set1_epi32(t as i32);
        for x in (0..n).step_by(8) {
            let top=unsafe {_mm256_loadu_si256(a.as_ptr().add(x).cast())};
            let bottom=unsafe {_mm256_loadu_si256(b.as_ptr().add(x).cast())};
            let p=unsafe {mix(top,bottom,weights)};
            unsafe {_mm256_storeu_si256(out.as_mut_ptr().add(x).cast(),p)};
        }
        for x in n..out.len(){out[x]=blend_bgr(a[x],b[x],t);}
    }

    #[target_feature(enable = "avx2")]
    pub unsafe fn nv12_rows(a:&[u32],b:&[u32],y0:&mut[u8],y1:&mut[u8],uv:&mut[u8]) -> usize {
        let n=a.len()/8*8;
        let mask=_mm256_set1_epi32(255);
        let rgb=|p| (
            _mm256_and_si256(_mm256_srli_epi32::<16>(p),mask),
            _mm256_and_si256(_mm256_srli_epi32::<8>(p),mask),
            _mm256_and_si256(p,mask)
        );
        let lin=|r,g,b,cr,cg,cb,round| _mm256_add_epi32(
            _mm256_add_epi32(_mm256_add_epi32(_mm256_mullo_epi32(r,_mm256_set1_epi32(cr)),
                _mm256_mullo_epi32(g,_mm256_set1_epi32(cg))),_mm256_mullo_epi32(b,_mm256_set1_epi32(cb))),
            _mm256_set1_epi32(round));
        let luma=|r,g,b| _mm256_min_epi32(_mm256_set1_epi32(235),_mm256_max_epi32(_mm256_set1_epi32(16),
            _mm256_add_epi32(_mm256_srli_epi32::<8>(lin(r,g,b,47,157,16,128)),_mm256_set1_epi32(16))));
        let chroma=|r,g,b,cr,cg,cb| _mm256_min_epi32(_mm256_set1_epi32(240),_mm256_max_epi32(_mm256_set1_epi32(16),
            _mm256_add_epi32(_mm256_srai_epi32::<10>(lin(r,g,b,cr,cg,cb,512)),_mm256_set1_epi32(128))));
        for x in (0..n).step_by(8) {
            let (ar,ag,ab)=rgb(unsafe {_mm256_loadu_si256(a.as_ptr().add(x).cast())});
            let (br,bg,bb)=rgb(unsafe {_mm256_loadu_si256(b.as_ptr().add(x).cast())});
            for (v,dst) in [(luma(ar,ag,ab),&mut y0[x..x+8]),(luma(br,bg,bb),&mut y1[x..x+8])] {
                let lo=_mm256_castsi256_si128(v);
                let hi=_mm256_extracti128_si256::<1>(v);
                let packed=_mm_packus_epi16(_mm_packus_epi32(lo,hi),_mm_setzero_si128());
                unsafe {_mm_storel_epi64(dst.as_mut_ptr().cast(),packed)};
            }
            let pair=|a,b| {
                let s=_mm256_add_epi32(a,b);
                _mm256_hadd_epi32(s,s)
            };
            let (r,g,b)=(pair(ar,br),pair(ag,bg),pair(ab,bb));
            let u=chroma(r,g,b,-26,-87,113);
            let v=chroma(r,g,b,112,-102,-10);
            let packed=|v|_mm_packus_epi16(_mm_packus_epi32(_mm256_castsi256_si128(v),_mm256_extracti128_si256::<1>(v)),_mm_setzero_si128());
            let both=_mm_unpacklo_epi8(packed(u),packed(v));
            // hadd duplicates two pairs in each 128-bit half. Select just
            // U/V for pairs 0,1,2,3, preserving NV12 chroma order.
            let rearranged=_mm_shuffle_epi8(both,_mm_setr_epi8(0,1,2,3,8,9,10,11,-1,-1,-1,-1,-1,-1,-1,-1));
            unsafe {_mm_storel_epi64(uv.as_mut_ptr().add(x).cast(),rearranged)};
        }
        n
    }
}
impl Nv12Scale {
    fn new(sw: usize, sh: usize, w: usize, h: usize) -> Self {
        let resized=sw!=w || sh!=h;
        let axes=resized.then(|| (scale_taps(sw, w), scale_taps(sh, h)));
        #[cfg(target_arch = "x86_64")]
        let simd_cols=axes.as_ref().filter(|_|std::is_x86_feature_detected!("avx2"))
            .map(|(cols,_)|(cols.iter().map(|c|c.lo as i32).collect(),
                cols.iter().map(|c|c.hi as i32).collect(),cols.iter().map(|c|c.weight).collect()));
        Self {
            axes,
            #[cfg(target_arch = "x86_64")]
            simd_cols,
            horizontal: std::array::from_fn(|_| vec![0; if resized {w}else{0}]),
            output: std::array::from_fn(|_| vec![0; if resized {w}else{0}]),
        }
    }

    fn convert(&mut self, src: &[u8], pitch: usize, sw: usize, sh: usize, dst: &mut [u8], w: usize, h: usize) {
        let Some((cols, rows)) = &self.axes else {
            nv12(src, pitch, sw, sh, dst, w, h);
            return;
        };
        let (luma, uv) = dst.split_at_mut(w * h);
        let mut cached=[usize::MAX;2];
        let horizontal=|src:&[u8],pitch,row,cols:&[ScaleTap],dst:&mut [u32]|{
            #[cfg(target_arch = "x86_64")]
            if let Some(indices)=&self.simd_cols {
                unsafe {avx_scale::horizontal(src,pitch,row,cols,indices,dst)};return;
            }
            horizontal_row(src,pitch,row,cols,dst);
        };
        for y in (0..h).step_by(2) {
            for dy in 0..2 {
                let tap=rows[y+dy];
                // Reuse the horizontal samples when neighboring output rows
                // share a source row. Scratch buffers live for this generation.
                if cached[1]==tap.lo {
                    self.horizontal.swap(0,1);cached.swap(0,1);
                }
                if cached[0]!=tap.lo {
                    horizontal(src,pitch,tap.lo,cols,&mut self.horizontal[0]);
                    cached[0]=tap.lo;
                }
                if tap.lo==tap.hi || tap.weight==0 {
                    self.output[dy].copy_from_slice(&self.horizontal[0]);
                } else {
                    if cached[1]!=tap.hi {
                        horizontal(src,pitch,tap.hi,cols,&mut self.horizontal[1]);
                        cached[1]=tap.hi;
                    }
                    #[cfg(target_arch = "x86_64")]
                    if self.simd_cols.is_some() {
                        unsafe {avx_scale::vertical(&self.horizontal[0],&self.horizontal[1],tap.weight,&mut self.output[dy])}
                        continue;
                    }
                    for ((top,bottom),out) in self.horizontal[0].iter().zip(&self.horizontal[1]).zip(&mut self.output[dy]) {
                        *out=blend_bgr(*top,*bottom,tap.weight);
                    }
                }
            }
            #[cfg(target_arch = "x86_64")]
            let first=if self.simd_cols.is_some(){
                let (a,b)=luma[y*w..(y+2)*w].split_at_mut(w);
                unsafe {avx_scale::nv12_rows(&self.output[0],&self.output[1],a,b,&mut uv[y/2*w..(y/2+1)*w])}
            }else{0};
            #[cfg(not(target_arch = "x86_64"))]
            let first=0;
            for x in (first..w).step_by(2) {
                let mut sum = [0; 3];
                for dy in 0..2 {
                    for dx in x..x+2 {
                        let p = self.output[dy][dx];
                        let (r, g, b) = (((p>>16)&255) as i32, ((p>>8)&255) as i32, (p&255) as i32);
                        luma[(y+dy)*w+dx] = (((47*r+157*g+16*b+128)>>8)+16).clamp(16,235) as u8;
                        sum[0] += r;
                        sum[1] += g;
                        sum[2] += b;
                    }
                }
                let [r,g,b] = sum;
                let i = y/2*w+x;
                uv[i] = (((-26*r-87*g+113*b+512)>>10)+128).clamp(16,240) as u8;
                uv[i+1] = (((112*r-102*g-10*b+512)>>10)+128).clamp(16,240) as u8;
            }
        }
    }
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
pub(crate) mod tests {
    use super::*;

    #[test]
    fn window_scope_requires_an_unbroken_owner_chain() {
        let links = |id| match id {
            2 => Some(1),
            3 => Some(2),
            4 => None, // intermediate window from another process
            5 => Some(4),
            6 => Some(0), // independent window, even if process is identical
            7 => Some(8),
            8 => Some(7),
            _ => None,
        };
        assert!(owned_by(1, 1, links));
        assert!(owned_by(1, 2, links));
        assert!(owned_by(1, 3, links));
        assert!(!owned_by(1, 5, links));
        assert!(!owned_by(1, 6, links));
        assert!(!owned_by(1, 7, links));
    }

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

    #[test]
    fn fractional_app_scaling_retains_thin_text_strokes_and_native_pixels() {
        // A 1-pixel alternating glyph stem pattern was completely discarded
        // by floor sampling at 2:1. Center-aligned samples retain its coverage.
        let src:Vec<u8>=(0..16).flat_map(|i| {
            let c=if i%2==0 {0}else{255};
            [c,c,c,255]
        }).collect();
        let mut old=[0;6];
        let mut filtered=[0;6];
        nv12(&src,16,4,4,&mut old,2,2);
        Nv12Scale::new(4,4,2,2).convert(&src,16,4,4,&mut filtered,2,2);
        assert_eq!(&old[..4], &[16;4]);
        assert!(filtered[..4].iter().all(|&v| (125..=128).contains(&v)));
        assert_eq!(&filtered[4..], &[128,128]);
        let mut native=[0;24];
        let mut expected=[0;24];
        nv12(&src,16,4,4,&mut expected,4,4);
        Nv12Scale::new(4,4,4,4).convert(&src,16,4,4,&mut native,4,4);
        assert_eq!(native,expected);
    }

    #[test]
    #[cfg(target_arch = "x86_64")]
    fn scalar_and_avx_resampling_are_byte_identical() {
        let (sw,sh,w,h)=(37,27,28,20);
        let src:Vec<u8>=(0..sw*sh*4).map(|i|((i*7919+i/3*13)%256) as u8).collect();
        let mut optimized=Nv12Scale::new(sw,sh,w,h);
        if optimized.simd_cols.is_none(){return}
        let mut scalar=Nv12Scale::new(sw,sh,w,h);scalar.simd_cols=None;
        let mut a=vec![0;w*h*3/2];let mut b=a.clone();
        optimized.convert(&src,sw*4,sw,sh,&mut a,w,h);
        scalar.convert(&src,sw*4,sw,sh,&mut b,w,h);
        assert_eq!(a,b);
    }
    #[tokio::test]
    #[ignore = "read-only quality probe on a real, visible Telegram window; no frame saved"]
    async fn native_real_telegram_text_scaler() -> Result<()> {
        let target=list()?.into_iter().filter(|w| catalog::process_name(w.pid)
            .is_some_and(|n|n.to_ascii_lowercase().contains("telegram")))
            .find_map(|w|refresh_root(&w)).ok_or_else(||anyhow!("No visible Telegram window"))?;
        let (sw,sh)=(target.width as usize & !1,target.height as usize & !1);
        ensure!(sw>=640 && sh>=360,"Telegram window too small");
        let (tx,mut rx)=watch::channel((Instant::now(),Arc::new(Vec::new())));
        let worker=std::thread::spawn(move || capture(target,sw,sh,30,tx));
        let changed=tokio::time::timeout(Duration::from_secs(4),rx.changed()).await;
        let native=rx.borrow().1.clone();
        drop(rx);
        worker.join().map_err(|_|anyhow!("capture thread panic"))??;
        ensure!(changed.is_ok_and(|r|r.is_ok()) && native.len()==sw*sh*3/2,"no native Telegram frame");
        // For the same real source frame, reconstruct only luminance and compare
        // both scaling methods against an independent antialiased reference.
        // No cropped chat messages or frames leave this process.
        let gray:Vec<u8>=native[..sw*sh].iter().map(|&y| (((i32::from(y)-16)*255+109)/219).clamp(0,255) as u8).collect();
        let bgra:Vec<u8>=gray.iter().flat_map(|&v|[v,v,v,255]).collect();
        let reference=image::GrayImage::from_raw(sw as u32,sh as u32,gray).unwrap();
        for pct in [96,80,50] {
            let (w,h)=(sw*pct/100 & !3,sh*pct/100 & !1);
            let mut old=vec![0;w*h*3/2];let mut new=old.clone();
            let mut scaler=Nv12Scale::new(sw,sh,w,h);
            let before=Instant::now();
            for _ in 0..5 {nv12(&bgra,sw*4,sw,sh,&mut old,w,h);}
            let old_ms=before.elapsed().as_secs_f64()*200.;
            let before=Instant::now();
            for _ in 0..5 {scaler.convert(&bgra,sw*4,sw,sh,&mut new,w,h);}
            let new_ms=before.elapsed().as_secs_f64()*200.;
            let reference=image::imageops::resize(&reference,w as u32,h as u32,image::imageops::FilterType::Lanczos3);
            let mae=|data:&[u8]| reference.as_raw().iter().zip(data).map(|(&a,&b)| {
                let y=((220*i32::from(a)+128)>>8)+16;
                (i32::from(b)-y.clamp(16,235)).abs() as f64
            }).sum::<f64>()/(w*h) as f64;
            let (old_error,new_error)=(mae(&old),mae(&new));
            println!("REAL Telegram {sw}x{sh} -> {w}x{h}, luma MAE {:.3}->{:.3}, conversion {:.2}->{:.2}ms",old_error,new_error,old_ms,new_ms);
            ensure!(new_error < old_error,"resampling failed to improve real-window luma fidelity");
            ensure!(new_ms<16.7,"resampling itself exceeds 60Hz frame budget");
        }
        Ok(())
    }
    pub(crate) fn assert_fills_work_area(window: &Window, viewport: protocol::app_window::Viewport) -> Result<()> {
        use windows_sys::Win32::Graphics::Gdi::{
            GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromWindow,
        };
        let _dpi = PhysicalDpi::enter()?;
        let hwnd = window.id as usize as HWND;
        let mut bounds = RECT::default();
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        unsafe {
            ensure!(windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut bounds) != 0, "no window bounds");
            let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL);
            ensure!(!monitor.is_null() && GetMonitorInfoW(monitor, &mut info) != 0, "no work area");
        }
        let area = info.rcWork;
        let limit = [
            (area.right - area.left - (bounds.right - bounds.left - window.width as i32)) as u32,
            (area.bottom - area.top - (bounds.bottom - bounds.top - window.height as i32)) as u32,
        ];
        let [w, h] = viewport.fit_window(limit);
        ensure!(window.width.abs_diff(w) <= 2 && window.height.abs_diff(h) <= 2,
            "visible window {}x{}, expected {w}x{h}", window.width, window.height);
        Ok(())
    }
    pub(crate) struct TestWindow(std::process::Child);
    impl Drop for TestWindow {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    pub(crate) fn spawn_test_window(role: &str) -> Result<(TestWindow, Window)> {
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

    #[test]
    fn placement_tracking_compares_show_state_and_normal_bounds() {
        let mut expected = WINDOWPLACEMENT::default();
        expected.showCmd = windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL as _;
        expected.rcNormalPosition = RECT { left: 100, top: 70, right: 600, bottom: 560 };
        let mut current = expected;
        current.flags |= windows_sys::Win32::UI::WindowsAndMessaging::WPF_ASYNCWINDOWPLACEMENT;
        assert!(placement_matches(&expected, &current));
        current.showCmd = windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWMINIMIZED as _;
        assert!(!placement_matches(&expected, &current));
        current = expected;
        current.rcNormalPosition.bottom += 10;
        assert!(!placement_matches(&expected, &current));
    }

    #[test]
    #[ignore = "starts a helper process with its own interactive test window"]
    fn native_orphaned_layout_recovery() -> Result<()> {
        if let Ok(id) = std::env::var("GDESK_CRASH_FIXTURE") {
            let id: u64 = id.parse()?;
            let root = list()?.into_iter().find(|w| w.id == id && w.title == "GDesk capture smoke (layout)")
                .ok_or_else(|| anyhow!("missing test window"))?;
            let mut layout = AppLayout::default();
            layout.start(&root, Some(protocol::app_window::Viewport::logical(720, 520)));
            ensure!(layout.has_virtual_output() && layout.placed_on_app_screen(&root));
            // Simulate process loss: skip all Drop implementations.
            std::process::exit(77);
        }
        ensure!(test_mobile_mode().is_none() && spare_virtual_output());
        let (_fixture, root) = spawn_test_window("layout")?;
        let before = read_placement(&root).unwrap();
        let status = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", "app_window_windows::tests::native_orphaned_layout_recovery", "--ignored"])
            .env("GDESK_CRASH_FIXTURE",root.id.to_string()).status()?;
        recover_layouts();
        assert_eq!(status.code(), Some(77));
        assert!(placement_matches(&before, &read_placement(&root).unwrap()));
        assert!(test_mobile_mode().is_none());
        Ok(())
    }

    #[test]
    #[ignore = "uses a synthetic window on an unlocked interactive Windows desktop"]
    fn native_layout_restores_initial_minimized_state() -> Result<()> {
        use windows_sys::Win32::UI::WindowsAndMessaging::{SW_MINIMIZE, SW_SHOWMINIMIZED};
        let (_helper, root) = spawn_test_window("layout")?;
        let hwnd = root.id as usize as HWND;
        ensure!(unsafe { ShowWindowAsync(hwnd, SW_MINIMIZE) } != 0, "initial minimize failed");
        for _ in 0..50 {
            if unsafe { IsIconic(hwnd) } != 0 { break; }
            std::thread::sleep(Duration::from_millis(20));
        }
        ensure!(unsafe { IsIconic(hwnd) } != 0, "fixture was not minimized");
        let initial = read_placement(&root).ok_or_else(|| anyhow!("no initial placement"))?;
        let mut layout = AppLayout::default();
        layout.activate(&root);
        ensure!(unsafe { IsIconic(hwnd) } == 0, "target was not restored");
        layout.fit(&root, protocol::app_window::Viewport::logical(360, 590));
        drop(layout);
        for _ in 0..50 {
            if read_placement(&root).is_some_and(|after| {
                after.showCmd == SW_SHOWMINIMIZED as u32 && placement_matches(&initial, &after)
            }) { return Ok(()); }
            std::thread::sleep(Duration::from_millis(20));
        }
        anyhow::bail!("original minimized placement was not restored")
    }

    #[test]
    #[ignore = "uses a synthetic window on an unlocked interactive Windows desktop"]
    fn native_layout_restores_initial_maximized_state() -> Result<()> {
        use windows_sys::Win32::UI::WindowsAndMessaging::{IsZoomed, SW_MAXIMIZE};
        let (_helper, root) = spawn_test_window("layout")?;
        let hwnd = root.id as usize as HWND;
        ensure!(unsafe { ShowWindowAsync(hwnd, SW_MAXIMIZE) } != 0, "initial maximize failed");
        for _ in 0..50 {
            if unsafe { IsZoomed(hwnd) } != 0 { break; }
            std::thread::sleep(Duration::from_millis(20));
        }
        ensure!(unsafe { IsZoomed(hwnd) } != 0, "fixture was not maximized");
        let initial = read_placement(&root).ok_or_else(|| anyhow!("no initial placement"))?;
        let mut layout = AppLayout::default();
        layout.fit(&root, protocol::app_window::Viewport::logical(360, 590));
        ensure!(unsafe { IsZoomed(hwnd) } == 0, "target was not resized");
        drop(layout);
        for _ in 0..50 {
            if read_placement(&root).is_some_and(|after| placement_matches(&initial, &after)) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        anyhow::bail!("original maximized placement was not restored")
    }

    #[test]
    #[ignore = "opens a synthetic resizable window on an interactive Windows desktop"]
    fn native_phone_layout_restores_and_respects_fixed_windows() -> Result<()> {
        use protocol::app_window::Viewport;
        let (_owner, root) = spawn_test_window("layout")?;
        let (_other, fixed) = spawn_test_window("fixed")?;
        let portrait = Viewport::logical(360, 590);
        let mut layout = AppLayout::default();
        layout.fit(&fixed, portrait);
        assert!(fixed.same_target(&refresh_root(&fixed).unwrap()));
        layout.fit(&root, portrait);
        let resized = refresh_root(&root).unwrap();
        assert!(resized.height > root.height && resized.height > resized.width);
        layout.fit(&root, Viewport::logical(560, 310));
        let landscape = refresh_root(&root).unwrap();
        assert!(landscape.width > landscape.height);
        drop(layout);
        for _ in 0..50 {
            if refresh_root(&root).is_some_and(|w| w.same_target(&root)) { return Ok(()); }
            std::thread::sleep(Duration::from_millis(20));
        }
        anyhow::bail!("original bounds not restored")
    }

    #[test]
    #[ignore = "requires an inactive MttVDD output and an unlocked Windows desktop"]
    fn virtual_app_moves_and_restores() -> Result<()> {
        let (_owner, root) = spawn_test_window("layout")?;
        ensure!(!on_virtual_monitor(&root), "fixture must start on a physical screen");
        let mut layout = AppLayout::default();
        layout.start(&root, Some(protocol::app_window::Viewport::logical(390, 780)));
        assert!(on_virtual_monitor(&root));
        assert!(refresh_root(&root).is_some_and(|w| w.height > w.width));
        layout.fit(&root, protocol::app_window::Viewport::logical(780, 390));
        assert!(on_virtual_monitor(&root));
        assert!(refresh_root(&root).is_some_and(|w| w.width > w.height));
        drop(layout);
        assert!(virtual_monitor().is_none());
        for _ in 0..60 {
            if refresh_root(&root).is_some_and(|w| w.same_target(&root)) { return Ok(()); }
            std::thread::sleep(Duration::from_millis(25));
        }
        anyhow::bail!("fixture did not return to its original position")
    }

    #[test]
    #[ignore = "requires an unlocked Windows desktop and inactive MttVDD output"]
    fn native_minimum_window_is_wholly_visible_and_restored() -> Result<()> {
        use protocol::app_window::Viewport;
        ensure!(test_mobile_mode().is_none() && spare_virtual_output(), "no spare virtual output");
        let (_owner, root) = spawn_test_window("minimum")?;
        let before = read_placement(&root).unwrap();
        let mut layout = AppLayout::default();
        layout.start(&root, Some(Viewport::logical(720, 320)));
        ensure!(layout.has_virtual_output() && layout.placed_on_app_screen(&root), "window not on session output");
        let current = refresh_root(&root).unwrap();
        let screen = layout.app_screen().ok_or_else(|| anyhow!("window exceeds virtual output"))?;
        assert_eq!(screen.view[2..], [current.width, current.height]);
        eprintln!("whole minimum window {}x{}, virtual screen {}x{}, view {:?}", current.width, current.height, screen.width, screen.height, screen.view);
        drop(layout);
        assert!(test_mobile_mode().is_none());
        assert!(placement_matches(&before, &read_placement(&root).unwrap()));
        Ok(())
    }

    #[test]
    #[ignore = "opens synthetic no-activation windows on an interactive Windows desktop"]
    fn native_window_scope_accepts_owned_modals_and_rejects_other_windows() -> Result<()> {
        use windows_sys::Win32::UI::WindowsAndMessaging::FindWindowW;
        let (_owner, root) = spawn_test_window("scope")?;
        let (_elsewhere, foreign) = spawn_test_window("blue")?;
        let dialog_title = crate::desktop::wide("GDesk scoped synthetic dialog");
        let other_title = crate::desktop::wide("GDesk scoped unrelated window");
        let deadline = Instant::now() + Duration::from_secs(3);
        let dialog = loop {
            let hwnd = unsafe { FindWindowW(std::ptr::null(), dialog_title.as_ptr()) };
            if !hwnd.is_null() {
                break hwnd;
            }
            ensure!(Instant::now() < deadline, "synthetic dialog not visible");
            std::thread::sleep(Duration::from_millis(20));
        };
        let other = unsafe { FindWindowW(std::ptr::null(), other_title.as_ptr()) };
        ensure!(!other.is_null(), "missing unrelated synthetic window");
        let _dpi = PhysicalDpi::enter()?;
        let actual = scoped_window(&root, dialog)
            .ok_or_else(|| anyhow!("same-process owned dialog not captured by scope"))?;
        assert_ne!(actual.id, root.id);
        assert_eq!(actual.pid, root.pid);
        assert_eq!(actual.process_start, root.process_start);
        assert!(scoped_window(&root, other).is_none(), "same-process unowned window was accepted");
        assert!(scoped_window(&root, foreign.id as usize as HWND).is_none(), "foreign process was accepted");
        let mut reused_root = root.clone();
        reused_root.process_start ^= 1;
        assert!(scoped_window(&reused_root, dialog).is_none(), "stale root was accepted");
        Ok(())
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
            if l != 0 && matches!(msg, WM_GETMINMAXINFO | WM_WINDOWPOSCHANGING)
                && std::env::var("GDESK_WGC_TEST_ROLE").as_deref() == Ok("minimum")
            {
                if msg == WM_GETMINMAXINFO {
                    let info = unsafe { &mut *(l as *mut MINMAXINFO) };
                    info.ptMinTrackSize.x = 850;
                    info.ptMinTrackSize.y = 780;
                    return 0;
                }
                let pos = unsafe { &mut *(l as *mut WINDOWPOS) };
                if pos.flags & SWP_NOSIZE == 0 {
                    pos.cx = pos.cx.max(850);
                    pos.cy = pos.cy.max(780);
                }
            }
            unsafe { DefWindowProcW(window, msg, w, l) }
        }
        unsafe {
            let class = crate::desktop::wide("GDeskWgcCaptureSmoke");
            let title = crate::desktop::wide(&format!("GDesk capture smoke ({role})"));
            let instance = GetModuleHandleW(std::ptr::null());
            let brush = CreateSolidBrush(if role == "red" || role == "switch-red" { 0x0000ff } else { 0xff0000 });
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
                if role.starts_with("switch") || role == "minimum" { 0 } else { WS_EX_NOACTIVATE | WS_EX_TOPMOST },
                class.as_ptr(),
                title.as_ptr(),
                if role == "layout" || role == "minimum" || role.starts_with("switch") { WS_OVERLAPPEDWINDOW | WS_VISIBLE } else { WS_POPUP | WS_VISIBLE },
                90,
                130,
                if role == "minimum" { 850 } else { 320 },
                if role == "minimum" { 780 } else { 220 },
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                instance,
                std::ptr::null(),
            );
            ensure!(!window.is_null(), "create synthetic window");
            if role == "scope" {
                for (title, owner) in [
                    ("GDesk scoped unrelated window", std::ptr::null_mut()),
                    ("GDesk scoped synthetic dialog", window),
                ] {
                    let title = crate::desktop::wide(title);
                    let popup = CreateWindowExW(
                        WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                        class.as_ptr(),
                        title.as_ptr(),
                        WS_POPUP | WS_VISIBLE,
                        100, 140, 180, 100,
                        owner, std::ptr::null_mut(), instance, std::ptr::null(),
                    );
                    ensure!(!popup.is_null(), "create synthetic popup");
                }
            }
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) use monitor::test_mobile_mode;


#[tokio::test]
#[ignore = "requires a real Chrome, Explorer or Notepad window on the interactive desktop"]
async fn native_real_window_picker_geometry() -> Result<()> {
    let candidates=list()?;
    let only=std::env::var("GDESK_REAL_WINDOW_TITLE").ok();
    // The picker lists minimized windows, but read-only acceptance is
    // intentionally limited to already visible, non-minimized windows.
    let (window,current)=candidates.into_iter().filter(|w| {
        let name=catalog::process_name(w.pid).unwrap_or_default().to_ascii_lowercase();
        ["chrome","explorer","notepad"].iter().any(|n|name.contains(n))
            && only.as_ref().is_none_or(|title|w.title.contains(title))
    }).find_map(|w| refresh_root(&w).map(|current|(w,current)))
        .ok_or_else(||anyhow!("No actual non-minimized Chrome, Explorer or Notepad window available on the interactive desktop"))?;
    let kind=catalog::process_name(window.pid).unwrap_or_default();
    ensure!(current.width>0 && current.height>0 && current.pid==window.pid && current.id==window.id);
    let items=picker_art(vec![current.clone()]).await;
    ensure!(items.iter().any(|x| x.id==window.id && x.pid==window.pid), "actual window art identity mismatch");
    let preview=items.iter().any(|x| x.preview_png.is_some());
    println!("actual {kind}: {}x{}, picker preview={preview}",current.width,current.height);
    ensure!(preview,"No actual window preview produced; interactive capture grant or desktop missing");
    Ok(())
}

#[test]
#[ignore = "moves only a named disposable real Notepad window to a spare supported VDD, then restores it"]
fn native_real_notepad_virtual_screen_roundtrip() -> Result<()> {
    let title=std::env::var("GDESK_REAL_WINDOW_TITLE")
        .map_err(|_|anyhow!("Explicit disposable real window title required"))?;
    ensure!(title.starts_with("GDesk-Real-Acceptance-"));
    let root=list()?.into_iter().find(|w| w.title.contains(&title)
            && catalog::process_name(w.pid).is_some_and(|n|n.to_ascii_lowercase().contains("notepad")))
        .ok_or_else(||anyhow!("Disposable native Notepad window missing"))?;
    let original=read_placement(&root).ok_or_else(||anyhow!("Original placement unavailable"))?;
    ensure!(spare_virtual_output(),"No disconnected supported private virtual output available");
    {
        let mut layout=AppLayout::default();
        layout.activate(&root);
        layout.start(&root,Some(protocol::app_window::Viewport::logical(390,844)));
        ensure!(layout.has_virtual_output(),"Could not exclusively acquire and configure spare VDD");
        for (label,viewport) in [
            ("portrait",protocol::app_window::Viewport::logical(390,844)),
            ("landscape",protocol::app_window::Viewport::logical(844,390)),
            ("portrait-again",protocol::app_window::Viewport::logical(390,844)),
            ("landscape-again",protocol::app_window::Viewport::logical(844,390)),
            ("portrait-final",protocol::app_window::Viewport::logical(390,844)),
        ] {
            layout.fit(&root,viewport);
            let current=refresh_root(&root).ok_or_else(||anyhow!("Real Notepad disappeared"))?;
            let screen=layout.app_screen().ok_or_else(|| {
                let full = layout.own_output.as_ref().and_then(|out| out.screen());
                anyhow!("Notepad not wholly inside virtual screen: window {}x{} @ {},{}; output {:?}; work {:?}; detached {}; saved {}",current.width,current.height,current.x,current.y,full.map(|s|(s.x,s.y,s.width,s.height)),layout.work_area,layout.detached,layout.saved.is_some())
            })?;
            ensure!(layout.placed_on_app_screen(&current),"Notepad remains on physical screen");
            let [left,top,right,bottom]=layout.work_area.ok_or_else(||anyhow!("No monitor work area"))?;
            let area_w=(right-left).max(1) as f64;
            let area_h=(bottom-top).max(1) as f64;
            let coverage=(current.width as f64/area_w)*(current.height as f64/area_h);
            println!("REAL Notepad {label}: window={}x{} display={}x{} work={}x{} coverage={:.1}%",
                current.width,current.height,screen.width,screen.height,area_w,area_h,coverage*100.);
            ensure!(coverage>=0.94,"Real window leaves excessive unused virtual work area");
        }
    }
    let mut restored=false;
    for _ in 0..100 {
        if read_placement(&root).is_some_and(|p|placement_matches(&original,&p)) && spare_virtual_output(){
            restored=true;
            break;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    ensure!(restored,"Original real window or disconnected VDD not restored");
    println!("REAL Notepad original layout and idle virtual output restored");
    Ok(())
}

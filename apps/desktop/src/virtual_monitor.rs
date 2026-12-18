//! Identify a live, extended MttVDD output by its GDI adapter. Never use
//! DISPLAY2, monitor order, or a screen size as proof of a virtual display.
use super::PhysicalDpi;
use windows_sys::Win32::{Devices::Display::*, Foundation::POINT, Graphics::Gdi::*};

fn name(w: &[u16]) -> String {
    String::from_utf16_lossy(w.split(|&v| v == 0).next().unwrap_or_default())
}

fn is_vdd(id: &str, label: &str, flags: u32) -> bool {
    flags
        & (DISPLAY_DEVICE_ATTACHED_TO_DESKTOP
            | DISPLAY_DEVICE_PRIMARY_DEVICE
            | DISPLAY_DEVICE_MIRRORING_DRIVER
            | DISPLAY_DEVICE_DISCONNECT)
        == DISPLAY_DEVICE_ATTACHED_TO_DESKTOP
        && (id.eq_ignore_ascii_case(r"ROOT\MTTVDD")
            || id.eq_ignore_ascii_case("MTTVDD")
            || label.eq_ignore_ascii_case("Virtual Display Driver"))
}

fn extended(device: &[u16; 32]) -> bool {
    unsafe {
        let (mut n, mut m) = (0, 0);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut n, &mut m) != 0 {
            return false;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); n as _];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); m as _];
        if QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut n,
            paths.as_mut_ptr(),
            &mut m,
            modes.as_mut_ptr(),
            std::ptr::null_mut(),
        ) != 0
        {
            return false;
        }
        let mut found = false;
        for path in paths.into_iter().take(n as _) {
            let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
            source.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                size: size_of_val(&source) as _,
                adapterId: path.sourceInfo.adapterId,
                id: path.sourceInfo.id,
            };
            if DisplayConfigGetDeviceInfo(&mut source.header) != 0 {
                return false;
            }
            if name(&source.viewGdiDeviceName) == name(device) {
                if found {
                    return false;
                } // duplicated source
                found = true;
            }
        }
        found
    }
}

pub fn virtual_monitor() -> Option<HMONITOR> {
    let _dpi = PhysicalDpi::enter().ok()?;
    unsafe {
        for i in 0..64 {
            let mut adapter = DISPLAY_DEVICEW::default();
            adapter.cb = size_of_val(&adapter) as _;
            if EnumDisplayDevicesW(std::ptr::null(), i, &mut adapter, 0) == 0 {
                break;
            }
            if !is_vdd(
                &name(&adapter.DeviceID),
                &name(&adapter.DeviceString),
                adapter.StateFlags,
            ) || !extended(&adapter.DeviceName)
            {
                continue;
            }
            let mut mode = DEVMODEW::default();
            mode.dmSize = size_of_val(&mode) as _;
            if EnumDisplaySettingsW(
                adapter.DeviceName.as_ptr(),
                ENUM_CURRENT_SETTINGS,
                &mut mode,
            ) == 0
            {
                continue;
            }
            let pos = mode.Anonymous1.Anonymous2.dmPosition;
            let monitor = MonitorFromPoint(POINT { x: pos.x, y: pos.y }, MONITOR_DEFAULTTONULL);
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = size_of_val(&info) as _;
            if !monitor.is_null()
                && GetMonitorInfoW(monitor, &mut info.monitorInfo) != 0
                && info.monitorInfo.dwFlags == 0
                && name(&info.szDevice) == name(&adapter.DeviceName)
            {
                return Some(monitor);
            }
        }
        None
    }
}

#[test]
fn never_select_primary_mirrored_disconnected_or_physical() {
    let active = DISPLAY_DEVICE_ATTACHED_TO_DESKTOP;
    assert!(is_vdd(r"Root\MttVDD", "", active));
    for flags in [
        0,
        active | DISPLAY_DEVICE_PRIMARY_DEVICE,
        active | DISPLAY_DEVICE_MIRRORING_DRIVER,
        active | DISPLAY_DEVICE_DISCONNECT,
    ] {
        assert!(!is_vdd("MttVDD", "Virtual Display Driver", flags));
    }
    assert!(!is_vdd("PCI", "GPU", active));
}

// A session can crop only a complete document on the verified output. If it
// leaves this monitor, loses focus, or another application covers the crop,
// fall back to WGC's HWND source. Thumbnails never use a monitor.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Crop {
    pub monitor: isize,
    pub width: u32,
    pub height: u32,
    pub left: u32,
    pub top: u32,
}

impl Crop {
    pub fn for_window(window: &super::Window) -> Option<Self> {
        let monitor = virtual_monitor()?;
        let mut info = MONITORINFO::default();
        info.cbSize = size_of_val(&info) as _;
        if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
            return None;
        }
        let area = info.rcMonitor;
        let crop = Self {
            monitor: monitor as _,
            width: area.right.checked_sub(area.left)?.try_into().ok()?,
            height: area.bottom.checked_sub(area.top)?.try_into().ok()?,
            left: window.x.checked_sub(area.left)?.try_into().ok()?,
            top: window.y.checked_sub(area.top)?.try_into().ok()?,
        };
        (crop.fits(window.width, window.height) && unobstructed(window)).then_some(crop)
    }

    fn fits(&self, w: u32, h: u32) -> bool {
        self.width <= 8192
            && self.height <= 8192
            && self.left.checked_add(w).is_some_and(|x| x <= self.width)
            && self.top.checked_add(h).is_some_and(|y| y <= self.height)
    }
}

pub(super) fn unobstructed(target: &super::Window) -> bool {
    use windows_sys::Win32::{
        Foundation::{HWND, RECT},
        UI::WindowsAndMessaging::*,
    };
    let hwnd = target.id as usize as HWND;
    unsafe {
        if GetForegroundWindow() != hwnd {
            return false;
        }
        let mut above = GetTopWindow(std::ptr::null_mut());
        for _ in 0..512 {
            if above == hwnd {
                return true;
            }
            if above.is_null() {
                break;
            }
            if IsWindowVisible(above) != 0 && IsIconic(above) == 0 {
                let mut r = RECT::default();
                if GetWindowRect(above, &mut r) == 0 {
                    return false;
                }
                if r.left < target.x + target.width as i32
                    && r.right > target.x
                    && r.top < target.y + target.height as i32
                    && r.bottom > target.y
                {
                    let mut pid = 0;
                    GetWindowThreadProcessId(above, &mut pid);
                    if pid != target.pid
                        || !super::owned_by(target.id, above as usize as u64, |id| {
                            let item = id as usize as HWND;
                            let mut owner_pid = 0;
                            GetWindowThreadProcessId(item, &mut owner_pid);
                            (owner_pid == target.pid)
                                .then(|| GetWindow(item, GW_OWNER) as usize as u64)
                        })
                    {
                        return false;
                    }
                }
            }
            above = GetWindow(above, GW_HWNDNEXT);
        }
    }
    false
}

#[test]
fn crop_requires_full_containment() {
    let mut crop = Crop {
        monitor: 1,
        width: 1920,
        height: 1080,
        left: 50,
        top: 32,
    };
    assert!(crop.fits(1870, 1048));
    assert!(!crop.fits(1871, 1048));
    assert!(!crop.fits(1870, 1049));
    crop.left = u32::MAX;
    assert!(!crop.fits(1, 1));
}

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

// Snapshot of the exact session-owned extended output. This is also the
// coordinate system sent to the controller; the primary display is excluded.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct AppScreen {
    pub monitor: isize,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    device: GdiName,
    // Left/top offsets and extent relative to the full WGC surface.
    pub view: [u32; 4],
}

impl AppScreen {
    fn snapshot(monitor: HMONITOR, device: GdiName) -> Option<Self> {
        let _dpi = PhysicalDpi::enter().ok()?;
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of_val(&info) as _;
        if monitor.is_null() || unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo) } == 0
            || info.monitorInfo.dwFlags != 0 || info.szDevice != device {
            return None;
        }
        let r = info.monitorInfo.rcMonitor;
        let width: u32 = r.right.checked_sub(r.left)?.try_into().ok()?;
        let height: u32 = r.bottom.checked_sub(r.top)?.try_into().ok()?;
        if !(1..=8192).contains(&width) || !(1..=8192).contains(&height) { return None; }
        Some(Self { monitor: monitor as _, x: r.left, y: r.top, width, height, device, view: [0, 0, width, height] })
    }

    pub fn still_current(mut self) -> bool {
        self.view = [0, 0, self.width, self.height];
        Self::snapshot(self.monitor as HMONITOR, self.device) == Some(self)
    }

    pub fn window_region(mut self, x: i32, y: i32, w: u32, h: u32) -> Option<Self> {
        let dx = u32::try_from(x.saturating_sub(self.x)).ok()?;
        let dy = u32::try_from(y.saturating_sub(self.y)).ok()?;
        if w < 64 || h < 64 || dx.saturating_add(w) > self.width || dy.saturating_add(h) > self.height {
            return None;
        }
        self.view = [dx, dy, w, h];
        Some(self)
    }

    pub fn contains(self, x: i32, y: i32) -> bool {
        let dx = i64::from(x) - i64::from(self.x);
        let dy = i64::from(y) - i64::from(self.y);
        (0..i64::from(self.width)).contains(&dx) && (0..i64::from(self.height)).contains(&dy)
    }
}

#[test]
fn screen_coordinates_include_negative_origin_but_exclude_edges() {
    let screen = AppScreen { monitor: 1, x: -1080, y: -25, width: 1080, height: 2400, device: [0; 32], view: [0, 0, 1080, 2400] };
    assert_eq!(screen.window_region(-1070, -25, 1024, 2200).unwrap().view, [10, 0, 1024, 2200]);
    assert!(screen.window_region(-1070, -25, 1080, 2400).is_none());
    assert!(screen.window_region(-1080, -20, 1080, 2400).is_none());
    assert!(screen.contains(-1080, -25));
    assert!(screen.contains(-1, 2374));
    assert!(!screen.contains(0, 0));
    assert!(!screen.contains(-1081, 0));
    assert!(!screen.contains(-1, 2375));
}

type Target = (i32, u32, u32);
type GdiName = [u16; 32];

fn target(p: &DISPLAYCONFIG_PATH_INFO) -> Target {
    let t = &p.targetInfo;
    (t.adapterId.HighPart, t.adapterId.LowPart, t.id)
}

fn same_source(a: &DISPLAYCONFIG_PATH_INFO, b: &DISPLAYCONFIG_PATH_INFO) -> bool {
    let (a, b) = (&a.sourceInfo, &b.sourceInfo);
    a.adapterId.HighPart == b.adapterId.HighPart
        && a.adapterId.LowPart == b.adapterId.LowPart
        && a.id == b.id
}

fn query(kind: u32) -> Option<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>)> {
    let flags = kind;
    for _ in 0..3 {
        let (mut n, mut m) = (0, 0);
        unsafe {
            if GetDisplayConfigBufferSizes(flags, &mut n, &mut m) != 0 {
                return None;
            }
            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); n as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); m as usize];
            match QueryDisplayConfig(
                flags,
                &mut n,
                paths.as_mut_ptr(),
                &mut m,
                modes.as_mut_ptr(),
                std::ptr::null_mut(),
            ) {
                0 => {
                    paths.truncate(n as usize);
                    modes.truncate(m as usize);
                    return Some((paths, modes));
                }
                122 => continue, // topology changed between the two calls
                _ => return None,
            }
        }
    }
    None
}

fn monitor_path(p: &DISPLAYCONFIG_PATH_INFO) -> Option<String> {
    let mut info = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
    info.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
        r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
        size: size_of_val(&info) as _,
        adapterId: p.targetInfo.adapterId,
        id: p.targetInfo.id,
    };
    (unsafe { DisplayConfigGetDeviceInfo(&mut info.header) } == 0)
        .then(|| name(&info.monitorDevicePath).to_ascii_uppercase())
}

pub(crate) fn monitor_identity(device: &GdiName) -> Option<String> {
    let (paths, _) = query(QDC_ONLY_ACTIVE_PATHS)?;
    let path = paths.iter().find(|p| source_name(p).as_ref() == Some(device))?;
    monitor_path(path).filter(|id| !id.is_empty())
}

fn is_session_target(p: &DISPLAYCONFIG_PATH_INFO) -> bool {
    // Exact monitor model from the supported MttVDD package. Other virtual
    // adapters, stale paths and physical screen order are not candidates.
    monitor_path(p).is_some_and(|id| id.starts_with(r"\\?\DISPLAY#MTT1337#"))
}

fn supported_adapter(p: &DISPLAYCONFIG_PATH_INFO, installed: &[String]) -> bool {
    let mut info = DISPLAYCONFIG_ADAPTER_NAME::default();
    info.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
        r#type: DISPLAYCONFIG_DEVICE_INFO_GET_ADAPTER_NAME,
        size: size_of_val(&info) as _,
        adapterId: p.targetInfo.adapterId,
        id: 0,
    };
    if unsafe { DisplayConfigGetDeviceInfo(&mut info.header) } != 0 {
        return false;
    }
    let path = name(&info.adapterDevicePath).to_ascii_uppercase();
    installed.iter().any(|prefix| path.starts_with(prefix))
}

fn non_primary_source(path: &DISPLAYCONFIG_PATH_INFO, modes: &[DISPLAYCONFIG_MODE_INFO]) -> bool {
    let index = unsafe { path.sourceInfo.Anonymous.modeInfoIdx };
    let Some(mode) = modes.get(index as usize) else {
        return false;
    };
    if mode.infoType != DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE {
        return false;
    }
    let pos = unsafe { mode.Anonymous.sourceMode.position };
    pos.x != 0 || pos.y != 0
}

fn source_name(p: &DISPLAYCONFIG_PATH_INFO) -> Option<GdiName> {
    let mut info = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
    info.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
        r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
        size: size_of_val(&info) as _,
        adapterId: p.sourceInfo.adapterId,
        id: p.sourceInfo.id,
    };
    (unsafe { DisplayConfigGetDeviceInfo(&mut info.header) } == 0).then_some(info.viewGdiDeviceName)
}

fn apply(paths: &[DISPLAYCONFIG_PATH_INFO], modes: &[DISPLAYCONFIG_MODE_INFO]) -> bool {
    if paths.is_empty() {
        return false;
    }
    let flags = SDC_USE_SUPPLIED_DISPLAY_CONFIG;
    let set = |action| unsafe {
        SetDisplayConfig(
            paths.len() as u32,
            paths.as_ptr(),
            modes.len() as u32,
            if modes.is_empty() { std::ptr::null() } else { modes.as_ptr() },
            flags | action,
        )
    };
    // No ALLOW_CHANGES and no SAVE_TO_DATABASE: preserve other paths and
    // leave Windows' saved topology alone. Best-mode fills only omitted modes.
    let checked = set(SDC_VALIDATE);
    if checked != 0 {
        eprintln!("GDesk: virtual display validation failed ({checked})");
        return false;
    }
    let applied = set(SDC_APPLY);
    if applied != 0 {
        eprintln!("GDesk: virtual display configuration failed ({applied})");
    }
    applied == 0
}

fn current_mode(device: &GdiName, index: u32) -> Option<DEVMODEW> {
    let mut mode = DEVMODEW::default();
    mode.dmSize = size_of_val(&mode) as _;
    (unsafe { EnumDisplaySettingsW(device.as_ptr(), index, &mut mode) } != 0).then_some(mode)
}

fn independent_monitor(device: &GdiName) -> Option<HMONITOR> {
    let _dpi = PhysicalDpi::enter().ok()?;
    let pos = unsafe {
        current_mode(device, ENUM_CURRENT_SETTINGS)?
            .Anonymous1
            .Anonymous2
            .dmPosition
    };
    unsafe {
        let monitor = MonitorFromPoint(POINT { x: pos.x, y: pos.y }, MONITOR_DEFAULTTONULL);
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of_val(&info) as _;
        (!monitor.is_null()
            && GetMonitorInfoW(monitor, &mut info.monitorInfo) != 0
            && info.monitorInfo.dwFlags == 0
            && name(&info.szDevice) == name(device))
        .then_some(monitor)
    }
}

struct SessionSlot(isize);

impl SessionSlot {
    fn acquire() -> Option<Self> {
        use windows_sys::Win32::{
            Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError},
            System::Threading::CreateEventW,
        };
        let name: Vec<u16> = "Local\\GDesk-MttVDD-SingleApp-Session-v1\0"
            .encode_utf16()
            .collect();
        unsafe {
            let h = CreateEventW(std::ptr::null(), 1, 0, name.as_ptr());
            if h.is_null() {
                return None;
            }
            if GetLastError() == ERROR_ALREADY_EXISTS {
                CloseHandle(h);
                return None;
            }
            Some(Self(h as isize))
        }
    }
}

impl Drop for SessionSlot {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.0 as _);
        }
    }
}

pub(crate) fn disconnect_idle_virtual_output() -> anyhow::Result<bool> {
    let _slot = SessionSlot::acquire()
        .ok_or_else(|| anyhow::anyhow!("虚拟屏正在使用，请先断开单应用会话。"))?;
    let installed = crate::virtual_driver::adapter_interfaces()?;
    let (mut active, modes) =
        query(QDC_ONLY_ACTIVE_PATHS).ok_or_else(|| anyhow::anyhow!("无法读取当前屏幕配置。"))?;
    let mut own = active
        .iter()
        .filter(|p| non_primary_source(p, &modes) && is_session_target(p) && supported_adapter(p, &installed));
    let Some(path) = own.next() else {
        return Ok(false);
    };
    anyhow::ensure!(
        own.next().is_none()
            && non_primary_source(path, &modes)
            && active.iter().filter(|p| same_source(p, path)).count() == 1,
        "仅能断开一块独立的非主屏 MttVDD 虚拟屏。"
    );
    let key = target(path);
    active.retain(|p| target(p) != key);
    anyhow::ensure!(apply(&active, &modes), "Windows 未断开该虚拟屏。");
    Ok(true)
}

// With the lid closed Windows may already be using MttVDD for the
// desktop. Only a different, inactive target with a free source is ours.
fn spare_output(active: &[DISPLAYCONFIG_PATH_INFO]) -> Option<DISPLAYCONFIG_PATH_INFO> {
    if active.is_empty() { return None; }
    inactive_output(active, false)
}

fn inactive_output(active: &[DISPLAYCONFIG_PATH_INFO], primary: bool) -> Option<DISPLAYCONFIG_PATH_INFO> {
    let installed = crate::virtual_driver::adapter_interfaces().ok()?;
    if installed.is_empty() { return None; }
    let (all, _) = query(QDC_ALL_PATHS)?;
    let mut candidates = all.into_iter().filter(|p| {
        p.targetInfo.targetAvailable != 0
            && p.flags & DISPLAYCONFIG_PATH_ACTIVE == 0
            && !active.iter().any(|a| target(p) == target(a) || same_source(p, a))
            && is_session_target(p)
            && supported_adapter(p, &installed)
    });
    let first = candidates.next()?;
    (primary || !candidates.any(|p| target(&p) != target(&first))).then_some(first)
}

pub(crate) fn spare_virtual_output() -> bool {
    query(QDC_ONLY_ACTIVE_PATHS).and_then(|(active, _)| spare_output(&active)).is_some()
}

fn activate(path: &mut DISPLAYCONFIG_PATH_INFO) {
    path.flags = DISPLAYCONFIG_PATH_ACTIVE;
    path.sourceInfo.Anonymous.modeInfoIdx = u32::MAX;
    path.targetInfo.Anonymous.modeInfoIdx = u32::MAX;
    path.targetInfo.rotation = DISPLAYCONFIG_ROTATION_IDENTITY;
    path.targetInfo.scaling = DISPLAYCONFIG_SCALING_PREFERRED;
    path.targetInfo.refreshRate = DISPLAYCONFIG_RATIONAL::default();
    path.targetInfo.scanLineOrdering = DISPLAYCONFIG_SCANLINE_ORDERING_UNSPECIFIED;
}

#[path = "primary_windows.rs"]
pub(crate) mod primary;

pub(super) struct SessionOutput {
    target: Target,
    last_viewport: Option<protocol::app_window::Viewport>,
    old_scale: Option<(GdiName, u32, u32)>,
    _slot: SessionSlot,
    lease: Option<crate::layout_journal::Lease>,
}

impl SessionOutput {
    pub fn open() -> Option<Self> {
        let slot = SessionSlot::acquire()?;
        let (mut active, modes) = query(QDC_ONLY_ACTIVE_PATHS)?;
        let mut path = spare_output(&active)?;
        let key = target(&path);
        activate(&mut path);
        active.push(path);
        let lease = crate::layout_journal::Lease::save("output", &key).ok()?;
        if !apply(&active, &modes) {
            lease.clear();
            return None;
        }
        let session = Self {
            target: key,
            last_viewport: None,
            old_scale: None,
            _slot: slot,
            lease: Some(lease),
        };
        for attempt in 0..8 {
            if attempt != 0 {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            if session.monitor().is_some() {
                return Some(session);
            }
        }
        None
    }

    fn device(&self) -> Option<GdiName> {
        let (active, _) = query(QDC_ONLY_ACTIVE_PATHS)?;
        let path = active
            .iter()
            .find(|p| target(p) == self.target && is_session_target(p))?;
        if active.iter().filter(|p| same_source(p, path)).count() != 1 {
            return None;
        }
        source_name(path)
    }

    pub fn monitor(&self) -> Option<HMONITOR> {
        independent_monitor(&self.device()?)
    }

    pub fn screen(&self) -> Option<AppScreen> {
        let device = self.device()?;
        AppScreen::snapshot(independent_monitor(&device)?, device)
    }

    // Ask Windows to choose a signal for an exact desktop source even if
    // EnumDisplaySettings omitted it. Keep every other path fully specified.
    fn native_source(&self, device: &GdiName, [w, h]: [u32; 2]) -> Option<()> {
        let (mut paths, mut modes) = query(QDC_ONLY_ACTIVE_PATHS)?;
        let index = paths.iter().position(|p| target(p) == self.target && is_session_target(p))?;
        let path = &paths[index];
        if source_name(path)? != *device || !non_primary_source(path, &modes)
            || paths.iter().filter(|other| same_source(path, other)).count() != 1 {
            return None;
        }
        let source = unsafe { &mut modes[path.sourceInfo.Anonymous.modeInfoIdx as usize].Anonymous.sourceMode };
        source.width = w;
        source.height = h;
        let signal = &mut paths[index].targetInfo;
        signal.Anonymous.modeInfoIdx = u32::MAX;
        signal.rotation = if w < h { DISPLAYCONFIG_ROTATION_ROTATE90 } else { DISPLAYCONFIG_ROTATION_IDENTITY };
        signal.scaling = DISPLAYCONFIG_SCALING_PREFERRED;
        signal.refreshRate = DISPLAYCONFIG_RATIONAL::default();
        signal.scanLineOrdering = DISPLAYCONFIG_SCANLINE_ORDERING_UNSPECIFIED;
        apply(&paths, &modes).then_some(())
    }

    pub fn fit(&mut self, viewport: protocol::app_window::Viewport) -> bool {
        self.last_viewport == Some(viewport) || self.fit_mode(viewport,None)
    }

    pub fn invalidate_fit(&mut self) { self.last_viewport = None; }

    // A real application can enforce a larger minimum size than the phone's
    // nearest display mode. Enlarge only our output, without increasing DPI.
    pub fn fit_at_least(&mut self, viewport: protocol::app_window::Viewport, minimum: [u32; 2]) -> bool {
        self.fit_mode(viewport, Some(minimum))
    }

    fn fit_mode(&mut self, viewport: protocol::app_window::Viewport, minimum: Option<[u32; 2]>) -> bool {
        if !viewport.valid() { return false; }
        let Some(device) = self.device().filter(|d| independent_monitor(d).is_some()) else {
            return false;
        };
        let Some(current) = current_mode(&device, ENUM_CURRENT_SETTINGS) else {
            return false;
        };
        let wanted = viewport.physical().unwrap_or([viewport.width.into(), viewport.height.into()]);
        let Some([width, height]) = minimum.map_or(Some(wanted), |minimum| covering_mode(wanted, minimum)) else {
            return false;
        };
        let orientation = unsafe { current.Anonymous1.Anonymous2.dmDisplayOrientation };
        let mut modes = Vec::new();
        for index in 0..1024 {
            let Some(mode) = current_mode(&device, index) else { break };
            if mode.dmBitsPerPel != current.dmBitsPerPel
                || mode.dmPelsWidth < 320 || mode.dmPelsHeight < 320
                || mode.dmPelsWidth > 8192 || mode.dmPelsHeight > 8192 {
                continue;
            }
            // EnumDisplaySettings can expose native (unrotated) modes even
            // when ENUM_CURRENT_SETTINGS is portrait. Normalize each mode
            // using its own orientation, never the active mode's orientation.
            let reported = if mode.dmFields & DM_DISPLAYORIENTATION != 0 {
                unsafe { mode.Anonymous1.Anonymous2.dmDisplayOrientation }
            } else { DMDO_DEFAULT };
            modes.extend(oriented_modes(mode.dmPelsWidth, mode.dmPelsHeight, reported));
        }
        modes.push((current.dmPelsWidth, current.dmPelsHeight, orientation));
        let enumerated = modes.iter().any(|&(w, h, _)| (w, h) == (width, height));
        let exact_probe = (viewport.physical().is_some() || minimum.is_some()) && !enumerated;
        if exact_probe {
            modes.push((width, height, DMDO_DEFAULT));
            modes.push((width, height, DMDO_90));
        }
        modes.sort_unstable();
        modes.dedup();
        modes.sort_by_key(|&(w, h, o)| (mode_score([w, h], [width, height]), o != orientation, o));
        let mut probe_source = exact_probe;
        for (w, h, o) in modes {
            // A driver that cannot rotate must not report a portrait fallback
            // as successfully fitting the landscape viewport (or vice versa).
            if (w>h)!=(width>height){continue;}
            if minimum.is_some_and(|[mw, mh]| w < mw || h < mh) { continue; }
            if self.device() != Some(device) || independent_monitor(&device).is_none() { return false; }
            if (w, h, o) != (current.dmPelsWidth, current.dmPelsHeight, orientation) {
                let mut mode = current;
                mode.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYORIENTATION;
                mode.dmPelsWidth = w;
                mode.dmPelsHeight = h;
                mode.Anonymous1.Anonymous2.dmDisplayOrientation = o;
                let mut change = |flags| unsafe {
                    ChangeDisplaySettingsExW(
                        device.as_ptr(), &mut mode, std::ptr::null_mut(), flags, std::ptr::null_mut(),
                    ) == DISP_CHANGE_SUCCESSFUL
                };
                if !change(CDS_TEST) || !change(CDS_FULLSCREEN) {
                    if (w, h) != (width, height) || !std::mem::take(&mut probe_source)
                        || self.native_source(&device, [w, h]).is_none() {
                        continue;
                    }
                }
            }
            // A successful API status alone doesn't prove the monitor applied
            // it. A stale read must not cache this viewport as already fitted.
            for _ in 0..6 {
                if self.device() != Some(device) { return false; }
                if current_mode(&device, ENUM_CURRENT_SETTINGS).is_some_and(|mode| {
                    (mode.dmPelsWidth, mode.dmPelsHeight) == (w, h)
                }) {
                    if (w > h) == (width > height) {
                        self.last_viewport = Some(viewport);
                    }
                    if minimum.is_none() { self.fit_scale(device, viewport); }
                    return true;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
        false
    }

    fn fit_scale(&mut self, device: GdiName, viewport: protocol::app_window::Viewport) {
        let Some(mode) = current_mode(&device, ENUM_CURRENT_SETTINGS) else {
            return;
        };
        let desired = (mode.dmPelsWidth * 100 / u32::from(viewport.width))
            .min(mode.dmPelsHeight * 100 / u32::from(viewport.height));
        let Some((old, applied)) = crate::video::display_mode::fit_virtual_scale(&device, desired)
        else {
            return;
        };
        let original = self.old_scale.map_or(old, |(_, original, _)| original);
        self.old_scale = Some((device, original, applied));
    }

    fn close(&mut self) -> Option<()> {
        if let Some((device, old, applied)) = self.old_scale.take()
            && self.device() == Some(device) && independent_monitor(&device).is_some()
        {
            crate::video::display_mode::restore_virtual_scale(&device, old, applied);
        }
        let (mut active, modes) = query(QDC_ONLY_ACTIVE_PATHS)?;
        let Some(path) = active.iter().find(|p| target(p) == self.target) else {
            return Some(());
        };
        // If the user took over the display as primary or cloned it, don't
        // undo their topology. Never remove the last active path.
        if !is_session_target(path)
            || !non_primary_source(path, &modes)
            || active.iter().filter(|p| same_source(p, path)).count() != 1
        {
            return None;
        }
        active.retain(|p| target(p) != self.target);
        if !apply(&active, &modes) { return None; }
        let (remaining, _) = query(QDC_ONLY_ACTIVE_PATHS)?;
        (!remaining.iter().any(|p| target(p) == self.target)).then_some(())
    }
}

pub(super) fn recover_output() -> bool {
    crate::layout_journal::recover("output", |key: Target| {
        let Some(slot) = SessionSlot::acquire() else { return false };
        let mut session = SessionOutput {
            target: key, last_viewport: None, old_scale: None, _slot: slot, lease: None,
        };
        session.close().is_some()
    })
}

impl Drop for SessionOutput {
    fn drop(&mut self) {
        // Recovery explicitly closes its borrowed record under the journal lock.
        if self.lease.is_none() { return; }
        for attempt in 0..3 {
            if attempt != 0 {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            if self.close().is_some() {
                if let Some(lease) = self.lease.take() { lease.clear(); }
                return;
            }
        }
        eprintln!("GDesk: the single-app virtual output could not be removed safely");
    }
}

#[cfg(test)]
pub(crate) fn test_mobile_mode() -> Option<[u32; 2]> {
    let (paths, _) = query(QDC_ONLY_ACTIVE_PATHS)?;
    let path = paths.iter().find(|path| is_session_target(path))?;
    let mode = current_mode(&source_name(path)?, ENUM_CURRENT_SETTINGS)?;
    Some([mode.dmPelsWidth, mode.dmPelsHeight])
}

fn oriented_modes(width: u32, height: u32, reported: u32) -> [(u32, u32, u32); 4] {
    let (w, h) = if reported == DMDO_90 || reported == DMDO_270 {
        (height, width)
    } else {
        (width, height)
    };
    [(w, h, DMDO_DEFAULT), (h, w, DMDO_90), (w, h, DMDO_180), (h, w, DMDO_270)]
}

#[test]
fn landscape_is_available_after_rotating_a_portrait_display() {
    let landscape = oriented_modes(1920, 1080, DMDO_DEFAULT);
    assert_eq!(landscape, oriented_modes(1080, 1920, DMDO_90));
    assert_eq!(landscape, oriented_modes(1080, 1920, DMDO_270));
    assert_eq!(landscape, oriented_modes(1920, 1080, DMDO_180));
    assert_eq!(landscape[0], (1920, 1080, DMDO_DEFAULT));
}

// Smallest viewport-shaped mode covering a real minimum. Neither axis may
// fall below the required bounds, including taskbar and non-client margins.
fn covering_mode([w, h]: [u32; 2], [mw, mh]: [u32; 2]) -> Option<[u32; 2]> {
    if w == 0 || h == 0 || mw > 8192 || mh > 8192 { return None; }
    let (w, h, mw, mh) = (u64::from(w), u64::from(h), u64::from(mw), u64::from(mh));
    let width = w.max(mw).max((mh * w).div_ceil(h));
    let height = h.max(mh).max((width * h).div_ceil(w));
    // If the preferred aspect doesn't fit the driver limit, a less exact
    // shape can still present the whole application without clipping.
    Some([width.min(8192) as u32, height.min(8192) as u32])
}

#[test]
fn real_minimum_never_crops_window() {
    assert_eq!(covering_mode([2200, 1000], [2000, 1200]), Some([2640, 1200]));
    assert_eq!(covering_mode([1000, 2200], [1200, 2000]), Some([1200, 2640]));
    assert_eq!(covering_mode([2200, 1000], [800, 600]), Some([2200, 1000]));
    assert_eq!(covering_mode([2200, 1000], [8200, 600]), None);
}

fn mode_score([w, h]: [u32; 2], [wanted_w, wanted_h]: [u32; 2]) -> (bool, bool, u64, u64, u64) {
    let (w, h, a, b) = (
        u64::from(w),
        u64::from(h),
        u64::from(wanted_w),
        u64::from(wanted_h),
    );
    // Exact mode first; prefer the correct orientation and closest shape.
    // Equal-aspect candidates are ordered by their distance in pixels.
    (
        (w > h) != (a > b),
        // A near-perfect aspect ratio is not useful if the source has less
        // than 60% of the requested pixel dimensions. Prefer usable modes.
        w * 100 < a * 60 || h * 100 < b * 60,
        if w * 100 < a * 60 || h * 100 < b * 60 { 1000u64.saturating_sub((w*1000/a).min(h*1000/b)) } else { 0 },
        // Rank by the fraction of the phone-shaped window that can fill the
        // display. Cross products make the ranking identical after rotation.
        ((w * b).abs_diff(h * a) * 100 + (w * b).max(h * a) / 2) / (w * b).max(h * a),
        w.abs_diff(a) + h.abs_diff(b),
    )
}

#[test]
fn session_mode_prefers_exact_then_orientation_and_aspect() {
    let target = [1080, 2400];
    assert!(mode_score(target, target) < mode_score([720, 1600], target));
    assert!(mode_score([720, 1600], target) < mode_score([1080, 1920], target));
    assert!(mode_score([1080, 1920], target) < mode_score([2400, 1080], target));
    // A near-aspect 800x600 mode must not beat a readable 2K mode on iPad.
    assert!(mode_score([2560,1440],[2360,1640]) < mode_score([800,600],[2360,1640]));
    assert!(mode_score([1920,1080],[2746,1908]) < mode_score([800,600],[2746,1908]));
    // Tiny aspect differences must not choose a much lower-resolution mode.
    assert!(mode_score([1080, 1920], [1080, 2280]) < mode_score([768, 1366], [1080, 2280]));
    for (phone, mobile, standard) in [
        ([1260, 2800], [1080, 2400], [1080, 1920]),
        ([2800, 1260], [2400, 1080], [1920, 1080]),
    ] {
        assert!(mode_score(mobile, phone) < mode_score(standard, phone));
    }
}

#[test]
#[ignore = "changes only the supported inactive MttVDD output on the interactive desktop"]
fn native_session_output_lifecycle() -> anyhow::Result<()> {
    use protocol::app_window::Viewport;
    let (active, _) =
        query(QDC_ONLY_ACTIVE_PATHS).ok_or_else(|| anyhow::anyhow!("no active topology"))?;
    let before: Vec<_> = active.iter().map(target).collect();
    let mode_of_primary = || -> Option<(u32, u32, u32)> {
        let mode = current_mode(&source_name(active.first()?)?, ENUM_CURRENT_SETTINGS)?;
        Some((mode.dmPelsWidth, mode.dmPelsHeight, mode.dmDisplayFrequency))
    };
    let primary = mode_of_primary();
    anyhow::ensure!(
        spare_output(&active).is_some(),
        "need one disconnected MttVDD target"
    );
    {
        let mut output = SessionOutput::open()
            .ok_or_else(|| anyhow::anyhow!("could not start MttVDD session output"))?;
        assert!(
            SessionOutput::open().is_none(),
            "a second session must not take over"
        );
        assert!(
            disconnect_idle_virtual_output().is_err(),
            "manual cleanup must not interrupt a session"
        );
        let mobile = std::env::var_os("GDESK_TEST_MOBILE_MODES").is_some();
        let cases = if mobile {
            [[1080, 2400], [2400, 1080], [1080, 2400]]
        } else {
            [[1080, 1920], [1920, 1080], [1080, 2280]]
        };
        for [w, h] in cases.into_iter().chain([[1260, 2696], [2696, 1260], [1260, 2696]]) {
            output.fit(Viewport {
                width: (w / 3) as u16,
                height: (h / 3) as u16,
                width_px: Some(w as u16),
                height_px: Some(h as u16),
                density_dpi: Some(480),
            });
            let device = output.device().unwrap();
            let mode = current_mode(&device, ENUM_CURRENT_SETTINGS).unwrap();
            eprintln!(
                "requested {w}x{h}; actual {}x{}",
                mode.dmPelsWidth, mode.dmPelsHeight
            );
            assert_eq!(mode_of_primary(), primary);
            if w == 2696 || h == 2696 {
                assert_eq!(mode.dmPelsWidth > mode.dmPelsHeight, w > h);
            } else if mobile || h != 2280 {
                assert_eq!([mode.dmPelsWidth, mode.dmPelsHeight], [w, h]);
            } else {
                assert!(mode.dmPelsHeight > mode.dmPelsWidth);
            }
        }
    }
    let (active, _) = query(QDC_ONLY_ACTIVE_PATHS)
        .ok_or_else(|| anyhow::anyhow!("cannot read restored topology"))?;
    assert_eq!(active.iter().map(target).collect::<Vec<_>>(), before);
    assert_eq!(mode_of_primary(), primary);
    assert!(!disconnect_idle_virtual_output()?);
    Ok(())
}

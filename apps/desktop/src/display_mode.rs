//! Temporary Windows display changes scoped to a single remote session.
use std::collections::BTreeMap;
use std::mem::size_of;
use std::time::{Duration, Instant};
use windows_sys::Win32::{Devices::Display::*, Graphics::Gdi::*};
type Name = [u16; 32];

fn name(index: u32) -> Option<Name> {
    let (_, _, desc) = crate::dxgi::enumerate_output(index).ok()?;
    desc.AttachedToDesktop.as_bool().then_some(desc.DeviceName)
}

fn current_mode(device: &Name) -> Option<([u32; 2], u32, u32)> {
    let mut m = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as _,
        ..Default::default()
    };
    unsafe {
        (EnumDisplaySettingsW(device.as_ptr(), ENUM_CURRENT_SETTINGS, &mut m) != 0)
            .then_some(([m.dmPelsWidth, m.dmPelsHeight], m.dmBitsPerPel, m.dmDisplayFrequency))
    }
}

fn current(device: &Name) -> Option<[u32; 2]> {
    current_mode(device).map(|(size, _, _)| size)
}

fn supported_modes(device: &Name, preferred_bpp: u32, preferred_hz: u32) -> Vec<([u32; 2], u32)> {
    let mut best: BTreeMap<[u32; 2], u32> = BTreeMap::new();
    for i in 0..4096u32 {
        let mut m = DEVMODEW {
            dmSize: size_of::<DEVMODEW>() as _,
            ..Default::default()
        };
        if unsafe { EnumDisplaySettingsW(device.as_ptr(), i, &mut m) } == 0 {
            break;
        }
        if m.dmPelsWidth < 320 || m.dmPelsHeight < 240 {
            continue;
        }
        if preferred_bpp > 0 && m.dmBitsPerPel != preferred_bpp {
            continue;
        }
        let key = [m.dmPelsWidth, m.dmPelsHeight];
        let hz = m.dmDisplayFrequency;
        best.entry(key)
            .and_modify(|cur| {
                let keep_new = (hz == preferred_hz && *cur != preferred_hz)
                    || (*cur != preferred_hz && hz > *cur);
                if keep_new {
                    *cur = hz;
                }
            })
            .or_insert(hz);
    }
    best.into_iter().collect()
}

fn resize(device: &Name, [w, h]: [u32; 2], hz: Option<u32>) -> bool {
    let mut m = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as _,
        dmFields: DM_PELSWIDTH | DM_PELSHEIGHT,
        dmPelsWidth: w,
        dmPelsHeight: h,
        ..Default::default()
    };
    if let Some(freq) = hz.filter(|&f| f >= 24) {
        m.dmFields |= DM_DISPLAYFREQUENCY;
        m.dmDisplayFrequency = freq;
    }
    unsafe {
        let change = |dm: &mut DEVMODEW, flags| {
            ChangeDisplaySettingsExW(
                device.as_ptr(),
                dm,
                std::ptr::null_mut(),
                flags,
                std::ptr::null(),
            ) == DISP_CHANGE_SUCCESSFUL
        };
        if change(&mut m, CDS_TEST) && change(&mut m, CDS_FULLSCREEN) {
            return true;
        }
        // Retry without explicit refresh rate if the driver rejects the frequency flag.
        if m.dmFields & DM_DISPLAYFREQUENCY != 0 {
            m.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT;
            m.dmDisplayFrequency = 0;
            return change(&mut m, CDS_TEST) && change(&mut m, CDS_FULLSCREEN);
        }
        false
    }
}

fn wait_for_resolution(device: &Name, target: [u32; 2], timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if current(device) == Some(target) {
            // Give DisplayConfig a brief beat to recompute per-mode DPI bounds.
            std::thread::sleep(Duration::from_millis(40));
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

// Match the DXGI output by GDI name, never assume path order or primary display.
fn source(device: &Name) -> Option<DISPLAYCONFIG_DEVICE_INFO_HEADER> {
    unsafe {
        let (mut n, mut m) = (0, 0);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut n, &mut m) != 0 {
            return None;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); n as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); m as usize];
        if QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut n,
            paths.as_mut_ptr(),
            &mut m,
            modes.as_mut_ptr(),
            std::ptr::null_mut(),
        ) != 0
        {
            return None;
        }
        for path in paths.into_iter().take(n as usize) {
            let mut info = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
            info.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                size: size_of_val(&info) as _,
                adapterId: path.sourceInfo.adapterId,
                id: path.sourceInfo.id,
            };
            if DisplayConfigGetDeviceInfo(&mut info.header) == 0
                && info.viewGdiDeviceName == *device
            {
                return Some(info.header);
            }
        }
    }
    None
}
// Undocumented per-source DPI packets. Unsupported drivers and custom
// scaling are left untouched. Never write global registry settings.
#[repr(C)]
struct Scale {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    min: i32,
    now: i32,
    max: i32,
}
#[repr(C)]
struct SetScale {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    value: i32,
}
const STEPS: [u32; 12] = [100, 125, 150, 175, 200, 225, 250, 300, 350, 400, 450, 500];
fn scale(device: &Name) -> Option<Scale> {
    let mut s = Scale {
        header: source(device)?,
        min: 0,
        now: 0,
        max: 0,
    };
    s.header.r#type = -3;
    s.header.size = size_of_val(&s) as _;
    if unsafe { DisplayConfigGetDeviceInfo(&mut s.header) } != 0
        || s.min > 0
        || s.min < -11
        || !(s.min..=s.max).contains(&s.now)
    {
        return None;
    }
    Some(s)
}
impl Scale {
    fn percent(&self) -> Option<u32> {
        STEPS.get(self.now.checked_sub(self.min)? as usize).copied()
    }
    fn available_steps(&self) -> &[u32] {
        let count = self
            .max
            .checked_sub(self.min)
            .map_or(0, |span| (span as usize).saturating_add(1))
            .min(STEPS.len());
        &STEPS[..count]
    }
    fn nearest(&self, desired: u32) -> Option<u32> {
        self.available_steps()
            .iter()
            .copied()
            .min_by_key(|&step| (step.abs_diff(desired), step))
    }
    fn set(&self, pct: u32) -> bool {
        let Some(i) = STEPS.iter().position(|&v| v == pct) else {
            return false;
        };
        let mut request = SetScale {
            header: self.header,
            value: self.min + i as i32,
        };
        request.header.r#type = -4;
        request.header.size = size_of_val(&request) as _;
        request.value <= self.max && unsafe { DisplayConfigSetDeviceInfo(&request.header) == 0 }
    }
}
pub(super) fn options(index:u32) -> super::DisplayOptions {
    let Some(device)=name(index) else{return super::DisplayOptions::unavailable(index,"显示器不可用");};
    let Some((current,bpp,hz))=current_mode(&device) else{return super::DisplayOptions::unavailable(index,"无法读取显示模式");};
    let scale=scale(&device);
    let pct=scale.as_ref().and_then(Scale::percent).unwrap_or(100);
    // Available DPI levels may change after resizing: report the actual
    // result after applying, without writing unsupported global DPI settings.
    let default_scale=[pct];
    let scales=scale.as_ref().map(Scale::available_steps).unwrap_or(&default_scale);
    let mut resolutions:Vec<_>=supported_modes(&device,bpp,hz).into_iter().map(|(size,_)|size)
        .filter(|[w,h]|*w<=16384 && *h<=16384).collect();
    resolutions.push(current);resolutions.sort_unstable();resolutions.dedup();
    let mut modes=Vec::new();
    for [w,h] in resolutions.into_iter().take(256) {
        for &s in scales { modes.push([w,h,s]); }
    }
    super::DisplayOptions {index,current:Some([current[0],current[1],pct]),modes,initial:None,
        message:scale.is_none().then(||"当前驱动不提供独立缩放档位".into())}
}
struct Restore {
    device: Name,
    identity: Option<String>,
    original: [u32; 2],
    original_hz: u32,
    changed: Option<[u32; 2]>,
    dpi: Option<(u32, u32)>,
}
impl Drop for Restore {
    fn drop(&mut self) {
        // Windows can reuse a GDI name for a newly attached monitor.
        if crate::app_window_windows::monitor::monitor_identity(&self.device) != self.identity {
            return;
        }
        // Restore resolution before DPI so DisplayConfig evaluates the original
        // DPI step against the original resolution's valid step range.
        if self.changed.is_some() && current(&self.device) == self.changed {
            if resize(&self.device, self.original, Some(self.original_hz)) {
                wait_for_resolution(&self.device, self.original, Duration::from_millis(250));
            }
        }
        if let Some((old, applied)) = self.dpi
            && let Some(s) = scale(&self.device)
            && (self.changed.is_some() || s.percent() == Some(applied))
            && s.percent() != Some(old)
        {
            s.set(old);
        }
    }
}
#[derive(Default)]
pub(super) struct Session {
    requested: Option<(u32, [u32; 3])>,
    restore: Option<Restore>,
}
impl Session {
    pub(super) fn initial(&self,index:u32)->Option<[u32;3]>{
        let guard=self.restore.as_ref().filter(|r|name(index)==Some(r.device))?;
        let pct=guard.dpi.map(|d|d.0).or_else(||scale(&guard.device).and_then(|s|s.percent())).unwrap_or(100);
        Some([guard.original[0],guard.original[1],pct])
    }
    /// Returns the expected `[width, height]` when a display resolution change
    /// or restore was issued, so the caller can wait for DXGI/OS topology to settle.
    pub(super) fn update(&mut self, index: u32, target: Option<[u32; 3]>) -> Option<[u32; 2]> {
        let requested = target.map(|t| (index, t));
        if requested == self.requested {
            return None;
        }
        let mut expected = None;
        if let Some(old) = self.restore.take() {
            if old.changed.is_some() && current(&old.device) == old.changed {
                expected = Some(old.original);
            }
            drop(old);
        }
        self.requested = requested;
        let Some([w, h, pct]) = target else {
            return expected;
        };
        if !(320..=16384).contains(&w) || !(240..=16384).contains(&h) || pct == 0 {
            return expected;
        }
        let Some(device) = name(index) else {
            return expected;
        };
        let Some((original, original_bpp, original_hz)) = current_mode(&device) else {
            return expected;
        };
        let original_dpi = scale(&device).and_then(|s| s.percent());
        let modes = supported_modes(&device, original_bpp, original_hz);
        let available_res: Vec<[u32; 2]> = if modes.is_empty() {
            vec![original]
        } else {
            modes.iter().map(|&(size, _)| size).collect()
        };
        let (chosen_res, desired_dpi) =
            super::choose_windows_display_mode(&available_res, original, [w, h, pct]);
        let chosen_hz = modes
            .iter()
            .find(|&&(size, _)| size == chosen_res)
            .map(|&(_, hz)| hz);

        let guard = self.restore.insert(Restore {
            device,
            identity: crate::app_window_windows::monitor::monitor_identity(&device),
            original,
            original_hz,
            changed: None,
            dpi: None,
        });
        let mut actual_res = original;
        if original != chosen_res {
            if resize(&device, chosen_res, chosen_hz) {
                guard.changed = Some(chosen_res);
                expected = Some(chosen_res);
                actual_res = chosen_res;
                wait_for_resolution(&device, chosen_res, Duration::from_millis(300));
            } else {
                eprintln!(
                    "显示器不支持 {}×{}，保留原分辨率 {}×{}",
                    chosen_res[0], chosen_res[1], original[0], original[1]
                );
            }
        }
        // Recompute the ideal DPI for the resolution that actually took effect
        // so a failed mode switch never leaves giant mismatched scaling behind.
        let target_dpi = if actual_res == chosen_res {
            desired_dpi
        } else {
            super::ideal_windows_dpi_for_resolution(actual_res, [w, h, pct])
        };
        if let Some(s) = scale(&device)
            && let Some(step) = s.nearest(target_dpi)
            && s.percent() != Some(step)
            && s.set(step)
        {
            if let Some(old) = original_dpi.or_else(|| s.percent()) {
                guard.dpi = Some((old, step));
            }
        }
        expected
    }
}

pub(crate) fn fit_virtual_scale(device: &Name, desired: u32) -> Option<(u32, u32)> {
    let current = scale(device)?;
    let old = current.percent()?;
    let last = current.max.checked_sub(current.min)? as usize;
    let wanted = STEPS
        .iter()
        .take(last.saturating_add(1))
        .min_by_key(|&&step| (step > desired, step.abs_diff(desired)))
        .copied()?;
    (wanted != old && current.set(wanted)).then_some((old, wanted))
}

pub(crate) fn restore_virtual_scale(device: &Name, original: u32, applied: u32) {
    if let Some(s) = scale(device) && s.percent() == Some(applied) {
        s.set(original);
    }
}

/// The headless primary outlives a session, so it has no Restore guard.
pub(crate) fn primary_scale(device: &Name, desired: u32) -> Option<u32> {
    let current = scale(device)?;
    let step = current.nearest(desired)?;
    if current.percent() == Some(step) {
        return Some(step);
    }
    current.set(step).then_some(())?;
    scale(device)?.percent().filter(|pct| *pct == step)
}

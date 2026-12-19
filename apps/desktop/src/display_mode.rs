//! Temporary Windows display changes scoped to a single remote session.
use std::mem::size_of;
use windows_sys::Win32::{Devices::Display::*, Graphics::Gdi::*};
type Name = [u16; 32];
fn name(index: u32) -> Option<Name> {
    use windows::Win32::Graphics::Dxgi::*;
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let output = factory.EnumAdapters1(0).ok()?.EnumOutputs(index).ok()?;
        let mut desc = DXGI_OUTPUT_DESC::default();
        output.GetDesc(&mut desc).ok()?;
        desc.AttachedToDesktop.as_bool().then_some(desc.DeviceName)
    }
}
fn current(device: &Name) -> Option<[u32; 2]> {
    let mut m = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as _,
        ..Default::default()
    };
    unsafe {
        (EnumDisplaySettingsW(device.as_ptr(), ENUM_CURRENT_SETTINGS, &mut m) != 0)
            .then_some([m.dmPelsWidth, m.dmPelsHeight])
    }
}
fn resize(device: &Name, [w, h]: [u32; 2]) -> bool {
    let mut m = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as _,
        dmFields: DM_PELSWIDTH | DM_PELSHEIGHT,
        dmPelsWidth: w,
        dmPelsHeight: h,
        ..Default::default()
    };
    unsafe {
        let mut change = |flags| {
            ChangeDisplaySettingsExW(
                device.as_ptr(),
                &mut m,
                std::ptr::null_mut(),
                flags,
                std::ptr::null(),
            ) == DISP_CHANGE_SUCCESSFUL
        };
        change(CDS_TEST) && change(CDS_FULLSCREEN)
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
struct Restore {
    device: Name,
    original: [u32; 2],
    changed: Option<[u32; 2]>,
    dpi: Option<(u32, u32)>,
}
impl Drop for Restore {
    fn drop(&mut self) {
        if let Some((old, applied)) = self.dpi
            && let Some(s) = scale(&self.device)
            && s.percent() == Some(applied)
        {
            s.set(old);
        }
        if self.changed.is_some() && current(&self.device) == self.changed {
            resize(&self.device, self.original);
        }
    }
}
#[derive(Default)]
pub(super) struct Session {
    requested: Option<(u32, [u32; 3])>,
    restore: Option<Restore>,
}
impl Session {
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
        if !(320..=16384).contains(&w) || !(240..=16384).contains(&h) {
            return expected;
        }
        let Some(device) = name(index) else {
            return expected;
        };
        let Some(original) = current(&device) else {
            return expected;
        };
        let guard = self.restore.insert(Restore {
            device,
            original,
            changed: None,
            dpi: None,
        });
        if original != [w, h] {
            if resize(&device, [w, h]) {
                guard.changed = Some([w, h]);
                expected = Some([w, h]);
            } else {
                eprintln!("显示器不支持 {w}×{h}，保留原分辨率");
            }
        }
        if let Some(s) = scale(&device)
            && let Some(old) = s.percent()
            && old != pct
            && s.set(pct)
        {
            guard.dpi = Some((old, pct));
        }
        expected
    }
}

pub(crate) fn fit_virtual_scale(device: &Name, desired: u32) -> Option<(u32, u32)> {
    let current = scale(device)?;
    let old = current.percent()?;
    let last = current.max.checked_sub(current.min)? as usize;
    let wanted = STEPS.iter().take(last.saturating_add(1))
        .min_by_key(|&&step| (step > desired, step.abs_diff(desired))).copied()?;
    (wanted != old && current.set(wanted)).then_some((old, wanted))
}

pub(crate) fn restore_virtual_scale(device: &Name, original: u32, applied: u32) {
    if let Some(s) = scale(device) && s.percent() == Some(applied) {
        s.set(original);
    }
}

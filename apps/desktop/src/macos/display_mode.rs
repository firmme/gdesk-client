//! macOS exposes scaling and resolution together as CoreGraphics display modes.
//! Enumerate all modes (including HiDPI/Retina modes) and choose the closest
//! match for the controller's aspect ratio, logical desktop geometry, and HiDPI scale.
use std::sync::Mutex;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RawMode {
    mode_id: i32,
    logical_w: u32,
    logical_h: u32,
    pixel_w: u32,
    pixel_h: u32,
    refresh_milli_hz: u32,
    usable_for_gui: u8,
    native_mode: u8,
}

unsafe extern "C" {
    fn gd_list_modes(
        display: u32,
        out: *mut RawMode,
        max_count: usize,
        current_id: *mut i32,
    ) -> usize;
    fn gd_set_mode_id(
        display: u32,
        target_id: i32,
        restore: bool,
        original: *mut i32,
        applied: *mut i32,
    ) -> bool;
    fn gd_display_at_point(x: f64, y: f64) -> u32;
    fn gd_display_current_metrics(
        display: u32,
        mode_id: *mut i32,
        logical_w: *mut u32,
        logical_h: *mut u32,
        pixel_w: *mut u32,
        pixel_h: *mut u32,
    ) -> bool;
}

fn list_modes(display: u32) -> (i32, Vec<RawMode>) {
    let mut modes = vec![RawMode::default(); 256];
    let mut current_id = 0;
    let count = unsafe { gd_list_modes(display, modes.as_mut_ptr(), modes.len(), &mut current_id) };
    modes.truncate(count);
    (current_id, modes)
}

fn native_panel_size(modes: &[RawMode]) -> Option<[u32; 2]> {
    modes
        .iter()
        .filter(|m| m.native_mode != 0 && m.pixel_w > 0 && m.pixel_h > 0)
        .max_by_key(|m| u64::from(m.pixel_w) * u64::from(m.pixel_h))
        .map(|m| [m.pixel_w, m.pixel_h])
}

/// Convert a macOS display's current logical size, backing pixel size, and native
/// physical panel size into `[physical_width, physical_height, effective_scale_percent]`.
///
/// On scaled Retina modes (e.g., 4K monitor "looks like 2560x1440" rendered at
/// 5120x2880 backing, or MacBook Air 1710x1112 rendered at 3420x2224 on a 2560x1664
/// panel), winit reports the supersampled backing buffer and 200% scale rather than
/// the real panel pixels and effective DPI. Clamping to the native panel preserves
/// the exact logical desktop geometry while matching real display resolutions.
pub(crate) fn effective_monitor_target(
    logical: [u32; 2],
    backing: [u32; 2],
    native: Option<[u32; 2]>,
) -> Option<[u32; 3]> {
    let [lw, lh] = logical;
    let [bw, bh] = backing;
    if lw < 320 || lh < 240 || bw < 320 || bh < 240 {
        return None;
    }
    if let Some([mut nw, mut nh]) = native
        && nw >= 320
        && nh >= 240
    {
        if (lw < lh) != (nw < nh) {
            std::mem::swap(&mut nw, &mut nh);
        }
        if bw > nw || bh > nh {
            let scale = (nw as f64 / lw as f64).min(nh as f64 / lh as f64);
            if scale >= 1.0 {
                let logical_aspect = lw as f64 / lh as f64;
                let native_aspect = nw as f64 / nh as f64;
                let same_aspect =
                    (logical_aspect - native_aspect).abs() / native_aspect.max(0.01) < 0.005;
                let (phys_w, phys_h) = if same_aspect {
                    (nw, nh)
                } else {
                    (
                        ((lw as f64 * scale).round() as u32 / 2 * 2).max(320),
                        ((lh as f64 * scale).round() as u32 / 2 * 2).max(240),
                    )
                };
                let pct = (phys_w as f64 * 100.0 / lw as f64)
                    .round()
                    .clamp(100.0, 500.0) as u32;
                return Some([phys_w, phys_h, pct]);
            }
        }
    }
    let pct = ((bw as f64 * 100.0) / lw as f64)
        .round()
        .clamp(100.0, 500.0) as u32;
    Some([bw, bh, pct])
}

/// Query the real physical resolution and effective DPI of the macOS monitor
/// containing `window_center` (in macOS display points), using a lightweight cache
/// so per-frame UI checks do not re-enumerate CoreGraphics modes.
pub(crate) fn local_monitor_pixels(window_center: Option<[f64; 2]>) -> Option<[u32; 3]> {
    #[derive(Clone, Copy)]
    struct Cache {
        display: u32,
        mode_id: i32,
        target: [u32; 3],
    }
    static CACHE: Mutex<Option<Cache>> = Mutex::new(None);

    let display = match window_center {
        Some([x, y]) if x.is_finite() && y.is_finite() => unsafe { gd_display_at_point(x, y) },
        _ => core_graphics::display::CGDisplay::main().id,
    };
    let (mut mode_id, mut lw, mut lh, mut pw, mut ph) = (0, 0, 0, 0, 0);
    if !unsafe { gd_display_current_metrics(display, &mut mode_id, &mut lw, &mut lh, &mut pw, &mut ph) } {
        return None;
    }
    if let Ok(guard) = CACHE.lock()
        && let Some(cached) = *guard
        && cached.display == display
        && cached.mode_id == mode_id
    {
        return Some(cached.target);
    }
    let (_, modes) = list_modes(display);
    let target = effective_monitor_target([lw, lh], [pw, ph], native_panel_size(&modes))?;
    if let Ok(mut guard) = CACHE.lock() {
        *guard = Some(Cache {
            display,
            mode_id,
            target,
        });
    }
    Some(target)
}

fn choose_macos_mode(modes: &[RawMode], [req_w, req_h, req_pct]: [u32; 3]) -> Option<RawMode> {
    if !(320..=16384).contains(&req_w) || !(240..=16384).contains(&req_h) || req_pct == 0 {
        return None;
    }
    let pct = req_pct.clamp(100, 500);
    let req_lw = (req_w as f64 * 100.0) / pct as f64;
    let req_lh = (req_h as f64 * 100.0) / pct as f64;
    let req_aspect = req_lw / req_lh.max(1.0);
    let want_hidpi = pct > 100;

    let usable: Vec<RawMode> = modes
        .iter()
        .copied()
        .filter(|m| m.usable_for_gui != 0 && m.logical_w >= 320 && m.logical_h >= 240)
        .collect();

    // Tier 1: exact physical + logical geometry match (highest refresh rate).
    let req_lw_u = req_lw.round() as u32;
    let req_lh_u = req_lh.round() as u32;
    if let Some(exact) = usable
        .iter()
        .copied()
        .filter(|m| {
            m.pixel_w == req_w
                && m.pixel_h == req_h
                && m.logical_w.abs_diff(req_lw_u) <= 1
                && m.logical_h.abs_diff(req_lh_u) <= 1
        })
        .max_by_key(|m| m.refresh_milli_hz)
    {
        return Some(exact);
    }

    // Tier 2: score all usable modes by aspect ratio, logical desktop match,
    // HiDPI/1x preference, and physical pixel closeness.
    let score = |m: &RawMode| -> (u64, std::cmp::Reverse<u32>) {
        let lw = m.logical_w as f64;
        let lh = m.logical_h as f64;
        let aspect = lw / lh.max(1.0);
        let aspect_err = (aspect - req_aspect).abs() / req_aspect.max(0.01);
        let logical_err =
            (lw - req_lw).abs() / req_lw.max(1.0) + (lh - req_lh).abs() / req_lh.max(1.0);
        let is_hidpi = m.pixel_w > m.logical_w || m.pixel_h > m.logical_h;
        // Prefer HiDPI when the controller uses >100% scaling, and prefer 1x when
        // the controller is at 100% scaling (matching 1:1 sharpness and bandwidth).
        let hidpi_penalty = if is_hidpi == want_hidpi {
            0.0
        } else if want_hidpi {
            0.18
        } else {
            0.04
        };
        let phys_err = ((m.pixel_w as f64 - req_w as f64).abs() / req_w as f64
            + (m.pixel_h as f64 - req_h as f64).abs() / req_h as f64)
            * 0.03;
        let total = aspect_err * 3.0 + logical_err * 1.6 + hidpi_penalty + phys_err;
        ((total * 1_000_000.0).round() as u64, std::cmp::Reverse(m.refresh_milli_hz))
    };

    usable.into_iter().min_by_key(score)
}

pub(super) fn options(index:u32) -> super::DisplayOptions {
    fn tuple(m:&RawMode)->Option<[u32;3]> {
        if m.usable_for_gui==0 || m.logical_w<320 || m.logical_h<240 || m.pixel_w>16384 || m.pixel_h>16384 {return None;}
        Some([m.pixel_w,m.pixel_h,(m.pixel_w as f64*100.0/m.logical_w as f64).round() as u32])
    }
    let (id,modes)=list_modes(index);
    let current=modes.iter().find(|m|m.mode_id==id).and_then(tuple);
    let mut modes:Vec<_>=modes.iter().filter_map(tuple).collect();
    modes.sort_unstable();modes.dedup();
    super::DisplayOptions {index,current,modes,message:None}
}
#[derive(Default)]
pub(super) struct Session {
    requested: Option<(u32, [u32; 3])>,
    restore: Option<(u32, i32, i32)>,
}
impl Session {
    fn restore(&mut self) -> bool {
        if let Some((id, mut old, mut applied)) = self.restore.take() {
            return unsafe { gd_set_mode_id(id, old, true, &mut old, &mut applied) };
        }
        false
    }
    pub(super) fn update(&mut self, id: u32, target: Option<[u32; 3]>) -> Option<[u32; 2]> {
        let requested = target.map(|t| (id, t));
        if self.requested == requested {
            return None;
        }
        let mut expected = self.restore().then_some([0, 0]);
        self.requested = requested;
        let Some(target) = target else {
            return expected;
        };
        let (current_id, modes) = list_modes(id);
        let Some(chosen) = choose_macos_mode(&modes, target) else {
            return expected;
        };
        if chosen.mode_id == current_id {
            return expected;
        }
        let (mut old, mut applied) = (0, 0);
        if unsafe { gd_set_mode_id(id, chosen.mode_id, false, &mut old, &mut applied) } {
            self.restore = Some((id, old, applied));
            expected = Some([chosen.logical_w, chosen.logical_h]);
        }
        expected
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        self.restore();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(id: i32, lw: u32, lh: u32, pw: u32, ph: u32, hz: u32, native: bool) -> RawMode {
        RawMode {
            mode_id: id,
            logical_w: lw,
            logical_h: lh,
            pixel_w: pw,
            pixel_h: ph,
            refresh_milli_hz: hz * 1000,
            usable_for_gui: 1,
            native_mode: u8::from(native),
        }
    }

    #[test]
    fn effective_monitor_target_reports_real_panel_and_dpi_on_scaled_retina() {
        // M4 MacBook Air (2560x1664 native) in "More Space" (1710x1112 @ 2x -> 3420x2224)
        assert_eq!(
            effective_monitor_target([1710, 1112], [3420, 2224], Some([2560, 1664])),
            Some([2560, 1664, 150])
        );
        // M4 MacBook Air notch-cropped 16:10 mode (1710x1068 @ 2x -> 3420x2136)
        assert_eq!(
            effective_monitor_target([1710, 1068], [3420, 2136], Some([2560, 1664])),
            Some([2560, 1598, 150])
        );
        // M4 MacBook Air default (1470x956 @ 2x -> 2940x1912)
        assert_eq!(
            effective_monitor_target([1470, 956], [2940, 1912], Some([2560, 1664])),
            Some([2560, 1664, 174])
        );
        // 4K external monitor set to "looks like 2560x1440" (5120x2880 backing on 3840x2160 panel)
        assert_eq!(
            effective_monitor_target([2560, 1440], [5120, 2880], Some([3840, 2160])),
            Some([3840, 2160, 150])
        );
        // 4K external monitor set to native 2x (1920x1080 -> 3840x2160)
        assert_eq!(
            effective_monitor_target([1920, 1080], [3840, 2160], Some([3840, 2160])),
            Some([3840, 2160, 200])
        );
        // Non-Retina 1080p external display
        assert_eq!(
            effective_monitor_target([1920, 1080], [1920, 1080], Some([1920, 1080])),
            Some([1920, 1080, 100])
        );
    }

    #[test]
    fn macos_mode_selection_matches_windows_fractional_dpi_and_hidpi_modes() {
        let external_4k = vec![
            mode(1, 1920, 1080, 3840, 2160, 60, true),
            mode(2, 2560, 1440, 5120, 2880, 60, false),
            mode(3, 2560, 1440, 2560, 1440, 60, false),
            mode(4, 3840, 2160, 3840, 2160, 60, true),
            mode(5, 1920, 1080, 1920, 1080, 60, false),
            mode(6, 2560, 1440, 5120, 2880, 120, false),
        ];
        // Windows 4K @ 150% (logical 2560x1440, HiDPI) -> Mac HiDPI 2560x1440 @ 120Hz!
        let picked = choose_macos_mode(&external_4k, [3840, 2160, 150]).unwrap();
        assert_eq!(picked.mode_id, 6);
        // Windows 2K @ 100% -> Mac 1x 2560x1440!
        let picked = choose_macos_mode(&external_4k, [2560, 1440, 100]).unwrap();
        assert_eq!(picked.mode_id, 3);
        // Windows 4K @ 200% -> exact Mac HiDPI 1920x1080!
        let picked = choose_macos_mode(&external_4k, [3840, 2160, 200]).unwrap();
        assert_eq!(picked.mode_id, 1);

        // Actual M4 MacBook Air mode table
        let macbook = vec![
            mode(4, 1280, 832, 2560, 1664, 60, true),
            mode(5, 1470, 918, 2940, 1836, 60, false),
            mode(6, 1470, 956, 2940, 1912, 60, false),
            mode(7, 1710, 1068, 3420, 2136, 60, false),
            mode(8, 1710, 1112, 3420, 2224, 60, false),
            mode(12, 2560, 1600, 2560, 1600, 60, false),
            mode(13, 2560, 1664, 2560, 1664, 60, true),
        ];
        // Windows 1080p @ 125% (logical 1536x864, HiDPI) -> 1470x918 HiDPI
        assert_eq!(choose_macos_mode(&macbook, [1920, 1080, 125]).unwrap().mode_id, 5);
        // Identical MacBook Air scaled controller ([2560, 1664, 150] -> logical 1707x1109) -> id 8
        assert_eq!(choose_macos_mode(&macbook, [2560, 1664, 150]).unwrap().mode_id, 8);
        // Windows 2560x1440 @ 100% -> 2560x1600 1x
        assert_eq!(choose_macos_mode(&macbook, [2560, 1440, 100]).unwrap().mode_id, 12);
    }
}

//! Primary desktop lifecycle. The app output is always independent and
//! non-primary. Never detach a virtual target based on its index or size.
use super::*;
use anyhow::{Context, Result, ensure};
use windows_sys::Win32::Foundation::POINTL;

fn placeholder(path: &DISPLAYCONFIG_PATH_INFO) -> bool {
    let info = &path.targetInfo;
    info.targetAvailable == 0
        || ((info.outputTechnology == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_OTHER
            || info.statusFlags
                & (DISPLAYCONFIG_TARGET_FORCED_AVAILABILITY_BOOT
                    | DISPLAYCONFIG_TARGET_FORCED_AVAILABILITY_SYSTEM
                    | DISPLAYCONFIG_TARGET_FORCED_AVAILABILITY_PATH)
                != 0)
            && monitor_path(path).is_some_and(|id| id.is_empty()))
}

fn physical(path: &DISPLAYCONFIG_PATH_INFO) -> bool {
    !placeholder(path)
        && !is_session_target(path)
        && path.targetInfo.outputTechnology != DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_VIRTUAL
}

// Windows may remember "show only on virtual" after an unplug. Bring
// a connected external monitor online alongside our primary first. Never
// force a closed laptop panel, wireless sink or unidentifiable connector.
fn external_candidate(active: &[DISPLAYCONFIG_PATH_INFO]) -> Option<DISPLAYCONFIG_PATH_INFO> {
    let (all, _) = query(QDC_ALL_PATHS)?;
    all.into_iter().find(|p| {
        p.flags & DISPLAYCONFIG_PATH_ACTIVE == 0
            && p.targetInfo.targetAvailable != 0
            && matches!(
                p.targetInfo.outputTechnology,
                DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HDMI
                    | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DVI
                    | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EXTERNAL
                    | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_USB_TUNNEL
            )
            && !active
                .iter()
                .any(|a| same_source(p, a) || target(p) == target(a))
            && monitor_path(p).is_some_and(|id| {
                id.starts_with(r"\\?\DISPLAY#") && !id.starts_with(r"\\?\DISPLAY#MTT1337#")
            })
    })
}

fn topology() -> Result<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>)> {
    query(QDC_ONLY_ACTIVE_PATHS).context("无法读取 Windows 显示配置")
}

fn source_index(p: &DISPLAYCONFIG_PATH_INFO, modes: &[DISPLAYCONFIG_MODE_INFO]) -> Option<usize> {
    let idx = unsafe { p.sourceInfo.Anonymous.modeInfoIdx } as usize;
    let m = modes.get(idx)?;
    (m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE
        && m.id == p.sourceInfo.id
        && m.adapterId.HighPart == p.sourceInfo.adapterId.HighPart
        && m.adapterId.LowPart == p.sourceInfo.adapterId.LowPart)
        .then_some(idx)
}

fn origin(p: &DISPLAYCONFIG_PATH_INFO, modes: &[DISPLAYCONFIG_MODE_INFO]) -> Option<POINTL> {
    Some(unsafe { modes[source_index(p, modes)?].Anonymous.sourceMode.position })
}

// Remove our path and shift the remaining sources together in one validated
// transaction. An empty, cloned or incomplete topology is never committed.
fn release(
    mut paths: Vec<DISPLAYCONFIG_PATH_INFO>,
    mut modes: Vec<DISPLAYCONFIG_MODE_INFO>,
    own: &str,
    installed: &[String],
) -> Result<()> {
    let output = paths
        .iter()
        .find(|p| monitor_path(p).as_deref() == Some(own))
        .context("虚拟屏已变化")?;
    ensure!(
        is_session_target(output)
            && supported_adapter(output, installed)
            && paths.iter().filter(|p| same_source(p, output)).count() == 1,
        "无法安全移除虚拟屏"
    );
    let key = target(output);
    paths.retain(|p| target(p) != key);
    let main = paths
        .iter()
        .filter(|p| physical(p))
        .min_by_key(|p| non_primary_source(p, &modes))
        .context("等待物理屏就绪")?;
    let delta = origin(main, &modes).context("物理屏坐标不可用")?;
    let mut shifted = std::collections::HashSet::new();
    for p in &paths {
        let idx = source_index(p, &modes).context("显示源不可用")?;
        if shifted.insert(idx) {
            let pos = unsafe { &mut modes[idx].Anonymous.sourceMode.position };
            pos.x = pos.x.checked_sub(delta.x).context("横坐标溢出")?;
            pos.y = pos.y.checked_sub(delta.y).context("纵坐标溢出")?;
        }
    }
    ensure!(apply(&paths, &modes), "等待 Windows 切换主屏");
    let (after, modes) = topology()?;
    ensure!(
        !after.iter().any(|p| target(p) == key)
            && after
                .iter()
                .any(|p| physical(p) && origin(p, &modes).is_some_and(|o| o.x == 0 && o.y == 0)),
        "物理主屏尚未生效"
    );
    Ok(())
}

fn size(device: &GdiName) -> Option<[u32; 2]> {
    let m = current_mode(device, ENUM_CURRENT_SETTINGS)?;
    Some([m.dmPelsWidth, m.dmPelsHeight])
}

fn set_source(
    path: DISPLAYCONFIG_PATH_INFO,
    mut modes: Vec<DISPLAYCONFIG_MODE_INFO>,
    [w, h]: [u32; 2],
) -> bool {
    // The USB/HDMI topology can change while enumerating resolutions.
    let Ok((now, _)) = topology() else {
        return false;
    };
    if now.len() != 1 || target(&now[0]) != target(&path) || !is_session_target(&now[0]) {
        return false;
    }
    let mut path = path;
    let Some(idx) = source_index(&path, &modes) else {
        return false;
    };
    let source = unsafe { &mut modes[idx].Anonymous.sourceMode };
    source.position = POINTL { x: 0, y: 0 };
    source.width = w;
    source.height = h;
    let signal = &mut path.targetInfo;
    signal.Anonymous.modeInfoIdx = u32::MAX;
    signal.rotation = if w < h {
        DISPLAYCONFIG_ROTATION_ROTATE90
    } else {
        DISPLAYCONFIG_ROTATION_IDENTITY
    };
    signal.scaling = DISPLAYCONFIG_SCALING_PREFERRED;
    signal.refreshRate = DISPLAYCONFIG_RATIONAL::default();
    signal.scanLineOrdering = DISPLAYCONFIG_SCANLINE_ORDERING_UNSPECIFIED;
    apply(&[path], &modes)
}

pub(crate) fn ready([w, h, _]: [u32; 3]) -> Option<bool> {
    let (paths, modes) = topology().ok()?;
    if paths.iter().any(physical) {
        return Some(false);
    }
    if let Some(path) = paths.iter().find(|p| {
        is_session_target(p) && origin(p, &modes).is_some_and(|pos| pos.x == 0 && pos.y == 0)
    }) {
        return (source_name(path).and_then(|d| size(&d)) == Some([w, h])).then_some(true);
    }
    None
}

#[derive(Default)]
pub(crate) struct State {
    applied: Option<(Target, [u32; 3], [u32; 2], u32)>,
    missing: bool,
}

impl State {
    pub(crate) fn poll(
        &mut self,
        enabled: bool,
        want: [u32; 3],
        owned: Option<String>,
        record: impl Fn(Option<&str>) -> Result<()>,
    ) -> Result<Option<String>> {
        let (paths, modes) = topology()?;
        if paths.iter().any(physical) {
            self.missing = false;
            self.applied = None;
            if let Some(id) = owned {
                if paths
                    .iter()
                    .any(|p| monitor_path(p).as_deref() == Some(&id))
                {
                    let Some(_slot) = SessionSlot::acquire() else {
                        return Ok(None);
                    };
                    let installed = crate::virtual_driver::adapter_interfaces()?;
                    let (paths, modes) = topology()?;
                    release(paths, modes, &id, &installed)?;
                }
                record(None)?;
            }
            return Ok(None);
        }
        if paths.len() == 1
            && let Some(id) = owned.as_deref()
            && is_session_target(&paths[0])
            && monitor_path(&paths[0]) == owned
            && let Some(mut external) = external_candidate(&paths)
            && let Some(_slot) = SessionSlot::acquire()
        {
            let installed = crate::virtual_driver::adapter_interfaces()?;
            ensure!(
                supported_adapter(&paths[0], &installed),
                "无法确认虚拟屏归属"
            );
            activate(&mut external);
            if apply(&[paths[0], external], &modes) {
                // Confirm the real path is active before retiring our output.
                let (updated, modes) = topology()?;
                release(updated, modes, id, &installed)?;
                record(None)?;
                self.applied = None;
                return Ok(None);
            }
        }
        if !enabled {
            return Ok(None);
        }
        let [w, h, _] = want;
        if paths.len() == 1
            && is_session_target(&paths[0])
            && let Some((key, requested, actual, scale)) = self.applied
            && key == target(&paths[0])
            && requested == want
            && source_name(&paths[0]).and_then(|d| size(&d)) == Some(actual)
        {
            return Ok(Some(description(actual, want, Some(scale))));
        }
        let Some(_slot) = SessionSlot::acquire() else {
            anyhow::bail!("虚拟屏正在使用，等待显示配置稳定")
        };
        if !self.missing {
            self.missing = true;
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        let (mut paths, mut modes) = topology()?;
        if paths.iter().any(physical) {
            return Ok(None);
        }
        let installed = crate::virtual_driver::adapter_interfaces()?;
        ensure!(!installed.is_empty(), "请先安装虚拟屏驱动");
        if paths.iter().all(placeholder) {
            let mut path = inactive_output(&[], true).context("没有可用的虚拟输出")?;
            let id = monitor_path(&path).context("虚拟屏标识不可用")?;
            activate(&mut path);
            // Journal before activation. With a single supplied target and
            // no source mode Windows assigns (0,0) and picks a valid timing.
            record(Some(&id))?;
            if !topology()?.0.iter().all(placeholder) || !apply(&[path], &[]) {
                record(None)?;
                anyhow::bail!("Windows 未启用虚拟主屏");
            }
            (paths, modes) = topology()?;
        }
        ensure!(
            paths.len() == 1
                && is_session_target(&paths[0])
                && supported_adapter(&paths[0], &installed),
            "保留其他活动显示器的配置"
        );
        let path = paths[0];
        let id = monitor_path(&path).context("无法确认虚拟屏")?;
        // Windows can automatically attach the installed driver as the
        // last panel disappears. Only claim such a path on GDesk installs.
        if crate::virtual_driver::managed_modes() && owned.as_deref() != Some(&id) {
            record(Some(&id))?;
        }
        let device = source_name(&path).context("虚拟显示源不可用")?;
        let before = size(&device).context("无法读取虚拟屏模式")?;
        if before != [w, h] || non_primary_source(&path, &modes) {
            if !set_source(path, modes.clone(), [w, h]) {
                let available: Vec<_> = (0..1024)
                    .map_while(|i| current_mode(&device, i))
                    .map(|m| [m.dmPelsWidth, m.dmPelsHeight])
                    .filter(|[w, h]| *w >= 640 && *h >= 480)
                    .collect();
                let (nearest, _) =
                    crate::video::choose_windows_display_mode(&available, before, want);
                if nearest != before && nearest != [w, h] {
                    set_source(path, modes, nearest);
                }
            }
        }
        let (after, modes) = topology()?;
        ensure!(
            after.len() == 1
                && target(&after[0]) == target(&path)
                && source_name(&after[0]) == Some(device)
                && origin(&after[0], &modes).is_some_and(|p| p.x == 0 && p.y == 0),
            "虚拟主屏尚未就绪"
        );
        let actual = size(&device).context("无法确认渲染分辨率")?;
        let pct = crate::video::ideal_windows_dpi_for_resolution(actual, want);
        let scale = crate::video::display_mode::primary_scale(&device, pct);
        self.applied = scale.map(|scale| (target(&path), want, actual, scale));
        Ok(Some(description(actual, want, scale)))
    }
}

fn description([w, h]: [u32; 2], want: [u32; 3], scale: Option<u32>) -> String {
    let scale = scale.map_or_else(|| "系统缩放未确认".into(), |pct| format!("{pct}%"));
    let fallback = if [w, h] != want[..2] {
        " · 驱动未提供目标模式"
    } else {
        ""
    };
    format!("GDesk Virtual Display · {w} × {h} · {scale}{fallback}")
}

#[test]
fn primary_requires_a_matching_source_and_origin() {
    let mut path = DISPLAYCONFIG_PATH_INFO::default();
    path.sourceInfo.Anonymous.modeInfoIdx = 0;
    let mut mode = DISPLAYCONFIG_MODE_INFO::default();
    mode.infoType = DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE;
    assert!(origin(&path, &[]).is_none());
    assert_eq!(origin(&path, &[mode]).unwrap().x, 0);
    mode.Anonymous.sourceMode.position = POINTL { x: -1920, y: 100 };
    assert!(non_primary_source(&path, &[mode]));
    path.sourceInfo.id = 42;
    assert!(origin(&path, &[mode]).is_none());
}

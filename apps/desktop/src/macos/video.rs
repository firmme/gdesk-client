use super::*;
use core_graphics::display::CGDisplay;

#[path = "input.rs"]
mod input;
#[path = "dock.rs"]
mod dock;
#[path = "cursor.rs"]
pub(super) mod cursor;
pub(super) use input::WindowInput;

pub(super) fn frame_pipe() -> std::io::Result<(std::fs::File, std::fs::File)> {
    use std::os::fd::OwnedFd;
    let (reader, writer) = std::io::pipe()?;
    Ok((OwnedFd::from(reader).into(), OwnedFd::from(writer).into()))
}

pub(super) fn displays() -> Result<Vec<Display>> {
    let ids = CGDisplay::active_displays().map_err(|e| anyhow::anyhow!("读取显示器失败 {e:?}"))?;
    anyhow::ensure!(!ids.is_empty(), "没有活动显示器");
    Ok(ids
        .into_iter()
        .map(|index| {
            let rect = CGDisplay::new(index).bounds();
            Display {
                index,
                x: rect.origin.x as _,
                y: rect.origin.y as _,
                w: rect.size.width as _,
                h: rect.size.height as _,
            }
        })
        .collect())
}

pub(super) fn input_name() -> Result<u32> {
    anyhow::ensure!(crate::service::screen_access(), "需要屏幕录制权限");
    Ok(CGDisplay::main().id)
}

// Passive probes take the exclusive lane. Real video/audio capture announces
// intent first; an in-flight probe sees it and stops promptly. The real stream
// only starts after the diagnostic SCStream has been torn down.
static STREAM_LANE: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());
static LIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
pub(crate) fn capture_busy() -> bool { LIVE.load(std::sync::atomic::Ordering::Acquire) != 0 }
struct LiveIntent;
impl LiveIntent {
    fn new() -> Self { LIVE.fetch_add(1, std::sync::atomic::Ordering::AcqRel); Self }
}
impl Drop for LiveIntent {
    fn drop(&mut self) { LIVE.fetch_sub(1, std::sync::atomic::Ordering::AcqRel); }
}

// SCStream retains this context while its serial output queue is active.
enum Probe { Sound(watch::Sender<bool>), Permission(watch::Sender<bool>) }
struct Output {
    probe: Option<Probe>,
    size: (usize, usize),
    color: ColorMode,
    frames: watch::Sender<Captured>,
    failed: watch::Sender<Option<CaptureFailure>>,
    verified: std::sync::atomic::AtomicU64,
    audio: Option<Arc<Mutex<crate::audio::Sender>>>,
    scratch: Mutex<Vec<u8>>,
}
unsafe extern "C" {
    fn uh_start(
        context: *mut std::ffi::c_void,
        id: u32,
        w: usize,
        h: usize,
        fps: i32,
        cursor: bool,
        audio: bool,
        permission_probe: bool,
    ) -> *mut std::ffi::c_void;
    fn uh_app_process_start(pid: i32) -> u64;
    fn uh_app_window_presence(id: u32, pid: i32) -> i32;
    fn gd_virtual_resize(handle: *mut std::ffi::c_void, display: u32, width: u32, height: u32, dpi: u32) -> bool;
    fn gd_virtual_create(width: u32, height: u32, dpi: u32, display: *mut u32, reason: *mut i32) -> *mut std::ffi::c_void;
    fn gd_layout_reconcile_pending(display: u32, window: u32, pid: i32, started: u64,
        state: *mut LayoutState, initial: bool) -> bool;
    fn gd_layout_virtual_resize(handle: *mut std::ffi::c_void, display: u32,
        window: u32, pid: i32, started: u64, state: *mut LayoutState, width: u32, height: u32,
        dpi: u32) -> bool;
    fn gd_virtual_release(handle: *mut std::ffi::c_void);
    fn gd_virtual_focus_owner(display: u32) -> i32;
    fn gd_activate_scoped_window(window: u32, pid: i32, started: u64) -> bool;
    fn gd_virtual_contains(display: u32, id: u32, pid: i32) -> bool;
    fn gd_window_snapshot(id: u32, pid: i32, started: u64, original: *mut [f64; 4],
        display: *mut u32, minimized: *mut bool) -> bool;
    fn gd_window_restore(id: u32, pid: i32, started: u64, original: *const [f64; 4],
        display: u32, minimized: bool) -> bool;
    fn gd_window_returned_to_physical(id:u32,pid:i32,started:u64,original_display:u32,owned_display:u32,minimized:bool)->bool;
    #[cfg(test)]
    fn gd_window_safe_return_rect(frame:*const [f64;4],physical:*const [f64;4],owned:*const [f64;4])->bool;
    fn uh_layout_window(
        id: u32, pid: i32, started: u64, state: *mut LayoutState,
        activate: bool, restore: bool, width: u32, height: u32, display: u32, initial_screen: *mut std::ffi::c_void, density: u32,
    );
    fn uh_app_catalog(with_icons: bool) -> *const std::ffi::c_void;
    fn uh_app_running(path: *const std::ffi::c_char, identifier: *const std::ffi::c_char) -> i32;
    fn uh_app_launch(path: *const std::ffi::c_char, identifier: *const std::ffi::c_char) -> i32;
    fn uh_app_windows(target: u32) -> *const std::ffi::c_void;
    fn uh_window_picker_art(pairs: *const u32, count: usize) -> *const std::ffi::c_void;
    fn uh_app_window_json(json: *const std::ffi::c_void, len: *mut usize) -> *const u8;
    fn uh_app_window_json_release(json: *const std::ffi::c_void);
    fn uh_start_window(
        context: *mut std::ffi::c_void,
        id: u32,
        pid: i32,
        w: usize,
        h: usize,
        fps: i32,
        display: u32,
        cursor: bool,
    ) -> *mut std::ffi::c_void;
    fn uh_stop(handle: *mut std::ffi::c_void);
}
struct Stream(*mut std::ffi::c_void);
// The handle is opaque and stop is synchronized by UHOutput.
unsafe impl Send for Stream {}
impl Drop for Stream {
    fn drop(&mut self) {
        unsafe { uh_stop(self.0) }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn uh_release(ctx: *mut Output) {
    unsafe { drop(Box::from_raw(ctx)) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn uh_failure(ctx: *const Output) {
    unsafe { &*ctx }.failed.send_if_modified(|state| {
        if state.is_some() { return false; }
        *state = Some(CaptureFailure::Video);
        true
    });
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CaptureFailure {
    Video,
    Permission,
}

#[derive(Debug)]
pub(super) struct CapturePermissionDenied;
impl std::fmt::Display for CapturePermissionDenied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("macOS 拒绝屏幕录制，请检查授权后重新打开 GDesk")
    }
}
impl std::error::Error for CapturePermissionDenied {}

fn capture_error(failure: Option<CaptureFailure>, fallback: &'static str) -> anyhow::Error {
    if failure == Some(CaptureFailure::Permission) {
        CapturePermissionDenied.into()
    } else {
        anyhow::anyhow!(fallback)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn uh_permission_failure(ctx: *const Output) {
    let output = unsafe { &*ctx };
    if output.probe.is_none() {
        crate::service::record_screen_capture(false);
    }
    output.failed.send_replace(Some(CaptureFailure::Permission));
}

#[unsafe(no_mangle)]
unsafe extern "C" fn uh_audio(ctx: *const Output, l: *const f32, r: *const f32, n: usize) {
    let output = unsafe { &*ctx };
    if let Some(Probe::Sound(probe)) = &output.probe {
        let audible = |ptr, count| {
            unsafe { std::slice::from_raw_parts(ptr, count) }
                .iter()
                .any(|x: &f32| x.abs() > 0.001)
        };
        if audible(l, if r.is_null() { 2 * n } else { n }) || (!r.is_null() && audible(r, n)) {
            probe.send_replace(true);
        }
        return;
    }
    let Some(sender) = &output.audio else {
        return;
    };
    let Ok(mut sender) = sender.lock() else {
        return;
    };
    if r.is_null() {
        sender.push(unsafe { std::slice::from_raw_parts(l, n * 2) });
    } else {
        let (l, r) = unsafe {
            (
                std::slice::from_raw_parts(l, n),
                std::slice::from_raw_parts(r, n),
            )
        };
        for (&a, &b) in l.iter().zip(r) {
            sender.push(&[a, b]);
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn uh_frame(
    ctx: *const Output,
    y: *const u8,
    ys: usize,
    uv: *const u8,
    uvs: usize,
) {
    let out = unsafe { &*ctx };
    let (w, h) = out.size;
    if matches!(&out.probe, Some(Probe::Sound(_))) || y.is_null() || uv.is_null() || ys < w || uvs < w {
        return;
    }
    if let Some(Probe::Permission(first_frame)) = &out.probe {
        first_frame.send_if_modified(|seen| if *seen { false } else { *seen = true; true });
        return; // No pixel copy, image storage, encoder, transport or sound.
    }
    let epoch = crate::service::frame_epoch();
    if out.verified.load(std::sync::atomic::Ordering::Relaxed) != epoch {
        out.verified.store(epoch, std::sync::atomic::Ordering::Relaxed);
        crate::service::record_screen_capture(true);
    }
    let total = w * h * 3 / 2;
    let mut scratch = out.scratch.lock().unwrap_or_else(|e| e.into_inner());
    let mut frame = std::mem::take(&mut *scratch);
    frame.resize(total, 0);
    let mut offset = 0;
    for (base, stride, rows) in [(y, ys, h), (uv, uvs, h / 2)] {
        if stride == w {
            let bytes = w * rows;
            unsafe {
                std::ptr::copy_nonoverlapping(base, frame.as_mut_ptr().add(offset), bytes);
            }
            offset += bytes;
        } else {
            for row in 0..rows {
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        base.add(row * stride),
                        frame.as_mut_ptr().add(offset),
                        w,
                    );
                }
                offset += w;
            }
        }
    }
    match out.color {
        ColorMode::Gray => frame[w * h..].fill(128),
        ColorMode::True => {}
        color => {
            let mask = if color == ColorMode::Indexed {
                0xe0
            } else {
                0xf8
            };
            let half = (!mask) >> 1;
            for byte in &mut frame {
                *byte = byte.saturating_add(half) & mask;
            }
        }
    }
    if *out.frames.borrow().1 != frame {
        let old = out.frames.send_replace((Instant::now(), Arc::new(frame))).1;
        *scratch = Arc::try_unwrap(old).unwrap_or_default();
    } else {
        *scratch = frame;
    }
}

// HEVC uses the bounded tail drain in encode_observed. Keep software
// fallbacks for Macs and FFmpeg builds without a hardware HEVC encoder.
fn mac_interactive_encoders(hevc: bool) -> Vec<String> {
    if hevc {
        vec!["hevc_videotoolbox".into(), "libx265".into(), "libx264".into()]
    } else {
        vec!["libx264".into()]
    }
}

#[test]
fn mac_prefers_hardware_hevc_with_software_fallbacks() {
    assert_eq!(mac_interactive_encoders(false), ["libx264"]);
    assert_eq!(mac_interactive_encoders(true), ["hevc_videotoolbox", "libx265", "libx264"]);
}

pub(super) async fn capture(
    c: &Connection,
    mode: Settings,
    screen: Display,
    color: ColorMode,
    delay: &watch::Sender<u64>,
    audio: Option<Arc<Mutex<crate::audio::Sender>>>,
) -> Result<()> {
    // Prefer independent shape delivery for capable controllers; SCK remains
    // the explicit raw path and the compatibility fallback.
    let wake_start=Instant::now();
    let mode = cursor::desktop_mode(mode).await;
    let _live = LiveIntent::new();
    let _lane = STREAM_LANE.read().await;
    let (w, h, fps, max) = profile(mode);
    let (frames, rx) = watch::channel((Instant::now(), Arc::new(Vec::new())));
    let mut first_frame=rx.clone();
    let (failed, mut errors) = watch::channel(None);
    let sound = audio.is_some();
    let ctx = Box::new(Output {
        probe: None,
        size: (w, h),
        color,
        frames,
        failed,
        verified: Default::default(),
        audio,
        scratch: Mutex::new(Vec::with_capacity(w * h * 3 / 2)),
    });
    let _stream = Stream(unsafe {
        uh_start(
            Box::into_raw(ctx).cast(),
            screen.index,
            w,
            h,
            fps as _,
            mode.target_cursor,
            sound, false,
        )
    });
    let encoders = mac_interactive_encoders(mode.hevc);
    tokio::select! {
        biased;
        _=errors.changed()=>Err(capture_error(*errors.borrow(), "屏幕采集中断")),
        result=async{
            timeout(Duration::from_secs(6),async{
                while first_frame.borrow().1.is_empty(){first_frame.changed().await?;}
                Ok::<(),anyhow::Error>(())
            }).await??;
            if cfg!(test) && std::env::var("GDESK_DISPLAY_WAKE_TRACE").as_deref()==Ok("1"){
                eprintln!("WAKE_RAW ms={} asleep={}",wake_start.elapsed().as_millis(),core_graphics::display::CGDisplay::new(screen.index).is_asleep());
            }
            std::future::pending::<Result<()>>().await
        }=>result,
        result=async{
            // Start the encoder/decoder processes while ScreenCaptureKit
            // wakes and delivers its first real frame, instead of serializing
            // three expensive cold-start phases.
            // Keep SCStream continuously alive across bitrate adaptations so
            // rate adjustments only restart the encoder, never ScreenCaptureKit.
            let mut rate = max;
            loop {
                tokio::select! {
                    res = encode(c, mode, rate, &encoders, rx.clone(), delay) => return res,
                    next = adapt(c, rate, max, delay) => rate = next,
                }
            }
        }=>result
    }
}

pub(super) async fn app_windows() -> Result<Vec<protocol::app_window::AppWindow>> {
    matching_windows(0).await
}

// AX queries for unrelated minimized apps can take hundreds of milliseconds.
// During a switch only revalidate the requested WindowServer ID and owner.
pub(super) async fn matching_windows(target: u32) -> Result<Vec<protocol::app_window::AppWindow>> {
    tokio::task::spawn_blocking(move || {
        anyhow::ensure!(
            crate::service::screen_access(),
            "Screen recording permission is required"
        );
        struct Json(*const std::ffi::c_void);
        impl Drop for Json {
            fn drop(&mut self) {
                unsafe { uh_app_window_json_release(self.0) };
            }
        }
        let json = Json(unsafe { uh_app_windows(target) });
        anyhow::ensure!(
            !json.0.is_null(),
            "ScreenCaptureKit did not return a window list"
        );
        let mut len = 0;
        let bytes = unsafe { uh_app_window_json(json.0, &mut len) };
        anyhow::ensure!(
            !bytes.is_null() && len <= 1024 * 1024,
            "Invalid ScreenCaptureKit window list"
        );
        let mut windows: Vec<protocol::app_window::AppWindow> =
            serde_json::from_slice(unsafe { std::slice::from_raw_parts(bytes, len) })?;
        for window in &mut windows {
            window.title = window
                .title
                .chars()
                .filter(|c| !c.is_control())
                .take(192)
                .collect();
        }
        Ok(windows)
    })
    .await?
}

pub(super) async fn picker_art(windows: &[protocol::app_window::AppWindow]) -> Vec<protocol::app_window::WindowArt> {
    let pairs: Vec<u32> = windows.iter().take(protocol::app_window::MAX_WINDOW_ART)
        .filter_map(|w| Some([u32::try_from(w.id).ok()?, w.pid]))
        .flatten().collect();
    tokio::task::spawn_blocking(move || {
        if !crate::service::screen_access() { return Vec::new(); }
        let json = unsafe { uh_window_picker_art(pairs.as_ptr(), pairs.len()/2) };
        if json.is_null() { return Vec::new(); }
        let mut len = 0;
        let bytes = unsafe { uh_app_window_json(json, &mut len) };
        let result = if !bytes.is_null() && len <= 1024*1024 {
            serde_json::from_slice(unsafe { std::slice::from_raw_parts(bytes,len) }).unwrap_or_default()
        } else { Vec::new() };
        unsafe { uh_app_window_json_release(json) };
        result
    }).await.unwrap_or_default()
}

// Mirrors UHAppLayout on both supported 64-bit macOS architectures.
#[repr(C)]
#[derive(Default)]
struct LayoutState {
    original: [f64; 4],
    applied: [f64; 4],
    changed: bool,
    detached: bool,
}

struct VirtualDisplay {
    handle: *mut std::ffi::c_void,
    id: u32,
    // Release the global Dock lease only when this owned display is gone.
    _dock: Option<dock::AutoHide>,
}

// An opaque retained reference, never messaged by Rust. One session owns it.
unsafe impl Send for VirtualDisplay {}
impl Drop for VirtualDisplay {
    fn drop(&mut self) {
        unsafe { gd_virtual_release(self.handle) };
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Placement {
    id: u32, pid: i32, started: u64,
    original: [f64; 4], display: u32, minimized: bool,
}

impl Placement {
    fn read(id: u32, pid: i32, started: u64) -> Option<Self> {
        let mut p = Self { id, pid, started, original: [0.;4], display: 0, minimized: false };
        tokio::task::block_in_place(|| unsafe {
            gd_window_snapshot(id, pid, started, &mut p.original, &mut p.display, &mut p.minimized)
        }).then_some(p)
    }

    fn restore(&self) -> bool {
        unsafe { gd_window_restore(self.id, self.pid, self.started, &self.original, self.display, self.minimized) }
    }
    fn returned_to_physical(&self,owned:u32)->bool {
        unsafe { gd_window_returned_to_physical(self.id,self.pid,self.started,self.display,owned,self.minimized) }
    }
}

pub(crate) fn recover_layouts() -> bool {
    let windows=crate::layout_journal::recover("mac-window", |placement:Placement| placement.restore() || placement.returned_to_physical(0));
    dock::recover() && windows
}

pub(super) struct AppLayout {
    initial_placement: Option<Placement>,
    saved: Option<(Placement, crate::layout_journal::Lease)>,
    screen: Option<VirtualDisplay>,
    creation_error: i32,
    mode: (u32, u32, u32),
    minimum_width: u32,
    awaiting_focus: bool,
    committed: bool,
    initial: (u32, u32),
    id: u32,
    pid: i32,
    started: u64,
    state: LayoutState,
}

fn virtual_mode(width: u32, height: u32, density_dpi: Option<u16>) -> (u32, u32, u32) {
    // The stream includes the whole screen, including window chrome.
    (
        width.clamp(320, 2304),
        height.clamp(240, 2304),
        density_dpi.filter(|dpi| (72..=1000).contains(dpi)).map_or(0, u32::from),
    )
}

// Aim for one backing pixel per phone pixel on Retina. When an app
// requires more width, extend both axes so fit-to-screen keeps its aspect.
fn phone_size(v: protocol::app_window::Viewport, minimum_width: u32) -> (u32, u32) {
    // Desktop controllers also report 160 dpi at 1x. Halving a 720p
    // desktop would ask WindowServer for an unsupported 640x360 mode.
    let [w, h] = v.physical().map(|p| {
        let dpi = u32::from(v.density_dpi.unwrap_or(160)).clamp(160, 960);
        p.map(|n| ((n * 160 + dpi / 2) / dpi).max(1))
    }).unwrap_or([v.width.into(), v.height.into()]);
    let scale = (2304.0 / w.max(h).max(1) as f64).min(1.0);
    let min_landscape = if w > h && h < 480 && v.physical().is_some() {
        (w * 480).div_ceil(h.max(1))
    } else { 0 };
    let width = ((w as f64 * scale).round() as u32)
        .max(minimum_width).max(min_landscape).clamp(320, 2304);
    (width, ((width * h + w / 2) / w.max(1)).clamp(240, 2304))
}

// Grow the whole virtual desktop proportionally to preserve the requested
// controller aspect, even if the native app enforces a minimum height.
// When the display limit rules out exact aspect, retain the bounded full
// application rather than reporting a cropped/invalid display.
fn covering_virtual_mode(target:(u32,u32), required:(u32,u32))->Option<(u32,u32)> {
    let (w,h)=(u64::from(target.0),u64::from(target.1));
    let (rw,rh)=(u64::from(required.0),u64::from(required.1));
    if w==0||h==0||rw>2304||rh>2304{return None;}
    let width=w.max(rw).max((rh*w).div_ceil(h));
    let height=h.max(rh).max((width*h).div_ceil(w));
    if width<=2304 && height<=2304 {return Some((width as u32,height as u32));}
    // Preserve as much of the requested aspect as physically possible,
    // subject to the app's measured width AND height being fully visible.
    let (bw,bh)=if width>2304 {
        (2304, rh.max((2304*h).div_ceil(w)).min(2304))
    }else{
        (rw.max((2304*w).div_ceil(h)).min(2304),2304)
    };
    Some((bw as u32,bh as u32))
}

impl AppLayout {
    pub(super) fn new(target: &protocol::app_window::AppWindow, viewport: Option<protocol::app_window::Viewport>) -> Self {
        let pid = target.pid as i32;
        let started = unsafe { uh_app_process_start(pid) };
        let initial = viewport.map_or((target.width.min(1920), target.height.min(1440)),
            |v| phone_size(v, 0));
        let mode = virtual_mode(initial.0, initial.1, viewport.and_then(|v| v.density_dpi));
        // Connecting a display can move windows and temporarily stall AX.
        // Snapshot the selected document before changing the topology.
        let initial_placement = Placement::read(target.id as u32, pid, started);
        // This is an explicit selection. Activate the verified document while
        // the current topology is stable, before attaching a virtual display.
        // AXWindows can be temporarily unavailable immediately after attach.
        if started!=0 && app_desktop_state()==DesktopState::Ready {
            tokio::task::block_in_place(|| unsafe {gd_activate_scoped_window(target.id as u32,pid,started);});
        }
        let mut id = 0;
        let mut creation_error = 12;
        // Only the real-window integration test can force a missing provider.
        #[cfg(test)]
        let simulate_missing = std::env::var_os("GDESK_MAC_QA_NO_VIRTUAL").is_some();
        #[cfg(not(test))]
        let simulate_missing = false;
        let handle = if simulate_missing && started != 0 {
            creation_error = 7; std::ptr::null_mut()
        } else if started != 0 {
            tokio::task::block_in_place(|| unsafe { gd_virtual_create(mode.0, mode.1, mode.2, &mut id, &mut creation_error) })
        } else { std::ptr::null_mut() };
        Self {
            initial_placement,
            saved: None,
            screen: (!handle.is_null()).then(|| VirtualDisplay { handle, id, _dock:Some(tokio::task::block_in_place(dock::AutoHide::acquire)) }),
            mode,
            creation_error,
            minimum_width: 0,
            awaiting_focus: true,
            committed: false,
            initial,
            id: target.id as u32, pid, started,
            state: LayoutState::default(),
        }
    }

    pub(super) fn window_missing(&self) -> bool {
        let started = unsafe { uh_app_process_start(self.pid) };
        (self.started != 0 && started != self.started)
            || unsafe { uh_app_window_presence(self.id, self.pid) == 0 }
    }

    pub(super) fn display(&self) -> u32 {
        self.screen.as_ref().map_or(0, |s| s.id)
    }

    // A display can be ready for capture before AX reports the new owner.
    // Keep input blocked until activation is confirmed. This poll must never
    // raise a window or steal focus from a local user.
    pub(super) fn activation_ready(&mut self) -> bool {
        if self.awaiting_focus && self.display() != 0 && self.started != 0
            && unsafe { uh_app_process_start(self.pid) == self.started
                && gd_virtual_focus_owner(self.display()) == self.pid
                && gd_virtual_contains(self.display(), self.id, self.pid) }
        {
            self.awaiting_focus = false;
        }
        !self.awaiting_focus
    }

    pub(super) fn screen_size(&self) -> [u32; 2] {
        // Capture and pointer coordinates must use the same logical bounds.
        if self.display() == 0 { return [0, 0]; }
        let size = CGDisplay::new(self.display()).bounds().size;
        [size.width as u32, size.height as u32]
    }

    // Once the previous target is safely restored, a transient AX failure
    // is recoverable within this same session instead of requiring another
    // tap or a new QUIC connection. Only retry an explicitly selected window.
    pub(super) async fn prepare_selected(
        &mut self,target:&protocol::app_window::AppWindow,
        viewport:Option<protocol::app_window::Viewport>,
    )->Result<protocol::app_window::AppWindow>{
        match self.prepare(true,viewport).await {
            Ok(window)=>Ok(window),
            Err(first) if app_desktop_state()==DesktopState::Ready && crate::service::accessibility()
                && self.display()!=0 && !self.window_missing()=>{
                eprintln!("GDesk: initial selected-window layout rejected; retrying once: {first:#}");
                if !tokio::task::block_in_place(||self.restore()){return Err(first)}
                if self.display()==0 {*self=Self::new(target,viewport);}
                else {self.retarget(target);}
                tokio::time::sleep(Duration::from_millis(220)).await;
                self.prepare(true,viewport).await
            }
            Err(error)=>Err(error)
        }
    }

    pub(super) async fn prepare(
        &mut self, activate: bool, viewport: Option<protocol::app_window::Viewport>,
    ) -> Result<protocol::app_window::AppWindow> {
        let display = self.display();
        // A single-window capture can display a document while dropping
        // clicks on ordinary content. Return to the existing authenticated
        // desktop instead of claiming that partly functional mode is ready.
        if display == 0 {
            let why = match self.creation_error {
                1 => "显示模式超出支持范围", 2 => "请授权被控 GDesk 使用辅助功能",
                3 => "请授权被控 GDesk 录制屏幕", 4 => "被控 GDesk 缺少键鼠控制权限",
                5 => "请先解锁被控 Mac", 6 => "当前无法确认隐私屏完整保护原显示器，请保留完整桌面或重试",
                7 | 11 => "此 macOS 版本未提供兼容的虚拟显示接口",
                8 => "WindowServer 拒绝创建显示器", 9 => "WindowServer 拒绝设置该显示模式",
                10 => "WindowServer 未切换到可用的扩展显示模式", 12 => "所选应用进程已结束或无法验证",
                _ => "显示服务不可用",
            };
            anyhow::bail!("无法创建专用虚拟屏：{why}");
        }
        if self.saved.is_none() {
            // WindowServer can list a new document before AX exposes it.
            let deadline = Instant::now() + Duration::from_millis(1200);
            let original = loop {
                if let Some(original) = self.initial_placement.take()
                    .or_else(|| Placement::read(self.id, self.pid, self.started))
                {
                    break original;
                }
                anyhow::ensure!(crate::service::accessibility() && Instant::now() < deadline
                    && app_desktop_state() == DesktopState::Ready && !self.window_missing(),
                    "无法读取窗口布局，请检查辅助功能权限");
                tokio::time::sleep(Duration::from_millis(60)).await;
            };
            let lease = crate::layout_journal::Lease::save("mac-window", &original)?;
            self.saved = Some((original, lease));
        }
        if self.state.changed {
            let reconciled=tokio::task::block_in_place(|| unsafe {
                gd_layout_reconcile_pending(display,self.id,self.pid,self.started,&mut self.state,!self.committed)
            });
            anyhow::ensure!(reconciled,"远程应用已离开专用虚拟屏，正在恢复原窗口布局");
        }
        let fallback = if display != 0 && !self.state.changed { self.initial } else { (0, 0) };
        let viewport = viewport.filter(|v| v.valid());
        let (w, h) = viewport.map_or(fallback, |v| phone_size(v, self.minimum_width));
        if let (Some(screen), Some(viewport)) = (&self.screen, viewport) {
            let next = virtual_mode(w, h, viewport.density_dpi);
            if next != self.mode && tokio::task::block_in_place(|| unsafe {
                if self.state.changed {
                    gd_layout_virtual_resize(screen.handle, screen.id, self.id, self.pid,
                        self.started, &mut self.state, next.0, next.1, next.2)
                } else {
                    // The previous window has already been restored. Drop its minimum width.
                    gd_virtual_resize(screen.handle, screen.id, next.0, next.1, next.2)
                }
            }) {
                self.mode = next;
            }
        }
        let initial = !self.state.changed;
        let before = self.screen_size();
        tokio::task::block_in_place(|| unsafe {
            let initial_screen = self.screen.as_ref().filter(|_| initial)
                .map_or(std::ptr::null_mut(), |screen| screen.handle);
            uh_layout_window(self.id, self.pid, self.started, &mut self.state,
                activate, false, w, h, display, initial_screen, self.mode.2);
        });
        let [sw, sh] = self.screen_size();
        if initial && sw > before[0] {
            self.minimum_width = sw;
            self.mode = (sw, sh, self.mode.2);
        }
        // AX may report success while the app enforces a minimum size. Grow
        // the owned screen once, keeping the original placement for teardown.
        if self.state.changed && !self.state.detached
            && let Some(screen) = &self.screen
            && !unsafe { gd_virtual_contains(display, self.id, self.pid) }
        {
            let [sw, sh] = self.screen_size();
            let [_, y, actual_w, actual_h] = self.state.applied;
            let measured_width = actual_w.ceil() as u32;
            // Reserve only the measured top inset, then grow both axes.
            let top = (y - CGDisplay::new(display).bounds().origin.y).clamp(0.0, 96.0);
            let required=(sw.max(measured_width),sh.max((actual_h+top).ceil() as u32));
            let target=if viewport.is_some() { (w,h) } else { (sw,sh) };
            if let Some((width,height))=covering_virtual_mode(target,required)
                && (width>sw || height>sh)
            {
                tokio::task::block_in_place(|| unsafe {
                    if gd_layout_virtual_resize(screen.handle, display, self.id, self.pid,
                        self.started, &mut self.state, width, height, self.mode.2)
                    {
                        if measured_width > sw { self.minimum_width = self.minimum_width.max(measured_width); }
                        self.mode = (width, height, self.mode.2);
                        uh_layout_window(self.id, self.pid, self.started, &mut self.state,
                            false, false, width, height, display, std::ptr::null_mut(), self.mode.2);
                    }
                });
            }
        }
        // WindowServer and ScreenCaptureKit may lag activation or an unlock
        // animation. Re-read actual dimensions and never substitute another ID.
        let mut layout_retries = 0;
        // Activation can block the target's main thread on the system
        // input method. Give an unmodified window time to service AX.
        // Never keep moving a window once it has detached or been resized.
        let move_deadline = Instant::now() + Duration::from_secs(4);
        let mut settled=0usize;
        for _ in 0..12 {
            if app_desktop_state() != DesktopState::Ready { break; }
            if let Ok(windows) = matching_windows(self.id).await
                && let Some(window) = windows.into_iter().find(|window|
                    window.id == u64::from(self.id) && window.pid == self.pid as u32)
                && self.started != 0 && unsafe { uh_app_process_start(self.pid) } == self.started
            {
                if self.screen.is_some() && !unsafe { gd_virtual_contains(display, self.id, self.pid) } {
                    settled=0;
                    let attempts = if !self.committed { 6 } else { 2 };
                    if layout_retries < attempts && Instant::now() < move_deadline {
                        layout_retries += 1;
                        tokio::time::sleep(Duration::from_millis(80 * layout_retries)).await;
                        if app_desktop_state() != DesktopState::Ready || self.window_missing() { break; }
                        let initial_screen = self.screen.as_ref().filter(|_| !self.state.changed)
                            .map_or(std::ptr::null_mut(), |screen| screen.handle);
                        tokio::task::block_in_place(|| unsafe {
                            if gd_layout_reconcile_pending(display,self.id,self.pid,self.started,&mut self.state,!self.committed) {
                                // Only an explicit initial selection may re-activate an
                                // unresolved target. Once moved, never steal local focus.
                                let retry_activation=activate && !self.committed && !self.state.changed;
                                uh_layout_window(self.id, self.pid, self.started, &mut self.state,
                                    retry_activation, false, w.max(self.mode.0), h.max(self.mode.1), display, initial_screen, self.mode.2);
                            }
                        });
                        continue;
                    }
                    // The app may be fixed-size, or AX may have resized it but
                    // refused the move. Restore our partial change before retrying.
                    anyhow::bail!("所选窗口无法移入专用虚拟屏；可改用远程桌面");
                }
                let [sw, sh] = self.screen_size();
                if window.width <= sw && window.height <= sh {
                    settled+=1;
                    if settled<2 {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                    // Moving onto another display can undo the initial AXRaise.
                    // Re-activate only on an explicit selection/recovery, never
                    // in the steady-state focus loop or after a local user click.
                    if activate && display != 0 {
                        self.awaiting_focus = true;
                        // Only during an explicit activation: allow the app to
                        // finish crossing displays and becoming frontmost.
                        for attempt in 0..3 {
                            if tokio::task::block_in_place(|| self.activation_ready()) {break;}
                            tokio::task::block_in_place(|| unsafe { gd_activate_scoped_window(self.id,self.pid,self.started); });
                            tokio::time::sleep(Duration::from_millis(80*(attempt+1))).await;
                        }
                        // A slow or denied activation must not expose the full
                        // desktop. Capture the verified window and let the
                        // normal Blocked / AppRecoverFocus path handle input.
                    }
                    self.committed=true;
                    return Ok(window);
                }
            }
            settled=0;
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        anyhow::bail!("远程应用：所选 Mac 窗口已不可用，请重新选择。")
    }
}

impl Drop for AppLayout {
    fn drop(&mut self) { self.restore(); }
}

impl AppLayout {
    pub(super) fn retarget(&mut self, window: &protocol::app_window::AppWindow) {
        self.initial_placement = None;
        self.id = window.id as u32;
        self.pid = window.pid as i32;
        self.started = unsafe { uh_app_process_start(self.pid) };
        // Snapshot before foreground changes can alter minimized/zoomed state.
        self.initial_placement=Placement::read(self.id,self.pid,self.started);
        if self.started!=0 && app_desktop_state()==DesktopState::Ready {
            tokio::task::block_in_place(||unsafe{gd_activate_scoped_window(self.id,self.pid,self.started);});
        }
        self.minimum_width = 0;
        self.awaiting_focus = true;
        self.committed = false;
    }

    pub(super) fn restore(&mut self) -> bool {
        let Some((original,lease))=self.saved.take() else {
            self.state=LayoutState::default();self.committed=false;return true;
        };
        let owned=self.display();
        for attempt in 0..3 {
            let exact=original.restore();
            // AX can report success before WindowServer settles. Conversely,
            // an app may snap by a few pixels or enforce its minimum size.
            // A safe real-screen return is enough to proceed; never keep
            // killing a virtual output solely for an inexact AX rectangle.
            if original.returned_to_physical(owned) {
                if !exact {eprintln!("GDesk: previous window returned to physical screen with system-adjusted geometry");}
                lease.clear();self.state=LayoutState::default();self.committed=false;return true;
            }
            std::thread::sleep(Duration::from_millis(70*(attempt+1)));
        }
        // A failed previous-window rollback cannot be ignored while reusing
        // that virtual screen. Destroy only this owned output; WindowServer
        // can put the window back on a real monitor, then retry the journal.
        eprintln!("GDesk: app layout rollback delayed; releasing owned display before retry");
        drop(self.screen.take());
        for attempt in 0..4 {
            std::thread::sleep(Duration::from_millis(90*(attempt+1)));
            let exact=original.restore();
            if original.returned_to_physical(owned) {
                if !exact {eprintln!("GDesk: previous window returned after display release with system-adjusted geometry");}
                lease.clear();self.state=LayoutState::default();self.committed=false;return true;
            }
        }
        // Keep the lease/record alive for a final Drop attempt and subsequent
        // orphan recovery. Never start the next target with this failed lease.
        self.saved=Some((original,lease));
        false
    }
}

pub(super) async fn capture_window(
    c: &Connection,
    mode: Settings,
    id: u64,
    pid: u32,
    color: ColorMode,
    rate: u32,
    delay: &watch::Sender<u64>,
    captured: &std::sync::atomic::AtomicBool,
    decoded: Option<&std::sync::atomic::AtomicU64>,
    display: u32,
) -> Result<()> {
    let id = u32::try_from(id)?;
    let pid = i32::try_from(pid)?;
    anyhow::ensure!(id != 0 && pid > 0, "Invalid window identity");
    anyhow::ensure!(
        crate::service::screen_access(),
        "Screen recording permission is required"
    );

    let mode = cursor::app_mode(mode).await;
    let _live = LiveIntent::new();
    let _lane = STREAM_LANE.read().await;
    let (w, h, fps, _) = profile(mode);
    let (frames, mut rx) = watch::channel((Instant::now(), Arc::new(Vec::new())));
    let (failed, mut errors) = watch::channel(None);
    let ctx = Box::new(Output {
        probe: None,
        size: (w, h),
        color,
        frames,
        failed,
        verified: Default::default(),
        audio: None,
        scratch: Mutex::new(Vec::with_capacity(w * h * 3 / 2)),
    });
    let _stream =
        Stream(unsafe { uh_start_window(Box::into_raw(ctx).cast(), id, pid, w, h, fps as _, display, mode.target_cursor) });
    tokio::select! {
        biased;
        _ = errors.changed() => Err(capture_error(*errors.borrow(), "Selected window is no longer available; select it again")),
        result = async {
            // For scoped streams the decode acknowledgement gates input.
            // Let the encoder start in parallel with ScreenCaptureKit.
            if decoded.is_none() {
                timeout(Duration::from_secs(6), rx.changed()).await??;
                captured.store(true, std::sync::atomic::Ordering::Release);
            }
            let encoders = mac_interactive_encoders(mode.hevc);
            encode_observed(c, mode, rate, &encoders, rx, delay, decoded).await
        } => result
    }
}

#[derive(serde::Deserialize)]
struct NativeCatalogApp {
    bundle: String,
    path: String,
    name: String,
    icon_png: Option<String>,
}

impl NativeCatalogApp {
    fn opaque_id(&self) -> String {
        use sha2::{Digest, Sha256};
        let mut digest = Sha256::new();
        digest.update(b"gdesk-macos-catalog-v1\0");
        digest.update(self.bundle.as_bytes());
        digest.update(b"\0");
        digest.update(self.path.as_bytes());
        hex::encode(digest.finalize())
    }
}

fn native_app_catalog(with_icons: bool) -> Result<Vec<NativeCatalogApp>> {
    struct Json(*const std::ffi::c_void);
    impl Drop for Json {
        fn drop(&mut self) {
            unsafe { uh_app_window_json_release(self.0) };
        }
    }
    let json = Json(unsafe { uh_app_catalog(with_icons) });
    anyhow::ensure!(
        !json.0.is_null(),
        "macOS did not return an application catalog"
    );
    let mut len = 0;
    let bytes = unsafe { uh_app_window_json(json.0, &mut len) };
    anyhow::ensure!(
        !bytes.is_null() && len <= 4 * 1024 * 1024,
        "Invalid macOS application catalog"
    );
    Ok(serde_json::from_slice(unsafe {
        std::slice::from_raw_parts(bytes, len)
    })?)
}

pub(super) async fn list_apps(limit: usize) -> Result<Vec<protocol::app_window::CatalogApp>> {
    use protocol::app_window::{CatalogApp, MAX_ICON_BYTES};
    tokio::task::spawn_blocking(move || {
        Ok(native_app_catalog(true)?
            .into_iter()
            .take(limit + 1)
            .filter_map(|app| {
                let name: String = app
                    .name
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(96)
                    .collect();
                if name.trim().is_empty() {
                    return None;
                }
                Some(CatalogApp {
                    id: app.opaque_id(),
                    name,
                    icon_png: app.icon_png.filter(|png| png.len() <= MAX_ICON_BYTES * 2),
                })
            })
            .collect())
    })
    .await?
}

#[derive(Debug)]
pub(super) struct AmbiguousAppWindows(pub Vec<protocol::app_window::AppWindow>);

impl std::fmt::Display for AmbiguousAppWindows {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("该应用有多个窗口，请使用窗口列表选择。")
    }
}
impl std::error::Error for AmbiguousAppWindows {}

fn unique_window_for_app(
    windows: Vec<protocol::app_window::AppWindow>,
    pid: u32,
) -> Result<Option<protocol::app_window::AppWindow>> {
    let mut matching: Vec<_> = windows.into_iter().filter(|window| window.pid == pid).collect();
    if matching.len() > 1 {
        return Err(AmbiguousAppWindows(matching).into());
    }
    Ok(matching.pop())
}

pub(super) async fn open_app(id: &str) -> Result<protocol::app_window::AppWindow> {
    use protocol::app_window::valid_catalog_id;
    use std::ffi::CString;
    anyhow::ensure!(valid_catalog_id(id), "无效的应用标识");
    // Reject before NSWorkspace is allowed to launch anything. Never request OS permission here.
    anyhow::ensure!(
        crate::service::screen_access(),
        "被控 Mac 未授权 GDesk 屏幕录制"
    );
    let id = id.to_owned();
    let (path, bundle, running) = tokio::task::spawn_blocking(move || -> Result<_> {
        let app = native_app_catalog(false)?
            .into_iter()
            .find(|app| app.opaque_id() == id)
            .ok_or_else(|| anyhow::anyhow!("找不到该应用，请刷新远程应用列表"))?;
        let path = CString::new(app.path)?;
        let bundle = CString::new(app.bundle)?;
        let pid = unsafe { uh_app_running(path.as_ptr(), bundle.as_ptr()) };
        Ok((path, bundle, pid))
    })
    .await??;
    anyhow::ensure!(
        running >= 0,
        "该应用有多个进程，请使用远程应用的窗口列表选择"
    );
    if running > 0 {
        // A failed SCK enumeration just after unlocking is transient. Avoid
        // reopening an already running app based on that failure alone.
        for _ in 0..4 {
            anyhow::ensure!(app_desktop_state() == DesktopState::Ready, "用户桌面不可用");
            if let Ok(windows) = app_windows().await
                && let Some(window) = unique_window_for_app(windows, running as u32)?
            {
                return Ok(window);
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    }
    anyhow::ensure!(app_desktop_state() == DesktopState::Ready, "用户桌面不可用");
    let pid = tokio::task::spawn_blocking(move || unsafe {
        uh_app_launch(path.as_ptr(), bundle.as_ptr())
    })
    .await?;
    anyhow::ensure!(pid > 0, "无法打开选中的应用，请检查被控 Mac");
    timeout(Duration::from_secs(11), async {
        loop {
            anyhow::ensure!(app_desktop_state() == DesktopState::Ready, "用户桌面不可用");
            if let Ok(windows) = app_windows().await
                && let Some(window) = unique_window_for_app(windows, pid as u32)?
            {
                return Ok(window);
            }
            tokio::time::sleep(Duration::from_millis(450)).await;
        }
    })
    .await
    .map_err(|_| anyhow::anyhow!("应用已打开，但没有出现可共享窗口"))?
}

pub(crate) fn test_screen(ticket: crate::service::Ticket) -> crate::service::ResultKind {
    use crate::service::ResultKind::*;
    if capture_busy() { return YieldToSession; }
    let Ok(_permit) = STREAM_LANE.try_write() else { return YieldToSession };
    let cancelled = || capture_busy() || !crate::service::probe_current(ticket);
    if cancelled() { return YieldToSession; }
    // Re-check right before invoking ScreenCaptureKit; never request access here.
    if !core_graphics::access::ScreenCaptureAccess.preflight() { return Denied; }
    let (first_frame, seen) = watch::channel(false);
    let (failed, errors) = watch::channel(None);
    let ctx = Box::new(Output {
        probe: Some(Probe::Permission(first_frame)), size: (64, 64), color: ColorMode::True,
        frames: watch::channel((Instant::now(), Arc::new(Vec::new()))).0, failed,
        verified: Default::default(), audio: None, scratch: Mutex::new(Vec::new()),
    });
    let _stream = Stream(unsafe {
        uh_start(Box::into_raw(ctx).cast(), ticket.display, 64, 64, 1, false, false, true)
    });
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        if cancelled() { return YieldToSession; }
        if let Some(error) = *errors.borrow() {
            return if error == CaptureFailure::Permission { Denied } else { Unavailable };
        }
        if *seen.borrow() { return Frame; }
        if Instant::now() >= deadline { return Unavailable; }
        std::thread::sleep(Duration::from_millis(25));
    }
}

pub fn test_sound() -> &'static str {
    if !crate::service::screen_access() { return "需先授权屏幕录制"; }
    let _live = LiveIntent::new();
    let _lane = STREAM_LANE.blocking_read(); // Only invoked from a local diagnostic worker.
    let (probe, heard) = watch::channel(false);
    let (failed, errors) = watch::channel(None);
    let ctx = Box::new(Output {
        probe: Some(Probe::Sound(probe)),
        failed,
        verified: Default::default(),
        audio: None,
        frames: watch::channel((Instant::now(), Arc::new(vec![]))).0,
        size: (64, 64),
        color: ColorMode::True,
        scratch: Mutex::new(Vec::new()),
    });
    let _stream = Stream(unsafe {
        uh_start(
            Box::into_raw(ctx).cast(),
            CGDisplay::main().id,
            64,
            64,
            1,
            false,
            true, false,
        )
    });
    std::thread::sleep(Duration::from_secs(5));
    if *heard.borrow() {
        "已检测到系统播放声音"
    } else if errors.borrow().is_some() {
        "采集失败，请检查录屏与系统音频权限"
    } else {
        "未检测到声音，请确认正在播放并检查系统音频权限"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "temporarily attaches an extended display on an unlocked, authorized Mac"]
    fn virtual_screen_lifetime() {
        let main = CGDisplay::main().id;
        let mut id = 0;
        let mut reason = 0;
        let handle = unsafe { gd_virtual_create(390, 800, 440, &mut id, &mut reason) };
        assert!(!handle.is_null(), "macOS did not provide an extended display (reason={reason})");
        let screen = VirtualDisplay { handle, id, _dock:None };
        assert_ne!(id, main);
        let size = CGDisplay::new(id).bounds().size;
        assert_eq!((size.width, size.height), (390.0, 800.0));
        assert!(CGDisplay::active_displays().unwrap().contains(&id));
        assert_eq!(main, CGDisplay::main().id);
        drop(screen);
        for _ in 0..60 {
            if !CGDisplay::active_displays().unwrap().contains(&id) { return; }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("display still online after session drop");
    }

    #[test]
    #[ignore = "uses an actual temporary extended display and kills only its own helper"]
    fn virtual_screen_process_loss() {
        if std::env::var_os("GDESK_DISPLAY_CRASH_FIXTURE").is_some() {
            let (mut id, mut reason) = (0, 0);
            let handle = unsafe { gd_virtual_create(390, 800, 440, &mut id, &mut reason) };
            assert!(!handle.is_null(), "creation failed: {reason}");
            let _screen = VirtualDisplay { handle, id, _dock:None };
            assert!(CGDisplay::active_displays().unwrap().contains(&id));
            // Bypass Drop to model a hard termination.
            std::process::exit(77);
        }
        let mut before = CGDisplay::active_displays().unwrap();
        before.sort();
        let main = CGDisplay::main().id;
        let test = format!("{}::virtual_screen_process_loss", module_path!().split_once("::").unwrap().1);
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &test, "--ignored", "--nocapture"])
            .env("GDESK_DISPLAY_CRASH_FIXTURE", "1").status().unwrap();
        assert_eq!(result.code(), Some(77));
        for _ in 0..100 {
            let mut active = CGDisplay::active_displays().unwrap();
            active.sort();
            if active == before && CGDisplay::main().id == main {
                println!("Real macOS virtual display removed after abrupt helper exit; topology unchanged");
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("orphaned display remains after helper exit");
    }

    #[test]
    fn virtual_mode_tracks_rotation_and_density_without_unbounded_modes() {
        let phone = protocol::app_window::Viewport {
            width_px: Some(1260), height_px: Some(2698), density_dpi: Some(525),
            ..protocol::app_window::Viewport::logical(384, 822)
        };
        let desktop = protocol::app_window::Viewport {
            width: 1280, height: 720, width_px: Some(1280), height_px: Some(720), density_dpi: Some(160),
        };
        assert_eq!(phone_size(desktop, 0), (1280, 720));
        assert_eq!(phone_size(phone, 0), (384, 822));
        let compact = protocol::app_window::Viewport { density_dpi: Some(240), width: 840, height: 1799, ..phone };
        assert_eq!(phone_size(compact, 0), (840, 1799));
        assert_eq!(phone_size(phone, 1001), (1001, 2143));
        assert_eq!(virtual_mode(390, 800, Some(220)), (390, 800, 220));
        assert_eq!(virtual_mode(800, 390, Some(220)), (800, 390, 220));
        assert_eq!(virtual_mode(u32::MAX, u32::MAX, Some(1001)), (2304, 2304, 0));
    }

    #[test]
    fn real_landscape_minimum_height_grows_width_proportionally() {
        assert_eq!(covering_virtual_mode((844,390),(844,780)),Some((1688,780)));
        assert_eq!(covering_virtual_mode((390,844),(780,844)),Some((780,1688)));
        assert_eq!(covering_virtual_mode((844,390),(844,1600)),Some((2304,1600)));
        assert_eq!(covering_virtual_mode((844,390),(844,2500)),None);
    }

    #[test]
    fn catalog_identity_uses_bundle_and_canonical_installation_not_display_name() {
        let app = |bundle: &str, path: &str, name: &str| NativeCatalogApp {
            bundle: bundle.into(),
            path: path.into(),
            name: name.into(),
            icon_png: None,
        };
        let original = app(
            "com.apple.TextEdit",
            "/System/Applications/TextEdit.app",
            "TextEdit",
        );
        let renamed = app(
            "com.apple.TextEdit",
            "/System/Applications/TextEdit.app",
            "文本编辑",
        );
        let moved = app(
            "com.apple.TextEdit",
            "/Applications/TextEdit.app",
            "TextEdit",
        );
        let other = app(
            "example.TextEdit",
            "/System/Applications/TextEdit.app",
            "TextEdit",
        );
        assert!(protocol::app_window::valid_catalog_id(
            &original.opaque_id()
        ));
        assert_eq!(original.opaque_id(), renamed.opaque_id());
        assert_ne!(original.opaque_id(), moved.opaque_id());
        assert_ne!(original.opaque_id(), other.opaque_id());
    }

    #[test]
    fn hosted_app_window_must_match_one_process_and_be_unique() {
        let window = |id, pid| protocol::app_window::AppWindow {
            id,
            pid,
            title: "Synthetic".into(),
            width: 320,
            height: 240,
        };
        assert_eq!(
            unique_window_for_app(vec![window(5, 56)], 42)
                .unwrap()
                .map(|w| w.id),
            None
        );
        assert_eq!(
            unique_window_for_app(vec![window(5, 56), window(2, 42)], 42)
                .unwrap()
                .map(|w| w.id),
            Some(2)
        );
        assert!(unique_window_for_app(vec![window(2, 42), window(3, 42)], 42).is_err());
    }

    #[test]
    fn capture_error_preserves_permission_rejection() {
        assert!(capture_error(Some(CaptureFailure::Permission), "fallback").is::<CapturePermissionDenied>());
        assert!(!capture_error(Some(CaptureFailure::Video), "fallback").is::<CapturePermissionDenied>());
        assert!(!capture_error(None, "fallback").is::<CapturePermissionDenied>());
    }

    #[test]
    fn nv12_strides_and_duplicate_frames() {
        let (frames, mut rx) = watch::channel((Instant::now(), Arc::new(vec![])));
        let (failed, _) = watch::channel(None);
        let mut output = Output {
            probe: None,
            size: (4, 2),
            color: ColorMode::True,
            frames,
            failed,
            verified: Default::default(),
            audio: None,
            scratch: Mutex::new(Vec::new()),
        };
        let y = [16, 17, 18, 19, 0, 0, 20, 21, 22, 23, 0, 0];
        let uv = [110, 150, 120, 140, 0, 0];
        let submit = |ctx: &Output| unsafe { uh_frame(ctx, y.as_ptr(), 6, uv.as_ptr(), 6) };
        submit(&output);
        assert_eq!(
            rx.borrow_and_update().1.as_slice(),
            &[16, 17, 18, 19, 20, 21, 22, 23, 110, 150, 120, 140]
        );
        submit(&output);
        assert!(!rx.has_changed().unwrap());
        output.color = ColorMode::Gray;
        submit(&output);
        assert_eq!(&rx.borrow().1[8..], &[128; 4]);
    }

    #[tokio::test]
    async fn planar_audio_to_opus() -> Result<()> {
        let (_a, _b, client, host) = crate::tests::pair().await?;
        let (frames, _) = watch::channel((Instant::now(), Arc::new(vec![])));
        let (failed, _) = watch::channel(None);
        let output = Output {
            probe: None,
            size: (4, 2),
            color: ColorMode::True,
            frames,
            failed,
            verified: Default::default(),
            audio: Some(Arc::new(Mutex::new(crate::audio::Sender::new(host)?))),
            scratch: Mutex::new(Vec::new()),
        };
        let l = [0.2; 480];
        let r = [0.0; 480];
        unsafe { uh_audio(&output, l.as_ptr(), r.as_ptr(), 480) };
        let packet = timeout(Duration::from_secs(2), client.read_datagram()).await??;
        assert_eq!(&packet[..4], &[0; 4]);
        let mut decoder = opus::Decoder::new(48000, opus::Channels::Stereo)?;
        let mut samples = [0.; 960];
        assert_eq!(
            decoder.decode_float(&packet[4..], &mut samples, false)?,
            480
        );
        assert!(samples.iter().step_by(2).any(|s| s.abs() > 0.01));
        Ok(())
    }
}

#[cfg(test)]
#[path = "virtual_test.rs"]
mod virtual_test;

#[cfg(test)]
#[test]
fn restored_window_accepts_visible_system_clamp_but_rejects_virtual_overlap() {
    let real=[0.,0.,1710.,1112.];let owned=[1710.,0.,630.,1348.];
    let safe=|frame:[f64;4]|unsafe{gd_window_safe_return_rect(&frame,&real,&owned)};
    assert!(safe([0.,38.,1708.,1015.]));
    assert!(safe([140.,38.,1024.,800.]));
    assert!(!safe([1710.,38.,630.,1015.]));
    assert!(!safe([1640.,38.,630.,800.]));
    assert!(!safe([0.,-80.,600.,600.]));
    assert!(!safe([1700.,40.,400.,400.]));
}

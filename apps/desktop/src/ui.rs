use super::*;
mod background_common;
#[cfg(windows)]
mod background_tray;
#[cfg(target_os = "macos")]
#[path = "ui/background_tray_macos.rs"]
mod background_tray;
#[cfg(windows)]
mod ffmpeg_setup;
mod home;
mod session_chrome;
mod session_aspect;
#[cfg(all(test, windows))]
mod session_native_smoke;
#[cfg(all(test, windows))]
mod memory_probe;
#[cfg(target_os = "macos")]
mod mac_glass;
pub mod theme;
use eframe::egui::{self, Color32, Key};
use tools::{Action, Panel};

// Route through egui's native clipboard events so the selected range,
// platform clipboard, undo history and text-field filters are preserved.
pub(crate) fn edit_menu(
    ui: &mut egui::Ui,
    edit: egui::TextEdit<'_>,
    secret: bool,
) -> egui::Response {
    let field = ui.add(edit);
    if field.enabled() {
        field.context_menu(|ui| {
            use egui::ViewportCommand as Cmd;
            if !secret {
                for (label, command) in [("剪切", Cmd::RequestCut), ("复制", Cmd::RequestCopy)]
                {
                    if ui.button(label).clicked() {
                        field.request_focus();
                        ui.ctx().send_viewport_cmd(command);
                        ui.close();
                    }
                }
            }
            if ui.button("粘贴").clicked() {
                field.request_focus();
                ui.ctx().send_viewport_cmd(Cmd::RequestPaste);
                ui.close();
            }
        });
    }
    field
}
// The native compositor handles the drop shadow. One physical-pixel outline
// keeps a light window visible against light content even without composition.
fn paint_window_edge(ctx: &egui::Context) {
    if ctx.input(|i| i.viewport().fullscreen == Some(true) || i.viewport().maximized == Some(true))
    {
        return;
    }
    let color = if ctx.style().visuals.dark_mode {
        Color32::from_rgb(89, 99, 115)
    } else {
        Color32::from_rgb(156, 167, 183)
    };
    ctx.layer_painter(egui::LayerId::new(
        egui::Order::Foreground,
        egui::Id::new("native_window_outline"),
    ))
    .rect_stroke(
        ctx.viewport_rect(),
        0.0,
        egui::Stroke::new(1.0 / ctx.pixels_per_point(), color),
        egui::StrokeKind::Inside,
    );
}

#[cfg(windows)]
fn enable_borderless_shadow(cc: &eframe::CreationContext<'_>) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::{Graphics::Dwm::DwmExtendFrameIntoClientArea, UI::Controls::MARGINS};
    if let Ok(handle) = cc.window_handle()
        && let RawWindowHandle::Win32(handle) = handle.as_raw()
    {
        // Keep the custom header; leave a one-pixel DWM frame at the bottom
        // rather than asking DWM to draw a caption or composite our content.
        let margins = MARGINS {
            cxLeftWidth: 0,
            cxRightWidth: 0,
            cyTopHeight: 0,
            cyBottomHeight: 1,
        };
        // The HWND is live for this CreationContext. Older/non-composited
        // systems may reject this call; the painted outline still works.
        unsafe { DwmExtendFrameIntoClientArea(handle.hwnd.get() as _, &margins) };
    }
}

pub fn show(
    state: Shared,
    tx: mpsc::Sender<Msg>,
    id: String,
    connection: tokio::task::AbortHandle,
) -> Result<()> {
    let start_hidden = autostart::is_autostart() && autostart::supported();
    #[cfg(windows)]
    if background_tray::regular_client() {
        let cycle = std::rc::Rc::new(std::cell::RefCell::new(TrayCycle::default()));
        let mut hidden = start_hidden;
        // A normal login autostart has no visible window to restore. Avoid
        // initializing the GPU at all. The post-update and preview paths still
        // run their existing GUI startup checks before entering the tray.
        if start_hidden && background_common::enabled()
            && !std::env::args().any(|a| a == "--gdesk-update-started" || a == "--preview-device")
            && !service::status().contains("版本较旧")
        {
            match background_tray::wait_lightweight(&state) {
                background_tray::LightAction::Open => hidden = false,
                background_tray::LightAction::Background => hidden = true,
                background_tray::LightAction::Exit => return Ok(()),
                background_tray::LightAction::Unavailable => {
                    return show_window(state, tx, id, connection, false);
                }
            }
        }
        loop {
            cycle.borrow_mut().requested = false;
            show_window_with_lifecycle(state.clone(), tx.clone(), id.clone(),
                connection.clone(), hidden, Some(cycle.clone()))?;
            if !cycle.borrow().requested { return Ok(()); }
            match background_tray::wait_lightweight(&state) {
                background_tray::LightAction::Open => hidden = false,
                background_tray::LightAction::Background => hidden = true,
                background_tray::LightAction::Exit => return Ok(()),
                background_tray::LightAction::Unavailable => {
                    // The tray icon/owner could not be created. Do not leave
                    // the user without a way to reopen the authenticated UI.
                    return show_window(state, tx, id, connection, false);
                }
            }
        }
    }
    show_window(state, tx, id, connection, start_hidden)
}

#[cfg(windows)]
#[derive(Default)]
struct TrayCycle {
    requested: bool,
    size: Option<egui::Vec2>,
    position: Option<egui::Pos2>,
    maximized: bool,
    home: Option<home::Resume>,
}

fn show_window(
    state: Shared,
    tx: mpsc::Sender<Msg>,
    id: String,
    connection: tokio::task::AbortHandle,
    start_hidden: bool,
) -> Result<()> {
    show_window_with_lifecycle(state, tx, id, connection, start_hidden,
        #[cfg(windows)] None)
}

fn show_window_with_lifecycle(
    state: Shared,
    tx: mpsc::Sender<Msg>,
    id: String,
    connection: tokio::task::AbortHandle,
    start_hidden: bool,
    #[cfg(windows)] tray_cycle: Option<std::rc::Rc<std::cell::RefCell<TrayCycle>>>,
) -> Result<()> {
    let icon = image::load_from_memory_with_format(
        include_bytes!("../assets/gdesk-64.png"),
        image::ImageFormat::Png,
    )?
    .into_rgba8();
    let (width, height) = icon.dimensions();
    let icon = Arc::new(egui::IconData {
        rgba: icon.into_raw(),
        width,
        height,
    });
    // All deferred windows share this render thread. Waiting for a closed or
    // occluded DXGI swap-chain can block every other session.
    let mut wgpu_options = eframe::egui_wgpu::WgpuConfiguration {
        present_mode: wgpu::PresentMode::AutoNoVsync,
        desired_maximum_frame_latency: Some(1),
        ..Default::default()
    };
    #[cfg(windows)]
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut wgpu_options.wgpu_setup {
        // The default DX12 allocator reserves 320 MiB for the first two heaps,
        // even if the device-list UI only needs a few MiB. Keep live GPU uploads
        // bounded as well, so a slow or occluded compositor cannot accumulate
        // staging buffers. Never re-enable the blocking DXGI wait.
        #[cfg(test)]
        let mode = memory_probe::mode();
        #[cfg(not(test))]
        let mode = String::new();
        if mode != "baseline" && mode != "poll" {
            let base = setup.device_descriptor.clone();
            setup.device_descriptor = Arc::new(move |adapter| {
                let mut desc = base(adapter);
                desc.memory_hints = wgpu::MemoryHints::MemoryUsage;
                desc
            });
        }
        if mode != "baseline" && mode != "compact" && mode != "poll" {
            wgpu_options.maximum_in_flight_submissions = Some(3);
        }
        setup.instance_descriptor.backend_options.dx12.latency_waitable_object =
            wgpu::wgt::Dx12UseFrameLatencyWaitableObject::DontWait;
    }
    let mut root_viewport = egui::ViewportBuilder::default()
        .with_icon(icon.clone())
        .with_visible(!start_hidden)
        .with_transparent(cfg!(target_os = "macos"))
        .with_fullsize_content_view(cfg!(target_os = "macos"))
        .with_titlebar_shown(!cfg!(target_os = "macos"))
        .with_title_shown(!cfg!(target_os = "macos"))
        .with_decorations(cfg!(target_os = "macos"))
        .with_has_shadow(true)
        .with_inner_size([1020., 700.])
        .with_min_inner_size(HOME_WINDOW_MIN);
    #[cfg(windows)]
    if let Some(cycle) = &tray_cycle {
        let cycle = cycle.borrow();
        if let Some(size) = cycle.size {
            root_viewport = root_viewport.with_inner_size(size);
        }
        if let Some(pos) = cycle.position {
            root_viewport = root_viewport.with_position(pos);
        }
        root_viewport = root_viewport.with_maximized(cycle.maximized);
    }
    let options = eframe::NativeOptions {
        // The interactive Windows regression drives the *real* root + session UI
        // from libtest's isolated worker, without contacting the coordination service.
        #[cfg(all(test, windows))]
        event_loop_builder: Some(Box::new(|builder| {
            use winit::platform::windows::EventLoopBuilderExtWindows;
            builder.with_any_thread(true);
        })),
        vsync: false,
        wgpu_options,
        viewport: root_viewport,
        ..Default::default()
    };
    eframe::run_native(
        APP_NAME,
        options,
        Box::new(move |cc| {
            #[cfg(windows)]
            enable_borderless_shadow(cc);
            #[cfg(target_os = "macos")]
            service::install_reopen_handler();
            #[cfg(target_os = "macos")]
            mac_glass::install(cc);
            let mut fonts = egui::FontDefinitions::default();
            #[cfg(windows)]
            let font = r"C:\Windows\Fonts\msyh.ttc";
            #[cfg(target_os = "macos")]
            let font = "/System/Library/Fonts/STHeiti Light.ttc";
            if let Ok(data) = std::fs::read(font) {
                fonts
                    .font_data
                    .insert("cjk".into(), Arc::new(egui::FontData::from_owned(data)));
                for names in fonts.families.values_mut() {
                    names.push("cjk".into());
                }
                cc.egui_ctx.set_fonts(fonts);
            }
            cc.egui_ctx.set_visuals(egui::Visuals::light());
            cc.egui_ctx.style_mut(|s| {
                s.visuals.override_text_color = None;
                s.visuals.widgets.noninteractive.bg_stroke =
                    egui::Stroke::new(1_f32, Color32::from_rgb(220, 226, 233));
                s.text_styles
                    .insert(egui::TextStyle::Body, egui::FontId::proportional(14.));
                s.text_styles
                    .insert(egui::TextStyle::Button, egui::FontId::proportional(14.));
                s.visuals.widgets.noninteractive.fg_stroke.color = Color32::from_rgb(34, 45, 60);
                for w in [
                    &mut s.visuals.widgets.inactive,
                    &mut s.visuals.widgets.hovered,
                    &mut s.visuals.widgets.active,
                ] {
                    w.corner_radius = egui::CornerRadius::same(if cfg!(windows) { 5 } else { 9 });
                }
                s.visuals.widgets.inactive.weak_bg_fill = Color32::from_rgb(232, 237, 243);
                s.visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(210, 227, 248);
                s.visuals.selection.bg_fill = Color32::from_rgb(187, 218, 255);
                s.spacing.item_spacing = egui::vec2(10., 10.);
                s.spacing.button_padding = egui::vec2(12., 7.);
            });
            #[cfg(not(all(test, windows)))]
            let mut background = background_tray::Background::new(cc, state.clone());
            #[cfg(all(test, windows))]
            let mut background = if memory_probe::active(){background_tray::Background::visual_fixture(cc,state.clone())}else{background_tray::Background::new(cc,state.clone())};
            if start_hidden {
                if background.start_hidden() {
                    // eframe shows the root after presenting its first frame.
                    #[cfg(windows)]
                    cc.egui_ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                } else {
                    cc.egui_ctx
                        .send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    cc.egui_ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
            } else {
                cc.egui_ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
            let app_icon = cc.egui_ctx.load_texture(
                "gdesk-app-icon",
                egui::ColorImage::from_rgba_unmultiplied(
                    [icon.width as usize, icon.height as usize],
                    &icon.rgba,
                ),
                egui::TextureOptions::LINEAR,
            );
            let mut home = home::Home::load();
            #[cfg(windows)]
            if let Some(saved) = tray_cycle.as_ref().and_then(|c| c.borrow().home.clone()) {
                home.restore(saved);
            }
            Ok(Box::new(App {
                app_icon,
                background,
                #[cfg(windows)]
                tray_cycle,
                #[cfg(windows)]
                tray_idle_since: None,
                #[cfg(target_os = "macos")]
                checks: Default::default(),
                unattended_error: None,
                machine: identity::machine_id(URL),
                home,
                #[cfg(windows)]
                service_state: (Instant::now(), service::status()),
                connection,
                #[cfg(windows)]
                notice: None,
                #[cfg(windows)]
                install_source: None,
                #[cfg(windows)]
                service_transfer: false,
                #[cfg(windows)]
                service_pairing_started: None,
                #[cfg(windows)]
                ffmpeg_setup: Default::default(),
                state,
                tx,
                id,
                views: HashMap::new(),
                gpu: cc
                    .wgpu_render_state
                    .clone()
                    .ok_or_else(|| anyhow::anyhow!("无法初始化图形渲染后端 (wgpu)"))?,
                preview: std::env::args()
                    .skip_while(|s| s != "--preview-device")
                    .nth(1),
            }))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}
fn machine_groups(peers: &[Device]) -> Vec<Vec<&Device>> {
    let mut groups: Vec<Vec<&Device>> = Vec::new();
    let mut index = HashMap::new();
    for peer in peers {
        let key = peer.machine.as_ref().unwrap_or(&peer.id);
        let i = *index.entry(key).or_insert_with(|| {
            groups.push(Vec::new());
            groups.len() - 1
        });
        groups[i].push(peer);
    }
    for group in &mut groups {
        group.sort_by_key(|d| (d.role.as_deref() != Some("svc"), !d.online));
    }
    groups
}
#[test]
fn service_is_default_even_when_offline_and_legacy_ids_stay_separate() {
    let device = |role: &str, online| Device {
        id: role.into(),
        name: "pc".into(),
        machine: Some("machine".into()),
        role: Some(role.into()),
        online,
        last_seen: None,
        last_ip: None,
        app_version: None,
        form_factor: None,
        permissions: None, desktop_session: None,
    };
    let mut peers = [device("ui", true), device("svc", true), device("old", true)];
    peers[2].machine = None;
    peers[0].name = "renamed".into();
    let groups = machine_groups(&peers);
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0][0].id, "svc");
    peers[2].name = "Android".into();
    peers[2].role = None;
    assert_eq!(machine_groups(&peers).len(), 2);
    assert!(machine_groups(&peers)[1][0].controller_only());
    peers[1].online = false;
    assert_eq!(machine_groups(&peers)[0][0].id, "svc");
}
struct App {
    app_icon: egui::TextureHandle,
    background: background_tray::Background,
    #[cfg(windows)]
    tray_cycle: Option<std::rc::Rc<std::cell::RefCell<TrayCycle>>>,
    #[cfg(windows)]
    tray_idle_since: Option<Instant>,
    #[cfg(target_os = "macos")]
    checks: service::Checks,
    unattended_error: Option<String>,
    machine: Option<String>,
    home: home::Home,
    #[cfg(windows)]
    service_state: (Instant, String),
    connection: tokio::task::AbortHandle,
    #[cfg(windows)]
    notice: Option<String>,
    #[cfg(windows)]
    install_source: Option<Result<std::path::PathBuf>>,
    #[cfg(windows)]
    service_transfer: bool,
    #[cfg(windows)]
    service_pairing_started: Option<Instant>,
    #[cfg(windows)]
    ffmpeg_setup: ffmpeg_setup::Setup,
    gpu: eframe::egui_wgpu::RenderState,
    preview: Option<String>,
    state: Shared,
    tx: mpsc::Sender<Msg>,
    id: String,
    views: HashMap<String, Arc<Mutex<View>>>,
}
#[derive(Default, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum MousePolicy {
    #[default]
    Auto,
    Desktop,
    Game,
}

#[derive(Default)]
struct GameMouse {
    policy: MousePolicy,
    grabbed: bool,
    total: [u16; 2],
    fraction: [f32; 2],
    gain: Option<f32>,
    notice: Option<Instant>,
}
impl GameMouse {
    fn wants_capture(&self, cursor: video::CursorShape, available: bool, inside: bool) -> bool {
        available
            && (self.grabbed || inside)
            && match self.policy {
                MousePolicy::Game => true,
                MousePolicy::Desktop => false,
                MousePolicy::Auto => cursor == video::CursorShape::Hidden,
            }
    }
    fn accumulate(&mut self, delta: egui::Vec2) {
        for (axis, value) in [delta.x, delta.y].into_iter().enumerate() {
            let scaled = value * self.gain.unwrap_or(1.) + self.fraction[axis];
            let whole = scaled.round();
            self.fraction[axis] = scaled - whole;
            self.total[axis] = self.total[axis].wrapping_add(whole as i32 as u16);
        }
    }
    fn capture(&mut self, ui: &egui::Ui, p: &Panel, seq: &mut u64, on: bool) {
        if on == self.grabbed {
            return;
        }
        self.grabbed = on;
        self.total = [0; 2];
        self.fraction = [0.; 2];
        self.notice = on.then(Instant::now);
        *seq += 1;
        send(
            p,
            Action::PointerMode {
                seq: *seq,
                relative: on,
            },
        );
        let grab = if on {
            if cfg!(target_os = "macos") {
                egui::CursorGrab::Locked
            } else {
                egui::CursorGrab::Confined
            }
        } else {
            egui::CursorGrab::None
        };
        ui.ctx()
            .send_viewport_cmd(egui::ViewportCommand::CursorGrab(grab));
        ui.ctx()
            .send_viewport_cmd(egui::ViewportCommand::CursorVisible(!on));
    }
}

fn window_picker_grid(available: f32) -> (usize, f32, f32) {
    let gap = 12.;
    let columns = (((available + gap) / (220. + gap)).floor() as usize).clamp(1, 6);
    let width = ((available - gap * (columns - 1) as f32) / columns as f32).clamp(1., 310.);
    (columns, width, gap)
}

#[test]
fn window_picker_uses_compact_columns_without_overflow() {
    for (available, expected) in [(375., 1), (480., 2), (840., 3), (1240., 5), (1600., 6)] {
        let (cols, width, gap) = window_picker_grid(available);
        assert_eq!(cols, expected);
        assert!(width <= 310.);
        assert!(cols as f32 * width + (cols - 1) as f32 * gap <= available + 0.01);
    }
}

#[test]
fn window_picker_reserves_space_while_loading_and_accepts_real_click() {
    use protocol::app_window::{AppWindow, DesktopState, Offer, Selection, VERSION};
    for (w,h) in [(850.,347.), (1100.,720.), (420.,330.)] {
        let ctx = egui::Context::default();
        let mut p = Panel { owner_desktop: true, hot_switch: true, remote_desktop_state: Some(DesktopState::Ready), ..Default::default() };
        let mut view = View { picker_open: true, ..Default::default() };
        let mut frame = |p: &mut Panel, events| {
            let mut id = egui::Id::NULL;
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w,h))), events, ..Default::default() };
            let _ = ctx.run(input, |ctx| { egui::CentralPanel::default().show(ctx, |ui| {
                id = ui.id().with("switch-window");
                view.switch_picker(ui, p);
            }); });
            ctx.memory(|m| m.area_rect(id).unwrap())
        };
        for _ in 0..3 { frame(&mut p, vec![]); }
        let loading = frame(&mut p, vec![]);
        p.picker = Some(Offer { single_app: VERSION, async_art: true, art: vec![], windows: (1..=20).map(|id| AppWindow {
            id, pid: 42, title: format!("Window {id}"), width: 1024, height: 768,
        }).collect() });
        for _ in 0..3 { frame(&mut p, vec![]); }
        let ready = frame(&mut p, vec![]);
        assert!(ready.height() >= h.min(520.) - 56., "{w}×{h}: ready {ready:?}, loading {loading:?}");
        assert!((ready.height() - loading.height()).abs() <= 2., "{loading:?} -> {ready:?}");
        assert!(ready.min.y >= -1. && ready.max.y <= h + 1., "{ready:?}");
        let point = ready.min + egui::vec2(50., 110.);
        for pressed in [true, false] {
            frame(&mut p, vec![egui::Event::PointerMoved(point), egui::Event::PointerButton {
                pos: point, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            }]);
        }
        assert_eq!(p.direct_window, Some(Selection { id: 1, pid: 42 }), "real click did not select first card at {w}×{h}");
    }
}

// Run the same picker, window-card interaction, and desktop park used by the
// floating toolbar against a real loopback viewer. Never target user documents.
#[cfg(all(test, target_os = "macos"))]
pub(crate) async fn click_fixture_window(p: &crate::tools::PanelRef, fixture: &str) -> anyhow::Result<(u32, std::time::Instant)> {
    anyhow::ensure!(fixture.starts_with("GDesk-QA-"));
    let ctx = egui::Context::default();
    let mut view = View::default();
    let input = |events| egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(850., 347.))),
        events, ..Default::default()
    };
    let _ = ctx.run(input(vec![]), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| view.open_switch_picker(ui, &mut p.lock().unwrap()));
    });
    tokio::time::timeout(Duration::from_secs(8), async {
        while p.lock().unwrap().picker.is_none() { tokio::time::sleep(Duration::from_millis(8)).await; }
    }).await?;
    let owners: Vec<_> = p.lock().unwrap().picker.as_ref().unwrap().windows.iter()
        .filter(|w| w.title.contains(fixture)).map(|w| w.pid).collect();
    anyhow::ensure!(owners.len() == 1, "expected exactly one test-owned window");
    view.picker_query = fixture.to_owned();
    let area = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(850., 347.));
    let mut point = area.center();
    let mut selected = std::time::Instant::now();
    for phase in 0..6 {
        if phase == 5 { selected = std::time::Instant::now(); }
        let events = if phase < 4 { vec![] } else {
            vec![egui::Event::PointerMoved(point), egui::Event::PointerButton {
                pos: point, button: egui::PointerButton::Primary, pressed: phase == 4, modifiers: egui::Modifiers::NONE }]
        };
        let _ = ctx.run(input(events), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let id = ui.id().with("switch-window");
                view.switch_picker(ui, &mut p.lock().unwrap());
                if let Some(r) = ui.ctx().memory(|m| m.area_rect(id)) { point = r.min + egui::vec2(50.,110.); }
            });
        });
    }
    anyhow::ensure!(!view.picker_open, "click did not choose fixture");
    if !p.lock().unwrap().app_window {
        let _ = ctx.run(input(vec![]), |ctx| view.app_switch_bar(ctx, &mut p.lock().unwrap()));
    }
    Ok((owners[0], selected))
}

fn picker_texture(ctx: &egui::Context, value: &str, preview: bool) -> Option<egui::TextureHandle> {
    let bytes = hex::decode(value).ok()?;
    let reader = image::ImageReader::with_format(std::io::Cursor::new(&bytes), image::ImageFormat::Png);
    let (w,h) = reader.into_dimensions().ok()?;
    let (max_w,max_h) = if preview { (128,80) } else { (64,64) };
    if !(1..=max_w).contains(&w) || !(1..=max_h).contains(&h) { return None; }
    let rgba = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png).ok()?.to_rgba8();
    Some(ctx.load_texture("remote-window-preview", egui::ColorImage::from_rgba_unmultiplied(
        [w as usize,h as usize], rgba.as_raw()), egui::TextureOptions::LINEAR))
}

// Physical modifier order: Shift, Ctrl, Alt/Option, Win/Command.
const MODIFIERS: [u16; 4] = [16, 17, 18, 91];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ClipboardChord {
    key: u16,
    mods: [bool; 4],
}

impl ClipboardChord {
    fn primary(key: u16, mac: bool) -> Self {
        let mut mods = [false; 4];
        mods[if mac { 3 } else { 1 }] = true;
        Self { key, mods }
    }

    fn shift_insert() -> Self {
        Self { key: 45, mods: [true, false, false, false] }
    }

    fn consumed(key: u16, mods: egui::Modifiers, local_mac: bool, alternate: Option<u16>) -> Self {
        if let Some(key @ (45 | 46)) = alternate {
            let physical = if key == 45 && mods.ctrl {
                [false, true, false, false]
            } else {
                [true, false, false, false]
            };
            return Self { key, mods: physical };
        }
        let mut result = Self::primary(key, local_mac);
        result.mods[0] = mods.shift;
        result.mods[1] |= mods.ctrl;
        result.mods[2] = mods.alt;
        result.mods[3] |= mods.mac_cmd;
        result
    }

    fn native_paste(self, host_mac: bool) -> bool {
        self == Self::primary(86, host_mac) || (!host_mac && self == Self::shift_insert())
    }
    fn native_copy(self, host_mac: bool) -> bool {
        self == Self::primary(67, host_mac)
            || (!host_mac && self == Self { key: 45, mods: [false,true,false,false] })
    }
}

fn send_clipboard_chord(p: &Panel, chord: ClipboardChord, held: [bool;4]) {
    for (i,key) in MODIFIERS.into_iter().enumerate() {
        if chord.mods[i] != held[i] { send(p, Action::Key(key, chord.mods[i])); }
    }
    let down = try_send_action(p, Action::Key(chord.key, true));
    let up = try_send_action(p, Action::Key(chord.key, false));
    if chord.native_paste(true) || chord.native_paste(false) {
        crate::trace(if chord.key == 45 { "clipboard-send-shift-insert" }
            else if chord.mods[3] { "clipboard-send-cmd-v" } else { "clipboard-send-ctrl-v" },
            u64::from(down) | (u64::from(up) << 1));
    }
    for (i,key) in MODIFIERS.into_iter().enumerate().rev() {
        if chord.mods[i] != held[i] { send(p, Action::Key(key, held[i])); }
    }
}

#[derive(Default)]
struct PasteGesture {
    attempted: bool,
    recent_command: Option<Instant>,
    recent_shift: Option<Instant>,
}

impl PasteGesture {
    fn observe(&mut self, mods: egui::Modifiers, now: Instant) {
        if mods.command { self.recent_command = Some(now); }
        if mods.shift { self.recent_shift = Some(now); }
    }

    // Winit consumes clipboard shortcut key-down even when it cannot read a
    // text payload, but still delivers key-up. A normally routed V/Insert
    // always has a held entry, and must never become a paste on release.
    fn key(&mut self, key: Key, pressed: bool, repeat: bool, mods: egui::Modifiers,
           held: bool, now: Instant) -> Option<bool> {
        self.observe(mods, now);
        if held { return None; }
        let recent = |at: Option<Instant>| at.is_some_and(|at| now.saturating_duration_since(at) < Duration::from_millis(350));
        let is_shortcut = match key {
            Key::V => mods.command || (!pressed && recent(self.recent_command)),
            Key::Insert if cfg!(windows) => mods.shift || (!pressed && recent(self.recent_shift)),
            Key::Paste => true,
            _ => return None,
        };
        if pressed {
            if !is_shortcut { return None; }
            let paste = !repeat && !self.attempted;
            self.attempted = true;
            Some(paste)
        } else if is_shortcut || self.attempted {
            let paste = is_shortcut && !self.attempted;
            self.attempted = false;
            self.recent_command = None;
            self.recent_shift = None;
            Some(paste)
        } else {
            None
        }
    }
}

fn queue_remote_paste(p: &mut Panel, seq: u32) {
    // A background offer for this exact sequence is already on its way.
    // Wait for its acknowledgement rather than sending the clipboard twice.
    if p.clip_bulk_busy && p.clip_copy.mirrored == Some(seq) {
        p.paste_wait = Some(seq);
        return;
    }
    if p.clip_copy.active.is_some() || p.clip_copy.mirrored.is_some() {
        clipboard::cancel_bulk(p);
    }
    if p.clip_request.is_none() && !p.clip_bulk_busy && p.paste_wait != Some(seq) {
        p.paste_wait = Some(seq);
        let request = clipboard::Request::Paste(seq);
        if !clipboard::queue_bulk(p, request) {
            p.clip_request = Some(request);
        }
        p.clip_status = "正在发送，写入成功后粘贴…".into();
    } else if p.paste_wait != Some(seq) {
        p.clip_copy.notice = Some(("剪贴板正在传输其他内容，请稍后再粘贴".into(), Instant::now()));
    }
}

#[derive(Default)]
struct View {
    finger: Option<gestures::Finger>,
    scroll: gestures::Scroll,
    paste_gesture: PasteGesture,
    paste_route_state: Option<u64>,
    deferred_chord: Option<(u32, ClipboardChord)>,
    explicit_paste: bool,
    ctrl_paste_down: bool,
    audio: bool,
    initialized: bool,
    lock_initialized: bool,
    privacy_initialized: bool,
    focus_after_restore: Option<RestoreFocus>,
    ports_hidden: bool,
    viewport_candidate: Option<([u32; 3], Instant)>,
    fitted_window: bool,
    content_aspect: session_aspect::AspectLock,
    app_window_choice_sent: bool,
    picker_textures: HashMap<(u64, u32, bool), Option<egui::TextureHandle>>,
    app_window_title_set: Option<String>,
    picker_open: bool,
    picker_query: String,
    recent_windows: Vec<protocol::app_window::Selection>,
    app_viewport_sent: Option<protocol::app_window::Viewport>,
    app_size_candidate: Option<(protocol::app_window::Viewport, Instant)>,
    app_composing: bool,
    app_switch_bar_active: bool,
    show_stats: bool,
    settings_panel: Option<SessionPanel>,
    settings_anchor: Option<egui::Rect>,
    visible_tools: Vec<u8>,
    quality_draft: Option<video::Settings>,
    monitor_expanded: Option<u32>,
    monitor_manual: std::collections::HashSet<u32>,
    hidden: bool,
    toolbar_until: f64,
    toolbar_initialized: bool,
    toolbar_pointer_down: bool,
    visible_toolbar_rect: Option<egui::Rect>,
    window_press: Option<WindowControl>,
    framed_window: bool,
    minimize_after_fullscreen: bool,
    frame_owns_pointer: bool,
    disconnect: bool,
    confirm_assist_end: bool,
    remote_zoom: bool,
    pinch: f32,
    local_arrow: bool,
    game: GameMouse,
    sample: Option<(Instant, u64)>,
    surface: crate::renderer::Surface,
    files_ui: crate::files_ui::FilesView,
    terminal_ui: crate::terminal_ui::TerminalView,
    port_ui: crate::port_forward_ui::PortForwardView,
    modifiers: [bool; 4],
    focused: bool,
    buttons: [bool; 5],
    view_only: bool,
    was_full: bool,
    #[cfg(windows)]
    routing: shortcuts::Routing,
    prefs: shortcuts::Preferences,
    blocked_modifiers: [bool; 4],
    held: std::collections::HashSet<u16>,
    // Keep the down-event VK associated with its physical key until key-up.
    // Shift can be released before a punctuation key, changing its logical name.
    held_physical: HashMap<Key, u16>,
    #[cfg(windows)]
    hook_failed: bool,
    seq: u64,
}
const TOOLBAR_LINGER: f64 = 1.6;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum SessionPanel { Layout, Quality, Monitors, More, Clipboard, Audio, Input, Protection, Diagnostics }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WindowControl {
    Minimize,
    Maximize,
    Close,
}

fn control_rect(row: egui::Rect, control: WindowControl, framed: bool) -> egui::Rect {
    let (width, offset) = if framed {
        (65., 0.)
    } else {
        (32., match control {
            WindowControl::Close => 0.,
            WindowControl::Maximize => 36.,
            WindowControl::Minimize => 72.,
        })
    };
    egui::Rect::from_min_size(
        egui::pos2(row.right() - offset - width, row.top()),
        egui::vec2(width, 30.),
    )
}
#[derive(Clone,Copy,Default)]
struct ToolbarFrame {
    full: bool, was_open: bool, released: bool, exited: bool,
    hotkey: bool, toggle: bool, over_button: bool,
}

fn toolbar_deadline(until: f64, now: f64, keep_open: bool) -> f64 {
    if keep_open { now + TOOLBAR_LINGER } else { until }
}

fn toolbar_visible(now: f64, until: f64, hidden: bool, suppressed: bool) -> bool {
    !hidden && !suppressed && now < until
}

pub(super) fn layout_cards(ui:&mut egui::Ui,layout:&mut u8) {
        ui.horizontal_wrapped(|ui|{
            let available=ui.available_width();let gap=ui.spacing().item_spacing.x;
            let cols=(((available+gap)/(75.+gap)).floor() as usize).clamp(1,3);
            let width=((available-gap*(cols-1) as f32)/cols as f32).max(1.);
            for (id,title,tip) in [(0,"1:1","按原始像素显示"),(1,"适应窗口","保持比例完整显示"),(2,"适应内容","窗口随内容比例缩放")]{
                let (r,response)=ui.allocate_exact_size(egui::vec2(width,78.),egui::Sense::click());
                ui.painter().rect_filled(r,8.,if ui.visuals().dark_mode {if *layout==id {Color32::from_rgb(42,78,108)}else{Color32::from_rgb(43,55,70)}}else if *layout==id {Color32::from_rgb(213,233,255)}else{Color32::from_rgb(240,244,249)});
                let screen=egui::Rect::from_center_size(r.center_top()+egui::vec2(0.,25.),egui::vec2(51.,34.));
                ui.painter().rect_stroke(screen,3.,egui::Stroke::new(1_f32,Color32::from_rgb(155,182,210)),egui::StrokeKind::Inside);
                let content=match id {0=>egui::Rect::from_min_size(screen.min+egui::vec2(2.,2.),egui::vec2(30.,20.)),1=>egui::Rect::from_center_size(screen.center(),egui::vec2(47.,22.)),_=>screen.shrink(3.)};
                ui.painter().rect_filled(content,2.,Color32::from_rgb(103,161,215));
                ui.painter().text(r.center_bottom()-egui::vec2(0.,15.),egui::Align2::CENTER_CENTER,title,egui::FontId::proportional(13.),ui.visuals().text_color());
                response.widget_info(||egui::WidgetInfo::selected(egui::WidgetType::RadioButton,true,*layout==id,title));
                if response.on_hover_text(tip).clicked(){*layout=id;}
            }
        });
}

fn compact_toolbar(width: f32) -> bool {
    width < 396.
}

#[derive(Clone, Copy)]
enum ToolbarIcon {
    Layout, Keyboard, Privacy, Info, Refresh, Settings,
    Windows,
    Display,
    Quality,
    Sound(bool),
    Clipboard,
    Fullscreen(bool),
    More,
}

fn toolbar_icon(
    ui: &mut egui::Ui, icon: ToolbarIcon, label: &str, active: bool,
) -> egui::Response {
    let response = ui.add_sized(
        [32., 28.],
        egui::Button::new("").selected(active),
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, response.enabled(), label));
    paint_toolbar_icon(ui.painter(), response.rect.center(), icon, ui.style().interact(&response).text_color());
    response.on_hover_text(label)
}

fn paint_toolbar_icon(draw: &egui::Painter, pos: egui::Pos2, icon: ToolbarIcon, color: Color32) {
    let pt = |x, y| pos + egui::vec2(x, y);
    let stroke = egui::Stroke::new(1.4_f32, color);
    let line = |a, b| { draw.line_segment([a, b], stroke); };
    match icon {
        ToolbarIcon::Layout => {
            draw.rect_stroke(egui::Rect::from_min_max(pt(-8.,-6.),pt(8.,6.)),2.,stroke,egui::StrokeKind::Inside);
            line(pt(-2.,-6.),pt(-2.,6.)); line(pt(-8.,-1.),pt(-2.,-1.));
        }
        ToolbarIcon::Keyboard => {
            draw.rect_stroke(egui::Rect::from_min_max(pt(-8.,-5.),pt(8.,5.)),2.,stroke,egui::StrokeKind::Inside);
            for x in [-5.,-2.,1.,4.] {for y in [-2.,1.] {draw.circle_filled(pt(x,y),0.65,color);}}
            line(pt(-3.,3.),pt(4.,3.));
        }
        ToolbarIcon::Privacy => {
            draw.rect_stroke(egui::Rect::from_min_max(pt(-5.,-1.),pt(5.,7.)),2.,stroke,egui::StrokeKind::Inside);
            draw.add(egui::Shape::line(vec![pt(-3.,-1.),pt(-3.,-5.),pt(0.,-7.),pt(3.,-5.),pt(3.,-1.)],stroke));
            draw.circle_filled(pt(0.,3.),1.,color);
        }
        ToolbarIcon::Info => {
            draw.circle_stroke(pos,7.,stroke); draw.circle_filled(pt(0.,-3.),0.9,color);line(pt(0.,0.),pt(0.,4.));
        }
        ToolbarIcon::Refresh => {
            draw.add(egui::Shape::line(vec![pt(-6.,0.),pt(-5.,-5.),pt(0.,-7.),pt(5.,-5.),pt(7.,0.)],stroke));
            line(pt(7.,0.),pt(3.,-1.));line(pt(7.,0.),pt(8.,-4.));
            draw.add(egui::Shape::line(vec![pt(6.,2.),pt(3.,6.),pt(-3.,6.),pt(-6.,2.)],stroke));
        }
        ToolbarIcon::Settings => {
            for (y,x) in [(-5.,-3.),(0.,4.),(5.,-1.)] {line(pt(-8.,y),pt(8.,y));draw.circle_filled(pt(x,y),2.,color);}
        }
        ToolbarIcon::Sound(on) => {
            draw.add(egui::Shape::closed_line(
                vec![pt(-8.,-2.),pt(-5.,-2.),pt(-1.,-6.),pt(-1.,6.),pt(-5.,2.),pt(-8.,2.)], stroke));
            if on {
                draw.add(egui::Shape::line(vec![pt(2.,-4.),pt(5.,-2.),pt(5.,2.),pt(2.,4.)],stroke));
            } else {
                line(pt(2.,-2.5),pt(7.,2.5));
                line(pt(2.,2.5),pt(7.,-2.5));
            }
        }
        ToolbarIcon::Windows => {
            draw.rect_stroke(egui::Rect::from_min_max(pt(-8.,-3.),pt(4.,7.)), 2., stroke, egui::StrokeKind::Inside);
            draw.add(egui::Shape::line(vec![pt(-4.,-5.),pt(-4.,-7.),pt(8.,-7.),pt(8.,3.),pt(6.,3.)],stroke));
        }
        ToolbarIcon::Quality => {
            draw.rect_stroke(egui::Rect::from_min_max(pt(-8.,-6.),pt(8.,6.)), 2., stroke, egui::StrokeKind::Inside);
            line(pt(-6.,4.),pt(-2.,0.)); line(pt(-2.,0.),pt(1.,3.)); line(pt(1.,3.),pt(5.,-2.)); line(pt(5.,-2.),pt(7.,0.));
            draw.circle_filled(pt(-3.,-3.),1.3,stroke.color);
        }
        ToolbarIcon::Display => {
            draw.rect_stroke(egui::Rect::from_min_max(pt(-8.,-6.),pt(8.,4.)), 1.5, stroke, egui::StrokeKind::Inside);
            line(pt(0.,4.),pt(0.,7.));
            line(pt(-4.,7.),pt(4.,7.));
        }
        ToolbarIcon::Clipboard => {
            draw.rect_stroke(egui::Rect::from_min_max(pt(-5.5,-6.),pt(5.5,7.)), 2., stroke, egui::StrokeKind::Inside);
            line(pt(-2.5,-7.),pt(2.5,-7.));
            line(pt(-2.5,-1.),pt(2.5,-1.));
            line(pt(-2.5,2.),pt(2.5,2.));

        }
        ToolbarIcon::More => {
            for x in [-6., 0., 6.] {
                draw.circle_filled(pt(x, 0.), 1.5, stroke.color);
            }
        }
        ToolbarIcon::Fullscreen(full) => {
            for x in [-1.,1.] {
                for y in [-1.,1.] {
                    let (corner, end) = if full { (3.,7.) } else { (7.,3.) };
                    line(pt(x*corner,y*corner),pt(x*end,y*corner));
                    line(pt(x*corner,y*corner),pt(x*corner,y*end));
                }
            }
        }
    }
}

fn tool_tile(ui:&mut egui::Ui, icon:ToolbarIcon, title:&str, detail:&str, active:bool, width:f32,height:f32)->egui::Response {
    let (r,response)=ui.allocate_exact_size(egui::vec2(width,height),egui::Sense::click());
    let selected=active || response.hovered() || response.has_focus();
    let fill=if selected {Color32::from_rgb(47,78,105)} else {Color32::from_rgb(43,55,70)};
    ui.painter().rect_filled(r,9.,fill);
    let compact=height<64.;
    let painter=ui.painter().with_clip_rect(r);
    if compact{
        let origin=r.left_center()+egui::vec2(15.,0.);
        paint_toolbar_icon(&painter,origin,icon,Color32::from_rgb(181,213,245));
        let label=painter.layout(title.into(),egui::FontId::proportional(12.),Color32::from_rgb(239,245,252),(width-32.).max(1.));
        painter.galley(egui::pos2(origin.x+14.,r.center().y-label.size().y/2.),label,Color32::WHITE);
    }else{
        paint_toolbar_icon(&painter,r.center_top()+egui::vec2(0.,15.),icon,Color32::from_rgb(181,213,245));
        let label=painter.layout_no_wrap(title.into(),egui::FontId::proportional(13.),Color32::from_rgb(239,245,252));
        painter.galley(egui::pos2(r.center().x-label.size().x/2.,r.top()+28.),label,Color32::WHITE);
        if !detail.is_empty() {
            painter.text(egui::pos2(r.center().x,r.top()+52.),egui::Align2::CENTER_CENTER,detail,egui::FontId::proportional(11.),Color32::from_rgb(174,192,211));
        }
    }
    response.widget_info(||egui::WidgetInfo::labeled(egui::WidgetType::Button,true,title));
    if compact && !detail.is_empty(){response.on_hover_text(format!("{title} · {detail}"))}else{response}
}

#[test]
fn desktop_toolbar_compacts_before_crowding() {
    assert!(compact_toolbar(360.));
    assert!(compact_toolbar(395.));
    assert!(!compact_toolbar(396.));
}

#[test]
fn desktop_toolbar_auto_hides_unless_revealed_or_in_use() {
    assert!(toolbar_visible(0., 2.5, false, false));
    assert!(!toolbar_visible(2.5, 2.5, false, false));
    let revealed = toolbar_deadline(2.5, 5., true);
    assert!(toolbar_visible(5., revealed, false, false));
    let hovered = toolbar_deadline(revealed, 6., true);
    assert!(toolbar_visible(7., hovered, false, false));
    let idle = toolbar_deadline(hovered, 7.7, false);
    assert!(!toolbar_visible(7.7, idle, false, false));
    assert!(!toolbar_visible(6., hovered, true, false));
    assert!(!toolbar_visible(6., hovered, false, true));
}

#[test]
fn desktop_toolbar_floats_without_moving_picture_or_wrapping_disconnect() {
    for (width, full) in [(360., false), (516., false), (900., true)] {
        let ctx = egui::Context::default();
        #[cfg(windows)]
        let font = r"C:\Windows\Fonts\msyh.ttc";
        #[cfg(target_os = "macos")]
        let font = "/System/Library/Fonts/STHeiti Light.ttc";
        #[cfg(not(any(windows, target_os = "macos")))]
        let font = "";
        if let Ok(data) = std::fs::read(font) {
            let mut fonts = egui::FontDefinitions::default();
            fonts.font_data.insert("test-cjk".into(), egui::FontData::from_owned(data).into());
            for names in fonts.families.values_mut() { names.push("test-cjk".into()); }
            ctx.set_fonts(fonts);
        }
        let mut view = View::default();
        let mut panel = Panel { owner_desktop: true, privacy_screen_active: true, ..Default::default() };
        for pass in 0..3 {
            let _ = ctx.run(egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 300.))),
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let before = ui.cursor();
                    if pass != 0 {
                        let overlay = view.floating_toolbar(ui, &mut panel, "特别长的一台远程电脑名", full, true);
                        let stop = overlay.inner;
                        if pass == 2 {
                            assert!(stop.right() <= width, "disconnect clipped at {width}: {stop:?}");
                            assert!(stop.bottom() <= overlay.response.rect.top() + 55.,
                                "disconnect wrapped at {width}: {stop:?}");
                        }
                    }
                    assert_eq!(ui.cursor(), before, "floating toolbar reserved picture space");
                });
            });
        }
    }
}

#[test]
fn floating_window_actions_and_native_chrome_are_consistent() {
    use egui::{ViewportCommand as Cmd, ViewportId};
    use WindowControl::*;
    for (framed, full, max) in [(true,false,false), (false,false,false), (false,false,true), (false,true,false)] {
        let ctx = egui::Context::default();
        let mut view = View { framed_window: framed, ..Default::default() };
        let mut p = Panel { owner_desktop: true, ..Default::default() };
        let mut frame = |view: &mut View, ev: Vec<egui::Event>, fullscreen: bool| {
            let mut input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(360.,300.))),
                events: ev,
                ..Default::default()
            };
            let v = input.viewports.get_mut(&ViewportId::ROOT).unwrap();
            v.fullscreen = Some(fullscreen);
            v.maximized = Some(max);
            ctx.run(input, |ctx| {
                egui::CentralPanel::default().frame(egui::Frame::NONE).show(ctx, |ui| {
                    view.session_toolbar(ui,&mut p,"Long name window");
                });
            }).viewport_output[&ViewportId::ROOT].commands.clone()
        };
        for _ in 0..4 { frame(&mut view,vec![],full); }
        let controls: Vec<(WindowControl, egui::Rect)> = ctx.data(|d| d.get_temp(egui::Id::new(("qa-window-controls",ViewportId::ROOT)))).unwrap();
        assert_eq!(controls.len(), if framed { 1 } else { 3 });
        assert!(controls.iter().all(|(_,r)| r.is_positive() && r.left()>=0. && r.right()<=360.));
        assert!(controls.windows(2).all(|two| !two[0].1.intersects(two[1].1)));
        for (c,r) in controls {
            let pos=r.center();
            let event = |pressed| egui::Event::PointerButton{pos,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE};
            frame(&mut view,vec![egui::Event::PointerMoved(pos),event(true)],full);
            let cmds=frame(&mut view,vec![egui::Event::PointerGone,egui::Event::PointerMoved(pos),event(false)],full);
            match c {
                Close => {assert!(view.disconnect);view.disconnect=false;}
                Minimize if full => {
                    assert!(cmds.contains(&Cmd::Fullscreen(false)));
                    assert!(view.minimize_after_fullscreen);
                    assert!(frame(&mut view,vec![],false).contains(&Cmd::Minimized(true)));
                    assert!(!view.minimize_after_fullscreen);
                }
                Minimize => assert!(cmds.contains(&Cmd::Minimized(true))),
                Maximize if full => assert!(cmds.contains(&Cmd::Fullscreen(false))),
                Maximize => assert!(cmds.contains(&Cmd::Maximized(!max))),
            }
        }
    }
}

#[test]
fn real_egui_disconnect_survives_relayout_and_reveal_without_clicking_through() {
    for (width, full, app, pending) in [
        (360., false, true, false),
        (640., false, false, true),
        (910., true, false, false),
    ] {
        let ctx = egui::Context::default();
        let mut panel = Panel {
            owner_desktop: true,
            app_window: app,
            switching: pending,
            ..Default::default()
        };
        let mut view = View::default();
        let mut t = 0.;
        let mut frame = |view: &mut View, p: &mut Panel, ev: Vec<egui::Event>| {
            t += 0.02;
            let mut raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 420.),
                )),
                time: Some(t),
                events: ev,
                ..Default::default()
            };
            raw.viewports
                .get_mut(&egui::ViewportId::ROOT)
                .unwrap()
                .fullscreen = Some(full);
            let _ = ctx.run(raw, |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ctx, |ui| {
                        view.session_toolbar(ui, p, "QA 窗口");
                    });
            });
        };
        for _ in 0..3 {
            frame(&mut view, &mut panel, vec![]);
        }
        let id = egui::Id::new(("qa-stop", egui::ViewportId::ROOT));
        let pos = ctx
            .data(|d| d.get_temp::<egui::Rect>(id))
            .expect("visible stop")
            .center();
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let outside = egui::pos2(pos.x, 200.);
        frame(
            &mut view,
            &mut panel,
            vec![egui::Event::PointerMoved(outside), button(outside, true)],
        );
        frame(
            &mut view,
            &mut panel,
            vec![egui::Event::PointerMoved(pos), button(pos, false)],
        );
        assert!(!view.disconnect, "drag from video ended over stop");
        for i in 0..32 {
            // Simulate a lost OS button-up and an expired toolbar, then reveal.
            view.buttons[0] = true;
            view.toolbar_until = 0.;
            frame(
                &mut view,
                &mut panel,
                vec![egui::Event::PointerMoved(egui::pos2(pos.x, 4.))],
            );
            assert!(!view.remote_dragging());
            frame(
                &mut view,
                &mut panel,
                vec![egui::Event::PointerMoved(pos), button(pos, true)],
            );
            panel.privacy_screen_active = i % 2 == 0;
            panel.hot_switch = i % 3 != 0;
            frame(&mut view, &mut panel, vec![button(pos, false)]);
            assert!(
                view.disconnect,
                "missed local stop at {width}, iteration {i}"
            );
            view.disconnect = false;
        }
        frame(&mut view,&mut panel,vec![egui::Event::PointerMoved(pos),button(pos,true)]);
        frame(&mut view,&mut panel,vec![egui::Event::WindowFocused(false),egui::Event::PointerGone]);
        frame(&mut view,&mut panel,vec![egui::Event::WindowFocused(true),egui::Event::PointerMoved(pos),button(pos,false)]);
        assert!(!view.disconnect,"refocus did not own this press");
        view.hidden = true;
        frame(
            &mut view,
            &mut panel,
            vec![egui::Event::Key {
                key: Key::F12,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::ALT | egui::Modifiers::CTRL,
            }],
        );
        assert!(view.disconnect, "local emergency exit while toolbar hidden");
    }
}

fn send(p: &Panel, a: Action) {
    let _ = try_send_action(p, a);
}

fn try_send_action(p: &Panel, a: Action) -> bool {
    let a = if p.app_focus_recovery
        && matches!(a, Action::Move(_) | Action::Button(..) | Action::Wheel(..) |
            Action::Scroll(..) | Action::Key(..) | Action::AppText(_) | Action::Release)
    {
        let Some(epoch) = p.app_presented_epoch else { return false; };
        if p.video.blocked && !matches!(a, Action::Release) { return false; }
        Action::AppScoped { epoch, action: Box::new(a) }
    } else { a };
    if let Some(tx) = &p.controls {
        tx.send(a).is_ok()
    } else if let Some(tx) = &p.tx {
        tx.try_send(a).is_ok()
    } else {
        false
    }
}
struct RestoreFocus {
    since: Instant,
    attempts: u8,
}

#[derive(Debug, PartialEq, Eq)]
enum FocusStep {
    Finish,
    Wait,
    Request,
}

impl RestoreFocus {
    fn next(&mut self, minimized: bool, focused: bool) -> FocusStep {
        if focused || self.since.elapsed() > Duration::from_secs(1) || self.attempts == 2 {
            return FocusStep::Finish;
        }
        if minimized {
            return FocusStep::Wait;
        }
        self.attempts += 1;
        FocusStep::Request
    }
}

#[test]
fn restored_viewport_waits_for_unminimize_and_retries_focus_once() {
    let mut focus = RestoreFocus {
        since: Instant::now(),
        attempts: 0,
    };
    assert_eq!(focus.next(true, false), FocusStep::Wait);
    assert_eq!(focus.next(false, false), FocusStep::Request);
    assert_eq!(focus.next(false, false), FocusStep::Request);
    assert_eq!(focus.next(false, false), FocusStep::Finish);
    assert_eq!(focus.next(false, true), FocusStep::Finish);
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, _: &egui::Context, input: &mut egui::RawInput) {
        // A child can request close while only its parent is repainting.
        for sid in self.views.keys() {
            let id = egui::ViewportId::from_hash_of(sid);
            if input
                .viewports
                .get(&id)
                .is_some_and(|v| v.close_requested())
            {
                if !assistance_view(&self.state,sid) {
                    close_inactive_session(&self.state, sid);
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    fn clear_color(&self, _: &egui::Visuals) -> [f32; 4] { [0.; 4] }

    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        #[cfg(all(test, windows))]
        {
            if memory_probe::mode() == "poll" {let _=self.gpu.device.poll(wgpu::PollType::Poll);}
            memory_probe::observe(&self.gpu,ctx,&self.views);
        }
        recover_window(ctx, HOME_WINDOW_MIN, [1020., 700.]);
        #[cfg(windows)]
        if let Some(cycle) = &self.tray_cycle {
            let mut c = cycle.borrow_mut();
            if c.requested {
                // Only close the GUI. main() still owns the authenticated
                // coordination task, instance lock, and preferences writer.
                return;
            }
            if !self.background.hidden_in_tray() {
                ctx.input(|i| {
                    let v = i.viewport();
                    if v.minimized != Some(true) {
                        c.maximized = v.maximized.unwrap_or(false);
                        if !c.maximized {
                            c.size = v.inner_rect.map(|r| r.size()).filter(|s| s.x > 0. && s.y > 0.).or(c.size);
                            c.position = v.outer_rect.map(|r| r.min).or(c.position);
                        }
                    }
                });
            }
        }
        if ctx.input(|i| i.viewport().close_requested()) {
            let restarting = self.state.lock().unwrap().updates.restart;
            if !restarting && self.background.keep_on_close() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                // Continue this frame: deferred session windows must remain registered
                // while just the device-list window is hidden.
            } else {
                self.connection.abort();
                return;
            }
        }
        #[cfg(target_os = "macos")]
        if !updates::is_update_handoff() {service::update_screen_check(ctx, false);}
        #[cfg(target_os = "macos")]
        {
            let m=self.state.lock().unwrap();
            if m.online && m.account_ready && !m.revoked {updates::mark_online();}
        }
        let _just_updated = updates::started();
        #[cfg(target_os = "macos")]
        if _just_updated || updates::take_committed_relaunch() {
            // The second launch is a normal macOS app launch, not a direct
            // executable spawn. Notify any controller that reconnected during
            // the temporary keychain handoff to wait for this planned restart.
            let state = self.state.clone();
            let ctx = ctx.clone();
            updates::relaunch_legacy_update(move || {
                updates::announce_restart(&state);
                std::thread::sleep(Duration::from_millis(300));
                state.lock().unwrap().updates.restart = true;
                ctx.request_repaint();
            });
        }
        #[cfg(windows)]
        if _just_updated || (ctx.cumulative_frame_nr() == 0 && self.service_state.1.contains("版本待更新")) {
            service::start_automatic_update(ctx, self.state.clone());
        }
        if self.state.lock().unwrap().updates.restart {
            self.connection.abort();
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        // Workers can add an incoming session without posting a window event.
        // Keep the state check, but skip the device list and service polling.
        #[cfg(windows)]
        let in_tray = ctx.cumulative_frame_nr() > 0 && self.background.hidden_in_tray();
        #[cfg(not(windows))]
        let in_tray = false;
        #[cfg(windows)]
        if in_tray && self.views.is_empty() && self.preview.is_none() {
            let idle = self.state.try_lock().is_ok_and(|m| background_tray::idle_model(&m));
            if idle {
                self.controller_notice(ctx, None);
                let can_sleep = self.tray_cycle.is_some() && !self.background.menu_open()
                    && self.home.idle_for_tray()
                    && self.notice.is_none() && self.install_source.is_none()
                    && !self.service_transfer && self.service_pairing_started.is_none()
                    && !self.ffmpeg_setup.busy() && !service::maintenance_busy();
                if can_sleep {
                    let since = *self.tray_idle_since.get_or_insert_with(Instant::now);
                    // Debounce quick reopen/close cycles and let the last
                    // session's swap chains and callbacks finish first.
                    if since.elapsed() >= Duration::from_secs(5) {
                        if let Some(cycle) = &self.tray_cycle {
                            let mut c = cycle.borrow_mut();
                            c.home = Some(self.home.resume());
                            c.requested = true;
                        }
                        self.background.begin_sleep();
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        return;
                    }
                } else { self.tray_idle_since = None; }
                ctx.request_repaint_after(Duration::from_millis(500));
                return;
            }
        }
        #[cfg(windows)]
        { self.tray_idle_since = None; }
        let (online, peers, sessions, session_peers, panels, revoked) = {
            let m = self.state.lock().unwrap();
            (
                m.online,
                m.peers.clone(),
                m.sessions.clone(),
                m.session_peers.clone(),
                m.panels.clone(),
                m.revoked,
            )
        };
        #[cfg(windows)]
        if revoked {
            self.notice = None;
        }
        #[cfg(windows)]
        if !in_tray && self.ffmpeg_setup.tick(ctx, !revoked && self.notice.is_none() && self.preview.is_none()) {
            self.install_source = None;
            self.home.invalidate_ffmpeg_cache();
        }
        #[cfg(windows)]
        if !in_tray && let Some(message) = self.notice.clone() {
            egui::Modal::new("service_offer".into()).show(ctx, |ui| {
                ui.set_width(390.);
                ui.heading("Windows 后台服务");
                ui.add_space(6.);
                ui.label(message);
                ui.weak("• 安装后可在锁屏和登录界面被控，支持同账号无人值守\n• 仅控制其他电脑可跳过；安装需要管理员权限");
                ui.add_space(4.);
                let source = self.install_source.get_or_insert_with(service::find_ffmpeg);
                match source {
                    Ok(path) => ui.weak(format!("FFmpeg：{}", path.display())),
                    Err(e) => {
                        let response = ui.label(format!("{e}（也可安装时手动选择）"));
                        self.ffmpeg_setup.controls(ui);
                        response
                    }
                };
                ui.add_space(8.);
                ui.horizontal(|ui| {
                    if ui.button("暂不安装").clicked() {
                        self.notice = None;
                        self.install_source = None;
                    }
                    let logged_in=online && self.state.lock().unwrap().user.is_some();
                    if !logged_in {ui.label("请先登录后安装服务");}
                    let transfer = self.service_transfer;
                    let allowed = logged_in && (!transfer
                        || crate::virtual_driver::maintenance_available(!sessions.is_empty()));
                    let button = if transfer { "确认解绑并切换" } else { "安装或更新服务" };
                    if ui.add_enabled(allowed, egui::Button::new(button)).clicked() {
                        self.notice = None;
                        let ticket = token();
                        let message = if transfer { Msg::PairServiceTransfer(ticket.clone()) }
                            else { Msg::PairService(ticket.clone()) };
                        self.state.lock().unwrap().auth_error.clear();
                        if self.tx.try_send(message).is_err() {
                            self.notice = Some("连接不可用，请重试".into());
                        } else if let Err(e) = service::request_install(self.install_source.take().unwrap(), &ticket, transfer) {
                            self.notice = Some(e.to_string());
                        } else {
                            self.service_transfer = false;
                            self.service_pairing_started = Some(Instant::now());
                        }
                    }
                });
            });
        }
        if !admin::elevated()
            && let Some(id) = &self.preview
            && online
            && peers.iter().any(|p| p.online && &p.id == id)
        {
            self.connect(ctx, id, Kind::Desktop, vec![]);
            self.preview = None;
        }
        ctx.request_repaint_after(Duration::from_millis(
            if !sessions.is_empty() || !panels.is_empty() || self.home.needs_fast_repaint() {
                250
            } else {
                500
            },
        ));
        #[cfg(target_os = "macos")]
        let home_style = mac_glass::enter(ctx);
        #[cfg(target_os = "macos")]
        self.checks.show(ctx);
        let running_ports: std::collections::HashSet<_> = panels
            .iter()
            .filter(|(_, panel)| has_running_ports(&panel.lock().unwrap()))
            .map(|(sid, _)| sid.clone())
            .collect();
        self.home(ctx, &peers, &sessions, &session_peers, online, revoked, &running_ports, in_tray);
        #[cfg(target_os = "macos")]
        drop(home_style);
        #[cfg(not(target_os = "macos"))]
        paint_window_edge(ctx);
        self.views.retain(|k, view| {
            if panels.contains_key(k) {
                return true;
            }
            let view = view.lock().unwrap();
            #[cfg(windows)]
            view.routing.disable();
            if view.game.grabbed {
                let id = egui::ViewportId::from_hash_of(k);
                ctx.send_viewport_cmd_to(
                    id,
                    egui::ViewportCommand::CursorGrab(egui::CursorGrab::None),
                );
                ctx.send_viewport_cmd_to(id, egui::ViewportCommand::CursorVisible(true));
            }
            false
        });
        let framed_windows = self.state.lock().unwrap().preferences.framed_remote_windows;
        for (sid, panel) in panels {
            let desktop = panel.lock().unwrap().kind == Some(Kind::Desktop);
            let view = self
                .views
                .entry(sid.clone())
                .or_insert_with(|| {
                    Arc::new(Mutex::new(View {
                        framed_window: framed_windows,
                        ..Default::default()
                    }))
                })
                .clone();
            let peer = session_peers.get(&sid).cloned().unwrap_or_default();
            let gpu = self.gpu.clone();
            let state = self.state.clone();
            let title = sessions.get(&sid).cloned().unwrap_or_default();
            let name = session_peers
                .get(&sid)
                .and_then(|id| peers.iter().find(|d| &d.id == id))
                .map(|d| d.name.clone())
                .unwrap_or_else(|| title.clone());
            let viewport = egui::ViewportId::from_hash_of(&sid);
            // A minimized native child may not repaint. Restore it from the
            // root after the deferred viewport has been registered, then let
            // the child focus on its first non-minimized frame.
            let focus = self.state.lock().unwrap().focus_requests.remove(&sid);
            if view.lock().unwrap().ports_hidden && !running_ports.contains(&sid) {
                remove_session(&state, &sid);
                continue;
            }
            if focus {
                let mut view = view.lock().unwrap();
                view.ports_hidden = false;
                view.focus_after_restore = Some(RestoreFocus {
                    since: Instant::now(),
                    attempts: 0,
                });
            }
            let window_min = if desktop {
                DESKTOP_WINDOW_MIN
            } else {
                [650., 360.]
            };
            let window_title = title.clone();
            let framed = view.lock().unwrap().framed_window;
            let initial = if desktop { initial_viewer_size(ctx).unwrap_or(egui::vec2(1280.,720.)) } else {egui::vec2(1100.,720.)};
            let builder = if desktop {
                session_chrome::viewer_builder(egui::ViewportBuilder::default(), framed)
            } else {
                session_chrome::builder(egui::ViewportBuilder::default())
            };
            ctx.show_viewport_deferred(
                viewport,
                builder
                    .with_title(title)
                    .with_has_shadow(true)
                    .with_min_inner_size(window_min)
                    .with_drag_and_drop(true)
                    .with_inner_size([initial.x,initial.y]),
                move |ctx, _| {
                    // A close event may already have been processed by the parent
                    // or network thread. Never feed another video frame to this
                    // retired viewport while waiting for the parent to prune it.
                    if !state.lock().unwrap().panels.contains_key(&sid) {
                        ctx.request_repaint_of(egui::ViewportId::ROOT);
                        return;
                    }
                    if ctx.input(|i| i.viewport().close_requested()) {
                        if assistance_view(&state,&sid) {
                            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                            view.lock().unwrap().confirm_assist_end=true;
                        } else {
                            close_session_viewport(ctx, &state, &sid, &view);
                            return;
                        }
                    }
                    if view.lock().unwrap().ports_hidden {
                        return;
                    }
                    // Release the frame slot before the viewport draws and swaps.
                    let mut view = view.lock().unwrap();
                    recover_window(ctx, window_min, [initial.x,initial.y]);
                    if let Some(restore) = &mut view.focus_after_restore {
                        let step = ctx.input(|i| {
                            restore.next(
                                i.viewport().minimized == Some(true),
                                i.viewport().focused.unwrap_or(i.focused),
                            )
                        });
                        match step {
                            FocusStep::Finish => view.focus_after_restore = None,
                            FocusStep::Wait => ctx.request_repaint_after(Duration::from_millis(50)),
                            FocusStep::Request => {
                                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                                ctx.request_repaint_after(Duration::from_millis(100));
                            }
                        }
                    }
                    let caption = view.app_window_title_set.as_deref().unwrap_or(&window_title);
                    let owned = if desktop {
                        session_chrome::viewer_edges(ctx, framed, view.remote_dragging())
                    } else {
                        session_chrome::header(ctx, caption, view.remote_dragging())
                    };
                    view.frame_owns_pointer = owned;
                    // A skipped viewport pass presents an empty frame during decode contention.
                    let mut p = panel.lock().unwrap();
                    let kind = p.kind.unwrap();
                    view.app_switch_bar_active = false;
                    if kind == Kind::Desktop && !p.app_window && !p.app_park_requested
                        && p.app_switch_intent.is_some()
                    {
                        view.app_switch_bar(ctx, &mut p);
                    }
                    let repaint_ms = match kind {
                        Kind::Desktop => 250,
                        Kind::Terminal => {
                            if ctx.input(|i| i.viewport().focused.unwrap_or(i.focused)) {
                                50
                            } else {
                                250
                            }
                        }
                        Kind::Files => {
                            let active = p.files.as_ref().is_some_and(|s| {
                                let st = s.lock().unwrap();
                                st.remote_loading || st.preparing.is_some()
                                    || st.transfers.iter().any(|j| {
                                        matches!(
                                            j.status,
                                            files::TransferStatus::Running
                                                | files::TransferStatus::Verifying
                                                | files::TransferStatus::Saving
                                                | files::TransferStatus::Queued
                                                | files::TransferStatus::AwaitingConflict { .. }
                                        )
                                    })
                            });
                            if active { 80 } else { 300 }
                        }
                        Kind::Tcp => {
                            let active = p.ports.as_ref().is_some_and(|s| {
                                s.lock().unwrap().rules.iter().any(|r| {
                                    matches!(
                                        r.status,
                                        port_forward::RuleStatus::Running { .. }
                                            | port_forward::RuleStatus::Authorizing
                                    )
                                })
                            });
                            if active { 250 } else { 500 }
                        }
                        _ => 250,
                    };
                    p.repaint = Some((ctx.clone(), ctx.viewport_id()));
                    ctx.request_repaint_after(Duration::from_millis(repaint_ms));
                    let mut central = egui::CentralPanel::default();
                    if kind == Kind::Desktop {
                        central = central.frame(egui::Frame::NONE.fill(Color32::BLACK));
                    }
                    let assist = p.requested_kind == Some(Kind::Assist);
                    if kind == Kind::Terminal {
                        let session = p.terminal.clone();
                        drop(p);
                        central.show(ctx, |ui| {
                            if let Some(session) = &session {
                                view.terminal_ui.show(ui, session);
                            } else {
                                ui.label("正在初始化终端会话…");
                            }
                        });
                    } else {
                        central.show(ctx, |ui| match kind {
                            Kind::Desktop => view.desktop_contents(ui,&gpu,&mut p,&name,|before,after,mode,current| {
                                let mut m=state.lock().unwrap();
                                if !peer.is_empty() && m.preferences.record(&peer,before,after,Some((mode,current))) {m.save_preferences();}
                            }),
                            Kind::Files => view.files(ui, &p),
                            Kind::Tcp => view.ports(ui, &p),
                            _ => {}
                        });
                        drop(p);
                    }
                    paint_window_edge(ctx);
                    if view.disconnect && assist {
                        view.disconnect=false;view.confirm_assist_end=true;
                    }
                    if view.confirm_assist_end {
                        let response=egui::Modal::new("assist-disconnect".into()).show(ctx,|ui|{
                            ui.heading("结束远程协助？");
                            ui.label("断开后若需要再次控制，必须再次获得对方授权。");
                            ui.horizontal(|ui|{
                                if ui.button("继续协助").clicked(){view.confirm_assist_end=false;ui.close();}
                                if ui.button("断开连接").clicked(){view.confirm_assist_end=false;view.disconnect=true;ui.close();}
                            });
                        });
                        if response.should_close(){view.confirm_assist_end=false;}
                    }
                    if view.disconnect {
                        // Publish the end locally without waiting for a peer/decoder ack.
                        drop(view);
                        finish_viewer(ctx,&state,&sid);
                    }
                },
            );
            if focus {
                ctx.send_viewport_cmd_to(viewport, egui::ViewportCommand::Visible(true));
                ctx.send_viewport_cmd_to(viewport, egui::ViewportCommand::Minimized(false));
                ctx.request_repaint_of(viewport);
            }
        }
    }
}
fn assistance_view(state:&Shared,sid:&str)->bool {
    let panel=state.lock().unwrap().panels.get(sid).cloned();
    panel.is_some_and(|p|p.lock().unwrap().requested_kind==Some(Kind::Assist))
}
fn finish_viewer(ctx:&egui::Context, state:&Shared, sid:&str) {
    remove_session(state,sid);
    // The parent removes the viewport (and its swap-chain) on the next frame.
    // Do not hide a live DXGI swap-chain just before eframe paints it.
    #[cfg(not(windows))]
    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
    ctx.request_repaint_of(egui::ViewportId::ROOT);
}

// A parent paint may see Close before the native child does. Only the
// child hides itself, so the native close event is consumed before restore.
fn close_inactive_session(state: &Shared, sid: &str) -> bool {
    let panel = state.lock().unwrap().panels.get(sid).cloned();
    if panel.is_some_and(|panel| has_running_ports(&panel.lock().unwrap())) {
        return false;
    }
    remove_session(state, sid);
    true
}

fn close_session_viewport(ctx: &egui::Context, state: &Shared, sid: &str, view: &Mutex<View>) {
    if !close_inactive_session(state, sid) {
        let mut view = view.lock().unwrap();
        view.ports_hidden = true;
        view.focus_after_restore = None;
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
    } else {
        #[cfg(not(windows))]
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
    }
    ctx.request_repaint_of(egui::ViewportId::ROOT);
}

#[test]
fn closing_port_viewport_preserves_only_running_mappings() {
    use crate::port_forward::{ListenScope, PortPreset, PortSessionState, RuleRuntime, RuleStatus};
    use tokio::sync::oneshot::error::TryRecvError;

    for running in [true, false] {
        let sid = "port-session";
        let state: Shared = Default::default();
        let mut rule = RuleRuntime::new(PortPreset {
            id: "test-rule".into(),
            name: "Test".into(),
            local_port: 0,
            listen_scope: ListenScope::Loopback,
            remote_host: "127.0.0.1".into(),
            remote_port: 8080,
        });
        if running {
            rule.status = RuleStatus::Running { effective_port: 32000 };
        }
        let panel = Arc::new(Mutex::new(Panel {
            kind: Some(Kind::Tcp),
            ports: Some(Arc::new(Mutex::new(PortSessionState {
                rules: vec![rule],
                ..Default::default()
            }))),
            ..Default::default()
        }));
        let (cancel, mut stop) = tokio::sync::oneshot::channel();
        {
            let mut model = state.lock().unwrap();
            model.sessions.insert(sid.into(), "Port mapping".into());
            model.panels.insert(sid.into(), panel);
            model.cancellations.insert(sid.into(), cancel);
        }

        // The parent can see the close first, but must not cancel a live tunnel.
        assert_eq!(close_inactive_session(&state, sid), !running);
        let ctx = egui::Context::default();
        let view = Mutex::new(View::default());
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            close_session_viewport(ctx, &state, sid, &view);
        });
        let commands = &output.viewport_output[&egui::ViewportId::ROOT].commands;
        // A live port tunnel keeps a hidden viewport. A terminated one is
        // pruned by the parent without hiding a live DXGI swap-chain.
        assert_eq!(commands.contains(&egui::ViewportCommand::Visible(false)), running || !cfg!(windows));
        assert_eq!(commands.contains(&egui::ViewportCommand::CancelClose), running);
        assert_eq!(view.lock().unwrap().ports_hidden, running);
        {
            let model = state.lock().unwrap();
            assert_eq!(model.sessions.contains_key(sid), running);
            assert_eq!(
                model.panels.get(sid).is_some_and(|p| has_running_ports(&p.lock().unwrap())),
                running
            );
        }
        if running {
            assert_eq!(stop.try_recv(), Err(TryRecvError::Empty));
            // Explicit disconnection still stops the tunnel.
            remove_session(&state, sid);
        }
        assert_eq!(stop.try_recv(), Ok(()));
    }
}

fn has_running_ports(panel: &Panel) -> bool {
    panel.kind == Some(Kind::Tcp)
        && panel.ports.as_ref().is_some_and(|session| session.lock().unwrap().has_running_rules())
}

impl View {
    fn files(&mut self, ui: &mut egui::Ui, p: &Panel) {
        if let Some(session) = &p.files {
            self.files_ui.show(ui, session);
        } else {
            ui.label("正在初始化文件管理会话…");
        }
    }
    fn ports(&mut self, ui: &mut egui::Ui, p: &Panel) {
        if let Some(session) = &p.ports {
            self.port_ui.show(ui, session);
        } else {
            ui.label("正在初始化端口映射会话…");
        }
    }
    fn release_input(&mut self, ui: &egui::Ui, p: &Panel) {
        self.release_input_with_shortcuts(ui,p,false);
    }
    fn release_input_with_shortcuts(&mut self, ui: &egui::Ui, p: &Panel, _keep_shortcuts:bool) {
        #[cfg(windows)]
        if !_keep_shortcuts { self.routing.disable(); }
        if self.focused || self.game.grabbed {
            send(p, Action::Release);
            if !self.game.grabbed {
                self.seq += 1;
                send(
                    p,
                    Action::PointerMode {
                        seq: self.seq,
                        relative: false,
                    },
                );
            }
        }
        self.game.capture(ui, p, &mut self.seq, false);
        self.finger = None;
        self.app_composing = false;
        self.scroll = Default::default();
        self.paste_gesture = Default::default();
        self.ctrl_paste_down = false;
        self.focused = false;
        self.modifiers = [false; 4];
        self.deferred_chord = None;

        self.buttons = [false; 5];
        self.held.clear();
        self.held_physical.clear();
    }

    fn profile(&self, p: &Panel) -> preferences::Profile {
        preferences::Profile {
            mode: p.profile.mode,
            match_remote_display: p.profile.match_remote_display,
            match_remote_window: p.profile.match_remote_window,
            display_density: p.profile.display_density,
            clipboard_flags: p.profile.clipboard_flags,
            clipboard_files_on_paste: p.profile.clipboard_files_on_paste,
            watch: self.view_only,
            stats: self.show_stats,
            layout: if self.surface.pixel_exact { 0 } else if self.content_aspect.enabled() { 2 } else { 1 },
            sound: self.audio,
            sound_both: p.profile.sound_both,
            zoom: self.remote_zoom,
            arrow: self.local_arrow,
            privacy_screen: p.profile.privacy_screen,
            lock_on_disconnect: p.profile.lock_on_disconnect,
            color: p.video.color,
            mouse: self.game.policy,
            gain: self.game.gain,
        }
    }
    fn follow_viewport(&mut self, ui: &egui::Ui, p: &mut Panel) {
        if self.content_aspect.enabled() || p.android_host || p.app_window || p.app_switch_intent.is_some() || !p.profile.match_remote_display || p.video.started.is_none() || p.video.actual.screen_index.or(p.selected_screen).is_some_and(|id|self.monitor_manual.contains(&id)) {
            self.viewport_candidate = None;
            return;
        }
        let Some(bounds) = desired_monitor_target(ui,p.profile) else {
            self.viewport_candidate = None;
            return;
        };
        let wanted = p.video.mode.with_monitor(Some(bounds));
        if wanted == p.video.mode {
            self.viewport_candidate = None;
            return;
        }
        match self.viewport_candidate {
            Some((candidate, first)) if candidate == bounds => {
                if first.elapsed() >= Duration::from_millis(450) {
                    p.video.mode = wanted;
                    send(p, Action::Mode(wanted));
                    self.viewport_candidate = None;
                }
            }
            _ => {
                self.viewport_candidate = Some((bounds, Instant::now()));
                ui.ctx().request_repaint_after(Duration::from_millis(450));
            }
        }
    }

    fn layout_menu(&mut self, ui: &mut egui::Ui, _p: &mut Panel) {
        ui.set_min_width(280.);
        let prior=if self.surface.pixel_exact{0}else if self.content_aspect.enabled(){2}else{1};
        let mut layout=prior;
        layout_cards(ui,&mut layout);
        if layout!=prior{
            self.surface.set_pixel_exact(layout==0);
            self.content_aspect.set_enabled(layout==2);
            self.surface.crop=Default::default();
            self.fitted_window=true;
            self.viewport_candidate=None;
        }
        if layout==0 {
            if self.surface.native_span.x<0.999 {ui.add(egui::Slider::new(&mut self.surface.pixel_pan.x,0.0..=1.0).show_value(false).text("横向位置"));}
            if self.surface.native_span.y<0.999 {ui.add(egui::Slider::new(&mut self.surface.pixel_pan.y,0.0..=1.0).show_value(false).text("纵向位置"));}
        }
        if self.surface.crop.scale()>1. && ui.button("恢复默认屏幕比例").clicked(){self.surface.crop=Default::default();}
    }

    fn display_matching_controls(&mut self, ui:&mut egui::Ui,p:&mut Panel) {
        let mut mode = p.video.mode;
        if p.video.actual.screen_index.or(p.selected_screen).is_some_and(|id|self.monitor_manual.contains(&id)) {
            ui.weak("此显示器使用手动模式；下次连接将恢复自动匹配偏好。");
        }
        if p.app_window {
            density_menu(ui,&mut p.profile.display_density);
        } else if p.owner_desktop && !p.android_host && !self.view_only {
            if home::toggle(ui,&mut p.profile.match_remote_display,"匹配本机分辨率"){
                if !p.profile.match_remote_display {mode=mode.with_monitor(None);}
                else if let Some(target)=desired_monitor_target(ui,p.profile){mode=mode.with_monitor(Some(target));}
            }
            if p.profile.match_remote_display {
                if ui.add_enabled_ui(!self.content_aspect.enabled(),|ui|home::toggle_with_hint(ui,&mut p.profile.match_remote_window,"跟随远控窗口大小",Some("适应内容时仅调整本机窗口"))).inner{self.viewport_candidate=None;}
                let old=p.profile.display_density;density_menu(ui,&mut p.profile.display_density);
                if old!=p.profile.display_density {if let Some(target)=desired_monitor_target(ui,p.profile){mode=mode.with_monitor(Some(target));}}
            }
        }
        if mode!=p.video.mode {p.video.mode=mode;p.profile.mode=Some(mode);send(p,Action::Mode(mode));}
    }

    fn display_menu(&mut self, ui: &mut egui::Ui, p: &mut Panel) {
        let next_only=p.app_window && !p.live_app_mode;
        let base=if next_only {p.profile.mode.unwrap_or(p.video.mode)}else{p.video.mode};
        let mut mode = self.quality_draft.unwrap_or(base);
        // Keep display matching separate from the media quality draft.
        mode.monitor=base.monitor;
        if !next_only || p.requested_kind==Some(Kind::Desktop) {
            if next_only {ui.weak("被控端不支持实时修改，画质将在下次连接生效。");}
            ui.strong("传输分辨率");
            resolution_controls(ui,&mut mode);
            ui.strong("帧率（FPS）");
            fps_controls(ui,&mut mode.fps);
            bitrate_control(ui,"session-bitrate",&mut mode.rate);
            if !p.android_host {
                ui.separator();
                    codec_controls(ui,&mut mode.hevc);
                if !next_only {
                    use tools::ColorMode::*;
                    let mut color=p.video.color;
                    ui.label("色彩");
                    if segment_choices(ui,&mut color,&[(True,"真彩"),(High,"高彩"),(Indexed,"256色"),(Gray,"黑白")]){
                        p.video.color=color;send(p,Action::Color(color));
                    }
                }
            }
        } else {ui.weak("此版本被控端暂不支持会话内画质调整。");}
        self.quality_draft=(mode!=base).then_some(mode);
    }

    fn quality_actions(&mut self,ui:&mut egui::Ui,p:&mut Panel){
        let next_only=p.app_window && !p.live_app_mode;
        ui.horizontal(|ui|{
            let apply=ui.add_enabled(self.quality_draft.is_some(),egui::Button::new(if next_only{"保存画质"}else{"应用画质"}).min_size(egui::vec2(108.,30.)));
            #[cfg(test)] ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new("qa-apply-quality"),apply.rect));
            if apply.clicked(){self.apply_quality(p);}
            if self.quality_draft.is_some() && ui.button("撤销").clicked(){self.quality_draft=None;}
            let actual=p.video.actual;
            if (actual.size,actual.fps,actual.rate,actual.hevc)!=(p.video.mode.size,p.video.mode.fps,p.video.mode.rate,p.video.mode.hevc) && !p.video.paused {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center),|ui|{ui.add(egui::Label::new(format!("实际 {}",resolution(actual))).truncate()).on_hover_text(format!("{} · {} FPS · {} Mbps · {}",resolution(actual),actual.fps,actual.rate,codec(actual)));});
            }
        });
    }

    fn apply_quality(&mut self,p:&mut Panel){
        if let Some(draft)=self.quality_draft.take(){
            if p.app_window && !p.live_app_mode {if p.requested_kind==Some(Kind::Desktop){p.profile.mode=Some(draft.with_monitor(None));}return;}
            let mode=video::Settings{size:draft.size,fit:draft.fit,fps:draft.fps,rate:draft.rate,hevc:draft.hevc,native_gpu:draft.native_gpu,native_gpu_policy:draft.native_gpu_policy,..p.video.mode};
            if mode!=p.video.mode {if try_send_action(p,Action::Mode(mode)){p.video.mode=mode;p.profile.mode=Some(mode);}else{self.quality_draft=Some(draft);p.switch_notice=Some((Instant::now(),"画质设置未送出，请检查连接".into()));}}
        }
    }

    fn monitors_menu(&mut self, ui:&mut egui::Ui,p:&mut Panel) {
        self.display_matching_controls(ui,p);
        if p.app_window {return;}
        if p.owner_desktop && !p.android_host && !self.view_only {ui.separator();}
        if p.screens.is_empty(){ui.horizontal(|ui|{ui.spinner();ui.label("正在获取显示器…");});return;}
        let editable=p.owner_desktop && p.display_options_supported && !self.view_only && !p.app_window && !p.android_host && !p.switching;
        if !editable || self.monitor_expanded.is_some_and(|id|!p.screens.iter().any(|s|s.0==id)) {self.monitor_expanded=None;}
        for (index,name) in p.screens.clone(){
            let confirmed=p.video.actual.screen_index==Some(index);
            let requested=p.selected_screen==Some(index) && !confirmed;
            ui.push_id(("monitor-row",index),|ui|{
                ui.horizontal(|ui|{
                    let caption=if requested{format!("{name} · 切换中")}else{name.clone()};
                    let select=ui.add_sized([ui.available_width().max(90.)-36.,42.],egui::Button::new(caption).selected(confirmed || requested).corner_radius(8.));
                    #[cfg(test)] ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new(("qa-monitor-select",index)),select.rect));
                    if select.clicked() && !confirmed && try_send_action(p,Action::Screen(index)){
                        self.release_input(ui,p);p.selected_screen=Some(index);self.viewport_candidate=None;self.surface.crop=Default::default();
                    }
                    if editable {
                        let arrow=ui.small_button(if self.monitor_expanded==Some(index){"⌄"}else{"›"}).on_hover_text("分辨率与缩放");
                        #[cfg(test)] ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new(("qa-monitor-expand",index)),arrow.rect));
                        if arrow.clicked(){
                            if self.monitor_expanded==Some(index){self.monitor_expanded=None;}else{self.monitor_expanded=Some(index);Self::request_monitor_options(p,index);}
                        }
                    }
                });
                if editable && self.monitor_expanded==Some(index){ui.indent(("display-mode",index),|ui|self.monitor_editor(ui,p,index));}
                ui.separator();
            });
        }
        if !editable {ui.weak(if self.view_only {"仅观看：可切屏，不能修改远端显示设置"}else{"当前会话或对端版本仅支持切换显示器"});}
    }

    fn request_monitor_options(p:&mut Panel,index:u32){
        if try_send_action(p,Action::DisplayOptions(index)){
            p.display_requests.insert(index,Instant::now());
        }
    }
    fn monitor_editor(&mut self,ui:&mut egui::Ui,p:&mut Panel,index:u32){
        let waiting=p.display_requests.get(&index).is_some_and(|t|t.elapsed()<Duration::from_secs(6));
        if waiting {
            ui.horizontal(|ui|{ui.spinner();ui.weak("读取或应用显示设置…");});
            ui.ctx().request_repaint_after(Duration::from_millis(250));
        }
        let timed_out=!waiting && p.display_requests.contains_key(&index);
        if timed_out{
            ui.colored_label(theme::WARNING,"读取或应用显示设置超时");
            if ui.button("重试").clicked(){Self::request_monitor_options(p,index);}
        }
        let Some(info)=p.display_options.get(&index).cloned() else{
            if !waiting && ui.button("读取显示器设置").clicked(){Self::request_monitor_options(p,index);}return;
        };
        if let Some([w,h,scale])=info.current{ui.weak(format!("当前 {w}×{h} · {scale}%"));}
        if let Some([w,h,scale])=info.initial{ui.weak(format!("会话前 {w}×{h} · {scale}%"));}
        if let Some(message)=&info.message{ui.weak(message);}
        let modes:Vec<_>=info.modes.iter().copied().filter(|m|m[0]>=320 && m[1]>=240 && m[2]>0).collect();
        if modes.is_empty() || info.current.is_none(){
            if !waiting && ui.button("重新查询").clicked(){Self::request_monitor_options(p,index);}return;
        }
        let id=ui.id().with(("display-mode-draft",index));
        let mut draft=ui.ctx().data_mut(|d|d.get_temp::<([u32;3],Option<[u32;3]>)>(id))
            .filter(|(_,synced)| *synced==info.current).map(|(mode,_)|mode)
            .or(info.current).unwrap_or(modes[0]);
        let mut resolutions:Vec<[u32;2]>=modes.iter().map(|m|[m[0],m[1]]).collect();
        resolutions.sort_unstable();resolutions.dedup();
        if !resolutions.contains(&[draft[0],draft[1]]) {draft=modes[0];}
        let mut chosen=[draft[0],draft[1]];
        let list_id=id.with("resolution-list");
        let mut list=ui.ctx().data_mut(|d|d.get_temp::<bool>(list_id)).unwrap_or(false);
        ui.horizontal_wrapped(|ui|{
            ui.label("远端系统分辨率");
            let select=ui.add_enabled(!waiting,egui::Button::new(format!("{}×{} {}",chosen[0],chosen[1],if list{"⌄"}else{"›"})));
            #[cfg(test)] ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new(("qa-monitor-resolution",index)),select.rect));
            if select.clicked(){list=!list;}
        });
        if list {egui::ScrollArea::vertical().id_salt(list_id).max_height(144.).show(ui,|ui|{
            ui.add_enabled_ui(!waiting,|ui|{for [w,h] in resolutions {let r=ui.selectable_label(chosen==[w,h],format!("{w}×{h}"));
                #[cfg(test)] ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new(("qa-monitor-mode",index,w,h)),r.rect));
                if r.clicked(){chosen=[w,h];list=false;}
            }});
        });}
        ui.ctx().data_mut(|d|d.insert_temp(list_id,list));
        let scales:Vec<u32>={
            let mut values:Vec<_>=modes.iter().filter(|m|m[0]==chosen[0]&&m[1]==chosen[1]).map(|m|m[2]).collect();
            values.sort_unstable();values.dedup();values
        };
        if !scales.contains(&draft[2]){draft[2]=scales.iter().copied().min_by_key(|s|s.abs_diff(draft[2])).unwrap_or(100);}
        draft[0]=chosen[0];draft[1]=chosen[1];
        ui.label("显示缩放");
        ui.add_enabled_ui(!waiting,|ui|{ui.horizontal_wrapped(|ui|{
            for scale in scales {ui.selectable_value(&mut draft[2],scale,format!("{scale}%"));}
        });});
        ui.ctx().data_mut(|d|d.insert_temp(id,(draft,info.current)));
        let mut target=None;
        ui.horizontal(|ui|{
            let apply=ui.add_enabled(!waiting && modes.contains(&draft) && info.current!=Some(draft),egui::Button::new("应用"));
            #[cfg(test)] ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new(("qa-monitor-apply",index)),apply.rect));
            if apply.clicked(){target=Some(Some(draft));}
            if ui.add_enabled(!waiting && info.initial.is_some(),egui::Button::new("恢复会话前")).clicked(){target=Some(None);}
        });
        if let Some(target)=target{
            self.release_input(ui,p);
            if try_send_action(p,Action::SetDisplayMode{index,target}){
                p.selected_screen=Some(index);p.display_requests.insert(index,Instant::now());self.monitor_manual.insert(index);self.viewport_candidate=None;self.surface.crop=Default::default();
            }
        }
        if !waiting && !timed_out && ui.small_button("重新查询").clicked(){Self::request_monitor_options(p,index);}
    }

    fn session_settings_panel(&mut self, ui: &mut egui::Ui, p: &mut Panel) {
        let Some(panel)=self.settings_panel else{return};
        let title=match panel {SessionPanel::Layout=>"画面布局",SessionPanel::Quality=>"传输画质",SessionPanel::Monitors=>if p.app_window{"单应用显示"}else{"远端显示器"},SessionPanel::More=>"更多",SessionPanel::Clipboard=>"剪贴板",SessionPanel::Audio=>"声音",SessionPanel::Input=>"输入方式",SessionPanel::Protection=>"操作与隐私",SessionPanel::Diagnostics=>"连接详情"};
        let bounds=ui.ctx().content_rect();
        let width=(bounds.width()-36.).clamp(140.,350.).min((bounds.width()-28.).max(1.));
        let anchored=self.settings_anchor.map_or(bounds.top()+100.,|r|r.bottom()+12.);
        let tools=(panel==SessionPanel::More).then(||self.more_tools(p));
        let cols=if width>=255.{3}else{2};
        let rows=tools.as_ref().map_or(0,|items|items.len().div_ceil(cols));
        // A More panel is a finite grid, not free-flow content. Reserve its
        // complete geometry on each opening, independently of the last modal.
        // Compact tiles first; only scroll when the entire grid cannot fit even
        // at the smallest useful tile height.
        let min_grid=rows as f32*32.+rows.saturating_sub(1) as f32*6.;
        let top=if tools.is_some(){
            anchored.min(bounds.bottom()-min_grid-82.).max(bounds.top()+6.)
        }else{anchored.min(bounds.bottom()-150.).max(bounds.top()+6.)};
        let cap=match panel {SessionPanel::Layout=>240.,SessionPanel::Audio=>120.,SessionPanel::More=>340.,_=>480.};
        let height=(bounds.bottom()-top-80.).clamp(30.,cap);
        let grid_space=height-rows.saturating_sub(1) as f32*6.;
        let tile_height=if rows==0{70.}else{(grid_space/rows as f32).clamp(32.,70.)};
        let grid_height=rows as f32*tile_height+rows.saturating_sub(1) as f32*6.;
        let whole_grid=tools.is_some() && grid_height<=height+0.1;
        let root_id=ui.id().with(("session-settings-panel",panel));
        let x=self.settings_anchor.map_or(bounds.center().x,|r|r.center().x)-width/2.;
        let x=x.clamp(bounds.left()+6.,(bounds.right()-width-26.).max(bounds.left()+6.));
        // An async monitor query can increase the content height between press
        // and release. Anchor the top-left corner even when there is no toolbar
        // origin (e.g. keyboard entry), so controls never move under the pointer.
        let modal=egui::Modal::new(root_id).backdrop_color(Color32::TRANSPARENT).frame(
            egui::Frame::new().fill(Color32::from_rgb(31,42,56)).corner_radius(13.).inner_margin(12.)
        ).area(egui::Area::new(root_id).kind(egui::UiKind::Modal).order(egui::Order::Foreground).fixed_pos(egui::pos2(x,top)).movable(false));
        let modal=modal.show(ui.ctx(),|ui|{
            let visuals=&mut ui.style_mut().visuals;
            *visuals=egui::Visuals::dark();
            visuals.override_text_color=Some(Color32::from_rgb(233,240,250));
            visuals.widgets.noninteractive.fg_stroke.color=Color32::from_rgb(233,240,250);
            visuals.widgets.inactive.bg_fill=Color32::from_rgb(42,54,68);
            visuals.widgets.inactive.weak_bg_fill=Color32::from_rgb(42,54,68);
            visuals.widgets.inactive.fg_stroke.color=Color32::from_rgb(213,224,238);
            visuals.widgets.hovered.bg_fill=Color32::from_rgb(53,71,91);
            visuals.widgets.hovered.weak_bg_fill=Color32::from_rgb(53,71,91);
            visuals.selection.bg_fill=Color32::from_rgb(11,95,143);
            visuals.selection.stroke=egui::Stroke::new(1_f32,Color32::WHITE);
            ui.spacing_mut().item_spacing=egui::vec2(6.,9.);
            ui.spacing_mut().button_padding=egui::vec2(8.,5.);
            ui.spacing_mut().interact_size.y=28.;
            ui.set_width(width);
            if whole_grid {ui.set_height(grid_height+49.);}
            else {ui.set_max_height(height+48.);}
            // Reserve header and body in that order. set_height after a
            // widget resets egui's vertical cursor to the containing rectangle,
            // making the first setting paint across the already drawn header.
            // Let each panel fit its actual contents, with a bounded scroll area.
            let mut done=false;
            let header=ui.allocate_ui_with_layout(egui::vec2(width,30.),egui::Layout::left_to_right(egui::Align::Center),|ui|{
                if panel!=SessionPanel::More && ui.add_sized([26.,28.],egui::Button::new("‹")).on_hover_text("返回更多").clicked(){
                    self.settings_panel=Some(SessionPanel::More);self.quality_draft=None;
                }
                ui.heading(title);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center),|ui|{
                    done=ui.add_sized([48.,28.],egui::Button::new("完成")).clicked();
                });
            });
            #[cfg(test)] ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new("qa-session-header"),header.response.rect));
            ui.separator();
            let body_height=if panel==SessionPanel::Quality{(height-44.).max(30.)}else{height};
            let body_rect=if whole_grid {
                // Do not let ScrollArea remember a previous panel's measured
                // size or shrink this grid to a single row.
                ui.allocate_ui_with_layout(egui::vec2(width,grid_height),egui::Layout::top_down(egui::Align::Min),|ui|{
                    ui.set_width(width);
                    self.more_grid(ui,p,tools.as_deref().unwrap_or_default(),cols,tile_height);
                }).response.rect
            }else{
                let mut scroll=egui::ScrollArea::vertical().id_salt(panel).max_height(body_height).auto_shrink([false,true]);
                if tools.is_some(){scroll=scroll.scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible);}
                scroll.show(ui,|ui|{
                    match panel {
                        SessionPanel::Layout=>self.layout_menu(ui,p),
                        SessionPanel::Quality=>self.display_menu(ui,p),
                        SessionPanel::Monitors=>self.monitors_menu(ui,p),
                        SessionPanel::More=>self.more_grid(ui,p,tools.as_deref().unwrap_or_default(),cols,tile_height),
                        SessionPanel::Clipboard=>self.clipboard_menu(ui,p),
                        SessionPanel::Audio=>self.audio_menu(ui,p),
                        SessionPanel::Input=>self.input_menu(ui,p),
                        SessionPanel::Protection=>self.desktop_menu(ui,p,true),
                        SessionPanel::Diagnostics=>self.diagnostics_menu(ui,p),
                    }
                }).inner_rect
            };
            #[cfg(test)] ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new("qa-session-body"),body_rect));
            #[cfg(not(test))] let _=(header,body_rect);
            if panel==SessionPanel::Quality {ui.separator();self.quality_actions(ui,p);}
            done
        });
        #[cfg(test)] ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new("qa-session-modal"),modal.response.rect));
        if self.settings_panel==Some(panel) {
            if modal.inner {self.apply_quality(p);if self.quality_draft.is_none(){self.settings_panel=None;}}
            else if (!modal.any_popup_open && modal.backdrop_response.clicked()) || (modal.is_top_modal && !modal.any_popup_open && ui.ctx().input_mut(|i|i.consume_key(egui::Modifiers::NONE,Key::Escape))) || modal.response.should_close() {
                self.quality_draft=None;self.settings_panel=None;
            }
        }
    }

    fn input_menu(&mut self,ui:&mut egui::Ui,p:&mut Panel){
        let mut mode=p.video.mode;
        ui.strong("鼠标指针");
        let mut pointer=if mode.target_cursor {2}else{u8::from(self.local_arrow)};
        if segment_choices(ui,&mut pointer,&[(0,"智能"),(1,"本机箭头"),(2,"原始指针")]){
            mode.target_cursor=pointer==2;self.local_arrow=pointer==1;
        }
        if mode.target_cursor && !p.video.actual.target_cursor{
            ui.colored_label(theme::WARNING,"原始指针未生效").on_hover_text("请更新被控端，或选择智能指针。");
        }
        if !p.app_window && !p.android_host && !self.view_only{
            ui.label("鼠标模式");
            segment_choices(ui,&mut self.game.policy,&[(MousePolicy::Auto,"自动"),(MousePolicy::Game,"相对移动"),(MousePolicy::Desktop,"桌面定位")]);
        }
        ui.label("触控板捏合");
        if !self.view_only && !p.app_window && !p.android_host{
            segment_choices(ui,&mut self.remote_zoom,&[(false,"缩放画面"),(true,"缩放远端")]);
        }else{
            ui.add_enabled(false,egui::Button::new("缩放画面").selected(true));
        }
        if mode!=p.video.mode{p.video.mode=mode;send(p,Action::Mode(mode));}
    }

    fn android_menu(&mut self, ui: &mut egui::Ui, p: &mut Panel) {
        use protocol::{AndroidAccess::*, AndroidNavigation::*};
        let control=p.android_grant.controls();
        let waiting=!control && p.android_grant.requested()==Control;
        ui.strong(if control {"Android · 可控制"} else if waiting {"等待手机同意控制"} else {"Android · 仅查看"});
        let next=if control || waiting {View} else {Control};
        if ui.button(if control {"切换为仅查看"} else if waiting {"取消控制请求"} else {"请求控制"}).clicked() {
            p.android_grant.request(next);
            p.view_only=true; self.view_only=true;
            send(p,Action::AndroidAccess(next));
        }
        ui.add_enabled_ui(control, |ui| { ui.horizontal_wrapped(|ui| {
            for (nav,label) in [(Back,"返回"),(Home,"主页"),(Recents,"最近任务")] {
                if ui.button(label).clicked() { send(p,Action::AndroidNavigation(nav)); ui.close(); }
            }
        }); });
    }

    fn send_audio(&self,p:&mut Panel) {
        p.profile.sound=self.audio;
        if p.audio_playback {send(p,Action::SoundMode{enabled:self.audio,both:p.profile.sound_both});}
        else if !p.app_window {send(p,Action::Sound(self.audio));}
    }
    fn audio_menu(&mut self,ui:&mut egui::Ui,p:&mut Panel) {
        if p.app_window && !p.audio_playback{return;}
        let current=if !self.audio {0}else if p.audio_playback && p.profile.sound_both {2}else{1};
        let mut choice=current;
        if p.audio_playback {segment_choices(ui,&mut choice,&[(0,"关闭"),(1,"仅主控"),(2,"两端播放")]);}else{segment_choices(ui,&mut choice,&[(0,"关闭"),(1,"仅主控")]);}
        if choice!=current {self.audio=choice!=0;p.profile.sound_both=choice==2;self.send_audio(p);}
    }
    fn desktop_menu(&mut self, ui: &mut egui::Ui, p: &mut Panel, compact: bool) {
        ui.set_min_width(208.);
        if p.android_host {
            self.android_menu(ui,p);
            return;
        }
        let _ = compact;
        // Control and privacy only. Audio, clipboard, and diagnostics own panels.
        ui.strong("操作");
        let previous_view_only = self.view_only;
        if !p.app_window || p.app_window_interactive {ui.horizontal(|ui| {
            ui.selectable_value(&mut self.view_only, false, "远程控制");
            ui.selectable_value(&mut self.view_only, true, "仅观看");
        });}
        if p.app_window && p.app_focus_recovery && p.video.blocked && !self.view_only && ui.button("恢复窗口控制").clicked(){send(p,Action::AppRecoverFocus);}
        if previous_view_only != self.view_only {
            p.view_only = self.view_only;
            p.apply_clipboard_preference();
            if !p.clip_closed {
                p.clip_status.clear();
            }
        }
        if !self.view_only && !p.app_window {
            // Windows service assistance belongs to the consenting, unlocked
            // interactive desktop. Never offer a no-op secure-desktop command.
            let secure_attention = p.requested_kind != Some(Kind::Assist) || p.mac_host;
            if ui.add_enabled(secure_attention, egui::Button::new(if p.mac_host { "强制退出应用…  ⌥⌘Esc" } else { "发送 Ctrl+Alt+Del" }))
                .on_disabled_hover_text("远程协助仅控制对方已解锁的用户桌面")
                .clicked() {
                if p.mac_host {
                    send_clipboard_chord(p, ClipboardChord { key: 27, mods: [false, false, true, true] }, self.modifiers);
                } else if try_send_action(p, Action::CtrlAltDel) {
                    p.switch_notice = Some((Instant::now(), "已请求 Windows 安全屏幕".into()));
                } else {
                    p.switch_notice = Some((Instant::now(), "发送失败，请检查远程连接".into()));
                }
                ui.close();
            }
        }

        if p.owner_desktop && !p.app_window && !self.view_only && p.privacy_screen_supported {
            ui.separator();
            ui.strong("隐私");
            self.privacy_menu(ui, p);
        }
    }

    fn diagnostics_menu(&mut self,ui:&mut egui::Ui,p:&mut Panel) {
        home::toggle(ui,&mut self.show_stats,"性能浮窗");
        ui.add_space(6.);
        egui::Frame::new().fill(Color32::from_rgb(22,32,45)).corner_radius(8.).inner_margin(10.).show(ui,|ui|{
            let v = &p.video;
            ui.strong("当前传输");
            ui.label(format!("{} · {}", v.path.description(), codec(v.actual)));
            ui.label(format!("{:.0} FPS · {:.2} Mbps", v.fps, v.mbps));
            ui.separator();
            ui.strong("目标画质");
            ui.weak(format!("{} · {} FPS · 上限 {} Mbps", resolution(v.actual), v.actual.fps, v.actual.rate));
        });
        if !p.android_host && home::toggle_with_hint(ui,&mut p.video.software,"CPU 解码",Some("硬件解码异常时使用；仅本次连接")){send(p,Action::Refresh);}
        ui.separator();
        if ui.button("刷新画面").clicked(){send(p,Action::Refresh);self.settings_panel=None;}
        if p.enhanced && p.can_share_clipboard() && !p.app_window && !p.view_only && !p.clip_closed{
            if ui.add_enabled(!p.clip_bulk_busy,egui::Button::new("检测剪贴板")).on_hover_text("检测双方支持的剪贴板格式，不覆盖内容。").clicked(){
                p.clip_request=Some(clipboard::Request::Test);
                p.clip_status="正在检测…".into();
            }
            if !p.clip_status.is_empty(){ui.label(&p.clip_status);}
        }
    }

    fn available_tool(&self,p:&Panel,tool:u8)->bool {
        match tool {
            1=>true,
            2=>p.hot_switch && p.owner_desktop && !self.view_only && p.app_switch_intent.is_none() && (p.app_window || Self::desktop_allows_privacy(p)),
            3=>!p.android_host,
            4=>true,
            5=>!p.android_host && (!p.app_window || p.audio_playback),
            6=>!p.app_window && !p.android_host && !self.view_only && !p.clip_closed,
            7=>!p.android_host,
            _=>false,
        }
    }
    fn tool_info(tool:u8)->(ToolbarIcon,&'static str) {
        match tool {1=>(ToolbarIcon::Layout,"画面布局"),2=>(ToolbarIcon::Windows,"切换应用"),3=>(ToolbarIcon::Display,"远端显示器"),4=>(ToolbarIcon::Quality,"传输画质"),5=>(ToolbarIcon::Sound(true),"声音"),6=>(ToolbarIcon::Clipboard,"剪贴板"),7=>(ToolbarIcon::Keyboard,"输入方式"),_=>(ToolbarIcon::More,"更多")}
    }
    fn tool_panel(tool:u8)->Option<SessionPanel> {
        match tool {1=>Some(SessionPanel::Layout),3=>Some(SessionPanel::Monitors),4=>Some(SessionPanel::Quality),5=>Some(SessionPanel::Audio),6=>Some(SessionPanel::Clipboard),7=>Some(SessionPanel::Input),_=>None}
    }
    fn activate_tool(&mut self,ui:&mut egui::Ui,p:&mut Panel,tool:u8) {
        self.quality_draft=None;
        self.settings_panel=Self::tool_panel(tool);
        if tool==2 {self.open_switch_picker(ui,p);}
    }
    fn more_tools(&self,p:&Panel)->Vec<u8>{
        let mut tools:Vec<u8>=(1..=7).filter(|id|self.available_tool(p,*id)&&(!self.prefs.toolbar.contains(id) || !self.visible_tools.contains(id))).collect();
        tools.extend([8,9]);tools
    }
    fn more_grid(&mut self,ui:&mut egui::Ui,p:&mut Panel,tools:&[u8],cols:usize,tile_height:f32) {
        ui.spacing_mut().item_spacing.y=6.;
        let width=((ui.available_width()-6.*(cols-1) as f32)/cols as f32).max(1.);
        let mut chosen=None;
        for row in tools.chunks(cols){
            ui.horizontal(|ui|{
            for id in row {
                let (icon,title,detail,active)=match *id {
                    4=>(ToolbarIcon::Quality,"画质",resolution(p.video.actual),false),
                    5=>(ToolbarIcon::Sound(self.audio),"声音",if !self.audio{"关闭"}else if p.profile.sound_both{"两端"}else{"仅主控"}.to_owned(),self.audio),
                    6=>(ToolbarIcon::Clipboard,"剪贴板",if p.clipboard & clipboard::TEXT != 0{"已同步"}else{"关闭"}.to_owned(),false),
                    7=>(ToolbarIcon::Keyboard,"输入",String::new(),false),
                    8=>(ToolbarIcon::Privacy,if p.android_host{"权限"}else{"操作与隐私"},if self.view_only{"仅观看"}else if p.privacy_screen_pending{"等待确认"}else if p.privacy_screen_active{"隐私屏开启"}else{"远程控制"}.to_owned(),p.privacy_screen_active),
                    9=>(ToolbarIcon::Info,"性能与连接",if self.show_stats{"浮窗开启"}else{"浮窗关闭"}.into(),self.show_stats),
                    10=>(ToolbarIcon::Refresh,"刷新画面",String::new(),false),
                    _=>{let (icon,title)=Self::tool_info(*id);(icon,title,String::new(),false)}
                };
                let response=tool_tile(ui,icon,title,&detail,active,width,tile_height);
                #[cfg(test)] ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new(("qa-more-tool",*id)),response.rect));
                if response.clicked(){chosen=Some(*id);}
            }
            });
        }
        if let Some(id)=chosen {
            match id {
                8=>self.settings_panel=Some(SessionPanel::Protection),
                9=>self.settings_panel=Some(SessionPanel::Diagnostics),
                10=>{send(p,Action::Refresh);self.settings_panel=None;}
                _=>self.activate_tool(ui,p,id),
            }
        }
    }

    fn desktop_allows_privacy(p: &Panel) -> bool {
        // Older hosts don't publish desktop state. A negotiated handoff host
        // reports Ready only after the login transition has settled.
        match p.remote_desktop_state {
            Some(state) => state == protocol::app_window::DesktopState::Ready,
            None => !p.app_handoff,
        }
    }

    fn initialize_protections(&mut self, p: &mut Panel) {
        if p.app_window || !p.owner_desktop || self.view_only || p.video.started.is_none()
            || !p.privacy_screen_supported
        {
            return;
        }
        if !self.lock_initialized {
            self.lock_initialized = true;
            if p.profile.lock_on_disconnect {
                p.lock_on_disconnect = true;
                send(p, Action::LockOnDisconnect(true));
            }
        }
        if !Self::desktop_allows_privacy(p) {
            self.privacy_initialized = false;
            return;
        }
        if !self.privacy_initialized {
            self.privacy_initialized = true;
            if p.profile.privacy_screen && p.privacy_screen_allowed
                && !p.privacy_screen_active && !p.privacy_screen_pending
            {
                p.privacy_screen_pending = true;
                p.privacy_screen_error = None;
                send(p, Action::PrivacyScreen(true));
            }
        }
    }

    fn privacy_menu(&mut self, ui: &mut egui::Ui, p: &mut Panel) {
        if p.owner_desktop {
            let can_toggle = !self.view_only
                && p.privacy_screen_supported
                && p.privacy_screen_allowed
                && (p.privacy_screen_active || Self::desktop_allows_privacy(p))
                && !p.privacy_screen_pending;
            let mut active = p.privacy_screen_active;
            let label = if p.privacy_screen_pending {
                "隐私屏…"
            } else {
                "隐私屏"
            };
            let tip = if self.view_only {
                "仅观看模式下无法切换隐私屏"
            } else if !p.privacy_screen_supported {
                "对端版本较旧，不支持隐私屏"
            } else if !p.privacy_screen_allowed {
                "对端旧版仍限制隐私屏，请更新对端 GDesk"
            } else if !Self::desktop_allows_privacy(p) && !p.privacy_screen_active {
                "远端解锁后可开启隐私屏"
            } else if p.privacy_screen_pending {
                "正在切换隐私屏…"
            } else if p.privacy_screen_active {
                "隐私屏已开启：被控端各显示器仅显示「正在远程控制」，点击可关闭"
            } else {
                "开启后，被控端各实体显示器仅显示「正在远程控制」，主控端照常操作"
            };
            let changed=ui.add_enabled_ui(can_toggle,|ui|home::toggle_with_hint(ui,&mut active,label,Some(tip))).inner;
            if !can_toggle{ui.weak(if p.privacy_screen_pending{"正在等待确认"}else if !Self::desktop_allows_privacy(p){"等待解锁"}else{"当前不可用"});}
            if changed {
                p.profile.privacy_screen = active;
                p.privacy_screen_pending = true;
                p.privacy_screen_error = None;
                send(p, Action::PrivacyScreen(active));
            }
        }
        if p.owner_desktop && !self.view_only {
            let tip = if p.privacy_screen_supported {
                "断开当前远程桌面会话时，自动锁定被控电脑屏幕"
            } else {
                "对端版本较旧，不支持断开时锁屏"
            };
            let changed=ui.add_enabled_ui(p.privacy_screen_supported,|ui|home::toggle_with_hint(ui,&mut p.lock_on_disconnect,"断开时锁屏",Some(tip))).inner;
            if changed {
                p.profile.lock_on_disconnect = p.lock_on_disconnect;
                send(p, Action::LockOnDisconnect(p.lock_on_disconnect));
            }
        }
    }

    fn clipboard_menu(&mut self, ui: &mut egui::Ui, p: &mut Panel) {
        ui.set_min_width(228.);
        if p.clip_closed {
            ui.label(&p.clip_status);
            return;
        }
        let mut enabled = p.clipboard & clipboard::TEXT != 0;
        if home::toggle(ui,&mut enabled,if p.clip_files {"同步剪贴板"}else{"同步剪贴板（文字）"}) {
            p.clipboard = if enabled { clipboard::TEXT } else { 0 };
            p.clip_lazy = enabled && p.clip_files;
            p.clip_baseline = Some(clipboard::sequence());
            p.clip_request = None;
            clipboard::cancel_bulk(p);
            if p.requested_kind == Some(Kind::Assist) {
                p.assist_clipboard_opt_in = enabled;
            } else if p.requested_kind == Some(Kind::Desktop) {
                p.profile.clipboard_flags = p.clipboard;
                p.profile.clipboard_files_on_paste = enabled;
            }
        }
        let pending=p.clip_copy.deferred && p.clip_lazy;
        if pending {
            if ui.button("取回大文件").clicked(){p.clip_copy.local_target=true;}
        }
        if p.clip_bulk_busy {
            ui.horizontal(|ui|{
                if !pending {ui.spinner();ui.label(format!("已传输 {:.1} MiB",p.clip_bulk_bytes as f64/1_048_576.0));}
                if ui.small_button("取消传输").clicked(){
                    clipboard::cancel_bulk(p);
                    p.clip_status="已取消传输".into();
                }
            });
        }
        // Current peers mirror new clipboard generations and transfer files
        // on demand; ordinary copy/paste needs no manual network action.
        // Retain explicit operations for peers without change offers.
        if enabled && !p.clip_copy.offers && !p.clip_bulk_busy {
            ui.separator();
            let half=((ui.available_width()-6.)/2.).max(70.);
            if p.enhanced {
                use clipboard::Request;
                ui.horizontal(|ui|{
                    for (label,request) in [("发送到远端",Request::Send),("取回本机",Request::Fetch)] {
                        let response=ui.add_sized([half,32.],egui::Button::new(label)).on_hover_text("兼容旧版被控端");
                        #[cfg(test)] ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new(("qa-clip-manual",label)),response.rect));
                        if response.clicked(){
                            if !clipboard::queue_bulk(p,request){p.clip_request=Some(request);}
                            p.clip_status="正在处理…".into();
                        }
                    }
                });
            }else{
                ui.horizontal(|ui|{
                    if ui.add_sized([half,32.],egui::Button::new("发送文字")).clicked(){
                        match clipboard::legacy_read(){
                            Ok(text)=>{send(p,Action::Clipboard(text));p.clip_status="已提交文本".into();}
                            Err(e)=>p.clip_status=e.to_string(),
                        }
                    }
                    if ui.add_sized([half,32.],egui::Button::new("取回文字")).clicked(){
                        send(p,Action::Copy);p.clip_status="等待远端文本".into();
                    }
                });
            }
        }
        // Show actionable feedback, not recurring successful sync messages.
        if !p.clip_status.is_empty() && !p.clip_bulk_busy &&
            (!p.clip_copy.offers || ["失败","超时","未响应","未覆盖","已取消","不可用","过期","错误"].iter().any(|word|p.clip_status.contains(word))) {
            ui.add(egui::Label::new(&p.clip_status).truncate()).on_hover_text(&p.clip_status);
        }
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, p: &mut Panel, name: &str, full: bool) -> egui::Rect {
        use WindowControl::*;
        let row = ui.available_rect_before_wrap();
        let framed = self.framed_window;
        let maximized = ui.input(|i| i.viewport().maximized == Some(true));
        let controls: &[WindowControl] = if framed { &[Close] } else { &[Close, Maximize, Minimize] };
        let stop = control_rect(row, Close, framed);
        let local = !self.remote_dragging()
            && !self.picker_open
            && self.settings_panel.is_none()
            && !egui::Popup::is_any_open(ui.ctx());
        // On a reveal or relayout egui's pointer hit rectangles can be a pass
        // old. Keep a physical press tied to the control it began on and never
        // turn a remote drag/re-focus into a local window action.
        let pointer_edge = ui.input(|i| i.events.iter().any(|e| matches!(e,
            egui::Event::PointerButton { button: egui::PointerButton::Primary, .. })));
        let at = |pos| controls.iter().copied()
            .find(|c| control_rect(row, *c, framed).contains(pos));
        let mut action = None;
        if local {
            ui.input(|i| {
                for event in &i.events {
                    match event {
                        egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, .. } => {
                            if *pressed {
                                self.window_press = at(*pos);
                            } else if let Some(pressed) = self.window_press.take() {
                                if at(*pos) == Some(pressed) {
                                    action = Some(pressed);
                                }
                            }
                        }
                        egui::Event::WindowFocused(false) => self.window_press = None,
                        _ => {}
                    }
                }
            });
        } else {
            self.window_press = None;
        }
        #[cfg(test)]
        {
            let viewport = ui.ctx().viewport_id();
            ui.ctx().data_mut(|d| {
                d.insert_temp(egui::Id::new(("qa-stop", viewport)), stop);
                d.insert_temp(egui::Id::new(("qa-window-controls", viewport)),
                    controls.iter().map(|c| (*c, control_rect(row, *c, framed))).collect::<Vec<_>>());
            });
        }
        for &control in controls {
            let rect = control_rect(row, control, framed);
            let tip = match control {
                Close if framed => "断开此会话 (Ctrl+Alt+F12)",
                Close => "关闭并断开此会话 (Ctrl+Alt+F12)",
                Maximize if full => "退出全屏",
                Maximize if maximized => "还原窗口",
                Maximize => "最大化窗口",
                Minimize => "最小化窗口",
            };
            let button = ui.interact(rect, ui.make_persistent_id(("window-controls", control as u8)), egui::Sense::click());
            button.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, tip));
            let hot = button.hovered() || button.is_pointer_button_down_on() || self.window_press == Some(control);
            if control == Close || hot {
                ui.painter().rect_filled(rect, 5., if control == Close {
                    if hot { Color32::from_rgb(170, 45, 56) } else { theme::DANGER }
                } else if ui.visuals().dark_mode {Color32::from_rgb(61,77,95)} else { Color32::from_rgb(222,228,237) });
            }
            let painter = ui.painter();
            let ink = if control == Close || ui.visuals().dark_mode {Color32::WHITE} else {Color32::from_rgb(38,43,53)};
            let stroke = egui::Stroke::new(1.4_f32, ink);
            let icon = egui::Rect::from_center_size(rect.center(), egui::vec2(11., 11.));
            match control {
                Close if framed => {
                    painter.text(rect.center(), egui::Align2::CENTER_CENTER, "断开",
                        egui::FontId::proportional(14.), ink);
                }
                Close => {
                    painter.line_segment([icon.left_top(), icon.right_bottom()], stroke);
                    painter.line_segment([icon.left_bottom(), icon.right_top()], stroke);
                }
                Minimize => { painter.line_segment([icon.left_center(), icon.right_center()], stroke); }
                Maximize if maximized || full => {
                    let top = icon.translate(egui::vec2(2., -2.));
                    painter.line_segment([top.left_top(), top.right_top()], stroke);
                    painter.line_segment([top.right_top(), top.right_bottom()], stroke);
                    painter.rect_stroke(icon.translate(egui::vec2(-1., 1.)), 0., stroke, egui::StrokeKind::Inside);
                }
                Maximize => { painter.rect_stroke(icon, 0., stroke, egui::StrokeKind::Inside); }
            }
            // The raw click path above handles all physical presses; preserve
            // egui keyboard/accessibility activation as a separate path.
            if local && button.clicked() && !pointer_edge {
                action = Some(control);
            }
            button.on_hover_text(tip);
        }
        if let Some(action) = action {
            match action {
                Close => self.disconnect = true,
                Maximize if full => ui.ctx().send_viewport_cmd(egui::ViewportCommand::Fullscreen(false)),
                Maximize => ui.ctx().send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized)),
                Minimize if full => {
                    // AppKit exits native fullscreen asynchronously. Minimize
                    // only when that transition has finished, on either PC.
                    self.minimize_after_fullscreen = true;
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
                }
                Minimize => ui.ctx().send_viewport_cmd(egui::ViewportCommand::Minimized(true)),
            }
        }
        let actions = egui::Rect::from_min_max(row.min,
            egui::pos2(control_rect(row, if framed { Close } else { Minimize }, framed).left() - 6., row.top() + 30.));
        let draggable = !framed && !full && local;
        if draggable {
            let drag_rect = egui::Rect::from_min_max(
                egui::pos2(actions.left() - 8., actions.top() - 8.),
                egui::pos2(actions.right() + 6., actions.bottom() + 8.),
            );
            let bg = ui.interact(
                drag_rect,
                ui.make_persistent_id("toolbar-drag-bg"),
                egui::Sense::click_and_drag(),
            );
            Self::handle_window_drag(ui, &bg, maximized);
            bg.on_hover_text("拖动窗口，双击最大化或还原");
        }
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(actions)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
            |ui| {
                ui.set_clip_rect(actions.intersect(ui.clip_rect()));
                self.toolbar_actions(ui, p, name, full, actions.width());
            },
        );
        stop
    }

    fn handle_window_drag(ui: &egui::Ui, response: &egui::Response, maximized: bool) {
        if response.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        } else if response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
        }
        if response.double_clicked() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
        } else if response.drag_started() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
    }

    fn toolbar_title(&self, ui: &mut egui::Ui, name: &str, width: f32, full: bool) {
        let draggable = !self.framed_window && !full && !self.remote_dragging();
        let sense = if draggable { egui::Sense::click_and_drag() } else { egui::Sense::hover() };
        let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 28.), sense);
        let text_left = if draggable && width >= 36. {
            let grip_x = rect.left() + 4.;
            let grip_y = rect.center().y;
            let dot_color = if response.hovered() || response.dragged() {
                Color32::from_gray(96)
            } else {
                Color32::from_gray(148)
            };
            for row in [-4.5_f32, 0.0, 4.5] {
                for col in [0.0_f32, 4.0] {
                    ui.painter().circle_filled(egui::pos2(grip_x + col, grip_y + row), 1.25, dot_color);
                }
            }
            rect.left() + 14.
        } else {
            rect.left()
        };
        let text_rect = egui::Rect::from_min_max(egui::pos2(text_left, rect.top()), rect.max);
        if text_rect.width() > 2. {
            let galley = ui.fonts_mut(|f| {
                f.layout(
                    name.to_owned(),
                    egui::FontId::proportional(13.5),
                    ui.visuals().strong_text_color(),
                    f32::INFINITY,
                )
            });
            ui.painter()
                .with_clip_rect(text_rect.intersect(ui.clip_rect()))
                .galley(
                    egui::pos2(text_rect.left(), text_rect.center().y - galley.size().y / 2.),
                    galley,
                    ui.visuals().strong_text_color(),
                );
        }
        if draggable {
            let maximized = ui.input(|i| i.viewport().maximized == Some(true));
            Self::handle_window_drag(ui, &response, maximized);
        }
        response.on_hover_text(if draggable { format!("{name} · 拖动窗口，双击最大化或还原") } else {name.to_owned()});
    }

    fn toolbar_actions(&mut self, ui: &mut egui::Ui, p: &mut Panel, name: &str, full: bool, width:f32) {
        let switching=p.switching || p.app_window && p.app_window_title.is_none() || !p.app_window && (p.app_park_requested || p.app_parked);
        let gap=4.;ui.spacing_mut().item_spacing.x=gap;
        let budget=((width-72.)/36.).floor().clamp(0.,3.) as usize;
        self.visible_tools=if switching {Vec::new()} else {self.prefs.toolbar.into_iter().filter(|id|self.available_tool(p,*id)).take(budget).collect()};
        let count=2+self.visible_tools.len();
        let title_width=(width-(32.+gap)*count as f32).clamp(0.,135.);
        let decorated=if p.owner_desktop && p.privacy_screen_active && title_width>=90. {format!("🔒 {name}")}else{name.to_owned()};
        if title_width>=32. {self.toolbar_title(ui,if switching {"正在切换…"}else{&decorated},title_width,full);}
        for tool in self.visible_tools.clone() {
            let (mut icon,title)=Self::tool_info(tool);
            if tool==5 {icon=ToolbarIcon::Sound(self.audio);}
            let active=Self::tool_panel(tool).is_some_and(|panel| self.settings_panel==Some(panel)) || tool==2 && self.picker_open;
            let response=ui.add_enabled_ui(tool!=2 || p.app_window || Self::desktop_allows_privacy(p),|ui|toolbar_icon(ui,icon,title,active)).inner;
            if response.clicked(){self.settings_anchor=Some(response.rect);self.activate_tool(ui,p,tool);}
        }
        let response=ui.add_enabled_ui(!switching,|ui|toolbar_icon(ui,ToolbarIcon::More,"更多",self.settings_panel==Some(SessionPanel::More))).inner;
        if response.clicked(){self.settings_anchor=Some(response.rect);self.settings_panel=Some(SessionPanel::More);self.quality_draft=None;}
        let tip=if full{"退出全屏"}else{"全屏"};
        if toolbar_icon(ui,ToolbarIcon::Fullscreen(full),tip,full).clicked(){self.settings_panel=None;self.quality_draft=None;ui.ctx().send_viewport_cmd(egui::ViewportCommand::Fullscreen(!full));}
    }
    fn remote_dragging(&self) -> bool {
        self.buttons.contains(&true) || self.finger.is_some()
    }

    fn floating_toolbar(
        &mut self,
        ui: &egui::Ui,
        p: &mut Panel,
        name: &str,
        full: bool,
        interactable: bool,
    ) -> egui::InnerResponse<egui::Rect> {
        let width = (ui.max_rect().width() - 32.).clamp(0., if self.framed_window {380.}else{420.});
        let bounds = ui.max_rect();
        egui::Area::new(egui::Id::new(("session-toolbar", ui.ctx().viewport_id())))
            .order(egui::Order::Foreground)
            .fixed_pos(egui::pos2(bounds.center().x - (width + 18.) / 2., bounds.top() + 8.))
            .default_width(width + 18.)
            .movable(false)
            .interactable(interactable)
            .show(ui.ctx(), |ui| {
                egui::Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(24,34,46,238))
                    .corner_radius(14)
                    .inner_margin(8.)
                    .show(ui, |ui| {
                        ui.style_mut().visuals=egui::Visuals::dark();
                        ui.set_width(width);
                        let (row,_)=ui.allocate_exact_size(egui::vec2(width,30.),egui::Sense::hover());
                        ui.scope_builder(egui::UiBuilder::new().max_rect(row).layout(egui::Layout::left_to_right(egui::Align::Center)),
                            |ui| self.toolbar(ui,p,name,full)).inner
                    })
                    .inner
            })
    }
    fn staged_app_action(p: &Panel) -> Option<(bool, bool)> {
        let privacy = p.profile.privacy_screen || p.privacy_screen_active;
        let lock_after = p.profile.lock_on_disconnect || p.lock_on_disconnect;
        (p.app_switch_intent.is_some() && p.video.started.is_some() && p.app_handoff && p.owner_desktop && !p.view_only
            && p.remote_desktop_state == Some(protocol::app_window::DesktopState::Ready)
            && !p.privacy_screen_pending
            && (!privacy || (p.privacy_screen_active && p.privacy_screen_error.is_none()))
            && (!lock_after || p.lock_on_disconnect_confirmed == Some(true))).then_some((privacy, lock_after))
    }

    fn app_switch_bar(&mut self, ctx: &egui::Context, p: &mut Panel) {
        let started = p.video.started.is_some();
        let action = Self::staged_app_action(p);
        // The user already chose this app. Retry a rejected park only on request.
        let mut send_switch = action.is_some() && !p.app_park_denied;
        let mut local_focus = false;
        let dragging = self.remote_dragging();
        let bar = egui::TopBottomPanel::top("staged-app-switch").show(ctx, |ui| {
            ui.add_enabled_ui(!dragging, |ui| {
                ui.horizontal_wrapped(|ui| {
                let status = if p.app_park_denied {
                    "无法保留当前保护设置，已留在远程桌面"
                } else if started && !p.app_handoff {
                    "这台设备当前不支持在此连接内切换"
                } else if p.view_only {
                    "仅观看模式不能切换到远程应用"
                } else if p.remote_desktop_state == Some(protocol::app_window::DesktopState::Locked) {
                    "解锁远端系统后将自动进入远程应用"
                } else if !started || p.remote_desktop_state != Some(protocol::app_window::DesktopState::Ready) {
                    "等待远端桌面就绪"
                } else if action.is_none() {
                    "等待确认隐私屏和自动锁屏设置"
                } else {
                    "正在打开远程应用…"
                };
                ui.label(status);
                if action.is_some() && p.app_park_denied {
                    let open = ui.button("重试切换");
                    local_focus |= open.has_focus();
                    send_switch = open.clicked();
                }
                if p.remote_desktop_state == Some(protocol::app_window::DesktopState::Ready)
                    && !p.app_park_requested && !p.view_only && p.owner_desktop
                    && p.profile.privacy_screen && p.privacy_screen_supported
                    && p.privacy_screen_allowed && !p.privacy_screen_active
                    && !p.privacy_screen_pending && p.privacy_screen_error.is_some()
                {
                    ui.label("隐私屏尚未恢复，已暂停切换。");
                    let retry = ui.button("重试隐私屏");
                    local_focus |= retry.has_focus();
                    if retry.clicked() {
                        p.privacy_screen_pending = true;
                        p.privacy_screen_error = None;
                        send(p, Action::PrivacyScreen(true));
                    }
                }
                let cancel = ui.button("取消");
                local_focus |= cancel.has_focus();
                if cancel.clicked() {
                    send_switch = false;
                    p.direct_window = None;
                    p.app_switch_intent = None;
                }
                if send_switch && let Some((privacy, lock_after)) = action {
                    self.release_input(ui, p);
                    p.app_park_denied = false;
                    if let Some(tx) = p.controls.as_ref()
                        && tx.send(Action::ParkForApp { privacy, lock_after }).is_ok()
                    {
                        p.app_park_requested = true;
                        self.initialized = false;
                        self.settings_panel=None;
                        self.monitor_expanded=None;
                        if p.direct_window.is_some() {
                            p.switching = true;
                            self.surface.crop = Default::default();
                        } else { self.surface = Default::default(); }
                        self.sample = None;
                    }
                }
                });
            });
        });
        self.app_switch_bar_active = !dragging
            && (local_focus || send_switch
                || ctx.input(|i| i.pointer.hover_pos().is_some_and(|point| bar.response.rect.contains(point))));
    }

    fn track_app_viewport(&mut self, ui: &egui::Ui, p: &mut Panel) {
        use protocol::app_window::Viewport;
        let scale = ui.ctx().pixels_per_point();
        let dpi = (preferences::display_density_percent(p.profile.display_density,(scale*100.).round() as u32)*160/100).clamp(72,960) as u16;
        let pixels = ui.max_rect().size() * scale;
        let (w, h) = (pixels.x.round() as u16, pixels.y.round() as u16);
        let logical = |n: u16, min| ((u32::from(n) * 160 + u32::from(dpi) / 2) / u32::from(dpi)).clamp(min, 2048) as u16;
        let size = Viewport {
            width: logical(w, 160), height: logical(h, 120),
            width_px: Some(w), height_px: Some(h), density_dpi: Some(dpi),
        };
        if !size.valid() || ui.input(|i| i.viewport().minimized == Some(true)) { return; }
        if !p.app_window || p.app_window_title.is_none() {
            p.app_viewport = Some(size);
            self.app_size_candidate = None;
            self.app_viewport_sent = None;
        } else if self.content_aspect.enabled() {
            // Fit-content changes only this viewer. Keep an already created
            // single-app virtual screen at its current logical dimensions.
            self.app_size_candidate=None;
        } else if p.hot_switch && !p.switching {
            if let Some((last, since)) = self.app_size_candidate && last == size {
                if since.elapsed() >= Duration::from_millis(160) && self.app_viewport_sent != Some(size) {
                    p.app_viewport = Some(size);
                    self.app_viewport_sent = Some(size);
                    send(p, Action::AppViewport(size));
                }
            } else {
                self.app_size_candidate = Some((size, Instant::now()));
                ui.ctx().request_repaint_after(Duration::from_millis(165));
            }
        }
    }

    fn window_grid(&mut self, ui: &mut egui::Ui, offer: &protocol::app_window::Offer, list_height: f32)
        -> Option<protocol::app_window::Selection>
    {
        ui.add(egui::TextEdit::singleline(&mut self.picker_query).hint_text("搜索应用或窗口").desired_width(f32::INFINITY));
        let query = self.picker_query.trim().to_lowercase();
        let mut windows: Vec<_> = offer.windows.iter()
            .filter(|w| w.title.to_lowercase().contains(&query)).collect();
        windows.sort_by_key(|w| self.recent_windows.iter().position(|s| (s.id,s.pid) == (w.id,w.pid)).unwrap_or(usize::MAX));
        if windows.is_empty() { ui.label("没有匹配的窗口"); }
        let mut choice = None;
        egui::ScrollArea::vertical().min_scrolled_height(list_height).max_height(list_height)
            .auto_shrink([false, false]).show(ui, |ui| {
            let (columns, width, gap) = window_picker_grid(ui.available_width());
            ui.spacing_mut().item_spacing.y = 10.;
            let preview_h = (width * 0.54).clamp(94., 162.);
            for row in windows.chunks(columns) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for window in row {
                        let art = offer.art.iter().find(|a| a.id == window.id && a.pid == window.pid);
                        let button = ui.push_id((window.id, window.pid), |ui| {
                            ui.allocate_exact_size(egui::vec2(width, preview_h + 48.), egui::Sense::click())
                        }).inner;
                        let (r, button) = button;
                        button.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &window.title));
                        if ui.is_rect_visible(r) {
                            let painter = ui.painter().with_clip_rect(r);
                            let active = button.hovered() || button.has_focus();
                            painter.rect(r, 9., Color32::from_rgb(35, 43, 55),
                                egui::Stroke::new(1_f32, if active { Color32::from_rgb(124, 170, 246) } else { Color32::from_rgb(56, 69, 87) }),
                                egui::StrokeKind::Inside);
                            let inset = (width * 0.04).min(8.);
                            let area = egui::Rect::from_min_max(r.min + egui::vec2(inset, 8.), egui::pos2(r.max.x - inset, r.min.y + preview_h + 8.));
                            painter.rect_filled(area, 6., Color32::from_rgb(27, 33, 44));
                            let mut icon_found = false;
                            let has_preview = art.is_some_and(|a| a.preview_png.is_some());
                            for preview in [true, false] {
                                let Some(encoded) = art.and_then(|a| if preview { a.preview_png.as_ref() } else { a.icon_png.as_ref() }) else { continue; };
                                let asset = self.picker_textures.entry((window.id, window.pid, preview))
                                    .or_insert_with(|| picker_texture(ui.ctx(), encoded, preview));
                                if let Some(texture) = asset {
                                    let (center, size) = if preview {
                                        let size=texture.size_vec2();
                                        (area.center(), size * (area.width()/size.x).min(area.height()/size.y))
                                    } else {
                                        icon_found=true;
                                        (r.left_bottom()+egui::vec2(20., -16.), egui::vec2(20.,20.))
                                    };
                                    let uv = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.));
                                    painter.image(texture.id(), egui::Rect::from_center_size(center, size), uv, Color32::WHITE);
                                    if !preview && !has_preview {
                                        painter.image(texture.id(), egui::Rect::from_center_size(area.center() - egui::vec2(0., 10.), egui::vec2(34., 34.)), uv, Color32::WHITE);
                                    }
                                }
                            }
                            if !icon_found {
                                painter.rect_filled(egui::Rect::from_center_size(r.left_bottom()+egui::vec2(20., -16.),egui::vec2(16.,13.)), 3., Color32::from_rgb(91,112,144));
                            }
                            if !self.picker_textures.get(&(window.id,window.pid,true)).is_some_and(|art| art.is_some()) {
                                let offset = if icon_found && !has_preview { 22. } else { 0. };
                                painter.text(area.center() + egui::vec2(0., offset), egui::Align2::CENTER_CENTER, format!("{} × {}", window.width, window.height),
                                    egui::FontId::proportional(12.), Color32::LIGHT_GRAY);
                            }
                            let mut title = egui::text::LayoutJob::simple(window.title.clone(), egui::FontId::proportional(13.),
                                Color32::WHITE, (r.width()-40.).max(1.));
                            title.wrap.max_rows = 1;
                            title.wrap.break_anywhere = true;
                            painter.galley(r.left_bottom()+egui::vec2(36., -23.), ui.painter().layout_job(title), Color32::WHITE);
                        }
                        if button.on_hover_text(&window.title).clicked() {
                            choice = Some(protocol::app_window::Selection { id: window.id, pid: window.pid });
                        }
                    }
                });
            }
        });
        if let Some(selected) = choice {
            self.recent_windows.retain(|w| *w != selected);
            self.recent_windows.insert(0, selected);
            self.recent_windows.truncate(protocol::app_window::MAX_WINDOWS);
        }
        choice
    }

    fn open_switch_picker(&mut self, ui: &egui::Ui, p: &mut Panel) {
        self.release_input(ui, p);
        self.picker_open = true;
        p.switch_notice = None;
        self.picker_query.clear();
        self.picker_textures.clear();
        p.picker = None;
        p.picker_error = false;
        p.picker_id = p.picker_id.wrapping_add(1).max(1);
        send(p, Action::ListWindows(p.picker_id));
    }

    fn switch_picker(&mut self, ui: &mut egui::Ui, p: &mut Panel) {
        let mut target = None;
        let mut close = false;
        // A Modal caches its first measured size. A spinner used to leave only the
        // default 64 pt scroll viewport after the asynchronous window list arrived.
        // Reserve the same rectangle for loading, errors, live previews and results.
        let space = ui.ctx().content_rect().size();
        let size = egui::vec2((space.x - 32.).clamp(1., 800.), (space.y - 40.).clamp(1., 560.));
        let modal = egui::Modal::new(ui.id().with("switch-window")).show(ui.ctx(), |ui| {
            ui.set_width(size.x);
            ui.set_height(size.y);
            ui.horizontal(|ui| {
                ui.heading("切换应用");
                if p.app_window && ui.button("完整桌面").clicked() { target = Some(None); }
                if ui.button("取消").clicked() { close = true; }
            });
            if p.picker_error || (!p.app_window && !Self::desktop_allows_privacy(p)) {
                ui.label("无法读取窗口，请确认远端桌面已解锁。");
            } else if let Some(offer) = p.picker.as_ref() {
                if let Some(choice) = self.window_grid(ui, offer, (ui.available_height() - ui.spacing().interact_size.y - 2. * ui.spacing().item_spacing.y).max(1.)) {
                    target = Some(Some(choice));
                }
            } else {
                ui.spinner();
            }
        });
        if target.is_some() || close || modal.should_close() {
            self.picker_open = false;
            self.picker_query.clear();
            self.picker_textures.clear();
            p.picker = None;
            p.picker_id = p.picker_id.wrapping_add(1);
            send(p, Action::ListWindows(0));
        }
        if let Some(choice) = target {
            self.release_input(ui, p);
            if p.app_window {
                p.switching = try_send_action(p, Action::SwitchWindow(choice));
                p.awaiting_switch = p.switching;
            } else if let Some(choice) = choice {
                p.direct_window = Some(choice);
                p.app_switch_intent = Some(AppIntent::Picker);
                p.app_park_denied = false;
            }
        }
    }

    fn app_window(
        &mut self,
        ui: &mut egui::Ui,
        gpu: &eframe::egui_wgpu::RenderState,
        p: &mut Panel,
        shell: ToolbarFrame,
    ) {
        if let Some(title) = p.app_window_title.clone() {
            if self.app_window_title_set.as_ref() != Some(&title) {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Title(
                    format!("{title} · GDesk 远程应用"),
                ));
                if self.app_window_title_set.is_none() { self.initialized = false; }
                self.app_window_title_set = Some(title.clone());
            }
            self.video(ui, gpu, p, shell);
            return;
        }
        self.release_input(ui, p);
        p.repaint = Some((ui.ctx().clone(), ui.ctx().viewport_id()));
        egui::Frame::new()
            .fill(Color32::from_rgb(24, 29, 38))
            .inner_margin(16.)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let launch = matches!(&p.app_intent, Some(AppIntent::Open(_)));
                ui.heading(egui::RichText::new(if launch { "打开远程应用" } else { "选择远程应用" }).color(Color32::WHITE));
                if p.app_parked && p.privacy_screen_active {
                    ui.colored_label(Color32::LIGHT_GRAY, "隐私屏已开启");
                }
                ui.add_space(12.);
                let list_height = (ui.available_height() - 64.).max(80.);
                match p.app_windows.as_ref() {
                    _ if p.app_waiting_unlock => {
                        ui.colored_label(Color32::LIGHT_GRAY, "远端已锁屏。在电脑上解锁后将自动继续。");
                        if !p.profile.watch && ui.button("临时显示桌面并解锁").clicked() {
                            send(p, Action::UnlockAppDesktop);
                            p.app_waiting_unlock = false;
                        }
                    }
                    Some(offer) if offer.windows.is_empty() => {
                        ui.colored_label(Color32::LIGHT_GRAY,
                            "没有可共享的窗口。请在被控端打开应用，再重新连接。");
                    }
                    Some(offer) if !self.app_window_choice_sent => {
                        let choice = self.window_grid(ui, offer, list_height);
                        if let Some(selection) = choice {
                            send(p, Action::ChooseAppWindow(selection));
                            self.picker_query.clear();
                            self.app_window_choice_sent = true;
                            self.picker_textures.clear();
                        }
                    }
                    _ => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.colored_label(Color32::LIGHT_GRAY, if self.app_window_choice_sent {
                                "正在打开所选窗口…"
                            } else if launch {
                                "正在查找应用窗口，未运行时会在对端启动…"
                            } else {
                                "正在读取被控端已打开的窗口…"
                            });
                        });
                    }
                }
                ui.add_space(8.);

            });
    }

    fn desktop_contents(
        &mut self,
        ui: &mut egui::Ui,
        gpu: &eframe::egui_wgpu::RenderState,
        p: &mut Panel,
        name: &str,
        mut record: impl FnMut(
            preferences::Profile,
            preferences::Profile,
            video::Settings,
            video::Settings,
        ),
    ) {
        // Snapshot BEFORE the floating toolbar handles the click. The old
        // snapshot was taken afterwards, losing most toolbar preference edits.
        let label = p.app_window_title.clone().unwrap_or_else(|| name.to_owned());
        let initialized = self.initialized;
        let before = self.profile(p);
        let mode = p.video.mode;
        let shell = self.session_toolbar(ui, p, &label);
        let mut after = self.profile(p);
        // Exiting full screen / emergency release resets mouse routing only
        // for this live session. It is not a preference change.
        if shell.released || shell.exited { after.mouse = before.mouse; }
        if initialized { Self::remember_session_edit(p, before, after, mode, &mut record); }
        if self.disconnect {
            self.release_input(ui, p);
            return;
        }
        self.track_app_viewport(ui, p);
        if p.switching && p.app_window_title.is_none() && p.video.started.is_some() {
            self.release_input(ui, p);
            self.surface.paint(ui, gpu, None);
            return;
        }
        if p.app_window {
            let stable = self.initialized && self.app_window_title_set == p.app_window_title;
            let before = self.profile(p);
            let mode = p.video.mode;
            self.app_window(ui, gpu, p, shell);
            if stable { let after=self.profile(p); Self::remember_session_edit(p, before, after, mode, &mut record); }
            return;
        }
        if p.app_park_requested || p.app_parked {
            self.release_input(ui, p);
            ui.centered_and_justified(|ui| {
                ui.colored_label(Color32::WHITE, "正在切换到远程应用…");
            });
            return;
        }
        if self.app_window_title_set.take().is_some() {
            self.initialized = false;
            self.surface.crop = Default::default();
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Title(format!("{name} · GDesk 远程桌面")));
        }
        self.follow_viewport(ui, p);
        let before = self.profile(p);
        let mode = p.video.mode;
        let initialized = self.initialized;
        self.video(ui, gpu, p, shell);
        if initialized { let after=self.profile(p); Self::remember_session_edit(p, before, after, mode, &mut record); }
    }

    fn remember_session_edit(
        p: &mut Panel, before: preferences::Profile, mut after: preferences::Profile,
        mode: video::Settings, record: &mut impl FnMut(preferences::Profile, preferences::Profile, video::Settings, video::Settings),
    ) {
        if p.requested_kind != Some(Kind::Desktop) { return; }
        // Android screen-sharing grants and app accessibility downgrades
        // remain session state; they must not rewrite a personal preference.
        if p.android_host || (p.app_window && !p.app_window_interactive) {
            after.watch = before.watch;
            after.mouse = before.mouse;
        }
        let current = p.video.mode;
        if p.app_window && !p.live_app_mode && mode==current && before.mode!=after.mode {
            p.profile.apply_session_delta(before,after);
            record(before,after,before.mode.unwrap_or(mode),after.mode.unwrap_or(current));
            return;
        }
        if before != after || mode != current {
            p.profile.apply_session_delta(before, after);
            if mode != current { p.profile.mode = Some(current.with_monitor(None)); }
            record(before, after, mode, current);
        }
    }

    fn session_toolbar(&mut self, ui: &egui::Ui, p: &mut Panel, name: &str) -> ToolbarFrame {
        if !self.toolbar_initialized {
            self.toolbar_initialized = true;
            self.toolbar_until = ui.input(|i| i.time) + 2.5;
            self.prefs = shortcuts::Preferences::load();
        }
        // Some window managers omit button-up after a capture/focus change. A
        // stale remote-down must not suppress local controls for the rest of the session.
        let lost_mouse = self.buttons.contains(&true)
            && ui.input(|i| {
                !i.pointer.any_down()
                    && !i
                        .events
                        .iter()
                        .any(|e| matches!(e, egui::Event::PointerButton { pressed: false, .. }))
            });
        let lost_touch = self.finger.is_some()
            && ui.input(|i| {
                !i.any_touches()
                    && !i
                        .events
                        .iter()
                        .any(|e| matches!(e, egui::Event::Touch { .. }))
            });
        if lost_mouse || lost_touch {
            self.release_input(ui, p);
        }
        let full = ui.input(|i| i.viewport().fullscreen.unwrap_or(false));
        if self.minimize_after_fullscreen {
            if full {
                ui.ctx().request_repaint_after(Duration::from_millis(50));
            } else {
                self.minimize_after_fullscreen = false;
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            }
        }
        let was_open = self.settings_panel.is_some() || egui::Popup::is_any_open(ui.ctx());
        #[cfg(windows)]
        let released = self.routing.take_release();
        #[cfg(target_os = "macos")]
        let released = ui.input(|i| i.modifiers.mac_cmd && i.key_pressed(Key::Escape));
        let exited = self.was_full && !full;
        self.was_full = full;
        let binding = |idx: usize| {
            let n = self.prefs.bindings[idx];
            n != 0
                && !self.picker_open
                && !self.app_switch_bar_active
                && !was_open
                && ui.input(|i| {
                    i.events.iter().any(|event| {
                        let egui::Event::Key {
                            key,
                            pressed: true,
                            repeat: false,
                            modifiers,
                            ..
                        } = event
                        else {
                            return false;
                        };
                        modifiers.is_none() && vk(*key) == Some(111 + n as u16)
                    })
                })
        };
        let hotkey = !p.app_window && binding(0) && !self.view_only;
        let toggle = binding(1);
        let hide = binding(2);
        if released || exited {
            self.hidden = false;
            self.game.policy = MousePolicy::Desktop;
        }
        if toggle {
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::Fullscreen(!full));
            self.settings_panel=None;
            self.quality_draft=None;
            egui::Popup::close_all(ui.ctx());
        }
        if hide {
            self.hidden = !self.hidden;
            self.settings_panel=None;
            egui::Popup::close_all(ui.ctx());
        }
        let bounds = ui.max_rect();
        let remote_drag = self.remote_dragging();
        let (now, pointer) = ui.input(|i| (i.time, i.pointer.hover_pos()));
        // Never pop up or hand focus to the floating toolbar while a remote
        // mouse/touch drag is in progress (e.g. dragging a remote window near the top edge).
        let reveal = |pos: egui::Pos2| bounds.x_range().contains(pos.x) && pos.y >= bounds.top() && pos.y <= bounds.top()+12.;
        let at_top = !remote_drag && (pointer.is_some_and(reveal) || ui.input(|i|i.events.iter().any(|e|matches!(e,egui::Event::PointerMoved(pos) if reveal(*pos)))));
        // Use the last actually painted toolbar for a delayed frame. Expiry is
        // not permission to hide a button being clicked on the currently visible frame.
        let on_visible_bar = !remote_drag && self.visible_toolbar_rect.is_some_and(|r| {
            pointer.is_some_and(|p|r.contains(p)) || ui.input(|i|i.events.iter().any(|e|matches!(e,egui::Event::PointerButton{pos,pressed:true,..} if r.contains(*pos))))
        });
        self.toolbar_until = toolbar_deadline(
            self.toolbar_until,
            now,
            released || exited || hide || was_open || on_visible_bar || at_top || self.window_press.is_some(),
        );
        let mut over_button = false;
        let suppress_toolbar =
            self.game.grabbed || (remote_drag && !was_open);
        {
            // An explicitly local emergency exit, independent of the current
            // video source, hover and full-screen capture. Never forward its down event.
            if ui.input_mut(|i| {
                i.consume_key(egui::Modifiers::CTRL | egui::Modifiers::ALT, Key::F12)
            }) {
                self.disconnect = true;
            }
        }
        if toolbar_visible(now, self.toolbar_until, self.hidden, suppress_toolbar) {
            let bar = self.floating_toolbar(ui, p, name, full, !remote_drag);
            let rect = bar.response.rect;
            self.visible_toolbar_rect=Some(rect);
            // Resolve ownership from where a press starts, not from the final
            // cursor position in this repaint. Preserve ownership through button-up.
            let mut owned = self.toolbar_pointer_down;
            ui.input(|i| {
                for event in &i.events {
                    match event {
                        egui::Event::PointerButton {
                            pos, pressed: true, ..
                        } if !remote_drag && rect.contains(*pos) => {
                            owned = true;
                            self.toolbar_pointer_down = true;
                        }
                        egui::Event::WindowFocused(false) => {
                            self.toolbar_pointer_down = false
                        }
                        _ => {}
                    }
                }
                if !i.pointer.any_down() {
                    self.toolbar_pointer_down = false;
                }
            });
            over_button = !remote_drag && (owned || pointer.is_some_and(|p| rect.contains(p)));
            self.toolbar_until = toolbar_deadline(self.toolbar_until, now, over_button);
            if !over_button && !was_open {
                ui.ctx().request_repaint_after(Duration::from_secs_f64(
                    (self.toolbar_until - now).max(0.0),
                ));
            }
        }
        if !toolbar_visible(now, self.toolbar_until, self.hidden, suppress_toolbar) {
            self.visible_toolbar_rect=None;
            self.window_press = None;
            self.toolbar_pointer_down = false;
        }
        ToolbarFrame {
            full,
            was_open,
            released,
            exited,
            hotkey,
            toggle,
            over_button: over_button || self.frame_owns_pointer,
        }
    }

    fn video(
        &mut self,
        ui: &mut egui::Ui,
        gpu: &eframe::egui_wgpu::RenderState,
        p: &mut Panel,
        shell: ToolbarFrame,
    ) {
        if !self.initialized {
            self.initialized = true;
            let profile = p.profile;
            self.view_only = profile.watch || (p.app_window && !p.app_window_interactive);
            self.remote_zoom = !p.app_window && profile.zoom;
            self.local_arrow = p.app_window || profile.arrow;
            self.show_stats = profile.stats;
            self.surface.set_pixel_exact(profile.layout == 0);
            self.content_aspect.set_enabled(profile.layout == 2);
            self.game.policy = if p.app_window { MousePolicy::Desktop } else { profile.mouse };
            self.game.gain = profile.gain;
            if !p.app_window && profile.color != tools::ColorMode::True {
                p.video.color = profile.color;
                send(p, Action::Color(profile.color));
            }

            p.view_only = self.view_only;
            if !p.android_host && (!p.app_window || p.audio_playback) {
                self.audio = profile.sound || std::env::args().any(|arg| arg == "--preview-audio");
                if self.audio {self.send_audio(p);}
            }
        }
        if p.android_host {
            self.view_only=!p.android_grant.controls(); p.view_only=self.view_only;
            self.game.policy=MousePolicy::Desktop;
        } else { self.initialize_protections(p); }
        let ToolbarFrame { full, was_open, released, exited, hotkey, toggle, over_button } = shell;
        let settings_was_open = self.settings_panel.is_some();
        if settings_was_open {self.session_settings_panel(ui,p);}
        let picking = self.picker_open;
        if picking { self.switch_picker(ui, p); }
        let menu_open = picking || p.switching || settings_was_open || self.settings_panel.is_some() || was_open || egui::Popup::is_any_open(ui.ctx());
        let focus = ui.input(|i| {
            i.viewport().focused.unwrap_or(i.focused)
                && !i.viewport().close_requested()
                && !i
                    .events
                    .iter()
                    .any(|e| matches!(e, egui::Event::WindowFocused(false)))
        });
        p.clip_copy.viewer_focused = focus;
        if !focus && p.clip_copy.active.is_some() {
            p.clip_copy.local_target = true;
        }
        let active = focus
            && !over_button
            && !self.app_switch_bar_active
            && !menu_open
            && !p.video.paused
            && !(p.app_window && p.video.blocked)
            && !self.view_only
            && !exited
            && !released
            && !toggle;
        #[cfg(windows)]
        let (native_paste_state, native_clipboard_keys) = touchpad_win::paste(focus && active && self.focused && !p.app_window
            && p.can_share_clipboard() && p.clip_lazy && !p.clip_closed && p.clipboard & clipboard::TEXT != 0);
        #[cfg(not(windows))]
        let (native_paste_state, native_clipboard_keys) = (0_u32,[0_u8;16]);

        #[cfg(windows)]
        let win_clipboard_keys = self.routing.take_clipboard_keys();
        #[cfg(not(windows))]
        let win_clipboard_keys: Vec<u16> = Vec::new();
        if !focus { self.explicit_paste = false; }
        let route_state = [focus, active, self.focused, over_button, menu_open, p.app_window,
            p.can_share_clipboard(), p.clip_lazy, p.clip_closed, p.clipboard & clipboard::TEXT != 0,
            p.controls.is_some(), p.app_focus_recovery, p.video.paused, p.video.blocked, self.view_only]
            .into_iter().enumerate().fold(0_u64, |n,(i,b)| n | (u64::from(b) << i))
            | (u64::from(native_paste_state & 0x0b) << 16);
        if self.paste_route_state != Some(route_state) {
            self.paste_route_state = Some(route_state);
            crate::trace("clipboard-route", route_state);
        }
        if native_paste_state & !0x0b != 0 {
            crate::trace("clipboard-native-event", u64::from(native_paste_state));
        }
        // Do not paste into another app or field after a slow transfer.
        if !active
            || !p.clip_lazy
            || p.clip_closed
            || ui.input(|i| i.pointer.any_pressed() || i.key_pressed(egui::Key::Escape))
        {
            p.paste_wait = None;
            p.paste_ready = None;
            self.deferred_chord = None;
        }
        // Hovering the toolbar must not make OS-level keyboard shortcuts
        // escape to the main machine while this fullscreen desktop has focus.
        // An opened menu/selector or lost focus still releases all routing.
        let shortcut_active = focus && !menu_open && !self.app_switch_bar_active
            && !p.video.paused && !p.video.blocked && !self.view_only && !p.app_window && !p.android_host
            && !exited && !released && !toggle;
        if !active {
            self.release_input_with_shortcuts(ui,p,shortcut_active);
        }
        #[cfg(windows)]
        let shortcut_full = full || ui.input(|i| i.viewport().maximized == Some(true));
        #[cfg(windows)]
        if shortcut_active {
            // A clipboard chord queued just before toolbar hover still goes
            // to the remote desktop. New chords while hovering bypass UI-only
            // clipboard scheduling rather than being silently discarded.
            if !active {
                for key in &win_clipboard_keys {
                    send_clipboard_chord(p,ClipboardChord::primary(*key,true),self.modifiers);
                }
            }
            self.hook_failed = !self.routing.enable(p,self.prefs,shortcut_full,self.modifiers[..3].try_into().unwrap(),active && self.focused);
        } else { self.routing.disable(); }
        if self.view_only {
            ui.colored_label(Color32::LIGHT_GRAY, if p.app_window {
                "仅观看 · 此窗口的远程输入已停用"
            } else {
                "仅观看 · 键鼠和剪贴板已停用"
            });
        }
        #[cfg(windows)]
        if self.hook_failed && active {
            ui.colored_label(Color32::LIGHT_GRAY, "系统快捷键不可用，按本地方式处理");
        }
        if p.video.paused {
            self.surface = Default::default();
            self.sample = None;
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() * 0.22);
                let title = if p.video.pause_reason==Some(video::CaptureIssue::DesktopAccess){
                    "被控端无权采集屏幕"
                }else if p.app_window {"所选窗口无法采集"}else{"画面采集中断，正在重试"};
                ui.heading(egui::RichText::new(title).color(Color32::WHITE));
                ui.colored_label(Color32::LIGHT_GRAY,match p.video.pause_reason {
                    Some(video::CaptureIssue::DesktopAccess) if p.mac_host=>"被控 Mac 拒绝屏幕录制。请在系统设置中重新授权，必要时重启 GDesk。",
                    Some(video::CaptureIssue::DesktopAccess)=>"无权采集桌面。请检查被控端桌面访问权限。",
                    Some(video::CaptureIssue::DesktopChanged)=>"被控端正在切换桌面，收到新画面后自动恢复。",
                    Some(video::CaptureIssue::Video) if p.app_window => "无法采集所选窗口。可以点「恢复控制」重试；若窗口已关闭，请重新选择。",
                    Some(video::CaptureIssue::Video) if p.mac_host=>"采集或编码失败，请检查被控 Mac 的显示器和 FFmpeg，解锁后可自动重试。",
                    Some(video::CaptureIssue::Video)=>"采集或编码失败，请检查被控端的 FFmpeg 和显示器，或重新安装 Windows 服务。",
                    None=>"请检查被控端采集权限和 FFmpeg。登录或 UAC 界面请连接 Windows 服务。",
                });
                if p.app_window && p.app_focus_recovery && !p.view_only
                    && p.remote_desktop_state != Some(protocol::app_window::DesktopState::Locked)
                    && ui.button("恢复控制").clicked()
                {
                    send(p, Action::AppRecoverFocus);
                }
            });
            return;
        }
        if p.switching {
            ui.ctx().request_repaint_after(Duration::from_millis(30));
        } else if p.video.blocked && p.app_focus_recovery {
            ui.horizontal_wrapped(|ui| {
                ui.label("远端窗口未取得焦点，输入已暂停。独立验证请从设备页打开远程桌面。");
                if !self.view_only && ui.button("恢复控制").clicked() {
                    send(p, Action::AppRecoverFocus);
                }
            });
        } else if p.video.blocked {
            ui.colored_label(
                Color32::from_rgb(184, 60, 20),
                if p.app_window {
                    "所选窗口当前无法接收输入。请将它置于前台并移开遮挡；Mac 被控端还需授予辅助功能权限。"
                } else {
                    "被控端拒绝输入。Mac 请检查辅助功能权限，Windows 请检查管理员权限。"
                },
            );
        }
        p.repaint = Some((ui.ctx().clone(), ui.ctx().viewport_id()));
        if p.spare.is_none() {
            p.spare = self.surface.take_spare();
        }
        let frame = p.frame.take();
        let epoch = if frame.is_some() { p.video.actual.app_epoch } else { p.app_presented_epoch };
        if p.app_focus_recovery && epoch != p.app_presented_epoch {
            self.release_input(ui, p);
            self.surface.crop = Default::default();
        }
        let Some(resp) = self.surface.paint(ui, gpu, frame) else {
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() * 0.4);
                ui.spinner();
                ui.colored_label(
                    Color32::LIGHT_GRAY,
                    if p.app_window {
                        "正在等待所选窗口的首帧…"
                    } else if p.screens.is_empty() {
                        "等待被控端响应，请在对方设备上确认连接请求…"
                    } else {
                        "已连接，正在等待首帧…"
                    },
                );
            });
            return;
        };
        p.app_presented_epoch = epoch;
        let (w, h, _, _) = video::profile(p.video.actual);
        let ctx = ui.ctx();
        let (normal, monitor) = ctx.input(|i| {
            let v = i.viewport();
            (
                !full && v.maximized != Some(true) && v.minimized != Some(true),
                v.monitor_size,
            )
        });
        if normal
            && !p.app_window && !self.fitted_window
            && let Some(monitor) = monitor
        {
            if p.profile.match_remote_display && p.profile.match_remote_window {
                // Do not resize the local window in response to a host mode
                // chosen from that window; this would create a feedback loop.
                self.fitted_window=true;
            } else if let Some(size) = window_size(p.video.actual.source_size.map(|[w,h]|(w as usize,h as usize)).unwrap_or((w,h)), ctx.pixels_per_point(), monitor) {
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
                self.fitted_window=true;
            }
        }
        let rect = resp.rect;
        self.content_aspect.sync(ctx,rect.size());
        if Self::desktop_allows_privacy(p) && let Some(err) = p.privacy_screen_error.as_deref() {
            let text = format!("隐私屏：{err}");
            let galley = ui.painter().layout_no_wrap(
                text,
                egui::FontId::proportional(14.),
                Color32::WHITE,
            );
            let banner = egui::Rect::from_center_size(
                rect.center_top() + egui::vec2(0., 68.),
                galley.size() + egui::vec2(24., 12.),
            );
            ui.painter()
                .rect_filled(banner, 6., Color32::from_rgba_unmultiplied(162, 42, 48, 220));
            ui.painter().galley(
                banner.min + egui::vec2(12., 6.),
                galley,
                Color32::WHITE,
            );
        }
        if let Some((at, message)) = p.switch_notice.as_ref() {
            if at.elapsed() < Duration::from_secs(8) {
                let galley = ui.painter().layout(message.clone(), egui::FontId::proportional(14.),
                    Color32::WHITE, (rect.width() - 48.).max(1.));
                let banner = egui::Rect::from_center_size(rect.center_top() + egui::vec2(0., 92.),
                    galley.size() + egui::vec2(20., 12.));
                ui.painter().rect_filled(banner, 6., Color32::from_rgba_unmultiplied(56, 47, 33, 235));
                ui.painter().galley(banner.min + egui::vec2(10., 6.), galley, Color32::WHITE);
            } else { p.switch_notice = None; }
        }
        let copy_notice = if p.clip_copy.deferred {
            Some("远端文件已复制，切回本机后取回".to_owned())
        } else if p.clip_copy.active.is_some() && p.clip_bulk_bytes > 0 {
            Some(format!("正在取回到本机 · {:.1} MiB", p.clip_bulk_bytes as f64 / 1_048_576.))
        } else if p.clip_copy.mirrored.is_some() && p.paste_wait.is_none() {
            Some(format!("正在同步到远端 · {:.1} MiB", p.clip_bulk_bytes as f64 / 1_048_576.))
        } else {
            p.clip_copy.notice.as_ref().filter(|(_, at)| at.elapsed() < Duration::from_secs(3))
                .map(|(message, _)| message.clone())
        };
        if let Some(message) = copy_notice {
            ui.painter().text(rect.center_top() + egui::vec2(0., 54.),
                egui::Align2::CENTER_TOP, message, egui::FontId::proportional(15.), Color32::WHITE);
        } else if p.paste_wait.is_some() {
            ui.painter().text(
                rect.center_top() + egui::vec2(0., 54.),
                egui::Align2::CENTER_TOP,
                if p.clip_bulk_busy {
                    format!("正在发送剪贴板 {:.1} MiB · Esc 取消", p.clip_bulk_bytes as f64 / 1_048_576.0)
                } else {
                    "正在发送剪贴板 · Esc 取消自动粘贴".into()
                },
                egui::FontId::proportional(15.),
                Color32::WHITE,
            );
        }
        let (time, count) = self
            .sample
            .get_or_insert_with(|| (Instant::now(), self.surface.draws()));
        let elapsed = time.elapsed();
        if elapsed >= Duration::from_secs(1) {
            let now = self.surface.draws();
            p.video.fps = (now - *count) as f64 / elapsed.as_secs_f64();
            *time = Instant::now();
            *count = now;
        }
        if self.show_stats {
            draw_status(ui, rect, &p.video);
        } else {
            let badge =
                egui::Rect::from_min_size(rect.max - egui::vec2(58., 34.), egui::vec2(48., 24.));
            ui.painter()
                .rect_filled(badge, 6., Color32::from_black_alpha(150));
            ui.painter().text(
                badge.center(),
                egui::Align2::CENTER_CENTER,
                p.video.path.label(),
                egui::FontId::proportional(12.),
                Color32::WHITE,
            );
        }
        if hotkey && active {
            self.game.policy = if self.game.grabbed {
                MousePolicy::Desktop
            } else {
                MousePolicy::Game
            };
        }
        let capture = self.game.wants_capture(
            p.video.cursor,
            !p.app_window && p.video.actual.relative_input && active && !over_button,
            resp.hovered() || hotkey,
        );
        if self.game.grabbed && !capture {
            self.release_input(ui, p);
            return;
        }
        self.game.capture(ui, p, &mut self.seq, capture);
        let allow_pointer = !menu_open && !over_button;
        if capture {
            ui.ctx().set_cursor_icon(egui::CursorIcon::None);
            if self
                .game
                .notice
                .is_some_and(|start| start.elapsed() < Duration::from_secs(2))
            {
                ui.painter().text(
                    rect.center_top() + egui::vec2(0., 20.),
                    egui::Align2::CENTER_TOP,
                    if cfg!(windows) {
                        "游戏鼠标已锁定    Pause 释放"
                    } else {
                        "游戏鼠标已锁定    ⌘ Esc 释放"
                    },
                    egui::FontId::proportional(16.),
                    Color32::WHITE,
                );
            }
        } else if allow_pointer && (resp.hovered() || self.buttons.contains(&true)) {
            let icon =
                if p.video.actual.target_cursor {
                    egui::CursorIcon::None
                } else if self.local_arrow || p.video.cursor == video::CursorShape::Hidden {
                    egui::CursorIcon::Default
                } else {
                    p.video.cursor.icon()
                };
            ui.ctx().set_cursor_icon(icon);
        }
        #[cfg(windows)]
        let native_gestures = touchpad_win::events(
            ui,
            rect,
            focus,
            allow_pointer && !capture && (active || self.view_only),
        );
        #[cfg(not(windows))]
        let native_gestures: [Option<egui::Event>; 0] = [];
        if focus && !menu_open && !over_button && !capture && (!self.remote_zoom || self.view_only)
        {
            ui.input(|i| {
                if let Some(pos) = i.pointer.hover_pos().filter(|p| rect.contains(*p)) {
                    for event in i.events.iter().chain(native_gestures.iter().flatten()) {
                        if let egui::Event::Zoom(factor) = event {
                            self.surface
                                .crop
                                .pinch((pos - rect.min) / rect.size(), *factor);
                        }
                    }
                }
            });
        }
        if !active {
            return;
        }
        if !self.focused {
            self.focused = true;
            self.blocked_modifiers =
                ui.input(|i| [i.modifiers.shift, i.modifiers.ctrl, i.modifiers.alt, i.modifiers.mac_cmd]);
            return;
        }
        let mut position = |pos: egui::Pos2, [x, y]: [u16; 2]| {
            self.seq += 1;
            if capture {
                return tools::Position {
                    seq: self.seq,
                    relative: true,
                    x,
                    y,
                };
            }
            let size = rect.size().max(egui::Vec2::splat(1.));
            let uv = ((pos - rect.min) / size).clamp(egui::Vec2::ZERO, egui::Vec2::ONE);
            let xy = self.surface.map_uv(uv) * 65535.;
            tools::Position {
                seq: self.seq,
                relative: false,
                x: xy.x.round() as u16,
                y: xy.y.round() as u16,
            }
        };
        let app_ime = (p.app_window && p.app_text_input) || p.android_host;
        if app_ime {
            let anchor = ui.input(|i| i.pointer.hover_pos()).filter(|pt| rect.contains(*pt)).unwrap_or(rect.center());
            ui.ctx().output_mut(|o| o.ime = Some(egui::output::IMEOutput {
                rect, cursor_rect: egui::Rect::from_min_size(anchor, egui::vec2(2., 18.)),
            }));
        }
        // The protocol only watches genuine target copy shortcuts on older hosts;
        // newer hosts detect clipboard generation changes themselves.
        let local_mac = cfg!(target_os = "macos");
        let copied = ui.input(|i| i.events.iter().any(|e| match e {
            egui::Event::Copy => ClipboardChord::consumed(67, i.modifiers, local_mac, None).native_copy(p.mac_host),
            egui::Event::Key { key: Key::C, pressed: true, modifiers, .. } =>
                local_mac && !p.mac_host && modifiers.ctrl && !modifiers.mac_cmd
                    && !modifiers.shift && !modifiers.alt,
            _ => false,
        })) || win_clipboard_keys.contains(&67) && p.mac_host
            || native_clipboard_keys.contains(&4) && !p.mac_host;
        if p.clip_copy.negotiated && p.clip_lazy && !p.app_window && copied
            && let Some(ticket) = clipboard::begin_remote_copy(p, clipboard::sequence()) {
            send(p, Action::WatchClipboardCopy(ticket));
        }
        let ready = p.paste_ready.take();
        let physical_ready = if ready.is_some() { self.deferred_chord.take().filter(|(seq,_)| ready == Some(*seq)) } else { None };
        let explicit_paste = std::mem::take(&mut self.explicit_paste);
        let mut deferred = None;
        let mut sync_off = false;
        ui.input(|i| {
            let now = Instant::now();
            self.paste_gesture.observe(i.modifiers, now);
            let inherited_modifiers = self.blocked_modifiers;
            for (idx, (vk, v)) in [
                (16, i.modifiers.shift),
                (17, i.modifiers.ctrl),
                (18, i.modifiers.alt),
                (91, i.modifiers.mac_cmd && !p.app_window),
            ]
            .into_iter()
            .enumerate()
            {
                if self.blocked_modifiers[idx] {
                    self.blocked_modifiers[idx] = v;
                    continue;
                }
                if v != self.modifiers[idx] {
                    send(p, Action::Key(vk, v));
                    self.modifiers[idx] = v;
                }
            }
            let route = |chord| send_clipboard_chord(p, chord, self.modifiers);
            // Pinch is a semantic zoom gesture, not a physical keyboard chord.
            let shortcut = |vk| route(ClipboardChord::primary(vk, p.mac_host));
            if ready.is_some_and(|seq| seq == clipboard::sequence()) {
                crate::trace("clipboard-paste-ready", 1);
                if let Some((_, chord)) = physical_ready { route(chord); }
            } else if ready.is_some() {
                crate::trace("clipboard-paste-ready", 0);
            }
            let mut pasted_this_frame = false;
            let mut paste = |chord: ClipboardChord| {
                if pasted_this_frame {
                    crate::trace("clipboard-paste-decision", 0);
                    return;
                }
                pasted_this_frame = true;
                let local_seq = clipboard::sequence();
                if chord.native_paste(p.mac_host) && p.clip_lazy && !p.clip_closed && !p.clip_copy.already_remote(local_seq) && clipboard::has_media() {
                    crate::trace("clipboard-paste-decision", 1);
                    deferred = Some((local_seq, chord));
                } else {
                    crate::trace("clipboard-paste-decision", 2);
                    if chord.native_paste(p.mac_host) && !p.clip_closed && !p.clip_lazy && p.can_share_clipboard() && p.clip_files
                        && !p.app_window && clipboard::has_media() {
                        sync_off = true;
                    }
                    route(chord);
                }
            };
            if explicit_paste { paste(ClipboardChord::primary(86, p.mac_host)); }
            for key in native_clipboard_keys.into_iter().take_while(|key| *key != 0) {
                match key {
                    1..=3 => {
                        crate::trace("clipboard-ui-paste", 1);
                        let chord = match key {
                            1 => ClipboardChord::primary(86, false),
                            2 => ClipboardChord::shift_insert(),
                            _ => ClipboardChord::primary(86, p.mac_host),
                        };
                        paste(chord);
                    }
                    4 => route(ClipboardChord { key: 45, mods: [false,true,false,false] }),
                    5 => route(ClipboardChord { key: 46, mods: [true,false,false,false] }),
                    _ => {}
                }
            }
            for key in win_clipboard_keys {
                let chord = ClipboardChord::primary(key, true);
                if key == 86 { paste(chord); } else { route(chord); }
            }
            let touch_frame = self.finger.is_some()
                || i.events
                    .iter()
                    .any(|e| matches!(e, egui::Event::Touch { .. }));
            let mut motion = None;
            for e in i.events.iter().chain(native_gestures.iter().flatten()) {
                use egui::Event::*;
                match e {
                    Zoom(factor)
                        if self.remote_zoom && allow_pointer && !capture && resp.hovered() =>
                    {
                        self.pinch += factor.clamp(0.5, 2.).ln();
                        if self.pinch.abs() >= 0.10 {
                            shortcut(if self.pinch > 0. { 187 } else { 189 });
                            self.pinch = 0.;
                        }
                    }
                    Ime(egui::ImeEvent::Preedit(text)) if app_ime => self.app_composing = !text.is_empty(),
                    Ime(egui::ImeEvent::Disabled) if app_ime => self.app_composing = false,
                    Ime(egui::ImeEvent::Commit(text)) if app_ime => {
                        self.app_composing = false;
                        if protocol::app_window::valid_app_text(text) {
                            send(p, if p.android_host { Action::AndroidText(text.clone()) } else { Action::AppText(text.clone()) });
                        }
                    }
                    Text(text) | Paste(text) if p.android_host && !self.app_composing => {
                        let also_ime = i.events.iter().any(|e| matches!(e, Ime(egui::ImeEvent::Commit(s)) if s == text));
                        if !also_ime && !text.is_empty() && text.len() <= 8192 {
                            send(p, Action::AndroidText(text.clone()));
                        }
                    }
                    Key { key, .. } if p.android_host && !matches!(key, egui::Key::Backspace | egui::Key::Enter | egui::Key::Escape) => {}
                    Key { pressed: true, .. } if app_ime && self.app_composing => {}
                    Copy => route(ClipboardChord::consumed(67, i.modifiers, local_mac, None)),
                    Cut => route(ClipboardChord::consumed(88, i.modifiers, local_mac,
                        (!local_mac && i.modifiers.shift && !i.modifiers.ctrl).then_some(46))),
                    Paste(_) => {
                        crate::trace("clipboard-ui-paste", 2);
                        self.paste_gesture.attempted = true;
                        let chord = if !local_mac && i.modifiers.shift && !i.modifiers.command {
                            ClipboardChord::shift_insert()
                        } else { ClipboardChord::consumed(86, i.modifiers, local_mac, None) };
                        paste(chord);
                    }
                    Touch { id, phase, pos, .. } if !capture => {
                        if *phase == egui::TouchPhase::Start
                            && self.finger.is_none()
                            && allow_pointer
                            && rect.contains(*pos)
                        {
                            self.finger = Some(gestures::Finger::start(*id, *pos, i.time));
                        } else if let Some(finger) = &mut self.finger
                            && finger.update(*id, *pos, *phase, i.time, |at, button| {
                                let point = position(at, self.game.total);
                                if let Some((button, down)) = button {
                                    motion = None;
                                    send(p, Action::Button(button, down, point));
                                } else {
                                    motion = Some(point);
                                }
                            })
                        {
                            self.finger = None;
                        }
                    }
                    PointerMoved(_) | PointerButton { .. } if touch_frame => {}
                    MouseMoved(delta) if capture => {
                        self.game.accumulate(*delta);
                        motion = Some(position(rect.center(), self.game.total));
                    }
                    PointerMoved(pos)
                        if !capture
                            && allow_pointer
                            && (rect.contains(*pos) || self.buttons.contains(&true)) =>
                    {
                        motion = Some(position(*pos, self.game.total));
                    }
                    PointerButton {
                        pos,
                        button,
                        pressed,
                        ..
                    } if (*button as usize) < 5 => {
                        let held = &mut self.buttons[*button as usize];
                        // A quick press and release can share a single repaint. Use
                        // the individual event position, not the final hover state.
                        if (*pressed && allow_pointer && (capture || rect.contains(*pos)))
                            || (!*pressed && *held)
                        {
                            motion = None;
                            *held = *pressed;
                            if *button == egui::PointerButton::Primary {
                                crate::trace("primary", u64::from(*pressed));
                            }
                            send(
                                p,
                                Action::Button(
                                    *button as u8,
                                    *pressed,
                                    position(*pos, self.game.total),
                                ),
                            )
                        }
                    }
                    MouseWheel { unit, delta, .. } if allow_pointer => {
                        if let Some(pos) = i
                            .pointer
                            .hover_pos()
                            .filter(|pos| capture || rect.contains(*pos))
                            && let Some(action) = self.scroll.convert(
                                *unit,
                                *delta,
                                p.enhanced,
                                p.mac_host,
                                position(pos, self.game.total),
                            )
                        {
                            motion = None;
                            send(p, action);
                        }
                    }
                    Key {
                        key,
                        physical_key,
                        pressed,
                        repeat,
                        modifiers,
                    } => {
                        let code = physical_key.and_then(|k| self.held_physical.get(&k).copied())
                            .or_else(|| event_vk(*key, *physical_key));
                        // macOS Control+V reaches us as a raw Key event rather than
                        // egui Paste. Only a Windows target treats it as clipboard paste.
                        if local_mac && !p.mac_host && *key == egui::Key::V {
                            if !*pressed && self.ctrl_paste_down {
                                self.ctrl_paste_down = false;
                                continue;
                            }
                            if *pressed && modifiers.ctrl && !modifiers.mac_cmd
                                && !modifiers.shift && !modifiers.alt {
                                if !*repeat && !self.ctrl_paste_down {
                                    self.ctrl_paste_down = true;
                                    paste(ClipboardChord::primary(86, false));
                                }
                                continue;
                            }
                        }
                        if let Some(do_paste) = self.paste_gesture.key(
                            *key, *pressed, *repeat, *modifiers,
                            code.is_some_and(|vk| self.held.contains(&vk)), now,
                        ) {
                            if do_paste {
                                crate::trace("clipboard-ui-paste", 3);
                                let chord = if *key == egui::Key::Insert { ClipboardChord::shift_insert() }
                                    else if *key == egui::Key::Paste { ClipboardChord::primary(86, p.mac_host) }
                                    else { ClipboardChord::consumed(86, *modifiers, local_mac, None) };
                                paste(chord);
                            }
                            continue;
                        }
                        if let Some(vk) = code {
                            if *pressed {
                                if (!*repeat
                                    && modifiers.is_none()
                                    && (112..=135).contains(&vk)
                                    && self.prefs.bindings.contains(&((vk - 111) as u8)))
                                    || (*repeat && !self.held.contains(&vk))
                                    || (modifiers.alt && matches!(vk, 9 | 115))
                                    || (modifiers.ctrl && vk == 27)
                                    || (modifiers.ctrl && modifiers.alt && vk == 46)
                                    || (modifiers.mac_cmd && p.app_window)
                                {
                                    continue;
                                }
                                self.held.insert(vk);
                                if let Some(physical) = physical_key {self.held_physical.insert(*physical, vk);}
                            } else {
                                if let Some(physical) = physical_key {self.held_physical.remove(physical);}
                                else {self.held_physical.retain(|_, held| *held != vk);}
                                if !self.held.remove(&vk) {continue;}
                            }
                            // A full Shift+; press/release may be coalesced into
                            // a frame whose final modifiers are already clear.
                            // Honor the actual key event, then restore the frame
                            // modifiers (also used by the clipboard paths).
                            let mut event_mods = [modifiers.shift, modifiers.ctrl, modifiers.alt,
                                modifiers.mac_cmd && !p.app_window];
                            for idx in 0..4 { if inherited_modifiers[idx] { event_mods[idx]=false; } }
                            emit_key_with_modifiers(vk, *pressed, event_mods, self.modifiers,
                                |key,down| send(p, Action::Key(key,down)));
                        }
                    }
                    _ => {}
                }
            }
            if let Some(pos) = motion {
                if let Some(tx) = &p.motion {
                    tx.send_replace(pos);
                } else if let (Some(tx), Some(epoch)) = (&p.app_motion, p.app_presented_epoch)
                    && !p.video.blocked
                {
                    tx.send_replace((epoch, pos));
                }
            }
        });
        if let Some((seq,chord)) = deferred {
            self.deferred_chord = Some((seq,chord));
            queue_remote_paste(p, seq);
        } else if sync_off {
            p.clip_copy.notice = Some(("本机剪贴板同步未开启，请在「剪贴板」开启同步".into(), Instant::now()));
        }
        #[cfg(windows)]
        if shortcut_active {
            self.hook_failed = !self.routing.enable(p, self.prefs, shortcut_full, self.modifiers[..3].try_into().unwrap(), true);
        }
    }
}
const HOME_WINDOW_MIN: [f32; 2] = [760., 500.];
const DESKTOP_WINDOW_MIN: [f32; 2] = [360., 240.];

fn usable_viewport(v: &egui::ViewportInfo) -> bool {
    v.fullscreen != Some(true) && v.maximized != Some(true) && v.minimized != Some(true)
}

fn recover_window(ctx: &egui::Context, minimum: [f32; 2], fallback: [f32; 2]) {
    let state = ctx.input(|i| {
        let v = i.viewport();
        if !usable_viewport(v) {
            return None;
        }
        recovery_size(v.inner_rect?.size(), v.monitor_size, minimum, fallback)
    });
    let id = egui::Id::new(("window-size-recovery", ctx.viewport_id()));
    const RETRY: Duration = Duration::from_millis(150);
    let now = Instant::now();
    let attempt = ctx.data_mut(|d| {
        if state.is_none() {
            d.remove::<(u8, Instant)>(id);
            return false;
        }
        let (count, last) = d.get_temp::<(u8, Instant)>(id).unwrap_or((0, now));
        if count < 2 && (count == 0 || now.duration_since(last) >= RETRY) {
            d.insert_temp(id, (count + 1, now));
            return true;
        }
        false
    });
    if let Some(size) = state.filter(|_| attempt) {
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
        ctx.request_repaint_after(RETRY);
    }
}

fn recovery_size(
    current: egui::Vec2,
    monitor: Option<egui::Vec2>,
    [min_w, min_h]: [f32; 2],
    [default_w, default_h]: [f32; 2],
) -> Option<egui::Vec2> {
    // Ignore tiny rounding differences from fractional Windows display scaling.
    let too_small = |size: f32, min: f32| !size.is_finite() || size < min - 2.;
    let (width_bad, height_bad) = (too_small(current.x, min_w), too_small(current.y, min_h));
    if !width_bad && !height_bad {
        return None;
    }
    let monitor = monitor?;
    let limit = available_window_size(monitor)?;
    let limit = limit.max(egui::vec2(min_w, min_h)).min(monitor);
    if limit.x < min_w || limit.y < min_h {
        return None;
    }
    Some(egui::vec2(
        if width_bad { default_w } else { current.x }.clamp(min_w, limit.x),
        if height_bad { default_h } else { current.y }.clamp(min_h, limit.y),
    ))
}

fn available_window_size(monitor: egui::Vec2) -> Option<egui::Vec2> {
    (monitor.x.is_finite() && monitor.y.is_finite() && monitor.x > 0. && monitor.y > 0.)
        .then_some(egui::vec2(monitor.x * 0.94, monitor.y * 0.88))
}

fn default_viewer_bounds(ppp:f32)->egui::Vec2 {
    if ppp>=1.5 {egui::vec2(1280.,720.)} else {egui::vec2(1920.,1080.)}
}
fn initial_viewer_size(ctx:&egui::Context)->Option<egui::Vec2>{
    let monitor=ctx.input(|i|i.viewport().monitor_size)?;
    let limit=available_window_size(monitor)?;
    let desired=default_viewer_bounds(ctx.pixels_per_point());
    Some(desired*(1.0_f32.min(limit.x/desired.x).min(limit.y/desired.y)))
}
fn window_size((w,h):(usize,usize),pixels_per_point:f32,monitor:egui::Vec2)->Option<egui::Vec2>{
    let limit=available_window_size(monitor)?;
    let [min_w,min_h]=DESKTOP_WINDOW_MIN;
    if w==0 || h==0 || !pixels_per_point.is_finite() || pixels_per_point<=0. || limit.x<min_w || limit.y<min_h{return None;}
    // Use points rather than the decoder's backing pixels divided by Retina
    // scale. Cap a high-resolution remote desktop at a useful initial size,
    // while smaller source desktops are not artificially enlarged.
    let frame=egui::vec2(w as f32,h as f32);
    let cap=default_viewer_bounds(pixels_per_point).min(limit);
    let factor=1.0_f32.min(cap.x/frame.x).min(cap.y/frame.y);
    let size=frame*factor;
    Some(egui::vec2(size.x.max(min_w),size.y.max(min_h)))
}

fn window_target(points:egui::Vec2,ppp:f32,native_scale:f32)->Option<[u32;3]>{
    if !ppp.is_finite() || ppp<=0. || !native_scale.is_finite() || native_scale<=0. {return None;}
    let pixels=points*ppp;
    if !pixels.x.is_finite() || !pixels.y.is_finite() || pixels.x<640. || pixels.y<360. || pixels.x>8192. || pixels.y>8192. {return None;}
    let even=|v:f32|((v/2.).round() as u32)*2;
    Some([even(pixels.x),even(pixels.y),(native_scale*100.).round() as u32])
}
fn initial_window_monitor(ctx:&egui::Context)->Option<[u32;3]>{
    let scale=ctx.input(|i|i.viewport().native_pixels_per_point)?;
    window_target(initial_viewer_size(ctx)?,ctx.pixels_per_point(),scale)
}
fn desired_monitor_target(ui:&egui::Ui,p:preferences::Profile)->Option<[u32;3]>{
    let ctx=ui.ctx();
    let target=if p.match_remote_window {
        let (rect,scale,minimized)=ctx.input(|i|(i.viewport().inner_rect,i.viewport().native_pixels_per_point,i.viewport().minimized==Some(true)));
        if minimized{return None;}
        window_target(rect?.size(),ctx.pixels_per_point(),scale?)
    } else {monitor_pixels(ctx)};
    target.map(|t|preferences::display_density_target(t,p.display_density))
}

#[test]
fn window_fits_decoded_frame_on_scaled_and_portrait_displays() {
    let monitor = egui::vec2(1920., 1080.);
    assert_eq!(
        window_size((1920, 1080), 2., monitor),
        Some(egui::vec2(1280., 720.))
    );
    for (w, h) in [(2160, 3840), (3840, 2160), (3440, 1440)] {
        let size = window_size((w, h), 1., monitor).unwrap();
        assert!(size.x <= monitor.x && size.y <= monitor.y);
        assert!((size.x / size.y - w as f32 / h as f32).abs() < 0.001);
    }
    assert_eq!(window_target(egui::vec2(1280.,720.),2.,2.),Some([2560,1440,200]));
    assert_eq!(window_target(egui::vec2(960.,540.),1.,1.),Some([960,540,100]));
    assert_eq!(window_target(egui::vec2(300.,200.),1.,1.),None);
    let small = egui::vec2(1366., 768.) / 1.5;
    let size = window_size((4096, 240), 1.5, small).unwrap();
    assert_eq!(size.y, DESKTOP_WINDOW_MIN[1]);
    assert!(size.x <= small.x);
    assert_eq!(window_size((1920, 1080), 0., small), None);
    assert_eq!(window_size((1920, 1080), 1., egui::Vec2::ZERO), None);
}

#[test]
fn window_recovery_repairs_strip_without_resizing_a_valid_window() {
    let monitor = Some(egui::vec2(1366., 768.) / 1.5);
    let repaired = recovery_size(
        egui::vec2(800., 12.),
        monitor,
        HOME_WINDOW_MIN,
        [1020., 700.],
    )
    .unwrap();
    assert_eq!(repaired.x, 800.);
    assert!(repaired.y >= 500. && repaired.y <= 512.);
    assert!(
        recovery_size(
            egui::vec2(359., 240.),
            monitor,
            DESKTOP_WINDOW_MIN,
            [1100., 720.]
        )
        .is_none()
    );
    assert!(
        recovery_size(
            egui::vec2(12., 640.),
            None,
            DESKTOP_WINDOW_MIN,
            [1100., 720.]
        )
        .is_none()
    );
}

fn monitor_pixels(ctx: &egui::Context) -> Option<[u32; 3]> {
    #[cfg(target_os = "macos")]
    {
        let zoom = ctx.zoom_factor().max(0.01);
        let center = ctx.input(|i| {
            let rect = i.viewport().outer_rect.or(i.viewport().inner_rect)?;
            let c = rect.center();
            Some([f64::from(c.x * zoom), f64::from(c.y * zoom)])
        });
        if let Some(target) = video::display_mode::local_monitor_pixels(center) {
            return Some(target);
        }
    }
    let ppp = ctx.pixels_per_point();
    ctx.input(|i| {
        let scale = i.viewport().native_pixels_per_point?;
        // egui-winit divides physical monitor.size() by pixels_per_point (zoom_factor * scale).
        let size = i.viewport().monitor_size? * ppp;
        (size.x >= 320. && size.y >= 240. && scale > 0. && ppp > 0.).then_some([
            size.x.round() as u32,
            size.y.round() as u32,
            (scale * 100.).round() as u32,
        ])
    })
}

// UI choices are reduced without changing the on-wire FPS whitelist. Stored
// legacy values remain active until the user intentionally chooses a new one.
const COMMON_FPS:[u32;4]=[15,30,60,120];
fn bitrate_at(position:i32)->u32 {
    let p=position.clamp(0,1000) as f32;
    if p<=500. {(1.+p*9./500.).round() as u32}
    else if p<=800. {(10.+(p-500.)*20./300.).round() as u32}
    else {(30.+(p-800.)*70./200.).round() as u32}
}
fn bitrate_position(rate:u32)->i32 {
    let v=rate.clamp(1,100) as f32;
    if v<=10. {((v-1.)*500./9.).round() as i32}
    else if v<=30. {(500.+(v-10.)*300./20.).round() as i32}
    else {(800.+(v-30.)*200./70.).round() as i32}
}
#[test]
fn segmented_bitrate_slider_reaches_every_integer(){
    for r in 1..=100 {assert_eq!(bitrate_at(bitrate_position(r)),r);}
    assert_eq!((bitrate_at(0),bitrate_at(500),bitrate_at(800),bitrate_at(1000)),(1,10,30,100));
}
pub(super) fn bitrate_control(ui:&mut egui::Ui,salt:&'static str,rate:&mut u32){
    let id=ui.id().with(salt);
    let remembered=ui.ctx().data_mut(|d|d.get_temp::<(u32,i32)>(id)).filter(|(original,_)|*original==*rate);
    let mut pos=remembered.map(|(_,p)|p).unwrap_or_else(||bitrate_position(*rate));
    ui.horizontal(|ui| {
        ui.label("码率上限");
        if ui.small_button("−").clicked(){*rate=rate.saturating_sub(1).clamp(1,100);pos=bitrate_position(*rate);ui.ctx().data_mut(|d|d.remove::<(u32,i32)>(id));}
        let displayed=if remembered.is_some(){bitrate_at(pos)}else{*rate};
        ui.monospace(format!("{displayed} Mbps"));
        if ui.small_button("+").clicked(){*rate=rate.saturating_add(1).clamp(1,100);pos=bitrate_position(*rate);ui.ctx().data_mut(|d|d.remove::<(u32,i32)>(id));}
    });
    let response=ui.scope(|ui|{
        ui.spacing_mut().slider_width=(ui.available_width()-6.).max(40.);
        ui.add(egui::Slider::new(&mut pos,0..=1000).show_value(false))
            .on_hover_text("1–100 Mbps")
    }).inner;
    if response.is_pointer_button_down_on() {
        ui.ctx().data_mut(|d|d.insert_temp(id,(*rate,pos)));
    }else if response.changed() || response.drag_stopped() || remembered.is_some(){
        *rate=bitrate_at(pos);ui.ctx().data_mut(|d|d.remove::<(u32,i32)>(id));
    }
}
fn segment_choices<T:Copy+PartialEq>(ui:&mut egui::Ui,selected:&mut T,choices:&[(T,&str)])->bool{
    if choices.is_empty(){return false;}
    let available=ui.available_width();let gap=ui.spacing().item_spacing.x;
    let font=egui::TextStyle::Button.resolve(ui.style());
    let min_width=choices.iter().map(|(_,label)|ui.painter().layout_no_wrap((*label).into(),font.clone(),ui.visuals().text_color()).size().x+2.*ui.spacing().button_padding.x).fold(45.,f32::max);
    let cols=(((available+gap)/(min_width+gap)).floor() as usize).clamp(1,choices.len());
    let width=((available-gap*(cols-1) as f32)/cols as f32).max(1.);
    let mut changed=false;
    ui.horizontal_wrapped(|ui|{
        for &(value,label) in choices{
            let response=ui.add_sized([width,32.],egui::Button::new(label).selected(*selected==value).corner_radius(6.));
            if response.clicked() && *selected!=value{*selected=value;changed=true;}
        }
    });
    changed
}
pub(super) fn native_gpu_controls(ui:&mut egui::Ui,mode:&mut video::Settings){
    let old=mode.controller_gpu_policy();let mut choice=old;
    ui.label("Windows GPU 编码").on_hover_text("自动优先适合的 Intel 局域网 H.264；实验可尝试其他显卡，异常自动回退。");
    let choices=video::NativeGpuPolicy::ALL.map(|policy|(policy,policy.label()));
    if segment_choices(ui,&mut choice,&choices){*mode=mode.with_gpu_policy(choice);}
}
pub(super) fn resolution_controls(ui:&mut egui::Ui,mode:&mut video::Settings){
    let width=((ui.available_width()-3.*ui.spacing().item_spacing.x)/4.).max(1.);
    ui.horizontal(|ui|{
        for &size in video::TARGET_SIZES{
            let preset=mode.preset(size).with_monitor(mode.monitor);
            let label=match size{8=>"2K",11=>"4K",_=>resolution_choice(preset)};
            if ui.add_sized([width,32.],egui::Button::new(label).selected(mode.size==size).corner_radius(6.)).on_hover_text(resolution_choice(preset)).clicked(){*mode=preset;}
        }
    });
}
pub(super) fn fps_controls(ui:&mut egui::Ui,fps:&mut u32){
    let width=((ui.available_width()-3.*ui.spacing().item_spacing.x)/4.).max(1.);
    ui.horizontal(|ui|{
        for value in COMMON_FPS{
            let response=ui.add_sized([width,32.],egui::Button::new(format!("{value}")).selected(*fps==value).corner_radius(6.));
            if response.clicked(){*fps=value;}
            #[cfg(test)] ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new(("qa-session-fps",value)),response.rect));
        }
    });
    if !COMMON_FPS.contains(fps){ui.label(format!("当前 {fps} FPS · 自定义"));}
}
pub(super) fn codec_controls(ui:&mut egui::Ui,hevc:&mut bool){
    ui.label("编码");segment_choices(ui,hevc,&[(false,"H.264"),(true,"H.265")]);
}

pub(super) fn density_menu(ui:&mut egui::Ui,setting:&mut u16) {
    ui.label("显示缩放");
    ui.horizontal_wrapped(|ui|{
        for percent in preferences::DISPLAY_DENSITIES {
            ui.selectable_value(setting,percent,preferences::display_density_label(percent));
        }
    });
}

fn resolution_choice(mode: video::Settings) -> &'static str {
    match mode.size {
        8 => "2K（1440p）",
        11 => "4K（2160p）",
        i => video::SIZES[i as usize].2,
    }
}

fn resolution(mode: video::Settings) -> String {
    let (w, h, _, _) = video::profile(mode);
    format!("{w}×{h}")
}
fn codec(mode: video::Settings) -> &'static str {
    if mode.hevc { "H.265" } else { "H.264" }
}
fn draw_status(ui: &egui::Ui, rect: egui::Rect, status: &video::Status) {
    let Some(start) = status.started else { return };
    let secs = start.elapsed().as_secs();
    let rate = if status.mbps < 1.0 {
        format!("{:.0} Kbps", status.mbps * 1000.)
    } else {
        format!("{:.1} Mbps", status.mbps)
    };
    let fields = [
        format!("{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60),
        status.path.label().to_owned(),
        format!("{:.0} fps", status.fps),
        rate,
        format!("{} ms", status.rtt.as_millis()),
        status
            .delay_ms
            .map(|x| format!("{x} ms frm"))
            .unwrap_or_else(|| "— ms frm".into()),
        resolution(status.actual),
    ];
    // This is a paint-only layer. It never claims pointer events.
    let painter = ui.painter().with_clip_rect(rect);
    let base_font = egui::FontId::monospace(11.);
    let base_galleys: Vec<_> = fields
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let color = if i == 1 {
                Color32::from_rgb(146, 241, 216)
            } else {
                Color32::WHITE
            };
            painter.layout_no_wrap(s.clone(), base_font.clone(), color)
        })
        .collect();
    let width = base_galleys
        .iter()
        .map(|g| g.size().x)
        .fold(70.0, f32::max);
    let size = egui::vec2(width + 14., 115.);
    let scale = ((rect.width() - 8.) / size.x)
        .min((rect.height() - 8.) / size.y)
        .clamp(0., 1.);
    if scale == 0. {
        return;
    }
    let panel =
        egui::Rect::from_min_size(rect.max - (size + egui::vec2(8., 8.)) * scale, size * scale);
    painter.rect_filled(panel, 5., Color32::from_black_alpha(132));
    if (scale - 1.0).abs() < 0.001 {
        for (i, galley) in base_galleys.into_iter().enumerate() {
            let pos = egui::pos2(
                panel.left() + 7.,
                panel.top() + (12.5 + 15. * i as f32) - galley.size().y * 0.5,
            );
            painter.galley(pos, galley, Color32::WHITE);
        }
    } else {
        for (i, value) in fields.into_iter().enumerate() {
            let color = if i == 1 {
                Color32::from_rgb(146, 241, 216)
            } else {
                Color32::WHITE
            };
            painter.text(
                egui::pos2(
                    panel.left() + 7. * scale,
                    panel.top() + (12.5 + 15. * i as f32) * scale,
                ),
                egui::Align2::LEFT_CENTER,
                value,
                egui::FontId::monospace(11. * scale),
                color,
            );
        }
    }
}
fn vk(k: Key) -> Option<u16> {
    let n = k.name();
    if n.len() == 1 && n.as_bytes()[0].is_ascii_alphanumeric() {
        return Some(n.as_bytes()[0] as u16);
    }
    Some(match k {
        Key::Enter => 13,
        Key::Backspace => 8,
        Key::Tab => 9,
        Key::Space => 32,
        Key::Escape => 27,
        Key::ArrowLeft => 37,
        Key::ArrowUp => 38,
        Key::ArrowRight => 39,
        Key::ArrowDown => 40,
        Key::Delete => 46,
        Key::Insert => 45,
        Key::Home => 36,
        Key::End => 35,
        Key::PageUp => 33,
        Key::PageDown => 34,
        Key::Comma => 188,
        Key::Period => 190,
        Key::Minus => 189,
        Key::Slash | Key::Questionmark => 191,
        Key::Semicolon | Key::Colon => 186,
        Key::Equals | Key::Plus => 187,
        Key::Backslash | Key::Pipe => 220,
        Key::OpenBracket | Key::OpenCurlyBracket => 219,
        Key::CloseBracket | Key::CloseCurlyBracket => 221,
        Key::Exclamationmark => 49,
        Key::Quote => 222,
        Key::Backtick => 192,
        _ => 111 + n.strip_prefix('F')?.parse::<u16>().ok()?,
    })
}
// Keep logical keyboard layout/shortcut semantics. Egui can report Colon
// instead of Semicolon or Plus instead of Equals; both aliases map to the
// corresponding OEM key. Use the physical key as a fallback when necessary
// and separately retain it for matching key-up. NumpadAdd is a distinct key.
fn event_vk(key: Key, physical: Option<Key>) -> Option<u16> {
    if physical == Some(Key::Plus) { return Some(107); } // egui maps NumpadAdd to Plus
    vk(key).or_else(|| physical.and_then(vk))
}

fn emit_key_with_modifiers(key:u16, pressed:bool, event:[bool;4], frame:[bool;4],
                           mut emit:impl FnMut(u16,bool)) {
    for (i,modifier) in MODIFIERS.into_iter().enumerate() {
        if event[i] != frame[i] { emit(modifier,event[i]); }
    }
    emit(key,pressed);
    for (i,modifier) in MODIFIERS.into_iter().enumerate().rev() {
        if event[i] != frame[i] { emit(modifier,frame[i]); }
    }
}

#[cfg(test)]
mod display_menu_tests {
    use super::*;
    #[test]
    fn display_options_are_per_monitor_and_unsupported_replies_are_ignored(){
        let mut p=Panel::default();
        p.screens=vec![(7,"屏幕 1".into()),(42,"屏幕 2".into())];
        let options=|index|crate::video::DisplayOptions{index,current:Some([1920,1080,125]),initial:None,modes:vec![[1920,1080,125]],message:None};
        assert!(!p.record_display_options(options(7)));
        p.display_options_supported=true;
        let (tx,mut rx)=tokio::sync::mpsc::unbounded_channel();
        p.controls=Some(tx);
        View::request_monitor_options(&mut p,42);
        assert!(matches!(rx.try_recv(),Ok(Action::DisplayOptions(42))));
        assert!(p.display_requests.contains_key(&42));
        assert!(!p.record_display_options(options(8)));
        assert!(p.record_display_options(options(42)));
        assert!(!p.display_requests.contains_key(&42));
        assert_eq!(p.display_options.get(&42).unwrap().current,Some([1920,1080,125]));
        assert!(!p.display_options.contains_key(&7));
    }
    fn frame(ctx:&egui::Context,view:&mut View,p:&mut Panel,events:Vec<egui::Event>){let _=ctx.run(egui::RawInput{screen_rect:Some(egui::Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(800.,840.))),events,..Default::default()},|ctx|{egui::CentralPanel::default().show(ctx,|ui|view.session_settings_panel(ui,p));});}
    fn click(ctx:&egui::Context,view:&mut View,p:&mut Panel,id:egui::Id){let rect:egui::Rect=ctx.data(|d|d.get_temp(id)).unwrap();let pos=rect.center();frame(ctx,view,p,vec![egui::Event::PointerMoved(pos)]);for pressed in [true,false]{frame(ctx,view,p,vec![egui::Event::PointerMoved(pos),egui::Event::PointerButton{pos,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE}]);}frame(ctx,view,p,vec![]);}
    #[test]
    fn more_grid_opens_only_requested_panel(){
        let ctx=egui::Context::default();let mut view=View{settings_panel:Some(SessionPanel::More),..Default::default()};let mut p=Panel::default();
        for _ in 0..3{frame(&ctx,&mut view,&mut p,vec![]);}
        click(&ctx,&mut view,&mut p,egui::Id::new(("qa-more-tool",4u8)));
        assert_eq!(view.settings_panel,Some(SessionPanel::Quality));
        view.settings_panel=Some(SessionPanel::More);
        for _ in 0..3{frame(&ctx,&mut view,&mut p,vec![]);}
        click(&ctx,&mut view,&mut p,egui::Id::new(("qa-more-tool",9u8)));
        assert_eq!(view.settings_panel,Some(SessionPanel::Diagnostics));
    }
    #[test]
    fn more_grid_all_rows_are_visible_and_input_uses_same_panel(){
        let ctx=egui::Context::default();let mut view=View{settings_panel:Some(SessionPanel::More),settings_anchor:Some(egui::Rect::from_min_size(egui::pos2(400.,10.),egui::vec2(36.,30.))),visible_tools:vec![1,2,3],..Default::default()};
        let mut p=Panel::default();p.enhanced=true;p.clipboard=clipboard::TEXT;p.owner_desktop=true;p.clip_files=true;
        for _ in 0..4{frame(&ctx,&mut view,&mut p,vec![]);}
        let body:egui::Rect=ctx.data(|d|d.get_temp(egui::Id::new("qa-session-body"))).unwrap();
        let ids=[4u8,5,6,7,8,9];
        let rects:Vec<egui::Rect>=ids.iter().map(|id|ctx.data(|d|d.get_temp(egui::Id::new(("qa-more-tool",*id)))).unwrap()).collect();
        for r in &rects{assert!(body.expand(1.).contains_rect(*r),"Tile {r:?} clipped by {body:?}");}
        for (i,a) in rects.iter().enumerate(){for b in rects.iter().skip(i+1){assert!(!a.intersects(*b));}}
        click(&ctx,&mut view,&mut p,egui::Id::new(("qa-more-tool",7u8)));
        assert_eq!(view.settings_panel,Some(SessionPanel::Input));
    }
    #[test]
    fn more_grid_reopens_without_losing_rows_at_real_window_sizes(){
        let ctx=egui::Context::default();
        let mut view=View{visible_tools:vec![1,2,3],..Default::default()};
        let mut p=Panel::default();p.owner_desktop=true;p.enhanced=true;p.clipboard=clipboard::TEXT;p.clip_files=true;p.clip_copy.offers=true;
        for (w,h) in [(800.,600.),(485.,241.),(800.,600.),(640.,360.),(485.,241.),(323.,161.),(1018.,698.)]{
            view.settings_anchor=Some(egui::Rect::from_min_size(egui::pos2(w*0.58,5.),egui::vec2(32.,30.)));
            for target in [Some(SessionPanel::More),Some(SessionPanel::Clipboard),None,Some(SessionPanel::More),None,Some(SessionPanel::More)] {
                view.settings_panel=target;
                for _ in 0..5 {
                    let _=ctx.run(egui::RawInput{screen_rect:Some(egui::Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(w,h))),..Default::default()},|ctx|{
                        egui::CentralPanel::default().show(ctx,|ui|view.session_settings_panel(ui,&mut p));
                    });
                }
                if target==Some(SessionPanel::More){
                    let body:egui::Rect=ctx.data(|d|d.get_temp(egui::Id::new("qa-session-body"))).unwrap();
                    let modal:egui::Rect=ctx.data(|d|d.get_temp(egui::Id::new("qa-session-modal"))).unwrap();
                    assert!(modal.bottom()<=h+1. && modal.right()<=w+1.,"popup outside viewport {w}x{h}: {modal:?}");
                    for id in [4u8,5,6,7,8,9]{
                        let r:egui::Rect=ctx.data(|d|d.get_temp(egui::Id::new(("qa-more-tool",id)))).unwrap();
                        assert!(body.expand(1.).contains_rect(r),"{w}x{h} More reopened: tile {id} {r:?} clipped by {body:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn modern_clipboard_hides_compatibility_actions(){
        let ctx=egui::Context::default();
        let mut view=View{settings_panel:Some(SessionPanel::Clipboard),..Default::default()};
        let mut p=Panel::default();p.enhanced=true;p.clipboard=clipboard::TEXT;p.owner_desktop=true;p.clip_files=true;p.clip_copy.offers=true;
        let manual=egui::Id::new(("qa-clip-manual","发送到远端"));
        for _ in 0..3{frame(&ctx,&mut view,&mut p,vec![]);}
        assert!(ctx.data(|d|d.get_temp::<egui::Rect>(manual)).is_none());
        p.clip_copy.offers=false;
        for _ in 0..3{frame(&ctx,&mut view,&mut p,vec![]);}
        assert!(ctx.data(|d|d.get_temp::<egui::Rect>(manual)).is_some());
    }
    #[test]
    fn old_shortcut_preferences_keep_default_toolbar(){
        let prefs:crate::shortcuts::Preferences=serde_json::from_str(r#"{"policy":"Remote","bindings":[8,11,12]}"#).unwrap();
        assert_eq!(prefs.toolbar,[1,2,3]);assert_eq!(prefs.bindings,[8,11,12]);
    }
    #[test]
    fn quality_menu_keeps_open_and_batches_actual_fps_choices(){
        let ctx=egui::Context::default();let mut view=View{settings_panel:Some(SessionPanel::Quality),..Default::default()};let mut p=Panel::default();p.video.mode.fps=30;
        let (tx,mut rx)=tokio::sync::mpsc::unbounded_channel();p.controls=Some(tx);
        for _ in 0..3 {frame(&ctx,&mut view,&mut p,vec![]);}
        click(&ctx,&mut view,&mut p,egui::Id::new(("qa-session-fps",60u32)));
        assert_eq!(view.settings_panel,Some(SessionPanel::Quality));assert_eq!(p.video.mode.fps,30);assert!(rx.try_recv().is_err());
        click(&ctx,&mut view,&mut p,egui::Id::new("qa-apply-quality"));
        assert_eq!(p.video.mode.fps,60);assert_eq!(view.settings_panel,Some(SessionPanel::Quality));assert!(matches!(rx.try_recv(),Ok(Action::Mode(m)) if m.fps==60));assert!(rx.try_recv().is_err());
    }
    #[test]
    fn legacy_app_quality_saves_only_for_next_connection(){
        let mut view=View::default();let mut p=Panel::default();p.app_window=true;p.requested_kind=Some(Kind::Desktop);p.live_app_mode=false;
        let (tx,mut rx)=tokio::sync::mpsc::unbounded_channel();p.controls=Some(tx);let before=view.profile(&p);let mode=p.video.mode;
        view.quality_draft=Some(video::Settings{fps:30,rate:3,..mode});view.apply_quality(&mut p);
        assert_eq!(p.video.mode,mode);assert!(rx.try_recv().is_err());let after=view.profile(&p);let mut seen=None;
        View::remember_session_edit(&mut p,before,after,mode,&mut |_,_,_,next|seen=Some(next));assert_eq!(seen.unwrap().rate,3);
    }
    #[test]
    fn anchored_session_header_never_overlaps_body(){
        for (width,height,scale) in [(800.,840.,1.),(640.,480.,1.25),(420.,270.,1.5),(1280.,720.,2.)]{
            let ctx=egui::Context::default();ctx.set_pixels_per_point(scale);
            let mut view=View{settings_anchor:Some(egui::Rect::from_min_size(egui::pos2(width*0.5,12.),egui::vec2(38.,28.))),..Default::default()};
            let mut p=Panel::default();p.owner_desktop=true;p.display_options_supported=true;
            p.screens=vec![(0,"屏幕 1 (主屏) · 3840×2160".into()),(1,"屏幕 2 · 2560×1440".into())];p.video.actual.screen_index=Some(0);
            p.enhanced=true;p.clipboard=clipboard::TEXT;p.clip_files=true;
            for panel in [SessionPanel::More,SessionPanel::Monitors,SessionPanel::Clipboard,SessionPanel::Layout,SessionPanel::Quality,SessionPanel::Protection,SessionPanel::Audio,SessionPanel::Input,SessionPanel::Diagnostics]{
                view.settings_panel=Some(panel);
                for _ in 0..4{
                    let _=ctx.run(egui::RawInput{screen_rect:Some(egui::Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(width,height))),..Default::default()},|ctx|{
                        egui::CentralPanel::default().show(ctx,|ui|view.session_settings_panel(ui,&mut p));
                    });
                }
                let head:egui::Rect=ctx.data(|d|d.get_temp(egui::Id::new("qa-session-header"))).unwrap();
                let body:egui::Rect=ctx.data(|d|d.get_temp(egui::Id::new("qa-session-body"))).unwrap();
                assert!(body.top()>=head.bottom(),"{panel:?} @ {width}x{height} scale {scale}: header {head:?} overlaps body {body:?}");
                assert!(head.height()>=28. && body.height()>0.);
            }
        }
    }
    #[test]
    fn monitor_expand_and_resolution_list_keep_parent_open(){
        let ctx=egui::Context::default();let mut view=View{settings_panel:Some(SessionPanel::Monitors),..Default::default()};let mut p=Panel::default();p.owner_desktop=true;p.display_options_supported=true;p.screens=vec![(7,"Screen 1".into()),(42,"Screen 2".into())];p.video.actual.screen_index=Some(7);
        let (tx,mut rx)=tokio::sync::mpsc::unbounded_channel();p.controls=Some(tx);
        for _ in 0..3{frame(&ctx,&mut view,&mut p,vec![]);}
        click(&ctx,&mut view,&mut p,egui::Id::new(("qa-monitor-expand",42u32)));assert_eq!(view.settings_panel,Some(SessionPanel::Monitors));assert_eq!(view.monitor_expanded,Some(42));assert!(matches!(rx.try_recv(),Ok(Action::DisplayOptions(42))));
        assert!(p.record_display_options(crate::video::DisplayOptions{index:42,current:Some([1920,1080,100]),initial:Some([1920,1080,100]),modes:vec![[1920,1080,100],[2560,1440,100],[2560,1440,150]],message:None}));
        for _ in 0..3{frame(&ctx,&mut view,&mut p,vec![]);}
        click(&ctx,&mut view,&mut p,egui::Id::new(("qa-monitor-resolution",42u32)));assert_eq!(view.settings_panel,Some(SessionPanel::Monitors));assert!(!egui::Popup::is_any_open(&ctx));
        click(&ctx,&mut view,&mut p,egui::Id::new(("qa-monitor-mode",42u32,2560u32,1440u32)));assert_eq!(view.settings_panel,Some(SessionPanel::Monitors));assert_eq!(view.monitor_expanded,Some(42));
        click(&ctx,&mut view,&mut p,egui::Id::new(("qa-monitor-apply",42u32)));assert_eq!(view.settings_panel,Some(SessionPanel::Monitors));assert!(view.monitor_manual.contains(&42));
        assert!(std::iter::from_fn(||rx.try_recv().ok()).any(|a|matches!(a,Action::SetDisplayMode{index:42,target:Some([2560,1440,100])})));
        for _ in 0..10{
            click(&ctx,&mut view,&mut p,egui::Id::new(("qa-monitor-expand",42u32)));assert_eq!(view.monitor_expanded,None);
            click(&ctx,&mut view,&mut p,egui::Id::new(("qa-monitor-expand",42u32)));assert_eq!(view.monitor_expanded,Some(42));assert_eq!(view.settings_panel,Some(SessionPanel::Monitors));
        }
    }

}

#[cfg(test)]
mod game_tests {
    use super::*;

    #[test]
    fn shifted_punctuation_uses_physical_key_and_named_fallback() {
        for (logical,physical,code) in [
            (Key::Colon,Key::Semicolon,186), (Key::Questionmark,Key::Slash,191),
            (Key::Pipe,Key::Backslash,220), (Key::OpenCurlyBracket,Key::OpenBracket,219),
            (Key::CloseCurlyBracket,Key::CloseBracket,221), (Key::Plus,Key::Equals,187),
            (Key::Exclamationmark,Key::Num1,49),
        ] {
            assert_eq!(event_vk(logical,Some(physical)),Some(code));
            assert_eq!(event_vk(logical,None),Some(code));
            assert_eq!(event_vk(physical,Some(physical)),Some(code));
        }
        assert_eq!(event_vk(Key::Plus,Some(Key::Plus)),Some(107));
        // Logical letters remain layout-aware (e.g. Dvorak or AZERTY).
        assert_eq!(event_vk(Key::A,Some(Key::Q)),Some(65));
        assert_eq!(event_vk(Key::Colon,Some(Key::Period)),Some(186));
    }
    #[test]
    fn quick_shift_semicolon_keeps_event_shift_even_if_frame_is_unshifted() {
        let mut actions=Vec::new();
        let vk=event_vk(Key::Colon,Some(Key::Semicolon)).unwrap();
        emit_key_with_modifiers(vk,true,[true,false,false,false],[false;4],|k,d|actions.push((k,d)));
        emit_key_with_modifiers(vk,false,[false;4],[false;4],|k,d|actions.push((k,d)));
        assert_eq!(actions,[(16,true),(186,true),(16,false),(186,false)]);
        actions.clear();
        emit_key_with_modifiers(vk,true,[true,false,false,false],[true,false,false,false],|k,d|actions.push((k,d)));
        assert_eq!(actions,[(186,true)]);
    }

    #[test]
    fn clipboard_physical_chords_keep_ctrl_and_meta_distinct() {
        let none = egui::Modifiers::NONE;
        let ctrl = ClipboardChord::consumed(86, none, false, None);
        let meta = ClipboardChord::consumed(86, none, true, None);
        assert_eq!(ctrl.mods, [false,true,false,false]);
        assert_eq!(meta.mods, [false,false,false,true]);
        assert!(ctrl.native_paste(false));
        assert!(!ctrl.native_paste(true));
        assert!(meta.native_paste(true));
        assert!(!meta.native_paste(false));
        assert!(ClipboardChord::shift_insert().native_paste(false));
        assert!(!ClipboardChord::shift_insert().native_paste(true));
        let shifted = ClipboardChord::consumed(86, egui::Modifiers { shift: true, ..none }, false, None);
        assert!(!shifted.native_paste(false));
        assert!(ClipboardChord::primary(67, true).native_copy(true));
        assert!(!ClipboardChord::primary(67, false).native_copy(true));

        // Actual control-channel action sequence, not only chord classification.
        for (host_mac, chord, modifier) in [(true, ctrl, 17), (false, meta, 91)] {
            for already_down in [false,true] {
                let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
                let panel = Panel { mac_host: host_mac, controls: Some(tx), ..Default::default() };
                let mut held = [false;4];
                held[if modifier == 17 { 1 } else { 3 }] = already_down;
                send_clipboard_chord(&panel, chord, held);
                if !already_down { assert!(matches!(rx.try_recv(), Ok(Action::Key(k,true)) if k == modifier)); }
                assert!(matches!(rx.try_recv(), Ok(Action::Key(86,true))));
                assert!(matches!(rx.try_recv(), Ok(Action::Key(86,false))));
                if !already_down { assert!(matches!(rx.try_recv(), Ok(Action::Key(k,false)) if k == modifier)); }
                assert!(rx.try_recv().is_err());
            }
        }
    }

    #[test]
    fn clipboard_media_only_paste_handles_release_order_and_normal_keys() {
        let now = Instant::now();
        let cmd = egui::Modifiers { command: true, ..Default::default() };
        let none = egui::Modifiers::default();
        let mut g = PasteGesture::default();
        // Media-only winit shortcut: down is swallowed, modifiers may release first.
        g.observe(cmd, now);
        assert_eq!(g.key(Key::V, false, false, none, false, now + Duration::from_millis(30)), Some(true));

        // Native Paste event already requested the paste; its release is not a second one.
        g.observe(cmd, now);
        g.attempted = true;
        assert_eq!(g.key(Key::V, false, false, none, false, now + Duration::from_millis(30)), Some(false));

        g.observe(cmd, now);
        assert_eq!(g.key(Key::V, true, false, none, false, now), None);
        assert_eq!(g.key(Key::V, false, false, none, true, now), None);
        assert_eq!(g.key(Key::V, false, false, none, false, now + Duration::from_secs(1)), None);

        // Losing focus resets observations before another viewport receives key-up.
        let mut g = PasteGesture::default();
        assert_eq!(g.key(Key::V, false, false, none, false, now), None);

        if cfg!(windows) {
            let shift = egui::Modifiers { shift: true, ..Default::default() };
            g.observe(shift, now);
            assert_eq!(g.key(Key::Insert, false, false, none, false, now + Duration::from_millis(20)), Some(true));
            assert_eq!(vk(Key::Insert), Some(45));
        }
    }

    #[test]
    fn clipboard_paste_waits_for_matching_background_transfer() {
        use clipboard::Request;
        let mut p = Panel { clip_bulk: true, clip_lazy: true, ..Default::default() };
        assert!(clipboard::queue_bulk(&mut p, Request::Mirror(42)));
        p.clip_copy.mirrored = Some(42);
        let epoch = p.clip_bulk_epoch;
        queue_remote_paste(&mut p, 42);
        assert_eq!(p.paste_wait, Some(42));
        assert!(matches!(p.clip_bulk_request, Some(Request::Mirror(42))));
        assert_eq!(p.clip_bulk_epoch, epoch);
        assert_eq!(p.paste_ready, None);
        queue_remote_paste(&mut p, 43);
        assert_eq!(p.paste_wait, Some(43));
        assert!(matches!(p.clip_bulk_request, Some(Request::Paste(43))));
        assert_ne!(p.clip_bulk_epoch, epoch);
    }

    #[test]
    fn login_defers_privacy_until_ready_and_keeps_disconnect_lock() {
        use protocol::app_window::DesktopState;
        for intent in [None, Some(AppIntent::Picker)] {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let mut p = Panel {
                controls: Some(tx), app_handoff: true, owner_desktop: true,
                privacy_screen_allowed: true, privacy_screen_supported: true,
                app_switch_intent: intent, ..Default::default()
            };
            let mut view = View::default();
            p.video.started = Some(Instant::now());
            p.profile.privacy_screen = true;
            p.profile.lock_on_disconnect = true;
            view.initialize_protections(&mut p);
            assert!(matches!(rx.try_recv(), Ok(Action::LockOnDisconnect(true))));
            for state in [DesktopState::Locked, DesktopState::Unknown, DesktopState::Ready] {
                p.remote_desktop_state = Some(state);
                view.initialize_protections(&mut p);
                assert_eq!(p.privacy_screen_pending, state == DesktopState::Ready);
                if state != DesktopState::Ready { assert!(rx.is_empty()); }
            }
            view.initialize_protections(&mut p);
            assert!(matches!(rx.try_recv(), Ok(Action::PrivacyScreen(true))));
            assert!(rx.is_empty());
        }
    }

    #[test]
    fn staged_app_requires_confirmed_unlock_and_protections() {
        use protocol::app_window::DesktopState;
        let mut p = Panel {
            app_handoff: true,
            owner_desktop: true,
            app_switch_intent: Some(AppIntent::Picker),
            ..Default::default()
        };
        p.video.started = Some(Instant::now());
        p.profile.privacy_screen = true;
        p.profile.lock_on_disconnect = true;
        assert!(View::staged_app_action(&p).is_none());
        p.remote_desktop_state = Some(DesktopState::Locked);
        assert!(View::staged_app_action(&p).is_none());
        p.remote_desktop_state = Some(DesktopState::Ready);
        assert!(View::staged_app_action(&p).is_none());
        p.privacy_screen_active = true;
        assert!(View::staged_app_action(&p).is_none());
        p.lock_on_disconnect_confirmed = Some(true);
        assert_eq!(View::staged_app_action(&p), Some((true, true)));
        p.view_only = true;
        assert!(View::staged_app_action(&p).is_none());
    }

    #[test]
    fn auto_game_releases_on_menu_focus_loss_and_visible_cursor() {
        use video::CursorShape::{Default as Arrow, Hidden};
        let mut mouse = GameMouse::default();
        assert!(!mouse.wants_capture(Hidden, true, false));
        assert!(mouse.wants_capture(Hidden, true, true));
        mouse.grabbed = true;
        assert!(mouse.wants_capture(Hidden, true, false));
        assert!(!mouse.wants_capture(Hidden, false, true));
        assert!(!mouse.wants_capture(Arrow, true, true));
        mouse.policy = MousePolicy::Game;
        assert!(mouse.wants_capture(Arrow, true, true));
        assert!(!mouse.wants_capture(Arrow, false, true));
        mouse.policy = MousePolicy::Desktop;
        assert!(!mouse.wants_capture(Hidden, true, true));
    }
    #[test]
    fn game_to_desktop_drops_held_input_and_relative_motion() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let panel = Panel {
            controls: Some(tx),
            ..Default::default()
        };
        let mut view = View {
            focused: true,
            ..Default::default()
        };
        view.game.grabbed = true;
        view.game.accumulate(egui::vec2(42., 15.));
        view.buttons[0] = true;
        view.modifiers[2] = true;
        view.held.insert(65);
        let _ = egui::Context::default().run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| view.release_input(ui, &panel));
        });
        assert!(matches!(rx.try_recv(), Ok(Action::Release)));
        assert!(matches!(
            rx.try_recv(),
            Ok(Action::PointerMode {
                relative: false,
                ..
            })
        ));
        assert!(rx.try_recv().is_err());
        assert!(!view.focused && !view.game.grabbed && view.held.is_empty());
        assert_eq!(view.buttons, [false; 5]);
        assert_eq!(view.modifiers, [false; 4]);
        assert_eq!(view.game.total, [0, 0]);
    }
    #[test]
    fn remote_drag_over_floating_toolbar_and_top_edge_keeps_drag_alive() {
        let ctx = egui::Context::default();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut panel = Panel {
            controls: Some(tx),
            ..Default::default()
        };
        let mut view = View {
            focused: true,
            initialized: true,
            toolbar_until: 10.0,
            ..Default::default()
        };
        // Simulate an active remote window drag (primary mouse button held down).
        view.buttons[0] = true;
        let top_center = egui::pos2(450., 8.);
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900., 600.),
                )),
                time: Some(1.0),
                focused: true,
                events: vec![egui::Event::PointerMoved(top_center)],
                ..Default::default()
            },
            |ctx| {
                // Toolbar is suppressed during an active remote drag even when
                // toolbar_until is still active and pointer enters the top edge.
                let bounds = ctx.content_rect();
                let remote_drag = view.remote_dragging();
                let at_top = !remote_drag && top_center.y < bounds.top() + 12.;
                assert!(remote_drag);
                assert!(!at_top);
                assert!(!toolbar_visible(1.0, view.toolbar_until, view.hidden, remote_drag));
                // Passing over app_switch_bar while dragging must not mark it active.
                panel.app_switch_intent = Some(AppIntent::Picker);
                view.app_switch_bar(ctx, &mut panel);
                assert!(!view.app_switch_bar_active);
            },
        );
        assert!(view.buttons[0], "remote drag button must stay held");
        assert!(rx.try_recv().is_err(), "must not emit Action::Release while dragging");
    }

    #[test]
    fn preserves_full_distance_and_fractional_sensitivity() {
        let mut mouse = GameMouse::default();
        for _ in 0..1000 {
            mouse.accumulate(egui::vec2(2., -1.));
        }
        assert_eq!(mouse.total, [2000, (-1000i16) as u16]);
        mouse.gain = Some(0.25);
        for _ in 0..1000 {
            mouse.accumulate(egui::vec2(-1., 1.));
        }
        assert_eq!(mouse.total, [1750, (-750i16) as u16]);
    }

    #[test]
    fn monitor_pixels_does_not_deadlock_with_outer_rect() {
        let ctx = egui::Context::default();
        let mut input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800., 600.),
            )),
            ..Default::default()
        };
        let vp = input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap();
        vp.outer_rect = Some(egui::Rect::from_min_size(
            egui::pos2(120., 80.),
            egui::vec2(800., 600.),
        ));
        vp.monitor_size = Some(egui::vec2(1440., 900.));
        vp.native_pixels_per_point = Some(2.0);
        let mut result = None;
        let _ = ctx.run(input, |ctx| {
            result = monitor_pixels(ctx);
        });
        assert!(result.is_some());
    }

    #[test]
    fn borderless_toolbar_blank_space_drags_and_double_clicks_without_blocking_controls() {
        use egui::{ViewportCommand as Cmd, ViewportId};
        let ctx = egui::Context::default();
        let mut view = View {
            framed_window: false,
            ..Default::default()
        };
        let mut panel = Panel {
            owner_desktop: true,
            ..Default::default()
        };
        let mut t = 0.0;
        let mut frame = |view: &mut View, ev: Vec<egui::Event>| {
            t += 0.05;
            let mut input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900., 400.),
                )),
                time: Some(t),
                events: ev,
                ..Default::default()
            };
            let v = input.viewports.get_mut(&ViewportId::ROOT).unwrap();
            v.fullscreen = Some(false);
            v.maximized = Some(false);
            ctx.run(input, |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ctx, |ui| {
                        view.session_toolbar(ui, &mut panel, "Mac");
                    });
            })
            .viewport_output[&ViewportId::ROOT]
                .commands
                .clone()
        };
        for _ in 0..3 {
            frame(&mut view, vec![]);
        }
        let controls: Vec<(WindowControl, egui::Rect)> = ctx
            .data(|d| d.get_temp(egui::Id::new(("qa-window-controls", ViewportId::ROOT))))
            .unwrap();
        let min_rect = controls
            .iter()
            .find(|(c, _)| *c == WindowControl::Minimize)
            .unwrap()
            .1;
        // Blank space just to the left of the Minimize button on the wide 900px toolbar.
        let blank = egui::pos2(min_rect.left() - 24., min_rect.center().y);
        let press = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(&mut view, vec![egui::Event::PointerMoved(blank), press(blank, true)]);
        let cmds = frame(
            &mut view,
            vec![egui::Event::PointerMoved(blank + egui::vec2(12., 4.))],
        );
        assert!(
            cmds.contains(&Cmd::StartDrag),
            "expected StartDrag when dragging toolbar blank area, got {cmds:?}"
        );
        frame(&mut view, vec![press(blank + egui::vec2(12., 4.), false)]);
        // Double-clicking blank area toggles maximize.
        frame(&mut view, vec![egui::Event::PointerMoved(blank), press(blank, true)]);
        frame(&mut view, vec![press(blank, false)]);
        frame(&mut view, vec![press(blank, true)]);
        let cmds = frame(&mut view, vec![press(blank, false)]);
        assert!(
            cmds.contains(&Cmd::Maximized(true)),
            "expected Maximized(true) on double-click, got {cmds:?}"
        );
    }
}

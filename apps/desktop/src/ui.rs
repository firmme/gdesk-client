use super::*;
mod home;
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
    let options = eframe::NativeOptions {
        vsync: false,
        wgpu_options: eframe::egui_wgpu::WgpuConfiguration {
            present_mode: wgpu::PresentMode::AutoNoVsync,
            desired_maximum_frame_latency: Some(1),
            ..Default::default()
        },
        viewport: egui::ViewportBuilder::default()
            .with_icon(icon.clone())
            .with_decorations(cfg!(target_os = "macos"))
            .with_has_shadow(true)
            .with_inner_size([1020., 700.])
            .with_min_inner_size([760., 500.]),
        ..Default::default()
    };
    eframe::run_native(
        APP_NAME,
        options,
        Box::new(move |cc| {
            #[cfg(windows)]
            enable_borderless_shadow(cc);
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
            cc.egui_ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            let app_icon = cc.egui_ctx.load_texture(
                "gdesk-app-icon",
                egui::ColorImage::from_rgba_unmultiplied(
                    [icon.width as usize, icon.height as usize],
                    &icon.rgba,
                ),
                egui::TextureOptions::LINEAR,
            );
            Ok(Box::new(App {
                app_icon,
                #[cfg(target_os = "macos")]
                checks: Default::default(),
                unattended_error: None,
                machine: identity::machine_id(URL),
                home: home::Home::load(),
                #[cfg(windows)]
                service_state: (Instant::now(), service::status()),
                connection,
                #[cfg(windows)]
                notice: None,
                #[cfg(windows)]
                install_source: None,
                state,
                tx,
                id,
                views: HashMap::new(),
                gpu: cc.wgpu_render_state.clone().unwrap(),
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

#[derive(Default)]
struct View {
    finger: Option<gestures::Finger>,
    scroll: gestures::Scroll,
    pasted: bool,
    audio: bool,
    initialized: bool,
    focus_after_restore: Option<RestoreFocus>,
    viewport_candidate: Option<([u32; 3], Instant)>,
    fitted_frame: Option<(usize, usize)>,
    show_stats: bool,
    hidden: bool,
    toolbar_until: f64,
    disconnect: bool,
    remote_zoom: bool,
    pinch: f32,
    local_arrow: bool,
    game: GameMouse,
    sample: Option<(Instant, u64)>,
    surface: crate::renderer::Surface,
    line: String,
    local: String,
    remote: String,
    path: String,
    selected: String,
    local_selected: String,
    modifiers: [bool; 3],
    focused: bool,
    buttons: [bool; 5],
    view_only: bool,
    was_full: bool,
    #[cfg(windows)]
    routing: shortcuts::Routing,
    prefs: shortcuts::Preferences,
    blocked_modifiers: [bool; 3],
    held: std::collections::HashSet<u16>,
    #[cfg(windows)]
    hook_failed: bool,
    seq: u64,
    confirm: bool,
}
fn send(p: &Panel, a: Action) {
    if let Some(tx) = &p.controls {
        let _ = tx.send(a);
    } else if let Some(tx) = &p.tx {
        let _ = tx.try_send(a);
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
                remove_session(&self.state, sid);
            }
        }
    }

    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        if ctx.input(|i| i.viewport().close_requested()) {
            // Disconnect before waiting for native windows and the renderer to shut down.
            self.connection.abort();
            return;
        }
        updates::started();
        if self.state.lock().unwrap().updates.restart {
            self.connection.abort();
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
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
        if let Some(message) = self.notice.clone() {
            egui::Modal::new("service_offer".into()).show(ctx, |ui| {
                ui.set_width(390.);
                ui.heading("Windows 远程桌面服务");
                ui.add_space(8.);
                ui.label(message);
                ui.label("服务以 SYSTEM 权限开机运行，关闭客户端后仍可访问锁屏和登录桌面。安装后将服务独立绑定至当前账号，退出前台账号不会移除服务。同账号设备可免确认控制键鼠、访问剪贴板、读写文件、执行命令和使用共享端口。请仅在可信设备登录。");
                ui.label("仅控制其他电脑时可以跳过。继续安装需要管理员权限。");
                let source = self.install_source.get_or_insert_with(service::find_ffmpeg);
                match source {
                    Ok(path) => ui.label(format!("请确认 FFmpeg 来源可信，服务将使用其副本。\n{}",path.display())),
                    Err(e) => ui.label(format!("{e}。继续安装时将打开文件选择器。")),
                };
                ui.add_space(8.);
                ui.horizontal(|ui| {
                    if ui.button("暂不安装").clicked() {
                        self.notice = None;
                        self.install_source = None;
                    }
                    let logged_in=online && self.state.lock().unwrap().user.is_some();
                    if !logged_in {ui.label("请先登录后安装服务");}
                    if ui.add_enabled(logged_in,egui::Button::new("安装或更新服务")).clicked() {
                        self.notice = None;
                        let ticket=token();
                        if self.tx.try_send(Msg::PairService(ticket.clone())).is_err(){
                            self.notice=Some("连接不可用，请重试".into());
                        } else if let Err(e) = service::request_install(self.install_source.take().unwrap(),&ticket) {
                            self.notice=Some(e.to_string());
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
        ctx.request_repaint_after(Duration::from_millis(250));
        #[cfg(target_os = "macos")]
        self.checks.show(ctx);
        self.home(ctx, &peers, &sessions, &session_peers, online, revoked);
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
        for (sid, panel) in panels {
            let view = self
                .views
                .entry(sid.clone())
                .or_insert_with(|| {
                    Arc::new(Mutex::new(View {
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
            if focus {
                view.lock().unwrap().focus_after_restore = Some(RestoreFocus {
                    since: Instant::now(),
                    attempts: 0,
                });
            }
            let desktop_window = panel.lock().unwrap().kind == Some(Kind::Desktop);
            ctx.show_viewport_deferred(
                viewport,
                egui::ViewportBuilder::default()
                    .with_title(title)
                    .with_has_shadow(true)
                    .with_min_inner_size(if desktop_window {
                        [240., 160.]
                    } else {
                        [650., 360.]
                    })
                    .with_drag_and_drop(true)
                    .with_inner_size([1100., 720.]),
                move |ctx, _| {
                    if ctx.input(|i| i.viewport().close_requested()) {
                        remove_session(&state, &sid);
                        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                        ctx.request_repaint_of(egui::ViewportId::ROOT);
                        return;
                    }
                    // Release the frame slot before the viewport draws and swaps.
                    let mut view = view.lock().unwrap();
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
                    // A skipped viewport pass presents an empty frame during decode contention.
                    let mut p = panel.lock().unwrap();
                    let kind = p.kind.unwrap();
                    ctx.request_repaint_after(Duration::from_millis(if kind == Kind::Desktop {
                        250
                    } else {
                        33
                    }));
                    let mut central = egui::CentralPanel::default();
                    if kind == Kind::Desktop {
                        central = central.frame(egui::Frame::NONE.fill(Color32::BLACK));
                    }
                    central.show(ctx, |ui| match kind {
                        Kind::Desktop => {
                            view.follow_viewport(ui, &mut p);
                            let before = view.profile(&p);
                            let mode = p.video.mode;
                            let initialized = view.initialized;
                            view.video(ui, &gpu, &mut p, &name);
                            if initialized && (before != view.profile(&p) || mode != p.video.mode) {
                                if mode != p.video.mode {
                                    p.profile.mode = Some(p.video.mode);
                                }
                                p.profile = view.profile(&p);
                                let mut m = state.lock().unwrap();
                                m.preferences.devices.insert(peer.clone(), p.profile);
                                m.save_preferences();
                            }
                        }
                        Kind::Terminal => view.terminal(ui, &p),
                        Kind::Files => view.files(ui, &p),
                        Kind::Tcp => {
                            ui.heading("端口映射");
                            ui.weak("本机监听端口 → 目标设备端口 · 仅回环地址，关闭窗口停止映射");
                            ui.horizontal(|ui| {
                                edit_menu(
                                    ui,
                                    egui::TextEdit::singleline(&mut view.local)
                                        .desired_width(120.)
                                        .hint_text("本机端口"),
                                    false,
                                );
                                ui.label("→");
                                edit_menu(
                                    ui,
                                    egui::TextEdit::singleline(&mut view.remote)
                                        .desired_width(120.)
                                        .hint_text("目标端口"),
                                    false,
                                );
                                if ui
                                    .add_enabled(p.output.is_empty(), egui::Button::new("开启映射"))
                                    .clicked()
                                {
                                    if let (Ok(a @ 1..), Ok(b @ 1..)) =
                                        (view.local.parse::<u16>(), view.remote.parse::<u16>())
                                    {
                                        send(&p, Action::Map(a, b));
                                        p.output = "正在申请映射…".into();
                                    } else {
                                        view.line = "请输入 1 到 65535 的端口号".into();
                                    }
                                }
                            });
                            ui.label(if p.output.is_empty() {
                                &view.line
                            } else {
                                &p.output
                            });
                        }
                        _ => {}
                    });
                    paint_window_edge(ctx);
                    if view.disconnect {
                        drop(p);
                        remove_session(&state, &sid);
                        ctx.request_repaint_of(egui::ViewportId::ROOT);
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
impl View {
    fn terminal(&mut self, ui: &mut egui::Ui, p: &Panel) {
        ui.horizontal(|ui| {
            ui.heading("远程终端");
            if ui.button("Ctrl+C").clicked() {
                send(p, Action::Text("\x03".into()));
            }
        });
        egui::ScrollArea::vertical()
            .stick_to_bottom(true)
            .max_height(ui.available_height() - 66.)
            .show(ui, |ui| {
                ui.monospace(&p.output);
            });
        ui.separator();
        let edit = edit_menu(
            ui,
            egui::TextEdit::singleline(&mut self.line)
                .desired_width(f32::INFINITY)
                .hint_text("输入命令后按回车"),
            false,
        );
        if edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
            send(p, Action::Text(format!("{}\r", self.line)));
            self.line.clear();
            edit.request_focus();
        }
    }
    fn files(&mut self, ui: &mut egui::Ui, p: &Panel) {
        if !self.initialized {
            self.initialized = true;

            self.toolbar_until = ui.input(|i| i.time) + 2.5;
            self.local = std::env::var(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .unwrap_or_default();
            send(p, Action::FileRoot);
        }
        if self.remote.is_empty() {
            let Some(root) = &p.file_root else {
                ui.label("正在读取远端目录，等待对方确认…");
                return;
            };
            self.remote = root.clone();
            send(p, Action::List(self.remote.clone()));
        }
        ui.heading("文件管理");
        ui.label("将多个文件或文件夹拖入此窗口，上传至右侧当前目录。");
        let paths: Vec<_> = ui.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        if !paths.is_empty() {
            send(p, Action::Upload(paths, self.remote.clone()));
        }
        ui.label(&p.output);
        ui.columns(2, |cols| {
            for (i, col) in cols.iter_mut().enumerate() {
                let (dir, sel) = if i == 0 {
                    (&mut self.local, &mut self.local_selected)
                } else {
                    (&mut self.remote, &mut self.selected)
                };
                col.label(if i == 0 { "本机" } else { "远端" });
                col.horizontal(|ui| {
                    if ui.button("↑").clicked()
                        && let Some(parent) = (if i == 0 {
                            std::path::Path::new(dir)
                                .parent()
                                .map(|p| p.to_string_lossy().into_owned())
                        } else {
                            tools::remote_parent(dir)
                        })
                    {
                        *dir = parent;
                        sel.clear();
                        if i == 1 {
                            send(p, Action::List(dir.clone()));
                        }
                    }
                    edit_menu(ui, egui::TextEdit::singleline(dir), false);
                    if ui.button("刷新").clicked() && i == 1 {
                        send(p, Action::List(dir.clone()));
                    }
                });
                let rows = if i == 0 {
                    tools::entries(dir).unwrap_or_default()
                } else {
                    p.entries.clone()
                };
                egui::ScrollArea::vertical()
                    .id_salt(i)
                    .max_height(390.)
                    .show(col, |ui| {
                        for (name, folder, len) in rows {
                            let path = if i == 1 {
                                tools::remote_join(dir, &name)
                            } else {
                                std::path::Path::new(dir.as_str())
                                    .join(&name)
                                    .to_string_lossy()
                                    .into_owned()
                            };
                            let resp = ui.selectable_label(
                                *sel == name,
                                if folder {
                                    format!("▸ {name}")
                                } else {
                                    format!("{name}   {len} B")
                                },
                            );
                            if resp.clicked() {
                                *sel = name.clone();
                            }
                            if folder && resp.double_clicked() {
                                *dir = path;
                                sel.clear();
                                if i == 1 {
                                    send(p, Action::List(dir.clone()));
                                }
                            }
                        }
                    });
            }
        });
        ui.separator();
        let join = |d: &str, n: &str| {
            std::path::Path::new(d)
                .join(n)
                .to_string_lossy()
                .into_owned()
        };
        ui.horizontal(|ui| {
            if ui.button("上传 →").clicked() && !self.local_selected.is_empty() {
                send(
                    p,
                    Action::Upload(
                        vec![join(&self.local, &self.local_selected).into()],
                        self.remote.clone(),
                    ),
                )
            }
            if ui.button("← 下载").clicked()
                && !self.selected.is_empty()
                && std::path::Path::new(&self.selected).file_name()
                    == Some(std::ffi::OsStr::new(&self.selected))
                && !self.selected.contains(':')
            {
                send(
                    p,
                    Action::Get(
                        tools::remote_join(&self.remote, &self.selected),
                        join(&self.local, &self.selected),
                    ),
                )
            }
            ui.label("同名文件保留，未完成的传输可再次点击续传");
        });
        ui.horizontal_wrapped(|ui| {
            edit_menu(ui, egui::TextEdit::singleline(&mut self.path), false);
            if ui.button("远程新建目录").clicked() {
                send(
                    p,
                    Action::Create(tools::remote_join(&self.remote, &self.path)),
                )
            }
            if ui.button("远程重命名").clicked() && !self.selected.is_empty() {
                send(
                    p,
                    Action::Rename(
                        tools::remote_join(&self.remote, &self.selected),
                        tools::remote_join(&self.remote, &self.path),
                    ),
                )
            }
            if ui.button("删除远端选中项").clicked() {
                self.confirm = true
            }
        });
        if self.confirm {
            ui.horizontal(|ui| {
                ui.label(format!("永久删除 {}？", self.selected));
                if ui.button("确认").clicked() && !self.selected.is_empty() {
                    send(
                        p,
                        Action::Delete(tools::remote_join(&self.remote, &self.selected)),
                    );
                    self.confirm = false;
                }
                if ui.button("取消").clicked() {
                    self.confirm = false;
                }
            });
        }
    }
    fn release_input(&mut self, ui: &egui::Ui, p: &Panel) {
        #[cfg(windows)]
        self.routing.disable();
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
        self.scroll = Default::default();
        self.pasted = false;
        self.focused = false;
        self.modifiers = [false; 3];
        self.buttons = [false; 5];
        self.held.clear();
    }

    fn profile(&self, p: &Panel) -> preferences::Profile {
        preferences::Profile {
            mode: p.profile.mode,
            fit_viewport: p.profile.fit_viewport,
            watch: self.view_only,
            stats: self.show_stats,
            sound: self.audio,
            zoom: self.remote_zoom,
            arrow: self.local_arrow,
            color: p.video.color,
            mouse: self.game.policy,
            gain: self.game.gain,
        }
    }
    fn follow_viewport(&mut self, ui: &egui::Ui, p: &mut Panel) {
        if !p.profile.fit_viewport || p.video.started.is_none() {
            self.viewport_candidate = None;
            return;
        }
        let Some(bounds) = monitor_pixels(ui.ctx()) else {
            self.viewport_candidate = None;
            return;
        };
        let wanted = p.video.mode.monitor(bounds);
        if wanted == p.video.mode {
            self.viewport_candidate = None;
            return;
        }
        match self.viewport_candidate {
            Some((candidate, first)) if candidate == bounds => {
                if first.elapsed() >= Duration::from_millis(220) {
                    p.video.mode = wanted;
                    send(p, Action::Mode(wanted));
                    self.viewport_candidate = None;
                }
            }
            _ => {
                self.viewport_candidate = Some((bounds, Instant::now()));
                ui.ctx().request_repaint_after(Duration::from_millis(220));
            }
        }
    }

    fn desktop_menu(&mut self, ui: &mut egui::Ui, p: &mut Panel) {
        ui.set_min_width(196.);
        ui.menu_button("触控板捏合", |ui| {
            ui.selectable_value(&mut self.remote_zoom, false, "放大本地画面");
            ui.add_enabled_ui(!self.view_only, |ui| {
                ui.selectable_value(&mut self.remote_zoom, true, "缩放远端内容");
            });
            ui.weak("远端使用 Ctrl 或 ⌘ 与加减键，需要应用支持。");
        });
        if self.surface.crop.scale() > 1.
            && ui
                .button(format!(
                    "复原本地画面（{:.0}%）",
                    self.surface.crop.scale() * 100.
                ))
                .clicked()
        {
            self.surface.crop = Default::default();
        }
        ui.spacing_mut().interact_size.y = 26.;
        if ui
            .checkbox(&mut self.view_only, "观看模式（禁用控制）")
            .changed()
        {
            p.view_only = self.view_only;
            p.clipboard = 0;
            p.clip_lazy = false;
            p.clip_request = None;
            if !p.clip_closed {
                p.clip_status.clear();
            }
        }
        ui.menu_button("快捷键", |ui| {
            #[cfg(windows)]
            {
                use shortcuts::Policy;
                ui.label("Pause 始终在本地释放输入");
                ui.label("Alt+Tab / Alt+Shift+Tab / Alt+F4");
                ui.label("Win+D/E/R / Ctrl+Esc");
                for (v, label) in [
                    (Policy::Local, "始终本地"),
                    (Policy::Full, "仅全屏发远端"),
                    (Policy::Remote, "始终发远端"),
                ] {
                    if ui.radio_value(&mut self.prefs.policy, v, label).changed() {
                        self.prefs.save()
                    }
                }
            }
            #[cfg(target_os = "macos")]
            ui.label("系统快捷键留在本机，⌘ Esc 释放输入");
            for (idx, label) in ["游戏鼠标", "全屏", "工具条"].into_iter().enumerate() {
                egui::ComboBox::from_label(label)
                    .selected_text(if self.prefs.bindings[idx] == 0 {
                        "未绑定".into()
                    } else {
                        self.prefs.label(idx)
                    })
                    .show_ui(ui, |ui| {
                        for n in 0..=24 {
                            if n == 4
                                || (n != 0
                                    && self.prefs.bindings.contains(&n)
                                    && self.prefs.bindings[idx] != n)
                            {
                                continue;
                            }
                            if ui
                                .selectable_value(
                                    &mut self.prefs.bindings[idx],
                                    n,
                                    if n == 0 {
                                        "未绑定".into()
                                    } else {
                                        format!("F{n}")
                                    },
                                )
                                .changed()
                            {
                                self.prefs.save()
                            }
                        }
                    });
            }
        });
        let mut mode = p.video.mode;
        ui.menu_button(
            format!(
                "分辨率  {}",
                resolution_choice(mode, p.profile.fit_viewport)
            ),
            |ui| {
                let fit = p.profile.fit_viewport;
                if ui.selectable_label(fit, "适应本机分辨率").clicked() {
                    p.profile.fit_viewport = true;
                    if let Some(bounds) = monitor_pixels(ui.ctx()) {
                        mode = mode.monitor(bounds);
                    }
                    ui.close();
                }
                for &i in video::TARGET_SIZES {
                    if ui
                        .selectable_label(
                            !fit && mode.size == i,
                            resolution_choice(mode.preset(i), false),
                        )
                        .clicked()
                    {
                        p.profile.fit_viewport = false;
                        mode = mode.preset(i);
                        ui.close();
                    }
                }
                ui.weak("适应本机会尝试临时调整远端分辨率和缩放。其余档位按比例传输。");
            },
        );
        ui.menu_button(format!("帧率  {} FPS", mode.fps), |ui| {
            ui.weak("静止时不补帧");
            egui::Grid::new("fps").num_columns(3).show(ui, |ui| {
                for (i, &fps) in video::FPS.iter().enumerate() {
                    if ui
                        .selectable_value(&mut mode.fps, fps, format!("{fps} FPS"))
                        .clicked()
                    {
                        ui.close();
                    }
                    if i % 3 == 2 {
                        ui.end_row();
                    }
                }
            });
        });
        ui.menu_button(format!("码率  {} Mbps", mode.rate), |ui| {
            ui.weak("上限 · 拥塞时自动下调");
            egui::Grid::new("rate").num_columns(3).show(ui, |ui| {
                for (i, rate) in [
                    1, 2, 3, 5, 8, 10, 12, 15, 20, 25, 30, 40, 50, 60, 80, 100, 120, 150,
                ]
                .into_iter()
                .enumerate()
                {
                    if ui
                        .selectable_value(&mut mode.rate, rate, format!("{rate} Mbps"))
                        .clicked()
                    {
                        ui.close();
                    }
                    if i % 3 == 2 {
                        ui.end_row();
                    }
                }
            });
        });
        ui.menu_button(format!("编码  {}", codec(mode)), |ui| {
            if ui
                .selectable_value(&mut mode.hevc, false, "H.264 / AVC")
                .clicked()
                || ui
                    .selectable_value(&mut mode.hevc, true, "H.265 / HEVC")
                    .clicked()
            {
                ui.close();
            }
            ui.weak("硬件不支持时回退至 H.264");
        });
        ui.menu_button("鼠标指针", |ui| {
            ui.set_width(248.);
            let mut selection = if mode.target_cursor {2} else {u8::from(self.local_arrow)};
            for (id,label) in [(0,"智能指针 · 低延迟"),(1,"本机箭头"),(2,"目标原始指针 · 随画面")] {
                if ui.selectable_value(&mut selection,id,label).clicked(){
                    mode.target_cursor=id==2;
                    self.local_arrow=id==1;
                    ui.close();
                }
            }
            ui.separator();
            ui.weak("智能模式在本机即时移动，自动匹配远端手形、文本和缩放等系统指针。自定义指针可选原始模式。");
            if mode.target_cursor && !p.video.actual.target_cursor {
                ui.label("尚未生效，请确认被控端已更新。");
            }
        });
        ui.menu_button(format!("游戏鼠标{}", self.prefs.label(0)), |ui| {
            ui.set_width(250.);
            for (value, label) in [
                (MousePolicy::Auto, "自动 · 跟随远端指针显隐"),
                (MousePolicy::Game, "强制相对移动"),
                (MousePolicy::Desktop, "桌面定位"),
            ] {
                if ui
                    .selectable_value(&mut self.game.policy, value, label)
                    .clicked()
                {
                    ui.close();
                }
            }
            ui.separator();
            ui.label("相对移动灵敏度");
            ui.add(
                egui::Slider::new(self.game.gain.get_or_insert(1.), 0.25..=4.)
                    .step_by(0.05)
                    .suffix(" ×"),
            );
            if ui.button("恢复 1∶1").clicked() {
                self.game.gain = None;
            }
            ui.weak("自动模式在远端隐藏指针时接管移动，显示指针时恢复桌面定位。");
        });
        if mode != p.video.mode {
            p.video.mode = mode;
            send(p, Action::Mode(mode));
        }
        ui.menu_button(format!("色彩   {} ", p.video.color.label()), |ui| {
            use tools::ColorMode::*;
            ui.set_width(292.);
            for (color, label) in [
                (Gray, "黑白     256 级灰度"),
                (Indexed, "256 色   RGB 3:3:2"),
                (High, "高彩     16 位 · 65,536 色"),
                (True, "真彩     24 位 · 原始彩色输入"),
            ] {
                if ui.selectable_label(p.video.color == color, label).clicked() {
                    if p.video.color != color {
                        p.video.color = color;
                        send(p, Action::Color(color));
                    }
                    ui.close();
                }
            }
            ui.separator();
            ui.weak("色彩档位作用于编码前。视频统一使用 8 位 YUV 4:2:0，少色模式可能出现色带。");
        });
        if !self.view_only && ui.button("发送 Ctrl+Alt+Del").clicked() {
            send(p, Action::CtrlAltDel);
            ui.close();
        }
        ui.separator();
        ui.checkbox(&mut self.show_stats, "帧率、延迟与码率");
        if self.prefs.bindings[2] != 0
            && ui
                .button(format!("隐藏工具条{} 恢复", self.prefs.label(2)))
                .clicked()
        {
            self.hidden = true;
            ui.close();
        }
        ui.separator();
        if p.video.actual != mode && !p.video.paused {
            let a = p.video.actual;
            ui.weak(format!(
                "当前 {} · {} FPS · {} Mbps · {}",
                resolution(a),
                a.fps,
                a.rate,
                codec(a)
            ));
        }
        if ui
            .checkbox(&mut p.video.software, "使用 CPU 解码")
            .on_hover_text(
                "只对本次连接生效。硬件解码持续过慢时会自动切换，取消勾选可重试硬件解码。",
            )
            .changed()
        {
            send(p, Action::Refresh);
        }
    }
    fn toolbar(&mut self, ui: &mut egui::Ui, p: &mut Panel, name: &str, full: bool) {
        ui.spacing_mut().item_spacing.x = 8.;
        ui.spacing_mut().button_padding = egui::vec2(9., 6.);
        ui.add_sized(
            [105., 28.],
            egui::Label::new(egui::RichText::new(name).strong()).truncate(),
        )
        .on_hover_text(name);
        ui.separator();
        ui.menu_button("显示器", |ui| {
            for (i, name) in &p.screens {
                if ui.button(name).clicked() {
                    p.selected_screen = Some(*i);
                    send(p, Action::Screen(*i));
                    ui.close();
                }
            }
        });
        ui.separator();
        if ui.checkbox(&mut self.audio, "声音").changed() {
            send(p, Action::Sound(self.audio))
        }
        ui.add_enabled_ui(!self.view_only, |ui| {
            ui.menu_button("剪贴板", |ui| {
                if p.clip_closed {
                    ui.label(&p.clip_status);
                    return;
                }
                for (bit, label) in [
                    (clipboard::TEXT, "自动双向同步文本"),
                    (clipboard::IMAGE, "自动双向同步图像"),
                ] {
                    let mut enabled = p.clipboard & bit != 0;
                    if ui.checkbox(&mut enabled, label).changed() {
                        p.clipboard ^= bit;
                        if bit == clipboard::IMAGE {
                            p.clip_lazy = false;
                        }
                        p.clip_baseline = Some(clipboard::sequence());
                    }
                }
                if p.clip_files {
                    if ui.checkbox(&mut p.clip_lazy, "粘贴时发送本机图片和文件").changed() && p.clip_lazy {
                        p.clipboard &= !clipboard::IMAGE;
                        p.clip_baseline = Some(clipboard::sequence());
                    }
                    ui.weak("Ctrl/⌘+V 发送，反向用“获取剪贴板”。最多 128 个普通文件，临时文件保留至下次接收文件或断开。");
                }
                ui.weak("自动同步仅限启用后复制的内容。双方需更新，最大 32 MiB / 2400 万像素。");
                if cfg!(target_os = "macos") || p.mac_host {
                    ui.weak("Mac 自动同步需要允许 GDesk 从其他应用粘贴。请在复制内容的 Mac 上检查系统设置。");
                }
                if !p.clip_status.is_empty() {
                    ui.label(&p.clip_status);
                }
                ui.separator();
                if p.enhanced {
                    use clipboard::Request;
                    for (label, request) in [
                        ("发送剪贴板", Request::Send),
                        ("获取剪贴板", Request::Fetch),
                        ("测试剪贴板", Request::Test),
                    ] {
                        if ui.button(label).clicked() {
                            p.clip_request = Some(request);
                            p.clip_status = "正在处理…".into();
                        }
                    }
                    ui.weak(
                        "测试读取双方格式，不传内容、不覆盖剪贴板。Mac 还会测试临时剪贴板写入。",
                    );
                } else {
                    ui.weak("旧版对端仅支持手动文本，无写入确认。请更新双方以测试剪贴板。");
                    if ui.button("发送剪贴板").clicked() {
                        match clipboard::legacy_read() {
                            Ok(text) => {
                                send(p, Action::Clipboard(text));
                                p.clip_status = "已提交文本".into();
                            }
                            Err(e) => p.clip_status = e.to_string(),
                        }
                    }
                    if ui.button("获取剪贴板").clicked() {
                        send(p, Action::Copy);
                        p.clip_status = "等待旧版对端返回文本".into();
                    }
                }
            });
        });

        if ui.button(if full { "退出全屏" } else { "全屏" }).clicked() {
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::Fullscreen(!full));
        }
        ui.menu_button("更多", |ui| self.desktop_menu(ui, p));
        let stop = ui.add(
            egui::Button::new(egui::RichText::new("    断开").color(Color32::WHITE))
                .fill(Color32::from_rgb(186, 49, 57)),
        );
        ui.painter().rect_filled(
            egui::Rect::from_center_size(
                stop.rect.left_center() + egui::vec2(12., 0.),
                egui::vec2(8., 8.),
            ),
            1.,
            Color32::WHITE,
        );
        if stop.clicked() {
            self.disconnect = true;
        }
    }
    fn video(
        &mut self,
        ui: &mut egui::Ui,
        gpu: &eframe::egui_wgpu::RenderState,
        p: &mut Panel,
        name: &str,
    ) {
        if !self.initialized {
            self.initialized = true;
            let profile = p.profile;
            self.view_only = profile.watch;
            self.remote_zoom = profile.zoom;
            self.local_arrow = profile.arrow;
            self.show_stats = profile.stats;
            self.game.policy = profile.mouse;
            self.game.gain = profile.gain;
            if profile.color != tools::ColorMode::True {
                p.video.color = profile.color;
                send(p, Action::Color(profile.color));
            }
            self.toolbar_until = ui.input(|i| i.time) + 2.5;
            self.prefs = shortcuts::Preferences::load();
            p.view_only = self.view_only;
            if profile.sound || std::env::args().any(|arg| arg == "--preview-audio") {
                self.audio = true;
                send(p, Action::Sound(true));
            }
        }
        let full = ui.input(|i| i.viewport().fullscreen.unwrap_or(false));
        let was_open = egui::Popup::is_any_open(ui.ctx());
        #[cfg(windows)]
        let released = self.routing.take_release();
        #[cfg(target_os = "macos")]
        let released = ui.input(|i| i.modifiers.mac_cmd && i.key_pressed(Key::Escape));
        let exited = self.was_full && !full;
        self.was_full = full;
        let binding = |idx: usize| {
            let n = self.prefs.bindings[idx];
            n != 0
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
        let hotkey = binding(0) && !self.view_only;
        let toggle = binding(1);
        let hide = binding(2);
        if released || exited {
            self.hidden = false;
            self.game.policy = MousePolicy::Desktop;
        }
        if toggle {
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::Fullscreen(!full));
            egui::Popup::close_all(ui.ctx());
        }
        if hide {
            self.hidden = !self.hidden;
            egui::Popup::close_all(ui.ctx());
        }
        let mut over_button = false;
        let bounds = ui.max_rect();
        let (now, pointer) = ui.input(|i| (i.time, i.pointer.hover_pos()));
        if released
            || exited
            || hide
            || was_open
            || pointer.is_some_and(|p| p.y < bounds.top() + 12.)
        {
            self.toolbar_until = now + 1.6;
        }
        if !self.game.grabbed && !self.hidden && now < self.toolbar_until {
            let bar = egui::Area::new(ui.id().with("toolbar"))
                .order(egui::Order::Foreground)
                .anchor(egui::Align2::CENTER_TOP, egui::vec2(0., 8.))
                .movable(false)
                .show(ui.ctx(), |ui| {
                    egui::Frame::new()
                        .fill(if cfg!(windows) {
                            Color32::from_rgb(247, 248, 250)
                        } else {
                            Color32::from_white_alpha(244)
                        })
                        .stroke(egui::Stroke::new(1_f32, Color32::from_gray(212)))
                        .corner_radius(if cfg!(windows) { 6 } else { 16 })
                        .inner_margin(8.)
                        .show(ui, |ui| ui.horizontal(|ui| self.toolbar(ui, p, name, full)));
                });
            over_button = pointer.is_some_and(|p| bar.response.rect.contains(p));
            if over_button {
                self.toolbar_until = now + 1.6;
            }
        }
        let menu_open = was_open || egui::Popup::is_any_open(ui.ctx());
        let focus = ui.input(|i| {
            i.viewport().focused.unwrap_or(i.focused)
                && !i.viewport().close_requested()
                && !i
                    .events
                    .iter()
                    .any(|e| matches!(e, egui::Event::WindowFocused(false)))
        });
        let active = focus
            && !over_button
            && !menu_open
            && !p.video.paused
            && !self.view_only
            && !exited
            && !released
            && !toggle;
        // Do not paste into another app or field after a slow transfer.
        if !active
            || !p.clip_lazy
            || p.clip_closed
            || ui.input(|i| i.pointer.any_pressed() || i.key_pressed(egui::Key::Escape))
        {
            p.paste_wait = None;
            p.paste_ready = None;
        }
        if !active {
            self.release_input(ui, p);
        }
        if self.view_only {
            ui.colored_label(Color32::LIGHT_GRAY, "仅观看 · 键鼠和剪贴板已停用");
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
                }else{"画面采集中断，正在重试"};
                ui.heading(egui::RichText::new(title).color(Color32::WHITE));
                ui.colored_label(Color32::LIGHT_GRAY,match p.video.pause_reason {
                    Some(video::CaptureIssue::DesktopAccess)=>"无权采集桌面。Mac 请检查屏幕录制权限，Windows 登录或 UAC 界面请改连服务。",
                    Some(video::CaptureIssue::DesktopChanged)=>"被控端正在切换桌面，收到新画面后自动恢复。",
                    Some(video::CaptureIssue::Video)=>"采集或编码失败，请检查被控端的 FFmpeg 和显示器，或重新安装 Windows 服务。",
                    None=>"请检查被控端采集权限和 FFmpeg。登录或 UAC 界面请连接 Windows 服务。",
                });
            });
            return;
        }
        if p.video.blocked {
            ui.colored_label(
                Color32::from_rgb(184, 60, 20),
                "被控端拒绝输入。Mac 请检查辅助功能权限，Windows 请检查管理员权限。",
            );
        }
        p.repaint = Some((ui.ctx().clone(), ui.ctx().viewport_id()));
        if p.spare.is_none() {
            p.spare = self.surface.take_spare();
        }
        let Some(resp) = self.surface.paint(ui, gpu, p.frame.take()) else {
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() * 0.4);
                ui.spinner();
                ui.colored_label(
                    Color32::LIGHT_GRAY,
                    if p.screens.is_empty() {
                        "等待被控端响应，请在对方设备上确认连接请求…"
                    } else {
                        "已连接，正在等待首帧…"
                    },
                );
            });
            return;
        };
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
            && self.fitted_frame != Some((w, h))
            && let Some(monitor) = monitor
        {
            let size = window_size((w, h), ctx.pixels_per_point(), monitor);
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
            self.fitted_frame = Some((w, h));
        }
        let rect = resp.rect;
        if p.paste_wait.is_some() {
            ui.painter().text(
                rect.center_top() + egui::vec2(0., 54.),
                egui::Align2::CENTER_TOP,
                "正在发送剪贴板 · Esc 取消自动粘贴",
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
                if p.video.relay { "中继" } else { "直连" },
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
            p.video.actual.relative_input && active && !over_button,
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
                if p.video.actual.target_cursor && p.video.cursor != video::CursorShape::Hidden {
                    egui::CursorIcon::None
                } else if self.local_arrow || p.video.cursor == video::CursorShape::Hidden {
                    egui::CursorIcon::Default
                } else {
                    p.video.cursor.icon()
                };
            ui.ctx().set_cursor_icon(icon);
        }
        if focus && !menu_open && !over_button && !capture && (!self.remote_zoom || self.view_only)
        {
            ui.input(|i| {
                if let Some(pos) = i.pointer.hover_pos().filter(|p| rect.contains(*p)) {
                    for event in &i.events {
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
                ui.input(|i| [i.modifiers.shift, i.modifiers.ctrl, i.modifiers.alt]);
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
            let xy = self.surface.crop.map((pos - rect.min) / rect.size()) * 65535.;
            tools::Position {
                seq: self.seq,
                relative: false,
                x: xy.x.round() as u16,
                y: xy.y.round() as u16,
            }
        };
        let ready = p.paste_ready.take();
        let mut deferred = None;
        ui.input(|i| {
            for (idx, (vk, v)) in [
                (16, i.modifiers.shift),
                (17, i.modifiers.ctrl),
                (18, i.modifiers.alt),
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
            let shortcut = |vk| {
                // egui consumes the key-down and emits Copy/Cut/Paste. Never send
                // the payload of Paste: only explicit clipboard transfers carry data.
                let modifier = if p.mac_host { 91 } else { 17 };
                let ctrl = self.modifiers[1];
                if ctrl && p.mac_host {
                    send(p, Action::Key(17, false));
                }
                if !ctrl || p.mac_host {
                    send(p, Action::Key(modifier, true));
                }
                send(p, Action::Key(vk, true));
                send(p, Action::Key(vk, false));
                if !ctrl || p.mac_host {
                    send(p, Action::Key(modifier, false));
                }
                if ctrl && p.mac_host {
                    send(p, Action::Key(17, true));
                }
            };
            if ready.is_some_and(|seq| seq == clipboard::sequence()) {
                shortcut(86);
            }
            let mut paste = || {
                if p.clip_lazy && !p.clip_closed && clipboard::has_media() {
                    deferred = Some(clipboard::sequence());
                } else {
                    shortcut(86);
                }
            };
            let touch_frame = self.finger.is_some()
                || i.events
                    .iter()
                    .any(|e| matches!(e, egui::Event::Touch { .. }));
            let mut motion = None;
            for e in &i.events {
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
                    Copy => shortcut(67),
                    Cut => shortcut(88),
                    Paste(_) => {
                        self.pasted = true;
                        paste();
                    }
                    // With an image-only local clipboard egui omits Paste.
                    Key {
                        key: egui::Key::V,
                        pressed: false,
                        modifiers,
                        ..
                    } if !self.held.contains(&86) => {
                        if !self.pasted && modifiers.command {
                            paste();
                        }
                        self.pasted = false;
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
                        pressed,
                        repeat,
                        modifiers,
                        ..
                    } => {
                        if let Some(vk) = vk(*key) {
                            if *pressed {
                                if (!*repeat
                                    && modifiers.is_none()
                                    && (112..=135).contains(&vk)
                                    && self.prefs.bindings.contains(&((vk - 111) as u8)))
                                    || (*repeat && !self.held.contains(&vk))
                                    || (modifiers.alt && matches!(vk, 9 | 115))
                                    || (modifiers.ctrl && vk == 27)
                                    || (modifiers.ctrl && modifiers.alt && vk == 46)
                                    || modifiers.mac_cmd
                                {
                                    continue;
                                }
                                self.held.insert(vk);
                            } else if !self.held.remove(&vk) {
                                continue;
                            }
                            send(p, Action::Key(vk, *pressed))
                        }
                    }
                    _ => {}
                }
            }
            if let (Some(tx), Some(pos)) = (&p.motion, motion) {
                tx.send_replace(pos);
            }
        });
        if let Some(seq) = deferred
            && p.clip_request.is_none()
            && p.paste_wait != Some(seq)
        {
            p.paste_wait = Some(seq);
            p.clip_request = Some(clipboard::Request::Paste(seq));
            p.clip_status = "正在发送，写入成功后粘贴…".into();
        }
        #[cfg(windows)]
        {
            self.hook_failed = !self.routing.enable(p, self.prefs, full, self.modifiers);
        }
    }
}
fn window_size((w, h): (usize, usize), pixels_per_point: f32, monitor: egui::Vec2) -> egui::Vec2 {
    let content = egui::vec2(w as f32, h as f32) / pixels_per_point;
    let scale = 1.0_f32
        .min(monitor.x * 0.94 / content.x)
        .min(monitor.y * 0.88 / content.y);
    content * scale
}
#[test]
fn window_fits_decoded_frame_on_scaled_and_portrait_displays() {
    let monitor = egui::vec2(1920., 1080.);
    assert_eq!(
        window_size((1920, 1080), 2., monitor),
        egui::vec2(960., 540.)
    );
    for (w, h) in [(2160, 3840), (3840, 2160), (3440, 1440)] {
        let size = window_size((w, h), 1., monitor);
        assert!(size.x <= monitor.x && size.y <= monitor.y);
        assert!((size.x / size.y - w as f32 / h as f32).abs() < 0.001);
    }
}

fn monitor_pixels(ctx: &egui::Context) -> Option<[u32; 3]> {
    ctx.input(|i| {
        let size = i.viewport().monitor_size? * i.pixels_per_point();
        let scale = i.viewport().native_pixels_per_point?;
        (size.x >= 320. && size.y >= 240. && scale > 0.).then_some([
            size.x.round() as u32,
            size.y.round() as u32,
            (scale * 100.).round() as u32,
        ])
    })
}

fn resolution_choice(mode: video::Settings, fit_viewport: bool) -> &'static str {
    if fit_viewport {
        "适应本机分辨率"
    } else {
        match mode.size {
            8 => "2K（1440p）",
            11 => "4K（2160p）",
            i => video::SIZES[i as usize].2,
        }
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
        if status.relay { "中继" } else { "直连" }.to_owned(),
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
    let font = egui::FontId::monospace(11.);
    let width = fields
        .iter()
        .map(|s| {
            painter
                .layout_no_wrap(s.clone(), font.clone(), Color32::WHITE)
                .size()
                .x
        })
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
        Key::Home => 36,
        Key::End => 35,
        Key::PageUp => 33,
        Key::PageDown => 34,
        Key::Comma => 188,
        Key::Period => 190,
        Key::Minus => 189,
        Key::Slash => 191,
        Key::Semicolon => 186,
        Key::Equals => 187,
        Key::Backslash => 220,
        Key::OpenBracket => 219,
        Key::CloseBracket => 221,
        Key::Quote => 222,
        Key::Backtick => 192,
        _ => 111 + n.strip_prefix('F')?.parse::<u16>().ok()?,
    })
}
#[cfg(test)]
mod game_tests {
    use super::*;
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
        assert_eq!(view.modifiers, [false; 3]);
        assert_eq!(view.game.total, [0, 0]);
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
}

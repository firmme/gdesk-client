use super::*;
use egui::{Frame, RichText, Stroke, vec2};
use std::collections::HashSet;
#[path = "app_shelf.rs"]
mod app_shelf;
#[path = "home_surface.rs"]
mod surface;
use surface::{Surface, accent, ink, muted, negative, positive};

const BLUE: Color32 = Color32::from_rgb(14, 100, 201);
const GREEN: Color32 = Color32::from_rgb(13, 126, 87);
const INK: Color32 = Color32::from_rgb(29, 43, 62);
const RADIUS: u8 = if cfg!(windows) { 5 } else { 11 };

fn existing_session(model: &Model, peer: &str, kind: Kind) -> Option<String> {
    model
        .outbound_sessions
        .iter()
        .filter(|(_, (id, action))| *action == kind && id == peer)
        .min_by_key(|(sid, _)| (!model.panels.contains_key(*sid), *sid))
        .map(|(sid, _)| sid.clone())
}

fn connect_pending(model: &Model, peer: &str, kind: Kind) -> bool {
    model.pending_kind.iter().any(|(id, action)| {
        *action == kind
            && model.pending.contains_key(id)
            && id == peer
    })
}

/// Returns true while a connection request of `kind` to `peer` is still in
/// flight — either waiting on the coordinator (`pending`) or establishing the
/// peer transport / handshake before the session window opens.
fn is_connecting(model: &Model, peer: &str, kind: Kind) -> bool {
    if connect_pending(model, peer, kind) {
        return true;
    }
    model.outbound_sessions.iter().any(|(sid, (id, action))| {
        *action == kind
            && id == peer
            && (kind == Kind::Benchmark
                || !model.panels.contains_key(sid)
                || model
                    .sessions
                    .get(sid)
                    .is_some_and(|label| label.contains("正在连接")))
    })
}

#[test]
fn session_and_pending_requests_are_scoped_to_the_service_id() {
    let mut model = Model::default();
    model.user = Some(1);
    for (id, role, machine) in [
        ("win", "win", Some("pc")),
        ("svc", "svc", Some("pc")),
        ("other", "win", None),
    ] {
        model.peers.push(Device {
            id: id.into(),
            name: id.into(),
            online: true,
            machine: machine.map(str::to_owned),
            role: Some(role.into()),
            last_seen: None,
            last_ip: None,
            app_version: None,
            form_factor: None,
            permissions: None, desktop_session: None,
        });
    }
    model
        .outbound_sessions
        .insert("desktop-svc".into(), ("svc".into(), Kind::Desktop));
    model
        .outbound_sessions
        .insert("port-svc".into(), ("svc".into(), Kind::Tcp));
    assert_eq!(
        existing_session(&model, "svc", Kind::Desktop).as_deref(),
        Some("desktop-svc")
    );
    assert_eq!(existing_session(&model, "win", Kind::Tcp), None);
    assert_eq!(existing_session(&model, "other", Kind::Desktop), None);
    model
        .outbound_sessions
        .insert("desktop-exact".into(), ("win".into(), Kind::Desktop));
    assert_eq!(
        existing_session(&model, "win", Kind::Desktop).as_deref(),
        Some("desktop-exact")
    );
    model.pending.insert("svc".into(), Instant::now());
    model.pending_kind.insert("svc".into(), Kind::Desktop);
    assert!(!connect_pending(&model, "win", Kind::Desktop));
    assert!(connect_pending(&model, "svc", Kind::Desktop));
    assert!(!connect_pending(&model, "win", Kind::Terminal));
    assert!(is_connecting(&model, "win", Kind::Desktop));
    model.pending.clear();
    model.pending_kind.clear();
    model.outbound_sessions.clear();
    model
        .outbound_sessions
        .insert("sid2".into(), ("win".into(), Kind::Desktop));
    model
        .sessions
        .insert("sid2".into(), "Win · 远程桌面 · 正在连接…".into());
    assert!(is_connecting(&model, "win", Kind::Desktop));
    model
        .panels
        .insert("sid2".into(), tools::PanelRef::default());
    model
        .sessions
        .insert("sid2".into(), "Win · 远程桌面".into());
    assert!(!is_connecting(&model, "win", Kind::Desktop));
    model.user = None;
    assert!(existing_session(&model, "win", Kind::Tcp).is_none());
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum DiagnosticPage {
    #[default]
    Overview,
    Sessions,
    Tools,
}

fn diagnostic_tabs(ui: &mut egui::Ui, page: &mut DiagnosticPage, count: usize) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().button_padding = vec2(10., 7.);
        ui.selectable_value(page, DiagnosticPage::Overview, "状态概览");
        ui.selectable_value(page, DiagnosticPage::Sessions, format!("当前会话  {count}"));
        ui.selectable_value(page, DiagnosticPage::Tools, "工具与日志");
    });
    ui.add_space(8.);
}

#[test]
fn diagnostics_fit_small_and_regular_windows() {
    for width in [280., 480.] {
        let ctx = egui::Context::default();
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    vec2(width, 500.),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    diagnostic_tabs(ui, &mut DiagnosticPage::default(), 12);
                    card(ui, Icon::Monitor, "Windows 被控服务", |ui| {
                        diagnostic_row(ui, "当前账号", "已绑定，可被控", positive(ui));
                    });
                    assert!(ui.min_rect().right() <= width + 0.5);
                });
            },
        );
    }
}

fn diagnostic_row(ui: &mut egui::Ui, title: &str, status: &str, color: Color32) {
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(title).color(ink(ui)));
        let width = ui
            .painter()
            .layout_no_wrap(
                status.into(),
                egui::TextStyle::Body.resolve(ui.style()),
                color,
            )
            .size()
            .x;
        ui.add_space((ui.available_width() - width - 12.).max(0.));
        ui.colored_label(color, status);
    });
}

#[derive(Default)]
pub(super) struct Home {
    local_name: String,
    pin: String,
    confirm: Option<(String, Msg)>,
    query: String,
    selected: String,
    apps: app_shelf::Shelf,
    pins: HashSet<String>,
    shortcuts: shortcuts::Preferences,
    diagnostics: bool,
    diagnostic_page: DiagnosticPage,
    permission_wait: HashMap<String, (Kind, bool, Instant)>,
    permission_confirm: Option<(String, Kind, bool, Msg)>,
    feishu: crate::audit::FeishuSettings,
    #[cfg(target_os = "macos")]
    permissions: Option<(Instant, bool)>,
    partner: Option<String>,
    reveal: bool,
    page: Page,
    machine_input: String,
    assist_android_access: protocol::AndroidAccess,
    code: String,
    fixed: String,
    feedback: String,
    notice: Option<(String, Instant, std::sync::Arc<std::sync::atomic::AtomicBool>)>,
    ffmpeg_cache: Option<Result<std::path::PathBuf, String>>,
    #[cfg(windows)]
    service_poll: Option<std::sync::mpsc::Receiver<String>>,
}

impl Home {
    #[cfg(windows)]
    pub(super) fn invalidate_ffmpeg_cache(&mut self) {
        self.ffmpeg_cache = None;
    }

    pub(super) fn needs_fast_repaint(&self) -> bool {
        self.diagnostics || self.notice.is_some() || self.partner.is_some()
    }
}

#[derive(Default, PartialEq, Copy, Clone)]
enum Page {
    #[default]
    Devices,
    Assist,
    Settings,
}
#[cfg(windows)]
#[derive(Clone)]
pub(super) struct Resume {
    selected: String,
    query: String,
    page: Page,
    diagnostics: bool,
}

impl Home {
    #[cfg(windows)]
    pub(super) fn resume(&self) -> Resume {
        Resume { selected: self.selected.clone(), query: self.query.clone(),
            page: self.page, diagnostics: self.diagnostics }
    }

    #[cfg(windows)]
    pub(super) fn restore(&mut self, saved: Resume) {
        self.selected = saved.selected;
        self.query = saved.query;
        self.page = saved.page;
        self.diagnostics = saved.diagnostics;
    }

    #[cfg(windows)]
    pub(super) fn idle_for_tray(&self) -> bool {
        self.confirm.is_none() && self.permission_confirm.is_none()
            && self.permission_wait.is_empty() && self.notice.is_none()
            && self.partner.is_none()
    }

    pub(super) fn load() -> Self {
        let pins = std::fs::read(identity::home().join("pins.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            pins,
            shortcuts:shortcuts::Preferences::load(),
            apps: app_shelf::Shelf::load(),
            #[cfg(windows)]
            local_name: std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows".into()),
            #[cfg(target_os = "macos")]
            local_name: service::computer_name(),
            ..Default::default()
        }
    }
}
fn key(d: &Device) -> &str {
    d.machine.as_ref().unwrap_or(&d.id)
}
fn controlled_peer<'a>(group: &[&'a Device]) -> Option<&'a Device> {
    group.iter().copied().find(|d| d.online && d.desktop_session.is_some())
}
#[test]
fn connection_presence_only_uses_online_group_members() {
    let rows:Vec<Device>=serde_json::from_value(serde_json::json!([
        {"id":"ui","name":"GUI7","online":true,"role":"ctrl","machine":"one"},
        {"id":"svc","name":"GUI7","online":true,"role":"svc","machine":"one",
         "desktop_session":{"sid":"abc","local":false}},
        {"id":"offline","name":"offline","online":false,"desktop_session":{"sid":"old","local":true}}
    ])).unwrap();
    assert_eq!(controlled_peer(&[&rows[0],&rows[1]]).unwrap().id,"svc");
    assert!(controlled_peer(&[&rows[0],&rows[2]]).is_none());
    let ctx=egui::Context::default();
    let _=ctx.run(Default::default(),|ctx|{ egui::CentralPanel::default().show(ctx,|ui|{
        let (local,blue)=control_caption(ui,true);
        let (other,orange)=control_caption(ui,false);
        assert_eq!(local,"本机已连接");
        assert_eq!(other,"其他设备已连接");
        assert_ne!(blue,orange);
    }); });
}
fn control_caption(ui: &egui::Ui, local: bool) -> (&'static str, Color32) {
    if local { ("本机已连接", accent(ui)) }
    else { ("其他设备已连接", if ui.visuals().dark_mode {
        Color32::from_rgb(255, 181, 105)
    } else { Color32::from_rgb(161, 83, 10) }) }
}
fn online(d: &Device) -> &'static str {
    if d.online { "在线" } else if d.role.as_deref() == Some("svc") { "服务离线" } else { "离线" }
}
fn role(d: &Device) -> &'static str {
    if d.is_android_host() { return "Android 屏幕共享"; }
    if d.controller_only() {
        return "仅主控";
    }
    match d.role.as_deref() {
        Some("svc") => "后台服务",
        _ => "前台客户端",
    }
}
fn primary(text: &str) -> egui::Button<'_> {
    egui::Button::new(RichText::new(text).color(Color32::WHITE)).fill(BLUE)
}
// Same approved atlas as iOS and Android. Keep hardware detection independent
// of the renderer and never label unknown legacy hardware as a different OS.
const DEVICE_ATLAS: &[u8] = include_bytes!("../../../ios/GDesk/Assets.xcassets/DeviceIcons.imageset/device-icons.png");
const DEVICE_FORMS: [&str; 9] = ["macbook","macmini","mac_desktop","win_laptop","win_desktop","iphone","ipad","android_phone","android_tablet"];
#[cfg(test)]
#[test]
fn approved_device_atlas_contains_nine_distinct_transparent_tiles(){
    let decoded=image::load_from_memory_with_format(DEVICE_ATLAS,image::ImageFormat::Png).unwrap().to_rgba8();
    assert_eq!(decoded.dimensions(),(576,576));
    let mut distinct=std::collections::HashSet::new();
    for i in 0..9{
        let tile=image::imageops::crop_imm(&decoded,(i%3)*192,(i/3)*192,192,192).to_image();
        assert_eq!(tile.get_pixel(0,0).0[3],0);
        assert!(tile.pixels().filter(|p|p.0[3]>0).count()>4000);
        assert!(distinct.insert(tile.into_raw()));
    }
}
fn device_form<'a>(group: &'a [&'a Device]) -> &'a str {
    let name=group[0].name.to_lowercase();
    group.iter().find_map(|d|d.form_factor.as_deref().filter(|form|!form.is_empty())).unwrap_or_else(|| {
        if name.contains("ipad"){"ipad"}else if name.contains("iphone"){"iphone"}
        else if name.contains("macbook"){"macbook"}else if name.contains("mac mini")||name.contains("macmini"){"macmini"}
        else if group[0].is_android_host()||name.contains("android"){if name.contains("tablet"){"android_tablet"}else{"android_phone"}}
        else if name.contains("notebook")||name.contains("laptop"){"win_laptop"}
        else if group[0].role.as_deref()==Some("mac"){"mac_desktop"}
        else if group.iter().any(|d|matches!(d.role.as_deref(),Some("win"|"svc"|"ctrl"|"ui"|"host"))){"win_desktop"}else{"unknown"}
    })
}
fn device_atlas(ctx:&egui::Context)->Option<egui::TextureHandle>{
    let key=egui::Id::new("gdesk_device_atlas_v1");
    if let Some(cached)=ctx.data_mut(|data|data.get_temp::<egui::TextureHandle>(key)){return Some(cached)}
    let decoded=image::load_from_memory_with_format(DEVICE_ATLAS,image::ImageFormat::Png).ok()?.to_rgba8();
    if decoded.dimensions()!=(576,576){return None}
    let texture=ctx.load_texture("gdesk-device-icons",egui::ColorImage::from_rgba_unmultiplied([576,576],decoded.as_raw()),egui::TextureOptions::LINEAR);
    ctx.data_mut(|data|data.insert_temp(key,texture.clone()));
    Some(texture)
}
fn device_art(ui:&egui::Ui,center:egui::Pos2,size:f32,group:&[&Device],tint:Color32)->bool{
    let Some(i)=DEVICE_FORMS.iter().position(|form|*form==device_form(group)) else{return false};
    let Some(atlas)=device_atlas(ui.ctx()) else{return false};
    let (x,y)=((i%3) as f32/3.,(i/3) as f32/3.);
    let uv=egui::Rect::from_min_max(egui::pos2(x,y),egui::pos2(x+1./3.,y+1./3.));
    ui.painter().image(atlas.id(),egui::Rect::from_center_size(center,vec2(size,size)),uv,tint);
    true
}
fn computer(ui: &egui::Ui, center: egui::Pos2, size: f32, group: &[&Device]) {
    let tint=if group.iter().any(|d|d.online){Color32::WHITE}else{Color32::from_white_alpha(145)};
    if device_art(ui,center,size,group,tint){return}
    // Neutral fallback for unsupported/unknown form factors.
    let p=ui.painter();let line=Stroke::new(1.6,muted(ui));
    p.rect_stroke(egui::Rect::from_center_size(center-vec2(0.,2.),vec2(size*0.76,size*0.52)),3.,line,egui::StrokeKind::Inside);
    p.line_segment([center+vec2(0.,size*0.22),center+vec2(0.,size*0.33)],line);
    p.line_segment([center+vec2(-size*0.22,size*0.33),center+vec2(size*0.22,size*0.33)],line);
}
fn cover(ui: &mut egui::Ui, d: &Device) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 172.), egui::Sense::hover());
    let p = ui.painter_at(r);
    let mut hash = 0xcbf29ce484222325u64;
    for b in key(d).as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    let tint = (hash % 38) as u8;
    #[cfg(target_os = "macos")]
    super::mac_glass::device_cover(&p, r, tint);
    #[cfg(not(target_os = "macos"))]
    {
        static WAVE: std::sync::OnceLock<[[(f32, f32); 81]; 3]> = std::sync::OnceLock::new();
        let wave = WAVE.get_or_init(|| {
            std::array::from_fn(|layer| {
                std::array::from_fn(|i| {
                    let x = i as f32 / 80.;
                    let y = 0.72 - 0.24 * x
                        + 0.115 * (x * 6. + layer as f32 * 1.45).sin()
                        + layer as f32 * 0.09;
                    (x, y)
                })
            })
        });
        p.rect_filled(r, 16., Color32::from_rgb(20, 43 + tint, 96 + tint));
        let mut mesh = egui::Mesh::default();
        let colors = [
            Color32::from_rgb(46, 100 + tint, 190),
            Color32::from_rgb(51, 147 + tint, 199),
            Color32::from_rgb(31, 86 + tint, 154),
        ];
        for (layer, points) in wave.iter().enumerate() {
            let color = colors[layer];
            for (i, &(x, y)) in points.iter().enumerate() {
                let idx = mesh.vertices.len() as u32;
                mesh.colored_vertex(r.lerp_inside(vec2(x, y)), color);
                mesh.colored_vertex(r.lerp_inside(vec2(x, 1.)), Color32::from_rgb(19, 51, 106));
                if i > 0 {
                    mesh.add_triangle(idx - 2, idx - 1, idx);
                    mesh.add_triangle(idx, idx - 1, idx + 1);
                }
            }
        }
        p.add(mesh);
    }
    let center = r.left_top() + vec2(31., 36.);
    p.circle_stroke(
        center - vec2(0., 4.),
        5.,
        Stroke::new(2_f32, Color32::WHITE),
    );
    p.rect_filled(
        egui::Rect::from_center_size(center + vec2(0., 3.), vec2(16., 12.)),
        3.,
        Color32::WHITE,
    );
    p.text(
        center + vec2(17., 0.),
        egui::Align2::LEFT_CENTER,
        "GDesk   /   远程桌面",
        egui::FontId::proportional(13.),
        Color32::WHITE,
    );
    let mut name_clip=r.shrink(18.);
    if r.width()>=240. && device_art(ui,r.right_center()-vec2(60.,0.),96.,&[d],Color32::WHITE){
        name_clip.max.x-=104.;
    }
    p.with_clip_rect(name_clip).text(
        r.left_bottom() + vec2(23., -23.),
        egui::Align2::LEFT_BOTTOM,
        &d.name,
        egui::FontId::proportional(27.),
        Color32::WHITE,
    );
}
#[derive(Clone, Copy)]
enum Icon {
    User,
    Update,
    Settings,
    Lock,
    Monitor,
    Terminal,
    Folder,
    Route,
    Speed,
    Paste,
    Check,
}

fn icon(ui: &egui::Ui, center: egui::Pos2, kind: Icon, color: Color32) {
    let p = ui.painter();
    let at = |x, y| center + vec2(x, y);
    let stroke = Stroke::new(1.7_f32, color);
    let line = |x, y, u, v| {
        p.line_segment([at(x, y), at(u, v)], stroke);
    };
    let rect = |x, y, w, h| {
        p.rect_stroke(
            egui::Rect::from_min_size(at(x, y), vec2(w, h)),
            2.,
            stroke,
            egui::StrokeKind::Middle,
        );
    };
    match kind {
        Icon::User => {
            p.circle_stroke(at(0., -4.), 3.5, stroke);
            p.add(egui::epaint::QuadraticBezierShape::from_points_stroke(
                [at(-7., 8.), at(0., -4.), at(7., 8.)],
                false,
                Color32::TRANSPARENT,
                stroke,
            ));
        }
        Icon::Update => {
            line(0., -8., 0., 3.);
            line(-4., -1., 0., 3.);
            line(4., -1., 0., 3.);
            line(-7., 4., -7., 7.);
            line(7., 4., 7., 7.);
            line(-7., 7., 7., 7.);
        }
        Icon::Settings => {
            for (x, y) in [(-3., -4.), (3., 4.)] {
                line(-8., y, x - 2.5, y);
                line(x + 2.5, y, 8., y);
                p.circle_stroke(at(x, y), 2.5, stroke);
            }
        }
        Icon::Lock => {
            rect(-7., -1., 14., 10.);
            line(0., 3., 0., 5.);
            p.add(egui::epaint::QuadraticBezierShape::from_points_stroke(
                [at(-4., -1.), at(0., -15.), at(4., -1.)],
                false,
                Color32::TRANSPARENT,
                stroke,
            ));
        }
        Icon::Monitor => {
            rect(-8., -7., 16., 11.);
            line(0., 4., 0., 8.);
            line(-5., 8., 5., 8.);
        }
        Icon::Terminal => {
            line(-7., -5., -2., 0.);
            line(-2., 0., -7., 5.);
            line(0., 5., 7., 5.);
        }
        Icon::Folder => {
            rect(-8., -4., 16., 11.);
            line(-7., -4., -7., -7.);
            line(-7., -7., -2., -7.);
            line(-2., -7., 1., -4.);
        }
        Icon::Route => {
            rect(-8., -7., 6., 6.);
            rect(2., 1., 6., 6.);
            line(-5., -1., -5., 4.);
            line(-5., 4., 2., 4.);
        }
        Icon::Speed => {
            p.circle_stroke(center, 8., stroke);
            line(0., 1., 4., -4.);
            p.circle_filled(at(0., 1.), 1.7, color);
        }
        Icon::Check => {
            line(-7., 0., -2., 5.);
            line(-2., 5., 7., -5.);
        }
        Icon::Paste => {
            rect(-6., -6., 12., 14.);
            rect(-3., -8., 6., 4.);
            line(-3., 0., 3., 0.);
            line(-3., 4., 1., 4.);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActionState {
    Idle,
    Busy,
    Open,
}

fn device_action_state(model: &Model, peer: &str, kind: Kind) -> ActionState {
    if is_connecting(model, peer, kind) {
        ActionState::Busy
    } else if kind != Kind::Benchmark
        && existing_session(model, peer, kind).is_some_and(|sid| {
            kind != Kind::Desktop || !model.app_window_sessions.contains(&sid)
        })
    {
        ActionState::Open
    } else {
        ActionState::Idle
    }
}

#[derive(Clone, Copy)]
struct DeviceAction {
    kind: Kind,
    icon: Icon,
    labels: [&'static str; 3],
}

const DEVICE_ACTIONS: [DeviceAction; 5] = [
    DeviceAction {
        kind: Kind::Desktop,
        icon: Icon::Monitor,
        labels: ["连接桌面", "连接中…", "打开窗口"],
    },
    DeviceAction {
        kind: Kind::Terminal,
        icon: Icon::Terminal,
        labels: ["终端", "连接中…", "打开终端"],
    },
    DeviceAction {
        kind: Kind::Files,
        icon: Icon::Folder,
        labels: ["文件", "连接中…", "打开文件"],
    },
    DeviceAction {
        kind: Kind::Tcp,
        icon: Icon::Route,
        labels: ["端口映射", "连接中…", "查看映射"],
    },
    DeviceAction {
        kind: Kind::Benchmark,
        icon: Icon::Speed,
        labels: ["测速", "测速中…", "测速"],
    },
];

fn device_action(
    ui: &mut egui::Ui,
    spec: DeviceAction,
    state: ActionState,
    can_connect: bool,
) -> egui::Response {
    let title = spec.labels[match state {
        ActionState::Idle => 0,
        ActionState::Busy => 1,
        ActionState::Open => 2,
    }];
    action(
        ui,
        spec.icon,
        title,
        &spec.labels,
        can_connect || state == ActionState::Open,
        spec.kind == Kind::Desktop,
        state,
    )
}

fn action(
    ui: &mut egui::Ui,
    symbol: Icon,
    title: &str,
    labels: &[&str],
    enabled: bool,
    primary: bool,
    state: ActionState,
) -> egui::Response {
    let font = egui::TextStyle::Button.resolve(ui.style());
    let width = labels.iter().fold(0.0_f32, |width, label| {
        let text_width = ui
            .painter()
            .layout_no_wrap(format!("      {label}"), font.clone(), ink(ui))
            .size()
            .x;
        width
            .max(label.chars().count() as f32 * 16. + 48.)
            .max(text_width + 2. * ui.spacing().button_padding.x)
    });
    let loading = state == ActionState::Busy;
    let open = state == ActionState::Open;
    let mut button = egui::Button::new(
        RichText::new(format!("      {title}"))
            .text_style(egui::TextStyle::Button)
            .color(if primary && !open {
                Color32::WHITE
            } else {
                ink(ui)
            }),
    )
    .wrap_mode(egui::TextWrapMode::Extend)
    .min_size(vec2(width, 38.));
    if open {
        button = button.fill(Surface::PositiveTint.get(ui.ctx()));
    } else if primary {
        button = button.fill(BLUE);
    }

    let response = ui.add_enabled(enabled && !loading, button);
    let icon_center = response.rect.left_center() + vec2(17., 0.);
    if loading {
        let spinner_color = if primary { Color32::WHITE } else { accent(ui) };
        // Painting the spinner must not advance the wrapping row's layout cursor.
        let mut overlay = ui.new_child(
            egui::UiBuilder::new()
                .id_salt((response.id, "spinner"))
                .max_rect(egui::Rect::from_center_size(icon_center, vec2(16., 16.)))
                .layout(egui::Layout::centered_and_justified(
                    egui::Direction::LeftToRight,
                )),
        );
        overlay.set_clip_rect(ui.clip_rect().intersect(response.rect));
        overlay.add(egui::Spinner::new().size(15.).color(spinner_color));
    } else {
        icon(
            ui,
            icon_center,
            if open { Icon::Check } else { symbol },
            if open {
                positive(ui)
            } else if !enabled {
                muted(ui)
            } else if primary {
                Color32::WHITE
            } else {
                accent(ui)
            },
        );
    }
    response
}

#[test]
fn device_action_states_keep_button_row_positions_and_sizes() {
    fn positions(width: f32, state: ActionState) -> Vec<egui::Rect> {
        let ctx = egui::Context::default();
        let mut buttons = Vec::new();
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    vec2(width, 260.),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        buttons.clear();
                        buttons.extend(
                            DEVICE_ACTIONS.map(|spec| device_action(ui, spec, state, true).rect),
                        );
                    });
                });
            },
        );
        buttons
    }
    for width in [155., 315., 600.] {
        let idle = positions(width, ActionState::Idle);
        assert_eq!(idle, positions(width, ActionState::Busy), "busy at {width}");
        assert_eq!(idle, positions(width, ActionState::Open), "open at {width}");
        for (i, rect) in idle.iter().enumerate() {
            assert!(idle[i + 1..].iter().all(|other| !rect.intersects(*other)));
        }
    }
}

#[test]
fn tool_buttons_only_show_open_for_an_existing_ready_window() {
    let mut model = Model::default();
    for kind in [
        Kind::Desktop,
        Kind::Terminal,
        Kind::Files,
        Kind::Tcp,
        Kind::Benchmark,
    ] {
        assert_eq!(device_action_state(&model, "peer", kind), ActionState::Idle);
        model.pending.insert("peer".into(), Instant::now());
        model.pending_kind.insert("peer".into(), kind);
        assert_eq!(device_action_state(&model, "peer", kind), ActionState::Busy);
        model.pending.clear();
        model.pending_kind.clear();
        model
            .outbound_sessions
            .insert("sid".into(), ("peer".into(), kind));
        assert_eq!(device_action_state(&model, "peer", kind), ActionState::Busy);
        model
            .panels
            .insert("sid".into(), tools::PanelRef::default());
        assert_eq!(
            device_action_state(&model, "peer", kind),
            if kind == Kind::Benchmark {
                ActionState::Busy
            } else {
                ActionState::Open
            },
        );
        model.outbound_sessions.clear();
        model.panels.clear();
        assert_eq!(device_action_state(&model, "peer", kind), ActionState::Idle);
    }
}

#[test]
fn desktop_and_app_window_never_reuse_each_others_session() {
    let ctx = egui::Context::default();
    let mut model = Model::default();
    model.outbound_sessions.insert("sid".into(), ("peer".into(), Kind::Desktop));
    model.panels.insert("sid".into(), tools::PanelRef::default());

    assert!(App::focus_matching_session(&ctx, &mut model, "peer", Kind::Desktop, true));
    assert!(model.failure.take().is_some());
    assert!(model.focus_requests.is_empty());
    model.app_window_sessions.insert("sid".into());
    assert_eq!(device_action_state(&model, "peer", Kind::Desktop), ActionState::Idle);
    assert!(App::focus_matching_session(&ctx, &mut model, "peer", Kind::Desktop, false));
    assert!(model.failure.take().is_some());
    assert!(model.focus_requests.is_empty());
    assert!(App::focus_matching_session(&ctx, &mut model, "peer", Kind::Desktop, true));
    assert!(model.focus_requests.contains("sid"));
}

fn connection_profile_controls(ui:&mut egui::Ui,p:&mut preferences::Profile){
    profile_display_controls(ui,p);
    ui.separator();profile_input_controls(ui,p);
    ui.separator();profile_privacy_controls(ui,p);
}
fn profile_display_controls(ui:&mut egui::Ui,p:&mut preferences::Profile){
    ui.strong("画面布局");
    super::layout_cards(ui,&mut p.layout);
    ui.add_space(6.);
    ui.strong("远端显示适配");
    toggle(ui,&mut p.match_remote_display,"匹配本机分辨率");
    if p.match_remote_display {
        toggle(ui,&mut p.match_remote_window,"跟随远控窗口大小");
        super::density_menu(ui,&mut p.display_density);
    }
    ui.separator();
    ui.strong("色彩");
    ui.horizontal_wrapped(|ui|{use tools::ColorMode::*;for value in [True,High,Indexed,Gray]{ui.selectable_value(&mut p.color,value,value.label());}});
}
fn profile_input_controls(ui:&mut egui::Ui,p:&mut preferences::Profile){
    ui.strong("鼠标与触控板");
    ui.horizontal_wrapped(|ui|{ui.label("鼠标");ui.selectable_value(&mut p.mouse,MousePolicy::Auto,"自动");ui.selectable_value(&mut p.mouse,MousePolicy::Desktop,"桌面定位");ui.selectable_value(&mut p.mouse,MousePolicy::Game,"相对移动");});
    ui.horizontal_wrapped(|ui|{ui.label("触控板捏合");ui.selectable_value(&mut p.zoom,false,"本机画面");ui.selectable_value(&mut p.zoom,true,"远端内容");});
    toggle(ui,&mut p.arrow,"显示本机鼠标箭头");
    ui.horizontal(|ui|{
        ui.label("鼠标灵敏度");
        let mut gain=p.gain.unwrap_or(1.);
        if ui.add(egui::Slider::new(&mut gain,0.25..=4.).step_by(0.05).suffix(" ×")).changed(){p.gain=Some(gain);}
        if ui.button("重置").clicked(){p.gain=None;}
    });
    ui.separator();ui.strong("声音");
    let prior=if !p.sound{0}else if p.sound_both{2}else{1};let mut sound=prior;
    ui.horizontal(|ui|{ui.selectable_value(&mut sound,0,"关闭");ui.selectable_value(&mut sound,1,"仅主控");ui.selectable_value(&mut sound,2,"两端播放");});
    if sound!=prior{p.sound=sound!=0;p.sound_both=sound==2;}
    ui.separator();ui.strong("剪贴板");
    let mut sync=p.clipboard_flags & clipboard::TEXT != 0 || p.clipboard_files_on_paste;
    if toggle(ui,&mut sync,"同步剪贴板"){p.clipboard_flags=if sync{clipboard::TEXT}else{0};p.clipboard_files_on_paste=sync;}
}
fn profile_privacy_controls(ui:&mut egui::Ui,p:&mut preferences::Profile){
    ui.strong("操作与隐私");
    ui.horizontal(|ui|{ui.selectable_value(&mut p.watch,false,"远程控制");ui.selectable_value(&mut p.watch,true,"仅观看");});
    toggle(ui,&mut p.privacy_screen,"连接时开启隐私屏");
    toggle(ui,&mut p.lock_on_disconnect,"断开时锁屏");
    ui.separator();ui.strong("诊断");
    toggle(ui,&mut p.stats,"性能浮窗");
}

fn connection_video_controls(ui:&mut egui::Ui,mode:&mut video::Settings,android:bool,windows:bool){
    ui.label("传输分辨率");super::resolution_controls(ui,mode);
    ui.label("帧率");super::fps_controls(ui,&mut mode.fps);
    super::bitrate_control(ui,"connection-bitrate",&mut mode.rate);
    if !android{super::codec_controls(ui,&mut mode.hevc);}
    if windows && !android {super::native_gpu_controls(ui,mode);}
}

fn device_connection_settings(ui: &mut egui::Ui, model: &mut Model, peer: &str, android: bool) {
    let windows=model.peers.iter().any(|d|d.id==peer && matches!(d.role.as_deref(),Some("svc"|"host"|"windows")));
    egui::CollapsingHeader::new("连接设置")
        .id_salt(("device-connection-settings", peer))
        .show(ui, |ui| {
            let preferences = &model.preferences;
            let before = preferences.profile(peer);
            let mut profile = before;
            let before_route = preferences.route(peer);
            let mut route = before_route;
            let before_video =
                preferences.video_mode(peer, route == preferences::RouteChoice::Relay);
            let mut video = before_video;
            let customized =
                preferences.devices.contains_key(peer) || preferences.routes.contains_key(peer);

            let reset_id=ui.id().with(("reset-device-profile",peer));
            let mut confirm_reset=ui.ctx().data_mut(|d|d.get_temp::<bool>(reset_id)).unwrap_or(false) && customized;
            let reset=ui.horizontal_wrapped(|ui|{
                ui.weak(if customized {"设备专属设置"}else{"使用全局默认"});
                if confirm_reset {
                    if ui.button("取消").clicked(){confirm_reset=false;}
                    if ui.button("确认恢复全局默认").on_hover_text("只清除此设备的独立设置").clicked(){confirm_reset=false;return true;}
                }else if ui.add_enabled(customized,egui::Button::new("恢复默认")).clicked(){confirm_reset=true;}
                false
            }).inner;
            ui.ctx().data_mut(|d|d.insert_temp(reset_id,confirm_reset));
            if reset {
                model.preferences.devices.remove(peer);
                model.preferences.routes.remove(peer);
                model.save_preferences();
                return;
            }

            let routes =
                preferences::RouteChoice::ALL.map(|choice| (choice, choice.label().into()));
            if let Some(index) = segmented_choice(ui, "连接线路", &route, &routes).inner {
                route = routes[index].0;
            }
            ui.separator();
            ui.label("传输画质");
            connection_video_controls(ui, &mut video, android, windows);
            ui.separator();
            if !android {connection_profile_controls(ui, &mut profile);} else {
                ui.horizontal_wrapped(|ui|{ui.label("画面布局");ui.selectable_value(&mut profile.layout,0,"1:1");ui.selectable_value(&mut profile.layout,1,"适应窗口");});
                toggle(ui,&mut profile.stats,"性能浮窗");
            }

            let changed =
                model
                    .preferences
                    .record(peer, before, profile, Some((before_video, video)));
            if route != before_route {
                if route == model.preferences.default_route {
                    model.preferences.routes.remove(peer);
                } else {
                    model.preferences.routes.insert(peer.into(), route);
                }
            }
            if changed || route != before_route {
                model.save_preferences();
            }
        });
}

fn segmented_choice<T: PartialEq>(
    ui: &mut egui::Ui,
    title: &str,
    current: &T,
    choices: &[(T, String)],
) -> egui::InnerResponse<Option<usize>> {
    const INSET: f32 = 3.;
    const GAP: f32 = 2.;
    let (track, accent, hover, ink) = if ui.visuals().dark_mode {
        (
            Color32::from_rgb(32, 43, 57),
            Color32::from_rgb(41, 75, 119),
            Color32::from_rgb(47, 60, 77),
            Color32::from_rgb(230, 240, 252),
        )
    } else {
        (
            Color32::from_rgb(241, 245, 250),
            Color32::from_rgb(217, 234, 255),
            Color32::from_rgb(230, 237, 246),
            ink(ui),
        )
    };
    ui.label(RichText::new(title).strong());
    Frame::new()
        .fill(track)
        .corner_radius(RADIUS)
        .inner_margin(INSET)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing = vec2(GAP, GAP);
            ui.spacing_mut().button_padding = vec2(7., 3.);
            {
                let visuals = ui.visuals_mut();
                visuals.selection.bg_fill = accent;
                visuals.selection.stroke = Stroke::new(1_f32, ink);
                visuals.widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
                visuals.widgets.inactive.bg_stroke = Stroke::NONE;
                visuals.widgets.hovered.weak_bg_fill = hover;
                visuals.widgets.hovered.expansion = 0.;
                visuals.widgets.active.expansion = 0.;
            }

            let width = ui.available_width().max(1.);
            let font = egui::TextStyle::Button.resolve(ui.style());
            let mut selected = None;
            ui.horizontal_wrapped(|ui| {
                for (index, (value, label)) in choices.iter().enumerate() {
                    let is_selected = current == value;
                    let natural_width = ui
                        .painter()
                        .layout_no_wrap(label.clone(), font.clone(), ink)
                        .size()
                        .x
                        + 2. * ui.spacing().button_padding.x;
                    let response = ui.add_sized(
                        vec2(natural_width.ceil().max(30.).min(width), 24.),
                        egui::Button::new(label.as_str())
                            .wrap()
                            .selected(is_selected)
                            .corner_radius(RADIUS.saturating_sub(2)),
                    );
                    response.widget_info(|| {
                        egui::WidgetInfo::selected(
                            egui::WidgetType::RadioButton,
                            ui.is_enabled(),
                            is_selected,
                            label,
                        )
                    });
                    if response.clicked() && !is_selected {
                        selected = Some(index);
                    }
                }
            });
            selected
        })
}

#[test]
fn segmented_choice_wraps_and_selects_without_reclicking_active_option() {
    fn render(
        ctx: &egui::Context,
        width: f32,
        current: u8,
        events: Vec<egui::Event>,
    ) -> (Option<usize>, egui::Rect) {
        let mut result = None;
        let mut bounds = egui::Rect::NOTHING;
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    vec2(width, 200.),
                )),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let selection = segmented_choice(
                        ui,
                        "Route",
                        &current,
                        &[
                            (0, "Automatic selection".into()),
                            (1, "Direct only".into()),
                            (2, "Relay only".into()),
                        ],
                    );
                    result = selection.inner;
                    bounds = selection.response.rect;
                });
            },
        );
        (result, bounds)
    }

    let narrow = egui::Context::default();
    let (_, stacked) = render(&narrow, 120., 0, vec![]);
    let wide = egui::Context::default();
    let (_, horizontal) = render(&wide, 560., 0, vec![]);
    assert!(
        stacked.height() > horizontal.height() + 20. && stacked.width() <= 120.,
        "{stacked:?} / {horizontal:?}"
    );

    assert!(
        horizontal.width() < 300. && horizontal.height() <= 32.,
        "{horizontal:?}"
    );
    let pos = egui::pos2(horizontal.right() - 25., horizontal.center().y);
    let event = |pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    render(
        &wide,
        560.,
        0,
        vec![egui::Event::PointerMoved(pos), event(true)],
    );
    assert_eq!(render(&wide, 560., 0, vec![event(false)]).0, Some(2));
    render(&wide, 560., 2, vec![event(true)]);
    assert_eq!(render(&wide, 560., 2, vec![event(false)]).0, None);
}

fn card(ui: &mut egui::Ui, symbol: Icon, title: &str, draw: impl FnOnce(&mut egui::Ui)) {
    Frame::new()
        .fill(Surface::Card.get(ui.ctx()))
        .stroke(Stroke::new(1_f32, Surface::Hairline.get(ui.ctx())))
        .corner_radius(14.)
        .inner_margin(16.)
        .show(ui, |ui| {
            // Frame and ScrollArea can inherit a horizontal parent layout.
            // A settings card must always lay its header and body vertically.
            let width=ui.available_width();
            ui.with_layout(egui::Layout::top_down(egui::Align::Min),|ui|{
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 9.;
            ui.spacing_mut().button_padding = vec2(10., 6.);
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(34., 34.), egui::Sense::hover());
                ui.painter()
                    .rect_filled(r, 10., Surface::Emblem.get(ui.ctx()));
                icon(ui, r.center(), symbol, accent(ui));
                ui.label(RichText::new(title).size(18.).strong().color(ink(ui)));
            });
            draw(ui);
            });
        });
    ui.add_space(9.);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum SettingsSection {
    Account,
    Logs,
    Notifications,
    Host,
    Connection,
    Input,
    Privacy,
    Appearance,
    Updates,
}

impl SettingsSection {
    const ALL: [Self; 9] = [
        Self::Account, Self::Appearance, Self::Notifications,
        Self::Host, Self::Connection, Self::Input, Self::Privacy,
        Self::Logs, Self::Updates,
    ];
    fn group(self)->&'static str {
        match self {Self::Account|Self::Appearance|Self::Notifications=>"应用",Self::Host|Self::Connection|Self::Input|Self::Privacy=>"远程连接",_=>"系统"}
    }

    fn visible(self, elevated: bool) -> bool {
        !elevated || !matches!(self,Self::Connection|Self::Input|Self::Privacy|Self::Appearance)
    }

    fn label(self) -> (&'static str, &'static str, Icon) {
        match self {
            Self::Account => ("账号", "GDesk 账号", Icon::User),
            Self::Logs => ("日志", "日志与诊断", Icon::Terminal),
            Self::Notifications => ("通知", "通知", Icon::Check),
            Self::Host => ("被控端", "本机被控设置", Icon::Monitor),
            Self::Connection => ("默认画面", "默认画面", Icon::Monitor),
            Self::Input => ("输入与声音", "默认输入与声音", Icon::Settings),
            Self::Privacy => ("连接与隐私", "默认连接与隐私", Icon::Route),
            Self::Appearance => ("外观", "外观与启动", Icon::Settings),
            Self::Updates => ("更新", "软件更新", Icon::Update),
        }
    }
}

fn settings_nav_button(ui: &mut egui::Ui, section: SettingsSection, selected:bool, vertical:bool) -> egui::Response {
    let (short, title, symbol) = section.label();
    let (_, r) = ui.allocate_space(vec2(if vertical{ui.available_width().max(140.)}else{78.}, if vertical{32.}else{44.}));
    let response = ui.interact(
        r,
        egui::Id::new(("settings-chapter-button", section)),
        egui::Sense::click(),
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, title));
    let p = ui.painter();
    if selected || response.hovered() || response.has_focus() {
        p.rect_filled(r, 7., if cfg!(target_os = "macos") { Surface::Hover.get(ui.ctx()) } else { Color32::from_rgb(230, 241, 255) });
    }
    if vertical {
        if selected{p.rect_filled(egui::Rect::from_min_size(r.min+vec2(0.,6.),vec2(3.,20.)),2.,accent(ui));}
        icon(ui,r.left_center()+vec2(17.,0.),symbol,accent(ui));
        p.text(r.left_center()+vec2(34.,0.),egui::Align2::LEFT_CENTER,title,egui::FontId::proportional(13.),ink(ui));
        return response.on_hover_text(title);
    }
    icon(ui, r.center_top() + vec2(0., 13.), symbol, accent(ui));
    p.text(
        r.center_bottom() - vec2(0., 4.),
        egui::Align2::CENTER_BOTTOM,
        short,
        egui::FontId::proportional(13.),
        ink(ui),
    );
    response.on_hover_text(title)
}

fn settings_content_scroll(ui:&mut egui::Ui,selected:SettingsSection,draw:&mut impl FnMut(&mut egui::Ui,SettingsSection)){
    let scroll=egui::ScrollArea::vertical().id_salt(("settings-content",selected))
        .auto_shrink([false,false]).show(ui,|ui|{
            let width=ui.available_width();
            ui.with_layout(egui::Layout::top_down(egui::Align::Min),|ui|{
                ui.set_width(width);
                draw(ui,selected);
                #[cfg(test)] if ui.ctx().data(|d|d.get_temp::<bool>(egui::Id::new("qa-settings-bottom")).unwrap_or(false)){
                    ui.scroll_to_cursor(Some(egui::Align::BOTTOM));
                }
            });
        });
    #[cfg(test)] ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new("qa-settings-geometry"),(scroll.inner_rect,scroll.content_size,scroll.state.offset)));
    #[cfg(not(test))] let _=scroll;
}

fn settings_page(ui: &mut egui::Ui,elevated:bool,mut draw:impl FnMut(&mut egui::Ui,SettingsSection)) {
    let selected_id=egui::Id::new("settings-selected-chapter");
    let query_id=egui::Id::new("settings-query");
    let mut selected=ui.ctx().data_mut(|d|d.get_temp::<SettingsSection>(selected_id)).unwrap_or(SettingsSection::Account);
    let mut query=ui.ctx().data_mut(|d|d.get_temp::<String>(query_id)).unwrap_or_default();
    ui.horizontal_wrapped(|ui|{ui.label(RichText::new("设置").size(25.).strong().color(ink(ui)));ui.add(egui::TextEdit::singleline(&mut query).hint_text("搜索设置").desired_width(144.));if !query.is_empty() && ui.small_button("×").on_hover_text("清空搜索").clicked(){query.clear();}});
    let keyword=query.trim().to_lowercase();
    let matches=|s:SettingsSection|{let (_,title,_)=s.label();let extra=match s {SettingsSection::Account=>"账号 登录 设备 退出",SettingsSection::Logs=>"连接记录 操作日志 诊断 日志",SettingsSection::Notifications=>"系统通知 飞书",SettingsSection::Host=>"授权 被控 屏幕录制 辅助功能 虚拟屏 服务",SettingsSection::Connection=>"布局 画质 分辨率 DPI 缩放 帧率 码率 GPU 色彩",SettingsSection::Input=>"鼠标 键盘 输入 声音 剪贴板 触控板 快捷键 灵敏度",SettingsSection::Privacy=>"路线 路由 隐私 锁屏 控制 观看 性能",SettingsSection::Appearance=>"无边框 后台 托盘 启动 外观 工具栏",SettingsSection::Updates=>"GitHub Cloudflare 检查更新 下载 代理 版本"};format!("{title} {extra}").to_lowercase().contains(&keyword)};
    let sections:Vec<_>=SettingsSection::ALL.into_iter().filter(|s|s.visible(elevated)&&matches(*s)).collect();
    if sections.is_empty(){ui.label("没有匹配的设置分类");ui.ctx().data_mut(|d|d.insert_temp(query_id,query));return;}
    if !sections.contains(&selected){selected=sections[0];}
    if ui.available_width()>=460. {
        ui.horizontal_top(|ui|{
            ui.vertical(|ui|{
                ui.set_width(148.);
                egui::ScrollArea::vertical().id_salt("settings-sidebar").auto_shrink([false,false]).show(ui,|ui|{
                    ui.spacing_mut().item_spacing.y=2.;
                    let mut group="";
                    for section in sections.iter().copied(){
                        if section.group()!=group {group=section.group();ui.add_space(4.);ui.weak(group);}
                        if settings_nav_button(ui,section,section==selected,true).clicked(){selected=section;}
                    }
                });
            });
            ui.separator();
            let width=ui.available_width();
            ui.with_layout(egui::Layout::top_down(egui::Align::Min),|ui|{ui.set_width(width);settings_content_scroll(ui,selected,&mut draw);});
        });
    } else {
        egui::ScrollArea::horizontal().id_salt("settings-chapters").auto_shrink([false,true]).show(ui,|ui|{ui.horizontal(|ui|{
            for section in sections {if settings_nav_button(ui,section,section==selected,false).clicked(){selected=section;}}
        });});
        ui.separator();
        settings_content_scroll(ui,selected,&mut draw);
    }
    ui.ctx().data_mut(|d|{d.insert_temp(selected_id,selected);d.insert_temp(query_id,query);});
}

fn account_content(ui:&mut egui::Ui,m:&mut Model,home:&mut Home,tx:&mpsc::Sender<Msg>){
        if !m.online || !m.account_ready {
            ui.weak("正在连接账号服务…");
            return;
        }
        let mut action = None;
        if let Some(user) = m.user {
            ui.label(format!(
                "账号 #{user}  ·  已关联 {}",
                m.providers
                    .iter()
                    .map(|p| if p == "github" { "GitHub" } else { "Microsoft" })
                    .collect::<Vec<_>>()
                    .join("、")
            ));
        } else {
            ui.weak("同一账号下的电脑可互相访问。首次登录将创建账号。");
        }
        if ["github","microsoft"].iter().any(|p|!m.providers.iter().any(|v|v==p)) {
        ui.horizontal_wrapped(|ui| {
            for (p, title) in [("github", "GitHub"), ("microsoft", "Microsoft")] {
                if m.providers.iter().any(|v| v == p) {
                    continue;
                }
                let label = if m.user.is_some() {
                    format!("关联 {title}")
                } else {
                    format!("使用 {title} 登录")
                };
                if ui.button(label).clicked() {
                    action = Some(Msg::Authorize {
                        provider: p.into(),
                        delete: false,
                    });
                }
            }
        });
        }
        if m.awaiting_pin {
            ui.label("浏览器授权后输入 8 位确认码 · 10 分钟有效");
            ui.horizontal_wrapped(|ui| {
                let field = edit_menu(
                    ui,
                    egui::TextEdit::singleline(&mut home.pin)
                        .hint_text("确认码")
                        .password(true)
                        .char_limit(8)
                        .desired_width(112.),
                    true,
                );
                if self::action(
                    ui,
                    Icon::Paste,
                    "粘贴验证码",
                    &["粘贴验证码"],
                    true,
                    false,
                    ActionState::Idle,
                )
                .clicked()
                {
                    match clipboard::legacy_read() {
                        Ok(text) if valid_pin(text.trim()) => {
                            home.pin = text.trim().to_owned();
                            m.auth_error.clear();
                            field.request_focus();
                        }
                        _ => m.auth_error = "请先复制 8 位数字确认码".into(),
                    }
                }
                if ui.add(primary("确认")).clicked()
                    || (field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                {
                    if valid_pin(&home.pin) {
                        action = Some(Msg::ConfirmAccount(std::mem::take(&mut home.pin)));
                    } else {
                        m.auth_error = "请输入 8 位确认码".into();
                    }
                }
                if ui.button("取消").clicked() {
                    m.awaiting_pin = false;
                    home.pin.clear();
                }
            });
        }
        if !m.auth_error.is_empty() {
            ui.colored_label(negative(ui), &m.auth_error);
        }
        if let Some(p) = m.providers.first() {
            ui.collapsing("管理已登录设备", |ui| {
                for peer in &m.peers {
                    ui.horizontal_wrapped(|ui| {
                        let short_id = peer.id.get(..8).unwrap_or(&peer.id);
                        let name = format!("{} · {} · {short_id}", peer.name, role(peer));
                        ui.label(&name);
                        if let Some(presence) = crate::audit::presence(peer) {
                            ui.weak(presence);
                        }
                        if ui.button("移除").clicked() {
                            home.confirm = Some((
                                format!("移除 {name} 并断开其所有会话？"),
                                Msg::RemoveDevice(peer.id.clone()),
                            ));
                        }
                    });
                }
                ui.weak("Windows 服务独立登录。若要停止后台访问，请单独移除服务。");
            });
            ui.horizontal_wrapped(|ui|{
                let logout=ui.button("退出登录");
                #[cfg(test)] ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new("qa-account-logout"),logout.rect));
                if logout.clicked(){
                    home.confirm=Some(("退出本机并断开会话？独立安装的 Windows 服务仍保留登录。".into(),Msg::Logout));
                }
                let delete=ui.add(egui::Button::new(RichText::new("注销账号").color(negative(ui))));
                #[cfg(test)] ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new("qa-account-delete"),delete.rect));
                if delete.clicked(){
                    home.confirm=Some((format!("将永久删除账号及所有登录关联，断开所有设备。请通过 {p} 重新授权后输入确认码。"),Msg::Authorize{provider:p.clone(),delete:true}));
                }
            });
        }
        if let Some(msg) = action {
            m.auth_error.clear();
            if tx.try_send(msg).is_err() {
                m.auth_error = "连接忙，请重试".into();
            }
        }
}

#[cfg(all(test,windows))]
pub(super) fn qa_account_settings_page(ui:&mut egui::Ui){
    let (tx,_rx)=mpsc::channel(8);
    let mut m=Model{online:true,account_ready:true,user:Some(1),providers:vec!["github".into(),"microsoft".into()],..Default::default()};
    let mut home=Home::default();
    settings_page(ui,false,|ui,_|card(ui,Icon::User,"GDesk 账号",|ui|account_content(ui,&mut m,&mut home,&tx)));
}
#[test]
fn settings_account_card_at_narrow_and_wide_sizes(){
    let (tx,_rx)=mpsc::channel(8);
    for width in [340.,460.,540.,700.,1000.]{
        let ctx=egui::Context::default();
        #[cfg(windows)] if let Ok(data)=std::fs::read(r"C:\Windows\Fonts\msyh.ttc"){
            let mut fonts=egui::FontDefinitions::default();
            fonts.font_data.insert("test-cjk".into(),egui::FontData::from_owned(data).into());
            for names in fonts.families.values_mut(){names.push("test-cjk".into());}
            ctx.set_fonts(fonts);
        }
        let mut m=Model{online:true,account_ready:true,user:Some(1),providers:vec!["github".into(),"microsoft".into()],..Default::default()};
        let mut home=Home::default();
        for _ in 0..3 {
            let _=ctx.run(egui::RawInput{screen_rect:Some(egui::Rect::from_min_size(egui::Pos2::ZERO,vec2(width,620.))),..Default::default()},|ctx|{
                egui::CentralPanel::default().show(ctx,|ui|settings_page(ui,false,|ui,_|{
                    card(ui,Icon::User,"GDesk 账号",|ui|account_content(ui,&mut m,&mut home,&tx));
                }));
            });
        }
        let logout:egui::Rect=ctx.data(|d|d.get_temp(egui::Id::new("qa-account-logout"))).unwrap();
        let delete:egui::Rect=ctx.data(|d|d.get_temp(egui::Id::new("qa-account-delete"))).unwrap();
        for r in [logout,delete]{
            assert!(r.width()>48. && r.height()<55. && r.right()<=width+0.5,"width={width}, invalid account button {r:?}");
            assert!(r.top()>70.,"width={width}, account action overlaps header {r:?}");
        }
    }
}

#[test]
fn settings_chapter_buttons_select_only_requested_section() {
    let ctx=egui::Context::default();
    let render=|events| {let mut sections=Vec::new();let _=ctx.run(egui::RawInput{screen_rect:Some(egui::Rect::from_min_size(egui::Pos2::ZERO,vec2(640.,420.))),events,..Default::default()},|ctx|{egui::CentralPanel::default().show(ctx,|ui|settings_page(ui,false,|ui,section|{sections.push(section);ui.allocate_space(vec2(250.,280.));}));});sections};
    let click=|section,pressed|{let pos=ctx.read_response(egui::Id::new(("settings-chapter-button",section))).unwrap().rect.center();vec![egui::Event::PointerMoved(pos),egui::Event::PointerButton{pos,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE}]};
    assert_eq!(render(vec![]),vec![SettingsSection::Account]);
    render(click(SettingsSection::Updates,true));render(click(SettingsSection::Updates,false));assert_eq!(render(vec![]),vec![SettingsSection::Updates]);
    render(click(SettingsSection::Account,true));render(click(SettingsSection::Account,false));assert_eq!(render(vec![]),vec![SettingsSection::Account]);
}

pub(super) fn toggle(ui: &mut egui::Ui, value: &mut bool, title: &str) -> bool {
    toggle_with_hint(ui, value, title, None)
}

pub(super) fn toggle_with_hint(ui: &mut egui::Ui, value: &mut bool, title: &str, hint: Option<&str>) -> bool {
    let (r, mut response) =
        ui.allocate_exact_size(vec2(ui.available_width(), 32.), egui::Sense::click());
    if response.clicked() {
        *value = !*value;
        response.mark_changed();
    }
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Checkbox, ui.is_enabled(), *value, title)
    });
    let p = ui.painter();
    if response.hovered() || response.has_focus() {
        p.rect_filled(r, 6., if ui.visuals().dark_mode {Color32::from_rgb(52,66,83)} else if cfg!(target_os = "macos") { Surface::Hover.get(ui.ctx()) } else { Color32::from_rgb(243, 248, 254) });
    }
    p.text(
        r.left_center(),
        egui::Align2::LEFT_CENTER,
        title,
        egui::FontId::proportional(15.),
        if ui.visuals().dark_mode {ui.visuals().text_color()}else{ink(ui)},
    );
    let center = r.right_center() - vec2(21., 0.);
    let track = egui::Rect::from_center_size(center, vec2(40., 22.));
    p.rect_filled(
        track,
        11.,
        if *value {
            accent(ui)
        } else {
            Color32::from_rgb(167, 181, 198)
        },
    );
    let t = ui.ctx().animate_bool(response.id, *value);
    p.circle_filled(center + vec2(18. * t - 9., 0.), 8., Color32::WHITE);
    if let Some(hint) = hint { response = response.on_hover_text(hint); }
    response.changed()
}

#[test]
fn pin_requires_eight_ascii_digits() {
    assert!(valid_pin("00001234"));
    for invalid in ["1234", "123456789", "abcd1234", "１２３４"] {
        assert!(!valid_pin(invalid));
    }
}

fn valid_pin(input: &str) -> bool {
    input.len() == 8 && input.bytes().all(|b| b.is_ascii_digit())
}

impl App {
    fn permission_controls(
        &mut self,
        ui: &mut egui::Ui,
        device_id: &str,
        current: FeaturePermissions,
    ) {
        let (supported, signed_in, patch) = {
            let m = self.state.lock().unwrap();
            (
                m.feature_permissions_supported,
                m.user.is_some(),
                m.feature_patch_supported,
            )
        };
        ui.collapsing("功能权限", |ui| {
            if !signed_in || !supported {
                ui.weak(if !signed_in {
                    "登录后可管理权限"
                } else {
                    "请更新协调服务"
                });
                return;
            }
            self.home.permission_wait.retain(|id, (kind, value, sent)| {
                if id != device_id {
                    return true;
                }
                let waiting = current.allows(*kind) != *value;
                if waiting && sent.elapsed() >= Duration::from_secs(8) {
                    self.state.lock().unwrap().failure =
                        Some("权限修改尚未确认，请检查连接。".into());
                    return false;
                }
                waiting
            });
            let pending = self.home.permission_wait.get(device_id).copied();
            if pending.is_some() {
                ui.ctx().request_repaint_after(Duration::from_millis(200));
            }
            for (kind, label) in [
                (Kind::Files, "文件管理"),
                (Kind::Terminal, "远程终端"),
                (Kind::Tcp, "端口映射"),
            ] {
                let mut enabled = pending
                    .filter(|p| p.0 == kind)
                    .map_or(current.allows(kind), |p| p.1);
                let changed = ui
                    .add_enabled_ui(pending.is_none(), |ui| {
                        toggle_with_hint(ui, &mut enabled, label, Some("关闭会断开此类会话"))
                    })
                    .inner;
                if !changed {
                    continue;
                }
                let device = device_id.to_owned();
                let msg = if patch {
                    Msg::SetDeviceFeature {
                        device,
                        kind,
                        enabled,
                    }
                } else {
                    let mut permissions = current;
                    match kind {
                        Kind::Files => permissions.files = enabled,
                        Kind::Terminal => permissions.terminal = enabled,
                        Kind::Tcp => permissions.tcp = enabled,
                        _ => unreachable!(),
                    }
                    Msg::SetDevicePermissions {
                        device,
                        permissions,
                    }
                };
                if !enabled
                    && existing_session(&self.state.lock().unwrap(), device_id, kind).is_some()
                {
                    self.home.permission_confirm =
                        Some((format!("关闭{label}并断开当前会话？"), kind, enabled, msg));
                } else {
                    self.send_permission(msg, kind, enabled);
                }
                break;
            }
        });
    }

    fn send_permission(&mut self, msg: Msg, kind: Kind, enabled: bool) {
        let device = match &msg {
            Msg::SetDevicePermissions { device, .. } | Msg::SetDeviceFeature { device, .. } => {
                device.clone()
            }
            _ => return,
        };
        if self.tx.try_send(msg).is_err() {
            self.state.lock().unwrap().failure = Some("权限修改发送失败，请重试。".into());
        } else {
            self.home
                .permission_wait
                .insert(device, (kind, enabled, Instant::now()));
        }
    }

    fn access_settings(&mut self, ui: &mut egui::Ui) {
        if cfg!(windows) {
            ui.label("Windows 服务接收协助请求。绑定用户须在已解锁的桌面上逐次确认。");
            return;
        }
        let mut m = self.state.lock().unwrap();
        let mut enabled = m.assist.enabled();
        let guard = admin::DESKTOP.try_lock().ok();
        if ui
            .add_enabled_ui(guard.is_some(), |ui| {
                toggle(ui, &mut enabled, "允许本机接收远程协助")
            })
            .inner
        {
            self.home.feedback = match m.assist.configure(enabled, None) {
                Ok(()) => String::new(),
                Err(e) => e.to_string(),
            };
        }
        if guard.is_none() {
            ui.weak("请先结束当前接入请求或控制会话，再修改授权。");
        }
        ui.weak("协助可查看屏幕、控制键鼠和共享剪贴板（文字、图片、已复制的文件）。关闭接收不影响普通远程桌面。");
        if m.assist.enabled() {
            ui.collapsing("验证码设置", |ui| {
                ui.add_enabled_ui(guard.is_some(), |ui| {
                    ui.horizontal_wrapped(|ui| {
                        edit_menu(
                            ui,
                            egui::TextEdit::singleline(&mut self.home.fixed)
                                .password(true)
                                .hint_text("固定验证码 · 至少 8 位")
                                .desired_width(185.),
                            true,
                        );
                        let set = ui.button("设置固定码").clicked();
                        let reset = m.assist.fixed() && ui.button("恢复临时码").clicked();
                        if set || reset {
                            let code = if reset { "" } else { self.home.fixed.trim() };
                            self.home.feedback = if set && code.is_empty() {
                                "请输入固定验证码".into()
                            } else {
                                match m.assist.configure(true, Some(code)) {
                                    Ok(()) => {
                                        self.home.fixed.clear();
                                        "验证码已更新".into()
                                    }
                                    Err(e) => e.to_string(),
                                }
                            };
                        }
                    });
                });
            });
        }
        if !self.home.feedback.is_empty() {
            ui.label(&self.home.feedback);
        }
    }
    fn account(&mut self, ui: &mut egui::Ui) {
        let mut m=self.state.lock().unwrap();
        account_content(ui,&mut m,&mut self.home,&self.tx);
    }
    fn account_confirm_modal(&mut self, ctx: &egui::Context) {
        if let Some((prompt, kind, value, msg)) = self.home.permission_confirm.clone() {
            let result = egui::Modal::new("permission-confirm".into()).show(ctx, |ui| {
                ui.heading(prompt);
                ui.horizontal(|ui| {
                    if ui.add(super::theme::danger_button("关闭并断开")).clicked() {
                        self.send_permission(msg, kind, value);
                        self.home.permission_confirm = None;
                    }
                    if ui.button("取消").clicked() { self.home.permission_confirm = None; }
                });
            });
            if result.should_close() { self.home.permission_confirm = None; }
            return;
        }
        let Some((text, msg)) = self.home.confirm.clone() else {
            return;
        };
        let mut confirmed = false;
        let mut cancelled = false;
        let modal = egui::Modal::new("account-danger-confirm".into()).show(ctx, |ui| {
            ui.set_width(380.);
            ui.heading("确认操作");
            ui.add_space(4.);
            ui.colored_label(if cfg!(target_os = "macos") { negative(ui) } else { super::theme::DANGER_TEXT }, text);
            ui.add_space(8.);
            ui.horizontal(|ui| {
                if ui.add(super::theme::danger_button("确认继续")).clicked() {
                    confirmed = true;
                }
                if ui.button("取消").clicked() {
                    cancelled = true;
                }
            });
        });
        if confirmed {
            self.home.confirm = None;
            let mut m = self.state.lock().unwrap();
            m.auth_error.clear();
            if let Msg::DisconnectDesktop { device, sid } = &msg {
                if !m.online || m.user.is_none() || !m.peers.iter().any(|p| p.id == *device
                    && p.desktop_session.as_ref().is_some_and(|s| s.sid == *sid)) {
                    return;
                }
                if self.tx.try_send(msg).is_err() {
                    m.failure = Some("断开连接请求发送失败，请重试。".into());
                }
            } else if self.tx.try_send(msg).is_err() {
                m.auth_error = "连接忙，请重试".into();
            }
        } else if cancelled || modal.should_close() {
            self.home.confirm = None;
        }
    }
    fn settings(&mut self, ui: &mut egui::Ui) {
        self.settings_with_elevated(ui,admin::elevated());
    }
    #[cfg(all(test,windows))]
    pub(super) fn qa_settings_category(&mut self,ui:&mut egui::Ui,index:usize,bottom:bool){
        ui.ctx().data_mut(|d|{
            d.insert_temp(egui::Id::new("settings-selected-chapter"),SettingsSection::ALL[index]);
            d.insert_temp(egui::Id::new("qa-settings-bottom"),bottom);
        });
        self.settings_with_elevated(ui,false);
    }
    fn settings_with_elevated(&mut self,ui:&mut egui::Ui,elevated:bool){
        settings_page(ui,elevated,|ui, section|{
            let (_, section_title, symbol) = section.label();
            let title = if section == SettingsSection::Updates {
                format!("{section_title}   v{}", updates::CURRENT)
            } else {
                section_title.to_owned()
            };
            card(ui, symbol, &title, |ui| match section {
                SettingsSection::Account => self.account(ui),
                SettingsSection::Logs => {
                    crate::audit::settings(ui, &self.state, &self.tx);
                    ui.separator();
                    let path=crate::identity::home().join("client.log");
                    if ui.button("复制本地操作日志路径").on_hover_text(path.display().to_string()).clicked(){ui.ctx().copy_text(path.display().to_string());}
                    if ui.button("连接诊断 ›").clicked() {
                        self.home.diagnostic_page = DiagnosticPage::Tools;
                        self.home.diagnostics = true;
                    }
                },
                SettingsSection::Notifications => {
                    #[cfg(target_os = "macos")]
                    {
                        if ui.button("授权系统通知").on_hover_text("接收端口映射开启提醒；可在系统设置中管理。").clicked() {
                            crate::port_notice::request_permission();
                        }
                        ui.separator();
                    }
                    self.home.feishu.show(ui, &self.state, &self.tx);
                }
                SettingsSection::Host => {
                    crate::headless::settings(ui);
                    #[cfg(windows)]
                    if ui.button("虚拟屏驱动与诊断").clicked() {
                        self.home.diagnostic_page = DiagnosticPage::Overview;
                        self.home.diagnostics = true;
                    }
                }
                SettingsSection::Connection|SettingsSection::Input|SettingsSection::Privacy => self.connection_settings(ui,section),
                SettingsSection::Appearance => self.appearance_settings(ui),
                SettingsSection::Updates => self.update_settings(ui),
            });
        });
    }
    fn update_settings(&mut self, ui: &mut egui::Ui) {
        let mut m = self.state.lock().unwrap();
        let mut enabled = !m.updates.disabled;
        if toggle(ui, &mut enabled, "启动时自动检查更新") {
            match preferences::save("disable-updates.json", &!enabled) {
                Ok(()) => m.updates.disabled = !enabled,
                Err(e) => m.failure = Some(format!("更新设置保存失败 · {e}")),
            }
        }
        let idle = !m.updates.checking && !m.updates.installing && !m.updates.restart;
        let mut source = m.updates.source;
        let mut source_changed = false;
        ui.add_enabled_ui(idle, |ui| {
            ui.horizontal(|ui| {
                ui.label("更新渠道");
                ui.selectable_value(&mut source, updates::Source::GitHub, "GitHub");
                ui.selectable_value(&mut source, updates::Source::Cloudflare, "Cloudflare");
            });
        });
        if source != m.updates.source {
            match source.save() {
                Ok(()) => {
                    m.updates.source = source;
                    m.updates.available = None;
                    m.updates.prompt = false;
                    source_changed = true;
                }
                Err(e) => m.failure = Some(format!("更新渠道保存失败 · {e}")),
            }
        }
        let mut route = m.updates.route;
        ui.add_enabled_ui(idle, |ui| {
            ui.horizontal(|ui| {
                ui.label("更新连接").on_hover_text("仅影响更新检查和下载，暂不支持 PAC。");
                ui.selectable_value(&mut route, updates::Route::Direct, "直连");
                ui.selectable_value(&mut route, updates::Route::SystemProxy, "系统代理");
            });
        });
        if route != m.updates.route {
            match route.save() {
                Ok(()) => m.updates.route = route,
                Err(e) => m.failure = Some(format!("更新设置保存失败 · {e}")),
            }
        }
        let check = ui
            .add_enabled(
                idle,
                egui::Button::new(if m.updates.checking {
                    "检查中…"
                } else {
                    "检查更新"
                }),
            )
            .clicked();
        let install = m.updates.available.is_some()
            && ui
                .add_enabled(
                    idle,
                    egui::Button::new(if m.updates.installing {
                        "更新中…"
                    } else {
                        "更新并重启"
                    }),
                )
                .clicked();
        if m.updates.checking || m.updates.installing {
            ui.spinner();
        }
        if !m.updates.status.is_empty() {
            ui.weak(&m.updates.status);
        }
        drop(m);
        if check || source_changed {
            updates::check(&self.state);
        }
        if install {
            updates::start(&self.state);
        }
    }
    fn toolbar_defaults_settings(&mut self,ui:&mut egui::Ui){
        let prefs=&mut self.home.shortcuts;
        ui.separator();ui.strong("远控工具栏").on_hover_text("常驻三项；更多、全屏及窗口控制固定。下次打开远程窗口生效。");
        for i in 0..3{
            ui.horizontal(|ui|{
                ui.label(format!("常驻位置 {}",i+1));
                let mut choice=prefs.toolbar[i];
                egui::ComboBox::from_id_salt(("global-toolbar-slot",i)).width(160.)
                    .selected_text(super::View::tool_info(choice).1).show_ui(ui,|ui|{
                        for id in 1..=7{
                            if prefs.toolbar.contains(&id) && id!=choice{continue;}
                            ui.selectable_value(&mut choice,id,super::View::tool_info(id).1);
                        }
                    });
                if choice!=prefs.toolbar[i]{prefs.toolbar[i]=choice;prefs.save();}
            });
        }
        if ui.button("恢复默认工具栏").clicked(){prefs.toolbar=[1,2,3];prefs.save();}
        if prefs.bindings[2]!=0{ui.label(format!("工具栏显示/隐藏：F{}",prefs.bindings[2]));}
    }

    fn shortcut_defaults_settings(&mut self,ui:&mut egui::Ui){
        let prefs=&mut self.home.shortcuts;
        ui.separator();
        #[cfg(windows)]{
            use shortcuts::Policy;
            ui.strong("系统快捷键").on_hover_text("Alt+Tab / Alt+F4 / Win 组合键；Pause 释放输入。新会话生效。");
            if super::segment_choices(ui,&mut prefs.policy,&[(Policy::Local,"本机"),(Policy::Full,"全屏/最大化远端"),(Policy::Remote,"远端")]){prefs.save();}
        }
        #[cfg(target_os="macos")]
        {ui.strong("系统快捷键").on_hover_text("系统快捷键留在本机，按 ⌘ Esc 释放输入。");}
        ui.strong("按键绑定").on_hover_text("Ctrl+Alt+F12 为本机紧急断开。");
        egui::Grid::new("global-shortcut-bindings").num_columns(2).spacing([18.,9.]).show(ui,|ui|{
            for (idx,label) in ["游戏鼠标","全屏","工具栏"].into_iter().enumerate(){
                ui.label(label);
                egui::ComboBox::from_id_salt(("global-bind",idx)).width(100.)
                    .selected_text(if prefs.bindings[idx]==0{"未绑定".into()}else{format!("F{}",prefs.bindings[idx])})
                    .show_ui(ui,|ui|{
                        for n in 0..=24{
                            if n==4 || (n!=0 && prefs.bindings.contains(&n) && prefs.bindings[idx]!=n){continue;}
                            if ui.selectable_value(&mut prefs.bindings[idx],n,if n==0{"未绑定".into()}else{format!("F{n}")}).changed(){prefs.save();}
                        }
                    });
                ui.end_row();
            }
        });
    }

    fn appearance_settings(&mut self, ui: &mut egui::Ui) {
        if let Err(error) = self.background.settings(ui) {
            self.state.lock().unwrap().failure = Some(format!("保存后台运行设置失败：{error}"));
        }
        let mut m = self.state.lock().unwrap();
        let mut borderless = !m.preferences.framed_remote_windows;
        if toggle_with_hint(ui, &mut borderless, "无边框远控窗口", Some("下次打开远控窗口时生效。")) {
            m.preferences.framed_remote_windows = !borderless;
            m.save_preferences();
        }
        drop(m);
        self.toolbar_defaults_settings(ui);
    }
    fn connection_settings(&mut self, ui:&mut egui::Ui, section:SettingsSection){
        let mut m=self.state.lock().unwrap();
        let mut p = m.preferences.defaults;
        let mut route = m.preferences.default_route;
        ui.weak("全局默认 · 新会话生效，保留设备独立设置");
        ui.add_space(6.);
        match section {
            SettingsSection::Connection=>{
                profile_display_controls(ui,&mut p);
                ui.separator();ui.strong("传输画质");
                let mut auto=p.mode.is_none();
                if toggle(ui,&mut auto,"自动选择画质"){p.mode=(!auto).then(video::Settings::default);}
                if let Some(mode)=&mut p.mode{connection_video_controls(ui,mode,false,false);ui.collapsing("Windows 被控端编码策略",|ui|super::native_gpu_controls(ui,mode));}
            }
            SettingsSection::Input=>profile_input_controls(ui,&mut p),
            SettingsSection::Privacy=>{
                let routes=preferences::RouteChoice::ALL.map(|choice|(choice,choice.label().into()));
                if let Some(index)=segmented_choice(ui,"连接线路",&route,&routes).inner{route=routes[index].0;}
                ui.separator();profile_privacy_controls(ui,&mut p);
            }
            _=>{}
        }
        let reset_id=ui.id().with("reset-default-profile");
        let mut reset=ui.ctx().data_mut(|d|d.get_temp::<bool>(reset_id)).unwrap_or(false);
        if ui.button("重置会话默认偏好").clicked(){reset=true;}
        if reset {let modal=egui::Modal::new(reset_id).show(ui.ctx(),|ui|{ui.label("仅恢复全局会话偏好，保留账号和设备专属设置。");ui.horizontal(|ui|{if ui.button("取消").clicked(){reset=false;}if ui.button("重置").clicked(){p=preferences::Profile::default();route=preferences::RouteChoice::default();reset=false;}});});if modal.should_close(){reset=false;}}
        ui.ctx().data_mut(|d|d.insert_temp(reset_id,reset));
        if p != m.preferences.defaults || route != m.preferences.default_route {
            m.preferences.defaults = p;
            m.preferences.default_route = route;
            m.save_preferences();
        }
        if !m.preferences.devices.is_empty() {
            ui.weak(format!("{} 台设备使用独立设置",m.preferences.devices.len()));
        }
        drop(m);
        if section==SettingsSection::Input{self.shortcut_defaults_settings(ui);}
    }
    fn local_host<'a>(&self, peers: &'a [Device]) -> Option<&'a Device> {
        peers.iter().find(|d| d.role.as_deref() == Some("svc") && d.online
            && self.machine.is_some() && d.machine == self.machine)
    }

    fn assistance(&mut self, ui: &mut egui::Ui, peers: &[Device], online: bool) {
        ui.heading("远程协助");
        ui.add_space(10.);
        card(ui, Icon::Monitor, "本设备", |ui| {
            self.access_settings(ui);
            ui.separator();
            let machine = if cfg!(windows) {
                let Some(host) = self.local_host(peers) else {
                    ui.weak("可控制其他设备，本机不可被控");
                    return;
                };
                assist::machine(&host.id)
            } else { assist::machine(&self.id) };
            ui.horizontal_wrapped(|ui| {
                ui.weak("本设备 ID");
                ui.label(
                    RichText::new(&machine)
                        .monospace()
                        .size(22.)
                        .strong()
                        .color(ink(ui)),
                );
                if ui.button("复制 ID").clicked() {
                    ui.ctx().copy_text(machine.clone());
                }
            });
            let mut m = self.state.lock().unwrap();
            if cfg!(windows) || !m.assist.enabled() || m.controller.is_some() {
                self.home.reveal = false;
                return;
            }
            if m.assist.fixed() {
                ui.label("已启用固定验证码");
            } else {
                let (code, left) = m.assist.current();
                ui.horizontal_wrapped(|ui| {
                    ui.weak("临时验证码");
                    ui.label(
                        RichText::new(if self.home.reveal {
                            code
                        } else {
                            "••••••••"
                        })
                        .monospace()
                        .size(20.)
                        .color(ink(ui)),
                    );
                    if ui
                        .button(if self.home.reveal { "隐藏" } else { "显示" })
                        .clicked()
                    {
                        self.home.reveal = !self.home.reveal;
                    }
                    if ui
                        .button("复制并分享")
                        .on_hover_text("复制本设备 ID 和临时验证码，仅发给信任的人")
                        .clicked()
                    {
                        ui.ctx()
                            .copy_text(format!("GDesk 设备 ID {machine}  临时验证码 {code}"));
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    ui.weak(format!("{left} 秒后或验证成功后更新"));
                    if ui.small_button("立即刷新").clicked() {
                        m.assist.rotate();
                    }
                });
            }
        });
        let mut start = false;
        card(ui, Icon::Route, "远控伙伴设备", |ui| {
            ui.weak("输入对方的 12 位设备 ID。不同账号也能协助，由对方在设备上确认。");
            let input = self
                .home
                .machine_input
                .trim()
                .replace(' ', "")
                .to_ascii_uppercase();
            let mut matches = peers.iter().filter(|d| {
                !d.controller_only()
                    && d.role.as_deref() != Some("svc")
                    && d.id != self.id
                    && (self.machine.is_none() || self.machine != d.machine)
                    && assist::machine(&d.id) == input
            });
            let target = matches.next().filter(|_| matches.next().is_none());
            let target_offline = target.is_some_and(|d| !d.online);
            let assist_loading = {
                let m = self.state.lock().unwrap();
                let key = assist_pending_key(&input);
                (!input.is_empty() && m.pending.contains_key(&key))
                    || peers.iter().any(|d| {
                        assist::machine(&d.id) == input
                            && is_connecting(&m, &d.id, Kind::Assist)
                    })
                    || m.outbound_sessions.iter().any(|(sid, (id, action))| {
                        *action == Kind::Assist
                            && assist::machine(id) == input
                            && (!m.panels.contains_key(sid)
                                || m.sessions
                                    .get(sid)
                                    .is_some_and(|label| label.contains("正在连接")))
                    })
            };
            ui.horizontal_wrapped(|ui| {
                let input_box = edit_menu(
                    ui,
                    egui::TextEdit::singleline(&mut self.home.machine_input)
                        .hint_text("伙伴的 12 位设备 ID")
                        .margin(10.)
                        .desired_width(206.),
                    false,
                );
                let can_start = online && !input.is_empty() && !assist_loading && !target_offline;
                let btn = ui.add_enabled(
                    can_start,
                    primary(if assist_loading {
                        "    连接中…"
                    } else {
                        "连接"
                    })
                    .min_size(vec2(98., 36.)),
                );
                if assist_loading {
                    ui.put(
                        egui::Rect::from_center_size(
                            btn.rect.left_center() + vec2(15., 0.),
                            vec2(14., 14.),
                        ),
                        egui::Spinner::new().size(13.).color(Color32::WHITE),
                    );
                }
                start = btn.clicked()
                    || (can_start
                        && input_box.lost_focus()
                        && ui.input(|i| i.key_pressed(Key::Enter)));
            });
            if !input.is_empty() && target.is_none_or(|d| d.is_android_host()) {
                ui.horizontal_wrapped(|ui| {
                    ui.weak("对方是 Android 时：");
                    ui.selectable_value(&mut self.home.assist_android_access, protocol::AndroidAccess::View, "仅查看");
                    ui.selectable_value(&mut self.home.assist_android_access, protocol::AndroidAccess::Control, "请求控制");
                });
            }
            if let Some(d) = target.filter(|d| !d.is_android_host()) {
                let pending = self.state.lock().unwrap().pending.contains_key(&d.id);
                ui.label(format!(
                    "{} · {}",
                    d.name,
                    if pending {
                        "正在连接…"
                    } else {
                        self::online(d)
                    }
                ));
                if target_offline {
                    ui.weak("对方设备当前离线，请待其上线后再连接。");
                }
                if start && online && d.online && !pending {
                    if !self.focus_existing(ui.ctx(), &d.id, Kind::Assist) {
                        self.home.code.clear();
                        self.home.partner = Some(d.id.clone());
                    }
                }
            } else if !input.is_empty() {
                let valid = input.len() == 12 && input.bytes().all(|b| b.is_ascii_hexdigit());
                let mut m = self.state.lock().unwrap();
                let key = assist_pending_key(&input);
                if !valid {
                    ui.weak("请输入 12 位设备 ID。");
                } else if input == assist::machine(&self.id) || self.local_host(peers).is_some_and(|h| input == assist::machine(&h.id)) {
                    ui.weak("不能连接本机。");
                } else if !m.cross_assist_supported {
                    ui.weak("协调服务尚未支持跨账号协助。");
                } else if m.user.is_none() {
                    ui.weak("请先登录再发起远程协助。");
                } else if m.pending.contains_key(&key) {
                    ui.weak("正在发起协助，等待对方确认…");
                } else if start && online {
                    let request_id = m.request_ids_supported.then(rand::random);
                    if self.tx.try_send(Msg::OpenAssist { machine: input, request_id }).is_ok() {
                        if self.home.assist_android_access == protocol::AndroidAccess::Control { m.pending_android_control.insert(key.clone()); }
                        else { m.pending_android_control.remove(&key); }
                        let viewport = if m.preferences.profile(&key).match_remote_window {initial_window_monitor(ui.ctx())}else{monitor_pixels(ui.ctx())};
                        if let Some(viewport) = viewport { m.pending_viewports.insert(key.clone(), viewport); }
                        m.track_request(key, Kind::Assist, request_id);
                        m.failure = None;
                    } else {
                        m.failure = Some("发送协助请求失败，请检查网络后重试。".into());
                    }
                }
            }
        });
        if let Some(id) = self.home.partner.clone() {
            let Some(d) = peers
                .iter()
                .find(|d| d.id == id && d.online && online && !d.controller_only())
            else {
                self.home.partner = None;
                self.home.code.clear();
                return;
            };
            let response = egui::Modal::new("assist-code".into()).show(ui.ctx(), |ui| {
                ui.set_width(350.);
                ui.heading(format!("连接 {}", d.name));
                ui.weak(format!("伙伴设备 ID  {}", assist::machine(&id)));
                let field = edit_menu(
                    ui,
                    egui::TextEdit::singleline(&mut self.home.code)
                        .password(true)
                        .hint_text("输入伙伴的验证码")
                        .margin(10.)
                        .desired_width(f32::INFINITY),
                    true,
                );
                let valid = (8..=64).contains(&self.home.code.len())
                    && self.home.code.bytes().all(|b| b.is_ascii_graphic());
                if !valid && !self.home.code.is_empty() {
                    ui.weak("请输入 8 至 64 位字母、数字或英文符号");
                }
                ui.horizontal_wrapped(|ui| {
                    let verify = ui.add_enabled(valid, primary("验证并连接")).clicked()
                        || valid && field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    let ask = ui.button("请对方接受").clicked();
                    if verify || ask {
                        let code = if ask {
                            String::new()
                        } else {
                            std::mem::take(&mut self.home.code)
                        };
                        self.state.lock().unwrap().codes.insert(id.clone(), code);
                        self.connect(ui.ctx(), &id, Kind::Assist, vec![]);
                        ui.close();
                    }
                    if ui.button("取消").clicked() {
                        ui.close();
                    }
                });
            });
            if response.should_close() {
                self.home.partner = None;
                self.home.code.clear();
            }
        }
    }
    fn focus_existing(&self, ctx: &egui::Context, peer: &str, kind: Kind) -> bool {
        let mut model = self.state.lock().unwrap();
        Self::focus_matching_session(ctx, &mut model, peer, kind, false)
    }

    fn focus_matching_session(
        ctx: &egui::Context,
        model: &mut Model,
        peer: &str,
        kind: Kind,
        app_window: bool,
    ) -> bool {
        let Some(sid) = existing_session(model, peer, kind) else {
            return false;
        };
        let actual = model.app_window_sessions.contains(&sid);
        if kind == Kind::Desktop && actual != app_window {
            model.failure = Some(if actual {
                "请先断开远程应用，再连接桌面。"
            } else {
                "请先断开远程桌面，再连接单个应用。"
            }.into());
            return true;
        }
        model.focus_requests.insert(sid);
        ctx.request_repaint_of(egui::ViewportId::ROOT);
        true
    }

    fn stage_app_switch(&self, ctx: &egui::Context, peer: &str, intent: AppIntent) -> bool {
        {
            let mut m = self.state.lock().unwrap();
            if m.user.is_none() || !m.account_ready || !m.online || m.revoked {
                return false;
            }
            m.failure = None;
            m.pending_app_switch = Some((peer.to_owned(), intent, Instant::now() + Duration::from_secs(120)));
            if let Some(sid) = existing_session(&m, peer, Kind::Desktop)
                && m.outbound_sessions.get(&sid).is_some_and(|(id, _)| id == peer)
            {
                m.focus_requests.insert(sid);
            }
        }
        self.refresh_app_switch(ctx);
        ctx.request_repaint_of(egui::ViewportId::ROOT);
        true
    }

    fn refresh_app_switch(&self, ctx: &egui::Context) {
        let (panels, pending) = {
            let mut m = self.state.lock().unwrap();
            if m.pending_app_switch.as_ref().is_some_and(|(_, _, expiry)| *expiry <= Instant::now())
                || m.user.is_none() || !m.online || m.revoked
            {
                m.pending_app_switch = None;
            }
            let pending = m.pending_app_switch.clone();
            let panels = m.panels.iter().filter_map(|(sid, panel)| {
                m.outbound_sessions.get(sid).map(|(peer, _)| (sid.clone(), peer.clone(), panel.clone()))
            }).collect::<Vec<_>>();
            (panels, pending)
        };
        if pending.is_some() { ctx.request_repaint_after(Duration::from_millis(125)); }
        for (sid, peer, panel) in panels {
            let mut p = panel.lock().unwrap();
            if p.app_window {
                let intent = p.app_intent.clone();
                drop(p);
                let mut m = self.state.lock().unwrap();
                if m.outbound_sessions.contains_key(&sid) && m.app_window_sessions.insert(sid.clone()) {
                    if let Some(intent) = intent { m.app_window_requests.insert(sid, intent); }
                }
            } else if let Some((target, intent, expiry)) = pending.as_ref()
                && target == &peer && p.kind == Some(Kind::Desktop) && p.owner_desktop
                && !p.app_park_requested && !p.app_parked
            {
                p.app_switch_intent = Some(intent.clone());
                p.app_park_denied = false;
                drop(p);
                let mut m = self.state.lock().unwrap();
                if m.pending_app_switch.as_ref().is_some_and(|next| next.0 == *target && next.2 == *expiry) {
                    m.pending_app_switch = None;
                }
                ctx.request_repaint_of(egui::ViewportId::from_hash_of(&sid));
            }
        }
    }

    pub(super) fn connect(
        &self,
        ctx: &egui::Context,
        peer: &str,
        kind: Kind,
        replace: Vec<String>,
    ) {
        self.connect_mode(ctx, peer, kind, replace, None);
    }

    fn connect_mode(
        &self, ctx: &egui::Context, peer: &str, kind: Kind, replace: Vec<String>, app_intent: Option<AppIntent>,
    ) -> bool { self.connect_mode_access(ctx, peer, kind, replace, app_intent, protocol::AndroidAccess::View) }

    fn connect_mode_access(
        &self, ctx: &egui::Context, peer: &str, kind: Kind, replace: Vec<String>,
        app_intent: Option<AppIntent>, android_access: protocol::AndroidAccess,
    ) -> bool {
        let app_window = app_intent.is_some();
        if let Some(intent) = app_intent.as_ref().filter(|intent| **intent != AppIntent::Scan) {
            let existing = {
                let m = self.state.lock().unwrap();
                existing_session(&m, peer, Kind::Desktop)
                    .filter(|sid| !m.app_window_sessions.contains(sid))
                    .and_then(|sid| m.outbound_sessions.get(&sid).map(|(id, _)| id.clone()))
            };
            if let Some(existing) = existing {
                return self.stage_app_switch(ctx, &existing, intent.clone());
            }
        }
        let mut m = self.state.lock().unwrap();
        if app_window
            && (kind != Kind::Desktop || m.user.is_none() || !m.account_ready
                || !m.online || m.revoked || !m.peers.iter().any(|d| d.id == peer && d.online))
        {
            m.failure = Some("远程应用仅支持同账号的在线设备。".into());
            return false;
        }
        if let (Some(intent), Some(sid)) = (&app_intent, existing_session(&m, peer, kind)) {
            if intent == &AppIntent::Scan
                || m.app_window_requests.get(&sid).is_some_and(|active| active != intent)
            {
                m.failure = Some("请先断开现有会话，再扫描或打开另一个远程应用。".into());
                return false;
            }
        }
        if Self::focus_matching_session(ctx, &mut m, peer, kind, app_window) {
            m.codes.remove(peer);
            return false;
        }
        if connect_pending(&m, peer, kind) {
            return false;
        }
        if peer == self.id
            || m.peers
                .iter()
                .any(|d| d.id == peer && self.machine.is_some() && d.machine == self.machine)
        {
            m.failure = Some("无法连接本机".into());
            return false;
        }
        if m.peers.iter().any(|d| d.id == peer && d.controller_only()) {
            m.failure = Some("此设备仅可发起连接".into());
            return false;
        }
        if m.pending.contains_key(peer) {
            m.failure = Some("该设备正在连接，请稍候。".into());
            return false;
        }
        let request_id = m.request_ids_supported.then(rand::random);
        let msg = if kind == Kind::Desktop {
            Msg::Connect {
                request_id,
                peer: peer.into(),
                replace,
            }
        } else {
            Msg::Open {
                request_id,
                peer: peer.into(),
                kind,
            }
        };
        let app_awaiting_reply = m.app_window_pending.contains_key(peer);
        let desktop_awaiting_reply = m.desktop_request_pending.contains(peer);
        if kind == Kind::Desktop && (app_awaiting_reply || desktop_awaiting_reply) {
            m.failure = Some(
                "之前的连接请求尚未收到回复。请重新连接 GDesk 账号后重试。".into(),
            );
            return false;
        }
        let android = m.peers.iter().any(|d| d.id == peer && d.is_android_host());
        if android && (kind != Kind::Desktop || app_window) {
            m.failure = Some("Android 目前支持屏幕共享和经确认的远程控制。".into()); return false;
        }
        let scan = app_intent == Some(AppIntent::Scan);
        if let Some(intent) = app_intent {
            m.app_window_pending.insert(peer.to_owned(), intent);
        }
        if self.tx.try_send(msg).is_err() {
            if app_window {
                m.app_window_pending.remove(peer);
            }
            m.codes.remove(peer);
            m.failure = Some("发送请求失败，请检查网络后重试。".into());
            return false;
        }
        m.failure = None;
        if kind.is_desktop() && !app_window {
            let viewport = if m.preferences.profile(peer).match_remote_window {initial_window_monitor(ctx)}else{monitor_pixels(ctx)};
            if let Some(viewport) = viewport { m.pending_viewports.insert(peer.to_owned(), viewport); }
        }
        if kind == Kind::Desktop && !app_window {
            m.desktop_request_pending.insert(peer.to_owned());
        }
        if android && android_access == protocol::AndroidAccess::Control { m.pending_android_control.insert(peer.to_owned()); }
        else { m.pending_android_control.remove(peer); }
        m.track_request(peer.to_owned(), kind, request_id);
        if scan {
            m.app_catalogs.insert(peer.to_owned(), AppCatalogState::Loading);
        }
        true
    }

    pub(super) fn controller_notice(&mut self, ctx: &egui::Context, controller: Option<(String, String)>) {
        if controller.is_none() {
            self.home.notice = None;
        }
        if let Some((sid, name)) = controller {
            let (started, interacting) = match &self.home.notice {
                Some((id, when, hold)) if id == &sid => (*when, hold.clone()),
                _ => {
                    let now = Instant::now();
                    let hold = std::sync::Arc::<std::sync::atomic::AtomicBool>::default();
                    self.home.notice = Some((sid.clone(), now, hold.clone()));
                    (now, hold)
                }
            };
            // Do not destroy the child under the pointer just before button-up.
            if started.elapsed() < Duration::from_secs(10) || interacting.load(std::sync::atomic::Ordering::Relaxed) {
                let state = self.state.clone();
                ctx.show_viewport_deferred(
                    egui::ViewportId::from_hash_of("controlled"),
                    egui::ViewportBuilder::default()
                        .with_title("远程访问")
                        .with_has_shadow(true)
                        .with_always_on_top()
                        .with_active(false)
                        .with_decorations(false)
                        .with_inner_size([258., 36.])
                        .with_position([24., 60.])
                        .with_resizable(false),
                    move |ctx, _| {
                        let bounds=ctx.viewport_rect();
                        interacting.store(ctx.input(|i| i.pointer.any_down() || i.pointer.hover_pos().is_some_and(|pos|bounds.contains(pos))), std::sync::atomic::Ordering::Relaxed);
                        paint_window_edge(ctx);
                        egui::CentralPanel::default()
                            .frame(
                                Frame::new()
                                    .fill(Color32::from_rgb(255, 242, 229))
                                    .inner_margin(4.),
                            )
                            .show(ctx, |ui| {
                                ui.horizontal(|ui| {
                                    let label = format!("● {:.9} 正在控制本机", name);
                                    let response = ui.add_sized(
                                        [182., 28.],
                                        egui::Label::new(RichText::new(label).strong())
                                            .truncate()
                                            .sense(egui::Sense::click_and_drag()),
                                    );
                                    if response.drag_started() {
                                        ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                                    } else if response.clicked() {
                                        ctx.send_viewport_cmd_to(
                                            egui::ViewportId::ROOT,
                                            egui::ViewportCommand::Visible(true),
                                        );
                                        ctx.send_viewport_cmd_to(
                                            egui::ViewportId::ROOT,
                                            egui::ViewportCommand::Minimized(false),
                                        );
                                        ctx.send_viewport_cmd_to(
                                            egui::ViewportId::ROOT,
                                            egui::ViewportCommand::Focus,
                                        );
                                    }
                                    if ui.button("断开").clicked()
                                        || ctx.input(|i| i.viewport().close_requested())
                                    {
                                        remove_session(&state, &sid);
                                        interacting.store(false, std::sync::atomic::Ordering::Relaxed);
                                        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                                        ctx.request_repaint_of(egui::ViewportId::ROOT);
                                    }
                                });
                            });
                    },
                );
            }
        }
    }

    pub(super) fn home(
        &mut self,
        ctx: &egui::Context,
        peers: &[Device],
        sessions: &HashMap<String, String>,
        session_peers: &HashMap<String, String>,
        online_local: bool,
        revoked: bool,
        running_ports: &std::collections::HashSet<String>,
        in_tray: bool,
    ) {
        self.refresh_app_switch(ctx);
        let waiting={
            let mut m=self.state.lock().unwrap();
            let now=Instant::now();
            let owner=m.user;let account_ready=m.account_ready;let revoked=m.revoked;
            m.restart_wait.retain(|_,r|now<r.until && !revoked && (!account_ready || owner==Some(r.account)));
            let roster=m.peers.clone();
            let can_request=m.online && m.account_ready && !m.updating_host;
            let mut ready=Vec::new();
            if can_request {
                for (id,w) in &mut m.restart_wait {
                    if owner==Some(w.account) && w.ready(roster.iter().find(|p|p.id==*id),now) {ready.push(w.clone());}
                }
            }
            for r in &ready {m.restart_wait.remove(&r.peer);}
            (ready,m.restart_wait.values().cloned().collect::<Vec<_>>())
        };
        for r in waiting.0 {
            if r.view_only{self.state.lock().unwrap().reconnect_watch.insert(r.peer.clone());}
            if !self.connect_mode(ctx,&r.peer,Kind::Desktop,vec![],r.app) {
                self.state.lock().unwrap().reconnect_watch.remove(&r.peer);
            }
        }
        if !in_tray && !waiting.1.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(400));
            egui::Window::new("等待远端更新").id("update-reconnect".into()).collapsible(false).resizable(false).show(ctx,|ui|{
                for r in &waiting.1 {
                    let name=peers.iter().find(|p|p.id==r.peer).map(|p|p.name.as_str()).unwrap_or("远程电脑");
                    ui.horizontal(|ui|{ui.spinner();ui.label(format!("{name} 正在更新，等待重新上线"));
                        if ui.button("取消重连").clicked(){self.state.lock().unwrap().restart_wait.remove(&r.peer);}
                    });
                }
            });
        }
        let mut install_update = false;
        let (login, update_prompt) = {
            let mut m = self.state.lock().unwrap();
            if let Some(url) = m.auth_url.take() {
                ctx.open_url(egui::OpenUrl::new_tab(url));
                self.home.pin.clear();
            }
            let prompt = m.updates.prompt.then(|| m.updates.status.clone());
            (m.account_ready && m.user.is_none(), prompt)
        };
        if !in_tray && let Some(status) = update_prompt {
            let mut dismiss = false;
            egui::Modal::new("update".into()).show(ctx, |ui| {
                ui.heading(&status);
                #[cfg(target_os = "macos")]
                ui.label("更新后若钥匙串询问访问权限，请选择“始终允许”，以保留当前设备身份。");
                ui.label("后台下载并验证更新，完成后自动重启。普通被控桌面会等待重连；文件、终端、端口等其他会话结束后再重启。");
                ui.horizontal(|ui| {
                    if ui.add(primary("更新并重启")).clicked() {
                        install_update = true;
                        dismiss = true;
                    }
                    if ui.button("稍后").clicked() {
                        dismiss = true;
                    }
                });
            });
            if dismiss {
                self.state.lock().unwrap().updates.prompt = false;
            }
        }
        if install_update {
            updates::start(&self.state);
        }
        let (controller, switch, failure, pending) = {
            let mut m = self.state.lock().unwrap();
            let expired: Vec<String> = m
                .pending
                .iter()
                .filter(|(_, t)| t.elapsed() > Duration::from_secs(23))
                .map(|(k, _)| k.clone())
                .collect();
            if !expired.is_empty() {
                for peer in &expired {
                    m.clear_request(peer, "等待应用列表超时，请重新扫描。");
                }
                let names = crate::target_names(&m, expired.iter().map(String::as_str));
                m.failure = Some(format!("{names}：连接超时，请检查网络并确认对端已在线。"));
            }
            (
                m.controller.clone(),
                m.switch.clone(),
                m.failure.clone(),
                m.pending.clone(),
            )
        };
        if in_tray {
            // The remote-access indicator is an independent, visible viewport.
            self.controller_notice(ctx, controller);
            return;
        }
        if let Some(request) = switch {
            let response = egui::Modal::new("switch".into()).show(ctx, |ui| {
                ui.set_width(380.);
                ui.heading("断开以下桌面并继续？");
                let target = peers
                    .iter()
                    .find(|d| d.id == request.peer)
                    .map_or("目标设备", |d| d.name.as_str());
                ui.label(format!(
                    "连接 {target} 会导致互控、循环控制或多人同时控制一台设备。"
                ));
                for (_, label) in &request.affected {
                    ui.strong(label);
                }
                ui.label("其他连接会保留。新连接仍需对端授权，若授权失败，已断开的连接不会恢复。");
                ui.horizontal(|ui| {
                    if ui.button("取消").clicked() {
                        ui.close();
                    }
                    if ui.add(primary("断开并继续")).clicked() {
                        self.connect(
                            ui.ctx(),
                            &request.peer,
                            Kind::Desktop,
                            request.affected.iter().map(|x| x.0.clone()).collect(),
                        );
                        ui.close();
                    }
                });
            });
            if response.should_close() {
                self.state.lock().unwrap().switch = None;
            }
        }
        #[cfg(windows)]
        {
            if let Some(rx) = &self.home.service_poll {
                match rx.try_recv() {
                    Ok(status) => {
                        self.service_state = (Instant::now(), status);
                        self.home.service_poll = None;
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        self.home.service_poll = None;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {}
                }
            } else if self.service_state.0.elapsed() >= Duration::from_secs(2) {
                self.service_state.0 = Instant::now();
                let (tx, rx) = std::sync::mpsc::channel();
                let repaint_ctx = ctx.clone();
                if std::thread::Builder::new()
                    .name("gdesk-svc-status".into())
                    .spawn(move || {
                        let _ = tx.send(service::status());
                        repaint_ctx.request_repaint();
                    })
                    .is_ok()
                {
                    self.home.service_poll = Some(rx);
                }
            }
        }
        #[cfg(target_os = "macos")]
        let [leading, trailing] = super::mac_glass::titlebar_clearance(ctx);
        #[cfg(windows)]
        self.background.set_native_caption(None, ctx.pixels_per_point());
        egui::TopBottomPanel::top("local")
            .frame(Frame::new().fill(Surface::Toolbar.get(ctx)).inner_margin(10.))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    #[cfg(target_os = "macos")]
                    if leading > 0. { ui.add_space(leading); }
                    ui.image((self.app_icon.id(), vec2(30., 30.)));
                    ui.label(RichText::new(APP_NAME).size(18.).strong().color(accent(ui)));
                    if let Some((sid, name)) = &controller {
                        ui.colored_label(
                            if cfg!(target_os = "macos") { negative(ui) } else { Color32::from_rgb(177, 49, 31) },
                            RichText::new(format!("●  {name:.8} 正在控制本机")).strong(),
                        );
                        if ui.button("断开").clicked() {
                            remove_session(&self.state, sid);
                        }
                    } else {
                        ui.colored_label(
                            if online_local { positive(ui) } else { muted(ui) },
                            if online_local {
                                "●  本机在线"
                            } else {
                                "○  本机离线"
                            },
                        );
                    }
                    #[cfg(windows)]
                    if online_local && (self.service_state.1 != "运行中" || self.local_host(peers).is_none()) {
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("仅主控").small().color(super::theme::WARN_TEXT),
                                )
                                .fill(super::theme::WARN_BG)
                                .stroke(super::theme::stroke(1.0, super::theme::WARN_BORDER))
                                .corner_radius(10.0),
                            )
                            .on_hover_text("可控制其他设备，本机未启用被控服务；点击查看诊断")
                            .clicked()
                        {
                            self.home.diagnostic_page = DiagnosticPage::Overview;
                            self.home.diagnostics = true;
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        #[cfg(target_os = "macos")]
                        if trailing > 0. { ui.add_space(trailing); }
                        use egui::ViewportCommand as Cmd;
                        let maximize = || {
                            ctx.send_viewport_cmd(Cmd::Maximized(
                                !ctx.input(|i| i.viewport().maximized.unwrap_or(false)),
                            ))
                        };
                        if !cfg!(target_os = "macos") {
                            for (i, title) in ["关闭", "最大化 / 还原", "最小化"].iter().enumerate()
                            {
                                let (r, response) =
                                    ui.allocate_exact_size(vec2(46., 36.), egui::Sense::click());
                                let hot = response.hovered();
                                if hot {
                                    ui.painter().rect_filled(
                                        r,
                                        5.,
                                        if i == 0 {
                                            Color32::from_rgb(207, 49, 59)
                                        } else {
                                            Color32::from_gray(235)
                                        },
                                    );
                                }
                                let stroke = Stroke::new(
                                    1.6_f32,
                                    if hot && i == 0 { Color32::WHITE } else { ink(ui) },
                                );
                                let b = egui::Rect::from_center_size(r.center(), vec2(13., 13.));
                                let p = ui.painter();
                                match i {
                                    0 => {
                                        p.line_segment([b.left_top(), b.right_bottom()], stroke);
                                        p.line_segment([b.left_bottom(), b.right_top()], stroke);
                                    }
                                    1 => {
                                        p.rect_stroke(b, 1., stroke, egui::StrokeKind::Middle);
                                    }
                                    _ => {
                                        p.line_segment([b.left_center(), b.right_center()], stroke);
                                    }
                                }
                                if response.on_hover_text(*title).clicked() {
                                    match i {
                                        #[cfg(windows)]
                                        0 | 2 if self.background.window_action(i == 0) => {}
                                        0 if self.background.keep_on_close() => {
                                            ctx.send_viewport_cmd(Cmd::Visible(false));
                                        }
                                        0 => ctx.send_viewport_cmd(Cmd::Close),
                                        1 => maximize(),
                                        _ => ctx.send_viewport_cmd(Cmd::Minimized(true)),
                                    }
                                }
                            }
                        }
                        #[cfg(windows)]
                        let (critical, warning, summary) = {
                            (
                                false,
                                self.service_state.1 != "运行中",
                                format!("Windows 服务 · {}", self.service_state.1),
                            )
                        };
                        #[cfg(target_os = "macos")]
                        let (critical, warning, summary) = {
                            if self
                                .home
                                .permissions
                                .is_none_or(|x| x.0.elapsed() >= Duration::from_secs(2))
                            {
                                self.home.permissions = Some((
                                    Instant::now(),
                                    service::accessibility(),
                                ));
                            }
                            let (_, input) = self.home.permissions.unwrap();
                            let screen = service::screen_status();
                            (
                                screen == service::ScreenStatus::Denied,
                                !input || screen == service::ScreenStatus::Unverified,
                                (if !input && screen != service::ScreenStatus::Denied {
                                    "辅助功能未授权"
                                } else if screen == service::ScreenStatus::Verified {
                                    "屏幕录制与辅助功能已验证"
                                } else { screen.label() })
                                .to_string(),
                            )
                        };
                        let button = if critical {
                            egui::Button::new(RichText::new("诊断 !").color(Color32::WHITE))
                                .fill(Color32::from_rgb(185, 38, 48))
                        } else if warning {
                            egui::Button::new(RichText::new("诊断 !").color(INK))
                                .fill(Color32::from_rgb(255, 207, 77))
                        } else {
                            egui::Button::new("诊断")
                        };
                        if ui.add(button).on_hover_text(summary).clicked() {
                            self.home.diagnostic_page = DiagnosticPage::Overview;
                            self.home.diagnostics = true;
                        }
                        if !cfg!(windows) {
                            admin::unattended_menu(ui, &self.state, &mut self.unattended_error);
                        }
                        let drag = ui.allocate_response(
                            vec2(ui.available_width(), 32.),
                            egui::Sense::click_and_drag(),
                        );
                        #[cfg(windows)]
                        if controller.is_none()
                            && !egui::Popup::is_any_open(ctx)
                            && ctx.memory(|m| m.is_above_modal_layer(ui.layer_id()))
                            && !ctx.input(|i| i.viewport().fullscreen.unwrap_or(false))
                        {
                            self.background.set_native_caption(
                                Some(drag.rect.intersect(ctx.content_rect().shrink(5.0))),
                                ctx.pixels_per_point(),
                            );
                        }
                        if drag.drag_started() {
                            #[cfg(windows)]
                            let handled = self.background.begin_remote_drag();
                            #[cfg(not(windows))]
                            let handled = false;
                            if !handled {
                                ctx.send_viewport_cmd(Cmd::StartDrag);
                            }
                        }
                        if drag.double_clicked() {
                            maximize();
                        }
                    });
                });
                if !online_local && !revoked {
                    ui.label("正在连接协调服务，请检查本机网络。连接恢复后会自动刷新设备。");
                } else if !pending.is_empty() {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("正在等待协调服务安排连接…");
                    });
                }
                if let Some(reason) = failure {
                    ui.horizontal_wrapped(|ui| {
                        ui.colored_label(if cfg!(target_os = "macos") { negative(ui) } else { Color32::from_rgb(162, 61, 31) }, reason);
                        if ui.small_button("关闭").clicked() {
                            self.state.lock().unwrap().failure = None;
                        }
                    });
                }
            });
        self.controller_notice(ctx, controller);
        let local = Device {
            id: self.id.clone(),
            machine: self.machine.clone(),
            online: online_local,
            name: self.home.local_name.clone(),
            role: Some(if cfg!(windows) { "win" } else { "mac" }.into()),
            last_seen: None,
            last_ip: None,
            app_version: Some(env!("CARGO_PKG_VERSION").into()),
            form_factor: crate::device_form_factor().map(str::to_owned),
            permissions: Some(self.state.lock().unwrap().self_permissions),
            desktop_session: None,
        };
        let mut groups = machine_groups(peers);
        if let Some(group) = groups.iter_mut().find(|g| key(g[0]) == key(&local)) {
            group.insert(0, &local);
        } else {
            groups.push(vec![&local]);
        }
        groups.sort_by_key(|g| {
            (
                g[0].id == self.id,
                !self.home.pins.contains(key(g[0])),
                !g.iter().any(|d| d.online),
                g[0].name.to_lowercase(),
            )
        });
        if !groups.iter().any(|g| key(g[0]) == self.home.selected)
            && let Some(group) = groups.first()
        {
            self.home.selected = key(group[0]).to_owned();
        }
        let query = self.home.query.trim().to_lowercase();
        groups.retain(|g| {
            g.iter().any(|d| {
                d.name.to_lowercase().contains(&query)
                    || (d.id == self.id && "本机".contains(&query))
            })
        });
        if !admin::elevated() && !revoked {
            egui::SidePanel::left("devices")
                .resizable(false)
                .show_separator_line(false)
                .exact_width(280.)
                .frame(
                    Frame::new()
                        .fill(Surface::Rail.get(ctx))
                        .inner_margin(16.),
                )
                .show(ctx, |ui| {
                    ui.add_space(6.);
                    ui.label(RichText::new("设备").size(23.).strong().color(ink(ui)));
                    edit_menu(
                        ui,
                        egui::TextEdit::singleline(&mut self.home.query)
                            .hint_text("搜索设备名称")
                            .margin(10.)
                            .desired_width(f32::INFINITY),
                        false,
                    );
                    ui.add_space(3.);
                    let height = (ui.available_height() - 106.).max(60.);
                    ui.allocate_ui(vec2(ui.available_width(), height), |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("list")
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                if groups.is_empty() {
                                    ui.weak("没有匹配的设备");
                                }
                                for group in &groups {
                                    let d = group[0];
                                    let id = key(d);
                                    let selected =
                                        self.home.page == Page::Devices && self.home.selected == id;
                                    let local = d.id == self.id;
                                    let readonly = local || d.controller_only();
                                    let available = d.online;
                                    let (connecting, active_desktop) = {
                                        let m = self.state.lock().unwrap();
                                        let busy = group.iter().any(|d| {
                                            pending.contains_key(&d.id)
                                                || is_connecting(&m, &d.id, Kind::Desktop)
                                        });
                                        let active = !busy
                                            && group.iter().any(|d| {
                                                existing_session(&m, &d.id, Kind::Desktop).is_some()
                                            });
                                        (busy, active)
                                    };
                                    let (r, _) = ui.allocate_exact_size(
                                        vec2(ui.available_width(), 64.),
                                        egui::Sense::hover(),
                                    );
                                    let (body, btn) = r.split_left_right_at_x(r.right() - 75.);
                                    let row =
                                        ui.interact(body, ui.id().with(id), egui::Sense::click());
                                    let p = ui.painter();
                                    p.rect_filled(
                                        r,
                                        RADIUS,
                                        if selected {
                                            Surface::Selected.get(ui.ctx())
                                        } else if row.hovered() {
                                            Surface::Hover.get(ui.ctx())
                                        } else {
                                            Surface::Tile.get(ui.ctx())
                                        },
                                    );
                                    if selected {
                                        p.rect_filled(
                                            egui::Rect::from_min_size(
                                                r.left_center() - vec2(0., 15.),
                                                vec2(3., 30.),
                                            ),
                                            2.,
                                            accent(ui),
                                        );
                                    }
                                    computer(ui, r.left_center() + vec2(29., 0.), 36., group);
                                    let text = p.with_clip_rect(body.shrink(4.));
                                    let controller = d.controller_only() && !local;
                                    let control = controlled_peer(group)
                                        .and_then(|d| d.desktop_session.as_ref())
                                        .map(|s| control_caption(ui, s.local))
                                        .or_else(|| (available && active_desktop).then(|| control_caption(ui, true)));
                                    let service_offline = !local && !available && d.role.as_deref() == Some("svc");
                                    let y = if controller || service_offline || control.is_some() { -10. } else { 0. };
                                    let color = if available { positive(ui) } else { muted(ui) };
                                    text.circle_filled(body.left_center() + vec2(53., y), 3.5, color);
                                    let origin=body.left_center()+vec2(64.,y);
                                    let mut job=egui::text::LayoutJob::simple(d.name.clone(),egui::FontId::proportional(16.),ink(ui),(body.right()-origin.x-6.).max(1.));
                                    job.wrap.max_rows=1;job.wrap.break_anywhere=true;job.wrap.overflow_character=Some('…');
                                    let name=text.layout_job(job);
                                    text.galley(origin-vec2(0.,name.size().y/2.),name,ink(ui));
                                    row.clone().on_hover_text(&d.name);
                                    if let Some((caption, tint)) = control {
                                        text.text(body.left_center() + vec2(64., 12.),
                                            egui::Align2::LEFT_CENTER, caption,
                                            egui::FontId::proportional(13.), tint);
                                    } else if controller || service_offline {
                                        text.text(body.left_center() + vec2(64., 12.),
                                            egui::Align2::LEFT_CENTER, if service_offline { "服务离线" } else { "仅主控" },
                                            egui::FontId::proportional(13.), muted(ui));
                                    }
                                    let mut action = ui.new_child(
                                        egui::UiBuilder::new()
                                            .id_salt(("connect", id))
                                            .max_rect(btn.shrink2(vec2(7., 16.))),
                                    );
                                    let clicked = if readonly {
                                        action.link(if local { "本机" } else { "详情" }).clicked()
                                    } else if connecting && !active_desktop {
                                        let btn_resp = action.add_enabled(
                                            false,
                                            primary("   连接中").min_size(vec2(60., 30.)),
                                        );
                                        action.put(
                                            egui::Rect::from_center_size(
                                                btn_resp.rect.left_center() + vec2(11., 0.),
                                                vec2(12., 12.),
                                            ),
                                            egui::Spinner::new().size(11.).color(Color32::WHITE),
                                        );
                                        false
                                    } else {
                                        action
                                            .add_enabled(
                                                active_desktop || (online_local && available),
                                                primary(if active_desktop {
                                                    "打开"
                                                } else {
                                                    "连接"
                                                }),
                                            )
                                            .clicked()
                                    };
                                    if clicked || row.clicked() {
                                        self.home.selected = id.into();
                                        self.home.reveal = false;
                                        self.home.page = Page::Devices;
                                    }
                                    if !readonly
                                        && (clicked || row.double_clicked())
                                        && (active_desktop
                                            || (online_local && available && !connecting))
                                    {
                                        self.connect(ui.ctx(), &d.id, Kind::Desktop, vec![]);
                                    }
                                }
                            });
                    });
                    ui.separator();
                    for (page, title, symbol) in [
                        (Page::Assist, "远程协助", Icon::Lock),
                        (Page::Settings, "设置", Icon::Settings),
                    ] {
                        let response = ui.add_sized(
                            [ui.available_width(), 36.],
                            egui::Button::new(title).selected(self.home.page == page),
                        );
                        icon(
                            ui,
                            response.rect.left_center() + vec2(22., 0.),
                            symbol,
                            accent(ui),
                        );
                        if response.clicked() {
                            self.home.reveal = false;
                            self.home.page = page;
                            if page == Page::Settings {
                                let should_fetch = {
                                    let m = self.state.lock().unwrap();
                                    m.online
                                        && m.user.is_some()
                                        && m.audit.supported
                                        && m.audit.records.is_none()
                                };
                                if should_fetch {
                                    let _ = self.tx.try_send(Msg::GetConnectionAudit);
                                }
                            }
                        }
                    }
                });
        }
        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(if self.home.page == Page::Settings || login {
                        Surface::SettingsCanvas.get(ctx)
                    } else {
                        Surface::Canvas.get(ctx)
                    })
                    .inner_margin(22.),
            )
            .show(ctx, |ui| {
                if revoked {
                    ui.heading("设备已撤销");
                    ui.label(REVOKED);
                    return;
                }
                admin::show(ui, &self.state, peers);
                self.account_confirm_modal(ctx);
                if admin::elevated() {
                    ui.collapsing("账号与更新", |ui| self.settings(ui));
                    return;
                }
                if self.home.page == Page::Settings {
                    self.settings(ui);
                    return;
                }
                if self.home.page != Page::Devices {
                    egui::ScrollArea::vertical()
                        .id_salt(("options", self.home.page as u8))
                        .auto_shrink([false, true])
                        .show(ui, |ui| self.assistance(ui, peers, online_local));
                    return;
                }
                if login {
                    ui.add_space(32.);
                    card(ui, Icon::User, "登录 GDesk", |ui| self.account(ui));
                    return;
                }
                let Some(group) = groups.iter().find(|g| key(g[0]) == self.home.selected) else {
                    ui.vertical_centered(|ui| {
                        ui.add_space(ui.available_height() * 0.32);
                        let (rect, _) =
                            ui.allocate_exact_size(vec2(78., 78.), egui::Sense::hover());
                        let p = ui.painter();
                        p.circle_filled(rect.center(), 39., if cfg!(target_os = "macos") { Surface::Emblem.get(ui.ctx()) } else { Color32::from_rgb(232, 242, 255) });
                        p.rect_stroke(
                            egui::Rect::from_center_size(rect.center(), vec2(40., 28.)),
                            4.,
                            Stroke::new(2_f32, accent(ui)),
                            egui::StrokeKind::Inside,
                        );
                        p.line_segment(
                            [
                                rect.center() + vec2(-10., 19.),
                                rect.center() + vec2(10., 19.),
                            ],
                            Stroke::new(2_f32, accent(ui)),
                        );
                        ui.heading("选择一台设备");
                        ui.label(RichText::new("双击连接").small()).on_hover_text("双击可远程设备，直接打开远程桌面");
                    });
                    return;
                };
                egui::ScrollArea::vertical()
                    .id_salt(("detail", key(group[0])))
                    .show(ui, |ui| {
                        let d = group[0];
                        let id = key(d);
                        if d.id == self.id || d.controller_only() {
                            ui.heading(if d.id == self.id {
                                "本机 · 设备信息"
                            } else {
                                "仅主控 · 设备信息"
                            });
                            cover(ui, d);
                            if d.controller_only() && d.id != self.id {
                                ui.weak("此设备仅可发起连接。");
                            }
                            if let Some(machine) = &d.machine {
                                ui.label(format!("设备 ID  {machine}"));
                            }
                            for x in group {
                                ui.label(format!(
                                    "{} · {} · 版本 {}",
                                    role(x),
                                    online(x),
                                    if x.id == self.id {
                                        env!("CARGO_PKG_VERSION")
                                    } else {
                                        x.app_version.as_deref().unwrap_or("未知")
                                    }
                                ));
                                if x.id != self.id
                                    && let Some(presence) = crate::audit::presence(x)
                                {
                                    ui.weak(presence);
                                }
                                ui.monospace(&x.id);
                            }
                            if d.id == self.id {
                                ui.separator();
                                if cfg!(windows) {
                                    if let Some(host) = group.iter().find(|x| x.role.as_deref() == Some("svc")) {
                                        self.permission_controls(ui, &host.id, host.permissions.unwrap_or_default());
                                    } else {
                                        ui.weak("可控制其他设备，本机不可被控");
                                    }
                                } else {
                                    self.permission_controls(ui, &d.id, d.permissions.unwrap_or_default());
                                }
                            }
                            return;
                        }
                        let pinned = self.home.pins.contains(id);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("设备详情").color(muted(ui)));
                            if ui
                                .button(if pinned { "取消置顶" } else { "置顶" })
                                .clicked()
                            {
                                if pinned {
                                    self.home.pins.remove(id);
                                } else {
                                    self.home.pins.insert(id.into());
                                }
                                if std::fs::write(
                                    identity::home().join("pins.json"),
                                    serde_json::to_vec(&self.home.pins).unwrap(),
                                )
                                .is_err()
                                {
                                    self.state.lock().unwrap().failure =
                                        Some("置顶保存失败，请检查配置目录写入权限。".into());
                                }
                            }
                        });
                        cover(ui, d);
                        let peer = d;
                        if let Some(host) = controlled_peer(group)
                            && let Some(s) = &host.desktop_session
                        {
                            let (caption, tint) = control_caption(ui, s.local);
                            ui.horizontal(|ui| {
                                ui.colored_label(tint, caption);
                                if ui.add_enabled(online_local, egui::Button::new("断开连接")).clicked() {
                                    self.home.confirm = Some((
                                        format!("断开 {} 的当前远程桌面连接？", d.name),
                                        Msg::DisconnectDesktop { device: host.id.clone(), sid: s.sid.clone() }
                                    ));
                                }
                            });
                        }
                        ui.colored_label(if peer.online { positive(ui) } else { muted(ui) }, online(peer));
                        if let Some(presence) = crate::audit::presence(peer) {
                            ui.weak(presence);
                        }
                        ui.add_space(8.);
                        ui.horizontal_wrapped(|ui| {
                            if peer.is_android_host() {
                                let m = self.state.lock().unwrap();
                                let current = existing_session(&m,&peer.id,Kind::Desktop).is_some();
                                drop(m);
                                for (mode,label) in [(protocol::AndroidAccess::View,if current {"返回共享窗口"} else {"仅查看屏幕"}), (protocol::AndroidAccess::Control,"请求控制")] {
                                    if current && mode==protocol::AndroidAccess::Control {continue;}
                                    if ui.add_enabled(online_local && peer.online && !pending.contains_key(&peer.id),egui::Button::new(label)).clicked() {
                                        self.connect_mode_access(ui.ctx(), &peer.id, Kind::Desktop, vec![], None, mode);
                                    }
                                }
                                ui.weak("由手机确认本次共享");
                                return;
                            }
                            for spec in DEVICE_ACTIONS {
                                let target = peer;
                                let (state, port_running) = {
                                    let model = self.state.lock().unwrap();
                                    (
                                        device_action_state(&model, &target.id, spec.kind),
                                        spec.kind == Kind::Tcp
                                            && existing_session(&model, &target.id, Kind::Tcp)
                                                .is_some_and(|sid| running_ports.contains(&sid)),
                                    )
                                };
                                let feature_allowed = spec.kind == Kind::Desktop
                                    || target.permissions.unwrap_or_default().allows(spec.kind);
                                let can_connect = online_local
                                    && target.online
                                    && feature_allowed
                                    && !pending.contains_key(&target.id);
                                let response = device_action(ui, spec, state, can_connect);
                                if port_running {
                                    ui.painter().circle_filled(
                                        response.rect.right_top() + vec2(-9., 9.), 3.5, positive(ui),
                                    );
                                }
                                if response.clicked() {
                                    if state == ActionState::Open {
                                        self.focus_existing(ui.ctx(), &target.id, spec.kind);
                                    } else {
                                        self.connect(ui.ctx(), &target.id, spec.kind, vec![]);
                                    }
                                }
                            }
                        });
                        if !peer.is_android_host() { self.app_shelf(ui, key(d), peer, online_local, pending.contains_key(&peer.id)); }
                        let mut model = self.state.lock().unwrap();
                        if let Some(result) = model.benchmarks.get(&peer.id) {
                            Frame::new()
                                .fill(if cfg!(target_os = "macos") { Surface::PositiveTint.get(ui.ctx()) } else { Color32::from_rgb(232, 248, 242) })
                                .corner_radius(9.)
                                .inner_margin(12.)
                                .show(ui, |ui| {
                                    ui.colored_label(positive(ui), format!("上次测速    {result}"));
                                });
                        }
                        device_connection_settings(ui, &mut model, &peer.id, peer.is_android_host());
                        drop(model);
                        ui.add_space(14.);
                        for (sid, label) in sessions {
                            if !group.iter().any(|d| d.desktop_session.as_ref().is_some_and(|s| s.sid == *sid))
                                && session_peers
                                .get(sid)
                                .is_some_and(|k| group.iter().any(|d| d.id == *k))
                            {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(label);
                                    if ui.button("断开").clicked() {
                                        remove_session(&self.state, sid);
                                    }
                                });
                            }
                        }
                        ui.separator();
                        if !peer.is_android_host() {
                            self.permission_controls(ui, &peer.id, peer.permissions.unwrap_or_default());
                        }
                        ui.separator();
                        ui.collapsing("设备信息", |ui| {
                            if let Some(machine) = &d.machine {
                                ui.label(format!("设备 ID  {machine}"));
                            }
                            for x in group {
                                ui.label(format!(
                                    "{} · {} · 版本 {}",
                                    role(x),
                                    online(x),
                                    x.app_version.as_deref().unwrap_or("未知")
                                ));
                                ui.monospace(&x.id);
                            }
                        });
                    });
            });
        let show_unlock = self.state.lock().unwrap().app_unlock_peer.is_some();
        if show_unlock {
            self.app_unlock_prompt(ctx);
        } else {
            self.app_catalog_dialog(ctx);
        }
        if self.home.diagnostics {
            let mut open = true;
            egui::Window::new("诊断")
                .open(&mut open)
                .default_width(480.)
                .max_width((ctx.content_rect().width() - 48.).max(250.))
                .max_height((ctx.content_rect().height() - 92.).max(180.))
                .default_height(500.)
                .show(ctx, |ui| {
                    self.diagnostic_contents(ui, online_local, sessions);
                });
            self.home.diagnostics = open;
        }
    }

    fn diagnostic_contents(
        &mut self,
        ui: &mut egui::Ui,
        online_local: bool,
        sessions: &HashMap<String, String>,
    ) {
        diagnostic_tabs(ui, &mut self.home.diagnostic_page, sessions.len());
        let page = self.home.diagnostic_page;
        egui::ScrollArea::vertical()
            .id_salt(("diagnostic-body", page as u8))
            .auto_shrink([false, false])
            .show(ui, |ui| match page {
                DiagnosticPage::Overview => self.diagnostic_overview(ui, online_local, sessions),
                DiagnosticPage::Sessions => self.diagnostic_sessions(ui, sessions),
                DiagnosticPage::Tools => self.diagnostic_tools(ui),
            });
    }

    fn diagnostic_overview(
        &mut self,
        ui: &mut egui::Ui,
        online_local: bool,
        sessions: &HashMap<String, String>,
    ) {
        card(ui, Icon::Route, "连接状态", |ui| {
            diagnostic_row(
                ui,
                "协调服务",
                if online_local {
                    "●  已连接"
                } else {
                    "●  离线"
                },
                if online_local {
                    positive(ui)
                } else {
                    negative(ui)
                },
            );
            let signed_in = self.state.lock().unwrap().user.is_some();
            diagnostic_row(
                ui,
                "GDesk 账号",
                if signed_in { "已登录" } else { "未登录" },
                if signed_in { positive(ui) } else { muted(ui) },
            );
        });
        #[cfg(windows)]
        card(ui, Icon::Monitor, "Windows 被控服务", |ui| {
            let service_running = self.service_state.1.starts_with("运行中");
            let (paired, signed_in, auth_error) = {
                let m = self.state.lock().unwrap();
                (
                    self.local_host(&m.peers).is_some(),
                    m.user.is_some(),
                    m.auth_error.clone(),
                )
            };
            diagnostic_row(
                ui,
                "服务状态",
                &self.service_state.1,
                if service_running {
                    positive(ui)
                } else {
                    muted(ui)
                },
            );
            if service_running {
                let binding = if !online_local {
                    "等待联网"
                } else if !signed_in {
                    "等待登录"
                } else if paired {
                    "已绑定，可被控"
                } else {
                    "未确认绑定"
                };
                diagnostic_row(
                    ui,
                    "当前账号",
                    binding,
                    if paired { positive(ui) } else { muted(ui) },
                );
            }
            let wrong_account = auth_error.starts_with("Windows 服务已绑定其他账号");
            if wrong_account && !paired {
                ui.colored_label(negative(ui), "服务已绑定其他账号。普通重装不会解绑。");
            } else if let Some(started) = self.service_pairing_started.filter(|_| !paired) {
                if !auth_error.is_empty() {
                    ui.colored_label(negative(ui), format!("服务配对未完成：{auth_error}"));
                } else if started.elapsed() < Duration::from_secs(90) {
                    ui.weak("等待管理员确认及服务配对……");
                } else {
                    ui.colored_label(
                        Color32::from_rgb(153, 94, 0),
                        "尚未收到配对成功结果，请检查安装提示后重试。",
                    );
                }
            }
            let can_transfer = signed_in
                && online_local
                && !paired
                && (service_running || self.service_state.1 == "已停止")
                && crate::virtual_driver::maintenance_available(!sessions.is_empty());
            ui.horizontal_wrapped(|ui| {
                if can_transfer && ui.button("切换服务账号").clicked() {
                    self.service_transfer = true;
                    self.notice = Some("切换将重启本机 GDesk 服务、断开现有远控连接并取消旧账号对本机后台服务的访问。确认后将绑定当前账号，需要管理员授权。".into());
                }
                let install = if self.service_state.1 == "未安装" { "安装服务" } else { "更新服务" };
                let install_button = if service_running && paired { egui::Button::new(install) } else { primary(install) };
                if ui.add(install_button).on_hover_text("支持登录、锁屏和 UAC 桌面。使用文件、终端和远程应用需先登录并解锁。").clicked() {
                    self.service_transfer = false;
                    self.notice = service::startup_notice()
                        .unwrap_or_else(|e| {
                            note(&self.state, format!("检查服务失败：{e}"));
                            None
                        })
                        .or_else(|| Some("重新安装将断开现有服务连接，保留服务身份。".into()));
                }
            });
            if service_running || matches!(self.service_state.1.as_str(), "已停止" | "已暂停")
            {
                ui.collapsing("服务管理", |ui| {
                    service::maintenance_controls(ui, &self.service_state.1, !sessions.is_empty());
                });
            }
        });
        #[cfg(target_os = "macos")]
        card(ui, Icon::Lock, "系统权限", |ui| {
            let screen = service::screen_status();
            let color = match screen {
                service::ScreenStatus::Verified => positive(ui),
                service::ScreenStatus::Denied => negative(ui),
                _ => ui.visuals().text_color(),
            };
            ui.colored_label(color, screen.label());
            if let Some((_, input)) = self.home.permissions {
                ui.colored_label(
                    if input { positive(ui) } else { negative(ui) },
                    if input {
                        "辅助功能 · 已授权"
                    } else {
                        "辅助功能 · 未授权"
                    },
                );
            }
            service::privacy_permission_ui(ui);
            self.checks.button(ui);
        });
        #[cfg(windows)]
        card(ui, Icon::Monitor, "虚拟屏", |ui| {
            crate::virtual_driver::diagnostics(ui, !sessions.is_empty());
        });
        #[cfg(target_os = "macos")]
        let _ = sessions;
    }

    fn diagnostic_sessions(&mut self, ui: &mut egui::Ui, sessions: &HashMap<String, String>) {
        if sessions.is_empty() {
            card(ui, Icon::Monitor, "暂无连接", |_| {});
            return;
        }
        let mut rows: Vec<_> = sessions.iter().collect();
        rows.sort_by_key(|(sid, _)| *sid);
        for (sid, label) in rows {
            ui.push_id(sid, |ui| {
                card(ui, Icon::Monitor, label, |ui| {
                    let panel = self.state.lock().unwrap().panels.get(sid).cloned();
                    if let Some(panel) = panel
                        && let Ok(p) = panel.try_lock()
                        && p.video.started.is_some()
                    {
                        let v = &p.video;
                        ui.label(format!(
                            "{} · {} · {} · {}解码",
                            v.path.description(),
                            resolution(v.actual),
                            codec(v.actual),
                            if v.software { "软件" } else { "硬件" }
                        ));
                        diagnostic_row(
                            ui,
                            "显示 / 目标",
                            &format!("{:.0} / {} FPS", v.fps, v.actual.fps),
                            ink(ui),
                        );
                        diagnostic_row(
                            ui,
                            "接收 / 上限",
                            &format!("{:.2} / {} Mbps", v.mbps, v.actual.rate),
                            ink(ui),
                        );
                        diagnostic_row(
                            ui,
                            "网络往返",
                            &format!("{} ms", v.rtt.as_millis()),
                            ink(ui),
                        );
                        let delay = v
                            .delay_ms
                            .map_or_else(|| "等待采样".into(), |ms| format!("{ms} ms"));
                        diagnostic_row(ui, "采集到解码", &delay, ink(ui));
                    }
                    if ui.button("断开连接").clicked() {
                        remove_session(&self.state, sid);
                    }
                });
            });
        }
    }

    fn diagnostic_tools(&mut self, ui: &mut egui::Ui) {
        card(ui, Icon::Settings, "本机信息", |ui| {
            ui.horizontal_wrapped(|ui| {
                if let Some(machine) = &self.machine {
                    if ui.button("复制设备 ID").on_hover_text(machine).clicked() {
                        ui.ctx().copy_text(machine.clone());
                    }
                }
                if ui.button("复制前台公钥").on_hover_text(&self.id).clicked() {
                    ui.ctx().copy_text(self.id.clone());
                }
                if !admin::elevated() {
                    ui.hyperlink_to("设备管理后台", "https://gdeskapi.gblg.fun/nimda");
                }
            });
        });
        card(ui, Icon::Speed, "FFmpeg 与编码器", |ui| {
            let cached = self
                .home
                .ffmpeg_cache
                .get_or_insert_with(|| service::find_ffmpeg().map_err(|e| e.to_string()));
            match cached {
                Ok(path) => {
                    ui.label(path.display().to_string());
                }
                Err(e) => {
                    ui.label(e.as_str());
                    #[cfg(windows)]
                    self.ffmpeg_setup.controls(ui);
                }
            }
            if ui.small_button("重新检测").clicked() {
                self.home.ffmpeg_cache = None;
            }
        });
        card(ui, Icon::Terminal, "连接日志", |ui| {
            let log = self.state.lock().unwrap().log.clone();
            if log.is_empty() {
                ui.weak("暂无日志");
            }
            for line in log.iter().rev() {
                ui.small(line);
            }
        });
    }
}

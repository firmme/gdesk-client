use super::*;
use egui::{Frame, RichText, Stroke, vec2};
use std::collections::HashSet;

const BLUE: Color32 = Color32::from_rgb(14, 100, 201);
const GREEN: Color32 = Color32::from_rgb(13, 126, 87);
const INK: Color32 = Color32::from_rgb(29, 43, 62);
const RADIUS: u8 = if cfg!(windows) { 5 } else { 11 };

#[derive(Default)]
pub(super) struct Home {
    pin: String,
    confirm: Option<(String, Msg)>,
    query: String,
    selected: String,
    pins: HashSet<String>,
    endpoint: HashMap<String, String>,
    diagnostics: bool,
    page: Page,
    machine_input: String,
    code: String,
    fixed: String,
    feedback: String,
    notice: Option<(String, Instant)>,
}

#[derive(Default, PartialEq, Copy, Clone)]
enum Page {
    #[default]
    Devices,
    Assist,
    Settings,
}
impl Home {
    pub(super) fn load() -> Self {
        let pins = std::fs::read(identity::home().join("pins.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            pins,
            ..Default::default()
        }
    }
}
fn key(d: &Device) -> &str {
    d.machine.as_ref().unwrap_or(&d.id)
}
fn online(d: &Device) -> &'static str {
    if d.online { "在线" } else { "离线" }
}
fn role(d: &Device) -> &'static str {
    match d.role.as_deref() {
        Some("svc") => "后台服务",
        _ => "前台客户端",
    }
}
fn primary(text: &str) -> egui::Button<'_> {
    egui::Button::new(RichText::new(text).color(Color32::WHITE)).fill(BLUE)
}
fn computer(ui: &egui::Ui, center: egui::Pos2, size: f32, group: &[&Device]) {
    let p = ui.painter();
    let at = |x, y| center + vec2(x, y) * size;
    let line = Stroke::new((size / 16.).clamp(1.5, 2.5), BLUE);
    let rect = |x, y, w, h| egui::Rect::from_min_size(at(x, y), vec2(w, h) * size);
    if group
        .iter()
        .any(|d| matches!(d.role.as_deref(), Some("win" | "svc")))
    {
        for x in [-0.42, 0.04] {
            for y in [-0.42, 0.04] {
                p.rect_filled(rect(x, y, 0.38, 0.38), 1., BLUE);
            }
        }
    } else {
        let mac = group[0].role.as_deref() == Some("mac");
        p.rect_stroke(
            rect(-0.46, -0.37, 0.92, 0.63),
            size * 0.09,
            line,
            egui::StrokeKind::Inside,
        );
        if mac {
            p.line_segment([at(-0.55, 0.34), at(0.55, 0.34)], line);
            for x in [-0.14, 0.14] {
                p.circle_filled(at(x, -0.12), size * 0.04, BLUE);
            }
            p.line_segment([at(-0.12, 0.04), at(0.12, 0.04)], line);
        } else {
            p.line_segment([at(0., 0.26), at(0., 0.4)], line);
            p.line_segment([at(-0.24, 0.4), at(0.24, 0.4)], line);
        }
    }
}
fn cover(ui: &mut egui::Ui, d: &Device) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 172.), egui::Sense::hover());
    let p = ui.painter_at(r);
    let tint = blake3::hash(key(d).as_bytes()).as_bytes()[0] % 38;
    p.rect_filled(r, 16., Color32::from_rgb(20, 43 + tint, 96 + tint));
    let mut mesh = egui::Mesh::default();
    for layer in 0..3 {
        for i in 0..=80 {
            let x = i as f32 / 80.;
            let y = 0.72 - 0.24 * x
                + 0.115 * (x * 6. + layer as f32 * 1.45).sin()
                + layer as f32 * 0.09;
            let idx = mesh.vertices.len() as u32;
            let color = [
                Color32::from_rgb(46, 100 + tint, 190),
                Color32::from_rgb(51, 147 + tint, 199),
                Color32::from_rgb(31, 86 + tint, 154),
            ][layer];
            mesh.colored_vertex(r.lerp_inside(vec2(x, y)), color);
            mesh.colored_vertex(r.lerp_inside(vec2(x, 1.)), Color32::from_rgb(19, 51, 106));
            if i > 0 {
                mesh.add_triangle(idx - 2, idx - 1, idx);
                mesh.add_triangle(idx, idx - 1, idx + 1);
            }
        }
    }
    p.add(mesh);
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
    p.with_clip_rect(r.shrink(18.)).text(
        r.left_bottom() + vec2(23., -23.),
        egui::Align2::LEFT_BOTTOM,
        &d.name,
        egui::FontId::proportional(27.),
        Color32::WHITE,
    );
}
impl App {
    fn access_settings(&mut self, ui: &mut egui::Ui) {
        let mut m = self.state.lock().unwrap();
        let mut enabled = m.assist.enabled();
        let guard = admin::DESKTOP.try_lock().ok();
        if ui
            .add_enabled(
                guard.is_some(),
                egui::Checkbox::new(&mut enabled, "允许本机接收远程协助"),
            )
            .changed()
        {
            self.home.feedback = match m.assist.configure(enabled, None) {
                Ok(()) => String::new(),
                Err(e) => e.to_string(),
            };
        }
        if guard.is_none() {
            ui.weak("请先结束当前接入请求或控制会话，再修改授权。");
        }
        ui.weak("仅限同账号前台客户端。关闭此项不改变常规桌面、无人值守和后台服务权限。");
        if m.assist.enabled() {
            ui.add_enabled_ui(guard.is_some(), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.home.fixed)
                            .password(true)
                            .hint_text("固定验证码 · 至少 8 位")
                            .desired_width(185.),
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
        }
        if !self.home.feedback.is_empty() {
            ui.label(&self.home.feedback);
        }
    }
    fn account(&mut self, ui: &mut egui::Ui) {
        let mut m = self.state.lock().unwrap();
        ui.heading("GDesk 账号");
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
            ui.label("登录后，这台设备将加入你的账号。其他设备使用同一账号登录即可互相访问。");
            ui.weak("首次登录会创建账号。要使用另一种登录方式，请先在设置中关联。");
        }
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
        if m.awaiting_pin {
            ui.label("在系统浏览器完成授权，然后输入 8 位确认码（10 分钟内有效）。");
            ui.horizontal_wrapped(|ui| {
                let field = ui.add(
                    egui::TextEdit::singleline(&mut self.home.pin)
                        .hint_text("确认码")
                        .char_limit(8)
                        .desired_width(112.),
                );
                if ui.button("确认").clicked()
                    || (field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                {
                    if self.home.pin.len() == 8 {
                        action = Some(Msg::ConfirmAccount(std::mem::take(&mut self.home.pin)));
                    } else {
                        m.auth_error = "请输入 8 位确认码".into();
                    }
                }
                if ui.button("取消").clicked() {
                    m.awaiting_pin = false;
                    self.home.pin.clear();
                }
            });
        }
        if !m.auth_error.is_empty() {
            ui.colored_label(Color32::DARK_RED, &m.auth_error);
        }
        if let Some(p) = m.providers.first() {
            ui.collapsing("管理已登录设备", |ui| {
                for peer in &m.peers {
                    ui.horizontal_wrapped(|ui| {
                        let name = format!("{} · {} · {}", peer.name, role(peer), &peer.id[..8]);
                        ui.label(&name);
                        if ui.button("移除").clicked() {
                            self.home.confirm = Some((
                                format!("移除 {name} 并断开其所有会话？"),
                                Msg::RemoveDevice(peer.id.clone()),
                            ));
                        }
                    });
                }
                ui.weak("Windows 服务独立登录。若要停止后台访问，请单独移除服务。");
            });
            ui.horizontal_wrapped(|ui|{
                if ui.button("退出登录").clicked(){
                    self.home.confirm=Some(("退出本机并断开会话？独立安装的 Windows 服务仍保留登录。".into(),Msg::Logout));
                }
                if ui.button("注销账号").clicked(){
                    self.home.confirm=Some((format!("将永久删除账号及所有登录关联，断开所有设备。请通过 {p} 重新授权后输入确认码。"),Msg::Authorize{provider:p.clone(),delete:true}));
                }
            });
        }
        if let Some((text, msg)) = self.home.confirm.clone() {
            ui.colored_label(Color32::DARK_RED, text);
            ui.horizontal(|ui| {
                if ui.button("继续").clicked() {
                    action = Some(msg);
                    self.home.confirm = None;
                }
                if ui.button("取消操作").clicked() {
                    self.home.confirm = None;
                }
            });
        }
        if let Some(msg) = action {
            m.auth_error.clear();
            if self.tx.try_send(msg).is_err() {
                m.auth_error = "连接忙，请重试".into();
            }
        }
    }
    fn settings(&mut self, ui: &mut egui::Ui) {
        self.account(ui);
        ui.separator();
        ui.heading(format!("软件更新 · v{}", updates::CURRENT));
        let mut m = self.state.lock().unwrap();
        let mut enabled = !m.updates.disabled;
        if ui.checkbox(&mut enabled, "启动时自动检查更新").changed() {
            match preferences::save("disable-updates.json", &!enabled) {
                Ok(()) => m.updates.disabled = !enabled,
                Err(e) => m.failure = Some(format!("更新设置保存失败 · {e}")),
            }
        }
        let idle = !m.updates.checking && !m.updates.installing && !m.updates.restart;
        let check = ui.add_enabled(idle, egui::Button::new("检查更新")).clicked();
        let install = m.updates.available.is_some()
            && ui.add_enabled(idle, egui::Button::new("更新并重启")).clicked();
        ui.weak(&m.updates.status);
        drop(m);
        if check { updates::check(&self.state); }
        if install { updates::start(&self.state); }
        ui.separator();
        if admin::elevated() { return; }
        ui.heading("连接设置");
        ui.weak("新连接使用以下默认值。远程桌面中调整的参数会单独记在该设备上。");
        ui.add_space(8.);
        let mut m = self.state.lock().unwrap();
        let mut p = m.preferences.defaults;
        ui.checkbox(&mut p.watch, "默认以观看模式打开");
        ui.checkbox(&mut p.sound, "接收远程声音");
        ui.checkbox(&mut p.stats, "显示帧率、延迟与码率");
        ui.checkbox(&mut p.zoom, "触控板捏合缩放远端内容");
        ui.separator();
        let mut auto = p.mode.is_none();
        if ui.checkbox(&mut auto, "按连接方式自动选择画质").changed() {
            p.mode = (!auto).then(video::Settings::default);
        }
        if let Some(mode) = &mut p.mode {
            ui.horizontal_wrapped(|ui| {
                egui::ComboBox::from_id_salt("res")
                    .selected_text(resolution(*mode))
                    .show_ui(ui, |ui| {
                        for (i, (_, _, label)) in video::SIZES.iter().enumerate() {
                            ui.selectable_value(&mut mode.size, i as u8, *label);
                        }
                    });
                egui::ComboBox::from_id_salt("fps")
                    .selected_text(format!("{} FPS", mode.fps))
                    .show_ui(ui, |ui| {
                        for &fps in video::FPS {
                            ui.selectable_value(&mut mode.fps, fps, format!("{fps} FPS"));
                        }
                    });
                ui.add(
                    egui::DragValue::new(&mut mode.rate)
                        .range(1..=150)
                        .suffix(" Mbps"),
                );
                ui.checkbox(&mut mode.hevc, "H.265");
            });
        }
        if p != m.preferences.defaults {
            m.preferences.defaults = p;
            m.save_preferences();
        }
        ui.weak(format!(
            "已保存 {} 个设备配置，可在设备详情中恢复默认。",
            m.preferences.devices.len()
        ));
        drop(m);
        ui.separator();
        ui.heading("远程协助");
        self.access_settings(ui);
    }
    fn assistance(&mut self, ui: &mut egui::Ui, peers: &[Device], online: bool) {
        ui.heading("远程协助");
        ui.weak("输入同账号设备的机器码。验证码留空时，由对方确认本次控制。");
        ui.add_space(6.);
        ui.add(
            egui::TextEdit::singleline(&mut self.home.machine_input)
                .hint_text("对方机器码")
                .margin(10.),
        );
        ui.add(
            egui::TextEdit::singleline(&mut self.home.code)
                .password(true)
                .hint_text("验证码（选填）")
                .margin(10.),
        );
        let input = self.home.machine_input.trim().to_ascii_uppercase();
        let mut matches = peers.iter().filter(|d| {
            assist::machine(&d.id) == input && d.role.as_deref() != Some("svc") && d.id != self.id
        });
        let target = matches.next().filter(|_| matches.next().is_none());
        if let Some(d) = target {
            ui.label(format!("{} · {}", d.name, self::online(d)));
        } else if !input.is_empty() {
            ui.weak("未找到唯一的同账号前台设备，请核对机器码。");
        }
        if let Some(d) = target {
            let mut m = self.state.lock().unwrap();
            if ui
                .add_enabled(
                    online && d.online && !m.pending.contains_key(&d.id),
                    primary("发起协助").min_size(vec2(132., 38.)),
                )
                .clicked()
            {
                m.codes
                    .insert(d.id.clone(), self.home.code.trim().to_owned());
                self.home.code.clear();
                drop(m);
                self.connect(&d.id, Kind::Assist, vec![]);
            }
        }
        ui.add_space(12.);
        ui.separator();
        ui.heading("接受协助");
        self.access_settings(ui);
        let mut m = self.state.lock().unwrap();
        if m.assist.enabled() && m.controller.is_none() {
            let machine = assist::machine(&self.id);
            Frame::new()
                .fill(Color32::from_rgb(235, 244, 255))
                .inner_margin(18.)
                .corner_radius(12.)
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("本机机器码");
                        ui.label(RichText::new(&machine).monospace().size(22.).color(BLUE));
                        if ui.small_button("复制").clicked() {
                            ui.ctx().copy_text(machine);
                        }
                    });
                    if m.assist.fixed() {
                        ui.label("固定验证码已启用");
                    } else {
                        let (code, left) = m.assist.current();
                        ui.horizontal_wrapped(|ui| {
                            ui.label("临时验证码");
                            ui.label(RichText::new(code).monospace().size(22.).color(INK));
                            ui.weak(format!("{left} 秒后更新"));
                        });
                        if ui.small_button("立即更换").clicked() {
                            m.assist.rotate();
                        }
                    }
                    ui.weak("仅向信任的人提供验证码。验证成功后可控制键鼠并访问剪贴板。");
                });
        }
    }
    pub(super) fn connect(&self, peer: &str, kind: Kind, replace: Vec<String>) {
        let mut m = self.state.lock().unwrap();
        let msg = if kind == Kind::Desktop {
            Msg::Connect {
                peer: peer.into(),
                replace,
            }
        } else {
            Msg::Open {
                peer: peer.into(),
                kind,
            }
        };
        if self.tx.try_send(msg).is_err() {
            m.codes.remove(peer);
            m.failure = Some("发送请求失败，请检查网络后重试。".into());
            return;
        }
        m.failure = None;
        m.pending.insert(peer.to_owned(), Instant::now());
    }

    pub(super) fn home(
        &mut self,
        ctx: &egui::Context,
        peers: &[Device],
        sessions: &HashMap<String, String>,
        session_peers: &HashMap<String, String>,
        online_local: bool,
        revoked: bool,
    ) {
        let mut install_update = false;
        let login = {
            let mut m = self.state.lock().unwrap();
            if let Some(url) = m.auth_url.take() {
                ctx.open_url(egui::OpenUrl::new_tab(url));
                self.home.pin.clear();
            }
            if m.updates.prompt {
                egui::Modal::new("update".into()).show(ctx, |ui| {
                    ui.heading(&m.updates.status);
                    ui.label("GDesk 会在应用内下载并验证更新，安装后自动重启。");
                    ui.horizontal(|ui| {
                        if ui.button("更新并重启").clicked() {
                            install_update = true;
                            m.updates.prompt = false;
                        }
                        if ui.button("稍后").clicked() {
                            m.updates.prompt = false;
                        }
                    });
                });
            }
            m.account_ready && m.user.is_none()
        };
        if install_update { updates::start(&self.state); }
        let (controller, switch, failure, pending) = {
            let mut m = self.state.lock().unwrap();
            let count = m.pending.len();
            m.pending
                .retain(|_, t| t.elapsed() <= Duration::from_secs(23));
            if m.pending.len() != count {
                m.codes.clear();
                m.failure = Some("协调服务未响应，请检查网络并确认服务端已更新。".into());
            }
            (
                m.controller.clone(),
                m.switch.clone(),
                m.failure.clone(),
                m.pending.clone(),
            )
        };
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
        egui::TopBottomPanel::top("local")
            .frame(Frame::new().fill(Color32::WHITE).inner_margin(14.))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.image((self.app_icon.id(), vec2(30., 30.)));
                    ui.label(RichText::new(APP_NAME).size(18.).strong().color(BLUE));
                    if let Some((sid, name)) = &controller {
                        ui.colored_label(
                            Color32::from_rgb(177, 49, 31),
                            RichText::new(format!("●  {name:.8} 正在控制本机")).strong(),
                        );
                        if ui.button("断开").clicked() {
                            remove_session(&self.state, sid);
                        }
                    } else {
                        ui.colored_label(
                            if online_local { GREEN } else { Color32::GRAY },
                            if online_local {
                                "●  本机在线"
                            } else {
                                "○  本机离线"
                            },
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        use egui::ViewportCommand as Cmd;
                        let maximize = || {
                            ctx.send_viewport_cmd(Cmd::Maximized(
                                !ctx.input(|i| i.viewport().maximized.unwrap_or(false)),
                            ))
                        };
                        if ui.button("×").on_hover_text("关闭").clicked() {
                            ctx.send_viewport_cmd(Cmd::Close);
                        }
                        if ui.button("□").on_hover_text("最大化 / 还原").clicked() {
                            maximize();
                        }
                        if ui.button("−").on_hover_text("最小化").clicked() {
                            ctx.send_viewport_cmd(Cmd::Minimized(true));
                        }
                        if ui.button("诊断").clicked() {
                            self.home.diagnostics = true;
                        }
                        admin::unattended_menu(ui, &self.state, &mut self.unattended_error);
                        let drag = ui.allocate_response(
                            vec2(ui.available_width(), 32.),
                            egui::Sense::click_and_drag(),
                        );
                        if drag.drag_started() {
                            ctx.send_viewport_cmd(Cmd::StartDrag);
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
                        ui.colored_label(Color32::from_rgb(162, 61, 31), reason);
                        if ui.small_button("关闭").clicked() {
                            self.state.lock().unwrap().failure = None;
                        }
                    });
                }
            });
        if controller.is_none() {
            self.home.notice = None;
        }
        if let Some((sid, name)) = controller {
            if self.home.notice.as_ref().is_none_or(|x| x.0 != sid) {
                self.home.notice = Some((sid.clone(), Instant::now()));
            }
            let compact = self.home.notice.as_ref().unwrap().1.elapsed().as_secs() >= 10;
            let state = self.state.clone();
            ctx.show_viewport_deferred(
                egui::ViewportId::from_hash_of("controlled"),
                egui::ViewportBuilder::default()
                    .with_title("远程访问")
                    .with_always_on_top()
                    .with_active(false)
                    .with_decorations(false)
                    .with_inner_size([if compact { 142. } else { 258. }, 36.])
                    .with_position([24., 60.])
                    .with_resizable(false),
                move |ctx, _| {
                    egui::CentralPanel::default()
                        .frame(
                            Frame::new()
                                .fill(Color32::from_rgb(255, 242, 229))
                                .inner_margin(4.),
                        )
                        .show(ctx, |ui| {
                            ui.horizontal(|ui| {
                                let label = if compact {
                                    "● 被控中".into()
                                } else {
                                    format!("● {:.9} 正在控制本机", name)
                                };
                                if ui
                                    .add_sized(
                                        [if compact { 66. } else { 182. }, 28.],
                                        egui::Label::new(RichText::new(label).strong())
                                            .truncate()
                                            .sense(egui::Sense::drag()),
                                    )
                                    .drag_started()
                                {
                                    ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                                }
                                if ui.button("断开").clicked()
                                    || ctx.input(|i| i.viewport().close_requested())
                                {
                                    remove_session(&state, &sid);
                                    ctx.request_repaint_of(egui::ViewportId::ROOT);
                                }
                            });
                        });
                },
            );
        }
        let mut groups = machine_groups(peers);
        groups.retain(|g| self.machine.is_none() || g[0].machine != self.machine);
        groups.sort_by_key(|g| {
            (
                !self.home.pins.contains(key(g[0])),
                !g.iter().any(|d| d.online),
                g[0].name.to_lowercase(),
            )
        });
        if self.home.selected.is_empty()
            && let Some(group) = groups.first()
        {
            self.home.selected = key(group[0]).to_owned();
        }
        let query = self.home.query.trim().to_lowercase();
        groups.retain(|g| g.iter().any(|d| d.name.to_lowercase().contains(&query)));
        if !admin::elevated() && !revoked {
            egui::SidePanel::left("devices")
                .resizable(false)
                .show_separator_line(false)
                .exact_width(280.)
                .frame(
                    Frame::new()
                        .fill(if cfg!(windows) {
                            Color32::from_rgb(243, 244, 246)
                        } else {
                            Color32::from_rgb(246, 248, 251)
                        })
                        .inner_margin(16.),
                )
                .show(ctx, |ui| {
                    ui.add_space(6.);
                    ui.label(RichText::new("设备").size(23.).strong().color(INK));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.home.query)
                            .hint_text("搜索设备名称")
                            .margin(10.)
                            .desired_width(f32::INFINITY),
                    );
                    ui.add_space(3.);
                    let height = (ui.available_height() - 106.).max(60.);
                    ui.allocate_ui(vec2(ui.available_width(), height), |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("list")
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                if groups.is_empty() {
                                    ui.weak(if query.is_empty() {
                                        "请在其他设备登录同一账号。"
                                    } else {
                                        "没有匹配的设备"
                                    });
                                }
                                for group in &groups {
                                    let d = group[0];
                                    let id = key(d);
                                    let selected =
                                        self.home.page == Page::Devices && self.home.selected == id;
                                    let available = group.iter().any(|d| d.online);
                                    let connecting =
                                        group.iter().any(|d| pending.contains_key(&d.id));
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
                                            Color32::from_rgb(219, 235, 255)
                                        } else if row.hovered() {
                                            Color32::from_rgb(233, 239, 247)
                                        } else {
                                            Color32::WHITE
                                        },
                                    );
                                    if selected {
                                        p.rect_filled(
                                            egui::Rect::from_min_size(
                                                r.left_center() - vec2(0., 15.),
                                                vec2(3., 30.),
                                            ),
                                            2.,
                                            BLUE,
                                        );
                                    }
                                    computer(ui, r.left_center() + vec2(29., 0.), 24., group);
                                    let text = p.with_clip_rect(body.shrink(4.));
                                    text.text(
                                        body.left_center() + vec2(53., -10.),
                                        egui::Align2::LEFT_CENTER,
                                        &d.name,
                                        egui::FontId::proportional(16.),
                                        INK,
                                    );
                                    let color = if available { GREEN } else { Color32::GRAY };
                                    text.circle_filled(
                                        body.left_center() + vec2(57., 12.),
                                        3.5,
                                        color,
                                    );
                                    text.text(
                                        body.left_center() + vec2(67., 12.),
                                        egui::Align2::LEFT_CENTER,
                                        if available { "在线" } else { "离线" },
                                        egui::FontId::proportional(13.),
                                        color,
                                    );
                                    let mut action = ui.new_child(
                                        egui::UiBuilder::new()
                                            .id_salt(("connect", id))
                                            .max_rect(btn.shrink2(vec2(7., 16.))),
                                    );
                                    let clicked = action
                                        .add_enabled(
                                            online_local && available && !connecting,
                                            primary("连接"),
                                        )
                                        .clicked();
                                    if clicked || row.clicked() {
                                        self.home.selected = id.into();
                                        self.home.page = Page::Devices;
                                    }
                                    if (clicked || row.double_clicked())
                                        && online_local
                                        && available
                                        && !connecting
                                    {
                                        self.home.endpoint.remove(id);
                                        if let Some(target) = group.iter().find(|x| x.online) {
                                            self.home
                                                .endpoint
                                                .insert(id.to_owned(), target.id.clone());
                                            self.connect(&target.id, Kind::Desktop, vec![]);
                                        }
                                    }
                                }
                            });
                    });
                    ui.separator();
                    for (page, title) in [(Page::Assist, "远程协助"), (Page::Settings, "设置")]
                    {
                        if ui
                            .add_sized(
                                [ui.available_width(), 34.],
                                egui::Button::new(title).selected(self.home.page == page),
                            )
                            .clicked()
                        {
                            self.home.page = page;
                        }
                    }
                });
        }
        egui::CentralPanel::default()
            .frame(Frame::new().fill(Color32::WHITE).inner_margin(26.))
            .show(ctx, |ui| {
                if revoked {
                    ui.heading("设备已撤销");
                    ui.label(REVOKED);
                    return;
                }
                admin::show(ui, &self.state, peers);
                if admin::elevated() {
                    ui.collapsing("账号与更新", |ui| self.settings(ui));
                    return;
                }
                if self.home.page != Page::Devices {
                    egui::ScrollArea::vertical()
                        .id_salt("options")
                        .show(ui, |ui| {
                            if self.home.page == Page::Settings {
                                self.settings(ui)
                            } else {
                                self.assistance(ui, peers, online_local)
                            }
                        });
                    return;
                }
                if login {
                    ui.add_space(32.);
                    self.account(ui);
                    return;
                }
                let Some(group) = groups.iter().find(|g| key(g[0]) == self.home.selected) else {
                    ui.vertical_centered(|ui| {
                        ui.add_space(ui.available_height() * 0.32);
                        let (rect, _) =
                            ui.allocate_exact_size(vec2(78., 78.), egui::Sense::hover());
                        let p = ui.painter();
                        p.circle_filled(rect.center(), 39., Color32::from_rgb(232, 242, 255));
                        p.rect_stroke(
                            egui::Rect::from_center_size(rect.center(), vec2(40., 28.)),
                            4.,
                            Stroke::new(2_f32, BLUE),
                            egui::StrokeKind::Inside,
                        );
                        p.line_segment(
                            [
                                rect.center() + vec2(-10., 19.),
                                rect.center() + vec2(10., 19.),
                            ],
                            Stroke::new(2_f32, BLUE),
                        );
                        ui.heading("选择一台设备");
                        ui.weak("双击在线设备，直接打开远程桌面");
                    });
                    return;
                };
                egui::ScrollArea::vertical()
                    .id_salt(("detail", key(group[0])))
                    .show(ui, |ui| {
                        let d = group[0];
                        let id = key(d);
                        let pinned = self.home.pins.contains(id);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("设备详情").color(Color32::GRAY));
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
                        let mut peer = d;
                        if group.len() > 1 {
                            if !d.online && group.iter().any(|x| x.online) {
                                ui.label("后台服务离线，可使用前台客户端连接。");
                            }
                            let choice = self.home.endpoint.entry(id.into()).or_insert_with(|| {
                                group.iter().find(|x| x.online).unwrap_or(&d).id.clone()
                            });
                            if !group.iter().any(|x| x.id == *choice) {
                                *choice = d.id.clone();
                            }
                            let picker = |ui: &mut egui::Ui| {
                                for x in group {
                                    ui.selectable_value(
                                        choice,
                                        x.id.clone(),
                                        format!("{} · {}", role(x), online(x)),
                                    );
                                }
                            };
                            if d.online {
                                ui.collapsing("切换连接方式", picker);
                            } else {
                                ui.horizontal_wrapped(picker);
                            }
                            peer = group.iter().copied().find(|x| x.id == *choice).unwrap_or(d);
                        }
                        ui.colored_label(
                            if peer.online { GREEN } else { Color32::GRAY },
                            format!(
                                "●  {}{}",
                                online(peer),
                                if group.len() > 1 {
                                    format!(" · {}", role(peer))
                                } else {
                                    String::new()
                                }
                            ),
                        );
                        ui.add_space(12.);
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .add_enabled(
                                    online_local && peer.online && !pending.contains_key(&peer.id),
                                    primary("连接远程桌面").min_size(vec2(145., 40.)),
                                )
                                .clicked()
                            {
                                self.connect(&peer.id, Kind::Desktop, vec![]);
                            }
                            for (title, kind) in [
                                ("终端", Kind::Terminal),
                                ("文件", Kind::Files),
                                ("端口映射", Kind::Tcp),
                                ("测速", Kind::Benchmark),
                            ] {
                                let target = if kind == Kind::Tcp {
                                    group
                                        .iter()
                                        .copied()
                                        .find(|x| x.online && x.role.as_deref() != Some("svc"))
                                        .unwrap_or(peer)
                                } else {
                                    peer
                                };
                                if ui
                                    .add_enabled(
                                        online_local
                                            && target.online
                                            && !pending.contains_key(&target.id),
                                        egui::Button::new(title).min_size(vec2(60., 40.)),
                                    )
                                    .clicked()
                                {
                                    self.connect(&target.id, kind, vec![]);
                                }
                            }
                        });
                        let mut model = self.state.lock().unwrap();
                        if let Some(result) = model.benchmarks.get(&peer.id) {
                            Frame::new()
                                .fill(Color32::from_rgb(232, 248, 242))
                                .corner_radius(9.)
                                .inner_margin(12.)
                                .show(ui, |ui| {
                                    ui.colored_label(GREEN, format!("上次测速    {result}"));
                                });
                        }
                        let mut pref = model.preferences.profile(&peer.id);
                        ui.horizontal_wrapped(|ui| {
                            if ui.checkbox(&mut pref.watch, "观看模式").changed() {
                                model.preferences.devices.insert(peer.id.clone(), pref);
                                model.save_preferences();
                            }
                            if model.preferences.devices.contains_key(&peer.id) {
                                ui.weak("已记住此设备的连接设置");
                                if ui.small_button("恢复默认").clicked() {
                                    model.preferences.devices.remove(&peer.id);
                                    model.save_preferences();
                                }
                            }
                        });
                        drop(model);
                        ui.add_space(14.);
                        for (sid, label) in sessions {
                            if session_peers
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
                        ui.collapsing("设备标识与注册记录", |ui| {
                            if let Some(machine) = &d.machine {
                                ui.label(format!("设备 ID  {machine}"));
                            }
                            for x in group {
                                ui.label(format!("{} · {}", role(x), online(x)));
                                ui.monospace(&x.id);
                            }
                        });
                    });
            });
        if self.home.diagnostics {
            egui::Window::new("诊断")
                .open(&mut self.home.diagnostics)
                .default_width(510.)
                .vscroll(true)
                .show(ctx, |ui| {
                    if let Some(machine) = &self.machine {
                        ui.label(format!("本机设备 ID  {machine}"));
                        if ui.button("复制设备 ID").clicked() {
                            ctx.copy_text(machine.clone());
                        }
                    }
                    ui.label("前台公钥");
                    ui.monospace(&self.id);
                    if ui.button("复制公钥").clicked() {
                        ctx.copy_text(self.id.clone());
                    }
                    if !admin::elevated() {
                        ui.hyperlink_to("设备管理后台", "https://udphole.gblg.fun/admin");
                    }
                    #[cfg(windows)]
                    {
                        if self.service_state.0.elapsed() >= Duration::from_secs(2) {
                            self.service_state = (Instant::now(), service::status());
                        }
                        ui.label(format!("Windows 服务 · {}", self.service_state.1));
                        ui.collapsing("控制管理员程序",|ui|{
                            ui.label("退出被控电脑上的客户端，右键 GDesk 选择「以管理员身份运行」，在本机确认 UAC 后重新连接。登录、锁屏和 UAC 安全桌面需要安装后台服务。");
                        });
                        if ui.button("安装、更新或重装服务").clicked() {
                            self.notice = service::startup_notice().unwrap_or_else(|e|{
                                note(&self.state,format!("检查服务失败：{e}"));
                                None
                            }).or_else(||Some("重新安装将断开现有服务连接，保留服务身份。".into()));
                        }
                    }
                    #[cfg(target_os = "macos")]
                    self.checks.button(ui);
                    ui.collapsing("FFmpeg 与编码器", |ui| {
                        match service::find_ffmpeg() {
                            Ok(path) => ui.label(path.display().to_string()),
                            Err(e) => ui.label(e.to_string()),
                        };
                        ui.label("编码格式和硬件解码状态可在远程工具条的「更多」中查看。");
                    });
                    ui.separator();
                    for (sid, label) in sessions {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(label);
                            if ui.button("断开").clicked() {
                                remove_session(&self.state, sid);
                            }
                        });
                    }
                    ui.heading("连接日志");
                    let log = self.state.lock().unwrap().log.clone();
                    for line in log.iter().rev() {
                        ui.small(line);
                    }
                });
        }
    }
}

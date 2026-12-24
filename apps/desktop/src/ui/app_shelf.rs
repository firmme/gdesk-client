use super::*;
use protocol::app_window::{CatalogApp, MAX_APPS, MAX_ICON_BYTES};
use std::{io::Write, path::PathBuf};

const TILE_MIN: f32 = 112.;
const TILE_HEIGHT: f32 = 60.;
const TILE_GAP: f32 = 8.;
const MAX_PIN_FILE_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Default)]
pub(super) struct Shelf {
    pins: HashMap<String, Arc<[CatalogApp]>>,
    textures: HashMap<(String, u64), Option<egui::TextureHandle>>,
    chooser: Option<Chooser>,
    texture_frame: Option<u64>,
}

struct Chooser {
    device: String,
    peer: String,
    query: String,
    selected: HashSet<String>,
    error: Option<String>,
}

enum TileAction {
    Open(String),
    Add,
    Remove(String),
}

fn pin_path() -> PathBuf {
    identity::home().join("remote-apps.json")
}

impl Shelf {
    pub(super) fn load() -> Self {
        let path = pin_path();
        let pins = path
            .metadata()
            .ok()
            .filter(|m| m.is_file() && m.len() <= MAX_PIN_FILE_BYTES)
            .and_then(|_| std::fs::read(path).ok())
            .and_then(|b| serde_json::from_slice::<HashMap<String, Vec<CatalogApp>>>(&b).ok())
            .unwrap_or_default()
            .into_iter()
            .map(|(k, v)| (k, Arc::<[CatalogApp]>::from(v)))
            .collect();
        Self {
            pins,
            ..Default::default()
        }
    }

    fn update_pins(
        &mut self,
        device: &str,
        update: impl FnOnce(&mut Vec<CatalogApp>),
    ) -> Result<()> {
        let mut draft: HashMap<String, Vec<CatalogApp>> = self
            .pins
            .iter()
            .map(|(k, v)| (k.clone(), v.to_vec()))
            .collect();
        let pins = draft.entry(device.to_owned()).or_default();
        update(pins);
        anyhow::ensure!(pins.len() <= MAX_APPS, "该设备的应用收藏已满");
        if pins.is_empty() {
            draft.remove(device);
        }
        let bytes = serde_json::to_vec(&draft)?;
        anyhow::ensure!(
            bytes.len() as u64 <= MAX_PIN_FILE_BYTES,
            "应用收藏容量已达上限"
        );
        let path = pin_path();
        let parent = path
            .parent()
            .ok_or_else(|| anyhow::anyhow!("没有本地设置目录"))?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        file.write_all(&bytes)?;
        file.persist(path)?;
        self.pins = draft
            .into_iter()
            .map(|(k, v)| (k, Arc::<[CatalogApp]>::from(v)))
            .collect();
        Ok(())
    }

    fn texture(&mut self, ctx: &egui::Context, app: &CatalogApp) -> Option<egui::TextureId> {
        let icon = app.icon_png.as_ref()?;
        if icon.len() > MAX_ICON_BYTES * 2 {
            return None;
        }
        let frame = ctx.cumulative_frame_nr();
        if self.texture_frame != Some(frame) {
            self.texture_frame = Some(frame);
            if self.textures.len() >= protocol::app_window::MAX_SCAN_APPS * 2 {
                self.textures.clear();
            }
        }
        let mut hash = 0xcbf29ce484222325u64;
        for b in icon.as_bytes() {
            hash ^= u64::from(*b);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        let key = (app.id.clone(), hash);
        if let Some(cached) = self.textures.get(&key) {
            return cached.as_ref().map(egui::TextureHandle::id);
        }
        let loaded = (|| {
            let bytes = hex::decode(icon).ok()?;
            let img = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
                .ok()?
                .to_rgba8();
            let (w, h) = img.dimensions();
            if !(1..=64).contains(&w) || !(1..=64).contains(&h) {
                return None;
            }
            Some(ctx.load_texture(
                format!("remote-app-{}", app.id),
                egui::ColorImage::from_rgba_unmultiplied(
                    [w as usize, h as usize],
                    img.as_raw(),
                ),
                egui::TextureOptions::LINEAR,
            ))
        })();
        let id = loaded.as_ref().map(egui::TextureHandle::id);
        self.textures.insert(key, loaded);
        id
    }
}

fn columns(width: f32) -> (usize, f32) {
    let n = (((width + TILE_GAP) / (TILE_MIN + TILE_GAP)).floor() as usize).max(1);
    (n, ((width - (n - 1) as f32 * TILE_GAP) / n as f32).max(1.))
}

fn app_icon(ui: &egui::Ui, center: egui::Pos2, texture: Option<egui::TextureId>, plus: bool) {
    let size = vec2(23., 23.);
    let bounds = egui::Rect::from_center_size(center, size);
    if let Some(tex) = texture {
        ui.painter().image(
            tex,
            bounds,
            egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.)),
            Color32::WHITE,
        );
    } else {
        let p = ui.painter();
        p.rect_filled(bounds, 5., if cfg!(target_os = "macos") { Surface::Emblem.get(ui.ctx()) } else { Color32::from_rgb(223, 236, 252) });
        if plus {
            for (a, b) in [
                (center - vec2(5.5, 0.), center + vec2(5.5, 0.)),
                (center - vec2(0., 5.5), center + vec2(0., 5.5)),
            ] {
                p.line_segment([a, b], Stroke::new(1.7_f32, accent(ui)));
            }
        } else {
            for (x, y) in [(-4., -4.), (4., -4.), (-4., 4.), (4., 4.)] {
                let r = egui::Rect::from_center_size(center + vec2(x, y), vec2(5.5, 5.5));
                p.rect_filled(r, 1., accent(ui));
            }
        }
    }
}

fn app_tile(
    ui: &mut egui::Ui,
    text: &str,
    width: f32,
    asset: Option<egui::TextureId>,
    plus: bool,
    enabled: bool,
) -> egui::Response {
    let sense = if enabled || !plus { egui::Sense::click() } else { egui::Sense::hover() };
    let (r, response) = ui.allocate_exact_size(vec2(width, TILE_HEIGHT), sense);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, text));
    let fill = if enabled && (response.hovered() || response.has_focus()) {
        if cfg!(target_os = "macos") { Surface::Hover.get(ui.ctx()) } else { Color32::from_rgb(229, 239, 253) }
    } else if plus {
        if cfg!(target_os = "macos") { Surface::Card.get(ui.ctx()) } else { Color32::from_rgb(244, 248, 254) }
    } else {
        if cfg!(target_os = "macos") { Surface::Card.get(ui.ctx()) } else { Color32::from_rgb(243, 245, 248) }
    };
    ui.painter().rect(r, 8., fill, Stroke::new(1_f32, if cfg!(target_os = "macos") { Surface::Hairline.get(ui.ctx()) } else { Color32::from_rgb(218, 224, 234) }), egui::StrokeKind::Inside);
    if ui.is_rect_visible(r) {
        app_icon(ui, r.center_top() + vec2(0., 19.), asset, plus);
        let mut job = egui::text::LayoutJob::simple(
            text.to_owned(),
            egui::FontId::proportional(13.),
            if enabled { ink(ui) } else { muted(ui) },
            (r.width() - 12.).max(1.),
        );
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        let galley = ui.painter().layout_job(job);
        ui.painter().with_clip_rect(r.shrink2(vec2(4., 0.))).galley(
            egui::pos2(r.center().x - galley.size().x / 2., r.bottom() - 19.),
            galley,
            muted(ui),
        );
    }
    response.on_hover_text(text)
}

impl App {
    pub(super) fn app_shelf(
        &mut self,
        ui: &mut egui::Ui,
        device: &str,
        peer: &Device,
        online: bool,
        pending: bool,
    ) {
        let signed_in = self.state.lock().unwrap().user.is_some();
        ui.add_space(9.);
        if !online || !signed_in || !peer.online {
            ui.strong("远程应用");
            ui.weak(if !signed_in {
                "登录后可使用远程应用。"
            } else if !online {
                "本机未连接 GDesk 服务。"
            } else {
                "被控设备不在线。"
            });
            return;
        }
        let enabled = !pending;
        ui.horizontal_wrapped(|ui| {
            ui.strong("远程应用");
            if ui
                .add_enabled(enabled, egui::Link::new("选择已打开的窗口…"))
                .clicked()
            {
                self.connect_mode(
                    ui.ctx(),
                    &peer.id,
                    Kind::Desktop,
                    vec![],
                    Some(AppIntent::Picker),
                );
            }
        });
        let pins: Arc<[CatalogApp]> = self
            .home
            .apps
            .pins
            .get(device)
            .cloned()
            .unwrap_or_else(|| Arc::from([]));
        let mut action = None;
        let (cols, width) = columns(ui.available_width());
        egui::Grid::new(("remote-app-shelf", device))
            .num_columns(cols)
            .spacing(vec2(TILE_GAP, TILE_GAP))
            .show(ui, |ui| {
                for i in 0..=pins.len() {
                    if let Some(app) = pins.get(i) {
                        let texture = self.home.apps.texture(ui.ctx(), app);
                        let response = ui
                            .push_id(&app.id, |ui| {
                                app_tile(ui, &app.name, width, texture, false, enabled)
                            })
                            .inner;
                        if enabled && response.clicked() {
                            action = Some(TileAction::Open(app.id.clone()));
                        }
                        response.context_menu(|ui| {
                            if ui.button("从列表移除").clicked() {
                                action = Some(TileAction::Remove(app.id.clone()));
                                ui.close();
                            }
                        });
                    } else if app_tile(ui, "添加应用", width, None, true, enabled)
                        .on_hover_text("扫描这台设备上可用的应用")
                        .clicked()
                    {
                        action = Some(TileAction::Add);
                    }
                    if (i + 1) % cols == 0 {
                        ui.end_row();
                    }
                }
            });
        if pins.is_empty() {
            ui.weak(if enabled {
                "添加常用应用。下次点击即可打开，无需先连完整桌面。"
            } else {
                "被控端在线后，可添加远程应用。"
            });
        }
        match action {
            Some(TileAction::Open(id)) => {
                self.connect_mode(
                    ui.ctx(),
                    &peer.id,
                    Kind::Desktop,
                    vec![],
                    Some(AppIntent::Open(id)),
                );
            }
            Some(TileAction::Add) => {
                let sent = self.connect_mode(
                    ui.ctx(),
                    &peer.id,
                    Kind::Desktop,
                    vec![],
                    Some(AppIntent::Scan),
                );
                self.home.apps.chooser = Some(Chooser {
                    device: device.to_owned(),
                    peer: peer.id.clone(),
                    query: String::new(),
                    selected: HashSet::new(),
                    error: if sent {
                        None
                    } else {
                        self.state
                            .lock()
                            .unwrap()
                            .failure
                            .clone()
                            .or_else(|| Some("已有连接请求在处理中，请稍后重试。".into()))
                    },
                });
            }
            Some(TileAction::Remove(id)) => {
                if let Err(e) = self
                    .home
                    .apps
                    .update_pins(device, |pins| pins.retain(|a| a.id != id))
                {
                    self.state.lock().unwrap().failure = Some(format!("无法保存远程应用列表：{e}"));
                }
            }
            None => {}
        }
    }

    pub(super) fn app_unlock_prompt(&mut self, ctx: &egui::Context) {
        let (prompt, desktop) = {
            let m = self.state.lock().unwrap();
            let Some((peer, intent)) = m.app_unlock_peer.as_ref() else { return };
            let target = m.peers.iter().find(|d| d.id == *peer);
            let desktop = target
                .filter(|d| d.online && !d.controller_only())
                .filter(|_| m.online && m.user.is_some() && !m.revoked)
                .map(|d| d.id.clone());
            ((peer.clone(), intent.clone()), desktop)
        };
        let mut unlock = false;
        let modal = egui::Modal::new("remote-app-unlock".into()).show(ctx, |ui| {
            ui.set_width(340.);
            ui.heading("被控设备已锁屏");
            ui.label("临时显示远程桌面，解锁后自动返回远程应用。");
            if desktop.is_none() {
                ui.weak("没有在线的桌面连接入口。请先在被控设备上解锁。");
            }
            ui.horizontal(|ui| {
                if ui.button("取消").clicked() {
                    ui.close();
                }
                if ui.add_enabled(desktop.is_some(), egui::Button::new("去解锁")).clicked() {
                    unlock = true;
                    ui.close();
                }
            });
        });
        if modal.should_close() {
            let mut m = self.state.lock().unwrap();
            if m.app_unlock_peer.as_ref() == Some(&prompt) {
                m.app_unlock_peer = None;
            }
            drop(m);
            if unlock && let Some(peer) = desktop {
                if self.connect_mode(ctx, &peer, Kind::Desktop, vec![], None) {
                    if prompt.1 == AppIntent::Scan {
                        if let Some(chooser) = &mut self.home.apps.chooser {
                            chooser.peer = peer.clone();
                            self.state.lock().unwrap().app_catalogs.insert(peer.clone(), AppCatalogState::Loading);
                        }
                    } else {
                        self.home.apps.chooser = None;
                    }
                    self.stage_app_switch(ctx, &peer, prompt.1);
                }
            }
        }
    }

    pub(super) fn app_catalog_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut chooser) = self.home.apps.chooser.take() else {
            return;
        };
        let state = {
            let m = self.state.lock().unwrap();
            if m.user.is_none() {
                return;
            }
            let active = m.pending.contains_key(&chooser.peer)
                || existing_session(&m, &chooser.peer, Kind::Desktop).is_some();
            if let Some(error) = chooser.error.clone() {
                AppCatalogState::Error(error)
            } else {
                match m.app_catalogs.get(&chooser.peer) {
                    Some(AppCatalogState::Loading) if !active => AppCatalogState::Error(
                        m.failure
                            .clone()
                            .unwrap_or_else(|| "等待应用列表超时，请重新扫描。".into()),
                    ),
                    Some(state) => state.clone(),
                    None => AppCatalogState::Error("未收到应用列表，请重新扫描。".into()),
                }
            }
        };
        let pinned: HashSet<_> = self
            .home
            .apps
            .pins
            .get(&chooser.device)
            .into_iter()
            .flat_map(|slice| slice.iter())
            .map(|a| a.id.clone())
            .collect();
        let mut selected = None;
        let mut cancel = false;
        let mut rescan = false;
        let available_pins = MAX_APPS.saturating_sub(pinned.len());
        let modal = egui::Modal::new("gdesk-app-catalog".into()).show(ctx, |ui| {
            ui.set_width(ui.ctx().content_rect().width().clamp(250., 485.) - 12.);
            ui.heading("添加远程应用");
            ui.weak("选择常用应用固定到设备页，点击即可直达。");
            ui.add_space(6.);
            match state {
                AppCatalogState::Loading => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("正在扫描被控端应用…");
                    });
                    ui.add_space(8.);
                    if ui.button("取消").clicked() {
                        cancel = true;
                    }
                }
                AppCatalogState::Error(message) => {
                    ui.colored_label(super::theme::DANGER, message);
                    ui.weak("也可返回设备页，选择对端已打开的窗口。");
                    ui.add_space(8.);
                    ui.horizontal(|ui| {
                        if ui.button("重新扫描").clicked() {
                            rescan = true;
                        }
                        if ui.button("关闭").clicked() {
                            cancel = true;
                        }
                    });
                }
                AppCatalogState::Ready { apps, truncated } => {
                    if truncated {
                        ui.weak(format!("已显示前 {} 项应用", apps.len()));
                    }
                    edit_menu(
                        ui,
                        egui::TextEdit::singleline(&mut chooser.query)
                            .desired_width(f32::INFINITY)
                            .hint_text("搜索应用"),
                        false,
                    );
                    let query = chooser.query.trim().to_lowercase();
                    let results: Vec<_> = apps.iter().filter(|a| a.name.to_lowercase().contains(&query)).collect();
                    let visible = results.len();
                    ui.weak(format!("{} 项", visible));
                    let (cols, width) = columns((ui.available_width() - 16.).max(1.));
                    ui.scope(|ui| {
                    ui.spacing_mut().item_spacing.y = TILE_GAP;
                    egui::ScrollArea::vertical()
                        .max_height(315.)
                        .auto_shrink([false, false])
                        .show_rows(ui, TILE_HEIGHT, visible.div_ceil(cols), |ui, rows| {
                            for row in rows {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = TILE_GAP;
                                    for app in results.iter().skip(row * cols).take(cols) {
                                        ui.push_id(&app.id, |ui| {
                                            let added = pinned.contains(&app.id);
                                            let checked = chooser.selected.contains(&app.id);
                                            let icon = self.home.apps.texture(ui.ctx(), app);
                                            let badge = if added { "✓ 已添加" } else if checked { "✓ 已选" } else { "" };
                                            let can_select = !added && (checked || chooser.selected.len() < available_pins);
                                            let response = ui.add_enabled_ui(can_select, |ui| {
                                                app_tile(ui, &app.name, width, icon, false, true)
                                            }).inner;
                                            if !badge.is_empty() {
                                                ui.painter().text(response.rect.right_top() + vec2(-5., 4.), egui::Align2::RIGHT_TOP,
                                                    badge, egui::FontId::proportional(10.), accent(ui));
                                            }
                                            if response.clicked() && can_select && !chooser.selected.remove(&app.id) {
                                                chooser.selected.insert(app.id.clone());
                                            }
                                        });
                                    }
                                });
                            }
                        });
                    });
                    if visible == 0 {
                        ui.weak(if apps.is_empty() {
                            "这台设备未返回可用应用。"
                        } else {
                            "未找到匹配的应用。"
                        });
                    }
                    ui.separator();
                    if chooser.selected.len() >= available_pins {
                        ui.weak("该设备的应用收藏已到上限。");
                    }
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(
                                !chooser.selected.is_empty(),
                                super::theme::primary_button(&format!(
                                    "添加所选 ({})",
                                    chooser.selected.len()
                                )),
                            )
                            .clicked()
                        {
                            selected = Some(
                                apps.iter()
                                    .filter(|a| chooser.selected.contains(&a.id))
                                    .cloned()
                                    .collect::<Vec<_>>(),
                            );
                        }
                        if ui.button("取消").clicked() {
                            cancel = true;
                        }
                    });
                }
            }
        });
        if rescan {
            chooser.error = None;
            chooser.selected.clear();
            let sent = self.connect_mode(
                ctx,
                &chooser.peer,
                Kind::Desktop,
                vec![],
                Some(AppIntent::Scan),
            );
            if !sent {
                chooser.error = self
                    .state
                    .lock()
                    .unwrap()
                    .failure
                    .clone()
                    .or_else(|| Some("已有连接请求在处理中，请稍后重试。".into()));
            }
        }
        if let Some(apps) = selected {
            let saved = self.home.apps.update_pins(&chooser.device, |pins| {
                let mut ids: HashSet<_> = pins.iter().map(|a| a.id.clone()).collect();
                pins.extend(apps.into_iter().filter(|a| ids.insert(a.id.clone())));
            });
            if let Err(e) = saved {
                chooser.error = Some(format!("无法保存远程应用列表：{e}"));
            } else {
                return;
            }
        }
        if !cancel && !modal.should_close() {
            self.home.apps.chooser = Some(chooser);
        }
    }
}

#[test]
fn native_layout_keeps_plus_last_at_windows_scaling() {
    for (width, points) in [(246., 1.25), (428., 1.50)] {
        let ctx = egui::Context::default();
        let mut positions = Vec::new();
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    vec2(width, 420.),
                )),
                ..Default::default()
            },
            |ctx| {
                ctx.set_pixels_per_point(points);
                positions.clear();
                egui::CentralPanel::default().show(ctx, |ui| {
                    let (cols, width) = columns(ui.available_width());
                    egui::Grid::new("test-remote-tiles")
                        .num_columns(cols)
                        .spacing(vec2(TILE_GAP, TILE_GAP))
                        .show(ui, |ui| {
                            for (i, name) in ["很长的应用名测试LongApplicationName123456789", "计算器", "画图", "Edge", "添加应用"]
                                .iter()
                                .enumerate()
                            {
                                positions.push(app_tile(ui, name, width, None, i == 4, true).rect);
                                if (i + 1) % cols == 0 {
                                    ui.end_row();
                                }
                            }
                        });
                });
            },
        );
        assert_eq!(positions.len(), 5);
        assert!(positions[4].center().y > positions[0].center().y);
        assert!(positions.iter().all(|r| (r.width() - positions[0].width()).abs() < 0.05
            && (r.height() - TILE_HEIGHT).abs() < 0.05));
        assert!(
            positions
                .iter()
                .enumerate()
                .all(|(i, p)| positions[i + 1..].iter().all(|other| !p.intersects(*other)))
        );
    }
}

#[test]
fn app_tiles_fill_each_row_and_wrap_at_narrow_width() {
    for (width, expected) in [(95., 1), (240., 2), (360., 3), (600., 5)] {
        let (n, tile) = columns(width);
        assert_eq!(n, expected);
        assert!((n as f32 * tile + (n - 1) as f32 * TILE_GAP - width).abs() < 0.01);
    }
}

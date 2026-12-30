//! WinSCP-style dual-pane file manager UI (local + remote, built-in icons, resizable columns, transfer queue).
use crate::{
    files::{
        self, ConflictDecision, ConflictMode, DEFAULT_PAGE_SIZE, FileCategory, FileCmd, FileEntry, PageMode,
        FileSessionState, FileUiPrefs, SortColumn, SortSpec, TransferDirection, TransferStatus,
    },
    ui::theme::{self, stroke},
};
use eframe::egui::{self, Color32, Pos2, Rect, RichText, Sense, Stroke, Vec2, vec2};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

enum LocalBgEvent {
    RootsLoaded(Vec<String>, Vec<files::FileLocation>),
    Listed {
        seq: u64,
        append: bool,
        result: Result<files::PageResponse, String>,
    },
    Deleted {
        ok: usize,
        err: Option<String>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PaneSide {
    Local,
    Remote,
}

#[derive(Default)]
struct NavHistory {
    back: Vec<String>,
    forward: Vec<String>,
}

impl NavHistory {
    fn visit(&mut self, current: &str, next: &str) {
        if !current.is_empty() && current != next {
            self.back.push(current.to_owned());
            if self.back.len() > 64 {
                self.back.remove(0);
            }
            self.forward.clear();
        }
    }

    fn go_back(&mut self, current: &str) -> Option<String> {
        let prev = self.back.pop()?;
        if !current.is_empty() {
            self.forward.push(current.to_owned());
        }
        Some(prev)
    }

    fn go_forward(&mut self, current: &str) -> Option<String> {
        let next = self.forward.pop()?;
        if !current.is_empty() {
            self.back.push(current.to_owned());
        }
        Some(next)
    }
}

enum ModalDialog {
    Mkdir {
        side: PaneSide,
        name: String,
        error: Option<String>,
    },
    Rename {
        side: PaneSide,
        old_name: String,
        new_name: String,
        error: Option<String>,
    },
    ConfirmDelete {
        side: PaneSide,
        names: Vec<String>,
        directory: String,
    },
    ConfirmBatchOverwrite {
        job_id: u64,
        file_name: String,
    },
}

pub struct FilesView {
    prefs: FileUiPrefs,
    local_dir: String,
    pending_local: Option<String>,
    directory_cache: files::DirectoryCache,
    local_input: String,
    local_entries: Arc<Vec<FileEntry>>,
    local_total: usize,
    local_has_more: bool,
    local_loading: bool,
    local_seq: u64,
    local_load_more_offset: Option<usize>,
    local_error: Option<String>,
    local_locations: Vec<files::FileLocation>,
    local_history: NavHistory,
    local_selected: HashSet<String>,
    local_anchor: Option<usize>,
    local_refresh_seen: u64,
    local_bg_tx: mpsc::Sender<LocalBgEvent>,
    local_bg_rx: mpsc::Receiver<LocalBgEvent>,

    remote_input: String,
    remote_synced_dir: String,
    remote_load_more_offset: Option<usize>,
    remote_history: NavHistory,
    remote_selected: HashSet<String>,
    remote_anchor: Option<usize>,

    active_pane: PaneSide,
    modal: Option<ModalDialog>,
    conflict_save_as: String,
    conflict_job_seen: Option<u64>,
    conflict_apply_all: bool,
    local_status: String,
    local_status_until: Option<Instant>,
    initialized: bool,
}

fn location_menu(ui: &mut egui::Ui, platform: &str, current: &str, locations: &[files::FileLocation]) -> Option<String> {
    let mut selected = None;
    if locations.iter().any(|p| p.volume) {
        ui.weak(if platform == "windows" { "此电脑" } else { "磁盘" });
    }
    for location in locations.iter().filter(|p| p.volume) {
        if ui.selectable_label(current == location.path, &location.label)
            .on_hover_text(&location.path).clicked() { selected = Some(location.path.clone()); }
    }
    if locations.iter().any(|p| p.volume) && locations.iter().any(|p| !p.volume) { ui.separator(); }
    for location in locations.iter().filter(|p| !p.volume) {
        if ui.selectable_label(current == location.path, &location.label)
            .on_hover_text(&location.path).clicked() { selected = Some(location.path.clone()); }
    }
    selected
}

fn home_button(ui: &mut egui::Ui, enabled: bool) -> egui::Response {
    let response = ui.add_enabled(enabled, egui::Button::new("").min_size(egui::vec2(24., 18.)))
        .on_hover_text("返回用户目录");
    let c = response.rect.center();
    let point = |x, y| c + egui::vec2(x, y);
    let stroke = ui.style().interact(&response).fg_stroke;
    ui.painter().add(egui::Shape::line(
        vec![point(-6., 0.), point(0., -5.), point(6., 0.)], stroke,
    ));
    ui.painter().add(egui::Shape::line(
        vec![point(-4., -1.), point(-4., 5.), point(4., 5.), point(4., -1.)], stroke,
    ));
    response
}

impl Default for FilesView {
    fn default() -> Self {
        let prefs = FileUiPrefs::load();
        let initial_dir = files::local_home();
        let (local_bg_tx, local_bg_rx) = mpsc::channel();
        Self {
            prefs,
            local_dir: initial_dir.clone(),
            pending_local: None,
            directory_cache: Default::default(),
            local_input: initial_dir,
            local_entries: Arc::new(Vec::new()),
            local_total: 0,
            local_has_more: false,
            local_loading: false,
            local_seq: 0,
            local_load_more_offset: None,
            local_error: None,
            local_locations: Vec::new(),
            local_history: NavHistory::default(),
            local_selected: HashSet::new(),
            local_anchor: None,
            local_refresh_seen: 0,
            local_bg_tx,
            local_bg_rx,
            remote_input: String::new(),
            remote_synced_dir: String::new(),
            remote_load_more_offset: None,
            remote_history: NavHistory::default(),
            remote_selected: HashSet::new(),
            remote_anchor: None,
            active_pane: PaneSide::Local,
            modal: None,
            conflict_save_as: String::new(),
            conflict_job_seen: None,
            conflict_apply_all: false,
            local_status: String::new(),
            local_status_until: None,
            initialized: false,
        }
    }
}

impl FilesView {
    fn set_local_status(&mut self, msg: impl Into<String>) {
        self.local_status = msg.into();
        self.local_status_until = Some(Instant::now() + Duration::from_secs(4));
    }

    fn reload_local(&mut self, ctx: &egui::Context, append: bool) {
        let offset = if append { self.local_entries.len() } else { 0 };
        self.local_seq = self.local_seq.wrapping_add(1);
        let seq = self.local_seq;
        self.local_loading = true;
        if !append {
            self.local_load_more_offset = None;
        }
        let dir = self.pending_local.as_ref().unwrap_or(&self.local_dir).clone();
        let cache = self.directory_cache.clone();
        let sort = self.prefs.local_sort;
        let tx = self.local_bg_tx.clone();
        let repaint = ctx.clone();
        std::thread::spawn(move || {
            let result = cache.list(&dir, sort, offset, DEFAULT_PAGE_SIZE)
                .map_err(|e| e.to_string());
            let _ = tx.send(LocalBgEvent::Listed {
                seq,
                append,
                result,
            });
            repaint.request_repaint();
        });
    }

    fn navigate_local(&mut self, ctx: &egui::Context, next: String, record_history: bool) {
        if record_history {
            self.local_history.visit(&self.local_dir, &next);
        }
        self.pending_local = Some(next.clone());
        self.local_selected.clear();
        self.local_anchor = None;
        self.local_input = next;
        self.reload_local(ctx, false);
    }

    fn navigate_remote(
        &mut self,
        cmd_tx: &Option<tokio::sync::mpsc::UnboundedSender<FileCmd>>,
        next: String,
        record_history: bool,
    ) {
        if record_history {
            self.remote_history.visit(&self.remote_synced_dir, &next);
        }
        self.remote_input.clone_from(&self.remote_synced_dir);
        self.remote_load_more_offset = None;
        self.remote_selected.clear();
        self.remote_anchor = None;
        if let Some(tx) = cmd_tx {
            let _ = tx.send(FileCmd::ListPage {
                dir: next,
                sort: self.prefs.remote_sort,
                offset: 0,
                limit: DEFAULT_PAGE_SIZE,
                mode: PageMode::Navigate,
            });
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, session: &Arc<Mutex<FileSessionState>>) {
        if let Some(until) = self.local_status_until {
            let now = Instant::now();
            if now >= until {
                self.local_status.clear();
                self.local_status_until = None;
            } else {
                ui.ctx().request_repaint_after(until - now);
            }
        }

        while let Ok(ev) = self.local_bg_rx.try_recv() {
            match ev {
                LocalBgEvent::RootsLoaded(roots, locations) => {
                    let initial = files::initial_browse_directory(
                        &files::local_home(),
                        files::local_platform(),
                        &roots,
                    );
                    self.local_locations = locations;
                    if !initial.is_empty()
                        && initial != self.local_dir
                        && self.local_history.back.is_empty()
                        && self.local_error.is_some()
                    {
                        self.navigate_local(ui.ctx(), initial, false);
                    }
                }
                LocalBgEvent::Listed {
                    seq,
                    append,
                    result,
                } => {
                    if seq != self.local_seq {
                        continue;
                    }
                    self.local_loading = false;
                    self.local_load_more_offset = None;
                    match result {
                        Ok(page) => {
                            self.local_error = None;
                            self.local_total = page.total;
                            self.local_has_more = page.has_more;
                            if append {
                                Arc::make_mut(&mut self.local_entries).extend(page.entries);
                            } else {
                                self.pending_local = None;
                                self.local_dir = page.dir;
                                self.local_input = self.local_dir.clone();
                                self.local_entries = Arc::new(page.entries);
                                self.local_selected.clear();
                                self.local_anchor = None;
                            }
                        }
                        Err(e) => {
                            self.pending_local = None;
                            self.local_input = self.local_dir.clone();
                            self.local_error = Some(e);
                        }
                    }
                }
                LocalBgEvent::Deleted { ok, err } => {
                    self.reload_local(ui.ctx(), false);
                    self.set_local_status(match err {
                        None => format!("已删除本机 {ok} 项"),
                        Some(e) => format!("已删除 {ok} 项，部分失败：{e}"),
                    });
                }
            }
        }

        if !self.initialized {
            self.initialized = true;
            let tx = self.local_bg_tx.clone();
            let repaint = ui.ctx().clone();
            std::thread::spawn(move || {
                let roots = files::local_roots();
                let locations = files::local_locations(&files::local_home(), &roots);
                let _ = tx.send(LocalBgEvent::RootsLoaded(roots, locations));
                repaint.request_repaint();
            });
            self.reload_local(ui.ctx(), false);
        }

        let dropped: Vec<PathBuf> = ui.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });

        let (
            ready,
            incompatible,
            disconnected,
            remote_platform,
            remote_home,
            remote_locations,
            remote_dir,
            remote_entries,
            remote_total,
            remote_has_more,
            remote_loading,
            remote_error,
            transfers,
            status_msg,
            cmd_tx,
            local_refresh_nonce,
        ) = {
            let st = session.lock().unwrap();
            (
                st.ready,
                st.incompatible.clone(),
                st.disconnected.clone(),
                st.remote_platform.clone(),
                st.remote_home.clone(),
                st.remote_locations.clone(),
                st.remote_dir.clone(),
                st.remote_entries.clone(),
                st.remote_total,
                st.remote_has_more,
                st.remote_loading,
                st.remote_error.clone(),
                st.transfers.clone(),
                st.status.clone(),
                st.cmd_tx.clone(),
                st.local_refresh_nonce,
            )
        };

        if local_refresh_nonce != self.local_refresh_seen {
            self.local_refresh_seen = local_refresh_nonce;
            self.reload_local(ui.ctx(), false);
        }

        if !remote_dir.is_empty() && remote_dir != self.remote_synced_dir {
            self.remote_selected.clear();
            self.remote_anchor = None;
            self.remote_synced_dir = remote_dir.clone();
            self.remote_input = remote_dir.clone();
            self.remote_load_more_offset = None;
        }
        if !remote_loading
            && (remote_error.is_some() || !remote_has_more
                || self
                    .remote_load_more_offset
                    .is_some_and(|off| off != remote_entries.len()))
        {
            self.remote_load_more_offset = None;
        }

        if !dropped.is_empty() && ready && !remote_loading && !remote_dir.is_empty() {
            if let Some(tx) = &cmd_tx {
                let _ = tx.send(FileCmd::EnqueueUpload {
                    local_paths: dropped,
                    remote_dir: remote_dir.clone(),
                    conflict: ConflictMode::Ask,
                });
            }
        }

        // Top header bar
        ui.horizontal_wrapped(|ui| {
            ui.heading("文件管理");
            ui.separator();
            let can_upload = ready && !remote_loading && !self.local_loading && !self.local_selected.is_empty() && !remote_dir.is_empty();
            let can_download =
                ready && !remote_loading && !self.local_loading && !self.remote_selected.is_empty() && !self.local_dir.is_empty();
            if ui
                .add_enabled(can_upload, egui::Button::new("上传 →"))
                .clicked()
            {
                self.enqueue_selected_upload(&cmd_tx, &remote_dir);
            }
            if ui
                .add_enabled(can_download, egui::Button::new("← 下载"))
                .clicked()
            {
                self.enqueue_selected_download(
                    &cmd_tx,
                    &remote_dir,
                    &remote_platform,
                    &remote_entries,
                );
            }
            ui.separator();
            egui::containers::menu::MenuButton::new("列显示")
                .config(egui::containers::menu::MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside))
                .ui(ui, |ui| {
                let mut changed = false;
                changed |= ui
                    .checkbox(&mut self.prefs.show_extension, "显示扩展名")
                    .changed();
                changed |= ui
                    .checkbox(&mut self.prefs.show_created, "显示创建时间")
                    .changed();
                ui.separator();
                if ui.button("重置列宽").clicked() {
                    self.prefs.col_widths = FileUiPrefs::default().col_widths;
                    changed = true;
                }
                if changed {
                    self.prefs.save();
                }
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if !self.local_status.is_empty() {
                    ui.weak(&self.local_status);
                    ui.separator();
                }
                if !status_msg.is_empty() {
                    ui.weak(&status_msg);
                }
            });
        });

        if let Some(msg) = &incompatible {
            theme::error_banner(ui, msg);
            ui.add_space(4.0);
        } else if let Some(msg) = &disconnected {
            theme::warn_banner(ui, msg);
            ui.add_space(4.0);
        } else if !ready {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("正在连接远端文件服务并等待对方确认…");
            });
        }

        ui.separator();

        let preparing = session.lock().unwrap().preparing.clone();
        if let Some(prep) = preparing {
            ui.horizontal(|ui| {
                ui.spinner();
                let count = prep.scanned.load(std::sync::atomic::Ordering::Relaxed);
                ui.label(format!("正在准备{}…", prep.label));
                if count > 0 { ui.weak(format!("已扫描 {count} 项")); }
                if ui.small_button("取消").clicked() {
                    let st = session.lock().unwrap();
                    if st.preparing.as_ref().is_some_and(|p| Arc::ptr_eq(&p.scanned, &prep.scanned)) {
                        prep.cancel.send_replace(true);
                    }
                }
            });
        }
        let total_height = ui.available_height().max(260.0);
        let queue_height = if transfers.is_empty() {
            32.0
        } else {
            (total_height * 0.28).clamp(130.0, 230.0)
        };
        let panes_height = (total_height - queue_height - 14.0).max(160.0);

        let full_width = ui.available_width().max(320.0);
        let divider_w = 8.0;
        let left_w = ((full_width - divider_w) * self.prefs.split_ratio)
            .clamp(160.0, (full_width - divider_w - 160.0).max(160.0));
        let right_w = (full_width - divider_w - left_w).max(160.0);

        ui.allocate_ui_with_layout(
            vec2(full_width, panes_height),
            egui::Layout::left_to_right(egui::Align::Min),
            |ui| {
                ui.spacing_mut().item_spacing.x = 0.0;

                ui.allocate_ui(vec2(left_w, panes_height), |ui| {
                    self.show_local_pane(ui, &cmd_tx, &remote_dir, ready && !remote_loading);
                });

                let (sep_rect, sep_resp) =
                    ui.allocate_exact_size(vec2(divider_w, panes_height), Sense::drag());
                if sep_resp.hovered() || sep_resp.dragged() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                }
                if sep_resp.dragged() {
                    let delta = sep_resp.drag_delta().x / full_width;
                    self.prefs.split_ratio = (self.prefs.split_ratio + delta).clamp(0.25, 0.75);
                }
                if sep_resp.drag_stopped() {
                    self.prefs.save();
                }
                let sep_color = if sep_resp.hovered() || sep_resp.dragged() {
                    Color32::from_rgb(14, 100, 201)
                } else {
                    Color32::from_rgb(218, 224, 232)
                };
                ui.painter().line_segment(
                    [
                        Pos2::new(sep_rect.center().x, sep_rect.top() + 4.0),
                        Pos2::new(sep_rect.center().x, sep_rect.bottom() - 4.0),
                    ],
                    stroke(
                        if sep_resp.hovered() || sep_resp.dragged() {
                            2.0
                        } else {
                            1.0
                        },
                        sep_color,
                    ),
                );

                ui.allocate_ui(vec2(right_w, panes_height), |ui| {
                    self.show_remote_pane(
                        ui,
                        &cmd_tx,
                        ready,
                        &remote_platform,
                        &remote_home,
                        &remote_locations,
                        &remote_dir,
                        &remote_entries,
                        remote_total,
                        remote_has_more,
                        remote_loading,
                        remote_error.as_deref(),
                    );
                });
            },
        );

        ui.separator();

        ui.allocate_ui(vec2(full_width, queue_height), |ui| {
            self.show_transfer_queue(ui, session, &transfers, &cmd_tx);
        });

        if self.modal.is_some() {
            let log = session.lock().unwrap().log_context.clone();
            self.show_modals(ui.ctx(), &cmd_tx, &remote_dir, &remote_platform, log);
        }

        if self.modal.is_none() {
            if let Some(job) = transfers
                .iter()
                .find(|j| matches!(j.status, TransferStatus::AwaitingConflict { .. }))
            {
                self.show_conflict_modal(ui.ctx(), job, &cmd_tx);
            }
        }
    }

    fn show_local_pane(
        &mut self,
        ui: &mut egui::Ui,
        cmd_tx: &Option<tokio::sync::mpsc::UnboundedSender<FileCmd>>,
        remote_dir: &str,
        remote_ready: bool,
    ) {
        let local_plat = files::local_platform();
        ui.vertical(|ui| {
            ui.horizontal(|ui| {
                ui.strong(format!(
                    "本机 ({})",
                    if local_plat == "windows" {
                        "Windows"
                    } else if local_plat == "macos" {
                        "macOS"
                    } else {
                        "Unix"
                    }
                ));
                ui.weak(format!(
                    "共 {} 项{}",
                    self.local_total,
                    if self.local_selected.is_empty() {
                        String::new()
                    } else {
                        format!(" · 已选 {}", self.local_selected.len())
                    }
                ));
                if self.local_loading {
                    ui.spinner();
                }
            });

            let mut nav_target: Option<(String, bool)> = None;
            let mut do_refresh = false;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                if ui
                    .add_enabled(!self.local_history.back.is_empty(), egui::Button::new("←"))
                    .on_hover_text("后退")
                    .clicked()
                    && let Some(prev) = self.local_history.go_back(&self.local_dir)
                {
                    nav_target = Some((prev, false));
                }
                if ui
                    .add_enabled(
                        !self.local_history.forward.is_empty(),
                        egui::Button::new("→"),
                    )
                    .on_hover_text("前进")
                    .clicked()
                    && let Some(next) = self.local_history.go_forward(&self.local_dir)
                {
                    nav_target = Some((next, false));
                }
                let parent = files::path_parent_for_platform(&self.local_dir, local_plat);
                if ui
                    .add_enabled(parent.is_some(), egui::Button::new("↑"))
                    .on_hover_text("上级目录")
                    .clicked()
                    && let Some(p) = parent
                {
                    nav_target = Some((p, true));
                }
                if ui.button("⟳").on_hover_text("刷新").clicked() {
                    do_refresh = true;
                }
                let home = files::local_home();
                if home_button(ui, self.local_dir != home).clicked() {
                    nav_target = Some((home, true));
                }
                egui::ComboBox::from_id_salt("local_roots")
                    .selected_text("位置")
                    .width(58.0)
                    .show_ui(ui, |ui| {
                        if let Some(path) = location_menu(ui, local_plat, &self.local_dir, &self.local_locations) {
                            nav_target = Some((path, true));
                        }
                    });
                let edit = crate::ui::edit_menu(
                    ui,
                    egui::TextEdit::singleline(&mut self.local_input)
                        .desired_width(ui.available_width().max(60.0)),
                    false,
                );
                if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    let typed = self.local_input.trim().to_owned();
                    if !typed.is_empty() {
                        nav_target = Some((typed, true));
                    }
                }
            });

            if let Some((dir, rec)) = nav_target {
                self.navigate_local(ui.ctx(), dir, rec);
            } else if do_refresh {
                self.reload_local(ui.ctx(), false);
            }

            if let Some(err) = &self.local_error {
                ui.colored_label(Color32::from_rgb(175, 45, 45), err);
            }

            let mut sort = self.prefs.local_sort;
            let sort_changed = self.render_table_header(ui, "local_hdr", &mut sort);
            if sort_changed {
                self.prefs.local_sort = sort;
                self.prefs.save();
                self.reload_local(ui.ctx(), false);
            }

            if self.pending_local.is_some() {
                ui.spinner();
                return;
            }
            let entries = Arc::clone(&self.local_entries);
            let local_loading = self.local_loading
                || self.local_load_more_offset == Some(entries.len());
            let action = self.render_file_list(
                ui,
                PaneSide::Local,
                &self.local_dir.clone(),
                local_plat,
                &entries,
                self.local_total,
                self.local_has_more,
                local_loading,
                false,
                remote_ready && !remote_dir.is_empty(),
            );
            self.apply_pane_action(
                ui.ctx(),
                PaneSide::Local,
                action,
                cmd_tx,
                remote_dir,
                local_plat,
                &entries,
            );
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn show_remote_pane(
        &mut self,
        ui: &mut egui::Ui,
        cmd_tx: &Option<tokio::sync::mpsc::UnboundedSender<FileCmd>>,
        ready: bool,
        remote_platform: &str,
        remote_home: &str,
        remote_locations: &[files::FileLocation],
        remote_dir: &str,
        remote_entries: &[FileEntry],
        remote_total: usize,
        remote_has_more: bool,
        remote_loading: bool,
        remote_error: Option<&str>,
    ) {
        let plat = if remote_platform.is_empty() {
            "unix"
        } else {
            remote_platform
        };
        ui.vertical(|ui| {
            ui.horizontal(|ui| {
                ui.strong(format!(
                    "远端{}",
                    match remote_platform {
                        "windows" => " (Windows)",
                        "macos" => " (macOS)",
                        "unix" => " (Unix)",
                        _ => "",
                    }
                ));
                ui.weak(format!(
                    "共 {} 项{}",
                    remote_total,
                    if self.remote_selected.is_empty() {
                        String::new()
                    } else {
                        format!(" · 已选 {}", self.remote_selected.len())
                    }
                ));
                if remote_loading {
                    ui.spinner();
                }
            });

            let mut nav_target: Option<(String, bool)> = None;
            let mut do_refresh = false;
            ui.add_enabled_ui(ready && !remote_loading, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    if ui
                        .add_enabled(!self.remote_history.back.is_empty(), egui::Button::new("←"))
                        .on_hover_text("后退")
                        .clicked()
                        && let Some(prev) = self.remote_history.go_back(remote_dir)
                    {
                        nav_target = Some((prev, false));
                    }
                    if ui
                        .add_enabled(
                            !self.remote_history.forward.is_empty(),
                            egui::Button::new("→"),
                        )
                        .on_hover_text("前进")
                        .clicked()
                        && let Some(next) = self.remote_history.go_forward(remote_dir)
                    {
                        nav_target = Some((next, false));
                    }
                    let parent = files::path_parent_for_platform(remote_dir, plat);
                    if ui
                        .add_enabled(parent.is_some(), egui::Button::new("↑"))
                        .on_hover_text("上级目录")
                        .clicked()
                        && let Some(p) = parent
                    {
                        nav_target = Some((p, true));
                    }
                    if ui.button("⟳").on_hover_text("刷新").clicked() {
                        do_refresh = true;
                    }
                    if home_button(ui, !remote_home.is_empty() && remote_dir != remote_home).clicked() {
                        nav_target = Some((remote_home.to_owned(), true));
                    }
                    egui::ComboBox::from_id_salt("remote_roots")
                        .selected_text("位置")
                        .width(58.0)
                        .show_ui(ui, |ui| {
                            if let Some(path) = location_menu(ui, plat, remote_dir, remote_locations) {
                                nav_target = Some((path, true));
                            }
                        });
                    let edit = crate::ui::edit_menu(
                        ui,
                        egui::TextEdit::singleline(&mut self.remote_input)
                            .desired_width(ui.available_width().max(60.0)),
                        false,
                    );
                    if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        let typed = self.remote_input.trim().to_owned();
                        if !typed.is_empty() {
                            nav_target = Some((typed, true));
                        }
                    }
                });
            });

            if let Some((dir, rec)) = nav_target {
                self.navigate_remote(cmd_tx, dir, rec);
            } else if do_refresh && !remote_dir.is_empty() {
                if let Some(tx) = cmd_tx {
                    let _ = tx.send(FileCmd::ListPage {
                        dir: remote_dir.to_owned(),
                        sort: self.prefs.remote_sort,
                        offset: 0,
                        limit: DEFAULT_PAGE_SIZE,
                        mode: PageMode::Refresh,
                    });
                }
            }

            if let Some(err) = remote_error {
                ui.colored_label(Color32::from_rgb(175, 45, 45), err);
            }

            if remote_loading && self.remote_load_more_offset.is_none() {
                return;
            }
            let mut sort = self.prefs.remote_sort;
            let sort_changed = self.render_table_header(ui, "remote_hdr", &mut sort);
            if sort_changed {
                self.prefs.remote_sort = sort;
                self.prefs.save();
                if ready && !remote_dir.is_empty() {
                    if let Some(tx) = cmd_tx {
                        let _ = tx.send(FileCmd::ListPage {
                            dir: remote_dir.to_owned(),
                            sort,
                            offset: 0,
                            limit: DEFAULT_PAGE_SIZE,
                            mode: PageMode::Refresh,
                        });
                    }
                }
            }

            let remote_load_busy = remote_loading
                || self.remote_load_more_offset == Some(remote_entries.len());
            let action = self.render_file_list(
                ui,
                PaneSide::Remote,
                remote_dir,
                plat,
                remote_entries,
                remote_total,
                remote_has_more,
                remote_load_busy,
                remote_error.is_some(),
                ready && !self.local_loading && !self.local_dir.is_empty(),
            );
            self.apply_pane_action(
                ui.ctx(),
                PaneSide::Remote,
                action,
                cmd_tx,
                remote_dir,
                plat,
                remote_entries,
            );
        });
    }

    fn visible_columns(&self, avail_width: f32) -> Vec<(SortColumn, usize, f32)> {
        let mut active: Vec<(SortColumn, usize)> = vec![
            (SortColumn::Name, 0),
            (SortColumn::Size, 1),
            (SortColumn::Kind, 2),
            (SortColumn::Modified, 3),
        ];
        if self.prefs.show_extension {
            active.push((SortColumn::Extension, 4));
        }
        if self.prefs.show_created {
            active.push((SortColumn::Created, 5));
        }

        let min_name = 150.0_f32.min(avail_width);
        let mut widths: Vec<(SortColumn, usize, f32)> = active
            .iter()
            .map(|&(col, idx)| (col, idx, self.prefs.col_widths[idx]))
            .collect();

        while widths.len() > 1 {
            let other_min: f32 = widths[1..].iter().map(|(_, _, w)| w.min(54.0)).sum();
            if avail_width - other_min >= min_name {
                break;
            }
            widths.pop();
        }

        let others_sum: f32 = widths[1..].iter().map(|(_, _, w)| *w).sum();
        let remaining_for_name = avail_width - others_sum;
        if remaining_for_name >= min_name {
            widths[0].2 = remaining_for_name.max(self.prefs.col_widths[0]);
            if widths[0].2 + others_sum > avail_width {
                widths[0].2 = remaining_for_name;
            }
        } else {
            widths[0].2 = min_name;
            let budget = (avail_width - min_name).max(0.0);
            if others_sum > 0.0 {
                let scale = budget / others_sum;
                for item in &mut widths[1..] {
                    item.2 = (item.2 * scale).max(40.0);
                }
            }
        }
        widths
    }

    fn render_table_header(
        &mut self,
        ui: &mut egui::Ui,
        id_salt: &str,
        sort: &mut SortSpec,
    ) -> bool {
        let mut sort_changed = false;
        let avail = ui.available_width().max(120.0);
        let cols = self.visible_columns(avail);
        let row_h = 26.0;
        let (rect, _) = ui.allocate_exact_size(vec2(avail, row_h), Sense::hover());
        let painter = ui.painter();
        painter.rect_filled(rect, 3.0, Color32::from_rgb(240, 244, 249));
        painter.line_segment(
            [rect.left_bottom(), rect.right_bottom()],
            stroke(1.0, Color32::from_rgb(214, 222, 232)),
        );

        let mut x = rect.left();
        let mut width_changed = false;
        for (i, &(col, pref_idx, w)) in cols.iter().enumerate() {
            let cell = Rect::from_min_size(Pos2::new(x, rect.top()), vec2(w, row_h));
            let resp = ui.interact(
                cell.shrink2(vec2(3.0, 0.0)),
                ui.id().with((id_salt, i)),
                Sense::click(),
            );
            if resp.hovered() {
                painter.rect_filled(cell, 2.0, Color32::from_rgb(227, 235, 245));
            }
            if resp.clicked() {
                sort.toggle(col);
                sort_changed = true;
            }
            resp.context_menu(|ui| {
                let mut changed = false;
                changed |= ui
                    .checkbox(&mut self.prefs.show_extension, "显示扩展名")
                    .changed();
                changed |= ui
                    .checkbox(&mut self.prefs.show_created, "显示创建时间")
                    .changed();
                if ui.button("重置列宽").clicked() {
                    self.prefs.col_widths = FileUiPrefs::default().col_widths;
                    changed = true;
                    ui.close();
                }
                if changed {
                    self.prefs.save();
                }
            });

            let title = match col {
                SortColumn::Name => "名称",
                SortColumn::Size => "大小",
                SortColumn::Kind => "类型",
                SortColumn::Modified => "修改时间",
                SortColumn::Extension => "扩展名",
                SortColumn::Created => "创建时间",
            };
            let arrow = if sort.column == col {
                if sort.ascending { " ▲" } else { " ▼" }
            } else {
                ""
            };
            let label = format!("{title}{arrow}");
            painter.with_clip_rect(cell.shrink2(vec2(5.0, 0.0))).text(
                Pos2::new(cell.left() + 6.0, cell.center().y),
                egui::Align2::LEFT_CENTER,
                label,
                egui::FontId::proportional(12.5),
                Color32::from_rgb(38, 52, 70),
            );

            if i + 1 < cols.len() {
                let handle = Rect::from_center_size(
                    Pos2::new(cell.right(), cell.center().y),
                    vec2(8.0, row_h),
                );
                let hresp = ui.interact(handle, ui.id().with((id_salt, "resize", i)), Sense::drag());
                if hresp.hovered() || hresp.dragged() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                }
                if hresp.dragged() {
                    let dx = hresp.drag_delta().x;
                    self.prefs.col_widths[pref_idx] =
                        (self.prefs.col_widths[pref_idx] + dx).clamp(48.0, 560.0);
                    let next_pref_idx = cols[i + 1].1;
                    if next_pref_idx != 0 {
                        self.prefs.col_widths[next_pref_idx] =
                            (self.prefs.col_widths[next_pref_idx] - dx).clamp(48.0, 560.0);
                    }
                }
                if hresp.drag_stopped() {
                    width_changed = true;
                }
                painter.line_segment(
                    [
                        Pos2::new(cell.right(), rect.top() + 4.0),
                        Pos2::new(cell.right(), rect.bottom() - 4.0),
                    ],
                    stroke(
                        1.0,
                        if hresp.hovered() || hresp.dragged() {
                            Color32::from_rgb(14, 100, 201)
                        } else {
                            Color32::from_rgb(208, 217, 228)
                        },
                    ),
                );
            }
            x += w;
        }
        if width_changed {
            self.prefs.save();
        }
        sort_changed
    }

    #[allow(clippy::too_many_arguments)]
    fn render_file_list(
        &mut self,
        ui: &mut egui::Ui,
        side: PaneSide,
        current_dir: &str,
        platform: &str,
        entries: &[FileEntry],
        total: usize,
        has_more: bool,
        loading: bool,
        retry: bool,
        can_transfer: bool,
    ) -> Option<PaneAction> {
        let mut action = None;
        let avail_w = ui.available_width().max(120.0);
        let cols = self.visible_columns(avail_w);
        let row_h = 24.0;
        let footer_h = if has_more { 30.0 } else { 0.0 };
        let list_h = (ui.available_height() - footer_h).max(60.0);

        if self.active_pane == side
            && self.modal.is_none()
            && !ui.ctx().wants_keyboard_input()
        {
            if ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::A)) {
                let sel = match side {
                    PaneSide::Local => &mut self.local_selected,
                    PaneSide::Remote => &mut self.remote_selected,
                };
                sel.clear();
                for e in entries {
                    sel.insert(e.name.clone());
                }
            } else if ui.input(|i| i.key_pressed(egui::Key::F5)) {
                action = Some(PaneAction::Refresh);
            } else if ui.input(|i| i.key_pressed(egui::Key::Backspace)) {
                if let Some(parent) = files::path_parent_for_platform(current_dir, platform) {
                    action = Some(PaneAction::EnterDir(parent));
                }
            } else if ui.input(|i| i.key_pressed(egui::Key::Delete)) {
                let has_sel = match side {
                    PaneSide::Local => !self.local_selected.is_empty(),
                    PaneSide::Remote => !self.remote_selected.is_empty(),
                };
                if has_sel {
                    action = Some(PaneAction::OpenDelete);
                }
            } else if ui.input(|i| i.key_pressed(egui::Key::F2)) {
                let single = match side {
                    PaneSide::Local if self.local_selected.len() == 1 => {
                        self.local_selected.iter().next().cloned()
                    }
                    PaneSide::Remote if self.remote_selected.len() == 1 => {
                        self.remote_selected.iter().next().cloned()
                    }
                    _ => None,
                };
                if let Some(name) = single {
                    action = Some(PaneAction::OpenRename(name));
                }
            } else if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                let single = match side {
                    PaneSide::Local if self.local_selected.len() == 1 => {
                        self.local_selected.iter().next().cloned()
                    }
                    PaneSide::Remote if self.remote_selected.len() == 1 => {
                        self.remote_selected.iter().next().cloned()
                    }
                    _ => None,
                };
                if let Some(name) = single
                    && entries.iter().any(|e| e.is_dir && e.name == name)
                {
                    action = Some(PaneAction::EnterDir(files::path_join_for_platform(
                        current_dir,
                        &name,
                        platform,
                    )));
                }
            }
        }

        let scroll = egui::ScrollArea::vertical()
            .id_salt(("file_rows", side as u8))
            .auto_shrink([false, false])
            .max_height(list_h)
            .show_rows(ui, row_h, entries.len(), |ui, row_range| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for idx in row_range {
                    let entry = &entries[idx];
                    let is_selected = match side {
                        PaneSide::Local => self.local_selected.contains(&entry.name),
                        PaneSide::Remote => self.remote_selected.contains(&entry.name),
                    };
                    let (rect, resp) =
                        ui.allocate_exact_size(vec2(avail_w, row_h), Sense::click());
                    let painter = ui.painter();

                    if is_selected {
                        painter.rect_filled(rect, 2.0, Color32::from_rgb(207, 230, 255));
                    } else if resp.hovered() {
                        painter.rect_filled(rect, 2.0, Color32::from_rgb(241, 246, 252));
                    } else if idx % 2 == 1 {
                        painter.rect_filled(rect, 0.0, Color32::from_rgb(250, 251, 253));
                    }

                    let mut x = rect.left();
                    for &(col, _, w) in &cols {
                        let cell = Rect::from_min_size(Pos2::new(x, rect.top()), vec2(w, row_h));
                        let clipped = painter.with_clip_rect(cell.shrink2(vec2(4.0, 0.0)));
                        match col {
                            SortColumn::Name => {
                                let icon_rect = Rect::from_min_size(
                                    Pos2::new(cell.left() + 4.0, cell.center().y - 8.0),
                                    vec2(16.0, 16.0),
                                );
                                paint_file_icon(
                                    painter,
                                    icon_rect,
                                    entry.category(),
                                    entry.is_symlink,
                                );
                                clipped.text(
                                    Pos2::new(cell.left() + 25.0, cell.center().y),
                                    egui::Align2::LEFT_CENTER,
                                    &entry.name,
                                    egui::FontId::proportional(13.0),
                                    Color32::from_rgb(28, 39, 54),
                                );
                            }
                            SortColumn::Size => {
                                let txt = files::format_size(entry.size);
                                clipped.text(
                                    Pos2::new(cell.right() - 6.0, cell.center().y),
                                    egui::Align2::RIGHT_CENTER,
                                    txt,
                                    egui::FontId::proportional(12.5),
                                    Color32::from_rgb(76, 90, 108),
                                );
                            }
                            SortColumn::Kind => {
                                let label = if entry.is_symlink {
                                    format!("{} (链接)", entry.type_label())
                                } else {
                                    entry.type_label().to_owned()
                                };
                                clipped.text(
                                    Pos2::new(cell.left() + 4.0, cell.center().y),
                                    egui::Align2::LEFT_CENTER,
                                    label,
                                    egui::FontId::proportional(12.5),
                                    Color32::from_rgb(76, 90, 108),
                                );
                            }
                            SortColumn::Modified => {
                                clipped.text(
                                    Pos2::new(cell.left() + 4.0, cell.center().y),
                                    egui::Align2::LEFT_CENTER,
                                    files::format_time(entry.modified),
                                    egui::FontId::proportional(12.0),
                                    Color32::from_rgb(76, 90, 108),
                                );
                            }
                            SortColumn::Extension => {
                                let ext = entry.extension();
                                clipped.text(
                                    Pos2::new(cell.left() + 4.0, cell.center().y),
                                    egui::Align2::LEFT_CENTER,
                                    if ext.is_empty() { "—" } else { ext },
                                    egui::FontId::proportional(12.5),
                                    Color32::from_rgb(76, 90, 108),
                                );
                            }
                            SortColumn::Created => {
                                clipped.text(
                                    Pos2::new(cell.left() + 4.0, cell.center().y),
                                    egui::Align2::LEFT_CENTER,
                                    files::format_time(entry.created),
                                    egui::FontId::proportional(12.0),
                                    Color32::from_rgb(76, 90, 108),
                                );
                            }
                        }
                        x += w;
                    }

                    if resp.clicked() {
                        self.active_pane = side;
                        let mods = ui.input(|i| i.modifiers);
                        let (sel, anchor) = match side {
                            PaneSide::Local => (&mut self.local_selected, &mut self.local_anchor),
                            PaneSide::Remote => {
                                (&mut self.remote_selected, &mut self.remote_anchor)
                            }
                        };
                        if mods.shift {
                            let start = anchor.unwrap_or(idx);
                            let (lo, hi) = if start <= idx {
                                (start, idx)
                            } else {
                                (idx, start)
                            };
                            if !mods.command {
                                sel.clear();
                            }
                            for e in &entries[lo..=hi] {
                                sel.insert(e.name.clone());
                            }
                        } else if mods.command {
                            if !sel.remove(&entry.name) {
                                sel.insert(entry.name.clone());
                            }
                            *anchor = Some(idx);
                        } else {
                            sel.clear();
                            sel.insert(entry.name.clone());
                            *anchor = Some(idx);
                        }
                    }

                    if resp.secondary_clicked() {
                        self.active_pane = side;
                        let (sel, anchor) = match side {
                            PaneSide::Local => (&mut self.local_selected, &mut self.local_anchor),
                            PaneSide::Remote => {
                                (&mut self.remote_selected, &mut self.remote_anchor)
                            }
                        };
                        if !sel.contains(&entry.name) {
                            sel.clear();
                            sel.insert(entry.name.clone());
                            *anchor = Some(idx);
                        }
                    }

                    if resp.double_clicked() && entry.is_dir {
                        action = Some(PaneAction::EnterDir(files::path_join_for_platform(
                            current_dir,
                            &entry.name,
                            platform,
                        )));
                    }

                    resp.context_menu(|ui| {
                        let sel_count = match side {
                            PaneSide::Local => self.local_selected.len(),
                            PaneSide::Remote => self.remote_selected.len(),
                        };
                        if sel_count == 1 && entry.is_dir && ui.button("进入目录").clicked() {
                            action = Some(PaneAction::EnterDir(files::path_join_for_platform(
                                current_dir,
                                &entry.name,
                                platform,
                            )));
                            ui.close();
                        }
                        let xfer_label = match side {
                            PaneSide::Local => format!("上传到远端 ({sel_count} 项) →"),
                            PaneSide::Remote => format!("← 下载到本机 ({sel_count} 项)"),
                        };
                        if ui
                            .add_enabled(
                                can_transfer && sel_count > 0,
                                egui::Button::new(xfer_label),
                            )
                            .clicked()
                        {
                            action = Some(PaneAction::TransferSelected);
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("新建文件夹…").clicked() {
                            action = Some(PaneAction::OpenMkdir);
                            ui.close();
                        }
                        if ui
                            .add_enabled(sel_count == 1, egui::Button::new("重命名…"))
                            .clicked()
                        {
                            action = Some(PaneAction::OpenRename(entry.name.clone()));
                            ui.close();
                        }
                        if ui
                            .add_enabled(
                                sel_count > 0,
                                egui::Button::new(format!("删除 ({sel_count} 项)…")),
                            )
                            .clicked()
                        {
                            action = Some(PaneAction::OpenDelete);
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("复制路径").clicked() {
                            action = Some(PaneAction::CopyPaths);
                            ui.close();
                        }
                        if ui.button("刷新").clicked() {
                            action = Some(PaneAction::Refresh);
                            ui.close();
                        }
                    });
                }

                let rem = (list_h - entries.len() as f32 * row_h).max(24.0);
                let (_, empty_resp) = ui.allocate_exact_size(vec2(avail_w, rem), Sense::click());
                if empty_resp.clicked() {
                    self.active_pane = side;
                    match side {
                        PaneSide::Local => self.local_selected.clear(),
                        PaneSide::Remote => self.remote_selected.clear(),
                    }
                }
                empty_resp.context_menu(|ui| {
                    if ui.button("新建文件夹…").clicked() {
                        action = Some(PaneAction::OpenMkdir);
                        ui.close();
                    }
                    if ui.button("复制当前目录路径").clicked() {
                        action = Some(PaneAction::CopyCurrentDir);
                        ui.close();
                    }
                    if ui.button("刷新").clicked() {
                        action = Some(PaneAction::Refresh);
                        ui.close();
                    }
                });
            });

        let near_bottom = has_more
            && !retry && !loading
            && scroll.content_size.y > 0.0
            && (scroll.state.offset.y + scroll.inner_rect.height()) >= (scroll.content_size.y - 40.0);
        if has_more {
            ui.horizontal(|ui| {
                ui.weak(format!("已加载 {} / {} 项", entries.len(), total));
                if (ui.add_enabled(!loading, egui::Button::new(if retry { "重试加载" } else { "加载更多" })).clicked() || near_bottom)
                    && action.is_none()
                {
                    action = Some(PaneAction::LoadMore);
                }
            });
        }
        action
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_pane_action(
        &mut self,
        ctx: &egui::Context,
        side: PaneSide,
        action: Option<PaneAction>,
        cmd_tx: &Option<tokio::sync::mpsc::UnboundedSender<FileCmd>>,
        remote_dir: &str,
        platform: &str,
        entries: &[FileEntry],
    ) {
        let Some(action) = action else {
            return;
        };
        match action {
            PaneAction::EnterDir(dir) => match side {
                PaneSide::Local => self.navigate_local(ctx, dir, true),
                PaneSide::Remote => self.navigate_remote(cmd_tx, dir, true),
            },
            PaneAction::Refresh => match side {
                PaneSide::Local => self.reload_local(ctx, false),
                PaneSide::Remote => {
                    if let Some(tx) = cmd_tx
                        && !remote_dir.is_empty()
                    {
                        self.remote_load_more_offset = None;
                        let _ = tx.send(FileCmd::ListPage {
                            dir: remote_dir.to_owned(),
                            sort: self.prefs.remote_sort,
                            offset: 0,
                            limit: DEFAULT_PAGE_SIZE,
                            mode: PageMode::Refresh,
                        });
                    }
                }
            },
            PaneAction::LoadMore => match side {
                PaneSide::Local => {
                    if self.local_load_more_offset != Some(entries.len()) {
                        self.local_load_more_offset = Some(entries.len());
                        self.reload_local(ctx, true);
                    }
                }
                PaneSide::Remote => {
                    if let Some(tx) = cmd_tx
                        && !remote_dir.is_empty()
                        && self.remote_load_more_offset != Some(entries.len())
                    {
                        self.remote_load_more_offset = Some(entries.len());
                        let _ = tx.send(FileCmd::ListPage {
                            dir: remote_dir.to_owned(),
                            sort: self.prefs.remote_sort,
                            offset: entries.len(),
                            limit: DEFAULT_PAGE_SIZE,
                            mode: PageMode::Append,
                        });
                    }
                }
            },
            PaneAction::TransferSelected => match side {
                PaneSide::Local => self.enqueue_selected_upload(cmd_tx, remote_dir),
                PaneSide::Remote => {
                    self.enqueue_selected_download(cmd_tx, remote_dir, platform, entries)
                }
            },
            PaneAction::OpenMkdir => {
                self.modal = Some(ModalDialog::Mkdir {
                    side,
                    name: String::new(),
                    error: None,
                });
            }
            PaneAction::OpenRename(old_name) => {
                self.modal = Some(ModalDialog::Rename {
                    side,
                    new_name: old_name.clone(),
                    old_name,
                    error: None,
                });
            }
            PaneAction::OpenDelete => {
                let names: Vec<String> = match side {
                    PaneSide::Local => entries
                        .iter()
                        .filter(|e| self.local_selected.contains(&e.name))
                        .map(|e| e.name.clone())
                        .collect(),
                    PaneSide::Remote => entries
                        .iter()
                        .filter(|e| self.remote_selected.contains(&e.name))
                        .map(|e| e.name.clone())
                        .collect(),
                };
                if !names.is_empty() {
                    let directory = match side {
                        PaneSide::Local => self.local_dir.clone(),
                        PaneSide::Remote => remote_dir.to_owned(),
                    };
                    self.modal = Some(ModalDialog::ConfirmDelete { side, names, directory });
                }
            }
            PaneAction::CopyPaths => {
                let (dir, sel) = match side {
                    PaneSide::Local => (self.local_dir.as_str(), &self.local_selected),
                    PaneSide::Remote => (remote_dir, &self.remote_selected),
                };
                let joined: Vec<String> = entries
                    .iter()
                    .filter(|e| sel.contains(&e.name))
                    .map(|e| files::path_join_for_platform(dir, &e.name, platform))
                    .collect();
                if !joined.is_empty() {
                    ctx.copy_text(joined.join("\n"));
                    self.set_local_status(format!("已复制 {} 条路径", joined.len()));
                }
            }
            PaneAction::CopyCurrentDir => {
                let dir = match side {
                    PaneSide::Local => self.local_dir.as_str(),
                    PaneSide::Remote => remote_dir,
                };
                ctx.copy_text(dir.to_owned());
                self.set_local_status("已复制目录路径");
            }
        }
    }

    fn enqueue_selected_upload(
        &mut self,
        cmd_tx: &Option<tokio::sync::mpsc::UnboundedSender<FileCmd>>,
        remote_dir: &str,
    ) {
        let Some(tx) = cmd_tx else { return };
        if self.local_loading { return; }
        let local_paths: Vec<PathBuf> = self
            .local_entries
            .iter()
            .filter(|e| self.local_selected.contains(&e.name))
            .map(|e| Path::new(&self.local_dir).join(&e.name))
            .collect();
        if !local_paths.is_empty() {
            let _ = tx.send(FileCmd::EnqueueUpload {
                local_paths,
                remote_dir: remote_dir.to_owned(),
                conflict: ConflictMode::Ask,
            });
        }
    }

    fn enqueue_selected_download(
        &mut self,
        cmd_tx: &Option<tokio::sync::mpsc::UnboundedSender<FileCmd>>,
        remote_dir: &str,
        remote_platform: &str,
        remote_entries: &[FileEntry],
    ) {
        let Some(tx) = cmd_tx else { return };
        if self.local_loading { return; }
        let remote_items: Vec<(String, bool, Option<u64>)> = remote_entries
            .iter()
            .filter(|e| self.remote_selected.contains(&e.name))
            .map(|e| {
                (
                    files::path_join_for_platform(remote_dir, &e.name, remote_platform),
                    e.is_dir,
                    e.size,
                )
            })
            .collect();
        if !remote_items.is_empty() {
            let _ = tx.send(FileCmd::EnqueueDownload {
                remote_items,
                local_dir: PathBuf::from(&self.local_dir),
                conflict: ConflictMode::Ask,
            });
        }
    }

    fn show_transfer_queue(
        &mut self,
        ui: &mut egui::Ui,
        session: &Mutex<FileSessionState>,
        transfers: &[files::TransferItem],
        cmd_tx: &Option<tokio::sync::mpsc::UnboundedSender<FileCmd>>,
    ) {
        let active = transfers
            .iter()
            .filter(|j| {
                matches!(
                    j.status,
                    TransferStatus::Running | TransferStatus::Verifying | TransferStatus::Saving | TransferStatus::AwaitingConflict { .. }
                )
            })
            .count();
        let queued = transfers
            .iter()
            .filter(|j| matches!(j.status, TransferStatus::Queued))
            .count();
        let done = transfers
            .iter()
            .filter(|j| {
                matches!(
                    j.status,
                    TransferStatus::Completed { .. } | TransferStatus::Skipped
                )
            })
            .count();
        let failed = transfers
            .iter()
            .filter(|j| matches!(j.status, TransferStatus::Failed(_) | TransferStatus::Cancelled))
            .count();

        if transfers.is_empty() {
            ui.horizontal(|ui| {
                ui.strong("传输队列");
                ui.weak("暂无任务 · 拖入文件或右键上传/下载");
            });
            return;
        }

        ui.horizontal(|ui| {
            ui.strong("传输队列");
            ui.weak(format!(
                "进行中 {active} · 等待 {queued} · 完成 {done} · 失败/取消 {failed}"
            ));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled(done > 0, egui::Button::new("清除已完成"))
                    .clicked()
                    && let Some(tx) = cmd_tx
                {
                    let _ = tx.send(FileCmd::ClearFinished);
                }
            });
        });

        egui::ScrollArea::vertical()
            .id_salt("transfer_queue")
            .auto_shrink([false, false])
            .show_rows(ui, 26., transfers.len(), |ui, range| {
                for index in range {
                    let job = &transfers[transfers.len() - 1 - index];
                    ui.horizontal(|ui| {
                        ui.set_min_height(26.);
                        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                        let dir_tag = match job.direction {
                            TransferDirection::Upload => "↑ 上传",
                            TransferDirection::Download => "↓ 下载",
                        };
                        ui.label(RichText::new(dir_tag).strong().color(
                            if job.direction == TransferDirection::Upload {
                                Color32::from_rgb(14, 100, 201)
                            } else {
                                Color32::from_rgb(13, 126, 87)
                            },
                        ));
                        let width = (ui.available_width() * 0.3).max(60.);
                        ui.add_sized([width, 22.], egui::Label::new(&job.display_name).truncate())
                            .on_hover_text(&job.display_name);

                        let bar_w = 130.0;
                        ui.add(
                            egui::ProgressBar::new(job.progress())
                                .desired_width(bar_w)
                                .text(format!("{:.0}%", job.progress() * 100.0)),
                        );

                        match &job.status {
                            TransferStatus::Verifying => { ui.weak("校验中…"); }
                            TransferStatus::Saving => { ui.weak("正在保存…"); }
                            TransferStatus::Queued => {
                                ui.weak("等待中…");
                            }
                            TransferStatus::Running => {
                                ui.label(format!(
                                    "{} / {} · {}",
                                    files::format_size(Some(job.done_bytes)),
                                    files::format_size(Some(job.total_bytes)),
                                    files::format_speed(job.speed_bps)
                                ));
                            }
                            TransferStatus::AwaitingConflict { .. } => {
                                ui.colored_label(Color32::from_rgb(176, 106, 0), "等待处理重名…");
                            }
                            TransferStatus::Completed { .. } => {
                                ui.colored_label(Color32::from_rgb(13, 126, 87), "已完成");
                            }
                            TransferStatus::Skipped => {
                                ui.weak("已跳过");
                            }
                            TransferStatus::Cancelled => {
                                ui.weak("已取消");
                            }
                            TransferStatus::Failed(reason) => {
                                ui.colored_label(
                                    Color32::from_rgb(185, 38, 48),
                                    format!("失败：{reason}"),
                                );
                            }
                        }

                        if let Some(note) = &job.note {
                            ui.weak(format!("({note})"));
                        }

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if matches!(
                                job.status,
                                TransferStatus::Queued
                                    | TransferStatus::Running
                                    | TransferStatus::Verifying
                                    | TransferStatus::AwaitingConflict { .. }
                            ) && ui.small_button("取消").clicked() {
                                session.lock().unwrap().cancel_transfer(job.id);
                            }
                            if matches!(
                                job.status,
                                TransferStatus::Failed(_) | TransferStatus::Cancelled
                            ) && ui.small_button("重试").clicked()
                                && let Some(tx) = cmd_tx
                            {
                                let _ = tx.send(FileCmd::RetryTransfer { job_id: job.id });
                            }
                        });
                    });
                }
            });
    }

    fn show_modals(
        &mut self,
        ctx: &egui::Context,
        cmd_tx: &Option<tokio::sync::mpsc::UnboundedSender<FileCmd>>,
        remote_dir: &str,
        remote_platform: &str,
        log: Option<crate::operation_log::Context>,
    ) {
        use crate::operation_log::{record, status, Detail};
        let Some(mut modal) = self.modal.take() else {
            return;
        };
        let mut keep = true;
        match &mut modal {
            ModalDialog::Mkdir { side, name, error } => {
                let target_plat = match side {
                    PaneSide::Local => files::local_platform(),
                    PaneSide::Remote => remote_platform,
                };
                let resp = egui::Modal::new("file_mkdir_modal".into()).show(ctx, |ui| {
                    ui.set_width(360.0);
                    ui.heading(if *side == PaneSide::Local {
                        "本机新建文件夹"
                    } else {
                        "远端新建文件夹"
                    });
                    let edit = crate::ui::edit_menu(
                        ui,
                        egui::TextEdit::singleline(name)
                            .desired_width(f32::INFINITY)
                            .hint_text("输入文件夹名称"),
                        false,
                    );
                    if let Some(e) = error.as_deref() {
                        ui.colored_label(Color32::from_rgb(185, 38, 48), e);
                    }
                    let submit = ui
                        .horizontal(|ui| {
                            let ok = ui.button("创建").clicked()
                                || (edit.lost_focus()
                                    && ui.input(|i| i.key_pressed(egui::Key::Enter)));
                            if ui.button("取消").clicked() {
                                keep = false;
                            }
                            ok
                        })
                        .inner;
                    if submit {
                        let trimmed = name.trim();
                        match files::validate_leaf_name(trimmed, target_plat) {
                            Err(e) => *error = Some(e.to_string()),
                            Ok(()) => match side {
                                PaneSide::Local => {
                                    let p = Path::new(&self.local_dir).join(trimmed);
                                    let result = std::fs::create_dir(&p);
                                    record(log.as_ref(), "local_mkdir", status(result.is_ok()), Detail::default());
                                    match result {
                                        Ok(()) => {
                                            self.reload_local(ctx, false);
                                            self.set_local_status("已新建本机文件夹");
                                            keep = false;
                                        }
                                        Err(e) => *error = Some(e.to_string()),
                                    }
                                }
                                PaneSide::Remote => {
                                    if let Some(tx) = cmd_tx {
                                        let dst = files::path_join_for_platform(
                                            remote_dir,
                                            trimmed,
                                            target_plat,
                                        );
                                        let _ = tx.send(FileCmd::Mkdir {
                                            path: dst,
                                            refresh_dir: remote_dir.to_owned(),
                                            sort: self.prefs.remote_sort,
                                        });
                                    }
                                    keep = false;
                                }
                            },
                        }
                    }
                });
                if resp.should_close() {
                    keep = false;
                }
            }
            ModalDialog::Rename {
                side,
                old_name,
                new_name,
                error,
            } => {
                let target_plat = match side {
                    PaneSide::Local => files::local_platform(),
                    PaneSide::Remote => remote_platform,
                };
                let resp = egui::Modal::new("file_rename_modal".into()).show(ctx, |ui| {
                    ui.set_width(380.0);
                    ui.heading("重命名");
                    ui.weak(format!("原名称：{old_name}"));
                    let edit = crate::ui::edit_menu(
                        ui,
                        egui::TextEdit::singleline(new_name).desired_width(f32::INFINITY),
                        false,
                    );
                    if let Some(e) = error.as_deref() {
                        ui.colored_label(Color32::from_rgb(185, 38, 48), e);
                    }
                    let submit = ui
                        .horizontal(|ui| {
                            let ok = ui.button("确认重命名").clicked()
                                || (edit.lost_focus()
                                    && ui.input(|i| i.key_pressed(egui::Key::Enter)));
                            if ui.button("取消").clicked() {
                                keep = false;
                            }
                            ok
                        })
                        .inner;
                    if submit {
                        let trimmed = new_name.trim();
                        if trimmed == old_name {
                            keep = false;
                        } else if let Err(e) = files::validate_leaf_name(trimmed, target_plat) {
                            *error = Some(e.to_string());
                        } else {
                            match side {
                                PaneSide::Local => {
                                    let src = Path::new(&self.local_dir).join(&*old_name);
                                    let dst = Path::new(&self.local_dir).join(trimmed);
                                    if dst.exists() {
                                        record(log.as_ref(), "local_rename", "conflict", Detail::default());
                                        *error = Some("目标名称已存在".into());
                                    } else {
                                        let result = std::fs::rename(&src, &dst);
                                        record(log.as_ref(), "local_rename", status(result.is_ok()), Detail::default());
                                        match result {
                                            Ok(()) => {
                                                self.reload_local(ctx, false);
                                                self.set_local_status("本机重命名成功");
                                                keep = false;
                                            }
                                            Err(e) => *error = Some(e.to_string()),
                                        }
                                    }
                                }
                                PaneSide::Remote => {
                                    if let Some(tx) = cmd_tx {
                                        let src = files::path_join_for_platform(
                                            remote_dir,
                                            old_name,
                                            target_plat,
                                        );
                                        let dst = files::path_join_for_platform(
                                            remote_dir,
                                            trimmed,
                                            target_plat,
                                        );
                                        let _ = tx.send(FileCmd::Rename {
                                            src,
                                            dst,
                                            refresh_dir: remote_dir.to_owned(),
                                            sort: self.prefs.remote_sort,
                                        });
                                    }
                                    keep = false;
                                }
                            }
                        }
                    }
                });
                if resp.should_close() {
                    keep = false;
                }
            }
            ModalDialog::ConfirmDelete { side, names, directory } => {
                let resp = egui::Modal::new("file_delete_modal".into()).show(ctx, |ui| {
                    ui.set_width(420.0);
                    ui.heading(if names.len() > 1 {
                        format!("确认批量删除 {} 项？", names.len())
                    } else {
                        "确认永久删除？".into()
                    });
                    ui.colored_label(
                        Color32::from_rgb(175, 45, 45),
                        format!(
                            "将永久删除{}的以下项目（目录将连同内容一并删除），此操作不可恢复：",
                            if *side == PaneSide::Local {
                                "本机"
                            } else {
                                "远端"
                            }
                        ),
                    );
                    ui.monospace(directory.as_str());
                    for name in names.iter().take(8) {
                        ui.monospace(name);
                    }
                    if names.len() > 8 {
                        ui.weak(format!("… 以及其余 {} 项", names.len() - 8));
                    }
                    ui.horizontal(|ui| {
                        if ui
                            .add(
                                egui::Button::new(RichText::new("确认删除").color(Color32::WHITE))
                                    .fill(Color32::from_rgb(185, 38, 48)),
                            )
                            .clicked()
                        {
                            match side {
                                PaneSide::Local => {
                                    let dir = PathBuf::from(directory.as_str());
                                    let items = names.clone();
                                    let count = items.len();
                                    let log = log.clone();
                                    let tx = self.local_bg_tx.clone();
                                    let repaint = ctx.clone();
                                    self.local_selected.clear();
                                    self.set_local_status(format!("正在删除本机 {} 项…", items.len()));
                                    std::thread::spawn(move || {
                                        let mut ok = 0usize;
                                        let mut err = None;
                                        for name in items {
                                            let p = dir.join(&name);
                                            let res = match std::fs::symlink_metadata(&p) {
                                                Ok(m) if m.file_type().is_symlink() => {
                                                    if cfg!(windows) && m.is_dir() {
                                                        std::fs::remove_dir(&p)
                                                    } else {
                                                        std::fs::remove_file(&p)
                                                    }
                                                }
                                                Ok(m) if m.is_dir() => std::fs::remove_dir_all(&p),
                                                Ok(_) => std::fs::remove_file(&p),
                                                Err(e) => Err(e),
                                            };
                                            match res {
                                                Ok(()) => ok += 1,
                                                Err(e) => err = Some(e.to_string()),
                                            }
                                        }
                                        record(log.as_ref(), "local_delete", status(err.is_none()), Detail { count: Some(count), ..Detail::default() });
                                        let _ = tx.send(LocalBgEvent::Deleted { ok, err });
                                        repaint.request_repaint();
                                    });
                                }
                                PaneSide::Remote => {
                                    if let Some(tx) = cmd_tx {
                                        let paths = names
                                            .iter()
                                            .map(|n| {
                                                files::path_join_for_platform(
                                                    directory.as_str(),
                                                    n,
                                                    remote_platform,
                                                )
                                            })
                                            .collect();
                                        let _ = tx.send(FileCmd::DeleteBatch {
                                            paths,
                                            refresh_dir: remote_dir.to_owned(),
                                            sort: self.prefs.remote_sort,
                                        });
                                    }
                                    self.remote_selected.clear();
                                }
                            }
                            keep = false;
                        }
                        if ui.button("取消").clicked() {
                            keep = false;
                        }
                    });
                });
                if resp.should_close() {
                    keep = false;
                }
            }
            ModalDialog::ConfirmBatchOverwrite { job_id, file_name } => {
                let resp =
                    egui::Modal::new("file_overwrite_confirm_modal".into()).show(ctx, |ui| {
                        ui.set_width(420.0);
                        ui.heading("确认覆盖现有文件？");
                        ui.colored_label(
                            Color32::from_rgb(175, 45, 45),
                            format!(
                                "即将覆盖「{file_name}」以及本批次后续所有重名文件，原有内容将被替换。"
                            ),
                        );
                        ui.horizontal(|ui| {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("确认全部覆盖").color(Color32::WHITE),
                                    )
                                    .fill(Color32::from_rgb(185, 38, 48)),
                                )
                                .clicked()
                            {
                                if let Some(tx) = cmd_tx {
                                    let _ = tx.send(FileCmd::ResolveConflict {
                                        job_id: *job_id,
                                        decision: ConflictDecision::Overwrite,
                                        apply_all: true,
                                    });
                                }
                                self.conflict_apply_all = false;
                                keep = false;
                            }
                            if ui.button("返回重选").clicked() {
                                keep = false;
                            }
                        });
                    });
                if resp.should_close() {
                    keep = false;
                }
            }
        }
        if keep {
            self.modal = Some(modal);
        }
    }

    fn show_conflict_modal(
        &mut self,
        ctx: &egui::Context,
        job: &files::TransferItem,
        cmd_tx: &Option<tokio::sync::mpsc::UnboundedSender<FileCmd>>,
    ) {
        let TransferStatus::AwaitingConflict {
            existing_size,
            existing_modified,
            suggested_name,
        } = &job.status
        else {
            return;
        };
        if self.conflict_job_seen != Some(job.id) {
            self.conflict_job_seen = Some(job.id);
            self.conflict_save_as = suggested_name.clone();
            self.conflict_apply_all = false;
        }
        egui::Modal::new(egui::Id::new(("conflict_modal", job.id))).show(ctx, |ui| {
            ui.set_width(450.0);
            ui.heading("目标文件已存在");
            ui.label(format!("文件：{}", job.display_name));
            ui.weak(format!(
                "源文件大小：{}  ·  目标现有：{}（修改时间 {}）",
                files::format_size(job.size_known.then_some(job.total_bytes)),
                files::format_size(*existing_size),
                files::format_time(*existing_modified),
            ));
            ui.separator();
            ui.collapsing("自定义副本名称", |ui| {
                crate::ui::edit_menu(
                    ui,
                    egui::TextEdit::singleline(&mut self.conflict_save_as).desired_width(300.0),
                    false,
                );
            });
            ui.checkbox(
                &mut self.conflict_apply_all,
                "应用到本批次其余重名文件",
            );
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button("跳过").clicked()
                    && let Some(tx) = cmd_tx
                {
                    let _ = tx.send(FileCmd::ResolveConflict {
                        job_id: job.id,
                        decision: ConflictDecision::Skip,
                        apply_all: self.conflict_apply_all,
                    });
                }
                if ui
                    .add(
                        egui::Button::new(RichText::new("覆盖").color(Color32::WHITE))
                            .fill(Color32::from_rgb(185, 38, 48)),
                    )
                    .clicked()
                {
                    if self.conflict_apply_all {
                        self.modal = Some(ModalDialog::ConfirmBatchOverwrite {
                            job_id: job.id,
                            file_name: job.display_name.clone(),
                        });
                    } else if let Some(tx) = cmd_tx {
                        let _ = tx.send(FileCmd::ResolveConflict {
                            job_id: job.id,
                            decision: ConflictDecision::Overwrite,
                            apply_all: false,
                        });
                    }
                }
                if ui.button("保留两份").clicked()
                    && let Some(tx) = cmd_tx
                {
                    let name = self.conflict_save_as.trim().to_owned();
                    let _ = tx.send(FileCmd::ResolveConflict {
                        job_id: job.id,
                        decision: ConflictDecision::SaveAs(if name.is_empty() {
                            None
                        } else {
                            Some(name)
                        }),
                        apply_all: self.conflict_apply_all,
                    });
                }
                if ui.button("取消任务").clicked()
                    && let Some(tx) = cmd_tx
                {
                    let _ = tx.send(FileCmd::ResolveConflict {
                        job_id: job.id,
                        decision: ConflictDecision::Cancel,
                        apply_all: false,
                    });
                }
            });
        });
    }
}

enum PaneAction {
    EnterDir(String),
    Refresh,
    LoadMore,
    TransferSelected,
    OpenMkdir,
    OpenRename(String),
    OpenDelete,
    CopyPaths,
    CopyCurrentDir,
}

/// Built-in crisp 16x16 vector icons for all file categories, plus symlink corner badge.
pub fn paint_file_icon(
    painter: &egui::Painter,
    rect: Rect,
    category: FileCategory,
    is_symlink: bool,
) {
    let at = |x: f32, y: f32| {
        Pos2::new(
            rect.left() + x * rect.width(),
            rect.top() + y * rect.height(),
        )
    };
    let sub = |x: f32, y: f32, w: f32, h: f32| {
        Rect::from_min_size(at(x, y), Vec2::new(w * rect.width(), h * rect.height()))
    };

    match category {
        FileCategory::Folder => {
            let gold = Color32::from_rgb(235, 179, 44);
            let dark = Color32::from_rgb(191, 134, 15);
            painter.rect_filled(sub(0.06, 0.14, 0.42, 0.24), 1.5, dark);
            painter.rect_filled(sub(0.06, 0.26, 0.88, 0.62), 2.0, gold);
            painter.rect_stroke(
                sub(0.06, 0.26, 0.88, 0.62),
                2.0,
                stroke(1.0, dark),
                egui::StrokeKind::Inside,
            );
        }
        FileCategory::Image => {
            let bg = Color32::from_rgb(225, 246, 244);
            let accent = Color32::from_rgb(16, 145, 132);
            painter.rect_filled(sub(0.10, 0.12, 0.80, 0.76), 2.0, bg);
            painter.rect_stroke(
                sub(0.10, 0.12, 0.80, 0.76),
                2.0,
                stroke(1.2, accent),
                egui::StrokeKind::Inside,
            );
            painter.circle_filled(
                at(0.32, 0.34),
                rect.width() * 0.08,
                Color32::from_rgb(240, 168, 30),
            );
            painter.line_segment([at(0.16, 0.76), at(0.42, 0.48)], stroke(1.5, accent));
            painter.line_segment([at(0.42, 0.48), at(0.60, 0.66)], stroke(1.5, accent));
            painter.line_segment([at(0.56, 0.62), at(0.72, 0.46)], stroke(1.5, accent));
            painter.line_segment([at(0.72, 0.46), at(0.84, 0.76)], stroke(1.5, accent));
        }
        FileCategory::Video => {
            let accent = Color32::from_rgb(122, 68, 198);
            painter.rect_filled(
                sub(0.08, 0.16, 0.84, 0.68),
                2.0,
                Color32::from_rgb(241, 232, 255),
            );
            painter.rect_stroke(
                sub(0.08, 0.16, 0.84, 0.68),
                2.0,
                stroke(1.2, accent),
                egui::StrokeKind::Inside,
            );
            painter.add(egui::Shape::convex_polygon(
                vec![at(0.40, 0.32), at(0.40, 0.68), at(0.70, 0.50)],
                accent,
                Stroke::NONE,
            ));
        }
        FileCategory::Audio => {
            let accent = Color32::from_rgb(206, 52, 128);
            painter.rect_filled(
                sub(0.12, 0.10, 0.76, 0.80),
                2.0,
                Color32::from_rgb(254, 234, 245),
            );
            painter.rect_stroke(
                sub(0.12, 0.10, 0.76, 0.80),
                2.0,
                stroke(1.1, accent),
                egui::StrokeKind::Inside,
            );
            painter.line_segment([at(0.44, 0.66), at(0.44, 0.28)], stroke(1.5, accent));
            painter.line_segment([at(0.44, 0.28), at(0.72, 0.24)], stroke(1.5, accent));
            painter.line_segment([at(0.72, 0.24), at(0.72, 0.58)], stroke(1.5, accent));
            painter.circle_filled(at(0.38, 0.68), rect.width() * 0.10, accent);
            painter.circle_filled(at(0.66, 0.60), rect.width() * 0.10, accent);
        }
        FileCategory::Pdf => {
            let accent = Color32::from_rgb(204, 42, 42);
            painter.rect_filled(sub(0.14, 0.08, 0.72, 0.84), 2.0, Color32::WHITE);
            painter.rect_stroke(
                sub(0.14, 0.08, 0.72, 0.84),
                2.0,
                stroke(1.2, accent),
                egui::StrokeKind::Inside,
            );
            painter.rect_filled(sub(0.14, 0.46, 0.72, 0.32), 1.0, accent);
            painter.text(
                at(0.50, 0.62),
                egui::Align2::CENTER_CENTER,
                "PDF",
                egui::FontId::proportional(rect.height() * 0.34),
                Color32::WHITE,
            );
        }
        FileCategory::Document => {
            let accent = Color32::from_rgb(35, 108, 206);
            painter.rect_filled(
                sub(0.14, 0.08, 0.72, 0.84),
                2.0,
                Color32::from_rgb(235, 244, 255),
            );
            painter.rect_stroke(
                sub(0.14, 0.08, 0.72, 0.84),
                2.0,
                stroke(1.2, accent),
                egui::StrokeKind::Inside,
            );
            for y in [0.32, 0.50, 0.68] {
                painter.line_segment([at(0.28, y), at(0.72, y)], stroke(1.2, accent));
            }
        }
        FileCategory::Spreadsheet => {
            let accent = Color32::from_rgb(26, 138, 76);
            painter.rect_filled(
                sub(0.14, 0.08, 0.72, 0.84),
                2.0,
                Color32::from_rgb(233, 249, 239),
            );
            painter.rect_stroke(
                sub(0.14, 0.08, 0.72, 0.84),
                2.0,
                stroke(1.2, accent),
                egui::StrokeKind::Inside,
            );
            for y in [0.36, 0.60] {
                painter.line_segment([at(0.22, y), at(0.78, y)], stroke(1.0, accent));
            }
            painter.line_segment([at(0.50, 0.22), at(0.50, 0.80)], stroke(1.0, accent));
        }
        FileCategory::Presentation => {
            let accent = Color32::from_rgb(214, 96, 26);
            painter.rect_filled(
                sub(0.10, 0.14, 0.80, 0.64),
                2.0,
                Color32::from_rgb(255, 240, 228),
            );
            painter.rect_stroke(
                sub(0.10, 0.14, 0.80, 0.64),
                2.0,
                stroke(1.2, accent),
                egui::StrokeKind::Inside,
            );
            painter.line_segment([at(0.50, 0.78), at(0.50, 0.90)], stroke(1.3, accent));
            painter.line_segment([at(0.32, 0.90), at(0.68, 0.90)], stroke(1.3, accent));
            painter.rect_filled(sub(0.26, 0.44, 0.14, 0.22), 0.5, accent);
            painter.rect_filled(sub(0.46, 0.30, 0.14, 0.36), 0.5, accent);
            painter.rect_filled(sub(0.66, 0.38, 0.10, 0.28), 0.5, accent);
        }
        FileCategory::Archive => {
            let accent = Color32::from_rgb(168, 108, 28);
            painter.rect_filled(
                sub(0.12, 0.12, 0.76, 0.76),
                2.0,
                Color32::from_rgb(252, 241, 219),
            );
            painter.rect_stroke(
                sub(0.12, 0.12, 0.76, 0.76),
                2.0,
                stroke(1.2, accent),
                egui::StrokeKind::Inside,
            );
            painter.line_segment([at(0.50, 0.16), at(0.50, 0.84)], stroke(1.6, accent));
            for y in [0.28, 0.46, 0.64] {
                painter.line_segment([at(0.38, y), at(0.62, y)], stroke(1.2, accent));
            }
        }
        FileCategory::Code => {
            let accent = Color32::from_rgb(70, 82, 198);
            painter.rect_filled(
                sub(0.12, 0.10, 0.76, 0.80),
                2.0,
                Color32::from_rgb(236, 239, 255),
            );
            painter.rect_stroke(
                sub(0.12, 0.10, 0.76, 0.80),
                2.0,
                stroke(1.2, accent),
                egui::StrokeKind::Inside,
            );
            painter.line_segment([at(0.40, 0.34), at(0.24, 0.50)], stroke(1.4, accent));
            painter.line_segment([at(0.24, 0.50), at(0.40, 0.66)], stroke(1.4, accent));
            painter.line_segment([at(0.60, 0.34), at(0.76, 0.50)], stroke(1.4, accent));
            painter.line_segment([at(0.76, 0.50), at(0.60, 0.66)], stroke(1.4, accent));
        }
        FileCategory::Executable => {
            let accent = Color32::from_rgb(56, 72, 92);
            painter.rect_filled(
                sub(0.10, 0.14, 0.80, 0.72),
                2.0,
                Color32::from_rgb(230, 236, 243),
            );
            painter.rect_stroke(
                sub(0.10, 0.14, 0.80, 0.72),
                2.0,
                stroke(1.2, accent),
                egui::StrokeKind::Inside,
            );
            painter.rect_filled(sub(0.10, 0.14, 0.80, 0.20), 1.0, accent);
            painter.line_segment([at(0.26, 0.48), at(0.44, 0.58)], stroke(1.4, accent));
            painter.line_segment([at(0.44, 0.58), at(0.26, 0.68)], stroke(1.4, accent));
            painter.line_segment([at(0.50, 0.68), at(0.72, 0.68)], stroke(1.4, accent));
        }
        FileCategory::Generic => {
            let accent = Color32::from_rgb(112, 126, 144);
            painter.rect_filled(sub(0.16, 0.08, 0.68, 0.84), 2.0, Color32::WHITE);
            painter.rect_stroke(
                sub(0.16, 0.08, 0.68, 0.84),
                2.0,
                stroke(1.1, accent),
                egui::StrokeKind::Inside,
            );
            painter.line_segment([at(0.58, 0.08), at(0.84, 0.32)], stroke(1.1, accent));
        }
    }

    if is_symlink {
        let badge = sub(0.52, 0.52, 0.48, 0.48);
        painter.rect_filled(badge, 1.5, Color32::WHITE);
        painter.rect_stroke(
            badge,
            1.5,
            stroke(1.0, Color32::from_rgb(42, 62, 86)),
            egui::StrokeKind::Inside,
        );
        let s = stroke(1.2, Color32::from_rgb(14, 100, 201));
        painter.line_segment([at(0.62, 0.88), at(0.88, 0.62)], s);
        painter.line_segment([at(0.70, 0.62), at(0.88, 0.62)], s);
        painter.line_segment([at(0.88, 0.62), at(0.88, 0.80)], s);
    }
}

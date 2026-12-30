//! Interactive multi-tab terminal emulator UI with ANSI colors, CJK/IME, resize, and copy/paste.
use crate::{
    terminal::{TabStatus, TermCmd, TermSessionState},
    ui::theme::{self, stroke},
};
use eframe::egui::{self, Color32, Event, FontId, Key, Pos2, Rect, RichText, Sense, vec2};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const BG_DEFAULT: Color32 = Color32::from_rgb(20, 24, 31);
const FG_DEFAULT: Color32 = Color32::from_rgb(228, 234, 242);
const SEL_BG: Color32 = Color32::from_rgb(56, 104, 168);
const CURSOR_COLOR: Color32 = Color32::from_rgb(96, 185, 255);

#[derive(Clone, Copy, PartialEq, Eq)]
struct CellPos {
    row: u16,
    col: u16,
}

impl CellPos {
    fn cmp_key(self) -> (u16, u16) {
        (self.row, self.col)
    }
}

pub struct TerminalView {
    selected_shell: String,
    scrollback: usize,
    selection: Option<(CellPos, CellPos)>,
    selecting: bool,
    ime_preedit: String,
    pending_resize: Option<(u64, u16, u16, Instant)>,
    last_sent_size: Option<(u64, u16, u16)>,
    font_size: f32,
    toast: Option<(String, Instant)>,
}

impl Default for TerminalView {
    fn default() -> Self {
        Self {
            selected_shell: String::new(),
            scrollback: 0,
            selection: None,
            selecting: false,
            ime_preedit: String::new(),
            pending_resize: None,
            last_sent_size: None,
            font_size: 14.0,
            toast: None,
        }
    }
}

impl TerminalView {
    fn toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    pub fn show(&mut self, ui: &mut egui::Ui, session: &Arc<Mutex<TermSessionState>>) {
        let (
            ready,
            incompatible,
            disconnected,
            remote_platform,
            shells,
            default_shell,
            active_tab_id,
            cmd_tx,
        ) = {
            let mut st = session.lock().unwrap();
            if std::mem::take(&mut st.input_warning) {
                self.toast("输入未送达，请检查连接并核对命令");
            }
            (
                st.ready,
                st.incompatible.clone(),
                st.disconnected.clone(),
                st.remote_platform.clone(),
                st.shells.clone(),
                st.default_shell.clone(),
                st.active_tab,
                st.cmd_tx.clone(),
            )
        };

        if self.selected_shell.is_empty() && !default_shell.is_empty() {
            self.selected_shell = default_shell.clone();
        }

        // Top toolbar & tab strip
        ui.horizontal_wrapped(|ui| {
            ui.heading(format!(
                "远程终端{}",
                match remote_platform.as_str() {
                    "windows" => " · Windows",
                    "macos" => " · macOS",
                    "unix" => " · Unix",
                    _ => "",
                }
            ));

            if ready && disconnected.is_none() {
                ui.separator();
                if !shells.is_empty() {
                    let current_label = shells
                        .iter()
                        .find(|s| s.id == self.selected_shell)
                        .map(|s| s.label.as_str())
                        .unwrap_or("默认 Shell");
                    egui::ComboBox::from_id_salt("term_shell_picker")
                        .selected_text(current_label)
                        .width(150.0)
                        .show_ui(ui, |ui| {
                            for sh in &shells {
                                ui.selectable_value(
                                    &mut self.selected_shell,
                                    sh.id.clone(),
                                    &sh.label,
                                );
                            }
                        });
                }
                if ui.button("+ 新建标签").on_hover_text("使用左侧选择的 Shell 创建独立标签").clicked()
                    && let Some(tx) = &cmd_tx
                {
                    let (rows, cols) = self
                        .last_sent_size
                        .map(|(_, r, c)| (r, c))
                        .unwrap_or((30, 100));
                    if tx.try_send(TermCmd::OpenTab {
                        shell_id: self.selected_shell.clone(),
                        rows,
                        cols,
                    }).is_err() { self.toast("终端繁忙，操作未发送"); }
                    self.scrollback = 0;
                    self.selection = None;
                }
            }

            ui.separator();
            let active_running = {
                let st = session.lock().unwrap();
                active_tab_id.is_some_and(|id| {
                    st.tabs
                        .iter()
                        .any(|t| t.id == id && t.status == TabStatus::Running)
                })
            };
            if ui
                .add_enabled(active_running, egui::Button::new("Ctrl+C"))
                .on_hover_text("向当前终端发送中断信号 (SIGINT)")
                .clicked()
                && let (Some(tx), Some(tab_id)) = (&cmd_tx, active_tab_id)
            {
                if tx.try_send(TermCmd::Input {
                    tab_id,
                    bytes: vec![0x03],
                }).is_err() { self.toast("终端繁忙，操作未发送"); }
            }
            if ui
                .add_enabled(active_running, egui::Button::new("粘贴"))
                .clicked()
                && let (Some(tx), Some(tab_id)) = (&cmd_tx, active_tab_id)
                && let Ok(text) = crate::clipboard::legacy_read()
                && !text.is_empty()
            {
                let bracketed = session
                    .lock()
                    .unwrap()
                    .tabs
                    .iter()
                    .find(|t| t.id == tab_id)
                    .is_some_and(|t| t.parser.lock().unwrap().screen().bracketed_paste());
                let mut bytes = Vec::new();
                append_paste(&mut bytes, &text, bracketed);
                self.scrollback = 0;
                if tx.try_send(TermCmd::Input { tab_id, bytes }).is_err() { self.toast("终端繁忙，操作未发送"); }
            }
            if ui.small_button("A-").on_hover_text("缩小字号").clicked() {
                self.font_size = (self.font_size - 1.0).clamp(11.0, 22.0);
            }
            if ui.small_button("A+").on_hover_text("放大字号").clicked() {
                self.font_size = (self.font_size + 1.0).clamp(11.0, 22.0);
            }

            if let Some((msg, at)) = &self.toast {
                if at.elapsed() < Duration::from_secs(2) {
                    ui.weak(msg);
                } else {
                    self.toast = None;
                }
            }
        });

        if let Some(msg) = &incompatible {
            theme::error_banner(ui, msg);
            return;
        }

        if let Some(msg) = &disconnected {
            theme::warn_banner(ui, msg);
        } else if !ready {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("正在连接远端终端服务并等待对方确认…");
            });
            return;
        }

        // Render tab strip
        let tab_metas: Vec<(u64, String, TabStatus, u16, u16)> = {
            let st = session.lock().unwrap();
            st.tabs
                .iter()
                .map(|t| (t.id, t.title.clone(), t.status.clone(), t.rows, t.cols))
                .collect()
        };

        let mut switch_to = None;
        let mut close_tab = None;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            for (i, (id, title, status, rows, cols)) in tab_metas.iter().enumerate() {
                let selected = active_tab_id == Some(*id);
                let dot_color = match status {
                    TabStatus::Running => Color32::from_rgb(25, 168, 102),
                    TabStatus::Connecting => Color32::from_rgb(214, 145, 44),
                    TabStatus::Exited(_) => Color32::from_rgb(120, 130, 145),
                    TabStatus::Disconnected(_) => Color32::from_rgb(205, 55, 55),
                };
                egui::Frame::new()
                    .fill(if selected {
                        Color32::from_rgb(216, 232, 252)
                    } else {
                        Color32::from_rgb(236, 240, 246)
                    })
                    .stroke(stroke(
                        1.0,
                        if selected {
                            Color32::from_rgb(14, 100, 201)
                        } else {
                            Color32::from_rgb(210, 218, 228)
                        },
                    ))
                    .corner_radius(5.0)
                    .inner_margin(egui::Margin::symmetric(8, 3))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            ui.label(RichText::new("●").color(dot_color).small());
                            if ui
                                .selectable_label(selected, format!("{}: {title}", i + 1))
                                .on_hover_text(format!("{cols}×{rows}"))
                                .clicked()
                            {
                                switch_to = Some(*id);
                            }
                            if ui.small_button("×").on_hover_text("关闭标签并清理远端进程").clicked() {
                                close_tab = Some(*id);
                            }
                        });
                    });
            }
        });

        if let Some(id) = switch_to {
            session.lock().unwrap().active_tab = Some(id);
            self.scrollback = 0;
            self.selection = None;
        }
        if let Some(id) = close_tab
            && let Some(tx) = &cmd_tx
        {
            if tx.try_send(TermCmd::CloseTab { tab_id: id }).is_err() { self.toast("终端繁忙，操作未发送"); }
            self.selection = None;
        }

        ui.separator();

        // Active tab info & canvas
        let active_tab = {
            let st = session.lock().unwrap();
            st.active_tab.and_then(|id| {
                st.tabs
                    .iter()
                    .find(|t| t.id == id)
                    .map(|t| (t.id, t.status.clone(), t.rows, t.cols, t.parser.clone()))
            })
        };

        let Some((tab_id, status, cur_rows, cur_cols, parser)) = active_tab else {
            ui.centered_and_justified(|ui| {
                ui.weak("暂无打开的终端标签，请点击上方「+ 新建标签」。");
            });
            return;
        };

        // Status strip for active tab
        match &status {
            TabStatus::Connecting => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.weak("正在启动远端 Shell…");
                });
            }
            TabStatus::Exited(code) => {
                ui.colored_label(theme::WARNING, format!("进程已退出（退出码 {code}）"));
            }
            TabStatus::Disconnected(reason) => {
                ui.colored_label(theme::DANGER, format!("连接已断开：{reason}"));
            }
            TabStatus::Running => {}
        }

        // Terminal canvas area
        let avail = ui.available_size().max(vec2(240.0, 120.0));
        let (rect, response) = ui.allocate_exact_size(avail, Sense::click_and_drag());
        let id = response.id;

        if response.clicked() || response.secondary_clicked() {
            ui.memory_mut(|m| m.request_focus(id));
        }
        let focused = ui.memory(|m| m.has_focus(id));
        if focused {
            // Prevent egui from consuming Tab, Arrow keys, and Escape for widget navigation!
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(
                    id,
                    egui::EventFilter {
                        tab: true,
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        escape: true,
                    },
                );
            });
        }

        let font = FontId::monospace(self.font_size);
        let (cell_w, cell_h) = ui.fonts_mut(|f| {
            let w = f.glyph_width(&font, 'M').max(self.font_size * 0.56);
            let h = f.row_height(&font).max(self.font_size * 1.25);
            (w, h)
        });

        let pad = 6.0;
        let inner = rect.shrink(pad);
        let fit_cols = ((inner.width() / cell_w).floor() as u16).clamp(20, 320);
        let fit_rows = ((inner.height() / cell_h).floor() as u16).clamp(6, 120);

        // Debounced PTY resize so continuous window dragging stays smooth
        if status == TabStatus::Running && (fit_rows != cur_rows || fit_cols != cur_cols) {
            match self.pending_resize {
                Some((pid, r, c, since)) if pid == tab_id && r == fit_rows && c == fit_cols => {
                    if since.elapsed() >= Duration::from_millis(60) {
                        if let Some(tx) = &cmd_tx {
                            if tx.try_send(TermCmd::Resize {
                                tab_id,
                                rows: fit_rows,
                                cols: fit_cols,
                            }).is_err() { self.toast("终端繁忙，操作未发送"); }
                        }
                        self.last_sent_size = Some((tab_id, fit_rows, fit_cols));
                        self.pending_resize = None;
                    }
                }
                _ => {
                    self.pending_resize = Some((tab_id, fit_rows, fit_cols, Instant::now()));
                }
            }
        }

        // Mouse wheel scrollback
        if response.hovered() {
            let wheel_y = ui.input(|i| i.smooth_scroll_delta.y);
            if wheel_y.abs() > 0.5 {
                let delta_lines = (wheel_y / cell_h).round() as isize;
                if delta_lines > 0 {
                    self.scrollback = self.scrollback.saturating_add(delta_lines as usize).min(4000);
                } else if delta_lines < 0 {
                    self.scrollback = self.scrollback.saturating_sub((-delta_lines) as usize);
                }
            }
        }

        // Mouse drag selection
        let pos_to_cell = |pos: Pos2, max_r: u16, max_c: u16| -> CellPos {
            let col = (((pos.x - inner.left()) / cell_w).floor().max(0.0) as u16)
                .min(max_c.saturating_sub(1));
            let row = (((pos.y - inner.top()) / cell_h).floor().max(0.0) as u16)
                .min(max_r.saturating_sub(1));
            CellPos { row, col }
        };

        if response.drag_started_by(egui::PointerButton::Primary)
            && let Some(pos) = response.interact_pointer_pos()
        {
            ui.memory_mut(|m| m.request_focus(id));
            let start = pos_to_cell(pos, cur_rows, cur_cols);
            self.selection = Some((start, start));
            self.selecting = true;
        }
        if self.selecting && response.dragged_by(egui::PointerButton::Primary)
            && let Some(pos) = ui.input(|i| i.pointer.latest_pos())
            && let Some((start, _)) = self.selection
        {
            self.selection = Some((start, pos_to_cell(pos, cur_rows, cur_cols)));
        }
        if response.drag_stopped() {
            self.selecting = false;
        }
        if response.clicked() {
            self.selection = None;
        }

        // Handle keyboard, IME, and paste input when focused and running
        let (app_cursor, bracketed_paste) = {
            let p = parser.lock().unwrap();
            let sc = p.screen();
            (sc.application_cursor(), sc.bracketed_paste())
        };

        let mut outgoing = Vec::<u8>::new();
        let mut copy_requested = false;
        let mut copy_from_ctrl_c = false;
        let mut paste_requested = false;

        if focused {
            let events = ui.input(|i| i.events.clone());
            for ev in events {
                match ev {
                    Event::Copy => {
                        copy_requested = true;
                        #[cfg(not(target_os = "macos"))]
                        {
                            copy_from_ctrl_c = true;
                        }
                    }
                    Event::Paste(text) if status == TabStatus::Running => {
                        if !text.is_empty() {
                            append_paste(&mut outgoing, &text, bracketed_paste);
                        }
                    }
                    Event::Ime(egui::ImeEvent::Preedit(pre)) => {
                        self.ime_preedit = pre;
                    }
                    Event::Ime(egui::ImeEvent::Commit(text)) if status == TabStatus::Running => {
                        self.ime_preedit.clear();
                        if !text.is_empty() {
                            outgoing.extend_from_slice(text.as_bytes());
                        }
                    }
                    Event::Ime(egui::ImeEvent::Disabled) => {
                        self.ime_preedit.clear();
                    }
                    Event::Text(text) if status == TabStatus::Running => {
                        if !text.is_empty() {
                            outgoing.extend_from_slice(text.as_bytes());
                        }
                    }
                    Event::Key {
                        key,
                        pressed: true,
                        modifiers,
                        ..
                    } => {
                        // Copy / Paste shortcuts
                        if modifiers.ctrl && modifiers.shift && key == Key::C {
                            copy_requested = true;
                            continue;
                        }
                        if modifiers.ctrl && modifiers.shift && key == Key::V {
                            paste_requested = true;
                            continue;
                        }
                        #[cfg(target_os = "macos")]
                        if modifiers.mac_cmd && key == Key::C {
                            copy_requested = true;
                            continue;
                        }
                        #[cfg(target_os = "macos")]
                        if modifiers.mac_cmd && key == Key::V {
                            paste_requested = true;
                            continue;
                        }

                        if status == TabStatus::Running {
                            if let Some(seq) = encode_key(key, modifiers, app_cursor) {
                                outgoing.extend_from_slice(&seq);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        if copy_requested {
            if let Some(text) = self.extract_selected_text(&parser) {
                ui.ctx().copy_text(text);
                self.toast("已复制选中内容");
            } else if copy_from_ctrl_c && status == TabStatus::Running {
                // On Windows/Linux, egui maps Ctrl+C to Event::Copy; without a selection,
                // send SIGINT (0x03) as users expect in a terminal.
                outgoing.push(0x03);
            }
        }
        if paste_requested && status == TabStatus::Running {
            if let Ok(text) = crate::clipboard::legacy_read()
                && !text.is_empty()
            {
                append_paste(&mut outgoing, &text, bracketed_paste);
            }
        }

        if !outgoing.is_empty()
            && status == TabStatus::Running
            && let Some(tx) = &cmd_tx
        {
            self.scrollback = 0;
            if tx.try_send(TermCmd::Input {
                tab_id,
                bytes: outgoing,
            }).is_err() { self.toast("终端繁忙，操作未发送"); }
        }

        // Right-click context menu on terminal canvas
        response.context_menu(|ui| {
            let has_sel = self.selection.is_some();
            if ui
                .add_enabled(has_sel, egui::Button::new("复制"))
                .clicked()
            {
                if let Some(text) = self.extract_selected_text(&parser) {
                    ui.ctx().copy_text(text);
                    self.toast("已复制选中内容");
                }
                ui.close();
            }
            if ui
                .add_enabled(status == TabStatus::Running, egui::Button::new("粘贴"))
                .clicked()
            {
                if let (Some(tx), Ok(text)) = (&cmd_tx, crate::clipboard::legacy_read())
                    && !text.is_empty()
                {
                    let mut buf = Vec::new();
                    append_paste(&mut buf, &text, bracketed_paste);
                    self.scrollback = 0;
                    if tx.try_send(TermCmd::Input { tab_id, bytes: buf }).is_err() { self.toast("终端繁忙，操作未发送"); }
                }
                ui.close();
            }
            ui.separator();
            if ui
                .add_enabled(
                    status == TabStatus::Running,
                    egui::Button::new("发送 Ctrl+C"),
                )
                .clicked()
            {
                if let Some(tx) = &cmd_tx {
                    if tx.try_send(TermCmd::Input {
                        tab_id,
                        bytes: vec![0x03],
                    }).is_err() { self.toast("终端繁忙，操作未发送"); }
                }
                ui.close();
            }
            if ui
                .add_enabled(
                    status == TabStatus::Running,
                    egui::Button::new("清屏 (Ctrl+L)"),
                )
                .clicked()
            {
                if let Some(tx) = &cmd_tx {
                    if tx.try_send(TermCmd::Input {
                        tab_id,
                        bytes: vec![0x0c],
                    }).is_err() { self.toast("终端繁忙，操作未发送"); }
                }
                ui.close();
            }
        });

        // Paint terminal background and cells
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 6.0, BG_DEFAULT);
        painter.rect_stroke(
            rect,
            6.0,
            stroke(
                1.2,
                if focused {
                    Color32::from_rgb(56, 139, 253)
                } else {
                    Color32::from_rgb(58, 66, 78)
                },
            ),
            egui::StrokeKind::Inside,
        );

        let sel_norm = self.selection.map(|(a, b)| {
            if a.cmp_key() <= b.cmp_key() {
                (a, b)
            } else {
                (b, a)
            }
        });

        let cursor_rect = {
            let mut p = parser.lock().unwrap();
            p.screen_mut().set_scrollback(self.scrollback);
            self.scrollback = p.screen().scrollback();
            let screen = p.screen();
            let (rows, cols) = screen.size();

            for r in 0..rows {
                let y = inner.top() + r as f32 * cell_h;
                if y > inner.bottom() {
                    break;
                }
                let mut bg_run: Option<(u16, u16, Color32)> = None;
                let mut row_job = egui::text::LayoutJob::default();
                let mut text_run = String::new();
                let mut run_fg = Color32::TRANSPARENT;
                let mut run_start_col: Option<u16> = None;
                let flush_text = |painter: &egui::Painter,
                                      job: &mut egui::text::LayoutJob,
                                      buf: &mut String,
                                      fg: Color32,
                                      start_col: &mut Option<u16>| {
                    if !buf.is_empty() {
                        job.append(
                            buf,
                            0.0,
                            egui::TextFormat {
                                font_id: font.clone(),
                                color: fg,
                                ..Default::default()
                            },
                        );
                        buf.clear();
                    }
                    if let Some(sc) = start_col.take()
                        && !job.is_empty()
                    {
                        let galley = painter.layout_job(std::mem::take(job));
                        let sx = inner.left() + sc as f32 * cell_w;
                        painter.galley(
                            Pos2::new(sx, y + (cell_h - galley.size().y) * 0.5),
                            galley,
                            Color32::WHITE,
                        );
                    }
                };
                for c in 0..cols {
                    let Some(cell) = screen.cell(r, c) else {
                        flush_text(&painter, &mut row_job, &mut text_run, run_fg, &mut run_start_col);
                        continue;
                    };
                    if cell.is_wide_continuation() {
                        continue;
                    }
                    let span_cols: u16 = if cell.is_wide() { 2 } else { 1 };
                    let mut fg = map_color(cell.fgcolor(), true, cell.bold());
                    let mut bg = map_color(cell.bgcolor(), false, false);
                    if cell.inverse() {
                        std::mem::swap(&mut fg, &mut bg);
                    }
                    let is_sel = sel_norm.is_some_and(|(s, e)| {
                        let pos = (r, c);
                        pos >= s.cmp_key() && pos <= e.cmp_key()
                    });
                    if is_sel {
                        bg = SEL_BG;
                    }
                    if bg != BG_DEFAULT {
                        if let Some((bs, be, bc)) = bg_run
                            && bc == bg
                            && be == c
                        {
                            bg_run = Some((bs, c + span_cols, bc));
                        } else {
                            if let Some((bs, be, bc)) = bg_run.take() {
                                painter.rect_filled(
                                    Rect::from_min_size(
                                        Pos2::new(inner.left() + bs as f32 * cell_w, y),
                                        vec2((be - bs) as f32 * cell_w, cell_h),
                                    ),
                                    0.0,
                                    bc,
                                );
                            }
                            bg_run = Some((c, c + span_cols, bg));
                        }
                    } else if let Some((bs, be, bc)) = bg_run.take() {
                        painter.rect_filled(
                            Rect::from_min_size(
                                Pos2::new(inner.left() + bs as f32 * cell_w, y),
                                vec2((be - bs) as f32 * cell_w, cell_h),
                            ),
                            0.0,
                            bc,
                        );
                    }
                    let contents = cell.contents();
                    if cell.is_wide() {
                        flush_text(&painter, &mut row_job, &mut text_run, run_fg, &mut run_start_col);
                        if !contents.is_empty() && contents != " " {
                            painter.text(
                                Pos2::new(inner.left() + c as f32 * cell_w, y + cell_h * 0.5),
                                egui::Align2::LEFT_CENTER,
                                contents,
                                font.clone(),
                                fg,
                            );
                        }
                    } else if !contents.is_empty() && contents != " " {
                        if run_start_col.is_none() {
                            run_start_col = Some(c);
                            run_fg = fg;
                        } else if fg != run_fg {
                            if !text_run.is_empty() {
                                row_job.append(
                                    &text_run,
                                    0.0,
                                    egui::TextFormat {
                                        font_id: font.clone(),
                                        color: run_fg,
                                        ..Default::default()
                                    },
                                );
                                text_run.clear();
                            }
                            run_fg = fg;
                        }
                        text_run.push_str(contents);
                    } else if run_start_col.is_some() {
                        // Keep runs contiguous across single spaces to avoid fragmenting LayoutJobs.
                        text_run.push(' ');
                    }
                    if cell.underline() {
                        let x = inner.left() + c as f32 * cell_w;
                        painter.line_segment(
                            [
                                Pos2::new(x, y + cell_h - 1.5),
                                Pos2::new(x + span_cols as f32 * cell_w, y + cell_h - 1.5),
                            ],
                            stroke(1.0, fg),
                        );
                    }
                }
                if let Some((bs, be, bc)) = bg_run.take() {
                    painter.rect_filled(
                        Rect::from_min_size(
                            Pos2::new(inner.left() + bs as f32 * cell_w, y),
                            vec2((be - bs) as f32 * cell_w, cell_h),
                        ),
                        0.0,
                        bc,
                    );
                }
                flush_text(&painter, &mut row_job, &mut text_run, run_fg, &mut run_start_col);
            }

            let (cr, cc) = screen.cursor_position();
            let cx = inner.left() + cc as f32 * cell_w;
            let cy = inner.top() + cr as f32 * cell_h;
            let crect = Rect::from_min_size(Pos2::new(cx, cy), vec2(cell_w, cell_h));
            if self.scrollback == 0 && !screen.hide_cursor() && status == TabStatus::Running {
                if focused {
                    painter.rect_filled(
                        Rect::from_min_size(Pos2::new(cx, cy), vec2(cell_w, cell_h)),
                        1.0,
                        Color32::from_rgba_unmultiplied(96, 185, 255, 130),
                    );
                } else {
                    painter.rect_stroke(
                        crect,
                        1.0,
                        stroke(1.0, CURSOR_COLOR),
                        egui::StrokeKind::Inside,
                    );
                }
            }
            if !self.ime_preedit.is_empty() {
                let pre_rect = Rect::from_min_size(
                    Pos2::new(cx, cy),
                    vec2(
                        (self.ime_preedit.chars().count() as f32 * cell_w * 1.6).max(cell_w * 2.0),
                        cell_h,
                    ),
                );
                painter.rect_filled(pre_rect, 2.0, Color32::from_rgb(44, 62, 88));
                painter.text(
                    Pos2::new(cx + 2.0, cy + cell_h * 0.5),
                    egui::Align2::LEFT_CENTER,
                    &self.ime_preedit,
                    font.clone(),
                    Color32::WHITE,
                );
            }
            crect
        };

        // Enable OS IME composition positioned right at the terminal cursor when focused!
        if focused && status == TabStatus::Running {
            ui.ctx().output_mut(|o| {
                o.ime = Some(egui::output::IMEOutput {
                    rect,
                    cursor_rect,
                });
            });
        }

        // Clickable scrollback indicator overlay
        if self.scrollback > 0 {
            let pill = Rect::from_min_size(
                Pos2::new(rect.right() - 156.0, rect.top() + 8.0),
                vec2(148.0, 24.0),
            );
            let pill_resp = ui.interact(pill, id.with("scrollback-pill"), Sense::click());
            let fill = if pill_resp.hovered() {
                Color32::from_rgba_unmultiplied(45, 118, 212, 240)
            } else {
                Color32::from_rgba_unmultiplied(35, 95, 175, 220)
            };
            painter.rect_filled(pill, 4.0, fill);
            painter.text(
                pill.center(),
                egui::Align2::CENTER_CENTER,
                format!("↓ 回到最新 (+{} 行)", self.scrollback),
                FontId::proportional(11.5),
                Color32::WHITE,
            );
            if pill_resp.on_hover_text("点击回到底部最新输出").clicked() {
                self.scrollback = 0;
            }
        }
    }

    fn extract_selected_text(&self, parser: &Arc<Mutex<vt100::Parser>>) -> Option<String> {
        let (a, b) = self.selection?;
        let (start, end) = if a.cmp_key() <= b.cmp_key() {
            (a, b)
        } else {
            (b, a)
        };
        let p = parser.lock().unwrap();
        let screen = p.screen();
        let (rows, cols) = screen.size();
        let mut lines = Vec::new();
        for r in start.row..=end.row.min(rows.saturating_sub(1)) {
            let c0 = if r == start.row { start.col } else { 0 };
            let c1 = if r == end.row {
                end.col.min(cols.saturating_sub(1))
            } else {
                cols.saturating_sub(1)
            };
            let mut line = String::new();
            for c in c0..=c1 {
                if let Some(cell) = screen.cell(r, c)
                    && !cell.is_wide_continuation()
                {
                    let s = cell.contents();
                    if s.is_empty() {
                        line.push(' ');
                    } else {
                        line.push_str(s);
                    }
                }
            }
            lines.push(line.trim_end().to_owned());
        }
        let text = lines.join("\n");
        (!text.is_empty()).then_some(text)
    }
}

fn append_paste(out: &mut Vec<u8>, text: &str, bracketed: bool) {
    let normalized = text.replace("\r\n", "\r").replace('\n', "\r");
    if bracketed {
        out.extend_from_slice(b"\x1b[200~");
        out.extend_from_slice(normalized.as_bytes());
        out.extend_from_slice(b"\x1b[201~");
    } else {
        out.extend_from_slice(normalized.as_bytes());
    }
}

pub fn encode_key(key: Key, mods: egui::Modifiers, app_cursor: bool) -> Option<Vec<u8>> {
    // Ctrl+A .. Ctrl+Z (without Shift/Alt/Cmd)
    if mods.ctrl && !mods.shift && !mods.alt && !mods.mac_cmd {
        let ctrl_byte = match key {
            Key::A => Some(0x01),
            Key::B => Some(0x02),
            Key::C => Some(0x03),
            Key::D => Some(0x04),
            Key::E => Some(0x05),
            Key::F => Some(0x06),
            Key::G => Some(0x07),
            Key::H => Some(0x08),
            Key::I => Some(0x09),
            Key::J => Some(0x0a),
            Key::K => Some(0x0b),
            Key::L => Some(0x0c),
            Key::M => Some(0x0d),
            Key::N => Some(0x0e),
            Key::O => Some(0x0f),
            Key::P => Some(0x10),
            Key::Q => Some(0x11),
            Key::R => Some(0x12),
            Key::S => Some(0x13),
            Key::T => Some(0x14),
            Key::U => Some(0x15),
            Key::V => Some(0x16),
            Key::W => Some(0x17),
            Key::X => Some(0x18),
            Key::Y => Some(0x19),
            Key::Z => Some(0x1a),
            Key::OpenBracket => Some(0x1b),
            Key::Backslash => Some(0x1c),
            Key::CloseBracket => Some(0x1d),
            _ => None,
        };
        if let Some(b) = ctrl_byte {
            return Some(vec![b]);
        }
    }

    // Alt+<key> for readline navigation (ESC + char / ESC + 0x7f)
    if mods.alt && !mods.ctrl && !mods.mac_cmd {
        if key == Key::Backspace {
            return Some(vec![0x1b, 0x7f]);
        }
        let name = key.name();
        if name.len() == 1 && name.as_bytes()[0].is_ascii_alphanumeric() {
            let b = if mods.shift {
                name.as_bytes()[0].to_ascii_uppercase()
            } else {
                name.as_bytes()[0].to_ascii_lowercase()
            };
            return Some(vec![0x1b, b]);
        }
    }

    let arrow = |ch: u8| -> Vec<u8> {
        if app_cursor {
            vec![0x1b, b'O', ch]
        } else {
            vec![0x1b, b'[', ch]
        }
    };

    match key {
        Key::Enter => Some(vec![b'\r']),
        Key::Backspace => Some(vec![0x7f]),
        Key::Tab => Some(if mods.shift {
            b"\x1b[Z".to_vec()
        } else {
            vec![b'\t']
        }),
        Key::Escape => Some(vec![0x1b]),
        Key::ArrowUp => Some(arrow(b'A')),
        Key::ArrowDown => Some(arrow(b'B')),
        Key::ArrowRight => Some(arrow(b'C')),
        Key::ArrowLeft => Some(arrow(b'D')),
        Key::Home => Some(b"\x1b[H".to_vec()),
        Key::End => Some(b"\x1b[F".to_vec()),
        Key::Insert => Some(b"\x1b[2~".to_vec()),
        Key::Delete => Some(b"\x1b[3~".to_vec()),
        Key::PageUp => Some(b"\x1b[5~".to_vec()),
        Key::PageDown => Some(b"\x1b[6~".to_vec()),
        Key::F1 => Some(b"\x1bOP".to_vec()),
        Key::F2 => Some(b"\x1bOQ".to_vec()),
        Key::F3 => Some(b"\x1bOR".to_vec()),
        Key::F4 => Some(b"\x1bOS".to_vec()),
        Key::F5 => Some(b"\x1b[15~".to_vec()),
        Key::F6 => Some(b"\x1b[17~".to_vec()),
        Key::F7 => Some(b"\x1b[18~".to_vec()),
        Key::F8 => Some(b"\x1b[19~".to_vec()),
        Key::F9 => Some(b"\x1b[20~".to_vec()),
        Key::F10 => Some(b"\x1b[21~".to_vec()),
        Key::F11 => Some(b"\x1b[23~".to_vec()),
        Key::F12 => Some(b"\x1b[24~".to_vec()),
        _ => None,
    }
}

fn map_color(c: vt100::Color, is_fg: bool, bold: bool) -> Color32 {
    match c {
        vt100::Color::Default => {
            if is_fg {
                FG_DEFAULT
            } else {
                BG_DEFAULT
            }
        }
        vt100::Color::Rgb(r, g, b) => Color32::from_rgb(r, g, b),
        vt100::Color::Idx(mut idx) => {
            if is_fg && bold && idx < 8 {
                idx += 8;
            }
            ansi_256(idx)
        }
    }
}

fn ansi_256(idx: u8) -> Color32 {
    const ANSI16: [(u8, u8, u8); 16] = [
        (36, 41, 47),    // 0 black
        (248, 81, 73),   // 1 red
        (63, 185, 80),   // 2 green
        (210, 153, 34),  // 3 yellow
        (88, 166, 255),  // 4 blue
        (188, 140, 255), // 5 magenta
        (57, 197, 207),  // 6 cyan
        (201, 209, 217), // 7 white
        (110, 118, 129), // 8 bright black
        (255, 123, 114), // 9 bright red
        (86, 211, 100),  // 10 bright green
        (227, 179, 65),  // 11 bright yellow
        (121, 192, 255), // 12 bright blue
        (210, 168, 255), // 13 bright magenta
        (86, 212, 221),  // 14 bright cyan
        (240, 246, 252), // 15 bright white
    ];
    if idx < 16 {
        let (r, g, b) = ANSI16[idx as usize];
        return Color32::from_rgb(r, g, b);
    }
    if idx < 232 {
        let n = idx - 16;
        let r = n / 36;
        let g = (n % 36) / 6;
        let b = n % 6;
        let comp = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
        return Color32::from_rgb(comp(r), comp(g), comp(b));
    }
    let v = 8 + (idx - 232) * 10;
    Color32::from_rgb(v, v, v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_key_handles_ctrl_shift_and_alt() {
        let ctrl = egui::Modifiers {
            ctrl: true,
            ..Default::default()
        };
        assert_eq!(encode_key(Key::C, ctrl, false), Some(vec![0x03]));

        let ctrl_shift = egui::Modifiers {
            ctrl: true,
            shift: true,
            ..Default::default()
        };
        assert_eq!(encode_key(Key::C, ctrl_shift, false), None);

        let alt = egui::Modifiers {
            alt: true,
            ..Default::default()
        };
        assert_eq!(encode_key(Key::B, alt, false), Some(vec![0x1b, b'b']));
    }
}

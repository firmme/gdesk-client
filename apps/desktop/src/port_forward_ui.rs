//! TCP forward port mapping UI: presets, manual start/stop, loopback address copy, live telemetry & categorized errors.
use crate::{
    files,
    port_forward::{PortCmd, PortPreset, PortSessionState, RuleStatus},
};
use eframe::egui::{self, Color32, RichText, Stroke};
use std::sync::{Arc, Mutex, atomic::Ordering};

fn stroke(w: f32, color: Color32) -> Stroke {
    Stroke::new(w, color)
}

pub struct PortForwardView {
    editing_id: Option<String>,
    name: String,
    local_port: String,
    remote_host: String,
    remote_port: String,
    form_error: Option<String>,
    notice: Option<String>,
}

impl Default for PortForwardView {
    fn default() -> Self {
        Self {
            editing_id: None,
            name: String::new(),
            local_port: String::new(),
            remote_host: "127.0.0.1".into(),
            remote_port: String::new(),
            form_error: None,
            notice: None,
        }
    }
}

impl PortForwardView {
    fn reset_form(&mut self) {
        self.editing_id = None;
        self.name.clear();
        self.local_port.clear();
        self.remote_host = "127.0.0.1".into();
        self.remote_port.clear();
        self.form_error = None;
    }

    fn parse_form(&mut self) -> Option<PortPreset> {
        let local_str = self.local_port.trim();
        let local_port: u16 = if local_str.is_empty() {
            0
        } else {
            match local_str.parse::<u16>() {
                Ok(p) => p,
                Err(_) => {
                    self.form_error = Some("本地端口须为 0–65535（留空或填 0 表示自动分配）".into());
                    return None;
                }
            }
        };
        let remote_host = self.remote_host.trim();
        if remote_host.is_empty()
            || remote_host.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            self.form_error = Some("请输入有效的被控端目标主机（如 127.0.0.1）".into());
            return None;
        }
        let Ok(remote_port @ 1..) = self.remote_port.trim().parse::<u16>() else {
            self.form_error = Some("被控端目标端口须为 1–65535".into());
            return None;
        };
        let name = self.name.trim();
        let final_name = if name.is_empty() {
            format!("TCP {remote_host}:{remote_port}")
        } else {
            name.to_owned()
        };
        self.form_error = None;
        Some(PortPreset {
            id: self
                .editing_id
                .clone()
                .unwrap_or_else(|| protocol::token()[..16].to_owned()),
            name: final_name,
            local_port,
            remote_host: remote_host.to_owned(),
            remote_port,
        })
    }

    pub fn show(&mut self, ui: &mut egui::Ui, session: &Arc<Mutex<PortSessionState>>) {
        let (ready, incompatible, disconnected, policy_summary, rules, cmd_tx) = {
            let st = session.lock().unwrap();
            (
                st.ready,
                st.incompatible.clone(),
                st.disconnected.clone(),
                st.policy_summary.clone(),
                st.rules.clone(),
                st.cmd_tx.clone(),
            )
        };

        ui.horizontal_wrapped(|ui| {
            ui.heading("TCP 正向端口映射");
            ui.weak("主控端本地监听 (127.0.0.1) → 被控端可访问的目标");
        });
        ui.weak(
            "默认仅监听本机回环地址，不开放公网监听，不包含反向映射、UDP 或 SOCKS。断线或撤销授权后立即关闭本地监听，不静默恢复。",
        );
        if !policy_summary.is_empty() {
            ui.weak(&policy_summary);
        }

        if let Some(msg) = &incompatible {
            ui.add_space(6.0);
            egui::Frame::new()
                .fill(Color32::from_rgb(255, 236, 236))
                .stroke(stroke(1.0, Color32::from_rgb(209, 67, 67)))
                .corner_radius(6.0)
                .inner_margin(8.0)
                .show(ui, |ui| {
                    ui.colored_label(Color32::from_rgb(160, 28, 28), msg);
                });
            return;
        }

        if let Some(msg) = &disconnected {
            ui.add_space(6.0);
            egui::Frame::new()
                .fill(Color32::from_rgb(255, 244, 229))
                .stroke(stroke(1.0, Color32::from_rgb(214, 145, 44)))
                .corner_radius(6.0)
                .inner_margin(8.0)
                .show(ui, |ui| {
                    ui.colored_label(Color32::from_rgb(143, 86, 0), msg);
                });
        } else if !ready {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("正在连接远端端口映射服务…");
            });
        }

        ui.separator();

        // Preset Editor Card
        egui::Frame::new()
            .fill(Color32::from_rgb(246, 249, 253))
            .stroke(stroke(1.0, Color32::from_rgb(218, 226, 237)))
            .corner_radius(8.0)
            .inner_margin(10.0)
            .show(ui, |ui| {
                ui.strong(if self.editing_id.is_some() {
                    "编辑映射预设"
                } else {
                    "新建 TCP 正向映射预设"
                });
                ui.horizontal_wrapped(|ui| {
                    ui.label("名称");
                    crate::ui::edit_menu(
                        ui,
                        egui::TextEdit::singleline(&mut self.name)
                            .desired_width(140.0)
                            .hint_text("如：测试 HTTP 服务"),
                        false,
                    );
                    ui.label("主控端监听  127.0.0.1 :");
                    crate::ui::edit_menu(
                        ui,
                        egui::TextEdit::singleline(&mut self.local_port)
                            .desired_width(82.0)
                            .hint_text("自动(0)"),
                        false,
                    );
                    ui.strong("→");
                    ui.label("被控端目标");
                    crate::ui::edit_menu(
                        ui,
                        egui::TextEdit::singleline(&mut self.remote_host)
                            .desired_width(120.0)
                            .hint_text("127.0.0.1"),
                        false,
                    );
                    ui.label(":");
                    crate::ui::edit_menu(
                        ui,
                        egui::TextEdit::singleline(&mut self.remote_port)
                            .desired_width(78.0)
                            .hint_text("目标端口"),
                        false,
                    );
                });
                ui.horizontal_wrapped(|ui| {
                    let can_operate = ready && disconnected.is_none();
                    if ui
                        .add_enabled(can_operate, egui::Button::new("保存预设"))
                        .clicked()
                        && let Some(preset) = self.parse_form()
                        && let Some(tx) = &cmd_tx
                    {
                        let _ = tx.send(PortCmd::UpsertPreset(preset));
                        self.notice = Some("已保存预设（未自动启动）".into());
                        self.reset_form();
                    }
                    if ui
                        .add_enabled(
                            can_operate,
                            egui::Button::new(RichText::new("保存并启动").color(Color32::WHITE))
                                .fill(Color32::from_rgb(14, 100, 201)),
                        )
                        .clicked()
                        && let Some(preset) = self.parse_form()
                        && let Some(tx) = &cmd_tx
                    {
                        let id = preset.id.clone();
                        let _ = tx.send(PortCmd::UpsertPreset(preset));
                        let _ = tx.send(PortCmd::StartRule { rule_id: id });
                        self.notice = None;
                        self.reset_form();
                    }
                    if self.editing_id.is_some() && ui.button("取消编辑").clicked() {
                        self.reset_form();
                    }
                    if let Some(err) = &self.form_error {
                        ui.colored_label(Color32::from_rgb(185, 38, 48), err);
                    } else if let Some(note) = &self.notice {
                        ui.weak(note);
                    }
                });
            });

        ui.add_space(8.0);
        ui.strong(format!("映射列表与预设 ({})", rules.len()));

        if rules.is_empty() {
            ui.weak("暂无保存的端口映射预设。请在上方填写本地端口与被控端目标后保存或启动。");
            return;
        }

        let can_start = ready && disconnected.is_none();
        egui::ScrollArea::vertical()
            .id_salt("port_forward_rules")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for rule in &rules {
                    let is_running = matches!(rule.status, RuleStatus::Running { .. });
                    let is_authorizing = matches!(rule.status, RuleStatus::Authorizing);
                    let active_conns = rule.metrics.active_conns.load(Ordering::Relaxed);
                    let total_conns = rule.metrics.total_conns.load(Ordering::Relaxed);
                    let bytes_tx = rule.metrics.bytes_tx.load(Ordering::Relaxed);
                    let bytes_rx = rule.metrics.bytes_rx.load(Ordering::Relaxed);

                    egui::Frame::new()
                        .fill(Color32::WHITE)
                        .stroke(stroke(
                            1.0,
                            if is_running {
                                Color32::from_rgb(28, 152, 98)
                            } else if matches!(rule.status, RuleStatus::Error(_)) {
                                Color32::from_rgb(212, 80, 80)
                            } else {
                                Color32::from_rgb(218, 226, 236)
                            },
                        ))
                        .corner_radius(8.0)
                        .inner_margin(10.0)
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.strong(&rule.preset.name);
                                let (badge_text, badge_color) = match &rule.status {
                                    RuleStatus::Stopped => ("○ 已停止", Color32::GRAY),
                                    RuleStatus::Authorizing => {
                                        ("◌ 等待被控端确认…", Color32::from_rgb(180, 114, 0))
                                    }
                                    RuleStatus::Running { .. } => {
                                        ("● 映射运行中", Color32::from_rgb(13, 126, 87))
                                    }
                                    RuleStatus::Error(err) => {
                                        (err.label(), Color32::from_rgb(185, 38, 48))
                                    }
                                    RuleStatus::Disconnected(_) => {
                                        ("○ 已断线关闭", Color32::from_rgb(160, 75, 25))
                                    }
                                };
                                ui.colored_label(badge_color, badge_text);

                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if is_running || is_authorizing {
                                            if ui.button("停止").clicked()
                                                && let Some(tx) = &cmd_tx
                                            {
                                                let _ = tx.send(PortCmd::StopRule {
                                                    rule_id: rule.preset.id.clone(),
                                                });
                                            }
                                        } else {
                                            if ui.small_button("删除").clicked()
                                                && let Some(tx) = &cmd_tx
                                            {
                                                let _ = tx.send(PortCmd::DeletePreset {
                                                    rule_id: rule.preset.id.clone(),
                                                });
                                            }
                                            if ui.small_button("编辑").clicked() {
                                                self.editing_id = Some(rule.preset.id.clone());
                                                self.name = rule.preset.name.clone();
                                                self.local_port = if rule.preset.local_port == 0 {
                                                    String::new()
                                                } else {
                                                    rule.preset.local_port.to_string()
                                                };
                                                self.remote_host = rule.preset.remote_host.clone();
                                                self.remote_port =
                                                    rule.preset.remote_port.to_string();
                                                self.form_error = None;
                                            }
                                            if ui
                                                .add_enabled(can_start, egui::Button::new("启动"))
                                                .clicked()
                                                && let Some(tx) = &cmd_tx
                                            {
                                                let _ = tx.send(PortCmd::StartRule {
                                                    rule_id: rule.preset.id.clone(),
                                                });
                                            }
                                        }
                                    },
                                );
                            });

                            let local_display = match rule.status {
                                RuleStatus::Running { effective_port } => {
                                    format!("127.0.0.1:{effective_port}")
                                }
                                _ if rule.preset.local_port == 0 => "127.0.0.1:自动".into(),
                                _ => format!("127.0.0.1:{}", rule.preset.local_port),
                            };
                            let target_display =
                                format!("{}:{}", rule.preset.remote_host, rule.preset.remote_port);

                            ui.horizontal_wrapped(|ui| {
                                ui.monospace(format!(
                                    "主控端本地监听 {local_display}  →  被控端目标 {target_display}"
                                ));
                                if let RuleStatus::Running { effective_port } = rule.status {
                                    let addr = format!("127.0.0.1:{effective_port}");
                                    if ui.small_button("复制本地地址").clicked() {
                                        ui.ctx().copy_text(addr.clone());
                                        self.notice = Some(format!("已复制 {addr}"));
                                    }
                                }
                            });

                            ui.horizontal_wrapped(|ui| {
                                if let RuleStatus::Running { effective_port } = rule.status {
                                    ui.weak(format!("生效端口：{effective_port}"));
                                    ui.weak("·");
                                }
                                ui.weak(format!("活跃连接：{active_conns}（累计 {total_conns}）"));
                                ui.weak("·");
                                ui.weak(format!(
                                    "流量：↑ {} / ↓ {}",
                                    files::format_size(Some(bytes_tx)),
                                    files::format_size(Some(bytes_rx))
                                ));
                            });

                            if let RuleStatus::Error(err) = &rule.status {
                                ui.colored_label(
                                    Color32::from_rgb(185, 38, 48),
                                    format!("[{}] {}", err.label(), err.message),
                                );
                            } else if let RuleStatus::Disconnected(msg) = &rule.status {
                                ui.colored_label(Color32::from_rgb(160, 75, 25), msg);
                            }

                            if let Some(conn_err) = &rule.last_conn_error {
                                ui.colored_label(
                                    Color32::from_rgb(185, 38, 48),
                                    format!("最近连接错误 [{}]：{}", conn_err.label(), conn_err.message),
                                );
                            }
                        });
                    ui.add_space(4.0);
                }
            });
    }
}

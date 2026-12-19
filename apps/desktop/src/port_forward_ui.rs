//! TCP forward port mapping UI: presets, manual start/stop, loopback address copy, live telemetry & categorized errors.
use crate::{
    files,
    port_forward::{ListenScope, PortCmd, PortPreset, PortSessionState, RuleStatus},
};
use eframe::egui::{self, Color32, RichText, Stroke};
use std::sync::{Arc, Mutex, atomic::Ordering};

fn stroke(w: f32, color: Color32) -> Stroke {
    Stroke::new(w, color)
}

const COMMON_PRESETS: [(&str, u16, u16); 7] = [
    ("SSH", 2222, 22),
    ("远程桌面 (RDP)", 13389, 3389),
    ("macOS 屏幕共享 (VNC)", 15900, 5900),
    ("HTTP", 8080, 80),
    ("HTTPS", 8443, 443),
    ("开发服务", 13000, 3000),
    ("开发服务", 18080, 8080),
];

pub struct PortForwardView {
    editing_id: Option<String>,
    name: String,
    local_port: String,
    listen_scope: ListenScope,
    remote_host: String,
    remote_port: String,
    form_error: Option<String>,
    notice: Option<String>,
    pending_start: Option<(PortPreset, bool)>,
}

impl Default for PortForwardView {
    fn default() -> Self {
        Self {
            editing_id: None,
            name: String::new(),
            local_port: String::new(),
            listen_scope: ListenScope::Loopback,
            remote_host: "127.0.0.1".into(),
            remote_port: String::new(),
            form_error: None,
            notice: None,
            pending_start: None,
        }
    }
}

impl PortForwardView {
    fn reset_form(&mut self) {
        self.editing_id = None;
        self.name.clear();
        self.local_port.clear();
        self.listen_scope = ListenScope::Loopback;
        self.remote_host = "127.0.0.1".into();
        self.remote_port.clear();
        self.form_error = None;
    }

    fn fill_common_preset(&mut self, (name, local_port, remote_port): (&str, u16, u16)) {
        // Quick fill is a form action, not a command for the running session.
        self.name = name.into();
        if name == "开发服务" {
            self.name.push_str(&format!(" {remote_port}"));
        }
        self.local_port = local_port.to_string();
        self.listen_scope = ListenScope::Loopback;
        self.remote_host = "127.0.0.1".into();
        self.remote_port = remote_port.to_string();
        self.form_error = None;
        self.notice = Some("已填入，可修改；尚未保存或启动。".into());
    }

    fn parse_form(&mut self) -> Option<PortPreset> {
        let local_str = self.local_port.trim();
        let local_port: u16 = if local_str.is_empty() {
            0
        } else {
            match local_str.parse::<u16>() {
                Ok(p) => p,
                Err(_) => {
                    self.form_error =
                        Some("本地端口须为 0–65535（留空或填 0 表示自动分配）".into());
                    return None;
                }
            }
        };
        let remote_host = self.remote_host.trim();
        if remote_host.is_empty()
            || remote_host
                .chars()
                .any(|c| c.is_whitespace() || c.is_control())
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
            listen_scope: self.listen_scope,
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

        ui.heading("端口映射");
        ui.weak("通过本机端口访问远端 TCP 服务。关闭窗口后，运行中的映射会继续工作。");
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
                ui.horizontal_wrapped(|ui| {
                    ui.strong(if self.editing_id.is_some() {
                        "编辑映射预设"
                    } else {
                        "新建 TCP 正向映射预设"
                    });
                    if self.editing_id.is_none() {
                        egui::ComboBox::from_id_salt("common_tcp_presets")
                            .selected_text("常用预设")
                            .show_ui(ui, |ui| {
                                for preset @ (name, local_port, remote_port) in COMMON_PRESETS {
                                    let label = format!("{name}  {local_port} → {remote_port}");
                                    if ui.selectable_label(false, label).clicked() {
                                        self.fill_common_preset(preset);
                                        ui.close();
                                    }
                                }
                            });
                    }
                });
                ui.set_min_width(ui.available_width());
                ui.add_space(4.);
                egui::Grid::new("port_preset_form")
                    .num_columns(2)
                    .spacing([18., 8.])
                    .min_col_width(72.)
                    .show(ui, |ui| {
                        ui.label("名称");
                        crate::ui::edit_menu(ui,
                            egui::TextEdit::singleline(&mut self.name)
                                .desired_width(260.).hint_text("例如：远程 HTTP 服务"), false);
                        ui.end_row();

                        ui.label("本地监听");
                        ui.horizontal(|ui| {
                            ui.selectable_value(&mut self.listen_scope, ListenScope::Loopback, "本机");
                            ui.selectable_value(&mut self.listen_scope, ListenScope::AllInterfaces, "所有网卡");
                            ui.weak(format!("{}:", self.listen_scope.address()));
                            crate::ui::edit_menu(ui, egui::TextEdit::singleline(&mut self.local_port)
                                .desired_width(80.).hint_text("自动 (0)"), false);
                        });
                        ui.end_row();

                        ui.label("远端目标");
                        ui.horizontal(|ui| {
                            crate::ui::edit_menu(ui, egui::TextEdit::singleline(&mut self.remote_host)
                                .desired_width(168.).hint_text("127.0.0.1"), false);
                            ui.label(":");
                            crate::ui::edit_menu(ui, egui::TextEdit::singleline(&mut self.remote_port)
                                .desired_width(80.).hint_text("目标端口"), false);
                        });
                        ui.end_row();
                    });
                ui.add_space(8.);
                if self.listen_scope == ListenScope::AllInterfaces {
                    ui.colored_label(
                        Color32::from_rgb(148, 80, 0),
                        "所有 IPv4 网卡均可接入。能访问本机端口的其他设备也可使用此映射，请确认网络可信。",
                    );
                }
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
                        if preset.listen_scope == ListenScope::AllInterfaces {
                            self.pending_start = Some((preset, true));
                        } else {
                            let id = preset.id.clone();
                            let _ = tx.send(PortCmd::UpsertPreset(preset));
                            let _ = tx.send(PortCmd::StartRule { rule_id: id });
                            self.notice = None;
                            self.reset_form();
                        }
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
                                                self.listen_scope = rule.preset.listen_scope;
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
                                                if rule.preset.listen_scope == ListenScope::AllInterfaces {
                                                    self.pending_start = Some((rule.preset.clone(), false));
                                                } else {
                                                    let _ = tx.send(PortCmd::StartRule {
                                                        rule_id: rule.preset.id.clone(),
                                                    });
                                                }
                                            }
                                        }
                                    },
                                );
                            });

                            let local_address = rule.preset.listen_scope.address();
                            let local_display = match rule.status {
                                RuleStatus::Running { effective_port } => {
                                    format!("{local_address}:{effective_port}")
                                }
                                _ if rule.preset.local_port == 0 => format!("{local_address}:自动"),
                                _ => format!("{local_address}:{}", rule.preset.local_port),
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
                                    format!(
                                        "最近连接错误 [{}]：{}",
                                        conn_err.label(),
                                        conn_err.message
                                    ),
                                );
                            }
                        });
                    ui.add_space(4.0);
                }
            });
        if ready && disconnected.is_none() {
            if let Some((preset, save)) = self.pending_start.clone() {
                let mut confirm = false;
                let mut cancel = false;
                let response = egui::Modal::new(egui::Id::new("port-listen-all")).show(ui.ctx(), |ui| {
                    ui.heading("允许其他设备使用此映射？");
                    ui.label("监听所有网卡后，能访问主控端口的其他设备也能访问这个远端服务。");
                    ui.monospace(format!("0.0.0.0:{} → {}:{}", preset.local_port, preset.remote_host, preset.remote_port));
                    ui.horizontal(|ui| {
                        cancel = ui.button("取消").clicked();
                        confirm = ui.button("继续启动").clicked();
                    });
                });
                if confirm && let Some(tx) = &cmd_tx {
                    let rule_id = preset.id.clone();
                    if save {
                        let _ = tx.send(PortCmd::UpsertPreset(preset));
                        self.reset_form();
                    }
                    let _ = tx.send(PortCmd::StartRule { rule_id });
                    self.notice = None;
                }
                if confirm || cancel || response.should_close() {
                    self.pending_start = None;
                }
            }
        } else {
            self.pending_start = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_presets_fill_editable_loopback_targets() {
        let mut view = PortForwardView::default();
        for (name, local, remote) in COMMON_PRESETS {
            view.form_error = Some("old error".into());
            view.remote_host = "old-target".into();
            view.listen_scope = ListenScope::AllInterfaces;
            view.fill_common_preset((name, local, remote));
            assert_eq!(view.editing_id, None);
            assert_eq!(view.form_error, None);
            let preset = view.parse_form().unwrap();
            assert_eq!(preset.local_port, local);
            assert_eq!(preset.listen_scope, ListenScope::Loopback);
            assert_eq!(preset.remote_host, "127.0.0.1");
            assert_eq!(preset.remote_port, remote);
            assert!(preset.name.starts_with(name));
        }
        view.local_port = "2444".into();
        view.listen_scope = ListenScope::AllInterfaces;
        let edited = view.parse_form().unwrap();
        assert_eq!(edited.local_port, 2444);
        assert_eq!(edited.listen_scope, ListenScope::AllInterfaces);
    }
}

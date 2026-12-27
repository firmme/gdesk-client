use crate::{Shared, kind_name, tools::PanelRef};
use eframe::egui;
use protocol::{ConnectionRecord, Device, FeishuChange, FeishuPrefs, FeishuWebhook, Msg};
use tokio::sync::mpsc;

#[derive(Default)]
pub struct Model {
    pub supported: bool,
    pub records: Option<Vec<ConnectionRecord>>,
    pub feishu_configured: Option<bool>,
    pub feishu_toggle_supported: bool,
    pub feishu_prefs: Option<FeishuPrefs>,
    pub feishu_status: String,
}

pub struct Opened {
    pub sid: String,
    pub tx: mpsc::Sender<Msg>,
}

pub async fn opened(panel: &PanelRef) {
    let event = panel.lock().unwrap().opened.take();
    if let Some(event) = event {
        // Ordinary path is instantaneous; a full or disconnected coordinator must
        // never stall media/input or hold up a user's connection.
        let _ = event.tx.try_send(Msg::ConnectionOpened(event.sid));
    }
}

fn stamp(unix: i64) -> String {
    let local = time::OffsetDateTime::from_unix_timestamp(unix)
        .ok()
        .and_then(|instant| {
            let offset = time::UtcOffset::local_offset_at(instant).ok()?;
            instant.checked_to_offset(offset)
        });
    match local {
        Some(d) => format!(
            "{} {:02}:{:02}:{:02}",
            d.date(),
            d.hour(),
            d.minute(),
            d.second()
        ),
        None => "未知".into(),
    }
}

pub fn presence(device: &Device) -> Option<String> {
    if device.online {
        return None;
    }
    let activity = device
        .last_seen
        .map(|at| format!("最后活动：{}", stamp(at)));
    let address = device
        .last_ip
        .as_deref()
        .filter(|ip| !ip.trim().is_empty())
        .map(|ip| format!("IP：{ip}"));
    match (activity, address) {
        (Some(at), Some(ip)) => Some(format!("{at} · {ip}")),
        (at, ip) => at.or(ip),
    }
}

#[cfg(test)]
mod display_tests {
    use super::*;

    #[test]
    fn online_presence_is_hidden_and_absent_offline_fields_are_not_shown() {
        let mut device = Device {
            id: "fixture".into(),
            name: "fixture".into(),
            online: true,
            machine: None,
            role: None,
            last_seen: Some(1_767_225_600),
            last_ip: Some("192.0.2.10".into()),
            app_version: None,
            form_factor: None,
            permissions: None, desktop_session: None,
        };
        assert!(presence(&device).is_none());
        device.online = false;
        let both = presence(&device).unwrap();
        assert!(both.starts_with("最后活动：") && both.ends_with("IP：192.0.2.10"));
        device.last_seen = None;
        assert_eq!(presence(&device).as_deref(), Some("IP：192.0.2.10"));
        device.last_ip = None;
        assert!(presence(&device).is_none());
    }

    #[test]
    fn audit_formats_the_viewers_local_time_instead_of_utc() {
        let winter = 1_767_225_600; // 2026-01-01 00:00 UTC
        let summer = 1_782_864_000; // 2026-07-01 00:00 UTC
        let as_local = stamp(winter);
        assert!(!as_local.contains("UTC"));
        assert_eq!(stamp(i64::MAX), "未知");
        #[cfg(unix)]
        if std::env::var("TZ").as_deref() == Ok("America/Los_Angeles") {
            assert_eq!(as_local, "2025-12-31 16:00:00");
            assert_eq!(stamp(summer), "2026-06-30 17:00:00");
        }
        let _ = summer;
    }
}

pub fn settings(ui: &mut egui::Ui, state: &Shared, tx: &mpsc::Sender<Msg>) {
    let (logged_in, supported, records) = {
        let m = state.lock().unwrap();
        (m.user.is_some(), m.audit.supported, m.audit.records.clone())
    };
    if !logged_in {
        ui.weak("登录后查看本账号最近 30 天连接。");
        return;
    }
    if !supported {
        ui.weak("服务器暂不支持连接记录。");
        return;
    }
    if ui.button("刷新记录").clicked() && tx.try_send(Msg::GetConnectionAudit).is_err() {
        ui.weak("连接忙，请重试。");
    }
    let Some(records) = &records else {
        ui.weak("正在加载或点击刷新查看最近 20 条连接。");
        return;
    };
    if records.is_empty() {
        ui.weak("暂无连接记录。");
    }
    egui::ScrollArea::vertical()
        .id_salt("connection_history")
        .max_height(320.)
        .show(ui, |ui| {
            for c in records {
                let status = match (c.opened, c.ended) {
                    (Some(_), Some(_)) => "已结束",
                    (Some(_), None) => "已打开",
                    (None, Some(_)) => "未确认打开",
                    (None, None) => "连接中",
                };
                ui.label(format!(
                    "{} → {} · {}",
                    c.caller,
                    c.target,
                    kind_name(c.kind)
                ));
                ui.weak(format!("{} · {}", stamp(c.started), status));
                ui.separator();
            }
        });
}

#[derive(Default)]
pub struct FeishuSettings {
    account: Option<i64>,
    input: String,
    banner: String,
    confirm_remove: bool,
}

impl FeishuSettings {
    pub fn show(&mut self, ui: &mut egui::Ui, state: &Shared, tx: &mpsc::Sender<Msg>) {
        let (user_opt, online, supported, modern, feishu_prefs, feishu_configured, feishu_status) = {
            let m = state.lock().unwrap();
            (
                m.user,
                m.online,
                m.audit.supported,
                m.audit.feishu_toggle_supported,
                m.audit.feishu_prefs,
                m.audit.feishu_configured,
                m.audit.feishu_status.clone(),
            )
        };
        if self.account != user_opt || !online || !supported {
            self.account = user_opt;
            self.input.clear();
            self.banner.clear();
            self.confirm_remove = false;
        }
        let Some(user) = user_opt else {
            ui.weak("登录后为此账号设置通知。");
            return;
        };
        if !online || !supported {
            ui.weak("连接的服务器暂不支持飞书通知。");
            return;
        }
        ui.weak("同账号共享通知设置");
        let mut change = None;
        ui.horizontal_wrapped(|ui| {
            if modern {
                if let Some(prefs) = feishu_prefs {
                    let mut enabled = prefs.enabled;
                    if ui
                        .add_enabled(
                            prefs.has_webhook,
                            egui::Checkbox::new(&mut enabled, "飞书通知"),
                        )
                        .changed()
                    {
                        change = Some(Msg::ChangeFeishu {
                            user,
                            change: FeishuChange::Enable(enabled),
                        });
                    }
                    if !prefs.has_webhook {
                        ui.weak("先添加 Webhook，再开启");
                    } else if ui.button("移除 Webhook…").clicked() {
                        self.confirm_remove = true;
                    }
                } else {
                    ui.weak("正在读取账号设置…");
                }
                if ui.button("刷新状态").clicked()
                    && tx.try_send(Msg::SubscribeFeishu { user }).is_err()
                {
                    self.banner = "连接忙，请重试。".into();
                }
            } else {
                ui.label(match feishu_configured {
                    Some(true) => "已开启",
                    Some(false) => "未设置",
                    None => "未读取",
                });
                if ui.button("读取状态").clicked() && tx.try_send(Msg::GetConnectionAudit).is_err()
                {
                    self.banner = "连接忙，请重试。".into();
                }
                if feishu_configured == Some(true)
                    && ui.button("关闭并移除 Webhook…").clicked()
                {
                    self.confirm_remove = true;
                }
            }
        });
        if !modern {
            ui.weak("服务器版本较旧，不支持保留 Webhook 的开关。");
        }
        if self.confirm_remove {
            ui.horizontal_wrapped(|ui| {
                ui.label("移除此账号保存的 Webhook？");
                if ui.button("取消").clicked() {
                    self.confirm_remove = false;
                }
                if ui.button("确认移除").clicked() {
                    self.confirm_remove = false;
                    change = Some(if modern {
                        Msg::ChangeFeishu {
                            user,
                            change: FeishuChange::Remove,
                        }
                    } else {
                        Msg::SetFeishuWebhook {
                            user,
                            webhook: FeishuWebhook(None),
                        }
                    });
                }
            });
        }
        ui.horizontal_wrapped(|ui| {
            crate::ui::edit_menu(
                ui,
                egui::TextEdit::singleline(&mut self.input)
                    .desired_width(280.)
                    .char_limit(180)
                    .hint_text("飞书自定义机器人 Webhook")
                    .password(true),
                true,
            );
            if ui
                .add_enabled(
                    !self.input.trim().is_empty(),
                    egui::Button::new("保存 Webhook"),
                )
                .clicked()
            {
                let webhook = FeishuWebhook(Some(self.input.trim().to_owned()));
                change = Some(if modern {
                    Msg::ChangeFeishu {
                        user,
                        change: FeishuChange::Save(webhook),
                    }
                } else {
                    Msg::SetFeishuWebhook { user, webhook }
                });
            }
        });
        if let Some(message) = change {
            match tx.try_send(message) {
                Ok(()) => {
                    state.lock().unwrap().audit.feishu_status.clear();
                    self.input.clear();
                    self.banner.clear();
                }
                Err(_) => self.banner = "连接忙，请重试。".into(),
            }
        }
        if !self.banner.is_empty() {
            ui.weak(&self.banner);
        }
        if !feishu_status.is_empty() {
            ui.weak(&feishu_status);
        }
    }
}

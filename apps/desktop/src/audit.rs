use crate::{Shared, kind_name, tools::PanelRef};
use eframe::egui;
use protocol::{ConnectionRecord, Device, Msg};
use tokio::sync::mpsc;

#[derive(Default)]
pub struct Model {
    pub supported: bool,
    pub records: Option<Vec<ConnectionRecord>>,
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
    match time::OffsetDateTime::from_unix_timestamp(unix) {
        Ok(d) => format!(
            "{} {:02}:{:02}:{:02} UTC",
            d.date(),
            d.hour(),
            d.minute(),
            d.second()
        ),
        Err(_) => "未知".into(),
    }
}

pub fn presence(device: &Device) -> String {
    format!(
        "最后活动：{} · IP：{}",
        device.last_seen.map(stamp).unwrap_or_else(|| "未知".into()),
        device.last_ip.as_deref().unwrap_or("未知"),
    )
}

pub fn settings(ui: &mut egui::Ui, state: &Shared, tx: &mpsc::Sender<Msg>) {
    let m = state.lock().unwrap();
    if m.user.is_none() {
        ui.weak("登录后查看本账号最近 30 天连接。");
        return;
    }
    if !m.audit.supported {
        ui.weak("服务器暂不支持连接日志。");
        return;
    }
    if ui.button("刷新连接日志").clicked() && tx.try_send(Msg::GetConnectionAudit).is_err() {
        ui.weak("连接忙，请重试。");
    }
    let Some(records) = &m.audit.records else {
        ui.weak("点击刷新查看最近 20 条连接。");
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

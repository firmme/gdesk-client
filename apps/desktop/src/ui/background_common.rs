use crate::Shared;

const SETTINGS: &str = "keep-background.json";

fn decode(bytes: Option<&[u8]>) -> bool {
    // Keep an explicit opt-out from older releases. Fresh installations minimize to tray.
    bytes
        .and_then(|b| serde_json::from_slice(b).ok())
        .unwrap_or(true)
}

pub(super) fn enabled() -> bool {
    decode(
        std::fs::read(crate::identity::home().join(SETTINGS))
            .ok()
            .as_deref(),
    )
}

pub(super) fn save(enabled: bool) -> anyhow::Result<()> {
    crate::preferences::save(SETTINGS, &enabled)
}

pub(super) fn autostart_settings(
    ui: &mut eframe::egui::Ui,
    autostart: &mut bool,
) -> anyhow::Result<()> {
    if !crate::autostart::supported() {
        return Ok(());
    }
    let mut enabled = *autostart;
    let label = if cfg!(target_os = "macos") {
        "开机自动启动（隐藏到菜单栏）"
    } else {
        "开机自动启动（隐藏到系统托盘）"
    };
    if ui.checkbox(&mut enabled, label).changed() {
        crate::autostart::set_enabled(enabled)?;
        *autostart = enabled;
    }
    let hint = if cfg!(target_os = "macos") {
        "登录系统后自动在后台启动客户端，默认关闭。"
    } else {
        "登录 Windows 后自动在后台启动客户端，默认关闭。"
    };
    ui.weak(hint);
    Ok(())
}

/// Read on menu opening, not from a periodic render: a hidden viewport may not repaint.
pub(super) fn status(model: &Shared) -> String {
    let Ok(m) = model.try_lock() else {
        return "GDesk 正在运行".into();
    };
    if m.controller.is_some() {
        "正在共享本机".into()
    } else if !m.sessions.is_empty() {
        format!("{} 个活动会话", m.sessions.len())
    } else if m.online {
        "客户端在线".into()
    } else {
        "客户端离线".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn close_defaults_to_tray_and_preserves_an_explicit_preference() {
        assert!(decode(None));
        assert!(decode(Some(b"true")));
        assert!(!decode(Some(b"false")));
    }

    #[test]
    fn menu_status_uses_the_live_model_even_when_the_window_is_hidden() {
        let model = Shared::default();
        assert_eq!(status(&model), "客户端离线");
        model.lock().unwrap().online = true;
        assert_eq!(status(&model), "客户端在线");
        model
            .lock()
            .unwrap()
            .sessions
            .insert("a".into(), "x".into());
        assert_eq!(status(&model), "1 个活动会话");
        model.lock().unwrap().controller = Some(("a".into(), "test".into()));
        assert_eq!(status(&model), "正在共享本机");
    }
}

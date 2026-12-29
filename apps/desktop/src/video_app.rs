use super::*;
#[cfg(target_os = "macos")]
use mac::WindowInput;
use protocol::app_window::{UnlockChoice, UnlockStatus, Viewport, AppWindow, CatalogError, DesktopState, Hello, MAX_WINDOWS, Offer, Ready, Selection, VERSION};

pub(crate) fn app_desktop_state() -> DesktopState {
    #[cfg(windows)]
    {
        crate::desktop::app_desktop_state()
    }
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn uh_app_desktop_state() -> u8;
        }
        match unsafe { uh_app_desktop_state() } {
            1 => DesktopState::Ready,
            2 => DesktopState::Locked,
            _ => DesktopState::Unknown,
        }
    }
}

#[derive(Debug)]
pub(crate) struct AppDesktopUnavailable {
    pub state: DesktopState,
    message: String,
}

impl std::fmt::Display for AppDesktopUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "远程应用：{}", self.message)
    }
}

impl std::error::Error for AppDesktopUnavailable {}

fn desktop_unavailable() -> Option<CatalogError> {
    let state = app_desktop_state();
    let error = match state {
        DesktopState::Ready => return None,
        DesktopState::Locked => "远端已锁屏，请先解锁。",
        DesktopState::Unknown => "无法确认远端用户桌面状态。请检查设备是否已登录、切回用户桌面并运行 GDesk。",
    };
    Some(CatalogError {
        error: error.into(),
        desktop_state: Some(state),
    })
}

async fn reply_error(mut tx: quinn::SendStream, error: CatalogError) -> Result<()> {
    write(&mut tx, &error).await?;
    tx.finish()?;
    let _ = timeout(Duration::from_secs(5), tx.stopped()).await;
    Ok(())
}

fn notify(p: &PanelRef) {
    let repaint = p.lock().unwrap().repaint.clone();
    if let Some((ctx, id)) = repaint {
        ctx.request_repaint_of(id);
    }
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum AppReply<T> {
    Value(T),
    Error(CatalogError),
}

async fn app_reply<T: serde::de::DeserializeOwned>(
    stream: &mut quinn::RecvStream,
    description: &str,
) -> Result<T> {
    match timeout(Duration::from_secs(70), read::<AppReply<T>>(stream)).await {
        Ok(Ok(AppReply::Value(value))) => Ok(value),
        Ok(Ok(AppReply::Error(CatalogError { error, desktop_state }))) => {
            let error: String = error
                .chars()
                .filter(|c| !c.is_control())
                .take(180)
                .collect();
            if let Some(state @ (DesktopState::Locked | DesktopState::Unknown)) = desktop_state {
                return Err(AppDesktopUnavailable { state, message: error }.into());
            }
            anyhow::bail!("远程应用：{error}");
        }
        Ok(Err(_)) => anyhow::bail!("远程应用：未收到{description}，请检查被控端版本和采集权限。"),
        Err(_) => anyhow::bail!("远程应用：等待{description}超时。"),
    }
}

pub(crate) async fn scan_app_catalog(
    c: &Connection,
    mode: Settings,
) -> Result<protocol::app_window::Catalog> {
    use protocol::app_window::{Catalog, MAX_SCAN_APPS, MAX_ICON_BYTES};
    let (mut tx, mut stream) = c.open_bi().await?;
    let mut hello = Hello::scan(mode);
    hello.full_catalog = true;
    write(&mut tx, &hello).await?;
    let _: Result<_, _> = tx.finish();
    let mut catalog: Catalog = app_reply(&mut stream, "应用列表").await?;
    anyhow::ensure!(
        catalog.single_app == VERSION && catalog.apps.len() <= MAX_SCAN_APPS,
        "远程应用：应用列表格式不受支持。"
    );
    let mut seen = std::collections::HashSet::new();
    catalog.apps.retain_mut(|app| {
        app.name = app
            .name
            .chars()
            .filter(|c| !c.is_control())
            .take(120)
            .collect();
        app.icon_png = app
            .icon_png
            .take()
            .filter(|s| s.len() <= MAX_ICON_BYTES * 2);
        app.id.len() == 64
            && app
                .id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            && !app.name.trim().is_empty()
            && seen.insert(app.id.clone())
    });
    catalog
        .apps
        .sort_by_cached_key(|app| app.name.to_lowercase());
    Ok(catalog)
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum OpenAppReply {
    Ready(Ready),
    Choose(Offer),
}

async fn choose_window(
    c: &Connection,
    p: &PanelRef,
    rx: &mut mpsc::UnboundedReceiver<Action>,
    tx: &mut quinn::SendStream,
    input: &mut quinn::RecvStream,
    mut offer: Offer,
) -> Result<Option<Ready>> {
    anyhow::ensure!(
        offer.single_app == VERSION && offer.windows.len() <= MAX_WINDOWS,
        "远程应用：窗口列表格式不受支持。"
    );
    offer.art.truncate(protocol::app_window::MAX_WINDOW_ART);
    let windows = &offer.windows;
    offer.art.retain(|art| windows.iter().any(|w| w.id == art.id && w.pid == art.pid));
    for art in &mut offer.art { art.sanitize(); }
    p.lock().unwrap().app_windows = Some(offer.clone());
    notify(p);
    if offer.async_art { window_picker::request(c, window_picker::INITIAL).await?; }
    let selection = loop {
        tokio::select! {
            action = rx.recv() => match action {
                Some(Action::ChooseAppWindow(selection)) if offer.accepts(selection) => break selection,
                Some(_) => {},
                None => return Ok(None),
            },
            stopped = tx.stopped() => {
                stopped?;
                anyhow::bail!("远程应用：窗口列表已失效，请重新连接。");
            },
        }
    };
    write(tx, &selection).await?;
    if offer.async_art { window_picker::request(c, 0).await?; }
    p.lock().unwrap().app_windows = None;
    notify(p);
    Ok(Some(app_reply(input, "所选窗口").await?))
}

pub(super) async fn wait_for_unlock(
    tx: &mut quinn::SendStream,
    input: &mut quinn::RecvStream,
    state: impl Fn() -> DesktopState,
) -> Result<UnlockChoice> {
    let mut ready_since = None;
    let deadline = Instant::now() + Duration::from_secs(120);
    while Instant::now() < deadline {
        write(tx, &UnlockStatus { awaiting_unlock: true }).await?;
        let choice: UnlockChoice = timeout(Duration::from_secs(8), read(input)).await??;
        if choice == UnlockChoice::RemoteDesktop { return Ok(choice); }
        if state() == DesktopState::Ready {
            if ready_since.get_or_insert_with(Instant::now).elapsed() >= Duration::from_millis(350) {
                write(tx, &UnlockStatus { awaiting_unlock: false }).await?;
                return Ok(UnlockChoice::Wait);
            }
        } else {
            ready_since = None;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    anyhow::bail!("远程应用：等待解锁超时。")
}

async fn initial_reply<T: serde::de::DeserializeOwned>(
    p: &PanelRef, rx: &mut mpsc::UnboundedReceiver<Action>,
    tx: &mut quinn::SendStream, input: &mut quinn::RecvStream,
    description: &str, allow_unlock: bool,
) -> Result<Option<T>> {
    loop {
        match app_reply::<Initial<T>>(input, description).await? {
            Initial::Response(value) => return Ok(Some(value)),
            Initial::Unlock(status) => {
                anyhow::ensure!(allow_unlock, "远程应用：不能重复进入解锁界面。");
                p.lock().unwrap().app_waiting_unlock = status.awaiting_unlock;
                notify(p);
                if !status.awaiting_unlock { return Ok(Some(app_reply(input, description).await?)); }
                let choice = tokio::select! {
                    action = rx.recv() => match action {
                        Some(Action::UnlockAppDesktop) => UnlockChoice::RemoteDesktop,
                        Some(_) => UnlockChoice::Wait,
                        None => return Ok(None),
                    },
                    _ = tokio::time::sleep(Duration::from_millis(350)) => UnlockChoice::Wait,
                };
                write(tx, &choice).await?;
                if choice == UnlockChoice::RemoteDesktop {
                    tx.finish()?;
                    let mut panel = p.lock().unwrap();
                    panel.app_waiting_unlock = false;
                    panel.app_switch_intent = panel.app_intent.take();
                    panel.app_window = false;
                    panel.view_only = panel.profile.watch;
                    panel.monitor_target = None;
                    return Ok(None);
                }
            }
        }
    }
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum Initial<T> {
    Unlock(UnlockStatus),
    Response(T),
}

pub(super) async fn view(
    c: &Connection,
    p: &PanelRef,
    rx: &mut mpsc::UnboundedReceiver<Action>,
) -> Result<()> {
    let (mut tx, mut input) = c.open_bi().await?;
    let (mode, intent) = {
        let mut panel = p.lock().unwrap();
        panel.view_only = true;
        (
            panel.profile.mode.unwrap_or_else(Settings::default),
            panel.app_intent.clone(),
        )
    };
    let allow_unlock = !p.lock().unwrap().app_parked;
    let (direct, viewport) = {
        let mut panel = p.lock().unwrap();
        (panel.direct_window.take(), panel.app_viewport)
    };
    let ready: Ready = if let Some(choice) = direct {
        let mut hello = Hello::new(mode);
        hello.hot_switch = true;
        hello.selection = Some(choice);
        hello.viewport = viewport;
        hello.focus_recovery = true;
        write(&mut tx, &hello).await?;
        match read::<AppReply<Ready>>(&mut input).await? {
            AppReply::Value(ready) => ready,
            AppReply::Error(error) => {
                let reason: String = error.error.chars().filter(|c| !c.is_control()).take(180).collect();
                let mut panel = p.lock().unwrap();
                panel.resume_desktop();
                panel.switch_notice = Some((Instant::now(), format!("已返回远程桌面：{reason}")));
                drop(panel);
                notify(p);
                return Ok(());
            }
        }
    } else if let Some(AppIntent::Open(id)) = intent {
        let mut hello = Hello::open(mode, id);
        hello.focus_recovery = true;
        hello.choose_on_open = true;
        hello.wait_for_unlock = allow_unlock;
        hello.hot_switch = true;
        hello.viewport = viewport;
        write(&mut tx, &hello).await?;
        let Some(reply) = initial_reply::<OpenAppReply>(p, rx, &mut tx, &mut input, "应用窗口", allow_unlock).await?
            else { return Ok(()); };
        match reply {
            OpenAppReply::Ready(ready) => ready,
            OpenAppReply::Choose(offer) => {
                let Some(ready) = choose_window(c, p, rx, &mut tx, &mut input, offer).await? else { return Ok(()); };
                ready
            }
        }
    } else {
        let mut hello = Hello::new(mode);
        hello.window_art = allow_unlock;
        hello.wait_for_unlock = allow_unlock;
        hello.hot_switch = true;
        hello.viewport = viewport;
        hello.focus_recovery = true;
        write(&mut tx, &hello).await?;
        let offer = if allow_unlock {
            let Some(offer) = initial_reply::<Offer>(p, rx, &mut tx, &mut input, "窗口列表", true).await?
                else { return Ok(()); };
            offer
        } else {
            // Consent is already complete. No further unlock negotiation.
            timeout(Duration::from_secs(30), app_reply(&mut input, "窗口列表")).await
                .map_err(|_| anyhow::anyhow!("远程应用：解锁后等待窗口列表超时。"))??
        };
        let Some(ready) = choose_window(c, p, rx, &mut tx, &mut input, offer).await? else { return Ok(()); };
        ready
    };
    anyhow::ensure!(
        ready.single_app == VERSION,
        "远程应用：不支持这个会话版本。"
    );
    let interactive = {
        let mut panel = p.lock().unwrap();
        panel.hot_switch = ready.hot_switch;
        panel.app_min_epoch = 0;
        panel.app_window_title = Some(if ready.virtual_display {
            format!("{} · 虚拟屏", ready.title)
        } else { ready.title });
        panel.app_window_interactive = ready.interactive;
        panel.app_text_input = ready.text_input;
        panel.app_focus_recovery = ready.focus_recovery;
        panel.live_app_mode = ready.live_mode;
        panel.audio_playback = ready.audio_playback;
        panel.video.blocked = ready.focus_recovery;
        panel.view_only = !ready.interactive || panel.profile.watch;
        panel.video.started = Some(Instant::now());
        panel.video.path = crate::net::PathBadge::from_remote(c.remote_address());
        panel.video.mode = mode;
        panel.video.rtt = c.rtt();
        !panel.view_only
    };
    let (motion, mut positions) = watch::channel(Position::default());
    let (app_motion, mut app_positions) = watch::channel((0u64, Position::default()));
    if interactive && ready.focus_recovery {
        p.lock().unwrap().app_motion = Some(app_motion);
    }
    if interactive && !ready.focus_recovery {
        p.lock().unwrap().motion = Some(motion);
    }
    notify(p);
    let send_input = async {
        let mut sound = None;
        loop {
            tokio::select! {
                action = rx.recv() => match action {
                    Some(a @ Action::Refresh) => write(&mut tx,&a).await?,
                    Some(a @ Action::Mode(_)) if ready.live_mode => write(&mut tx,&a).await?,
                    Some(a @ Action::SoundMode { enabled, .. }) if ready.audio_playback => {
                        if enabled != sound.is_some() { sound=enabled.then(|| crate::audio::Audio::start(c.clone(),true)); }
                        write(&mut tx,&a).await?;
                    }
                    Some(Action::Sound(enabled)) if ready.audio_playback => {
                        if enabled != sound.is_some() { sound=enabled.then(|| crate::audio::Audio::start(c.clone(),true)); }
                        write(&mut tx,&Action::SoundMode {enabled,both:false}).await?;
                    }
                    Some(Action::ListWindows(id)) if ready.hot_switch => window_picker::request(c, id).await?,
                    Some(a @ Action::SwitchWindow(_)) if ready.hot_switch => write(&mut tx, &a).await?,
                    Some(a @ Action::AppViewport(_)) if ready.hot_switch || ready.viewport_updates => write(&mut tx, &a).await?,
                    Some(a) if interactive && match &a {
                        Action::AppRecoverFocus => ready.focus_recovery,
                        Action::AppScoped { epoch, action } => ready.focus_recovery && *epoch != 0 && input_action(action),
                        _ => !ready.focus_recovery && input_action(&a),
                    } => write(&mut tx, &a).await?,
                    Some(_) => {},
                    None => return Ok(()),
                },
                value = app_positions.changed(), if interactive && ready.focus_recovery => {
                    value?;
                    let (epoch, pos) = *app_positions.borrow_and_update();
                    if epoch != 0 && !pos.relative {
                        write(&mut tx, &Action::AppScoped { epoch, action: Box::new(Action::Move(pos)) }).await?;
                    }
                }
                value = positions.changed(), if interactive && !ready.focus_recovery => {
                    value?;
                    let pos = *positions.borrow_and_update();
                    if !pos.relative && c.send_datagram(pos.packet()[..12].to_vec().into()).is_err() {
                        write(&mut tx, &Action::Move(pos)).await?;
                    }
                },
            }
        }
    };
    let replies = async {
        loop {
            let reply = read::<Reply>(&mut input).await?;
            if matches!(reply, Reply::AppEnded(true)) {
                if !ready.hot_switch { anyhow::bail!("所选应用窗口已关闭"); }
                p.lock().unwrap().resume_desktop();
                notify(p);
                return Ok::<(), anyhow::Error>(());
            }
            let mut panel = p.lock().unwrap();
            match reply {
                Reply::AppChanged(next, epoch) if ready.hot_switch && epoch > panel.app_min_epoch => {
                    panel.awaiting_switch = false;
                    panel.app_min_epoch = epoch;
                    panel.app_window_title = Some(if next.virtual_display {
                        format!("{} · 虚拟屏", next.title)
                    } else { next.title });
                    panel.switching = panel.video.actual.app_epoch.is_none_or(|e| e < epoch);
                    if panel.switching {
                        panel.frame = None;
                        panel.app_presented_epoch = None;
                    }
                    panel.video.blocked = true;
                }
                Reply::SwitchRejected => {
                    panel.switch_notice = Some((Instant::now(), "目标窗口无法切换，请重新选择。".into()));
                    panel.awaiting_switch = false;
                    panel.switching = false;
                }
                Reply::Cursor(shape) => panel.video.cursor = shape,
                Reply::Blocked(value) => panel.video.blocked = value,
                Reply::Delay(ms) => panel.video.delay_ms = Some(ms),
                Reply::CaptureIssue(issue) => {
                    panel.video.paused = true;
                    panel.video.pause_reason = Some(issue);
                    panel.frame = None;
                }
                Reply::Paused(false) => {
                    panel.video.paused = false;
                    panel.video.pause_reason = None;
                }
                _ => continue,
            }
            drop(panel);
            notify(p);
        }
    };
    tokio::select! { biased;
        res = replies => res, res = render(c,p) => res, res = send_input => res }?;
    while rx.try_recv().is_ok() {}
    Ok(())
}

#[test]
fn app_catalog_keeps_icons_after_first_96_and_limits_total_bytes() {
    let mut apps = vec![protocol::app_window::CatalogApp {
        id: "0".repeat(64),
        name: "Example".into(),
        icon_png: Some("aa".repeat(protocol::app_window::MAX_ICON_BYTES)),
    }; protocol::app_window::MAX_SCAN_APPS];
    catalog_icon_budget(&mut apps);
    assert!(apps[96].icon_png.is_some());
    assert!(apps.last().unwrap().icon_png.is_none());
    assert_eq!(apps.len(), protocol::app_window::MAX_SCAN_APPS);
    assert_eq!(apps.iter().filter_map(|a| a.icon_png.as_ref()).map(String::len).sum::<usize>(), 2 * 1024 * 1024);
}

fn catalog_icon_budget(apps: &mut [protocol::app_window::CatalogApp]) {
    let mut remaining: usize = 2 * 1024 * 1024;
    for app in apps {
        if let Some(icon) = &app.icon_png {
            if let Some(next) = remaining.checked_sub(icon.len()) {
                remaining = next;
            } else {
                app.icon_png = None;
            }
        }
    }
}

fn scoped_action(expected: u64, decoded: u64, blocked: bool, received: u64, action: &Action) -> bool {
    expected != 0 && !blocked && expected == decoded && expected == received && input_action(action)
}

fn input_action(a: &Action) -> bool {
    match a {
        Action::Move(p)
        | Action::Button(_, _, p)
        | Action::Wheel(_, p)
        | Action::Scroll(_, _, p) => !p.relative,
        Action::Key(..) | Action::Release => true,
        Action::AppText(text) => protocol::app_window::valid_app_text(text),
        _ => false,
    }
}

fn mode_for_window(mode: Settings, target: &AppWindow) -> Settings {
    let size = [target.width, target.height];
    let fit = mode
        .fit
        .unwrap_or_else(|| mode.preset(mode.size).fit.unwrap());
    Settings {
        fit: Some(fit.for_source(size[0], size[1])),
        source_size: Some(size),
        screen_index: None,
        monitor: None,
        relative_input: false,
        cursor_updates: mode.cursor_updates,
        target_cursor: cfg!(target_os = "macos") && (mode.target_cursor || (mode.cursor_updates && !mode.relative_input && !mode.independent_cursor)),
        app_epoch: None,
        app_dpi: None,
        app_viewport: None,
        app_media: true,
        ..mode
    }
}

fn limit_app_viewport(mut mode: Settings, viewport: Option<Viewport>) -> Settings {
    if let Some([width, height]) = viewport.and_then(Viewport::physical)
        && let Some(fit) = mode.fit
    {
        mode.fit = Some(Fit::viewport([width, height])
            .for_source(u32::from(fit.width), u32::from(fit.height)));
    }
    mode
}

pub(super) fn handoff_desktop_state() -> DesktopState {
    let state = app_desktop_state();
    #[cfg(windows)]
    if state == DesktopState::Ready && crate::service::is_host()
        && !crate::service::app_worker::unlocked_owner()
    {
        return DesktopState::Unknown;
    }
    state
}

pub(super) fn supports_same_connection() -> bool {
    #[cfg(windows)]
    if crate::service::is_host() {
        return crate::service::app_worker::configured();
    }
    true
}

pub(super) async fn host(
    c: &Connection,
    p: &PanelRef,
    tx: quinn::SendStream,
    input: quinn::RecvStream,
    hello: Hello<Settings>,
    owner_desktop: bool,
    #[cfg_attr(not(windows), allow(unused_variables))] handoff_log: Option<&Shared>,
) -> Result<()> {
    anyhow::ensure!(
        owner_desktop && hello.supported(),
        "远程应用：仅支持同一账号的设备。"
    );
    hello.settings.checked()?;
    if !matches!(hello.catalog, Some(protocol::app_window::CatalogRequest::Scan)) {
        // An app's viewport sizes its own window, never the primary desktop.
        crate::headless::prepare(None).await;
    }
    if let Some(error) = desktop_unavailable() {
        return reply_error(tx, error).await;
    }
    #[cfg(windows)]
    if crate::service::is_host() {
        if let Some(state) = handoff_log {
            crate::note(state, "远程应用切换：启动本地应用进程");
        }
        let worker = match crate::service::app_worker::connect().await {
            Ok(worker) => worker,
            Err(error) => {
                let reason = desktop_unavailable().unwrap_or_else(|| CatalogError {
                    error: error.to_string(),
                    desktop_state: None,
                });
                return reply_error(tx, reason).await;
            }
        };
        if let Some(state) = handoff_log {
            crate::note(state, "远程应用切换：本地应用进程已连接");
        }
        return worker.forward(c, p, tx, input, &hello, handoff_log).await;
    }
    host_inner(c, p, tx, input, hello, owner_desktop).await
}

use protocol::app_window::PickerUpdate;

pub(crate) async fn list_windows(tx: &mut quinn::SendStream) -> Result<()> {
    anyhow::ensure!(app_desktop_state() == DesktopState::Ready);
    #[cfg(windows)]
    let (listed, mut windows) = tokio::task::spawn_blocking(|| {
        use crate::app_window_windows::{list, picker_label};
        let listed = list()?;
        let windows = listed.iter().map(|w| AppWindow {
            id: w.id, pid: w.pid, title: picker_label(w), width: w.width, height: w.height,
        }).collect::<Vec<_>>();
        Ok::<_, anyhow::Error>((listed, windows))
    }).await??;
    #[cfg(target_os = "macos")]
    let mut windows = mac::app_windows().await?;
    sanitize_window_choices(&mut windows);
    anyhow::ensure!(app_desktop_state() == DesktopState::Ready);
    write(tx, &PickerUpdate::Windows(windows.clone())).await?;
    tx.set_priority(-4)?;
    // Keep native front-to-back ordering. Send small independent batches,
    // including icons for minimized windows where capture may be unavailable.
    #[cfg(windows)]
    let batches = listed.chunks(1);
    #[cfg(target_os = "macos")]
    let batches = windows.chunks(protocol::app_window::MAX_WINDOW_ART);
    for batch in batches {
        if app_desktop_state() != DesktopState::Ready { break; }
        #[cfg(windows)]
        let art = crate::app_window_windows::picker_art(batch.to_vec()).await;
        #[cfg(target_os = "macos")]
        let art = mac::picker_art(batch).await;
        if app_desktop_state() != DesktopState::Ready { break; }
        if !art.is_empty() { write(tx, &PickerUpdate::Art(art)).await?; }
    }
    Ok(())
}

pub(crate) async fn picker_catalog(tx: &mut quinn::SendStream) -> Result<()> {
    let max=protocol::app_window::MAX_SCAN_APPS;
    anyhow::ensure!(app_desktop_state() == DesktopState::Ready);
    #[cfg(windows)]
    let mut apps=tokio::task::spawn_blocking(move||crate::app_window_windows::scan_catalog(max)).await??;
    #[cfg(target_os="macos")]
    let mut apps=mac::list_apps(max).await?;
    apps.retain(|app|app.validate());
    apps.truncate(max);
    // The picker has its own QUIC stream. Bound artwork exactly as the
    // normal catalog does instead of stripping every actual application icon.
    catalog_icon_budget(&mut apps);
    write(tx,&PickerUpdate::Catalog(apps)).await?;
    Ok(())
}

async fn serve_picker(c: &Connection, id: u64) -> Result<()> {
    let mut tx = c.open_uni().await?;
    tx.write_u64(id).await?;
    let result = if handoff_desktop_state() != DesktopState::Ready {
        Err(anyhow::anyhow!("用户桌面不可用"))
    } else {
        #[cfg(windows)]
        if crate::service::is_host() {
            crate::service::app_worker::picker(&mut tx,id & window_picker::CATALOG_MASK != 0).await
        } else if id & window_picker::CATALOG_MASK != 0 {picker_catalog(&mut tx).await} else { list_windows(&mut tx).await }
        #[cfg(target_os = "macos")]
        if id & window_picker::CATALOG_MASK != 0 {picker_catalog(&mut tx).await} else {list_windows(&mut tx).await}
    };
    if result.is_err() { write(&mut tx, &PickerUpdate::Unavailable).await?; }
    tx.finish()?;
    Ok(())
}

pub(super) async fn picker(c: &Connection, caller: bool, p: &PanelRef) -> Result<()> {
    if caller {
        return window_picker::receive(c, |id, update| {
            let mut panel = p.lock().unwrap();
            if id == window_picker::INITIAL {
                if let Some(offer) = &mut panel.app_windows && let PickerUpdate::Art(items) = update {
                    offer.merge_art(items);
                    drop(panel);
                    notify(p);
                }
                return Ok(());
            }
            if id != panel.picker_id { return Ok(()); }
            match update {
                PickerUpdate::Windows(windows) => {
                    panel.picker = Some(Offer { single_app: VERSION, async_art: false, windows, art: vec![] });
                }
                PickerUpdate::Art(items) => {
                    if let Some(offer) = &mut panel.picker { offer.merge_art(items); }
                }
                PickerUpdate::Catalog(_) => {},
                PickerUpdate::Unavailable => panel.picker_error = true,
            }
            drop(panel);
            notify(p);
            Ok(())
        }).await;
    }
    let mut pending = None;
    loop {
        let mut input = match pending.take() {
            Some(input) => input,
            None => c.accept_uni().await?,
        };
        let Ok(id) = input.read_u64().await else { continue };
        if id == 0 { continue; }
        tokio::select! {
            _ = serve_picker(c, id) => {}
            next = c.accept_uni() => pending = Some(next?),
        }
    }
}

fn sanitize_window_choices(windows: &mut Vec<AppWindow>) {
    for window in windows.iter_mut() {
        window.title = window
            .title
            .chars()
            .filter(|c| !c.is_control())
            .take(192)
            .collect();
    }
    windows.retain(|w| {
        w.id != 0
            && w.pid != 0
            && (64..=8192).contains(&w.width)
            && (64..=8192).contains(&w.height)
            && !w.title.trim().is_empty()
    });
    windows.truncate(MAX_WINDOWS);
}

async fn offer_selection(
    tx: &mut quinn::SendStream,
    input: &mut quinn::RecvStream,
    offer: &Offer,
) -> Result<Selection> {
    write(tx, offer).await?;
    let selection: Selection = timeout(Duration::from_secs(120), read(input)).await??;
    anyhow::ensure!(offer.accepts(selection), "Invalid single-window selection");
    Ok(selection)
}

pub(crate) async fn host_inner(
    c: &Connection, p: &PanelRef, mut tx: quinn::SendStream, mut input: quinn::RecvStream,
    hello: Hello<Settings>, owner_desktop: bool,
) -> Result<()> {
    anyhow::ensure!(owner_desktop && hello.supported(), "Invalid scoped application request");
    use protocol::app_window::{Catalog, CatalogRequest, MAX_APPS, valid_catalog_id};
    if let Some(error) = desktop_unavailable() {
        return reply_error(tx, error).await;
    }
    let mode = hello.settings.checked()?;
    let request = hello.catalog;
    let focus_recovery = hello.focus_recovery;
    let viewport = hello.viewport.filter(Viewport::valid);
    let wants_art = hello.window_art;
    let catalog_limit = if hello.full_catalog { protocol::app_window::MAX_SCAN_APPS } else { MAX_APPS };
    if matches!(&request, Some(CatalogRequest::Scan)) {
        #[cfg(windows)]
        let inventory =
            tokio::task::spawn_blocking(move || crate::app_window_windows::scan_catalog(catalog_limit)).await?;
        #[cfg(target_os = "macos")]
        let inventory = mac::list_apps(catalog_limit).await;
        match inventory {
            Ok(mut apps) => {
                apps.retain(|app| app.validate());
                let truncated = apps.len() > catalog_limit;
                apps.truncate(catalog_limit);
                catalog_icon_budget(&mut apps);
                write(
                    &mut tx,
                    &Catalog {
                        single_app: VERSION,
                        apps,
                        truncated,
                    },
                )
                .await?;
            }
            Err(_) => {
                let error = desktop_unavailable().unwrap_or_else(|| CatalogError {
                    error: "无法读取被控端的应用目录，请检查被控设备是否已登录并在桌面运行 GDesk。".into(),
                    desktop_state: None,
                });
                return reply_error(tx, error).await;
            }
        }
        tx.finish()?;
        let _ = timeout(Duration::from_secs(5), tx.stopped()).await;
        return Ok(());
    }

    #[cfg(target_os = "macos")]
    if !crate::service::screen_access() {
        return reply_error(tx, CatalogError {
            error: "请在被控 Mac 的「诊断」中授予屏幕录制权限，并重新打开 GDesk。".into(),
            desktop_state: None,
        }).await;
    }
    let (target, _selected) = if let Some(CatalogRequest::Open { id }) = request {
        #[cfg(windows)]
        let result = if valid_catalog_id(&id) {
            tokio::task::spawn_blocking(move || crate::app_window_windows::open_app(&id)).await?
        } else {
            Err(anyhow::anyhow!("无效的应用标识。"))
        };
        #[cfg(target_os = "macos")]
        let result = if valid_catalog_id(&id) {
            mac::open_app(&id).await
        } else {
            Err(anyhow::anyhow!("无效的应用标识。"))
        };
        match result {
            #[cfg(windows)]
            Ok(window) => (
                AppWindow {
                    id: window.id,
                    pid: window.pid,
                    title: window.title.clone(),
                    width: window.width,
                    height: window.height,
                },
                window,
            ),
            #[cfg(windows)]
            Err(ref error) if hello.choose_on_open && error.is::<crate::app_window_windows::AmbiguousAppWindows>() => {
                let listed = &error.downcast_ref::<crate::app_window_windows::AmbiguousAppWindows>().unwrap().0;
                let mut windows = listed.iter().map(|w| AppWindow {
                    id: w.id, pid: w.pid, title: w.title.clone(), width: w.width, height: w.height,
                }).collect();
                sanitize_window_choices(&mut windows);
                let offer = Offer { single_app: VERSION, async_art: false, windows, art: Vec::new() };
                let choice = offer_selection(&mut tx, &mut input, &offer).await?;
                let target = offer.windows.into_iter().find(|w| w.id == choice.id && w.pid == choice.pid).unwrap();
                let selected = listed.iter().find(|w| w.id == choice.id && w.pid == choice.pid).unwrap();
                (target, selected.clone())
            }
            #[cfg(target_os = "macos")]
            Ok(window) => (window, ()),
            #[cfg(target_os = "macos")]
            Err(ref error) if hello.choose_on_open && error.is::<mac::AmbiguousAppWindows>() => {
                let mut windows = error.downcast_ref::<mac::AmbiguousAppWindows>().unwrap().0.clone();
                sanitize_window_choices(&mut windows);
                let offer = Offer { single_app: VERSION, async_art: false, windows, art: Vec::new() };
                let selection = offer_selection(&mut tx, &mut input, &offer).await?;
                let target = offer.windows.into_iter()
                    .find(|w| w.id == selection.id && w.pid == selection.pid)
                    .ok_or_else(|| anyhow::anyhow!("Invalid application window selection"))?;
                (target, ())
            }
            Err(error) => {
                let error = desktop_unavailable().unwrap_or_else(|| CatalogError {
                    error: error.to_string().chars().filter(|c| !c.is_control()).take(180).collect(),
                    desktop_state: None,
                });
                return reply_error(tx, error).await;
            }
        }
    } else if let Some(choice) = hello.selection {
        if !hello.hot_switch || !focus_recovery {
            return reply_error(tx, CatalogError { error: "此会话不支持指定窗口切换".into(), desktop_state: None }).await;
        }
        let selected = match resolve_window(choice).await {
            Ok(window) => window,
            Err(_) => return reply_error(tx, desktop_unavailable().unwrap_or_else(|| CatalogError {
                error: "所选窗口已关闭或不可用，请重新选择。".into(), desktop_state: None,
            })).await,
        };
        #[cfg(target_os = "macos")]
        let pair = (selected, ());
        #[cfg(windows)]
        let pair = (AppWindow {
            id: selected.id, pid: selected.pid,
            title: crate::app_window_windows::picker_label(&selected), width: selected.width, height: selected.height,
        }, selected);
        pair
    } else {
        #[cfg(windows)]
        let listed = match tokio::task::spawn_blocking(crate::app_window_windows::list).await? {
            Ok(windows) => windows,
            Err(e) => {
                if let Some(error) = desktop_unavailable() {
                    return reply_error(tx, error).await;
                }
                return Err(e);
            }
        };
        #[cfg(windows)]
        let mut windows: Vec<AppWindow> = listed
            .iter()
            .map(|w| AppWindow {
                id: w.id,
                pid: w.pid,
                title: if hello.hot_switch { crate::app_window_windows::picker_label(w) } else { w.title.clone() },
                width: w.width,
                height: w.height,
            })
            .collect();
        #[cfg(target_os = "macos")]
        let mut windows = match mac::app_windows().await {
            Ok(windows) => windows,
            Err(e) => {
                if let Some(error) = desktop_unavailable() {
                    return reply_error(tx, error).await;
                }
                return Err(e);
            }
        };
        sanitize_window_choices(&mut windows);
        // Only authenticated same-account pickers request these ephemeral stills.
        static PICKER_ART: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
        let art = if wants_art && !hello.hot_switch && !windows.is_empty()
            && let Ok(_permit) = PICKER_ART.try_acquire()
        {
            #[cfg(windows)]
            {
                crate::app_window_windows::picker_art(
                    listed.iter().filter(|w| windows.iter().any(|v| v.id == w.id && v.pid == w.pid))
                        .take(protocol::app_window::MAX_WINDOW_ART).cloned().collect()
                ).await
            }
            #[cfg(target_os = "macos")]
            {
                mac::picker_art(&windows).await
            }
        } else { Vec::new() };
        let offer = Offer {
            single_app: VERSION,
            async_art: hello.hot_switch,
            windows,
            art,
        };
        let selection = offer_selection(&mut tx, &mut input, &offer).await?;
        let target = offer
            .windows
            .into_iter()
            .find(|w| w.id == selection.id && w.pid == selection.pid)
            .unwrap();
        #[cfg(windows)]
        let selected = listed
            .into_iter()
            .find(|w| w.id == selection.id && w.pid == selection.pid)
            .unwrap();
        #[cfg(target_os = "macos")]
        let selected = ();
        (target, selected)
    };
    if let Some(error) = desktop_unavailable() {
        return reply_error(tx, error).await;
    }
    #[cfg(windows)]
    let selected = _selected;
    if focus_recovery {
        #[cfg(windows)]
        let root = selected.clone();
        #[cfg(target_os = "macos")]
        let root = target.clone();
        return host_scoped(c, p, tx, input, root, mode, viewport, hello.keyboard_hints, hello.hot_switch, hello.input_focus_hints).await;
    }
    #[cfg(target_os = "macos")]
    let captured = std::sync::atomic::AtomicBool::new(false);
    #[cfg(windows)]
    let (target, selected) = {
        let root = selected.clone();
        let refreshed = tokio::task::spawn_blocking(move || {
            let _ = crate::app_window_windows::restore_and_activate(&root);
            crate::app_window_windows::refresh_root(&root)
        }).await?.unwrap_or(selected);
        let target = AppWindow { width: refreshed.width, height: refreshed.height, ..target };
        (target, refreshed)
    };
    let mode = mode_for_window(mode, &target);
    let (delay, mut samples) = watch::channel(0u64);

    #[cfg(windows)]
    let (video, mut blocked) = {
        let (w, h, fps, rate) = profile(mode);
        let (frames, mut receiver) = watch::channel((Instant::now(), Arc::new(Vec::new())));
        let (done, mut worker) = tokio::sync::oneshot::channel();
        let capture_target = selected.clone();
        std::thread::Builder::new()
            .name("gdesk-app-capture".into())
            .spawn(move || {
                let _ = done.send(crate::app_window_windows::capture(
                    capture_target,
                    w,
                    h,
                    fps,
                    frames,
                ));
            })?;
        tokio::select! {
            biased;
            res = &mut worker => {
                res??;
                anyhow::bail!("Selected window is unavailable");
            }
            res = timeout(Duration::from_secs(7), receiver.changed()) => res??,
        }
        let video = async move {
            let encoders = windows_encoders(&hardware_adapter_vendors(), mode.hevc);
            tokio::select! {
                biased;
                result = &mut worker => result?,
                result = encode(c, mode, rate, &encoders, receiver, &delay) => result,
            }
        };
        let blocked = !crate::app_window_windows::allows_input(&selected, None);
        (video, blocked)
    };
    #[cfg(target_os = "macos")]
    let video = mac::capture_window(
        c,
        mode,
        target.id,
        target.pid,
        ColorMode::True,
        mode.rate,
        &delay,
        &captured,
        None,
        0,
    );

    write(
        &mut tx,
        &Ready {
            hot_switch: false, catalog_switch: false, single_app: VERSION,
            title: target.title.clone(),
            interactive: cfg!(any(windows, target_os = "macos")),
            text_input: cfg!(any(windows, target_os = "macos")),
            focus_recovery: false,
            viewport_updates: false, live_mode: false, audio_playback: false, virtual_display: false,
        },
    )
    .await?;
    crate::audit::opened(p).await;

    let control = async {
        #[cfg(windows)]
        let mut scoped = WindowInput::new(selected);
        #[cfg(target_os = "macos")]
        let mut scoped = WindowInput::new(&target);
        #[cfg(target_os = "macos")]
        let mut blocked = true;
        write(&mut tx, &Reply::Blocked(blocked)).await?;
        use futures_util::StreamExt;
        let mut actions = std::pin::pin!(futures_util::stream::unfold(
            input,
            |mut stream| async move {
                let action = read::<Action>(&mut stream).await;
                Some((action, stream))
            }
        ));
        let mut report = tokio::time::interval(Duration::from_millis(300));
        #[cfg(windows)]
        let mut focus = tokio::time::interval(Duration::from_millis(40));
        #[cfg(target_os = "macos")]
        let mut focus = tokio::time::interval(Duration::from_millis(125));
        focus.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        report.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        #[cfg(target_os = "macos")]
        let mut cursor = mac::cursor::Sampler::new();
        #[cfg(target_os = "macos")]
        let mut cursor_tick = tokio::time::interval(Duration::from_millis(16));
        #[cfg(target_os = "macos")]
        cursor_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let action = tokio::select! {
                action = actions.next() => Some(action.unwrap()?),
                _ = async {
                    #[cfg(target_os = "macos")] { cursor_tick.tick().await; }
                    #[cfg(windows)] std::future::pending::<()>().await;
                }, if mode.cursor_updates && !mode.target_cursor => {
                    #[cfg(target_os = "macos")]
                    if !blocked { if let Some(shape)=cursor.poll(){write(&mut tx,&Reply::Cursor(shape)).await?;} }
                    continue;
                }
                packet = c.read_datagram() => Position::parse(&packet?).map(Action::Move),
                _ = focus.tick() => {
                    #[cfg(windows)]
                    let denied = !scoped.foreground();
                    #[cfg(target_os = "macos")]
                    let denied = !captured.load(std::sync::atomic::Ordering::Acquire)
                        || !tokio::task::block_in_place(|| scoped.foreground());
                    if denied && scoped.held() { scoped.release(); }
                    if denied != blocked {
                        blocked = denied;
                        write(&mut tx, &Reply::Blocked(denied)).await?;
                    }
                    continue;
                }
                _ = report.tick() => {
                    if samples.has_changed()? {
                        let sample = *samples.borrow_and_update();
                        write(&mut tx, &Reply::Delay(sample)).await?;
                    }
                    continue;
                }
            };
            #[cfg(windows)]
            if let Some(action) = action
                && input_action(&action)
            {
                let _ = scoped.apply(action);
            }
            #[cfg(target_os = "macos")]
            if let Some(action) = action
                && input_action(&action)
                && captured.load(std::sync::atomic::Ordering::Acquire)
            {
                tokio::task::block_in_place(|| scoped.apply(action));
            }
        }
    };
    tokio::select! { biased; res = video => res, res = control => res }
}

// Let the app finish processing mouse-up. One probe per tap, never on
// idle focus changes, focus loss, or replay of an earlier stream generation.
fn keyboard_probe(clicked: &mut Option<Instant>, denied: bool) -> bool {
    if denied { *clicked = None; }
    let Some(time) = *clicked else { return false; };
    if time.elapsed() < Duration::from_millis(90) { return false; }
    *clicked = None;
    time.elapsed() < Duration::from_millis(700)
}

struct ViewportChanges {
    // The controller may have rotated even when the display driver had to
    // keep the old layout. Tag the *new* stream with its destination area,
    // and report the real source geometry separately for pointer mapping.
    controller: Option<Viewport>,
    applied: Option<Viewport>,
    pending: Option<Viewport>,
    next: Instant,
}

impl ViewportChanges {
    fn new(applied: Option<Viewport>) -> Self {
        Self { controller: applied, applied, pending: None, next: Instant::now() }
    }

    fn update(&mut self, size: Viewport, hot: bool) {
        if hot && self.controller.is_none() && size.valid() {
            self.pending = Some(size);
        } else { self.queue(size); }
    }

    fn queue(&mut self, size: Viewport) {
        if self.controller.is_some() && size.valid() {
            self.pending = (Some(size) != self.controller).then_some(size);
        }
    }

    fn take(&mut self) -> Option<Viewport> {
        if Instant::now() < self.next { return None; }
        let size = self.pending.take()?;
        self.controller = Some(size);
        self.applied = Some(size);
        self.next = Instant::now() + Duration::from_millis(400);
        Some(size)
    }
}

#[cfg(any(windows, target_os = "macos"))]
async fn app_window_ended(tx: &mut quinn::SendStream) -> Result<()> {
    write(tx, &Reply::AppEnded(true)).await?;
    tx.finish()?;
    let _ = timeout(Duration::from_secs(1), tx.stopped()).await;
    Ok(())
}

#[cfg(windows)]
type Root = crate::app_window_windows::Window;
#[cfg(target_os = "macos")]
type Root = AppWindow;

async fn resolve_window(choice: Selection) -> Result<Root> {
    anyhow::ensure!(app_desktop_state() == DesktopState::Ready);
    #[cfg(windows)]
    let windows = tokio::task::spawn_blocking(crate::app_window_windows::list).await??;
    #[cfg(target_os = "macos")]
    let windows = {
        let mut list = mac::matching_windows(choice.id.try_into()?).await?;
        sanitize_window_choices(&mut list);
        list
    };
    windows.into_iter().find(|w| (w.id, w.pid) == (choice.id, choice.pid))
        .ok_or_else(|| anyhow::anyhow!("窗口已关闭或不可用"))
}

// The catalog ID is resolved against the already-authorized native inventory.
// If an application owns several windows, use its largest visible window;
// the window tab remains available for a different document.
async fn resolve_catalog_window(id:String) -> Result<Root> {
    anyhow::ensure!(protocol::app_window::valid_catalog_id(&id) && app_desktop_state()==DesktopState::Ready);
    #[cfg(windows)]
    {
        match tokio::task::spawn_blocking(move||crate::app_window_windows::open_app(&id)).await? {
            Ok(w)=>Ok(w),
            Err(e)=>match e.downcast::<crate::app_window_windows::AmbiguousAppWindows>() {
                Ok(multiple)=>multiple.0.into_iter().max_by_key(|w|u64::from(w.width)*u64::from(w.height)).ok_or_else(||anyhow::anyhow!("应用没有可用窗口")),
                Err(e)=>Err(e),
            }
        }
    }
    #[cfg(target_os="macos")]
    {
        match mac::open_app(&id).await {
            Ok(w)=>Ok(w),
            Err(e)=>match e.downcast::<mac::AmbiguousAppWindows>() {
                Ok(multiple)=>multiple.0.into_iter().max_by_key(|w|u64::from(w.width)*u64::from(w.height)).ok_or_else(||anyhow::anyhow!("应用没有可用窗口")),
                Err(e)=>Err(e),
            }
        }
    }
}

struct ScopedSession {
    hot_switch: bool,
    keyboard_hints: bool,
    input_focus_hints: bool,
    started: bool,
    epoch: u64,
    viewport: Option<Viewport>,
    mode: Settings,
    audio: crate::audio::HostAudio,
}

impl ScopedSession {
    async fn ready(&mut self, tx: &mut quinn::SendStream, mut ready: Ready) -> Result<()> {
        ready.hot_switch = self.hot_switch;
        ready.catalog_switch = self.hot_switch;
        if self.started {
            write(tx, &Reply::AppChanged(ready, self.epoch)).await?;
        } else {
            write(tx, &ready).await?;
            self.started = true;
            if self.input_focus_hints {write(tx,&Reply::InputFocusSupported(true)).await?;}
        }
        Ok(())
    }
}

async fn host_scoped(
    c: &Connection, p: &PanelRef, mut tx: quinn::SendStream, input: quinn::RecvStream,
    mut root: Root, original: Settings, viewport: Option<Viewport>, keyboard_hints: bool, hot_switch: bool, input_focus_hints: bool,
) -> Result<()> {
    let mut session = ScopedSession { hot_switch, keyboard_hints, input_focus_hints, started: false, epoch: 1, viewport, mode: original, audio: Default::default() };
    // Keep partial control packets across target changes. Never restart an
    // epoch on this stream, even when a resize and a switch arrive together.
    let mut actions = std::pin::pin!(futures_util::stream::unfold(
        input, |mut stream| async move { Some((read::<Action>(&mut stream).await, stream)) }
    ));
    #[cfg(windows)]
    let mut layout = crate::app_window_windows::AppLayout::default();
    #[cfg(target_os = "macos")]
    let mut layout = mac::AppLayout::new(&root, viewport);
    loop {
        let result = stream_target(c, p, &mut tx, &mut actions, &mut session, &mut layout,
            root.clone(), original).await;
        // The capture thread/stream and held input have gone away. Roll back
        // just this window, keeping the session display for the next target.
        // Final teardown owns the saved placement until the virtual output is released.
        #[cfg(windows)]
        let needs_rollback=matches!(&result,Ok(Some(_)));
        #[cfg(target_os = "macos")]
        let needs_rollback=true;
        if needs_rollback && !tokio::task::block_in_place(|| layout.restore()) {
            tokio::task::block_in_place(|| drop(layout));
            let error=CatalogError{error:"窗口恢复未完成，已释放专用虚拟屏".into(),desktop_state:None};
            if !session.started{return reply_error(tx,error).await;}
            if !hot_switch || c.close_reason().is_some(){anyhow::bail!("{}",error.error);}
            write(&mut tx,&Reply::SwitchRejected).await?;
            return app_window_ended(&mut tx).await;
        }
        match result {
            Ok(Some(next)) => {
                root = next;
                session.epoch = session.epoch.checked_add(1).ok_or_else(|| anyhow::anyhow!("Window generation exhausted"))?;
                #[cfg(target_os = "macos")]
                if layout.display()==0 {
                    // A rollback may need to destroy the previous display.
                    // Only create a new one after its old window is restored.
                    layout=mac::AppLayout::new(&root,session.viewport);
                } else { layout.retarget(&root); }
            }
            result => {
                tokio::task::block_in_place(|| drop(layout));
                if let Err(error) = result {
                    if !session.started {
                        return reply_error(tx, desktop_unavailable().unwrap_or_else(|| CatalogError {
                            error: error.to_string(), desktop_state: None,
                        })).await;
                    }
                    if !hot_switch || c.close_reason().is_some() || app_desktop_state() != DesktopState::Ready {
                        return Err(error);
                    }
                    eprintln!("GDesk: returning from unavailable application: {error:#}");
                    write(&mut tx, &Reply::SwitchRejected).await?;
                }
                return app_window_ended(&mut tx).await;
            }
        }
    }
}

#[cfg(target_os = "macos")]
async fn stream_target(
    c: &Connection, p: &PanelRef, tx: &mut quinn::SendStream,
    actions: &mut (impl futures_util::Stream<Item = Result<Action>> + Unpin),
    session: &mut ScopedSession, layout: &mut mac::AppLayout, root: AppWindow, _original: Settings,
) -> Result<Option<Root>> {
    use futures_util::StreamExt;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    let viewport = session.viewport;
    let keyboard_hints = session.keyboard_hints;
    let mut sizes = ViewportChanges::new(viewport);
    let mut active = layout.prepare_selected(&root,viewport).await?;
    session.ready(tx, Ready {
        hot_switch: false, catalog_switch: false, single_app: VERSION, title: active.title.clone(),
        interactive: crate::service::accessibility(), text_input: true,
        virtual_display: layout.display() != 0,
        focus_recovery: true, viewport_updates: viewport.is_some(), live_mode: true, audio_playback: crate::audio::playback_modes_supported(),
    }).await?;
    crate::audit::opened(p).await;
    let mut focus = tokio::time::interval(Duration::from_millis(125));
    focus.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_recovery = None::<Instant>;
    let mut failures = 0;
    let mut missing_checks = 0;
    let mut last_presence = Instant::now();
    for epoch in session.epoch.. {
        session.epoch = epoch;
        let mut scoped = WindowInput::new(&active);
        let display = layout.display();
        scoped.set_display(display);
        let mut clicked = None::<Instant>;
        let mut blocked = true;
        write(tx, &Reply::Blocked(true)).await?;
        let mut cursor = mac::cursor::Sampler::new();
        let mut cursor_tick = tokio::time::interval(Duration::from_millis(16));
        cursor_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let [width, height] = layout.screen_size();
        let scale = if sizes.controller.is_some() { 2 } else { 1 };
        let original = session.mode;
        let fit = original.fit.unwrap_or_else(|| original.preset(original.size).fit.unwrap());
        let mut mode = Settings {
            app_epoch: Some(epoch),
            fit: Some(fit.for_source(width * scale, height * scale)),
            source_size: Some([width, height]),
            app_viewport: sizes.controller.and_then(|v| {
                let [w,h] = v.physical()?;
                Some([w,h,u32::from(v.density_dpi?)])
            }),
            ..mode_for_window(original, &active)
        };
        mode = limit_app_viewport(mode, sizes.controller);
        let (delay, mut samples) = watch::channel(0u64);
        let decoded = AtomicU64::new(0);
        let captured = AtomicBool::new(false);
        let first_progress_deadline=Instant::now()+Duration::from_secs(8)+(c.rtt()*4).min(Duration::from_secs(3));
        // Stop the old SCK stream before changing AX geometry. No input from
        // this generation can reach the new one before its first decode ACK.
        let previous_viewport = sizes.applied;
        let (activate, size) = {
            let video = mac::capture_window(c, mode, active.id, active.pid,
                ColorMode::True, mode.rate, &delay, &captured, Some(&decoded), display);
            tokio::pin!(video);
            let mut focus_probe=super::focus_follow::Probe::default();
            loop {
                tokio::select! {
                    mut hint=focus_probe.next()=>{
                        // Scoped macOS capture does not set the legacy captured
                        // flag when using decoded acknowledgements.
                        if blocked || decoded.load(Ordering::Acquire)!=epoch{hint.rect=None;}
                        write(tx,&Reply::InputFocus(hint)).await?;
                    }
                    _ = cursor_tick.tick(), if !blocked && mode.cursor_updates && !mode.target_cursor => {
                        if let Some(shape)=cursor.poll(){write(tx,&Reply::Cursor(shape)).await?;}
                    }
                    result = &mut video => {
                        if tokio::task::block_in_place(|| layout.window_missing()) {
                            scoped.release();
                            return Ok(None);
                        }
                        if failures >= 2 { return result.map(|()| None); }
                        failures += 1;
                        tokio::time::sleep(Duration::from_millis(180)).await;
                        break (false, None);
                    }
                    action = actions.next() => match action.unwrap()? {
                        Action::SwitchWindow(choice) if session.hot_switch => {
                            session.epoch = epoch;
                            session.viewport = sizes.pending.or(sizes.controller);
                            let Some(choice) = choice else { return Ok(None) };
                            match resolve_window(choice).await {
                                Ok(next) => return Ok(Some(next)),
                                Err(_) => write(tx, &Reply::SwitchRejected).await?,
                            }
                        }
                        Action::SwitchApp { id, viewport } if session.hot_switch => {
                            scoped.release();
                            match resolve_catalog_window(id).await {
                                Ok(next) => {
                                    session.epoch=epoch;
                                    session.viewport=viewport.filter(Viewport::valid).or(sizes.pending).or(sizes.controller);
                                    return Ok(Some(next));
                                }
                                Err(error) => {
                                    eprintln!("GDesk: direct app switch rejected: {error:#}");
                                    write(tx,&Reply::SwitchRejected).await?;
                                    // The launch may have taken focus. Resume the old app.
                                    break (true,None);
                                }
                            }
                        }
                        Action::SoundMode {enabled,both} => session.audio.set(c,enabled,both),
                        Action::Sound(enabled) => session.audio.set(c,enabled,true),
                        Action::Mode(request) => {
                            if let Ok(next) = request.checked() {
                                let next = Settings { monitor: None, ..next };
                                if next != session.mode {
                                    session.mode = next;
                                    break (false, None);
                                }
                            }
                        }
                        Action::Refresh => {break (false,None);}
                        Action::AppViewport(size) => sizes.update(size, session.hot_switch),
                        Action::AppRecoverFocus if last_recovery.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) => {
                            last_recovery = Some(Instant::now());
                            break (true, None);
                        }
                        Action::InputFocus(id, requested_epoch) => {
                            if session.input_focus_hints && id != 0 && requested_epoch == epoch {
                                if !blocked && decoded.load(Ordering::Acquire)==epoch {
                                    focus_probe.start(id,epoch,scoped.focus_bounds());
                                }else{write(tx,&Reply::InputFocus(super::focus_follow::Reply{id,epoch,rect:None})).await?;}
                            }
                        }
                        Action::AppScoped { epoch: received, action }
                            if scoped_action(epoch, decoded.load(Ordering::Acquire), blocked, received, &action) => {
                            if keyboard_hints && matches!(*action, Action::Button(0, false, _)) {
                                clicked = Some(Instant::now());
                            }
                            tokio::task::block_in_place(|| scoped.apply(*action));
                        }
                        _ => {}
                    },
                    _ = async {
                        tokio::select! {
                            _ = focus.tick() => {},
                            Ok(()) = samples.changed(), if blocked => {},
                        }
                    } => {
                        anyhow::ensure!(app_desktop_state() == DesktopState::Ready, "用户桌面不可用");
                        if last_presence.elapsed() >= Duration::from_millis(300) {
                            last_presence = Instant::now();
                            if tokio::task::block_in_place(|| layout.window_missing()) {
                                missing_checks += 1;
                                if missing_checks >= 3 {
                                    scoped.release();
                                    return Ok(None);
                                }
                            } else { missing_checks = 0; }
                        }
                        if let Some(size) = sizes.take() { break (false, Some(size)); }
                        let presented = decoded.load(Ordering::Acquire) == epoch;
                        if presented { failures = 0; }
                        else if Instant::now() >= first_progress_deadline {
                            if failures>=2 { anyhow::bail!("远程应用没有收到首帧，已恢复原窗口布局"); }
                            failures+=1;
                            eprintln!("GDesk: app first-frame stalled, restarting scoped capture");
                            break (false,None);
                        }
                        let denied = !presented || !tokio::task::block_in_place(|| layout.activation_ready() && scoped.foreground());
                        if denied && scoped.held() { scoped.release(); }
                        if keyboard_probe(&mut clicked, denied)
                            && tokio::task::block_in_place(|| scoped.text_focused()) {
                            write(tx, &Reply::AppKeyboard(epoch)).await?;
                        }
                        if denied != blocked {
                            blocked = denied;
                            write(tx, &Reply::Blocked(denied)).await?;
                        }
                        if samples.has_changed()? {
                            let ms = *samples.borrow_and_update();
                            write(tx, &Reply::Delay(ms)).await?;
                        }
                    }
                }
            }
        };
        scoped.release();
        match layout.prepare(activate, size).await {
            Ok(next) => active = next,
            Err(error) if size.is_some() && !layout.window_missing() => {
                // A failed geometry transition is not a window-close event.
                // Reapply the last known-good viewport before asking the
                // controller to leave app mode. Do not retry this same mode
                // forever; a new orientation request can negotiate again.
                eprintln!("GDesk: app viewport rejected, restoring previous layout: {error:#}");
                sizes.applied = previous_viewport;
                sizes.pending = None;
                active = layout.prepare(false, previous_viewport).await
                    .map_err(|error| error.context("无法恢复旋转前的应用画面"))?;
            }
            Err(error) => return Err(error),
        }
    }
    anyhow::bail!("Window generation exhausted")
}

// The receiver and encoder are dropped first. Closing the receiver stops
// WGC. Join before display changes or layout rollback touch its monitor.
#[cfg(windows)]
struct CaptureThread(Option<std::thread::JoinHandle<()>>);

#[cfg(windows)]
impl Drop for CaptureThread {
    fn drop(&mut self) {
        if let Some(thread) = self.0.take() {
            let _ = thread.join();
        }
    }
}

// Repeated cold AMF/QSV initialization can cost several seconds per mode.
// Keep NVENC first and retain hardware fallback for the software fast path.
#[cfg(windows)]
fn app_encoders(vendors: &[u32], mode: Settings, threads: usize) -> Vec<String> {
    let mut encoders = windows_encoders(vendors, mode.hevc);
    let (w, h, fps, _) = profile(mode);
    if threads >= 8 && w * h <= 1920 * 1080 && fps <= 60
        && matches!(encoders.first().map(String::as_str), Some("h264_qsv" | "h264_amf"))
    {
        encoders.rotate_right(1);
    }
    encoders
}

#[cfg(windows)]
async fn send_window(
    c: &Connection, initial: crate::app_window_windows::Window,
    active: crate::app_window_windows::Window, original: Settings,
    screen: Option<crate::app_window_windows::AppScreen>,
    current_viewport: Option<Viewport>, generation: u64,
    delay: &watch::Sender<u64>, decoded: &std::sync::atomic::AtomicU64,
) -> Result<()> {
    use crate::app_window_windows as windows;
    let (source_w, source_h) = screen.map_or((active.width, active.height), |s| (s.view[2], s.view[3]));
    let mode = Settings {
        app_epoch: Some(generation),
        app_dpi: Some(windows::window_dpi(&active)),
        app_viewport: current_viewport.and_then(|v| {
            let [w, h] = v.physical()?;
            Some([w, h, u32::from(v.density_dpi?)])
        }),
        ..mode_for_window(original, &AppWindow {
            id: active.id, pid: active.pid, title: String::new(),
            width: source_w, height: source_h,
        })
    };
    let mode = limit_app_viewport(mode, current_viewport);
    let (w, h, fps, rate) = profile(mode);
    let _capture;
    let (frames, receiver) = watch::channel((Instant::now(), Arc::new(Vec::new())));
    let (done, mut worker) = tokio::sync::oneshot::channel();
    _capture = CaptureThread(Some(std::thread::Builder::new().name("gdesk-app-capture".into())
        .spawn(move || {
            let _ = done.send(windows::capture_scoped(initial, active, screen, w, h, fps, frames));
        })?));
    // Start the codec and its media header while WGC is preparing the first frame.
    let encoders = app_encoders(&hardware_adapter_vendors(), mode,
        std::thread::available_parallelism().map_or(1, |n| n.get()));
    tokio::select! {
        biased;
        result = &mut worker => result?,
        result = encode_observed(c, mode, rate, &encoders, receiver, delay, Some(decoded)) => result,
    }
}

#[cfg(windows)]
async fn stream_target(
    c: &Connection, p: &PanelRef, tx: &mut quinn::SendStream,
    actions: &mut (impl futures_util::Stream<Item = Result<Action>> + Unpin),
    session: &mut ScopedSession, layout: &mut crate::app_window_windows::AppLayout,
    root: Root, _original: Settings,
) -> Result<Option<Root>> {
    use crate::app_window_windows as windows;
    use futures_util::StreamExt;
    use std::sync::atomic::{AtomicU64, Ordering};
    let viewport = session.viewport;
    let keyboard_hints = session.keyboard_hints;
    let first = tokio::task::block_in_place(|| {
        let active = layout.activate(&root);
        if active.as_ref().is_none_or(|w| w.id == root.id) {
            layout.start(&root, viewport);
        } else if layout.has_virtual_output() {
            // A modal already owns focus on the original desktop.
            *layout = windows::AppLayout::default();
        }
        windows::scoped_foreground(&root).or_else(|| windows::refresh_root(&root))
    });
    let mut screen = layout.app_screen();
    let use_screen = layout.has_virtual_output();
    anyhow::ensure!(!use_screen || (screen.is_some() && layout.placed_on_app_screen(&root)),
        "所选应用未能移到专用虚拟屏；请重试或改用远程桌面");
    anyhow::ensure!(first.is_some(), "所选应用窗口已关闭或不可用");
    session.ready(tx, Ready {
        hot_switch: false, catalog_switch: false, single_app: VERSION,
        title: root.title.clone(),
        interactive: true,
        text_input: true,
        focus_recovery: true,
        virtual_display: use_screen,
        viewport_updates: viewport.is_some(), live_mode: true, audio_playback: crate::audio::playback_modes_supported(),
    }).await?;
    write(tx, &Reply::Blocked(true)).await?;
    crate::audit::opened(p).await;

    let mut epoch = session.epoch;
    let (delay, mut samples) = watch::channel(0u64);
    let decoded = AtomicU64::new(0);
    let stream = |active, display, size, epoch, mode| {
        Box::pin(send_window(c, root.clone(), active, mode, display, size, epoch, &delay, &decoded))
    };
    let mut video = first.clone().map(|w| stream(w, screen, viewport, epoch, session.mode));
    let mut scoped = first.map(WindowInput::new);
    if let Some(current) = scoped.as_mut() { current.screen = screen; }
    let mut clicked = None::<Instant>;
    let mut blocked = true;
    let mut sizes = ViewportChanges::new(viewport);
    let mut retries = 0;
    let mut retry_at = None;
    let mut hidden_since = None;
    if scoped.as_ref().is_some_and(|current| current.target.id != root.id) {
        // The initial frame may be a modal. Fit the document when it returns.
        sizes.pending = viewport;
    }
    let mut had_focus = scoped.as_ref().is_some_and(|window| windows::allows_scoped_input(&root, &window.target, None));
    let mut last_recovery = None::<Instant>;
    let mut cursor_handle = None;
    let mut cursor_scrolling = false;
    let mut focus = tokio::time::interval(Duration::from_millis(55));
    focus.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut report = tokio::time::interval(Duration::from_millis(300));
    report.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut focus_probe=super::focus_follow::Probe::default();
    loop {
        let mut recover = false;
        tokio::select! {
            mut hint=focus_probe.next()=>{
                if hint.epoch==epoch {
                    if blocked || decoded.load(Ordering::Acquire)!=epoch{hint.rect=None;}
                    write(tx,&Reply::InputFocus(hint)).await?;
                }
            }
            result = async { video.as_mut().unwrap().await }, if video.is_some() => {
                video = None;
                if let Err(error) = result {
                    eprintln!("GDesk: app capture {epoch} ended: {error:#}");
                }
                decoded.store(0, Ordering::Release);
                retry_at = Some(Instant::now() + Duration::from_millis(160));
            }
            action = actions.next() => match action.unwrap()? {
                Action::SwitchWindow(choice) if session.hot_switch => {
                    session.epoch = epoch;
                    session.viewport = sizes.pending.or(sizes.controller);
                    let Some(choice) = choice else { return Ok(None) };
                    match resolve_window(choice).await {
                        Ok(next) => return Ok(Some(next)),
                        Err(_) => write(tx, &Reply::SwitchRejected).await?,
                    }
                }
                Action::SwitchApp { id, viewport } if session.hot_switch => {
                    if let Some(current)=scoped.as_mut(){current.release();}
                    match resolve_catalog_window(id).await {
                        Ok(next)=>{
                            session.epoch=epoch;
                            session.viewport=viewport.filter(Viewport::valid).or(sizes.pending).or(sizes.controller);
                            return Ok(Some(next));
                        }
                        Err(error)=>{
                            eprintln!("GDesk: direct app switch rejected: {error:#}");
                            write(tx,&Reply::SwitchRejected).await?;
                            recover=true;
                        }
                    }
                }
                Action::SoundMode {enabled,both} => session.audio.set(c,enabled,both),
                Action::Sound(enabled) => session.audio.set(c,enabled,true),
                Action::Mode(request) => {
                    if let Ok(next) = request.checked() {
                        let next = Settings { monitor: None, ..next };
                        if next != session.mode {
                            session.mode = next;
                            if let Some(current)=scoped.as_mut(){current.release();}
                            drop(video.take());decoded.store(0,Ordering::Release);
                            retry_at=Some(Instant::now());retries=0;
                        }
                    }
                }
                Action::Refresh => {
                    if let Some(current)=scoped.as_mut(){current.release();}
                    drop(video.take());decoded.store(0,Ordering::Release);retry_at=Some(Instant::now());
                }
                Action::AppViewport(size) => {
                    sizes.update(size, session.hot_switch);
                    if sizes.pending.is_some() {
                        clicked = None;
                        if let Some(current) = scoped.as_mut() { current.release(); }
                    }
                }
                Action::AppRecoverFocus if last_recovery.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) => {
                    last_recovery = Some(Instant::now());
                    recover = true;
                }
                Action::InputFocus(id, requested_epoch) => {
                    if session.input_focus_hints && id != 0 && requested_epoch == epoch {
                        if !blocked && decoded.load(Ordering::Acquire)==epoch && let Some(current)=scoped.as_ref(){
                            focus_probe.start(id,epoch,current.focus_bounds(&root));
                        }else{write(tx,&Reply::InputFocus(super::focus_follow::Reply{id,epoch,rect:None})).await?;}
                    }
                    continue;
                }
                Action::AppScoped { epoch: received, action }
                    if scoped_action(epoch, decoded.load(Ordering::Acquire), blocked, received, &action) => {
                    if let Some(current) = scoped.as_mut() {
                        let tap = keyboard_hints && matches!(*action, Action::Button(0, false, _));
                        if current.apply_scoped(&root, *action) && tap {
                            clicked = Some(Instant::now());
                        }
                    }
                    continue;
                }
                _ => continue
            },
            _ = focus.tick() => {},
            Ok(()) = samples.changed(), if blocked && video.is_some() => {},
            _ = report.tick() => {
                if samples.has_changed()? {
                    let sample = *samples.borrow_and_update();
                    write(tx, &Reply::Delay(sample)).await?;
                }
                continue;
            }
        }
        if recover {
            if let Some(current) = scoped.as_mut() { current.release(); }
            let _ = tokio::task::block_in_place(|| layout.activate(&root));
        }
        anyhow::ensure!(app_desktop_state() == DesktopState::Ready, "用户桌面不可用");
        // Some apps hide the HWND on close and keep their process alive.
        // A minimized window still has WS_VISIBLE and remains recoverable.
        let hidden = if windows::window_hidden(&root) {
            hidden_since.get_or_insert_with(Instant::now).elapsed() >= Duration::from_millis(350)
        } else {
            hidden_since = None;
            false
        };
        if hidden || windows::window_ended(&root) {
            if let Some(current) = scoped.as_mut() { current.release(); }
            drop(video.take());
            return Ok(None);
        }
        let mut foreground = windows::scoped_foreground(&root);
        if session.mode.cursor_updates && !blocked {
            if let Some(shape) = CursorShape::current(&mut cursor_handle, &mut cursor_scrolling) {
                write(tx,&Reply::Cursor(shape)).await?;
            }
        } else { cursor_handle=None; }
        let work_changed = sizes.applied.is_some() && layout.work_area_changed();
        let resizable = (sizes.pending.is_some() || work_changed) && foreground.as_ref().map_or_else(
            || windows::refresh_root(&root).is_some(), |w| w.id == root.id);
        let previous_viewport = sizes.applied;
        let resized = if resizable && work_changed && sizes.pending.is_none() {
            sizes.applied
        } else { resizable.then(|| sizes.take()).flatten() };
        if let Some(size) = resized {
            if let Some(current) = scoped.as_mut() { current.release(); }
            drop(video.take());
            decoded.store(0, Ordering::Release);
            tokio::task::block_in_place(|| layout.fit(&root, size));
            if use_screen && layout.app_screen().is_none() && let Some(previous) = previous_viewport
                && previous != size && layout.has_virtual_output() {
                // A driver can reject an orientation even after moving the
                // window. Restore the previous screen geometry and resume
                // the same scoped application, instead of ending the stream.
                tokio::task::block_in_place(|| layout.fit(&root, previous));
                if layout.app_screen().is_some() {
                    sizes.applied = Some(previous);
                    sizes.pending = None;
                }
            }
            foreground = windows::scoped_foreground(&root);
            retry_at = Some(Instant::now());
        }
        if use_screen {
            let current_screen = layout.app_screen();
            if current_screen.is_none() && session.hot_switch {
                // Driver mode/geometry failure: restore the original layout
                // and leave app mode, instead of streaming a clipped window.
                if let Some(current)=scoped.as_mut(){current.release();}
                drop(video.take());
                write(tx,&Reply::SwitchRejected).await?;
                return Ok(None);
            }
            anyhow::ensure!(current_screen.is_some(), "专用虚拟屏已不可用");
            if current_screen != screen || resized.is_some() || (video.is_none()
                && retry_at.is_some_and(|when| Instant::now() >= when)) {
                if resized.is_none() && video.is_none() {
                    retries += 1;
                    anyhow::ensure!(retries <= 2, "无法采集专用虚拟屏");
                }
                if let Some(current) = scoped.as_mut() {
                    current.release();
                    current.screen = current_screen;
                }
                screen = current_screen;
                epoch = epoch.checked_add(1).ok_or_else(|| anyhow::anyhow!("Window generation exhausted"))?;
                decoded.store(0, Ordering::Release);
                clicked = None;
                retry_at = None;
                video = Some(stream(root.clone(), screen, sizes.controller, epoch, session.mode));
            }
            if decoded.load(Ordering::Acquire) == epoch { retries = 0; }
            if let Some(current) = scoped.as_mut()
                && !current.input.keys.is_empty()
                && screen.is_some_and(|s| !windows::allows_screen_input(s, None))
            {
                current.release();
            }
            let denied = (resizable && sizes.pending.is_some()) || decoded.load(Ordering::Acquire) != epoch;
            if keyboard_probe(&mut clicked, denied) && foreground.as_ref()
                .is_some_and(|w| windows::text_focused(&root, w)) {
                write(tx, &Reply::AppKeyboard(epoch)).await?;
            }
            if denied != blocked {
                blocked = denied;
                write(tx, &Reply::Blocked(denied)).await?;
            }
            continue;
        }
        let regained = foreground.is_some() && !had_focus;
        had_focus = foreground.is_some();
        let retry = retry_at.is_some_and(|when| Instant::now() >= when);
        let refreshed = if (recover || retry) && foreground.is_none() {
            windows::refresh_root(&root)
        } else { None };
        let active = foreground.as_ref().or(refreshed.as_ref());
        let changed = active.is_some_and(|w| scoped.as_ref().is_none_or(|old| !old.target.same_target(w)));
        if changed || resized.is_some() || decoded.load(Ordering::Acquire) == epoch {
            retries = 0;
        }
        if let Some(active) = active && (retry || recover || regained || changed) {
            if retry && !changed && resized.is_none() {
                retries += 1;
                anyhow::ensure!(retries <= 2, "无法采集或编码所选窗口");
            }
            retry_at = None;
            if let Some(old) = scoped.as_mut() { old.release(); }
            epoch = epoch.checked_add(1).ok_or_else(|| anyhow::anyhow!("Window generation exhausted"))?;
            clicked = None;
            scoped = Some(WindowInput::new(active.clone()));
            video = Some(stream(active.clone(), None, sizes.controller, epoch, session.mode));
        }
        let denied = (resizable && sizes.pending.is_some()) || decoded.load(Ordering::Acquire) != epoch
            || scoped.as_ref().zip(foreground.as_ref())
                .is_none_or(|(current, active)| !current.target.same_target(active));
        if denied && let Some(current) = scoped.as_mut() && current.held() { current.release(); }
        if keyboard_probe(&mut clicked, denied)
            && scoped.as_ref().is_some_and(|w| windows::text_focused(&root, &w.target)) {
            write(tx, &Reply::AppKeyboard(epoch)).await?;
        }
        if denied != blocked {
            blocked = denied;
            write(tx, &Reply::Blocked(denied)).await?;
        }
    }
}

#[cfg(windows)]
struct WindowInput {
    target: crate::app_window_windows::Window,
    screen: Option<crate::app_window_windows::AppScreen>,
    input: Input,
    last_move: u64,
}
#[cfg(windows)]
impl WindowInput {
    fn new(target: crate::app_window_windows::Window) -> Self {
        Self {
            target,
            screen: None,
            input: Input::default(),
            last_move: 0,
        }
    }

    fn held(&self) -> bool {
        !self.input.keys.is_empty() || !self.input.buttons.is_empty()
    }

    fn foreground(&self) -> bool {
        crate::app_window_windows::allows_input(&self.target, None)
    }

    fn release(&mut self) {
        self.input.apply(Action::Release, None);
    }

    fn point(&self, position: Position) -> (i32, i32) {
        let (x, y, w, h) = self.screen.map_or(
            (self.target.x, self.target.y, self.target.width, self.target.height),
            |s| (s.x + s.view[0] as i32, s.y + s.view[1] as i32, s.view[2], s.view[3]),
        );
        position.pixel(Display { index: 0, x, y, w: w as i32, h: h as i32 })
    }

    fn focus_bounds(&self, root:&crate::app_window_windows::Window)->impl std::future::Future<Output=Option<[u16;4]>>+Send+'static {
        use crate::app_window_windows as w;
        let root=root.clone();let target=self.target.clone();let screen=self.screen;
        super::focus_follow::bounded(move||{
            let current=if let Some(screen)=screen {
                if !w::allows_screen_input(screen,None){return None}
                w::scoped_foreground(&root)?
            }else{target};
            if !w::allows_scoped_input(&root,&current,None){return None}
            let bounds=if let Some(s)=screen {
                [f64::from(s.x)+f64::from(s.view[0]),f64::from(s.y)+f64::from(s.view[1]),f64::from(s.view[2]),f64::from(s.view[3])]
            }else{[f64::from(current.x),f64::from(current.y),f64::from(current.width),f64::from(current.height)]};
            let rect=w::input_focus_rect()?;
            w::allows_scoped_input(&root,&current,None).then(||super::focus_follow::normalize(rect,bounds)).flatten()
        })
    }

    fn apply(&mut self, action: Action) -> bool {
        self.apply_inner(None, action)
    }

    fn apply_scoped(&mut self, root: &crate::app_window_windows::Window, action: Action) -> bool {
        self.apply_inner(Some(root), action)
    }

    fn apply_inner(&mut self, root: Option<&crate::app_window_windows::Window>, action: Action) -> bool {
        let at = match &action {
            Action::Release => {
                self.release();
                return true;
            }
            Action::Move(p) if p.seq <= self.last_move => return true,
            Action::Move(p)
            | Action::Button(_, _, p)
            | Action::Wheel(_, p)
            | Action::Scroll(_, _, p) => Some(self.point(*p)),
            Action::Key(k, _) if app_key_allowed(*k) => None,
            Action::AppText(text) if protocol::app_window::valid_app_text(text) => None,
            _ => return false,
        };
        // No injection into a different foreground target, obscuring window,
        // privileged desktop, or after bounds change. No auto-activation.
        if !match (self.screen, root) {
            (Some(screen), _) => crate::app_window_windows::allows_screen_input(screen, at),
            (None, Some(root)) => crate::app_window_windows::allows_scoped_input(root, &self.target, at),
            (None, None) => crate::app_window_windows::allows_input(&self.target, at),
        }
            || !app_modifiers_safe(&action, &self.input)
        {
            self.release();
            return false;
        }
        match action {
            Action::Move(p) => {
                self.last_move = p.seq;
                mouse(at, MOUSEEVENTF_MOVE_NOCOALESCE, 0)
            }
            Action::Button(_, _, p) => {
                self.last_move = self.last_move.max(p.seq);
                self.input.apply(action, at)
            }
            Action::Wheel(delta, p) => {
                self.last_move = self.last_move.max(p.seq);
                mouse(at, MOUSEEVENTF_WHEEL, delta.clamp(-1200, 1200) as _)
            }
            Action::Scroll(x, y, p) => {
                self.last_move = self.last_move.max(p.seq);
                (y == 0 || mouse(at, MOUSEEVENTF_WHEEL, y.clamp(-1200, 1200) as _))
                    & (x == 0 || mouse(at, MOUSEEVENTF_HWHEEL, x.clamp(-1200, 1200) as _))
            }
            Action::AppText(text) => {
                self.release();
                match root {
                    Some(root) if self.screen.is_some() => crate::app_window_windows::scoped_foreground(root)
                        .is_some_and(|w| crate::app_window_windows::post_scoped_text(root, &w, &text)),
                    Some(root) => crate::app_window_windows::post_scoped_text(root, &self.target, &text),
                    None => crate::app_window_windows::post_text(&self.target, &text),
                }
            }
            _ => self.input.apply(action, None),
        }
    }
}

#[cfg(windows)]
fn app_key_allowed(key: u16) -> bool {
    // Windows, Alt, sleep and global browser/media/launch shortcuts.
    (1..=254).contains(&key)
        && !matches!(
            key,
            VK_LWIN | VK_RWIN | VK_MENU | VK_LMENU | VK_RMENU | 95 | 166..=183 | VK_SNAPSHOT
        )
}

#[cfg(windows)]
fn app_modifiers_safe(action: &Action, input: &Input) -> bool {
    let down = |key: u16| unsafe { GetAsyncKeyState(key.into()) < 0 };
    if [VK_MENU, VK_LWIN, VK_RWIN].into_iter().any(down) {
        return false;
    }
    !matches!(action, Action::Key(VK_ESCAPE, true)
        if down(VK_CONTROL) || [VK_CONTROL,VK_LCONTROL,VK_RCONTROL]
            .into_iter().any(|k| input.keys.contains(&k)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(windows)]
    fn app_switch_avoids_serial_hardware_startup_on_multicore_hosts() {
        let mode = Settings::default().preset(5);
        assert_eq!(app_encoders(&[0x1002, 0x8086], mode, 8), ["libx264", "h264_amf", "h264_qsv"]);
        assert_eq!(app_encoders(&[0x10de], mode, 8)[0], "h264_nvenc");
        assert_eq!(app_encoders(&[0x1002], mode, 4)[0], "h264_amf");
        assert_eq!(app_encoders(&[0x1002], mode.preset(11), 8)[0], "h264_amf");
    }

    #[test]
    #[cfg(windows)]
    fn scoped_actions_cannot_cross_window_frames() {
        let click = Action::Button(1, true, Position { x: 120, y: 220, ..Position::default() });
        assert!(scoped_action(7, 7, false, 7, &click));
        assert!(!scoped_action(7, 7, false, 6, &click));
        assert!(!scoped_action(7, 6, false, 7, &click));
        assert!(!scoped_action(7, 7, true, 7, &click));
        assert!(!scoped_action(7, 7, false, 7, &Action::AppRecoverFocus));
        assert!(!scoped_action(7, 7, false, 7, &Action::CtrlAltDel));
    }

    #[test]
    fn app_hello_never_decodes_as_legacy_desktop() {
        let bytes = serde_json::to_vec(&Hello::new(Settings::default())).unwrap();
        assert!(serde_json::from_slice::<VideoHello>(&bytes).is_err());
        assert!(
            serde_json::from_slice::<Hello<Settings>>(&bytes)
                .unwrap()
                .supported()
        );
    }

    #[test]
    fn portrait_window_keeps_ratio_and_cannot_change_system_display() {
        let mode = mode_for_window(
            Settings {
                monitor: Some([1920, 1080, 125]),
                ..Settings::default()
            },
            &AppWindow {
                id: 1,
                pid: 2,
                title: "test".into(),
                width: 600,
                height: 1200,
            },
        );
        let (w, h, _, _) = profile(mode);
        assert!(w < h && w.abs_diff(h / 2) < 5);
        assert_eq!(mode.monitor, None);
        assert!(!mode.relative_input);
    }

    #[test]
    fn no_global_controls_or_relative_pointer() {
        for a in [
            Action::CtrlAltDel,
            Action::PrivacyScreen(true),
            Action::Sound(true),
            Action::LockOnDisconnect(true),
            Action::Clipboard("test".into()),
            Action::Move(Position {
                relative: true,
                ..Default::default()
            }),
        ] {
            assert!(!input_action(&a));
        }
        assert!(input_action(&Action::Key(13, true)));
        assert!(input_action(&Action::Release));
    }

    #[tokio::test]
    async fn legacy_host_cannot_enter_desktop_video_path() -> Result<()> {
        let (_a, _b, c, d) = crate::tests::pair().await?;
        let p = PanelRef::default();
        let (_actions, mut rx) = mpsc::unbounded_channel();
        let old_host = async {
            let (mut send, mut receive) = d.accept_bi().await?;
            let hello = read::<serde_json::Value>(&mut receive).await?;
            assert!(serde_json::from_value::<VideoHello>(hello).is_err());
            send.finish()?;
            Ok::<_, anyhow::Error>(())
        };
        timeout(Duration::from_secs(3), async {
            let (viewer, peer) = tokio::join!(view(&c, &p, &mut rx), old_host);
            peer?;
            assert!(viewer.is_err());
            assert!(p.lock().unwrap().frame.is_none());
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        Ok(())
    }

    #[test]
    fn keyboard_hint_is_one_shot_and_requires_continuous_focus() {
        let mut click = Some(Instant::now());
        assert!(!keyboard_probe(&mut click, false));
        click = Some(Instant::now() - Duration::from_millis(120));
        assert!(keyboard_probe(&mut click, false));
        assert!(!keyboard_probe(&mut click, false));
        click = Some(Instant::now() - Duration::from_millis(120));
        assert!(!keyboard_probe(&mut click, true));
        assert!(click.is_none());
        click = Some(Instant::now() - Duration::from_secs(1));
        assert!(!keyboard_probe(&mut click, false));
    }

    #[test]
    fn phone_viewport_caps_encoded_size_without_distorting_app() {
        let mode = Settings { fit: Some(Fit::viewport([1200, 2400])), ..Settings::default() };
        let legacy = Viewport::logical(360, 720);
        let phone = Viewport { width_px: Some(720), height_px: Some(1440),
            density_dpi: Some(320), ..legacy };
        assert_eq!(limit_app_viewport(mode, Some(legacy)).fit, mode.fit);
        let output = limit_app_viewport(mode, Some(phone)).fit.unwrap();
        assert_eq!((output.width, output.height), (720, 1440));
        let small = Settings { fit: Some(Fit::viewport([400, 800])), ..mode };
        assert_eq!(limit_app_viewport(small, Some(phone)).fit, small.fit);
    }

    #[test]
    fn restored_layout_still_targets_the_rotated_phone() {
        let portrait = Viewport::logical(360, 740);
        let landscape = Viewport::logical(740, 360);
        let mut sizes = ViewportChanges::new(Some(portrait));
        sizes.queue(landscape);
        assert_eq!(sizes.take(), Some(landscape));
        // The driver rejects this orientation and restores its original output.
        sizes.applied = Some(portrait);
        assert_eq!(sizes.controller, Some(landscape));
        sizes.queue(landscape);
        assert_eq!(sizes.pending, None);
        sizes.queue(portrait);
        assert_eq!(sizes.pending, Some(portrait));
    }

    #[test]
    fn viewport_changes_are_negotiated_bounded_and_coalesced() {
        let portrait = Viewport::logical(360, 740);
        let landscape = Viewport::logical(740, 360);
        let mut legacy = ViewportChanges::new(None);
        legacy.queue(portrait);
        assert_eq!(legacy.take(), None);
        let mut changes = ViewportChanges::new(Some(portrait));
        changes.queue(Viewport::logical(0, u16::MAX));
        assert_eq!(changes.take(), None);
        changes.queue(landscape);
        changes.queue(portrait);
        assert_eq!(changes.take(), None);
        changes.queue(landscape);
        assert_eq!(changes.take(), Some(landscape));
        changes.queue(portrait);
        assert_eq!(changes.take(), None);
    }

    #[tokio::test]
    async fn protected_unlock_keeps_picker_alive_during_desktop_stream_reset() -> Result<()> {
        let (_a, _b, viewer, host) = crate::tests::pair().await?;
        let (actions, mut rx) = mpsc::unbounded_channel();
        let panel = PanelRef::default();
        {
            let mut p = panel.lock().unwrap();
            p.owner_desktop = true;
            p.app_window = true;
            p.app_intent = Some(AppIntent::Picker);
            p.profile.privacy_screen = true;
            p.profile.lock_on_disconnect = true;
        }
        let shared = Shared::default();
        let peer = async {
            let (mut tx, mut recv) = host.accept_bi().await?;
            assert!(read::<Hello<Settings>>(&mut recv).await?.wait_for_unlock);
            actions.send(Action::UnlockAppDesktop)?;
            let choice = wait_for_unlock(&mut tx, &mut recv, || DesktopState::Locked).await?;
            assert_eq!(choice, UnlockChoice::RemoteDesktop);
            tx.finish()?;
            let (mut tx, mut recv) = host.accept_bi().await?;
            assert!(read::<VideoHello>(&mut recv).await?.app_handoff);
            write(&mut tx, &serde_json::json!({
                "screens":[[0,"Mac"]], "mac":true, "app_handoff":true,
                "privacy_screen_supported":true, "privacy_screen_allowed":true,
                "lock_on_disconnect_supported":true
            })).await?;
            write(&mut tx, &Reply::DesktopState(DesktopState::Ready)).await?;
            actions.send(Action::LockOnDisconnect(true))?;
            actions.send(Action::PrivacyScreen(true))?;
            assert!(matches!(read::<Action>(&mut recv).await?, Action::LockOnDisconnect(true)));
            write(&mut tx, &Reply::LockOnDisconnect(true)).await?;
            assert!(matches!(read::<Action>(&mut recv).await?, Action::PrivacyScreen(true)));
            write(&mut tx, &Reply::PrivacyScreen(PrivacyScreenReply {
                active: true, pending: false, allowed: true, error: None,
            })).await?;
            // A refused park must leave the desktop control path usable.
            actions.send(Action::ParkForApp { privacy: true, lock_after: true })?;
            assert!(matches!(read::<Action>(&mut recv).await?, Action::ParkForApp { .. }));
            write(&mut tx, &Reply::AppParked(false)).await?;
            while !panel.lock().unwrap().app_park_denied {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            actions.send(Action::Release)?;
            assert!(matches!(read::<Action>(&mut recv).await?, Action::Release));
            // Capture restart opened a stream whose header is still in flight.
            let (mut video, _ack) = host.open_bi().await?;
            video.write_all(&[0, 0]).await?;
            tokio::time::sleep(Duration::from_millis(30)).await;
            actions.send(Action::ParkForApp { privacy: true, lock_after: true })?;
            assert!(matches!(read::<Action>(&mut recv).await?,
                Action::ParkForApp { privacy: true, lock_after: true }));
            video.reset(0u32.into())?;
            tokio::time::sleep(Duration::from_millis(30)).await;
            write(&mut tx, &Reply::AppParked(true)).await?;
            tx.finish()?;
            let (mut tx, mut recv) = host.accept_bi().await?;
            let request = read::<Hello<Settings>>(&mut recv).await?;
            assert!(!request.wait_for_unlock && request.catalog.is_none());
            let window = AppWindow {
                id: 42, pid: 7, title: "Chrome".into(), width: 1024, height: 768,
            };
            write(&mut tx, &Offer { single_app: VERSION, async_art: false, windows: vec![window], art: vec![] }).await?;
            while panel.lock().unwrap().app_windows.is_none() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            {
                let p = panel.lock().unwrap();
                assert!(p.app_parked && p.app_window && p.privacy_screen_active);
                assert_eq!(p.lock_on_disconnect_confirmed, Some(true));
                assert!(p.frame.is_none() && p.motion.is_none());
            }
            let choice = Selection { id: 42, pid: 7 };
            actions.send(Action::ChooseAppWindow(choice))?;
            assert_eq!(read::<Selection>(&mut recv).await?, choice);
            Ok::<_, anyhow::Error>(())
        };
        tokio::select! {
            res = run(true, &viewer, &panel, &mut rx, &shared, "unlock-picker") => {
                res?;
                anyhow::bail!("unexpected disconnect");
            }
            res = timeout(Duration::from_secs(4), peer) => res??,
        }
        Ok(())
    }

    #[tokio::test]
    async fn remote_unlock_resumes_catalog_id_after_park() -> Result<()> {
        let (_a, _b, viewer, host) = crate::tests::pair().await?;
        let panel = PanelRef::default();
        let id = "b".repeat(64);
        let (actions, mut rx) = mpsc::unbounded_channel();
        {
            let mut p = panel.lock().unwrap();
            p.app_window = true;
            p.owner_desktop = true;
            p.app_intent = Some(AppIntent::Open(id.clone()));
        }
        let shared = Shared::default();
        let peer = async {
            let (mut tx, mut recv) = host.accept_bi().await?;
            let hello = read::<Hello<Settings>>(&mut recv).await?;
            assert!(hello.wait_for_unlock);
            actions.send(Action::UnlockAppDesktop)?;
            let choice = wait_for_unlock(&mut tx, &mut recv, || DesktopState::Locked).await?;
            assert_eq!(choice, UnlockChoice::RemoteDesktop);
            let (mut tx, mut recv) = host.accept_bi().await?;
            let desktop = read::<VideoHello>(&mut recv).await?;
            assert!(desktop.desktop_state && desktop.app_handoff);
            assert!(desktop.mode.monitor.is_none());
            write(&mut tx, &serde_json::json!({"screens":[[0,"Mac"]],"mac":true,"app_handoff":true})).await?;
            write(&mut tx, &Reply::DesktopState(DesktopState::Ready)).await?;
            while panel.lock().unwrap().remote_desktop_state != Some(DesktopState::Ready) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(panel.lock().unwrap().app_switch_intent, Some(AppIntent::Open(id.clone())));
            actions.send(Action::ParkForApp { privacy: false, lock_after: false })?;
            assert!(matches!(read::<Action>(&mut recv).await?, Action::ParkForApp { .. }));
            write(&mut tx, &Reply::AppParked(true)).await?;
            let (mut tx, mut recv) = host.accept_bi().await?;
            let resumed = read::<Hello<Settings>>(&mut recv).await?;
            assert_eq!(resumed.catalog, Some(protocol::app_window::CatalogRequest::Open { id }));
            assert!(!resumed.wait_for_unlock);
            write(&mut tx, &Ready {
                hot_switch: false, catalog_switch: false, single_app: VERSION, title: "Notes".into(), interactive: true, text_input: true,
                focus_recovery: true, viewport_updates: false, live_mode: false, audio_playback: false, virtual_display: false,
            }).await?;
            while panel.lock().unwrap().app_window_title.is_none() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let p = panel.lock().unwrap();
            assert!(p.app_window && p.app_parked && p.frame.is_none());
            Ok::<_, anyhow::Error>(())
        };
        tokio::select! {
            res = run(true, &viewer, &panel, &mut rx, &shared, "unlock-app") => {
                res?;
                anyhow::bail!("unexpected disconnect");
            }
            res = timeout(Duration::from_secs(4), peer) => res??,
        }
        Ok(())
    }

    #[tokio::test]
    async fn local_unlock_keeps_original_app_without_desktop() -> Result<()> {
        let (_a, _b, viewer, host) = crate::tests::pair().await?;
        let panel = PanelRef::default();
        let intent = AppIntent::Open("a".repeat(64));
        panel.lock().unwrap().app_intent = Some(intent.clone());
        let (_actions, mut rx) = mpsc::unbounded_channel();
        let peer = async {
            let (mut tx, mut recv) = host.accept_bi().await?;
            let hello = read::<Hello<Settings>>(&mut recv).await?;
            assert!(hello.wait_for_unlock);
            assert_eq!(hello.catalog, Some(protocol::app_window::CatalogRequest::Open { id: "a".repeat(64) }));
            assert_eq!(wait_for_unlock(&mut tx, &mut recv, || DesktopState::Ready).await?, UnlockChoice::Wait);
            write(&mut tx, &Ready {
                hot_switch: false, catalog_switch: false, single_app: VERSION, title: "Notes".into(), interactive: false, text_input: false,
                focus_recovery: false, viewport_updates: false, live_mode: false, audio_playback: false, virtual_display: false,
            }).await?;
            while panel.lock().unwrap().app_window_title.is_none() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let p = panel.lock().unwrap();
            assert!(!p.app_waiting_unlock && p.app_switch_intent.is_none());
            assert_eq!(p.app_intent, Some(intent));
            Ok::<_, anyhow::Error>(())
        };
        tokio::select! {
            res = view(&viewer, &panel, &mut rx) => { res?; anyhow::bail!("unexpected disconnect"); }
            res = timeout(Duration::from_secs(4), peer) => res??,
        }
        Ok(())
    }

    #[tokio::test]
    async fn opening_ambiguous_app_selects_window_on_original_stream() -> Result<()> {
        let (_a, _b, viewer, host) = crate::tests::pair().await?;
        let panel = PanelRef::default();
        panel.lock().unwrap().app_intent = Some(AppIntent::Open("app".into()));
        let (actions, mut rx) = mpsc::unbounded_channel();
        let peer = async {
            let (mut tx, mut recv) = host.accept_bi().await?;
            let hello = read::<Hello<Settings>>(&mut recv).await?;
            assert!(hello.choose_on_open);
            let offer = Offer {
                single_app: VERSION, async_art: false,
                windows: [4, 5].map(|id| AppWindow {
                    id, pid: 7, title: format!("Test {id}"), width: 640, height: 480,
                }).to_vec(),
                art: Vec::new(),
            };
            let selection = offer_selection(&mut tx, &mut recv, &offer).await?;
            assert_eq!(selection, Selection { id: 5, pid: 7 });
            write(&mut tx, &CatalogError { error: "test ended".into(), desktop_state: None }).await?;
            tx.finish()?;
            Ok::<_, anyhow::Error>(())
        };
        let pick = async {
            loop {
                if panel.lock().unwrap().app_windows.is_some() { break; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            actions.send(Action::ChooseAppWindow(Selection { id: 99, pid: 7 }))?;
            actions.send(Action::ChooseAppWindow(Selection { id: 5, pid: 7 }))?;
            Ok::<_, anyhow::Error>(())
        };
        let (result, peer, pick) = timeout(Duration::from_secs(3), async {
            tokio::join!(view(&viewer, &panel, &mut rx), peer, pick)
        }).await?;
        peer?;
        pick?;
        assert!(result.unwrap_err().to_string().contains("test ended"));
        assert!(viewer.close_reason().is_none());
        Ok(())
    }

    #[tokio::test]
    async fn locked_reply_is_typed_for_catalog_picker_and_launch() -> Result<()> {
        for intent in [Some(AppIntent::Scan), Some(AppIntent::Picker), Some(AppIntent::Open("app".into()))] {
            let (_a, _b, viewer, host) = crate::tests::pair().await?;
            let panel = PanelRef::default();
            panel.lock().unwrap().app_intent = intent.clone();
            let (_actions, mut rx) = mpsc::unbounded_channel();
            let host = async {
                let (mut send, mut recv) = host.accept_bi().await?;
                let _: Hello<Settings> = read(&mut recv).await?;
                write(&mut send, &CatalogError {
                    error: "locked".into(),
                    desktop_state: Some(DesktopState::Locked),
                }).await?;
                send.finish()?;
                Ok::<_, anyhow::Error>(())
            };
            let controller = async {
                let result = if intent == Some(AppIntent::Scan) {
                    scan_app_catalog(&viewer, Settings::default()).await.map(|_| ())
                } else {
                    view(&viewer, &panel, &mut rx).await
                };
                let error = result.unwrap_err().downcast::<AppDesktopUnavailable>()?;
                assert_eq!(error.state, DesktopState::Locked);
                assert!(panel.lock().unwrap().frame.is_none());
                Ok::<_, anyhow::Error>(())
            };
            let (host, controller) = timeout(Duration::from_secs(3), async {
                tokio::join!(host, controller)
            }).await?;
            host?;
            controller?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn app_host_rejects_non_owner_before_enumerating_windows() -> Result<()> {
        let (_a, _b, c, d) = crate::tests::pair().await?;
        let p = PanelRef::default();
        let (_actions, mut rx) = mpsc::unbounded_channel();
        let state = Shared::default();
        timeout(Duration::from_secs(3), async {
            let client = async {
                let (mut send, _receive) = c.open_bi().await?;
                write(&mut send, &Hello::new(Settings::default())).await?;
                send.finish()?;
                Ok::<_, anyhow::Error>(())
            };
            let (host, client) = tokio::join!(run(false, &d, &p, &mut rx, &state, "test"), client);
            client?;
            assert!(host.unwrap_err().to_string().contains("远程应用"));
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        Ok(())
    }
}

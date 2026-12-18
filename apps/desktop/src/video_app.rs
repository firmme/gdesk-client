use super::*;
#[cfg(target_os = "macos")]
use mac::WindowInput;
use protocol::app_window::{AppWindow, Hello, MAX_WINDOWS, Offer, Ready, Selection, VERSION};

fn notify(p: &PanelRef) {
    if let Some((ctx, id)) = p.lock().unwrap().repaint.clone() {
        ctx.request_repaint_of(id);
    }
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum AppReply<T> {
    Value(T),
    Error { error: String },
}

async fn app_reply<T: serde::de::DeserializeOwned>(
    stream: &mut quinn::RecvStream,
    description: &str,
) -> Result<T> {
    match timeout(Duration::from_secs(70), read::<AppReply<T>>(stream)).await {
        Ok(Ok(AppReply::Value(value))) => Ok(value),
        Ok(Ok(AppReply::Error { error })) => {
            let error: String = error
                .chars()
                .filter(|c| !c.is_control())
                .take(180)
                .collect();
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
    let ready: Ready = if let Some(AppIntent::Open(id)) = intent {
        write(&mut tx, &Hello::open(mode, id)).await?;
        app_reply(&mut input, "应用窗口").await?
    } else {
        let mut hello = Hello::new(mode);
        hello.window_art = true;
        write(&mut tx, &hello).await?;
        let mut offer: Offer = app_reply(&mut input, "窗口列表").await?;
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
        let selection = loop {
            tokio::select! {
                action = rx.recv() => match action {
                    Some(Action::ChooseAppWindow(selection)) if offer.accepts(selection) => break selection,
                    Some(_) => {},
                    None => return Ok(()),
                },
                stopped = tx.stopped() => {
                    stopped?;
                    anyhow::bail!("远程应用：窗口列表已失效，请重新连接。");
                },
            }
        };
        write(&mut tx, &selection).await?;
        p.lock().unwrap().app_windows = None;
        notify(p);
        app_reply(&mut input, "所选窗口").await?
    };
    anyhow::ensure!(
        ready.single_app == VERSION,
        "远程应用：不支持这个会话版本。"
    );
    let interactive = {
        let mut panel = p.lock().unwrap();
        panel.app_window_title = Some(ready.title);
        panel.app_window_interactive = ready.interactive;
        panel.view_only = !ready.interactive || panel.profile.watch;
        panel.video.started = Some(Instant::now());
        panel.video.relay = c.remote_address().ip().is_loopback();
        panel.video.mode = mode;
        panel.video.rtt = c.rtt();
        !panel.view_only
    };
    let (motion, mut positions) = watch::channel(Position::default());
    if interactive {
        p.lock().unwrap().motion = Some(motion);
    }
    notify(p);
    let send_input = async {
        loop {
            tokio::select! {
                action = rx.recv() => match action {
                    Some(a) if interactive && input_action(&a) => write(&mut tx, &a).await?,
                    Some(_) => {},
                    None => return Ok(()),
                },
                value = positions.changed(), if interactive => {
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
            let mut panel = p.lock().unwrap();
            match reply {
                Reply::Blocked(value) => panel.video.blocked = value,
                Reply::Delay(ms) => panel.video.delay_ms = Some(ms),
                _ => continue,
            }
            drop(panel);
            notify(p);
        }
    };
    tokio::select! { res = render(c,p) => res, res = send_input => res, res = replies => res }
}

fn input_action(a: &Action) -> bool {
    match a {
        Action::Move(p)
        | Action::Button(_, _, p)
        | Action::Wheel(_, p)
        | Action::Scroll(_, _, p) => !p.relative,
        Action::Key(..) | Action::Release => true,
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
        monitor: None,
        relative_input: false,
        cursor_updates: false,
        target_cursor: false,
        ..mode
    }
}

pub(super) async fn host(
    c: &Connection,
    p: &PanelRef,
    mut tx: quinn::SendStream,
    mut input: quinn::RecvStream,
    hello: Hello<Settings>,
    owner_desktop: bool,
) -> Result<()> {
    anyhow::ensure!(
        owner_desktop && hello.supported() && !crate::service::is_host(),
        "远程应用：仅支持同一账号的设备。"
    );
    use protocol::app_window::{Catalog, CatalogError, CatalogRequest, MAX_APPS, valid_catalog_id};
    let mode = hello.settings.checked()?;
    let request = hello.catalog;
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
                write(
                    &mut tx,
                    &CatalogError {
                        error:
                            "无法读取被控端的应用目录，请检查被控设备是否已登录并在桌面运行 GDesk。"
                                .into(),
                    },
                )
                .await?
            }
        }
        tx.finish()?;
        let _ = timeout(Duration::from_secs(5), tx.stopped()).await;
        return Ok(());
    }

    let (target, selected) = if let Some(CatalogRequest::Open { id }) = request {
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
            #[cfg(target_os = "macos")]
            Ok(window) => (window, ()),
            Err(error) => {
                write(
                    &mut tx,
                    &CatalogError {
                        error: error
                            .to_string()
                            .chars()
                            .filter(|c| !c.is_control())
                            .take(180)
                            .collect(),
                    },
                )
                .await?;
                tx.finish()?;
                let _ = timeout(Duration::from_secs(5), tx.stopped()).await;
                return Ok(());
            }
        }
    } else {
        #[cfg(windows)]
        let listed = tokio::task::spawn_blocking(crate::app_window_windows::list).await??;
        #[cfg(windows)]
        let mut windows: Vec<AppWindow> = listed
            .iter()
            .map(|w| AppWindow {
                id: w.id,
                pid: w.pid,
                title: w.title.clone(),
                width: w.width,
                height: w.height,
            })
            .collect();
        #[cfg(target_os = "macos")]
        let mut windows = mac::app_windows().await?;
        for window in &mut windows {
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
        // Only authenticated same-account pickers request these ephemeral stills.
        static PICKER_ART: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
        let art = if wants_art && !windows.is_empty()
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
            windows,
            art,
        };
        write(&mut tx, &offer).await?;
        let selection: Selection = timeout(Duration::from_secs(120), read(&mut input)).await??;
        anyhow::ensure!(offer.accepts(selection), "Invalid single-window selection");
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
    #[cfg(target_os = "macos")]
    let _ = selected;
    #[cfg(target_os = "macos")]
    let captured = std::sync::atomic::AtomicBool::new(false);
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
        // Selection is an explicit request to focus this window once. If
        // Windows denies activation, continue viewing and keep input blocked.
        let _ = crate::app_window_windows::try_activate(&selected);
        let video = async move {
            let encoders = windows_encoders(&hardware_adapter_vendors(), mode.hevc);
            tokio::select! {
                biased;
                result = &mut worker => result?,
                result = encode(c, mode, rate, &encoders, receiver, &delay) => result,
            }
        };
        (video, false)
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
    );

    write(
        &mut tx,
        &Ready {
            single_app: VERSION,
            title: target.title.clone(),
            interactive: cfg!(any(windows, target_os = "macos")),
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
        #[cfg(target_os = "macos")]
        write(&mut tx, &Reply::Blocked(true)).await?;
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
        loop {
            let action = tokio::select! {
                action = actions.next() => Some(action.unwrap()?),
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

#[cfg(windows)]
struct WindowInput {
    target: crate::app_window_windows::Window,
    input: Input,
    last_move: u64,
}
#[cfg(windows)]
impl WindowInput {
    fn new(target: crate::app_window_windows::Window) -> Self {
        Self {
            target,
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
        position.pixel(Display {
            index: 0,
            x: self.target.x,
            y: self.target.y,
            w: self.target.width as i32,
            h: self.target.height as i32,
        })
    }

    fn apply(&mut self, action: Action) -> bool {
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
            _ => return false,
        };
        // No injection into a different foreground target, obscuring window,
        // privileged desktop, or after bounds change. No auto-activation.
        if !crate::app_window_windows::allows_input(&self.target, at)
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

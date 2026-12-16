//! Apply local inbound policy after peer authentication and before starting session I/O.
use super::*;
use eframe::egui;
#[cfg(windows)]
use windows_sys::Win32::UI::Shell::IsUserAnAdmin;

#[cfg(windows)]
pub fn elevated() -> bool {
    static VALUE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *VALUE.get_or_init(|| unsafe { IsUserAnAdmin() != 0 })
}

#[cfg(target_os = "macos")]
pub fn elevated() -> bool {
    false
}
use tokio::sync::oneshot;
const WAIT: Duration = Duration::from_secs(60);
// Hold through the entire session so an existing controller cannot approve another.
pub static DESKTOP: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub fn eligible(kind: Kind, caller: bool, diag: bool) -> bool {
    !diag && !caller && kind == Kind::Desktop
}

// This opt-in changes app confirmation, never group authorization or runtime permissions.
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Unattended {
    same_group: bool,
}

impl Unattended {
    pub fn allows(&self, kind: Kind, caller: bool, authorized_group_peer: bool) -> bool {
        self.same_group
            && !matches!(kind, Kind::Assist | Kind::Tcp)
            && !caller
            && kind != Kind::Benchmark
            && authorized_group_peer
    }

    fn path() -> std::path::PathBuf {
        identity::home().join("unattended.json")
    }

    pub fn load() -> Result<Self> {
        match std::fs::read(Self::path()) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    fn save(&self) -> Result<()> {
        use std::io::Write;
        let path = Self::path();
        let temp = path.with_file_name(format!(".unattended-{:016x}.tmp", rand::random::<u64>()));
        let bytes = serde_json::to_vec_pretty(self)?;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp)?;
        let written = file.write_all(&bytes).and_then(|_| file.sync_all());
        drop(file);
        let result = written.and_then(|_| std::fs::rename(&temp, &path));
        if result.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
        Ok(result?)
    }
}

impl Model {
    pub fn set_unattended(&mut self, policy: Unattended) {
        self.host_power = if policy.same_group {
            power::Awake::request(false)
        } else {
            None
        };
        self.unattended = policy;
    }
}

pub fn unattended_menu(ui: &mut egui::Ui, state: &Shared, error: &mut Option<String>) {
    let mut policy = state.lock().unwrap().unattended.clone();
    ui.menu_button(
        if policy.same_group { "无人值守 · 已开启" } else { "无人值守 · 关闭" },
        |ui| {
            ui.set_min_width(340.);
            if interactive_admin() {
                ui.label("开启后，同账号设备无需确认即可控制管理员桌面。仅本次运行有效，不开放文件、终端或端口映射。");
            } else {
                ui.label("同账号设备无需确认即可查看屏幕、控制键鼠、访问剪贴板、读写和删除文件、执行终端命令。端口映射仍需逐次确认。请仅在可信设备登录。");
            }
            ui.label("开启后，GDesk 运行期间会阻止系统空闲睡眠，增加耗电。屏幕仍可自动关闭，远程桌面接入时会请求亮屏。");
            if policy.same_group && state.lock().unwrap().host_power.is_none() {
                ui.colored_label(egui::Color32::RED, "无法阻止系统自动睡眠");
            }
            #[cfg(target_os = "macos")]
            ui.label("Mac 须已登录且 GDesk 正在运行。");
            let guard = DESKTOP.try_lock().ok();
            if guard.is_none() {
                ui.label("请先结束当前接入会话或请求，再更改设置。");
            }
            if ui.add_enabled(guard.is_some(), egui::Checkbox::new(
                &mut policy.same_group, "允许同账号设备无人值守接入"
            )).changed() && guard.is_some() {
                match if interactive_admin() { Ok(()) } else { policy.save() } {
                    Ok(()) => {
                        state.lock().unwrap().set_unattended(policy);
                        *error = None;
                    }
                    Err(e) => *error = Some(format!("保存失败：{e}")),
                }
            }
            if let Some(error) = error.as_deref() {
                ui.colored_label(egui::Color32::RED, error);
            }
        },
    );
}

struct Prompt {
    port: Option<u16>,
    target_label: Option<String>,
    kind: Kind,
    peer: String,
    deadline: Instant,
    notify: bool,
    reply: oneshot::Sender<bool>,
}
#[derive(Default)]
pub struct Permit(Option<Prompt>);

impl Permit {
    pub fn cancel(&mut self) {
        self.0 = None;
    }

    fn request(&mut self, peer: &str, kind: Kind, now: Instant) -> Result<oneshot::Receiver<bool>> {
        anyhow::ensure!(
            self.0
                .as_ref()
                .is_none_or(|p| p.reply.is_closed() || now >= p.deadline),
            "已有请求等待确认"
        );
        let (reply, rx) = oneshot::channel();
        self.0 = Some(Prompt {
            port: None,
            target_label: None,
            peer: peer.to_owned(),
            kind,
            deadline: now + WAIT,
            notify: true,
            reply,
        });
        Ok(rx)
    }

    fn decide(&mut self, allow: bool, now: Instant) {
        if let Some(p) = self.0.take() {
            let _ = p.reply.send(allow && now < p.deadline);
        }
    }

    #[cfg(test)]
    pub fn approve_for_test(&mut self) {
        self.decide(true, Instant::now());
    }
}

pub async fn authorize(
    state: &Shared,
    peer: &str,
    kind: Kind,
    conn: &quinn::Connection,
) -> Result<()> {
    authorize_port(state, peer, kind, conn, None).await
}
pub async fn authorize_port(
    state: &Shared,
    peer: &str,
    kind: Kind,
    conn: &quinn::Connection,
    port: Option<u16>,
) -> Result<()> {
    authorize_port_target(state, peer, kind, conn, port, None).await
}

pub async fn authorize_port_target(
    state: &Shared,
    peer: &str,
    kind: Kind,
    conn: &quinn::Connection,
    port: Option<u16>,
    target_label: Option<String>,
) -> Result<()> {
    let rx = {
        let mut model = state.lock().unwrap();
        let rx = model.permit.request(peer, kind, Instant::now())?;
        let prompt = model.permit.0.as_mut().unwrap();
        prompt.port = port;
        prompt.target_label = target_label;
        rx
    };
    tokio::select! {
        _=conn.closed()=>anyhow::bail!("发起端已断开"),
        decision=timeout(WAIT,rx)=>{
            anyhow::ensure!(matches!(decision,Ok(Ok(true))),"连接请求被拒绝、取消或超时");
            Ok(())
        }
    }
}

pub fn show(ui: &mut egui::Ui, state: &Shared, peers: &[Device]) {
    #[cfg(windows)]
    if interactive_admin() {
        ui.heading("管理员桌面");
        ui.label(
            "默认每次连接需要确认；开启无人值守后同账号设备可直接接入。关闭窗口可停止远程访问。",
        );
        ui.label("文件、终端、端口映射与主动连接已禁用。Windows 安全桌面需现场确认。");
        ui.separator();
    }
    let mut model = state.lock().unwrap();
    #[cfg(windows)]
    let active = !model.sessions.is_empty();
    let permit = &mut model.permit;
    if permit
        .0
        .as_ref()
        .is_some_and(|p| p.reply.is_closed() || Instant::now() >= p.deadline)
    {
        permit.cancel();
    }
    let Some(p) = permit.0.as_mut() else {
        #[cfg(windows)]
        if interactive_admin() {
            ui.strong(if active {
                "管理员桌面已连接，可在顶部断开"
            } else {
                "等待远程桌面请求"
            });
        }
        return;
    };
    if p.notify {
        p.notify = false;
        ui.ctx()
            .send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ui.ctx()
            .send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                egui::UserAttentionType::Critical,
            ));
    }
    let name = peers.iter().find(|d| d.id == p.peer).map(|d| d.name.as_str());
    let modal =
        egui::Modal::new(egui::Id::new(("desktop-approval", p.deadline))).show(ui.ctx(), |ui| {
            ui.set_width(520.);
            let (title, access) = match p.kind {
                Kind::Desktop if elevated() => (
                    "允许本次管理员桌面连接？",
                    "查看屏幕、控制键鼠、操作管理员程序并访问剪贴板",
                ),
                Kind::Assist => ("允许本次远程协助？", "查看屏幕、控制键鼠并访问剪贴板"),
                Kind::Desktop => ("允许本次远程桌面连接？", "查看屏幕、控制键鼠并访问剪贴板"),
                Kind::Terminal => ("允许本次终端连接？", "以当前用户身份执行命令"),
                Kind::Files => (
                    "允许本次文件管理连接？",
                    "读取、修改和删除当前用户可访问的文件",
                ),
                Kind::Tcp => ("允许本次端口映射连接？", "访问本机网络服务"),
                Kind::Benchmark => ("允许测速？", "进行网络测速"),
            };
            ui.heading(title);
            if let Some(label) = &p.target_label {
                ui.strong(format!("仅本次 · {label}"));
            } else if let Some(port) = p.port {
                ui.strong(format!("仅本次 · 127.0.0.1:{port}"));
            }
            if let Some(name) = name {
                ui.label(format!("请求设备　{name}"));
            } else if p.kind == Kind::Assist {
                ui.strong("此设备不在你的账号设备列表中。");
            }
            if p.kind == Kind::Assist {
                ui.monospace(format!("请求设备 ID　{}", assist::machine(&p.peer)));
            } else {
                ui.monospace(&p.peer);
            }
            ui.separator();
            ui.label(format!("允许后，对方将能{access}。请先核对请求设备。"));
            ui.weak(format!(
                "{} 秒后自动拒绝",
                p.deadline
                    .saturating_duration_since(Instant::now())
                    .as_secs_f32()
                    .ceil()
            ));
            #[cfg(target_os = "macos")]
            let ready = !p.kind.is_desktop() || service::screen_access();
            #[cfg(windows)]
            let ready = true;
            #[cfg(target_os = "macos")]
            if !ready {
                ui.colored_label(
                    egui::Color32::RED,
                    "请先在系统设置中允许 GDesk 录制屏幕，再接受远程桌面连接。",
                );
                service::screen_settings(ui);
            }
            ui.horizontal(|ui| {
                if ui.button("拒绝").clicked() {
                    Some(false)
                } else if ui
                    .add_enabled(ready, egui::Button::new("仅允许本次连接"))
                    .clicked()
                {
                    Some(true)
                } else {
                    None
                }
            })
            .inner
        });
    if modal.should_close() {
        permit.decide(false, Instant::now());
    } else if let Some(allow) = modal.inner {
        permit.decide(allow, Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unattended_is_opt_in_and_only_for_authorized_inbound_connections() -> Result<()> {
        let policy = Unattended::default();
        assert!(!policy.allows(Kind::Desktop, false, true));
        let policy = Unattended { same_group: true };
        let mut policy: Unattended = serde_json::from_slice(&serde_json::to_vec(&policy)?)?;
        assert!(policy.allows(Kind::Desktop, false, true));
        assert!(!policy.allows(Kind::Desktop, true, true));
        assert!(!policy.allows(Kind::Desktop, false, false));
        for kind in [Kind::Desktop, Kind::Terminal, Kind::Files] {
            assert!(policy.allows(kind, false, true));
            assert!(!policy.allows(kind, false, false));
            assert!(!policy.allows(kind, true, true));
        }
        assert!(!policy.allows(Kind::Benchmark, false, true));
        assert!(!policy.allows(Kind::Assist, false, true));
        assert!(!policy.allows(Kind::Tcp, false, true));
        policy.same_group = false;
        assert!(!policy.allows(Kind::Desktop, false, true));
        Ok(())
    }

    #[tokio::test]
    async fn mapping_requires_approval_for_the_requested_port() -> Result<()> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (_a, _b, caller, host) = crate::tests::pair().await?;
        let state = Shared::default();
        let r = net::Request {
            sid: "test".into(),
            peer: "peer".into(),
            ticket: String::new(),
            caller: false,
            kind: Kind::Tcp,
            key: Arc::new(SigningKey::generate(&mut rand::rngs::OsRng)),
            out: mpsc::channel(1).0,
            route: String::new(),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let check = async {
            let mut request = caller.open_uni().await?;
            request.write_u16(port).await?;
            request.finish()?;
            loop {
                {
                    let mut model = state.lock().unwrap();
                    if let Some(prompt) = &model.permit.0 {
                        assert_eq!(prompt.port, Some(port));
                        model.permit.decide(true, Instant::now());
                        break;
                    }
                }
                tokio::task::yield_now().await;
            }
            assert_eq!(caller.accept_uni().await?.read_u16().await?, port);
            let (mut tx, _rx) = caller.open_bi().await?;
            tx.write_u16(port).await?;
            tx.write_all(b"ok").await?;
            let (mut stream, _) = listener.accept().await?;
            let mut buf = [0; 2];
            stream.read_exact(&mut buf).await?;
            assert_eq!(&buf, b"ok");
            Ok::<_, anyhow::Error>(())
        };
        tokio::select! {
            res=tools::run(&r,&host,&state,false)=>{res?;anyhow::bail!("early exit")},
            res=timeout(Duration::from_secs(4),check)=>res?,
        }
    }

    #[tokio::test]
    async fn live_link_waits_for_consent_and_cancels_on_disconnect() -> Result<()> {
        let (_a, _b, caller, host) = crate::tests::pair().await?;
        let state = Shared::default();
        for allow in [true, false] {
            let decision = authorize(&state, "peer", Kind::Desktop, &host);
            tokio::pin!(decision);
            assert!(futures_util::poll!(&mut decision).is_pending());
            state.lock().unwrap().permit.decide(allow, Instant::now());
            assert_eq!(decision.await.is_ok(), allow);
        }
        let pending = authorize(&state, "peer", Kind::Desktop, &host);
        tokio::pin!(pending);
        assert!(futures_util::poll!(&mut pending).is_pending());
        caller.close(0u32.into(), b"stop");
        assert!(timeout(Duration::from_secs(3), pending).await?.is_err());
        assert!(
            state
                .lock()
                .unwrap()
                .permit
                .request("another", Kind::Desktop, Instant::now())
                .is_ok()
        );
        Ok(())
    }
    #[test]
    fn only_inbound_interactive_desktop_can_prompt() {
        assert!(eligible(Kind::Desktop, false, false));
        assert!(!eligible(Kind::Desktop, true, false));
        assert!(!eligible(Kind::Desktop, false, true));
        for kind in [Kind::Files, Kind::Terminal, Kind::Tcp, Kind::Benchmark] {
            assert!(!eligible(kind, false, false));
        }
    }
    #[test]
    fn decisions_are_single_session_and_expire() {
        let mut p = Permit::default();
        let t = Instant::now();
        let mut first = p.request("a", Kind::Desktop, t).unwrap();
        assert!(p.request("b", Kind::Desktop, t).is_err());
        p.decide(true, t);
        assert!(first.try_recv().unwrap());
        let mut again = p.request("a", Kind::Desktop, t).unwrap();
        assert!(again.try_recv().is_err());
        p.decide(false, t);
        assert!(!again.try_recv().unwrap());
        let mut late = p.request("b", Kind::Desktop, t).unwrap();
        p.decide(true, t + WAIT);
        assert!(!late.try_recv().unwrap());
        drop(p.request("c", Kind::Desktop, t).unwrap());
        let mut next = p.request("d", Kind::Desktop, t).unwrap();
        p.cancel();
        assert!(next.try_recv().is_err());
    }
}

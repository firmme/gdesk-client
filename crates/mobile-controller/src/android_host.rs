//! Inbound, locally attended Android screen sharing. Local JNI callbacks are
//! separate from peer traffic: a received packet can request but never grant control.
use super::*;
use tokio::sync::watch;

use protocol::AndroidAccess as Access;
trait WireAccess: Sized {
    fn parse(v: &Value) -> Option<Self>;
    fn wire(self) -> &'static str;
}
impl WireAccess for Access {
    fn parse(v: &Value) -> Option<Self> {
        match v.as_str()? {
            "view" => Some(Self::View),
            "control" => Some(Self::Control),
            _ => None,
        }
    }
    fn wire(self) -> &'static str {
        match self {
            Self::View => "view",
            Self::Control => "control",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Asked(Access),
    Sharing {
        access: Access,
        width: u32,
        height: u32,
        upgrade: bool,
    },
    Ended,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct State {
    phase: Phase,
    revision: u64,
}
#[derive(Debug)]
pub struct HostFrame {
    pub epoch: u32,
    pub source: [u32; 2],
    pub size: [u32; 2],
    pub key: bool,
    pub csd: Vec<u8>,
    pub bytes: Vec<u8>,
}
#[derive(Clone, Default)]
pub(super) struct Bridge(Arc<Mutex<Option<Ingress>>>);
struct Ingress {
    sid: String,
    state: watch::Sender<State>,
    frames: mpsc::Sender<HostFrame>,
    epoch: u32,
    size: [u32; 2],
    source: [u32; 2],
    needs_key: bool,
    last_ask: Option<Instant>,
}
fn valid_source(w: u64, h: u64) -> bool {
    (1..=16384).contains(&w) && (1..=16384).contains(&h)
}
impl Bridge {
    fn with<T>(&self, sid: &str, f: impl FnOnce(&mut Ingress) -> T) -> Option<T> {
        let mut locked = self.0.lock().unwrap_or_else(|e| e.into_inner());
        locked.as_mut().filter(|g| g.sid == sid).map(f)
    }
    fn begin(
        &self,
        id: &str,
        requested: Access,
    ) -> Result<(watch::Receiver<State>, mpsc::Receiver<HostFrame>)> {
        let (state, rx) = watch::channel(State {
            phase: Phase::Asked(requested),
            revision: 0,
        });
        let (frames, data) = mpsc::channel(3);
        let mut locked = self.0.lock().unwrap_or_else(|e| e.into_inner());
        ensure!(locked.is_none(), "Android host busy");
        *locked = Some(Ingress {
            sid: id.to_owned(),
            state,
            frames,
            epoch: 0,
            size: [0; 2],
            source: [0; 2],
            needs_key: true,
            last_ask: None,
        });
        Ok((rx, data))
    }
    fn finish(&self, id: &str) {
        let mut locked = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if locked.as_ref().is_some_and(|g| g.sid == id) {
            *locked = None
        }
    }
    pub(super) fn revoke(&self) {
        if let Some(g) = self.0.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            g.set(Phase::Ended);
        }
    }
    pub(super) fn signal(&self, id: &str, kind: &str, payload: &str) -> bool {
        if id.is_empty() || id.len() > 128 || payload.len() > 2048 {
            return false;
        }
        let data: Value = match serde_json::from_str(payload) {
            Ok(v) => v,
            Err(_) if matches!(kind, "stop" | "deny") => Value::Null,
            Err(_) => return false,
        };
        self.with(id, |g| {
            let current = g.phase();
            match (kind, current) {
                ("stop" | "deny", _) => {
                    g.set(Phase::Ended);
                    true
                }
                ("ready", Phase::Asked(requested)) => {
                    let (Some(access), Some(w), Some(h)) = (
                        Access::parse(&data["access"]),
                        data["width"].as_u64(),
                        data["height"].as_u64(),
                    ) else {
                        return false;
                    };
                    if (requested == Access::View && access == Access::Control)
                        || !valid_source(w, h)
                    {
                        return false;
                    }
                    g.set(Phase::Sharing {
                        access,
                        width: w as u32,
                        height: h as u32,
                        upgrade: false,
                    });
                    true
                }
                (
                    "access",
                    Phase::Sharing {
                        access: previous,
                        width,
                        height,
                        upgrade,
                    },
                ) => {
                    let Some(access) = Access::parse(&data["access"]) else {
                        return false;
                    };
                    if access == Access::Control && (previous != Access::View || !upgrade) {
                        return false;
                    }
                    g.set(Phase::Sharing {
                        access,
                        width,
                        height,
                        upgrade: false,
                    });
                    true
                }
                _ => false,
            }
        }) == Some(true)
    }
    pub(super) fn video(&self, id: &str, f: HostFrame) -> bool {
        if f.epoch == 0
            || !valid_source(f.source[0] as u64, f.source[1] as u64)
            || f.size[0] < 4
            || f.size.iter().any(|v| !(2..=4096).contains(v) || v % 2 != 0)
            || u64::from(f.size[0]) * u64::from(f.size[1]) > 3840 * 2160
            || f.bytes.is_empty()
            || f.bytes.len() > 4 * 1024 * 1024
            || f.csd.len() > 64 * 1024
        {
            return false;
        }
        self.with(id, |g| {
            if !matches!(g.phase(), Phase::Sharing { .. }) || f.epoch < g.epoch {
                return false;
            }
            if f.epoch > g.epoch {
                g.epoch = f.epoch;
                g.size = f.size;
                g.source = f.source;
                g.needs_key = true;
            } else if f.size != g.size || f.source != g.source {
                return false;
            }
            if (g.needs_key && !f.key) || (f.key && f.csd.is_empty()) {
                return false;
            }
            let ok = g.frames.try_send(f).is_ok();
            g.needs_key = !ok;
            ok
        }) == Some(true)
    }
    // A remote request to restrict can take effect immediately. A request to
    // elevate *only* marks the local prompt pending. Native supplies the grant.
    fn request(&self, id: &str, want: Access) -> bool {
        self.with(id, |g| {
            let Phase::Sharing {
                access,
                width,
                height,
                upgrade,
            } = g.phase()
            else {
                return false;
            };
            if want == Access::View {
                g.set(Phase::Sharing {
                    access: Access::View,
                    width,
                    height,
                    upgrade: false,
                });
                return false;
            }
            if access == Access::Control
                || upgrade
                || g.last_ask
                    .is_some_and(|t| t.elapsed() < Duration::from_secs(5))
            {
                return false;
            }
            g.last_ask = Some(Instant::now());
            g.set(Phase::Sharing {
                access,
                width,
                height,
                upgrade: true,
            });
            true
        })
        .unwrap_or(false)
    }
    fn can_input(&self, id: &str) -> bool {
        self.with(id, |g| {
            matches!(
                g.phase(),
                Phase::Sharing {
                    access: Access::Control,
                    ..
                }
            )
        })
        .unwrap_or(false)
    }
}
impl Ingress {
    fn phase(&self) -> Phase {
        self.state.borrow().phase
    }
    fn set(&self, phase: Phase) {
        self.state.send_modify(|s| {
            s.phase = phase;
            s.revision = s.revision.wrapping_add(1);
        });
    }
}
pub(super) fn inbound_allowed(
    android: bool,
    logged_in: bool,
    same: bool,
    cross: bool,
    kind: Kind,
    confirm_only: bool,
) -> bool {
    android
        && logged_in
        && match (kind, confirm_only) {
            (Kind::Desktop, false) => same,
            (Kind::Assist, true) => cross,
            _ => false,
        }
}
fn emit(ev: &Event<'_>, sid: &str, name: &str, mut details: Value) -> Result<()> {
    details["sid"] = json!(sid);
    details["event"] = json!(name);
    ev(&format!("host {details}"), &[])
}
struct Guard<'a> {
    bridge: Bridge,
    sid: &'a str,
    event: &'a Event<'a>,
}
impl Drop for Guard<'_> {
    fn drop(&mut self) {
        self.bridge.finish(self.sid);
        let _ = emit(
            self.event,
            self.sid,
            "stop",
            json!({"reason":"session-ended"}),
        );
    }
}
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct Profile {
    size: u32,
    fps: u32,
    rate: u32,
}
impl Profile {
    fn read(v: &Value) -> Self {
        Self {
            size: v["size"].as_u64().unwrap_or(5).min(11) as u32,
            fps: [10, 15, 24, 25, 30, 45, 50, 60]
                .into_iter()
                .rev()
                .find(|f| u64::from(*f) <= v["fps"].as_u64().unwrap_or(30))
                .unwrap_or(10),
            rate: v["rate"].as_u64().unwrap_or(8).clamp(1, 40) as u32,
        }
    }
    fn json(self) -> Value {
        json!({"size":self.size,"fps":self.fps,"rate":self.rate,"hevc":false})
    }
}
async fn read_small(r: &mut quinn::RecvStream) -> Result<Value> {
    let n = r.read_u32().await? as usize;
    ensure!(
        (1..=65536).contains(&n),
        "invalid Android control packet size"
    );
    let mut b = vec![0; n];
    r.read_exact(&mut b).await?;
    Ok(serde_json::from_slice(&b)?)
}
pub(super) async fn inbound(
    req: net::Request,
    mut routes: mpsc::Receiver<Msg>,
    name: String,
    bridge: Bridge,
    event: &Event<'_>,
    observed:crate::Shared,
) -> Result<()> {
    let link = timeout(
        Duration::from_secs(17),
        net::connect(&req, &mut routes, &observed),
    )
    .await??;
    req.out.send(Msg::Ready(req.sid.clone())).await?;
    ensure!(
        matches!(timeout(Duration::from_secs(8),routes.recv()).await?,Some(Msg::Start(id)) if id==req.sid)
    );
    let c = &link.conn;
    tokio::select! {
        r=serve(c,&req.sid,&req.peer,&name,bridge,event,Some(&req.out))=>r,
        _=c.closed()=>Ok(())
    }
}
async fn serve(
    c: &quinn::Connection,
    sid: &str,
    peer: &str,
    name: &str,
    bridge: Bridge,
    event: &Event<'_>,
    audit: Option<&mpsc::Sender<Msg>>,
) -> Result<()> {
    let (mut tx, mut rx) = timeout(Duration::from_secs(8), c.accept_bi()).await??;
    let hello = timeout(Duration::from_secs(5), read_small(&mut rx)).await??;
    ensure!(
        hello.is_object() && ["single_app","app_catalog","unlock_app"].iter().all(|k|
            matches!(hello.get(*k),None|Some(Value::Null|Value::Bool(false))))
    );
    let enhanced = hello["enhanced"] == true;
    let access = Access::parse(&hello["android_access"]).unwrap_or(Access::View);
    let negotiated = enhanced && Access::parse(&hello["android_access"]).is_some();
    let mode = Cell::new(Profile::read(hello.get("settings").unwrap_or(&hello)));
    let (state, frames) = bridge.begin(sid, access)?;
    let _guard = Guard {
        bridge: bridge.clone(),
        sid,
        event,
    };
    let mut request = mode.get().json();
    request["peer"] = json!(peer);
    request["name"] = json!(name);
    request["access"] = json!(access.wire());
    emit(event, sid, "request", request)?;
    let mut state = state;
    // A peer must wait for the approved Screens handshake before sending input.
    let initial = tokio::select! {biased;
        early=rx.read_u8()=>{let _=early;c.close(1u32.into(),b"consent");bail!("premature Android control")},
        v=timeout(Duration::from_secs(55),state.wait_for(|s|!matches!(s.phase,Phase::Asked(_))))=>match v{
            Ok(r)=>r?.phase,Err(_)=>{c.close(1u32.into(),b"consent");bail!("Android consent timeout")}
        },
    };
    let Phase::Sharing {
        access,
        width,
        height,
        ..
    } = initial
    else {
        c.close(1u32.into(), b"consent");
        bail!("Android consent denied")
    };
    let list = json!([[0, format!("Android · {width}\u{d7}{height}")]]);
    let screen = if enhanced {
        json!({"screens":list,"android_host":true,"android_access":access.wire(),"mac":false,"desktop_text_input":true})
    } else {
        list
    };
    timeout(Duration::from_secs(3), write(&mut tx, &screen.to_string())).await??;
    if let Some(out) = audit {
        let _ = out.try_send(Msg::ConnectionOpened(sid.into()));
    }
    // The two stream readers each live across selects. Never cancel a
    // length-prefixed read half way through its payload.
    let inputs =
        futures_util::stream::unfold(
            rx,
            |mut s| async move { Some((read_small(&mut s).await, s)) },
        );
    tokio::pin!(inputs);
    let mut stop_watch = state.clone();
    let control = async {
        let mut upgrade_deadline = None::<tokio::time::Instant>;
        let mut pointer_seq = 0;
        loop {
            let action = tokio::select! {
                biased;
                changed=state.changed()=>{
                    changed?;
                    let phase=state.borrow_and_update().phase;
                    let Phase::Sharing{access,upgrade,..}=phase else{return Ok::<(),anyhow::Error>(())};
                    if !upgrade{
                        upgrade_deadline=None;
                        emit(event,sid,"access",json!({"access":access.wire()}))?;
                        if negotiated {timeout(Duration::from_secs(3),write(&mut tx,&json!({"AndroidAccess":access.wire()}).to_string())).await??;}
                    }
                    continue;
                }
                _=async{if let Some(t)=upgrade_deadline{tokio::time::sleep_until(t).await}else{std::future::pending().await}}=>{
                    upgrade_deadline=None;bridge.signal(sid,"access",r#"{"access":"view"}"#);continue;
                }
                v=inputs.next()=>v.ok_or_else(||anyhow::anyhow!("control stream ended"))??,
                dg=c.read_datagram()=>{let bytes=dg?; if !bridge.can_input(sid){continue}let Some(pos)=pointer_datagram(&bytes)else{continue};json!({"Move":pos})}
            };
            if let Some(want) = Access::parse(&action["AndroidAccess"]) {
                if negotiated {
                    if bridge.request(sid, want) {
                        upgrade_deadline =
                            Some(tokio::time::Instant::now() + Duration::from_secs(45));
                        emit(
                            event,
                            sid,
                            "upgrade",
                            json!({"peer":peer,"name":name,"access":"control"}),
                        )?;
                    } else if want == Access::Control && !bridge.can_input(sid) {
                        timeout(
                            Duration::from_secs(3),
                            write(&mut tx, r#"{"AndroidAccess":"view"}"#),
                        )
                        .await??;
                    }
                }
                continue;
            }
            if let Some(settings) = action.get("Mode").filter(|v| v.is_object()) {
                let next = Profile::read(settings);
                if mode.replace(next) != next {
                    emit(event, sid, "configure", next.json())?;
                }
                continue;
            }
            if action == "Refresh" {
                emit(event, sid, "keyframe", json!({}))?;
                continue;
            }
            if bridge.can_input(sid) && input_ok(&action, &mut pointer_seq) {
                emit(event, sid, "input", json!({"action":action}))?;
            }
        }
    };
    tokio::select! {biased;_ = stop_watch.wait_for(|s|s.phase==Phase::Ended)=>Ok(()),r=control=>r,r=media(c,frames,&mode)=>r}
}
fn pointer_datagram(b: &[u8]) -> Option<Value> {
    if !(b.len() == 12 || b.len() == 13) || (b.len() == 13 && b[12] != 0) {
        return None;
    }
    Some(
        json!({"seq":u64::from_be_bytes(b[0..8].try_into().ok()?),"x":u16::from_be_bytes(b[8..10].try_into().ok()?),"y":u16::from_be_bytes(b[10..12].try_into().ok()?),"relative":false}),
    )
}
fn position(v: &Value, seq: &mut u64, ordered: bool) -> bool {
    let Some(n) = v["seq"].as_u64() else {
        return false;
    };
    if !["x", "y"]
        .iter()
        .all(|k| v[*k].as_u64().is_some_and(|n| n <= 65535))
    {
        return false;
    }
    if v.get("relative")
        .is_some_and(|v| v.as_bool() != Some(false))
        || (ordered && n <= *seq && *seq != 0)
    {
        return false;
    }
    *seq = (*seq).max(n);
    true
}
fn input_ok(a: &Value, seq: &mut u64) -> bool {
    if a == "Release" {
        return true;
    }
    let Some(o) = a.as_object().filter(|m| m.len() == 1) else {
        return false;
    };
    let (k, v) = o.iter().next().unwrap();
    match k.as_str() {
        "Move" => position(v, seq, true),
        "Button" => v.as_array().is_some_and(|p| {
            p.len() == 3
                && p[0].as_u64().is_some_and(|b| b <= 2)
                && p[1].is_boolean()
                && position(&p[2], seq, false)
        }),
        "Wheel" => v.as_array().is_some_and(|p| {
            p.len() == 2
                && p[0].as_i64().is_some_and(|x| x.unsigned_abs() <= 32768)
                && position(&p[1], seq, false)
        }),
        "Scroll" => v.as_array().is_some_and(|p| {
            p.len() == 3
                && p[..2]
                    .iter()
                    .all(|v| v.as_i64().is_some_and(|x| x.unsigned_abs() <= 32768))
                && position(&p[2], seq, false)
        }),
        "Key" => v.as_array().is_some_and(|p| {
            p.len() == 2 && p[0].as_u64().is_some_and(|k| k <= 65535) && p[1].is_boolean()
        }),
        "AndroidNavigation" => matches!(v.as_str(), Some("back" | "home" | "recents")),
        "AndroidText" | "Text" => v.as_str().is_some_and(|s| !s.is_empty() && s.len() <= 8192),
        _ => false,
    }
}
async fn media(
    c: &quinn::Connection,
    mut frames: mpsc::Receiver<HostFrame>,
    mode: &Cell<Profile>,
) -> Result<()> {
    let mut active: Option<(u32, super::host_nut::Mux, quinn::SendStream)> = None;
    let mut readers = tokio::task::JoinSet::new();
    loop {
        let f = frames
            .recv()
            .await
            .ok_or_else(|| anyhow::anyhow!("Android capture ended"))?;
        let epoch = active.as_ref().map(|(epoch, ..)| *epoch);
        if epoch != Some(f.epoch) {
            if !f.key {
                continue;
            }
            if let Some((_, _, mut old)) = active.take() {
                let _ = old.finish();
            }
            readers.abort_all();
            while readers.join_next().await.is_some() {}
            let p = mode.get();
            let (mut stream, mut ack) = timeout(Duration::from_secs(5), c.open_bi()).await??;
            stream.set_priority(-2)?;
            let mut header = p.json();
            header["fit"] = json!({"width":f.size[0],"height":f.size[1],"follow_source":false});
            header["source_size"] = json!(f.source);
            let (mux, prefix) = super::host_nut::Mux::new(f.size[0], f.size[1], p.fps, &f.csd)?;
            timeout(Duration::from_secs(5), async {
                write(&mut stream, &header.to_string()).await?;
                stream.write_all(&prefix).await?;
                Ok::<_, anyhow::Error>(())
            })
            .await??;
            readers.spawn(async move {
                let mut buf = [0; 256];
                while let Ok(Some(_)) = ack.read(&mut buf).await {}
            });
            active = Some((f.epoch, mux, stream));
        }
        let (_, mux, stream) = active.as_mut().unwrap();
        let packet = mux.frame(f.key, &f.bytes)?;
        timeout(Duration::from_secs(5), stream.write_all(&packet)).await??;
    }
}

#[cfg(test)]
#[path = "android_host_tests.rs"]
mod tests;

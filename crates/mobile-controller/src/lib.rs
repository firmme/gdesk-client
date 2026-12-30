use anyhow::{Result, bail, ensure};
use ed25519_dalek::SigningKey;
use futures_util::{SinkExt, StreamExt};
use protocol::*;
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::mpsc,
    time::timeout,
};
use tokio_tungstenite::{connect_async, tungstenite::Message};

mod android_host;
mod host_nut;
pub use android_host::HostFrame;
mod client;
mod clipboard;
mod clipboard_bulk;
mod files;
#[path = "../../../apps/desktop/src/mapping.rs"]
mod mapping;
#[path = "../../../apps/desktop/src/window_picker.rs"]
mod window_picker;
#[path = "../../../apps/desktop/src/net.rs"]
mod net;
mod nut;
mod port_forward;
#[path = "../../../apps/desktop/src/punch.rs"]
mod punch;
mod terminal;
#[cfg(not(test))]
use protocol::endpoints::{COORDINATOR as URL, HOST};
// Unit tests never open the stock relay. The opt-in integration fixture binds
// a real in-memory coordinator and its WebSocket relay to loopback exclusively.
#[cfg(test)]
const URL:&str="ws://127.0.0.1:19867";
#[cfg(test)]
const HOST:&str="127.0.0.1";
// The coordinator's authenticated roster is the authority for the peer's
// independently observed address. A client Route hint alone must never
// enable the bounded rendezvous. Keep only current online peers and clear
// the state on account changes, just as on desktop.
type Shared = Arc<Mutex<std::collections::HashMap<String,std::net::IpAddr>>>;
fn note(_: &Shared, _: impl Into<String>) {}
fn update_observed_peers(state:&Shared, peers:&[Device]) {
    let next=peers.iter().filter(|d|d.online).filter_map(|d| {
        let ip=d.last_ip.as_ref()?.parse().ok()?;
        punch::public(std::net::SocketAddr::new(ip,1)).then(||(d.id.clone(),ip))
    }).collect();
    *state.lock().unwrap_or_else(|e|e.into_inner())=next;
}
fn clear_observed_peers(state:&Shared) {
    state.lock().unwrap_or_else(|e|e.into_inner()).clear();
}
pub(crate) fn observed_peer_ip(state: &Shared, peer: &str) -> Option<std::net::IpAddr> {
    state.lock().unwrap_or_else(|e|e.into_inner()).get(peer).copied()
}

/// Common outbound runtime used by JNI and the iOS static library.
/// Interrupting is independent of the bounded input queue so disconnect also
/// works while connecting, waiting for a peer, browsing or transferring files.
#[derive(Clone)]
pub struct ControllerTx {
    id: i64,
    tx: mpsc::Sender<String>,
    decoded: mpsc::Sender<u64>,
    cancelled: tokio::sync::watch::Sender<bool>,
    transfer_cancel:tokio::sync::watch::Sender<u64>,
    android_host:android_host::Bridge,
}
struct CommandQueues {
    commands: mpsc::Receiver<String>,
    decoded: mpsc::Receiver<u64>,
}
pub struct ControllerRx {
    id: i64,
    queues: Option<CommandQueues>,
    cancel: tokio::sync::watch::Receiver<bool>,
    transfer_cancel:tokio::sync::watch::Sender<u64>,
    android_host:android_host::Bridge,
}
impl Drop for ControllerRx {
    fn drop(&mut self) {
        clipboard::clear(self.id);
        clipboard_bulk::clear(self.id);
    }
}
pub fn commands(id: i64) -> (ControllerTx, ControllerRx) {
    let (tx, rx) = mpsc::channel(256);
    // At most four outstanding frames per stream, including an AMF drain.
    // Leave room for callbacks from just-retired streams during a switch.
    let (decoded, feedback) = mpsc::channel(16);
    let (cancelled, cancel) = tokio::sync::watch::channel(false);
    let (transfer_cancel, _) = tokio::sync::watch::channel(0);
    let android_host=android_host::Bridge::default();
    let sender = ControllerTx {
        id, tx, decoded, cancelled,
        transfer_cancel: transfer_cancel.clone(),
        android_host: android_host.clone(),
    };
    let receiver = ControllerRx {
        id, cancel, transfer_cancel, android_host,
        queues: Some(CommandQueues { commands: rx, decoded: feedback }),
    };
    (sender, receiver)
}
#[derive(Copy,Clone,Debug,Eq,PartialEq)]
pub enum SubmitError { Closed, Full, Invalid }
const MAX_QUEUED_MOTION:usize=24;
// Both Android and iOS wrap single-app pointer actions in AppScoped.
// Recognize those as lossy as well as ordinary desktop pointer updates.
fn scoped_input(command:&str, plain:&[&str], scoped:&[&str])->bool {
    plain.iter().any(|prefix|command.starts_with(prefix)) ||
        (command.starts_with("{\"AppScoped\":") && scoped.iter().any(|pattern|command.contains(pattern)))
}
fn lossy_input(command:&str)->bool {
    scoped_input(command,&["{\"Move\":","{\"Wheel\":","{\"Scroll\":"],
        &["\"action\":{\"Move\":","\"action\":{\"Wheel\":","\"action\":{\"Scroll\":"])
}
fn is_release_input(command:&str)->bool {
    command=="\"Release\"" || (command.starts_with("{\"AppScoped\":")&&command.contains("\"action\":\"Release\""))
}
fn ordered_input(command:&str)->bool {
    is_release_input(command)||scoped_input(command,
        &["{\"Key\":","{\"Button\":","{\"AppText\":","{\"AndroidText\":","{\"Clipboard\":"],
        &["\"action\":{\"Key\":","\"action\":{\"Button\":","\"action\":{\"AppText\":","\"action\":{\"AndroidText\":","\"action\":{\"Clipboard\":"])
}
impl ControllerTx {
    pub fn stop(&self) { self.android_host.revoke(); self.cancelled.send_replace(true); }
    /// Only for Android's local system consent/capture callbacks; not a remote command.
    pub fn host_signal(&self,sid:&str,kind:&str,json:&str)->bool {
        !*self.cancelled.borrow() && self.android_host.signal(sid,kind,json)
    }
    pub fn host_video(&self,sid:&str,frame:HostFrame)->bool {
        !*self.cancelled.borrow() && self.android_host.video(sid,frame)
    }
    pub fn send(&self, command: String) -> std::result::Result<(),SubmitError> {
        if command == "stop" { self.stop(); return Ok(()); }
        if *self.cancelled.borrow() { return Err(SubmitError::Closed); }
        // Decode credits must get through even if an ordered input write is
        // waiting for QUIC flow control. Never make the native callback block.
        if let Some(id) = command.strip_prefix("ack ") {
            let generation = id.parse::<u64>().map_err(|_| SubmitError::Invalid)?;
            return self.decoded.try_send(generation).map_err(|e| match e {
                mpsc::error::TrySendError::Closed(_) => SubmitError::Closed,
                mpsc::error::TrySendError::Full(_) => SubmitError::Full,
            });
        }
        if command == "clip-cancel" {self.transfer_cancel.send_modify(|v|*v=v.wrapping_add(1));return Ok(());}
        if (command.starts_with("repeat-key ") || command.starts_with("focus-query ")) && self.tx.capacity() <= self.tx.max_capacity()-4 { return Err(SubmitError::Full); }
        if lossy_input(&command) && self.tx.capacity()<=self.tx.max_capacity()-MAX_QUEUED_MOTION {return Err(SubmitError::Full);}
        self.tx.try_send(command).map_err(|e| match e {
            mpsc::error::TrySendError::Closed(_)=>SubmitError::Closed,
            mpsc::error::TrySendError::Full(s)=>{
                if is_release_input(&s) { self.stop(); }
                SubmitError::Full
            }
        })
    }
    // Atomic admission: an IME commit split into several protocol actions or
    // a key-down/up chord is accepted in full or not at all. No replay into
    // a later session if the queue is already closed/full.
    pub fn send_input_batch(&self, commands:Vec<String>)->std::result::Result<(),SubmitError>{
        if *self.cancelled.borrow(){return Err(SubmitError::Closed);}
        if commands.is_empty()||commands.len()>64||commands.iter().any(|s|!ordered_input(s)){return Err(SubmitError::Invalid);}
        let permits=self.tx.try_reserve_many(commands.len()).map_err(|e|match e{
            mpsc::error::TrySendError::Closed(_)=>SubmitError::Closed,
            mpsc::error::TrySendError::Full(_)=>SubmitError::Full,
        })?;
        for (permit,command) in permits.zip(commands){permit.send(command);}
        Ok(())
    }
    pub fn clipboard(&self, kind: i32, data: Vec<u8>) -> std::result::Result<(),SubmitError> {
        if *self.cancelled.borrow() {return Err(SubmitError::Closed);}
        clipboard_bulk::enqueue(self,kind,data)
    }
    pub fn legacy_media(&self, kind: i32, data: Vec<u8>) -> std::result::Result<(),SubmitError> {
        if *self.cancelled.borrow() {return Err(SubmitError::Closed);}
        clipboard::enqueue(self,kind,data)
    }
}
#[derive(Clone,Copy,Debug,Eq,PartialEq)]
pub enum Identity { Android, AndroidTablet, IPhone, IPad }
impl Identity {
    fn form_factor(self)->&'static str {
        match self {Self::Android=>"android_phone",Self::AndroidTablet=>"android_tablet",Self::IPhone=>"iphone",Self::IPad=>"ipad"}
    }
    fn name_with_model(self,key:&SigningKey,model:Option<&str>)->String {
        let family=match self {Self::IPhone=>"iPhone",Self::IPad=>"iPad",_=>return self.name(key)};
        let Some(model)=model.filter(|m|m.starts_with(family) && m.len() <= 64 &&
            m.bytes().all(|b|b.is_ascii_alphanumeric() || b" -+.,()[]".contains(&b))) else{return self.name(key)};
        let public=hex::encode(key.verifying_key().as_bytes());
        let machine=blake3::hash(key.verifying_key().as_bytes()).to_hex();
        format!("{} · {}|ctrl|{}",model,&public[public.len()-4..],&machine[..32])
    }
    fn name(self, key:&SigningKey)->String {
        match self {
            Self::Android|Self::AndroidTablet => {
                let machine=blake3::hash(key.verifying_key().as_bytes()).to_hex();
                format!("Android|android-host|{}",&machine[..32])
            },
            Self::IPhone|Self::IPad => {
                let machine=blake3::hash(key.verifying_key().as_bytes()).to_hex();
                format!("{}|ctrl|{}", if self==Self::IPad {"iPad"} else {"iPhone"}, &machine[..32])
            }
        }
    }
}
pub type Event<'a> = dyn Fn(&str, &[u8]) -> Result<()> + 'a;
impl ControllerRx {
    pub fn run(self, identity: Identity, seed:[u8;32], version:&str, event:&Event<'_>)->std::result::Result<(),String>{
        self.run_at(identity,seed,version,None,event,format!("{URL}/v1/ws"))
    }
    pub fn run_named(self,identity:Identity,seed:[u8;32],version:&str,model:Option<&str>,event:&Event<'_>)->std::result::Result<(),String>{
        self.run_at(identity,seed,version,model,event,format!("{URL}/v1/ws"))
    }
    #[cfg(feature="loopback-tests")]
    #[doc(hidden)]
    pub fn run_loopback(self, address:std::net::SocketAddr, identity:Identity, seed:[u8;32], version:&str, event:&Event<'_>)->std::result::Result<(),String>{
        if !address.ip().is_loopback(){return Err("test endpoint must be loopback".into());}
        self.run_at(identity,seed,version,None,event,format!("ws://{address}/v1/ws"))
    }
    #[cfg(feature="loopback-tests")]
    #[doc(hidden)]
    pub fn run_loopback_named(self,address:std::net::SocketAddr,identity:Identity,seed:[u8;32],version:&str,model:Option<&str>,event:&Event<'_>)->std::result::Result<(),String>{
        if !address.ip().is_loopback(){return Err("test endpoint must be loopback".into());}
        self.run_at(identity,seed,version,model,event,format!("ws://{address}/v1/ws"))
    }
    fn run_at(mut self,identity:Identity,seed:[u8;32],version:&str,model:Option<&str>,event:&Event<'_>,url:String)->std::result::Result<(),String>{
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e|e.to_string())?;
        let key=Arc::new(SigningKey::from_bytes(&seed));
        let name=identity.name_with_model(&key,model);
        // run_at consumes self. Keep Drop responsible for clearing bulk jobs.
        let queues = self.queues.take().expect("controller queues already consumed");
        rt.block_on(async {
            tokio::select!{
                biased;
                _ = self.cancel.wait_for(|v| *v) => Ok(()),
                res = coordinate(key,&name,version,Some(identity.form_factor()),&url,self.transfer_cancel.clone(),queues,event,(matches!(identity,Identity::Android|Identity::AndroidTablet)).then(||self.android_host.clone())) => res,
            }
        }).map_err(|e|friendly_error(&e))
    }
}
// Keep the full roster ID for preferences and Prepare verification. Only the
// coordinator request uses the public assistance number for a known Android host.
fn assist_target(kind: Kind, peer: &str, android: bool) -> Option<String> {
    if kind != Kind::Assist { return None; }
    if android && peer.len() == 64 {
        return Some(blake3::hash(peer.as_bytes()).to_hex()[..12].to_ascii_uppercase());
    }
    (peer.len() == 12 && peer.bytes().all(|c| c.is_ascii_hexdigit())).then(|| peer.to_owned())
}

#[test]
fn android_assist_uses_confirmation_even_for_known_devices() {
    let peer = "01".repeat(32);
    let number = assist_target(Kind::Assist, &peer, true).unwrap();
    assert_eq!(number.len(), 12);
    assert_eq!(assist_target(Kind::Assist, &number, false), Some(number));
    assert_eq!(assist_target(Kind::Desktop, &peer, true), None);
    assert_eq!(assist_target(Kind::Assist, &peer, false), None);
}

async fn coordinate(
    key: Arc<SigningKey>,
    name: &str,
    version: &str,
    form_factor: Option<&str>,
    url: &str,
    cancel_bulk: tokio::sync::watch::Sender<u64>,
    CommandQueues { commands: mut cmd, decoded }: CommandQueues,
    event: &Event<'_>,
    host: Option<android_host::Bridge>,
) -> Result<()> {
    event(&format!("id {}", hex::encode(key.verifying_key())), &[])?;
    let (mut ws, _) = timeout(Duration::from_secs(10),connect_async(url)).await??;
    let (out, mut outgoing) = mpsc::channel(16);
    let mut route:Option<mpsc::Sender<Msg>>=None;
    let mut incoming:Option<(String,bool)>=None;
    let mut online=std::collections::HashMap::<String,String>::new();
    let observed=Shared::default();
    let (input, actions) = mpsc::channel(256);
    let mut actions = Some((actions, decoded));
    let mut tick = tokio::time::interval(Duration::from_secs(3));
    tick.reset();
    let mut last = Instant::now();
    let mut initial = true;
    let mut audit_supported = false;
    let mut feishu_toggle_supported = false;
    let mut feishu_subscribed = None;
    let mut requested: Option<String> = None;
    let mut requested_kind = Kind::Desktop;
    let mut app_account = None;
    let mut own_hosts = std::collections::HashSet::new();
    let mut android_hosts = std::collections::HashSet::new();
    let mut cross_supported = false;
    let mut presence_supported = false;
    let mut lan_supported=false;
    let mut lan_hints=Vec::new();
    let mut probes=net::ProbeTasks::default();
    let mut next_lan_check=Instant::now();
    let mut desktop_presence = std::collections::HashMap::<String, String>::new();
    let mut requested_confirm_only = false;
    let mut pending = None;
    let mut mode = Value::Null;
    let mut route_mode = String::new();
    let mut session: Option<std::pin::Pin<Box<dyn Future<Output = Result<()>> + '_>>> = None;
    let mut sid = String::new();
    loop {
        let msg = tokio::select! {
            _=tick.tick()=>{
                ensure!(last.elapsed().as_secs()<12,"协调服务超时");
                if lan_supported && Instant::now()>=next_lan_check {
                    next_lan_check=Instant::now()+Duration::from_secs(9);
                    let current=net::local_lan_ips();
                    if current!=lan_hints {probes.clear();lan_hints=current;Msg::LanHints(lan_hints.clone())}else{Msg::Ping}
                }else{Msg::Ping}
            },
            cmd=cmd.recv()=>{
                let Some(cmd)=cmd else{return Ok(())};
                if let Some(provider)=cmd.strip_prefix("login ").or_else(||cmd.strip_prefix("delete ")) {
                    Msg::Authorize{provider:provider.into(),delete:cmd.starts_with("delete ")}
                } else if let Some(pin)=cmd.strip_prefix("pin ") {
                    Msg::ConfirmAccount(pin.into())
                } else if let Some(value)=cmd.strip_prefix("feishu-subscribe ") {
                    if !feishu_toggle_supported {continue;}
                    let Ok(user)=value.parse() else {continue;};
                    Msg::SubscribeFeishu{user}
                } else if let Some(value)=cmd.strip_prefix("feishu-change ") {
                    if !feishu_toggle_supported {continue;}
                    let Ok((user,change))=serde_json::from_str::<(i64,FeishuChange)>(value) else {continue;};
                    Msg::ChangeFeishu{user,change}
                } else if let Some(value)=cmd.strip_prefix("feishu-webhook ") {
                    if !audit_supported {continue;}
                    let Ok((user,webhook))=serde_json::from_str::<(i64,Option<String>)>(value) else {continue;};
                    Msg::SetFeishuWebhook{user, webhook:FeishuWebhook(webhook)}
                } else if cmd=="connection-audit" {
                    if !audit_supported {continue;}
                    Msg::GetConnectionAudit
                } else if cmd=="logout" {
                    if let Some(h)=host.as_ref(){h.revoke();}
                    session=None; incoming=None; route=None; sid.clear(); online.clear(); android_hosts.clear(); app_account=None; desktop_presence.clear(); clear_observed_peers(&observed);
                    Msg::Logout
                }
                else if let Some(peer)=cmd.strip_prefix("remove ") {Msg::RemoveDevice(peer.into())}
                else if let Some(value)=cmd.strip_prefix("disconnect-desktop ") {
                    let Ok((device,sid))=serde_json::from_str::<(String,String)>(value) else {continue};
                    if !presence_supported || app_account.is_none() || desktop_presence.get(&device)!=Some(&sid) {continue;}
                    Msg::DisconnectDesktop{device,sid}
                }
                else if let Some(options)=cmd.strip_prefix("open ") {
                    let (peer,path,kind,settings): (String,String,Kind,Value)=serde_json::from_str(options)?;
                    if incoming.is_some(){continue;} ensure!(requested.is_none());
                    let machine = assist_target(kind, &peer, android_hosts.contains(&peer));
                    requested_confirm_only = machine.is_some();
                    ensure!(peer.len() == 64 || requested_confirm_only);
                    if settings["single_app"] == true || settings.get("unlock_app").is_some() {
                        ensure!(kind == Kind::Desktop && app_account.is_some()
                            && own_hosts.contains(&peer), "远程应用仅支持自己的在线设备");
                    }
                    ensure!(!requested_confirm_only || cross_supported, "协调服务尚未支持跨账号协助");
                    requested_kind=kind;
                    requested=Some(peer.clone());
                    mode=settings;
                    route_mode=path;
                    if let Some(machine) = machine {Msg::OpenAssist{request_id: None, machine}}
                    else if kind==Kind::Desktop {Msg::Connect{request_id: None, peer,replace:vec![]}} else {Msg::Open{request_id: None, peer,kind}}
                } else if cmd=="confirm" {
                    let Some(replace)=pending.take() else {continue};
                    let Some(peer)=requested.clone() else {continue};
                    Msg::Connect{request_id: None, peer,replace}
                } else {
                    if session.is_some() && incoming.is_none() {
                        if cmd.starts_with("repeat-key ") {
                            if input.capacity() > input.max_capacity() - 4 {
                                let _ = input.try_send(cmd);
                            }
                        } else if lossy_input(&cmd) {
                            if input.capacity() > input.max_capacity()-MAX_QUEUED_MOTION {let _=input.try_send(cmd);}
                        } else if let Err(mpsc::error::TrySendError::Full(s))=input.try_send(cmd) {
                            if ordered_input(&s) {
                                // Preserve keyboard/chord ordering and surface a genuine
                                // failure instead of silently dropping committed text.
                                // Bound the wait so a stalled session cannot retain input.
                                match timeout(Duration::from_secs(1),input.send(s)).await {
                                    Ok(Ok(()))=>{},
                                    _=>bail!("输入队列拥塞，连接已断开以释放按键"),
                                }
                            }
                        }
                    }
                    continue
                }
            },
            Some(msg)=outgoing.recv()=>msg,
            result=async {session.as_mut().unwrap().await},if session.is_some()=>{
                if incoming.take().is_some(){
                    session=None; route=None;
                    let _=result; // peer refusals/disconnects end this session, not the signed-in host
                    Msg::Closed(std::mem::take(&mut sid))
                }else{result?;return Ok(())}
            },
            frame=ws.next()=>{
                let t = match frame {
                    Some(Ok(Message::Text(t))) => t,
                    Some(Ok(Message::Ping(p))) => {
                        last = Instant::now();
                        let _ = timeout(Duration::from_secs(4), ws.send(Message::Pong(p))).await;
                        continue;
                    }
                    Some(Ok(Message::Pong(_))) | Some(Ok(Message::Binary(_))) => {
                        last = Instant::now();
                        continue;
                    }
                    _ => bail!("协调连接已关闭"),
                };
                last=Instant::now();
                match serde_json::from_str::<Msg>(&t)?{
                    Msg::Challenge(nonce)=>{
                        audit_supported=supports_connection_audit(&nonce);
                        feishu_toggle_supported=supports_feishu_toggle(&nonce);
                        let perms_supported=supports_feature_permissions(&nonce);
                        event(if audit_supported {"auditSupported"} else {"auditUnsupported"},&[])?;
                        if feishu_toggle_supported {event("feishuToggleSupported",&[])?;}
                        if perms_supported {event("permsSupported",&[])?;}
                        cross_supported=supports_cross_assist(&nonce);
                        presence_supported=supports_desktop_presence(&nonce);
                        lan_supported=supports_lan_fast(&nonce);
                        lan_hints=net::local_lan_ips();
                        if cross_supported {event("crossAssistSupported",&[])?;}
                        Msg::Hello{id:hex::encode(key.verifying_key()),name:name.into(),sig:sign(&key,&hello_proof(&nonce,name)),version:1,app_version:Some(version.into()),form_factor:form_factor.map(str::to_owned),assistance:true,controller_roster:true,desktop_presence:true,lan_hints:lan_supported.then(||lan_hints.clone()),lan_probe:supports_lan_probe(&nonce),cross_assist:true}
                    },
                    Msg::ConnectionAudit{records,feishu_configured}=>{
                        if audit_supported {event(&format!("connection-audit {}",json!({"records":records,"feishu":feishu_configured})),&[])?;}
                        continue
                    },
                    Msg::FeishuStatus{configured,error}=>{
                        if audit_supported {event(&format!("feishu-status {}",json!({"configured":configured,"error":error})),&[])?;}
                        continue
                    },
                    Msg::AccountFeishu{user,state}=>{
                        if feishu_toggle_supported {event(&format!("account-feishu {}",json!({"user":user,"state":state})),&[])?;}
                        continue
                    },
                    Msg::AccountFeishuError{user,message}=>{
                        if feishu_toggle_supported {event(&format!("account-feishu-error {}",json!({"user":user,"message":message})),&[])?;}
                        continue
                    },
                    Msg::Conflict{peer,affected,..} if requested_kind==Kind::Desktop && requested.as_ref()==Some(&peer) && session.is_none()=>{
                        ensure!(mode["app_catalog"] != true, "远端已有桌面会话，扫描不会将其断开。请稍后再试。");
                        event(&format!("conflict {}",serde_json::to_string(&affected)?),&[])?;
                        pending=Some(affected.into_iter().map(|(id,_)|id).collect());
                        continue
                    }
                    Msg::Account{user,providers}=>{
                        if app_account != user {probes.clear();}
                        if app_account != user && (app_account.is_some() || user.is_none()) {
                            own_hosts.clear(); android_hosts.clear(); online.clear(); desktop_presence.clear(); clear_observed_peers(&observed);
                            if let Some(h)=host.as_ref(){h.revoke();}
                            if incoming.take().is_some(){
                                session=None;route=None;
                                let _=out.try_send(Msg::Closed(std::mem::take(&mut sid)));
                            }
                        }
                        app_account=user;
                        event(&format!("account {}",json!({"user":user,"providers":providers})),&[])?;
                        let previous=feishu_subscribed;
                        feishu_subscribed=user;
                        if feishu_toggle_supported && previous!=user && let Some(user)=user {
                            Msg::SubscribeFeishu{user}
                        } else {continue}
                    }
                    Msg::AuthUrl(url)=>{event(&format!("auth {url}"),&[])?;continue}
                    Msg::AuthError(error)=>{event(&format!("authError {error}"),&[])?;continue}
                    Msg::Revoked=>{event("revoked",&[])?;return Ok(())},
                    Msg::Peers(p)=>{
                        update_observed_peers(&observed,&p);
                        desktop_presence = p.iter().filter(|d|d.online).filter_map(|d|
                            d.desktop_session.as_ref().map(|s|(d.id.clone(),s.sid.clone()))).collect();
                        online=p.iter().filter(|d|d.online).map(|d|(d.id.clone(),d.name.chars().filter(|c|!c.is_control()).take(80).collect())).collect();
                        if incoming.as_ref().is_some_and(|(peer,same)|*same&&!online.contains_key(peer)){
                            if let Some(h)=host.as_ref(){h.revoke();}
                            session=None;incoming=None;route=None;
                            let _=out.try_send(Msg::Closed(std::mem::take(&mut sid)));
                        }
                        android_hosts = p.iter().filter(|d| d.is_android_host())
                            .map(|d| d.id.clone()).collect();
                        own_hosts = p.iter().filter(|d| d.online && !d.controller_only())
                            .map(|d| d.id.clone()).collect();
                        let mut devices = serde_json::to_value(&p)?;
                        for (i, d) in p.iter().enumerate() {
                            devices[i]["controllerOnly"] = json!(d.controller_only());
                            if !d.controller_only() && d.role.as_deref() != Some("svc") {
                                // Same 12-digit assistance number as desktop assist::machine.
                                devices[i]["number"] = json!(blake3::hash(d.id.as_bytes()).to_hex()[..12].to_ascii_uppercase());
                            }
                        }
                        event(&format!("peers {devices}"),&[])?;
                        if initial {
                            initial=false;
                            if host.is_some(){
                                let id=hex::encode(key.verifying_key());
                                event(&format!("assist-id {}",blake3::hash(id.as_bytes()).to_hex()[..12].to_ascii_uppercase()),&[])?;
                            }
                            Msg::AccountStatus
                        }else{continue}
                    },
                    Msg::LanProbe{sid,peer,caller}=>{
                        if app_account.is_some()&&online.contains_key(&peer){probes.start(sid,peer,caller,key.clone(),out.clone());}
                        continue
                    }
                    Msg::Prepare{sid:id,peer,ticket,kind,caller:true,confirm_only,lan_fast,lan_preferred,..} if kind==requested_kind
                        && session.is_none() && confirm_only==requested_confirm_only
                        && requested.as_ref().is_some_and(|expected| {
                            if confirm_only && expected.len()==12 { expected.eq_ignore_ascii_case(&blake3::hash(peer.as_bytes()).to_hex()[..12]) }
                            else { expected == &peer }
                        }) => {
                        sid=id.clone();
                        let request=net::Request{sid:id,peer,ticket,kind,caller:true,key:key.clone(),out:out.clone(),route:route_mode.clone(),lan_fast,lan_preferred};
                        let (sender,receiver)=mpsc::channel(16); route=Some(sender);
                        session=Some(Box::pin(outbound(request,receiver,actions.take().unwrap(),mode.take(),event,confirm_only,cancel_bulk.clone(),observed.clone())));
                        continue
                    }
                    Msg::Prepare{sid:id,peer,ticket,kind,caller:false,confirm_only,lan_fast,lan_preferred,..}
                        if !id.is_empty() && id.len()<=128 && peer.len()==64 && peer.bytes().all(|b|b.is_ascii_hexdigit())
                        && session.is_none() && requested.is_none() && peer!=hex::encode(key.verifying_key())
                        && android_host::inbound_allowed(host.is_some(),app_account.is_some(),online.contains_key(&peer),cross_supported,kind,confirm_only) => {
                        let (sender,receiver)=mpsc::channel(16); route=Some(sender);sid=id.clone();
                        let label=online.get(&peer).cloned().unwrap_or_else(||"GDesk".into());
                        incoming=Some((peer.clone(),kind==Kind::Desktop));
                        #[allow(unused_mut)] let mut request=net::Request{sid:id,peer,ticket,kind,caller:false,key:key.clone(),out:out.clone(),route:"auto".into(),lan_fast,lan_preferred};
                        #[cfg(test)] if url==format!("{URL}/v1/ws"){request.route="ws".into();}
                        session=Some(Box::pin(android_host::inbound(request,receiver,label,host.as_ref().unwrap().clone(),event,observed.clone())));
                        continue
                    }
                    Msg::Prepare{sid,..}=>Msg::Closed(sid),
                    Msg::Stop(id)|Msg::DesktopDisconnected(id) if id==sid && incoming.is_some()=>{
                        if let Some(h)=host.as_ref(){h.revoke();}
                        session=None;incoming=None;route=None;
                        // A takeover waits for the host to acknowledge release.
                        // Revoke and drop the old task before acknowledging.
                        Msg::Closed(std::mem::take(&mut sid))
                    }
                    Msg::DesktopDisconnected(id) if id==sid=>bail!("{}",protocol::DESKTOP_DISCONNECT_STATUS),
                    Msg::Stop(id) if id==sid=>bail!("会话已结束"),
                    m@Msg::Route{..}|m@Msg::LanOffer{..}|m@Msg::LanResult{..}|m@Msg::Start(_)=>{
                        if let Msg::LanOffer{sid:s,..}|Msg::LanResult{sid:s,..}=&m {if s.starts_with("probe-"){probes.deliver(s,m.clone());continue}}
                        if matches!(&m,Msg::Route{sid:s,..}|Msg::LanOffer{sid:s,..}|Msg::LanResult{sid:s,..}|Msg::Start(s) if *s==sid) && let Some(route)=&route{let _ = route.try_send(m);}
                        continue
                    }
                    Msg::Error(e)=>bail!("{e}"),
                    _=>continue
                }
            }
        };
        timeout(
            Duration::from_secs(4),
            ws.send(Message::Text(serde_json::to_string(&msg)?.into())),
        )
        .await??;
    }
}
async fn read(rx: &mut quinn::RecvStream) -> Result<Value> {
    let n = rx.read_u32().await? as usize;
    ensure!(n <= 4194304);
    let mut b = vec![0; n];
    rx.read_exact(&mut b).await?;
    Ok(serde_json::from_slice(&b)?)
}
async fn write(tx: &mut quinn::SendStream, text: &str) -> Result<()> {
    tx.write_u32(text.len() as u32).await?;
    tx.write_all(text.as_bytes()).await?;
    Ok(())
}
async fn outbound(
    r: net::Request,
    mut routes: mpsc::Receiver<Msg>,
    (actions, decoded): (mpsc::Receiver<String>, mpsc::Receiver<u64>),
    mode: Value,
    event: &Event<'_>,
    confirm_only: bool,
    cancel_bulk:tokio::sync::watch::Sender<u64>,
    observed:Shared,
) -> Result<()> {
    ensure!(r.caller);
    let link = timeout(Duration::from_secs(12), net::connect(&r, &mut routes, &observed)).await??;
    r.out.send(Msg::Ready(r.sid.clone())).await?;
    ensure!(
        matches!(timeout(Duration::from_secs(8),routes.recv()).await?, Some(Msg::Start(id)) if id==r.sid),
        "等待会话启动超时"
    );
    let c = &link.conn;
    event(
        &format!("path {}", net::PathBadge::from_remote(c.remote_address()).label()),
        &[],
    )?;
    let work = async {
        match r.kind {
            Kind::Desktop => control_with_cancel(c, actions, decoded, mode, event, true,cancel_bulk).await,
            Kind::Assist if confirm_only => control_with_cancel(c, actions, decoded, mode, event, false,cancel_bulk).await,
            Kind::Assist => {
                let mut options = mode;
                let code = options["code"].take();
                let code = code.as_str().unwrap_or_default();
                ensure!(code.len() <= 64);
                let mut stream = c.open_uni().await?;
                stream.write_all(code.as_bytes()).await?;
                stream.finish()?;
                control_with_cancel(c, actions, decoded, options, event, false,cancel_bulk).await
            }
            Kind::Files => files::run(c, actions, event).await,
            Kind::Terminal => terminal::run(c, actions, event).await,
            Kind::Benchmark => {
                timeout(Duration::from_secs(60), client::benchmark(c, event)).await?
            }
            Kind::Tcp => port_forward::run(c, actions, event).await,
        }
    };
    let result = match r.kind {
        Kind::Files | Kind::Terminal | Kind::Tcp => work.await,
        _ => tokio::select! { biased; res=work=>res, _=c.closed()=>Err(anyhow::anyhow!("对端已断开")) },
    };
    if matches!(c.close_reason(), Some(quinn::ConnectionError::TimedOut)) {
        anyhow::bail!("网络中断，远程连接超时");
    }
    if let Some(quinn::ConnectionError::ApplicationClosed(close)) = c.close_reason() {
        match close.reason.as_ref() {
            protocol::UPDATE_RESTART_REASON => bail!("{}",protocol::UPDATE_RESTART_STATUS),
            protocol::DESKTOP_DISCONNECT_REASON => bail!("{}",protocol::DESKTOP_DISCONNECT_STATUS),
            b"user-session" => bail!("请确认被控端已由绑定的 Windows 用户登录并解锁"),
            b"consent" => bail!("对端未授权或协助验证码无效"),
            b"screen" => bail!("对端 Mac 未授权录屏"),
            _ => {}
        }
    }
    result
}

fn video_source_size(header: &Value, screens: &Value, selected: Option<u32>) -> Option<[u32; 2]> {
    header
        .get("source_size")
        .and_then(|size| serde_json::from_value::<[u32; 2]>(size.clone()).ok())
        .and_then(valid_display_size)
        .or_else(|| {
            let entries = screens
                .as_array()
                .or_else(|| screens.get("screens")?.as_array())?;
            let screen = match selected {
                Some(index) => entries
                    .iter()
                    .find(|v| v.get(0).and_then(Value::as_u64) == Some(u64::from(index)))?,
                None => entries.first()?,
            };
            display_size_hint(screen.get(1)?.as_str()?)
        })
}

fn friendly_error(e: &anyhow::Error) -> String {
    let raw = format!("{e:#}");
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "连接已断开".into();
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("failed to lookup address")
        || lower.contains("no address associated")
        || lower.contains("name or service not known")
        || lower.contains("temporary failure in name resolution")
        || lower.contains("dns")
    {
        return "无法解析服务器地址，请检查网络或 DNS".into();
    }
    if lower.contains("network is unreachable")
        || lower.contains("no route to host")
        || lower.contains("software caused connection abort")
        || lower.contains("os error 101")
        || lower.contains("os error 113")
    {
        return "当前网络不可用，请检查 Wi-Fi 或移动数据".into();
    }
    if lower.contains("connection refused") || lower.contains("os error 111") {
        return "无法连接到服务器，服务可能正在维护".into();
    }
    if lower.contains("deadline has elapsed")
        || lower.contains("timed out")
        || lower.contains("timeout")
    {
        return "连接服务器超时，请稍后重试".into();
    }
    if lower.contains("tls")
        || lower.contains("ssl")
        || lower.contains("certificate")
        || lower.contains("invalid peer certificate")
    {
        return "安全连接校验失败，请检查手机时间或网络代理".into();
    }
    if lower.contains("http error: 5") || lower.contains("bad gateway") || lower.contains("service unavailable") {
        return "服务器暂时不可用，请稍后重试".into();
    }
    if lower.contains("connection reset")
        || lower.contains("broken pipe")
        || lower.contains("unexpected eof")
        || lower.contains("without closing handshake")
        || lower.contains("already closed")
    {
        return "与服务器的连接已中断".into();
    }
    if trimmed.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)) {
        // Keep clean Chinese business errors, dropping trailing raw OS error details after ": " if huge.
        let clean = trimmed.split('\n').next().unwrap_or(trimmed).trim();
        let mut out = String::new();
        for ch in clean.chars().take(64) {
            out.push(ch);
        }
        if clean.chars().count() > 64 {
            out.push('…');
        }
        return out;
    }
    "无法连接服务器，请检查网络后重试".into()
}

#[test]
fn friendly_error_maps_raw_network_errors_and_keeps_chinese_messages() {
    assert_eq!(
        friendly_error(&anyhow::anyhow!("IO error: failed to lookup address information: No address associated with hostname (os error 7)")),
        "无法解析服务器地址，请检查网络或 DNS"
    );
    assert_eq!(
        friendly_error(&anyhow::anyhow!("deadline has elapsed")),
        "连接服务器超时，请稍后重试"
    );
    assert_eq!(
        friendly_error(&anyhow::anyhow!("WebSocket protocol error: Connection reset without closing handshake")),
        "与服务器的连接已中断"
    );
    assert_eq!(
        friendly_error(&anyhow::anyhow!("本机权限已撤销，请联系管理员")),
        "本机权限已撤销，请联系管理员"
    );
    assert_eq!(friendly_error(&anyhow::anyhow!("已在设备页断开远程连接")), "已在设备页断开远程连接");
}

#[test]
fn android_stream_geometry_prefers_source_then_verified_legacy_display() {
    let screens = json!({"screens":[[0,"屏幕 1 · 2560×1600"],[2,"屏幕 2 · 1080×1920"]],"mac":true});
    assert_eq!(
        video_source_size(&json!({"source_size":[3440,1440]}), &screens, Some(2)),
        Some([3440, 1440])
    );
    assert_eq!(
        video_source_size(&json!({}), &screens, None),
        Some([2560, 1600])
    );
    assert_eq!(
        video_source_size(&json!({}), &screens, Some(2)),
        Some([1080, 1920])
    );
    assert_eq!(
        video_source_size(&json!({}), &json!([[0, "Legacy display"]]), None),
        None
    );
}

fn owner_only_desktop_action(input: &str) -> bool {
    let tag = input.trim_start().trim_start_matches('{').trim_start()
        .strip_prefix('"').and_then(|s| s.split('"').next()).unwrap_or("");
    matches!(tag, "CtrlAltDel" | "PrivacyScreen" | "LockOnDisconnect" | "ParkForApp" | "SwitchWindow"
        | "SwitchApp" | "AppScoped" | "AppRecoverFocus" | "AppViewport" | "ListWindows" | "UnlockAppDesktop" | "DisplayOptions" | "SetDisplayMode")
}

#[test]
fn display_options_are_owner_desktop_actions_only() {
    assert!(owner_only_desktop_action(r#"{"DisplayOptions":42}"#));
    assert!(owner_only_desktop_action(r#"{"SetDisplayMode":{"index":42,"target":[1920,1080,125]}}"#));
    assert!(!owner_only_desktop_action(r#"{"Screen":42}"#));
    let grant=Cell::new(protocol::AndroidGrant::default());
    assert!(!android_controller_action(&json!({"DisplayOptions":42}),&grant));
}
#[cfg(test)]
async fn control(c:&quinn::Connection, actions:mpsc::Receiver<String>,mode:Value,event:&Event<'_>,owner_desktop:bool)->Result<()> {
    let(cancel,_)=tokio::sync::watch::channel(0);
    let (_tx, decoded) = mpsc::channel(16);
    control_with_cancel(c,actions,decoded,mode,event,owner_desktop,cancel).await
}
async fn control_with_cancel(
    c: &quinn::Connection,
    mut actions: mpsc::Receiver<String>,
    mut decoded: mpsc::Receiver<u64>,
    mode: Value,
    event: &Event<'_>,
    owner_desktop: bool,
    cancel_bulk:tokio::sync::watch::Sender<u64>,
) -> Result<()> {
    let mut base = mode;
    let fields = base.as_object_mut().ok_or_else(|| anyhow::anyhow!("无效的会话参数"))?;
    let mut resume = fields.remove("unlock_app");
    let mut app = fields.remove("single_app").is_some_and(|v| v == true);
    let mut unlock = resume.is_some();
    ensure!(!unlock || (owner_desktop && !app), "无效的解锁请求");
    let mut options = json!({});
    for key in ["app_launch", "viewport", "app_catalog"] {
        if let Some(value) = fields.remove(key) { options[key] = value; }
    }
    let mut generation = 0;
    let mut parked = false;
    loop {
        let mut mode = base.clone();
        if app {
            mode["single_app"] = json!(true);
            for (key, value) in options.as_object().unwrap() {
                mode[key] = value.clone();
            }
        }
        let result = control_phase(c, &mut actions, &mut decoded, mode, event, owner_desktop,
            unlock, parked, &mut generation, &cancel_bulk).await;
        match result {
            Err(e) if e.is::<RemoteUnlock>() && owner_desktop && !parked => {
                resume = Some(options.clone());
                event("app-unlock-desktop", &[])?;
                unlock = true;
                app = false;
            }
            Err(e) if e.is::<AppLocked>() && owner_desktop && !unlock => {
                event("app-locked", &[])?;
                return Ok(());
            }
            Err(e) => return Err(e),
            Ok(Phase::Done) => return Ok(()),
            Ok(Phase::App(next)) => {
                while actions.try_recv().is_ok() {}
                options = next.or_else(|| resume.take()).ok_or_else(|| anyhow::anyhow!("没有待打开的应用"))?;
                event(if unlock { "app-parked" } else { "hot-app" }, &[])?;
                app = true;
                parked = true;
                unlock = false;
            }
            Ok(Phase::Desktop) => {
                while actions.try_recv().is_ok() {}
                event("hot-desktop", &[])?;
                app = false;
                parked = false;
                unlock = false;
            }
        }
    }
}

enum Phase {
    Done,
    App(Option<Value>),
    Desktop,
}

fn android_controller_action(action: &Value, grant: &Cell<protocol::AndroidGrant>) -> bool {
    if action == "Refresh" { return true; }
    if action == "Release" { return grant.get().controls(); }
    let Some(object) = action.as_object().filter(|m| m.len() == 1) else { return false; };
    let (kind, data) = object.iter().next().unwrap();
    match kind.as_str() {
        "AndroidAccess" => {
            let Ok(mode) = serde_json::from_value::<protocol::AndroidAccess>(data.clone()) else { return false; };
            let mut state=grant.get(); state.request(mode); grant.set(state); true
        }
        "Mode" => true,
        "AndroidNavigation" => grant.get().controls() && serde_json::from_value::<protocol::AndroidNavigation>(data.clone()).is_ok(),
        "AndroidText" | "Text" => grant.get().controls() && data.as_str().is_some_and(|s| !s.is_empty() && s.len()<=8192),
        "Move" | "Button" | "Key" | "Wheel" | "Scroll" => grant.get().controls(),
        _ => false,
    }
}

#[test]
fn android_viewer_rejects_input_and_unsupported_tools_on_each_session() {
    let grant=Cell::new(protocol::AndroidGrant::default());
    let input=json!({"AndroidNavigation":"home"});
    assert!(!android_controller_action(&input,&grant));
    assert!(android_controller_action(&json!({"AndroidAccess":"control"}),&grant));
    assert!(!android_controller_action(&input,&grant));
    let mut state=grant.get();state.reply(protocol::AndroidAccess::Control);grant.set(state);
    assert!(android_controller_action(&input,&grant));
    assert!(!android_controller_action(&json!({"Clipboard":"private"}),&grant));
    assert!(android_controller_action(&json!({"AndroidAccess":"view"}),&grant));
    assert!(!android_controller_action(&input,&grant));
}

async fn control_phase(
    c: &quinn::Connection,
    actions: &mut mpsc::Receiver<String>,
    decoded: &mut mpsc::Receiver<u64>,
    mut hello: Value,
    event: &Event<'_>,
    owner_desktop: bool,
    unlock: bool,
    parked: bool,
    generation: &mut u64,
    cancel_bulk:&tokio::sync::watch::Sender<u64>,
) -> Result<Phase> {
    let (mut tx, mut rx) = c.open_bi().await?;
    let single_app = hello.get("single_app").and_then(Value::as_bool) == Some(true);
    let grant = Cell::new(protocol::AndroidGrant::default());
    let mut requested = grant.get();
    requested.request(serde_json::from_value(hello["android_access"].clone()).unwrap_or_default());
    grant.set(requested);
    ensure!(!single_app || owner_desktop, "远程协助不支持单应用模式");
    let (screens, interactive, app_size, text_input, focus_recovery, viewport_updates, hot, catalog_switch, live_mode, audio_playback) = if single_app {
        use protocol::app_window::{Catalog, Hello, MAX_SCAN_APPS, MAX_ICON_BYTES, VERSION, valid_catalog_id};
        let options = hello
            .as_object_mut()
            .ok_or_else(|| anyhow::anyhow!("应用参数无效"))?;
        options.remove("single_app");
        let scan = options.remove("app_catalog").is_some_and(|v| v == true);
        if scan {
            let mut request = Hello::scan(hello);
            request.full_catalog = true;
            let packet = app_catalog_request(&mut tx, &mut rx, request).await?;
            let mut catalog: Catalog = serde_json::from_value(packet)?;
            ensure!(catalog.single_app == VERSION && catalog.apps.len() <= MAX_SCAN_APPS,
                "远端返回的应用列表无效");
            catalog.apps.retain(|app| valid_catalog_id(&app.id) && !app.name.trim().is_empty()
                && app.name.len() <= 512);
            for app in &mut catalog.apps {
                if app.icon_png.as_ref().is_some_and(|icon| icon.len() > MAX_ICON_BYTES * 2) {
                    app.icon_png = None;
                }
            }
            event(&format!("app-catalog {}", serde_json::to_string(&catalog)?), &[])?;
            return Ok(Phase::Done);
        }
        let switching = parked && (hello.get("selection").is_some() || hello.get("app_launch").is_some());
        let (size, interactive, text_input, focus_recovery, viewport_updates, hot, catalog_switch, live_mode, audio_playback) =
            match negotiate_app(c, &mut tx, &mut rx, actions, hello, event, !parked).await {
                Err(error) if switching && !error.is::<AppLocked>() && c.close_reason().is_none() => {
                    // The authenticated desktop is parked, so its host can
                    // resume after a rejected window *or* catalog launch.
                    // Keep the user informed and input parked until Screens.
                    event(&format!("switch-failed {error}"), &[])?;
                    return Ok(Phase::Desktop);
                }
                result => result?,
            };
        (Value::Null, interactive, size, text_input, focus_recovery, viewport_updates, hot, catalog_switch, live_mode, audio_playback)
    } else {
        if unlock {
            hello["desktop_state"] = json!(true);
            hello["app_handoff"] = json!(true);
        }
        hello["app_handoff"] = json!(owner_desktop);
        // Status reporting is separate from the restricted unlock handoff.
        hello["desktop_status"] = json!(owner_desktop);
        hello["privacy_screen"] = json!(owner_desktop);
        hello["lock_on_disconnect_ack"] = json!(owner_desktop);
        hello["sas_feedback"] = json!(owner_desktop);
        // Both authorized desktop and assistance share the clipboard; unlock is an isolated handoff.
        hello["clipboard_bulk"] = json!(!unlock);
        hello["enhanced"] = json!(true);
        hello["capture_issues"] = json!(true);
        hello["input_focus_hints"] = json!(owner_desktop && !unlock);
        write(&mut tx, &hello.to_string()).await?;
        let mut screens = timeout(Duration::from_secs(70), read(&mut rx)).await??;
        if screens["android_host"] == true {
            let mut state=grant.get();state.reply(serde_json::from_value(screens["android_access"].clone()).unwrap_or_default());
            screens["android_access"] = json!(if state.controls() {"control"} else {"view"});grant.set(state);
        }
        ensure!(!unlock || screens["app_handoff"] == true, "远端不支持解锁后切换应用，请更新被控端");
        event(&format!("screens {screens}"), &[])?;
        let hot = screens["android_host"] != true && owner_desktop && screens["hot_switch"] == true;
        {let playback=screens["audio_playback"]==true;(screens, true, None, false, false, false, hot, false, false, playback)}
    };
    let android = screens["android_host"] == true;
    let media_enabled = !android && screens["clip_files"] == true;
    let (jobs, media) = mpsc::channel(1);
    let bulk_enabled = !android && !single_app && !unlock && screens["clipboard_bulk"] == true;
    let (bulk_jobs, bulk_rx) = mpsc::channel(1);
    let cancelled_bulk = cancel_bulk.subscribe();
    let bulk = async {
        clipboard_bulk::run(c, bulk_rx, cancelled_bulk, event).await;
        std::future::pending::<()>().await
    };
    let clipboard = async {
        if clipboard::run(c, media, event).await.is_err() {
            let _ = event("media 6", "剪贴板连接中断，请重新连接".as_bytes());
        }
        std::future::pending::<()>().await
    };
    let selected = Cell::new(None);
    let app_epoch = Cell::new(0u64);
    let focus_supported=Cell::new(false);
    let parking = Cell::new(false);
    let target = RefCell::new(None);
    let picker = window_picker::receive(c, |id, update| {
        event(&format!("picker {id} {}", serde_json::to_string(&update)?), &[])
    });
    let unlocked = Cell::new(false);
    let controls = async {
        while let Some(s) = actions.recv().await {
            if android {
                if let Some(id)=s.strip_prefix("clip-bulk ").and_then(|v| v.parse().ok()) { let _=clipboard_bulk::take(id); continue; }
                if let Some(id)=s.strip_prefix("clip-send ").and_then(|v| v.parse().ok()) { let _=clipboard::take(id); continue; }
                if s.starts_with("repeat-key ") {
                    if !grant.get().controls() { continue; }
                } else {
                    if serde_json::from_str::<Value>(&s).is_ok_and(|a| android_controller_action(&a,&grant)) {
                        write(&mut tx,&s).await?;
                    }
                    continue;
                }
            } else if s.starts_with("{\"Android") { continue; }
            if let Some(raw) = s.strip_prefix("list-windows ") {
                if hot && let Ok(id) = raw.parse() { window_picker::request(c, id).await?; }
                continue;
            }
            if let Some(raw)=s.strip_prefix("switch-app ") {
                if !owner_desktop || !hot || parking.get() || unlock {continue;}
                let data:Value=serde_json::from_str(raw)?;
                let Some(id)=data["app_launch"].as_str().filter(|id|protocol::app_window::valid_catalog_id(id)) else{continue;};
                if single_app {
                    if catalog_switch {
                        write(&mut tx,&json!({"SwitchApp":{"id":id,"viewport":data["viewport"]}}).to_string()).await?;
                    } else {event("switch-denied",&[])?;}
                    continue;
                }
                parking.set(true);
                write(&mut tx,r#""Release""#).await?;
                write(&mut tx,&json!({"ParkForApp":{"privacy":data["privacy"]==true,"lock_after":data["lock_after"]==true}}).to_string()).await?;
                *target.borrow_mut()=Some(json!({"app_launch":id,"viewport":data["viewport"]}));
                continue;
            }
            if let Some(raw) = s.strip_prefix("switch-window ") {
                if !owner_desktop || !hot || parking.get() || unlock { continue; }
                let data: Value = serde_json::from_str(raw)?;
                let selection: Option<protocol::app_window::Selection> =
                    serde_json::from_value(data["selection"].clone())?;
                if single_app {
                    write(&mut tx, &json!({"SwitchWindow":selection}).to_string()).await?;
                } else if selection.is_some() {
                    parking.set(true);
                    write(&mut tx, r#""Release""#).await?;
                    write(&mut tx, &json!({"ParkForApp":{
                        "privacy":data["privacy"]==true,"lock_after":data["lock_after"]==true
                    }}).to_string()).await?;
                    *target.borrow_mut() = Some(json!({"selection":selection, "viewport":data["viewport"]}));
                }
                continue;
            }
            if s == "app-continue" {
                if unlock && unlocked.get() && !parking.replace(true) {
                    write(&mut tx, r#""Release""#).await?;
                    write(&mut tx, r#"{"ParkForApp":{"privacy":false,"lock_after":false}}"#).await?;
                }
                continue;
            }
            if parking.get() { continue; }
            if let Some(raw)=s.strip_prefix("focus-query ") {
                if focus_supported.get() && !android && !unlock && interactive && let Ok(id)=raw.parse::<u64>() && id!=0 {
                    write(&mut tx,&json!({"InputFocus":[id,app_epoch.get()]}).to_string()).await?;
                }
                continue;
            }
            if let Some(raw) = s.strip_prefix("app-viewport ") {
                if single_app && viewport_updates
                    && let Ok(size) = serde_json::from_str::<protocol::app_window::Viewport>(raw)
                    && size.valid()
                {
                    write(&mut tx, &json!({"AppViewport":size}).to_string()).await?;
                }
                continue;
            }
            if let Some(raw) = s.strip_prefix("repeat-key ") {
                if (!single_app || interactive) && let Some((code, epoch)) = repeat_code(raw, wall_ms())
                    && epoch == app_epoch.get()
                {
                    let mut pair = Vec::with_capacity(140);
                    for down in [true, false] {
                        let key = json!({"Key": [code, down]});
                        let frame = if epoch == 0 { key } else {
                            json!({"AppScoped": {"epoch": epoch, "action": key}})
                        }.to_string();
                        pair.extend_from_slice(&(frame.len() as u32).to_be_bytes());
                        pair.extend_from_slice(frame.as_bytes());
                    }
                    tx.write_all(&pair).await?;
                }
                continue;
            }
            if let Some(stamp) = s.strip_prefix("app-recover ") {
                if single_app && interactive && focus_recovery && fresh_event(stamp, wall_ms(), 750) {
                    write(&mut tx, r#""AppRecoverFocus""#).await?;
                }
                continue;
            }
            if single_app {
                if s=="\"Refresh\"" || (live_mode && s.starts_with("{\"Mode\":")) || (audio_playback && s.starts_with("{\"SoundMode\":")) || (interactive && app_input(&s, text_input, app_epoch.get())) {
                    write(&mut tx, &s).await?;
                }
                continue;
            }
            if let Some(id) = s.strip_prefix("clip-bulk ") {
                let job = id.parse().ok().and_then(clipboard_bulk::take);
                if !bulk_enabled || job.is_none_or(|j| bulk_jobs.try_send(j).is_err()) {
                    event("media 6", "当前会话不支持按需剪贴板".as_bytes())?;
                }
            } else if s == "clip-cancel" {
                cancel_bulk.send_modify(|epoch| *epoch = epoch.wrapping_add(1));
            } else if s.starts_with("clip-") {
                if media_enabled && !bulk_enabled {
                    let job = if s == "clip-fetch" {
                        Some((4, vec![32]))
                    } else {
                        s.strip_prefix("clip-send ")
                            .and_then(|v| v.parse().ok())
                            .and_then(clipboard::take)
                    };
                    if job.is_none_or(|j| jobs.try_send(j).is_err()) {
                        event("media 6", "剪贴板不可用".as_bytes())?;
                    }
                }
            } else {
                // The app emits compact enum JSON; apply the session policy to
                // queued UI actions too (e.g. an old dialog after reconnect).
                // The authenticated host checks independently of this UI filter.
                if !owner_desktop && owner_only_desktop_action(&s) { continue; }
                if s.starts_with("{\"SoundMode\":") && (!audio_playback || unlock || android) {continue;}
                if (s.starts_with("{\"DisplayOptions\":") || s.starts_with("{\"SetDisplayMode\":"))
                    && let Ok(value)=serde_json::from_str::<Value>(&s) {
                    if value.get("DisplayOptions").is_some() || value.get("SetDisplayMode").is_some() {
                        if screens["display_options"]!=true || !owner_desktop || unlock {continue;}
                        if let Some(id)=value["SetDisplayMode"]["index"].as_u64().and_then(|n|u32::try_from(n).ok()) {
                            selected.set(Some(id));
                        }
                    }
                }
                if s.starts_with("{\"Screen\":")
                    && let Ok(value) = serde_json::from_str::<Value>(&s)
                    && let Some(id) = value
                        .get("Screen")
                        .and_then(Value::as_u64)
                        .and_then(|n| u32::try_from(n).ok())
                {
                    selected.set(Some(id));
                }
                write(&mut tx, &s).await?;
            }
        }
        Ok(())
    };
    let replies = async {
        loop {
            let mut v = read(&mut rx).await?;
            if let Some(mode) = v.get("AndroidAccess") {
                if !android {continue;}
                let mut state=grant.get(); state.reply(serde_json::from_value(mode.clone()).unwrap_or_default());
                v["AndroidAccess"]=json!(if state.controls(){"control"}else{"view"}); grant.set(state);
            }
            if single_app && v.get("AppEnded").and_then(Value::as_bool) == Some(true) {
                if hot { return Ok::<_, anyhow::Error>(Phase::Desktop); }
                anyhow::bail!("所选应用窗口已关闭");
            }
            if unlock && v.get("DesktopState").is_some() {
                unlocked.set(v["DesktopState"] == "ready");
            }
            if parking.get() && v.get("AppParked").is_some() {
                if v["AppParked"] == true { return Ok(Phase::App(target.take())); }
                ensure!(!unlock, "远端桌面状态已变化，请重新打开应用");
                parking.set(false);
                event("switch-denied", &[])?;
                continue;
            }
            if hot && single_app {
                if let Some(change) = v["AppChanged"].as_array() {
                    let ready = change.first().ok_or_else(|| anyhow::anyhow!("无效的应用响应"))?;
                    let epoch = change.get(1).and_then(Value::as_u64).unwrap_or(0);
                    app_epoch.set(epoch.max(app_epoch.get()));
                    let mut ready = ready.clone();
                    ensure!(ready.is_object(), "无效的应用响应");
                    ready["epoch"] = json!(epoch);
                    event(&format!("app-ready {ready}"), &[])?;
                    continue;
                }
                if v == "SwitchRejected" { event("switch-denied", &[])?; continue; }
            }
            if v.get("InputFocusSupported")==Some(&Value::Bool(true)) {
                focus_supported.set(true);
                continue;
            }
            if v.is_object()
                && (!single_app
                    || ["Delay", "Blocked", "Paused", "CaptureIssue", "AppKeyboard", "Cursor", "InputFocus"]
                        .iter()
                        .any(|key| v.get(*key).is_some()))
            {
                event(&format!("status {v}"), &[])?;
            }
        }
    };
    let audio = async {
        let mut previous = None;
        loop {
            let packet = match c.read_datagram().await {
                Ok(packet) => packet,
                Err(e) => return Err::<(), anyhow::Error>(e.into()),
            };
            if !(5..=1100).contains(&packet.len()) {
                continue;
            }
            let seq = u32::from_be_bytes(packet[..4].try_into().unwrap());
            if previous.is_some_and(|p| {
                let diff = seq.wrapping_sub(p);
                diff == 0 || diff >= 0x8000_0000
            }) {
                continue;
            }
            previous = Some(seq);
            event("audio", &packet[4..])?;
        }
    };
    let video = async {
        loop {
            let (mut ack, mut stream) = c.accept_bi().await?;
            let header = match read(&mut stream).await {
                Ok(header) if !hot && !parked || (header["app_media"] == true) == single_app => header,
                Ok(_) => continue,
                Err(_) if parked || parking.get() || hot && c.close_reason().is_none() => continue,
                // Rotation may reset a superseded stream before its header arrives.
                Err(_) if single_app && focus_recovery && c.close_reason().is_none() => continue,
                Err(e) => return Err::<(), anyhow::Error>(e),
            };
            *generation += 1;
            let generation = *generation;
            let epoch = if single_app && focus_recovery {
                header["app_epoch"].as_u64().unwrap_or(0)
            } else {
                0
            };
            if single_app && focus_recovery && (epoch == 0 || epoch < app_epoch.get()) {
                continue;
            }
            app_epoch.set(epoch);
            let source_size = video_source_size(&header, &screens, selected.get()).or(app_size);
            let mut d = nut::Demux::default();
            let mut first = true;
            let frames = async {
                loop {
                    let data = match d.frame(&mut stream).await {
                        Ok(data) => data,
                        Err(e) if e.downcast_ref::<std::io::Error>().is_some() => {
                            return Ok::<_, anyhow::Error>(());
                        }
                        Err(e) => return Err(e),
                    };
                    // A switch on the control stream can supersede this
                    // capture while the demuxer is still reading its frame.
                    if single_app && epoch < app_epoch.get() { return Ok(()); }
                    if first {
                        let [sw, sh] = source_size.unwrap_or([d.width as u32, d.height as u32]);
                        let mut ready = format!("video {generation} {} {} {sw} {sh}", d.width, d.height);
                        if epoch != 0 {
                            let dpi = header["app_dpi"].as_u64().filter(|v| (96..=768).contains(v)).unwrap_or(96);
                            ready.push_str(&format!(" {epoch} {dpi}"));
                            if let Ok([w, h, density]) = serde_json::from_value::<[u32; 3]>(header["app_viewport"].clone()) {
                                ready.push_str(&format!(" {w} {h} {density}"));
                            }
                        }
                        event(&ready, &d.config)?;
                        // Never infer the active monitor from the enumeration order.
                        // This optional field describes the host's actual captured display.
                        if !single_app && !android
                            && let Some(index)=header.get("screen_index").and_then(Value::as_u64).and_then(|n|u32::try_from(n).ok()) {
                            event(&format!("current-screen {generation} {index}"), &[])?;
                        }
                        let native_cursor = u8::from(header["target_cursor"].as_bool().unwrap_or(false));
                        event(&format!("cursor-media {generation} {native_cursor}"), &[])?;
                        first = false;
                    }
                    event("frame", &data)?;
                }
            };
            let feedback = async {
                while let Some(id) = decoded.recv().await {
                    if id == generation && ack.write_u8(1).await.is_err() {
                        break;
                    }
                }
            };
            tokio::select! {res=frames=>res?,_=feedback=>{}}
        }
    };
    tokio::select! {
        biased;
        res=replies=>res,
        res=controls=>res.map(|_| Phase::Done),
        res=video=>res.map(|_| Phase::Done),
        res=audio, if !android && !unlock =>res.map(|_| Phase::Done),
        res=picker, if hot =>res.map(|_| Phase::Done),
        _=clipboard, if !android && !single_app && !unlock =>unreachable!(),
        _=bulk, if !android && !single_app && !unlock =>unreachable!()
    }
}

fn wall_ms() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default().as_millis()
}

fn fresh_event(stamp: &str, now: u128, max_age: u128) -> bool {
    stamp.parse::<u128>().ok().and_then(|stamp| now.checked_sub(stamp))
        .is_some_and(|age| age <= max_age)
}

fn repeat_code(raw: &str, now: u128) -> Option<(u16, u64)> {
    let (stamp, key_epoch) = raw.split_once(' ')?;
    let (key, epoch) = key_epoch.split_once(' ')?;
    let code: u16 = key.parse().ok()?;
    let epoch: u64 = epoch.parse().ok()?;
    (fresh_event(stamp, now, 180)
        && matches!(code, 8 | 9 | 32..=40 | 46 | 48..=57 | 65..=90 | 186..=192 | 219..=222))
        .then_some((code, epoch))
}

fn app_input(message: &str, text_input: bool, epoch: u64) -> bool {
    let Ok(value) = serde_json::from_str::<Value>(message) else {
        return false;
    };
    if epoch == 0 {
        return app_input_action(&value, text_input);
    }
    value.as_object().is_some_and(|obj| obj.len() == 1)
        && value.get("AppScoped").and_then(Value::as_object).is_some_and(|scoped| {
            scoped.len() == 2 && scoped.get("epoch").and_then(Value::as_u64) == Some(epoch)
                && scoped.get("action").is_some_and(|a| app_input_action(a, text_input))
        })
}

fn app_input_action(value: &Value, text_input: bool) -> bool {
    if value == "Release" {
        return true;
    }
    value.as_object().is_some_and(|object| {
        object.len() == 1
            && object.iter().all(|(kind, payload)| match kind.as_str() {
                "Key" => payload.is_array(),
                "AppText" => text_input && payload.as_str().is_some_and(protocol::app_window::valid_app_text),
                "Move" => payload.is_object() && payload.get("relative").is_none_or(|v| v == false),
                "Button" | "Wheel" | "Scroll" => payload
                    .as_array()
                    .and_then(|values| values.last())
                    .is_some_and(|position| {
                        position.is_object() && position.get("relative").is_none_or(|v| v == false)
                    }),
                _ => false,
            })
    })
}

#[derive(Debug)]
struct RemoteUnlock;

impl std::fmt::Display for RemoteUnlock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("正在进入解锁界面")
    }
}
impl std::error::Error for RemoteUnlock {}

#[derive(Debug)]
struct AppLocked;
impl std::fmt::Display for AppLocked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("远端已锁屏，请解锁后重试")
    }
}
impl std::error::Error for AppLocked {}

fn check_app_response(response: Value) -> Result<Value> {
    if let Some(error) = response.get("error").and_then(Value::as_str) {
        if response["desktop_state"] == "locked" { return Err(AppLocked.into()); }
        let clean: String = error.chars().filter(|c| !c.is_control()).take(120).collect();
        anyhow::bail!("远端应用暂不可用：{clean}");
    }
    Ok(response)
}

async fn app_catalog_request(
    tx: &mut quinn::SendStream,
    rx: &mut quinn::RecvStream,
    hello: protocol::app_window::Hello<Value>,
) -> Result<Value> {
    write(tx, &serde_json::to_string(&hello)?).await?;
    let response = timeout(Duration::from_secs(70), read(rx)).await
        .ok().and_then(Result::ok)
        .ok_or_else(|| anyhow::anyhow!("远端未能打开远程应用，请检查被控端版本和权限。"))?;
    check_app_response(response)
}

async fn negotiate_app(
    c: &quinn::Connection,
    tx: &mut quinn::SendStream,
    rx: &mut quinn::RecvStream,
    actions: &mut mpsc::Receiver<String>,
    mut settings: Value,
    event: &Event<'_>,
    allow_unlock: bool,
) -> Result<(Option<[u32; 2]>, bool, bool, bool, bool, bool, bool, bool, bool)> {
    use protocol::app_window::{Hello, MAX_WINDOWS, Offer, Ready, Selection, VERSION, Viewport, valid_catalog_id};
    let options = settings.as_object_mut().ok_or_else(|| anyhow::anyhow!("应用参数无效"))?;
    let viewport = options.remove("viewport")
        .and_then(|v| serde_json::from_value::<Viewport>(v).ok()).filter(Viewport::valid);
    let selection = options.remove("selection").map(serde_json::from_value::<Selection>).transpose()?;
    let mut hello = if let Some(id) = options.remove("app_launch") {
        let id = id.as_str().filter(|s| valid_catalog_id(s))
            .ok_or_else(|| anyhow::anyhow!("应用快捷入口已失效，请重新扫描添加"))?;
        let mut request = Hello::open(settings, id.to_owned());
        request.choose_on_open = true;
        request
    } else {
        let mut request = Hello::new(settings);
        request.window_art = true;
        request
    };
    hello.hot_switch = true;
    hello.selection = selection;
    hello.window_art &= selection.is_none();
    let opening = hello.choose_on_open || selection.is_some();
    hello.viewport = viewport;
    hello.keyboard_hints = true;
    hello.input_focus_hints = true;
    hello.focus_recovery = true;
    hello.wait_for_unlock = allow_unlock;
    let mut packet = app_catalog_request(tx, rx, hello).await?;
    if packet["awaiting_unlock"] == true {
        use protocol::app_window::{UnlockChoice, UnlockStatus};
        ensure!(allow_unlock, "不能重复解锁");
        event("app-wait-unlock", &[])?;
        while serde_json::from_value::<UnlockStatus>(packet)?.awaiting_unlock {
            let choice = tokio::select! {
                command = actions.recv() => match command.as_deref() {
                    Some("app-unlock") => UnlockChoice::RemoteDesktop,
                    Some(_) => UnlockChoice::Wait,
                    None => bail!("已取消解锁"),
                },
                _ = tokio::time::sleep(Duration::from_millis(350)) => UnlockChoice::Wait,
            };
            write(tx, &serde_json::to_string(&choice)?).await?;
            if choice == UnlockChoice::RemoteDesktop {
                tx.finish()?;
                return Err(RemoteUnlock.into());
            }
            packet = timeout(Duration::from_secs(8), read(rx)).await??;
        }
        event("app-unlocked", &[])?;
        packet = check_app_response(timeout(Duration::from_secs(70), read(rx)).await??)?;
    }
    if opening && let Ok(ready) = serde_json::from_value::<Ready>(packet.clone()) {
        ensure!(ready.single_app == VERSION, "远端未确认单应用模式");
        event(&format!("app-ready {}", serde_json::to_string(&ready)?), &[])?;
        return Ok((None, ready.interactive, ready.text_input, ready.focus_recovery, ready.viewport_updates, ready.hot_switch, ready.catalog_switch, ready.live_mode, ready.audio_playback));
    }
    let offer = serde_json::from_value::<Offer>(packet).ok()
        .filter(|offer| offer.single_app == VERSION)
        .ok_or_else(|| anyhow::anyhow!("远端未能打开远程应用，请更新被控端。"))?;
    ensure!(!offer.windows.is_empty(), "远端没有可共享的已打开窗口");
    ensure!(offer.windows.len() <= MAX_WINDOWS, "远端返回的窗口列表无效");
    let mut windows = serde_json::to_value(&offer.windows)?;
    let rows = windows.as_array_mut().expect("AppWindow list serializes as an array");
    let mut decorated = std::collections::HashSet::new();
    for mut image in offer.art.into_iter().take(protocol::app_window::MAX_WINDOW_ART) {
        if !decorated.insert((image.id, image.pid)) { continue; }
        let Some(index) = offer.windows.iter().position(|w| w.id == image.id && w.pid == image.pid)
        else { continue; };
        image.sanitize();
        if let Some(icon) = image.icon_png { rows[index]["icon_png"] = Value::String(icon); }
        if let Some(preview) = image.preview_png { rows[index]["preview_png"] = Value::String(preview); }
    }
    event(&format!("app-windows {windows}"), &[])?;
    let choose = async {
        loop {
            let action = actions
                .recv()
                .await
                .ok_or_else(|| anyhow::anyhow!("已取消窗口选择"))?;
            if let Some(value) = action.strip_prefix("app-select ") {
                let selected: Selection = serde_json::from_str(value)?;
                let window = offer
                    .windows
                    .iter()
                    .find(|window| window.id == selected.id && window.pid == selected.pid)
                    .ok_or_else(|| anyhow::anyhow!("选择的窗口不在可用列表中"))?;
                ensure!(window.width > 0 && window.height > 0, "选择的窗口大小无效");
                break Ok::<_, anyhow::Error>((selected, window));
            }
        }
    };
    let previews = async {
        window_picker::request(c,window_picker::INITIAL).await?;
        window_picker::receive(c, |id, update| {
            if id == window_picker::INITIAL && let protocol::app_window::PickerUpdate::Art(items) = update {
                event(&format!("app-art {}",serde_json::to_string(&items)?), &[])?;
            }
            Ok(())
        }).await
    };
    let picking = async {
        tokio::select! {
            choice = choose => choice,
            result = previews, if offer.async_art => { result?; bail!("窗口列表已失效") }
        }
    };
    let (selected, window) = timeout(Duration::from_secs(90), picking)
        .await
        .map_err(|_| anyhow::anyhow!("选择远程窗口超时"))??;
    if offer.async_art { window_picker::request(c,0).await?; }
    write(tx, &serde_json::to_string(&selected)?).await?;
    let packet = timeout(Duration::from_secs(15), read(rx)).await??;
    let ready: Ready = serde_json::from_value(check_app_response(packet)?)?;
    ensure!(ready.single_app == VERSION, "远端未确认单应用模式");
    event(
        &format!("app-ready {}", serde_json::to_string(&ready)?),
        &[],
    )?;
    Ok((Some([window.width, window.height]), ready.interactive, ready.text_input,
        ready.focus_recovery, ready.viewport_updates, ready.hot_switch, ready.catalog_switch, ready.live_mode, ready.audio_playback))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod reliable_input_tests {
    use super::*;
    #[test]
    fn scoped_motion_reserves_keyboard_capacity_and_commit_admission_is_atomic(){
        let (tx,mut rx)=commands(1);
        let move_cmd=r#"{"AppScoped":{"epoch":7,"action":{"Move":{"seq":1}}}}"#;
        assert!(lossy_input(move_cmd));
        let text=r#"{"AppScoped":{"epoch":7,"action":{"AppText":"中文"}}}"#;
        assert!(!lossy_input(text));assert!(ordered_input(text));
        for _ in 0..MAX_QUEUED_MOTION {assert_eq!(tx.send(move_cmd.into()),Ok(()));}
        assert_eq!(tx.send(move_cmd.into()),Err(SubmitError::Full));
        let pair=vec![r#"{"Key":[65,true]}"#.into(),r#"{"Key":[65,false]}"#.into()];
        for _ in 0..(256-MAX_QUEUED_MOTION-2)/2 {assert_eq!(tx.send_input_batch(pair.clone()),Ok(()));}
        assert_eq!(tx.tx.capacity(),2);
        assert_eq!(tx.send_input_batch(vec![text.into(),pair[0].clone(),pair[1].clone()]),Err(SubmitError::Full));
        assert_eq!(tx.tx.capacity(),2);
        assert_eq!(tx.send_input_batch(pair),Ok(()));
        let queues=rx.queues.as_mut().unwrap();
        for _ in 0..MAX_QUEUED_MOTION {assert_eq!(queues.commands.try_recv().unwrap(),move_cmd);}
        for _ in 0..(256-MAX_QUEUED_MOTION)/2 {assert_eq!(queues.commands.try_recv().unwrap(),r#"{"Key":[65,true]}"#);assert_eq!(queues.commands.try_recv().unwrap(),r#"{"Key":[65,false]}"#);}
    }
}

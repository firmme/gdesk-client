use super::*;
use protocol::{Msg, hello_proof, verify};
use std::net::TcpStream;
use std::{
    net::{SocketAddr, TcpListener},
    sync::mpsc,
    time::Duration,
};
use tokio_tungstenite::tungstenite::{Message, WebSocket, accept};

#[derive(Debug)]
struct MessageSeen {
    h: u64,
    g: u64,
    text: String,
    bytes: Vec<u8>,
}
unsafe extern "C" fn record(
    ctx: *mut c_void,
    h: u64,
    g: u64,
    p: *const u8,
    n: usize,
    q: *const u8,
    m: usize,
) {
    let sink = unsafe { &*(ctx as *const mpsc::Sender<MessageSeen>) };
    let text = String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(p, n) }).into_owned();
    let bytes = unsafe { std::slice::from_raw_parts(q, m) }.to_vec();
    let _ = sink.send(MessageSeen { h, g, text, bytes });
}
struct Client {
    h: u64,
    _ctx: Box<mpsc::Sender<MessageSeen>>,
    events: mpsc::Receiver<MessageSeen>,
}
impl Client {
    fn new(name: &str) -> Self {
        let (tx, events) = mpsc::channel();
        let mut tx = Box::new(tx);
        let seed = [39u8; 32];
        let h = unsafe {
            gdesk_ios_create(
                seed.as_ptr(),
                32,
                name.as_ptr(),
                name.len(),
                Some(record),
                (&mut *tx as *mut mpsc::Sender<MessageSeen>).cast(),
            )
        };
        assert_ne!(h, 0);
        Self {
            h,
            _ctx: tx,
            events,
        }
    }
    fn send(&self, s: &str) -> i32 {
        unsafe { gdesk_ios_send(self.h, s.as_ptr(), s.len()) }
    }
    fn wait(&self, needle: &str) -> MessageSeen {
        loop {
            let s = self
                .events
                .recv_timeout(Duration::from_secs(5))
                .expect(needle);
            assert_eq!(s.h, self.h);
            if s.text.starts_with(needle) {
                return s;
            }
            assert!(!s.text.starts_with("error "), "unexpected {s:?}");
        }
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        let _ = gdesk_ios_destroy(self.h);
    }
}

fn msg(socket: &mut WebSocket<TcpStream>, msg: &Msg) {
    socket
        .send(Message::Text(serde_json::to_string(msg).unwrap().into()))
        .unwrap()
}
fn recv(socket: &mut WebSocket<TcpStream>) -> Msg {
    let raw = socket.read().unwrap().into_text().unwrap();
    serde_json::from_str(&raw).unwrap()
}
#[test]
fn bridge_real_loopback_challenge_roster_browser_and_command() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (server_done, done) = mpsc::channel();
    let server = thread::spawn(move || {
        let (tcp, _) = listener.accept().unwrap();
        tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut ws = accept(tcp).unwrap();
        msg(
            &mut ws,
            &Msg::Challenge("audit1:feishu2:perms1:assist2:presence1:local-test".into()),
        );
        let hello = recv(&mut ws);
        let Msg::Hello {
            id,
            name,
            sig,
            version,
            app_version,
            cross_assist,
            controller_roster,
            ..
        } = hello
        else {
            panic!("expected hello")
        };
        let fields = name.split('|').collect::<Vec<_>>();
        assert_eq!(fields[0],format!("iPad Air 5 · {}",&id[id.len()-4..]));assert_eq!(fields[1],"ctrl");
        assert_eq!(fields[2].len(), 32);
        assert!(fields[2].bytes().all(|x| x.is_ascii_hexdigit()));
        verify(
            &id,
            &hello_proof("audit1:feishu2:perms1:assist2:presence1:local-test", &name),
            &sig,
        )
        .unwrap();
        assert_eq!(version, 1);
        assert_eq!(app_version.as_deref(), Some(env!("CARGO_PKG_VERSION")));
        assert!(cross_assist && controller_roster);
        msg(&mut ws, &Msg::Peers(vec![]));
        assert!(matches!(recv(&mut ws), Msg::AccountStatus));
        msg(
            &mut ws,
            &Msg::Account {
                user: None,
                providers: vec![],
            },
        );
        assert!(
            matches!(recv(&mut ws),Msg::Authorize{provider,delete:false} if provider=="github")
        );
        // The receiving UI only sees a URL and must enforce its origin. No real provider is contacted.
        msg(
            &mut ws,
            &Msg::AuthUrl("https://example.invalid/auth/start/local-only".into()),
        );
        assert!(matches!(recv(&mut ws),Msg::ConfirmAccount(code) if code=="12345678"));
        msg(
            &mut ws,
            &Msg::Account {
                user: Some(17),
                providers: vec!["github".into()],
            },
        );
        assert!(matches!(recv(&mut ws), Msg::SubscribeFeishu { user: 17 }));
        let owned:protocol::Device=serde_json::from_value(serde_json::json!({
            "id":"real-host","name":"MacBook","online":true,
            "desktop_session":{"sid":"active","local":false}
        })).unwrap();
        msg(&mut ws,&Msg::Peers(vec![owned]));
        assert!(matches!(recv(&mut ws), Msg::DisconnectDesktop {device,sid}
            if device=="real-host" && sid=="active"));
        msg(&mut ws,&Msg::Peers(vec![serde_json::from_value(serde_json::json!({
            "id":"real-host","name":"MacBook","online":true
        })).unwrap()]));
        server_done.send(()).unwrap();
        let _ = ws.read(); // caller destroys active transport
    });
    let client = Client::new("iPad\niPad Air 5");
    assert_eq!(
        start(
            client.h,
            Box::new(move |rx, k, s, model, e| rx.run_loopback_named(addr, k, s, env!("CARGO_PKG_VERSION"), model.as_deref(), e))
        ),
        0
    );
    let event = client.wait("id ");
    assert_eq!(event.g, 0);
    assert!(event.bytes.is_empty());
    assert_eq!(client.wait("peers ").text, "peers []");
    assert!(client.wait("account ").text.contains("null"));
    assert_eq!(client.send("login github"), 0);
    assert!(client.wait("auth ").text.contains("example.invalid"));
    assert_eq!(client.send("pin 12345678"), 0);
    assert!(client.wait("account ").text.contains("17"));
    assert!(client.wait("peers ").text.contains("desktop_session"));
    // Stale and wrong-target handles are swallowed by the native bridge;
    // only the current account's exact advertised handle reaches the hub.
    assert_eq!(client.send(r#"disconnect-desktop ["real-host","stale"]"#),0);
    assert_eq!(client.send(r#"disconnect-desktop ["outside","active"]"#),0);
    assert_eq!(client.send(r#"disconnect-desktop ["real-host","active"]"#),0);
    assert!(!client.wait("peers ").text.contains("desktop_session"));
    done.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(gdesk_ios_stop(client.h), 0);
    assert_eq!(gdesk_ios_destroy(client.h), 0);
    assert_eq!(client.wait("closed").text, "closed");
    assert!(matches!(
        client.events.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    assert!(client.send("logout") < 0);
    server.join().unwrap();
}
#[test]
fn stop_interrupts_wait_queue_and_delivery_binds_frame_generation() {
    let client = Client::new("iPhone");
    let (entered, signal) = mpsc::channel();
    let (gate, wait) = mpsc::channel();
    // Synchronization intentionally holds one callback while queue fills. Cancel must
    // not depend on queue capacity, and destroy joins before callback memory is released.
    assert_eq!(
        start(
            client.h,
            Box::new(move |rx, k, s, _model, e| {
                e("video 23 640 360 640 360", &[0, 0, 1, 103]).map_err(|e| e.to_string())?;
                e("frame", &[0, 0, 1, 101]).map_err(|e| e.to_string())?;
                entered.send(()).map_err(|e| e.to_string())?;
                wait.recv().map_err(|e| e.to_string())?;
                rx.run_loopback("127.0.0.1:1".parse::<SocketAddr>().unwrap(), k, s, "0", e)
            })
        ),
        0
    );
    signal.recv_timeout(Duration::from_secs(4)).unwrap();
    assert!(client.wait("video ").g == 23);
    let f = client.wait("frame");
    assert_eq!(f.bytes, [0, 0, 1, 101]);
    assert_eq!(f.g, 23);
    // Motion has an existing 24-entry budget. Saturate the remaining
    // reliable slots instead of assuming lossy motion can fill all 256.
    for _ in 0..24 {
        assert_eq!(client.send(r#"{"Move":[0,0]}"#), 0);
    }
    assert_eq!(client.send(r#"{"Move":[0,0]}"#), FULL);
    for _ in 0..116 {
        assert_eq!(client.send(r#"{"Key":[65,true]}"#), 0);
        assert_eq!(client.send(r#"{"Key":[65,false]}"#), 0);
    }
    assert_eq!(client.send("logout"), FULL);
    assert_eq!(client.send("clip-cancel"), 0);
    assert_eq!(gdesk_ios_stop(client.h), 0);
    gate.send(()).unwrap();
    assert_eq!(gdesk_ios_destroy(client.h), 0);
    assert_eq!(client.wait("closed").text, "closed");
}
#[test]
fn ffi_preflight_is_offline_and_reentrant_destroy_is_rejected() {
    assert_eq!(gdesk_ios_abi_version(), 1);
    assert_eq!(
        unsafe {
            gdesk_ios_create(
                std::ptr::null(),
                32,
                b"iPad".as_ptr(),
                4,
                None,
                std::ptr::null_mut(),
            )
        },
        0
    );
    let client = Client::new("iPhone");
    assert_eq!(client.send("logout"), CLOSED);
    assert_eq!(
        unsafe { gdesk_ios_clipboard(client.h, 99, b"x".as_ptr(), 1) },
        BAD
    );
    assert_eq!(
        unsafe { gdesk_ios_send(client.h, std::ptr::null(), 999) },
        BAD
    );
    let h = client.h;
    assert_eq!(
        start(
            h,
            Box::new(move |_rx, _, _, _model, event| {
                assert_eq!(gdesk_ios_destroy(h), SELF);
                event("checked", &[]).map_err(|e| e.to_string())?;
                Ok(())
            })
        ),
        0
    );
    client.wait("checked");
    client.wait("closed");
    assert_eq!(gdesk_ios_destroy(h), 0);
}

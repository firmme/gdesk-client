//! The native grant is a test fixture. Network requests, streams, rotation and
//! rejection use the real desktop QUIC framing; no physical Android is implied.
use super::*;
use tokio::sync::Notify;

fn fake(epoch: u32, key: bool, portrait: bool) -> HostFrame {
    HostFrame {
        epoch,
        source: if portrait { [1080, 1920] } else { [1920, 1080] },
        size: if portrait { [360, 640] } else { [640, 360] },
        key,
        csd: vec![0, 0, 0, 1, 0x67, 0x42, 0x10, 0, 0, 0, 1, 0x68, 0x80],
        bytes: vec![0, 0, 0, 1, if key { 0x65 } else { 0x41 }, 0x80],
    }
}
const VIEW: &str = r#"{"access":"view","width":1080,"height":1920}"#;
const CONTROL: &str = r#"{"access":"control","width":1080,"height":1920}"#;

#[test]
fn signed_role_and_account_ownership_are_required() {
    for android in [false, true] {
        for logged in [false, true] {
            for same in [false, true] {
                for cross in [false, true] {
                    for co in [false, true] {
                        for kind in [
                            Kind::Assist,
                            Kind::Desktop,
                            Kind::Tcp,
                            Kind::Files,
                            Kind::Terminal,
                            Kind::Benchmark,
                        ] {
                            assert_eq!(
                                inbound_allowed(android, logged, same, cross, kind, co),
                                android
                                    && logged
                                    && ((kind == Kind::Desktop && same && !co)
                                        || (kind == Kind::Assist && cross && co))
                            );
                        }
                    }
                }
            }
        }
    }
}
#[test]
fn grants_never_flow_from_wire_and_cannot_survive_a_session() {
    let b = Bridge::default();
    let (_watch, _data) = b.begin("1", Access::View).unwrap();
    assert!(!b.signal("old", "ready", VIEW));
    assert!(!b.signal("1", "ready", CONTROL));
    assert!(!b.can_input("1"));
    assert!(!b.video("1", fake(1, true, true)));
    assert!(!b.request("1", Access::Control));
    assert!(b.signal("1", "ready", VIEW));
    assert!(!b.signal("1", "ready", CONTROL));
    assert!(!b.signal("1", "access", CONTROL));
    assert!(b.request("1", Access::Control));
    assert!(!b.can_input("1"));
    assert!(b.signal("1", "access", VIEW));
    assert!(!b.signal("1", "access", CONTROL));
    assert!(!b.can_input("1"));
    assert!(
        !b.request("1", Access::Control),
        "throttle immediately repeated permission requests"
    );
    assert!(b.signal("1", "stop", "{}"));
    assert!(!b.signal("1", "ready", CONTROL));
    assert!(!b.video("1", fake(1, true, true)));
    b.finish("1");
    let (_watch, _data) = b.begin("2", Access::Control).unwrap();
    assert!(!b.signal("1", "ready", CONTROL));
    assert!(!b.can_input("2"));
    assert!(b.signal("2", "ready", CONTROL));
    assert!(b.can_input("2"));
    b.revoke();
    assert!(!b.can_input("2"));
    assert!(!b.video("2", fake(1, true, true)));
}
#[test]
fn dropped_frame_requires_fresh_idr_and_rotation_discards_stale_callbacks() {
    let b = Bridge::default();
    let (_watch, mut data) = b.begin("test", Access::Control).unwrap();
    assert!(b.signal("test", "ready", CONTROL));
    assert!(!b.video("test", fake(1, false, true)));
    assert!(b.video("test", fake(1, true, true)));
    for _ in 0..2 {
        assert!(b.video("test", fake(1, false, true)))
    }
    assert!(!b.video("test", fake(1, false, true)));
    data.try_recv().unwrap();
    assert!(!b.video("test", fake(1, false, true)));
    assert!(b.video("test", fake(1, true, true)));
    while data.try_recv().is_ok() {}
    assert!(!b.video("test", fake(2, false, false)));
    assert!(b.video("test", fake(2, true, false)));
    assert!(!b.video("test", fake(1, true, true)));
    assert!(!b.video("test", fake(2, true, true)));
    assert!(!b.video("other", fake(3, true, true)));
    let mut huge = fake(3, true, true);
    huge.size = [4096, 4096];
    assert!(!b.video("test", huge));
}
#[test]
fn only_bounded_supported_input_is_forwarded() {
    let mut seq = 1;
    for v in [
        json!({"AndroidNavigation":"sysadmin"}),
        json!({"Clipboard":"abc"}),
        json!({"Map":[22,22]}),
        json!("CtrlAltDel"),
        json!({"AndroidAccess":"control"}),
        json!({"stop":true}),
        json!({"Key":[70000,true]}),
        json!({"Button":[0,true,{"x":100,"y":0}]}),
        json!({"Button":[0,true,{"x":70000,"y":0,"seq":4}]}),
        json!({"Move":{"x":1,"y":1,"seq":4,"relative":true}}),
        json!({"AndroidText":".".repeat(9000)}),
    ] {
        assert!(!input_ok(&v, &mut seq), "{v}");
    }
    let v = json!({"Move":{"seq":2,"x":65535,"y":0}});
    assert!(input_ok(&v, &mut seq));
    assert!(!input_ok(&v, &mut seq));
    assert!(input_ok(
        &json!({"Button":[0,false,{"x":65535,"y":0,"seq":2}]}),
        &mut seq
    ));
    assert!(input_ok(&json!({"AndroidText":"文字"}), &mut seq));
    assert!(input_ok(&json!({"AndroidNavigation":"back"}), &mut seq));
    assert!(input_ok(&json!("Release"), &mut seq));
    assert!(pointer_datagram(&[0; 12]).is_some());
    let mut relative = [0; 13];
    relative[12] = 1;
    assert!(pointer_datagram(&relative).is_none());
}
#[tokio::test]
async fn refused_android_never_opens_media_stream_or_accepts_input() -> Result<()> {
    let (_h, _c, host, client) = crate::tests::pair().await?;
    let b = Bridge::default();
    let seen = Notify::new();
    let stop = Cell::new(false);
    let event = |msg: &str, _: &[u8]| {
        let v: Value = serde_json::from_str(msg.strip_prefix("host ").unwrap())?;
        match v["event"].as_str() {
            Some("request") => seen.notify_one(),
            Some("stop") => stop.set(true),
            Some("input") => bail!("input before consent"),
            _ => {}
        };
        Ok(())
    };
    let remote = async {
        let (mut send, mut reply) = client.open_bi().await?;
        write(&mut send, r#"{"enhanced":true,"android_access":"control"}"#).await?;
        seen.notified().await;
        ensure!(!b.video("X", fake(1, true, true)));
        ensure!(
            timeout(Duration::from_millis(40), client.accept_bi())
                .await
                .is_err()
        );
        ensure!(b.signal("X", "deny", "{}"));
        ensure!(reply.read_u8().await.is_err());
        Ok::<_, anyhow::Error>(())
    };
    let (server, remote) = timeout(Duration::from_secs(3), async {
        tokio::join!(
            serve(&host, "X", "id", "Peer", b.clone(), &event, None),
            remote
        )
    })
    .await?;
    ensure!(server.is_err() && stop.get());
    remote
}
#[tokio::test]
async fn encrypted_session_view_upgrade_revoke_rotation_and_stop() -> Result<()> {
    let (_h, _c, host, client) = crate::tests::pair().await?;
    let b = Bridge::default();
    let actions = RefCell::new(Vec::new());
    let barrier = Notify::new();
    let stops = Cell::new(0);
    let event = |msg: &str, _: &[u8]| {
        let v: Value = serde_json::from_str(msg.strip_prefix("host ").unwrap())?;
        match v["event"].as_str() {
            Some("request") => {
                ensure!(
                    v["access"] == "view"
                        && v["peer"] == "authenticated-key"
                        && v["name"] == "Peer"
                );
                ensure!(b.signal("A", "ready", VIEW));
                ensure!(b.video("A", fake(1, true, true)));
            }
            Some("input") => actions.borrow_mut().push(v["action"].clone()),
            Some("upgrade") => {
                ensure!(!b.can_input("A"));
                ensure!(b.signal("A", "access", CONTROL));
            }
            Some("keyframe") => barrier.notify_one(),
            Some("stop") => stops.set(stops.get() + 1),
            _ => {}
        };
        Ok(())
    };
    let remote = async {
        let (mut a, mut replies) = client.open_bi().await?;
        write(
            &mut a,
            &json!({"enhanced":true,"android_access":"view","size":2,"fps":30}).to_string(),
        )
        .await?;
        let info = read(&mut replies).await?;
        ensure!(info["android_host"] == true && info["android_access"] == "view");
        let (mut ack, mut v) = client.accept_bi().await?;
        let header = read(&mut v).await?;
        ensure!(header["source_size"] == json!([1080, 1920]) && header["fit"]["width"] == 360);
        let mut demux = nut::Demux::default();
        ensure!(demux.frame(&mut v).await? == fake(1, true, true).bytes);
        ack.write_u8(1).await?;
        write(&mut a, r#"{"AndroidText":"not granted"}"#).await?;
        write(&mut a, r#""Refresh""#).await?;
        barrier.notified().await;
        ensure!(actions.borrow().is_empty());
        write(&mut a, r#"{"AndroidAccess":"control"}"#).await?;
        ensure!(read(&mut replies).await?["AndroidAccess"] == "control");
        write(&mut a, r#"{"AndroidNavigation":"back"}"#).await?;
        write(&mut a, r#""Refresh""#).await?;
        barrier.notified().await;
        ensure!(*actions.borrow() == vec![json!({"AndroidNavigation":"back"})]);
        write(&mut a, r#"{"AndroidAccess":"view"}"#).await?;
        ensure!(read(&mut replies).await?["AndroidAccess"] == "view");
        write(&mut a, r#"{"Key":[65,true]}"#).await?;
        write(&mut a, r#""Refresh""#).await?;
        barrier.notified().await;
        ensure!(actions.borrow().len() == 1);
        ensure!(b.video("A", fake(2, true, false)));
        let (_ack, mut v) = client.accept_bi().await?;
        let header = read(&mut v).await?;
        ensure!(header["source_size"] == json!([1920, 1080]) && header["fit"]["height"] == 360);
        let mut demux = nut::Demux::default();
        ensure!(demux.frame(&mut v).await? == fake(2, true, false).bytes);
        ensure!(b.signal("A", "stop", "{}"));
        Ok::<_, anyhow::Error>(())
    };
    let (server, remote) = timeout(Duration::from_secs(5), async {
        tokio::join!(
            serve(
                &host,
                "A",
                "authenticated-key",
                "Peer",
                b.clone(),
                &event,
                None
            ),
            remote
        )
    })
    .await?;
    server?;
    remote?;
    ensure!(stops.get() == 1 && !b.can_input("A"));
    Ok(())
}

#[tokio::test]
async fn standard_mobile_viewer_uses_the_same_control_and_video_entrypoint() -> Result<()> {
    let (_h, _c, host, viewer) = crate::tests::pair().await?;
    let b = Bridge::default();
    let ready = Cell::new(false);
    let input = Cell::new(false);
    let (controls, queued) = mpsc::channel(16);
    let on_host = |message: &str, _: &[u8]| {
        let v: Value = serde_json::from_str(message.strip_prefix("host ").unwrap())?;
        match v["event"].as_str() {
            Some("request") => {
                ensure!(v["access"] == "control");
                ensure!(b.signal("M", "ready", CONTROL));
                ensure!(b.video("M", fake(1, true, true)));
            }
            Some("input") if v["action"]["AndroidNavigation"] == "home" => {
                input.set(true);
                ensure!(b.signal("M", "stop", "{}"));
            }
            _ => {}
        }
        Ok(())
    };
    let on_viewer = |event: &str, bytes: &[u8]| {
        if event.starts_with("video ") {
            ensure!(event.ends_with("360 640 1080 1920") && !bytes.is_empty());
            ready.set(true);
        }
        if event == "frame" {
            ensure!(ready.get() && bytes == fake(1, true, true).bytes);
            controls.try_send(r#"{"AndroidNavigation":"home"}"#.into())?;
        }
        Ok(())
    };
    timeout(Duration::from_secs(4),async{
        tokio::select!{
            r=serve(&host,"M","self-owned","Viewer",b.clone(),&on_host,None)=>r,
            r=crate::control(&viewer,queued,json!({"size":2,"fps":30,"rate":3,"hevc":false,"android_access":"control"}),&on_viewer,true)=>{r?;bail!("viewer stopped before local stop")}
        }
    }).await??;
    ensure!(ready.get() && input.get() && !b.can_input("M"));
    Ok(())
}

#[tokio::test]
async fn mobile_registration_authenticates_host_role_and_rejects_unentitled_prepares() -> Result<()>
{
    use tokio_tungstenite::accept_async;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("ws://{}", listener.local_addr()?);
    let peer = hex::encode(SigningKey::from_bytes(&[211; 32]).verifying_key());
    let key = Arc::new(SigningKey::from_bytes(&[37; 32]));
    let name = Identity::Android.name(&key);
    let (_cmd, rx) = mpsc::channel(4);
    let (bulk, _) = watch::channel(0);
    let prompts = Cell::new(0);
    let ui = |s: &str, _: &[u8]| {
        if s.starts_with("host ") {
            prompts.set(prompts.get() + 1)
        }
        Ok(())
    };
    let run = coordinate(
        key,
        &name,
        "host-test",
        None,
        &url,
        bulk,
        crate::CommandQueues { commands: rx, decoded: mpsc::channel(1).1 },
        &ui,
        Some(Bridge::default()),
    );
    let hub = async {
        let (socket, _) = listener.accept().await?;
        let mut ws = accept_async(socket).await?;
        macro_rules! send {
            ($v:expr) => {
                ws.send(Message::Text(serde_json::to_string(&$v)?.into()))
                    .await?
            };
        }
        macro_rules! recv {
            () => {{
                let msg = ws
                    .next()
                    .await
                    .ok_or_else(|| anyhow::anyhow!("socket closed"))??;
                serde_json::from_str::<Msg>(msg.to_text()?)?
            }};
        }
        let challenge = "local-test:host-role";
        send!(Msg::Challenge(challenge.into()));
        let Msg::Hello { id, name, sig, .. } = recv!() else {
            bail!("hello expected")
        };
        ensure!(name.starts_with("Android|android-host|"));
        protocol::verify(&id, &protocol::hello_proof(challenge, &name), &sig)?;
        let prepare = |sid: &str, kind: Kind, confirm_only| Msg::Prepare {
            request_id: None,
            sid: sid.into(),
            peer: peer.clone(),
            ticket: "not-a-production-ticket".into(),
            kind,
            caller: false,
            confirm_only, lan_fast:false,lan_preferred:None,
        };
        send!(Msg::Peers(vec![]));
        ensure!(matches!(recv!(), Msg::AccountStatus));
        send!(prepare("logged-out", Kind::Desktop, false));
        ensure!(matches!(recv!(),Msg::Closed(id) if id=="logged-out"));
        send!(Msg::Account {
            user: Some(3),
            providers: vec![]
        });
        send!(prepare("stranger", Kind::Desktop, false));
        ensure!(matches!(recv!(),Msg::Closed(id) if id=="stranger"));
        let d: Device = serde_json::from_value(
            json!({"id":peer,"name":"trusted test peer","online":true,"role":"ctrl"}),
        )?;
        send!(Msg::Peers(vec![d]));
        for (sid, kind, confirm) in [
            ("files", Kind::Files, false),
            ("port", Kind::Tcp, false),
            ("assist-with-code", Kind::Assist, false),
            ("non-negotiated-cross", Kind::Assist, true),
        ] {
            send!(prepare(sid, kind, confirm));
            ensure!(matches!(recv!(),Msg::Closed(id) if id==sid));
        }
        // The coordinator must receive a close acknowledgement even if Stop
        // arrives before the media transport has completed its handshake.
        send!(prepare("takeover-stop", Kind::Desktop, false));
        send!(Msg::Stop("takeover-stop".into()));
        loop {
            match recv!() {
                Msg::Closed(id) if id == "takeover-stop" => break,
                Msg::Route { sid, .. } if sid == "takeover-stop" => {},
                other => bail!("unexpected takeover reply: {other:?}"),
            }
        }
        send!(Msg::Revoked);
        Ok::<_, anyhow::Error>(())
    };
    let (c, h) = timeout(Duration::from_secs(5), async { tokio::join!(run, hub) }).await?;
    c?;
    h?;
    ensure!(prompts.get() == 0);
    Ok(())
}

/// Pair with the private coordinator's ignored android_mobile_loopback_hub.
/// Production endpoints and real accounts/phones are not used.
#[tokio::test]
#[ignore = "requires the isolated test coordinator on 127.0.0.1:19867"]
async fn full_android_host_through_local_coordinator_and_websocket_relay()->Result<()> {
    use std::process::Command;
    let raw=Command::new("ffmpeg").args(["-nostdin","-v","error","-f","lavfi","-i","testsrc2=size=96x64:rate=30","-frames:v","1","-c:v","libx264","-tune","zerolatency","-f","h264","pipe:1"]).output()?;
    ensure!(raw.status.success());let frame=raw.stdout;
    let starts:Vec<usize>=(0..frame.len()-4).filter(|&i|frame[i..].starts_with(&[0,0,1])&&(i==0||frame[i-1]!=0)||frame[i..].starts_with(&[0,0,0,1])).collect();
    let mut csd=vec![];
    for (j,&i) in starts.iter().enumerate(){let h=i+if frame[i+2]==1{3}else{4};if matches!(frame[h]&31,7|8){csd.extend_from_slice(&frame[i..starts.get(j+1).copied().unwrap_or(frame.len())])}}
    ensure!(!csd.is_empty());
    let keys:Vec<_>=[81u8,82,83].map(|v|Arc::new(SigningKey::from_bytes(&[v;32]))).into();
    let names=[Identity::Android,Identity::IPad,Identity::IPhone].into_iter().zip(&keys).map(|(d,k)|d.name(k)).collect::<Vec<_>>();
    let ids=keys.iter().map(|k|hex::encode(k.verifying_key())).collect::<Vec<_>>();
    let url=format!("{URL}/v1/ws");
    let (hs,hr)=mpsc::channel(8);let (vs,vr)=mpsc::channel(12);let (xs,xr)=mpsc::channel(12);
    let (cancel,_)=watch::channel(0);let bridge=Bridge::default();
    let hready=Cell::new(false);let vready=Cell::new(false);let xready=Cell::new(false);
    let roster=Cell::new(false);let stage=Cell::new(0u8);let stopped=Cell::new(0usize);
    let viewed=Cell::new(false);let upgraded=Cell::new(false);let cross_rejected=Cell::new(false);
    let vclosed=Cell::new(false);let xclosed=Cell::new(false);
    let event_host=|msg:&str,_:&[u8]|{
        if let Some(v)=msg.strip_prefix("account "){let v:Value=serde_json::from_str(v)?;hready.set(v["user"].as_i64()==Some(1));}
        if let Some(v)=msg.strip_prefix("host "){
            let v:Value=serde_json::from_str(v)?;let id=v["sid"].as_str().unwrap();
            match v["event"].as_str(){
                Some("request") if stage.get()==1=>{
                    ensure!(v["peer"]==ids[1]&&v["access"]=="view"&&!bridge.can_input(id));
                    ensure!(bridge.signal(id,"ready",r#"{"access":"view","width":96,"height":64}"#));
                    ensure!(bridge.video(id,HostFrame{size:[96,64],source:[96,64],epoch:1,key:true,csd:csd.clone(),bytes:frame.clone()}));
                }
                Some("upgrade")=>{ensure!(stage.get()==1&&!bridge.can_input(id));ensure!(bridge.signal(id,"access",CONTROL));}
                Some("input")=>{ensure!(v["action"]==json!({"AndroidNavigation":"home"})&&stage.get()==1);upgraded.set(true);ensure!(bridge.signal(id,"stop","{}"));}
                Some("request") if stage.get()==2=>{ensure!(v["peer"]==ids[2]&&v["access"]=="control"&&!bridge.can_input(id));cross_rejected.set(true);ensure!(bridge.signal(id,"deny","{}"));}
                Some("request")=>bail!("unexpected inbound request"),
                Some("stop")=>stopped.set(stopped.get()+1),
                _=>{}
            }
        }
        Ok(())
    };
    let event_viewer=|msg:&str,bytes:&[u8]|{
        if let Some(v)=msg.strip_prefix("account "){let v:Value=serde_json::from_str(v)?;vready.set(v["user"].as_i64()==Some(1));}
        if let Some(v)=msg.strip_prefix("peers "){let v:Value=serde_json::from_str(v)?;roster.set(v.as_array().unwrap().iter().any(|d|d["id"]==ids[0]&&d["role"]=="android-host"&&d["online"]==true));}
        if let Some(v)=msg.strip_prefix("screens "){let v:Value=serde_json::from_str(v)?;ensure!(v["android_host"]==true&&v["android_access"]=="view");}
        if msg=="frame"{ensure!(bytes==frame.as_slice(),"received H264 access unit changed");viewed.set(true);vs.try_send(r#"{"AndroidAccess":"control"}"#.into())?;}
        if let Some(v)=msg.strip_prefix("status "){let v:Value=serde_json::from_str(v)?;if v["AndroidAccess"]=="control"{vs.try_send(r#"{"AndroidNavigation":"home"}"#.into())?;}}
        Ok(())
    };
    let event_cross=|msg:&str,_:&[u8]|{
        if let Some(v)=msg.strip_prefix("account "){let v:Value=serde_json::from_str(v)?;xready.set(v["user"].as_i64()==Some(2));}
        ensure!(msg!="frame"&&!msg.starts_with("screens "),"declined cross-account request got a screen");
        Ok(())
    };
    let (_feedback, decoded) = mpsc::channel(4);
    let host=coordinate(keys[0].clone(),&names[0],"0.0.1",None,&url,cancel.clone(),crate::CommandQueues { commands: hr, decoded: mpsc::channel(1).1 },&event_host,Some(bridge.clone()));
    let viewer=coordinate(keys[1].clone(),&names[1],"0.0.1",None,&url,cancel.clone(),crate::CommandQueues { commands: vr, decoded },&event_viewer,None);
    let cross=coordinate(keys[2].clone(),&names[2],"0.0.1",None,&url,cancel,crate::CommandQueues { commands: xr, decoded: mpsc::channel(1).1 },&event_cross,None);
    tokio::pin!(host,viewer,cross);
    let machine=blake3::hash(ids[0].as_bytes()).to_hex()[..12].to_ascii_uppercase();
    let session=async{
        while !(hready.get()&&vready.get()&&xready.get()&&roster.get()){tokio::time::sleep(Duration::from_millis(10)).await;}
        stage.set(1);vs.send(format!("open {}",json!([ids[0],"ws",Kind::Desktop,{"size":2,"fps":30,"rate":3,"android_access":"view"}]))).await?;
        while !(vclosed.get()&&stopped.get()==1){tokio::time::sleep(Duration::from_millis(10)).await;}
        ensure!(viewed.get()&&upgraded.get());stage.set(2);
        xs.send(format!("open {}",json!([machine,"ws",Kind::Assist,{"size":2,"fps":30,"rate":3,"android_access":"control"}]))).await?;
        while !(xclosed.get()&&stopped.get()==2){tokio::time::sleep(Duration::from_millis(10)).await;}
        ensure!(cross_rejected.get());drop(hs);
        Ok::<_,anyhow::Error>(())
    };
    tokio::pin!(session);
    let work=async{loop{tokio::select!{
        biased;
        done=&mut session=>return done,
        done=&mut host=>{done?;bail!("host stopped early")},
        done=&mut viewer,if !vclosed.get()=>{if !viewed.get()||!upgraded.get(){bail!("viewer stopped before grant/input: {done:?}")}vclosed.set(true);},
        done=&mut cross,if !xclosed.get()=>{if !cross_rejected.get(){bail!("cross session closed early: {done:?}")}xclosed.set(true);},
    }}};
    timeout(Duration::from_secs(30),work).await.map_err(|_|anyhow::anyhow!("stage {} ready {}/{}/{} roster {} media {} input {} closed {}/{} stops {}",stage.get(),hready.get(),vready.get(),xready.get(),roster.get(),viewed.get(),upgraded.get(),vclosed.get(),xclosed.get(),stopped.get()))??;
    println!("Real signed host + iPad same-account desktop over WS relay -> H.264 byte-identical, fresh grant -> Home -> local stop; different-account iPhone assistance denied, 0 screens; host cleaned up both.");
    Ok(())
}

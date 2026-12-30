use super::*;
use quinn::{Connection, Endpoint};
use rustls::pki_types::PrivatePkcs8KeyDer;
use tools::*;
pub(super) async fn pair() -> Result<(Endpoint, Endpoint, Connection, Connection)> {
    let cert = rcgen::generate_simple_self_signed(vec!["peer.local".to_owned()])?;
    let der = cert.cert.der().clone();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(der.clone())?;
    let server = quinn::ServerConfig::with_single_cert(
        vec![der],
        PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der()).into(),
    )?;
    let a = Endpoint::server(server, "127.0.0.1:0".parse()?)?;
    let mut b = Endpoint::client("127.0.0.1:0".parse()?)?;
    b.set_default_client_config(quinn::ClientConfig::with_root_certificates(Arc::new(
        roots,
    ))?);
    let (c, d) = tokio::join!(b.connect(a.local_addr()?, "peer.local")?, async {
        a.accept().await.unwrap().await
    });
    Ok((a, b, c?, d?))
}
#[tokio::test]
async fn tcp_full_duplex_half_close() -> Result<()> {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
    };
    let (_a, _b, c, d) = pair().await?;
    let l = TcpListener::bind("127.0.0.1:0").await?;
    let mut outer = TcpStream::connect(l.local_addr()?).await?;
    let (left, _) = l.accept().await?;
    let mut inner = TcpStream::connect(l.local_addr()?).await?;
    let (right, _) = l.accept().await?;
    let (tx, rx) = c.open_bi().await?;
    let a = tokio::spawn(forward(left, tx, rx));
    outer.write_all(b"request").await?;
    outer.shutdown().await?;
    let (tx, rx) = d.accept_bi().await?;
    let b = tokio::spawn(forward(right, tx, rx));
    let mut data = vec![];
    timeout(Duration::from_secs(3), inner.read_to_end(&mut data)).await??;
    assert_eq!(data, b"request");
    inner.write_all(b"reply").await?;
    inner.shutdown().await?;
    data.clear();
    timeout(Duration::from_secs(3), outer.read_to_end(&mut data)).await??;
    assert_eq!(data, b"reply");
    a.await??;
    b.await??;
    Ok(())
}
#[tokio::test]
async fn batch_upload_nested_resume() -> Result<()> {
    let (_a, _b, c, d) = pair().await?;
    let dir = std::env::temp_dir().join(token());
    let src = dir.join("文件夹");
    let dst = dir.join("out");
    std::fs::create_dir_all(src.join("empty"))?;
    std::fs::create_dir_all(dst.join("文件夹"))?;
    std::fs::write(src.join("a"), b"abcdef")?;
    std::fs::write(src.join("b"), b"replacement")?;
    std::fs::write(dst.join("文件夹/b"), b"keep")?;
    std::fs::write(dst.join("文件夹/a.udphole-part"), b"abc")?;
    std::fs::write(dir.join("other"), b"second")?;
    let panel = PanelRef::default();
    let p = panel.clone();
    let (tx, mut rx) = mpsc::channel(8);
    let (_other, mut dummy) = mpsc::channel(8);
    let serve = tokio::spawn(async move { files(false, &d, &p, &mut dummy).await });
    tx.send(Action::Upload(
        vec![src, dir.join("other")],
        dst.to_string_lossy().into_owned(),
    ))
    .await?;
    drop(tx);
    timeout(Duration::from_secs(6), files(true, &c, &panel, &mut rx)).await??;
    assert_eq!(std::fs::read(dst.join("文件夹/a"))?, b"abcdef");
    assert_eq!(std::fs::read(dst.join("文件夹/b"))?, b"keep");
    assert_eq!(std::fs::read(dst.join("other"))?, b"second");
    assert!(dst.join("文件夹/empty").is_dir());
    serve.abort();
    std::fs::remove_dir_all(dir)?;
    Ok(())
}
#[tokio::test]
async fn resume_and_preserve() -> Result<()> {
    let (_a, _b, c, d) = pair().await?;
    let dir = std::env::temp_dir().join(token());
    std::fs::create_dir(&dir)?;
    let src = dir.join("src").to_string_lossy().into_owned();
    let dst = dir.join("dst").to_string_lossy().into_owned();
    let data = vec![32; 1024 * 1024 + 11];
    std::fs::write(&src, &data)?;
    std::fs::write(format!("{dst}.udphole-part"), &data[..7001])?;
    let panel = PanelRef::default();
    let p = panel.clone();
    let (tx, mut rx) = mpsc::channel(8);
    let (_other, mut dummy) = mpsc::channel(8);
    let serve = tokio::spawn(async move { files(false, &d, &p, &mut dummy).await });
    tx.send(Action::Put(src.clone(), dst.clone())).await?;
    drop(tx);
    timeout(Duration::from_secs(6), files(true, &c, &panel, &mut rx)).await??;
    assert_eq!(std::fs::read(&dst)?, data);
    assert!(!std::path::Path::new(&format!("{dst}.udphole-part")).exists());
    std::fs::write(&src, b"changed")?;
    let (tx, mut rx) = mpsc::channel(8);
    tx.send(Action::Put(src, dst.clone())).await?;
    drop(tx);
    timeout(Duration::from_secs(6), files(true, &c, &panel, &mut rx)).await??;
    assert_eq!(std::fs::read(&dst)?, data);
    serve.abort();
    std::fs::remove_dir_all(dir)?;
    Ok(())
}
#[tokio::test]
async fn pty_echo() -> Result<()> {
    let (_a, _b, c, d) = pair().await?;
    let panel = PanelRef::default();
    let p = panel.clone();
    let (tx, mut rx) = mpsc::channel(8);
    let (_other, mut dummy) = mpsc::channel(8);
    let serve = tokio::spawn(async move { terminal(false, &d, &p, &mut dummy).await });
    let tx2 = tx.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(2)).await;
        tx2.send(Action::Text(
            (if cfg!(windows) {
                "Write-Output (101*987)\r"
            } else {
                "echo $((101*987))\r"
            })
            .into(),
        ))
        .await
        .unwrap();
    });
    let wait = async {
        loop {
            let session = panel.lock().unwrap().terminal.clone();
            if session.is_some_and(|st| st.lock().unwrap().tabs.iter().any(|tab| {
                tab.parser.lock().unwrap().screen().contents().contains("99687")
            })) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    tokio::select! {res=terminal(true,&c,&panel,&mut rx)=>{res?;anyhow::bail!("early exit")},res=timeout(Duration::from_secs(7),wait)=>{res?}}
    serve.abort();
    Ok(())
}
#[tokio::test]
#[ignore = "requires an interactive desktop, screen recording permission and FFmpeg"]
async fn desktop_local_only() -> Result<()> {
    let (_a, _b, c, d) = pair().await?;
    let panel = PanelRef::default();
    let p = panel.clone();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let (_other, mut dummy) = mpsc::unbounded_channel();
    let host_state = Shared::default();
    let serve = tokio::spawn(async move {
        video::run(false, &d, &p, &mut dummy, &host_state, "test").await
    });
    let wait = async {
        for (w, mode, target_cursor) in [(1280, 5, true), (1920, 8, false), (2560, 2, false)] {
            let start = Instant::now();
            loop {
                let image = panel.lock().unwrap().frame.take();
                if image.as_ref().is_some_and(|img| img.size[0] == w) {
                    assert_eq!(panel.lock().unwrap().video.actual.target_cursor, w == 1920);
                    eprintln!("first {w} in {:?}", start.elapsed());
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            tx.send(Action::Mode(video::Settings {
                size: mode,
                target_cursor,
                ..Default::default()
            }))
            .unwrap();
        }
    };
    let viewer_state = Shared::default();
    tokio::select! {res=video::run(true,&c,&panel,&mut rx,&viewer_state,"test")=>{res?;anyhow::bail!("early exit")},res=timeout(Duration::from_secs(24),wait)=>res?}
    serve.abort();
    Ok(())
}

#[tokio::test]
async fn remote_close_while_waiting_for_desktop() -> Result<()> {
    let (_a, _b, c, d) = pair().await?;
    let state = Shared::default();
    let r = net::Request {
        sid: "local".into(),
        peer: "peer".into(),
        ticket: String::new(),
        caller: true,
        kind: Kind::Desktop,
        key: Arc::new(SigningKey::generate(&mut rand::rngs::OsRng)),
        out: mpsc::channel(1).0,
        route: String::new(), lan_fast: false, lan_preferred: None,
    };
    let close = async {
        let _stream = d.accept_bi().await?;
        assert!(state.lock().unwrap().panels.contains_key("local"));
        d.close(0u32.into(), b"stop");
        Ok::<_, anyhow::Error>(())
    };
    timeout(Duration::from_secs(3), async {
        let (result, closed) = tokio::join!(tools::run(&r, &c, &state, false), close);
        closed?;
        result
    })
    .await??;
    Ok(())
}

#[test]
fn remote_paths_follow_host() {
    for (root, dir) in [("C:\\", "C:\\Users"), ("/", "/Users")] {
        assert_eq!(remote_join(root, "Users"), dir);
        assert_eq!(remote_parent(dir).as_deref(), Some(root));
        assert_eq!(remote_parent(root), None);
        assert_eq!(
            remote_parent(&remote_join(dir, "中文")).as_deref(),
            Some(dir)
        );
    }
}
#[tokio::test]
async fn remote_root_negotiation() -> Result<()> {
    let (_a, _b, c, d) = pair().await?;
    let panel = PanelRef::default();
    let p = panel.clone();
    let (tx, mut rx) = mpsc::channel(1);
    let (_other, mut dummy) = mpsc::channel(1);
    let serve = tokio::spawn(async move { files(false, &d, &p, &mut dummy).await });
    tx.send(Action::FileRoot).await?;
    drop(tx);
    timeout(Duration::from_secs(3), files(true, &c, &panel, &mut rx)).await??;
    assert_eq!(
        panel.lock().unwrap().file_root.as_deref(),
        Some(if cfg!(windows) { "C:\\" } else { "/" })
    );
    serve.abort();
    Ok(())
}

#[tokio::test]
async fn closing_or_losing_peer_cancels_pending_session_without_command_queue() {
    for remote in [false, true] {
        let state = Shared::default();
        let (cancel, stop) = tokio::sync::oneshot::channel();
        {
            let mut m = state.lock().unwrap();
            m.sessions.insert("s".into(), "正在连接".into());
            m.cancellations.insert("s".into(), cancel);
            m.panels.insert("s".into(), Default::default());
        }
        if remote {
            peer_stopped(&state, "s")
        } else {
            remove_session(&state, "s");
        }
        timeout(Duration::from_millis(100), stop)
            .await
            .unwrap()
            .unwrap();
        remove_session(&state, "s");
        let m = state.lock().unwrap();
        assert!(m.sessions.is_empty() && m.panels.is_empty() && m.cancellations.is_empty());
        assert_eq!(!m.log.is_empty(), remote);
    }
}

#[test]
fn ending_outbound_desktop_keeps_inbound_disconnect_available() {
    let state = Shared::default();
    {
        let mut m = state.lock().unwrap();
        m.controller = Some(("in".into(), "Test Controller".into()));
        for sid in ["in", "out"] {
            m.sessions.insert(sid.into(), sid.into());
            m.session_peers.insert(sid.into(), sid.into());
        }
    }
    remove_session(&state, "out");
    assert_eq!(state.lock().unwrap().controller.as_ref().unwrap().1, "Test Controller");
    peer_stopped(&state, "in");
    let m = state.lock().unwrap();
    assert!(m.controller.is_none() && m.session_peers.is_empty());
}

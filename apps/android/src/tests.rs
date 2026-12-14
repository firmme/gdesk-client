use super::*;
use rustls::pki_types::PrivatePkcs8KeyDer;

async fn pair() -> Result<(
    quinn::Endpoint,
    quinn::Endpoint,
    quinn::Connection,
    quinn::Connection,
)> {
    let cert = rcgen::generate_simple_self_signed(vec!["peer.local".into()])?;
    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert.cert.der().clone())?;
    let cfg = quinn::ServerConfig::with_single_cert(
        vec![cert.cert.der().clone()],
        PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der()).into(),
    )?;
    let server = quinn::Endpoint::server(cfg, "127.0.0.1:0".parse()?)?;
    let mut client = quinn::Endpoint::client("127.0.0.1:0".parse()?)?;
    client.set_default_client_config(quinn::ClientConfig::with_root_certificates(Arc::new(
        roots,
    ))?);
    let dial = client.connect(server.local_addr()?, "peer.local")?;
    let (host, viewer) = tokio::try_join!(async { server.accept().await.unwrap().await }, dial)?;
    Ok((server, client, host, viewer))
}

#[tokio::test]
async fn desktop_loopback() -> Result<()> {
    let (_server, _client, host, viewer) = pair().await?;
    let video = std::process::Command::new("ffmpeg")
        .args([
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=1280x720:r=30",
            "-frames:v",
            "1",
            "-c:v",
            "libx264",
            "-tune",
            "zerolatency",
            "-f",
            "nut",
            "pipe:1",
        ])
        .output()?;
    ensure!(video.status.success());
    let (tx, rx) = mpsc::channel(8);
    let generation = RefCell::new(String::new());
    let seen = RefCell::new(Vec::new());
    let on_event = |msg: &str, bytes: &[u8]| -> Result<()> {
        if msg.starts_with("screens ") || msg.starts_with("status ") || msg == "audio" {
            seen.borrow_mut().push(msg.to_string());
        } else if msg.starts_with("video ") {
            ensure!(msg.ends_with(" 1280 720") && !bytes.is_empty());
            *generation.borrow_mut() = msg.split_whitespace().nth(1).unwrap().to_owned();
        } else if msg == "frame" {
            ensure!(bytes.len() > 100);
            tx.try_send(format!("ack {}", generation.borrow()))?;
            tx.try_send(r#"{"Button":[0,true,{"seq":1,"x":123,"y":456}]}"#.into())?;
            tx.try_send(r#""Release""#.into())?;
        }
        Ok(())
    };
    let serve = async {
        let (mut replies, mut input) = host.accept_bi().await?;
        let hello = read(&mut input).await?;
        ensure!(hello["hevc"] == false && hello["size"] == 2);
        ensure!(hello["enhanced"] == true && hello["capture_issues"] == true);
        write(&mut replies, r#"{"mac":true,"screens":[[0,"screen"]]}"#).await?;
        write(&mut replies, r#"{"Clipboard":"中文"}"#).await?;
        host.send_datagram(vec![0, 0, 0, 1, 42].into())?;
        for _ in 0..2 {
            let (mut frames, mut ack) = host.open_bi().await?;
            write(&mut frames, &hello.to_string()).await?;
            frames.write_all(&video.stdout).await?;
            ensure!(ack.read_u8().await? == 1);
            ensure!(read(&mut input).await?["Button"][2]["x"] == 123);
            ensure!(read(&mut input).await? == "Release");
            frames.finish()?;
        }
        Ok::<_, anyhow::Error>(())
    };
    tokio::select! {
        res=control(&viewer,rx,json!({"size":2,"fps":30,"rate":3,"hevc":false}),&on_event)=>{res?;bail!("unexpected disconnect")},
        res=timeout(Duration::from_secs(5),serve)=>res??,
    }
    ensure!(seen.borrow().iter().any(|m| m.contains("screen")));
    ensure!(seen.borrow().iter().any(|m| m.contains("中文")));
    ensure!(seen.borrow().iter().any(|m| m == "audio"));
    ensure!(*generation.borrow() == "2");
    Ok(())
}

#[tokio::test]
async fn benchmark_loopback() -> Result<()> {
    let (_server, _client, host, viewer) = pair().await?;
    let serve = async {
        let data = host.accept_uni().await?.read_to_end(4194304).await?;
        ensure!(data.len() == 4194304 && data.iter().all(|&b| b == 0x5a));
        let mut tx = host.open_uni().await?;
        tx.write_all(blake3::hash(&data).as_bytes()).await?;
        tx.finish()?;
        Ok::<_, anyhow::Error>(())
    };
    let event = |s: &str, _: &[u8]| {
        ensure!(s.starts_with("speed ") && s.contains("Mbps"));
        Ok(())
    };
    timeout(Duration::from_secs(10), async {
        tokio::try_join!(serve, client::benchmark(&viewer, &event))
    })
    .await??;
    Ok(())
}

#[tokio::test]
async fn file_loopback() -> Result<()> {
    let (_server, _client, host, viewer) = pair().await?;
    let path = std::env::temp_dir().join(format!("gdesk-test-{}", token()));
    std::fs::File::create_new(&path)?;
    let data = vec![0x6a; 150001];
    let serve = async {
        let (mut tx, mut rx) = host.accept_bi().await?;
        ensure!(read(&mut rx).await? == "FileRoot");
        write(&mut tx, r#""/""#).await?;
        let (mut tx, mut rx) = host.accept_bi().await?;
        ensure!(read(&mut rx).await? == json!({"List":"/"}));
        write(&mut tx, r#"[["中文",false,150001]]"#).await?;
        let (mut tx, mut rx) = host.accept_bi().await?;
        ensure!(read(&mut rx).await? == json!({"Get":["/中文",""]}));
        write(&mut tx, "150001").await?;
        ensure!(read(&mut rx).await? == json!([0, blake3::hash(b"").to_hex().to_string()]));
        tx.write_all(&data).await?;
        tx.write_all(blake3::hash(&data).as_bytes()).await?;
        ensure!(read(&mut rx).await? == true);
        let (mut tx, mut rx) = host.accept_bi().await?;
        ensure!(read(&mut rx).await? == json!({"Put":["","/new"]}));
        ensure!(read(&mut rx).await? == 150001);
        write(
            &mut tx,
            &json!([123, blake3::hash(&data[..123]).to_hex().to_string()]).to_string(),
        )
        .await?;
        let mut rest = vec![0; data.len() - 123];
        rx.read_exact(&mut rest).await?;
        ensure!(rest == data[123..]);
        let mut hash = [0; 32];
        rx.read_exact(&mut hash).await?;
        ensure!(&hash == blake3::hash(&data).as_bytes());
        write(&mut tx, "true").await?;
        Ok::<_, anyhow::Error>(())
    };
    let (tx, rx) = mpsc::channel(2);
    tx.try_send(json!(["Get", "/中文", path]).to_string())?;
    tx.try_send(json!(["Put", "/new", path]).to_string())?;
    drop(tx);
    let seen = RefCell::new(Vec::new());
    let event = |s: &str, _: &[u8]| {
        ensure!(!s.starts_with("fileError"), "{s}");
        seen.borrow_mut().push(s.to_owned());
        Ok(())
    };
    let res = timeout(Duration::from_secs(5), async {
        tokio::try_join!(serve, client::files(&viewer, rx, &event))
    })
    .await;
    let saved = std::fs::read(&path)?;
    std::fs::remove_file(path)?;
    res??;
    ensure!(saved == data && seen.borrow().iter().any(|v| v == "uploaded"));
    Ok(())
}

#[tokio::test]
async fn terminal_loopback() -> Result<()> {
    let (_server, _client, host, viewer) = pair().await?;
    let (tx, rx) = mpsc::channel(2);
    let serve = async {
        let (mut output, mut input) = host.accept_bi().await?;
        ensure!(input.read_u8().await? == b'P');
        output.write_all("\x1b[32m中文\x1b[0m".as_bytes()).await?;
        let mut data = [0; 3];
        input.read_exact(&mut data).await?;
        ensure!(&data == b"ok\r");
        Ok::<_, anyhow::Error>(())
    };
    let event = |s: &str, _: &[u8]| {
        ensure!(s == "terminal 中文");
        tx.try_send("ok\r".to_string())?;
        Ok(())
    };
    tokio::select! {
        res=client::terminal(&viewer,rx,&event)=>res?,
        res=timeout(Duration::from_secs(5),serve)=>res??,
    }
    Ok(())
}

#[tokio::test]
async fn clipboard_fetch_and_send_share_a_low_priority_stream() -> Result<()> {
    let (_server, _client, host, viewer) = pair().await?;
    let (tx, rx) = mpsc::channel(2);
    tx.try_send((4, vec![32]))?;
    tx.try_send((10, vec![1, 2]))?;
    drop(tx);
    let serve = async {
        let (mut reply, mut request) = host.accept_bi().await?;
        let mut hello = [0; 4];
        request.read_exact(&mut hello).await?;
        ensure!(&hello == b"CLP1");
        reply.write_all(&hello).await?;
        for (kind, expected, response) in [(4, vec![32], 40), (10, vec![1, 2], 6)] {
            ensure!(request.read_u8().await? == kind);
            ensure!(request.read_u32().await? as usize == expected.len());
            let mut buffer = vec![0; expected.len()];
            request.read_exact(&mut buffer).await?;
            ensure!(buffer == expected);
            reply.write_all(&[response, 0, 0, 0, 1, 7]).await?;
        }
        Ok::<_, anyhow::Error>(())
    };
    let seen = RefCell::new(Vec::new());
    let event = |s: &str, data: &[u8]| {
        ensure!(data == [7]);
        seen.borrow_mut().push(s.to_owned());
        Ok(())
    };
    timeout(Duration::from_secs(5), async {
        tokio::try_join!(serve, clipboard::run(&viewer, rx, &event))
    })
    .await??;
    assert_eq!(seen.into_inner(), ["media 40", "media 6"]);
    Ok(())
}

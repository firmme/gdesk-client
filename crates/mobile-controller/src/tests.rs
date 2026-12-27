use super::*;
use rustls::pki_types::PrivatePkcs8KeyDer;

pub(super) async fn pair() -> Result<(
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
    let (credits, decoded) = mpsc::channel(16);
    let (cancel, _) = tokio::sync::watch::channel(0);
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
            let id = generation.borrow().parse::<u64>()?;
            credits.try_send(id - 1)?;
            credits.try_send(id)?;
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
        ensure!(hello["privacy_screen"] == true && hello["lock_on_disconnect_ack"] == true);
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
        res=control_with_cancel(&viewer,rx,decoded,json!({"size":2,"fps":30,"rate":3,"hevc":false}),&on_event,true,cancel)=>{res?;bail!("unexpected disconnect")},
        res=timeout(Duration::from_secs(5),serve)=>res??,
    }
    ensure!(seen.borrow().iter().any(|m| m.contains("screen")));
    ensure!(seen.borrow().iter().any(|m| m.contains("中文")));
    ensure!(seen.borrow().iter().any(|m| m == "audio"));
    ensure!(*generation.borrow() == "2");
    Ok(())
}

#[tokio::test]
async fn clipboard_bulk_starts_only_on_request_and_does_not_block_control() -> Result<()> {
    let (_server, _client, host, viewer) = pair().await?;
    let (jobs, rx) = mpsc::channel(1);
    let (cancel, stop_bulk) = tokio::sync::watch::channel(0);
    let received = RefCell::new(Vec::new());
    let event = |name: &str, bytes: &[u8]| {
        received.borrow_mut().push((name.to_owned(), bytes.to_vec()));
        Ok(())
    };
    let serve = async {
        let (mut input, mut key) = viewer.open_bi().await?;
        input.write_u8(5).await?;
        let (mut control, mut input_read) = host.accept_bi().await?;
        ensure!(input_read.read_u8().await? == 5);
        ensure!(timeout(Duration::from_millis(100), host.accept_bi()).await.is_err());
        let root = std::env::temp_dir().join(format!("gdesk-clip-{}", token()));
        jobs.send((0, clipboard_bulk::Job::Fetch(root.clone()))).await?;
        let (mut greeting, mut flags) = host.accept_bi().await?;
        let mut magic = [0; 4];
        flags.read_exact(&mut magic).await?;
        ensure!(&magic == b"CLP1");
        greeting.write_all(b"CLP1").await?;
        let mut opt_in = [0;6];
        flags.read_exact(&mut opt_in).await?;
        ensure!(opt_in == [0,0,0,0,1,32]);
        let (mut result, mut fetch) = host.accept_bi().await?;
        ensure!(fetch.read_u8().await? == 2);
        result.write_u8(1).await?;
        result.write_u8(2).await?;
        result.write_u32(15).await?;
        result.write_all(b"partial").await?;
        control.write_u8(9).await?;
        ensure!(timeout(Duration::from_millis(500),key.read_u8()).await?? == 9);
        cancel.send_replace(1);
        ensure!(timeout(Duration::from_secs(1),result.stopped()).await?.is_ok());
        jobs.send((1, clipboard_bulk::Job::Fetch(root))).await?;
        let (mut result, mut fetch) = host.accept_bi().await?;
        ensure!(fetch.read_u8().await? == 2);
        result.write_u8(1).await?;
        result.write_u8(1).await?;
        result.write_u32(2).await?;
        result.write_all(b"ok").await?;
        result.finish()?;
        let _ = result.stopped().await;
        drop(jobs);
        Ok::<_,anyhow::Error>(())
    };
    timeout(Duration::from_secs(5), async {
        tokio::join!(serve,clipboard_bulk::run(&viewer,rx,stop_bulk,&event)).0
    }).await??;
    let received=received.borrow();
    ensure!(received.iter().any(|(name, bytes)| name == "media 9" && bytes == b"ok"));
    ensure!(!received.iter().any(|(name, _)| name == "media 10"));
    Ok(())
}

#[tokio::test]
async fn clipboard_paste_waits_for_positive_host_ack() -> Result<()> {
    // Inspect real framed clipboard jobs, not status strings. Only a positive host
    // acknowledgement may instruct the UI to replay its pending paste shortcut.
    for ack in [0, 2] {
        let (_server,_client,host,viewer)=pair().await?;
        let (jobs,rx)=mpsc::channel(1);
        let (_cancel,stop)=tokio::sync::watch::channel(0);
        let written=std::cell::Cell::new(0);
        let event=|name:&str,_bytes:&[u8]| {
            if name=="clip-written" { written.set(written.get()+1); }
            Ok(())
        };
        let serve=async {
            jobs.send((0,clipboard_bulk::Job::Inline(1,"粘贴".as_bytes().to_vec()))).await?;
            let (mut hello,mut flags)=host.accept_bi().await?;
            let mut magic=[0;4]; flags.read_exact(&mut magic).await?;
            ensure!(&magic==b"CLP1"); hello.write_all(b"CLP1").await?;
            let mut subscription=[0;6]; flags.read_exact(&mut subscription).await?;
            let (mut result,mut input)=host.accept_bi().await?;
            ensure!(input.read_u8().await?==1);
            result.write_u8(1).await?;
            ensure!(input.read_u8().await?==1 && input.read_u32().await?==6);
            ensure!(input.read_to_end(6).await?=="粘贴".as_bytes());
            ensure!(written.get()==0);
            result.write_u8(ack).await?; result.finish()?; let _=result.stopped().await;
            drop(jobs);
            Ok::<_,anyhow::Error>(())
        };
        timeout(Duration::from_secs(5),async {
            tokio::join!(serve,clipboard_bulk::run(&viewer,rx,stop,&event)).0
        }).await??;
        ensure!(written.get()==i32::from(ack==2));
    }
    Ok(())
}

#[tokio::test]
async fn assistance_negotiates_clipboard_without_owner_features() -> Result<()> {
    let (_server, _client, host, viewer) = pair().await?;
    let (action, rx) = mpsc::channel(8);
    let serve = async {
        let (mut reply, mut input)=host.accept_bi().await?;
        let hello=read(&mut input).await?;
        ensure!(hello["clipboard_bulk"] == true && hello["single_app"].is_null());
        for key in ["privacy_screen", "lock_on_disconnect_ack", "app_handoff"] {
            ensure!(hello[key]==false);
        }
        write(&mut reply,r#"{"screens":[[0,"screen"]],"mac":true,"clipboard_bulk":true,"hot_switch":true}"#).await?;
        for s in [r#"{"PrivacyScreen":true}"#, r#"{"LockOnDisconnect":true}"#,
            r#"{"ParkForApp":{"privacy":true,"lock_after":true}}"#, "list-windows 1", "switch-window {}",
            r#"{"AppText":"中文"}"#, r#"{"Scroll":[10,0,{}]}"#] {
            action.send(s.into()).await?;
        }
        ensure!(read(&mut input).await?["AppText"]=="中文");
        ensure!(read(&mut input).await?["Scroll"][0]==10);

        Ok::<_,anyhow::Error>(())
    };
    tokio::select! {
        result=timeout(Duration::from_secs(2),serve)=>result??,
        _=control(&viewer,rx,json!({}),&|_,_| Ok(()),false)=>bail!("control stopped before hello"),
    }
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

#[tokio::test]
async fn terminal_v2_handshake_resize_ctrl_c_chinese_ansi_and_close() -> Result<()> {
    let (_server, _client, host, viewer) = pair().await?;
    let (tx, rx) = mpsc::channel(16);

    let serve = async {
        // 1. Control handshake stream
        let (mut cs, mut cb) = host.accept_bi().await?;
        ensure!(cb.read_u8().await? == b'V');
        let hello = read(&mut cb).await?;
        ensure!(hello["Hello"]["version"] == 2);
        write(
            &mut cs,
            &json!({
                "Welcome": {
                    "version": 2,
                    "platform": "macos",
                    "default_shell": "zsh",
                    "shells": [
                        {"id": "zsh", "label": "Zsh (/bin/zsh)"},
                        {"id": "bash", "label": "Bash (/bin/bash)"}
                    ]
                }
            })
            .to_string(),
        )
        .await?;
        cs.finish()?;

        // 2. Tab 1 bi-stream
        let (mut ts, mut tb) = host.accept_bi().await?;
        ensure!(tb.read_u8().await? == b'T');
        let open_req = read(&mut tb).await?;
        ensure!(open_req["shell_id"] == "zsh");
        write(&mut ts, &json!({"Started": {"shell_label": "Zsh (/bin/zsh)"}}).to_string()).await?;

        // Emit ANSI green Chinese text
        let msg = "\x1b[32m安卓终端OK\x1b[0m\r\n".as_bytes();
        let mut hdr = [0u8; 5];
        hdr[0] = 1; // FRAME_DATA
        hdr[1..5].copy_from_slice(&(msg.len() as u32).to_be_bytes());
        ts.write_all(&hdr).await?;
        ts.write_all(msg).await?;

        // Expect Resize(40, 100), then Ctrl+C (0x03), then Close
        let mut got_resize = false;
        let mut got_ctrl_c = false;
        let mut got_close = false;
        for _ in 0..8 {
            let mut h = [0u8; 5];
            tb.read_exact(&mut h).await?;
            let len = u32::from_be_bytes([h[1], h[2], h[3], h[4]]) as usize;
            let mut payload = vec![0u8; len];
            if len > 0 {
                tb.read_exact(&mut payload).await?;
            }
            match h[0] {
                2 => {
                    let r = u16::from_be_bytes([payload[0], payload[1]]);
                    let c = u16::from_be_bytes([payload[2], payload[3]]);
                    ensure!(r == 40 && c == 100);
                    got_resize = true;
                }
                1 => {
                    if payload == [0x03] {
                        got_ctrl_c = true;
                    }
                }
                3 => {
                    got_close = true;
                    break;
                }
                _ => {}
            }
        }
        ensure!(got_resize && got_ctrl_c && got_close);
        Ok::<_, anyhow::Error>(())
    };

    let tab_id_cell = Cell::new(0u64);
    let saw_ready = Cell::new(false);
    let saw_screen = Cell::new(false);
    let sent_cmds = Cell::new(false);

    let event = |s: &str, data: &[u8]| -> Result<()> {
        if s.starts_with("termReady ") {
            saw_ready.set(true);
        } else if let Some(rest) = s.strip_prefix("termTab ") {
            let v: Value = serde_json::from_str(rest)?;
            if v["status"] == "running" {
                tab_id_cell.set(v["id"].as_u64().unwrap_or(0));
            }
        } else if s.starts_with("termScreen ") && !data.is_empty() {
            // Wide CJK cells are emitted as individual column-aligned spans.
            let has_all = ["安", "卓", "终", "端", "OK"]
                .iter()
                .all(|needle| data.windows(needle.len()).any(|w| w == needle.as_bytes()));
            if has_all {
                saw_screen.set(true);
                let tid = tab_id_cell.get();
                if tid > 0 && !sent_cmds.get() {
                    sent_cmds.set(true);
                    tx.try_send(json!({"op":"resize","tab_id":tid,"rows":40,"cols":100}).to_string())?;
                    tx.try_send(json!({"op":"input","tab_id":tid,"hex":"03"}).to_string())?;
                    tx.try_send(json!({"op":"close","tab_id":tid}).to_string())?;
                }
            }
        }
        Ok(())
    };

    tokio::select! {
        res = terminal::run(&viewer, rx, &event) => { res?; },
        res = timeout(Duration::from_secs(6), serve) => res??,
    }
    ensure!(saw_ready.get() && saw_screen.get());
    Ok(())
}

#[tokio::test]
async fn terminal_v2_incompatible_legacy_host_reports_error() -> Result<()> {
    let (_server, _client, host, viewer) = pair().await?;
    let (_tx, rx) = mpsc::channel(2);
    let legacy = async {
        let (mut s, mut b) = host.accept_bi().await?;
        let _ = b.read_u8().await?;
        s.write_all(b"Microsoft Windows [Version 10]\r\n").await?;
        s.finish()?;
        Ok::<_, anyhow::Error>(())
    };
    let saw_incompat = Cell::new(false);
    let event = |s: &str, _: &[u8]| -> Result<()> {
        if s.starts_with("termIncompatible ") {
            saw_incompat.set(true);
        }
        Ok(())
    };
    timeout(Duration::from_secs(5), async {
        tokio::try_join!(legacy, terminal::run(&viewer, rx, &event))
    })
    .await??;
    ensure!(saw_incompat.get());
    Ok(())
}

#[tokio::test]
async fn files_v2_paging_streaming_upload_conflict_and_verified_resume() -> Result<()> {
    let (_server, _client, host, viewer) = pair().await?;
    let dir = std::env::temp_dir().join(format!("gdesk-android-f2-{}", protocol::token()));
    std::fs::create_dir_all(&dir)?;
    let local_file = dir.join("中文报告.bin");
    let data = vec![0x33u8; 300_000];
    std::fs::write(&local_file, &data)?;

    let (tx, rx) = mpsc::channel(16);

    let serve = async {
        // 1. Handshake
        let (mut s, mut b) = host.accept_bi().await?;
        let req = read(&mut b).await?;
        ensure!(req["FileV2"]["Handshake"]["version"] == 2);
        write(
            &mut s,
            &json!({"Ok": {"version": 2, "platform": "macos", "home": "/Users/test", "roots": ["/"]}}).to_string(),
        )
        .await?;
        s.finish()?;

        // 2. Initial ListPage
        let (mut s, mut b) = host.accept_bi().await?;
        let req = read(&mut b).await?;
        ensure!(req["FileV2"]["ListPage"]["dir"] == "/Users/test");
        write(
            &mut s,
            &json!({"Ok": {
                "dir": "/Users/test",
                "total": 2,
                "offset": 0,
                "has_more": false,
                "entries": [
                    {"name": "目录1", "is_dir": true, "is_symlink": false, "size": null, "modified": 1700000000, "created": null},
                    {"name": "文档2.pdf", "is_dir": false, "is_symlink": false, "size": 2048, "modified": 1760000000, "created": null}
                ]
            }})
            .to_string(),
        )
        .await?;
        s.finish()?;

        // 3. First PutFile -> reply Conflict!
        let (mut s, mut b) = host.accept_bi().await?;
        let req = read(&mut b).await?;
        ensure!(req["FileV2"]["PutFile"]["conflict"] == "Ask");
        write(
            &mut s,
            &json!({"Conflict": {"existing_size": 100, "existing_modified": 1700000000, "suggested_name": "中文报告 (1).bin"}}).to_string(),
        )
        .await?;
        s.finish()?;

        // 4. Second PutFile after SaveAs resolution -> simulate verified resume from offset 100_000!
        let (mut s, mut b) = host.accept_bi().await?;
        let req = read(&mut b).await?;
        ensure!(req["FileV2"]["PutFile"]["conflict"] == "SaveAs");
        let prefix_hash = blake3::hash(&data[..100_000]).to_hex().to_string();
        write(
            &mut s,
            &json!({"Ready": {
                "final_path": "/Users/test/中文报告 (1).bin",
                "resume_offset": 100_000,
                "resume_hash": prefix_hash,
                "restarted_note": null
            }})
            .to_string(),
        )
        .await?;
        let dec = read(&mut b).await?;
        ensure!(dec["Resume"]["offset"] == 100_000);
        let mut tail = vec![0u8; 200_000];
        b.read_exact(&mut tail).await?;
        ensure!(tail == data[100_000..]);
        let mut hash = [0u8; 32];
        b.read_exact(&mut hash).await?;
        ensure!(&hash == blake3::hash(&data).as_bytes());
        write(&mut s, &json!({"Ok": "/Users/test/中文报告 (1).bin"}).to_string()).await?;
        s.finish()?;
        Ok::<_, anyhow::Error>(())
    };

    let uploaded = Cell::new(false);
    let resolved = Cell::new(false);
    let completed = Cell::new(false);
    let local_str = local_file.to_string_lossy().into_owned();

    let event = |s: &str, _: &[u8]| -> Result<()> {
        if s.starts_with("filePage ") && !uploaded.get() {
            uploaded.set(true);
            tx.try_send(
                json!({
                    "op": "upload",
                    "mkdirs": [],
                    "conflict": "Ask",
                    "items": [{"local": local_str, "remote": "/Users/test/中文报告.bin", "name": "中文报告.bin"}]
                })
                .to_string(),
            )?;
        } else if let Some(rest) = s.strip_prefix("fileTransfers ") {
            let list: Value = serde_json::from_str(rest)?;
            if let Some(arr) = list.as_array() {
                for item in arr {
                    if item["status"] == "conflict" && !resolved.get() {
                        resolved.set(true);
                        let id = item["id"].as_u64().unwrap();
                        tx.try_send(
                            json!({"op":"conflict","job_id":id,"decision":"SaveAs","save_as":"中文报告 (1).bin","apply_all":false})
                                .to_string(),
                        )?;
                    } else if item["status"] == "completed" {
                        ensure!(item["note"].as_str().unwrap_or("").contains("续传"));
                        completed.set(true);
                    }
                }
            }
        }
        Ok(())
    };

    tokio::select! {
        res = files::run(&viewer, rx, &event) => { res?; },
        res = timeout(Duration::from_secs(6), serve) => res??,
    }
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn files_v2_incompatible_legacy_host_reports_error() -> Result<()> {
    let (_server, _client, host, viewer) = pair().await?;
    let (_tx, rx) = mpsc::channel(2);
    let legacy = async {
        let (mut s, mut b) = host.accept_bi().await?;
        let _ = read(&mut b).await;
        let _ = s.reset(1u32.into());
        Ok::<_, anyhow::Error>(())
    };
    let saw_incompat = Cell::new(false);
    let event = |s: &str, _: &[u8]| -> Result<()> {
        if s.starts_with("fileIncompatible ") {
            saw_incompat.set(true);
        }
        Ok(())
    };
    timeout(Duration::from_secs(5), async {
        tokio::try_join!(legacy, files::run(&viewer, rx, &event))
    })
    .await??;
    ensure!(saw_incompat.get());
    Ok(())
}

#[tokio::test]
async fn port_forward_v2_http_conflict_refused_and_disconnect_release() -> Result<()> {
    let (_server, _client, host, viewer) = pair().await?;
    let (tx, rx) = mpsc::channel(16);

    // Real HTTP test server on host side
    let http_l = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let http_port = http_l.local_addr()?.port();
    let http_srv = tokio::spawn(async move {
        if let Ok((mut s, _)) = http_l.accept().await {
            let mut req = [0u8; 512];
            let _ = s.read(&mut req).await;
            let _ = s
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 14\r\nConnection: close\r\n\r\nAndroid TCP OK")
                .await;
            let _ = s.shutdown().await;
        }
    });

    // Occupied local port to test LocalPortInUse
    let occupied = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let occupied_port = occupied.local_addr()?.port();

    let serve = async {
        // Control bi-stream
        let (mut cs, mut cb) = host.accept_bi().await?;
        let mut magic = [0u8; 4];
        cb.read_exact(&mut magic).await?;
        ensure!(&magic == b"PFV2");
        let hello = read(&mut cb).await?;
        ensure!(hello["Hello"]["version"] == 2);
        write(
            &mut cs,
            &json!({"Welcome": {"version": 2, "platform": "windows", "policy_summary": "仅允许回环"}}).to_string(),
        )
        .await?;

        // Authorize HTTP rule
        let auth = read(&mut cb).await?;
        let rid = auth["AuthorizeRule"]["rule_id"].as_str().unwrap().to_owned();
        write(&mut cs, &json!({"Authorized": {"rule_id": rid}}).to_string()).await?;

        // Handle 1 forwarded HTTP connection
        let (mut ds, mut db) = host.accept_bi().await?;
        let mut dmagic = [0u8; 4];
        db.read_exact(&mut dmagic).await?;
        ensure!(&dmagic == b"PFD2");
        let _dreq = read(&mut db).await?;
        let stream = tokio::net::TcpStream::connect(("127.0.0.1", http_port)).await?;
        write(&mut ds, &json!("Connected").to_string()).await?;
        let (mut r_tcp, mut w_tcp) = stream.into_split();
        let _ = tokio::try_join!(
            async { tokio::io::copy(&mut db, &mut w_tcp).await?; w_tcp.shutdown().await?; Ok::<_, anyhow::Error>(()) },
            async { tokio::io::copy(&mut r_tcp, &mut ds).await?; ds.finish()?; Ok(()) }
        );

        // Close connection after test completes
        tokio::time::sleep(Duration::from_millis(120)).await;
        host.close(0u32.into(), b"stop");
        Ok::<_, anyhow::Error>(())
    };

    let started = Cell::new(false);
    let tested_http = Cell::new(false);
    let saw_conflict = Cell::new(false);
    let eff_port_cell = Cell::new(0u16);
    let http_result: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let http_res_clone = http_result.clone();

    let event = |s: &str, _: &[u8]| -> Result<()> {
        if s.starts_with("portReady ") && !started.get() {
            started.set(true);
            // Trigger occupied-port conflict first, then valid HTTP rule
            tx.try_send(
                json!({"op":"start","rule_id":"c1","name":"冲突","local_port":occupied_port,"remote_host":"127.0.0.1","remote_port":http_port})
                    .to_string(),
            )?;
            tx.try_send(
                json!({"op":"start","rule_id":"h1","name":"HTTP","local_port":0,"remote_host":"127.0.0.1","remote_port":http_port})
                    .to_string(),
            )?;
        } else if let Some(rest) = s.strip_prefix("portState ") {
            let list: Value = serde_json::from_str(rest)?;
            if let Some(arr) = list.as_array() {
                for item in arr {
                    if item["id"] == "c1" && item["error_kind"] == "local_port_in_use" {
                        saw_conflict.set(true);
                    }
                    if item["id"] == "h1" && item["status"] == "running" && !tested_http.get() {
                        tested_http.set(true);
                        let p = item["effective_port"].as_u64().unwrap() as u16;
                        eff_port_cell.set(p);
                        let out = http_res_clone.clone();
                        tokio::spawn(async move {
                            if let Ok(mut sock) = tokio::net::TcpStream::connect(("127.0.0.1", p)).await {
                                let _ = sock.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n").await;
                                let mut buf = Vec::new();
                                let _ = sock.read_to_end(&mut buf).await;
                                *out.lock().unwrap() = Some(String::from_utf8_lossy(&buf).into_owned());
                            }
                        });
                    }
                }
            }
        }
        Ok(())
    };

    let _ = timeout(Duration::from_secs(6), async {
        tokio::join!(serve, port_forward::run(&viewer, rx, &event))
    })
    .await?;

    ensure!(saw_conflict.get(), "expected local_port_in_use");
    let body = http_result.lock().unwrap().clone().unwrap_or_default();
    ensure!(body.contains("Android TCP OK"), "unexpected body: {body}");
    let ep = eff_port_cell.get();
    ensure!(ep > 0);
    // Local port MUST be released immediately after disconnect!
    let rebind = tokio::net::TcpListener::bind(("127.0.0.1", ep)).await;
    ensure!(rebind.is_ok(), "local port {ep} was not released!");
    drop(rebind);
    drop(occupied);
    http_srv.abort();
    Ok(())
}

#[tokio::test]
async fn single_app_chooses_offered_window_before_video() -> Result<()> {
    use protocol::app_window::{Hello, Ready, Selection, VERSION};
    let (_server, _client, host, viewer) = pair().await?;
    let (action, mut actions) = mpsc::channel(2);
    let ready = Cell::new(false);
    let event = |name: &str, _: &[u8]| -> Result<()> {
        if let Some(list) = name.strip_prefix("app-windows ") {
            let windows: Vec<protocol::app_window::AppWindow> = serde_json::from_str(list)?;
            ensure!(windows.len() == 1 && windows[0].title == "Report");
            action.try_send("app-select {\"id\":123,\"pid\":7}".into())?;
        }
        if let Some(payload) = name.strip_prefix("app-ready ") {
            let r: Ready = serde_json::from_str(payload)?;
            ensure!(!r.interactive && r.title == "Report");
            ready.set(true);
        }
        Ok(())
    };
    let client = async {
        let (mut tx, mut rx) = viewer.open_bi().await?;
        let (source_size, interactive, text_input, focus_recovery, _, _, _, _, _) =
            negotiate_app(&viewer, &mut tx, &mut rx, &mut actions, json!({"size":2}), &event, true).await?;
        ensure!(!interactive && !text_input && !focus_recovery && ready.get());
        ensure!(source_size == Some([600, 900]));
        Ok::<_, anyhow::Error>(())
    };
    let server = async {
        let (mut tx, mut rx) = host.accept_bi().await?;
        let hello: Hello<Value> = serde_json::from_value(read(&mut rx).await?)?;
        ensure!(hello.supported() && hello.focus_recovery && hello.keyboard_hints && hello.settings["size"] == 2);
        write(
            &mut tx,
            &json!({
                "single_app": VERSION,
                "windows":[{"id":123,"pid":7,"title":"Report","width":600,"height":900}]
            })
            .to_string(),
        )
        .await?;
        ensure!(
            serde_json::from_value::<Selection>(read(&mut rx).await?)?
                == (Selection { id: 123, pid: 7 })
        );
        write(
            &mut tx,
            &serde_json::to_string(&Ready {
                hot_switch: false, catalog_switch: false, single_app: VERSION,
                title: "Report".into(),
                interactive: false,
                text_input: false,
                focus_recovery: false,
                viewport_updates: false, live_mode: false, audio_playback: false, virtual_display: false,
            })?,
        )
        .await?;
        tx.finish()?;
        Ok::<_, anyhow::Error>(())
    };
    timeout(Duration::from_secs(5), async {
        tokio::try_join!(client, server)
    })
    .await??;
    Ok(())
}

#[tokio::test]
async fn unlock_reuses_connection_and_resumes_only_the_requested_app() -> Result<()> {
    let (_server, _client, host, viewer) = pair().await?;
    let (tx, actions) = mpsc::channel(16);
    let app = "c".repeat(64);
    let viewport = json!({"width":360,"height":740,"width_px":1080,"height_px":2220,"density_dpi":480});
    let events = RefCell::new(Vec::new());
    let on_event = |name: &str, _: &[u8]| -> Result<()> {
        events.borrow_mut().push(name.to_owned());
        if name == "app-wait-unlock" { tx.try_send("app-unlock".into())?; }
        if name.contains(r#""DesktopState":"ready""#) { tx.try_send("app-continue".into())?; }
        if name.starts_with("app-ready ") {
            tx.try_send(r#"app-viewport {"width":740,"height":360,"width_px":2220,"height_px":1080,"density_dpi":0}"#.into())?;
            tx.try_send(r#"app-viewport {"width":740,"height":360,"width_px":2220,"height_px":1080,"density_dpi":480}"#.into())?;
        }
        Ok(())
    };
    let client = control(&viewer, actions, json!({
        "size":2,"single_app":true,"app_launch":app,"viewport":viewport
    }), &on_event, true);
    let serve = async {
        let (mut tx, mut rx) = host.accept_bi().await?;
        let first = read(&mut rx).await?;
        ensure!(first["wait_for_unlock"] == true && first["catalog"]["id"] == app);
        write(&mut tx, r#"{"awaiting_unlock":true}"#).await?;
        ensure!(read(&mut rx).await? == "remote_desktop");
        let (mut tx, mut rx) = host.accept_bi().await?;
        let desktop = read(&mut rx).await?;
        ensure!(desktop["desktop_state"] == true && desktop["app_handoff"] == true);
        ensure!(desktop["clipboard_bulk"] == false && desktop.get("app_launch").is_none());
        write(&mut tx, r#"{"mac":true,"app_handoff":true,"screens":[[0,"Mac"]]}"#).await?;
        write(&mut tx, r#"{"DesktopState":"locked"}"#).await?;
        write(&mut tx, r#"{"DesktopState":"ready"}"#).await?;
        ensure!(read(&mut rx).await? == "Release");
        ensure!(read(&mut rx).await?["ParkForApp"]["lock_after"] == false);
        write(&mut tx, r#"{"AppParked":true}"#).await?;
        let (mut tx, mut rx) = host.accept_bi().await?;
        let next = read(&mut rx).await?;
        ensure!(next["catalog"] == first["catalog"] && next["viewport"] == viewport);
        ensure!(next.get("wait_for_unlock").is_none() && next["choose_on_open"] == true);
        write(&mut tx, r#"{"single_app":1,"title":"Notes","interactive":true,"viewport_updates":true}"#).await?;
        ensure!(read(&mut rx).await? == json!({"AppViewport":{"width":740,"height":360,"width_px":2220,"height_px":1080,"density_dpi":480}}));
        ensure!(events.borrow().iter().filter(|e| e.as_str()=="app-parked").count()==1);
        Ok::<_,anyhow::Error>(())
    };
    tokio::select! {
        res=client=>{res?;bail!("unexpected disconnect")},
        res=timeout(Duration::from_secs(5),serve)=>res??,
    }
    Ok(())
}

#[tokio::test]
async fn hot_switch_keeps_android_on_one_connection_and_resumes_desktop() -> Result<()> {
    let (_server,_client,host,viewer) = pair().await?;
    let (tx,actions) = mpsc::channel(16);
    let seen = Cell::new(0);
    let on_event = |s: &str, _: &[u8]| -> Result<()> {
        if s.starts_with("screens ") && seen.get() == 0 {
            tx.try_send(r#"switch-window {"selection":{"id":55,"pid":7},"viewport":{"width":360,"height":720}}"#.into())?;
        } else if let Some(payload) = s.strip_prefix("app-ready ") {
            seen.set(seen.get()+1);
            if seen.get()==2 { ensure!(serde_json::from_str::<Value>(payload)?["epoch"]==2); }
            if seen.get()==1 { tx.try_send(r#"switch-window {"selection":{"id":66,"pid":8}}"#.into())?; }
        }
        Ok(())
    };
    let driver = async {
        let (mut tx,mut rx) = host.accept_bi().await?;
        ensure!(read(&mut rx).await?["app_handoff"]==true);
        write(&mut tx,r#"{"screens":[],"app_handoff":true,"hot_switch":true}"#).await?;
        ensure!(read(&mut rx).await?=="Release");
        ensure!(read(&mut rx).await?["ParkForApp"]["privacy"]==false);
        write(&mut tx,r#"{"AppParked":true}"#).await?;
        let (mut tx,mut rx) = host.accept_bi().await?;
        let hello = read(&mut rx).await?;
        ensure!(hello["selection"]["id"]==55 && hello["hot_switch"]==true && hello["viewport"]["height"]==720);
        let ready = json!({"single_app":1,"title":"Test","interactive":true,"focus_recovery":true,"hot_switch":true});
        write(&mut tx,&ready.to_string()).await?;
        ensure!(read(&mut rx).await?["SwitchWindow"]["id"]==66);
        write(&mut tx,&json!({"AppChanged":[ready,2]}).to_string()).await?;
        write(&mut tx,r#"{"AppEnded":true}"#).await?;
        let (_,mut rx) = host.accept_bi().await?;
        let back = read(&mut rx).await?;
        ensure!(back["enhanced"]==true && back.get("single_app").is_none() && back.get("selection").is_none());
        ensure!(seen.get()==2);
        Ok::<_,anyhow::Error>(())
    };
    tokio::select! {
        res=control(&viewer,actions,json!({"size":2}),&on_event,true)=>{res?;bail!("unexpected disconnect")},
        res=timeout(Duration::from_secs(5),driver)=>res?,
    }
}

#[tokio::test]
async fn cursor_shape_status_arrives_independently_of_video() -> Result<()> {
    for single_app in [false,true] {
        let (_server,_client,host,viewer)=pair().await?;
        let (_actions,rx)=mpsc::channel(4);
        let (observed,mut events)=mpsc::channel(4);
        let callback=|s:&str,_:&[u8]|->Result<()> {
            if let Some(raw)=s.strip_prefix("status ") {
                let v:Value=serde_json::from_str(raw)?;
                if let Some(shape)=v["Cursor"].as_str(){observed.try_send(shape.to_owned())?;}
            }
            Ok(())
        };
        let hello=if single_app {json!({"size":2,"single_app":true,"app_launch":"a".repeat(64),"cursor_updates":true,"independent_cursor":true})}
            else {json!({"size":2,"cursor_updates":true,"independent_cursor":true})};
        let driver=async {
            let (mut tx,mut input)=host.accept_bi().await?;
            let request=read(&mut input).await?;
            if single_app {
                ensure!(request["single_app"]==1);
                write(&mut tx,r#"{"single_app":1,"title":"TextEdit","interactive":true,"hot_switch":true}"#).await?;
            } else {write(&mut tx,r#"{"screens":[],"hot_switch":true}"#).await?;}
            // No video media stream is ever opened. Shapes must arrive over
            // the control stream independently of encoded frames.
            for shape in ["Text","PointingHand","ResizeHorizontal"] {
                write(&mut tx,&json!({"Cursor":shape}).to_string()).await?;
                ensure!(events.recv().await.as_deref()==Some(shape));
            }
            Ok::<_,anyhow::Error>(())
        };
        tokio::select!{
            res=control(&viewer,rx,hello,&callback,true)=>{res?;bail!("unexpected disconnect")},
            res=timeout(Duration::from_secs(5),driver)=>res??,
        }
    }
    Ok(())
}

#[tokio::test]
async fn catalog_picker_launches_and_hot_switches_app_in_one_connection() -> Result<()> {
    let (_server, _client, host, viewer) = pair().await?;
    let (actions_tx, actions) = mpsc::channel(16);
    let request = (1u64 << 63) | 5;
    let first = "a".repeat(64);
    let second = "b".repeat(64);
    let seen = Cell::new(0);
    let on_event = |s: &str, _: &[u8]| -> Result<()> {
        if s.starts_with("screens ") && seen.get() == 0 {
            actions_tx.try_send(format!("list-windows {request}"))?;
        } else if let Some(data) = s.strip_prefix(&format!("picker {request} ")) {
            let packet: Value = serde_json::from_str(data)?;
            ensure!(packet["Catalog"][0]["id"] == first);
            actions_tx.try_send(format!("switch-app {}", json!({"app_launch":first,"viewport":{"width":720,"height":1280}})))?;
        } else if let Some(data) = s.strip_prefix("app-ready ") {
            let ready: Value = serde_json::from_str(data)?;
            seen.set(seen.get()+1);
            if seen.get()==1 {
                ensure!(ready["catalog_switch"]==true);
                actions_tx.try_send(format!("switch-app {}", json!({"app_launch":second,"viewport":{"width":720,"height":1280}})))?;
            }else{
                ensure!(ready["title"]=="Second" && ready["epoch"]==2);
            }
        }
        Ok(())
    };
    let driver = async {
        let (mut tx, mut rx) = host.accept_bi().await?;
        read(&mut rx).await?;
        write(&mut tx, r#"{"screens":[],"hot_switch":true}"#).await?;
        let mut query=host.accept_uni().await?;
        ensure!(query.read_u64().await?==request);
        let mut catalog=host.open_uni().await?;
        catalog.write_u64(request).await?;
        write(&mut catalog,&json!({"Catalog":[{"id":first,"name":"First"}]}).to_string()).await?;
        catalog.finish()?;
        ensure!(read(&mut rx).await?=="Release");
        ensure!(read(&mut rx).await?["ParkForApp"].is_object());
        write(&mut tx,r#"{"AppParked":true}"#).await?;
        let (mut tx, mut rx)=host.accept_bi().await?;
        let hello=read(&mut rx).await?;
        ensure!(hello["catalog"]["id"]==first && hello["viewport"]["height"]==1280);
        let ready=json!({"single_app":1,"title":"First","interactive":true,"hot_switch":true,"catalog_switch":true});
        write(&mut tx,&ready.to_string()).await?;
        let change=read(&mut rx).await?;
        ensure!(change["SwitchApp"]["id"]==second && change["SwitchApp"]["viewport"]["width"]==720);
        let next=json!({"single_app":1,"title":"Second","interactive":true,"hot_switch":true,"catalog_switch":true});
        write(&mut tx,&json!({"AppChanged":[next,2]}).to_string()).await?;
        write(&mut tx,r#"{"AppEnded":true}"#).await?;
        let (_,mut rx)=host.accept_bi().await?;
        ensure!(read(&mut rx).await?.get("single_app").is_none() && seen.get()==2);
        Ok::<_,anyhow::Error>(())
    };
    tokio::select! {
        res=control(&viewer,actions,json!({"size":2}),&on_event,true)=>{res?;bail!("unexpected disconnect")},
        res=timeout(Duration::from_secs(5),driver)=>res?,
    }
}

#[tokio::test]
async fn closed_app_ends_session_even_without_a_video_stream() -> Result<()> {
    let (_server, _client, host, viewer) = pair().await?;
    let (_tx, actions) = mpsc::channel(16);
    let app = "c".repeat(64);
    let event = |_: &str, _: &[u8]| Ok(());
    let client = async {
        let result = control(&viewer, actions, json!({"size":2,"single_app":true,"app_launch":app}),
            &event, true).await;
        ensure!(format!("{:#}", result.unwrap_err()) == "所选应用窗口已关闭");
        Ok::<_, anyhow::Error>(())
    };
    let serve = async {
        let (mut tx, mut rx) = host.accept_bi().await?;
        ensure!(read(&mut rx).await?["catalog"]["id"] == app);
        write(&mut tx, r#"{"single_app":1,"title":"Notes","interactive":true}"#).await?;
        write(&mut tx, r#"{"AppEnded":true}"#).await?;
        tx.finish()?;
        Ok::<_, anyhow::Error>(())
    };
    timeout(Duration::from_secs(5), async { tokio::try_join!(client, serve) }).await??;
    Ok(())
}

#[tokio::test]
async fn single_app_rejects_old_desktop_without_rendering_or_fallback() -> Result<()> {
    let (_server, _client, host, viewer) = pair().await?;
    let (_action, actions) = mpsc::channel(2);
    let event = |_name: &str, _: &[u8]| -> Result<()> { bail!("unexpected viewer event") };
    let client = control(
        &viewer,
        actions,
        json!({"size":2,"single_app":true}),
        &event,
        true,
    );
    let server = async {
        let (mut tx, mut rx) = host.accept_bi().await?;
        ensure!(read(&mut rx).await?["size"] == "single-app");
        write(&mut tx, r#"{"screens":[[0,"full desktop"]],"mac":false}"#).await?;
        tx.finish()?;
        Ok::<_, anyhow::Error>(())
    };
    let (result, host_result) = timeout(Duration::from_secs(5), async {
        tokio::join!(client, server)
    })
    .await?;
    host_result?;
    let error = result.unwrap_err().to_string();
    ensure!(error.contains("远端未能打开远程应用"), "{error}");
    Ok(())
}

#[test]
fn held_keys_reject_stale_events_modifiers_and_shortcuts() {
    assert_eq!(repeat_code("1000 8 3", 1000), Some((8, 3)));
    assert_eq!(repeat_code("1000 32 0", 1180), Some((32, 0)));
    assert_eq!(repeat_code("1000 39 4", 1090), Some((39, 4)));
    assert_eq!(repeat_code("1000 65 4", 1090), Some((65, 4)));
    for command in ["1000 13 0", "1000 16 2", "1000 17 2", "1000 18 2", "1000 20 2", "1000 27 2",
        "1000 91 2", "1000 17 67 2", "1000 -1 2", "1000 hello 2", "1190 65 2", "999 65 2", "1000 65"]
    {
        assert_eq!(repeat_code(command, 1180), None, "{command}");
    }
}

#[test]
fn single_app_rejects_untagged_or_old_frame_input() {
    let wrap = |epoch, action: serde_json::Value| json!({"AppScoped": {"epoch": epoch, "action": action}}).to_string();
    assert!(app_input(&wrap(2, json!({"Key":[13,true]})), true, 2));
    assert!(app_input(&wrap(2, json!("Release")), true, 2));
    assert!(!app_input(&wrap(1, json!("Release")), true, 2));
    assert!(!app_input(&wrap(2, json!({"AppText":"测试"})), false, 2));
    assert!(!app_input(&wrap(2, json!({"Clipboard":"forbidden"})), true, 2));
    assert!(!app_input(&wrap(2, json!("AppRecoverFocus")), true, 2));
    assert!(!app_input(&wrap(0, json!("Release")), true, 0));
    assert!(!app_input(r#""Release""#, true, 2));
    assert!(fresh_event("1000", 1750, 750));
    assert!(!fresh_event("1000", 1751, 750));
}

#[test]
fn single_app_only_forwards_absolute_input() {
    for action in [
        r#""Release""#,
        r#"{"Key":[13,true]}"#,
        r#"{"AppText":"你好 👋"}"#,
        r#"{"Move":{"seq":123,"x":200,"y":400}}"#,
        r#"{"Button":[0,true,{"seq":124,"x":200,"y":400,"relative":false}]}"#,
    ] {
        assert!(app_input(action, true, 0), "{action}");
    }
    for action in [
        r#"{"Sound":true}"#,
        r#"{"Screen":0}"#,
        r#"{"Clipboard":"not shared"}"#,
        r#"{"AppText":["hello"]}"#,
        r#"{"AppText":"line\nbreak"}"#,
        r#"{"AppText":""}"#,
        r#"{"LockOnDisconnect":true}"#,
        r#"{"PrivacyScreen":true}"#,
        r#"{"Move":{"seq":123,"x":200,"y":400,"relative":true}}"#,
        r#"{"Button":[0,true,{"seq":124,"x":200,"y":400,"relative":true}]}"#,
    ] {
        assert!(!app_input(action, true, 0), "{action}");
    }
    assert!(!app_input(r#"{"AppText":"hello"}"#, false, 0));
    assert!(!app_input(&json!({"AppText":"你".repeat(257)}).to_string(), true, 0));
}

#[tokio::test]
async fn android_app_catalog_scan_returns_entries_without_video() -> Result<()> {
    use protocol::app_window::{CatalogRequest, Hello, VERSION};
    let (_server, _client, host, viewer) = pair().await?;
    let (_action, actions) = mpsc::channel(2);
    let app_id = "a".repeat(64);
    let event = |name: &str, _: &[u8]| -> Result<()> {
        let payload = name.strip_prefix("app-catalog ")
            .ok_or_else(|| anyhow::anyhow!("unexpected viewer event: {name}"))?;
        let catalog: protocol::app_window::Catalog = serde_json::from_str(payload)?;
        ensure!(catalog.truncated);
        ensure!(catalog.apps.len() == 1 && catalog.apps[0].name == "Notepad"
            && catalog.apps[0].id == app_id);
        Ok(())
    };
    let client = control(
        &viewer, actions, json!({"size":2,"single_app":true,"app_catalog":true}), &event, true,
    );
    let server = async {
        let (mut tx, mut rx) = host.accept_bi().await?;
        let hello: Hello<Value> = serde_json::from_value(read(&mut rx).await?)?;
        ensure!(hello.supported() && hello.catalog == Some(CatalogRequest::Scan));
        ensure!(hello.settings == json!({"size":2}));
        write(&mut tx, &json!({"single_app":VERSION,"truncated":true,"apps":[
            {"id":app_id,"name":"Notepad"},{"id":"bad","name":"Do not show"}
        ]}).to_string()).await?;
        tx.finish()?;
        Ok::<_, anyhow::Error>(())
    };
    timeout(Duration::from_secs(5), async { tokio::try_join!(client,server) }).await??;
    Ok(())
}

#[tokio::test]
async fn android_catalog_open_never_falls_back_to_legacy_windows() -> Result<()> {
    use protocol::app_window::{CatalogRequest, Hello, VERSION};
    let (_server, _client, host, viewer) = pair().await?;
    let (_action, actions) = mpsc::channel(2);
    let app_id="a".repeat(64);
    let event=|name: &str, _: &[u8]| -> Result<()> { bail!("unexpected viewer event: {name}") };
    let client=control(
        &viewer,actions,json!({"size":2,"single_app":true,"app_launch":app_id}),&event,true,
    );
    let server=async {
        let (mut tx,mut rx)=host.accept_bi().await?;
        let hello: Hello<Value>=serde_json::from_value(read(&mut rx).await?)?;
        ensure!(hello.supported() && hello.catalog==Some(CatalogRequest::Open { id:app_id.clone() }));
        write(&mut tx,&json!({"single_app":VERSION,"windows":[]}).to_string()).await?;
        tx.finish()?;
        Ok::<_,anyhow::Error>(())
    };
    let (rejected,served)=timeout(Duration::from_secs(5),async {tokio::join!(client,server)}).await?;
    served?;
    ensure!(rejected.is_err() && !rejected.unwrap_err().to_string().contains("unexpected viewer event"));
    Ok(())
}

#[tokio::test]
async fn clipboard_cancel_interrupts_handshake_and_next_job_still_works() -> Result<()> {
    let (_server, _client, host, viewer) = pair().await?;
    let (jobs, rx) = mpsc::channel(2);
    let (cancel, cancelled) = tokio::sync::watch::channel(0);
    let got = RefCell::new(Vec::new());
    let event = |name:&str, bytes:&[u8]| { got.borrow_mut().push((name.to_owned(), bytes.to_vec())); Ok(()) };
    let serve = async {
        let root = std::env::temp_dir().join(format!("gdesk-bulk-{}", token()));
        jobs.send((0,clipboard_bulk::Job::Fetch(root.clone()))).await?;
        let (greeting,mut flags)=host.accept_bi().await?;
        let mut magic=[0;4]; flags.read_exact(&mut magic).await?; ensure!(&magic==b"CLP1");
        // Deliberately hold the *first* greeting ACK; stopping must not wait 20 s.
        cancel.send_replace(1);
        ensure!(timeout(Duration::from_secs(1),greeting.stopped()).await?.is_ok());
        jobs.send((1,clipboard_bulk::Job::Fetch(root))).await?;
        let (mut greeting,mut flags)=host.accept_bi().await?;
        flags.read_exact(&mut magic).await?; ensure!(&magic==b"CLP1");
        greeting.write_all(b"CLP1").await?;
        let mut opt_in=[0;6]; flags.read_exact(&mut opt_in).await?;
        ensure!(opt_in==[0,0,0,0,1,32]);
        let (mut answer,mut req)=host.accept_bi().await?;ensure!(req.read_u8().await?==2);
        answer.write_all(&[1,1,0,0,0,2,b'o',b'k']).await?; answer.finish()?;
        let _=answer.stopped().await;drop(jobs); Ok::<_,anyhow::Error>(())
    };
    timeout(Duration::from_secs(4),async{
        tokio::join!(serve,clipboard_bulk::run(&viewer,rx,cancelled,&event)).0
    }).await??;
    ensure!(got.borrow().iter().any(|(e,b)|e=="media 9" && b==b"ok"));
    Ok(())
}

#[tokio::test]
async fn clipboard_cancelling_partial_file_removes_stage_without_publishing() -> Result<()> {
    let (_s,_c,host,viewer)=pair().await?;
    let (jobs,rx)=mpsc::channel(1);
    let(cancel,changed)=tokio::sync::watch::channel(0);
    let root=std::env::temp_dir().join(format!("gdesk-staging-{}",token()));
    let published=Cell::new(false);
    let (flushed,mut written)=tokio::sync::watch::channel(0u64);
    let event=|e:&str,_:&[u8]| {
        if e=="media 41" {published.set(true);}
        if let Some(n)=e.strip_prefix("clip-progress ").and_then(|n|n.parse::<u64>().ok()){
            flushed.send_replace(n);
        }
        Ok(())
    };
    let serve=async{
        jobs.send((0,clipboard_bulk::Job::Fetch(root.clone()))).await?;
        let(mut greeting,mut flags)=host.accept_bi().await?;
        let mut magic=[0;4];flags.read_exact(&mut magic).await?;ensure!(&magic==b"CLP1");
        greeting.write_all(b"CLP1").await?;let mut opts=[0;6];flags.read_exact(&mut opts).await?;
        let(mut answer,mut req)=host.accept_bi().await?;ensure!(req.read_u8().await?==2);
        answer.write_all(&[1,32]).await?;
        answer.write_all(b"GCF1").await?;answer.write_u16(1).await?;
        let name=b"sample.bin";answer.write_u16(name.len() as u16).await?;
        answer.write_u64(256*1024).await?;answer.write_all(name).await?;
        answer.write_all(&vec![0u8;64*1024]).await?;
        // Directory enumeration on NTFS may still report size zero until the final
        // writer closes. Wait for the post-write transfer event and verify a staged
        // file actually exists before cancelling it, on every operating system.
        timeout(Duration::from_secs(3),written.wait_for(|n|*n>=64*1024)).await??;
        ensure!(std::fs::read_dir(&root)?.any(|e|e.is_ok_and(|f|f.file_type().is_ok_and(|t|t.is_file()))));
        cancel.send_replace(1);
        ensure!(timeout(Duration::from_secs(1),answer.stopped()).await?.is_ok());
        drop(jobs);Ok::<_,anyhow::Error>(())
    };
    timeout(Duration::from_secs(5),async{
        tokio::join!(serve,clipboard_bulk::run(&viewer,rx,changed,&event)).0
    }).await??;
    ensure!(!published.get());ensure!(std::fs::read_dir(&root)?.next().is_none());
    std::fs::remove_dir(&root)?;
    Ok(())
}

#[test]
fn clipboard_jobs_capture_request_epoch_and_are_isolated_by_controller() {
    let (a,_ar)=commands(8027101);let (b,_br)=commands(8027102);
    a.clipboard(1,b"first".to_vec()).unwrap();b.clipboard(1,b"second".to_vec()).unwrap();
    a.send("clip-cancel".into()).unwrap();
    let (epoch, job)=clipboard_bulk::take(8027101).unwrap();
    assert_ne!(epoch,*a.transfer_cancel.borrow());assert!(matches!(job,clipboard_bulk::Job::Inline(1,v) if v==b"first"));
    let(epoch,job)=clipboard_bulk::take(8027102).unwrap();
    assert_eq!(epoch,*b.transfer_cancel.borrow());assert!(matches!(job,clipboard_bulk::Job::Inline(1,v) if v==b"second"));
}

// The mobile UI submits the same files-v2 commands on Android/iOS; these tests
// exercise the real controller over TLS-authenticated QUIC against an isolated
// on-loopback fixture. No real host, credentials, or user directory is accessed.
struct FilesFixtureDir(std::path::PathBuf);
impl FilesFixtureDir {
    fn make() -> Result<Self> {
        let p = std::env::temp_dir().join(format!("gdesk-mobile-f2-fixture-{}", protocol::token()));
        std::fs::create_dir(&p)?;
        Ok(Self(p))
    }
}
impl Drop for FilesFixtureDir {
    fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
}
async fn files_fixture_hello(host: &quinn::Connection) -> Result<()> {
    let (mut s, mut b) = host.accept_bi().await?;
    ensure!(read(&mut b).await?["FileV2"]["Handshake"]["version"] == 2);
    write(&mut s, &json!({"Ok":{"version":2,"platform":"macos","home":"/fixture","roots":["/"]}}).to_string()).await?;
    s.finish()?;
    let (mut s, mut b) = host.accept_bi().await?;
    ensure!(read(&mut b).await?["FileV2"]["ListPage"]["dir"] == "/fixture");
    write(&mut s, &json!({"Ok":{"dir":"/fixture","total":0,"offset":0,"has_more":false,"entries":[]}}).to_string()).await?;
    s.finish()?;
    Ok(())
}

#[tokio::test]
async fn files_v2_mobile_download_verified_resume_and_unsafe_leaf() -> Result<()> {
    let (_server, _client, host, viewer) = pair().await?;
    let dir = FilesFixtureDir::make()?;
    let name = "离线资料.bin";
    let dst = dir.0.join(name);
    let part = dir.0.join(format!("{name}.gdesk-part"));
    let meta = dir.0.join(format!("{name}.gdesk-part.meta"));
    let bytes: Vec<u8> = (0..590_001).map(|n| (n % 251) as u8).collect();
    let size = bytes.len();
    let off = 100_123usize;
    let modified = 1_700_000_000_000_000_000i64;
    std::fs::write(&part, &bytes[..off])?;
    std::fs::write(&meta, json!({"src_size":size,"src_modified_ns":modified}).to_string())?;
    let (tx, rx) = mpsc::channel(16);
    let sender = RefCell::new(Some(tx));
    let requested = Cell::new(false);
    let rejected = Cell::new(false);
    let published = Cell::new(false);
    let serve = async {
        files_fixture_hello(&host).await?;
        let (mut s, mut b) = host.accept_bi().await?;
        ensure!(read(&mut b).await?["FileV2"]["GetFile"]["src"] == "/fixture/离线资料.bin");
        write(&mut s, &json!({"Ok":{"size":size,"modified_ns":modified}}).to_string()).await?;
        let offset = read(&mut b).await?;
        ensure!(offset == json!([off, blake3::hash(&bytes[..off]).to_hex().to_string()]));
        write(&mut s, &json!({"Resume":{"offset":off}}).to_string()).await?;
        s.write_all(&bytes[off..]).await?;
        s.write_all(blake3::hash(&bytes).as_bytes()).await?;
        s.finish()?;
        ensure!(read(&mut b).await? == true);
        Ok::<_, anyhow::Error>(())
    };
    let event = |msg: &str, _: &[u8]| -> Result<()> {
        if msg.starts_with("filePage ") && !requested.replace(true) {
            sender.borrow().as_ref().unwrap().try_send(json!({"op":"download","local_dir":dir.0,"is_batch":false,"conflict":"Ask","items":[
                {"name":"../escape","remote":"/fixture/unsafe","size":1,"is_dir":false},
                {"name":name,"remote":"/fixture/离线资料.bin","size":size,"is_dir":false}
            ]}).to_string())?;
        } else if msg.starts_with("fileError 拒绝不安全的文件名") {
            rejected.set(true);
        } else if let Some(body) = msg.strip_prefix("fileDownloadReady ") {
            let obj: Value = serde_json::from_str(body)?;
            ensure!(obj["local_path"] == dst.to_str().unwrap(), "unexpected download path");
            ensure!(std::fs::read(&dst)? == bytes, "downloaded bytes differ");
            ensure!(!part.exists() && !meta.exists(), "temporary files remained after verified completion");
            ensure!(rejected.get(), "unsafe leaf was not rejected");
            published.set(true);
            sender.borrow_mut().take();
        }
        Ok(())
    };
    timeout(Duration::from_secs(8), async { tokio::try_join!(serve, files::run(&viewer, rx, &event)) }).await??;
    ensure!(published.get(), "no successful download");
    Ok(())
}

#[tokio::test]
async fn files_v2_mobile_cancel_stalled_download_without_publishing() -> Result<()> {
    let (_server, _client, host, viewer) = pair().await?;
    let dir = FilesFixtureDir::make()?;
    let name = "cancel.bin";
    let dst = dir.0.join(name);
    let part = dir.0.join(format!("{name}.gdesk-part"));
    let meta = dir.0.join(format!("{name}.gdesk-part.meta"));
    let (tx, rx) = mpsc::channel(16);
    let sender = RefCell::new(Some(tx));
    let requested = Cell::new(false);
    let cancel_sent = Cell::new(false);
    let finished = Cell::new(false);
    let (done_tx, mut done_rx) = mpsc::channel::<()>(1);
    let serve = async {
        files_fixture_hello(&host).await?;
        let (mut s, mut b) = host.accept_bi().await?;
        ensure!(read(&mut b).await?["FileV2"]["GetFile"]["src"] == "/fixture/cancel.bin");
        write(&mut s, &json!({"Ok":{"size":1_048_576,"modified_ns":1700000000000000000i64}}).to_string()).await?;
        ensure!(read(&mut b).await? == json!([0,null]));
        write(&mut s, &json!({"Resume":{"offset":0}}).to_string()).await?;
        // Ensure production code emits its real progress event after this chunk.
        tokio::time::sleep(Duration::from_millis(240)).await;
        s.write_all(&vec![0x4au8; 256 * 1024]).await?;
        // Deliberately never deliver the remaining bytes or close the peer.
        // The local cancel action, not EOF/disconnect, must unwind the blocked read.
        timeout(Duration::from_secs(3), done_rx.recv()).await?.ok_or_else(|| anyhow::anyhow!("cancel completion channel closed"))?;
        Ok::<_, anyhow::Error>(())
    };
    let event = |msg: &str, _: &[u8]| -> Result<()> {
        if msg.starts_with("filePage ") && !requested.replace(true) {
            sender.borrow().as_ref().unwrap().try_send(json!({"op":"download","local_dir":dir.0,"items":[{"name":name,"remote":"/fixture/cancel.bin","size":1048576,"is_dir":false}]}).to_string())?;
        } else if let Some(body)=msg.strip_prefix("fileTransfers ") {
            let jobs: Vec<Value> = serde_json::from_str(body)?;
            for j in jobs {
                if j["direction"]=="download" && j["status"]=="running" && j["done_bytes"].as_u64().unwrap_or(0)>=256*1024 && !cancel_sent.replace(true) {
                    ensure!(part.exists() && meta.exists() && !dst.exists(), "partial state missing or prematurely published");
                    sender.borrow().as_ref().unwrap().try_send(json!({"op":"cancel","job_id":j["id"]}).to_string())?;
                }
                if j["direction"]=="download" && j["status"]=="cancelled" {
                    ensure!(cancel_sent.get() && !part.exists() && !meta.exists() && !dst.exists(), "cancel did not clean temporary artifacts");
                    finished.set(true);
                    let _=done_tx.try_send(());
                    sender.borrow_mut().take();
                }
            }
        } else if msg.starts_with("fileDownloadReady ") {
            bail!("cancelled fixture was published");
        }
        Ok(())
    };
    let result=timeout(Duration::from_secs(6), async { tokio::try_join!(serve, files::run(&viewer, rx, &event)) }).await?;
    if let Err(e)=result {
        viewer.close(0u32.into(),b"fixture cleanup");
        return Err(e);
    }
    ensure!(finished.get(),"cancel did not finish");
    Ok(())
}

#[tokio::test]
async fn files_v2_mobile_cancel_stalled_upload_before_commit() -> Result<()> {
    let (_server, _client, host, viewer) = pair().await?;
    let dir = FilesFixtureDir::make()?;
    let local = dir.0.join("upload.bin");
    std::fs::write(&local, vec![0x63u8; 650_001])?;
    let (tx, rx) = mpsc::channel(16);
    let sender = RefCell::new(Some(tx));
    let job_id = Cell::new(0u64);
    let requested = Cell::new(false);
    let cancelled = Cell::new(false);
    let (done_tx, mut done_rx) = mpsc::channel::<()>(1);
    let serve = async {
        files_fixture_hello(&host).await?;
        let (_send, mut recv) = host.accept_bi().await?;
        let put = read(&mut recv).await?;
        ensure!(put["FileV2"]["PutFile"]["dst"] == "/fixture/upload.bin");
        ensure!(put["FileV2"]["PutFile"]["size"] == 650001);
        // Peer has received the genuine upload request but does not authorize
        // a write or send Ready. The requester must still be able to cancel.
        timeout(Duration::from_secs(2), async {
            while job_id.get()==0 { tokio::time::sleep(Duration::from_millis(10)).await; }
        }).await?;
        sender.borrow().as_ref().unwrap().try_send(json!({"op":"cancel","job_id":job_id.get()}).to_string())?;
        timeout(Duration::from_secs(3), done_rx.recv()).await?.ok_or_else(|| anyhow::anyhow!("upload cancellation channel closed"))?;
        Ok::<_, anyhow::Error>(())
    };
    let event = |msg: &str, _: &[u8]| -> Result<()> {
        if msg.starts_with("filePage ") && !requested.replace(true) {
            sender.borrow().as_ref().unwrap().try_send(json!({"op":"upload","items":[{"name":"upload.bin","local":local,"remote":"/fixture/upload.bin"}]}).to_string())?;
        } else if let Some(body) = msg.strip_prefix("fileTransfers ") {
            let jobs: Vec<Value> = serde_json::from_str(body)?;
            for j in jobs.into_iter().filter(|j| j["direction"]=="upload") {
                match j["status"].as_str() {
                    Some("running") => job_id.set(j["id"].as_u64().unwrap()),
                    Some("completed") => bail!("upload reported committed without Ready"),
                    Some("cancelled") => {
                        ensure!(std::fs::metadata(&local)?.len()==650001,"source modified");
                        cancelled.set(true);
                        let _=done_tx.try_send(());
                        sender.borrow_mut().take();
                    }
                    _=>{}
                }
            }
        }
        Ok(())
    };
    let result=timeout(Duration::from_secs(6), async { tokio::try_join!(serve, files::run(&viewer, rx, &event)) }).await?;
    if let Err(e)=result {
        viewer.close(0u32.into(),b"fixture cleanup");
        return Err(e);
    }
    ensure!(cancelled.get(),"upload cancel did not finish");
    Ok(())
}

#[tokio::test]
async fn files_v2_mobile_correlates_empty_folder_and_verified_child() -> Result<()> {
    let (_server, _client, host, viewer) = pair().await?;
    let dir=FilesFixtureDir::make()?;
    let request="mobile-folder-fixture";
    let nested=dir.0.join("目录").join("子目录").join("文件.txt");
    let bytes = "中文文件内容".as_bytes();
    let (tx,rx)=mpsc::channel(16);
    let sender=RefCell::new(Some(tx));
    let requested=Cell::new(false);
    let empty_received=Cell::new(false);
    let group_id=Cell::new(0u64);
    let published=Cell::new(false);
    let serve=async {
        files_fixture_hello(&host).await?;
        let (mut s,mut b)=host.accept_bi().await?;
        ensure!(read(&mut b).await? == json!({"FileV2":{"WalkTree":{"path":"/fixture/空目录"}}}),"local correlation must not leak to peer");
        write(&mut s,&json!({"Ok":[]}).to_string()).await?;
        s.finish()?;
        let (mut s,mut b)=host.accept_bi().await?;
        ensure!(read(&mut b).await? == json!({"FileV2":{"WalkTree":{"path":"/fixture/目录"}}}));
        write(&mut s,&json!({"Ok":[
            {"rel_path":["子目录"],"is_dir":true},
            {"rel_path":["空子目录"],"is_dir":true},
            {"rel_path":["子目录","文件.txt"],"is_dir":false,"size":bytes.len()}
        ]}).to_string()).await?;
        s.finish()?;
        let (mut s,mut b)=host.accept_bi().await?;
        ensure!(read(&mut b).await? == json!({"FileV2":{"GetFile":{"src":"/fixture/目录/子目录/文件.txt"}}}));
        write(&mut s,&json!({"Ok":{"size":bytes.len(),"modified_ns":1700000000000000000i64}}).to_string()).await?;
        ensure!(read(&mut b).await? == json!([0,null]));
        write(&mut s,&json!({"Resume":{"offset":0}}).to_string()).await?;
        s.write_all(bytes).await?;
        s.write_all(blake3::hash(bytes).as_bytes()).await?;
        s.finish()?;
        ensure!(read(&mut b).await?==true);
        Ok::<_,anyhow::Error>(())
    };
    let event=|msg:&str,_:&[u8]|->Result<()> {
        if msg.starts_with("filePage ") && !requested.replace(true) {
            sender.borrow().as_ref().unwrap().try_send(json!({"op":"download","request":request,"local_dir":dir.0,"is_batch":true,"items":[
                {"name":"空目录","remote":"/fixture/空目录","is_dir":true},
                {"name":"目录","remote":"/fixture/目录","is_dir":true}
            ]}).to_string())?;
        } else if let Some(body)=msg.strip_prefix("fileDownloadQueued ") {
            let v:Value=serde_json::from_str(body)?;
            ensure!(v["request"]==request && v["failed"]==false);
            match v["name"].as_str() {
                Some("空目录") => {
                    ensure!(v["ids"]==json!([]) && v["directories"]==json!([]));
                    ensure!(dir.0.join("空目录").is_dir());
                    empty_received.set(true);
                }
                Some("目录") => {
                    ensure!(v["directories"]==json!([["子目录"],["空子目录"]]));
                    let ids=v["ids"].as_array().unwrap();
                    ensure!(ids.len()==1);
                    group_id.set(ids[0].as_u64().unwrap());
                }
                _=>bail!("unexpected group"),
            }
        } else if let Some(body)=msg.strip_prefix("fileDownloadReady ") {
            let v:Value=serde_json::from_str(body)?;
            ensure!(empty_received.get() && group_id.get()>0 && v["job_id"]==group_id.get(),"group callback did not precede publish");
            ensure!(v["rel_path"]=="目录/子目录/文件.txt");
            ensure!(std::fs::read(&nested)?==bytes);
            ensure!(dir.0.join("目录").join("空子目录").is_dir());
            published.set(true);
            sender.borrow_mut().take();
        } else if msg.starts_with("fileError ") {
            bail!("{msg}");
        }
        Ok(())
    };
    timeout(Duration::from_secs(8),async{tokio::try_join!(serve,files::run(&viewer,rx,&event))}).await??;
    ensure!(published.get());
    Ok(())
}

#[cfg(target_os = "macos")]
#[path = "../../../apps/ios/Tests/Ports/forward_probe.rs"]
mod ios_ports_contract;

#[tokio::test]
async fn decode_feedback_survives_a_full_input_queue() {
    let (tx, mut rx) = commands(314159);
    while tx.tx.capacity() > tx.tx.max_capacity()-MAX_QUEUED_MOTION {
        tx.send(r#"{"Move":{"seq":1,"x":100,"y":200}}"#.into()).unwrap();
    }
    assert_eq!(tx.send(r#"{"Move":{"seq":1,"x":100,"y":200}}"#.into()),Err(SubmitError::Full));
    while tx.tx.capacity() > 0 {
        tx.send(r#"{"Key":[65,true]}"#.into()).unwrap();
    }
    assert_eq!(tx.send("another".into()), Err(SubmitError::Full));
    for id in [7, 7, 7, 8] {
        tx.send(format!("ack {id}")).unwrap();
    }
    let feedback = &mut rx.queues.as_mut().unwrap().decoded;
    for id in [7, 7, 7, 8] {
        assert_eq!(feedback.try_recv().unwrap(), id);
    }
    assert!(feedback.try_recv().is_err());
    assert_eq!(tx.send("ack invalid".into()), Err(SubmitError::Invalid));
    tx.stop();
    assert_eq!(tx.send("ack 8".into()), Err(SubmitError::Closed));
}

#[tokio::test]
async fn rejected_hot_launch_reports_reason_before_resuming_desktop() -> Result<()> {
    for command in [
        r#"switch-window {"selection":{"id":55,"pid":7}}"#.to_string(),
        format!(r#"switch-app {{"app_launch":"{}"}}"#, "a".repeat(64)),
    ] {
        let (_server, _client, host, viewer) = pair().await?;
        let (tx, actions) = mpsc::channel(8);
        let events = RefCell::new(Vec::new());
        let on_event = |s: &str, _: &[u8]| -> Result<()> {
            if s.starts_with("screens ") { tx.try_send(command.clone())?; }
            events.borrow_mut().push(s.to_owned());
            Ok(())
        };
        let driver = async {
            let (mut tx, mut rx) = host.accept_bi().await?;
            read(&mut rx).await?;
            write(&mut tx, r#"{"screens":[],"hot_switch":true}"#).await?;
            ensure!(read(&mut rx).await? == "Release");
            ensure!(read(&mut rx).await?["ParkForApp"].is_object());
            write(&mut tx, r#"{"AppParked":true}"#).await?;
            let (mut tx, mut rx) = host.accept_bi().await?;
            ensure!(read(&mut rx).await?["single_app"] == 1);
            write(&mut tx, r#"{"error":"无法移动窗口"}"#).await?;
            let (_, mut rx) = host.accept_bi().await?;
            ensure!(read(&mut rx).await?.get("single_app").is_none());
            let log = events.borrow();
            assert_eq!(log[1], "hot-app");
            assert!(log[2].starts_with("switch-failed ") && log[2].contains("无法移动窗口"));
            assert_eq!(log[3], "hot-desktop");
            Ok::<_, anyhow::Error>(())
        };
        tokio::select! {
            res=control(&viewer, actions, json!({"size":2}), &on_event, true)=>{res?;bail!("unexpected disconnect")},
            res=timeout(Duration::from_secs(5), driver)=>res??,
        }
    }
    Ok(())
}


#[test]
fn mobile_observed_peer_ips_follow_authenticated_online_roster() {
    let peer = |id: &str, online: bool, ip: Option<&str>| -> Device {
        serde_json::from_value(json!({
            "id": id, "name": "peer", "online": online, "last_ip": ip
        })).unwrap()
    };
    let state = Shared::default();
    update_observed_peers(&state, &[
        peer("online", true, Some("8.8.8.8")),
        peer("offline", false, Some("1.1.1.1")),
        peer("fake", true, Some("198.18.0.1")),
        peer("private", true, Some("192.168.11.1")),
        peer("none", true, None),
    ]);
    assert_eq!(observed_peer_ip(&state,"online"),Some("8.8.8.8".parse().unwrap()));
    for id in ["offline","fake","private","none","unrostered"] {
        assert_eq!(observed_peer_ip(&state,id),None);
    }
    update_observed_peers(&state,&[peer("online",true,Some("1.1.1.1"))]);
    assert_eq!(observed_peer_ip(&state,"online"),Some("1.1.1.1".parse().unwrap()));
    clear_observed_peers(&state);
    assert_eq!(observed_peer_ip(&state,"online"),None);
}

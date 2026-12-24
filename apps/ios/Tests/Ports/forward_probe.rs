//! Mac-only integration harness for the shipped Swift port model and shared mobile
//! forwarding path. Executes only with an explicit locally built Swift test binary
//! and never contacts signalling, real devices, or non-loopback addresses.
use super::{pair, port_forward, read, write};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{env, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    process::Command,
    sync::mpsc,
    time::timeout,
};

#[tokio::test]
#[ignore = "Run apps/ios/Tests/Ports/verify-loopback.sh to build the known Swift fixture"]
async fn swift_rules_real_tcp_and_quic() -> Result<()> {
    let probe = env::var_os("GDESK_PORTS_SWIFT_PROBE").context("missing local Swift probe")?;
    let (_server, _client, peer, viewer) = pair().await?;
    let service = TcpListener::bind(("127.0.0.1", 0)).await?;
    let port = service.local_addr()?.port();
    let mut child = Command::new(probe).arg(port.to_string()).stdin(Stdio::piped())
        .stdout(Stdio::piped()).stderr(Stdio::inherit()).kill_on_drop(true).spawn()?;
    let mut child_in = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let (actions, rx) = mpsc::channel(16);
    let (out, mut events) = mpsc::unbounded_channel::<String>();
    let on_event = |line: &str, _: &[u8]| -> Result<()> { out.send(line.to_owned())?; Ok(()) };

    let http = async {
        let (mut tcp, _) = service.accept().await?;
        let (mut r, mut w) = tcp.split();
        let mut r = BufReader::new(&mut r);
        let mut header = String::new();
        r.read_line(&mut header).await?;
        ensure!(header.trim() == "GET /fixture HTTP/1.0", "test HTTP request mismatch");
        loop {
            header.clear();
            let n = r.read_line(&mut header).await?;
            ensure!(n != 0 && n < 1024);
            if header == "\r\n" { break; }
        }
        w.write_all(b"HTTP/1.0 200 OK\r\nContent-Length: 21\r\nConnection: close\r\n\r\nGDesk native ports OK").await?;
        w.shutdown().await?;
        Ok::<_, anyhow::Error>(())
    };
    let host = async {
        let (mut tx, mut ctl) = peer.accept_bi().await?;
        let mut magic = [0u8; 4];
        ctl.read_exact(&mut magic).await?;
        ensure!(&magic == b"PFV2");
        ensure!(read(&mut ctl).await?["Hello"]["version"] == 2);
        write(&mut tx, &json!({"Welcome":{"version":2,"policy_summary":"loopback test"}}).to_string()).await?;
        let mut original_id = String::new();
        for round in 0..2 {
            let start = read(&mut ctl).await?;
            let rule = &start["AuthorizeRule"];
            let id = rule["rule_id"].as_str().context("no rule ID")?.to_owned();
            ensure!(!id.is_empty() && rule["target_host"] == "127.0.0.1" && rule["target_port"] == port);
            if round == 0 { original_id = id.clone(); } else {ensure!(id == original_id);}
            write(&mut tx, &json!({"Authorized":{"rule_id":id}}).to_string()).await?;
            if round == 1 { break; }
            let (mut ds, mut dr) = peer.accept_bi().await?;
            dr.read_exact(&mut magic).await?;
            ensure!(&magic == b"PFD2");
            ensure!(read(&mut dr).await?["rule_id"] == id);
            // Authorization applies to this exact fixture. Never dial a caller-provided host.
            let tcp = TcpStream::connect(("127.0.0.1",port)).await?;
            write(&mut ds, &json!("Connected").to_string()).await?;
            let (mut tr, mut tw) = tcp.into_split();
            tokio::try_join!(
                async { tokio::io::copy(&mut dr,&mut tw).await?;tw.shutdown().await?;Ok::<_,anyhow::Error>(()) },
                async { tokio::io::copy(&mut tr,&mut ds).await?;ds.finish()?;Ok::<_,anyhow::Error>(()) }
            )?;
            let revoke = read(&mut ctl).await?;
            ensure!(revoke["RevokeRule"]["rule_id"] == id);
            write(&mut tx, &json!({"Revoked":{"rule_id":id}}).to_string()).await?;
        }
        let _ = peer.closed().await;
        Ok::<_,anyhow::Error>(())
    };
    let swift = async {
        let mut finished = false;
        loop {
            tokio::select! {
                Some(line) = events.recv() => {
                    child_in.write_all(line.as_bytes()).await?;child_in.write_all(b"\n").await?;
                    child_in.flush().await?;
                },
                line = lines.next_line() => {
                    let Some(line) = line? else { break };
                    let signal: Value = serde_json::from_str(&line)?;
                    match signal["kind"].as_str().unwrap_or("") {
                        "command" => {
                            let text = signal["command"].as_str().context("missing command")?;
                            let cmd: Value = serde_json::from_str(text)?;
                            match cmd["op"].as_str() {
                                Some("start") => ensure!(cmd["local_port"]==0 && cmd["remote_host"]=="127.0.0.1" && cmd["remote_port"]==port),
                                Some("stop") => (),
                                _ => bail!("invalid action in fixture"),
                            }
                            actions.send(text.to_owned()).await?;
                        }
                        "disconnect" => peer.close(0u32.into(),b"fixture complete"),
                        "done" => finished=true,
                        _ => bail!("unexpected Swift fixture output"),
                    }
                }
            }
        }
        ensure!(child.wait().await?.success() && finished,"Swift did not verify both port releases");
        Ok::<_,anyhow::Error>(())
    };
    timeout(Duration::from_secs(20),async {
        tokio::try_join!(http,host,swift,async {
            // Peer closure is the intentional final step; the Swift side must observe
            // production disconnect events after all live listener handles are dropped.
            let _ = port_forward::run(&viewer,rx,&on_event).await;
            Ok::<_,anyhow::Error>(())
        })
    }).await.context("timed out waiting for local port/cleanup")??;
    Ok(())
}

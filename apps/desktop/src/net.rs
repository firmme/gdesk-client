use super::*;
use quinn::{Connection, Endpoint};
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use std::net::{IpAddr, SocketAddr};
use tokio::{net::UdpSocket, task::JoinSet};
pub struct Link {
    pub conn: Connection,
    pub path: String,
    _ep: Endpoint,
    _v6: Option<Endpoint>,
    _bridges: JoinSet<Result<()>>,
}
impl Drop for Link {
    fn drop(&mut self) {
        self.conn.close(0u32.into(), b"stop")
    }
}
async fn bridge(local: UdpSocket, ep: SocketAddr, ticket: String, ws: bool) -> Result<()> {
    let mut buf = [0; 1600];
    local.connect(ep).await?;
    if ws {
        let (mut tunnel, _) = connect_async(format!("{URL}/v1/relay")).await?;
        tunnel.send(Message::Text(ticket.into())).await?;
        loop {
            tokio::select! {
            n=local.recv(&mut buf)=>tunnel.send(Message::Binary(buf[..n?].to_vec().into())).await?,
            msg = tunnel.next() => match msg {
                Some(Ok(Message::Binary(b))) => { local.send(&b).await?; }
                Some(Ok(Message::Ping(p))) => { let _ = tunnel.send(Message::Pong(p)).await; }
                Some(Ok(Message::Pong(_))) => {}
                _ => anyhow::bail!("中继关闭"),
            }
            }
        }
    } else {
        anyhow::ensure!(ticket.len() == 64, "无效中继票据");
        let remote = UdpSocket::bind("0.0.0.0:0").await?;
        remote.connect((HOST, 9011)).await?;
        let mut beat = tokio::time::interval(Duration::from_secs(3));
        let mut send = [0; 1664];
        send[..64].copy_from_slice(ticket.as_bytes());
        loop {
            tokio::select! {
            _=beat.tick()=>{remote.send(&send[..65]).await?;},
            n=local.recv(&mut send[64..])=>{remote.send(&send[..64+n?]).await?;},
            n=remote.recv(&mut buf)=>{local.send(&buf[..n?]).await?;}
            }
        }
    }
}
async fn authenticate(
    c: Connection,
    caller: bool,
    key: Arc<SigningKey>,
    sid: String,
    peer: String,
) -> Result<Connection> {
    let mut data = [0; 32];
    c.export_keying_material(&mut data, b"udphole-v1", sid.as_bytes())
        .map_err(|_| anyhow::anyhow!("TLS binding"))?;
    let challenge = hex::encode(data);
    let (mut tx, mut rx) = if caller {
        c.open_bi().await?
    } else {
        c.accept_bi().await?
    };
    if caller {
        tx.write_all(sign(&key, &challenge).as_bytes()).await?;
        tx.finish()?;
    }
    verify(
        &peer,
        &challenge,
        std::str::from_utf8(&rx.read_to_end(128).await?)?,
    )?;
    if !caller {
        tx.write_all(sign(&key, &challenge).as_bytes()).await?;
        tx.finish()?;
    }
    Ok(c)
}
pub struct Request {
    pub sid: String,
    pub peer: String,
    pub ticket: String,
    pub caller: bool,
    pub kind: Kind,
    pub key: Arc<SigningKey>,
    pub out: mpsc::Sender<Msg>,
    pub route: String,
}
pub async fn connect(r: &Request, rx: &mut mpsc::Receiver<Msg>, state: &Shared) -> Result<Link> {
    for round in 1..=3 {
        if let Some(link) = connect_round(r, rx, state, round).await? {
            return Ok(link);
        }
        note(state, format!("第 {round} 轮未直连，更新候选"));
    }
    anyhow::bail!("公网握手未完成")
}
fn relay_candidate(route: &str, protocol: &str, coordinated: bool, round: u8) -> bool {
    route == protocol || route == "relay" || (route == "auto" && (!coordinated || round == 3))
}

fn accepts_path(route: &str, relay: bool) -> bool {
    match route {
        "direct" | "public" => !relay,
        "relay" | "udp" | "ws" => relay,
        _ => true,
    }
}

#[test]
fn route_choice_only_allows_its_selected_transport() {
    assert!(!relay_candidate("direct", "udp", false, 3));
    assert!(!relay_candidate("direct", "ws", false, 3));
    assert!(relay_candidate("relay", "udp", false, 1));
    assert!(relay_candidate("relay", "ws", false, 1));
    assert!(!relay_candidate("auto", "udp", true, 2));
    assert!(relay_candidate("auto", "udp", true, 3));
    assert!(accepts_path("direct", false));
    assert!(!accepts_path("direct", true));
    assert!(accepts_path("relay", true));
    assert!(!accepts_path("relay", false));
    assert!(accepts_path("auto", true) && accepts_path("auto", false));
}

async fn connect_round(
    r: &Request,
    rx: &mut mpsc::Receiver<Msg>,
    state: &Shared,
    round: u8,
) -> Result<Option<Link>> {
    let mut sock = UdpSocket::bind("0.0.0.0:0").await?;
    let port = sock.local_addr()?.port();
    let udp6 = UdpSocket::bind("[::]:0").await.ok();
    let port6 = udp6
        .as_ref()
        .and_then(|s| s.local_addr().ok())
        .map(|a| a.port());
    let mut addresses: Vec<SocketAddr> = if_addrs::get_if_addrs()?
        .into_iter()
        .filter_map(|a| {
            if a.name.to_lowercase().contains("tailscale") {
                return None;
            }
            match a.ip() {
                IpAddr::V6(ip) if ip.segments()[0] >> 13 == 1 => {
                    port6.map(|p| SocketAddr::new(ip.into(), p))
                }
                IpAddr::V4(ip)
                    if !ip.is_loopback()
                        && !ip.is_link_local()
                        && !(ip.octets()[0] == 100 && (64..128).contains(&ip.octets()[1])) =>
                {
                    Some(SocketAddr::new(ip.into(), port))
                }
                _ => None,
            }
        })
        .take(20)
        .collect();
    let host = tokio::net::lookup_host((HOST, 9010))
        .await?
        .find(|a| a.is_ipv4())
        .ok_or_else(|| anyhow::anyhow!("无 IPv4 协调地址"))?;
    if !matches!(r.route.as_str(), "ws" | "relay") {
        addresses.extend(mapping::observe(&sock, host.ip(), r, None).await);
    }
    let own_changed = punch::varying(&addresses) || !addresses.iter().any(|a| punch::public(*a));
    note(
        state,
        format!(
            "本轮映射 {:?}",
            addresses
                .iter()
                .filter(|a| punch::public(**a))
                .collect::<Vec<_>>()
        ),
    );
    let can_direct = matches!(r.route.as_str(), "auto" | "public" | "direct");
    let observed_ip: Option<IpAddr> = crate::observed_peer_ip(state, &r.peer);
    let offer = can_direct
        && round == 2
        && observed_ip.is_some()
        && (!own_changed || punch::split_mapping(&addresses))
        && r.kind != Kind::Assist;
    let mut names = vec!["peer.local".to_owned()];
    if can_direct {
        names.push(mapping::CAP.into());
    }
    if offer {
        names.push(punch::RENDEZVOUS.into());
    }
    let cert = rcgen::generate_simple_self_signed(names)?;
    let private = cert.key_pair.serialize_der();
    let der = cert.cert.der().clone();
    let encoded = hex::encode(&der);
    let sig = sign(&r.key, &proof(&r.sid, &encoded, &addresses));
    r.out
        .send(Msg::Route {
            sid: r.sid.clone(),
            cert: encoded.clone(),
            addresses: addresses.clone(),
            sig,
        })
        .await?;
    let local = addresses;
    let Some(Msg::Route {
        cert,
        mut addresses,
        sig,
        ..
    }) = rx.recv().await
    else {
        anyhow::bail!("候选交换失败")
    };
    verify(&r.peer, &proof(&r.sid, &cert, &addresses), &sig)?;
    let peer_changed = punch::varying(&addresses) || !addresses.iter().any(|a| punch::public(*a));
    let dial_public = if own_changed != peer_changed {
        own_changed
    } else {
        r.caller
    };
    let peer_der = hex::decode(&cert)?;
    let coordinated = can_direct && mapping::capable(&peer_der) && own_changed != peer_changed;
    let rendezvous = coordinated
        && offer
        && (own_changed || punch::split_mapping(&addresses))
        && peer_der
            .windows(punch::RENDEZVOUS.len())
            .any(|b| b == punch::RENDEZVOUS.as_bytes());
    if rendezvous {
        let peer = addresses
            .iter()
            .copied()
            .find(|a| punch::public(*a))
            .ok_or_else(|| anyhow::anyhow!("缺少公网候选"))?;
        note(state, "尝试多端口协同直连");
        if let Ok(Some(winner)) = timeout(
            Duration::from_millis(950),
            punch::rendezvous(&sock, r, peer, own_changed, observed_ip),
        )
        .await
        {
            sock = winner;
        }
    } else if coordinated {
        if own_changed {
            let peer = addresses
                .iter()
                .copied()
                .find(|a| punch::public(*a))
                .unwrap();
            sock = mapping::refresh(r, host.ip(), peer, &encoded, &local, state).await?;
        } else {
            let Some(Msg::Route {
                sid,
                cert: current,
                addresses: next,
                sig,
            }) = rx.recv().await
            else {
                anyhow::bail!("缺少复测映射")
            };
            anyhow::ensure!(sid == r.sid && current == cert, "候选身份变化");
            verify(&r.peer, &proof(&r.sid, &current, &next), &sig)?;
            addresses = next;
        }
    }
    let port = sock.local_addr()?.port();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(CertificateDer::from(peer_der))?;
    let mut cfg = quinn::TransportConfig::default();
    cfg.keep_alive_interval(Some(Duration::from_secs(2)))
        .max_idle_timeout(Some(Duration::from_secs(8).try_into()?))
        .mtu_discovery_config(None);
    let cfg = Arc::new(cfg);
    let mut server =
        quinn::ServerConfig::with_single_cert(vec![der], PrivatePkcs8KeyDer::from(private).into())?;
    server.transport_config(cfg.clone());
    let mut client = quinn::ClientConfig::with_root_certificates(Arc::new(roots))?;
    client.transport_config(cfg);
    let mut dests = vec![];
    let mut bridges = JoinSet::new();
    if r.route == "auto" || r.route == "direct" || r.route == "public" {
        let probe = sign(&r.key, &format!("punch/1/{}", r.sid));
        for a in addresses {
            if let IpAddr::V6(ip) = a.ip()
                && ip.segments()[0] >> 13 == 1
                && a.port() > 0
                && let Some(s) = &udp6
                && r.route != "public"
            {
                let _ = s.send_to(probe.as_bytes(), a).await;
                dests.push((a, "IPv6", 0));
            }
            if let IpAddr::V4(ip) = a.ip()
                && !ip.is_loopback()
                && !ip.is_multicast()
                && !ip.is_broadcast()
                && !ip.is_unspecified()
                && !ip.is_link_local()
                && a.port() != 0
                && !(r.route == "public" && ip.is_private())
            {
                let _ = sock.send_to(probe.as_bytes(), a).await;
                dests.push((a, if ip.is_private() { "LAN" } else { "P2P IPv4" }, 0));
            }
        }
    }
    let mut v6 = None;
    if let Some(s) = udp6 {
        let mut e = Endpoint::new(
            Default::default(),
            Some(server.clone()),
            s.into_std()?,
            Arc::new(quinn::TokioRuntime),
        )?;
        e.set_default_client_config(client.clone());
        v6 = Some(e);
    }
    let public: Vec<_> = dests
        .iter()
        .map(|d| d.0)
        .filter(|a| punch::public(*a))
        .collect();
    // Behind the same gateway, give the already started LAN handshake a
    // short head start over NAT hairpinning. Public-only runs have no LAN path.
    let public_delay = if dests.iter().any(|d| d.1 == "LAN")
        && public
            .iter()
            .any(|p| local.iter().any(|a| a.ip() == p.ip()))
    {
        25
    } else {
        0
    };
    note(
        state,
        format!("对端候选 {public:?} 本端发起公网握手 {dial_public}"),
    );
    let (socket, checks) = punch::wrap(sock)?;
    let mut ep = Endpoint::new_with_abstract_socket(
        Default::default(),
        Some(server),
        socket,
        Arc::new(quinn::TokioRuntime),
    )?;
    ep.set_default_client_config(client);
    for (ws, name, delay) in [(false, "udp", 200), (true, "ws", 650)] {
        if relay_candidate(&r.route, name, coordinated, round) {
            let local = UdpSocket::bind("127.0.0.1:0").await?;
            dests.push((
                local.local_addr()?,
                name,
                if r.route == "auto" { delay } else { 0 },
            ));
            bridges.spawn(bridge(
                local,
                SocketAddr::from(([127, 0, 0, 1], port)),
                r.ticket.clone(),
                ws,
            ));
        }
    }
    let mut tasks = JoinSet::new();
    let mut dialing = std::collections::HashSet::new();
    let mut dial = |a: SocketAddr, delay: u64, tasks: &mut JoinSet<Result<Connection>>| {
        if !dialing.insert(a) {
            return;
        }
        let endpoint = if a.is_ipv6() {
            v6.as_ref().unwrap_or(&ep)
        } else {
            &ep
        }
        .clone();
        let (key, sid, peer) = (r.key.clone(), r.sid.clone(), r.peer.clone());
        tasks.spawn(async move {
            tokio::time::sleep(Duration::from_millis(delay)).await;
            authenticate(
                endpoint.connect(a, "peer.local")?.await?,
                true,
                key,
                sid,
                peer,
            )
            .await
        });
    };
    for &(a, _, delay) in &dests {
        if r.caller && (a.ip().is_loopback() || !punch::public(a)) {
            dial(a, delay, &mut tasks);
        }
    }
    let (found, mut learned) = mpsc::channel(32);
    let checks = checks.run(r, public.clone(), found);
    tokio::pin!(checks);
    let fallback = tokio::time::sleep(Duration::from_millis(380));
    tokio::pin!(fallback);
    let mut legacy = r.caller && !coordinated;
    // Leave time for the authenticated return check and the QUIC/TLS flight
    // on mobile links, even if one side found the binding earlier.
    let retry = tokio::time::sleep(Duration::from_millis(if rendezvous { 1400 } else { 420 }));
    tokio::pin!(retry);
    loop {
        tokio::select! {
            _= &mut retry,if coordinated&&round<3=>return Ok(None),
            ()=&mut checks,if !public.is_empty()=>{},
            Some(src)=learned.recv()=>{
                note(state,format!("认证应答 {src}"));
                if dial_public{dial(src,public_delay,&mut tasks);}
            },
            _=&mut fallback,if legacy=>{
                legacy=false;
                for a in &public{dial(*a,0,&mut tasks);}
            },
            Some(incoming)=async{if let Some(e)=&v6{tokio::select!{a=ep.accept()=>a,b=e.accept()=>b}}else{ep.accept().await}},if tasks.len()<32=>{
                let address=incoming.remote_address();
                if r.caller && (!punch::public(address)||!public.iter().any(|p|p.ip()==address.ip())){incoming.ignore();continue}
                if !accepts_path(&r.route, address.ip().is_loopback()) || r.route=="public"&&!punch::public(address){incoming.ignore();continue}
                let(key,sid,peer)=(r.key.clone(),r.sid.clone(),r.peer.clone());
                tasks.spawn(async move{authenticate(incoming.await?,false,key,sid,peer).await});
            }
            Some(res) = tasks.join_next(), if !tasks.is_empty() => {
                let Ok(Ok(conn)) = res else { continue };
                let addr = conn.remote_address();
                if !accepts_path(&r.route, addr.ip().is_loopback()) {
                    conn.close(0u32.into(), b"unexpected route");
                    continue;
                }
                let path = dests.iter().find(|x| x.0 == addr).map(|v| v.1).unwrap_or_else(|| {
                    if addr.is_ipv6() {"IPv6"} else if matches!(addr.ip(), IpAddr::V4(ip) if ip.is_private()) {"LAN"} else {"P2P IPv4"}
                });
                return Ok(Some(Link { conn, path: format!("{path} {addr}"), _ep: ep, _v6: v6, _bridges: bridges }));
            }
        }
    }
}

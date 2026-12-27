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
/// Classify the established QUIC peer, not the configured route or a NAT hint.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PathBadge {
    #[default]
    Connecting,
    Lan,
    P2p,
    Relay,
}
impl PathBadge {
    pub(crate) fn from_remote(addr: SocketAddr) -> Self {
        match addr.ip().to_canonical() {
            ip if ip.is_loopback() => Self::Relay,
            IpAddr::V4(ip) if ip.is_private() => Self::Lan,
            // ULA and link-local IPv6 are local routes; global IPv6 is P2P.
            IpAddr::V6(ip) if ip.is_unique_local() || ip.is_unicast_link_local() => Self::Lan,
            _ => Self::P2p,
        }
    }
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Connecting => "连接中",
            Self::Lan => "LAN",
            Self::P2p => "P2P",
            Self::Relay => "Relay",
        }
    }
}
#[test]
fn established_path_badges_distinguish_lan_p2p_and_relay() {
    for (addr, expected) in [
        ("192.168.11.177:49572", "LAN"),
        ("10.1.2.3:4000", "LAN"),
        ("[::ffff:192.168.11.137]:51821", "LAN"),
        ("[fd00::1]:51821", "LAN"),
        ("[fe80::1]:51821", "LAN"),
        ("1.2.3.4:51821", "P2P"),
        ("[2001:4860::1]:51821", "P2P"),
        ("127.0.0.1:51821", "Relay"),
        ("[::1]:51821", "Relay"),
        ("[::ffff:127.0.0.1]:51821", "Relay"),
    ] {
        assert_eq!(PathBadge::from_remote(addr.parse().unwrap()).label(), expected, "{addr}");
    }
    assert_eq!(PathBadge::default().label(), "连接中");
}

impl Drop for Link {
    fn drop(&mut self) {
        self.conn.close(0u32.into(), b"stop")
    }
}
/// IPv4 observation is an optional optimization, not a dependency of a
/// WebSocket relay or of native IPv6. In DNS64-only networks a working
/// coordinator can legitimately have no IPv4 answer whatsoever.
async fn mapping_service<F, I>(route: &str, lookup: F) -> Option<IpAddr>
where
    F: std::future::Future<Output = std::io::Result<I>>,
    I: IntoIterator<Item = SocketAddr>,
{
    if matches!(route, "ws" | "relay") {
        return None;
    }
    lookup
        .await
        .ok()?
        .into_iter()
        .find(|a| a.is_ipv4())
        .map(|a| a.ip())
}

async fn udp_relay_peer(
    addresses: impl IntoIterator<Item = SocketAddr>,
) -> std::io::Result<UdpSocket> {
    let mut addresses: Vec<_> = addresses.into_iter().take(32).collect();
    // Retain the existing IPv4 path on dual-stack hosts; a synthesized AAAA
    // or native IPv6 destination must use an IPv6 socket instead.
    addresses.sort_by_key(|addr| !addr.is_ipv4());
    let mut error =
        std::io::Error::new(std::io::ErrorKind::AddrNotAvailable, "No UDP relay address");
    for address in addresses {
        let bind = if address.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        };
        match UdpSocket::bind(bind).await {
            Ok(socket) => match socket.connect(address).await {
                Ok(()) => return Ok(socket),
                Err(e) => error = e,
            },
            Err(e) => error = e,
        }
    }
    Err(error)
}

async fn websocket_relay(local: UdpSocket, ticket: String, url: &str) -> Result<()> {
    let mut buf = [0; 1600];
    let (mut tunnel, _) = connect_async(url).await?;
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
}
async fn bridge(local: UdpSocket, ep: SocketAddr, ticket: String, ws: bool) -> Result<()> {
    local.connect(ep).await?;
    if ws {
        return websocket_relay(local, ticket, &format!("{URL}/v1/relay")).await;
    }
    anyhow::ensure!(ticket.len() == 64, "无效中继票据");
    let remote = udp_relay_peer(tokio::net::lookup_host((HOST, 9011)).await?).await?;
    let mut beat = tokio::time::interval(Duration::from_secs(3));
    let mut send = [0; 1664];
    let mut buf = [0; 1600];
    send[..64].copy_from_slice(ticket.as_bytes());
    loop {
        tokio::select! {
        _=beat.tick()=>{remote.send(&send[..65]).await?;},
        n=local.recv(&mut send[64..])=>{remote.send(&send[..64+n?]).await?;},
        n=remote.recv(&mut buf)=>{local.send(&buf[..n?]).await?;}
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

// The signed Route candidates describe both ends of the same session. A
// matching private /24 or public gateway is a hint, not proof of LAN access:
// overlapping RFC1918 networks and carrier NAT can also match. Prefer LAN
// briefly, but retain every normal fallback and authenticate every path.
const LAN_HEAD_START_MS: u64 = 350;
// Older peers still retry coordinated handshakes after 420ms. Keep a
// shorter preference window until both ends advertise the extended timing.
const LAN_LEGACY_HEAD_START_MS: u64 = 150;
const LAN_PRIORITY_CAP: &str = "lan-priority-v1.peer.local";
fn lan_priority_delay(hint: u64, peer_cert: &[u8]) -> u64 {
    if peer_cert.windows(LAN_PRIORITY_CAP.len()).any(|b| b == LAN_PRIORITY_CAP.as_bytes()) {
        hint
    } else {
        hint.min(LAN_LEGACY_HEAD_START_MS)
    }
}
fn lan_candidate(a: SocketAddr) -> bool {
    matches!(a.ip(), IpAddr::V4(ip) if ip.is_private() && punch::usable_ipv4(ip))
        && a.port() != 0
}
fn lan_head_start(route: &str, local: &[SocketAddr], peer: &[SocketAddr]) -> u64 {
    if !matches!(route, "auto" | "direct") {
        return 0;
    }
    let same_private_subnet = local.iter().copied().filter(|a| lan_candidate(*a)).any(|a| {
        peer.iter().copied().filter(|b| lan_candidate(*b)).any(|b| {
            match (a.ip(), b.ip()) {
                (IpAddr::V4(a), IpAddr::V4(b)) => a.octets()[..3] == b.octets()[..3],
                _ => false,
            }
        })
    });
    let same_gateway = (local.iter().copied().any(lan_candidate)
        || peer.iter().copied().any(lan_candidate))
        && local.iter().copied().filter(|a| punch::public(*a)).any(|a|
            peer.iter().copied().any(|b| punch::public(b) && a.ip() == b.ip()));
    if same_private_subnet || same_gateway { LAN_HEAD_START_MS } else { 0 }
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
                IpAddr::V4(ip) if punch::usable_ipv4(ip) =>
                {
                    Some(SocketAddr::new(ip.into(), port))
                }
                _ => None,
            }
        })
        .take(20)
        .collect();
    let mapping_host = mapping_service(&r.route, tokio::net::lookup_host((HOST, 9010))).await;
    if let Some(host) = mapping_host {
        addresses.extend(mapping::observe(&sock, host, r, None).await);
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
        && mapping_host.is_some()
        && round == 2
        && observed_ip.is_some()
        && (!own_changed || punch::split_mapping(&addresses))
        && r.kind != Kind::Assist;
    let mut names = vec!["peer.local".to_owned(), LAN_PRIORITY_CAP.to_owned()];
    if can_direct && mapping_host.is_some() {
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
    let lan_delay = lan_priority_delay(lan_head_start(&r.route, &local, &addresses), &peer_der);
    let coordinated = can_direct
        && mapping_host.is_some()
        && mapping::capable(&peer_der)
        && own_changed != peer_changed;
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
            let host = mapping_host.ok_or_else(|| anyhow::anyhow!("缺少 IPv4 映射服务"))?;
            sock = mapping::refresh(r, host, peer, &encoded, &local, state).await?;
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
                && punch::usable_ipv4(ip)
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
    // Prefer a proven LAN handshake over NAT hairpin, external IPv6 and
    // relay candidates. Apply the same absolute deadline to both outgoing
    // and incoming non-LAN authentication, even with an older peer.
    let peer_candidates: Vec<_> = dests.iter().map(|d| d.0).collect();
    note(state, format!("本端 LAN 候选 {:?}；对端 LAN 候选 {:?}，优先窗口 {lan_delay} ms；公网候选 {public:?}，本端发起公网握手 {dial_public}",
        local.iter().copied().filter(|a| lan_candidate(*a)).collect::<Vec<_>>(),
        peer_candidates.iter().copied().filter(|a| lan_candidate(*a)).collect::<Vec<_>>()));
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
                if r.route == "auto" { delay + lan_delay } else { 0 },
            ));
            bridges.spawn(bridge(
                local,
                SocketAddr::from(([127, 0, 0, 1], port)),
                r.ticket.clone(),
                ws,
            ));
        }
    }
    let lan_deadline = tokio::time::Instant::now() + Duration::from_millis(lan_delay);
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
            let start = tokio::time::Instant::now() + Duration::from_millis(delay);
            let start = if lan_candidate(a) { start } else { start.max(lan_deadline) };
            tokio::time::sleep_until(start).await;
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
    let retry = tokio::time::sleep(Duration::from_millis(lan_delay + if rendezvous { 1400 } else { 420 }));
    tokio::pin!(retry);
    loop {
        tokio::select! {
            _= &mut retry,if coordinated&&round<3=>return Ok(None),
            ()=&mut checks,if !public.is_empty()=>{},
            Some(src)=learned.recv()=>{
                note(state,format!("认证应答 {src}"));
                if dial_public{dial(src,0,&mut tasks);}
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
                tasks.spawn(async move{
                    let conn = incoming.await?;
                    if !lan_candidate(address) { tokio::time::sleep_until(lan_deadline).await; }
                    authenticate(conn,false,key,sid,peer).await
                });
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

#[cfg(test)]
mod lan_priority_tests {
    use super::*;
    fn addrs(values: &[&str]) -> Vec<SocketAddr> {
        values.iter().map(|v| v.parse().unwrap()).collect()
    }
    #[test]
    fn same_subnet_is_preferred_even_when_public_mappings_differ() {
        let a = addrs(&["192.168.11.137:1000", "1.2.3.4:2000"]);
        let b = addrs(&["192.168.11.154:1001", "5.6.7.8:2001"]);
        assert_eq!(lan_head_start("auto", &a, &b), LAN_HEAD_START_MS);
        assert_eq!(lan_head_start("auto", &b, &a), LAN_HEAD_START_MS);
    }
    #[test]
    fn symmetric_same_gateway_hairpin_even_if_one_private_candidate_is_missing() {
        let a = addrs(&["192.168.11.137:1000", "1.2.3.4:2000"]);
        let b = addrs(&["1.2.3.4:2001"]);
        assert_eq!(lan_head_start("auto", &a, &b), LAN_HEAD_START_MS);
        assert_eq!(lan_head_start("auto", &b, &a), LAN_HEAD_START_MS);
    }
    #[test]
    fn older_peers_keep_enough_time_for_their_existing_retry_deadline() {
        assert_eq!(lan_priority_delay(LAN_HEAD_START_MS, b"peer.local"), LAN_LEGACY_HEAD_START_MS);
        assert_eq!(lan_priority_delay(LAN_HEAD_START_MS, LAN_PRIORITY_CAP.as_bytes()), LAN_HEAD_START_MS);
        assert_eq!(lan_priority_delay(0, LAN_PRIORITY_CAP.as_bytes()), 0);
    }
    #[test]
    fn cross_network_and_forced_transports_keep_previous_timing() {
        let a = addrs(&["192.168.11.137:1000", "1.2.3.4:2000"]);
        let b = addrs(&["192.168.15.154:1001", "5.6.7.8:2001"]);
        assert_eq!(lan_head_start("auto", &a, &b), 0);
        let b = addrs(&["192.168.11.154:1001", "1.2.3.4:2001"]);
        for route in ["public", "udp", "ws", "relay"] {
            assert_eq!(lan_head_start(route, &a, &b), 0);
        }
        assert_eq!(lan_head_start("direct", &a, &b), LAN_HEAD_START_MS);
    }
}

#[cfg(test)]
mod ipv6_relay_tests {
    use super::*;
    use std::cell::Cell;

    #[tokio::test]
    async fn forced_websocket_never_polls_v4_lookup_and_dns64_without_a_is_ok() {
        let lookups = Cell::new(0);
        let resolver = || async {
            lookups.set(lookups.get() + 1);
            Ok::<_, std::io::Error>(vec!["[64:ff9b::c000:0201]:9010"
                .parse::<SocketAddr>()
                .unwrap()])
        };
        assert_eq!(mapping_service("ws", resolver()).await, None);
        assert_eq!(mapping_service("relay", resolver()).await, None);
        assert_eq!(lookups.get(), 0);
        assert_eq!(mapping_service("auto", resolver()).await, None);
        assert_eq!(lookups.get(), 1);
        assert_eq!(
            mapping_service("auto", async {
                Ok(vec![
                    "[::1]:9010".parse().unwrap(),
                    "192.0.2.1:9010".parse().unwrap(),
                ])
            })
            .await,
            Some("192.0.2.1".parse().unwrap())
        );
        assert_eq!(
            mapping_service("direct", async {
                Err::<Vec<SocketAddr>, _>(std::io::Error::from(std::io::ErrorKind::NotFound))
            })
            .await,
            None
        );
    }
    #[tokio::test]
    async fn relay_datagrams_reach_an_ipv6_only_udp_server() -> Result<()> {
        let server = UdpSocket::bind("[::1]:0").await?;
        let client = udp_relay_peer([server.local_addr()?]).await?;
        anyhow::ensure!(client.peer_addr()?.is_ipv6());
        client.send(b"gdesk-ipv6").await?;
        let mut buf = [0; 128];
        let (n, src) = timeout(Duration::from_secs(2), server.recv_from(&mut buf)).await??;
        anyhow::ensure!(&buf[..n] == b"gdesk-ipv6" && src.is_ipv6());
        server.send_to(b"reply", src).await?;
        let n = timeout(Duration::from_secs(2), client.recv(&mut buf)).await??;
        anyhow::ensure!(&buf[..n] == b"reply");
        Ok(())
    }
    #[tokio::test]
    async fn binary_websocket_relay_works_with_only_ipv6_upstream() -> Result<()> {
        let server = tokio::net::TcpListener::bind("[::1]:0").await?;
        let url = format!("ws://{}/v1/relay", server.local_addr()?);
        let app = UdpSocket::bind("127.0.0.1:0").await?;
        let relay = UdpSocket::bind("127.0.0.1:0").await?;
        relay.connect(app.local_addr()?).await?;
        app.connect(relay.local_addr()?).await?;
        let exchange = async {
            let (tcp, peer) = server.accept().await?;
            anyhow::ensure!(peer.is_ipv6());
            let mut ws = tokio_tungstenite::accept_async(tcp).await?;
            let ticket = ws
                .next()
                .await
                .transpose()?
                .ok_or_else(|| anyhow::anyhow!("missing ticket"))?;
            anyhow::ensure!(ticket.to_text()? == "fixture-ticket");
            app.send(b"datagram").await?;
            let data = ws
                .next()
                .await
                .transpose()?
                .ok_or_else(|| anyhow::anyhow!("missing packet"))?;
            anyhow::ensure!(data.is_binary() && &data.into_data()[..] == b"datagram");
            ws.send(Message::Binary(b"return".to_vec().into())).await?;
            let mut buf = [0; 128];
            let n = app.recv(&mut buf).await?;
            anyhow::ensure!(&buf[..n] == b"return");
            Ok::<(), anyhow::Error>(())
        };
        timeout(Duration::from_secs(3), async {
            tokio::select! {
                result=exchange=>result,
                result=websocket_relay(relay,"fixture-ticket".into(),&url)=>{
                    result?;anyhow::bail!("relay closed before exchange")},
            }
        })
        .await??;
        Ok(())
    }
}

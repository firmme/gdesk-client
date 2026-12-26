//! Demultiplex authenticated connectivity checks and QUIC on one UDP mapping.
use super::*;
use quinn::{
    AsyncUdpSocket, Runtime, UdpPoller,
    udp::{RecvMeta, Transmit},
};
use std::{
    io::{self, IoSliceMut},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    pin::Pin,
    task::{Context, Poll},
};
use tokio::net::UdpSocket;

const MAGIC: &[u8] = b"\x12UH2";
const LENGTH: usize = 4 + 1 + 64 + 128;
type Incoming = (SocketAddr, Vec<u8>);
#[derive(Debug)]
struct Mux {
    io: Arc<dyn AsyncUdpSocket>,
    checks: mpsc::Sender<Incoming>,
}
impl AsyncUdpSocket for Mux {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        self.io.clone().create_io_poller()
    }
    fn try_send(&self, t: &Transmit<'_>) -> io::Result<()> {
        self.io.try_send(t)
    }
    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.io.local_addr()
    }
    fn max_transmit_segments(&self) -> usize {
        self.io.max_transmit_segments()
    }
    fn max_receive_segments(&self) -> usize {
        self.io.max_receive_segments()
    }
    fn may_fragment(&self) -> bool {
        self.io.may_fragment()
    }
    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let n = std::task::ready!(self.io.poll_recv(cx, bufs, meta))?;
        for (buf, m) in bufs.iter().zip(meta.iter_mut()).take(n) {
            if m.len == LENGTH && buf.starts_with(MAGIC) {
                let _ = self.checks.try_send((m.addr, buf[..m.len].to_vec()));
                m.len = 0;
            }
        }
        Poll::Ready(Ok(n))
    }
}
pub fn wrap(sock: UdpSocket) -> Result<(Arc<dyn AsyncUdpSocket>, Checks)> {
    let socket = sock.into_std()?;
    let send = UdpSocket::from_std(socket.try_clone()?)?;
    let io = quinn::TokioRuntime.wrap_udp_socket(socket)?;
    let (tx, rx) = mpsc::channel(64);
    Ok((Arc::new(Mux { io, checks: tx }), Checks { send, rx }))
}
fn packet(key: &SigningKey, sid: &str, kind: u8, nonce: &str) -> Vec<u8> {
    let mut b = MAGIC.to_vec();
    b.push(kind);
    b.extend(nonce.as_bytes());
    b.extend(sign(key, &format!("uh2/{sid}/{kind}/{nonce}")).as_bytes());
    b
}
fn decode<'a>(b: &'a [u8], sid: &str, peer: &str) -> Option<(u8, &'a str)> {
    if b.len() != LENGTH || !b.starts_with(MAGIC) || b[4] > 1 {
        return None;
    }
    let nonce = std::str::from_utf8(&b[5..69]).ok()?;
    if !nonce.bytes().all(|x| x.is_ascii_hexdigit()) {
        return None;
    }
    verify(
        peer,
        &format!("uh2/{sid}/{}/{nonce}", b[4]),
        std::str::from_utf8(&b[69..]).ok()?,
    )
    .ok()?;
    Some((b[4], nonce))
}
/// Exclude synthetic VPN/benchmark addresses (198.18/15), shared
/// carrier/Tailscale space and non-routable special ranges from peer
/// candidates. Apply on both advertised and received candidates, not to
/// coordinator DNS: a user-controlled VPN may legitimately resolve a domain
/// to a synthetic address for its own routing.
pub fn usable_ipv4(ip: Ipv4Addr) -> bool {
    let [a,b,_,_]=ip.octets();
    !ip.is_loopback() && !ip.is_multicast() && !ip.is_unspecified() &&
    !ip.is_link_local() && !ip.is_broadcast() && !ip.is_documentation() &&
    a != 0 && a < 240 && !(a==100 && (64..128).contains(&b)) &&
    !(a==198 && (18..=19).contains(&b))
}
pub fn public(a: SocketAddr) -> bool {
    matches!(a.ip(),IpAddr::V4(ip) if usable_ipv4(ip)&&!ip.is_private()) && a.port()!=0
}
pub fn varying(list: &[SocketAddr]) -> bool {
    let mut it = list.iter().copied().filter(|a| public(*a));
    let Some(a) = it.next() else { return false };
    it.any(|b| a.ip() == b.ip() && a.port() != b.port())
}
// Only infer one next mapping from two consecutive observations on the same IP.
// A prediction may receive a signed probe, never a connection without proof.
fn sequential(list: &[SocketAddr]) -> Option<SocketAddr> {
    let [a, b] = list else { return None };
    if !public(*a)
        || a.ip() != b.ip()
        || a.port().abs_diff(b.port()) != 1
        || a.port().min(b.port()) < 1024
    {
        return None;
    }
    Some(SocketAddr::new(
        a.ip(),
        a.port().max(b.port()).checked_add(1)?,
    ))
}

// A destination-dependent allocator can use unrelated sequences for the two
// observers and for the peer. Negotiate a single bounded rendezvous on retry.
pub const RENDEZVOUS: &str = "rendezvous-v1.peer.local";
const OPENINGS: usize = 256;
// Even and odd source ports may have separate counters.
const STRIDE: u16 = (OPENINGS / 2) as u16;
static RENDEZVOUS_SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

pub fn split_mapping(addrs: &[SocketAddr]) -> bool {
    let mut it = addrs.iter().filter(|a| public(**a));
    matches!((it.next(), it.next(), it.next()), (Some(a), Some(b), None)
        if a.ip() == b.ip() && a.port().abs_diff(b.port()) > 2)
}

// Only run for an online account peer whose address the coordinator observed
// independently. No peer-specified range, service detection, or unauthenticated
// response can enter the candidate list. Keep the winning NAT binding for QUIC.
pub async fn rendezvous(
    socket: &UdpSocket,
    r: &net::Request,
    peer: SocketAddr,
    changing: bool,
    observed_ip: Option<IpAddr>,
) -> Option<UdpSocket> {
    if !public(peer) || Some(peer.ip()) != observed_ip {
        return None;
    }
    let _slot = RENDEZVOUS_SLOT.try_acquire().ok()?;
    let nonce = token();
    let ping = packet(&r.key, &r.sid, 0, &nonce);
    if changing {
        let mut openings = futures_util::stream::FuturesUnordered::new();
        for i in 0..OPENINGS {
            let Ok(s) = UdpSocket::bind("0.0.0.0:0").await else {
                break;
            };
            if s.send_to(&ping, peer).await.is_err() {
                continue;
            }
            openings.push(async move {
                let mut b = [0; LENGTH + 1];
                loop {
                    let (n, src) = s.recv_from(&mut b).await.ok()?;
                    if src == peer && matches!(decode(&b[..n], &r.sid, &r.peer), Some((0, _))) {
                        return Some(s);
                    }
                }
            });
            if i % 32 == 31 {
                tokio::time::sleep(Duration::from_millis(4)).await;
            }
        }
        while let Some(s) = openings.next().await {
            if s.is_some() {
                return s;
            }
        }
    } else {
        // One signed challenge per stratum, with a fresh offset each session.
        // A block of consecutive allocations at the peer spans a stratum.
        let start = 1024 + rand::random::<u16>() % STRIDE;
        let send = async {
            // The other side may receive its signed route a little later.
            tokio::time::sleep(Duration::from_millis(140)).await;
            for (i, port) in (start..=u16::MAX).step_by(STRIDE as usize).enumerate() {
                let _ = socket
                    .send_to(&ping, SocketAddr::new(peer.ip(), port))
                    .await;
                if i % 12 == 11 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
            std::future::pending::<()>().await;
        };
        let receive = async {
            let mut b = [0; LENGTH + 1];
            loop {
                let (n, src) = match socket.recv_from(&mut b).await {
                    Ok(packet) => packet,
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionRefused
                        ) =>
                    {
                        continue;
                    }
                    Err(_) => break,
                };
                if src.ip() == peer.ip() && matches!(decode(&b[..n], &r.sid, &r.peer), Some((0, _)))
                {
                    let _ = socket.send_to(&ping, src).await;
                    break;
                }
            }
        };
        tokio::select! { _ = send => (), _ = receive => () }
    }
    None
}
pub struct Checks {
    send: UdpSocket,
    rx: mpsc::Receiver<Incoming>,
}
impl Checks {
    pub async fn run(
        mut self,
        r: &net::Request,
        mut targets: Vec<SocketAddr>,
        found: mpsc::Sender<SocketAddr>,
    ) {
        if targets.is_empty() {
            return;
        }
        if let Some(next) = sequential(&targets) {
            targets.push(next);
        }
        let nonce = token();
        let ping = packet(&r.key, &r.sid, 0, &nonce);
        let mut tick = tokio::time::interval(Duration::from_millis(65));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut round = 0;
        let mut confirmed = vec![];
        loop {
            tokio::select! {
            _=tick.tick()=>{
            round+=1;
            if round>6&&round%5!=0{continue}
            for a in &targets{let _=self.send.send_to(&ping,*a).await;}
            },
            Some((src,b))=self.rx.recv()=>{
            if !targets.iter().any(|a|a.ip()==src.ip()){continue}
            let Some((kind,n))=decode(&b,&r.sid,&r.peer)else{continue};
            if kind==0{
            let reply=packet(&r.key,&r.sid,1,n);
            let _=self.send.send_to(&reply,src).await;
            if !targets.contains(&src)&&targets.len()<32{
            targets.push(src);let _=self.send.send_to(&ping,src).await;
            }
            }else if n==nonce&&!confirmed.contains(&src){
            confirmed.push(src);let _=found.try_send(src);
            }
            }
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn verify_probe() {
        let k = SigningKey::generate(&mut rand::rngs::OsRng);
        let id = hex::encode(k.verifying_key());
        let n = token();
        let mut b = packet(&k, "session", 1, &n);
        assert_eq!(decode(&b, "session", &id), Some((1, n.as_str())));
        assert!(decode(&b, "other", &id).is_none());
        b[4] = 0;
        assert!(decode(&b, "session", &id).is_none());
    }
    #[test]
    fn split_mapping_is_distinct_from_sequential_and_missing_candidates() {
        let a = |port| SocketAddr::from(([1, 2, 3, 4], port));
        let lan = SocketAddr::from(([192, 168, 1, 10], 1234));
        assert!(split_mapping(&[lan, a(32281), a(6453)]));
        assert!(split_mapping(&[a(6453), a(32281)]));
        assert!(!split_mapping(&[lan, a(3000)]));
        assert!(!split_mapping(&[a(3000), a(3001)]));
        assert!(!split_mapping(&[a(3000), a(3002)]));
        assert!(!split_mapping(&[
            a(3000),
            SocketAddr::from(([1, 2, 3, 5], 8000))
        ]));
        assert!(!split_mapping(&[a(3000), a(4000), a(5000)]));
    }

    #[test]
    fn candidates_exclude_vpn_synthetic_addresses_but_keep_lan() {
        for ip in ["198.18.0.1","198.19.255.254","100.64.0.1","127.0.0.1","169.254.1.1"] {
            let ip:Ipv4Addr=ip.parse().unwrap();
            assert!(!usable_ipv4(ip));
            assert!(!public(SocketAddr::new(ip.into(),12345)));
        }
        let lan:Ipv4Addr="192.168.11.142".parse().unwrap();
        assert!(usable_ipv4(lan));
        assert!(!public(SocketAddr::new(lan.into(),12345)));
        assert!(public("8.8.8.8:12345".parse().unwrap()));
        assert!(!varying(&["198.18.0.1:12345".parse().unwrap(),"198.18.0.1:12346".parse().unwrap()]));
    }

    #[test]
    fn mapping_roles() {
        let a = "1.2.3.4:12345".parse().unwrap();
        assert_eq!(sequential(&[a, a]), None);
        assert_eq!(
            sequential(&["1.2.3.4:12346".parse().unwrap(), a]),
            Some("1.2.3.4:12347".parse().unwrap())
        );
        assert!(!varying(&[a, a]));
        assert!(varying(&[a, "1.2.3.4:12346".parse().unwrap()]));
        assert!(!varying(&[a, "192.168.2.1:12346".parse().unwrap()]));
    }
}

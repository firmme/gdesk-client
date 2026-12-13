//! Demultiplex authenticated connectivity checks and QUIC on one UDP mapping.
use super::*;
use quinn::{
    AsyncUdpSocket, Runtime, UdpPoller,
    udp::{RecvMeta, Transmit},
};
use std::{
    io::{self, IoSliceMut},
    net::{IpAddr, SocketAddr},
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
pub fn public(a: SocketAddr) -> bool {
    matches!(a.ip(),IpAddr::V4(ip) if !ip.is_private()&&!ip.is_loopback()&&!ip.is_multicast()&&!ip.is_unspecified()&&!ip.is_link_local()&&!ip.is_broadcast()&&!(ip.octets()[0]==100&&(64..128).contains(&ip.octets()[1])))
        && a.port() != 0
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

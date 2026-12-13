//! Gather candidates in observer order, independent of UDP reply order.
use super::*;
use std::net::{IpAddr, SocketAddr};
use tokio::net::UdpSocket;
pub const CAP: &str = "mapping-v3.peer.local";
pub fn capable(cert: &[u8]) -> bool {
    cert.windows(CAP.len()).any(|b| b == CAP.as_bytes())
}

pub async fn observe(
    socket: &UdpSocket,
    host: IpAddr,
    r: &net::Request,
    peer: Option<SocketAddr>,
) -> Vec<SocketAddr> {
    let mut seen = [None; 2];
    let mut buf = [0; 256];
    let opening = sign(&r.key, &format!("open/2/{}", r.sid));
    for _ in 0..3 {
        for (i, port) in [9010, 9011].into_iter().enumerate() {
            if i == 1
                && let Some(dest) = peer
            {
                tokio::time::sleep(Duration::from_millis(1)).await;
                let _ = socket.send_to(opening.as_bytes(), dest).await;
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            if seen[i].is_none() {
                let _ = socket
                    .send_to(r.ticket.as_bytes(), SocketAddr::new(host, port))
                    .await;
            }
        }
        let _ = timeout(Duration::from_millis(90), async {
            while seen.contains(&None) {
                let Ok((n, src)) = socket.recv_from(&mut buf).await else {
                    break;
                };
                if src.ip() != host || !(9010..=9011).contains(&src.port()) {
                    continue;
                }
                let Ok(a) = String::from_utf8_lossy(&buf[..n]).parse::<SocketAddr>() else {
                    continue;
                };
                if punch::public(a) {
                    seen[(src.port() - 9010) as usize] = Some(a);
                }
            }
        })
        .await;
        if !seen.contains(&None) {
            break;
        }
    }
    let mut out: Vec<_> = seen.into_iter().flatten().collect();
    out.dedup();
    out
}
// A single missing allocation bracketed by the two confirmed mappings.
// Only a signed return packet can turn this hint into a dialable address.
pub fn middle(observed: &[SocketAddr]) -> Option<SocketAddr> {
    let [a, b] = observed else { return None };
    if !punch::public(*a)
        || a.ip() != b.ip()
        || a.port().min(b.port()) < 1024
        || a.port().abs_diff(b.port()) != 2
    {
        return None;
    }
    Some(SocketAddr::new(a.ip(), a.port().min(b.port()) + 1))
}
pub async fn refresh(
    r: &net::Request,
    host: IpAddr,
    peer: SocketAddr,
    cert: &str,
    local: &[SocketAddr],
    state: &Shared,
) -> Result<UdpSocket> {
    let mut latest = None;
    for _ in 0..2 {
        let sock = UdpSocket::bind("0.0.0.0:0").await?;
        let obs = observe(&sock, host, r, Some(peer)).await;
        let hint = middle(&obs);
        note(state, format!("复测映射 {obs:?}"));
        latest = Some((sock, obs, hint));
        if hint.is_some() {
            break;
        }
    }
    let (sock, obs, hint) = latest.unwrap();
    let port = sock.local_addr()?.port();
    let mut addresses = local
        .iter()
        .copied()
        .filter(|a| !punch::public(*a))
        .map(|mut a| {
            if a.is_ipv4() {
                a.set_port(port)
            }
            a
        })
        .collect::<Vec<_>>();
    addresses.extend(obs);
    addresses.extend(hint);
    let sig = sign(&r.key, &proof(&r.sid, cert, &addresses));
    r.out
        .send(Msg::Route {
            sid: r.sid.clone(),
            cert: cert.into(),
            addresses,
            sig,
        })
        .await?;
    Ok(sock)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_hint() {
        let a = |port| SocketAddr::from(([1, 2, 3, 4], port));
        assert_eq!(middle(&[a(3000), a(3002)]), Some(a(3001)));
        assert_eq!(middle(&[a(3002), a(3000)]), Some(a(3001)));
        for other in [
            a(3000),
            a(3001),
            a(3003),
            SocketAddr::from(([1, 2, 3, 5], 3002)),
        ] {
            assert!(middle(&[a(3000), other]).is_none())
        }
        assert!(middle(&[a(65535), a(1)]).is_none());
    }
}

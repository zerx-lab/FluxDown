//! 最小的 STUN（RFC 8489）Binding 客户端：只取公网映射地址。
//!
//! 没有官方会合节点时，靠它得知数据端口的公网地址，并判断 NAT 是否对每个目标换端口。

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use tokio::net::UdpSocket;
use tokio::time::{Instant, timeout_at};

use crate::cloud::random;

const COOKIE: u32 = 0x2112_A442;
const HEADER: usize = 20;
/// 丢包时各次重发的时刻。
const RESEND: [Duration; 3] = [
    Duration::ZERO,
    Duration::from_millis(400),
    Duration::from_millis(1100),
];
const LIMIT: Duration = Duration::from_millis(2200);

type Transaction = [u8; 12];

const fn request(id: Transaction) -> [u8; HEADER] {
    let [c0, c1, c2, c3] = COOKIE.to_be_bytes();
    let [a, b, c, d, e, f, g, h, i, j, k, l] = id;
    [
        0, 1, 0, 0, c0, c1, c2, c3, a, b, c, d, e, f, g, h, i, j, k, l,
    ]
}

/// 成功应答里的事务编号与映射地址；其他报文返回空。
fn parse(packet: &[u8]) -> Option<(Transaction, SocketAddr)> {
    let (header, mut rest) = packet.split_at_checked(HEADER)?;
    if header[..2] != 0x0101_u16.to_be_bytes() || header[4..8] != COOKIE.to_be_bytes() {
        return None;
    }
    let id: Transaction = header[8..].try_into().ok()?;
    let mut plain = None;
    while let Some((head, tail)) = rest.split_at_checked(4) {
        let kind = u16::from_be_bytes([head[0], head[1]]);
        let len = usize::from(u16::from_be_bytes([head[2], head[3]]));
        let value = tail.get(..len)?;
        match kind {
            0x0020 => return Some((id, address(value, Some(&id))?)),
            // 旧服务只给未混淆的地址。
            0x0001 => plain = address(value, None),
            _ => {}
        }
        rest = tail.get(len.next_multiple_of(4)..).unwrap_or_default();
    }
    Some((id, plain?))
}

fn address(value: &[u8], xor: Option<&Transaction>) -> Option<SocketAddr> {
    let port = u16::from_be_bytes([*value.get(2)?, *value.get(3)?]);
    let mut mask = [0; 16];
    let mut port_mask = 0;
    if let Some(id) = xor {
        mask[..4].copy_from_slice(&COOKIE.to_be_bytes());
        mask[4..].copy_from_slice(id);
        port_mask = 0x2112;
    }
    let ip = match (value.get(1)?, value.get(4..)?) {
        (1, bytes) => {
            let mut raw: [u8; 4] = bytes.get(..4)?.try_into().ok()?;
            raw.iter_mut()
                .zip(mask)
                .for_each(|(byte, mask)| *byte ^= mask);
            IpAddr::V4(Ipv4Addr::from(raw))
        }
        (2, bytes) => {
            let mut raw: [u8; 16] = bytes.get(..16)?.try_into().ok()?;
            raw.iter_mut()
                .zip(mask)
                .for_each(|(byte, mask)| *byte ^= mask);
            IpAddr::V6(Ipv6Addr::from(raw))
        }
        _ => return None,
    };
    Some(SocketAddr::new(ip, port ^ port_mask))
}

/// 一个不关心应答的询问，用来维持 NAT 映射。
pub(crate) const fn keepalive() -> [u8; HEADER] {
    request([0; 12])
}

/// 用同一个套接字询问全部服务，返回它们看到的地址，与 `servers` 同序；没有应答的为空。
pub(crate) async fn survey(socket: &UdpSocket, servers: &[SocketAddr]) -> Vec<Option<SocketAddr>> {
    let start = Instant::now();
    let mut answers = vec![None; servers.len()];
    let ids: Result<Vec<Transaction>, _> = servers.iter().map(|_| random()).collect();
    let Ok(ids) = ids else { return answers };
    let mut buffer = [0; 1500];
    for (round, _) in RESEND.iter().enumerate() {
        for ((answer, server), id) in answers.iter().zip(servers).zip(&ids) {
            if answer.is_none()
                && let Err(error) = socket.send_to(&request(*id), server).await
            {
                tracing::trace!(%error, "a STUN server is unreachable");
            }
        }
        let deadline = start + RESEND.get(round + 1).copied().unwrap_or(LIMIT);
        while answers.iter().any(Option::is_none) {
            let Ok(received) = timeout_at(deadline, socket.recv_from(&mut buffer)).await else {
                break;
            };
            // Windows 会把 ICMP 不可达报告为接收错误。
            let Ok((len, _)) = received else { continue };
            let Some((id, mapped)) = buffer.get(..len).and_then(parse) else {
                continue;
            };
            let at = ids.iter().position(|known| *known == id);
            if let Some(answer) = at.and_then(|at| answers.get_mut(at)) {
                answer.get_or_insert(mapped);
            }
        }
    }
    answers
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn reply(id: Transaction, kind: u16, value: &[u8]) -> Vec<u8> {
        let mut packet = Vec::new();
        packet.extend(0x0101_u16.to_be_bytes());
        packet.extend(u16::try_from(value.len() + 4).unwrap().to_be_bytes());
        packet.extend(COOKIE.to_be_bytes());
        packet.extend(id);
        packet.extend(kind.to_be_bytes());
        packet.extend(u16::try_from(value.len()).unwrap().to_be_bytes());
        packet.extend(value);
        packet
    }

    #[test]
    fn decodes_the_rfc_5769_ipv4_and_ipv6_vectors() {
        let id = *b"\xb7\xe7\xa7\x01\xbc\x34\xd6\x86\xfa\x87\xdf\xae";
        let v4 = reply(id, 0x0020, b"\x00\x01\xa1\x47\xe1\x12\xa6\x43");
        assert_eq!(parse(&v4), Some((id, "192.0.2.1:32853".parse().unwrap())));
        let v6 = reply(
            id,
            0x0020,
            b"\x00\x02\xa1\x47\x01\x13\xa9\xfa\xa5\xd3\xf1\x79\xbc\x25\xf4\xb5\xbe\xd2\xb9\xd9",
        );
        assert_eq!(
            parse(&v6),
            Some((
                id,
                "[2001:db8:1234:5678:11:2233:4455:6677]:32853"
                    .parse()
                    .unwrap()
            ))
        );
    }

    #[test]
    fn refuses_truncated_and_foreign_packets() {
        let id = [7; 12];
        let good = reply(id, 0x0020, b"\x00\x01\xa1\x47\xe1\x12\xa6\x43");
        for len in 0..good.len() {
            assert_eq!(parse(&good[..len]), None, "前 {len} 字节");
        }
        assert_eq!(parse(&request(id)), None, "请求不是应答");
        assert_eq!(parse(&reply(id, 0x0020, b"\x00\x03\x00\x00")), None);
    }

    #[tokio::test]
    async fn one_socket_asks_every_server_and_survives_loss() {
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = server.local_addr().unwrap();
        let silent = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let quiet = silent.local_addr().unwrap();
        tokio::spawn(async move {
            let mut buffer = [0; 100];
            let mut seen = 0;
            loop {
                let (_, from) = server.recv_from(&mut buffer).await.unwrap();
                seen += 1;
                if seen == 1 {
                    continue;
                }
                let id: Transaction = buffer[8..20].try_into().unwrap();
                let SocketAddr::V4(v4) = from else { panic!() };
                let mut value = vec![0, 1];
                value.extend(v4.port().to_be_bytes());
                value.extend(v4.ip().octets());
                server
                    .send_to(&reply(id, 0x0001, &value), from)
                    .await
                    .unwrap();
            }
        });
        let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let answers = survey(&client, &[addr, quiet]).await;
        assert_eq!(answers[0].unwrap(), client.local_addr().unwrap());
        assert_eq!(answers[1], None);
    }
}

//! Name lookup. Desktop installs ask the system resolver. Juno's static binary
//! cannot call getaddrinfo, so that build asks a nameserver over UDP.

use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::path::Path;
use std::time::Duration;

pub fn lookup(host: &str) -> Result<IpAddr, String> {
    if let Ok(ip) = host.parse() {
        return Ok(ip);
    }
    #[cfg(feature = "system-dns")]
    if let Some(ip) = system_lookup(host) {
        return Ok(ip);
    }
    udp_lookup(host)
}

#[cfg(feature = "system-dns")]
fn system_lookup(host: &str) -> Option<IpAddr> {
    use std::net::ToSocketAddrs;
    (host, 0).to_socket_addrs().ok()?.next().map(|addr| addr.ip())
}

fn udp_lookup(host: &str) -> Result<IpAddr, String> {
    let query = query(host);
    let mut last = String::from("no nameserver");
    for server in nameservers() {
        match ask(&server, &query) {
            Ok(ip) => return Ok(ip),
            Err(e) => last = format!("{server}: {e}"),
        }
    }
    Err(format!("could not look up {host}: {last}"))
}

fn nameservers() -> Vec<String> {
    let mut servers = Vec::new();
    if let Ok(text) = std::fs::read_to_string("/etc/resolv.conf") {
        for line in text.lines() {
            let mut words = line.split_whitespace();
            if words.next() == Some("nameserver") {
                if let Some(server) = words.next() {
                    servers.push(server.to_string());
                }
            }
        }
    }
    if servers.is_empty() {
        if Path::new("/data/lucina").is_dir() {
            servers.push("192.168.178.1".into());
        }
        servers.push("1.1.1.1".into());
    }
    servers
}

fn query(host: &str) -> Vec<u8> {
    let mut out = vec![0x4c, 0x4d, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
    for label in host.split('.') {
        out.push(label.len() as u8);
        out.extend(label.as_bytes());
    }
    out.extend([0, 0, 1, 0, 1]); // end, type A, class IN
    out
}

fn ask(server: &str, query: &[u8]) -> Result<IpAddr, String> {
    let sock = UdpSocket::bind("0.0.0.0:0").map_err(|e| e.to_string())?;
    sock.set_read_timeout(Some(Duration::from_secs(3)))
        .map_err(|e| e.to_string())?;
    sock.send_to(query, format!("{server}:53"))
        .map_err(|e| e.to_string())?;
    let mut buf = [0u8; 512];
    let (n, _) = sock.recv_from(&mut buf).map_err(|e| e.to_string())?;
    ipv4_answer(&buf[..n]).ok_or_else(|| "no address".into())
}

fn ipv4_answer(packet: &[u8]) -> Option<IpAddr> {
    if packet.len() < 12 {
        return None;
    }
    let qd = u16::from_be_bytes([packet[4], packet[5]]) as usize;
    let an = u16::from_be_bytes([packet[6], packet[7]]) as usize;
    let mut i = 12;
    for _ in 0..qd {
        i = skip_name(packet, i)?;
        i += 4;
    }
    for _ in 0..an {
        i = skip_name(packet, i)?;
        if i + 10 > packet.len() {
            return None;
        }
        let kind = u16::from_be_bytes([packet[i], packet[i + 1]]);
        let len = u16::from_be_bytes([packet[i + 8], packet[i + 9]]) as usize;
        i += 10;
        if i + len > packet.len() {
            return None;
        }
        if kind == 1 && len == 4 {
            return Some(IpAddr::V4(Ipv4Addr::new(
                packet[i],
                packet[i + 1],
                packet[i + 2],
                packet[i + 3],
            )));
        }
        i += len;
    }
    None
}

fn skip_name(packet: &[u8], mut i: usize) -> Option<usize> {
    let mut hops = 0;
    loop {
        if i >= packet.len() || hops > 16 {
            return None;
        }
        let len = packet[i];
        if len == 0 {
            return Some(i + 1);
        }
        if len & 0xc0 == 0xc0 {
            return Some(i + 2);
        }
        i += 1 + len as usize;
        hops += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_record_is_read() {
        // Header, one question "a", one A answer 1.2.3.4 via a pointer to the name.
        let mut packet = vec![0, 0, 0x81, 0x80, 0, 1, 0, 1, 0, 0, 0, 0, 1, b'a', 0, 0, 1, 0, 1];
        packet.extend([0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 0, 0, 4, 1, 2, 3, 4]);
        assert_eq!(
            ipv4_answer(&packet),
            Some(IpAddr::V4(Ipv4Addr::new(1, 2, 3, 4)))
        );
    }
}

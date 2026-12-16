//! Our own minimal DNS client (RFC 1035 over UDP with EDNS0, TCP fallback on
//! truncation) so the estate can check declared records without a library or
//! a DNS-provider API key. Read-only: it only ever sends queries.

use crate::estate::DnsZone;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, UdpSocket};
use std::time::Duration;

pub const SUPPORTED: &[&str] = &["A", "AAAA", "CNAME", "MX", "NS", "TXT"];

fn qtype(t: &str) -> u16 {
    match t {
        "A" => 1,
        "NS" => 2,
        "CNAME" => 5,
        "MX" => 15,
        "TXT" => 16,
        "AAAA" => 28,
        _ => 0,
    }
}

pub fn resolver() -> Result<SocketAddr, String> {
    if let Ok(r) = std::env::var("TRONK_ESTATE_RESOLVER") {
        return format!("{r}:53")
            .parse()
            .or_else(|_| r.parse())
            .map_err(|_| format!("bad resolver {r}"));
    }
    let conf = std::fs::read_to_string("/etc/resolv.conf")
        .map_err(|e| format!("/etc/resolv.conf: {e}"))?;
    for line in conf.lines() {
        let mut it = line.split_whitespace();
        if it.next() == Some("nameserver") {
            if let Some(ip) = it.next() {
                if let Ok(addr) = ip.parse::<std::net::IpAddr>() {
                    return Ok(SocketAddr::new(addr, 53));
                }
            }
        }
    }
    Err("no nameserver in /etc/resolv.conf (set TRONK_ESTATE_RESOLVER)".into())
}

pub fn build_query(id: u16, name: &str, ty: u16) -> Result<Vec<u8>, String> {
    let mut q = Vec::with_capacity(64);
    q.extend(id.to_be_bytes());
    q.extend([0x01, 0x00]); // RD
    q.extend([0, 1, 0, 0, 0, 0, 0, 1]); // 1 question, 1 additional (OPT)
    for label in name.trim_end_matches('.').split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err(format!("bad DNS name {name}"));
        }
        q.push(label.len() as u8);
        q.extend(label.as_bytes());
    }
    q.push(0);
    q.extend(ty.to_be_bytes());
    q.extend([0, 1]); // IN
                      // EDNS0 OPT: root name, type 41, UDP size 1232, no flags, no options.
    q.extend([0, 0, 41, 0x04, 0xD0, 0, 0, 0, 0, 0, 0]);
    Ok(q)
}

fn read_name(msg: &[u8], mut pos: usize) -> Result<(String, usize), String> {
    let mut labels = Vec::new();
    let mut end = None;
    for _ in 0..128 {
        let len = *msg.get(pos).ok_or("truncated name")? as usize;
        if len == 0 {
            return Ok((
                labels.join(".").to_ascii_lowercase(),
                end.unwrap_or(pos + 1),
            ));
        }
        if len & 0xC0 == 0xC0 {
            let lo = *msg.get(pos + 1).ok_or("truncated pointer")? as usize;
            end.get_or_insert(pos + 2);
            pos = ((len & 0x3F) << 8) | lo;
            continue;
        }
        let label = msg.get(pos + 1..pos + 1 + len).ok_or("truncated label")?;
        labels.push(String::from_utf8_lossy(label).into_owned());
        pos += 1 + len;
    }
    Err("name compression loop".into())
}

fn u16_at(msg: &[u8], p: usize) -> Result<u16, String> {
    msg.get(p..p + 2)
        .map(|b| u16::from_be_bytes([b[0], b[1]]))
        .ok_or_else(|| "truncated".to_string())
}

/// Answers of type `ty` as normalised text, or None for NXDOMAIN/no data.
pub fn parse_response(msg: &[u8], id: u16, ty: u16) -> Result<(bool, Vec<String>), String> {
    if msg.len() < 12 || u16_at(msg, 0)? != id {
        return Err("response id mismatch".into());
    }
    let truncated = msg[2] & 0x02 != 0;
    let rcode = msg[3] & 0x0F;
    if rcode != 0 && rcode != 3 {
        return Err(format!("resolver returned rcode {rcode}"));
    }
    let qd = u16_at(msg, 4)?;
    let an = u16_at(msg, 6)?;
    let mut pos = 12;
    for _ in 0..qd {
        pos = read_name(msg, pos)?.1 + 4;
    }
    let mut out = Vec::new();
    for _ in 0..an {
        let (_, p) = read_name(msg, pos)?;
        let rtype = u16_at(msg, p)?;
        let rdlen = u16_at(msg, p + 8)? as usize;
        let rd = p + 10;
        let data = msg.get(rd..rd + rdlen).ok_or("truncated rdata")?;
        pos = rd + rdlen;
        if rtype != ty {
            continue;
        }
        let text = match rtype {
            1 if rdlen == 4 => Ipv4Addr::new(data[0], data[1], data[2], data[3]).to_string(),
            28 if rdlen == 16 => {
                let mut b = [0u8; 16];
                b.copy_from_slice(data);
                Ipv6Addr::from(b).to_string()
            }
            2 | 5 => read_name(msg, rd)?.0,
            15 => format!("{} {}", u16_at(msg, rd)?, read_name(msg, rd + 2)?.0),
            16 => {
                let mut s = Vec::new();
                let mut i = 0;
                while i < data.len() {
                    let l = data[i] as usize;
                    s.extend(data.get(i + 1..i + 1 + l).ok_or("truncated TXT")?);
                    i += 1 + l;
                }
                String::from_utf8_lossy(&s).into_owned()
            }
            _ => continue,
        };
        out.push(text);
    }
    Ok((truncated, out))
}

fn next_id() -> u16 {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    (n ^ (n >> 16)) as u16 ^ (std::process::id() as u16)
}

pub fn query(server: SocketAddr, name: &str, ty: &str) -> Result<Vec<String>, String> {
    let t = qtype(ty);
    let id = next_id();
    let q = build_query(id, name, t)?;
    let bind = if server.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    };
    let sock = UdpSocket::bind(bind).map_err(|e| e.to_string())?;
    sock.set_read_timeout(Some(Duration::from_secs(3)))
        .map_err(|e| e.to_string())?;
    let mut buf = [0u8; 4096];
    let mut last = String::from("no answer");
    for _ in 0..3 {
        sock.send_to(&q, server).map_err(|e| e.to_string())?;
        match sock.recv_from(&mut buf) {
            Ok((n, from)) if from == server => match parse_response(&buf[..n], id, t) {
                Ok((false, ans)) => return Ok(ans),
                Ok((true, _)) => return query_tcp(server, &q, id, t),
                Err(e) => last = e,
            },
            Ok(_) => last = "reply from unexpected address".into(),
            Err(e) => last = e.to_string(),
        }
    }
    Err(format!("{name} {ty}: {last}"))
}

fn query_tcp(server: SocketAddr, q: &[u8], id: u16, t: u16) -> Result<Vec<String>, String> {
    let mut s =
        TcpStream::connect_timeout(&server, Duration::from_secs(3)).map_err(|e| e.to_string())?;
    s.set_read_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| e.to_string())?;
    let mut framed = (q.len() as u16).to_be_bytes().to_vec();
    framed.extend(q);
    s.write_all(&framed).map_err(|e| e.to_string())?;
    let mut len = [0u8; 2];
    s.read_exact(&mut len).map_err(|e| e.to_string())?;
    let mut msg = vec![0u8; u16::from_be_bytes(len) as usize];
    s.read_exact(&mut msg).map_err(|e| e.to_string())?;
    parse_response(&msg, id, t).map(|(_, a)| a)
}

/// Normalise a declared or observed value so equal records compare equal.
pub fn normalise(ty: &str, v: &str) -> String {
    let v = v.trim();
    match ty {
        "CNAME" | "NS" => v.trim_end_matches('.').to_ascii_lowercase(),
        "MX" => match v.split_once(' ') {
            Some((pref, host)) => format!(
                "{} {}",
                pref.trim(),
                host.trim().trim_end_matches('.').to_ascii_lowercase()
            ),
            None => v.to_ascii_lowercase(),
        },
        "AAAA" => v
            .parse::<Ipv6Addr>()
            .map(|a| a.to_string())
            .unwrap_or_else(|_| v.to_string()),
        _ => v.to_string(),
    }
}

/// Looks up (name, TYPE) and returns the answers as text.
pub type Lookup<'a> = &'a dyn Fn(&str, &str) -> Result<Vec<String>, String>;

pub struct DnsFinding {
    pub name: String,
    pub ty: String,
    pub missing: Vec<String>,
    pub extra: Vec<String>,
    pub error: Option<String>,
}

pub fn check_zone(z: &DnsZone, lookup: Lookup) -> Vec<DnsFinding> {
    let mut groups: Vec<(String, String, Vec<String>)> = Vec::new();
    for (n, ty, v) in &z.records {
        let fqdn = if n == "@" {
            z.zone.clone()
        } else {
            format!("{n}.{}", z.zone)
        };
        let val = normalise(ty, v);
        match groups
            .iter_mut()
            .find(|(gn, gt, _)| *gn == fqdn && gt == ty)
        {
            Some(g) => g.2.push(val),
            None => groups.push((fqdn, ty.clone(), vec![val])),
        }
    }
    let mut out = Vec::new();
    for (fqdn, ty, want) in groups {
        match lookup(&fqdn, &ty) {
            Err(e) => out.push(DnsFinding {
                name: fqdn,
                ty,
                missing: vec![],
                extra: vec![],
                error: Some(e),
            }),
            Ok(have) => {
                let have: Vec<String> = have.iter().map(|h| normalise(&ty, h)).collect();
                let missing: Vec<String> =
                    want.iter().filter(|w| !have.contains(w)).cloned().collect();
                let extra: Vec<String> =
                    have.iter().filter(|h| !want.contains(h)).cloned().collect();
                if !missing.is_empty() || !extra.is_empty() {
                    out.push(DnsFinding {
                        name: fqdn,
                        ty,
                        missing,
                        extra,
                        error: None,
                    });
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(id: u16, qname: &str, rtype: u16, rdatas: &[Vec<u8>]) -> Vec<u8> {
        let mut m = build_query(id, qname, rtype).unwrap();
        m.truncate(m.len() - 11); // drop OPT
        m[2] = 0x81;
        m[3] = 0x80;
        m[6..8].copy_from_slice(&(rdatas.len() as u16).to_be_bytes());
        m[10..12].copy_from_slice(&[0, 0]);
        for rd in rdatas {
            m.extend([0xC0, 12]); // pointer to the question name
            m.extend(rtype.to_be_bytes());
            m.extend([0, 1, 0, 0, 1, 0]);
            m.extend((rd.len() as u16).to_be_bytes());
            m.extend(rd);
        }
        m
    }

    #[test]
    fn parses_txt_mx_a_with_compression() {
        let txt = answer(
            7,
            "_dmarc.example.test",
            16,
            &[[&[5u8][..], b"v=DMA", &[3u8], b"RC1"].concat()],
        );
        assert_eq!(
            parse_response(&txt, 7, 16).unwrap(),
            (false, vec!["v=DMARC1".to_string()])
        );

        // MX exchange compressed back to the question name.
        let mx = answer(
            9,
            "example.test",
            15,
            &[vec![0, 10, 2, b'm', b'x', 0xC0, 12]],
        );
        assert_eq!(
            parse_response(&mx, 9, 15).unwrap().1,
            vec!["10 mx.example.test"]
        );

        let a = answer(3, "example.test", 1, &[vec![192, 0, 2, 1]]);
        assert_eq!(parse_response(&a, 3, 1).unwrap().1, vec!["192.0.2.1"]);
        assert!(
            parse_response(&a, 4, 1).is_err(),
            "id mismatch must be rejected"
        );
    }

    #[test]
    fn pointer_loops_fail() {
        let mut m = answer(1, "a.test", 1, &[vec![1, 2, 3, 4]]);
        let at = m.len() - 16; // the answer's name pointer
        m[at] = 0xC0;
        m[at + 1] = at as u8; // points at itself
        assert!(parse_response(&m, 1, 1).is_err());
    }

    #[test]
    fn zone_comparison() {
        let z = DnsZone {
            zone: "example.test".into(),
            records: vec![
                ("@".into(), "MX".into(), "10 MX.Example.test.".into()),
                ("_dmarc".into(), "TXT".into(), "v=DMARC1; p=none".into()),
            ],
        };
        let lookup = |n: &str, t: &str| -> Result<Vec<String>, String> {
            Ok(match (n, t) {
                ("example.test", "MX") => vec!["10 mx.example.test".into()],
                ("_dmarc.example.test", "TXT") => vec!["v=DMARC1; p=quarantine".into()],
                _ => vec![],
            })
        };
        let f = check_zone(&z, &lookup);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].name, "_dmarc.example.test");
        assert_eq!(f[0].missing, vec!["v=DMARC1; p=none"]);
        assert_eq!(f[0].extra, vec!["v=DMARC1; p=quarantine"]);
    }
}

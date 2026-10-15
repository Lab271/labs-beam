// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! A one-shot mDNS `A` query (RFC 6762 section 5.1), for the remote
//! keyboard's `.local` name when the OS resolver does not answer it (#5).
//!
//! Hand-rolled rather than a crate: the ESP32 calls itself `space_keyboard`,
//! and the underscore is not a valid host label. Here a label is just bytes,
//! so nothing rejects it. The query goes from an ephemeral port, which makes
//! it a "legacy unicast" query: responders answer straight back to that port,
//! so nothing has to bind 5353 next to the OS's own responder.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::time::{Duration, Instant};

pub const GROUP: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(224, 0, 0, 251), 5353);

const TYPE_A: u16 = 1;
const CLASS_IN: u16 = 1;
/// The top bit of QCLASS asks for a unicast answer (RFC 6762 section 5.4).
const UNICAST_RESPONSE: u16 = 0x8000;
/// Send the query again after this long if nothing has answered: Wi-Fi drops
/// multicast more readily than unicast.
const RESEND_AFTER: Duration = Duration::from_millis(300);

/// A DNS query for the `A` record of `name`, or `None` if `name` cannot be
/// encoded (an empty or over-long label, or over 255 bytes in all).
pub fn build_query(id: u16, name: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(18 + name.len());
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(&[0, 0]); // flags: a standard query
    out.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, 0]); // 1 question
    let name = name.strip_suffix('.').unwrap_or(name);
    for label in name.split('.') {
        let len = u8::try_from(label.len()).ok().filter(|&l| (1..=63).contains(&l))?;
        out.push(len);
        out.extend_from_slice(label.as_bytes());
    }
    out.push(0);
    if out.len() - 12 > 255 {
        return None;
    }
    out.extend_from_slice(&TYPE_A.to_be_bytes());
    out.extend_from_slice(&(CLASS_IN | UNICAST_RESPONSE).to_be_bytes());
    Some(out)
}

/// Reads the (possibly compressed) name at `pos`. Returns it lower-cased and
/// dot-joined, and the position just past it in the record.
fn read_name(packet: &[u8], mut pos: usize) -> Option<(String, usize)> {
    let mut name = String::new();
    let mut end = None;
    // A pointer must go backwards from where it sits, but labels can run
    // forwards past its target, so a forward run plus a backward pointer
    // can still loop. The cap on steps is what ends that.
    for _ in 0..128 {
        let len = *packet.get(pos)?;
        match len {
            0 => return Some((name, end.unwrap_or(pos + 1))),
            l if l & 0xC0 == 0xC0 => {
                let target = usize::from(u16::from_be_bytes([l & 0x3F, *packet.get(pos + 1)?]));
                if target >= pos {
                    return None;
                }
                end.get_or_insert(pos + 2);
                pos = target;
            }
            l if l & 0xC0 == 0 => {
                let label = packet.get(pos + 1..pos + 1 + usize::from(l))?;
                if !name.is_empty() {
                    name.push('.');
                }
                name.extend(label.iter().map(|&b| char::from(b.to_ascii_lowercase())));
                pos += 1 + usize::from(l);
            }
            _ => return None,
        }
    }
    None
}

fn u16_at(packet: &[u8], pos: usize) -> Option<u16> {
    packet.get(pos..pos + 2).map(|b| u16::from_be_bytes([b[0], b[1]]))
}

/// The first `A` record for `name` (case-insensitive) in a DNS response, from
/// any section: some responders put it with the additional records.
pub fn parse_answer(packet: &[u8], name: &str) -> Option<Ipv4Addr> {
    let flags = u16_at(packet, 2)?;
    if flags & 0x8000 == 0 || flags & 0x000F != 0 {
        return None; // a query, or an error response
    }
    let questions = u16_at(packet, 4)?;
    let records: u32 = [6, 8, 10].iter().map(|&i| u16_at(packet, i).map(u32::from)).sum::<Option<u32>>()?;
    let want = name.strip_suffix('.').unwrap_or(name).to_ascii_lowercase();
    let mut pos = 12;
    for _ in 0..questions {
        pos = read_name(packet, pos)?.1 + 4;
    }
    for _ in 0..records {
        let (owner, after) = read_name(packet, pos)?;
        let rtype = u16_at(packet, after)?;
        let class = u16_at(packet, after + 2)? & !UNICAST_RESPONSE; // the cache-flush bit
        let len = usize::from(u16_at(packet, after + 8)?);
        let data = packet.get(after + 10..after + 10 + len)?;
        if rtype == TYPE_A && class == CLASS_IN && owner == want && len == 4 {
            return Some(Ipv4Addr::new(data[0], data[1], data[2], data[3]));
        }
        pos = after + 10 + len;
    }
    None
}

/// The address in a datagram that arrived on the query's socket, if it is a
/// believable answer to our query. Anything on the LAN can send to that port,
/// and the answer decides where the API key goes, so the reply must echo the
/// query's ID (legacy unicast answers do, RFC 6762 section 6.7) and come
/// from the port the query went to (5353).
fn accept(packet: &[u8], from: SocketAddr, id: u16, dest_port: u16, name: &str) -> Option<Ipv4Addr> {
    if from.port() != dest_port || u16_at(packet, 0)? != id {
        return None;
    }
    parse_answer(packet, name)
}

/// Asks `dest` (the mDNS group, or a stand-in in tests) for `name`'s IPv4
/// address and waits up to `wait` for an answer, sending the query twice.
pub fn query_to(name: &str, dest: SocketAddr, wait: Duration) -> Result<Ipv4Addr, String> {
    // Not cryptographic: it only has to differ between runs.
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
    let id = ((nanos >> 8) ^ std::process::id()) as u16;
    let query = build_query(id, name).ok_or_else(|| format!("{name} is not a DNS name"))?;
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).map_err(|e| format!("bind: {e}"))?;
    // RFC 6762 section 11: 255, so a responder knows the query is link-local.
    let _ = socket.set_multicast_ttl_v4(255);
    let start = Instant::now();
    let mut sends = 0;
    // Big enough for a jumbo frame: on Windows a datagram larger than the
    // buffer is an error (WSAEMSGSIZE), not a truncation.
    let mut buf = vec![0u8; 9000];
    loop {
        let elapsed = start.elapsed();
        if elapsed >= wait {
            return Err(format!("no answer in {} ms", wait.as_millis()));
        }
        if sends < 2 && elapsed >= RESEND_AFTER * sends {
            socket.send_to(&query, dest).map_err(|e| format!("send: {e}"))?;
            sends += 1;
        }
        let next = if sends < 2 { RESEND_AFTER * sends } else { wait };
        let timeout = next.min(wait).saturating_sub(start.elapsed()).max(Duration::from_millis(1));
        socket.set_read_timeout(Some(timeout)).map_err(|e| format!("socket: {e}"))?;
        match socket.recv_from(&mut buf) {
            Ok((n, from)) => {
                if let Some(ip) = accept(&buf[..n], from, id, dest.port(), name) {
                    return Ok(ip);
                }
            }
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            // Windows reports an ICMP "port unreachable" from an earlier send
            // as an error on the next receive; it says nothing about this one.
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
            // WSAEMSGSIZE: an oversize datagram, dropped; keep listening.
            Err(e) if cfg!(windows) && e.raw_os_error() == Some(10040) => {}
            Err(e) => return Err(format!("receive: {e}")),
        }
    }
}

/// Asks the local network for `name`'s IPv4 address over mDNS.
pub fn query(name: &str, wait: Duration) -> Result<Ipv4Addr, String> {
    query_to(name, SocketAddr::V4(GROUP), wait)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A response as an ESP32 sends it: the question echoed, then the answer
    /// with its name compressed to a pointer at the question.
    fn response(name: &str, ip: [u8; 4]) -> Vec<u8> {
        let mut p = build_query(7, name).unwrap();
        p[2] = 0x84; // response, authoritative
        p[7] = 1; // one answer
        p.extend_from_slice(&[0xC0, 12]); // name: pointer to the question's
        p.extend_from_slice(&[0, 1, 0x80, 1, 0, 0, 0, 120, 0, 4]); // A, IN + cache flush, TTL 120, 4 bytes
        p.extend_from_slice(&ip);
        p
    }

    #[test]
    fn builds_a_query_with_the_underscore_kept() {
        let q = build_query(0x1234, "space_keyboard.local").unwrap();
        let mut want = vec![0x12, 0x34, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 14];
        want.extend_from_slice(b"space_keyboard");
        want.push(5);
        want.extend_from_slice(b"local");
        want.extend_from_slice(&[0, 0, 1, 0x80, 1]);
        assert_eq!(q, want);
        assert_eq!(build_query(0, "space_keyboard.local."), build_query(0, "space_keyboard.local"));
    }

    #[test]
    fn refuses_names_dns_cannot_carry() {
        assert_eq!(build_query(0, ""), None);
        assert_eq!(build_query(0, "a..local"), None);
        assert_eq!(build_query(0, &format!("{}.local", "x".repeat(64))), None);
        let long = vec!["x".repeat(60); 5].join(".");
        assert_eq!(build_query(0, &long), None);
    }

    #[test]
    fn parses_a_compressed_answer_case_insensitively() {
        let p = response("space_keyboard.local", [10, 0, 0, 7]);
        assert_eq!(parse_answer(&p, "space_keyboard.local"), Some(Ipv4Addr::new(10, 0, 0, 7)));
        assert_eq!(parse_answer(&p, "Space_Keyboard.LOCAL"), Some(Ipv4Addr::new(10, 0, 0, 7)));
        assert_eq!(parse_answer(&p, "other.local"), None);
    }

    #[test]
    fn finds_the_record_in_the_additional_section_without_a_question() {
        // A multicast-style answer: no question, an SRV-ish record first,
        // then the A record in the additional section.
        let mut p = vec![0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 1];
        p.extend_from_slice(b"\x03kbd\x05local\x00");
        p.extend_from_slice(&[0, 16, 0, 1, 0, 0, 0, 120, 0, 2, 1, b'x']); // TXT
        p.extend_from_slice(&[0xC0, 12, 0, 1, 0, 1, 0, 0, 0, 120, 0, 4, 192, 168, 1, 9]);
        assert_eq!(parse_answer(&p, "kbd.local"), Some(Ipv4Addr::new(192, 168, 1, 9)));
    }

    #[test]
    fn ignores_queries_errors_and_garbage() {
        assert_eq!(parse_answer(&build_query(0, "kbd.local").unwrap(), "kbd.local"), None);
        let mut err = response("kbd.local", [1, 2, 3, 4]);
        err[3] = 3; // NXDOMAIN
        assert_eq!(parse_answer(&err, "kbd.local"), None);
        let ok = response("kbd.local", [1, 2, 3, 4]);
        for n in 0..ok.len() {
            assert_eq!(parse_answer(&ok[..n], "kbd.local"), None, "truncated at {n}");
        }
        // A pointer to itself must not loop.
        let mut lp = vec![0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0xC0, 12];
        lp.extend_from_slice(&[0, 1, 0, 1, 0, 0, 0, 0, 0, 4, 1, 2, 3, 4]);
        assert_eq!(parse_answer(&lp, "kbd.local"), None);
        // Nor a forward label followed by a pointer back to it.
        let mut fw = vec![0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, b'a', 0xC0, 12];
        fw.extend_from_slice(&[0, 1, 0, 1, 0, 0, 0, 0, 0, 4, 1, 2, 3, 4]);
        assert_eq!(parse_answer(&fw, "kbd.local"), None);
    }

    #[test]
    fn skips_an_aaaa_record_for_the_same_name() {
        let mut p = vec![0, 0, 0x84, 0, 0, 0, 0, 2, 0, 0, 0, 0];
        p.extend_from_slice(b"\x03kbd\x05local\x00");
        p.extend_from_slice(&[0, 28, 0, 1, 0, 0, 0, 120, 0, 16]);
        p.extend_from_slice(&[0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
        p.extend_from_slice(&[0xC0, 12, 0, 1, 0, 1, 0, 0, 0, 120, 0, 4, 10, 1, 1, 1]);
        assert_eq!(parse_answer(&p, "kbd.local"), Some(Ipv4Addr::new(10, 1, 1, 1)));
    }

    /// A loopback stand-in for a responder: drops the first query (a lost
    /// multicast), answers the resend from the same id.
    #[test]
    fn resends_and_takes_the_answer_from_a_responder() {
        let responder = UdpSocket::bind("127.0.0.1:0").unwrap();
        let dest = responder.local_addr().unwrap();
        std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            let _ = responder.recv_from(&mut buf).unwrap();
            let (n, from) = responder.recv_from(&mut buf).unwrap();
            let mut answer = response("space_keyboard.local", [10, 0, 0, 7]);
            answer[..2].copy_from_slice(&buf[..2]);
            assert_eq!(&buf[12..n - 4], &answer[12..n - 4], "the question");
            responder.send_to(&answer, from).unwrap();
        });
        let ip = query_to("space_keyboard.local", dest, Duration::from_secs(2)).unwrap();
        assert_eq!(ip, Ipv4Addr::new(10, 0, 0, 7));
    }

    #[test]
    fn accepts_only_an_answer_with_our_id_from_the_queried_port() {
        let p = response("kbd.local", [10, 0, 0, 7]); // id 7
        let from = |port| SocketAddr::from(([10, 0, 0, 7], port));
        assert_eq!(accept(&p, from(5353), 7, 5353, "kbd.local"), Some(Ipv4Addr::new(10, 0, 0, 7)));
        assert_eq!(accept(&p, from(5353), 8, 5353, "kbd.local"), None, "wrong id");
        assert_eq!(accept(&p, from(40000), 7, 5353, "kbd.local"), None, "wrong port");
        assert_eq!(accept(&p[..1], from(5353), 7, 5353, "kbd.local"), None, "too short for an id");
    }

    /// A spoofer that answers first, from the wrong port and with the wrong
    /// id, loses to the real responder.
    #[test]
    fn ignores_spoofed_replies_and_waits_for_the_real_one() {
        let responder = UdpSocket::bind("127.0.0.1:0").unwrap();
        let spoofer = UdpSocket::bind("127.0.0.1:0").unwrap();
        let dest = responder.local_addr().unwrap();
        std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            let (_, from) = responder.recv_from(&mut buf).unwrap();
            let mut fake = response("space_keyboard.local", [6, 6, 6, 6]);
            fake[..2].copy_from_slice(&buf[..2]);
            spoofer.send_to(&fake, from).unwrap(); // right id, wrong port
            fake[0] ^= 0xFF;
            responder.send_to(&fake, from).unwrap(); // right port, wrong id
            let mut real = response("space_keyboard.local", [10, 0, 0, 7]);
            real[..2].copy_from_slice(&buf[..2]);
            responder.send_to(&real, from).unwrap();
        });
        let ip = query_to("space_keyboard.local", dest, Duration::from_secs(2)).unwrap();
        assert_eq!(ip, Ipv4Addr::new(10, 0, 0, 7));
    }

    #[test]
    fn gives_up_after_the_wait() {
        let silent = UdpSocket::bind("127.0.0.1:0").unwrap();
        let start = Instant::now();
        let err = query_to("kbd.local", silent.local_addr().unwrap(), Duration::from_millis(400)).unwrap_err();
        assert_eq!(err, "no answer in 400 ms");
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    /// Against a real responder. Advertise a name first, for example on macOS:
    /// `dns-sd -P space_keyboard _http._tcp local 80 space_keyboard.local 10.0.0.7`
    /// then `BEAM_MDNS_NAME=space_keyboard.local BEAM_MDNS_IP=10.0.0.7 cargo test live_mdns -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs a name advertised on the local network"]
    fn live_mdns() {
        let name = std::env::var("BEAM_MDNS_NAME").unwrap_or_else(|_| "space_keyboard.local".into());
        let start = Instant::now();
        let ip = query(&name, Duration::from_secs(1));
        println!("{name} -> {ip:?} in {:?}", start.elapsed());
        if let Ok(want) = std::env::var("BEAM_MDNS_IP") {
            assert_eq!(ip, Ok(want.parse().unwrap()));
        } else {
            assert!(ip.is_ok());
        }
    }
}

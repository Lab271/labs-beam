// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271
//! The remote keyboard (ADR 0040): PageUp/Left and PageDown/Right on the wall
//! become `GET http://<host>/left|right` with an `X-API-Key`, and the ESP32
//! taps PageUp/PageDown on the presenter's laptop.
//!
//! Electron sent these from the main process because a `file://` renderer
//! fetch with a custom header needs a CORS preflight the device never
//! answers. Here there is no browser and no preflight: one worker thread
//! sends presses in order, with Electron's 2 s timeout and no retry. A
//! press is a slide change, so a late retry would be a wrong one.
//!
//! `.local` names go to the OS resolver first. Chromium resolved them itself
//! and Windows may not, least of all `space_keyboard`, whose underscore is
//! not a valid host label (#5). So when the OS cannot resolve an `http`
//! `.local` host within [`OS_BUDGET`], the worker asks over mDNS itself
//! (`mdns.rs`), sends the press to that IP with the original `Host` header,
//! and keeps the address for [`MDNS_TTL`]. A press that fails on an address
//! from mDNS marks it stale, and the next press asks mDNS again. Any other
//! host (an IP, a non-`.local` name, `https`) goes to ureq as it always did.

use std::collections::HashMap;
use std::net::{Ipv4Addr, ToSocketAddrs};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use jiff::ZonedDateTime;

use crate::filelog::{log_info, log_warn};

const TIMEOUT: Duration = Duration::from_secs(2);
/// How long the OS resolver gets for a `.local` name before mDNS is asked.
const OS_BUDGET: Duration = Duration::from_secs(1);
/// How long an mDNS query waits for an answer (the query is sent twice).
const MDNS_WAIT: Duration = Duration::from_secs(1);
/// How long an address from mDNS is used without asking again: the TTL the
/// ESP32's mDNS stack gives its `A` record. Legacy unicast answers carry a
/// TTL capped at 10 s (RFC 6762 section 6.7), too short to be useful, so
/// that one is ignored; a failed press re-resolves early anyway.
const MDNS_TTL: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
}

impl Direction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
        }
    }
}

/// The outcome of the last press, for the status line. In memory only.
#[derive(Debug, Clone, PartialEq)]
pub struct Last {
    pub ok: bool,
    pub direction: Direction,
    pub status: Option<u16>,
    pub error: Option<String>,
    pub at: ZonedDateTime,
}

/// The URL a press goes to. A bare name gets `.local`, decided on the host
/// as typed, BEFORE a scheme is added: Electron once prefixed `http://`
/// first, after which "no dot, no colon" never held (#334).
pub fn url(host: &str, direction: Direction) -> Option<String> {
    let h = host.trim();
    if h.is_empty() {
        return None;
    }
    let (scheme, after) = ["http://", "https://"].iter()
        .find_map(|s| h.get(..s.len()).filter(|p| p.eq_ignore_ascii_case(s)).map(|p| (p, &h[s.len()..])))
        .unwrap_or(("http://", h));
    let (name, rest) = after.find('/').map_or((after, ""), |i| after.split_at(i));
    let suffix = if name.contains(['.', ':']) || name.eq_ignore_ascii_case("localhost") { "" } else { ".local" };
    Some(format!("{scheme}{name}{suffix}{}/{}", rest.trim_end_matches('/'), direction.as_str()))
}

/// An `http` URL whose host is a `.local` name: the only kind that may fall
/// back to mDNS. `https` is left out, since a certificate is never for an IP.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LocalTarget {
    /// The name as typed, for the cache and the log.
    host: String,
    port: u16,
    /// What the `Host` header would have been, port included if typed.
    host_header: String,
}

fn local_target(url: &str) -> Option<LocalTarget> {
    let uri: ureq::http::Uri = url.parse().ok()?;
    if !uri.scheme_str()?.eq_ignore_ascii_case("http") {
        return None;
    }
    let host = uri.host()?;
    let is_local = host.len() > ".local".len()
        && host.get(host.len() - ".local".len()..).is_some_and(|s| s.eq_ignore_ascii_case(".local"));
    if !is_local {
        return None;
    }
    let host_header = uri.port_u16().map_or_else(|| host.to_owned(), |p| format!("{host}:{p}"));
    Some(LocalTarget { host: host.to_owned(), port: uri.port_u16().unwrap_or(80), host_header })
}

/// `url` with its host replaced by `ip`, path and query kept.
fn via_ip(url: &str, ip: Ipv4Addr) -> Option<String> {
    let uri: ureq::http::Uri = url.parse().ok()?;
    let port = uri.port_u16().map(|p| format!(":{p}")).unwrap_or_default();
    let path = uri.path_and_query().map_or("/", |p| p.as_str());
    Some(format!("http://{ip}{port}{path}"))
}

/// What the worker knows about a `.local` name from earlier presses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cached {
    /// Never needed mDNS: try the OS first.
    Unknown,
    /// mDNS answered within [`MDNS_TTL`] and the address has not failed.
    Fresh(Ipv4Addr),
    /// Needed mDNS before, but the answer is old or failed. The OS could
    /// not resolve the name then, so ask mDNS first.
    Stale,
}

#[derive(Default)]
struct Cache {
    /// Name (lower-cased) -> address and when it stops being fresh; `None`
    /// once a press to it failed.
    entries: HashMap<String, (Ipv4Addr, Option<Instant>)>,
}

impl Cache {
    fn lookup(&self, host: &str, now: Instant) -> Cached {
        match self.entries.get(&host.to_ascii_lowercase()) {
            None => Cached::Unknown,
            Some(&(ip, Some(until))) if now < until => Cached::Fresh(ip),
            Some(_) => Cached::Stale,
        }
    }

    fn put(&mut self, host: &str, ip: Ipv4Addr, now: Instant) {
        self.entries.insert(host.to_ascii_lowercase(), (ip, Some(now + MDNS_TTL)));
    }

    /// A press to the address failed: still "needs mDNS", but ask again.
    fn expire(&mut self, host: &str) {
        if let Some(entry) = self.entries.get_mut(&host.to_ascii_lowercase()) {
            entry.1 = None;
        }
    }

    /// The OS resolves the name after all.
    fn forget(&mut self, host: &str) {
        self.entries.remove(&host.to_ascii_lowercase());
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Os,
    Mdns,
}

/// Which resolvers to try, in order; none when the cache answers.
fn plan(cached: Cached) -> &'static [Step] {
    match cached {
        Cached::Fresh(_) => &[],
        Cached::Unknown => &[Step::Os, Step::Mdns],
        Cached::Stale => &[Step::Mdns, Step::Os],
    }
}

/// Where a press to a `.local` host goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Route {
    /// The OS resolves the name: send the URL unchanged.
    Os,
    /// Send to this address, with the original `Host` header.
    Ip(Ipv4Addr),
}

/// Resolves `target` through the cache, the OS resolver and mDNS, logging
/// each step. The resolvers are passed in so the order is testable offline.
fn route(
    cache: &mut Cache,
    target: &LocalTarget,
    now: Instant,
    os: impl Fn(&str, u16) -> Result<(), String>,
    mdns: impl Fn(&str) -> Result<Ipv4Addr, String>,
) -> Result<Route, String> {
    let host = &target.host;
    let cached = cache.lookup(host, now);
    if let Cached::Fresh(ip) = cached {
        return Ok(Route::Ip(ip));
    }
    let mut errors = Vec::new();
    for step in plan(cached) {
        match step {
            Step::Os => match os(host, target.port) {
                Ok(()) => {
                    if cached == Cached::Stale {
                        log_info!("[RemoteKey] {host}: the OS resolver answers now; not using mDNS");
                    }
                    cache.forget(host);
                    return Ok(Route::Os);
                }
                Err(e) => {
                    log_info!("[RemoteKey] {host}: OS resolver failed ({e})");
                    errors.push(format!("OS: {e}"));
                }
            },
            Step::Mdns => {
                let start = Instant::now();
                log_info!("[RemoteKey] {host}: asking mDNS");
                match mdns(host) {
                    Ok(ip) => {
                        log_info!("[RemoteKey] {host}: mDNS -> {ip} in {} ms; using it for {} s",
                            start.elapsed().as_millis(), MDNS_TTL.as_secs());
                        cache.put(host, ip, now);
                        return Ok(Route::Ip(ip));
                    }
                    Err(e) => {
                        log_warn!("[RemoteKey] {host}: mDNS failed ({e})");
                        errors.push(format!("mDNS: {e}"));
                    }
                }
            }
        }
    }
    Err(format!("cannot resolve {host} ({})", errors.join("; ")))
}

/// Whether the OS resolver finds `host` within `budget`. A lookup still
/// running after that finishes on its own thread, unwatched.
fn os_resolves(host: &str, port: u16, budget: Duration) -> Result<(), String> {
    let (tx, rx) = mpsc::sync_channel(1);
    let addr = (host.to_owned(), port);
    std::thread::Builder::new()
        .name("remote-key-dns".into())
        .spawn(move || {
            let _ = tx.send(addr.to_socket_addrs().map(|mut a| a.next().is_some()));
        })
        .map_err(|e| e.to_string())?;
    match rx.recv_timeout(budget) {
        Ok(Ok(true)) => Ok(()),
        Ok(Ok(false)) => Err("no addresses".into()),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err(format!("no answer in {} ms", budget.as_millis())),
    }
}

/// One press. `host` overrides the `Host` header, for a URL rewritten to an IP.
fn get(agent: &ureq::Agent, url: &str, host: Option<&str>, api_key: &str) -> Result<ureq::http::Response<ureq::Body>, ureq::Error> {
    let req = agent.get(url).header("X-API-Key", api_key);
    match host {
        Some(h) => req.header("Host", h).call(),
        None => req.call(),
    }
}

struct Press {
    url: String,
    api_key: String,
    direction: Direction,
}

/// Sends presses on a worker thread; results come back through `poll`.
pub struct Sender {
    tx: mpsc::Sender<Press>,
    rx: mpsc::Receiver<Last>,
}

impl Sender {
    pub fn new(repaint: impl Fn() + Send + 'static) -> Self {
        let (tx, jobs) = mpsc::channel::<Press>();
        let (done, rx) = mpsc::channel();
        std::thread::Builder::new().name("remote-key".into()).spawn(move || {
            let agent: ureq::Agent = ureq::Agent::config_builder()
                .timeout_global(Some(TIMEOUT))
                .http_status_as_error(false)
                .build()
                .into();
            let mut cache = Cache::default();
            for p in jobs {
                let target = local_target(&p.url);
                let routed = match &target {
                    None => Ok(Route::Os),
                    Some(t) => route(&mut cache, t, Instant::now(),
                        |h, port| os_resolves(h, port, OS_BUDGET), |h| crate::mdns::query(h, MDNS_WAIT)),
                };
                let via = match (routed, &target) {
                    (Ok(Route::Ip(ip)), Some(t)) => via_ip(&p.url, ip).map(|u| (u, ip, t)),
                    (Ok(_), _) => None,
                    (Err(e), _) => {
                        log_warn!("[RemoteKey] {} failed: {e}", p.url);
                        let last = Last { ok: false, direction: p.direction, status: None, error: Some(e), at: ZonedDateTime::now() };
                        if done.send(last).is_err() {
                            break;
                        }
                        repaint();
                        continue;
                    }
                };
                let result = match &via {
                    None => get(&agent, &p.url, None, &p.api_key),
                    Some((u, _, t)) => get(&agent, u, Some(&t.host_header), &p.api_key),
                };
                let shown = match &via {
                    None => p.url.clone(),
                    Some((_, ip, _)) => format!("{} via {ip}", p.url),
                };
                let last = match result {
                    Ok(r) => {
                        let status = r.status().as_u16();
                        Last { ok: r.status().is_success(), direction: p.direction, status: Some(status), error: None, at: ZonedDateTime::now() }
                    }
                    Err(e) => Last { ok: false, direction: p.direction, status: None, error: Some(e.to_string()), at: ZonedDateTime::now() },
                };
                match (&last.status, &last.error) {
                    (Some(s), _) if last.ok => log_info!("[RemoteKey] {shown} -> HTTP {s}"),
                    (Some(s), _) => log_warn!("[RemoteKey] {shown} -> HTTP {s}"),
                    (None, e) => log_warn!("[RemoteKey] {shown} failed: {}", e.as_deref().unwrap_or("?")),
                }
                // No retry (a late press is a wrong one), but the next press
                // asks mDNS again instead of trusting this address.
                if let (None, Some((_, ip, t))) = (&last.status, &via) {
                    log_info!("[RemoteKey] {}: dropping {ip}; the next press asks mDNS again", t.host);
                    cache.expire(&t.host);
                }
                if done.send(last).is_err() {
                    break;
                }
                repaint();
            }
        }).expect("spawning the remote-key thread");
        Self { tx, rx }
    }

    pub fn send(&self, url: String, api_key: String, direction: Direction) {
        let _ = self.tx.send(Press { url, api_key, direction });
    }

    /// The newest result since the last poll, if any.
    pub fn poll(&self) -> Option<Last> {
        self.rx.try_iter().last()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Direction::{Left, Right};

    #[test]
    fn adds_local_to_a_bare_name() {
        assert_eq!(url("space_keyboard", Left).unwrap(), "http://space_keyboard.local/left");
    }

    #[test]
    fn leaves_a_dot_a_port_or_localhost_alone() {
        assert_eq!(url("space_keyboard.local", Right).unwrap(), "http://space_keyboard.local/right");
        assert_eq!(url("10.0.0.7", Left).unwrap(), "http://10.0.0.7/left");
        assert_eq!(url("kbd:8080", Left).unwrap(), "http://kbd:8080/left");
        assert_eq!(url("localhost", Left).unwrap(), "http://localhost/left");
    }

    #[test]
    fn keeps_a_typed_scheme_and_still_suffixes_after_it() {
        assert_eq!(url("https://kbd.example", Left).unwrap(), "https://kbd.example/left");
        assert_eq!(url("http://kbd", Left).unwrap(), "http://kbd.local/left");
    }

    #[test]
    fn trims_whitespace_and_a_trailing_slash() {
        assert_eq!(url("  kbd.lan/  ", Right).unwrap(), "http://kbd.lan/right");
    }

    /// A stand-in for the ESP32: 200 with the right key, 401 without.
    #[test]
    fn sends_the_key_and_reports_the_status() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(2) {
                let mut stream = stream.unwrap();
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
                let ok = req.starts_with("get /left ") && req.contains("x-api-key: secret\r\n");
                let status = if ok { "200 OK" } else { "401 Unauthorized" };
                let _ = stream.write_all(format!("HTTP/1.1 {status}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").as_bytes());
            }
        });
        let sender = Sender::new(|| {});
        let host = format!("127.0.0.1:{port}");
        let wait = || (0..200).find_map(|_| {
            std::thread::sleep(Duration::from_millis(10));
            sender.poll()
        }).expect("no result");
        sender.send(url(&host, Left).unwrap(), "secret".into(), Left);
        let good = wait();
        assert_eq!((good.ok, good.status), (true, Some(200)));
        sender.send(url(&host, Left).unwrap(), "wrong".into(), Left);
        let bad = wait();
        assert_eq!((bad.ok, bad.status), (false, Some(401)));
    }

    #[test]
    fn only_http_local_names_may_fall_back() {
        let t = local_target("http://space_keyboard.local/left").unwrap();
        assert_eq!(t, LocalTarget { host: "space_keyboard.local".into(), port: 80, host_header: "space_keyboard.local".into() });
        let t = local_target("http://Kbd.LOCAL:8080/x/right").unwrap();
        assert_eq!((t.port, t.host_header.as_str()), (8080, "Kbd.LOCAL:8080"));
        for same_as_before in ["http://10.0.0.7/left", "http://kbd.lan/left", "http://localhost/left",
            "https://kbd.local/left", "http://kbd:8080/left", "http://local/left", "http://.local/left"] {
            assert_eq!(local_target(same_as_before), None, "{same_as_before}");
        }
    }

    #[test]
    fn swaps_the_host_for_the_address_and_keeps_the_rest() {
        let ip = Ipv4Addr::new(10, 0, 0, 7);
        assert_eq!(via_ip("http://space_keyboard.local/left", ip).unwrap(), "http://10.0.0.7/left");
        assert_eq!(via_ip("http://kbd.local:8080/a/right?x=1", ip).unwrap(), "http://10.0.0.7:8080/a/right?x=1");
    }

    /// The ESP32 sees the name it was called by, not the IP it was reached at.
    #[test]
    fn a_press_by_address_keeps_the_host_header() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 2048];
            let n = stream.read(&mut buf).unwrap();
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
            String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase()
        });
        let target = local_target(&format!("http://space_keyboard.local:{port}/left")).unwrap();
        let url = via_ip(&format!("http://space_keyboard.local:{port}/left"), Ipv4Addr::LOCALHOST).unwrap();
        let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(TIMEOUT)).build().into();
        let status = get(&agent, &url, Some(&target.host_header), "k").unwrap().status().as_u16();
        let req = server.join().unwrap();
        assert_eq!(status, 200);
        assert!(req.starts_with("get /left "), "{req}");
        assert!(req.contains(&format!("\r\nhost: space_keyboard.local:{port}\r\n")), "{req}");
        assert_eq!(req.matches("host:").count(), 1, "{req}");
    }

    /// The fallback end to end against a real mDNS responder, with the OS
    /// resolver forced to fail (macOS would otherwise answer it). Advertise
    /// the name first; 127.0.0.1 because the macOS application firewall
    /// drops LAN connections to an unsigned test binary:
    /// `dns-sd -P space_keyboard _http._tcp local 18080 space_keyboard.local 127.0.0.1`
    /// then `cargo test live_fallback -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs space_keyboard.local:18080 advertised on the local network"]
    fn live_fallback() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("0.0.0.0:18080").unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 2048];
            let n = stream.read(&mut buf).unwrap();
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
            String::from_utf8_lossy(&buf[..n]).into_owned()
        });
        let url = url("space_keyboard.local:18080", Right).unwrap();
        let target = local_target(&url).unwrap();
        let mut cache = Cache::default();
        let routed = route(&mut cache, &target, Instant::now(), |_, _| Err("forced".into()),
            |h| crate::mdns::query(h, MDNS_WAIT)).unwrap();
        let Route::Ip(ip) = routed else { panic!("{routed:?}") };
        let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(TIMEOUT)).build().into();
        let via = via_ip(&url, ip).unwrap();
        let status = get(&agent, &via, Some(&target.host_header), "k").unwrap().status().as_u16();
        let req = server.join().unwrap();
        println!("{url} via {via} -> HTTP {status}\n{req}");
        assert_eq!(status, 200);
        assert!(req.contains("host: space_keyboard.local:18080\r\n"), "{req}");
    }

    #[test]
    fn the_cache_is_fresh_for_the_ttl_then_stale() {
        let mut cache = Cache::default();
        let t0 = Instant::now();
        let ip = Ipv4Addr::new(10, 0, 0, 7);
        assert_eq!(cache.lookup("kbd.local", t0), Cached::Unknown);
        cache.put("Kbd.local", ip, t0);
        assert_eq!(cache.lookup("kbd.LOCAL", t0 + MDNS_TTL - Duration::from_millis(1)), Cached::Fresh(ip));
        assert_eq!(cache.lookup("kbd.local", t0 + MDNS_TTL), Cached::Stale);
        cache.put("kbd.local", ip, t0);
        cache.expire("kbd.local");
        assert_eq!(cache.lookup("kbd.local", t0), Cached::Stale);
        cache.forget("kbd.local");
        assert_eq!(cache.lookup("kbd.local", t0), Cached::Unknown);
    }

    #[test]
    fn asks_the_os_first_until_mdns_was_needed() {
        assert_eq!(plan(Cached::Unknown), [Step::Os, Step::Mdns]);
        assert_eq!(plan(Cached::Stale), [Step::Mdns, Step::Os]);
        assert!(plan(Cached::Fresh(Ipv4Addr::LOCALHOST)).is_empty());
    }

    #[test]
    fn routes_through_mdns_when_the_os_fails_and_caches_it() {
        use std::cell::RefCell;
        let calls = RefCell::new(Vec::new());
        let ip = Ipv4Addr::new(10, 0, 0, 7);
        let t = local_target("http://space_keyboard.local/left").unwrap();
        let os_fails = |h: &str, _| { calls.borrow_mut().push(format!("os {h}")); Err("not found".to_owned()) };
        let mdns_ok = |h: &str| { calls.borrow_mut().push(format!("mdns {h}")); Ok(ip) };
        let mut cache = Cache::default();
        let t0 = Instant::now();

        assert_eq!(route(&mut cache, &t, t0, os_fails, mdns_ok), Ok(Route::Ip(ip)));
        assert_eq!(calls.take(), ["os space_keyboard.local", "mdns space_keyboard.local"]);

        // Within the TTL: no lookups at all.
        assert_eq!(route(&mut cache, &t, t0 + Duration::from_secs(60), os_fails, mdns_ok), Ok(Route::Ip(ip)));
        assert!(calls.take().is_empty());

        // After it: mDNS first, the OS not bothered.
        assert_eq!(route(&mut cache, &t, t0 + MDNS_TTL, os_fails, mdns_ok), Ok(Route::Ip(ip)));
        assert_eq!(calls.take(), ["mdns space_keyboard.local"]);

        // The address failed and mDNS is silent: the OS gets a turn again.
        cache.expire(&t.host);
        let mdns_fails = |_: &str| Err("no answer in 1000 ms".to_owned());
        let err = route(&mut cache, &t, t0, os_fails, mdns_fails).unwrap_err();
        assert_eq!(err, "cannot resolve space_keyboard.local (mDNS: no answer in 1000 ms; OS: not found)");
        assert_eq!(calls.take(), ["os space_keyboard.local"]);
    }

    #[test]
    fn leaves_a_name_the_os_resolves_to_the_os() {
        let t = local_target("http://kbd.local/left").unwrap();
        let mut cache = Cache::default();
        let route = route(&mut cache, &t, Instant::now(), |_, port| { assert_eq!(port, 80); Ok(()) },
            |_| panic!("mDNS asked though the OS answered"));
        assert_eq!(route, Ok(Route::Os));
        assert_eq!(cache.lookup("kbd.local", Instant::now()), Cached::Unknown);
    }

    #[test]
    fn the_os_resolves_localhost_and_gives_up_on_time() {
        assert_eq!(os_resolves("localhost", 80, Duration::from_secs(5)), Ok(()));
        assert!(os_resolves("no-such-host.invalid", 80, Duration::from_secs(5)).is_err());
    }

    #[test]
    fn none_without_a_host() {
        assert_eq!(url("", Left), None);
        assert_eq!(url("   ", Left), None);
    }
}

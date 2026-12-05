//! The remote hosts of one run (the forge, GitHub): at most [`PER_HOST`]
//! requests at a time to each, whatever runs them (curl, git); a connect
//! timeout for git, which has none of its own, by a TCP probe; and the
//! hosts that could not be reached, which the commands that list (`ls`,
//! `status`, `ws prune`) do not ask again in the run.

use std::{
    collections::HashMap,
    net::{TcpStream, ToSocketAddrs},
    sync::{Condvar, LazyLock, Mutex},
    time::Duration,
};

use crate::memo::Memo;

/// How long connecting to a host may take, for curl and the probe.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a transfer may stall (no byte received) before it is given up,
/// in the commands that list: curl's `--speed-time`, git's
/// `http.lowSpeedTime`.
pub const STALL_SECONDS: u64 = 5;

/// Requests to one host at a time.
pub const PER_HOST: usize = 4;

/// git's options that give up a transfer stalled for 10 seconds, in the
/// commands that list: longer than curl's [`STALL_SECONDS`], as a git
/// server that is packing sends a keep-alive only every 5 seconds.
pub const GIT_STALL_CONFIG: [&str; 4] =
    ["-c", "http.lowSpeedLimit=1", "-c", "http.lowSpeedTime=10"];

#[derive(Default)]
struct Hosts {
    /// Requests running, by host.
    running: Mutex<HashMap<String, usize>>,
    freed: Condvar,
    /// Why each host that could not be reached was not, by host.
    unreachable: Mutex<HashMap<String, String>>,
    probes: Memo<String, Result<(), String>>,
}

static HOSTS: LazyLock<Hosts> = LazyLock::new(Hosts::default);

/// `host:port` of an `http://` or `https://` URL (the default port when it
/// names none), without user info; `None` for another URL or a path.
pub fn host_of(url: &str) -> Option<String> {
    let (rest, port) = match (url.strip_prefix("https://"), url.strip_prefix("http://")) {
        (Some(rest), _) => (rest, 443),
        (None, Some(rest)) => (rest, 80),
        (None, None) => return None,
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority.rsplit_once('@').map_or(authority, |(_, a)| a);
    if authority.is_empty() {
        return None;
    }
    let has_port = match authority.rsplit_once(':') {
        Some((_, p)) => !p.contains(']'),
        None => false,
    };
    Some(match has_port {
        true => authority.to_ascii_lowercase(),
        false => format!("{}:{port}", authority.to_ascii_lowercase()),
    })
}

/// A request's turn at its host, given back on drop.
pub struct Permit(String);

/// Waits until fewer than [`PER_HOST`] requests run at `host`.
pub fn permit(host: &str) -> Permit {
    let mut running = HOSTS.running.lock().unwrap_or_else(|e| e.into_inner());
    while running.get(host).copied().unwrap_or(0) >= PER_HOST {
        running = HOSTS.freed.wait(running).unwrap_or_else(|e| e.into_inner());
    }
    *running.entry(host.to_string()).or_default() += 1;
    Permit(host.to_string())
}

impl Drop for Permit {
    fn drop(&mut self) {
        let mut running = HOSTS.running.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = running.get_mut(&self.0) {
            *n = n.saturating_sub(1);
        }
        HOSTS.freed.notify_all();
    }
}

/// Why `host` could not be reached earlier in the run, if it could not.
pub fn unreachable(host: &str) -> Option<String> {
    HOSTS
        .unreachable
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(host)
        .cloned()
}

/// Records that `host` could not be reached, and why; the first reason
/// stays.
pub fn mark_unreachable(host: &str, why: &str) {
    tracing::debug!(target: "swl::hosts", %host, %why, "unreachable");
    HOSTS
        .unreachable
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(host.to_string())
        .or_insert_with(|| why.to_string());
}

/// The hosts that could not be reached in the run, sorted.
pub fn unreachable_hosts() -> Vec<String> {
    let mut hosts: Vec<String> = HOSTS
        .unreachable
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .keys()
        .cloned()
        .collect();
    hosts.sort();
    hosts
}

/// A proxy from the environment, through which git would connect rather
/// than directly.
fn proxied() -> bool {
    [
        "https_proxy",
        "HTTPS_PROXY",
        "http_proxy",
        "HTTP_PROXY",
        "all_proxy",
        "ALL_PROXY",
    ]
    .iter()
    .any(|v| std::env::var_os(v).is_some_and(|p| !p.is_empty()))
}

/// Whether `host` accepts a TCP connection within [`CONNECT_TIMEOUT`],
/// asked once per run; a host that does not is marked unreachable. Taken as
/// reachable behind a proxy.
pub fn probe(host: &str) -> Result<(), String> {
    if let Some(why) = unreachable(host) {
        return Err(why);
    }
    if proxied() {
        return Ok(());
    }
    HOSTS.probes.get_or(host.to_string(), || {
        let connected = host
            .to_socket_addrs()
            .map_err(|e| format!("{host}: {e}"))
            .and_then(|addrs| {
                let mut last = format!("{host}: no address");
                for addr in addrs {
                    match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
                        Ok(_) => return Ok(()),
                        Err(e) => last = format!("connecting to {host}: {e}"),
                    }
                }
                Err(last)
            });
        if let Err(why) = &connected {
            mark_unreachable(host, why);
        }
        connected
    })
}

/// Before git talks to `url` in a command that lists: its host probed
/// ([`probe`]), then its turn ([`permit`]). An error when the host cannot be
/// reached; no turn for a URL without a host (a path).
pub fn reach(url: &str) -> Result<Option<Permit>, String> {
    let Some(host) = host_of(url) else {
        return Ok(None);
    };
    probe(&host).map_err(|why| format!("{host} unreachable: {why}"))?;
    Ok(Some(permit(&host)))
}

#[cfg(test)]
mod tests {
    use std::{
        net::TcpListener,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        thread,
    };

    use super::*;

    #[test]
    fn hosts_of_urls() {
        let h = |u: &str| host_of(u);
        assert_eq!(
            h("https://forgejo.example/api/v1").as_deref(),
            Some("forgejo.example:443")
        );
        assert_eq!(
            h("http://127.0.0.1:4711/x").as_deref(),
            Some("127.0.0.1:4711")
        );
        assert_eq!(
            h("https://user:pw@GitHub.com/o/r.git").as_deref(),
            Some("github.com:443")
        );
        assert_eq!(h("https://[::1]/x").as_deref(), Some("[::1]:443"));
        assert_eq!(h("https://[::1]:8443/x").as_deref(), Some("[::1]:8443"));
        assert_eq!(h("file:///srv/x"), None);
        assert_eq!(h("/srv/x"), None);
        assert_eq!(h("https:///x"), None);
    }

    #[test]
    fn at_most_per_host_requests_run_at_once() {
        let host = "permits.test:1";
        let running = Arc::new(AtomicUsize::new(0));
        let most = Arc::new(AtomicUsize::new(0));
        let threads: Vec<_> = (0..PER_HOST * 3)
            .map(|_| {
                let (running, most) = (running.clone(), most.clone());
                thread::spawn(move || {
                    let _p = permit(host);
                    let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                    most.fetch_max(now, Ordering::SeqCst);
                    thread::sleep(Duration::from_millis(20));
                    running.fetch_sub(1, Ordering::SeqCst);
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(most.load(Ordering::SeqCst), PER_HOST);
    }

    #[test]
    fn a_host_that_refuses_is_unreachable_for_the_rest_of_the_run() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let open = format!("127.0.0.1:{}", listener.local_addr().unwrap().port());
        assert_eq!(probe(&open), Ok(()));
        // A port nothing listens on any more.
        let closed = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            format!("127.0.0.1:{}", l.local_addr().unwrap().port())
        };
        if proxied() {
            return;
        }
        let why = probe(&closed).unwrap_err();
        assert_eq!(unreachable(&closed), Some(why.clone()));
        assert!(unreachable_hosts().contains(&closed));
        mark_unreachable(&closed, "another reason");
        assert_eq!(unreachable(&closed), Some(why));
        assert_eq!(unreachable(&open), None);
    }
}

//! HTTPS agent helper (QA hotfix 2026-10-24).
//!
//! ureq's `native-tls` feature is an *adapter*: it is never used by the
//! crate-level convenience calls (`ureq::post` etc.) or by a bare
//! `AgentBuilder` — the connector must be set explicitly. Every HTTPS
//! caller in this crate goes through [`https_agent`], so schannel TLS
//! is actually configured (the account client's first production use
//! surfaced this: "no TLS backend is configured").
//!
//! Lifted from `node-runtime::http` when the engine crates were removed
//! (ADR-020); the helper itself is unchanged.

use std::sync::Arc;
use std::time::Duration;

/// A `ureq` agent with schannel (native-tls) TLS + timeout + UA.
pub fn https_agent(timeout: Duration, user_agent: &str) -> ureq::Agent {
    let connector = native_tls::TlsConnector::new().expect("schannel TlsConnector");
    ureq::AgentBuilder::new()
        .tls_connector(Arc::new(connector))
        .timeout(timeout)
        .user_agent(user_agent)
        .build()
}

/// [`https_agent`] for a request that carries a secret header of its own,
/// to one address this app chose: it follows no redirect. ureq drops
/// `authorization` when it follows a redirect to another host, and passes
/// every other header on — the account session's bearer among them.
pub fn https_agent_pinned(timeout: Duration, user_agent: &str) -> ureq::Agent {
    let connector = native_tls::TlsConnector::new().expect("schannel TlsConnector");
    ureq::AgentBuilder::new()
        .tls_connector(Arc::new(connector))
        .redirects(0)
        .timeout(timeout)
        .user_agent(user_agent)
        .build()
}

/// A streaming variant for long bodies (downloads): per-I/O timeouts
/// only, deliberately NO overall timeout — [`https_agent`]'s request
/// timeout would abort a multi-minute transfer mid-body. A stalled
/// server still errors out via the read timeout; healthy streams run
/// as long as they need.
pub fn https_agent_io(connect: Duration, io: Duration, user_agent: &str) -> ureq::Agent {
    io_agent(connect, io, 5, user_agent)
}

/// [`https_agent_io`] for a request that carries a header of its own, to
/// one address this app chose: it follows no redirect, for the reason
/// [`https_agent_pinned`] gives (the Commander's uploads to the relay).
pub fn https_agent_pinned_io(connect: Duration, io: Duration, user_agent: &str) -> ureq::Agent {
    io_agent(connect, io, 0, user_agent)
}

fn io_agent(connect: Duration, io: Duration, redirects: u32, user_agent: &str) -> ureq::Agent {
    let connector = native_tls::TlsConnector::new().expect("schannel TlsConnector");
    ureq::AgentBuilder::new()
        .tls_connector(Arc::new(connector))
        .redirects(redirects)
        .timeout_connect(connect)
        .timeout_read(io)
        .timeout_write(io)
        .user_agent(user_agent)
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    #[test]
    fn agent_builds_with_a_tls_connector() {
        // Construction alone pins the fix (a bare AgentBuilder builds too,
        // so this is a smoke, not a TLS proof; real proof = live probe).
        let _agent = https_agent(Duration::from_secs(5), "test");
        let _pinned = https_agent_pinned(Duration::from_secs(5), "test");
        let _streaming = https_agent_io(Duration::from_secs(5), Duration::from_secs(30), "test");
    }

    /// A loopback server: `/start` answers with a redirect to `/landing`;
    /// every path asked for is written down. Stops when `stop` is sent.
    /// Plain HTTP on purpose — what is tried is the agent's own rule about
    /// following, which is the same for either scheme.
    fn redirect_server() -> (String, Arc<Mutex<Vec<String>>>, std::sync::mpsc::Sender<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let url = format!("http://{}", listener.local_addr().expect("bound address"));
        let asked = Arc::new(Mutex::new(Vec::new()));
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        listener.set_nonblocking(true).expect("non-blocking");
        let noted = Arc::clone(&asked);
        std::thread::spawn(move || {
            loop {
                if stopped.try_recv().is_ok() {
                    return;
                }
                let Ok((mut stream, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut bytes = Vec::new();
                let mut buffer = [0u8; 1024];
                // The request's head, to its empty line (or to a pause).
                while !bytes.windows(4).any(|window| window == b"\r\n\r\n") {
                    match stream.read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(read) => bytes.extend_from_slice(&buffer[..read]),
                    }
                }
                let head = String::from_utf8_lossy(&bytes).into_owned();
                let path = head.split_whitespace().nth(1).unwrap_or("?").to_owned();
                noted
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(path.clone());
                let answer = if path == "/start" {
                    "HTTP/1.1 302 Found\r\nLocation: /landing\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                } else {
                    "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
                };
                let _ = stream.write_all(answer.as_bytes());
                let _ = stream.flush();
            }
        });
        (url, asked, stop)
    }

    /// The rule the model call and the account client rest on: with the
    /// session header of its own, a request follows no redirect — a
    /// server's "go there" is the answer, not an order. Tried for real on
    /// the loopback, against a server that says "go there" (a final review
    /// finding, 2026-12-20: only the construction was tried).
    #[test]
    fn a_pinned_agent_follows_no_redirect_and_the_plain_one_does() {
        let (url, asked, stop) = redirect_server();
        let start = format!("{url}/start");

        let pinned = https_agent_pinned(Duration::from_secs(5), "test")
            .get(&start)
            .call();
        assert_eq!(
            pinned.as_ref().ok().map(ureq::Response::status),
            Some(302),
            "the redirect itself is the answer: {pinned:?}"
        );
        assert_eq!(
            *asked.lock().unwrap(),
            vec!["/start".to_owned()],
            "and nothing was followed"
        );

        let plain = https_agent(Duration::from_secs(5), "test")
            .get(&start)
            .call();
        assert_eq!(
            plain.as_ref().ok().map(ureq::Response::status),
            Some(200),
            "{plain:?}"
        );
        assert!(
            asked.lock().unwrap().contains(&"/landing".to_owned()),
            "the plain agent follows a redirect, as before"
        );
        let _ = stop.send(());
    }
}

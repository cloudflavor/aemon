//! End-to-end: the `aemon serve` RPC surface.
//!
//! Starts a real server on a loopback port, speaks HTTP to it, and asserts on status
//! codes and bodies. Authentication is mandatory, and even authenticated requests
//! may only execute the reporting allow-list.

mod common;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command as StdCommand};

use common::{bin, Fixture};

// Synthetic test credential, never a user's configured token.
const TEST_TOKEN: &str = "test-only-0123456789abcdef0123456789abcdef0123456789abcdef";

fn token_file(path: &std::path::Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, format!("{TEST_TOKEN}\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

/// A server bound to an ephemeral loopback port, killed on drop.
struct Server {
    child: Child,
    port: u16,
}

impl Server {
    /// Bind a throwaway database, then start `aemon serve` against it.
    fn start(fx: &Fixture) -> Self {
        token_file(&fx.dir.path().join(".config/aemon/token"));
        // Pick a free port by binding and releasing it. Racy in principle, fine for
        // a local test; on EADDRINUSE the assert below says so loudly.
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").expect("free port");
            l.local_addr().unwrap().port()
        };
        let child = StdCommand::new(bin())
            .args(["serve", "--bind"])
            .arg(format!("127.0.0.1:{port}"))
            .args(["--jobs", "4"])
            .arg("--db")
            .arg(fx.db())
            .env_remove("AEMON_REMOTE")
            .env_remove("AEMON_API_TOKEN")
            .env_remove("AEMON_API_TOKEN_FILE")
            .env("AEMON_STACK", "")
            .env("HOME", fx.dir.path())
            .env("AEMON_MODEL_CONFIG", fx.dir.path().join("missing.toml"))
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn serve");
        // Wait for the listener rather than sleeping blind.
        let mut server = Self { child, port };
        wait_for_port(&mut server);
        server
    }

    fn rpc(&self, body: &str) -> (u16, String) {
        post(self.port, "/rpc", body)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn wait_for_port(server: &mut Server) {
    for _ in 0..100 {
        assert!(
            server.child.try_wait().unwrap().is_none(),
            "serve exited before listening"
        );
        if TcpStream::connect(("127.0.0.1", server.port)).is_ok() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("serve never listened on :{}", server.port);
}

/// Minimal HTTP/1.1 POST. No reqwest in tests: the response is small and fixed-shape.
fn post(port: u16, path: &str, body: &str) -> (u16, String) {
    let authorization = format!("Authorization: Bearer {TEST_TOKEN}\r\n");
    let (status, _, body) = post_with_headers(port, path, body, &authorization);
    (status, body)
}

fn post_with_headers(port: u16, path: &str, body: &str, headers: &str) -> (u16, String, String) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    let timeout = Some(std::time::Duration::from_secs(5));
    s.set_read_timeout(timeout).expect("read timeout");
    s.set_write_timeout(timeout).expect("write timeout");
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\n{headers}Connection: close\r\n\r\n{body}",
        body.len()
    );
    s.write_all(req.as_bytes()).expect("write");
    s.flush().expect("flush");
    let mut buf = String::new();
    s.read_to_string(&mut buf).expect("read");
    let (head, rest) = buf.split_once("\r\n\r\n").unwrap_or((buf.as_str(), ""));
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse::<u16>().ok())
        .unwrap_or(0);
    (status, head.to_string(), rest.to_string())
}

fn args_json(args: &[&str]) -> String {
    serde_json::json!({"args": args}).to_string()
}

#[test]
fn health_and_readonly_search_work_over_http() {
    let fx = Fixture::seeded("serveok");
    // Serving must stay local even when the owner's default CLI routes elsewhere.
    let config = fx.dir.path().join(".config/aemon");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("remote"), "http://127.0.0.1:9").unwrap();
    let srv = Server::start(&fx);

    let (status, body) = post(srv.port, "/health", "");
    assert_eq!(status, 200);
    assert_eq!(body.trim(), "ok");

    let (status, body) = srv.rpc(&args_json(&[
        "search",
        "max_connections",
        "-n",
        "1",
        "--json",
    ]));
    assert_eq!(status, 200, "read-only search must be allowed: {body}");
    let v: serde_json::Value = serde_json::from_str(&body).expect("rpc reply is JSON");
    assert_eq!(
        v["code"].as_i64(),
        Some(0),
        "search exited non-zero: {body}"
    );
    let stdout: serde_json::Value =
        serde_json::from_str(v["stdout"].as_str().unwrap()).expect("inner --json is JSON");
    assert_eq!(stdout["cmd"].as_str(), Some("search"));
    assert!(!stdout["result"]["hits"].as_array().unwrap().is_empty());
}

#[test]
fn mutating_verbs_are_refused_and_never_run() {
    let fx = Fixture::seeded("servemut");
    let srv = Server::start(&fx);

    // The regression this guards: the old server blacklisted only `serve` and `crawl`,
    // so these were all reachable over an unauthenticated socket.
    for verb in [
        "rm", "prune", "compact", "enrich", "add", "devdocs", "crate", "repo", "llms", "pkg",
    ] {
        let (status, body) = srv.rpc(&args_json(&[verb, "demo"]));
        assert_eq!(status, 403, "{verb} must be forbidden, got: {body}");
        assert!(body.contains("not read-only"), "403 must say why: {body}");
    }

    // And the refusal must have teeth: `rm demo` did not remove the corpus.
    let (status, body) = srv.rpc(&args_json(&["ls", "--json"]));
    assert_eq!(status, 200);
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    let inner: serde_json::Value = serde_json::from_str(v["stdout"].as_str().unwrap()).unwrap();
    assert_eq!(
        inner["result"]["corpora"].as_array().unwrap().len(),
        1,
        "a refused mutation must not have changed the corpus"
    );
}

#[test]
fn crawl_run_is_refused_but_crawl_status_is_allowed() {
    let fx = Fixture::seeded("servecrawl");
    let srv = Server::start(&fx);

    // `crawl run` would make outbound requests to third-party sites and write rows.
    let (status, body) = srv.rpc(&args_json(&["crawl", "run"]));
    assert_eq!(status, 403, "crawl run must be forbidden: {body}");

    let (status, _) = srv.rpc(&args_json(&["crawl", "add", "x", "https://example.com"]));
    assert_eq!(status, 403, "crawl add is a mutation too");

    let (status, body) = srv.rpc(&args_json(&["crawl", "status", "--json"]));
    assert_eq!(status, 200, "crawl status is reporting only: {body}");
}

#[test]
fn serve_itself_and_garbage_are_rejected() {
    let fx = Fixture::seeded("servebad");
    let srv = Server::start(&fx);

    // A remote caller must not be able to spawn another server.
    let (status, _) = srv.rpc(&args_json(&["serve"]));
    assert_eq!(status, 403);

    let (status, body) = srv.rpc("not json");
    assert_eq!(status, 400, "malformed body: {body}");

    let (status, _) = srv.rpc("{}");
    assert_eq!(status, 400, "no argv is not a command");

    // Unknown path must not be treated as RPC.
    let (status, _) = post(srv.port, "/admin", "");
    assert_eq!(status, 404);

    let (status, body) = srv.rpc(&" ".repeat(64 * 1024 + 1));
    assert_eq!(status, 413, "oversized requests must be rejected: {body}");
    assert!(serde_json::from_str::<serde_json::Value>(&body).is_ok());
}

#[test]
fn simultaneous_requests_complete() {
    let fx = Fixture::seeded("serveconc");
    let srv = Server::start(&fx);
    // Exercise simultaneous connections, without a fragile wall-clock assertion.
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let port = srv.port;
            std::thread::spawn(move || post(port, "/rpc", &args_json(&["ls", "--json"])))
        })
        .collect();
    for h in handles {
        let (status, body) = h.join().expect("worker");
        assert_eq!(status, 200, "concurrent request failed: {body}");
    }
}

#[test]
fn every_endpoint_rejects_missing_wrong_or_duplicate_credentials() {
    let fx = Fixture::seeded("authreject");
    let srv = Server::start(&fx);
    let wrong = "x".repeat(TEST_TOKEN.len());
    let headers = [
        String::new(),
        format!("Authorization: Bearer {wrong}\r\n"),
        format!("Authorization: Basic {TEST_TOKEN}\r\n"),
        format!("Authorization: Bearer {TEST_TOKEN}\r\nAuthorization: Bearer {TEST_TOKEN}\r\n"),
    ];
    for path in ["/rpc", "/health", "/unknown"] {
        for header in &headers {
            // Malformed JSON must still return 401: authentication comes first.
            let (status, response_headers, body) =
                post_with_headers(srv.port, path, "not json", header);
            assert_eq!(status, 401, "unauthorized {path} must not reach a handler");
            assert!(response_headers
                .to_ascii_lowercase()
                .contains("www-authenticate: bearer"));
            assert!(serde_json::from_str::<serde_json::Value>(&body).is_ok());
            assert!(!body.contains(TEST_TOKEN));
            assert!(!body.contains(&wrong));
        }
    }
    assert_eq!(srv.rpc(&args_json(&["ls", "--json"])).0, 200);
}

#[test]
fn server_refuses_missing_empty_or_invalid_token_configuration() {
    for token in [
        None,
        Some(""),
        Some("short"),
        Some("bad-token-0123456789abcdef0123456789abcdef\n"),
    ] {
        let fx = Fixture::empty("authconfig");
        let mut cmd = common::Cmd::new(bin());
        // Invalid bind ensures a broken auth guard cannot leave a test listener running.
        cmd.args(["serve", "--bind", "invalid-address"])
            .arg("--db")
            .arg(fx.db());
        if let Some(token) = token {
            cmd.env("AEMON_API_TOKEN", token);
        }
        let out = cmd.run();
        assert_ne!(common::code(&out), 0);
        let stderr = common::se(&out);
        assert!(
            stderr.contains("HTTP authentication requires a token")
                || stderr.contains("HTTP token must contain"),
            "unexpected failure: {stderr}"
        );
        if let Some(token) = token.filter(|value| !value.is_empty()) {
            assert!(
                !stderr.contains(token),
                "configuration errors must not disclose secrets"
            );
        }
    }
}

#[test]
fn http_cli_uses_env_and_file_tokens_without_changing_commands() {
    let fx = Fixture::seeded("authclient");
    let srv = Server::start(&fx);
    let base = format!("http://127.0.0.1:{}", srv.port);
    let path = fx.dir.path().join("client-token");
    token_file(&path);
    for from_file in [false, true] {
        let mut cmd = common::Cmd::new(bin());
        cmd.arg("--remote")
            .arg(&base)
            .args(["search", "connect", "--json"]);
        if from_file {
            cmd.env("AEMON_API_TOKEN_FILE", &path);
        } else {
            cmd.env("AEMON_API_TOKEN", TEST_TOKEN);
        }
        let out = cmd.run();
        assert_eq!(common::code(&out), 0, "{}", common::se(&out));
        let v = common::json(&out);
        assert_eq!(v["cmd"], "search");
        assert!(!v["result"]["hits"].as_array().unwrap().is_empty());
        assert!(!common::so(&out).contains(TEST_TOKEN));
        assert!(!common::se(&out).contains(TEST_TOKEN));
    }
    let out = common::Cmd::new(bin())
        .arg("--remote")
        .arg(&base)
        .args(["ls", "--json"])
        .env("AEMON_API_TOKEN", "x".repeat(TEST_TOKEN.len()))
        .run();
    assert_ne!(common::code(&out), 0);
    assert!(common::se(&out).contains("HTTP authentication failed"));
}

#[test]
fn http_cli_does_not_follow_redirects_with_a_credential() {
    let fx = Fixture::empty("authredirect");
    let listener = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let port = listener.server_addr().to_ip().unwrap().port();
    let worker = std::thread::spawn(move || {
        let request = listener
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap()
            .expect("CLI request");
        assert_eq!(request.url(), "/rpc");
        let location = tiny_http::Header::from_bytes(
            b"Location",
            format!("http://127.0.0.1:{port}/redirect-target").as_bytes(),
        )
        .unwrap();
        request
            .respond(tiny_http::Response::empty(307).with_header(location))
            .unwrap();
        assert!(
            listener
                .recv_timeout(std::time::Duration::from_millis(300))
                .unwrap()
                .is_none(),
            "client must not send another authenticated request"
        );
    });
    let out = common::Cmd::new(bin())
        .arg("--remote")
        .arg(format!("http://127.0.0.1:{port}"))
        .args(["ls", "--json"])
        .env("AEMON_API_TOKEN", TEST_TOKEN)
        .run();
    worker.join().unwrap();
    assert_ne!(common::code(&out), 0);
    assert!(common::se(&out).contains("307"));
    assert!(!common::se(&out).contains(TEST_TOKEN));
    drop(fx);
}

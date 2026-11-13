//! A small JSON endpoint that executes this binary's retrieval commands.
//!
//! Every endpoint requires a configured bearer token. Use loopback behind HTTPS
//! for network access. Workers share the listener and fork the same CLI.

use anyhow::{Context, Result};
use serde::Deserialize;
use std::io::Read;
use std::path::Path;
use std::process::Command;

/// Retrieval/reporting verbs accepted by the remote endpoint. Search may update
/// model caches, but corpus mutations and arbitrary file output are forbidden.
pub const READ_ONLY_COMMANDS: &[&str] = &[
    "search", "outline", "get", "resolve", "ls", "stats", "audit", "sources", "fresh", "doctor",
    "crawl", "help",
];
const MAX_BODY: u64 = 64 * 1024;

#[derive(Deserialize)]
struct RpcRequest {
    args: Vec<String>,
}

fn error(message: impl std::fmt::Display) -> String {
    serde_json::json!({"error": message.to_string()}).to_string()
}

fn allowed(args: &[String]) -> bool {
    let first = args.first().map_or("", String::as_str);
    READ_ONLY_COMMANDS.contains(&first)
        && (first != "crawl" || args.get(1).is_some_and(|s| s == "status"))
        && !args.iter().any(|a| {
            // A read-only verb must not redirect the server to another database,
            // host, or output file. Reject both --flag VALUE and --flag=VALUE.
            matches!(a.split('=').next(), Some("--db" | "--out" | "--remote"))
        })
}

fn handle(exe: &Path, db: Option<&Path>, body: &str) -> (u16, String) {
    let request = match serde_json::from_str::<RpcRequest>(body) {
        Ok(request) if !request.args.is_empty() => request,
        _ => return (400, error("expected {\"args\": [\"command\", ...]}")),
    };
    if !allowed(&request.args) {
        return (403, error("command or options are not read-only"));
    }

    let mut cmd = Command::new(exe);
    cmd.args(&request.args)
        .env_remove("AEMON_REMOTE")
        .env_remove("AEMON_API_TOKEN")
        .env_remove("AEMON_API_TOKEN_FILE")
        // An explicit non-remote spec also suppresses ~/.config/aemon/remote.
        .args(["--remote", "local"]);
    if let Some(p) = db {
        cmd.arg("--db").arg(p);
    }
    match cmd.output() {
        Ok(out) => (
            200,
            serde_json::json!({
                "stdout": String::from_utf8_lossy(&out.stdout),
                "stderr": String::from_utf8_lossy(&out.stderr),
                "code": out.status.code().unwrap_or(1),
            })
            .to_string(),
        ),
        Err(e) => (500, error(format_args!("running aemon: {e}"))),
    }
}

fn respond(request: tiny_http::Request, status: u16, body: String) {
    let mut response = tiny_http::Response::from_string(body).with_status_code(status);
    if let Ok(header) = tiny_http::Header::from_bytes(b"Content-Type", b"application/json") {
        response.add_header(header);
    }
    if status == 401 {
        if let Ok(header) =
            tiny_http::Header::from_bytes(b"WWW-Authenticate", b"Bearer realm=\"aemon\"")
        {
            response.add_header(header);
        }
    }
    let _ = request.respond(response);
}

fn authorized(request: &tiny_http::Request, token: &crate::auth::Token) -> bool {
    let mut headers = request
        .headers()
        .iter()
        .filter(|h| h.field.equiv("Authorization"));
    match (headers.next(), headers.next()) {
        (Some(header), None) => token.accepts(header.value.as_str()),
        _ => false,
    }
}

fn worker(server: &tiny_http::Server, exe: &Path, db: Option<&Path>, token: &crate::auth::Token) {
    for mut request in server.incoming_requests() {
        // Authenticate before routing, body parsing, or any command execution.
        if !authorized(&request, token) {
            respond(
                request,
                401,
                error("authentication required: supply a valid bearer token"),
            );
            continue;
        }
        if request.url() == "/health" {
            let _ = request.respond(tiny_http::Response::from_string("ok"));
            continue;
        }
        if request.method() != &tiny_http::Method::Post || request.url() != "/rpc" {
            respond(request, 404, error("not found"));
            continue;
        }
        let mut body = Vec::new();
        let read = request
            .as_reader()
            .take(MAX_BODY + 1)
            .read_to_end(&mut body);
        let (status, reply) = match read {
            Err(e) => (400, error(format_args!("reading request: {e}"))),
            Ok(_) if body.len() as u64 > MAX_BODY => (413, error("request body too large")),
            Ok(_) => match String::from_utf8(body) {
                Ok(body) => handle(exe, db, &body),
                Err(e) => (400, error(e)),
            },
        };
        respond(request, status, reply);
    }
}

pub fn serve(bind: &str, db: Option<&Path>, jobs: usize) -> Result<()> {
    // Fail closed: a missing/invalid credential must never create an open listener.
    let token = crate::auth::Token::load()?;
    let server =
        tiny_http::Server::http(bind).map_err(|e| anyhow::anyhow!("cannot bind {bind}: {e}"))?;
    let workers = if jobs == 0 {
        std::thread::available_parallelism().map_or(4, std::num::NonZeroUsize::get)
    } else {
        jobs
    };
    eprintln!(
        "aemon serve on http://{bind} (db: {}, {workers} concurrent, bearer authentication, read-only commands)",
        db.map_or_else(|| "(default)".into(), |p| p.display().to_string())
    );
    let exe = std::env::current_exe().context("locating own binary")?;
    std::thread::scope(|scope| {
        for _ in 1..workers {
            scope.spawn(|| worker(&server, &exe, db, &token));
        }
        worker(&server, &exe, db, &token);
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_rejects_mutations_and_writable_options() {
        for args in [
            vec!["rm", "demo"],
            vec!["prune"],
            vec!["compact"],
            vec!["enrich"],
            vec!["add"],
            vec!["devdocs"],
            vec!["crate"],
            vec!["repo"],
            vec!["llms"],
            vec!["pkg"],
            vec!["apple"],
            vec!["serve"],
            vec![""],
            vec!["crawl", "run"],
            vec!["crawl", "add"],
            vec!["crawl", "rm"],
            vec!["sources", "--out=/tmp/forbidden"],
            vec!["ls", "--db", "/tmp/other"],
            vec!["search", "--remote=ssh://other", "query"],
        ] {
            let args: Vec<String> = args.into_iter().map(str::to_string).collect();
            assert!(!allowed(&args), "must reject {args:?}");
            let (status, reply) = handle(
                Path::new("unused"),
                None,
                &serde_json::json!({"args": args}).to_string(),
            );
            assert_eq!(status, 403);
            assert!(serde_json::from_str::<serde_json::Value>(&reply).is_ok());
        }
    }

    #[test]
    fn reporting_stays_available() {
        for args in [
            vec!["search", "query"],
            vec!["ls", "--json"],
            vec!["crawl", "status", "--json"],
        ] {
            assert!(allowed(
                &args.into_iter().map(str::to_string).collect::<Vec<_>>()
            ));
        }
    }

    #[test]
    fn malformed_argv_is_not_silently_filtered() {
        for body in [
            "{}",
            "not json",
            r#"{"args":[]}"#,
            r#"{"args":["ls",1]}"#,
            r#"{"args":["bad\"verb"]}"#,
        ] {
            let (status, reply) = handle(Path::new("unused"), None, body);
            assert!(status == 400 || status == 403);
            assert!(serde_json::from_str::<serde_json::Value>(&reply).is_ok());
        }
    }
}

//! `aemon serve`: a thin JSON endpoint that runs this same binary for a client.
//!
//! Only useful when several machines share one database. The server owns the SQLite
//! file (single writer), the client forwards argv and prints what comes back.
//!
//!   aemon serve --bind 127.0.0.1:8099
//!   # elsewhere: AEMON_REMOTE=http://sf:8099 aemon search "..." --json
//!
//! It executes `current_exe <args>`, so there is exactly one implementation of every
//! command — the server cannot drift from the CLI.

use anyhow::{Context, Result};
use std::process::Command;

pub fn serve(bind: &str, db: Option<&std::path::Path>) -> Result<()> {
    let server = tiny_http::Server::http(bind)
        .map_err(|e| anyhow::anyhow!("cannot bind {bind}: {e}"))?;
    eprintln!("aemon serve on http://{bind} (db: {})", db.map(|p| p.display().to_string()).unwrap_or_else(|| "(default)".into()));
    let exe = std::env::current_exe().context("locating own binary")?;

    for request in server.incoming_requests() {
        let url = request.url().to_string();
        if url == "/health" {
            let _ = request.respond(tiny_http::Response::from_string("ok"));
            continue;
        }
        if request.method() != &tiny_http::Method::Post || url != "/rpc" {
            let _ = request.respond(tiny_http::Response::from_string("not found").with_status_code(404));
            continue;
        }

        let mut body = String::new();
        let mut request = request;
        if let Err(e) = std::io::Read::read_to_string(request.as_reader(), &mut body) {
            let _ = request.respond(tiny_http::Response::from_string(format!("read error: {e}")).with_status_code(400));
            continue;
        }
        let args: Vec<String> = match serde_json::from_str::<serde_json::Value>(&body)
            .ok()
            .and_then(|v| v["args"].as_array().cloned())
        {
            Some(a) => a.into_iter().filter_map(|x| x.as_str().map(str::to_string)).collect(),
            None => {
                let _ = request.respond(tiny_http::Response::from_string("expected {\"args\": [...]}").with_status_code(400));
                continue;
            }
        };

        let mut cmd = Command::new(&exe);
        cmd.args(&args);
        if let Some(p) = db {
            cmd.arg("--db").arg(p);
        }
        // never let a remote caller start a server or a crawler by accident
        let first = args.first().map(String::as_str).unwrap_or("");
        if matches!(first, "serve" | "crawl") {
            let _ = request.respond(tiny_http::Response::from_string("forbidden").with_status_code(403));
            continue;
        }
        let out = cmd.output().context("running aemon")?;
        let reply = serde_json::json!({
            "stdout": String::from_utf8_lossy(&out.stdout),
            "stderr": String::from_utf8_lossy(&out.stderr),
            "code": out.status.code().unwrap_or(1),
        });
        let _ = request.respond(
            tiny_http::Response::from_string(reply.to_string())
                .with_header(tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap()),
        );
    }
    Ok(())
}

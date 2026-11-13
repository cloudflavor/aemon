//! Remote transport: the database lives on one machine, the CLI runs anywhere.
//!
//! Two transports, both of which simply forward the command line and return what the
//! remote `aemon` prints:
//!
//!   `AEMON_REMOTE=ssh://sf`                 # ssh builder-host aemon <args>   (no daemon, no port)
//!   `AEMON_REMOTE=https://docs.example`   # authenticated HTTPS proxy to `serve`
//!
//! SSH is the default recommendation: authentication is already solved by your keys,
//! nothing listens on a port, and a query costs one exec (~50–150 ms on a LAN).
//! HTTP requires a shared bearer token; use HTTPS outside loopback. The client
//! reads the same token configuration as `aemon serve`, without adding CLI flags.

use anyhow::{bail, Context, Result};
use std::process::{Command, Stdio};

/// Does this look like a remote specification?
pub fn looks_remote(spec: &str) -> bool {
    spec.starts_with("ssh://") || spec.starts_with("http://") || spec.starts_with("https://")
}

/// Run `aemon <args>` on the remote and stream its output back.
pub fn run(spec: &str, args: &[String]) -> Result<i32> {
    if let Some(target) = spec.strip_prefix("ssh://") {
        return run_ssh(target, args);
    }
    if spec.starts_with("http://") || spec.starts_with("https://") {
        return run_http(spec, args);
    }
    bail!("unknown remote {spec:?} (use ssh://host or http://host:port)")
}

fn run_ssh(target: &str, args: &[String]) -> Result<i32> {
    // ssh://[user@]host[:port]
    let (target, port) = match target.rsplit_once(':') {
        Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) => (h, Some(p)),
        _ => (target, None),
    };
    // A non-interactive ssh shell has a minimal PATH, so `aemon` is often not found
    // even though it is installed in ~/.local/bin. Try the bare name first (works when
    // it is in PATH), then the usual install locations, then say what to set.
    let explicit = std::env::var("AEMON_REMOTE_BIN").ok();
    let candidates: Vec<String> = match explicit {
        Some(b) => vec![b],
        None => vec![
            "aemon".into(),
            "~/.local/bin/aemon".into(),
            "/usr/local/bin/aemon".into(),
        ],
    };

    let mut last;
    for bin in &candidates {
        let mut cmd = Command::new("ssh");
        cmd.arg("-o").arg("BatchMode=yes");
        if let Some(p) = port {
            cmd.arg("-p").arg(p);
        }
        cmd.arg(target).arg(bin);
        for a in args {
            // ssh concatenates argv with spaces and the remote shell re-splits the
            // line, so multi-word queries and quoted options must be shell-quoted
            // here or they arrive as separate words (e.g. "sqlite fts5 ..." -> 4 args).
            cmd.arg(shell_quote(a));
        }
        cmd.stdin(Stdio::inherit());
        let status = cmd.status().with_context(|| format!("ssh {target}"))?;
        last = status.code().unwrap_or(1);
        if last != 127 {
            return Ok(last);
        }
    }
    anyhow::bail!(
        "could not run aemon on {target} (exit 127): tried {}. Install it there or set \
         AEMON_REMOTE_BIN to its full path.",
        candidates.join(", ")
    )
}

/// Quote one word so a POSIX shell reading the joined command line restores it
/// as a single argument (ssh forwards arguments by joining them with spaces).
fn shell_quote(word: &str) -> String {
    if word.is_empty() {
        return "''".to_string();
    }
    let safe = |c: char| c.is_ascii_alphanumeric() || "-_./=:@%+".contains(c);
    if word.chars().all(safe) {
        return word.to_string();
    }
    format!("'{}'", word.replace('\'', "'\\''"))
}

fn run_http(base: &str, args: &[String]) -> Result<i32> {
    let url = crate::auth::remote_url(base)?;
    let token = crate::auth::Token::load()?;
    let client = reqwest::blocking::Client::builder()
        // Never forward credentials to a redirect target, even on the same host.
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_mins(5))
        .build()?;
    let resp = client
        .post(url.clone())
        .bearer_auth(token.as_str())
        .json(&serde_json::json!({ "args": args }))
        .send()
        .with_context(|| format!("POST {url}"))?;
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
        bail!("HTTP authentication failed: configure the same token on the client and server");
    }
    if !resp.status().is_success() {
        bail!("{url} -> HTTP {}", resp.status());
    }
    #[derive(serde::Deserialize)]
    struct Reply {
        #[serde(default)]
        stdout: String,
        #[serde(default)]
        stderr: String,
        #[serde(default)]
        code: i32,
    }
    let reply: Reply = resp.json()?;
    print!("{}", reply.stdout);
    eprint!("{}", reply.stderr);
    Ok(reply.code)
}

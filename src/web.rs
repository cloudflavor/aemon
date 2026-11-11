//! Web sources: `llms.txt` and package READMEs.
//!
//! Two gaps left after DevDocs + docs.rs + git repos: modern projects that only
//! publish `llms-full.txt` (Next.js, Svelte, Bun, Pydantic, tRPC), and the npm/PyPI
//! long tail whose documentation is just a README.
//!
//!   aemon llms https://nextjs.org/docs/llms-full.txt --name nextjs
//!   aemon pkg prisma            # npm README (unpkg)
//!   aemon pkg pydantic --lang pypi
//!
//! Both are plain markdown, so they go through the same heading-aware chunker as
//! `aemon repo`.

use anyhow::{bail, Result};
use rusqlite::Connection;
use std::time::Duration;

use crate::ingest::Stats;
use crate::repo;
use crate::store;

fn client() -> Result<reqwest::blocking::Client> {
    Ok(reqwest::blocking::Client::builder()
        .user_agent("aemon/0.1")
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(180))
        .build()?)
}

fn get(url: &str) -> Result<Vec<u8>> {
    let resp = client()?.get(url).send()?;
    if !resp.status().is_success() {
        bail!("GET {url} -> HTTP {}", resp.status());
    }
    Ok(resp.bytes()?.to_vec())
}

/// `llms.txt` is usually an index of links; `llms-full.txt` is the concatenated
/// documentation. Prefer the full text and fall back to the index (still useful:
/// it lists every page and what it covers).
pub fn ingest_llms(
    conn: &mut Connection,
    url: &str,
    name: Option<String>,
    chunk: usize,
) -> Result<Stats> {
    let (body, source) = fetch_llms(url)?;
    let corpus = name.unwrap_or_else(|| host_slug(url));
    // A file that only lists links is a map of the docs, not the docs themselves:
    // label it so ranking can prefer real text (drizzle, deno and shadcn publish only this).
    let kind = if body.len() < 60_000 && body.matches("](").count() > 20 {
        "llms-index"
    } else {
        "llms"
    };
    store_web_corpus(conn, &corpus, &source, kind, &body, chunk)
}

fn fetch_llms(url: &str) -> Result<(String, String)> {
    let full = url.replace("llms.txt", "llms-full.txt");
    if full != url {
        if let Ok(bytes) = get(&full) {
            if bytes.len() > 50_000 {
                return Ok((
                    String::from_utf8_lossy(&bytes).to_string(),
                    full,
                ));
            }
        }
    }
    let bytes = get(url)?;
    Ok((String::from_utf8_lossy(&bytes).to_string(), url.to_string()))
}

/// A package registry README: PyPI serves it as JSON, npm via unpkg.
pub fn ingest_pkg(
    conn: &mut Connection,
    name: &str,
    lang: &str,
    chunk: usize,
) -> Result<Stats> {
    let (body, version, source) = match lang {
        "pypi" => {
            let url = format!("https://pypi.org/pypi/{name}/json");
            let bytes = get(&url)?;
            let v: serde_json::Value = serde_json::from_slice(&bytes)?;
            let desc = v["info"]["description"].as_str().unwrap_or_default();
            if desc.trim().is_empty() {
                bail!("{name} has no long description on PyPI");
            }
            (
                desc.to_string(),
                v["info"]["version"].as_str().unwrap_or("").to_string(),
                url,
            )
        }
        _ => {
            // npm: the packument is tens of MB; the README is a few KB on unpkg
            let mut found = None;
            for base in ["https://unpkg.com", "https://cdn.jsdelivr.net/npm"] {
                let url = format!("{base}/{name}/README.md");
                if let Ok(bytes) = get(&url) {
                    if !bytes.is_empty() {
                        found = Some((
                            String::from_utf8_lossy(&bytes).to_string(),
                            url,
                        ));
                        break;
                    }
                }
            }
            let Some((body, source)) = found else {
                bail!("no README for {name} on unpkg or jsDelivr");
            };
            let meta_url = format!("https://registry.npmjs.org/{name}/latest");
            let version = get(&meta_url)
                .ok()
                .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                .and_then(|v| v["version"].as_str().map(str::to_string))
                .unwrap_or_default();
            (body, version, source)
        }
    };

    let corpus = name.to_string();
    let mut stats = store_web_corpus(conn, &corpus, &source, "pkg", &body, chunk)?;
    if let Ok(id) = store::doc_id(conn, &corpus) {
        if !version.is_empty() {
            let _ = conn.execute(
                "update docs set release = ?2 where id = ?1",
                rusqlite::params![id, version],
            );
        }
    }
    stats.entries = stats.entries.max(1);
    Ok(stats)
}

fn store_web_corpus(
    conn: &mut Connection,
    corpus: &str,
    source: &str,
    kind: &str,
    body: &str,
    chunk: usize,
) -> Result<Stats> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    store::drop_doc(&tx, corpus)?;
    let new_doc = store::NewDoc {
        name: corpus,
        library: Some(corpus),
        version: None,
        release: None,
        kind,
        source,
    };
    let doc_id = store::insert_doc(&tx, &new_doc)?;
    let mut stats = Stats::default();
    match repo::ingest_markdown_as(&tx, doc_id, corpus, corpus, body, chunk, kind)? {
        Some((_, n)) => {
            stats.pages = 1;
            stats.entries = n;
        }
        None => bail!("{corpus}: no usable text after chunking"),
    }
    tx.commit()?;
    Ok(stats)
}

/// Corpus name from a URL: the host without `www.`, dots to dashes. Callers pass
/// `--name` when they want something nicer (they usually do).
fn host_slug(url: &str) -> String {
    let host = url
        .split("//")
        .nth(1)
        .unwrap_or(url)
        .split('/')
        .next()
        .unwrap_or("docs");
    host.trim_start_matches("www.").replace('.', "-")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_from_urls() {
        assert_eq!(host_slug("https://nextjs.org/docs/llms-full.txt"), "nextjs-org");
        assert_eq!(host_slug("https://vitejs.dev/llms.txt"), "vitejs-dev");
        assert_eq!(host_slug("https://www.prisma.io/llms-full.txt"), "prisma-io");
    }
}

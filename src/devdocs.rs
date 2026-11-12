//! `DevDocs` source.
//!
//! `DevDocs` publishes its prebuilt docsets, which are the cleanest documentation
//! format available offline:
//!
//!   catalog   <https://devdocs.io/docs.json>                 (844 docsets, versioned)
//!   package   <https://downloads.devdocs.io>/<slug>.tar.gz   (flat dir, ~4 MB avg)
//!
//!   ./meta.json    { name, slug, release, links, mtime, `db_size` }
//!   ./index.json   { entries: [{ name, path: "page#anchor", type }], types: [] }
//!   ./db.json      { "page-slug": "<full html of that page>", … }
//!   ./**.html      the same pages again (unused — db.json already has the bodies)
//!
//! Slugs encode the version: `angular~21` (release 21.2.16). A bare slug is the
//! current version. Unlike Dash docsets, the prose is included, so no separate
//! body extraction pass is needed.

use anyhow::{bail, Context, Result};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::ingest::{self, Stats};
use crate::store;

pub const CATALOG_URL: &str = "https://devdocs.io/docs.json";
pub const PACKAGE_URL: &str = "https://downloads.devdocs.io";

/// devdocs.io/docs.json is loosely typed: `links` can be null, `alias` is
/// usually null, and at least one entry has a null `type`. Deserialize strings
/// through `Option` so a null becomes "".
fn null_to_string<'de, D>(d: D) -> std::result::Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(d)?.unwrap_or_default())
}

fn null_to_u64<'de, D>(d: D) -> std::result::Result<u64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<u64>::deserialize(d)?.unwrap_or(0))
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CatalogEntry {
    #[serde(deserialize_with = "null_to_string")]
    pub slug: String,
    #[serde(default, deserialize_with = "null_to_string")]
    pub name: String,
    #[serde(default, rename = "type", deserialize_with = "null_to_string")]
    pub type_: String,
    #[serde(default, deserialize_with = "null_to_string")]
    pub version: String,
    #[serde(default, deserialize_with = "null_to_string")]
    pub release: String,
    #[serde(default, deserialize_with = "null_to_u64")]
    pub db_size: u64,
    #[serde(default)]
    pub links: serde_json::Value,
}

impl CatalogEntry {
    /// "angular" for `angular~21`
    pub fn library(&self) -> String {
        self.slug.split('~').next().unwrap_or(&self.slug).to_string()
    }
    /// "21" for `angular~21`, "" when the slug is unversioned
    pub fn derived_version(&self) -> String {
        if !self.version.is_empty() {
            return self.version.clone();
        }
        self.slug
            .split_once('~')
            .map(|(_, v)| v.to_string())
            .unwrap_or_default()
    }
}

fn cache_dir() -> PathBuf {
    store::cache_root().join("devdocs")
}

/// Fetch (and cache) the catalog.
pub fn fetch_catalog(refresh: bool) -> Result<Vec<CatalogEntry>> {
    let dir = cache_dir();
    fs::create_dir_all(&dir)?;
    let path = dir.join("docs.json");
    if refresh || !path.is_file() {
        eprintln!("fetching {CATALOG_URL}");
        let bytes = http_get(CATALOG_URL)?;
        fs::write(&path, &bytes)?;
    }
    let raw = fs::read_to_string(&path)?;
    let mut cat: Vec<CatalogEntry> =
        serde_json::from_str(&raw).context("parsing devdocs catalog")?;
    cat.sort_by(|a, b| a.slug.cmp(&b.slug));
    Ok(cat)
}

/// Download (and cache) one package tarball.
pub fn fetch_package(slug: &str, refresh: bool) -> Result<PathBuf> {
    let dir = cache_dir().join("packages");
    fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{}.tar.gz", sanitize(slug)));
    if refresh || !path.is_file() || fs::metadata(&path)?.len() < 1024 {
        let url = format!("{PACKAGE_URL}/{slug}.tar.gz");
        let bytes = http_get(&url)?;
        let tmp = path.with_extension("part");
        fs::write(&tmp, &bytes)?;
        fs::rename(&tmp, &path)?;
    }
    Ok(path)
}

struct Members {
    #[allow(dead_code)] // part of the parsed members.json shape
    meta: Option<String>,
    index: String,
    db: String,
}

/// Read only the three JSON members out of the archive — the `.html` members are
/// redundant because `db.json` already contains every page body.
fn read_members(tgz: &Path) -> Result<Members> {
    let file = fs::File::open(tgz)?;
    let gz = flate2::read::GzDecoder::new(file);
    let mut ar = tar::Archive::new(gz);
    let mut meta = None;
    let mut index = None;
    let mut db = None;
    for entry in ar.entries()? {
        let mut entry = entry?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let name = entry
            .path()?
            .to_string_lossy()
            .trim_start_matches("./")
            .to_string();
        let slot = match name.as_str() {
            "meta.json" => &mut meta,
            "index.json" => &mut index,
            "db.json" => &mut db,
            _ => continue,
        };
        let mut s = String::with_capacity(entry.header().size().unwrap_or(0) as usize);
        entry.read_to_string(&mut s)?;
        *slot = Some(s);
    }
    Ok(Members {
        meta,
        index: index.with_context(|| format!("{} has no index.json", tgz.display()))?,
        db: db.with_context(|| format!("{} has no db.json", tgz.display()))?,
    })
}

#[derive(Debug, Deserialize)]
struct IndexFile {
    #[serde(default)]
    entries: Vec<IndexEntry>,
}

#[derive(Debug, Deserialize)]
struct IndexEntry {
    #[serde(default, deserialize_with = "null_to_string")]
    name: String,
    #[serde(default, deserialize_with = "null_to_string")]
    path: String,
    #[serde(default, rename = "type", deserialize_with = "null_to_string")]
    type_: String,
}

/// Ingest one catalog entry into the database.
pub fn ingest(
    conn: &mut Connection,
    entry: &CatalogEntry,
    chunk: usize,
    symbols: bool,
) -> Result<Stats> {
    let pkg = fetch_package(&entry.slug, false)?;
    let members = read_members(&pkg)?;
    let index: IndexFile = serde_json::from_str(&members.index)
        .with_context(|| format!("parsing index.json for {}", entry.slug))?;
    let db: HashMap<String, String> = serde_json::from_str(&members.db)
        .with_context(|| format!("parsing db.json for {}", entry.slug))?;

    let mut stats = Stats::default();

    // page -> (title, kind) from the anchor index
    let mut page_meta: HashMap<String, (String, String)> = HashMap::new();
    for e in &index.entries {
        let page = e.path.split('#').next().unwrap_or_default();
        if page.is_empty() {
            continue;
        }
        page_meta
            .entry(page.to_string())
            .or_insert_with(|| (e.name.clone(), e.type_.clone()));
    }

    let version = entry.derived_version();
    let source = format!("{PACKAGE_URL}/{}.tar.gz", entry.slug);

    // IMMEDIATE: parallel workers must queue on BEGIN, not deadlock upgrading a
    // deferred read transaction to a write one.
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    store::drop_doc(&tx, &entry.slug)?;
    let new_doc = store::NewDoc {
        name: &entry.slug,
        library: Some(&entry.library()),
        version: if version.is_empty() { None } else { Some(&version) },
        release: if entry.release.is_empty() { None } else { Some(&entry.release) },
        kind: "devdocs",
        source: &source,
    };
    let doc_id = store::insert_doc(&tx, &new_doc)?;

    let mut page_ids: HashMap<String, i64> = HashMap::new();
    let mut pages: Vec<(&String, &String)> = db.iter().collect();
    pages.sort_by(|a, b| a.0.cmp(b.0));

    for (page, html) in pages {
        let meta = page_meta.get(page);
        let title = meta.map_or_else(|| page.clone(), |(n, _)| n.clone());
        let kind = meta.map_or_else(|| "page".to_string(), |(_, k)| k.clone());
        match ingest::ingest_page(&tx, doc_id, page, &title, &kind, html, chunk)? {
            Some((page_id, n)) => {
                page_ids.insert(page.clone(), page_id);
                stats.pages += 1;
                stats.entries += n;
            }
            None => stats.skipped += 1,
        }
    }

    if symbols {
        for e in &index.entries {
            if e.name.trim().is_empty() || e.type_.is_empty() || e.path.is_empty() {
                continue;
            }
            let page = e.path.split('#').next().unwrap_or_default();
            let body = format!("{} ({}) {}", e.name, e.type_, e.path);
            store::insert_entry(
                &tx,
                doc_id,
                page_ids.get(page).copied(),
                &e.name,
                &format!("symbol:{}", e.type_),
                Some(&e.path),
                0,
                &body,
            )?;
            stats.symbols += 1;
            stats.entries += 1;
        }
    }

    tx.commit()?;
    Ok(stats)
}

/// GET with timeouts and bounded retries: downloads.devdocs.io drops connections
/// intermittently, and one timeout must not lose a docset.
fn http_get(url: &str) -> Result<Vec<u8>> {
    let client = reqwest::blocking::Client::builder()
        .user_agent("aemon/0.1")
        .connect_timeout(std::time::Duration::from_secs(20))
        .timeout(std::time::Duration::from_mins(3))
        .build()?;
    let mut last_err = None;
    for attempt in 1..=4u64 {
        match client.get(url).send() {
            Ok(resp) => {
                if resp.status().is_success() {
                    match resp.bytes() {
                        Ok(b) => return Ok(b.to_vec()),
                        Err(e) => last_err = Some(format!("{e}")),
                    }
                } else {
                    last_err = Some(format!("HTTP {}", resp.status()));
                }
            }
            Err(e) => last_err = Some(format!("{e}")),
        }
        std::thread::sleep(std::time::Duration::from_secs(2 * attempt));
    }
    bail!(
        "GET {url} failed after 4 attempts: {}",
        last_err.unwrap_or_else(|| "unknown error".into())
    )
}

fn sanitize(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' || c == '.' || c == '~' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_version() {
        let e = CatalogEntry {
            slug: "angular~21".into(),
            name: "Angular".into(),
            type_: "angular".into(),
            version: "21".into(),
            release: "21.2.16".into(),
            db_size: 0,
            links: serde_json::Value::Null,
        };
        assert_eq!(e.library(), "angular");
        assert_eq!(e.derived_version(), "21");
    }

    #[test]
    fn unversioned_slug() {
        let e = CatalogEntry {
            slug: "bash".into(),
            name: "Bash".into(),
            type_: "bash".into(),
            version: String::new(),
            release: "5.3".into(),
            db_size: 0,
            links: serde_json::Value::Null,
        };
        assert_eq!(e.library(), "bash");
        assert_eq!(e.derived_version(), "");
    }
}

//! Docset acquisition + extraction into SQLite.
//!
//! Supported sources:
//!   * kapeli/Dash/Zeal feed tarball -> https://kapeli.com/feeds/<Feed>.tgz
//!     (works with any local .tgz too)
//!   * a local `.docset` directory (e.g. one already unpacked by Zeal in
//!     ~/.local/share/Zeal/Zeal/docsets)
//!
//! A docset directory looks like:
//!   <Name>.docset/Contents/Resources/docSet.dsidx        (SQLite)
//!   <Name>.docset/Contents/Resources/Documents/**/*.html
//!
//! `docSet.dsidx` only names symbols: `searchIndex(id, name, type, path)`.
//! It has no text, which is why page bodies are extracted separately and both
//! are put in the same FTS corpus.

use anyhow::{bail, Context, Result};
use rusqlite::Connection;
use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::store;
use crate::text;

pub struct Options {
    pub name: String,
    pub docset: Option<PathBuf>,
    pub tgz: Option<PathBuf>,
    pub feed: Option<String>,
    pub refresh: bool,
    pub symbols: bool,
    pub chunk: usize,
}

#[derive(Debug, Default)]
pub struct Stats {
    pub pages: usize,
    pub entries: usize,
    pub symbols: usize,
    pub skipped: usize,
}

pub fn run(conn: &mut Connection, opts: &Options) -> Result<Stats> {
    let (docset_dir, source_label) = locate_docset(opts)?;
    let resources = docset_dir.join("Contents/Resources");
    let dsidx = resources.join("docSet.dsidx");
    if !dsidx.is_file() {
        bail!(
            "{} has no Contents/Resources/docSet.dsidx — not a Dash/Zeal docset",
            docset_dir.display()
        );
    }

    let idx = store::open_dsidx(&dsidx)?;
    let symbols = store::read_symbols(&idx)?;

    // path-file -> (title, kind) for pages that have a searchIndex entry
    let mut page_meta: HashMap<String, (String, String)> = HashMap::new();
    for s in &symbols {
        let file = s.path.split('#').next().unwrap_or_default();
        if file.is_empty() {
            continue;
        }
        page_meta
            .entry(file.to_string())
            .or_insert_with(|| (s.name.clone(), s.kind.clone()));
    }

    let version = read_version(&resources.join("Info.plist"));
    let mut stats = Stats::default();

    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    store::drop_doc(&tx, &opts.name)?;
    let new_doc = store::NewDoc {
        name: &opts.name,
        library: Some(&opts.name),
        version: version.as_deref(),
        release: None,
        kind: "docset",
        source: &source_label,
    };
    let doc_id = store::insert_doc(&tx, &new_doc)?;

    // ---- pages -------------------------------------------------------------
    let docs_dir = resources.join("Documents");
    let mut files = Vec::new();
    collect_html(&docs_dir, &mut files)?;
    files.sort();

    let mut page_ids: HashMap<String, i64> = HashMap::new();

    for file in &files {
        let rel = match file.strip_prefix(&docs_dir) {
            Ok(r) => r.to_string_lossy().replace('\\', "/"),
            Err(_) => continue,
        };
        let meta = page_meta.get(&rel);
        let title = meta
            .map(|(n, _)| n.clone())
            .unwrap_or_else(|| rel.rsplit('/').next().unwrap_or(&rel).to_string());
        let kind = meta.map(|(_, k)| k.clone()).unwrap_or_else(|| "page".to_string());

        let html = match fs::read_to_string(file) {
            Ok(h) => h,
            Err(_) => {
                stats.skipped += 1;
                continue;
            }
        };

        match ingest_page(&tx, doc_id, &rel, &title, &kind, &html, opts.chunk)? {
            Some((page_id, n)) => {
                page_ids.insert(rel.clone(), page_id);
                stats.pages += 1;
                stats.entries += n;
            }
            None => stats.skipped += 1,
        }
    }

    // ---- symbol rows -------------------------------------------------------
    if opts.symbols {
        for s in &symbols {
            if s.name.trim().is_empty() || s.kind.is_empty() {
                continue;
            }
            let file = s.path.split('#').next().unwrap_or_default();
            let page_id = page_ids.get(file).copied();
            // Apple-style anchors (`#//apple_ref/Builtin/printf`) are noise; keep
            // the page path and only keep a plain `#anchor` if one is present.
            let clean_path = match s.path.split_once('#') {
                Some((f, anchor)) if !anchor.starts_with("//") => format!("{f}#{anchor}"),
                Some((f, _)) => f.to_string(),
                None => s.path.clone(),
            };
            let body = format!("{} ({}) {}", s.name, s.kind, clean_path);
            store::insert_entry(
                &tx,
                doc_id,
                page_id,
                &s.name,
                &format!("symbol:{}", s.kind),
                Some(&clean_path),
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

/// Shared page pipeline: HTML -> flattened text -> sectioned chunks -> entries.
///
/// Used by every source (Dash/Zeal docsets, DevDocs packages, ...). Returns the
/// page id and how many entries were written, or `None` if the page was empty
/// or unparseable.
pub fn ingest_page(
    conn: &Connection,
    doc_id: i64,
    path: &str,
    title: &str,
    kind: &str,
    html: &str,
    chunk: usize,
) -> Result<Option<(i64, usize)>> {
    if html.len() > 8 * 1024 * 1024 {
        return Ok(None);
    }
    let marked = text::mark_headings(&text::strip_tables(html));
    let flat = match html2text::from_read(marked.as_bytes(), 100) {
        Ok(s) => s,
        Err(_) => return Ok(None),
    };
    let chunks = text::chunk(&text::clean_noise(&flat), chunk, title);
    // Junk filter: sub-80-char fragments rank on nothing and pad the corpus.
    // Duplicates happen when several sections share boilerplate.
    let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let kept: Vec<&text::Chunk> = chunks
        .iter()
        .filter(|c| c.body.chars().count() >= 80)
        .filter(|c| seen.insert(c.body.as_str()))
        .collect();
    if kept.is_empty() {
        return Ok(None);
    }
    let page_id = store::insert_page(conn, doc_id, path, Some(title), Some(kind))?;
    let mut n = 0;
    for (i, c) in kept.iter().enumerate() {
        store::insert_entry(
            conn,
            doc_id,
            Some(page_id),
            &c.heading,
            kind,
            Some(path),
            i as i64,
            &c.body,
        )?;
        n += 1;
    }
    Ok(Some((page_id, n)))
}

fn locate_docset(opts: &Options) -> Result<(PathBuf, String)> {
    if let Some(dir) = &opts.docset {
        let dir = normalize_docset(dir)?;
        return Ok((dir.clone(), format!("file:{}", dir.display())));
    }

    let tgz = if let Some(t) = &opts.tgz {
        t.clone()
    } else {
        let feed = opts
            .feed
            .clone()
            .unwrap_or_else(|| guess_feed_name(&opts.name));
        let cache = store::cache_root().join("feeds");
        fs::create_dir_all(&cache)?;
        let dest = cache.join(format!("{feed}.tgz"));
        if opts.refresh || !dest.is_file() {
            let url = format!("https://kapeli.com/feeds/{feed}.tgz");
            eprintln!("downloading {url}");
            download(&url, &dest)?;
        }
        dest
    };

    let unpack_root = store::docs_root().join(sanitize(&opts.name));
    let dsidx_marker = unpack_root.join(".unpacked");
    if opts.refresh || !dsidx_marker.is_file() {
        fs::create_dir_all(&unpack_root)?;
        eprintln!("extracting {}", tgz.display());
        extract_tgz(&tgz, &unpack_root)?;
        fs::write(&dsidx_marker, b"1")?;
    }

    let dir = find_docset_dir(&unpack_root)?
        .with_context(|| format!("no .docset directory under {}", unpack_root.display()))?;
    Ok((dir, format!("feed:{}", tgz.display())))
}

/// `<Name>.docset` given, or a directory containing exactly one `.docset`.
fn normalize_docset(dir: &Path) -> Result<PathBuf> {
    if dir.extension().map(|e| e == "docset").unwrap_or(false) {
        return Ok(dir.to_path_buf());
    }
    find_docset_dir(dir)?.with_context(|| format!("no .docset directory in {}", dir.display()))
}

fn find_docset_dir(root: &Path) -> Result<Option<PathBuf>> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(e) => e,
            Err(_) => continue,
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                if p.extension().map(|x| x == "docset").unwrap_or(false) {
                    if p.join("Contents/Resources/docSet.dsidx").is_file() {
                        return Ok(Some(p));
                    }
                }
                stack.push(p);
            }
        }
    }
    Ok(None)
}

fn collect_html(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(&d)?.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p
                .extension()
                .and_then(|x| x.to_str())
                .map(|x| x.eq_ignore_ascii_case("html") || x.eq_ignore_ascii_case("htm"))
                .unwrap_or(false)
            {
                out.push(p);
            }
        }
    }
    Ok(())
}

fn download(url: &str, dest: &Path) -> Result<()> {
    let resp = reqwest::blocking::Client::builder()
        .user_agent("docsx/0.1")
        .build()?
        .get(url)
        .send()
        .with_context(|| format!("GET {url}"))?;
    if !resp.status().is_success() {
        bail!("GET {url} -> HTTP {}", resp.status());
    }
    let bytes = resp.bytes()?;
    if bytes.len() < 100_000 {
        bail!(
            "GET {url} returned {} bytes — probably not a docset (check the feed name)",
            bytes.len()
        );
    }
    let tmp = dest.with_extension("part");
    let mut file = fs::File::create(&tmp)?;
    let mut data: &[u8] = bytes.as_ref();
    std::io::copy(&mut data, &mut file)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, dest)?;
    Ok(())
}

fn extract_tgz(tgz: &Path, dest: &Path) -> Result<()> {
    let file = fs::File::open(tgz)?;
    let gz = flate2::read::GzDecoder::new(file);
    let mut ar = tar::Archive::new(gz);
    ar.set_preserve_permissions(false);
    for entry in ar.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.to_path_buf();
        if path.is_absolute() || path.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
            continue; // refuse traversal
        }
        let out = dest.join(&path);
        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent)?;
        }
        if entry.header().entry_type().is_file() {
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf)?;
            fs::write(&out, &buf)?;
        }
    }
    Ok(())
}

fn read_version(plist: &Path) -> Option<String> {
    let text = fs::read_to_string(plist).ok()?;
    for key in ["CFBundleShortVersionString", "CFBundleVersion"] {
        let marker = format!("<key>{key}</key>");
        if let Some(pos) = text.find(&marker) {
            let rest = &text[pos + marker.len()..];
            if let Some(s) = rest.find("<string>") {
                let start = s + "<string>".len();
                if let Some(e) = rest[start..].find("</string>") {
                    let v = rest[start..start + e].trim();
                    if !v.is_empty() {
                        return Some(v.to_string());
                    }
                }
            }
        }
    }
    None
}

/// "python 3" -> "Python_3"; "Rust" -> "Rust"; "tailwind css" -> "Tailwind_CSS"
pub fn guess_feed_name(name: &str) -> String {
    name.split_whitespace()
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join("_")
}

fn sanitize(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' || c == '.' { c } else { '_' })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feed_names() {
        assert_eq!(guess_feed_name("rust"), "Rust");
        assert_eq!(guess_feed_name("python 3"), "Python_3");
        assert_eq!(guess_feed_name("tailwind css"), "Tailwind_Css");
    }

    #[test]
    fn sanitizes() {
        assert_eq!(sanitize("Python 3"), "Python_3");
    }
}

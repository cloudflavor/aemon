//! Git repository source: documentation that only exists as files in a repo.
//!
//! This is how the gaps get filled. DevDocs carries no serde attribute reference
//! (the pages live in `serde-rs/serde-rs.github.io`) and its Docker docset is from
//! 2021 while Docker's real manual is markdown in `docker/docs`.
//!
//!   aemon repo docker/docs --path content --name docker-docs
//!   aemon repo serde-rs/serde-rs.github.io --name serde-attrs
//!
//! A shallow clone is cached under ~/.cache/aemon/repos and re-used; `--refresh`
//! pulls again. Markdown and HTML are both accepted: markdown is chunked by its own
//! headings, HTML goes through the same extractor as DevDocs pages.

use anyhow::{bail, Context, Result};
use rusqlite::Connection;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::ingest::{self, Stats};
use crate::store;
use crate::text;

const TEXT_EXT: &[&str] = &["md", "mdx", "markdown", "rst", "txt", "html", "htm"];
const SKIP_DIRS: &[&str] = &[
    ".git", "node_modules", "target", "vendor", ".github", "test", "tests", "static",
    "assets", "images", "img", "_skeptic", "examples",
];

pub struct Options {
    pub repo: String,
    pub path: Option<String>,
    pub name: Option<String>,
    pub refresh: bool,
    pub chunk: usize,
    /// git tag or branch to read instead of the default branch
    pub git_ref: Option<String>,
}

pub fn ingest(conn: &mut Connection, opts: &Options) -> Result<Stats> {
    if !opts.repo.contains('/') {
        bail!("expected <owner>/<repo>, got {:?}", opts.repo);
    }
    let checkout = clone_repo(&opts.repo, opts.path.as_deref(), opts.refresh, opts.git_ref.as_deref())?;
    let root = match &opts.path {
        Some(p) => {
            let dir = checkout.join(p.trim_start_matches('/'));
            if !dir.is_dir() {
                bail!("{} has no directory {:?}", opts.repo, p);
            }
            dir
        }
        None => checkout.clone(),
    };

    let corpus = opts.name.clone().unwrap_or_else(|| {
        format!("{}", opts.repo.replace('/', "-"))
    });

    let mut files = Vec::new();
    collect(&root, &mut files)?;
    // Generated HTML next to its markdown source would be indexed twice (serde's
    // site has both `_src/attr-x.md` and `attr-x.html`). Keep the markdown.
    let md_stems: std::collections::HashSet<String> = files
        .iter()
        .filter(|p| is_markdown(p))
        .filter_map(|p| p.file_stem().map(|s| s.to_string_lossy().to_lowercase()))
        .collect();
    files.retain(|p| {
        let ext = p
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if ext == "html" || ext == "htm" {
            let stem = p
                .file_stem()
                .map(|s| s.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            !md_stems.contains(&stem)
        } else {
            true
        }
    });
    files.sort();
    if files.is_empty() {
        bail!("no documentation files under {}", root.display());
    }

    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    store::drop_doc(&tx, &corpus)?;
    let new_doc = store::NewDoc {
        name: &corpus,
        library: Some(&corpus),
        version: opts.git_ref.as_deref(),
        release: opts.git_ref.as_deref(),
        kind: "repo",
        source: &format!("https://github.com/{}", opts.repo),
    };
    let doc_id = store::insert_doc(&tx, &new_doc)?;

    let mut stats = Stats::default();
    for file in &files {
        let rel = file
            .strip_prefix(&root)
            .unwrap_or(file)
            .to_string_lossy()
            .replace('\\', "/");
        let raw = match fs::read_to_string(file) {
            Ok(s) => s,
            Err(_) => {
                stats.skipped += 1;
                continue;
            }
        };
        if raw.len() > 2 * 1024 * 1024 {
            stats.skipped += 1;
            continue;
        }
        let ext = file
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();

        let result = if ext == "html" || ext == "htm" {
            let title = first_html_heading(&raw).unwrap_or_else(|| name_of(&rel));
            ingest::ingest_page(&tx, doc_id, &rel, &title, "doc", &raw, opts.chunk)?
        } else {
            ingest_markdown(&tx, doc_id, &rel, &corpus, &raw, opts.chunk)?
        };
        match result {
            Some((_, n)) => {
                stats.pages += 1;
                stats.entries += n;
            }
            None => stats.skipped += 1,
        }
    }
    tx.commit()?;
    Ok(stats)
}

fn clone_repo(
    repo: &str,
    path: Option<&str>,
    refresh: bool,
    git_ref: Option<&str>,
) -> Result<PathBuf> {
    let slug = match git_ref {
        Some(r) => format!("{}-{}", repo.replace('/', "-"), r.replace('/', "_")),
        None => repo.replace('/', "-"),
    };
    let dir = store::cache_root().join("repos").join(&slug);
    if dir.join(".git").is_dir() && !refresh {
        return Ok(dir);
    }
    if dir.exists() {
        fs::remove_dir_all(&dir).ok();
    }
    if let Some(parent) = dir.parent() {
        fs::create_dir_all(parent)?;
    }
    eprintln!("cloning https://github.com/{repo}");
    let url = format!("https://github.com/{repo}");
    let mut cmd = Command::new("git");
    cmd.arg("clone").arg("--depth").arg("1");
    if let Some(r) = git_ref {
        cmd.arg("--branch").arg(r);
    }
    cmd.args(["--filter=blob:none", "--no-checkout", &url]).arg(&dir);
    let out = cmd.output().context("running git clone (is git installed?)")?;
    if !out.status.success() {
        bail!(
            "git clone failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    // Only materialise what we were asked for: azure-docs is ~2 GB, its articles
    // directory is a fraction of that.
    let specs: Vec<String> = match path {
        Some(p) => {
            let p = p.trim_start_matches('/');
            vec![p.to_string(), format!("{p}/"), format!("{p}/**")]
        }
        None => vec!["*".to_string()],
    };
    let mut sparse = Command::new("git");
    sparse.current_dir(&dir);
    sparse.args(["sparse-checkout", "set", "--no-cone"]);
    for spec in &specs {
        sparse.arg(spec);
    }
    let _ = sparse.output();
    let out = Command::new("git")
        .current_dir(&dir)
        .args(["checkout"])
        .output()?;
    if !out.status.success() {
        bail!(
            "git checkout failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(dir)
}

fn collect(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = fs::read_dir(&d) else { continue };
        for e in entries.flatten() {
            let p = e.path();
            let fname = e.file_name().to_string_lossy().to_string();
            if p.is_dir() {
                if SKIP_DIRS.contains(&fname.as_str()) || fname.starts_with('.') {
                    continue;
                }
                stack.push(p);
            } else if let Some(ext) = p.extension().and_then(|x| x.to_str()) {
                if TEXT_EXT.contains(&ext.to_ascii_lowercase().as_str()) {
                    out.push(p);
                }
            }
        }
    }
    Ok(())
}

/// Markdown -> chunks, using the file's own headings as section boundaries.
fn ingest_markdown(
    conn: &Connection,
    doc_id: i64,
    rel: &str,
    corpus: &str,
    raw: &str,
    chunk: usize,
) -> Result<Option<(i64, usize)>> {
    ingest_markdown_as(conn, doc_id, rel, corpus, raw, chunk, "doc")
}

/// Same, with an explicit entry kind (used by the llms.txt / package sources).
pub fn ingest_markdown_as(
    conn: &Connection,
    doc_id: i64,
    rel: &str,
    _corpus: &str,
    raw: &str,
    chunk: usize,
    kind: &str,
) -> Result<Option<(i64, usize)>> {
    let body = strip_front_matter(raw, _corpus);
    let marked = markdown_headings(&body);
    let title = first_markdown_heading(&body).unwrap_or_else(|| name_of(rel));
    let chunks = text::chunk(&text::clean_noise(&marked), chunk, &title);
    let mut kept: Vec<&text::Chunk> = Vec::new();
    let mut seen: std::collections::HashSet<&str> = Default::default();
    for c in &chunks {
        if c.body.chars().count() >= 80 && seen.insert(c.body.as_str()) {
            kept.push(c);
        }
    }
    if kept.is_empty() {
        return Ok(None);
    }
    let page_id = store::insert_page(conn, doc_id, rel, Some(&title), Some(kind))?;
    for (i, c) in kept.iter().enumerate() {
        store::insert_entry(
            conn,
            doc_id,
            Some(page_id),
            &c.heading,
            kind,
            Some(rel),
            i as i64,
            &c.body,
        )?;
    }
    Ok(Some((page_id, kept.len())))
}

/// YAML front matter and MDX/import noise would otherwise become the first chunk.
fn strip_front_matter<'a>(raw: &'a str, corpus: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut lines = raw.lines().peekable();
    if let Some(first) = lines.peek() {
        if first.trim() == "---" {
            lines.next();
            for l in lines.by_ref() {
                if l.trim() == "---" {
                    break;
                }
            }
        }
    }
    for l in lines {
        let t = l.trim_start();
        if t.starts_with("import ") || t.starts_with("export const") {
            continue;
        }
        // Hugo/DevDocs shortcodes carry no prose
        if t.contains("{{<") || t.contains("{{%") {
            continue;
        }
        out.push_str(l);
        out.push('\n');
    }
    if !out.contains(corpus) {
        // nothing to do; kept for clarity
    }
    out
}

/// `## Heading` -> `§§H§§Heading`, so the shared chunker splits on it.
fn markdown_headings(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut in_fence = false;
    for line in body.lines() {
        let t = line.trim_start();
        if t.starts_with("```") || t.starts_with("~~~") {
            in_fence = !in_fence;
            out.push_str(line);
            out.push('\n');
            continue;
        }
        if !in_fence {
            let hashes = t.chars().take_while(|c| *c == '#').count();
            if (1..=4).contains(&hashes) && t[hashes..].starts_with(' ') {
                out.push_str(text::MARK);
                out.push_str(t[hashes..].trim());
                out.push('\n');
                continue;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn first_markdown_heading(body: &str) -> Option<String> {
    body.lines()
        .map(|l| l.trim_start())
        .find(|l| l.starts_with("# "))
        .map(|l| text::clean_title(l[2..].trim()))
        .filter(|s| !s.is_empty())
}

fn first_html_heading(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let at = lower.find("<h1")?;
    let open_end = at + lower[at..].find('>')? + 1;
    let close = open_end + lower[open_end..].find("</h1>")?;
    let raw = &html[open_end..close];
    let text = raw.split('<').next().unwrap_or(raw).trim();
    Some(text::clean_title(text)).filter(|s| !s.is_empty())
}

fn is_markdown(p: &Path) -> bool {
    matches!(
        p.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref(),
        Some("md") | Some("mdx") | Some("markdown")
    )
}

fn name_of(rel: &str) -> String {
    Path::new(rel)
        .file_stem()
        .map(|s| s.to_string_lossy().replace(['-', '_'], " "))
        .unwrap_or_else(|| rel.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_markdown_headings_but_not_inside_fences() {
        let md = "# Title\n\ntext\n\n```sh\n# not a heading\n```\n\n## Section\n\nmore\n";
        let out = markdown_headings(md);
        assert!(out.contains(&format!("{}Title", text::MARK)), "{out}");
        assert!(out.contains("## Section") == false);
        assert!(out.contains("# not a heading"), "{out}");
        assert!(out.contains(&format!("{}Section", text::MARK)), "{out}");
    }

    #[test]
    fn strips_front_matter_and_shortcodes() {
        let md = "---\ntitle: x\n---\n{{< note >}}\n# Real\n\nbody text here\n";
        let out = strip_front_matter(md, "x");
        assert!(!out.contains("title: x"), "{out}");
        assert!(!out.contains("note"), "{out}");
        assert!(out.contains("# Real"), "{out}");
    }

    #[test]
    fn finds_h1() {
        assert_eq!(
            first_html_heading("<html><h1 class=\"x\">Attributes</h1>"),
            Some("Attributes".to_string())
        );
    }
}

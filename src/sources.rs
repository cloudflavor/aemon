//! Source manifest: the *recipe* for a corpus, not the corpus.
//!
//! The extracted text is a derivative of other people's documentation, so it is not
//! published. What is published is how to rebuild it: one command per corpus, with
//! the URL, the sub-path, and the licence that applies. Anyone can then crawl the
//! sources themselves and end up with their own copy — legally their own call, and
//! reproducible, which is what matters.
//!
//!   aemon sources                 # text recipe (commands, grouped)
//!   aemon sources --format json   # same, structured (kind, url, args, licence)
//!   aemon sources --license-policy redistributable   # only what may be re-published

use anyhow::Result;
use rusqlite::Connection;

use crate::crawl;

#[derive(Debug, Clone)]
pub struct Recipe {
    /// devdocs | crate | repo | llms | pkg | apple | crawl
    pub kind: String,
    pub name: String,
    pub url: String,
    pub path: Option<String>,
    pub command: String,
    pub license: Option<String>,
    pub attribution: Option<String>,
    pub chunks: i64,
}

fn license_rank(l: &str) -> u8 {
    // 0 = freely redistributable with notice, 2 = do not redistribute
    match l.to_ascii_lowercase().as_str() {
        "mit" | "bsd" | "apache-2.0" | "cc-by" | "cc-by-4.0" | "cc-by-sa" | "cc-by-sa-4.0"
        | "isc" | "unlicense" | "vim" | "postgresql" | "psf" => 0,
        "gpl" | "gfdl" | "agpl-3.0" | "mpl-2.0" | "noassertion" => 1,
        "proprietary" | "cc-by-nc-sa" => 2,
        _ => 1, // unknown: treat as "check before publishing"
    }
}

pub fn collect(conn: &Connection) -> Result<Vec<Recipe>> {
    let mut out = Vec::new();
    let mut stmt = conn.prepare(
        "select d.kind, d.name, coalesce(d.source,''), d.source_path, d.license, d.attribution,
                (select count(*) from entries e where e.doc_id = d.id)
           from docs d
          order by d.kind, d.name",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, Option<String>>(5)?,
            r.get::<_, i64>(6)?,
        ))
    })?;
    for row in rows {
        let (kind, name, source, path, license, attribution, chunks) = row?;
        let command = match kind.as_str() {
            "devdocs" => {
                let slug = source.rsplit('/').next().unwrap_or("").replace(".tar.gz", "");
                format!("aemon devdocs add {slug}")
            }
            "crate" => {
                // https://docs.rs/crate/<name>/<version>/json
                let parts: Vec<&str> = source.split('/').collect();
                let crate_name = parts.get(4).copied().unwrap_or(&name);
                let version = parts.get(5).copied().unwrap_or("latest");
                if version == "latest" {
                    format!("aemon crate {crate_name}")
                } else {
                    format!("aemon crate {crate_name}@{version}")
                }
            }
            "repo" => {
                let repo = source.trim_start_matches("https://github.com/");
                let mut cmd = format!("aemon repo {repo}");
                if let Some(p) = &path {
                    if !p.is_empty() && p != "." {
                        cmd.push_str(&format!(" --path {p}"));
                    }
                }
                cmd.push_str(&format!(" --name {name}"));
                cmd
            }
            "llms" | "llms-index" => format!("aemon llms {source} --name {name}"),
            "pkg" => {
                let lang = if source.contains("pypi.org") { " --lang pypi" } else { "" };
                format!("aemon pkg {name}{lang}")
            }
            "apple" => {
                let framework = source
                    .trim_end_matches(".json")
                    .rsplit('/')
                    .next()
                    .unwrap_or(&name);
                format!("aemon apple {framework}")
            }
            _ => format!("# {kind}: {source}"),
        };
        out.push(Recipe {
            kind,
            name,
            url: source,
            path,
            command,
            license,
            attribution,
            chunks,
        });
    }
    // crawled sites come from the crawler table, where the include prefix lives
    for src in crawl::sources(conn)? {
        out.push(Recipe {
            kind: "crawl".into(),
            name: src.name.clone(),
            url: src.base_url.clone(),
            path: if src.include.is_empty() { None } else { Some(src.include.clone()) },
            command: format!(
                "aemon crawl add {} {}{} --max-pages {}",
                src.name,
                src.base_url,
                if src.include.is_empty() {
                    String::new()
                } else {
                    format!(" --include {}", src.include)
                },
                src.max_pages
            ),
            license: None,
            attribution: None,
            chunks: 0,
        });
    }
    out.sort_by(|a, b| a.kind.cmp(&b.kind).then(a.name.cmp(&b.name)));
    Ok(out)
}

pub fn to_text(recipes: &[Recipe]) -> String {
    let mut out = String::new();
    out.push_str("# How to rebuild this documentation corpus\n");
    out.push_str("#\n# The extracted text is a derivative work of the sources below, so it is not\n");
    out.push_str("# redistributed. These are the sources themselves: one command per corpus.\n");
    out.push_str("# Licence column: free = redistribute with notice, check = obligations apply,\n");
    out.push_str("# avoid = do not redistribute.\n\n");
    out.push_str("# Whole DevDocs catalog at once:\n#   aemon devdocs add --all\n\n");
    let mut last_kind = String::new();
    for r in recipes {
        if r.kind != last_kind {
            out.push_str(&format!("\n## {}\n", r.kind));
            last_kind = r.kind.clone();
        }
        let lic = match license_rank(r.license.as_deref().unwrap_or("")) {
            0 => "free",
            2 => "avoid",
            _ => "check",
        };
        out.push_str(&format!(
            "{:<96} # {:<5} {}\n",
            r.command,
            lic,
            r.license.as_deref().unwrap_or("unknown")
        ));
    }
    out
}

pub fn to_json(recipes: &[Recipe]) -> String {
    let items: Vec<serde_json::Value> = recipes
        .iter()
        .map(|r| {
            serde_json::json!({
                "kind": r.kind,
                "name": r.name,
                "url": r.url,
                "path": r.path,
                "command": r.command,
                "license": r.license,
                "redistributable": license_rank(r.license.as_deref().unwrap_or("")) == 0,
                "attribution": r.attribution,
                "chunks": r.chunks,
            })
        })
        .collect();
    serde_json::to_string_pretty(&serde_json::json!({
        "note": "Sources, not content. The extracted text is not redistributed.",
        "corpora": items.len(),
        "sources": items,
    }))
    .unwrap_or_default()
}

pub fn to_shell(recipes: &[Recipe]) -> String {
    let mut out = String::from("#!/bin/sh\n# Rebuild the corpus from source.\nset -e\n");
    for r in recipes {
        if r.kind == "crawl" {
            continue;
        }
        out.push_str(&r.command);
        out.push('\n');
    }
    out.push_str("# crawled sites (run these once, then schedule `aemon crawl run`)\n");
    for r in recipes.iter().filter(|r| r.kind == "crawl") {
        out.push_str(&r.command);
        out.push('\n');
    }
    out
}

//! docs.rs source: rustdoc JSON for any crate, exact version.
//!
//!   https://docs.rs/crate/<name>/<version>/json   (application/zstd)
//!
//! The JSON gives structured items (`index`) plus canonical paths (`paths`), which
//! is the Rust long tail DevDocs does not carry (serde, axum, ratatui, ...). One
//! entry per documented item, one page per module, so search results read like
//! `axum::extract::Path` rather than like a chunk of prose.

use anyhow::{bail, Context, Result};
use rusqlite::Connection;
use serde_json::Value;
use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;

use crate::ingest::Stats;
use crate::store;
use crate::text;

pub fn crate_json_url(name: &str, version: &str) -> String {
    format!("https://docs.rs/crate/{name}/{version}/json")
}

/// Facade crates (`clap`, `sqlx`, `ratatui`) re-export everything from sibling
/// crates, so their own rustdoc JSON is nearly empty. Follow those siblings once.
pub fn ingest_following(
    conn: &mut Connection,
    spec: &str,
    min_docs_chars: usize,
    depth: usize,
) -> Result<(Stats, Vec<String>)> {
    let parent = spec.split('@').next().unwrap_or(spec).to_string();
    let mut stats = ingest(conn, spec, min_docs_chars)?;
    let mut followed = Vec::new();
    if stats.entries >= 20 || depth == 0 {
        return Ok((stats, followed));
    }
    for sibling in reexport_siblings(spec) {
        // docs.rs addresses crates with hyphens; rustdoc reports them with underscores
        let mut names = vec![sibling.replace('_', "-")];
        if names[0] != sibling {
            names.push(sibling.clone());
        }
        for name in names {
            if let Ok(s) = ingest_as(conn, &name, min_docs_chars, Some(&parent)) {
                eprintln!("  followed {name}: {} items", s.entries);
                stats.pages += s.pages;
                stats.entries += s.entries;
                stats.skipped += s.skipped;
                followed.push(name);
                break;
            }
        }
    }
    Ok((stats, followed))
}

/// Sibling crates named `<crate>-*` in the cached rustdoc JSON's external_crates.
fn reexport_siblings(spec: &str) -> Vec<String> {
    let (name, version) = match spec.split_once('@') {
        Some((n, v)) => (n.to_string(), v.to_string()),
        None => (spec.to_string(), "latest".to_string()),
    };
    let path = cache_path(&name, &version);
    let Ok(json) = decode_zstd(&path) else {
        return Vec::new();
    };
    let Ok(doc) = serde_json::from_slice::<Value>(&json) else {
        return Vec::new();
    };
    let Some(ext) = doc["external_crates"].as_object() else {
        return Vec::new();
    };
    let prefixes = [format!("{name}-"), format!("{}_", name.replace('-', "_"))];
    let mut out: Vec<String> = ext
        .values()
        .filter_map(|v| v["name"].as_str())
        .filter(|n| *n != name)
        .filter(|n| {
            prefixes
                .iter()
                .any(|p| n.starts_with(p.as_str()) || n.replace('_', "-").starts_with(p.as_str()))
        })
        .map(|n| n.to_string())
        .collect();
    out.sort();
    out.dedup();
    out.truncate(4);
    out
}

/// Ingest `name[@version]` (version defaults to `latest`).
pub fn ingest(conn: &mut Connection, spec: &str, min_docs_chars: usize) -> Result<Stats> {
    ingest_as(conn, spec, min_docs_chars, None)
}

/// `library` overrides the library the corpus belongs to (used for re-exported
/// sub-crates so one `-l` reaches all of them).
pub fn ingest_as(
    conn: &mut Connection,
    spec: &str,
    min_docs_chars: usize,
    library: Option<&str>,
) -> Result<Stats> {
    let (name, version) = match spec.split_once('@') {
        Some((n, v)) => (n.to_string(), v.to_string()),
        None => (spec.to_string(), "latest".to_string()),
    };
    if name.is_empty() {
        bail!("empty crate name");
    }

    let cached = cache_path(&name, &version);
    if !cached.is_file() {
        let url = crate_json_url(&name, &version);
        eprintln!("downloading {url}");
        let bytes = http_get(&url)?;
        if let Some(dir) = cached.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&cached, &bytes)?;
    }

    let json = decode_zstd(&cached)?;
    let doc: Value = serde_json::from_slice(&json).context("parsing rustdoc json")?;
    let crate_version = doc["crate_version"].as_str().unwrap_or(&version).to_string();
    let index = doc["index"].as_object().context("rustdoc json has no index")?;
    let paths = doc["paths"].as_object().cloned().unwrap_or_default();

    // id -> canonical path, and module grouping
    let mut canonical: HashMap<i64, Vec<String>> = HashMap::new();
    for (id, p) in &paths {
        let Some(id) = id.parse::<i64>().ok() else { continue };
        let path: Vec<String> = p["path"]
            .as_array()
            .map(|a| a.iter().filter_map(|s| s.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        if !path.is_empty() {
            canonical.insert(id, path);
        }
    }

    let corpus = if version == "latest" {
        name.clone()
    } else {
        format!("{name}~{version}")
    };
    let source = crate_json_url(&name, &version);

    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    store::drop_doc(&tx, &corpus)?;
    let library_name = library.unwrap_or(&name).to_string();
    let new_doc = store::NewDoc {
        name: &corpus,
        library: Some(&library_name),
        version: Some(&version),
        release: Some(&crate_version),
        kind: "crate",
        source: &source,
    };
    let doc_id = store::insert_doc(&tx, &new_doc)?;

    let mut stats = Stats::default();
    let mut page_ids: HashMap<String, i64> = HashMap::new();
    let mut items: Vec<(i64, &Value)> = Vec::new();
    for (id, item) in index {
        if let Ok(id) = id.parse::<i64>() {
            items.push((id, item));
        }
    }
    // deterministic order so re-ingests produce identical rowids
    items.sort_by_key(|(id, _)| *id);

    for (id, item) in items {
        let kind = item["inner"]
            .as_object()
            .and_then(|m| m.keys().next())
            .cloned()
            .unwrap_or_else(|| "item".into());
        // The documented surface: modules have no useful body, variants/fields are
        // noise on their own; everything else is a real API item.
        if matches!(kind.as_str(), "module" | "use" | "variant" | "struct_field") {
            continue;
        }
        // unnamed items are impl blocks / anonymous items: no useful title
        let item_name = item["name"].as_str().unwrap_or("").to_string();
        if item_name.is_empty() && !canonical.contains_key(&id) {
            continue;
        }
        let docs = item["docs"].as_str().unwrap_or("").to_string();
        let signature = render_signature(&kind, item);
        if docs.chars().count() < min_docs_chars && signature.is_empty() {
            stats.skipped += 1;
            continue;
        }

        let path = canonical
            .get(&id)
            .cloned()
            .unwrap_or_else(|| vec![name.clone(), item_name.clone()]);
        let title = path.join("::");
        let module = if path.len() > 1 {
            path[..path.len() - 1].join("::")
        } else {
            name.clone()
        };

        let mut body = String::new();
        if !signature.is_empty() {
            body.push_str("```rust\n");
            body.push_str(&signature);
            body.push_str("\n```\n\n");
        }
        body.push_str(&text::clean_noise(&docs));
        let body = body.trim().to_string();
        if body.chars().count() < 80 {
            stats.skipped += 1;
            continue;
        }

        let page_id = match page_ids.get(&module) {
            Some(id) => *id,
            None => {
                let pid = store::insert_page(&tx, doc_id, &module, Some(&module), Some(&kind))?;
                page_ids.insert(module.clone(), pid);
                stats.pages += 1;
                pid
            }
        };

        store::insert_entry(
            &tx,
            doc_id,
            Some(page_id),
            &title,
            &format!("item:{kind}"),
            Some(&title),
            0,
            &body,
        )?;
        stats.entries += 1;
    }

    tx.commit()?;
    Ok(stats)
}

fn cache_path(name: &str, version: &str) -> PathBuf {
    store::cache_root()
        .join("docsrs")
        .join(format!("{name}@{version}.json.zst"))
}

fn http_get(url: &str) -> Result<Vec<u8>> {
    let client = reqwest::blocking::Client::builder()
        .user_agent("aemon/0.1")
        .connect_timeout(std::time::Duration::from_secs(20))
        .timeout(std::time::Duration::from_secs(180))
        .build()?;
    let mut last = None;
    for attempt in 1..=4u64 {
        match client.get(url).send() {
            Ok(resp) if resp.status().is_success() => return Ok(resp.bytes()?.to_vec()),
            Ok(resp) if resp.status().as_u16() == 404 => {
                bail!("{url} -> 404 (docs.rs has no build for that version)")
            }
            Ok(resp) => last = Some(format!("HTTP {}", resp.status())),
            Err(e) => last = Some(format!("{e}")),
        }
        std::thread::sleep(std::time::Duration::from_secs(2 * attempt));
    }
    bail!(
        "{url} failed after 4 attempts: {}",
        last.unwrap_or_else(|| "unknown".into())
    )
}

fn decode_zstd(path: &std::path::Path) -> Result<Vec<u8>> {
    let file = std::fs::File::open(path)?;
    let mut decoder = zstd::Decoder::new(std::io::BufReader::new(file))
        .with_context(|| format!("zstd decoding {}", path.display()))?;
    let mut out = Vec::new();
    decoder.read_to_end(&mut out)?;
    Ok(out)
}

// ---------------------------------------------------------------------------
// signature rendering (best effort: good enough to search, not to compile)
// ---------------------------------------------------------------------------

fn render_signature(kind: &str, item: &Value) -> String {
    let name = item["name"].as_str().unwrap_or("");
    let inner = &item["inner"];
    match kind {
        "function" | "method" => {
            let f = &inner["function"];
            let sig = &f["sig"];
            let args = sig["inputs"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|pair| {
                            let n = pair[0].as_str().unwrap_or("_");
                            let t = render_type(&pair[1]);
                            if n == "self" {
                                t
                            } else {
                                format!("{n}: {t}")
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            let ret = match &sig["output"] {
                Value::Null => String::new(),
                o => format!(" -> {}", render_type(o)),
            };
            format!("fn {name}({args}){ret}")
        }
        "struct" | "enum" | "union" => {
            let generics = render_generics(&inner[kind]["generics"]);
            format!("{kind} {name}{generics}")
        }
        "trait" => {
            let generics = render_generics(&inner["trait"]["generics"]);
            format!("trait {name}{generics}")
        }
        "type_alias" => {
            let t = &inner["type_alias"];
            let generics = render_generics(&t["generics"]);
            format!("type {name}{generics} = {}", render_type(&t["type"]))
        }
        "constant" => format!(
            "const {name}: {}",
            render_type(&inner["constant"]["type"])
        ),
        "static" => format!("static {name}: {}", render_type(&inner["static"]["type"])),
        "macro" => format!("macro_rules! {name}"),
        _ => String::new(),
    }
}

fn render_generics(g: &Value) -> String {
    let Some(params) = g["params"].as_array() else {
        return String::new();
    };
    let parts: Vec<String> = params
        .iter()
        .filter_map(|p| {
            let n = p["name"].as_str()?;
            Some(n.to_string())
        })
        .collect();
    if parts.is_empty() {
        String::new()
    } else {
        format!("<{}>", parts.join(", "))
    }
}

fn render_type(t: &Value) -> String {
    let Some(obj) = t.as_object() else {
        return "_".into();
    };
    let Some((kind, v)) = obj.iter().next() else {
        return "_".into();
    };
    match kind.as_str() {
        "resolved_path" => {
            let path = v["path"].as_str().unwrap_or("_");
            format!("{path}{}", render_args(&v["args"]))
        }
        "generic" => v.as_str().unwrap_or("_").to_string(),
        "primitive" => v.as_str().unwrap_or("_").to_string(),
        "borrowed_ref" => {
            let life = v["lifetime"].as_str().map(|l| format!("'{l} ")).unwrap_or_default();
            let m = if v["is_mutable"].as_bool().unwrap_or(false) {
                "mut "
            } else {
                ""
            };
            format!("&{life}{m}{}", render_type(&v["type"]))
        }
        "raw_pointer" => {
            let m = if v["is_mutable"].as_bool().unwrap_or(false) {
                "mut"
            } else {
                "const"
            };
            format!("*{m} {}", render_type(&v["type"]))
        }
        "slice" => format!("[{}]", render_type(v)),
        "array" => format!("[{}; {}]", render_type(&v["type"]), v["len"].as_str().unwrap_or("_")),
        "tuple" => {
            let inner = v
                .as_array()
                .map(|a| a.iter().map(render_type).collect::<Vec<_>>().join(", "))
                .unwrap_or_default();
            format!("({inner})")
        }
        "qualified_path" => {
            let name = v["name"].as_str().unwrap_or("_");
            format!("{}::{name}", render_type(&v["self_type"]))
        }
        "impl_trait" => "impl Trait".to_string(),
        "dyn_trait" => "dyn Trait".to_string(),
        "function_pointer" => "fn(..)".to_string(),
        "infer" => "_".to_string(),
        _ => "_".to_string(),
    }
}

fn render_args(args: &Value) -> String {
    if args.is_null() {
        return String::new();
    }
    let Some(ab) = args.get("angle_bracketed") else {
        return String::new();
    };
    let Some(list) = ab["args"].as_array() else {
        return String::new();
    };
    let parts: Vec<String> = list
        .iter()
        .map(|a| {
            if let Some(t) = a.get("type") {
                render_type(t)
            } else if let Some(l) = a.get("lifetime").and_then(|l| l.as_str()) {
                let l = l.trim_matches('"');
                if l.is_empty() {
                    "_".to_string()
                } else {
                    format!("'{l}")
                }
            } else if a.get("const").is_some() {
                "_".to_string()
            } else {
                "_".to_string()
            }
        })
        .collect();
    if parts.is_empty() {
        String::new()
    } else {
        format!("<{}>", parts.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn renders_borrowed_ref() {
        let t = json!({"borrowed_ref": {"lifetime": "a", "is_mutable": false,
                        "type": {"primitive": "str"}}});
        assert_eq!(render_type(&t), "&'a str");
    }

    #[test]
    fn renders_function_signature() {
        let item = json!({
            "name": "get",
            "inner": {"function": {"sig": {
                "inputs": [["self", {"borrowed_ref": {"lifetime": null, "is_mutable": false,
                             "type": {"generic": "Self"}}}]],
                "output": {"primitive": "u8"}
            }, "generics": {"params": []}}}
        });
        assert_eq!(
            render_signature("method", &item),
            "fn get(&Self) -> u8"
        );
    }

    #[test]
    fn renders_generic_args() {
        let t = json!({"resolved_path": {"path": "Option", "args": {"angle_bracketed": {
            "args": [{"type": {"primitive": "u8"}}]}}}});
        assert_eq!(render_type(&t), "Option<u8>");
    }
}

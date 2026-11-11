//! Apple Developer documentation.
//!
//! developer.apple.com is a JavaScript app, so nothing is scrapeable as HTML, but
//! every page has a JSON twin:
//!
//!   https://developer.apple.com/tutorials/data/documentation/swiftui.json
//!   .../data/documentation/swiftui/text.json
//!
//! Each document lists `references` to its children, so this walks the tree from a
//! framework root, renders declarations + prose + code listings, and stores one page
//! per document. Bounded by `--pages` because SwiftUI alone is several thousand.
//!
//!   aemon apple swiftui --pages 600 --jobs 8
//!   aemon apple foundation

use anyhow::{bail, Context, Result};
use rusqlite::Connection;
use serde_json::Value;
use std::collections::{HashSet, VecDeque};
use std::sync::mpsc;
use std::time::Duration;

use crate::ingest::Stats;
use crate::store;
use crate::text;

const DATA: &str = "https://developer.apple.com/tutorials/data";

pub fn ingest(
    conn: &mut Connection,
    framework: &str,
    max_pages: usize,
    jobs: usize,
) -> Result<Stats> {
    let root_url = format!("/documentation/{framework}");
    let root = fetch_json(&root_url)?;
    let title = root["metadata"]["title"]
        .as_str()
        .unwrap_or(framework)
        .to_string();
    let release = root["metadata"]["platforms"]
        .as_array()
        .and_then(|p| p.first())
        .and_then(|p| p["introducedAt"].as_str())
        .map(str::to_string);

    let corpus = format!("apple-{framework}");
    let source = format!("{DATA}{root_url}.json");

    // breadth-first over references, staying inside this framework
    let mut seen: HashSet<String> = HashSet::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    let mut pages: Vec<(String, Value)> = vec![(root_url.clone(), root.clone())];
    seen.insert(root_url.clone());
    enqueue_children(&root, framework, &mut seen, &mut queue);

    let (tx, rx) = mpsc::channel::<(String, Value)>();
    let mut in_flight = 0usize;
    while pages.len() < max_pages && (!queue.is_empty() || in_flight > 0) {
        while in_flight < jobs.max(1) && !queue.is_empty() && pages.len() + in_flight < max_pages {
            let url = queue.pop_front().unwrap();
            let tx = tx.clone();
            std::thread::spawn(move || {
                if let Ok(v) = fetch_json(&url) {
                    let _ = tx.send((url, v));
                }
            });
            in_flight += 1;
        }
        if in_flight == 0 {
            break;
        }
        match rx.recv_timeout(Duration::from_secs(60)) {
            Ok((url, v)) => {
                in_flight -= 1;
                seen.insert(url.clone());
                enqueue_children(&v, framework, &mut seen, &mut queue);
                pages.push((url, v));
            }
            Err(_) => break,
        }
    }

    if pages.is_empty() {
        bail!("no pages fetched for {framework}");
    }

    let tx2 = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    store::drop_doc(&tx2, &corpus)?;
    let new_doc = store::NewDoc {
        name: &corpus,
        library: Some(&corpus),
        version: None,
        release: release.as_deref(),
        kind: "apple",
        source: &source,
    };
    let doc_id = store::insert_doc(&tx2, &new_doc)?;

    let mut stats = Stats::default();
    for (url, doc) in &pages {
        let (title, body) = render(doc, framework);
        if body.chars().count() < 80 {
            stats.skipped += 1;
            continue;
        }
        let rel = url.trim_start_matches('/');
        match crate::repo::ingest_markdown_as(&tx2, doc_id, rel, &corpus, &body, 1400, "doc")? {
            Some((_, n)) => {
                stats.pages += 1;
                stats.entries += n;
            }
            None => stats.skipped += 1,
        }
        if title.is_empty() {
            stats.skipped += 1;
        }
    }
    tx2.commit()?;
    Ok(stats)
}

fn enqueue_children(doc: &Value, framework: &str, seen: &mut HashSet<String>, queue: &mut VecDeque<String>) {
    let Some(refs) = doc["references"].as_object() else {
        return;
    };
    for r in refs.values() {
        let Some(url) = r["url"].as_str() else { continue };
        if !url.starts_with(&format!("/documentation/{framework}")) || url.contains('#') {
            continue;
        }
        if seen.insert(url.to_string()) {
            queue.push_back(url.to_string());
        }
    }
}

fn fetch_json(path: &str) -> Result<Value> {
    let url = format!("{DATA}{path}.json");
    let client = reqwest::blocking::Client::builder()
        .user_agent("aemon/0.1")
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(60))
        .build()?;
    let resp = client.get(&url).send().with_context(|| format!("GET {url}"))?;
    if !resp.status().is_success() {
        bail!("GET {url} -> HTTP {}", resp.status());
    }
    Ok(serde_json::from_str(&resp.text()?)?)
}

// ---------------------------------------------------------------------------
// rendering
// ---------------------------------------------------------------------------

fn render(doc: &Value, framework: &str) -> (String, String) {
    let meta = &doc["metadata"];
    let title = meta["title"].as_str().unwrap_or("").to_string();
    let role = meta["roleHeading"].as_str().unwrap_or("documentation");
    let platform = meta["platforms"]
        .as_array()
        .and_then(|p| p.first())
        .map(|p| {
            format!(
                "{} {}",
                p["name"].as_str().unwrap_or(""),
                p["introducedAt"].as_str().unwrap_or("")
            )
        })
        .unwrap_or_default();

    let mut body = String::new();
    body.push_str(&format!("# {title}\n\n"));
    body.push_str(&format!("{role} · {framework} · {platform}\n\n"));

    let abstract_text = render_inline(&doc["abstract"]);
    if !abstract_text.trim().is_empty() {
        body.push_str(&abstract_text);
        body.push_str("\n\n");
    }

    if let Some(sections) = doc["primaryContentSections"].as_array() {
        for s in sections {
            render_section(s, doc, &mut body);
        }
    }

    // topic sections list the children: useful as a table of contents
    if let Some(topics) = doc["topicSections"].as_array() {
        for t in topics {
            let Some(t) = t["title"].as_str() else { continue };
            body.push_str(&format!("## {t}\n\n"));
            if let Some(ids) = t_ids(topics, t) {
                let refs = doc["references"].as_object();
                for id in ids {
                    let key = id.as_str().unwrap_or("");
                    if let Some(r) = refs.and_then(|m| m.get(key)) {
                        let name = r["title"].as_str().unwrap_or("");
                        let abs = render_inline(&r["abstract"]);
                        if name.is_empty() {
                            continue;
                        }
                        if abs.trim().is_empty() {
                            body.push_str(&format!("- `{name}`\n"));
                        } else {
                            body.push_str(&format!("- `{name}` — {}\n", text::one_line(&abs)));
                        }
                    }
                }
                body.push('\n');
            }
        }
    }
    (title, body)
}

fn t_ids<'a>(topics: &'a [Value], title: &str) -> Option<&'a Vec<Value>> {
    topics
        .iter()
        .find(|t| t["title"].as_str() == Some(title))
        .and_then(|t| t["identifiers"].as_array())
}

fn render_section(section: &Value, doc: &Value, body: &mut String) {
    match section["kind"].as_str().unwrap_or("") {
        "declarations" => {
            if let Some(decls) = section["declarations"].as_array() {
                for d in decls {
                    if let Some(tokens) = d["tokens"].as_array() {
                        let code: String = tokens
                            .iter()
                            .filter_map(|t| t["text"].as_str())
                            .collect::<Vec<_>>()
                            .join("");
                        if !code.trim().is_empty() {
                            body.push_str(&format!("```swift\n{}\n```\n\n", code.trim_end()));
                        }
                    }
                }
            }
        }
        _ => {
            if let Some(content) = section["content"].as_array() {
                for block in content {
                    render_block(block, doc, body);
                }
            }
        }
    }
}

fn render_block(block: &Value, doc: &Value, body: &mut String) {
    match block["type"].as_str().unwrap_or("") {
        "paragraph" => {
            let t = render_inline(&block["inlineContent"]);
            if !t.trim().is_empty() {
                body.push_str(&t);
                body.push_str("\n\n");
            }
        }
        "heading" => {
            let level = block["level"].as_u64().unwrap_or(2).clamp(2, 4);
            let t = block["text"].as_str().unwrap_or("");
            if !t.trim().is_empty() {
                body.push_str(&format!("{} {}\n\n", "#".repeat(level as usize), t));
            }
        }
        "codeListing" => {
            if let Some(lines) = block["code"].as_array() {
                let code: String = lines
                    .iter()
                    .filter_map(|l| l.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                body.push_str(&format!("```swift\n{code}\n```\n\n"));
            }
        }
        "unorderedList" | "orderedList" => {
            if let Some(items) = block["items"].as_array() {
                for (i, item) in items.iter().enumerate() {
                    if let Some(content) = item["content"].as_array() {
                        let mut inner = String::new();
                        for b in content {
                            render_block(b, doc, &mut inner);
                        }
                        let bullet = if block["type"].as_str() == Some("orderedList") {
                            format!("{}.", i + 1)
                        } else {
                            "-".to_string()
                        };
                        body.push_str(&format!(
                            "{bullet} {}\n",
                            text::one_line(inner.trim())
                        ));
                    }
                }
                body.push('\n');
            }
        }
        "aside" => {
            if let Some(content) = block["content"].as_array() {
                for b in content {
                    render_block(b, doc, body);
                }
            }
        }
        "row" | "columns" => {
            if let Some(content) = block["content"].as_array() {
                for b in content {
                    render_block(b, doc, body);
                }
            }
        }
        _ => {}
    }
}

fn render_inline(inline: &Value) -> String {
    let Some(items) = inline.as_array() else {
        return String::new();
    };
    let mut out = String::new();
    for item in items {
        match item["type"].as_str().unwrap_or("") {
            "text" => out.push_str(item["text"].as_str().unwrap_or("")),
            "codeVoice" => {
                out.push('`');
                out.push_str(item["code"].as_str().unwrap_or(""));
                out.push('`');
            }
            "reference" => {
                let id = item["identifier"].as_str().unwrap_or("");
                let name = id.rsplit('/').next().unwrap_or(id);
                out.push('`');
                out.push_str(name);
                out.push('`');
            }
            "emphasis" | "strong" => out.push_str(&render_inline(&item["inlineContent"])),
            "image" | "newTerm" => {
                if let Some(n) = item["title"].as_str().or(item["text"].as_str()) {
                    out.push_str(n);
                }
            }
            _ => {}
        }
    }
    out
}

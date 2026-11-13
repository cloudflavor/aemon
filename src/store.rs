//! SQLite storage: schema (via `migrations/`), writes, and ranked retrieval.
//!
//! Retrieval is two-stage:
//!   1. FTS5/BM25 pulls `candidates` (with `tokenchars '_'` so symbols and flags
//!      stay single tokens),
//!   2. a heuristic re-score on kind + title hits; optionally the caller then
//!      reranks with a model (`src/model.rs`) and the result is cached in
//!      `rerank_cache`.
//!
//! BM25 scores are negative (more negative = better), so relevance is `-score`.

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::Serialize;
use std::collections::HashMap;
use std::fmt::Write;
use std::path::{Path, PathBuf};

pub fn default_db_path() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join(".local/share/aemon/aemon.db")
}

pub fn cache_root() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join(".cache/aemon")
}

pub fn docs_root() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join(".local/share/aemon/docsets")
}

pub fn open(path: &Path) -> Result<Connection> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    // Bulk imports hold the write lock for a whole docset; waiters must be patient.
    conn.busy_timeout(std::time::Duration::from_mins(5))?;
    crate::migrations::migrate(&conn)?;
    Ok(conn)
}

/// Read-only view of a docset's own index (`docSet.dsidx`).
pub fn open_dsidx(path: &Path) -> Result<Connection> {
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("opening {}", path.display()))
}

#[derive(Debug, Clone)]
pub struct Symbol {
    pub name: String,
    pub kind: String,
    pub path: String,
}

pub fn read_symbols(conn: &Connection) -> Result<Vec<Symbol>> {
    let mut stmt =
        conn.prepare("select name, coalesce(type, ''), coalesce(path, '') from searchIndex")?;
    let rows = stmt.query_map([], |r| {
        Ok(Symbol {
            name: r.get(0)?,
            kind: r.get(1)?,
            path: r.get(2)?,
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

/// Delete a corpus. Children are removed explicitly (and in order) so the FTS
/// delete triggers fire even if `foreign_keys` is off.
pub fn drop_doc(conn: &Connection, name: &str) -> Result<()> {
    let doc_id: Option<i64> = conn
        .query_row("select id from docs where name = ?1", params![name], |r| {
            r.get(0)
        })
        .optional()?;
    let Some(doc_id) = doc_id else { return Ok(()) };
    conn.execute("delete from entries where doc_id = ?1", params![doc_id])?;
    conn.execute("delete from pages where doc_id = ?1", params![doc_id])?;
    conn.execute("delete from docs where id = ?1", params![doc_id])?;
    Ok(())
}

pub struct NewDoc<'a> {
    /// unique key for this corpus row, e.g. "angular~21" or "rust"
    pub name: &'a str,
    /// library the row belongs to, e.g. "angular"
    pub library: Option<&'a str>,
    pub version: Option<&'a str>,
    /// exact upstream release, e.g. "21.2.16"
    pub release: Option<&'a str>,
    /// "devdocs" | "docset" | "crate" | "repo"
    pub kind: &'a str,
    pub source: &'a str,
}

pub fn insert_doc(conn: &Connection, d: &NewDoc<'_>) -> Result<i64> {
    let now = chrono_ish_now();
    conn.execute(
        "insert into docs(name, library, version, release, kind, source, ingested_at)
         values (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![d.name, d.library, d.version, d.release, d.kind, d.source, now],
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn insert_page(
    conn: &Connection,
    doc_id: i64,
    path: &str,
    title: Option<&str>,
    kind: Option<&str>,
) -> Result<i64> {
    conn.execute(
        "insert into pages(doc_id, path, title, kind) values (?1, ?2, ?3, ?4)",
        params![doc_id, path, title, kind],
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn insert_entry(
    conn: &Connection,
    doc_id: i64,
    page_id: Option<i64>,
    title: &str,
    kind: &str,
    path: Option<&str>,
    ord: i64,
    body: &str,
) -> Result<()> {
    conn.execute(
        "insert into entries(doc_id, page_id, title, kind, path, ord, body)
         values (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![doc_id, page_id, title, kind, path, ord, body],
    )?;
    Ok(())
}

// ---------------------------------------------------------------------------
// retrieval
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct Hit {
    pub id: i64,
    pub doc: String,
    pub library: String,
    /// upstream release of the corpus, when known (e.g. "20.10.16")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release: Option<String>,
    pub title: String,
    pub kind: String,
    pub path: Option<String>,
    pub score: f64,
    pub relevance: f64,
    /// characters of the full chunk (how much the agent would read on `get`)
    pub body_chars: usize,
    pub snippet: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// how current this corpus is, so a caller can decide whether to trust it
    pub freshness: Freshness,
    #[serde(skip)]
    pub exact: bool,
    /// share of the source corpus that has an LLM summary (0.0–1.0)
    #[serde(skip)]
    #[allow(dead_code)] // surfaced by audit paths still being wired
    pub coverage: f64,
}

#[derive(Debug, Clone)]
pub struct SearchOpts<'a> {
    pub doc: Option<&'a str>,
    pub library: Option<&'a str>,
    /// libraries the caller believes the question is about; a boost, not a filter
    pub prefer: Vec<String>,
    /// pin to one version of the library, e.g. "0.7.6"
    pub version: Option<String>,
    pub limit: usize,
    /// how many BM25 candidates to consider before re-scoring
    pub candidates: usize,
    pub all_versions: bool,
    /// None = include anchor-index symbol rows only for single-token queries
    pub symbols: Option<bool>,
    pub min_body: usize,
    /// allow several chunks of the same page in one result list
    pub all_pages: bool,
}

impl Default for SearchOpts<'_> {
    fn default() -> Self {
        SearchOpts {
            doc: None,
            library: None,
            prefer: Vec::new(),
            version: None,
            limit: 8,
            candidates: 40,
            all_versions: false,
            symbols: None,
            min_body: 80,
            all_pages: false,
        }
    }
}

pub fn search(conn: &Connection, query: &str, opts: &SearchOpts<'_>) -> Result<Vec<Hit>> {
    let mut hits = candidates(conn, query, opts)?;
    hits.truncate(opts.limit);
    Ok(hits)
}

/// BM25 candidates, re-scored by kind and title match, best first.
pub fn candidates(conn: &Connection, query: &str, opts: &SearchOpts<'_>) -> Result<Vec<Hit>> {
    let tokens = tokenize(query);
    if tokens.is_empty() {
        return Ok(vec![]);
    }
    let (content, _) = split_stopwords(&tokens);
    let include_symbols = opts.symbols.unwrap_or_else(|| looks_like_api(&content));
    // `-d python~3.13` names one corpus, so it must not be filtered out by
    // "only the current version". `-l django` names a *library*, which still wants
    // the current version (otherwise django~1.9 outranks django~6.1).
    let visible = if opts.all_versions || opts.doc.is_some() || opts.version.is_some() {
        None
    } else {
        Some(latest_doc_ids(conn)?)
    };

    // Strict AND first (precise), then OR as a supplement. AND alone drops items
    // that are exactly what was asked for but never spell out every query word:
    // `clap derive subcommand` excluded `derive::Subcommand` because its body does
    // not contain the literal string "clap".
    let want = opts.candidates.max(opts.limit);
    let and_hits = run_query(
        conn,
        &fts_query(&content, " AND "),
        opts.doc,
        opts.library,
        want,
        include_symbols,
        opts.min_body,
        visible.as_deref(),
        opts.version.as_deref(),
    )?;
    let mut best = and_hits;
    // Multi-word queries often AND down to nothing (`skip serializing empty` when the
    // page documents `skip_serializing_if` as one token). Supplement with OR hits and
    // let BM25 rank: pages matching more terms still come first.
    if best.len() < want.min(opts.limit.max(6)) {
        let or_hits = run_query(
            conn,
            &fts_query(&content, " OR "),
            opts.doc,
            opts.library,
            want,
            include_symbols,
            opts.min_body,
            visible.as_deref(),
            opts.version.as_deref(),
        )?;
        let mut seen: std::collections::HashSet<i64> = best.iter().map(|h| h.id).collect();
        for h in or_hits {
            if seen.insert(h.id) {
                best.push(h);
            }
        }
    }

    for h in &mut best {
        h.relevance = heuristic_relevance(h, &content);
        // The decider's first choice is usually right (94 % of the time in the
        // bench), so it gets a stronger boost than the alternates.
        if let Some(pos) = opts
            .prefer
            .iter()
            .position(|l| l.eq_ignore_ascii_case(&h.library))
        {
            h.relevance *= match pos {
                0 => 2.2,
                1 => 1.5,
                _ => 1.25,
            };
        }
    }
    best.sort_by(|a, b| {
        b.relevance
            .partial_cmp(&a.relevance)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    // One hit per page: a long page split into chunks otherwise fills the whole
    // result list with the same section.
    if !opts.all_pages {
        let mut seen: std::collections::HashSet<(String, String)> =
            std::collections::HashSet::default();
        best.retain(|h| {
            let key = (h.doc.clone(), h.path.clone().unwrap_or_default());
            seen.insert(key)
        });
    }
    Ok(best)
}

/// BM25 relevance with two cheap corrections that BM25 cannot express:
///   * document *kind* — a Guide/Reference beats an error FAQ or changelog,
///   * title coverage — all query tokens in the title is a strong signal.
fn heuristic_relevance(h: &Hit, tokens: &[String]) -> f64 {
    let base = -h.score;
    let kind = h.kind.to_lowercase();
    let kind_w = if kind.contains("index") {
        0.6
    } else if kind.contains("error")
        || kind.contains("faq")
        || kind.contains("release")
        || kind.contains("changelog")
        || kind.contains("appendix")
        || kind.contains("migration")
    {
        0.55
    } else if kind.contains("guide")
        || kind.contains("manual")
        || kind.contains("handbook")
        || kind.contains("topics")
        || kind.contains("reference")
        || kind.contains("tutorial")
        || kind.contains("learn")
    {
        1.35
    } else {
        1.0
    };
    let title = h.title.to_lowercase();
    let hits = tokens
        .iter()
        .filter(|t| title.contains(&t.to_lowercase()))
        .count();
    let coverage = if tokens.is_empty() {
        0.0
    } else {
        hits as f64 / tokens.len() as f64
    };
    let title_w = 1.0 + 0.8 * coverage;
    let symbol_w = if kind.starts_with("symbol") {
        0.75
    } else {
        1.0
    };
    // A verbatim identifier/flag in the body beats a page that merely repeats
    // the words often, which is how `max_connections` lost to `-N max-connections`.
    // A rustdoc item whose own name is the query token ("Subcommand") is almost
    // always the answer; BM25 alone put `help_expected` above it.
    let leaf = h
        .title
        .rsplit("::")
        .next()
        .unwrap_or(&h.title)
        .trim_end_matches("()")
        .to_lowercase();
    let name_w = if !leaf.is_empty()
        && tokens
            .iter()
            .any(|t| t.to_lowercase().trim_end_matches("()") == leaf)
    {
        2.5
    } else {
        1.0
    };
    let exact_w = if h.exact { 1.35 } else { 1.0 };
    // rustdoc items with one-line docs match their own name perfectly but answer
    // nothing ("fn help_expected(&self) -> bool"). Do not let them outrank prose.
    let stub_w = if kind.starts_with("item:") && h.body_chars < 180 {
        0.7
    } else {
        1.0
    };
    // `summary` is deliberately not a ranking signal: only a fraction of the corpus
    // is enriched, and letting those chunks win distorts the order (measured: judge
    // 32/39 -> 30/39). It is display metadata for the agent.
    base * kind_w * title_w * symbol_w * exact_w * stub_w * name_w
}

fn run_query(
    conn: &Connection,
    fts: &str,
    doc: Option<&str>,
    library: Option<&str>,
    limit: usize,
    include_symbols: bool,
    min_body: usize,
    visible: Option<&[i64]>,
    version: Option<&str>,
) -> Result<Vec<Hit>> {
    let mut sql = String::from(
        r"
        select e.id,
               d.name,
               coalesce(d.library, d.name),
               d.release,
               e.title,
               e.kind,
               e.path,
               bm25(entries_fts, 1.0, 5.0, 1.0, 1.0) as score,
               snippet(entries_fts, 0, '⟦', '⟧', ' … ', 24) as snip,
               e.summary,
               instr(e.body, ?6) > 0,
               length(e.body),
               coalesce(d.summary_coverage, 0.0),
               d.ingested_at
          from entries_fts
          join entries e on e.id = entries_fts.rowid
          join docs d on d.id = e.doc_id
         where entries_fts match ?1
           and (?2 is null or d.name = ?2)
           and (?5 is null or coalesce(d.library, d.name) = ?5)
           and (?7 is null or d.version = ?7)
           and length(e.body) >= ?4
        ",
    );
    if !include_symbols {
        sql.push_str(" and e.kind not like 'symbol:%'\n");
    }
    if let Some(ids) = visible {
        if ids.is_empty() {
            return Ok(vec![]);
        }
        let list = ids
            .iter()
            .map(std::string::ToString::to_string)
            .collect::<Vec<_>>()
            .join(",");
        writeln!(sql, " and e.doc_id in ({list})").ok();
    }
    sql.push_str(" order by score limit ?3");

    // longest token is the least ambiguous thing to look for verbatim
    let anchor = fts_anchor(fts);
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(
        params![
            fts,
            doc,
            limit as i64,
            min_body as i64,
            library,
            anchor,
            version
        ],
        |r| {
            Ok(Hit {
                id: r.get(0)?,
                doc: r.get(1)?,
                library: r.get(2)?,
                release: r.get(3)?,
                title: r.get(4)?,
                kind: r.get(5)?,
                path: r.get(6)?,
                score: r.get(7)?,
                relevance: 0.0,
                snippet: r.get(8)?,
                summary: r.get(9)?,
                exact: r.get::<_, i64>(10)? != 0,
                body_chars: r.get::<_, i64>(11)? as usize,
                coverage: r.get::<_, f64>(12)?,
                freshness: Freshness::from_ingested(
                    r.get::<_, Option<String>>(13)?,
                    r.get::<_, Option<String>>(3)?,
                ),
            })
        },
    )?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

/// Corpora visible by default: for each library, every corpus that shares its best
/// version key. The bare slug (current release) beats lower `~versions`, and a
/// library backed by several corpora at the same version (a crate facade plus the
/// sub-crates it re-exports) keeps all of them.
fn latest_doc_ids(conn: &Connection) -> Result<Vec<i64>> {
    let mut stmt =
        conn.prepare("select id, coalesce(library, name), coalesce(version,''), name from docs")?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
        ))
    })?;
    let mut best: HashMap<String, (Vec<u64>, Vec<i64>)> = HashMap::new();
    for row in rows {
        let (id, library, version, name) = row?;
        let key = if name.contains('~') {
            version_key(&version)
        } else {
            vec![u64::MAX]
        };
        match best.get_mut(&library) {
            Some((cur, ids)) if &key == cur => ids.push(id),
            Some((cur, ids)) if &key < cur => {}
            Some(entry) => {
                entry.0 = key;
                entry.1 = vec![id];
            }
            None => {
                best.insert(library, (key, vec![id]));
            }
        }
    }
    Ok(best.into_values().flat_map(|(_, ids)| ids).collect())
}

fn version_key(v: &str) -> Vec<u64> {
    let mut key: Vec<u64> = v
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse().ok())
        .collect();
    if key.is_empty() {
        key.push(0);
    }
    key
}

fn tokenize(query: &str) -> Vec<String> {
    query
        .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '-' || c == '.' || c == ':'))
        .filter(|t| !t.is_empty())
        .map(std::string::ToString::to_string)
        .collect()
}

const STOPWORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "but", "by", "can", "do", "does", "for", "from",
    "how", "i", "if", "in", "into", "is", "it", "its", "me", "my", "not", "of", "on", "or",
    "should", "that", "the", "then", "there", "these", "this", "to", "was", "what", "when",
    "where", "which", "why", "will", "with", "you", "your",
];

/// Returns (kept, dropped). Keeping every token when everything is a stopword
/// means `aemon search "why"` still does something sensible.
fn split_stopwords(tokens: &[String]) -> (Vec<String>, Vec<String>) {
    if tokens.len() == 1 {
        return (tokens.to_vec(), vec![]);
    }
    let (kept, dropped): (Vec<_>, Vec<_>) = tokens
        .iter()
        .cloned()
        .partition(|t| !STOPWORDS.contains(&t.to_lowercase().as_str()));
    if kept.is_empty() {
        (tokens.to_vec(), vec![])
    } else {
        (kept, dropped)
    }
}

/// Queries that name an API symbol, flag or config key should also search the
/// anchor index; prose questions should not (`errgroup wait` -> `Wait()` was noise).
fn looks_like_api(tokens: &[String]) -> bool {
    tokens.len() == 1
        || tokens.iter().any(|t| {
            t.contains('_')
                || t.contains('.')
                || t.contains(':')
                || t.chars().any(|c| c.is_ascii_uppercase())
        })
}

/// Longest quoted token inside an FTS query string, used for the exact-match test.
fn fts_anchor(fts: &str) -> String {
    fts.split('"')
        .filter(|s| !s.trim().is_empty() && !s.contains(' '))
        .max_by_key(|s| s.len())
        .unwrap_or("")
        .to_string()
}

/// Turn tokens into FTS5 syntax. `join` is " " (AND) or " OR ".
///
/// Each token is matched exactly *and* as a prefix. `tokenchars '_'` keeps
/// `skip_serializing_if` as a single token, so the plain query "skip serializing if"
/// could never reach the page that documents it; `skip*` does. The prefix form is
/// unquoted because FTS5 only accepts `tok*` that way.
fn fts_query(tokens: &[String], join: &str) -> String {
    tokens
        .iter()
        .map(|t| {
            let exact = t.replace('"', "");
            let prefix: String = t
                .chars()
                .filter(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            if prefix.len() >= 2 {
                format!("(\"{exact}\" OR {prefix}*)")
            } else {
                format!("\"{exact}\"")
            }
        })
        .collect::<Vec<_>>()
        .join(join)
}

// ---------------------------------------------------------------------------
// library resolution (the "resolve-library-id" step)
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct LibraryHit {
    pub library: String,
    pub corpora: usize,
    pub version: Option<String>,
    pub best_title: String,
    pub score: f64,
    pub doc: String,
}

/// Which library does this question belong to? Ranks libraries by the strength
/// of their best matching chunks.
pub fn resolve_library(conn: &Connection, query: &str, limit: usize) -> Result<Vec<LibraryHit>> {
    let opts = SearchOpts {
        candidates: 200,
        limit: 200,
        min_body: 120,
        ..Default::default()
    };
    let hits = candidates(conn, query, &opts)?;
    let mut by_lib: HashMap<String, LibraryHit> = HashMap::new();
    for h in hits {
        let e = by_lib.entry(h.library.clone()).or_insert(LibraryHit {
            library: h.library.clone(),
            corpora: 0,
            version: None,
            best_title: h.title.clone(),
            score: 0.0,
            doc: h.doc.clone(),
        });
        e.score += h.relevance;
        if h.relevance > 0.0 && e.best_title.is_empty() {
            e.best_title.clone_from(&h.title);
        }
    }
    // how many corpora each library has, for context
    let mut stmt = conn.prepare("select coalesce(library, name), count(*) from docs group by 1")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
    let counts: HashMap<String, usize> = rows
        .filter_map(std::result::Result::ok)
        .map(|(l, c)| (l, c as usize))
        .collect();
    let mut out: Vec<LibraryHit> = by_lib
        .into_values()
        .map(|mut h| {
            h.corpora = counts.get(&h.library).copied().unwrap_or(1);
            h
        })
        .collect();
    out.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    out.truncate(limit);
    Ok(out)
}

// ---------------------------------------------------------------------------
// model-backed rerank cache + enrichment bookkeeping
// ---------------------------------------------------------------------------

pub fn query_hash(query: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in query.to_lowercase().bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x1000_0000_01b3);
    }
    format!("{h:016x}")
}

/// Library names, most-ingested first, for the decider's shortlist.
pub fn library_names(conn: &Connection) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "select coalesce(library, name) lib, count(*) c from docs group by 1 order by c desc",
    )?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn load_decision(conn: &Connection, qhash: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "select plan from decision_cache where qhash = ?1",
            params![qhash],
            |r| r.get(0),
        )
        .optional()?)
}

pub fn save_decision(conn: &Connection, qhash: &str, plan: &str) -> Result<()> {
    conn.execute(
        "insert or replace into decision_cache(qhash, plan, at) values (?1, ?2, ?3)",
        params![qhash, plan, chrono_ish_now()],
    )?;
    Ok(())
}

pub fn record_prune(conn: &Connection, entry_id: i64, class: &str) -> Result<()> {
    conn.execute(
        "insert or replace into prune_state(entry_id, class, at) values (?1, ?2, ?3)",
        params![entry_id, class, chrono_ish_now()],
    )?;
    Ok(())
}

/// Chunks of one corpus that have not been classified yet.
pub fn entries_to_prune(
    conn: &Connection,
    doc: &str,
    limit: usize,
) -> Result<Vec<(i64, String, String)>> {
    let mut stmt = conn.prepare(
        r"
        select e.id, e.title, e.body
          from entries e
          join docs d on d.id = e.doc_id
          left join prune_state p on p.entry_id = e.id
         where d.name = ?1 and p.entry_id is null and e.kind not like 'symbol:%'
         order by length(e.body)
         limit ?2
        ",
    )?;
    let rows = stmt.query_map(params![doc, limit as i64], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn delete_entry(conn: &Connection, entry_id: i64) -> Result<()> {
    conn.execute("delete from entries where id = ?1", params![entry_id])?;
    Ok(())
}

pub fn load_variants(conn: &Connection, qhash: &str) -> Result<Option<Vec<String>>> {
    let row: Option<String> = conn
        .query_row(
            "select variants from expand_cache where qhash = ?1",
            params![qhash],
            |r| r.get(0),
        )
        .optional()?;
    Ok(row.map(|s| {
        s.split('\n')
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
            .collect()
    }))
}

pub fn save_variants(conn: &Connection, qhash: &str, variants: &[String]) -> Result<()> {
    conn.execute(
        "insert or replace into expand_cache(qhash, variants, at) values (?1, ?2, ?3)",
        params![qhash, variants.join("\n"), chrono_ish_now()],
    )?;
    Ok(())
}

pub fn load_ranks(conn: &Connection, qhash: &str, ids: &[i64]) -> Result<HashMap<i64, i64>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let list = ids
        .iter()
        .map(std::string::ToString::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!(
        "select entry_id, rank from rerank_cache where qhash = ?1 and entry_id in ({list})"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![qhash], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
    })?;
    let mut out = HashMap::new();
    for r in rows {
        let (id, rank) = r?;
        out.insert(id, rank);
    }
    Ok(out)
}

pub fn save_ranks(conn: &Connection, qhash: &str, ranked: &[(i64, i64)]) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    for (id, rank) in ranked {
        tx.execute(
            "insert or replace into rerank_cache(qhash, entry_id, rank) values (?1, ?2, ?3)",
            params![qhash, id, rank],
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// Entries that still need an LLM summary, in document order.
pub fn entries_to_enrich(
    conn: &Connection,
    doc: &str,
    limit: usize,
) -> Result<Vec<(i64, String, String, String)>> {
    let mut stmt = conn.prepare(
        r"
        select e.id, e.title, e.kind, e.body
          from entries e
          join docs d on d.id = e.doc_id
         where d.name = ?1
           and e.summary is null
           and e.kind not like 'symbol:%'
           and length(e.body) >= 200
         order by e.path, e.ord
         limit ?2
        ",
    )?;
    let rows = stmt.query_map(params![doc, limit as i64], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

#[allow(dead_code)] // single-entry variant kept beside the bulk enrich path
pub fn set_summary(conn: &Connection, entry_id: i64, summary: &str) -> Result<()> {
    conn.execute(
        "update entries set summary = ?2 where id = ?1",
        params![entry_id, summary],
    )?;
    Ok(())
}

/// Recompute and store how much of one corpus is summarised.
pub fn refresh_summary_coverage(conn: &Connection, doc: &str) -> Result<f64> {
    let (total, done) = enrich_progress(conn, doc)?;
    let cov = if total == 0 {
        0.0
    } else {
        done as f64 / total as f64
    };
    conn.execute(
        "update docs set summary_coverage = ?2 where name = ?1",
        params![doc, cov],
    )?;
    Ok(cov)
}

pub fn enrich_progress(conn: &Connection, doc: &str) -> Result<(i64, i64)> {
    let row = conn.query_row(
        r"
        select count(*), sum(case when e.summary is null then 0 else 1 end)
          from entries e join docs d on d.id = e.doc_id
         where d.name = ?1 and e.kind not like 'symbol:%' and length(e.body) >= 200
        ",
        params![doc],
        |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, Option<i64>>(1)?.unwrap_or(0),
            ))
        },
    )?;
    Ok(row)
}

/// Entry metadata plus its page, for expansion.
pub struct EntryRef {
    #[allow(dead_code)] // row identity travels with the payload
    pub id: i64,
    pub page_id: Option<i64>,
    #[allow(dead_code)]
    pub ord: i64,
    pub title: String,
    pub body: String,
    pub doc: String,
    pub kind: String,
    pub path: Option<String>,
}

pub fn entry_ref(conn: &Connection, entry_id: i64) -> Result<Option<EntryRef>> {
    let mut stmt = conn.prepare(
        r"
        select e.id, e.page_id, e.ord, e.title, e.body,
               coalesce(d.library, d.name), e.kind, e.path
          from entries e join docs d on d.id = e.doc_id
         where e.id = ?1
        ",
    )?;
    let mut rows = stmt.query(params![entry_id])?;
    match rows.next()? {
        Some(r) => Ok(Some(EntryRef {
            id: r.get(0)?,
            page_id: r.get(1)?,
            ord: r.get(2)?,
            title: r.get(3)?,
            body: r.get(4)?,
            doc: r.get(5)?,
            kind: r.get(6)?,
            path: r.get(7)?,
        })),
        None => Ok(None),
    }
}

/// Small-to-big retrieval: a chunk is a search unit, not a reading unit. Return the
/// hit together with the rest of its page around it, up to `budget` characters, so a
/// code example or a list that was split off is not lost.
pub fn expand_entry(conn: &Connection, entry_id: i64, budget: usize) -> Result<Option<String>> {
    let Some(hit) = entry_ref(conn, entry_id)? else {
        return Ok(None);
    };
    let Some(page_id) = hit.page_id else {
        return Ok(Some(hit.body));
    };
    let mut stmt =
        conn.prepare("select id, title, body from entries where page_id = ?1 order by ord, id")?;
    let rows = stmt.query_map(params![page_id], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    let chunks: Vec<(i64, String, String)> = rows.filter_map(std::result::Result::ok).collect();
    let Some(pos) = chunks.iter().position(|(id, _, _)| *id == entry_id) else {
        return Ok(Some(hit.body));
    };

    // start of the section containing the hit
    let mut start = pos;
    while start > 0 && chunks[start - 1].1 == chunks[pos].1 {
        start -= 1;
    }

    let mut out = String::new();
    let mut used = 0usize;
    let mut i = start;
    let mut last_title = chunks[start].1.clone();
    while i < chunks.len() {
        let len = chunks[i].2.chars().count();
        if !out.is_empty() && used + len > budget {
            break;
        }
        if !out.is_empty() {
            // when the budget carries us into the next section, label it so the
            // reader (model or human) knows where one item ends and the next begins
            if chunks[i].1 != last_title && !chunks[i].1.trim().is_empty() {
                write!(out, "\n\n### {}\n\n", chunks[i].1).ok();
                last_title.clone_from(&chunks[i].1);
            } else {
                out.push_str("\n\n");
            }
        }
        out.push_str(&chunks[i].2);
        used += len;
        i += 1;
    }
    // If the section was tiny and budget is left, pull the following sections in.
    while i < chunks.len() && used < budget / 2 {
        let len = chunks[i].2.chars().count();
        if used + len > budget {
            break;
        }
        write!(out, "\n\n### {}\n\n{}", chunks[i].1, chunks[i].2).ok();
        used += len;
        i += 1;
    }
    Ok(Some(out))
}

pub fn summary_by_id(conn: &Connection, entry_id: i64) -> Result<Option<String>> {
    let mut stmt = conn.prepare("select summary from entries where id = ?1")?;
    let mut rows = stmt.query(params![entry_id])?;
    match rows.next()? {
        Some(r) => Ok(r.get(0)?),
        None => Ok(None),
    }
}

pub fn body_by_id(conn: &Connection, entry_id: i64) -> Result<Option<String>> {
    let mut stmt = conn.prepare("select body from entries where id = ?1")?;
    let mut rows = stmt.query(params![entry_id])?;
    match rows.next()? {
        Some(row) => Ok(Some(row.get(0)?)),
        None => Ok(None),
    }
}

// ---------------------------------------------------------------------------
// listings / stats
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct DocRow {
    pub name: String,
    pub library: Option<String>,
    pub version: Option<String>,
    pub release: Option<String>,
    pub kind: Option<String>,
    pub source: Option<String>,
    pub ingested_at: String,
    pub pages: i64,
    pub entries: i64,
    pub summarized: i64,
}

pub fn list_docs(conn: &Connection) -> Result<Vec<DocRow>> {
    let sql = r"
        select d.name, d.library, d.version, d.release, d.kind, d.source, d.ingested_at,
               (select count(*) from pages p where p.doc_id = d.id),
               (select count(*) from entries e where e.doc_id = d.id),
               (select count(*) from entries e where e.doc_id = d.id and e.summary is not null)
          from docs d
         order by coalesce(d.library, d.name), d.version
    ";
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map([], |r| {
        Ok(DocRow {
            name: r.get(0)?,
            library: r.get(1)?,
            version: r.get(2)?,
            release: r.get(3)?,
            kind: r.get(4)?,
            source: r.get(5)?,
            ingested_at: r.get(6)?,
            pages: r.get(7)?,
            entries: r.get(8)?,
            summarized: r.get(9)?,
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn doc_id(conn: &Connection, name: &str) -> Result<i64> {
    Ok(
        conn.query_row("select id from docs where name = ?1", params![name], |r| {
            r.get(0)
        })?,
    )
}

pub fn doc_release(conn: &Connection, name: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "select release from docs where name = ?1",
            params![name],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten())
}

/// Year the corpus was built, from its RFC3339 ingest timestamp.
pub fn doc_year(conn: &Connection, name: &str) -> Result<Option<i32>> {
    let ts: Option<String> = conn
        .query_row(
            "select ingested_at from docs where name = ?1",
            params![name],
            |r| r.get(0),
        )
        .optional()?;
    Ok(ts.and_then(|t| t.get(..4).and_then(|y| y.parse().ok())))
}

/// How current a corpus is, as data rather than as a printed warning.
///
/// `ingested_at` records when *we* fetched the corpus, which is not the same as how
/// current the upstream release line is: a 2019 snapshot re-fetched today has a fresh
/// timestamp and a stale release. Both numbers are reported so the caller can decide;
/// `stale` is only about our own fetch age.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Freshness {
    /// upstream release line of the corpus, e.g. "18.6"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release: Option<String>,
    /// year we built this corpus
    #[serde(skip_serializing_if = "Option::is_none")]
    pub built_year: Option<i32>,
    /// years since we built it (0 when the timestamp is missing or unreadable)
    pub age_years: i32,
    /// true when our snapshot predates `current_year - STALE_AFTER_YEARS`
    pub stale: bool,
}

/// A corpus older than this in *our* snapshot is flagged stale. Deliberately blunt:
/// the point is to tell an agent "check upstream before asserting this", not to date
/// every library precisely.
pub const STALE_AFTER_YEARS: i32 = 2;

impl Freshness {
    /// Built per row from the corpus ingest stamp, so retrieval costs no extra query.
    fn from_ingested(ingested_at: Option<String>, release: Option<String>) -> Self {
        let built_year = ingested_at.and_then(|t| t.get(..4).and_then(|y| y.parse().ok()));
        Self::assemble(release, built_year, current_calendar_year())
    }

    fn assemble(release: Option<String>, built_year: Option<i32>, current: i32) -> Self {
        let age_years = built_year.map_or(0, |y| current.saturating_sub(y).max(0));
        Freshness {
            release,
            built_year,
            age_years,
            stale: age_years > STALE_AFTER_YEARS,
        }
    }
}

/// Calendar year from the Unix clock, no chrono dependency.
pub fn current_calendar_year() -> i32 {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    year_from_days(secs.div_euclid(86_400))
}

/// Calendar year using the same date arithmetic as the corpus ingest stamps.
pub fn year_from_days(days: i64) -> i32 {
    i32::try_from(civil_from_days(days).0).unwrap_or(1970)
}

pub fn freshness(conn: &Connection, name: &str, current_year: i32) -> Result<Freshness> {
    let release = doc_release(conn, name)?;
    let built_year = doc_year(conn, name)?;
    Ok(Freshness::assemble(release, built_year, current_year))
}

/// Staleness of a library by name, for tools that answer "is X current?" without
/// running a search first.
pub fn freshness_for_library(conn: &Connection, library: &str) -> Result<Option<Freshness>> {
    let row: Option<(Option<String>, Option<String>)> = conn
        .query_row(
            "select release, ingested_at from docs where coalesce(library, name) = ?1
              order by ingested_at desc limit 1",
            params![library],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(row.map(|(release, ingested)| Freshness::from_ingested(ingested, release)))
}

/// Does a corpus with this exact name exist?
pub fn doc_exists(conn: &Connection, name: &str) -> Result<bool> {
    Ok(conn
        .query_row("select 1 from docs where name = ?1", params![name], |_| {
            Ok(())
        })
        .optional()?
        .is_some())
}

/// Corpus names similar to `target`, for "did you mean" on a typo.
pub fn similar_docs(conn: &Connection, target: &str, limit: usize) -> Result<Vec<String>> {
    let like = format!("%{}%", target.replace('%', "").to_lowercase());
    let mut stmt =
        conn.prepare("select name from docs where lower(name) like ?1 order by name limit ?2")?;
    let rows = stmt.query_map(params![like, limit as i64], |r| r.get::<_, String>(0))?;
    Ok(rows.filter_map(std::result::Result::ok).collect())
}

#[allow(dead_code)] // used by the MCP layer
pub fn doc_version(conn: &Connection, name: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "select version from docs where name = ?1",
            params![name],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten())
}

#[derive(Debug, Serialize)]
pub struct Audit {
    pub corpora: i64,
    pub libraries: i64,
    pub pages: i64,
    pub entries: i64,
    pub chunks: i64,
    pub symbols: i64,
    pub summarized: i64,
    pub chars_total: i64,
    pub chars_p50: i64,
    pub chars_p95: i64,
    pub with_code: i64,
    pub tiny: i64,
    pub duplicates: i64,
}

/// Corpus shape, measured for LLM consumption rather than for humans.
pub fn audit(conn: &Connection) -> Result<Audit> {
    let q = |sql: &str| -> Result<i64> { Ok(conn.query_row(sql, [], |r| r.get(0))?) };
    let chunks = q("select count(*) from entries where kind not like 'symbol:%'")?;
    let len_at = |pct: f64| -> Result<i64> {
        let mut stmt = conn.prepare(
            "select length(body) from entries where kind not like 'symbol:%' order by length(body) limit 1 offset (select cast(count(*)*?1 as integer) from entries where kind not like 'symbol:%')",
        )?;
        Ok(stmt.query_row(params![pct], |r| r.get(0)).unwrap_or(0))
    };
    Ok(Audit {
        corpora: q("select count(*) from docs")?,
        libraries: q("select count(distinct coalesce(library, name)) from docs")?,
        pages: q("select count(*) from pages")?,
        entries: q("select count(*) from entries")?,
        chunks,
        symbols: q("select count(*) from entries where kind like 'symbol:%'")?,
        summarized: q("select count(*) from entries where summary is not null")?,
        chars_total: q("select coalesce(sum(length(body)),0) from entries where kind not like 'symbol:%'")?,
        chars_p50: len_at(0.50)?,
        chars_p95: len_at(0.95)?,
        with_code: q(
            "select count(*) from entries where kind not like 'symbol:%' and (body like '%```%' or body like '%    %' or body like '%()%' or body like '%{%')",
        )?,
        tiny: q("select count(*) from entries where kind not like 'symbol:%' and length(body) < 80")?,
        duplicates: q(
            "select count(*) from (select body from entries where kind not like 'symbol:%' group by body having count(*) > 1)",
        )?,
    })
}

/// No chrono dependency; RFC3339-ish UTC timestamp from the system clock.
fn chrono_ish_now() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (y, m, d) = civil_from_days(days);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        y,
        m,
        d,
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_year_matches_known_dates() {
        // The retrieval path derives staleness from a day count, so an off-by-one here
        // silently mislabels every corpus. Pinned against hand-computed epoch days.
        let cases = [
            (0_i64, 1970),   // 1970-01-01
            (18_262, 2020),  // 2020-01-01
            (20_770, 2026),  // 2026-11-13
            (47_540, 2100),  // 2100-02-28: century year, not a leap year
            (47_541, 2100),  // 2100-03-01: the day after, across the rule
            (-365, 1969),    // before the epoch still resolves
            (-67_060, 1786), // long-negative era branch
        ];
        for (days, want) in cases {
            assert_eq!(year_from_days(days), want, "epoch day {days}");
        }
    }

    #[test]
    fn year_and_civil_agree_on_the_same_day_count() {
        // store::civil_from_days already decodes a full date; year_from_days must agree
        // with it, or search and the audit paths disagree about how old a corpus is.
        for days in [0_i64, 18_262, 19_812, 20_454, 20_770, 47_847] {
            let (y, _, _) = civil_from_days(days);
            assert_eq!(i64::from(year_from_days(days)), y, "epoch day {days}");
        }
    }

    #[test]
    fn stale_only_after_the_grace_window() {
        let now = 2026;
        let f = |built: i32| Freshness::assemble(None, Some(built), now);
        assert!(!f(now).stale, "built this year is current");
        assert!(
            !f(now - STALE_AFTER_YEARS).stale,
            "exactly at the window is still current"
        );
        assert!(
            f(now - STALE_AFTER_YEARS - 1).stale,
            "past the window is stale"
        );
        assert_eq!(f(now - 5).age_years, 5);
    }

    #[test]
    fn missing_timestamp_is_not_stale() {
        // A corpus with no readable ingest stamp must not be flagged: flagging it would
        // make every hand-ingested corpus look untrustworthy.
        let f = Freshness::assemble(Some("1.2.3".into()), None, 2026);
        assert!(!f.stale);
        assert_eq!(f.age_years, 0);
        assert_eq!(f.release.as_deref(), Some("1.2.3"));
    }
}

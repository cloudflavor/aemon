#![deny(clippy::all)]
#![warn(clippy::pedantic)]
// Pedantic lints that do not fit this CLI's shape; each is a judgement call,
// documented here rather than sprinkled through the code.
#![allow(
    clippy::cast_precision_loss,      // display/statistics math: f64 is the point
    clippy::cast_possible_wrap,       // SQLite integers are i64 by contract
    clippy::cast_possible_truncation, // rowids and counts fit u32 in practice
    clippy::cast_sign_loss,           // lengths validated before casting
    clippy::too_many_lines,           // CLI subcommand bodies are long by nature
    clippy::too_many_arguments,       // several store writers take many columns
    clippy::module_name_repetitions,
    clippy::doc_markdown,             // crate names in prose need backticks
    clippy::items_after_statements,   // local helpers after use read better here
)]
//! aemon — extract developer documentation into a local `SQLite` database and
//! serve it back with cheap ranked retrieval, optionally model-reranked.
//!
//!   aemon devdocs add --all                     # 842 versioned corpora
//!   aemon resolve "connection pool exhausted"   # which library is this about?
//!   aemon search "`select_related`" -l django     # BM25 + kind/title re-score
//!   aemon search "why is my build slow" --rerank # listwise rerank (local/cloud model)
//!   aemon enrich -d django~6.1 --limit 200      # LLM summaries, indexed in FTS
//!   aemon audit                                 # is the corpus good for an LLM?

mod apple;
mod auth;
mod crate_docs;
mod crawl;
mod decide;
mod devdocs;
mod ingest;
mod migrations;
mod model;
mod remote;
mod repo;
mod serve;
mod sources;
mod store;
mod text;
mod web;

use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(
    name = "aemon",
    version,
    about = "Local documentation corpus with SQLite/FTS5 retrieval"
)]
struct Cli {
    /// Database path (default: ~/.local/share/aemon/aemon.db)
    #[arg(long, global = true)]
    db: Option<PathBuf>,

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// `DevDocs` packages (842 versioned docsets, <https://devdocs.io>)
    Devdocs {
        #[command(subcommand)]
        cmd: DevdocsCmd,
    },
    /// A Dash/Zeal docset (feed tarball or local .docset directory)
    Add {
        /// Docset name, e.g. rust, bash, "python 3", postgresql
        name: String,
        /// Use an already-unpacked .docset directory
        #[arg(long, conflicts_with_all = ["tgz", "feed"])]
        docset: Option<PathBuf>,
        /// Use a local .tgz docset archive
        #[arg(long, conflicts_with = "feed")]
        tgz: Option<PathBuf>,
        /// Exact kapeli feed name (<https://kapeli.com/feeds>/<feed>.tgz)
        #[arg(long)]
        feed: Option<String>,
        /// Re-download / re-extract
        #[arg(long)]
        refresh: bool,
        /// Skip searchIndex symbol rows
        #[arg(long)]
        no_symbols: bool,
        /// Target chunk size in characters
        #[arg(long, default_value_t = 1400)]
        chunk: usize,
    },
    /// A Rust crate from docs.rs (rustdoc JSON, exact version)
    Crate {
        /// Crate name, optionally with version: serde@0.9, axum, ratatui@0.29.0
        spec: String,
        /// Skip items whose docs are shorter than this (signatures are kept regardless)
        #[arg(long, default_value_t = 40)]
        min_docs: usize,
    },
    /// Documentation from a git repository (markdown and HTML)
    Repo {
        /// owner/repo
        repo: String,
        /// Only this subdirectory of the repo
        #[arg(long)]
        path: Option<String>,
        /// Corpus name (default: owner-repo)
        #[arg(long)]
        name: Option<String>,
        /// Git tag or branch to read (source at a specific version)
        #[arg(long = "ref", value_name = "GIT_REF")]
        git_ref: Option<String>,
        #[arg(long)]
        refresh: bool,
        #[arg(long, default_value_t = 1400)]
        chunk: usize,
    },
    /// List configured models and the roles that use them
    Models {
        #[arg(long)]
        json: bool,
    },
    /// Report what this installation can do: database, corpora, model provider, remote
    Doctor,
    /// Serve the database over a small JSON endpoint for remote clients
    Serve {
        #[arg(long, default_value_t = "127.0.0.1:8099".to_string())]
        bind: String,
        /// Requests handled at once (0 = one per CPU)
        #[arg(long, default_value_t = 4)]
        jobs: usize,
        /// Print the read-only allow-list and exit; do not bind a port
        #[arg(long)]
        json: bool,
    },
    /// How this corpus is rebuilt from source (what we publish instead of the text)
    Sources {
        /// txt (default), json or sh
        #[arg(long, default_value_t = "txt".to_string())]
        format: String,
        /// Only sources that may be redistributed with a notice
        #[arg(long)]
        redistributable_only: bool,
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Scheduled crawling of documentation sites (no model involved)
    Crawl {
        #[command(subcommand)]
        cmd: CrawlCmd,
    },
    /// Apple Developer documentation, walked from a framework root
    Apple {
        /// Framework, e.g. swiftui, uikit, foundation
        framework: String,
        /// Page budget (`SwiftUI` alone has several thousand)
        #[arg(long, default_value_t = 600)]
        pages: usize,
        #[arg(long, default_value_t = 8)]
        jobs: usize,
    },
    /// Documentation published as llms.txt / llms-full.txt
    Llms {
        /// URL of llms.txt (the -full variant is used automatically when present)
        url: String,
        /// Corpus name (default: derived from the host)
        #[arg(long)]
        name: Option<String>,
        #[arg(long, default_value_t = 1400)]
        chunk: usize,
    },
    /// A package README from npm (unpkg) or `PyPI`
    Pkg {
        /// Package name, e.g. prisma, mongodb, pydantic
        name: String,
        /// npm (default) or pypi
        #[arg(long, default_value_t = "npm".to_string())]
        lang: String,
        #[arg(long, default_value_t = 1400)]
        chunk: usize,
    },
    /// Which library does this question belong to?
    Resolve {
        /// Free-text question
        query: String,
        #[arg(short = 'n', long, default_value_t = 8)]
        limit: usize,
        /// Ask the decision model instead of ranking libraries by BM25 hits
        #[arg(long)]
        auto: bool,
        #[arg(long, default_value_t = "auto".to_string())]
        provider: String,
        #[arg(long)]
        json: bool,
    },
    /// Full-text search
    Search {
        /// Query text
        query: String,
        /// Restrict to one corpus, e.g. rust, angular~21, bash
        #[arg(short, long)]
        doc: Option<String>,
        /// Restrict to a library (all versions of it)
        #[arg(short, long)]
        library: Option<String>,
        /// Search every ingested version instead of only the current one
        #[arg(long)]
        all_versions: bool,
        /// Pin to one version of the library, e.g. --version 0.7.6
        #[arg(long, value_name = "VERSION")]
        version: Option<String>,
        /// Include anchor-index symbol rows (default: only for single-word queries)
        #[arg(long)]
        symbols: bool,
        #[arg(short = 'n', long, default_value_t = 8)]
        limit: usize,
        /// BM25 candidates considered before re-scoring / reranking
        #[arg(long, default_value_t = 40)]
        candidates: usize,
        /// Rerank the candidates with a model (auto|ollama[:model]|llama|strata|openai:<url>)
        #[arg(long, num_args = 0..=1, default_missing_value = "auto")]
        rerank: Option<String>,
        /// Let a decision model choose library, index, expansion and rerank
        #[arg(long)]
        auto: bool,
        /// Model spec for the routing step, overriding the `decider` role. Lets a
        /// caller (or a test) pin the decider without editing model.toml.
        #[arg(long, value_name = "SPEC")]
        decider: Option<String>,
        /// JSON output
        #[arg(long)]
        json: bool,
        /// Markdown output (chunk bodies, no snippets)
        #[arg(long)]
        md: bool,
        /// Max characters of body per hit for --md
        #[arg(long, default_value_t = 2000)]
        budget: usize,
        /// Print only the matched chunk, not the surrounding section
        #[arg(long)]
        no_expand: bool,
        /// Ignore the rerank cache
        #[arg(long)]
        no_cache: bool,
    },
    /// Generate LLM summaries for one corpus (indexed into FTS)
    Enrich {
        /// Corpus name, e.g. django~6.1
        #[arg(short, long)]
        doc: Option<String>,
        /// Every current-version corpus
        #[arg(long)]
        all: bool,
        /// Max entries to enrich in this run
        #[arg(long, default_value_t = 200)]
        limit: usize,
        /// Provider spec (auto|ollama[:model]|llama|strata|openai:<url>)
        #[arg(long, default_value_t = "auto".to_string())]
        provider: String,
        /// Parallel model calls
        #[arg(long, default_value_t = 4)]
        jobs: usize,
        /// Show what would be enriched, change nothing
        #[arg(long)]
        dry_run: bool,
        /// Allow a metered/cloud provider: enrich makes one call per chunk
        #[arg(long)]
        allow_cloud: bool,
    },
    /// Compact list of candidate hits (id, library, title, size) for the agent to pick from
    Outline {
        query: String,
        #[arg(short, long)]
        doc: Option<String>,
        #[arg(short, long)]
        library: Option<String>,
        #[arg(short = 'n', long, default_value_t = 8)]
        limit: usize,
        /// Pin to one version of the library, e.g. --version 0.7.6
        #[arg(long, value_name = "VERSION")]
        version: Option<String>,
        /// Use the decision model to route the query
        #[arg(long)]
        auto: bool,
        #[arg(long, default_value_t = "auto".to_string())]
        provider: String,
        /// Override the routing model without changing the configured role
        #[arg(long, value_name = "SPEC")]
        decider: Option<String>,
        /// Ignore cached model decisions and query variants
        #[arg(long)]
        no_cache: bool,
        #[arg(long)]
        json: bool,
    },
    /// Print one entry (expanded to its section) by id
    Get {
        id: i64,
        /// Character budget for the expanded section
        #[arg(long, default_value_t = 2000)]
        budget: usize,
        /// Print only the matched chunk, not the surrounding section
        #[arg(long)]
        no_expand: bool,
        /// Machine-readable output: body plus corpus freshness as fields
        #[arg(long)]
        json: bool,
    },
    /// How current is a library? Staleness of the corpus behind it
    Fresh {
        /// Library or corpus name, e.g. axum or postgresql~16
        target: String,
        #[arg(long)]
        json: bool,
        /// Exit 5 when the snapshot is stale (a scriptable freshness gate)
        #[arg(long)]
        check: bool,
    },
    /// Classify chunks and delete navigation / boilerplate
    Prune {
        /// Corpus to classify, e.g. django~6.1
        #[arg(short, long)]
        doc: String,
        /// Max chunks to classify in this run
        #[arg(long, default_value_t = 200)]
        limit: usize,
        #[arg(long, default_value_t = "auto".to_string())]
        provider: String,
        #[arg(long, default_value_t = 4)]
        jobs: usize,
        /// Report labels without deleting
        #[arg(long)]
        dry_run: bool,
    },
    /// Measure the corpus for LLM consumption
    Audit {
        #[arg(long)]
        json: bool,
    },
    /// Drop junk chunks / duplicate bodies and rebuild the FTS index
    Compact {
        /// Chunks shorter than this are removed
        #[arg(long, default_value_t = 80)]
        min_chunk: usize,
        /// Also remove entries whose body was already seen (keeps the lowest id)
        #[arg(long)]
        dedupe: bool,
        /// VACUUM afterwards (reclaims file size, needs ~2x free space)
        #[arg(long)]
        vacuum: bool,
    },
    /// List ingested corpora
    Ls {
        #[arg(long)]
        json: bool,
    },
    /// Remove a corpus from the database
    Rm { name: String },
    /// Database location and totals
    Stats {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
enum CrawlCmd {
    /// Register a documentation site
    Add {
        /// Corpus name, e.g. hono
        name: String,
        /// Base URL, e.g. <https://hono.dev>
        base_url: String,
        /// Explicit sitemap (default: <base>/sitemap.xml)
        #[arg(long)]
        sitemap: Option<String>,
        /// Only crawl paths with this prefix, e.g. /docs
        #[arg(long, default_value_t = String::new())]
        include: String,
        /// Skip paths with this prefix
        #[arg(long)]
        exclude: Option<String>,
        #[arg(long, default_value_t = 400)]
        max_pages: usize,
        #[arg(long, default_value_t = 250)]
        delay_ms: u64,
    },
    /// Drop a source (keeps already-ingested pages)
    Rm { name: String },
    /// Source list with the last run
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Crawl due sources
    Run {
        #[arg(long)]
        source: Option<String>,
        #[arg(long)]
        max_pages: Option<usize>,
        /// Only sources whose last run is older than this many hours
        #[arg(long)]
        due_hours: Option<u64>,
        /// How many sources to process (0 = every due source)
        #[arg(long, default_value_t = 3)]
        limit_sources: usize,
        /// Process every due source, ignoring --limit-sources
        #[arg(long)]
        all_due: bool,
    },
}

#[derive(Subcommand, Debug)]
enum DevdocsCmd {
    /// Show the catalog (what `add --all` would fetch)
    List {
        #[arg(long)]
        filter: Option<String>,
        #[arg(long)]
        latest_only: bool,
        #[arg(long)]
        ingested: bool,
    },
    /// Download and index docsets
    Add {
        slugs: Vec<String>,
        #[arg(long, conflicts_with = "slugs")]
        all: bool,
        #[arg(long)]
        filter: Option<String>,
        #[arg(long)]
        latest_only: bool,
        #[arg(long)]
        refresh: bool,
        #[arg(long)]
        no_symbols: bool,
        #[arg(long, default_value_t = 1400)]
        chunk: usize,
        #[arg(long, default_value_t = 8)]
        jobs: usize,
        #[arg(long)]
        skip_existing: bool,
    },
}

fn read_default_remote() -> Option<String> {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    let path = PathBuf::from(home).join(".config/aemon/remote");
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn main() -> Result<()> {
    // Remote mode: forward the command line to the machine that owns the database.
    // `--remote ssh://docs-host` or AEMON_REMOTE, so the Mac only ever runs the client.
    let mut argv: Vec<String> = std::env::args().skip(1).collect();
    let mut remote_spec = std::env::var("AEMON_REMOTE")
        .ok()
        .filter(|s| remote::looks_remote(s));
    let mut i = 0;
    while i < argv.len() {
        if argv[i] == "--remote" && i + 1 < argv.len() {
            remote_spec = Some(argv[i + 1].clone());
            argv.drain(i..=i + 1);
        } else if let Some(v) = argv[i].strip_prefix("--remote=") {
            remote_spec = Some(v.to_string());
            argv.remove(i);
        } else {
            i += 1;
        }
    }
    // Last fallback: ~/.config/aemon/remote holds the default spec (e.g. http://host:8099)
    // so a client on another machine works with no env vars or shell rc edits.
    let remote_spec = remote_spec
        .or_else(read_default_remote)
        .filter(|s| remote::looks_remote(s));
    if let Some(spec) = remote_spec {
        if argv.first().map(String::as_str) != Some("serve") {
            std::process::exit(remote::run(&spec, &argv)?);
        }
    }
    let cli = Cli::parse_from(std::iter::once("aemon".to_string()).chain(argv));
    let db_path = cli.db.clone().unwrap_or_else(store::default_db_path);
    let mut conn = store::open(&db_path)?;

    match cli.cmd {
        Cmd::Devdocs { cmd } => devdocs_cmd(&mut conn, cmd)?,
        Cmd::Add {
            name,
            docset,
            tgz,
            feed,
            refresh,
            no_symbols,
            chunk,
        } => {
            let opts = ingest::Options {
                name: name.clone(),
                docset,
                tgz,
                feed,
                refresh,
                symbols: !no_symbols,
                chunk,
            };
            let stats = ingest::run(&mut conn, &opts)?;
            println!(
                "{name}: {} pages, {} chunks, {} symbols",
                stats.pages,
                stats.entries.saturating_sub(stats.symbols),
                stats.symbols
            );
        }
        Cmd::Crate { spec, min_docs } => {
            let (stats, followed) = crate_docs::ingest_following(&mut conn, &spec, min_docs, 1)?;
            if !followed.is_empty() {
                eprintln!("followed re-exports: {}", followed.join(", "));
            }
            println!(
                "{spec}: {} modules, {} documented items{}",
                stats.pages,
                stats.entries,
                if stats.skipped > 0 {
                    format!(", {} skipped", stats.skipped)
                } else {
                    String::new()
                }
            );
        }
        Cmd::Models { json } => {
            let rows = model::listing();
            if json {
                // Envelope only: `models` reports which provider is configured and
                // whether a key is *set* — never the key itself.
                emit_envelope("models", &db_path, &serde_json::json!({"models": rows}));
            } else if rows.is_empty() {
                println!("no [models.*] configured in {}", model::describe_config());
            } else {
                println!(
                    "{:<12} {:<8} {:<26} {:<30} {:<9} {:<9} ROLES",
                    "NAME", "PROVIDER", "MODEL", "BASE", "KEY", "REACHABLE"
                );
                for r in rows {
                    println!(
                        "{:<12} {:<8} {:<26} {:<30} {:<9} {:<9} {}",
                        r["name"].as_str().unwrap_or("-"),
                        r["provider"].as_str().unwrap_or("-"),
                        r["model"].as_str().unwrap_or("-"),
                        r["base_url"].as_str().unwrap_or("-"),
                        r["key"].as_str().unwrap_or("-"),
                        if r["reachable"].as_bool().unwrap_or(false) {
                            "yes"
                        } else {
                            "no"
                        },
                        r["roles"]
                            .as_array()
                            .map(|a| a
                                .iter()
                                .filter_map(|x| x.as_str())
                                .collect::<Vec<_>>()
                                .join(","))
                            .unwrap_or_default()
                    );
                }
            }
        }
        Cmd::Doctor => {
            println!("db            {}", db_path.display());
            println!(
                "db size       {}",
                std::fs::metadata(&db_path).map_or_else(
                    |_| "missing".into(),
                    |m| format!("{:.1} GB", m.len() as f64 / 1e9)
                )
            );
            println!("corpora       {}", store::list_docs(&conn)?.len());
            println!("model config  {}", model::describe_config());
            match model::Provider::resolve("auto") {
                Ok(p) => println!(
                    "provider      {p} (base {}, key {})",
                    p.base,
                    if p.key.is_some() { "set" } else { "none" }
                ),
                Err(e) => println!("provider      unavailable: {e}"),
            }
            let stack = load_stack();
            println!(
                "stack         {}",
                if stack.is_empty() {
                    "-".into()
                } else {
                    stack.join(",")
                }
            );
            println!(
                "remote        {}",
                std::env::var("AEMON_REMOTE").unwrap_or_else(|_| "(in-process)".into())
            );
        }
        Cmd::Serve { bind, jobs, json } => {
            if json {
                emit_envelope(
                    "serve",
                    &db_path,
                    &serde_json::json!({
                        "bind": bind,
                        "jobs": jobs,
                        "read_only_commands": serve::READ_ONLY_COMMANDS,
                        "authentication": { "required": true, "scheme": "bearer" },
                    }),
                );
            } else {
                serve::serve(&bind, Some(&db_path), jobs)?;
            }
        }

        Cmd::Sources {
            format,
            redistributable_only,
            out,
        } => {
            let mut recipes = sources::collect(&conn)?;
            if redistributable_only {
                recipes.retain(|r| {
                    let l = r.license.as_deref().unwrap_or("");
                    matches!(
                        l.to_ascii_lowercase().as_str(),
                        "mit"
                            | "bsd"
                            | "apache-2.0"
                            | "cc-by"
                            | "cc-by-4.0"
                            | "cc-by-sa"
                            | "cc-by-sa-4.0"
                            | "isc"
                            | "vim"
                            | "unlicense"
                    )
                });
            }
            if format == "json" && out.is_none() {
                // Same envelope as every other --json verb, so a caller has one contract.
                emit_envelope(
                    "sources",
                    &db_path,
                    &serde_json::json!({"recipes": serde_json::from_str::<serde_json::Value>(&sources::to_json(&recipes))?}),
                );
                return Ok(());
            }
            let text = match format.as_str() {
                "json" => sources::to_json(&recipes),
                "sh" => sources::to_shell(&recipes),
                _ => sources::to_text(&recipes),
            };
            match out {
                Some(path) => {
                    std::fs::write(&path, &text)?;
                    eprintln!("{} sources written to {}", recipes.len(), path.display());
                }
                None => print!("{text}"),
            }
        }
        Cmd::Crawl { cmd } => match cmd {
            CrawlCmd::Add {
                name,
                base_url,
                sitemap,
                include,
                exclude,
                max_pages,
                delay_ms,
            } => {
                crawl::add(
                    &conn,
                    &name,
                    &base_url,
                    sitemap.as_deref(),
                    &include,
                    exclude.as_deref(),
                    max_pages,
                    delay_ms,
                )?;
                println!("registered {name} -> {base_url}");
            }
            CrawlCmd::Rm { name } => {
                crawl::remove(&conn, &name)?;
                println!("removed {name}");
            }
            CrawlCmd::Status { json } => {
                let rows = crawl::status(&conn)?;
                if json {
                    // last_status is deliberately included: it is where a failing source
                    // reports its error, and the due-window deadlock was invisible for two
                    // days precisely because a no-op pass looked identical to a healthy one.
                    let items: Vec<serde_json::Value> = rows
                        .iter()
                        .map(|(name, base, last, seen, fetched, changed)| {
                            serde_json::json!({
                                "source": name,
                                "base_url": base,
                                "last_run": last,
                                "last_status": crawl::last_status(&conn, name).ok().flatten(),
                                "age_hours": last.as_deref().and_then(crawl::age_hours_from_stamp),
                                "discovered": seen,
                                "fetched": fetched,
                                "changed": changed,
                            })
                        })
                        .collect();
                    emit_envelope(
                        "crawl status",
                        &db_path,
                        &serde_json::json!({"sources": items}),
                    );
                    return Ok(());
                }
                if rows.is_empty() {
                    println!("no crawl sources");
                }
                println!(
                    "{:<18} {:<34} {:<20} {:>10} {:>8} {:>8}",
                    "SOURCE", "BASE URL", "LAST RUN", "DISCOVERED", "FETCHED", "CHANGED"
                );
                for (name, base, last, seen, new, changed) in rows {
                    println!(
                        "{:<18} {:<34} {:<20} {:>10} {:>8} {:>8}",
                        name,
                        base,
                        last.as_deref().unwrap_or("-"),
                        seen,
                        new,
                        changed
                    );
                }
            }
            CrawlCmd::Run {
                source,
                max_pages,
                due_hours,
                limit_sources,
                all_due,
            } => {
                let stats = crawl::run(
                    &mut conn,
                    &crawl::RunOpts {
                        source,
                        max_pages,
                        due_hours,
                        limit_sources: if all_due { 0 } else { limit_sources },
                    },
                )?;
                println!(
                    "{} sources, {} urls discovered, {} fetched, {} changed, {} errors",
                    stats.sources, stats.discovered, stats.fetched, stats.changed, stats.errors
                );
            }
        },
        Cmd::Apple {
            framework,
            pages,
            jobs,
        } => {
            let stats = apple::ingest(&mut conn, &framework, pages, jobs)?;
            println!(
                "{framework}: {} pages, {} chunks{}",
                stats.pages,
                stats.entries,
                if stats.skipped > 0 {
                    format!(", {} skipped", stats.skipped)
                } else {
                    String::new()
                }
            );
        }
        Cmd::Llms { url, name, chunk } => {
            let stats = web::ingest_llms(&mut conn, &url, name, chunk)?;
            println!("{url}: {} chunks", stats.entries);
        }
        Cmd::Pkg { name, lang, chunk } => {
            let stats = web::ingest_pkg(&mut conn, &name, &lang, chunk)?;
            println!("{name}: {} chunks", stats.entries);
        }
        Cmd::Repo {
            repo,
            path,
            name,
            refresh,
            chunk,
            git_ref,
        } => {
            let stats = repo::ingest(
                &mut conn,
                &repo::Options {
                    repo,
                    path,
                    name,
                    refresh,
                    chunk,
                    git_ref,
                },
            )?;
            println!(
                "{}: {} files, {} chunks{}",
                stats.pages,
                stats.pages,
                stats.entries,
                if stats.skipped > 0 {
                    format!(", {} skipped", stats.skipped)
                } else {
                    String::new()
                }
            );
        }
        Cmd::Resolve {
            query,
            limit,
            auto,
            provider,
            json,
        } => {
            if auto {
                let p = model::Provider::resolve(&provider)?;
                let catalog = store::library_names(&conn)?;
                let stack = load_stack();
                let plan = decide::plan(&p, &query, &catalog, &stack)?;
                if json {
                    emit_envelope(
                        "resolve",
                        &db_path,
                        &serde_json::json!({"query": query, "plan": plan}),
                    );
                    return Ok(());
                }
                if plan.libraries.is_empty() {
                    println!("the model sees no likely library in the catalog");
                }
                for (i, lib) in plan.libraries.iter().enumerate() {
                    println!("{:>2}. {:<24} ({})", i + 1, lib, plan.intent);
                }
                eprintln!("{}", plan.why);
                return Ok(());
            }
            let hits = store::resolve_library(&conn, &query, limit)?;
            if json {
                emit_envelope(
                    "resolve",
                    &db_path,
                    &serde_json::json!({"query": query, "libraries": hits}),
                );
                return Ok(());
            }
            if hits.is_empty() {
                println!("no library matched {query:?}");
                return Ok(());
            }
            for (i, h) in hits.iter().enumerate() {
                println!(
                    "{:>2}. {:<22} {:<28} score {:.2}  ({} corpora)",
                    i + 1,
                    h.library,
                    text::one_line(&h.best_title),
                    h.score,
                    h.corpora
                );
            }
        }
        Cmd::Search {
            query,
            doc,
            library,
            all_versions,
            version,
            symbols,
            limit,
            candidates,
            rerank,
            auto,
            decider,
            json,
            md,
            budget,
            no_expand,
            no_cache,
        } => {
            // `-l django~6.1` is really a corpus name; normalise either way.
            let (doc, library) = normalise_doc_library(doc, library);
            let hits = run_search(
                &conn,
                &SearchArgs {
                    version,
                    query: query.clone(),
                    doc,
                    library,
                    all_versions,
                    symbols,
                    limit,
                    candidates,
                    rerank,
                    auto,
                    decider,
                    no_cache,
                    emit_gap: true,
                },
            )?;
            if json {
                // The envelope carries gap rows and freshness inside `result`, so a
                // structured caller never has to parse stderr.
                emit_envelope(
                    "search",
                    &db_path,
                    &serde_json::json!({"query": query, "hits": hits}),
                );
                // Same exit code as prose mode: 2 means nothing usable came back.
                // Gap rows are not hits, so they do not count as a success.
                if hits.iter().all(|h| h.kind == "gap") {
                    std::process::exit(2);
                }
                return Ok(());
            }
            if hits.iter().all(|h| h.kind == "gap") {
                // Gap rows alone do not count as usable documentation.
                eprintln!("no hits for {query:?}");
                std::process::exit(2);
            }
            print_hits(&conn, &hits, md, budget, no_expand)?;
        }
        Cmd::Enrich {
            doc,
            all,
            limit,
            provider,
            jobs,
            dry_run,
            allow_cloud,
        } => enrich_cmd(
            &mut conn,
            doc,
            all,
            limit,
            &provider,
            jobs,
            dry_run,
            allow_cloud,
        )?,
        Cmd::Outline {
            query,
            doc,
            library,
            limit,
            version,
            auto,
            provider,
            decider,
            no_cache,
            json,
        } => {
            let (doc, library) = normalise_doc_library(doc, library);
            let hits = run_search(
                &conn,
                &SearchArgs {
                    version,
                    query: query.clone(),
                    doc,
                    library,
                    all_versions: false,
                    symbols: false,
                    limit,
                    candidates: 40,
                    rerank: auto.then(|| provider.clone()),
                    auto,
                    decider,
                    no_cache,
                    emit_gap: false,
                },
            )?;
            if json {
                emit_envelope(
                    "outline",
                    &db_path,
                    &serde_json::json!({"query": query, "hits": hits}),
                );
                if hits.is_empty() {
                    std::process::exit(2);
                }
                return Ok(());
            }
            if hits.is_empty() {
                // exit 2, not 0: a client over ssh/http needs to tell "nothing found"
                // from "found nothing useful and said so on stderr"
                eprintln!("no hits for {query:?}");
                std::process::exit(2);
            }
            for h in &hits {
                println!(
                    "{:>8}  {:<14} {:<18} {:<12} {:>5}  {}",
                    h.id,
                    h.library,
                    h.kind.chars().take(18).collect::<String>(),
                    match &h.release {
                        Some(r) => format!("{}@{}", h.doc, r),
                        None => h.doc.clone(),
                    },
                    h.body_chars,
                    text::one_line(&h.title)
                );
                if let Some(sum) = &h.summary {
                    let brief = text::one_line(&text::clean_noise(sum));
                    println!("                     └ {}", truncate(&brief, 120));
                }
            }
            eprintln!(
                "{} hits · `aemon get <id>` for the section, `--budget N` to widen",
                hits.len()
            );
        }
        Cmd::Get {
            id,
            budget,
            no_expand,
            json,
        } => {
            let Some(e) = store::entry_ref(&conn, id)? else {
                // exit 3: distinct from "no hits" (2), so a client can tell a bad id
                // from a real search that found nothing
                eprintln!("no entry with id {id}");
                std::process::exit(3);
            };
            let text_body = if no_expand {
                e.body.clone()
            } else {
                store::expand_entry(&conn, id, budget)?.unwrap_or_else(|| e.body.clone())
            };
            let fresh = store::freshness(&conn, &e.doc, store::current_calendar_year())?;
            if json {
                let summary = store::summary_by_id(&conn, id)?;
                emit_envelope(
                    "get",
                    &db_path,
                    &serde_json::json!({
                        "id": e.id,
                        "title": text::one_line(&e.title),
                        "doc": e.doc,
                        "kind": e.kind,
                        "path": e.path,
                        "summary": summary.as_deref().map(|s| text::one_line(&text::clean_noise(s))),
                        "body": text::clean_noise(&text_body),
                        "body_chars": text::clean_noise(&text_body).chars().count(),
                        "expanded": !no_expand,
                        "budget": budget,
                        "truncated": text::clean_noise(&text_body).chars().count() >= budget,
                        "freshness": fresh,
                    }),
                );
                return Ok(());
            }
            println!("# {}", text::one_line(&e.title));
            if let Some(sum) = store::summary_by_id(&conn, id)? {
                println!("> {}", text::one_line(&text::clean_noise(&sum)));
            }
            println!(
                "{} · {} · {}",
                e.doc,
                e.kind,
                e.path.as_deref().unwrap_or("-")
            );
            if fresh.release.is_some() || fresh.built_year.is_some() {
                println!(
                    "release {}{}",
                    fresh.release.as_deref().unwrap_or("?"),
                    if fresh.stale {
                        format!(
                            " (built {}, {} years old, possibly stale)",
                            fresh.built_year.unwrap_or(0),
                            fresh.age_years
                        )
                    } else {
                        String::new()
                    }
                );
            }
            println!();
            println!("{}", text::clean_noise(&text_body));
        }
        Cmd::Prune {
            doc,
            limit,
            provider,
            jobs,
            dry_run,
        } => prune_cmd(&conn, &doc, limit, &provider, jobs, dry_run)?,
        Cmd::Compact {
            min_chunk,
            dedupe,
            vacuum,
        } => compact_cmd(&conn, min_chunk, dedupe, vacuum)?,
        Cmd::Fresh {
            target,
            json,
            check,
        } => {
            // Exact corpus name first (postgresql~16), then library match, then a
            // substring list so a typo says what is actually available.
            // A corpus that exists always has an ingest stamp; one that does not comes
            // back as an all-default Freshness, which must not shadow a library match.
            let exact = store::doc_exists(&conn, &target)?
                .then(|| store::freshness(&conn, &target, store::current_calendar_year()))
                .transpose()?;
            let found = exact.or(store::freshness_for_library(&conn, &target)?);
            if let Some(f) = found {
                emit_fresh(&db_path, &target, &f, json);
                if check && f.stale {
                    // distinct from "no such corpus" (2): the corpus exists but is old
                    std::process::exit(5);
                }
                return Ok(());
            }
            let near = store::similar_docs(&conn, &target, 8)?;
            if near.is_empty() {
                eprintln!("no corpus named {target:?}");
                std::process::exit(2);
            }
            if json {
                let rows: Vec<_> = near
                    .iter()
                    .map(|d| {
                        serde_json::json!({
                            "doc": d,
                            "freshness": store::freshness(&conn, d, store::current_calendar_year()).ok(),
                        })
                    })
                    .collect();
                emit_envelope(
                    "fresh",
                    &db_path,
                    &serde_json::json!({"target": target, "matches": rows}),
                );
            } else {
                println!("no corpus named {target:?}; close matches:");
                for d in &near {
                    let f = store::freshness(&conn, d, store::current_calendar_year())?;
                    println!(
                        "  {:<34} release {:<12} built {}{}",
                        d,
                        f.release.as_deref().unwrap_or("-"),
                        f.built_year.unwrap_or(0),
                        if f.stale { "  STALE" } else { "" }
                    );
                }
            }
            std::process::exit(2);
        }
        Cmd::Audit { json } => {
            let a = store::audit(&conn)?;
            if json {
                emit_envelope("audit", &db_path, &serde_json::json!({"audit": a}));
                return Ok(());
            }
            report_audit(&a);
        }
        command @ (Cmd::Ls { json } | Cmd::Stats { json }) => {
            let verb = if matches!(command, Cmd::Stats { .. }) {
                "stats"
            } else {
                "ls"
            };
            let rows = store::list_docs(&conn)?;
            if json {
                // Freshness rides along: `ls --json` is how a caller finds stale corpora
                // in one round trip instead of N `fresh` calls.
                let year = store::current_calendar_year();
                let with_fresh: Vec<serde_json::Value> = rows
                    .iter()
                    .map(|r| {
                        serde_json::json!({
                            "corpus": r.name,
                            "library": r.library,
                            "version": r.version,
                            "pages": r.pages,
                            "entries": r.entries,
                            "summarized": r.summarized,
                            "freshness": store::freshness(&conn, &r.name, year).ok(),
                        })
                    })
                    .collect();
                emit_envelope(verb, &db_path, &serde_json::json!({"corpora": with_fresh}));
                return Ok(());
            }
            println!("db: {}", db_path.display());
            if rows.is_empty() {
                println!("(empty — try `aemon devdocs add rust`)");
                return Ok(());
            }
            let mut total = 0i64;
            let mut summarized = 0i64;
            println!(
                "{:<28} {:<20} {:<8} {:>7} {:>9} {:>7}",
                "CORPUS", "LIBRARY", "VERSION", "PAGES", "ENTRIES", "SUMM"
            );
            for r in &rows {
                total += r.entries;
                summarized += r.summarized;
                println!(
                    "{:<28} {:<20} {:<8} {:>7} {:>9} {:>7}",
                    r.name,
                    r.library.as_deref().unwrap_or("-"),
                    r.version.as_deref().unwrap_or("-"),
                    r.pages,
                    r.entries,
                    r.summarized
                );
            }
            println!(
                "\n{} corpora, {} entries, {} with summaries",
                rows.len(),
                total,
                summarized
            );
        }
        Cmd::Rm { name } => {
            let before = store::list_docs(&conn)?.len();
            store::drop_doc(&conn, &name)?;
            let after = store::list_docs(&conn)?.len();
            if before == after {
                println!("no such corpus: {name}");
            } else {
                println!("removed {name}");
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// search pipeline
// ---------------------------------------------------------------------------

/// The developer's stack, from `$AEMON_STACK` or `~/.config/aemon/stack`
/// (comma or newline separated). It tells the decider which libraries to prefer.
fn load_stack() -> Vec<String> {
    let raw = std::env::var("AEMON_STACK").ok().or_else(|| {
        let home = std::env::var("HOME").ok()?;
        std::fs::read_to_string(format!("{home}/.config/aemon/stack")).ok()
    });
    raw.map(|s| {
        // comment lines first, then commas: splitting on commas first turned the
        // comments into library names ("most used first.", "never a filter.")
        s.lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .flat_map(|line| line.split(','))
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
            .collect()
    })
    .unwrap_or_default()
}

/// `-l python~3.13` and `-d python` both mean "this corpus"; accept either.
fn normalise_doc_library(
    doc: Option<String>,
    library: Option<String>,
) -> (Option<String>, Option<String>) {
    match (doc, library) {
        (None, Some(l)) if l.contains('~') => (Some(l), None),
        (d, l) => (d, l),
    }
}

// CLI surface: each bool maps to one user-facing flag; collapsing them would
// obscure the arg parsing.
#[allow(clippy::struct_excessive_bools)]
struct SearchArgs {
    /// pin to one version of the library, e.g. "0.7.6"
    version: Option<String>,
    query: String,
    doc: Option<String>,
    library: Option<String>,
    all_versions: bool,
    symbols: bool,
    limit: usize,
    candidates: usize,
    rerank: Option<String>,
    auto: bool,
    /// explicit decider spec; when set it wins over the `decider` role
    decider: Option<String>,
    no_cache: bool,
    /// append structured COVERAGE GAP rows to the result (search only; outline and
    /// other callers read `plan.missing` themselves)
    emit_gap: bool,
}

/// Routing, retrieval, expansion, rerank. Shared by `search` and `outline`.
fn run_search(conn: &rusqlite::Connection, a: &SearchArgs) -> Result<Vec<store::Hit>> {
    let query = &a.query;
    let mut provider = None;
    if a.auto || a.rerank.is_some() {
        // Preserve --rerank's routing default, but an explicit --decider always wins.
        let resolved = match a.decider.as_deref().or(a.rerank.as_deref()) {
            Some(spec) => model::Provider::resolve(spec),
            None => model::Provider::for_role("decider"),
        };
        match resolved {
            Ok(p) => provider = Some(p),
            Err(e) => eprintln!("decider unavailable ({e:#}); using the heuristic plan"),
        }
    }

    let stack = load_stack();
    // The plan depends on what is in the corpus and on the stack, so both go into
    // the cache key: ingesting a library or editing the stack must invalidate it.
    let catalog: Vec<String> = store::library_names(conn)?;
    let fingerprint = format!(
        "{}|{}|{}|{:?}",
        store::query_hash(query),
        catalog.join(","),
        stack.join(","),
        provider.as_ref().map(|p| (&p.base, &p.model))
    );
    let qhash = store::query_hash(&fingerprint);
    let mut plan: Option<decide::Plan> = None;
    if a.auto {
        plan = match &provider {
            None => Some(decide::heuristic_with_stack(query, &stack)),
            Some(p) => {
                let cached = if a.no_cache {
                    None
                } else {
                    store::load_decision(conn, &qhash)?.and_then(|j| serde_json::from_str(&j).ok())
                };
                match cached {
                    Some(pl) => Some(pl),
                    None => {
                        // The whole catalog, not a BM25 shortlist: a shortlist is how
                        // "trap errors on exit" ended up choosing perl and erlang.
                        match decide::plan(p, query, &catalog, &stack) {
                            Ok(pl) => {
                                if let Ok(j) = serde_json::to_string(&pl) {
                                    let _ = store::save_decision(conn, &qhash, &j);
                                }
                                Some(pl)
                            }
                            Err(e) => {
                                eprintln!("decider failed ({e:#}); using heuristic plan");
                                Some(decide::heuristic_with_stack(query, &stack))
                            }
                        }
                    }
                }
            }
        };
        if let Some(pl) = &plan {
            if !pl.missing.is_empty() {
                eprintln!(
                    "COVERAGE GAP: no corpus for [{}] — results below are neighbours, not docs for {}",
                    pl.missing.join(", "),
                    pl.missing.join("/")
                );
            }
            eprintln!(
                "plan: libraries=[{}] intent={} symbols={} expand={} rerank={} candidates={} — {}",
                pl.libraries.join(","),
                pl.intent,
                pl.symbols,
                pl.expand,
                pl.rerank,
                pl.candidates(),
                pl.why
            );
        }
    }

    let mut prefer: Vec<String> = match (&plan, &a.library, &a.doc) {
        (Some(pl), None, None) => pl.libraries.clone(),
        _ => Vec::new(),
    };
    if prefer.is_empty() && a.library.is_none() && a.doc.is_none() {
        // no corpus-level hint: lean on the developer's stack, but keep it a
        // preference so a wrong guess cannot hide the right answer
        prefer = stack.iter().take(3).cloned().collect();
    }
    let intent = plan.as_ref().map_or("", |p| p.intent.as_str());
    let want_all_versions = a.all_versions || intent == "version";
    let want_symbols = a.symbols
        || plan.as_ref().is_some_and(|p| p.symbols)
        || matches!(intent, "config" | "error" | "symbol");
    let opts = store::SearchOpts {
        doc: a.doc.as_deref(),
        library: a.library.as_deref(),
        prefer,
        version: a.version.clone(),
        limit: a.limit,
        candidates: plan
            .as_ref()
            .map_or(a.candidates, decide::Plan::candidates)
            .max(a.limit),
        all_versions: want_all_versions,
        symbols: Some(want_symbols),
        min_body: 80,
        all_pages: false,
    };

    let want_pool = plan.as_ref().is_some_and(|p| p.expand || p.rerank) || a.rerank.is_some();
    let mut hits = if want_pool {
        store::candidates(conn, query, &opts)?
    } else {
        store::search(conn, query, &opts)?
    };

    let expand = plan.as_ref().map_or(a.rerank.is_some(), |p| p.expand);
    if expand {
        if let Some(p) = &provider {
            let mut variants: Vec<String> = plan
                .as_ref()
                .map(|pl| pl.queries.clone())
                .unwrap_or_default();
            if variants.is_empty() {
                match (a.no_cache, store::load_variants(conn, &qhash)?) {
                    (false, Some(v)) => variants = v,
                    _ => match expand_query(p, query) {
                        Ok(v) => {
                            let _ = store::save_variants(conn, &qhash, &v);
                            variants = v;
                        }
                        Err(e) => eprintln!("query expansion failed ({e:#})"),
                    },
                }
            }
            if !variants.is_empty() {
                eprintln!("expanded to: {}", variants.join(" | "));
                hits = merge_pools(conn, query, &variants, &opts)?;
            }
        }
    }

    let do_rerank = plan.as_ref().map_or(a.rerank.is_some(), |p| p.rerank);
    if do_rerank {
        // Do not probe a second model when the routing plan disabled reranking.
        let resolved = match a.rerank.as_deref() {
            Some(spec) => model::Provider::resolve(spec),
            None => model::Provider::for_role("rerank"),
        };
        match resolved {
            Ok(p) => {
                let pool = hits.len();
                match rerank_hits(conn, query, &mut hits, &p, a.no_cache) {
                    Ok(_) => eprintln!("reranked {pool} candidates with {p}"),
                    Err(e) => eprintln!("rerank failed ({e:#}); keeping BM25 order"),
                }
            }
            Err(e) => eprintln!("rerank model unavailable ({e:#}); keeping lexical order"),
        }
    }

    // Without an explicit library, keep the list diverse.
    if a.library.is_none() && a.doc.is_none() {
        let mut per_lib: HashMap<String, usize> = HashMap::new();
        hits.retain(|h| {
            let c = per_lib.entry(h.library.clone()).or_insert(0);
            *c += 1;
            *c <= 2
        });
    }
    hits.truncate(a.limit);
    // Keep the context tight: a third hit that is five times weaker than the first
    // mostly gives the reader something to dismiss.
    if let Some(top) = hits.first().map(|h| h.relevance) {
        let floor = top * 0.25;
        hits.retain(|h| h.relevance >= floor);
    }

    // Use the active plan, never a stale cached plan after a provider failure.
    if a.emit_gap {
        if let Some(pl) = &plan {
            for lib in &pl.missing {
                hits.push(store::Hit {
                    id: 0,
                    doc: String::new(),
                    library: lib.clone(),
                    release: None,
                    title: format!("COVERAGE GAP: no corpus for {lib}"),
                    kind: "gap".into(),
                    path: None,
                    score: 0.0,
                    relevance: 0.0,
                    body_chars: 0,
                    snippet: format!(
                        "no corpus for {lib}; the results above are neighbours, not docs \
                             for it — say so, or add one with `aemon crate|llms|repo|pkg`, or \
                             fetch upstream docs"
                    ),
                    summary: None,
                    freshness: store::Freshness::default(),
                    exact: false,
                    coverage: 0.0,
                });
            }
        }
    }
    Ok(hits)
}

// ---------------------------------------------------------------------------
// search output
// ---------------------------------------------------------------------------

/// Structured envelope for the read-only remote endpoint (`aemon serve`).
/// Each `--json` verb returns its own shape today; this gives a transport that needs
/// one stable contract without breaking the human-facing output of any command.
fn emit_envelope(cmd: &str, db: &std::path::Path, payload: &serde_json::Value) {
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::json!({
            "cmd": cmd,
            // The resolved path, not the default: a caller that passed --db must be
            // able to tell which database answered.
            "db": db.display().to_string(),
            "result": payload,
        }))
        .unwrap_or_default()
    );
}

fn emit_fresh(db: &std::path::Path, target: &str, f: &store::Freshness, json: bool) {
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "cmd": "fresh",
                "db": db.display().to_string(),
                "result": {
                    "target": target,
                    "freshness": f,
                    "guidance": if f.stale {
                        "snapshot is old: verify against upstream before asserting signatures or defaults"
                    } else {
                        "snapshot looks current for our fetch date; the release line itself may still lag upstream"
                    },
                },
            }))
            .unwrap_or_default(),
        );
        return;
    }
    println!(
        "release {} · built {} ({} y){}",
        f.release.as_deref().unwrap_or("-"),
        f.built_year.unwrap_or(0),
        f.age_years,
        if f.stale {
            "  STALE — check upstream"
        } else {
            ""
        }
    );
}

fn print_hits(
    conn: &rusqlite::Connection,
    hits: &[store::Hit],
    md: bool,
    budget: usize,
    no_expand: bool,
) -> Result<()> {
    // `search --json` returns before reaching here (it emits the envelope), so this
    // path is prose/markdown only.

    for (i, h) in hits.iter().enumerate() {
        if h.kind == "gap" {
            // Structured coverage gap: keep it visible in prose output too, since the
            // skill tells the agent to stop when it sees this.
            eprintln!(
                "COVERAGE GAP: no corpus for {} — results above are neighbours",
                h.library
            );
            continue;
        }
        println!(
            "{:>2}. [{}] {}  ({})  rel={:.2}",
            i + 1,
            h.doc,
            text::one_line(&h.title),
            h.kind,
            h.relevance
        );
        println!("    {}", h.path.as_deref().unwrap_or(""));
        if let Some(summary) = &h.summary {
            println!("    ~ {}", truncate(&text::clean_noise(summary), 240));
        }
        if md {
            let body = if no_expand {
                store::body_by_id(conn, h.id)?
            } else {
                store::expand_entry(conn, h.id, budget)?
            };
            if let Some(body) = body {
                println!(
                    "\n{}\n",
                    indent(&truncate(&text::clean_noise(&body), budget), "    ")
                );
            }
        } else if h.summary.is_none() {
            println!("    {}\n", text::clean_noise(&h.snippet));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// rerank
// ---------------------------------------------------------------------------

const MODEL_WEIGHT: f64 = 0.8;

/// Listwise rerank: the model sees every candidate once and returns an order,
/// which is then fused with the lexical order rather than replacing it.
/// One call per query, cached in `rerank_cache` by query hash.
fn rerank_hits(
    conn: &rusqlite::Connection,
    query: &str,
    hits: &mut Vec<store::Hit>,
    provider: &model::Provider,
    no_cache: bool,
) -> Result<usize> {
    // Keep the prompt small: long candidate lists make small models return
    // empty completions (and we only need the top few anyway).
    hits.truncate(12);
    let qhash = store::query_hash(query);
    let ids: Vec<i64> = hits.iter().map(|h| h.id).collect();

    if !no_cache {
        let cached = store::load_ranks(conn, &qhash, &ids)?;
        if cached.len() == ids.len() {
            hits.sort_by_key(|h| cached.get(&h.id).copied().unwrap_or(i64::MAX));
            return Ok(0);
        }
    }

    let mut prompt = String::new();
    for (i, h) in hits.iter().enumerate() {
        // Judge on the real content, not on a 190-char snippet window.
        let excerpt = match store::body_by_id(conn, h.id)? {
            Some(body) => text::clean_noise(&body),
            None => text::clean_noise(&h.snippet),
        };
        let excerpt = match &h.summary {
            Some(sum) => format!("{}\n{}", text::clean_noise(sum), excerpt),
            None => excerpt,
        };
        write!(
            prompt,
            "[{}] ({} · {}) {}\n{}\n\n",
            i + 1,
            h.doc,
            h.kind,
            text::one_line(&h.title),
            truncate(&excerpt, 520)
        )
        .ok();
    }
    let system = "You rank documentation excerpts for a developer's question. Prefer pages that \
                   define or explain exactly what was asked over error messages, changelogs, \
                   release notes and indexes. Deprioritise generic reference stubs whose title \
                   is just Description, Usage, Synopsis, Options or Examples when a topical page \
                   is available. Do not explain your reasoning. Reply with the JSON object only.";
    let user = format!(
        "Question: {query}\n\nExcerpts:\n{prompt}\n\
         Reply with {{\"ranking\": [numbers in order of usefulness, best first]}} \
         using every excerpt number exactly once (1..{}).",
        hits.len()
    );
    let reply = provider.chat(system, &user, 800)?;
    let order = parse_ranking(&reply, hits.len());
    if order.is_empty() {
        bail!(
            "model returned no usable ranking: {}",
            truncate(&reply, 120)
        );
    }

    let mut ranked: Vec<(i64, i64)> = Vec::new();
    for (rank, idx) in order.iter().enumerate() {
        ranked.push((hits[*idx].id, rank as i64));
    }
    store::save_ranks(conn, &qhash, &ranked)?;

    let by_id: HashMap<i64, i64> = ranked.into_iter().collect();

    // Reciprocal-rank fusion with the lexical order. A listwise rerank is unstable
    // (one numpy query put "Footnotes" first); blending keeps the good BM25 hits
    // near the top while still letting the model promote what it likes.
    let lexical: Vec<i64> = hits.iter().map(|h| h.id).collect();
    let mut scored: Vec<(f64, store::Hit)> = Vec::new();
    for (pos, hit) in hits.drain(..).enumerate() {
        let model_rank = by_id.get(&hit.id).copied().unwrap_or(order.len() as i64);
        let rrf = 1.0 / (60.0 + pos as f64) + MODEL_WEIGHT / (60.0 + model_rank as f64);
        scored.push((rrf, hit));
    }
    scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    let _ = lexical;
    for (_, hit) in scored {
        hits.push(hit);
    }
    Ok(order.len())
}

/// Ask the model for keyword-shaped variants of a question. Lexical retrieval
/// cannot bridge "my build is slow" -> "build cache", the model can.
fn expand_query(provider: &model::Provider, query: &str) -> Result<Vec<String>> {
    let system = "You turn a developer question into documentation search queries. \
                  Reply with JSON only: a list of short keyword queries, no prose.";
    let user = format!(
        "Question: {query}\n\n         Give 3 to 5 short queries (2-5 words each, no question words, no punctuation) \
         that would appear in the relevant documentation pages. \
         Include the specific API, flag or concept names involved.\
         Reply as {{\"queries\": [\"...\"]}}"
    );
    let reply = provider.chat(system, &user, 200)?;
    let mut out = Vec::new();
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(reply.trim()) {
        if let Some(arr) = v.get("queries").and_then(|q| q.as_array()) {
            for q in arr {
                if let Some(s) = q.as_str() {
                    let s = s.trim().trim_matches('"').to_string();
                    if !s.is_empty() && s != query {
                        out.push(s);
                    }
                }
            }
        }
    }
    if out.is_empty() {
        // tolerate a plain list of lines / comma separated
        for line in reply.lines() {
            let l = line
                .trim()
                .trim_start_matches([
                    '-', '*', '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', '.', ' ',
                ])
                .trim();
            if !l.is_empty() && !l.starts_with('{') && l != query && l.len() < 80 {
                out.push(l.to_string());
            }
        }
    }
    out.truncate(5);
    Ok(out)
}

/// Merge BM25 pools from several query variants, keeping the best relevance per
/// entry. Reciprocal-rank-ish: relevance sums, so a page found by two variants
/// outranks one found by a single variant.
fn merge_pools(
    conn: &rusqlite::Connection,
    query: &str,
    variants: &[String],
    opts: &store::SearchOpts<'_>,
) -> Result<Vec<store::Hit>> {
    let mut merged: HashMap<i64, store::Hit> = HashMap::new();
    let add = |hits: Vec<store::Hit>, weight: f64, merged: &mut HashMap<i64, store::Hit>| {
        for mut h in hits {
            h.relevance *= weight;
            merged
                .entry(h.id)
                .and_modify(|e| e.relevance += h.relevance)
                .or_insert(h);
        }
    };
    // The user's own words keep priority; expansions add recall, not authority.
    // Without this, "clap derive subcommand" promoted `help_expected` over
    // `derive::Subcommand`, which the raw query finds first.
    let own = store::candidates(conn, query, opts)?;
    let keep: std::collections::HashSet<i64> = own.iter().take(8).map(|h| h.id).collect();
    add(own, 1.0, &mut merged);
    for v in variants {
        add(store::candidates(conn, v, opts)?, 0.35, &mut merged);
    }
    // guarantee the raw query's best hits stay in the pool
    for h in merged.values_mut() {
        if keep.contains(&h.id) {
            h.relevance *= 1.15;
        }
    }
    let mut out: Vec<store::Hit> = merged.into_values().collect();
    out.sort_by(|a, b| {
        b.relevance
            .partial_cmp(&a.relevance)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    out.truncate(opts.candidates);
    Ok(out)
}

/// Accept `{"ranking":[3,1,2]}`, a bare array, or a numbered list in prose.
fn parse_ranking(reply: &str, n: usize) -> Vec<usize> {
    let mut out: Vec<usize> = Vec::new();
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(reply.trim()) {
        if let Some(arr) = v.get("ranking").and_then(|r| r.as_array()) {
            for x in arr {
                if let Some(i) = x.as_u64() {
                    let i = (i as usize).saturating_sub(1);
                    if i < n && !out.contains(&i) {
                        out.push(i);
                    }
                }
            }
        }
    }
    if out.is_empty() {
        // fall back: every integer in the reply, in order
        let mut cur = String::new();
        for ch in reply.chars() {
            if ch.is_ascii_digit() {
                cur.push(ch);
            } else if !cur.is_empty() {
                if let Ok(v) = cur.parse::<usize>() {
                    let i = v.saturating_sub(1);
                    if i < n && !out.contains(&i) {
                        out.push(i);
                    }
                }
                cur.clear();
            }
        }
    }
    for i in 0..n {
        if !out.contains(&i) {
            out.push(i);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// enrich
// ---------------------------------------------------------------------------

fn enrich_cmd(
    conn: &mut rusqlite::Connection,
    doc: Option<String>,
    all: bool,
    limit: usize,
    provider_spec: &str,
    jobs: usize,
    dry_run: bool,
    allow_cloud: bool,
) -> Result<()> {
    let targets: Vec<String> = if all {
        let mut v: Vec<_> = store::list_docs(conn)?
            .into_iter()
            .filter(|d| d.kind.as_deref() == Some("devdocs"))
            .map(|d| d.name)
            .collect();
        v.sort();
        v.dedup();
        v
    } else {
        match doc {
            Some(d) => vec![d],
            None => bail!("give -d <corpus> or --all"),
        }
    };

    // a dry run only needs the database: do not require a reachable model to count rows
    let provider = if dry_run {
        None
    } else if provider_spec == "auto" {
        Some(model::Provider::for_role("enrich")?)
    } else {
        Some(model::Provider::resolve(provider_spec)?)
    };
    if let Some(p) = &provider {
        eprintln!("enriching with {p} (role: enrich)");
    }

    for corpus in targets {
        let (total, done) = store::enrich_progress(conn, &corpus)?;
        if total == 0 {
            eprintln!("{corpus}: nothing to enrich (or unknown corpus)");
            continue;
        }
        let batch = store::entries_to_enrich(conn, &corpus, limit)?;
        if let Some(p) = &provider {
            if p.is_cloud() && !allow_cloud {
                anyhow::bail!(
                "refusing to enrich {} chunks through the metered provider {} ({}) — one call per                  chunk. Use a local model (provider = \"strata\" or \"llama\" in \
                 ~/.config/aemon/model.toml) or pass --allow-cloud if you really mean it.",
                batch.len(),
                p,
                p.base
            );
            }
        }
        if batch.is_empty() {
            eprintln!("{corpus}: {done}/{total} already summarized");
            continue;
        }
        eprintln!(
            "{corpus}: {done}/{total} summarized, {} entries in this batch",
            batch.len()
        );
        if dry_run {
            continue;
        }
        let started = std::time::Instant::now();
        let provider = provider.clone().expect("provider present unless dry run");
        let mut ok = 0usize;
        // Small batches keep the write transactions short.
        for chunk in batch.chunks(jobs.max(1) * 4) {
            let mut done_this_round: Vec<(i64, String)> = Vec::new();
            let mut handles = Vec::new();
            for group in chunk.chunks((chunk.len() + jobs - 1) / jobs.max(1)) {
                let provider = provider.clone();
                let corpus = corpus.clone();
                let group = group.to_vec();
                handles.push(std::thread::spawn(move || {
                    let mut out = Vec::new();
                    for (id, title, kind, body) in group {
                        match summarize(&provider, &corpus, &title, &kind, &body) {
                            Ok(s) => out.push((id, s)),
                            Err(e) => eprintln!("  entry {id}: {e:#}"),
                        }
                    }
                    out
                }));
            }
            for h in handles {
                if let Ok(v) = h.join() {
                    done_this_round.extend(v);
                }
            }
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            for (id, summary) in &done_this_round {
                tx.execute(
                    "update entries set summary = ?2 where id = ?1",
                    rusqlite::params![id, summary],
                )?;
            }
            tx.commit()?;
            ok += done_this_round.len();
            let cov = store::refresh_summary_coverage(conn, &corpus)?;
            eprintln!(
                "  {ok}/{} summarized, corpus coverage {:.1}% ({:.1}s)",
                batch.len(),
                cov * 100.0,
                started.elapsed().as_secs_f64()
            );
        }
    }
    Ok(())
}

fn summarize(
    provider: &model::Provider,
    corpus: &str,
    title: &str,
    kind: &str,
    body: &str,
) -> Result<String> {
    let system = "You write retrieval metadata for documentation chunks. Be terse and factual. \
                  Do not add commentary or markdown fences.";
    let user = format!(
        "Library/corpus: {corpus}\nSection title: {title}\nSection kind: {kind}\n\n\
         Text:\n{}\n\n\
         Answer in this exact two-line format:\n\
         SUMMARY: <one or two sentences: what this section documents and when a developer needs it>\n\
         KEYWORDS: <up to 12 comma-separated API names, functions, flags, config keys, error codes>",
        truncate(body, 1800)
    );
    Ok(truncate(&provider.chat(system, &user, 220)?, 600))
}

// ---------------------------------------------------------------------------
// audit report
// ---------------------------------------------------------------------------

/// Label chunks with the model and delete navigation / boilerplate. The length
/// filter only catches the obvious junk; "Next: Installation | Previous: Setup"
/// is long and worthless, and license blobs are long too.
fn prune_cmd(
    conn: &rusqlite::Connection,
    doc: &str,
    limit: usize,
    provider_spec: &str,
    jobs: usize,
    dry_run: bool,
) -> Result<()> {
    let provider = model::Provider::resolve(provider_spec)?;
    let batch = store::entries_to_prune(conn, doc, limit)?;
    if batch.is_empty() {
        eprintln!("{doc}: nothing left to classify");
        return Ok(());
    }
    eprintln!("classifying {} chunks with {provider}", batch.len());
    let started = std::time::Instant::now();
    let mut removed = 0usize;
    let mut seen = 0usize;
    let per = batch.len().div_ceil(jobs.max(1));
    let mut labels: Vec<(i64, decide::ChunkClass)> = Vec::new();
    for group in batch.chunks(per.max(1)) {
        let provider = provider.clone();
        let group = group.to_vec();
        std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for g in group.chunks(group.len().div_ceil(jobs.max(1))) {
                let provider = provider.clone();
                let g = g.to_vec();
                handles.push(scope.spawn(move || {
                    let mut out = Vec::new();
                    for (id, title, body) in g {
                        match decide::classify_chunk(&provider, &title, &body) {
                            Ok(Some(c)) => out.push((id, c)),
                            Ok(None) => {}
                            Err(e) => eprintln!("  entry {id}: {e:#}"),
                        }
                    }
                    out
                }));
            }
            for h in handles {
                if let Ok(v) = h.join() {
                    labels.extend(v);
                }
            }
        });
    }
    for (id, class) in &labels {
        seen += 1;
        let label = format!("{class:?}").to_lowercase();
        if !class.keep() {
            if !dry_run {
                store::delete_entry(conn, *id)?;
            }
            removed += 1;
        }
        if !dry_run {
            store::record_prune(conn, *id, &label)?;
        }
    }
    eprintln!(
        "{} of {} chunks were nav/boilerplate{} ({:.1}s)",
        removed,
        seen,
        if dry_run { " (dry run)" } else { "" },
        started.elapsed().as_secs_f64()
    );
    Ok(())
}

/// Corpus clean-up: the first 842 ingests happened before the junk/duplicate
/// filters existed, so old rows need removing. Triggers are dropped first and the
/// FTS index rebuilt afterwards — per-row FTS deletes are far slower than a rebuild.
fn compact_cmd(
    conn: &rusqlite::Connection,
    min_chunk: usize,
    dedupe: bool,
    vacuum: bool,
) -> Result<()> {
    let started = std::time::Instant::now();
    conn.execute_batch(
        "drop trigger if exists entries_ai;
         drop trigger if exists entries_ad;
         drop trigger if exists entries_au;",
    )?;

    let tiny = conn.execute(
        "delete from entries where kind not like 'symbol:%' and length(body) < ?1",
        rusqlite::params![min_chunk as i64],
    )?;
    eprintln!("removed {tiny} chunks shorter than {min_chunk} chars");

    if dedupe {
        // per corpus: deleting a body from the current version because an old
        // version had the same text would make the page invisible to the
        // latest-version filter.
        let dupes = conn.execute(
            "delete from entries where kind not like 'symbol:%' and id not in \
             (select min(id) from entries where kind not like 'symbol:%' group by doc_id, body)",
            [],
        )?;
        eprintln!("removed {dupes} duplicate bodies");
    }

    eprintln!("rebuilding FTS index...");
    conn.execute_batch(include_str!("../sql/fts_rebuild.sql"))?;

    if vacuum {
        eprintln!("vacuuming...");
        conn.execute_batch("vacuum")?;
    }
    eprintln!("done in {:.1}s", started.elapsed().as_secs_f64());
    Ok(())
}

fn report_audit(a: &store::Audit) {
    let pct = |n: i64, d: i64| {
        if d == 0 {
            0.0
        } else {
            100.0 * n as f64 / d as f64
        }
    };
    println!("corpora          {}", a.corpora);
    println!("libraries        {}", a.libraries);
    println!("pages            {}", a.pages);
    println!("entries          {}", a.entries);
    println!("  chunks         {}   symbols {}", a.chunks, a.symbols);
    println!(
        "  summarized     {}   ({:.1}% of chunks)",
        a.summarized,
        pct(a.summarized, a.chunks)
    );
    println!(
        "chunk chars      p50 {}   p95 {}   total {:.1} M chars (~{:.0} M tokens)",
        a.chars_p50,
        a.chars_p95,
        a.chars_total as f64 / 1e6,
        a.chars_total as f64 / 4.0 / 1e6
    );
    println!("chunks with code {:.1}%", pct(a.with_code, a.chunks));
    println!("chunks <80 chars {:.1}%", pct(a.tiny, a.chunks));
    println!("duplicate bodies {} distinct texts", a.duplicates);
}

// ---------------------------------------------------------------------------
// devdocs
// ---------------------------------------------------------------------------

fn devdocs_cmd(conn: &mut rusqlite::Connection, cmd: DevdocsCmd) -> Result<()> {
    match cmd {
        DevdocsCmd::List {
            filter,
            latest_only,
            ingested,
        } => {
            let catalog = devdocs::fetch_catalog(false)?;
            let have: HashSet<String> = store::list_docs(conn)?
                .into_iter()
                .map(|d| d.name)
                .collect();
            let mut entries: Vec<devdocs::CatalogEntry> = catalog
                .into_iter()
                .filter(|e| matches_filter(e, filter.as_deref()))
                .filter(|e| !ingested || have.contains(&e.slug))
                .collect();
            if latest_only {
                entries = latest_per_library(entries);
            }
            let mut total = 0u64;
            for e in &entries {
                total += e.db_size;
                println!(
                    "{:<30} {:<26} {:<10} {:>7} MB  {}",
                    e.slug,
                    e.name,
                    if e.derived_version().is_empty() {
                        "-".to_string()
                    } else {
                        e.derived_version()
                    },
                    e.db_size / 1_000_000,
                    e.release
                );
            }
            eprintln!(
                "{} docsets, {:.2} GB of indexes{}",
                entries.len(),
                total as f64 / 1e9,
                if ingested { " (ingested)" } else { "" }
            );
        }
        DevdocsCmd::Add {
            slugs,
            all,
            filter,
            latest_only,
            refresh,
            no_symbols,
            chunk,
            jobs,
            skip_existing,
        } => {
            let catalog = devdocs::fetch_catalog(refresh)?;
            let mut selected: Vec<devdocs::CatalogEntry> = if all || filter.is_some() {
                catalog
                    .into_iter()
                    .filter(|e| matches_filter(e, filter.as_deref()))
                    .collect()
            } else {
                if slugs.is_empty() {
                    bail!("give one or more slugs, or --all / --filter");
                }
                resolve(&catalog, &slugs)?
            };
            if latest_only {
                selected = latest_per_library(selected);
            }
            if skip_existing {
                let have: HashSet<String> = store::list_docs(conn)?
                    .into_iter()
                    .map(|d| d.name)
                    .collect();
                let before = selected.len();
                selected.retain(|e| !have.contains(&e.slug));
                eprintln!(
                    "skipping {} already-ingested corpora",
                    before - selected.len()
                );
            }
            if selected.is_empty() {
                eprintln!("nothing to do");
                return Ok(());
            }

            let total = selected.len();
            let jobs = jobs.clamp(1, 32).min(total);
            if jobs == 1 {
                let (mut ok, mut failed, mut entries) = (0usize, 0usize, 0usize);
                for (i, e) in selected.iter().enumerate() {
                    eprint!("[{}/{total}] {:<28} ", i + 1, e.slug);
                    match devdocs::ingest(conn, e, chunk, !no_symbols) {
                        Ok(stats) => {
                            ok += 1;
                            entries += stats.entries;
                            eprintln!("{} pages, {} entries", stats.pages, stats.entries);
                        }
                        Err(err) => {
                            failed += 1;
                            eprintln!("FAILED: {err:#}");
                        }
                    }
                }
                eprintln!("\n{ok}/{total} corpora ingested, {entries} entries, {failed} failed");
            } else {
                eprintln!("ingesting {total} corpora with {jobs} workers");
                // one connection per worker; WAL + busy_timeout serialises writers
                let db = conn_path(conn)?;
                let mut slices: Vec<Vec<devdocs::CatalogEntry>> =
                    (0..jobs).map(|_| Vec::new()).collect();
                for (i, e) in selected.into_iter().enumerate() {
                    slices[i % jobs].push(e);
                }
                let mut handles = Vec::new();
                for slice in slices {
                    let db = db.clone();
                    handles.push(std::thread::spawn(move || {
                        let (mut ok, mut failed, mut entries) = (0usize, 0usize, 0usize);
                        let mut conn = match store::open(&db) {
                            Ok(c) => c,
                            Err(err) => {
                                eprintln!("worker could not open db: {err:#}");
                                return (0, slice.len(), 0);
                            }
                        };
                        for e in &slice {
                            match devdocs::ingest(&mut conn, e, chunk, !no_symbols) {
                                Ok(stats) => {
                                    ok += 1;
                                    entries += stats.entries;
                                    eprintln!(
                                        "  ok {:<28} {} pages, {} entries",
                                        e.slug, stats.pages, stats.entries
                                    );
                                }
                                Err(err) => {
                                    failed += 1;
                                    eprintln!("  FAILED {:<26} {err:#}", e.slug);
                                }
                            }
                        }
                        (ok, failed, entries)
                    }));
                }
                let (mut ok, mut failed, mut entries) = (0usize, 0usize, 0usize);
                for h in handles {
                    let (o, f, en) = h.join().unwrap_or((0, 1, 0));
                    ok += o;
                    failed += f;
                    entries += en;
                }
                eprintln!("\n{ok}/{total} corpora ingested, {entries} entries, {failed} failed");
            }
        }
    }
    Ok(())
}

/// The database path of an open connection (`pragma database_list`), so workers
/// can open their own.
fn conn_path(conn: &rusqlite::Connection) -> Result<PathBuf> {
    let mut stmt = conn.prepare("pragma database_list")?;
    let mut rows = stmt.query([])?;
    if let Some(row) = rows.next()? {
        let file: String = row.get(2)?;
        if !file.is_empty() {
            return Ok(PathBuf::from(file));
        }
    }
    bail!("could not determine database path")
}

fn matches_filter(e: &devdocs::CatalogEntry, filter: Option<&str>) -> bool {
    match filter {
        None => true,
        Some(f) => {
            let f = f.to_lowercase();
            e.slug.to_lowercase().contains(&f)
                || e.library().to_lowercase().contains(&f)
                || e.name.to_lowercase().contains(&f)
        }
    }
}

/// Keep one entry per library: the bare slug (current) wins, else the highest
/// dotted version.
fn latest_per_library(entries: Vec<devdocs::CatalogEntry>) -> Vec<devdocs::CatalogEntry> {
    let mut best: HashMap<String, devdocs::CatalogEntry> = HashMap::new();
    for e in entries {
        let lib = e.library();
        match best.get(&lib) {
            Some(cur) if version_key(&e) <= version_key(cur) => {}
            _ => {
                best.insert(lib, e);
            }
        }
    }
    let mut out: Vec<_> = best.into_values().collect();
    out.sort_by(|a, b| a.slug.cmp(&b.slug));
    out
}

fn version_key(e: &devdocs::CatalogEntry) -> Vec<u64> {
    if !e.slug.contains('~') {
        return vec![u64::MAX];
    }
    let v = e.derived_version();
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

fn resolve(
    catalog: &[devdocs::CatalogEntry],
    wanted: &[String],
) -> Result<Vec<devdocs::CatalogEntry>> {
    let mut out = Vec::new();
    for w in wanted {
        let exact: Vec<_> = catalog.iter().filter(|e| &e.slug == w).cloned().collect();
        if !exact.is_empty() {
            out.extend(exact);
            continue;
        }
        let by_lib: Vec<_> = catalog
            .iter()
            .filter(|e| e.library() == *w)
            .cloned()
            .collect();
        if !by_lib.is_empty() {
            out.extend(latest_per_library(by_lib));
            continue;
        }
        let fuzzy: Vec<_> = catalog
            .iter()
            .filter(|e| matches_filter(e, Some(w)))
            .cloned()
            .collect();
        if fuzzy.is_empty() {
            bail!("no docset matches {w:?} (try `aemon devdocs list --filter {w}`)");
        }
        out.extend(latest_per_library(fuzzy));
    }
    out.sort_by(|a, b| a.slug.cmp(&b.slug));
    out.dedup_by(|a, b| a.slug == b.slug);
    Ok(out)
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push_str(" …");
    out
}

fn indent(s: &str, pad: &str) -> String {
    s.lines()
        .map(|l| format!("{pad}{l}"))
        .collect::<Vec<_>>()
        .join("\n")
}

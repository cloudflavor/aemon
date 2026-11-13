//! Crawler: keeps documentation sources current without a model.
//!
//! Design constraints, in order of importance:
//!  1. **No LLM.** A crawl is HTTP + html2text + FTS inserts. It can run all day at
//!     zero token cost, which is the point: models run when you ask a question,
//!     crawling runs on a timer.
//!  2. **Discover from the sitemap.** Every documentation site that matters publishes
//!     `sitemap.xml` (often a sitemap index of per-version children). That is the whole
//!     URL list for free, instead of guessing links.
//!  3. **Be a good citizen.** `robots.txt` Disallow rules are honoured, one request at a
//!     time per source with a configured delay, a descriptive User-Agent.
//!  4. **Incremental.** `ETag`/`If-Modified-Since` and a content hash mean an unchanged
//!     page costs one 304 and no writes; only changed pages are re-chunked.
//!
//!   aemon crawl add hono <https://hono.dev> --include /docs --max-pages 300
//!   aemon crawl run --due-hours 24
//!   aemon crawl status
//!
//! Scheduling: see `deploy/aemon-crawl.{service,timer}` — a user timer that runs
//! `crawl run --due-hours 12 --all-due --max-pages 400` once a day. Keep `--due-hours`
//! strictly below the timer's period, or nothing is ever due (see the service comment).

use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashSet;
use std::time::Duration;

use crate::ingest;
use crate::store;

/// Identify ourselves honestly, with a contact URL, and let site owners block us by
/// name in robots.txt (`User-agent: cloudflavor-io-docs-crawl`).
pub const USER_AGENT: &str =
    "cloudflavor-io-docs-crawl/0.1 (+https://cloudflavor.io; local documentation indexer;      honours robots.txt)";

#[derive(Debug, Clone)]
pub struct Source {
    pub name: String,
    pub base_url: String,
    pub sitemap_url: Option<String>,
    pub include: String,
    pub exclude: Option<String>,
    pub max_pages: usize,
    pub delay_ms: u64,
}

pub struct RunOpts {
    pub source: Option<String>,
    pub max_pages: Option<usize>,
    /// only sources whose `last_run` is older than this many hours
    pub due_hours: Option<u64>,
    /// 0 = process every due source in one pass
    pub limit_sources: usize,
}

#[derive(Debug, Default)]
pub struct RunStats {
    pub sources: usize,
    pub discovered: usize,
    pub fetched: usize,
    pub changed: usize,
    pub unchanged: usize,
    pub errors: usize,
}

pub fn add(
    conn: &Connection,
    name: &str,
    base: &str,
    sitemap: Option<&str>,
    include: &str,
    exclude: Option<&str>,
    max_pages: usize,
    delay_ms: u64,
) -> Result<()> {
    conn.execute(
        "insert or replace into crawl_sources
           (name, base_url, sitemap_url, include, exclude, max_pages, delay_ms)
         values (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            name,
            base,
            sitemap,
            include,
            exclude,
            max_pages as i64,
            delay_ms as i64
        ],
    )?;
    Ok(())
}

pub fn sources(conn: &Connection) -> Result<Vec<Source>> {
    let mut stmt = conn.prepare(
        "select name, base_url, sitemap_url, include, exclude, max_pages, delay_ms
           from crawl_sources order by name",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(Source {
            name: r.get(0)?,
            base_url: r.get(1)?,
            sitemap_url: r.get(2)?,
            include: r.get(3)?,
            exclude: r.get(4)?,
            max_pages: r.get::<_, i64>(5)? as usize,
            delay_ms: r.get::<_, i64>(6)? as u64,
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

/// One crawl_sources row: name, base_url, last_run, discovered, fetched, changed.
pub type SourceStatus = (String, String, Option<String>, i64, i64, i64);

pub fn status(conn: &Connection) -> Result<Vec<SourceStatus>> {
    let mut stmt = conn.prepare(
        "select name, base_url, last_run, pages_discovered, pages_fetched, pages_changed
           from crawl_sources order by name",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            r.get(3)?,
            r.get(4)?,
            r.get(5)?,
        ))
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

/// What the last pass recorded for a source: `ok`, or the error text. A no-op crawl
/// and a failing one both leave the counters at their previous values, so this column
/// is the only signal that distinguishes them.
pub fn last_status(conn: &Connection, name: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "select last_status from crawl_sources where name = ?1",
            params![name],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten())
}

/// Hours since a `datetime('now')` stamp, for "is this source actually due?".
pub fn age_hours_from_stamp(stamp: &str) -> Option<f64> {
    chrono_like_age_hours(stamp)
}

pub fn remove(conn: &Connection, name: &str) -> Result<()> {
    conn.execute("delete from crawl_sources where name = ?1", params![name])?;
    Ok(())
}

pub fn run(conn: &mut Connection, opts: &RunOpts) -> Result<RunStats> {
    let all = sources(conn)?;
    if all.is_empty() {
        bail!("no crawl sources; add one with `aemon crawl add <name> <base-url>`");
    }
    let mut selected: Vec<Source> = all
        .into_iter()
        .filter(|s| opts.source.as_deref().is_none_or(|n| n == s.name))
        .collect();

    if let Some(hours) = opts.due_hours {
        selected.retain(|s| {
            let last: Option<String> = conn
                .query_row(
                    "select last_run from crawl_sources where name = ?1",
                    params![s.name],
                    |r| r.get(0),
                )
                .optional()
                .ok()
                .flatten();
            match last {
                None => true,
                Some(ts) => chrono_like_age_hours(&ts).is_none_or(|a| a >= hours as f64),
            }
        });
    }
    if opts.limit_sources > 0 {
        selected.truncate(opts.limit_sources);
    }
    if selected.is_empty() {
        return Ok(RunStats::default());
    }

    let mut stats = RunStats::default();
    for src in &selected {
        match crawl_source(conn, src, opts.max_pages.unwrap_or(src.max_pages)) {
            Ok((seen, fetched, changed)) => {
                stats.sources += 1;
                stats.discovered += seen;
                stats.fetched += fetched;
                stats.changed += changed;
                stats.unchanged += fetched.saturating_sub(changed);
                conn.execute(
                    "update crawl_sources
                        set last_run = datetime('now'), last_status = 'ok',
                            pages_discovered = ?2, pages_fetched = ?3, pages_changed = ?4
                      where name = ?1",
                    params![src.name, seen as i64, fetched as i64, changed as i64],
                )?;
            }
            Err(e) => {
                stats.errors += 1;
                eprintln!("{}: {e:#}", src.name);
                conn.execute(
                    "update crawl_sources set last_run = datetime('now'), last_status = ?2
                      where name = ?1",
                    params![src.name, format!("{e:#}")],
                )?;
            }
        }
    }
    Ok(stats)
}

fn crawl_source(
    conn: &mut Connection,
    src: &Source,
    max_pages: usize,
) -> Result<(usize, usize, usize)> {
    let client = reqwest::blocking::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_mins(1))
        .build()?;

    let rules = robots_for(&client, &src.base_url);
    let mut urls = discover(&client, src)?;
    urls.retain(|u| allowed(u, src, &rules) && !is_landing(u, src));
    urls.sort();
    urls.dedup();
    let discovered = urls.len();

    // Repeated runs must make progress: crawl URLs we have never seen before the
    // ones already indexed, and prefer deep pages over section roots.
    let seen_urls: HashSet<String> = {
        let mut stmt = conn.prepare("select url from crawl_pages where source = ?1")?;
        let rows = stmt.query_map(params![src.name], |r| r.get::<_, String>(0))?;
        rows.filter_map(std::result::Result::ok).collect()
    };
    urls.sort_by_key(|u| {
        let unseen = !seen_urls.contains(u);
        let depth = u.matches('/').count();
        (!unseen, std::cmp::Reverse(depth))
    });
    urls.truncate(max_pages);
    if urls.is_empty() {
        // Two different failures look identical here, and the old message blamed the
        // sitemap for both. `--max-pages 0` (or a source stored with max_pages = 0)
        // empties a perfectly good discovery list; only an empty `discovered` means
        // the sitemap really is missing.
        if discovered > 0 {
            bail!(
                "{discovered} urls discovered but 0 selected: max_pages is {max_pages} (try --max-pages N)"
            );
        }
        bail!("no URLs discovered (sitemap missing? try --sitemap)");
    }

    // make sure the corpus exists
    let doc_id = ensure_corpus(conn, src)?;
    let delay = Duration::from_millis(src.delay_ms.max(rules.crawl_delay_ms.unwrap_or(0)));
    let mut fetched = 0usize;
    let mut changed = 0usize;

    for url in &urls {
        let (etag, last_mod): (Option<String>, Option<String>) = conn
            .query_row(
                "select etag, last_modified from crawl_pages where url = ?1",
                params![url],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .unwrap_or((None, None));

        let mut req = client.get(url);
        if let Some(e) = &etag {
            req = req.header("If-None-Match", e);
        }
        if let Some(l) = &last_mod {
            req = req.header("If-Modified-Since", l);
        }
        let resp = match req.send() {
            Ok(r) => r,
            Err(e) => {
                eprintln!("  {url}: {e}");
                std::thread::sleep(delay);
                continue;
            }
        };

        if resp.status().as_u16() == 304 {
            std::thread::sleep(delay);
            continue;
        }
        if !resp.status().is_success() {
            std::thread::sleep(delay);
            continue;
        }
        let new_etag = resp
            .headers()
            .get("etag")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let new_lm = resp
            .headers()
            .get("last-modified")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let body = resp.text().unwrap_or_default();
        std::thread::sleep(delay);
        fetched += 1;

        if body.is_empty() || !body.contains('<') {
            continue;
        }
        let hash = fnv(&body);
        let previous: Option<String> = conn
            .query_row(
                "select content_hash from crawl_pages where url = ?1",
                params![url],
                |r| r.get(0),
            )
            .optional()?;
        if previous.as_deref() == Some(hash.as_str()) {
            continue;
        }

        // replace this page: cascading delete keeps the FTS index consistent
        let rel = url
            .trim_start_matches(&src.base_url)
            .trim_start_matches('/')
            .to_string();
        let rel = if rel.is_empty() {
            "index".to_string()
        } else {
            rel
        };
        conn.execute(
            "delete from pages where doc_id = ?1 and path = ?2",
            params![doc_id, rel],
        )?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let title = first_title(&body).unwrap_or_else(|| rel.clone());
        let inserted = ingest::ingest_page(&tx, doc_id, &rel, &title, "page", &body, 1400)?;
        tx.commit()?;

        conn.execute(
            "insert or replace into crawl_pages
               (url, source, etag, last_modified, content_hash, status, fetched_at)
             values (?1, ?2, ?3, ?4, ?5, ?6, datetime('now'))",
            params![url, src.name, new_etag, new_lm, hash, 200],
        )?;
        if inserted.is_some() {
            changed += 1;
        }
    }
    Ok((discovered, fetched, changed))
}

fn ensure_corpus(conn: &Connection, src: &Source) -> Result<i64> {
    if let Ok(id) = store::doc_id(conn, &src.name) {
        return Ok(id);
    }
    store::insert_doc(
        conn,
        &store::NewDoc {
            name: &src.name,
            library: Some(&src.name),
            version: None,
            release: None,
            kind: "crawl",
            source: &src.base_url,
        },
    )
}

// ---------------------------------------------------------------------------
// discovery
// ---------------------------------------------------------------------------

fn discover(client: &reqwest::blocking::Client, src: &Source) -> Result<Vec<String>> {
    let base = src.base_url.trim_end_matches('/');
    let mut candidates: Vec<String> = Vec::new();
    if let Some(u) = &src.sitemap_url {
        candidates.push(u.clone());
    }
    candidates.push(format!("{base}/sitemap.xml"));
    // robots.txt often advertises the real sitemap(s)
    if let Ok(robots) = get_text(client, &format!("{base}/robots.txt")) {
        for line in robots.lines() {
            let l = line.trim();
            if let Some(rest) = l
                .strip_prefix("Sitemap:")
                .or_else(|| l.strip_prefix("sitemap:"))
            {
                let u = rest.trim();
                if u.starts_with("http") {
                    candidates.push(u.to_string());
                }
            }
        }
    }
    candidates.push(format!("{base}/sitemap_index.xml"));
    candidates.push(format!("{base}/sitemap-0.xml"));

    let mut urls = Vec::new();
    for c in &candidates {
        if let Ok(body) = get_text(client, c) {
            let before = urls.len();
            collect_sitemap(client, &body, &mut urls, 0);
            if urls.len() > before {
                eprintln!("  sitemap: {c} ({} urls)", urls.len() - before);
                break;
            }
        }
    }

    if urls.is_empty() {
        // last resort: walk links from the landing page, one level deep
        if let Ok(body) = get_text(client, base) {
            let mut frontier = extract_links(&body, base);
            let mut seen: HashSet<String> = frontier.iter().cloned().collect();
            urls.append(&mut frontier);
            for page in urls.clone().into_iter().take(40) {
                if let Ok(html) = get_text(client, &page) {
                    for link in extract_links(&html, base) {
                        if seen.insert(link.clone()) {
                            urls.push(link);
                        }
                    }
                }
            }
        }
    }
    if urls.is_empty() {
        bail!("could not discover any URLs for {}", src.base_url);
    }
    Ok(urls)
}

fn collect_sitemap(
    client: &reqwest::blocking::Client,
    body: &str,
    out: &mut Vec<String>,
    depth: usize,
) {
    if depth > 2 {
        return;
    }
    let is_index = body.contains("<sitemapindex");
    for loc in extract_locs(body) {
        if is_index {
            if let Ok(child) = get_text(client, &loc) {
                collect_sitemap(client, &child, out, depth + 1);
            }
        } else {
            out.push(loc);
        }
    }
}

fn extract_locs(xml: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<loc>") {
        let after = &rest[start + 5..];
        let Some(end) = after.find("</loc>") else {
            break;
        };
        let loc = after[..end].trim();
        if loc.starts_with("http") {
            out.push(loc.to_string());
        }
        rest = &after[end + 6..];
    }
    out
}

fn extract_links(html: &str, base: &str) -> Vec<String> {
    let mut out = Vec::new();
    let lower = html.to_ascii_lowercase();
    let mut idx = 0usize;
    while let Some(href_pos) = lower[idx..].find("href=\"") {
        let start = idx + href_pos + 6;
        let Some(end) = lower[start..].find('"') else {
            break;
        };
        let href = &html[start..start + end];
        if !href.contains('#') && !href.starts_with("mailto:") {
            let abs = if href.starts_with("http") {
                href.to_string()
            } else if href.starts_with('/') {
                format!("{}{}", base.trim_end_matches('/'), href)
            } else {
                format!("{}/{}", base.trim_end_matches('/'), href)
            };
            out.push(abs);
        }
        idx = start + end;
    }
    out
}

fn first_title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    for tag in ["<h1", "<title"] {
        if let Some(at) = lower.find(tag) {
            let open_end = at + lower[at..].find('>')? + 1;
            let close_tag = if tag == "<h1" { "</h1>" } else { "</title>" };
            let close = open_end + lower[open_end..].find(close_tag)?;
            let text = &html[open_end..close];
            let clean = text.split('<').next().unwrap_or(text).trim();
            if !clean.is_empty() {
                return Some(clean.to_string());
            }
        }
    }
    None
}

fn get_text(client: &reqwest::blocking::Client, url: &str) -> Result<String> {
    let resp = client
        .get(url)
        .send()
        .with_context(|| format!("GET {url}"))?;
    if !resp.status().is_success() {
        bail!("GET {url} -> HTTP {}", resp.status());
    }
    Ok(resp.text()?)
}

// ---------------------------------------------------------------------------
// politeness
// ---------------------------------------------------------------------------

/// Path component of a URL, so an include filter works even when a sitemap
/// points at a different host than the one given on the command line
/// (`docs.pydantic.dev/sitemap.xml` lists `pydantic.dev/docs/...`).
fn path_of(url: &str) -> &str {
    let after_scheme = url.split_once("://").map_or(url, |x| x.1);
    match after_scheme.find('/') {
        Some(i) => &after_scheme[i..],
        None => "/",
    }
}

/// Landing pages are mostly navigation; the documentation is under them.
fn is_landing(url: &str, src: &Source) -> bool {
    let path = path_of(url).trim_end_matches('/');
    let include = src.include.trim_end_matches('/');
    path.is_empty() || (include != "/" && !include.is_empty() && path == include)
}

fn allowed(url: &str, src: &Source, robots: &Robots) -> bool {
    let path = path_of(url);
    if !src.include.is_empty() && !path.starts_with(&src.include) {
        return false;
    }
    if let Some(ex) = &src.exclude {
        if !ex.is_empty() && path.starts_with(ex) {
            return false;
        }
    }
    robots.allows(path)
}

/// RFC 9309 matching: the longest matching Allow/Disallow rule wins, ties go to Allow.
#[derive(Default, Debug)]
pub struct Robots {
    rules: Vec<(String, bool)>, // (path prefix, is_allow)
    pub crawl_delay_ms: Option<u64>,
}

impl Robots {
    fn allows(&self, path: &str) -> bool {
        let mut best: Option<(usize, bool)> = None;
        for (prefix, allow) in &self.rules {
            if path.starts_with(prefix.as_str()) {
                let len = prefix.len();
                match best {
                    Some((best_len, _best_allow)) if len < best_len => {}
                    Some((best_len, best_allow)) if len == best_len => {
                        if *allow && !best_allow {
                            best = Some((len, true));
                        }
                    }
                    _ => best = Some((len, *allow)),
                }
            }
        }
        best.is_none_or(|(_, allow)| allow)
    }
}

fn robots_for(client: &reqwest::blocking::Client, base: &str) -> Robots {
    let url = format!("{}/robots.txt", base.trim_end_matches('/'));
    let Ok(text) = get_text(client, &url) else {
        return Robots::default();
    };
    let mut robots = Robots::default();
    let mut applies = false;
    let mut in_agent_block = false;
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            in_agent_block = false;
            continue;
        }
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim();
        match key.as_str() {
            "user-agent" => {
                // a new User-agent line starts a new group; our own name wins,
                // otherwise the wildcard group applies
                if !in_agent_block {
                    applies = false;
                    in_agent_block = true;
                }
                let ua = val.to_ascii_lowercase();
                if val == "*" || ua.contains("cloudflavor-io-docs-crawl") {
                    applies = true;
                }
            }
            "disallow" => {
                in_agent_block = false;
                if applies && !val.is_empty() {
                    robots.rules.push((val.to_string(), false));
                }
            }
            "allow" => {
                in_agent_block = false;
                if applies && !val.is_empty() {
                    robots.rules.push((val.to_string(), true));
                }
            }
            "crawl-delay" => {
                in_agent_block = false;
                if applies {
                    if let Ok(secs) = val.parse::<f64>() {
                        robots.crawl_delay_ms = Some((secs * 1000.0) as u64);
                    }
                }
            }
            _ => {}
        }
    }
    if !robots.rules.is_empty() || robots.crawl_delay_ms.is_some() {
        eprintln!(
            "  robots: {} rules{}",
            robots.rules.len(),
            robots
                .crawl_delay_ms
                .map(|d| format!(", crawl-delay {d}ms"))
                .unwrap_or_default()
        );
    }
    robots
}

fn fnv(s: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x1000_0000_01b3);
    }
    format!("{h:016x}")
}

/// Age of an `SQLite` `datetime('now')` timestamp in hours.
fn chrono_like_age_hours(ts: &str) -> Option<f64> {
    // "YYYY-MM-DD HH:MM:SS" in UTC
    let (date, time) = ts.split_once(' ')?;
    let mut d = date.split('-');
    let (y, m, day): (i64, i64, i64) = (
        d.next()?.parse().ok()?,
        d.next()?.parse().ok()?,
        d.next()?.parse().ok()?,
    );
    let mut t = time.split(':');
    let (hh, mm, ss): (i64, i64, i64) = (
        t.next()?.parse().ok()?,
        t.next()?.parse().ok()?,
        t.next()?.parse().ok()?,
    );
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs() as i64;
    let stamp = days_from_civil(y, m, day) * 86_400 + hh * 3600 + mm * 60 + ss;
    Some((now - stamp) as f64 / 3600.0)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_locs() {
        let xml =
            "<urlset><url><loc>https://a/b</loc></url><url><loc>https://a/c</loc></url></urlset>";
        assert_eq!(extract_locs(xml), vec!["https://a/b", "https://a/c"]);
    }

    #[test]
    fn longest_match_wins() {
        let robots = Robots {
            rules: vec![
                ("/docs".to_string(), false),
                ("/docs/public".to_string(), true),
            ],
            crawl_delay_ms: None,
        };
        assert!(robots.allows("/docs/public/a"));
        assert!(!robots.allows("/docs/private/a"));
        let open = Robots::default();
        assert!(
            open.allows("/anything"),
            "no rules means everything is allowed"
        );
    }

    #[test]
    fn respects_include_and_robots() {
        let src = Source {
            name: "x".into(),
            base_url: "https://a".into(),
            sitemap_url: None,
            include: "/docs".into(),
            exclude: None,
            max_pages: 10,
            delay_ms: 0,
        };
        let robots = Robots {
            rules: vec![("/docs/private".to_string(), false)],
            crawl_delay_ms: None,
        };
        assert!(allowed("https://a/docs/one", &src, &robots));
        assert!(!allowed("https://a/blog/one", &src, &robots));
        // sitemap on another host, same path filter
        assert!(allowed("https://other.example/docs/two", &src, &robots));
        assert!(!allowed("https://a/docs/private/x", &src, &robots));
    }

    #[test]
    fn due_threshold_is_not_off_by_jitter() {
        // The deadlock this fixes: a successful crawl stamps last_run = now, so the age
        // measured at the next fire is the timer period minus that run's own jitter. With
        // --due-hours equal to the period nothing is ever due, and every scheduled pass
        // exits "0 sources, 0 fetched" while still reporting success.
        // Real numbers from the incident: the unit fired at 2026-11-13 08:36:15 UTC; the
        // oldest source was last crawled 2026-11-11 18:07:57 UTC.
        let fire = "2026-11-13 08:36:15";
        let oldest = "2026-11-11 18:07:57";
        // chrono_like_age_hours returns "how long ago", so subtracting in this order
        // yields (oldest's age - fire's age) = fire_time - oldest_time = the source's
        // age at the moment the unit fired. Reversing the operands flips the sign.
        let age = chrono_like_age_hours(oldest).unwrap() - chrono_like_age_hours(fire).unwrap();
        assert!((age - 38.47).abs() < 0.02, "unexpected age {age:.2}");

        // The shipped --due-hours (12) selects it; the old one (48) never could have.
        assert!(age >= 12.0, "--due-hours 12 must select a 38 h old source");
        assert!(
            age < 48.0,
            "--due-hours 48 skipped a source this fresh, forever"
        );
    }

    #[test]
    fn age_of_a_future_stamp_is_negative() {
        // Selection uses `age >= due_hours`, so a stamp in the future reads as negative
        // and is correctly treated as not due rather than wrapping into a huge age.
        let future = chrono_like_age_hours("2999-01-01 00:00:00").unwrap();
        assert!(
            future < 0.0,
            "future stamp must read negative, got {future:.0}"
        );
    }

    #[test]
    fn unparsable_timestamp_is_not_silently_due() {
        // The filter keeps sources whose age cannot be parsed (`is_none_or(true)`), which
        // is the safe direction: a corrupt stamp gets re-crawled, never skipped.
        assert!(chrono_like_age_hours("not-a-timestamp").is_none());
    }
}

# aemon

**Current release: `0.2.0`** — remote client/server, named model roles, scheduled crawler, provenance and licence tracking.

Local documentation corpus for coding agents: 956 versioned documentations, 347 libraries,
7.6 M chunks in one SQLite file, queried in ~10 ms, with a decision model that picks the
library and a crawler that keeps sources current without spending tokens.

Extracts developer docsets (Dash/Zeal format) into a **single local SQLite file** with an FTS5 index. No server, no API key, no tokens spent.

```
aemon devdocs add --all            # 842 versioned corpora (~4 GB)
aemon crate serde@0.9              # rustdoc JSON from docs.rs
aemon add bash                     # Dash/Zeal docset

aemon resolve "connection pool exhausted"      # which library is this?
aemon search "select_related" -l django         # BM25 + kind/title/exact re-score
aemon search "why is my build slow" --rerank    # expand + listwise rerank
aemon enrich -d django~6.1 --limit 200          # LLM summaries, indexed in FTS
aemon audit                                     # corpus shape for LLM consumption
aemon compact --dedupe --vacuum                 # junk/dup clean-up + FTS rebuild
```

## Crawling (no model, runs on a timer)

```bash
aemon crawl add hono-docs https://hono.dev --include /docs --max-pages 250
aemon crawl run --due-hours 12 --limit-sources 6     # one scheduled pass
aemon crawl status
```

A crawl is HTTP + html2text + FTS inserts — **no model, no tokens**. That is the point:
the model is spent when you ask a question; the crawler runs on a timer.

- **Discovery**: an explicit sitemap, `<base>/sitemap.xml`, `Sitemap:` lines in
  `robots.txt`, `/sitemap_index.xml`, `/sitemap-0.xml` (sitemap indexes are followed two
  levels), and finally a one-level link walk. Real numbers: kubernetes.io 6,958 URLs,
  docs.astro.build 5,992, pydantic 2,004, helm.sh 497.
- **Politeness**: `robots.txt` Disallow rules honoured, one request per source at a time,
  configurable delay (default 250 ms), descriptive User-Agent.
- **Incremental**: `ETag` / `If-Modified-Since` plus a content hash. An unchanged pass
  costs one 304 per page and writes nothing (measured: 30 fetched, **0 changed**).
- **Progress across runs**: unseen URLs are crawled before already-indexed ones, deepest
  pages first, so a repeated `--max-pages 50` pass keeps extending the corpus instead of
  re-walking the top of the site.

Scheduling is in `deploy/`: `aemon-crawl.service`
(`crawl run --due-hours 12 --all-due --max-pages 400`, oneshot, `Nice=10`, idle IO) and
`aemon-crawl.timer` (daily at 09:17 ± 30 min). `--all-due` matters: with
a fixed `--limit-sources` a 20-source list took a week to cycle, so "every 48 hours" was
only a floor. `--due-hours` is enforced inside the crawler, so a duplicated or manual run
does nothing — but it must stay **strictly below the timer's period**. A successful crawl
stamps `last_run = now`, so when `--due-hours` equals the period every fire finds sources
only as old as the period minus that run's jitter, nothing clears the threshold, and the
pass exits `0 sources, 0 fetched` in milliseconds while looking green. The shipped pair is
daily + 12 h, which refreshes each source at most once a day. Enable with
`systemctl --user link $PWD/deploy/*.service $PWD/deploy/*.timer && systemctl --user enable --now aemon-crawl.timer`.

## The decider (`--auto`)

`aemon search "..." --auto` makes one model call that returns a *plan*: which libraries
the question is about (a preference boost, not a filter), whether the anchor index is
useful, whether to expand the query, whether to rerank, and how wide the candidate pool
should be. It sees the **whole library catalog** (not a BM25 shortlist — a 10-name shortlist is how
"trap errors on exit" chose perl and erlang) plus your `~/.config/aemon/stack`
(`$AEMON_STACK`), a list of libraries you actually work with:

```
rust
python
bash
go
typescript
sqlite
postgresql
docker
```

That stack is a *preference*, never a filter, so a wrong guess cannot hide the right
answer. The plan's first library gets a 2.2× relevance boost, alternates 1.5×/1.25×.

Decisions are cached under a key that includes the query, the catalog size and the stack,
so ingesting a library or editing the stack invalidates it.

Measured on `eval/decider.py` (39 question-shaped queries, no hints):

| | before catalog+stack | after |
|---|---|---|
| expected library in the plan | 26/39 (66 %) | **37/39 (94 %)** |
| expected library as first choice | 24/39 (61 %) | **32/39 (82 %)** |
| winning hit from the expected library | 27/39 (69 %) | **30/39 (76 %)** |

`aemon resolve --auto "<question>"` asks the same model directly when you only want the
shortlist.

```
$ aemon search "why is my docker build slow" --auto
plan: libraries=[docker] intent=concept symbols=false expand=true rerank=true candidates=60
      — Task/diagnostic question about slow docker builds; concept search with expansion and reranking.
```

The same client classifies chunks at ingest time (`aemon prune -d <corpus>`): `content`,
`example`, `nav`, `boilerplate`. Non-content chunks are deleted. Labels are cached in
`prune_state`; a truncated or unparsable answer means *keep*, never delete.

## Consumption: outline -> get

Search is not the only interface. The pattern that keeps token use sane:

```
$ aemon outline "select_related prefetch_related" -d django~6.1
  481666  django  Guides       440  Use `QuerySet.select_related()` and `prefetch_related()`
  479750  django  django.db.models  1414  `prefetch_related(*lookups)`
$ aemon get 481666 --budget 2000
```

`outline` is ~40 tokens per candidate, so the caller picks; `get` returns the **expanded
section** (the hit plus the rest of its page around it, labelled with `###` when it crosses
into the next item), which is what actually answers the question. `search --md` does the
same expansion inline (`--no-expand` disables it).

## Remote access and authentication

Local queries need no login. For remote queries, SSH uses your existing SSH keys.
The HTTP server requires a shared random token; it will not start without one.
The HTTP client reads the token automatically, so your normal search commands stay
the same. Store it in the private file `~/.config/aemon/token` on both machines,
or configure `AEMON_API_TOKEN_FILE` / `AEMON_API_TOKEN` through your secret manager.
Use HTTPS for network access; plain HTTP is allowed by the client only on loopback.
See [HTTP authentication setup](docs/JSON-API.md#http-transport).

For integrations using `--json`, results now have a consistent outer object that
names the command and database. For example, search results are in `result.hits`
rather than a bare array. This affects scripts that parse JSON, not ordinary CLI
usage. See the [JSON format and exit codes](docs/JSON-API.md).

## Ingestion quality

- `<pre>` blocks are marked before flattening and emitted as ``` fences; a fence is never
  split by the chunker, and a runaway fence is force-closed at 4,000 chars (an unclosed
  `<pre>` in generated HTML once produced a 1.2 MB chunk; the hard cap is 6,000).
- Unclosed `<table` no longer deletes the rest of the page. That bug reduced NumPy's
  89 KB *Broadcasting* page to 2 chunks; it now yields 12, and the page ranks first for
  "broadcasting rules".
- Chunks under 80 chars are dropped, duplicate bodies within a page are dropped,
  and `compact --dedupe` does the same across the whole corpus.

## Retrieval

Two stages, and only the first one is mandatory:

1. **BM25 over FTS5** with `tokenchars '_'` (so `max_connections`, `unwrap_or_else`,
   `sort_by` stay single tokens), then a heuristic re-score:
   `relevance = -bm25 × kind × title_coverage × symbol × exact × summary`
   * `kind`: Guide/Manual/Reference ×1.35, error FAQ/changelog/release notes ×0.55
   * `title_coverage`: fraction of query tokens present in the title
   * `exact`: 1.35× when the longest query token appears verbatim in the body
2. **Optional model rerank** (`--rerank`): the model first rewrites the question into
   3–5 keyword queries (lexical search cannot bridge "my build is slow" → "build cache"),
   the variant pools are merged, and one listwise call orders the top 12. Results are
   cached in `rerank_cache`, expansions in `expand_cache`.

Measured on `eval/queries.py` (15 queries, expected pages):

| mode | hit@1 | hit@3 | latency |
|---|---|---|---|
| BM25 + heuristics (`-d` given) | 13/15 (86%) | 13/15 (86%) | ~10 ms |
| + expansion + rerank (`-d` given) | 14/15 (93%) | 15/15 (100%) | 0.3–14 s (cached: 0.3 s) |
| `hint` (‑l given), 39 realistic queries | 23/39 (59 %) | 30/39 (77 %) | 0.2 s |
| `--rerank` + hint, same 39 | 30/39 (77 %) | 34/39 (87 %) | 5.6 s |
| `--auto`, no hint at all, same 39 | **32/39 (82 %)** | **36/39 (92 %)** | 0.6 s |
| `--auto` judged, 64 queries, 3 000-char context | — | **56/64 (88 %)** | 1.8 s |
| same, 1 400-char context | — | 55/64 (86 %) | — |
| same, 700-char context | — | 52/64 (81 %) | — |

**Context budget is a quality knob**: expanding each hit to ~3 000 characters lifted judged
quality from 81 % to 88 %. `search --md` and `get` default to 2 000; raise it rather than
lower it.

After the repo ingests (docker 20.10 -> docker-docs, serde attributes, ratatui split
crates) the same bench reads: `hint` 26/39 (67 %) / 33/39 (85 %), `--auto` 31/39 (79 %) /
**37/39 (95 %)**.

`n=15` is small: ±1 query is noise. Reranking therefore *fuses* with the lexical order
(reciprocal-rank, weight 0.8) instead of replacing it — an unguarded listwise rerank put
"Footnotes" first for the numpy query, and RRF would have kept it out of the top slot.

`--auto` reaches the right *answer* 15/15 but names the library the eval expects only 11/15:
several libraries document the same concept (Laravel also documents middleware ordering,
Varnish also documents `max_connections`). Without project context that ambiguity is
irreducible — which is why `aemon resolve` exists: an agent that knows its stack should
pass `-l`, and then hit@1 is 86–93 %.

## What is published, and what is not

**The corpus is not redistributed.** Extracted documentation text is a derivative of
other people's work, and a meaningful slice of it cannot be republished (Apple's terms
forbid it; MongoDB's docs are CC BY-NC-SA; 15 DevDocs docsets self-declare proprietary).

What *is* published is the recipe — `sources/` in this repository:

```
sources/sources.txt    975 corpora, one command each, with the licence that applies
sources/sources.json   the same, structured (kind, url, path, command, licence, chunks)
sources/rebuild.sh     the same as a runnable script (sh -n clean)
```

```bash
aemon sources                          # print the recipe
aemon sources --format json            # structured
aemon sources --redistributable-only   # only the 601 that may be republished with notice
```

Licences are harvested, not guessed: DevDocs attribution strings (MIT 212, BSD 175,
CC-BY 99, GPL 83, Apache-2.0 73, GFDL 53, CC-BY-SA 16, proprietary 15, unknown 102),
GitHub's licence API for repo sources, crates.io metadata for the 66 crates
(MIT OR Apache-2.0 mostly). Each line is tagged `free` / `check` / `avoid`.

So anyone can rebuild this corpus with `sh sources/rebuild.sh` — under their own legal
judgement, from the original sources — and nobody has to trust a 580 MB blob.

## Sources

| source | command | what it covers |
|---|---|---|
| DevDocs packages | `aemon devdocs add --all` | 834 versioned docsets across languages, DBs, servers |
| docs.rs rustdoc JSON | `aemon crate serde@0.9` | any Rust crate, exact version; facades follow their `-*` siblings |
| git repositories | `aemon repo docker/docs --path content` | docs that only exist in a repo (markdown or HTML) |
| `llms.txt` | `aemon llms https://nextjs.org/docs/llms.txt --name nextjs` | modern projects that publish LLM-ready docs (`-full` used automatically) |
| npm / PyPI README | `aemon pkg prisma` / `aemon pkg pydantic --lang pypi` | the registry long tail |
| Dash/Zeal docset | `aemon add <name>` | curated docsets outside DevDocs |
| **Apple Developer** | `aemon apple swiftui --pages 600` | walks the JSON API tree: declarations, prose, code listings, topic lists |

`aemon repo` uses a path-scoped sparse checkout, so `--path articles` on a 2 GB
repository only materialises the articles directory.

Currently loaded: 942 corpora / 333 libraries — 828 DevDocs, 33 docs.rs crates, 9 git repos
(docker, mongodb, kafka, grafana, prometheus, rust book, serde.rs, tldr x3, thiserror),
19 llms.txt sites (clickhouse 29 596 chunks, mongodb-docs 188 651, supabase 9 248,
nextjs 3 897, bun 2 730, pydantic 2 727, svelte, hono, prisma, trpc, vite, zod,
firebase, deno, drizzle, tanstack, shadcn, redis, graphql) and 3 registry READMEs. On top of that: azure-docs (197 k chunks), dotnet-docs (75 k),
bazel (62 k), vim help (7.4 k), mise, prometheus, swift-book, aws llms index, and Apple
Developer frameworks (foundation, swiftui, uikit, appkit) via the JSON API.

## Where the docs come from

A docset (the Dash/Zeal format, also what DevDocs-style tooling wraps) is:

```
<Rust>.docset/Contents/Resources/docSet.dsidx         SQLite: searchIndex(id, name, type, path)
<Rust>.docset/Contents/Resources/Documents/**/*.html  the actual documentation
```

`docSet.dsidx` contains **only symbol names and paths** — no prose. That is why a naive dsidx reader looks like a great "docs database" and then fails on any question not phrased as a symbol. aemon indexes both: symbol rows for exact lookups, page-body chunks for concept queries.

Feeds: `https://kapeli.com/feeds/<Feed>.tgz` (e.g. `Rust`, `Bash`, `Python_3`, `PostgreSQL`). Kapeli's catalog JSON (`/feeds/zzz/versions.json`) now 301s to the Dash product page, so names must be supplied — `aemon add rust` guesses `Rust`, and `--feed` overrides.

## Schema

The schema is **not** embedded in the binary: it lives in numbered files under
`migrations/`, applied in order by a `pragma user_version` runner (`src/migrations.rs`).
Adding a column = adding `migrations/0002_*.sql`, never editing shipped SQL.

```sql
-- migrations/0001_init.sql
docs(id, name unique, version, source, ingested_at)
pages(id, doc_id, path, title, kind)
entries(id, doc_id, page_id, title, kind, path, ord, body)
entries_fts  -- FTS5 external content over entries(body, title, kind), porter unicode61
```

`kind` is `page` for body chunks and `symbol:<Builtin|Function|Guide|Parameter|Variable|Word|...>` for searchIndex rows. `title` is the heading the chunk sits under, so results read like `Getting Started`, not like a filename.

Search ranks with `bm25(entries_fts, 1.0, 5.0, 1.0)` — body weight 1, title weight 5 — and retries with `OR` when the strict `AND` query returns nothing.

Chunking: `<h1>`–`<h6>` **and `<dt>`** are marked before HTML flattening, so chunks break on section boundaries first, then at ~1400 characters on paragraph boundaries. One chunk ≈ one topic, which is what makes the output usable as model context.

Two data-shape lessons from the real Bash docset (GNU Texinfo output — 0 headings, 300 `<dt>` terms, index tables everywhere):

- **`<dt>` is a section anchor.** Heading-only chunking labelled every chunk "overview".
- **`<table>` blocks are dropped before flattening.** html2text renders them as box-drawing art that costs tokens and contains no prose.
- Titles are cleaned of texinfo permalink/footnote artifacts (`6.6 Aliases[ ¶][6]` → `6.6 Aliases`).

## Storage

`docs(id, name unique, library, version, release, kind, source, ingested_at)`,
`pages(id, doc_id, path, title, kind)`,
`entries(id, doc_id, page_id, title, kind, path, ord, body, summary)`,
`entries_fts` (FTS5, external content, porter + unicode61 with `tokenchars '_'`),
`rerank_cache`, `expand_cache`, `enrich_state`. Migrations live in `migrations/`.

## Using the DB directly

```sql
-- top matches with highlighted snippets
select d.name, e.title, snippet(entries_fts, 0, '[', ']', '…', 20)
  from entries_fts join entries e on e.id = entries_fts.rowid
  join docs d on d.id = e.doc_id
 where entries_fts match 'borrow checker' limit 5;

-- every chunk of one page, in document order
select ord, title, body from entries where path = 'std/borrowck.html' order by ord;

-- symbol index only
select title, path from entries where kind like 'symbol:%' and title = 'sort_by';
```

## Corpus shape (LLM consumption)

`aemon audit`: 2.93 M chunks (p50 397 chars, p95 1445), **41 % contain code**, 577 k chunks
carry fenced code blocks, 0 % under 80 chars, no duplicate bodies, 1.75 G chars ≈ 437 M
tokens total in 4.7 GB.

## Providers

`--provider auto` tries, in order: `ollama` (`OLLAMA_API_KEY`, default
`deepseek-v4.1-flash`), `llama` (`LLAMA_BASE_URL`), `strata` (`127.0.0.1:8082`,
`PI_DELEGATE_STRATA_API_KEY`). Explicit: `ollama:kimi-k3`, `llama:qwen2.5-7b`,
`openai:<base-url>`. Keys come from the environment and are never logged.
Reasoning models that spend the whole budget on `reasoning` are retried once with a
4× budget before giving up.

## Filling gaps from git repositories

```bash
aemon repo docker/docs --path content --name docker-docs
aemon repo serde-rs/serde-rs.github.io --name serde-attrs
```

Shallow clone (cached under `~/.cache/aemon/repos`), sparse checkout, then markdown is
chunked by its own headings and HTML goes through the same extractor as DevDocs. Front
matter, MDX imports and Hugo shortcodes are stripped; generated HTML is skipped when the
markdown source with the same stem is present.

This closed two long-standing holes: Docker's DevDocs docset stopped at 20.10 (2021), and
serde's attribute reference only exists on serde.rs. The stale DevDocs Docker corpora were
removed afterwards, since current docs outrank them.

## Coverage guard

Out-of-corpus questions used to return *neighbours*: `trpc` → FastAPI middleware,
`kafka` → Vert.x. The decider now reports what it cannot cover:

```
$ aemon search "kafka consumer rebalance" --auto
COVERAGE GAP: no corpus for [kafka] — results below are neighbours, not docs for kafka
```

Facade crates (`clap`, `sqlx`) re-export everything from sibling crates; `aemon crate`
follows `<crate>-*` siblings once and files them under the same library, so `-l clap`
reaches `clap_derive`. A library may therefore own several corpora at the same version,
and the default "current version" filter keeps all of them.

## Known gaps

- **No embeddings endpoint** on the available providers, so "semantic" means
  expansion + rerank, not vector search.
- **Proc-macro crates** (e.g. `serde_derive`) ship rustdoc JSON with no docs, so
  attribute reference pages are missing; split crates (`ratatui` → `ratatui-core`,
  `ratatui-widgets`) need each sub-crate ingested.
- **Enrichment is expensive and does not pay for itself yet**: ~0.5 s/chunk with 8
  parallel calls. Summarising 100 chunks per library (1,321 chunks) lifted hit@1
  87 %→90 % but dropped judged quality 32/39→30/39, because only a fraction of the
  corpus was enriched and the summary column skewed ranking. Summaries are now
  display-only (bm25 weight 1.0, no heuristic boost) and `get`/`search` show them as
  a `>` line. Uniform enrichment of a whole library is the only version worth doing.
- **MCP server** (deliberately out of scope for now):  (`aemon mcp`), which is what would let an agent replace a
  hosted docs API entirely.

## Licence

Copyright 2026 CloudFlavor GmbH. Licensed under the Apache License, Version 2.0 — see
`LICENSE` and `NOTICE`.

The **documentation content is not distributed** with this software. `aemon` indexes it
locally under your own legal judgement; `sources/sources.json` records where each corpus
comes from and under which licence, and every corpus row keeps its own `license` and
`attribution` in the database. Third-party documentation remains the property of its
respective owners, and a meaningful slice (Apple's frameworks, MongoDB's CC BY-NC-SA docs,
the docsets that self-declare proprietary) must not be republished at all.

## Licence

Copyright 2026 CloudFlavor GmbH. Licensed under the Apache License, Version 2.0 — see
`LICENSE` and `NOTICE`.

The **documentation content is not distributed** with this software. `aemon` indexes it
locally under your own legal judgement; `sources/sources.json` records where each corpus
comes from and under which licence, and every corpus row keeps its own `license` and
`attribution` in the database.

## macOS (Apple Silicon)

`aarch64-apple-darwin` cannot be cross-built from Linux: the target needs Apple's SDK and
linker, and this crate compiles C (bundled SQLite, zstd), so a linker shim does not help.
Two supported routes:

```bash
# on the Mac, from a checkout — checks the toolchain, builds, ad-hoc signs, installs
sh scripts/install-macos.sh

# or take a prebuilt binary from a GitHub release once this repository is published
curl -LO https://github.com/cloudflavor/aemon/releases/download/v0.2.0/aemon-v0.2.0-aarch64-apple-darwin.tar.gz
tar -xzf aemon-*.tar.gz && xattr -d com.apple.quarantine aemon 2>/dev/null; ./aemon --version
```

`.github/workflows/release.yml` builds arm64 + x86_64 macOS, x86_64 glibc/musl and aarch64
Linux on a tag, ad-hoc signs the macOS binaries, and attaches tarballs plus checksums.
Notarisation (needed only for frictionless distribution) requires an Apple Developer
account and is not configured.

## Release pipeline

Two workflows, same structure, shell-only steps (no dependency on an action proxy):

| file | runner | targets |
|---|---|---|
| `.gitea/workflows/release.yml` | Forgejo: `macos` (Apple Silicon) + `tomis-ci` (this host) | `aarch64-apple-darwin`, `x86_64-unknown-linux-gnu` |
| `.github/workflows/release.yml` | GitHub: `macos-14` + `ubuntu-24.04` | both macOS arches, both Linux arches, musl |

Trigger: `git tag -s v0.2.1 && git push origin v0.2.1`.

The Forgejo instance currently advertises **one** runner, `ci-runner-macos` (labels
`tomis-ci`, `tomis-host`), so `build-macos` waits until a Darwin runner is registered:

```bash
# on the Mac
forgejo-runner register --no-interactive \
  --instance https://git.example.com --token <registration-token> \
  --name macbook --labels macos,darwin,arm64:host
forgejo-runner daemon --config config.yml     # or a launchd unit
```

`:host` means execute directly on the machine — required on Darwin, where there are no
Linux containers. macOS binaries are ad-hoc signed in the pipeline; notarisation needs an
Apple Developer account and is not configured, so downloaded builds need
`xattr -d com.apple.quarantine aemon`.

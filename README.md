# aemon

Local documentation corpus for coding agents. Versioned docs for hundreds of libraries,
one SQLite file with an FTS5 index, queried in ~10 ms — with a decision model that picks
the library and a crawler that keeps sources current **without spending tokens**.

- **Ingest**: DevDocs docsets, docs.rs rustdoc JSON, git repos, `llms.txt` sites, npm/PyPI
  READMEs, Dash/Zeal docsets, the Apple Developer JSON API — ~950 versioned corpora.
- **Query**: BM25 + heuristics, optional LLM rerank, an `--auto` decider that reads your
  stack and picks the library, and a coverage guard that says *no corpus for X* instead of
  serving neighbours.
- **Crawl**: register any docs site; a scheduled pass (HTTP + html2text, no model) keeps
  them current — sitemap discovery, robots.txt honoured, ETag/incremental, deepest pages
  first.
- **Consume**: `outline` → `get` with token budgets, `--json` for scripts, an MCP bridge
  under `deploy/aemon-mcp`, and direct SQL into the schema.

```sh
aemon devdocs add --all            # ~840 versioned corpora (~4 GB)
aemon crate serde@0.9              # rustdoc JSON from docs.rs
aemon search "select_related" -l django
aemon search "why is my build slow" --auto --rerank

aemon crawl add hono-docs https://hono.dev --include /docs --max-pages 250
aemon crawl run --due-hours 12 --limit-sources 6     # one scheduled pass
```

## Documentation

The full manual lives in **[docs/OVERVIEW.md](docs/OVERVIEW.md)**: ingestion quality
rules, the two-stage retrieval pipeline with measured numbers, the decider and its
evals, crawling internals and scheduling gotchas, the SQL schema, remote access and
authentication, the release pipeline, and the corpus redistribution policy.

Other docs: [JSON API](docs/JSON-API.md) · [HTTP auth](docs/JSON-API.md#http-transport) ·
[Linux cross-build CI](docs/CI-LINUX-CROSS.md) · [CI storage recovery](docs/CI-STORAGE.md) ·
[roadmap](ROADMAP.md) · [agent instructions](AGENTS.md).

## The corpus is not redistributed

What you get is the tool and the **recipe**: `sources/sources.txt` and
`sources/sources.json` list every corpus with its command and licence, so anyone can
rebuild the same corpus from the original sources under their own legal judgement.
Extracted documentation text is a derivative of other people's work; `aemon` indexes it
locally and records licence + attribution per corpus, and a meaningful slice (Apple's
frameworks, MongoDB's CC BY-NC-SA docs, docsets that self-declare proprietary) must not
be republished at all. See `NOTICE`.

## Licence

Copyright 2026 CloudFlavor GmbH. Apache License 2.0 — see [`LICENSE`](LICENSE) and
[`NOTICE`](NOTICE).

# Roadmap

## Open: the fetch → build → ingest split

Right now every source goes straight from bytes to SQLite. That works, but it makes
three things awkward: fetching an old version (docs.rs only publishes rustdoc JSON for
recent builds — `axum 0.8.x` yes, `0.7.x` no), noticing that a corpus did not change,
and re-indexing after a tokenizer change without touching the network.

The fix is an explicit intermediate:

```
source ──► fetch ──► ~/.cache/aemon/artifacts/<name>@<ver>/   (rustdoc json | worktree | llms | tarball)
                      │
                      ▼
                   build ──► ~/.cache/aemon/docsets/<name>@<ver>/
                                pages.ndjson.zst + entries.ndjson.zst + docset.json
                      │
                      ▼
                   ingest ──► SQLite + FTS + provenance
```

- **fetch**: per-kind resolver, cheapest known-good first. crate: docs.rs JSON → git
  checkout at tag `v<ver>` (then build). devdocs: versioned tarball → nearest version.
  repo: `--ref <tag>`. site: `llms-full.txt` → sitemap crawl.
- **build**: no-op copy for prebuilt artifacts; `cargo +nightly doc --output-format json`
  for a source checkout; markdown/HTML extraction for everything else. All of it
  produces the same `pages` + `entries` shape, which is also the export format.
- **ingest**: idempotent load; skip when the docset hash is unchanged.

Work: `docset.rs` (~120 lines), four builders behind one trait (~200), `fetch`/`build`/
`ingest` subcommands (~120), then port sources one at a time. Nothing here changes the
query path.

## Smaller items

- `aemon prune` / `enrich` are per-corpus and manual; enrichment measured as harmful when
  partial (see README), so it stays opt-in.
- Vim help is indexed as plain text; a tag-aware chunker would improve it.
- Apple coverage is depth-limited by `--pages`; SwiftUI alone is several thousand pages.
- DevDocs corpora with `unknown` licence (102) should be re-checked before any publishing.

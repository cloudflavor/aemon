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

## Install

Prebuilt binaries come from the [release page](https://github.com/cloudflavor/aemon/releases).
Each artifact is a tarball (glibc 2.17+ on Linux) beside a per-platform `sha256` file,
and every tarball contains `aemon`, `LICENSE` and `NOTICE`.

Apple Silicon only: macOS Intel is not published, and source builds cover it. Check the
assets list on the release page before advertising a platform, or follow
[docs/install.md](docs/install.md), which records what each tag actually contains.

| platform | artifact (0.5.0) |
|---|---|
| Linux x86_64 | `aemon-v0.5.0-x86_64-unknown-linux-gnu.tar.gz` |
| Linux aarch64 | `aemon-v0.5.0-aarch64-unknown-linux-gnu.tar.gz` |
| macOS Apple Silicon | `aemon-v0.5.0-aarch64-apple-darwin.dmg` and `.tar.gz` |

```bash
v=0.5.0   # the tag you are installing
curl -LO "https://github.com/cloudflavor/aemon/releases/download/v${v}/aemon-v${v}-x86_64-unknown-linux-gnu.tar.gz"
curl -LO "https://github.com/cloudflavor/aemon/releases/download/v${v}/aemon-x86_64-unknown-linux-gnu-checksums.txt"
sha256sum -c aemon-x86_64-unknown-linux-gnu-checksums.txt
tar -xzf "aemon-v${v}-x86_64-unknown-linux-gnu.tar.gz"
install -m755 aemon ~/.local/bin/
```

On macOS, open the DMG and drag `aemon` out. The 0.5.0 image is ad-hoc signed, not
notarized, so clear the quarantine bit once (`xattr -d com.apple.quarantine aemon`) or
approve it in System Settings → Privacy & Security. Building with `cargo install --path .`
or `sh scripts/install-macos.sh` gives the same ad-hoc signature.

From source, either route works. Needs a stable Rust toolchain plus a C toolchain for
the bundled SQLite and zstd:

```bash
cargo install --path .          # or: cargo build --release --locked
sh scripts/install-macos.sh     # on macOS: toolchain check, ad-hoc sign, install
```

First step after installing is `aemon doctor`, which reports the database location,
corpora, model provider and remote configuration. Details, including the configuration
files and uninstall: [docs/install.md](docs/install.md).

## Documentation

The full manual lives in **[docs/README.md](docs/README.md)**: ingestion quality
rules, the two-stage retrieval pipeline with measured numbers, the decider and its
evals, crawling internals and scheduling gotchas, the SQL schema, remote access and
authentication, the release pipeline, and the corpus redistribution policy.

Other docs: [JSON API](docs/json-api.md) · [HTTP auth](docs/json-api.md#http-transport) ·
[Linux cross-build CI](docs/ci-linux-cross.md) · [CI storage recovery](docs/ci-storage.md) ·
[changelog](CHANGELOG.md) · [releasing](docs/releasing.md) · [roadmap](ROADMAP.md) · [agent instructions](AGENTS.md).

## The corpus is not redistributed

What you get is the tool and the **recipe**: `sources/sources.txt` and
`sources/sources.json` list every corpus with its command and licence, so anyone can
rebuild the same corpus from the original sources under their own legal judgement
(`aemon sources --redistributable-only` narrows it to the 601 that permit republication
with notice).

Extracted documentation text is a derivative of other people's work; `aemon` indexes it
locally and records licence + attribution per corpus, and a meaningful slice (Apple's
frameworks, MongoDB's CC BY-NC-SA docs, docsets that self-declare proprietary) must not
be republished at all. See `NOTICE`.

## Licence

Copyright 2026 CloudFlavor GmbH. Apache License 2.0 — see [`LICENSE`](LICENSE) and
[`NOTICE`](NOTICE).

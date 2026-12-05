# aemon

A local documentation corpus for coding agents. Versioned documentation for hundreds of
libraries in one SQLite file with an FTS5 index, queried in about 10 ms, with a decision
model that picks the library and a crawler that keeps sources current without spending
tokens.

**[Documentation →](https://cloudflavor.io/aemon/)** · [Install](https://cloudflavor.io/aemon/docs/install/) ·
[Retrieval and the decider](https://cloudflavor.io/aemon/docs/retrieval/) ·
[JSON API](https://cloudflavor.io/aemon/docs/json-api/) ·
[Releases](https://github.com/cloudflavor/aemon/releases)

<img src="demo/aemon-search.gif" alt="A terminal session: aemon search with --auto picks Django, Diesel and Drizzle from the query, reranks the corpus candidates with a local model, and returns matching documentation snippets" width="880">

## Quick start

```sh
aemon devdocs add --all                            # build a corpus
aemon search "select_related" -l django
aemon search "why is my build slow" --auto
```

`aemon doctor` reports the database path, corpus size, model provider and remote
configuration of an installation.

## Install

Prebuilt archives for Linux and macOS Apple Silicon, with a `sha256` file beside each, are
on the [release page](https://github.com/cloudflavor/aemon/releases). Building from source
needs a stable Rust toolchain plus a C toolchain for the bundled SQLite and zstd:

```sh
cargo install --path .
```

Platform support and the verification steps: [install guide](https://cloudflavor.io/aemon/docs/install/).

## Documentation

The manual is published at **[cloudflavor.io/aemon](https://cloudflavor.io/aemon/)** and
authored in [`docs/`](docs/README.md). Start there rather than here: it covers ingestion
rules, the retrieval pipeline with measured numbers, the decider, crawling and scheduling,
the SQL schema, providers, the JSON API, and the release process.

Repository-level files that are not part of the manual: [CHANGELOG](CHANGELOG.md),
[ROADMAP](ROADMAP.md), [AGENTS](AGENTS.md), [LICENSE](LICENSE) and [NOTICE](NOTICE).

## Corpus licensing

The corpus itself is not redistributed. `sources/` records every corpus with its command
and licence so it can be rebuilt from the original sources; a meaningful slice must not be
republished at all. See [NOTICE](NOTICE) before redistributing extracted documentation.

## Licence

Copyright 2026 CloudFlavor GmbH. Apache License 2.0 — see [LICENSE](LICENSE) and
[NOTICE](NOTICE).

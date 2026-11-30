# aemon manual

One page per concern. Start with [install](install.md) and [overview](overview.md);
the rest are reference.

| page | what it answers |
|---|---|
| [overview](overview.md) | what aemon is, the three stages, quick start, what is and is not published |
| [install](install.md) | prebuilt binaries, checksums, macOS quarantine, building from source |
| [retrieval](retrieval.md) | BM25 scoring, rerank, the `--auto` decider, `outline` → `get`, coverage gaps, freshness |
| [ingestion](ingestion.md) | every source type, chunking and quality rules, corpus shape, enrichment economics |
| [crawling](crawling.md) | registering sites, discovery, politeness, incrementality, the systemd timer |
| [schema](schema.md) | migrations, tables, FTS5, direct SQL |
| [providers](providers.md) | model providers, roles, `~/.config/aemon/model.toml` |
| [JSON API](json-api.md) | the `--json` envelope, exit codes, HTTP transport, remote access, MCP bridge |
| [releasing](releasing.md) | release pipeline, platform matrix, macOS signing secrets, retry and retag rules |

Repository-internal notes live next to this manual but are not part of it:
[Linux cross-build CI](ci-linux-cross.md) and
[external build-storage recovery](ci-storage.md). Both encode failed CI runs; read
them before editing `.gitea/workflows/release.yml` or `scripts/ci/`.

## Conventions used here

- Commands are shown as you would type them; `$` prefixes only where output follows.
- Corpus names carry a version suffix when the source is versioned: `django~6.1`,
  `serde~0.9`. A bare name means "the current version of that library".
- Numbers are measured, not estimated; the page says on what.

## Regenerating the website copy

`docs/` is the source of truth for the product documentation on
<https://cloudflavor.io/aemon/>. `scripts/site-docs.py` renders the published subset
into the JSON document set that website consumes, so the two cannot drift silently:

```sh
python3 scripts/site-docs.py > aemon.json   # or --out <path>
```

The script fails when a published page links to one that is not published, which is
the usual way a manual acquires dangling links. Repository-internal notes are never
published.

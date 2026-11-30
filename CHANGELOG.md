# Changelog

Notable changes per release. Older release notes also live on the Forgejo release
page; this file is the in-repo record and follows [Keep a
Changelog](https://keepachangelog.com/en/1.1.0/) loosely, with versions in
[semver](https://semver.org/) order.

## Unreleased

Nothing yet.

## 0.5.0 — 2026-11-30

The open-source release. The repository, the binaries and the documentation are now
public, on GitHub and on <https://cloudflavor.io/aemon/>.

### Added

- **Developer ID signing, notarization and stapling** for the macOS builds
  (`scripts/macos-sign.sh`), published as a `.dmg` that carries the ticket. Configured
  through `AEMON_CODESIGN_IDENTITY`, `AEMON_P12_BASE64`, `AEMON_P12_PASSWORD` and the App
  Store Connect key trio; without them the pipeline ad-hoc signs exactly as before, and
  Apple Development / iPhone Distribution identities are refused rather than silently
  producing an artifact Gatekeeper will kill.
- **`aarch64-unknown-linux-gnu`** and **`x86_64-apple-darwin`** artifacts. Both Linux
  arches cross-compile on the macOS runner through the same zig recipe; the Intel
  macOS build is a `rustup target add` cross-build on the Apple Silicon runner.
- A **split manual** under `docs/`: overview, install, retrieval, ingestion, crawling,
  schema, providers, the JSON API and releasing. It replaces the single
  `docs/OVERVIEW.md`, whose internal CI notes moved to `docs/ci-linux-cross.md` and
  `docs/ci-storage.md`.
- `scripts/site-docs.py` renders the published subset of `docs/` into the document set
  the website consumes, and fails on a link to an unpublished page. The site copy can no
  longer drift from the manual.
- An **Install** section in the README, with a platform table, checksum verification and
  version-pinned download URLs.
- crates.io metadata: `repository`, `keywords`, `categories`. `.gitea/` and
  `scripts/ci/` are excluded from the packaged crate, which otherwise shipped the
  mirror's scrub rules — i.e. the private hostnames they exist to remove.

### Fixed

- **Release artifacts ship their licence.** Each tarball contains `LICENSE` and
  `NOTICE` next to the binary, as Apache-2.0 §4 requires for binary redistribution.
- **The GitHub mirror can actually publish.** `mirror.yml` installed
  `git-filter-repo` with `pip install --user`, which dies under PEP 668
  (`externally-managed-environment`) on the runner image, so every mirror run failed
  before its first push. It now uses a throwaway venv with a
  `--break-system-packages` fallback.
- **The scrub covers commit messages.** `--replace-text` rewrites file contents only;
  the gate was still finding owner paths and CI host names in commit bodies. The scrub
  now also runs `--replace-message`.
- **Assets cannot reach GitHub before the scrubbed tag does.** `publish-github` used to
  push the release tag itself, bypassing the mirror's scrub and gate. It no longer pushes
  refs; it waits for `mirror.yml` to publish the tag and fails if it never appears.
- **GitHub release notes are copied, and sanitised.** The mirror release used to be
  created title-only. The Forgejo body is now copied with internal self-links rewritten
  to `github.com`, and private hostnames rewritten or dropped.
- **The ELF gate checks the architecture**, not just the magic: an x86_64 build can no
  longer be uploaded under an aarch64 name.
- The MCP bridge reports the installed binary's version instead of a hardcoded string,
  so `serverInfo` cannot go stale.

## 0.4.0 — 2026-11-13

### Changed

- **Breaking: bearer authentication is mandatory** on every HTTP endpoint, health
  checks included. The server refuses missing or invalid tokens. Token sources, in
  order: `AEMON_API_TOKEN`, `AEMON_API_TOKEN_FILE`, `~/.config/aemon/token`. Clients
  read it automatically; non-loopback connections must be HTTPS.
- **Breaking: `--json` output is wrapped** in a `cmd` / `db` / `result` envelope, so
  search hits live at `result.hits` rather than in a bare array.

### Added

- `--decider` override on `search` and `outline`; `outline --no-cache`.
- Freshness metadata and `fresh --check`, which exits 5 when the database is stale.
- Coverage-gap rows (`kind: "gap"`, `id: 0`) that say "no corpus for X" instead of
  serving neighbours. They are not documents and `get` refuses them.

### Fixed

- The crawl timer fired forever and crawled nothing; the due-window arithmetic is now
  pinned by a test against the real clock.
- Decision-cache entries keyed on model identity rather than a shared slot.
- Read-only RPC workers are bounded, with a 64 KiB request-body limit.
- Provider URLs: bare URLs and `/model-name` suffixes are no longer mangled.

## 0.3.0 — 2026-11-13

### Added

- Build and release pipeline for macOS (Apple Silicon) and Linux, with asset upload
  and a generated changelog.
- One-command macOS install script (`scripts/install-macos.sh`).
- `aemon remote` defaults come from `~/.config/aemon/remote`; SSH arguments are
  shell-quoted.

### Fixed

- Release-asset purge uses a long-lived owner token, because the workflow token
  cannot delete assets it did not create.

## 0.2.0 — 2026-11-12

First public-shaped release: remote client/server, named model roles, scheduled
crawler, per-corpus provenance and licence tracking.

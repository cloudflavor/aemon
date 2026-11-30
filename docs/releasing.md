# Releasing

A release is one tag on the Forgejo repository. Everything else — assets, the GitHub
mirror, the website copy — is published by workflows from that tag.

## Version bump

1. `Cargo.toml`: `version`.
2. `CHANGELOG.md`: turn `## Unreleased` into `## <version> — YYYY-MM-DD` and open a new
   empty `## Unreleased` above it. Entries describe user-visible behaviour, in the
   vocabulary of the CLI.
3. `cargo build --locked` so `Cargo.lock` follows, then commit.
4. `git tag -s v<version> && git push origin v<version>`.

Pre-1.0, a new artifact or a new command is a minor bump; a fix-only tag is a patch.

## What a tag runs

| workflow | trigger | does |
|---|---|---|
| `release.yml` `build-linux` | tag `v*` | cross-builds both linux arches on the portable runner, attaches them to the Forgejo release, publishes them to GitHub |
| `release.yml` `build-macos` | tag `v*` | builds both macOS arches, signs/notarizes, attaches them, publishes them to GitHub |
| `mirror.yml` | push to `main`, any `v*` tag | re-scrubs history, gates it, force-pushes `main` and tags to GitHub |

Each build job publishes **its own** artifacts with `scripts/publish-github-release.sh`,
from the `dist/` it just produced. There is no separate publish job: an earlier design
had one, and it (a) re-downloaded every asset from Forgejo, which fails on a host whose
proxy serves only the API, and (b) depended on both build jobs, so an offline macOS
runner blocked the linux artifacts from reaching GitHub at all.

Nothing but `mirror.yml` pushes refs. The tag reaches GitHub only through it, after the
scrub gate passes; otherwise raw Forgejo history would go public. The publisher waits
for the tag to appear on the mirror before it uploads anything.

## Platform matrix

| artifact | built on | how |
|---|---|---|
| `aarch64-apple-darwin` (tarball + `.dmg`) | macOS runner | native build |
| `x86_64-apple-darwin` (tarball + `.dmg`) | macOS runner | `rustup target add` cross-build |
| `x86_64-unknown-linux-gnu` | macOS runner | zig cross-build, glibc 2.17 floor |
| `aarch64-unknown-linux-gnu` | macOS runner | same recipe, other triple |

Each tarball contains `aemon`, `LICENSE` and `NOTICE`; each platform gets a `sha256`
checksum file next to it. `scripts/release-assets.sh` refuses to upload a linux tarball
whose `ELF` `e_machine` does not match the architecture in its filename, so a
mis-labelled cross-build cannot reach a release.

The macOS artifacts need the `macos` runner label to be online; the linux lane and
both publish steps run on the always-available `tomis-ci` container. A tag pushed while
that machine is asleep still publishes the linux artifacts, and `build-macos` fails after
`timeout-minutes: 120` instead of waiting forever — an unbounded job holds the
workflow's concurrency group open and makes every later run of the tag queue behind it.

The zig wrappers, the runner's SIGPIPE-141 pipe hazard, the asset-purge rules and retag
hygiene live in [Linux cross-build CI](ci-linux-cross.md). Read it before editing
`release.yml` — several lines look redundant and each one encodes a failed run.

## macOS signing and notarization

`scripts/macos-sign.sh` signs, builds the DMG, notarizes and staples it. It needs a
**Developer ID Application** identity; Apple Development and iPhone Distribution
certificates are refused on purpose, because Gatekeeper rejects both and the artifact
would look signed while still being blocked.

Repository secrets:

| secret | purpose |
|---|---|
| `AEMON_CODESIGN_IDENTITY` | e.g. `Developer ID Application: Cloudflavor GmbH (TEAMID)` |
| `AEMON_P12_BASE64` | base64 of the `.p12` holding that identity and key |
| `AEMON_P12_PASSWORD` | its password |
| `AEMON_AC_KEY_ID`, `AEMON_AC_ISSUER`, `AEMON_AC_KEY_PATH` | App Store Connect API key for `notarytool` |

With none of them set the pipeline ad-hoc signs, logs a warning, and the release still
ships; downloads then need `xattr -d com.apple.quarantine`. A notarized DMG is the
artifact that carries a ticket, which is why the DMG exists and the tarball alone is not
the macOS story.

## Retrying one platform

The workflow accepts `tag` (an existing, never-moved tag) and `platform` (`all`,
`macos`, `linux`). Retry only the platform that failed, so the successful platform's
assets stay in place:

```sh
tea actions workflows dispatch release.yml --repo cloudflavor/<repo> \
  --ref main --input tag=v0.5.0 --input platform=macos
```

`publish-github` is gated on `!cancelled()`, not on both build jobs succeeding, so a
single-platform retry still publishes.

## After the release

- Confirm both destinations carry the same assets: four tarballs, two DMGs and four
  checksum files on Forgejo; the same set on the GitHub release.
- Install from the published URL as a user would, and run `aemon doctor`.
- If a tag was force-moved, delete the stale tags **and** their releases; a re-run
  duplicates every asset.
- Refresh the website copy: `python3 scripts/site-docs.py --out <path>` and open a PR
  against the site repository. The script refuses dangling links, so a moved page fails
  there instead of 404ing in production.

# Install

## Prebuilt binaries

Releases are published on the GitHub mirror and on the Forgejo instance. Take the
version from the [release page](https://github.com/cloudflavor/aemon/releases) — the
download URL carries it, so it cannot drift.

What a release actually contains varies by tag, so check the assets list rather than
assuming a platform:

| tag | Linux x86_64 | Linux aarch64 | macOS Apple Silicon |
|---|---|---|---|
| 0.5.0 | tarball + `sha256` | tarball + `sha256` | `.dmg`, tarball + `sha256` |
| 0.4.0 | tarball + `sha256` | not published | tarball + `sha256` |
| 0.3.0 | tarball + `sha256` | not published | tarball + `sha256` |

Apple Silicon only: macOS Intel has never been published, and source builds cover it.
0.5.0 is the first tag with a disk image — it was built separately after the tag's macOS
job found no runner, so its `.dmg` is ad-hoc signed rather than notarized. Later tags
produce one in the pipeline. The website install section mirrors this page.

Every tarball contains the binary plus `LICENSE` and `NOTICE`, which Apache-2.0 §4
requires for binary redistribution.

```sh
# Linux x86_64; substitute the tag you are installing
v=0.5.0
curl -LO "https://github.com/cloudflavor/aemon/releases/download/v${v}/aemon-v${v}-x86_64-unknown-linux-gnu.tar.gz"
curl -LO "https://github.com/cloudflavor/aemon/releases/download/v${v}/aemon-x86_64-unknown-linux-gnu-checksums.txt"
sha256sum -c aemon-x86_64-unknown-linux-gnu-checksums.txt
tar -xzf "aemon-v${v}-x86_64-unknown-linux-gnu.tar.gz"
install -m755 aemon ~/.local/bin/
```

Verify before installing: the checksum file covers the tarball beside it.

## macOS

Apple Silicon only; macOS Intel has no artifact. Download the `.dmg`, open it and drag
`aemon` out. Release images are ad-hoc signed rather than notarized — there is no
Developer ID identity in the pipeline yet — so macOS asks for approval on first run
unless a future release carries a stapled notarization ticket:

```sh
xattr -d com.apple.quarantine ~/.local/bin/aemon   # or: System Settings → Privacy & Security
```

Ad-hoc signing is also what a local `cargo build` produces; it is fine for your own
machine and not fine for redistribution.

## From source

Needs a stable Rust toolchain plus a C toolchain for the bundled SQLite and zstd:

```sh
cargo install --path .          # or: cargo build --release --locked
sh scripts/install-macos.sh     # macOS: toolchain check, ad-hoc sign, install
```

The crate ships without `.gitea/` and `scripts/ci/` (CI plumbing and runner-specific
recovery scripts); the corpus recipe (`sources/`, `docs/`) is included.

## First run

```sh
aemon doctor
```

`doctor` reports the database location (`~/.local/share/aemon/aemon.db` by default), the
number of corpora and libraries, the resolved model provider and the remote
configuration. Then build a corpus:

```sh
aemon devdocs add --all        # ~840 versioned corpora, ~4 GB
aemon crate serde@0.9          # one Rust crate, exact version
aemon audit                    # corpus shape, for LLM consumption
```

## Configuration files

All optional, all under `~/.config/aemon/`:

| file | purpose |
|---|---|
| `model.toml` | model providers and roles; see [providers](providers.md) |
| `stack` | libraries you work with, used as a preference by `--auto` (or `$AEMON_STACK`) |
| `remote` | default remote for `aemon --remote` (or `$AEMON_REMOTE`) |
| `token` | HTTP bearer token, mode 600; see [JSON API](json-api.md) |

## Uninstall

The binary is self-contained; the corpus lives in `~/.local/share/aemon/` and the
caches in `~/.cache/aemon/`. Delete those directories to free the space. Nothing
outside them and `~/.config/aemon/` is written.

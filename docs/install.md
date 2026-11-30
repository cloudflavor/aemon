# Install

## Prebuilt binaries

Releases are published on the GitHub mirror and on the Forgejo instance. Each release
carries one tarball per platform, a `.dmg` for each macOS platform, and a per-platform
`sha256` file.

> Until the repository is public, GitHub answers
> `/releases/download/<tag>/<file>` with **404 for everyone**, the owner included, and
> the release assets have to be fetched through the authenticated API:
> `gh release download v<version> -R cloudflavor/aemon`. The artifacts themselves are
> correct and their checksums verify; only the unauthenticated download route is gated
> by repository visibility.

| platform | artifact | minimum |
|---|---|---|
| Linux x86_64 | `aemon-<version>-x86_64-unknown-linux-gnu.tar.gz` | glibc 2.17 |
| Linux aarch64 | `aemon-<version>-aarch64-unknown-linux-gnu.tar.gz` | glibc 2.17 |
| macOS Apple Silicon | `aemon-<version>-aarch64-apple-darwin.dmg` | macOS 11 |
| macOS Intel | `aemon-<version>-x86_64-apple-darwin.dmg` | macOS 11 |

Every tarball and DMG contains the binary plus `LICENSE` and `NOTICE`, which Apache-2.0
§4 requires for binary redistribution. Take the version from the
[release page](https://github.com/cloudflavor/aemon/releases) — the download URL carries
it, so it cannot drift:

```sh
# Linux x86_64; substitute the tag you are installing
v=0.5.0
curl -LO "https://github.com/cloudflavor/aemon/releases/download/v${v}/aemon-v${v}-x86_64-unknown-linux-gnu.tar.gz"
curl -LO "https://github.com/cloudflavor/aemon/releases/download/v${v}/aemon-x86_64-unknown-linux-gnu-checksums.txt"
sha256sum -c aemon-x86_64-unknown-linux-gnu-checksums.txt
tar -xzf "aemon-v${v}-x86_64-unknown-linux-gnu.tar.gz"
install -m755 aemon ~/.local/bin/
```

Verify before installing: the checksum file covers the tarball and, on macOS, the DMG.

## macOS

Open the disk image and drag `aemon` out. The DMG is the artifact that can carry a
notarization ticket, so a notarized build runs without a Gatekeeper prompt. When no
Developer ID Application identity was configured for the release, the build is ad-hoc
signed instead and macOS asks for approval on first run:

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

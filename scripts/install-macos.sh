#!/bin/sh
# Build and install aemon on macOS (Apple Silicon or Intel), then point it at the
# database that lives on the corpus host. Run from the repository root:
#
#   sh scripts/install-macos.sh
#
# It does what a Homebrew formula would do, without a tap: check the toolchain, build a
# release binary, ad-hoc sign it (unsigned binaries are killed on arm64 macOS), install it
# into ~/.local/bin, and print the two settings the client needs.

set -eu

REMOTE_HOST="${AEMON_REMOTE_HOST:-builder@198.51.100.20}"
PREFIX="${AEMON_PREFIX:-$HOME/.local/bin}"

say() { printf '\033[1m%s\033[0m\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

say "1. platform"
[ "$(uname -s)" = "Darwin" ] || die "this script is for macOS; on Linux just run cargo install --path ."
arch="$(uname -m)"
case "$arch" in
  arm64) triple="aarch64-apple-darwin" ;;
  x86_64) triple="x86_64-apple-darwin" ;;
  *) die "unsupported architecture: $arch" ;;
esac
printf '   macOS %s on %s (%s)\n' "$(sw_vers -productVersion)" "$arch" "$triple"

say "2. toolchain"
if ! xcode-select -p >/dev/null 2>&1; then
  die "Xcode command line tools are missing: run 'xcode-select --install' and re-run"
fi
printf '   clang: %s\n' "$(xcode-select -p)"
if ! command -v cargo >/dev/null 2>&1; then
  say "   installing Rust toolchain (rustup)"
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
  # shellcheck disable=SC1091
  . "$HOME/.cargo/env"
fi
printf '   cargo: %s\n' "$(cargo --version)"

say "3. build (release)"
# macOS 11 is the first release that runs on Apple Silicon; keep the floor low.
MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-11.0}" \
  cargo build --release --locked
bin="target/release/aemon"
[ -x "$bin" ] || die "build produced no binary at $bin"
printf '   built %s (%s bytes)\n' "$bin" "$(wc -c < "$bin" | tr -d ' ')"

say "4. ad-hoc sign"
# An unsigned binary is killed on arm64 macOS. Ad-hoc signing is enough for local use;
# notarisation would need an Apple Developer account and is only required for distribution.
codesign --force --sign - "$bin" >/dev/null 2>&1 && printf '   signed ad-hoc\n' || printf '   codesign unavailable, skipped\n'

say "5. install"
mkdir -p "$PREFIX"
install -m755 "$bin" "$PREFIX/aemon"
printf '   installed %s\n' "$PREFIX/aemon"
case ":$PATH:" in
  *":$PREFIX:"*) ;;
  *) printf '   note: %s is not on PATH; add it to ~/.zshrc\n' "$PREFIX" ;;
esac

say "6. remote database"
cat <<EOF
   Add to ~/.zshrc:

       export AEMON_REMOTE=ssh://$REMOTE_HOST

   Then once, interactively, so the host key is known (the client uses BatchMode=yes
   and will not prompt):

       ssh $REMOTE_HOST true

   Optional, so the decider prefers your libraries:

       mkdir -p ~/.config/aemon
       scp $REMOTE_HOST:.config/aemon/stack ~/.config/aemon/stack

   Verify:

       aemon doctor
       aemon outline "clap derive subcommand" -l clap
EOF

say "done"

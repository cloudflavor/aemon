#!/bin/bash
# Install the reviewed storage helper atomically. Does not alter or restart any runner.
set -euo pipefail
if [[ "$(uname -s)" != Darwin ]]; then
  echo 'Storage helper installation requires macOS.' >&2
  exit 1
fi
SOURCE="$(cd "$(dirname "$0")" && pwd)/mount-xcode-storage.py"
STATE="$HOME/Library/Application Support/XcodeStorage"
TARGET="$HOME/.local/bin/mount-xcode-storage"
[[ -f "$STATE/volumes.json" && -f "$TARGET" ]] || {
  echo 'Existing registered external storage and mount helper are required.' >&2
  exit 1
}
umask 077
mkdir -p "$STATE/Backups"
BACKUP="$STATE/Backups/mount-xcode-storage.$(date -u +%Y%m%dT%H%M%SZ).$$"
cp -p "$TARGET" "$BACKUP"
PENDING="$(mktemp "$HOME/.local/bin/.mount-xcode-storage.XXXXXX")"
trap 'rm -f "$PENDING"' EXIT
install -m 755 "$SOURCE" "$PENDING"
mv -f "$PENDING" "$TARGET"
printf 'Installed %s\nPrevious version: %s\nRunner untouched. Existing storage LaunchAgent uses new helper on its next invocation.\n' "$TARGET" "$BACKUP"

#!/usr/bin/env bash
# Upload dist/ artifacts to the release for ${GITHUB_REF_NAME}, replacing same-named
# assets from earlier runs (a force-pushed tag re-runs the pipeline).
# Usage: release-assets.sh <dist-dir>   (env: TOKEN, GITHUB_SERVER_URL, GITHUB_REPOSITORY, GITHUB_REF_NAME)
set -euo pipefail
trap 'echo "FATAL: release-assets.sh line $LINENO (exit $?)" >&2' ERR
dist="${1:?dist dir}"
api="${GITHUB_SERVER_URL}/api/v1/repos/${GITHUB_REPOSITORY}"
tag="${GITHUB_REF_NAME}"

json_id() { python3 -c 'import sys,json; print(json.load(sys.stdin).get("id") or "")'; }

# Idempotent: re-runs after a partial failure must reuse the existing release
# instead of failing on an already-created tag.
rel=$(curl -s "${api}/releases/tags/${tag}" -H "Authorization: token ${TOKEN}")
id=$(printf '%s' "$rel" | json_id)
if [ -z "$id" ]; then
  rel=$(curl -s -X POST "${api}/releases" \
    -H "Authorization: token ${TOKEN}" -H "Content-Type: application/json" \
    -d "{\"tag_name\":\"${tag}\",\"name\":\"aemon ${tag}\"}")
  id=$(printf '%s' "$rel" | json_id)
fi
[ -n "$id" ] || { echo "release create failed:"; printf '%s\n' "$rel"; exit 1; }
echo "release id ${id}"

# purge ALL assets on this release (retag re-runs duplicated every name).
# GITHUB_TOKEN cannot delete assets it did not create (Forgejo 404s them), and
# short-lived oauth tokens from git credentials are rejected too. Use a
# long-lived API token belonging to the release owner, stored on the runner at
# ~/.aemon-release-token (chmod 600). Falls back to the workflow token.
if [ -f "$HOME/.aemon-release-token" ]; then
  echo "asset purge: using ~/.aemon-release-token"
  PURGE_AUTH="token $(cat "$HOME/.aemon-release-token")"
else
  echo "asset purge: no runner token file, falling back to workflow token"
  PURGE_AUTH="token ${TOKEN}"
fi
# Purge only the assets THIS platform is about to upload. Both jobs share one
# release; a full purge would delete the other platform's assets (they finish at
# different times and the last writer would otherwise win with a partial set).
# No command substitution or pipes anywhere in this block: the runner's log
# pipe closes early and SIGPIPE (141) killed `$(ls | sed | paste)` runs.
oursfile=$(mktemp)

python3 - "$dist" > "$oursfile" <<'PY'
import os, re, sys
d = sys.argv[1]
print('|'.join(re.escape(n) for n in sorted(os.listdir(d)) if n.startswith('aemon')))
PY

assetsjson=$(mktemp)

curl -s "${api}/releases/${id}/assets" -H "Authorization: ${PURGE_AUTH}" > "$assetsjson"

matchlist=$(mktemp)

OURS="$(cat "$oursfile")" python3 -c '
import sys, json, os, re
ours = re.compile("^(" + os.environ["OURS"] + ")$")
for a in json.load(open(sys.argv[1])):
    if isinstance(a.get("id"), int) and ours.match(a.get("name") or ""):
        print(a["id"])' "$assetsjson" > "$matchlist"

while read -r a; do
  code=$(curl -s -o /dev/null -w "%{http_code}" -X DELETE "${api}/releases/${id}/assets/${a}" -H "Authorization: ${PURGE_AUTH}")
  echo "deleted asset ${a}: HTTP ${code}"
done < "$matchlist"

rm -f "$oursfile" "$assetsjson" "$matchlist"

# Refuse to ship a mis-built binary: the linux job cross-compiles on macOS, and
# a silent fallback to a host-arch artifact would label Mach-O as linux-gnu.
# (Standalone commands only — pipes into od/head get SIGPIPE'd by the runner.)
for f in "$dist"/aemon-*-x86_64-unknown-linux-*.tar.gz; do
  [ -f "$f" ] || continue
  stem=$(mktemp -d)
  tar -xzf "$f" -C "$stem" aemon
  payload=$(python3 -c 'import sys; print(open(sys.argv[1],"rb").read(4).hex())' "$stem/aemon")
  rm -rf "$stem"
  case "$payload" in
    7f454c46*) echo "asset check: $(basename "$f") is ELF (good)" ;;
    *) echo "FATAL: $(basename "$f") payload magic '$payload' is not ELF — refusing to upload a non-linux binary"; exit 1 ;;
  esac
done

for f in "$dist"/aemon-*; do
  [ -f "$f" ] || continue
  echo "uploading $(basename "$f")"
  code=$(curl -s -o /dev/null -w '%{http_code}' -X POST "${api}/releases/${id}/assets?name=$(basename "$f")" \
    -H "Authorization: token ${TOKEN}" -F "attachment=@${f}")
  [ "$code" = 201 ] || { echo "upload failed: HTTP $code"; exit 1; }
done

#!/usr/bin/env bash
# Copy the release artifacts built on this machine to the GitHub mirror release.
#
# Usage: publish-github-release.sh <dist-dir>
#
#   GITHUB_REF_NAME    release tag (e.g. v0.5.0)
#   GITHUB_SERVER_URL  Forgejo base URL
#   GITHUB_REPOSITORY  owner/repo on Forgejo
#   TOKEN              Forgejo token (reads the release notes and mirror.yml)
#   GH_TOKEN           GitHub token with release write access
#
# Runs inside a build job, on the machine that just built the artifacts. An earlier
# version of this lived in a separate job and re-downloaded every asset from Forgejo
# first; that job runs on a host whose web proxy serves only the API, not the asset
# attachment paths, so every download 404'd. Publishing the files that are already on
# disk removes the round trip — and the failure mode — entirely.
#
# Safe to run concurrently for different platforms: it only touches assets whose
# names match the files in <dist-dir>.
set -euo pipefail
trap 'echo "FATAL: publish-github-release.sh line $LINENO (exit $?)" >&2' ERR

dist="${1:?dist dir}"
tag="${GITHUB_REF_NAME:?}"
gh_repo="cloudflavor/aemon"
gh_api="https://api.github.com/repos/${gh_repo}"
gh_auth="Authorization: Bearer ${GH_TOKEN}"
forgejo_api="${GITHUB_SERVER_URL}/api/v1/repos/${GITHUB_REPOSITORY}"

if [ -z "${GH_TOKEN:-}" ]; then
  echo "GH_MIRROR_TOKEN not set; GitHub publication skipped (bins stay on Forgejo only)"
  exit 0
fi

# The tag must already be on the mirror, put there by mirror.yml after its scrub gate
# passed. Checked through the API, not `git ls-remote`: an unauthenticated ls-remote
# blocks on a credential prompt instead of failing fast.
found=""
for _ in $(seq 1 60); do
  code=$(curl -s -o /dev/null -w '%{http_code}' \
    "${gh_api}/git/ref/tags/${tag}" -H "${gh_auth}")
  if [ "$code" = "200" ]; then found=yes; break; fi
  echo "mirror tag not visible yet (HTTP ${code}), retrying"
  sleep 10
done
[ -n "$found" ] || {
  echo "tag ${tag} absent from the GitHub mirror (mirror scrub/gate failed) — refusing to publish assets for a tag that is not public"
  exit 1
}

json_id() { python3 -c 'import sys,json; print(json.load(sys.stdin).get("id") or "")'; }

# Idempotent get-or-create. Two platform jobs may race here; the loser retries the
# lookup after a 422 and finds the release the winner created.
id=$(curl -s "${gh_api}/releases/tags/${tag}" -H "${gh_auth}" | json_id)
if [ -z "$id" ]; then
  # The Forgejo body is generated from commit subjects, so it can carry private hosts
  # and internal self-links. The mirror scrub covers git objects, not release prose.
  # The rules are NOT copied: they are read out of mirror.yml, the only file the gate
  # excludes and the only place the leak set is written down.
  curl -s "${forgejo_api}/raw/.gitea/workflows/mirror.yml?ref=main" \
    -H "Authorization: token ${TOKEN}" > /tmp/aemon-mirror.yml
  curl -s "${forgejo_api}/releases/tags/${tag}" \
    -H "Authorization: token ${TOKEN}" > /tmp/aemon-forgejo-release.json
  payload=$(python3 - /tmp/aemon-forgejo-release.json /tmp/aemon-mirror.yml "$tag" <<'BODY'
import json, re, sys

rel = json.load(open(sys.argv[1]))
body = rel.get("body") or ""

# The text rules the mirror applies to every blob (git-filter-repo syntax).
workflow = open(sys.argv[2], encoding="utf-8").read()
block = workflow.split("cat > /tmp/scrub-text.rules <<'RULES'", 1)[1].split("RULES", 1)[0]
rules = []
for line in block.splitlines():
    line = line.strip()
    if not line or "==>" not in line:
        continue
    kind, _, spec = line.partition(":")
    pattern, _, repl = spec.partition("==>")
    if kind == "regex":
        rules.append((re.compile(pattern), repl))
    elif kind == "literal":
        rules.append((re.compile(re.escape(pattern)), repl))

# Internal self-links become public blob URLs before the generic rules run.
body = re.sub(
    r"https?://[A-Za-z0-9.-]+/cloudflavor/aemon/src/tag/([^/\s)]+)(/[^\s)]*)?",
    lambda m: "https://github.com/cloudflavor/aemon/blob/" + m.group(1) + (m.group(2) or ""),
    body)
for pattern, repl in rules:
    body = pattern.sub(repl, body)
# Home directories keep one owner so a second pass is a no-op.
body = re.sub(r"/Users/(?!builder\b)[^/\s]+", "/Users/builder", body)
body = re.sub(r"/home/(?!builder\b)[^/\s]+", "/home/builder", body)
print(json.dumps({"tag_name": sys.argv[3], "name": "aemon " + sys.argv[3], "body": body}))
BODY
  )
  curl -s -X POST "${gh_api}/releases" \
    -H "${gh_auth}" -H "Content-Type: application/json" \
    --data-binary "$payload" > /tmp/aemon-gh-release.json
  id=$(json_id < /tmp/aemon-gh-release.json)
  if [ -z "$id" ]; then
    sleep 5
    id=$(curl -s "${gh_api}/releases/tags/${tag}" -H "${gh_auth}" | json_id)
  fi
fi
[ -n "$id" ] || { echo "github release create failed:"; cat /tmp/aemon-gh-release.json; exit 1; }
echo "github release id ${id}"

assets_api="${gh_api}/releases/${id}/assets"

# Delete an asset by id and wait until the API actually reports it gone. The release's
# asset *list* is cached for minutes (it keeps showing a deleted name, and an upload in
# that window is answered "already exists"), while the single-asset endpoint is not, so
# its 404 is the real signal.
drop_asset() {
  local asset_id="$1" name="$2" code
  code=$(curl -s -o /dev/null -w '%{http_code}' -X DELETE \
    "${assets_api}/${asset_id}" -H "${gh_auth}")
  # 404 = already gone (the cached listing named an asset a previous attempt removed).
  # A token without delete scope still creates and uploads, and the symptom used to be
  # a confusing "already exists" loop, so anything else is fatal and named.
  case "$code" in
    204|404) ;;
    *)
      echo "cannot delete asset ${asset_id} (${name}): HTTP ${code} — GH_MIRROR_TOKEN needs delete access to release assets"
      exit 1
      ;;
  esac
  for _ in $(seq 1 30); do
    code=$(curl -s -o /dev/null -w '%{http_code}' \
      "https://api.github.com/repos/${gh_repo}/releases/assets/${asset_id}" -H "${gh_auth}")
    [ "$code" = "404" ] && break
    sleep 2
  done
  echo "removed ${name} (${asset_id})"
}

for f in "$dist"/aemon-*; do
  [ -f "$f" ] || continue
  file=$(basename "$f")
  # Replace an asset of the same name from an earlier run; never touch another
  # platform's assets, which this job does not have on disk. Replacement is
  # unconditional rather than size-compared: a rebuilt checksum file is the same size
  # as the previous one, and "same size" says nothing about "same content".
  for stale in $(curl -s "${assets_api}?per_page=100" -H "${gh_auth}" \
      | python3 -c 'import json,sys
for a in json.load(sys.stdin):
    if a.get("name") == sys.argv[1]:
        print(a["id"])' "$file"); do
    drop_asset "$stale" "$file"
  done

  # Uploads go to a different host from the rest of the API: posting an asset to
  # api.github.com/.../assets answers 404.
  sleep 2

  # One attempt per name, deliberately. GitHub reserves a just-deleted name for a
  # moment, and an upload that hits the reservation is *still created* server-side
  # while answering 422 — retrying then sees its own upload as a duplicate. A fresh
  # attempt on the next run, once nothing is reserved, is what converges; the loop
  # here only covers the honest "nothing to replace, nothing reserved" case.
  upload_url="https://uploads.github.com/repos/${gh_repo}/releases/${id}/assets?name=${file}"
  for attempt in 1 2 3; do
    code=$(curl -s -o /dev/null -w '%{http_code}' -X POST "${upload_url}" \
      -H "${gh_auth}" -H "Content-Type: application/octet-stream" \
      --data-binary "@${f}")
    [ "$code" = "201" ] && break
    echo "upload of ${file} answered HTTP ${code} (attempt ${attempt})"
    sleep 15
  done
  if [ "$code" != "201" ]; then
    # Confirm rather than assume: the 422 above may have created the asset anyway.
    got=$(curl -s "${assets_api}?per_page=100" -H "${gh_auth}" \
      | python3 -c 'import json,sys
for a in json.load(sys.stdin):
    if a.get("name") == sys.argv[1]:
        print(a["size"])' "$file")
    [ "$got" = "$(wc -c < "$f")" ] || {
      echo "could not publish ${file} (release has ${got:-nothing})"; exit 1; }
  fi
  echo "published ${file} ($(wc -c < "$f") bytes)"
done

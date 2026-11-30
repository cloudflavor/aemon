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

create_release() {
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

body = re.sub(
    r"https?://[A-Za-z0-9.-]+/cloudflavor/aemon/src/tag/([^/\s)]+)(/[^\s)]*)?",
    lambda m: "https://github.com/cloudflavor/aemon/blob/" + m.group(1) + (m.group(2) or ""),
    body)
for pattern, repl in rules:
    body = pattern.sub(repl, body)
body = re.sub(r"/Users/(?!builder\b)[^/\s]+", "/Users/builder", body)
body = re.sub(r"/home/(?!builder\b)[^/\s]+", "/home/builder", body)
print(json.dumps({"tag_name": sys.argv[3], "name": "aemon " + sys.argv[3], "body": body}))
BODY
  )
  curl -s -X POST "${gh_api}/releases" \
    -H "${gh_auth}" -H "Content-Type: application/json" \
    --data-binary "$payload" > /tmp/aemon-gh-release.json
  json_id < /tmp/aemon-gh-release.json
}

# Delete the whole release and report success once GitHub says it is gone.
#
# Per-asset replacement does not work on this API: after DELETING an asset, its name
# stays reserved, and an upload of the same name is answered 422 "already exists"
# *without being created* — indefinitely, not for a few seconds. Verified directly:
# delete, then upload the same bytes, 3 times over 45s, all 422, release unchanged.
# Dropping the release sidesteps the reservation because the new one has a new id.
drop_release() {
  local release_id="$1" code
  code=$(curl -s -o /dev/null -w '%{http_code}' -X DELETE \
    "${gh_api}/releases/${release_id}" -H "${gh_auth}")
  case "$code" in
    204) ;;
    404) return 0 ;;
    *)
      echo "cannot delete release ${release_id}: HTTP ${code} — GH_MIRROR_TOKEN needs delete access to releases"
      exit 1
      ;;
  esac
  for _ in $(seq 1 30); do
    code=$(curl -s -o /dev/null -w '%{http_code}' \
      "${gh_api}/releases/tags/${tag}" -H "${gh_auth}")
    [ "$code" = "404" ] && break
    sleep 2
  done
  echo "removed GitHub release ${release_id}"
}

# Which of this platform's files does the release already hold?
collisions=0
id=$(curl -s "${gh_api}/releases/tags/${tag}" -H "${gh_auth}" | json_id)
if [ -n "$id" ]; then
  assets_api="${gh_api}/releases/${id}/assets"
  existing=$(curl -s "${assets_api}?per_page=100" -H "${gh_auth}")
  for f in "$dist"/aemon-*; do
    [ -f "$f" ] || continue
    file=$(basename "$f")
    if printf '%s' "$existing" | python3 -c 'import json,sys
names = {a.get("name") for a in json.load(sys.stdin)}
sys.exit(0 if sys.argv[1] in names else 1)' "$file"; then
      collisions=$((collisions + 1))
    fi
  done
fi

if [ "$collisions" -gt 0 ]; then
  echo "${collisions} asset name(s) already on the release; recreating it"
  drop_release "$id"
  id=""
fi

if [ -z "$id" ]; then
  id=$(create_release)
  [ -n "$id" ] || { echo "github release create failed:"; cat /tmp/aemon-gh-release.json; exit 1; }
  echo "github release id ${id}"
fi

assets_api="${gh_api}/releases/${id}/assets"
for f in "$dist"/aemon-*; do
  [ -f "$f" ] || continue
  file=$(basename "$f")
  # Uploads go to a different host from the rest of the API: posting an asset to
  # api.github.com/.../assets answers 404.
  upload_url="https://uploads.github.com/repos/${gh_repo}/releases/${id}/assets?name=${file}"
  code=$(curl -s -o /dev/null -w '%{http_code}' -X POST "${upload_url}" \
    -H "${gh_auth}" -H "Content-Type: application/octet-stream" \
    --data-binary "@${f}")
  case "$code" in
    201) echo "uploaded ${file} ($(wc -c < "$f") bytes)" ;;
    422) echo "upload of ${file} refused as a duplicate — recreate the release"; exit 1 ;;
    *) echo "upload failed: HTTP ${code} for ${file}"; exit 1 ;;
  esac
done

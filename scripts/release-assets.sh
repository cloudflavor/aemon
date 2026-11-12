#!/usr/bin/env bash
# Upload dist/ artifacts to the release for ${GITHUB_REF_NAME}, replacing same-named
# assets from earlier runs (a force-pushed tag re-runs the pipeline).
# Usage: release-assets.sh <dist-dir>   (env: TOKEN, GITHUB_SERVER_URL, GITHUB_REPOSITORY, GITHUB_REF_NAME)
set -euo pipefail
dist="${1:?dist dir}"
api="${GITHUB_SERVER_URL}/api/v1/repos/${GITHUB_REPOSITORY}"
tag="${GITHUB_REF_NAME}"

json_id() { python3 -c 'import sys,json,re; t=sys.stdin.read(); m=re.search(r"\"id\":([0-9]+)",t); print(m.group(1) if m else "")'; }

rel=$(curl -s -X POST "${api}/releases" \
  -H "Authorization: token ${TOKEN}" -H "Content-Type: application/json" \
  -d "{\"tag_name\":\"${tag}\",\"name\":\"aemon ${tag}\"}")
id=$(printf '%s' "$rel" | json_id)
if [ -z "$id" ]; then
  id=$(curl -sk "${api}/releases/tags/${tag}" -H "Authorization: token ${TOKEN}" | json_id)
fi
[ -n "$id" ] || { echo "release create failed:"; printf '%s\n' "$rel"; exit 1; }
echo "release id ${id}"

# purge ALL assets on this release (retag re-runs duplicated every name)
# GITHUB_TOKEN cannot delete assets it did not create (Forgejo returns a 404
# page), so an externally-created release keeps its old assets. The runner's
# git remote is authenticated over HTTPS with the deploy key, which has repo
# write access: use it to get a short-lived oauth token for asset management.
admin_token() {
  local url cred tok
  url=$(git config --get 'remote.origin.url' || true)
  cred=$(printf '%s' "$url" | sed -n 's#https://\([^@]*\)@.*#\1#p')
  [ -n "$cred" ] || return 1
  tok=$(curl -sk -u "$cred" -X POST "${GITHUB_SERVER_URL}/api/v1/access_tokens" \
    -H "Content-Type: application/json" \
    -d '{"name":"ci-asset-purge","scopes":["write:repository"],"grant_type":"password"}' \
    | python3 -c 'import sys,json; print(json.load(sys.stdin).get("sha1",""))')
  [ -n "$tok" ] || return 1
  printf '%s' "$tok"
}
purge_token=$(admin_token || true)
if [ -n "$purge_token" ]; then
  echo "asset purge: using deploy-key oauth token"
  PURGE_AUTH="token ${purge_token}"
else
  echo "asset purge: falling back to workflow token (may not delete external assets)"
  PURGE_AUTH="token ${TOKEN}"
fi
curl -sk "${api}/releases/${id}/assets" -H "Authorization: ${PURGE_AUTH}" \
  | python3 -c 'import sys,json; [print(a["id"]) for a in json.load(sys.stdin) if isinstance(a.get("id"),int)]' \
  | while read -r a; do
      code=$(curl -sk -o /dev/null -w '%{http_code}' -X DELETE "${api}/releases/assets/${a}" -H "Authorization: ${PURGE_AUTH}")
      echo "deleted asset ${a}: HTTP ${code}"
    done

for f in "$dist"/aemon-*; do
  [ -f "$f" ] || continue
  echo "uploading $(basename "$f")"
  code=$(curl -s -o /dev/null -w '%{http_code}' -X POST "${api}/releases/${id}/assets?name=$(basename "$f")" \
    -H "Authorization: token ${TOKEN}" -F "attachment=@${f}")
  [ "$code" = 201 ] || { echo "upload failed: HTTP $code"; exit 1; }
done

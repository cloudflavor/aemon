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

# drop same-named assets from previous runs of this tag
for f in "$dist"/aemon-*; do
  [ -f "$f" ] || continue
  n=$(basename "$f")
  curl -sk "${api}/releases/${id}/assets" -H "Authorization: token ${TOKEN}" \
    | python3 -c "import sys,json; [print(a['id']) for a in json.load(sys.stdin) if a['name']=='${n}']" \
    | while read -r a; do curl -sk -X DELETE "${api}/releases/assets/${a}" -H "Authorization: token ${TOKEN}" >/dev/null; done
done

for f in "$dist"/aemon-*; do
  [ -f "$f" ] || continue
  echo "uploading $(basename "$f")"
  code=$(curl -s -o /dev/null -w '%{http_code}' -X POST "${api}/releases/${id}/assets?name=$(basename "$f")" \
    -H "Authorization: token ${TOKEN}" -F "attachment=@${f}")
  [ "$code" = 201 ] || { echo "upload failed: HTTP $code"; exit 1; }
done

#!/usr/bin/env bash
# Publish a changelog for ${GITHUB_REF_NAME} on its release, generated from the
# conventional commits since the previous version tag.
# Usage: changelog.sh <tag>   (env: TOKEN, GITHUB_SERVER_URL, GITHUB_REPOSITORY)
set -uo pipefail
tag="${1:?tag}"
api="${GITHUB_SERVER_URL}/api/v1/repos/${GITHUB_REPOSITORY}"

# The CI checkout is a shallow detached FETCH_HEAD: fetch full history so the
# previous release tag exists locally. Progress goes to the log, never a pipe.
timeout 240 git fetch --unshallow origin >/dev/null 2>&1 || timeout 120 git fetch --deepen=500 origin >/dev/null 2>&1 || true

prev=$(git tag --sort=-v:refname | grep -E '^v[0-9]+\.[0-9]+\.[0-9]+$' | grep -v "^${tag}$" | head -1)
if [ -z "$prev" ]; then
  echo "no previous v-tag found locally; changelog will cover the full history" >&2
fi

range="${tag}^{commit}"
[ -n "$prev" ] && range="${prev}..${tag}^{commit}"

body=$(git log --no-merges --format='%s' "$range" | python3 - "$tag" "${prev:-}" <<'PY'
import sys, re
tag, prev = sys.argv[1], sys.argv[2]
sections = {
    'Features': [], 'Fixes': [], 'Performance': [], 'Build & release pipeline': [],
    'Documentation': [], 'Tests': [], 'Other': [],
}
for line in sys.stdin:
    s = line.strip()
    if not s or s.startswith('ci(probe)') or s.startswith('ci(diag)') or s.startswith('test(ci)'):
        continue
    m = re.match(r'^(\w+)(\([^)]*\))?!?(?:\([^)]*\))?!?\s*:?\s*(.*)$', s)
    kind, desc = (m.group(1), m.group(3) or s) if m else ('', s)
    if not desc: desc = s
    if kind == 'feat': sections['Features'].append(desc)
    elif kind == 'fix': sections['Fixes'].append(desc)
    elif kind == 'perf': sections['Performance'].append(desc)
    elif kind in ('build', 'chore'): sections['Build & release pipeline'].append(desc)
    elif kind == 'docs': sections['Documentation'].append(desc)
    elif kind == 'test': sections['Tests'].append(desc)
    else: sections['Other'].append(desc)

out = [f"## {tag}"]
if prev: out.append(f"\nChanges since {prev}.\n")
for name, items in sections.items():
    if not items: continue
    out.append(f"### {name}\n")
    seen = set()
    for i in items:
        k = i.lower()
        if k in seen: continue
        seen.add(k)
        out.append(f"- {i}")
    out.append("")
print("\n".join(out).strip())
PY
)

if [ -z "$body" ]; then echo "empty changelog" >&2; exit 1; fi
printf '%s\n' "$body" > /tmp/aemon-changelog-body.md

rel=$(curl -s -X POST "${api}/releases" \
  -H "Authorization: token ${TOKEN}" -H "Content-Type: application/json" \
  -d "{\"tag_name\":\"${tag}\",\"name\":\"aemon ${tag}\"}")
id=$(printf '%s' "$rel" | python3 -c 'import sys,json,re; t=sys.stdin.read(); m=re.search(r"\"id\":([0-9]+)",t); print(m.group(1) if m else "")')
if [ -z "$id" ]; then
  id=$(curl -sk "${api}/releases/tags/${tag}" -H "Authorization: token ${TOKEN}" | python3 -c 'import sys,json; print(json.load(sys.stdin).get("id",""))')
fi
if [ -z "$id" ]; then echo "could not resolve release id" >&2; exit 1; fi

payload=$(python3 -c 'import json,sys; print(json.dumps({"body": open(sys.argv[1]).read()}))' /tmp/aemon-changelog-body.md)
code=$(curl -s -o /dev/null -w '%{http_code}' -X PATCH "${api}/releases/${id}" \
  -H "Authorization: token ${TOKEN}" -H "Content-Type: application/json" -d "$payload")
echo "changelog update: HTTP $code"
[ "$code" = 200 ] || exit 1

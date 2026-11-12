#!/usr/bin/env bash
# Publish a changelog for ${GITHUB_REF_NAME} on its release, generated from the
# conventional commits since the previous version tag.
# Usage: changelog.sh <tag>   (env: TOKEN, GITHUB_SERVER_URL, GITHUB_REPOSITORY)
set -euo pipefail
tag="${1:?tag}"
api="${GITHUB_SERVER_URL}/api/v1/repos/${GITHUB_REPOSITORY}"

# Fetch enough history to find the previous release tag.
git fetch --deepen=200 origin "${GITHUB_REF_NAME}" 2>/dev/null || git fetch --unshallow origin 2>/dev/null || true
prev=$(git tag --sort=-v:refname | grep -E '^v[0-9]' | grep -v "^${tag}$" | head -1)
range="${prev:+${prev}..}${tag}^{commit}"

body=$(git log --no-merges --format='%s' "$range" 2>/dev/null | python3 - "$tag" "${prev:-}" <<'PY'
import sys, re
tag, prev = sys.argv[1], sys.argv[2]
sections = {
    'Features': [], 'Fixes': [], 'Performance': [], 'Build & release': [],
    'Documentation': [], 'Tests': [], 'Other': [],
}
for line in sys.stdin:
    s = line.strip()
    if not s or s.startswith('ci(probe)') or s.startswith('ci(diag)') or s.startswith('test(ci)'):
        continue
    m = re.match(r'^(\w+)(\([^)]*\))?!?(?:\([^)]*\))?!?\s*:?\s*(.*)$', s)
    kind, desc = (m.group(1), m.group(3) or s) if m else ('', s)
    if not desc: desc = s
    if kind in ('feat',): sections['Features'].append(desc)
    elif kind in ('fix',): sections['Fixes'].append(desc)
    elif kind in ('perf',): sections['Performance'].append(desc)
    elif kind in ('build', 'chore'): sections['Build & release'].append(desc)
    elif kind in ('docs',): sections['Documentation'].append(desc)
    elif kind in ('test',): sections['Tests'].append(desc)
    else: sections['Other'].append(desc)

out = [f"## {tag}"]
if prev: out.append(f"\nChanges since {prev}.\n")
for name, items in sections.items():
    if not items: continue
    out.append(f"### {name}\n")
    seen = set()
    for i in items:
        if i.lower() in seen: continue
        seen.add(i.lower())
        out.append(f"- {i}")
    out.append("")
print("\n".join(out).strip())
PY
)

[ -n "$body" ] || { echo "empty changelog"; exit 1; }
printf '%s\n' "$body"

rel=$(curl -s -X POST "${api}/releases" \
  -H "Authorization: token ${TOKEN}" -H "Content-Type: application/json" \
  -d "{\"tag_name\":\"${tag}\",\"name\":\"aemon ${tag}\"}")
id=$(printf '%s' "$rel" | python3 -c 'import sys,json,re; t=sys.stdin.read(); m=re.search(r"\"id\":([0-9]+)",t); print(m.group(1) if m else "")')
if [ -z "$id" ]; then
  id=$(curl -sk "${api}/releases/tags/${tag}" -H "Authorization: token ${TOKEN}" | python3 -c 'import sys,json; print(json.load(sys.stdin).get("id",""))')
fi
[ -n "$id" ] || { echo "could not resolve release id"; exit 1; }

# Edit the release body (Forgejo: PUT /releases/{id} accepts name/body/tag_name).
payload=$(printf '%s\n' "$body" | python3 -c 'import sys,json; print(json.dumps({"body": sys.stdin.read()}))')
code=$(curl -s -o /dev/null -w '%{http_code}' -X PATCH "${api}/releases/${id}" \
  -H "Authorization: token ${TOKEN}" -H "Content-Type: application/json" -d "$payload")
echo "changelog update: HTTP $code"
[ "$code" = 200 ] || exit 1

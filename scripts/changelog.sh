#!/usr/bin/env bash
# Publish a changelog for ${GITHUB_REF_NAME} on its release, generated from the
# conventional commits since the previous version tag.
# Usage: changelog.sh <tag>   (env: TOKEN, GITHUB_SERVER_URL, GITHUB_REPOSITORY)
set -uo pipefail
tag="${1:?tag}"
api="${GITHUB_SERVER_URL}/api/v1/repos/${GITHUB_REPOSITORY}"

# The checkout is shallow and detached (no local tags). Resolve the previous
# release tag to a SHA via ls-remote, then deepen until that SHA is reachable.
mapfile -t all_tags < <(git ls-remote origin 'refs/tags/v*' \
  | python3 -c 'import sys
for line in sys.stdin:
    sha, ref = line.split(None, 1)
    name = ref.strip()[len("refs/tags/"):]
    if name.endswith("^{}"): name = name[:-3]
    print(sha, name)' \
  | grep -E ' v[0-9]+\.[0-9]+\.[0-9]+$' | awk '!seen[$2]++' | sort -k2 -V)

# The previous tag is the one whose COMMIT is the newest ancestor of HEAD
# (skip the tag being released and any non-ancestor tags from abandoned branches).
head_ref=$(git rev-parse HEAD)
prev=""; prev_sha=""
for (( i=${#all_tags[@]}-1; i>=0; i-- )); do
  line=${all_tags[i]}; tsha=${line%% *}; tname=${line#* }
  # skip the tag being released itself (its peeled SHA may equal HEAD)
  if [ "$tname" = "$tag" ] || [ "$tsha" = "$head_ref" ]; then continue; fi
  for depth in 500 2000 10000; do
    git cat-file -e "$tsha" 2>/dev/null && break
    timeout 120 git fetch --deepen=$depth origin >/dev/null 2>&1 || true
  done
  git cat-file -e "$tsha" 2>/dev/null || continue
  if git merge-base --is-ancestor "$tsha" "$head_ref"; then
    prev="$tname"; prev_sha="$tsha"; break
  fi
done
echo "prev=${prev:-none} sha=${prev_sha:-none}" >&2

# A tag ref pointing directly at a commit is stored as that commit's own SHA.
# If the previous tag's SHA equals HEAD, HEAD *is* the tagged commit and every
# commit between the two tags is already contained in prev -> empty range is
# correct; the changelog then legitimately covers v0.2.0..tagged-HEAD only
# after we fetch real history. Guard against mistaking a shallow-truncated
# log for an empty one: count what git log actually returns and deepen once.
n_in_range=$(git rev-list --no-merges --count "${prev_sha}..${head_ref}" 2>/dev/null || echo 0)
if [ -n "${prev_sha:-}" ] && [ "$n_in_range" -le 1 ]; then
  # shallow boundary can hide real history; try one full unshallow before accepting
  timeout 300 git fetch --unshallow origin >/dev/null 2>&1 \
    || timeout 180 git fetch --deepen=100000 origin >/dev/null 2>&1 || true
  n_in_range=$(git rev-list --no-merges --count "${prev_sha}..${head_ref}" 2>/dev/null || echo "$n_in_range")
fi
echo "commits in range: ${n_in_range}" >&2

# The runner checks out with --depth=1, so the fetched history starts at HEAD.
# Deepen to the previous tag *before* collecting subjects; otherwise git log
# sees only the single grafted commit and the changelog comes back empty.
if [ -n "${prev_sha:-}" ]; then
  for depth in 500 2000 10000; do
    git cat-file -e "$prev_sha" 2>/dev/null && break
    timeout 300 git fetch --deepen=$depth origin >/dev/null 2>&1 || true
  done
fi

range="$head_ref"
if [ -n "${prev_sha:-}" ]; then
  # A --depth=1 checkout is also *shallow*: deepen refuses to cross a shallow
  # boundary. Unshallow first (bounded), then the range works normally.
  if [ "$(git rev-parse --is-shallow-repository)" = "true" ]; then
    timeout 300 git fetch --unshallow origin >/dev/null 2>&1 \
      || timeout 120 git fetch --deepen=10000 origin >/dev/null 2>&1 || true
  fi
  for depth in 500 2000 10000; do
    git cat-file -e "$prev_sha" 2>/dev/null && git merge-base --is-ancestor "$prev_sha" "$head_ref" 2>/dev/null && break
    timeout 120 git fetch --deepen=$depth origin >/dev/null 2>&1 || true
  done
  if git cat-file -e "$prev_sha" 2>/dev/null && git merge-base --is-ancestor "$prev_sha" "$head_ref" 2>/dev/null; then
    range="${prev_sha}..${head_ref}"
  else
    # grafted shallow history: take everything reachable, minus what the prev tag itself contains
    range="^${prev_sha} ${head_ref}"
  fi
fi

subject_file=$(mktemp)
git log --no-merges --format='%s' $range > "$subject_file" 2>/tmp/aemon-changelog-gitlog.err || \
  echo "git log failed: $(cat /tmp/aemon-changelog-gitlog.err)" >&2
echo "subjects captured: $(wc -l < "$subject_file")" >&2
body=$(python3 - "$tag" "${prev:-}" "$subject_file" <<'PY'
import sys, re
tag, prev, subject_file = sys.argv[1], sys.argv[2], sys.argv[3]
sys.stdin = open(subject_file)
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
rm -f "$subject_file"
)

if [ -z "$body" ]; then echo "empty changelog" >&2; exit 1; fi
printf '%s\n' "$body" > /tmp/aemon-changelog-body.md
wc -l /tmp/aemon-changelog-body.md >&2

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

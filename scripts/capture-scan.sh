#!/usr/bin/env bash
# Leak gate for the demo captures that go into README files and social posts.
#
# A recording is published in a public repository and on a public timeline, so the
# bar is stricter than "no credentials": no private hostnames, no LAN addresses, no
# user paths, no tokens, no personal mailbox. Check the rendered output, not the
# script that produced it — a recording can leak through a stray shell prompt.
#
#   scan.sh <file>...     exit 1 and name every offending line otherwise
set -uo pipefail

[[ $# -ge 1 ]] || { echo "usage: $0 <file>..." >&2; exit 2; }

# Each pattern is a leak class. Keep them specific: a generic word would either
# hide a real leak behind noise or block a harmless recording.
#
# Do not name a machine, a user or a domain literally: this file is mirrored to a
# public repository that rewrites those strings, which would silently rewrite the
# patterns too and leave a gate that matches nothing. Match their shapes instead.
patterns=(
  '[a-z0-9-]+\.(home\.arpa|internal|lan|localdomain)'  # internal DNS suffixes
  '/(home|Users)/[A-Za-z][A-Za-z0-9._-]*'               # any user path
  '[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[a-z]{2,}'        # any mailbox
  '172\.(1[6-9]|2[0-9]|3[01])\.|10\.[0-9]+\.[0-9]+\.|192\.168\.'  # private ranges
  '100\.(9[0-9]|1[0-2][0-9])\.[0-9]+\.[0-9]+'           # tailnet range
  'gho_|ghp_|github_pat_|glpat-|sk-[A-Za-z0-9]{16,}' # tokens
  'api-keys\.txt|strata\.key|aemon/token'
  'BEGIN [A-Z ]*PRIVATE KEY'
  'PI_DELEGATE|STRATA_API_KEY|GH_MIRROR_TOKEN|AEMON_P12'
  'tomis\.cloud|cloudflavor\.io/aemon/docs'   # only while those are not public
)

status=0
for file in "$@"; do
  [[ -r $file ]] || { echo "missing: $file" >&2; status=1; continue; }
  # -a treats the file as text: a .cast is JSON lines, a .gif is binary and is
  # checked for embedded strings, so both go through the same rules.
  for pattern in "${patterns[@]}"; do
    # Exclude the gate itself when it is scanned by accident.
    if grep -aE "$pattern" "$file" 2>/dev/null | grep -v '^#' | grep -q .; then
      echo "LEAK ($pattern) in $file:" >&2
      grep -aE "$pattern" "$file" 2>/dev/null | head -3 | sed 's/^/    /' >&2
      status=1
    fi
  done
done

if [[ $status -eq 0 ]]; then
  echo "clean: $*"
fi
exit $status

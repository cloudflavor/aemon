#!/usr/bin/env bash
# Record the README demo: a model answering a real corpus query, end to end.
#
# asciinema records the actual terminal session, so the artifact is a real run and
# not a re-typed transcript. Everything that could identify the machine is removed
# from the visible session: a fixed minimal prompt, no $HOME, no hostname, no LAN
# address, no credentials. scripts/capture-scan.sh then gates the result.
#
#   AEMON_MODEL_CONFIG=… scripts/capture-demo.sh [out.cast]
set -euo pipefail

out=${1:-demo/aemon-search.cast}
mkdir -p "$(dirname "$out")"
aemon=${AEMON_BIN:-aemon}
: "${AEMON_MODEL_CONFIG:?set AEMON_MODEL_CONFIG to a model config that reaches a server}"

# The demo body lives in its own file: quoting a multi-line script inside `-c`
# through two shells is how recordings end up showing the wrapper instead of the run.
session=$(mktemp)
trap 'rm -f "$session"' EXIT
cat > "$session" <<'SESSION'
set -eu
export PS1='$ '
# Resolve the binary by absolute path but keep it named `aemon` on screen, so the
# recorded command reads normally without exposing where it lives.
PATH="$(dirname "$AEMON_BIN"):$PATH"
g=$'\033[2m'; b=$'\033[1m'; d=$'\033[0m'
q='how do I select related objects to avoid extra queries'

printf '%s# ~950 versioned docsets in one SQLite file; search runs on the corpus%s\r\n' "$g" "$d"
sleep 0.5
printf '%s# the routing model reads the query and the stack, then picks libraries%s\r\n' "$g" "$d"
sleep 0.5
printf '$ %saemon search "%s" --auto -n 2%s\r\n' "$b" "$q" "$d"
sleep 0.3
aemon search "$q" --auto -n 2 --no-expand
printf '\r\n%s# the model is local; no cloud call, no token spend%s\r\n' "$g" "$d"
sleep 1
SESSION

# --idle-time-limit compresses the model's silent rerank: the run is real, the
# waiting is not part of what the recording is showing.
TERM=xterm-256color asciinema rec --overwrite --quiet --cols 108 --rows 20 --idle-time-limit 1 \
  --title "aemon: ask a local corpus, let a model route it" \
  -c "env AEMON_MODEL_CONFIG='$AEMON_MODEL_CONFIG' AEMON_BIN='$aemon' bash --noprofile --norc '$session'" \
  "$out"

scripts/capture-scan.sh "$out"
echo "recorded $out"

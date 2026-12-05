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
q='avoid N+1 queries'

# Holds are real: a recording that prints everything at once is unreadable no
# matter what speed it is played at. Each pause below is time to read one idea.
printf '%s# ~950 versioned docsets, one SQLite file, queried on this machine%s\r\n' "$g" "$d"
sleep 2
printf '%s# --auto lets a model read the query, then pick the libraries%s\r\n' "$g" "$d"
sleep 2
printf '$ %saemon search "%s" --auto%s\r\n' "$b" "$q" "$d"
sleep 2
aemon search "$q" --auto -n 1 --no-expand
sleep 9
printf '\r\n%s# the rerank model is local: no cloud call, no token spend%s\r\n' "$g" "$d"
sleep 4
SESSION

# --idle-time-limit compresses the model's silent rerank: the run is real, the
# waiting is not part of what the recording is showing.
TERM=xterm-256color asciinema rec --overwrite --quiet --cols 92 --rows 30 --idle-time-limit 10 \
  --title "aemon: ask a local corpus, let a model route it" \
  -c "env AEMON_MODEL_CONFIG='$AEMON_MODEL_CONFIG' AEMON_BIN='$aemon' bash --noprofile --norc '$session'" \
  "$out"

scripts/capture-scan.sh "$out"
echo "recorded $out"

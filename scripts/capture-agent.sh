#!/usr/bin/env bash
# Record the agent demo: a model answering a question by querying the corpus.
#
# This is the product story, not a CLI tour. The agent gets one MCP server (aemon)
# and one question; what appears on screen is the tools it chooses and the answer
# it produces. Run it where `omp mcp list` shows the aemon server mounted.
#
#   scripts/capture-agent.sh [out.cast]
set -euo pipefail

out=${1:-demo/aemon-agent.cast}
mkdir -p "$(dirname "$out")"

session=$(mktemp)
trap 'rm -f "$session"' EXIT
cat > "$session" <<'SESSION'
set -eu
export PS1='$ '
g=$'\033[2m'; b=$'\033[1m'; c=$'\033[36m'; d=$'\033[0m'

printf '%s# the agent has one documentation server mounted over MCP: aemon%s\r\n' "$g" "$d"
sleep 2
printf '%s# question: an API question that has to come from real docs.%s\r\n' "$g" "$d"
sleep 2
printf '\r\n%sagent> %swhen does Django need prefetch_related instead of select_related?\r\n' "$b" "$d"
sleep 2

# Stream the transcript through a renderer that keeps only the tool calls and the
# final answer: a viewer needs to see that the model reached for the corpus, not
# the JSON transport underneath it.
omp -p --only-mcp aemon --mode json \
    "Using only the aemon docs tools, answer in under 90 words: when does Django need prefetch_related instead of select_related? Start with docs_search, then docs_get the best hit, and name the corpus." \
  2>/dev/null | python3 "$STREAM_RENDERER"

printf '\r\n%s# every snippet above came from the local corpus; the model never left the machine%s\r\n' "$g" "$d"
sleep 3
SESSION

TERM=xterm-256color asciinema rec --overwrite --quiet --cols 92 --rows 30 --idle-time-limit 10 \
  --title "aemon: a coding agent querying local documentation" \
  -c "env STREAM_RENDERER='$PWD/scripts/capture-agent-stream.py' bash --noprofile --norc '$session'" \
  "$out"

scripts/capture-scan.sh "$out"
echo "recorded $out"

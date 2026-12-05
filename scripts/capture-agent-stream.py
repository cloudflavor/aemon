#!/usr/bin/env python3
"""Render an omp JSON-mode stream as the tool calls a viewer needs to see.

Prints one line when a tool starts and one when it returns, then the final
answer. Anything else is dropped: the recording is about the agent reaching into
the corpus, not about the transport.

Two kinds of noise are filtered out of the transcript, because they leak local
paths without telling a viewer anything about the tool:

  * host-file reads (a skill path contains the user's home directory)
  * the shell wrapper this host injects around MCP calls, which exports the
    remote URL and a token path

Both are tracked per toolCallId: calls interleave, so a single "skip" flag drops
the wrong result.
"""
import json
import re
import sys

ANSWER_CHARS = 900
PREVIEW_CHARS = 92
# A tool call that only reveals local plumbing: the MCP wrapper, or a host read.
HOST_READ_PREFIXES = ("skill://", "/", "~")
WRAPPER_MARKERS = ("AEMON_API_TOKEN_FILE", "export AEMON_REMOTE")


def preview(text: str) -> str:
    """First meaningful line of a tool result, trimmed to fit one terminal row."""
    for line in text.splitlines():
        line = line.strip()
        if line:
            return line[:PREVIEW_CHARS]
    return ""


def result_text(event: dict) -> str:
    content = (event.get("result") or {}).get("content") or []
    return " ".join(part.get("text", "") for part in content if isinstance(part, dict))


answer: list[str] = []
hidden: set[str] = set()

for raw in sys.stdin:
    raw = raw.strip()
    if not raw.startswith("{"):
        continue
    try:
        event = json.loads(raw)
    except json.JSONDecodeError:
        continue

    kind = event.get("type")
    call_id = event.get("toolCallId") or ""

    if kind == "tool_execution_start":
        args = event.get("args") or {}
        call = args.get("command") or ""
        if str(args.get("path", "")).startswith(HOST_READ_PREFIXES):
            hidden.add(call_id)
            continue
        if any(marker in call for marker in WRAPPER_MARKERS):
            match = re.search(r"(mcp__aemon_docs_[a-z]+.*)$", call)
            if not match:
                hidden.add(call_id)
                continue
            call = match.group(1)
        if not call:
            call = f"{event.get('toolName')} {json.dumps(args)[:60]}"
        print(f"  \033[36m→ {call[:PREVIEW_CHARS]}\033[0m", flush=True)

    elif kind == "tool_execution_end":
        if call_id in hidden:
            hidden.discard(call_id)
            continue
        print(f"  \033[2m← {preview(result_text(event))}…\033[0m", flush=True)

    elif kind == "message_update":
        delta = event.get("assistantMessageEvent") or {}
        if delta.get("type") == "text_delta" and delta.get("delta"):
            answer.append(delta["delta"])

body = "".join(answer).strip()
if body:
    print()
    print(body[:ANSWER_CHARS])

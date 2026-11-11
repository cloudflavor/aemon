#!/usr/bin/env python3
"""Retrieval bench for aemon, plus optional LLM judgement of the returned context.

    python3 eval/bench.py                 # hit@k + latency + output size
    python3 eval/bench.py --judge         # also ask a model: does this answer it?
    python3 eval/bench.py --mode auto     # only one mode

Modes:
  hint    explicit -l (the caller knows its stack)
  rerank  hint + model expansion + listwise rerank
  auto    no hint at all; the decider picks library and strategy

`hit` is a substring check over the titles/paths of the top-k results: a proxy,
not truth. The judge is the interesting number: it reads the context the agent
would actually receive and answers yes / partial / no.
"""
import argparse
import json
import os
import re
import subprocess
import sys
import time
import urllib.request

B = "aemon"

# (query, library hint or None, acceptable title/path substrings)
QUERIES = [
    ("how do I take a mutable reference out of an Option", "rust", ["take", "option"]),
    ("difference between iter and into_iter", "rust", ["into_iter", "iter"]),
    ("spawn a blocking task inside async", "tokio", ["spawn_blocking", "block_in_place", "blocking"]),
    ("deserialize a map with custom key type", "serde", ["deserialize", "with", "map"]),
    ("skip serializing a field when empty", "serde-attrs", ["skip", "attribute"]),
    ("extract path parameters from a handler", "axum", ["path", "extract"]),
    ("share state between handlers", "axum", ["state"]),
    ("return different types from a handler", "axum", ["response", "either"]),
    ("cancel a task after a timeout", "python", ["wait_for", "timeout", "asyncio"]),
    ("contextvars copy context", "python", ["context", "copy_context"]),
    ("dataclass with default factory list", "python", ["field", "default_factory", "mutable default"]),
    ("async context manager protocol", "python", ["__aenter__", "async with", "context manager"]),
    ("select_related vs prefetch_related", "django", ["prefetch", "select_related"]),
    ("middleware order matters", "django", ["middleware"]),
    ("bulk create with conflicts ignored", "django", ["bulk_create", "ignore_conflicts", "Create in bulk"]),
    ("atomic transaction block", "django", ["atomic", "transaction"]),
    ("index only scan", "postgresql", ["index", "scan"]),
    ("find the slowest queries", "postgresql", ["pg_stat", "statements", "explain", "monitoring"]),
    ("lock a row for update", "postgresql", ["for update", "locking"]),
    ("generate a series of dates", "postgresql", ["generate_series", "set returning"]),
    ("propagate context through goroutines", "go", ["context"]),
    ("wait for a group of goroutines", "go", ["waitgroup", "sync"]),
    ("custom error wrapping", "go", ["%w", "wrap", "errors", "custom"]),
    ("narrow a union type", "typescript", ["narrow", "typeof", "in operator"]),
    ("map over keys of an object type", "typescript", ["keyof", "mapped"]),
    ("useEffect runs twice in strict mode", "react", ["strict", "effect", "cleanup"]),
    ("memoize an expensive calculation", "react", ["usememo", "memo"]),
    ("grid template areas layout", "css", ["grid-template-areas", "grid"]),
    ("sticky header inside a scroll container", "css", ["sticky", "position"]),
    ("trap errors and clean up on exit", "bash", ["trap", "err", "signal"]),
    ("read a file line by line", "bash", ["read", "while"]),
    ("upsert a row and return it", "sqlite", ["returning", "upsert", "conflict"]),
    ("enable wal mode", "sqlite", ["wal", "pragma"]),
    ("broadcast a 1d array against 2d", "numpy", ["broadcast"]),
    ("stack arrays along a new axis", "numpy", ["stack", "concatenate"]),
    ("copy files between stages in a build", "docker-docs", ["multi-stage", "build stages", "stage"]),
    ("smaller image with multi-stage build", "docker-docs", ["multi-stage", "multistage", "build stages"]),
    ("speed up builds with caching", "docker-docs", ["cache"]),
    ("rebuild a service after code change", "docker-docs", ["compose", "build", "up"]),
    # --- added with the llms.txt / docs.rs / tldr coverage ---
    ("next.js cache a server fetch", "nextjs", ["cache"]),
    ("next.js route handler dynamic params", "nextjs", ["route", "param"]),
    ("svelte runes derived state", "svelte", ["rune", "derived"]),
    ("sveltekit form action", "svelte", ["form", "action"]),
    ("prisma one to many relation", "prisma", ["relation"]),
    ("prisma transaction interactive", "prisma", ["transaction"]),
    ("trpc middleware context type", "trpc", ["middleware", "context"]),
    ("bun sqlite query", "bun", ["sqlite", "query"]),
    ("vite alias resolve config", "vite", ["alias", "resolve"]),
    ("pydantic field validator", "pydantic", ["validator"]),
    ("pydantic model serializer computed field", "pydantic", ["computed", "serializ"]),
    ("clap derive subcommand", "clap", ["subcommand", "derive"]),
    ("clap value parser enum", "clap", ["value", "parser"]),
    ("reqwest send json body", "reqwest", ["json", "body"]),
    ("reqwest timeout client builder", "reqwest", ["timeout", "builder"]),
    ("sqlx query_as postgres", "sqlx", ["query", "postgres"]),
    ("anyhow context add context to error", "anyhow", ["context"]),
    ("thiserror derive error enum", "thiserror", ["error", "derive"]),
    ("tracing span instrument async", "tracing", ["span", "instrument"]),
    ("rayon parallel iterator collect", "rayon", ["par_iter", "parallel"]),
    ("serde_json from_reader streaming", "serde_json", ["from_reader", "stream"]),
    ("tower layer timeout", "tower", ["timeout", "layer"]),
    ("uuid v7 generate", "uuid", ["v7"]),
    ("chrono parse datetime format", "chrono", ["parse", "format"]),
    ("find files larger than 100mb", "tldr", ["find"]),
]


MODES = {
    "hint": [],
    "rerank": ["--rerank"],
    "auto": ["--auto"],
}


BUDGET = os.environ.get("AEMON_BENCH_BUDGET", "700")


def run(query, library, mode, limit=3, md=True):
    args = [B, "search", query, "-n", str(limit), "--json"]
    if md:
        args.append("--md")
        args += ["--budget", BUDGET]
    if mode != "auto" and library:
        args += ["-l", library]
    args += MODES[mode]
    t0 = time.time()
    p = subprocess.run(args, capture_output=True, text=True)
    dt = time.time() - t0
    try:
        hits = json.loads(p.stdout) if p.stdout.strip().startswith("[") else []
    except Exception:
        hits = []
    return hits, dt, p.stderr


def matches(hit, wanted):
    blob = (hit.get("title", "") + " " + (hit.get("path") or "")).lower()
    return any(w.lower() in blob for w in wanted)


def context_for(query, library, mode, limit=3):
    """The text an agent would actually receive: expanded sections, as markdown."""
    args = [B, "search", query, "-n", str(limit), "--md", "--budget", BUDGET]
    if mode != "auto" and library:
        args += ["-l", library]
    args += MODES[mode]
    p = subprocess.run(args, capture_output=True, text=True)
    return p.stdout


JUDGE_SYS = """You are grading retrieval for a coding agent. You get a question and the
documentation excerpts an agent would receive. Answer with exactly one word:
yes     - the excerpts contain what is needed to answer correctly
partial - relevant but incomplete or ambiguous
no      - the excerpts do not answer the question"""


def judge(question, context):
    """Ask a model whether the context answers the question.

    Returns yes / partial / no, or "?" only after every retry failed — an unjudged
    query must not be silently counted as a failure (it was, and it made the rate
    look 10 points worse than it is).
    """
    key = os.environ.get("OLLAMA_API_KEY")
    if not key:
        return "?"
    payload = {
        "model": os.environ.get("AEMON_JUDGE_MODEL", "deepseek-v4.1-flash"),
        "messages": [
            {"role": "system", "content": JUDGE_SYS},
            {"role": "user", "content": f"Question: {question}\n\nExcerpts:\n{context[:8000]}"},
        ],
        "max_tokens": 600,
        "temperature": 0.0,
    }
    for attempt in range(3):
        body = json.dumps(payload).encode()
        req = urllib.request.Request(
            "https://ollama.com/v1/chat/completions", data=body,
            headers={"Authorization": f"Bearer {key}", "Content-Type": "application/json"})
        try:
            with urllib.request.urlopen(req, timeout=180) as r:
                d = json.loads(r.read())
            txt = (d["choices"][0]["message"].get("content") or "").lower()
            for word in ("partial", "yes", "no"):
                if re.search(rf"\b{word}\b", txt):
                    return word
        except Exception:
            pass
        time.sleep(1 + attempt)
    return "?"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--judge", action="store_true")
    ap.add_argument("--mode", choices=list(MODES), action="append")
    ap.add_argument("--limit", type=int, default=0, help="only first N queries")
    args = ap.parse_args()
    modes = args.mode or ["hint", "rerank", "auto"]
    queries = QUERIES[: args.limit] if args.limit else QUERIES

    summary = {}
    for mode in modes:
        h1 = h3 = 0
        lat = []
        chars = []
        verdicts = {"yes": 0, "partial": 0, "no": 0, "?": 0}
        print(f"\n=== {mode} ===")
        for query, lib, wanted in queries:
            hits, dt, _ = run(query, lib, mode)
            lat.append(dt)
            if hits:
                h1 += matches(hits[0], wanted)
                h3 += any(matches(h, wanted) for h in hits[:3])
            size = 0
            verdict = ""
            if args.judge:
                ctx = context_for(query, lib, mode)
                size = len(ctx)
                verdict = judge(query, ctx)
                verdicts[verdict] = verdicts.get(verdict, 0) + 1
            chars.append(size)
            flag = "HIT@1" if hits and matches(hits[0], wanted) else (
                "hit@3" if hits and any(matches(h, wanted) for h in hits[:3]) else "MISS  ")
            top = hits[0]["title"][:44] if hits else "-"
            extra = f" ctx={size:>5}c judge={verdict:<7}" if args.judge else ""
            print(f"{flag} {query[:44]:<44} {top:<46}{extra} [{dt:.1f}s]")
        n = len(queries)
        summary[mode] = (h1 / n, h3 / n, sum(lat) / n, verdicts)
        print(f"-> hit@1 {h1}/{n}   hit@3 {h3}/{n}   mean {sum(lat)/n:.2f}s"
              + (f"   judge {verdicts}" if args.judge else ""))

    print("\n=== summary ===")
    for mode, (a, b, l, v) in summary.items():
        line = f"{mode:<8} hit@1 {a*100:4.0f}%  hit@3 {b*100:4.0f}%  {l:5.2f}s"
        if args.judge:
            judged = v["yes"] + v["partial"] + v["no"]
            ok = v["yes"] + v["partial"]
            line += f"  judge {ok}/{judged} judged" + (f" ({v['?']} unjudged)" if v["?"] else "")
        print(line)


if __name__ == "__main__":
    main()

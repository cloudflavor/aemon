#!/usr/bin/env python3
"""End-to-end eval for `aemon search --auto`: no -d/-l hint at all.

Checks two things per case: did the decider pick the right library, and did the
right page make it into the top 3. Run from the repo root:

    python3 eval/auto.py
"""
import json
import subprocess
import sys
import time

B = "./target/release/aemon"

# (query, acceptable libraries, page/title substrings that would answer it)
CASES = [
    ("upsert on conflict",              {"sqlite", "postgresql", "duckdb"}, ["upsert", "conflict"]),
    ("why is my docker build slow",     {"docker", "fastapi"},              ["cache"]),
    ("useEffect cleanup",               {"react"},                         ["cleanup"]),
    ("borrow checker",                  {"rust"},                          ["ch10", "borrow checker"]),
    ("dataclass frozen",                {"python"},                        ["dataclass", "frozen"]),
    ("contextvars",                     {"python"},                        ["contextvars"]),
    ("middleware ordering",             {"django"},                        ["middleware"]),
    ("vacuum full lock",                {"postgresql"},                    ["vacuum"]),
    ("grid-template-areas",             {"css"},                           ["grid"]),
    ("max_connections",                 {"postgresql", "sqlite"},          ["max_connections", "kernel-resources"]),
    ("select_related prefetch_related", {"django"},                        ["optimization", "select_related"]),
    ("trap signal handler",             {"bash"},                          ["trap"]),
    ("asyncio wait_for timeout",        {"python"},                        ["asyncio-task", "wait_for"]),
    ("broadcasting rules",              {"numpy"},                         ["broadcast"]),
    ("context cancellation",            {"go"},                            ["context"]),
]

extra = sys.argv[1:] if len(sys.argv) > 1 else []
lib_ok = page_ok = both = 0
t_all = time.time()
for q, libs, want in CASES:
    t0 = time.time()
    out = subprocess.run([B, "search", q, "--auto", "-n", "3", "--json"] + extra,
                         capture_output=True, text=True)
    dt = time.time() - t0
    try:
        hits = json.loads(out.stdout) if out.stdout.strip().startswith("[") else []
    except Exception:
        hits = []
    got_lib = hits[0].get("library", "") if hits else "-"
    L = any(h.lower().split("~")[0] in libs for h in [got_lib])
    P = any(
        any(w.lower() in (h.get("title", "") + " " + (h.get("path") or "")).lower() for w in want)
        for h in hits[:3]
    )
    lib_ok += L
    page_ok += P
    both += L and P
    flag = "OK  " if (L and P) else ("lib?" if L else ("page?" if P else "MISS"))
    print(f"{flag} {q:<32} lib={got_lib:<14} top={hits[0]['title'][:40] if hits else '-':<42} [{dt:.1f}s]")

n = len(CASES)
print(f"\nlibrary right {lib_ok}/{n}   answer in top3 {page_ok}/{n}   both {both}/{n}   total {time.time()-t_all:.0f}s")

#!/usr/bin/env python3
"""Retrieval eval set. Run: python3 eval/queries.py  (from the repo root)."""
import json, subprocess, sys, time
B = "./target/release/docsx"
CASES = [
  ("rust",            "borrow checker",                  ["ch10-03", "Borrow Checker"]),
  ("rust",            "option unwrap_or_else",           ["unwrap_or_else"]),
  ("python~3.13",     "contextvars",                     ["contextvars"]),
  ("python~3.13",     "asyncio timeout wait_for",         ["asyncio-task", "wait_for"]),
  ("django~6.1",      "select_related prefetch_related", ["optimization", "select_related"]),
  ("django~6.1",      "middleware ordering",              ["middleware"]),
  ("postgresql~16",   "max_connections",                  ["kernel-resources", "max_connections", "config"]),
  ("postgresql~16",   "vacuum full lock",                 ["vacuum", "routine-vacuuming"]),
  ("typescript",      "satisfies operator narrowing",     ["satisfies"]),
  ("go",              "context cancellation",             ["context"]),
  ("bash",            "trap signal exint",                ["trap", "signals"]),
  ("react",           "useEffect cleanup",                ["cleanup"]),
  ("sqlite",          "upsert on conflict",               ["upsert", "lang_upsert", "conflict"]),
  ("numpy~2.1",       "broadcasting rules",               ["broadcasting", "basics.broadcasting"]),
  ("css",             "grid template areas",              ["grid", "template-areas"]),
]
h1 = h3 = 0
rows=[]
for doc, q, want in CASES:
    extra = sys.argv[1:] if len(sys.argv) > 1 else []
    t0 = time.time()
    out = subprocess.run([B,"search",q,"-d",doc,"-n","5","--json"] + extra, capture_output=True,text=True)
    dt = time.time() - t0
    try: hits = json.loads(out.stdout) if out.stdout.strip().startswith("[") else []
    except Exception: hits = []
    def match(h): 
        blob = (h.get("title","")+" "+h.get("path","")).lower()
        return any(w.lower() in blob for w in want)
    r1 = bool(hits) and match(hits[0])
    r3 = any(match(h) for h in hits[:3])
    h1 += r1; h3 += r3
    rows.append((doc, q, r1, r3, (hits[0]["title"][:46] if hits else "-") + f"  [{dt:.1f}s]"))
for doc,q,r1,r3,t in rows:
    print(f"{'HIT@1' if r1 else ('hit@3' if r3 else 'MISS '):6} {doc:<15} {q:<32} {t}")
n=len(CASES)
print(f"\nhit@1 {h1}/{n}  ({100*h1//n}%)    hit@3 {h3}/{n}  ({100*h3//n}%)")

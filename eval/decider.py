#!/usr/bin/env python3
"""Does the decider do its job?

For every bench query, run `docsx search --auto` and read the plan from stderr:
  * is the expected library in `plan.libraries`? at position 1?
  * is the library of the winning hit the expected one?
  * what strategy did it choose (symbols / expand / rerank / candidates)?
  * did the chosen strategy correlate with a hit or a miss?

    python3 eval/decider.py [--limit N]
"""
import argparse
import json
import re
import subprocess
import sys

sys.path.insert(0, "eval")
from bench import QUERIES  # noqa: E402

PLAN_RE = re.compile(
    r"plan: libraries=\[(?P<libs>[^\]]*)\] intent=(?P<intent>\S+) symbols=(?P<sym>\w+) "
    r"expand=(?P<exp>\w+) rerank=(?P<rer>\w+) candidates=(?P<cand>\d+)"
)


def run(query):
    p = subprocess.run(
        ["docsx", "search", query, "--auto", "-n", "3", "--json"],
        capture_output=True, text=True,
    )
    plan = PLAN_RE.search(p.stderr)
    try:
        hits = json.loads(p.stdout) if p.stdout.strip().startswith("[") else []
    except Exception:
        hits = []
    return (plan.groupdict() if plan else None), hits, p.stderr


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--limit", type=int, default=0)
    args = ap.parse_args()
    queries = QUERIES[: args.limit] if args.limit else QUERIES

    in_list = top1 = hit_lib = 0
    strategies = {}
    rows = []
    for query, lib, wanted in queries:
        plan, hits, err = run(query)
        if not plan:
            rows.append((query, "-", "-", "-", "NO PLAN", err.strip()[:60]))
            continue
        libs = [x.strip() for x in plan["libs"].split(",") if x.strip()]
        good = [l for l in libs if l == lib]
        got = hits[0]["library"] if hits else "-"
        ok_lib = lib in libs
        ok_top1 = bool(libs) and libs[0] == lib
        in_list += ok_lib
        top1 += ok_top1
        hit_lib += (got == lib)
        key = f"{plan['intent']}/{'S' if plan['sym']=='true' else '-'}{'E' if plan['exp']=='true' else '-'}{'R' if plan['rer']=='true' else '-'}"
        strategies[key] = strategies.get(key, 0) + 1
        rows.append((query, ",".join(libs) or "-", plan["intent"], plan["cand"], got, ""))

    for q, libs, intent, cand, got, note in rows:
        print(f"{q[:44]:<44} plan=[{libs[:34]:<34}] {intent:<8} c={cand:<3} hit_lib={got:<12} {note}")
    n = len(queries)
    print(f"\nexpected library in plan: {in_list}/{n} ({100*in_list//n}%)"
          f"   as first choice: {top1}/{n} ({100*top1//n}%)")
    print(f"winning hit's library is the expected one: {hit_lib}/{n} ({100*hit_lib//n}%)")
    print("\nstrategies:", dict(sorted(strategies.items(), key=lambda x: -x[1])))


if __name__ == "__main__":
    main()

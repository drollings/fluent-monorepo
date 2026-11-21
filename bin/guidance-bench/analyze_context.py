#!/usr/bin/env python3
"""M4c scoring: table recall (file-set, M1 style) + context marginal
gain + distractor precision.

- table_recall = |table ∩ truth| / |truth|
- marginal gain = |(table ∪ context) ∩ truth| / |truth| − table_recall
  (context must never decrease recall; full gain = uncapped gain)
- distractor check: distract_a.rs / distract_b.rs must never appear in
  context lines (unconnected by construction).
"""
import json
import os
import re
import sys
from collections import defaultdict

# Single home: harness-internal paths resolve beside this script (vendored
# out of /tmp/zg_guidance_bench by move, not copy). External inputs that
# stay put (corpora, historical run outputs) keep their absolute paths.
HERE = os.path.dirname(os.path.abspath(__file__))
BENCH = HERE
GOLDEN = os.path.join(BENCH, "context_golden.jsonl")
EXPLAIN_ROW = re.compile(r"^\|\s*([^|]+?)\s*\|\s*([^|]+?)\s*\|\s*([\d.]+)\s*\|")
CONTEXT_LINE = re.compile(r"^-\s+(\S+)\s+\S+\s+\S+\s+\S+\s+\S+\s+")
DISTRACTORS = {"distract_a.rs", "distract_b.rs"}


def base(p):
    return os.path.basename(p.strip().lstrip("./"))


def parse(stdout):
    table, context = [], []
    in_table = False
    for line in stdout.splitlines():
        s = line.strip()
        if s.startswith("|"):
            in_table = True
            m = EXPLAIN_ROW.match(s)
            if m and m.group(1).strip().lower() != "name" and set(m.group(1).strip()) != set("- "):
                table.append(base(m.group(2)))
            continue
        if s.startswith("### Context"):
            in_table = False
            continue
        if s.startswith("- ") and not in_table:
            m = CONTEXT_LINE.match(s)
            if m:
                context.append(base(m.group(1)))
    return table, context


def main():
    names = sys.argv[1:] or ["uncapped", "8", "5", "3"]
    golden = {json.loads(l)["id"]: json.loads(l) for l in open(GOLDEN)}
    print("=" * 80)
    print("M4c CONTEXT sweep (table recall / marginal gain / distractor check)")
    print("=" * 80)
    gains = {}
    for name in names:
        path = os.path.join(BENCH, f"context_sweep_{name}.jsonl")
        if not os.path.exists(path):
            print(f"[{name}] MISSING {path}")
            continue
        recs = [json.loads(l) for l in open(path)]
        by_label = defaultdict(list)
        for r in recs:
            by_label[r["label"]].append(r)
        print(f"--- cap={name} ---")
        total_gain = 0.0
        for qid, g in golden.items():
            truth = {base(f) for f in g["relevant"]}
            reps = [f"C-{name}-{qid}-{rep}" for rep in (1, 2)]
            if reps[0] not in by_label:
                print(f"  {qid} MISSING")
                continue
            outs = [parse(by_label[l][0]["stdout"]) for l in reps]
            assert outs[0] == outs[1], f"unstable {qid}@{name}: {outs}"
            table, context = outs[0]
            tset, cset = set(table), set(context)
            assert not (cset & set(table)), f"table/context overlap {qid}@{name}"
            table_recall = len(tset & truth) / len(truth)
            gain = len((tset | cset) & truth) / len(truth) - table_recall
            total_gain += gain
            dhit = sorted(cset & DISTRACTORS)
            flag = "" if not dhit else f"  <-- DISTRACTOR {dhit}"
            print(f"  {qid} table={table_recall:.3f} |table|={len(tset)} "
                  f"+gain={gain:.3f} |ctx|={len(cset)} ctx={sorted(cset)[:6]}{flag}")
            assert not dhit, f"distractor in context {qid}@{name}"
        gains[name] = total_gain
        print(f"  total marginal gain: {total_gain:.3f}")
    print("gains:", {k: round(v, 3) for k, v in gains.items()})


if __name__ == "__main__":
    main()

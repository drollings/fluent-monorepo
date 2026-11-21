#!/usr/bin/env python3
"""M1 runner: fresh index+sync both corpora, then per golden NL query x N reps
run `guidance explain` AND `guidance search --fuse` (same queries, for the
M1c port-vs-keep comparison). All runs go through measure.py (cold process,
wall + peak tree RSS). Appends to explain_results.jsonl.

Mirrors run_bench.py phase structure; scoring lives in analyze_explain.py
(truth-diff file-set scoring in the style of analyze.py).
"""
import json
import os
import shutil
import subprocess
import sys

# Single home: see analyze_context.py.
HERE = os.path.dirname(os.path.abspath(__file__))
M = os.path.join(HERE, "measure.py")
OUT = os.path.join(HERE, "explain_results.jsonl")
GOLDEN = os.path.join(HERE, "explain_golden.jsonl")
GUIDE = "/opt/src/rust/monorepo/target/debug/guidance"
FIX = "/tmp/p6ab"
SCALE = "/tmp/bench-scale"
REPS = 3


def m(label, cwd, *cmd):
    r = subprocess.run(
        [sys.executable, M, "--out", OUT, "--label", label, "--cwd", cwd,
         "--", *cmd],
        capture_output=True, text=True,
    )
    print(r.stdout.strip())
    if r.returncode != 0:
        print("HARNESS FAIL", r.stderr[-500:])


def wipe(corpus):
    for d in (".guidance", ".guidance.db"):
        p = os.path.join(corpus, d)
        if os.path.isdir(p):
            shutil.rmtree(p)
        elif os.path.isfile(p):
            os.remove(p)


def fresh_index(corpus, tag):
    wipe(corpus)
    m(f"{tag}-index", corpus, GUIDE, "index", ".",
      "--workspace", corpus, "--json-dir", os.path.join(corpus, ".guidance"))
    m(f"{tag}-sync", corpus, GUIDE, "sync",
      "--workspace", corpus, "--json-dir", os.path.join(corpus, ".guidance"),
      "--db", os.path.join(corpus, ".guidance.db"))


def main():
    if os.path.exists(OUT):
        os.remove(OUT)
    # Phase 0: fresh index+sync so floors are on the current binary.
    fresh_index(FIX, "M1-fix")
    fresh_index(SCALE, "M1-scale")
    golden = [json.loads(l) for l in open(GOLDEN)]
    corpora = {"fix": FIX, "scale": SCALE}
    for g in golden:
        corpus = corpora[g["corpus"]]
        db = os.path.join(corpus, ".guidance.db")
        gd = os.path.join(corpus, ".guidance")
        for rep in range(1, REPS + 1):
            m(f"E-{g['id']}-explain-{rep}", corpus, GUIDE, "explain",
              g["query"], "--workspace", corpus, "--guidance", gd,
              "--db", db, "--limit", "10")
            m(f"E-{g['id']}-fuse-{rep}", corpus, GUIDE, "search",
              g["query"], "--fuse", "--limit", "10",
              "--workspace", corpus, "--db", db)
    print("done M1")


if __name__ == "__main__":
    sys.exit(main())

#!/usr/bin/env python3
"""Semantic bench runner: fresh index+sync the real-code corpus, then per
paraphrase/concept query x N reps run `guidance search --fuse` (same queries
for the floors log). All runs go through measure.py (cold process, wall +
peak tree RSS). Appends to semantic_results.jsonl.

Mirrors run_explain_bench.py phase structure; scoring lives in
analyze_semantic.py (relevant-set recall + hit@5 + P@5 in the
analyze_explain.py file-set-diff style). The vector-enabled leg is probed
separately: without an embedding backend the `search --vector` path
declines by design, so floors are FTS+lemma with the vector leg marked
uncovered (same honesty rule as the fused baseline).
"""
import json
import os
import shutil
import subprocess
import sys

# Single home: see analyze_context.py.
HERE = os.path.dirname(os.path.abspath(__file__))
M = os.path.join(HERE, "measure.py")
OUT = os.path.join(HERE, "semantic_results.jsonl")
GOLDEN = os.path.join(HERE, "semantic_golden.jsonl")
GUIDE = "/opt/src/rust/monorepo/target/debug/guidance"
REAL = "/tmp/bench-real"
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


def vector_backend_present(corpus):
    """Probe the vector-enabled path: returns True only when a backend
    answers instead of declining. No backend -> leg marked uncovered."""
    db = os.path.join(corpus, ".guidance.db")
    r = subprocess.run(
        [GUIDE, "search", "retry backoff", "--vector", "--limit", "3",
         "--workspace", corpus, "--db", db],
        capture_output=True, text=True, cwd=corpus,
    )
    out = (r.stdout + r.stderr).lower()
    return "needs an embedding backend" not in out and r.returncode == 0


def main():
    if os.path.exists(OUT):
        os.remove(OUT)
    fresh_index(REAL, "SEM-real")
    golden = [json.loads(l) for l in open(GOLDEN)]
    db = os.path.join(REAL, ".guidance.db")
    for g in golden:
        for rep in range(1, REPS + 1):
            m(f"S-{g['id']}-fuse-{rep}", REAL, GUIDE, "search",
              g["query"], "--fuse", "--limit", "10",
              "--workspace", REAL, "--db", db)
    vec = vector_backend_present(REAL)
    print(f"vector leg: {'present' if vec else 'uncovered (no embedding backend)'}")
    if vec:
        for g in golden:
            if g["kind"] == "control":
                continue
            for rep in range(1, REPS + 1):
                m(f"S-{g['id']}-vec-{rep}", REAL, GUIDE, "search",
                  g["query"], "--vector", "--limit", "10",
                  "--workspace", REAL, "--db", db)
    print("done semantic")


if __name__ == "__main__":
    sys.exit(main())

#!/usr/bin/env python3
"""M5b spike runner: guide-fuse only (the only cells fusion touches),
5 reps, same labels as run_bench.py phase C. Usage: m5_fused.py <out>."""
import os
import subprocess
import sys

# Single home: see analyze_context.py.
HERE = os.path.dirname(os.path.abspath(__file__))
M = os.path.join(HERE, "measure.py")
GUIDE = "/opt/src/rust/monorepo/target/debug/guidance"
FIX = "/tmp/p6ab"
SCALE = "/tmp/bench-scale"
QUERIES = [
    ("F1", FIX, "findNeedle1"), ("F2", FIX, "validate_total_3"),
    ("F3", FIX, "needle"), ("F4", FIX, "functions"), ("F5", FIX, "runners"),
    ("F6a", FIX, "検索"), ("F6b", FIX, "函数"),
    ("S1", SCALE, "scale_needle_042"), ("S2", SCALE, "scale_shared_token"),
    ("S3", SCALE, "box"), ("S4", SCALE, "tsNeedle_17"),
]

def main():
    out = sys.argv[1]
    for (qid, corpus, q) in QUERIES:
        for rep in range(1, 6):
            r = subprocess.run(
                [sys.executable, M, "--out", out,
                 "--label", f"C-{qid}-guide-fuse-{rep}", "--cwd", corpus,
                 "--", GUIDE, "search", q, "--fuse", "--limit", "10",
                 "--workspace", corpus,
                 "--db", f"{corpus}/.guidance.db"],
                capture_output=True, text=True,
            )
            print(r.stdout.strip())
            if r.returncode != 0:
                print("HARNESS FAIL", r.stderr[-500:])

if __name__ == "__main__":
    main()

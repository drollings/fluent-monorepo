#!/usr/bin/env python3
"""M4c budget sweep: for each cap candidate, rebuild with the pinned
const, fresh index+sync the connected fixture, run the context golden
queries, and score table recall + context marginal gain + distractor
precision (see analyze_context.py). The sweep picks the smallest cap
with full marginal gain on the calibration queries.
"""
import json
import os
import re
import shutil
import subprocess
import sys

# Single home: see analyze_context.py.
HERE = os.path.dirname(os.path.abspath(__file__))
BENCH = HERE
M = os.path.join(BENCH, "measure.py")
GUIDE = "/opt/src/rust/monorepo/target/debug/guidance"
CALIB = "/tmp/m4calib"
GOLDEN = os.path.join(BENCH, "context_golden.jsonl")
CONST_PATH = "/opt/src/rust/monorepo/src/bin/guidance/src/search.rs"


def set_cap(cap):
    src = open(CONST_PATH).read()
    new = re.sub(
        r"pub const EXPLAIN_CONTEXT_BUDGET: usize = [^;]+;",
        f"pub const EXPLAIN_CONTEXT_BUDGET: usize = {cap};",
        src,
    )
    assert "pub const EXPLAIN_CONTEXT_BUDGET" in src
    open(CONST_PATH, "w").write(new)


def m(out, label, cwd, *cmd):
    r = subprocess.run(
        [sys.executable, M, "--out", out, "--label", label, "--cwd", cwd,
         "--", *cmd],
        capture_output=True, text=True,
    )
    print(r.stdout.strip())
    if r.returncode != 0:
        print("HARNESS FAIL", r.stderr[-500:])


def main():
    caps = {"8": "8", "5": "5", "3": "3"}
    golden = [json.loads(l) for l in open(GOLDEN)]
    for name, cap in caps.items():
        set_cap(cap)
        r = subprocess.run(
            ["cargo", "build", "--bin", "guidance"],
            cwd="/opt/src/rust/monorepo", capture_output=True, text=True,
        )
        assert r.returncode == 0, r.stderr[-1000:]
        for d in (".guidance", ".guidance.db"):
            p = os.path.join(CALIB, d)
            if os.path.isdir(p):
                shutil.rmtree(p)
            elif os.path.isfile(p):
                os.remove(p)
        out = os.path.join(BENCH, f"context_sweep_{name}.jsonl")
        if os.path.exists(out):
            os.remove(out)
        m(out, f"C-{name}-index", CALIB, GUIDE, "index", ".",
          "--workspace", CALIB, "--json-dir", os.path.join(CALIB, ".guidance"))
        m(out, f"C-{name}-sync", CALIB, GUIDE, "sync",
          "--workspace", CALIB, "--json-dir", os.path.join(CALIB, ".guidance"),
          "--db", os.path.join(CALIB, ".guidance.db"))
        for g in golden:
            for rep in (1, 2):
                m(out, f"C-{name}-{g['id']}-{rep}", CALIB, GUIDE, "explain",
                  g["query"], "--workspace", CALIB,
                  "--guidance", os.path.join(CALIB, ".guidance"),
                  "--db", os.path.join(CALIB, ".guidance.db"),
                  "--limit", "10")
    print("sweep done")


if __name__ == "__main__":
    sys.exit(main())

#!/usr/bin/env python3
"""Process-tree peak-RSS + wall-time harness.

Spawns a command, polls /proc/<pid>/status VmRSS for the whole process
tree every INTERVAL_S, records peak total RSS (root + live descendants),
wall time, exit code, and captured stdout/stderr.

Usage:
  measure.py --out results.jsonl --label <name> -- <cmd> [args...]
Appends one JSON record per invocation to <out>.
"""
import argparse
import json
import os
import subprocess
import sys
import threading
import time


def tree_pids(root):
    """All live pids in root's process tree (root + descendants).

    Walks /proc/<pid>/task/*/children (no fork, ~microseconds).
    """
    seen = set()
    stack = [root]
    while stack:
        pid = stack.pop()
        if pid in seen:
            continue
        seen.add(pid)
        try:
            task_dir = f"/proc/{pid}/task"
            for tid in os.listdir(task_dir):
                try:
                    with open(f"{task_dir}/{tid}/children") as f:
                        for c in f.read().split():
                            try:
                                stack.append(int(c))
                            except ValueError:
                                pass
                except Exception:
                    pass
        except Exception:
            pass
    return seen


def vmrss_kb(pid):
    try:
        with open(f"/proc/{pid}/status") as f:
            for line in f:
                if line.startswith("VmRSS:"):
                    return int(line.split()[1])
    except Exception:
        return 0
    return 0


def vmhwm_kb(pid):
    try:
        with open(f"/proc/{pid}/status") as f:
            for line in f:
                if line.startswith("VmHWM:"):
                    return int(line.split()[1])
    except Exception:
        return 0
    return 0


INTERVAL_S = 0.002


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", required=True)
    ap.add_argument("--label", required=True)
    ap.add_argument("--cwd", default=None)
    ap.add_argument("cmd", nargs=argparse.REMAINDER)
    args = ap.parse_args()
    cmd = [c for c in args.cmd if c != "--"]
    t0 = time.monotonic()
    p = subprocess.Popen(
        cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, cwd=args.cwd
    )
    peak = 0
    samples = 0
    hwm_root = 0
    # Drain pipes on a thread from the start: a child writing more than
    # the 64 KiB pipe buffer would otherwise block forever while the
    # parent spins on poll() (classic deadlock; bit large fused outputs).
    drained = {}
    drainer = threading.Thread(
        target=lambda: drained.update([("io", p.communicate())]), daemon=True
    )
    drainer.start()
    while drainer.is_alive():
        total = 0
        for pid in tree_pids(p.pid):
            total += vmrss_kb(pid)
        if total > peak:
            peak = total
        try:
            hwm_root = max(hwm_root, vmhwm_kb(p.pid))
        except Exception:
            pass
        samples += 1
        time.sleep(INTERVAL_S)
    drainer.join()
    out, err = drained["io"]
    wall = time.monotonic() - t0
    rec = {
        "label": args.label,
        "cmd": cmd,
        "wall_s": round(wall, 4),
        "peak_tree_rss_kb": peak,
        "root_hwm_kb": hwm_root,
        "samples": samples,
        "exit": p.returncode,
        "stdout": out.decode("utf-8", "replace"),
        "stderr": err.decode("utf-8", "replace")[-2000:],
    }
    with open(args.out, "a") as f:
        f.write(json.dumps(rec) + "\n")
    print(
        f"{args.label}: wall={wall:.3f}s peak_tree={peak/1024:.1f}MiB "
        f"root_hwm={hwm_root/1024:.1f}MiB exit={p.returncode}"
    )


if __name__ == "__main__":
    sys.exit(main())

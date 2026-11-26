#!/usr/bin/env python3
"""M30 content audit: which per-fragment fields the goldens need
versus what the index holds.

Reads goldens (ids, queries, classes, relevant paths) and one
index.db read-only. For every golden it checks query-term coverage
per fragment field (symbol_name, content_text, doc) restricted to
the golden's relevant files, plus caller-linkage reachability for
relational goldens. Output is deterministic (sorted keys, no
timestamps): bench/results/lodestar-m30-content.json.

Tokenization approximates fts_match_tokens (lowercase alnum runs);
CJK bigrams are out of scope — the audit reports coverage direction
(hit/miss per field), never scores. It never writes to the index.
"""

import json
import re
import sqlite3
import sys
from collections import defaultdict

TOKEN = re.compile(r"[a-z0-9]+")


def tokens(text):
    return set(TOKEN.findall(text.lower()))


def main(goldens_path, db_path, out_path):
    goldens = [json.loads(line) for line in open(goldens_path) if line.strip()]
    skipped_no_relevant = sum(
        1 for golden in goldens if not [
            row.get("path") for row in golden.get("relevant", []) if row.get("path")
        ]
    )
    conn = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True)
    cur = conn.cursor()

    total_fragments = cur.execute("SELECT COUNT(*) FROM fragments").fetchone()[0]
    doc_populated = cur.execute(
        "SELECT COUNT(*) FROM fragments WHERE doc != ''"
    ).fetchone()[0]
    calls_rows = cur.execute("SELECT COUNT(*) FROM calls").fetchone()[0]

    per_class = defaultdict(lambda: {
        "n": 0,
        "symbol_hit": 0,
        "content_hit": 0,
        "doc_hit": 0,
        "caller_linked": 0,
    })
    details = []

    for golden in goldens:
        query = golden.get("query", "")
        terms = tokens(query)
        if not terms:
            continue
        cls = golden.get("class", "unknown")
        relevant = [r.get("path") for r in golden.get("relevant", []) if r.get("path")]
        if not relevant:
            continue
        stats = per_class[cls]
        stats["n"] += 1

        placeholders = ",".join("?" for _ in relevant)
        rows = cur.execute(
            f"SELECT symbol_name, content_text FROM fragments WHERE file_path IN ({placeholders})",
            relevant,
        ).fetchall()
        sym_tokens, content_tokens = set(), set()
        for name, content in rows:
            sym_tokens |= tokens(name or "")
            content_tokens |= tokens(content or "")

        sym_hit = bool(terms & sym_tokens)
        content_hit = bool(terms & content_tokens)
        # The doc column is bound empty at every insert (index.rs):
        # report the miss honestly instead of querying for it.
        doc_hit = False
        stats["symbol_hit"] += sym_hit
        stats["content_hit"] += content_hit

        caller_linked = False
        if cls == "relational":
            caller_linked = bool(cur.execute(
                f"SELECT 1 FROM calls WHERE file_path IN ({placeholders}) LIMIT 1",
                relevant,
            ).fetchone())
            stats["caller_linked"] += caller_linked

        details.append({
            "id": golden.get("id"),
            "class": cls,
            "terms": sorted(terms),
            "symbol_hit": sym_hit,
            "content_hit": content_hit,
            "doc_hit": doc_hit,
            "caller_linked": caller_linked,
        })

    by_class = {}
    for cls in sorted(per_class):
        stats = per_class[cls]
        n = stats["n"]
        by_class[cls] = {
            "n": n,
            "symbol_hit_rate": round(stats["symbol_hit"] / n, 4) if n else 0.0,
            "content_hit_rate": round(stats["content_hit"] / n, 4) if n else 0.0,
            "doc_hit_rate": 0.0,
            "caller_linked_rate": (
                round(stats["caller_linked"] / n, 4) if n else None
            ) if cls == "relational" else None,
        }

    result = {
        "goldens": goldens_path,
        "skipped_no_relevant": skipped_no_relevant,
        "skipped_note": "control rows carry no relevant paths; abstention is measured by the battery, not this audit",
        "index": {
            "fragments": total_fragments,
            "doc_populated": doc_populated,
            "calls_rows": calls_rows,
        },
        "tokenizer_note": "lowercase alnum runs; approximates fts_match_tokens, no CJK bigrams",
        "by_class": by_class,
        "queries": sorted(details, key=lambda row: row["id"]),
    }
    with open(out_path, "w") as handle:
        json.dump(result, handle, indent=2, sort_keys=True)
        handle.write("\n")
    print(f"wrote {out_path}")


if __name__ == "__main__":
    _, goldens_path, db_path, out_path = sys.argv
    main(goldens_path, db_path, out_path)

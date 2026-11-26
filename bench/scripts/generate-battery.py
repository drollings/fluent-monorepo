#!/usr/bin/env python3
"""Generate the G1 validation battery: tune + confirm goldens and paraphrases.

Reads the repo only (never writes outside bench/goldens/). Deterministic:
sorted traversal, stride selection, no RNG, no timestamps in output.
Re-runs on a newer tree may differ; checked-in outputs are pinned by
review and re-runs need a reviewed diff (golden process).

Mining sources (all read-only):
  identifiers  `pub <item> NAME` declarations in shipped Rust code
  doc sentences  `///` first-sentences attached to a nearby item
  literals  distinctive multi-word string literals in shipped code
  commits  subjects + touched files from git history (read-only)
  docs  markdown headings outside eval paths
  controls  deterministic nonsense tokens verified absent

Query discipline (the hygiene contract): every emitted multi-word
non-literal query is checked against the shipped-code blob and
dropped on any hit, so `golden_hygiene_queries_absent_from_shipped_code`
stays green by construction. Literal-class rows are exempt by design
(they name strings that live in the corpus by definition).

Grading is mechanical (defining file = grade 2, referencing files
capped = grade 1) and recorded per-row in `provenance`; human audit
of confirm grades is pending (see the G1 DECISIONS entry).
"""

import json
import re
import subprocess
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent.parent
SRC = REPO / "src"
DOC = REPO / "doc"
GOLDENS = REPO / "bench" / "goldens"
DEV_PATH = GOLDENS / "guidance-dev.jsonl"
CONFIRM_PATH = GOLDENS / "guidance-confirm.jsonl"
PARA_PATH = GOLDENS / "guidance-paraphrase.jsonl"

SKIP_DIR_NAMES = {"tests"}
SKIP_SEGMENTS = ("eval", "corpora")
SKIP_IF_SUBSTR = ("fixture",)

SYMBOL_RE = re.compile(
    r"^\s*pub(\([^)]*\))?\s+(fn|struct|enum|trait|mod|const|static|type)\s+([A-Za-z_][A-Za-z0-9_]*)\b"
)
DOC_RE = re.compile(r"^\s*///\s*(.+?)\s*$")
LITERAL_RE = re.compile(r'"([^"\\]{15,120})"')
HEADING_RE = re.compile(r"^#{1,3}\s+(.{5,80}?)\s*$")

# (tune_target, confirm_every_nth)
BUDGETS = {
    "identifier": (60, 5),
    "concept": (40, 5),
    "relational": (24, 5),
    "literal": (30, 5),
    "doc-prose": (14, 5),
    "negative": (12, 5),
}

PARA_TEMPLATES = {
    "identifier": ["define {x}", "{x} definition"],
    "concept": ["how does {x} work", "explain {x}"],
    "relational": ["what calls {x}", "who calls {x}"],
    "doc-prose": ["describe {h}", "{h} overview"],
}


def is_mined(path: Path) -> bool:
    parts = [p.lower() for p in path.parts]
    if any(seg in SKIP_DIR_NAMES for seg in path.parts):
        return False
    if any(seg in SKIP_SEGMENTS for seg in parts):
        return False
    if any(sub in seg for seg in parts for sub in SKIP_IF_SUBSTR):
        return False
    return True


def shipped_blob() -> str:
    """Concatenated shipped Rust sources (the hygiene lint's corpus)."""
    chunks = []
    for path in sorted(SRC.rglob("*.rs")):
        if any(seg == "tests" for seg in path.parts):
            continue
        try:
            chunks.append(path.read_text())
        except OSError:
            continue
    return "\n".join(chunks)


def stride(items, total):
    """Deterministic spread: evenly spaced prefix of length total."""
    if len(items) <= total:
        return list(items)
    step = len(items) / total
    return [items[int(i * step)] for i in range(total)]


def mine_symbols():
    """(name, kind, repo_rel_path) for shipped pub items, sorted, deduped."""
    out = {}
    for path in sorted(SRC.rglob("*.rs")):
        rel = path.relative_to(REPO)
        if not is_mined(rel):
            continue
        try:
            lines = path.read_text().splitlines()
        except OSError:
            continue
        for line in lines:
            stripped = line.lstrip()
            if stripped.startswith(("//", "*", "#")):
                continue
            m = SYMBOL_RE.match(line)
            if m and len(m.group(3)) >= 4:
                out.setdefault(m.group(3), []).append((m.group(2), rel.as_posix()))
    return out  # name -> [(kind, rel)] sorted by file


def mine_doc_symbols():
    """(sentence, symbol, repo_rel_path), sorted."""
    out = []
    for path in sorted(SRC.rglob("*.rs")):
        rel = path.relative_to(REPO)
        if not is_mined(rel):
            continue
        try:
            lines = path.read_text().splitlines()
        except OSError:
            continue
        i = 0
        while i < len(lines):
            m = DOC_RE.match(lines[i])
            if not m:
                i += 1
                continue
            first = m.group(1)
            sentence = re.split(r"\.\s|\.$|[!?]\s", first)[0].strip()
            symbol = None
            for j in range(i + 1, min(i + 4, len(lines))):
                sm = SYMBOL_RE.match(lines[j])
                if sm:
                    symbol = sm.group(3)
                    break
                if lines[j].strip() and not lines[j].strip().startswith("///"):
                    break
            if sentence and len(sentence) >= 20 and symbol and len(symbol) >= 4:
                out.append((sentence, symbol, rel.as_posix()))
            while i < len(lines) and DOC_RE.match(lines[i]):
                i += 1
    out.sort()
    return out


def mine_literals():
    """(literal, repo_rel_path) for distinctive multi-word strings."""
    out = set()
    for path in sorted(SRC.rglob("*.rs")):
        rel = path.relative_to(REPO)
        if not is_mined(rel):
            continue
        try:
            text = path.read_text()
        except OSError:
            continue
        for m in LITERAL_RE.finditer(text):
            lit = m.group(1)
            if " " in lit and not lit.startswith("http"):
                out.add((lit, rel.as_posix()))
    return sorted(out)


def mine_commits():
    """(subject, [files]) from git history, oldest first, small commits only."""
    try:
        proc = subprocess.run(
            ["git", "log", "--format=COMMIT %h %s", "--name-only", "--reverse", "--", "src"],
            cwd=REPO,
            capture_output=True,
            text=True,
            check=True,
        )
    except (OSError, subprocess.CalledProcessError):
        return []
    out = []
    subject, files = None, []

    def flush():
        if subject is None:
            return
        words = subject.split()
        if (
            files
            and len(files) <= 5
            and 15 <= len(subject) <= 100
            and len(words) >= 2
            and not subject.startswith(("Merge", "Bump", "Release"))
            and all(f.startswith("src/") and is_mined(Path(f)) for f in files)
        ):
            out.append((subject, sorted(set(files))[:3]))

    for line in proc.stdout.splitlines():
        if line.startswith("COMMIT "):
            flush()
            parts = line.split(" ", 2)
            subject = parts[2] if len(parts) == 3 else ""
            files = []
        elif line.strip():
            files.append(line.strip())
    flush()
    return out


def mine_doc_headings():
    """(heading, repo_rel_path) for markdown headings outside eval."""
    out = []
    for path in sorted(DOC.rglob("*.md")):
        rel = path.relative_to(REPO)
        if not is_mined(rel):
            continue
        try:
            lines = path.read_text().splitlines()
        except OSError:
            continue
        for line in lines:
            m = HEADING_RE.match(line)
            if m:
                out.append((m.group(1), rel.as_posix()))
    out.sort()
    return out


def referencing_map(names):
    """Repo-relative files mentioning each name (excluding definers)."""
    result = {}
    for name in sorted(names):
        try:
            proc = subprocess.run(
                ["rg", "-l", "--fixed-strings", "--", name, "src"],
                cwd=REPO,
                capture_output=True,
                text=True,
            )
        except OSError:
            result[name] = []
            continue
        files = sorted(
            f
            for f in proc.stdout.splitlines()
            if is_mined(Path(f)) and "tests" not in Path(f).parts
        )
        result[name] = files
    return result


def main() -> int:
    existing = [json.loads(l) for l in DEV_PATH.read_text().splitlines() if l.strip()]
    kept = [r for r in existing if r["id"] != "con-001"]
    moved = [r for r in existing if r["id"] == "con-001"]
    assert len(existing) - len(kept) <= 1, "only con-001 may move"
    blob = shipped_blob()

    fired = []

    def clean(query):
        if " " not in query:
            return True
        if query in blob:
            fired.append(query)
            return False
        return True

    by_symbol = mine_symbols()
    definitions = {name: sorted(v)[0] for name, v in by_symbol.items()}

    tune_rows, confirm_rows = [], []
    counters = {}
    for r in existing:
        m = re.match(r"^([a-z]+)-(\d+)$", r["id"])
        if m:
            counters[m.group(1)] = max(counters.get(m.group(1), 0), int(m.group(2)))

    def fresh_id(prefix):
        counters[prefix] = counters.get(prefix, 0) + 1
        return f"{prefix}-{counters[prefix]:03d}"

    def relevant(primary, secondaries, cap=2):
        rel = [{"grade": 2, "path": primary}]
        for s in secondaries[:cap]:
            if s != primary:
                rel.append({"grade": 1, "path": s})
        return rel

    def split_emit(row, confirm):
        # Query text is unique across the split: a shared question
        # would let tuning read the confirm answer key.
        if row["query"] in seen_queries:
            dropped_dupes.append(row["query"])
            return False
        seen_queries.add(row["query"])
        row["split"] = "heldout" if confirm else "tune"
        row["tier"] = "confirm" if confirm else "diag"
        (confirm_rows if confirm else tune_rows).append(row)
        return True

    seen_queries = set()
    dropped_dupes = []

    # --- identifier class ---
    ident_pool = sorted(by_symbol)
    ident_sel = stride(ident_pool, 90)
    ident_refs = referencing_map(ident_sel)
    ident_candidates = []
    for name in ident_sel:
        query = f"where is {name} defined"
        if not clean(query):
            continue
        kind, defining = definitions[name]
        secondaries = [f for f in ident_refs.get(name, []) if f != defining][:2]
        ident_candidates.append((name, defining, secondaries))
    for idx, (name, defining, secondaries) in enumerate(stride(ident_candidates, 72)):
        split_emit(
            {
                "id": fresh_id("ident"),
                "query": f"where is {name} defined",
                "class": "identifier",
                "kb": "monorepo",
                "kb_kind": "code",
                "relevant": relevant(defining, secondaries),
                "required_sections": [],
                "provenance": "generated:identifier:pub-item",
                "leakage_suspect": False,
                "control": False,
            },
            idx % 5 == 4,
        )

    # --- concept class (doc sentences) ---
    doc_syms = mine_doc_symbols()
    doc_sel = stride(doc_syms, 60)
    doc_refs = referencing_map({s for _, s, _ in doc_sel})
    doc_candidates = []
    for sentence, symbol, rel in doc_sel:
        query = f"what does {symbol} do"
        if clean(query):
            doc_candidates.append((sentence, symbol, rel))
    for idx, (sentence, symbol, rel) in enumerate(stride(doc_candidates, 48)):
        kind, defining = definitions.get(symbol, ("function", rel))
        secondaries = [f for f in doc_refs.get(symbol, []) if f != defining][:2]
        query = f"what does {symbol} do"
        split_emit(
            {
                "id": fresh_id("con"),
                "query": query,
                "class": "concept",
                "kb": "monorepo",
                "kb_kind": "code",
                "relevant": relevant(defining, secondaries),
                "required_sections": [],
                "provenance": f"generated:concept:doc-sentence:{sentence[:40]}",
                "leakage_suspect": False,
                "control": False,
            },
            idx % 5 == 4,
        )

    # --- relational class (functions with referencing files) ---
    fn_names = sorted({n for n, v in by_symbol.items() if v[0][0] == "fn"})
    fn_refs = referencing_map(stride(fn_names, 150))
    fn_with_refs = sorted(
        n for n in fn_refs if any(f != definitions[n][1] for f in fn_refs[n])
    )
    for idx, name in enumerate(stride(fn_with_refs, 30)):
        kind, defining = definitions[name]
        secondaries = [f for f in fn_refs.get(name, []) if f != defining][:2]
        query = f"callers of {name}"
        if not clean(query):
            continue
        split_emit(
            {
                "id": fresh_id("rel"),
                "query": query,
                "class": "relational",
                "kb": "monorepo",
                "kb_kind": "code",
                "relevant": relevant(defining, secondaries),
                "required_sections": [],
                "provenance": "generated:relational:referencing-files",
                "leakage_suspect": False,
                "control": False,
            },
            idx % 5 == 4,
        )

    # --- literal class (distinctive strings + commit subjects) ---
    lits = mine_literals()
    lit_count = 0
    for lit, rel in stride(lits, 24):
        split_emit(
            {
                "id": fresh_id("lit"),
                "query": lit,
                "class": "literal",
                "kb": "monorepo",
                "kb_kind": "code",
                "relevant": [{"grade": 2, "path": rel}],
                "required_sections": [],
                "provenance": "generated:literal:string-literal",
                "leakage_suspect": False,
                "control": False,
            },
            lit_count % 5 == 4,
        )
        lit_count += 1
    for subject, files in mine_commits():
        if lit_count >= 40:
            break
        # Relevance must be resolvable today: drop moved/deleted paths
        # rather than pinning dead references.
        files = [f for f in files if (REPO / f).is_file()]
        if not files:
            continue
        split_emit(
            {
                "id": fresh_id("lit"),
                "query": subject,
                "class": "literal",
                "kb": "monorepo",
                "kb_kind": "code",
                "relevant": (
                    [{"grade": 2, "path": files[0]}]
                    if len(files) == 1
                    else [{"grade": 1, "path": f} for f in files]
                ),
                "required_sections": [],
                "provenance": "generated:literal:commit-subject",
                "leakage_suspect": False,
                "control": False,
            },
            lit_count % 5 == 4,
        )
        lit_count += 1

    # --- doc-prose class ---
    for idx, (heading, rel) in enumerate(stride(mine_doc_headings(), 16)):
        query = f"what does {heading} cover"
        if not clean(query):
            continue
        split_emit(
            {
                "id": fresh_id("doc"),
                "query": query,
                "class": "doc-prose",
                "kb": "monorepo-docs",
                "kb_kind": "doc-store",
                "relevant": [{"grade": 2, "path": rel}],
                "required_sections": [],
                "provenance": "generated:doc-prose:heading",
                "leakage_suspect": False,
                "control": False,
            },
            idx % 5 == 4,
        )

    # --- negative controls ---
    ctrl = 0
    names = sorted(by_symbol)
    for a, b in zip(names[::7], names[5::7]):
        query = f"xyzzy-{a}-{b}-qqq".lower()
        if query in blob:
            continue
        split_emit(
            {
                "id": fresh_id("neg"),
                "query": query,
                "class": "negative",
                "kb": "monorepo",
                "kb_kind": "code",
                "relevant": [],
                "required_sections": [],
                "provenance": "generated:negative:absent-token",
                "leakage_suspect": False,
                "control": True,
            },
            ctrl % 5 == 4,
        )
        ctrl += 1
        if ctrl >= 14:
            break

    # --- paraphrases (probes, never goldens) ---
    paras = []
    pcounters = {}
    for row in tune_rows:
        q = row["query"]
        if row["class"] == "identifier" and q.startswith("where is ") and q.endswith(" defined"):
            name = q[len("where is ") : -len(" defined")]
            templates = [f"define {name}", f"{name} definition"]
        elif row["class"] == "concept" and q.startswith("what does ") and q.endswith(" do"):
            name = q[len("what does ") : -len(" do")]
            templates = [f"how does {name} work", f"explain {name}"]
        elif row["class"] == "relational" and q.startswith("callers of "):
            name = q[len("callers of ") :]
            templates = [f"what calls {name}", f"who calls {name}"]
        elif row["class"] == "doc-prose" and q.startswith("what does ") and q.endswith(" cover"):
            name = q[len("what does ") : -len(" cover")]
            templates = [f"describe {name}", f"{name} overview"]
        else:
            continue
        made = 0
        for t in templates:
            if not clean(t):
                continue
            if t in seen_queries:
                dropped_dupes.append(t)
                continue
            seen_queries.add(t)
            pcounters[row["class"]] = pcounters.get(row["class"], 0) + 1
            paras.append(
                {
                    "id": f"para-{row['class']}-{pcounters[row['class']]:03d}",
                    "source_id": row["id"],
                    "query": t,
                }
            )
            made += 1
            if made >= 2:
                break

    # --- write outputs (existing tune rows byte-identical first) ---
    kept_lines = [
        line
        for line in DEV_PATH.read_text().splitlines()
        if line.strip() and json.loads(line)["id"] != "con-001"
    ]
    with DEV_PATH.open("w") as f:
        for line in kept_lines:
            f.write(line + "\n")
        for row in tune_rows:
            f.write(json.dumps(row) + "\n")
    with CONFIRM_PATH.open("w") as f:
        for r in moved:
            r = dict(r)
            r["tier"] = "confirm"
            f.write(json.dumps(r) + "\n")
        for row in confirm_rows:
            f.write(json.dumps(row) + "\n")
    with PARA_PATH.open("w") as f:
        for p in paras:
            f.write(json.dumps(p) + "\n")

    def count(rows, cls=None, ctl=None):
        return sum(
            1
            for r in rows
            if (cls is None or r["class"] == cls) and (ctl is None or r["control"] == ctl)
        )

    print(f"tune total={len(tune_rows)} (+{len(kept_lines)} kept rows)", file=sys.stderr)
    for cls in ["identifier", "literal", "relational", "concept", "doc-prose", "negative"]:
        print(f"  tune {cls}={count(tune_rows, cls)}", file=sys.stderr)
    print(f"  tune controls={count(tune_rows, ctl=True)}", file=sys.stderr)
    print(f"confirm total={len(confirm_rows)} (+{len(moved)} moved)", file=sys.stderr)
    print(
        f"paraphrases={len(paras)} over {len({p['source_id'] for p in paras})} sources",
        file=sys.stderr,
    )
    print(f"hygiene pre-check dropped={len(fired)}", file=sys.stderr)
    for q in fired[:10]:
        print(f"  dropped: {q}", file=sys.stderr)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

#!/usr/bin/env python3
"""Deterministic scale corpus: 120 Rust + 30 TS + 10 Markdown files."""
import os

ROOT = "/tmp/bench-scale"

RS = '''/// Scale module {i}: {variant} widgets for the benchmark.
pub fn scale_needle_{i:03}(input: u64) -> u64 {{
    input * 2 + {i}
}}

/// Shared helper present in every file.
pub fn scale_shared_token(values: &[u64]) -> u64 {{
    // {variant_sentence}
    values.iter().copied().sum()
}}
'''

TS = '''// Scale service {i}: finding needles at scale.
export function tsNeedle_{i:02}(haystack: string[]): string[] {{
  return haystack.filter((line) => line.includes("scale_shared_token"));
}}

export class ScaleService{i:02} {{
  constructor(private name: string = "scale_shared_token") {{}}
  search(query: string): string[] {{
    return [query, this.name];
  }}
}}
'''

MD = '''# Scale note {i:02}

The scale_shared_token marker mdmarker_{i:02} appears here for recall tests.
Every note carries the shared token so recall sets are exact.
'''

for d in ("src", "web", "docs"):
    os.makedirs(os.path.join(ROOT, d), exist_ok=True)

for i in range(120):
    variant = "box" if i % 2 == 0 else "boxes"
    sentence = (
        "the box holds widgets" if i % 2 == 0 else "the boxes hold widgets"
    )
    with open(os.path.join(ROOT, "src", f"mod_{i:03}.rs"), "w") as f:
        f.write(RS.format(i=i, variant=variant, variant_sentence=sentence))

for i in range(30):
    with open(os.path.join(ROOT, "web", f"svc_{i:02}.ts"), "w") as f:
        f.write(TS.format(i=i))

for i in range(10):
    with open(os.path.join(ROOT, "docs", f"note_{i:02}.md"), "w") as f:
        f.write(MD.format(i=i))

print("wrote scale corpus")

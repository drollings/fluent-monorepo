//! Per-language parser throughput: the timing-regression signal for
//! extraction. Every iteration parses from scratch, grammar load
//! included — the exact production path, pooled or not.

use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion, Throughput};
use std::hint::black_box;
use std::sync::Arc;

use lodestar_core::extract::Language;

fn plugin(id: &str) -> Arc<dyn Language> {
    lodestar_core::extract::plugins()
        .into_iter()
        .find(|candidate| candidate.id() == id)
        .expect("language registered")
}

fn rust_source(n_fns: usize, n_types: usize) -> (String, u64) {
    use std::fmt::Write as _;
    let mut src = String::new();
    for index in 0..n_fns {
        let _ = writeln!(
            src,
            "fn f{index}(x: u64) -> u64 {{\n    x.wrapping_add({index})\n}}"
        );
    }
    for index in 0..n_types {
        let _ = writeln!(
            src,
            "struct S{index} {{\n    v: u64,\n}}\nimpl S{index} {{\n    fn bump{index}(&self, x: u64) -> u64 {{\n        x.wrapping_add(self.v)\n    }}\n}}"
        );
    }
    (src, (n_fns + 2 * n_types) as u64)
}

fn python_source(n_fns: usize, n_types: usize) -> (String, u64) {
    use std::fmt::Write as _;
    let mut src = String::new();
    for index in 0..n_fns {
        let _ = writeln!(src, "def f{index}(x):\n    return x + {index}");
    }
    for index in 0..n_types {
        let _ = writeln!(
            src,
            "class C{index}:\n    def bump{index}(self, x):\n        return x"
        );
    }
    (src, (n_fns + 2 * n_types) as u64)
}

fn bench_parse(c: &mut Criterion) {
    let mut group = c.benchmark_group("parse");
    let (rust_small, rust_small_symbols) = rust_source(1, 0);
    let (rust_medium, rust_medium_symbols) = rust_source(20, 1);
    let (rust_large, rust_large_symbols) = rust_source(200, 10);
    let (python_small, python_small_symbols) = python_source(1, 0);
    let (python_medium, python_medium_symbols) = python_source(20, 1);
    let (python_large, python_large_symbols) = python_source(200, 10);
    let cases: Vec<(&str, &str, &str, String, u64)> = vec![
        ("rust", "small", "bench.rs", rust_small, rust_small_symbols),
        (
            "rust",
            "medium",
            "bench.rs",
            rust_medium,
            rust_medium_symbols,
        ),
        ("rust", "large", "bench.rs", rust_large, rust_large_symbols),
        (
            "python",
            "small",
            "bench.py",
            python_small,
            python_small_symbols,
        ),
        (
            "python",
            "medium",
            "bench.py",
            python_medium,
            python_medium_symbols,
        ),
        (
            "python",
            "large",
            "bench.py",
            python_large,
            python_large_symbols,
        ),
    ];
    for (language, size, path, src, symbols) in &cases {
        group.throughput(Throughput::Elements(*symbols));
        let plugin = plugin(language);
        group.bench_with_input(
            BenchmarkId::new(format!("{language}_parse"), size),
            src,
            |b, src| {
                b.iter(|| {
                    let (symbols, calls) = plugin
                        .parse(black_box(path), black_box(src))
                        .expect("bench sources parse");
                    black_box((symbols, calls))
                });
            },
        );
    }
    group.finish();
}

criterion_group!(benches, bench_parse);
criterion_main!(benches);

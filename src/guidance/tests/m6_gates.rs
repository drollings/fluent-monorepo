//! Per-gate pins: each gate rejects its fixture and names its ID;
//! prose and test bytes are invariant across every applier path.

use crate::gates::{BuildReport, ChangedFile, GateCtx, TestReport, gates_passed, run_gates};

fn ctx<'a>() -> GateCtx<'a> {
    GateCtx {
        language: "rust",
        pre_hash: "pre".to_string(),
        live_hash: "pre".to_string(),
        protected_globs: &[],
        allow_pub_change: false,
        allow_cfg_change: false,
        before_diags: &[],
        after_diags: &[],
        max_bytes: 1_000_000,
        max_changed_lines: 500,
        fix_class: "generic",
        build: None,
        tests: None,
        rustfmt_config: None,
        source_dir: None,
    }
}

fn file(before: &str, after: &str) -> ChangedFile {
    ChangedFile {
        path: "src/a.rs".to_string(),
        before: before.to_string(),
        after: after.to_string(),
    }
}

#[test]
fn p1_rejects_hash_mismatch() {
    let mut c = ctx();
    c.live_hash = "other".to_string();
    let verdicts = run_gates(&file("fn a() {}\n", "fn a() {}\n"), &c);
    assert!(verdicts.iter().any(|v| v.id == "P1" && v.is_fail()));
    assert!(!gates_passed(&verdicts));
}

#[test]
fn p2_refuses_test_paths_and_configs() {
    for path in [
        "src/tests/a.rs",
        "tests/e2e.rs",
        "benches/b.rs",
        "Cargo.toml",
        "Cargo.lock",
        "build.rs",
        "clippy.toml",
        "rustfmt.toml",
    ] {
        let f = ChangedFile {
            path: path.to_string(),
            before: "x\n".to_string(),
            after: "y\n".to_string(),
        };
        let verdicts = run_gates(&f, &ctx());
        assert!(
            verdicts.iter().any(|v| v.id == "P2" && v.is_fail()),
            "{path} must refuse"
        );
    }
}

#[test]
fn p2_refuses_test_span_rewrites() {
    let before = "pub fn a() {}\n\n#[test]\nfn t() {\n    assert!(true);\n}\n";
    let after = "pub fn a() {}\n\n#[test]\nfn t() {\n    assert!(false);\n}\n";
    let verdicts = run_gates(&file(before, after), &ctx());
    assert!(verdicts.iter().any(|v| v.id == "P2" && v.is_fail()));
    let kept = "pub fn a() {}\n\n#[test]\nfn t() {\n    assert!(true);\n}\n";
    let verdicts = run_gates(&file(before, kept), &ctx());
    assert!(verdicts.iter().all(|v| v.id != "P2" || !v.is_fail()));
}

#[test]
fn p2_refuses_new_suppression_and_panics() {
    for snippet in [
        "#[allow(dead_code)]\nfn a() {}\n",
        "fn a() {\n    todo!()\n}\n",
        "fn a() {\n    unsafe { f() }\n}\n",
        "fn a() {\n    panic!(\"x\")\n}\n",
    ] {
        let verdicts = run_gates(&file("fn a() {}\n", snippet), &ctx());
        assert!(
            verdicts.iter().any(|v| v.id == "P2" && v.is_fail()),
            "{snippet:?} must refuse"
        );
    }
}

#[test]
fn p2_refuses_pub_signature_change_without_flag() {
    let before = "pub fn a(x: u8) -> u8 {\n    x\n}\n";
    let after = "pub fn a(x: u16) -> u8 {\n    x as u8\n}\n";
    let verdicts = run_gates(&file(before, after), &ctx());
    assert!(verdicts.iter().any(|v| v.id == "P2" && v.is_fail()));
    let mut c = ctx();
    c.allow_pub_change = true;
    let verdicts = run_gates(&file(before, after), &c);
    assert!(verdicts.iter().all(|v| v.id != "P2" || !v.is_fail()));
}

#[test]
fn p2_ignores_watched_tokens_in_prose() {
    // Each watched token cited in prose (comments, string literals) must
    // not trip P2. Other gates may still fire on these fixtures (P3 sees
    // the new prose); only the P2 verdict is pinned here.
    let before = "pub fn a() -> u32 {\n    1\n}\n";
    let prose_cases = [
        "/// Returns the value via unwrap().\npub fn a() -> u32 {\n    1\n}\n",
        "/// Uses #[allow(dead_code)] elsewhere.\npub fn a() -> u32 {\n    1\n}\n",
        "// File-level: #![allow(clippy::all)] lives in the crate root.\npub fn a() -> u32 {\n    1\n}\n",
        "/* todo!(later) is tracked outside. */\npub fn a() -> u32 {\n    1\n}\n",
        "/// Not unimplemented!(reviewed).\npub fn a() -> u32 {\n    1\n}\n",
        "/* unreachable!(reviewed) branches stay. */\npub fn a() -> u32 {\n    1\n}\n",
        "pub fn a() -> u32 {\n    let _s = \"panic!(x)\";\n    1\n}\n",
        "/// expect()s nothing from callers.\npub fn a() -> u32 {\n    1\n}\n",
        "// unsafe blocks are reviewed elsewhere.\npub fn a() -> u32 {\n    1\n}\n",
    ];
    for after in prose_cases {
        let verdicts = run_gates(&file(before, after), &ctx());
        assert!(
            verdicts.iter().all(|v| v.id != "P2" || !v.is_fail()),
            "prose must not trip P2: {after}"
        );
    }
}

#[test]
fn p2_still_catches_real_code_additions() {
    // Control group for the prose subtraction: genuine code additions of
    // the same tokens must still fail P2.
    let before = "pub fn a() -> u32 {\n    1\n}\n";
    let code_cases = [
        "pub fn a() -> u32 {\n    let x: Option<u32> = None;\n    x.unwrap()\n}\n",
        "pub fn a() -> u32 {\n    panic!(\"boom\")\n}\n",
        "pub fn a() -> u32 {\n    todo!()\n}\n",
    ];
    for after in code_cases {
        let verdicts = run_gates(&file(before, after), &ctx());
        assert!(
            verdicts.iter().any(|v| v.id == "P2" && v.is_fail()),
            "real addition must trip P2: {after}"
        );
    }
}

#[test]
fn p2_test_region_tokens_do_not_mask_code_additions() {
    // Test regions leave the counting surface on both sides: an unwrap()
    // already present in a test must not offset a real addition in code.
    let before = "pub fn a() -> u32 {\n    1\n}\n\n#[test]\nfn t() {\n    let x: Option<u32> = Some(1);\n    assert_eq!(x.unwrap(), 1);\n}\n";
    let after = "pub fn a() -> u32 {\n    let y: Option<u32> = None;\n    y.unwrap()\n}\n\n#[test]\nfn t() {\n    let x: Option<u32> = Some(1);\n    assert_eq!(x.unwrap(), 1);\n}\n";
    let verdicts = run_gates(&file(before, after), &ctx());
    assert!(
        verdicts.iter().any(|v| v.id == "P2" && v.is_fail()),
        "test-region tokens must not mask a real addition"
    );
}

#[test]
fn p3_rejects_prose_changes() {
    let before = "/// Adds one.\npub fn a() -> u8 {\n    let s = \"hi\";\n    1\n}\n";
    let after = "/// Adds two.\npub fn a() -> u8 {\n    let s = \"hi\";\n    1\n}\n";
    let verdicts = run_gates(&file(before, after), &ctx());
    assert!(verdicts.iter().any(|v| v.id == "P3" && v.is_fail()));
    let after_code = "/// Adds one.\npub fn a() -> u8 {\n    let s = \"hi\";\n    2\n}\n";
    let verdicts = run_gates(&file(before, after_code), &ctx());
    assert!(verdicts.iter().all(|v| v.id != "P3" || !v.is_fail()));
}

#[test]
fn p4_rejects_new_parse_errors() {
    let before = "pub fn a() -> u8 {\n    1\n}\n";
    let after = "pub fn a( -> u8 {\n    1\n}\n";
    let verdicts = run_gates(&file(before, after), &ctx());
    assert!(verdicts.iter().any(|v| v.id == "P4" && v.is_fail()));
}

#[test]
fn p6_requires_strict_shrink() {
    let diags_before = ["E0308: mismatched types".to_string()];
    let mut c = ctx();
    c.before_diags = &diags_before;
    c.after_diags = &[];
    let verdicts = run_gates(&file("fn a() {}\n", "fn a() {}\n"), &c);
    assert!(verdicts.iter().any(|v| v.id == "P6" && v.is_pass()));
    let added = [
        "E0308: mismatched types".to_string(),
        "E0599: missing".to_string(),
    ];
    let mut c = ctx();
    c.before_diags = &diags_before;
    c.after_diags = &added;
    let verdicts = run_gates(&file("fn a() {}\n", "fn a() {}\n"), &c);
    assert!(verdicts.iter().any(|v| v.id == "P6" && v.is_fail()));
}

#[test]
fn p7_p8_honor_runner_reports() {
    let mut c = ctx();
    c.build = Some(BuildReport {
        clean: true,
        output: String::new(),
    });
    c.tests = Some(TestReport {
        new_failures: Vec::new(),
        output: String::new(),
    });
    let verdicts = run_gates(&file("fn a() {}\n", "fn a() {}\n"), &c);
    assert!(verdicts.iter().any(|v| v.id == "P7" && v.is_pass()));
    assert!(verdicts.iter().any(|v| v.id == "P8" && v.is_pass()));
    let mut c = ctx();
    c.build = Some(BuildReport {
        clean: false,
        output: "error[E0308]".to_string(),
    });
    c.tests = Some(TestReport {
        new_failures: vec!["t_foo".to_string()],
        output: String::new(),
    });
    let verdicts = run_gates(&file("fn a() {}\n", "fn a() {}\n"), &c);
    assert!(verdicts.iter().any(|v| v.id == "P7" && v.is_fail()));
    assert!(verdicts.iter().any(|v| v.id == "P8" && v.is_fail()));
    let verdicts = run_gates(&file("fn a() {}\n", "fn a() {}\n"), &ctx());
    assert!(verdicts.iter().any(|v| v.id == "P7" && v.is_skip()));
    assert!(verdicts.iter().any(|v| v.id == "P8" && v.is_skip()));
}

#[test]
fn p9_enforces_size_caps() {
    let mut c = ctx();
    c.max_bytes = 9;
    let verdicts = run_gates(&file("fn a() {}\n", "fn a() {}\n"), &c);
    assert!(verdicts.iter().any(|v| v.id == "P9" && v.is_fail()));
}

#[test]
fn p10_checks_declared_edit_shape() {
    let mut c = ctx();
    c.fix_class = "rustfmt";
    let verdicts = run_gates(&file("fn  a() {}\n", "fn a() {}\n"), &c);
    assert!(verdicts.iter().any(|v| v.id == "P10" && v.is_pass()));
    let verdicts = run_gates(&file("fn a() {}\n", "fn b() {}\n"), &c);
    assert!(verdicts.iter().any(|v| v.id == "P10" && v.is_fail()));
    let mut c = ctx();
    c.fix_class = "import";
    let verdicts = run_gates(&file("fn a() {}\n", "use x::y;\nfn a() {}\n"), &c);
    assert!(verdicts.iter().any(|v| v.id == "P10" && v.is_pass()));
}

#[test]
fn prose_units_are_stable_under_code_mutation() {
    // Property: every code-only mutation below preserves the prose
    // multiset, and every prose mutation is detected.
    let prefixed = [
        "/// Doc.\n",
        "// plain\n",
        "const _U: &str = \"lit\";\n",
        "const _V: &str = \"a // b\";\n",
    ];
    for prefix in prefixed {
        let before = format!("{prefix}pub fn a() -> u8 {{\n    1\n}}\n");
        let after = format!("{prefix}pub fn a() -> u8 {{\n    2\n}}\n");
        let verdicts = run_gates(&file(&before, &after), &ctx());
        assert!(
            verdicts.iter().all(|v| v.id != "P3" || !v.is_fail()),
            "{prefix:?} must survive code mutation"
        );
    }
    let before = "/// Doc.\npub fn a() -> u8 {\n    1\n}\n";
    let changed = "/// Other.\npub fn a() -> u8 {\n    1\n}\n";
    let verdicts = run_gates(&file(before, changed), &ctx());
    assert!(verdicts.iter().any(|v| v.id == "P3" && v.is_fail()));
}

#[test]
fn p2_ignores_rustfmt_trailing_commas() {
    // rustfmt explodes long signatures with a trailing comma; the
    // header compare must discount it as layout, not a signature change.
    let before = "pub fn verdict_for(id: String, outcome: Result<Decision, String>, extra: Option<Vec<u8>>, flag: bool) -> u8 {\n    1\n}\n";
    let after = "pub fn verdict_for(\n    id: String,\n    outcome: Result<Decision, String>,\n    extra: Option<Vec<u8>>,\n    flag: bool,\n) -> u8 {\n    1\n}\n";
    let verdicts = run_gates(&file(before, after), &ctx());
    assert!(
        verdicts.iter().all(|v| v.id != "P2" || !v.is_fail()),
        "trailing comma is layout, not a signature change: {verdicts:?}"
    );
    // Control: a real type change still refuses.
    let changed = "pub fn verdict_for(id: u8, outcome: Result<Decision, String>, extra: Option<Vec<u8>>, flag: bool) -> u8 {\n    1\n}\n";
    let verdicts = run_gates(&file(before, changed), &ctx());
    assert!(verdicts.iter().any(|v| v.id == "P2" && v.is_fail()));
}

#[test]
fn p10_rustfmt_accepts_formatter_token_insertions() {
    // Each pair is byte-exact local-rustfmt output. P10 must accept
    // whatever the formatter itself produces, not just reflows.
    let mut c = ctx();
    c.fix_class = "rustfmt";
    let cases = [
        (
            "pub fn verdict_for(id: String, outcome: Result<Decision, String>, extra: Option<Vec<u8>>, flag: bool) -> u8 {\n    1\n}\n",
            "pub fn verdict_for(\n    id: String,\n    outcome: Result<Decision, String>,\n    extra: Option<Vec<u8>>,\n    flag: bool,\n) -> u8 {\n    1\n}\n",
        ),
        (
            "fn f(outcome: Result<String, String>, default: u8) -> u8 {\n    match outcome {\n        Ok(decision) if confidence_activated(&decision, ask_config.act) => match table.resolve(&decision.label) {\n            _ => 1,\n        },\n        _ => default,\n    }\n}\n",
            "fn f(outcome: Result<String, String>, default: u8) -> u8 {\n    match outcome {\n        Ok(decision) if confidence_activated(&decision, ask_config.act) => {\n            match table.resolve(&decision.label) {\n                _ => 1,\n            }\n        }\n        _ => default,\n    }\n}\n",
        ),
        ("use foo::{b, a};\n", "use foo::{a, b};\n"),
    ];
    for (before, after) in cases {
        let verdicts = run_gates(&file(before, after), &c);
        assert!(
            verdicts.iter().any(|v| v.id == "P10" && v.is_pass()),
            "formatter output must pass P10: {before:?}"
        );
    }
}

#[test]
fn p10_rustfmt_still_refuses_non_formatter_changes() {
    // Renames, literal changes, and added items are never formatter
    // output, so the reproduction check must refuse them.
    let mut c = ctx();
    c.fix_class = "rustfmt";
    let cases = [
        ("fn a() {}\n", "fn b() {}\n"),
        ("fn a() -> u8 {\n    1\n}\n", "fn a() -> u8 {\n    2\n}\n"),
        ("fn a() {}\n", "fn a() {}\nfn b() {}\n"),
        (
            "fn a() {\n    foo();\n}\n",
            "fn a() {\n    foo().unwrap();\n}\n",
        ),
    ];
    for (before, after) in cases {
        let verdicts = run_gates(&file(before, after), &c);
        assert!(
            verdicts.iter().any(|v| v.id == "P10" && v.is_fail()),
            "non-formatter change must fail P10: {before:?} -> {after:?}"
        );
    }
}

#[test]
fn p9_rustfmt_counts_patch_lines_not_file_span() {
    // prompts.rs shape: small diffs at the head and tail of a long
    // file must not read as a whole-file rewrite.
    use std::fmt::Write as _;
    let mut middle = String::new();
    for i in 0..300 {
        let _ = writeln!(middle, "fn f{i}() {{}}");
    }
    let before = format!("use z::{{b, a}};\n{middle}fn last() {{  1 }}\n");
    let after = format!("use z::{{a, b}};\n{middle}fn last() {{ 1 }}\n");
    let mut c = ctx();
    c.fix_class = "rustfmt";
    let verdicts = run_gates(&file(&before, &after), &c);
    assert!(
        verdicts.iter().any(|v| v.id == "P9" && v.is_pass()),
        "small head+tail patch must pass P9 for rustfmt"
    );
    // Control: the span metric still applies outside the rustfmt class.
    let verdicts = run_gates(&file(&before, &after), &ctx());
    assert!(verdicts.iter().any(|v| v.id == "P9" && v.is_fail()));
    // Control: a genuinely huge rustfmt patch still refuses.
    let mut big_middle = String::new();
    for i in 0..300 {
        let _ = writeln!(big_middle, "fn f{i}() {{ 1 }}");
    }
    let mut big_after_middle = String::new();
    for i in 0..300 {
        let _ = writeln!(big_after_middle, "fn f{i}() {{ 2 }}");
    }
    let big_before = format!("use z::{{b, a}};\n{big_middle}");
    let big_after = format!("use z::{{a, b}};\n{big_after_middle}");
    let verdicts = run_gates(&file(&big_before, &big_after), &c);
    assert!(
        verdicts.iter().any(|v| v.id == "P9" && v.is_fail()),
        "600 changed lines must still refuse"
    );
}

//! Hermetic scorecard: measured values vs a checked-in baseline.
//!
//! Ratchets, not ranks: a metric passes at or beyond its approved
//! value within tolerance and inside its absolute bound. Missing
//! baselines report, never violate; empty reasons refuse updates.

use std::collections::HashMap;
use std::fmt::Write as _;

/// One measured value with its reproduction and direction.
#[derive(Debug, Clone)]
pub struct Measured {
    /// Flat metric name.
    pub name: String,
    /// Measured value.
    pub value: f64,
    /// One-line reproduction command.
    pub repro: String,
    /// False for lower-is-better metrics (speed, spread).
    pub higher_is_better: bool,
}

/// Checked-in baseline: approved values, tolerances, absolute bounds,
/// and the append-only reason log that makes hand edits detectable.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Baseline {
    /// Flat metric name → last approved value.
    pub metrics: HashMap<String, f64>,
    /// Flat metric name → allowed adverse deviation.
    pub tolerances: HashMap<String, f64>,
    /// Flat metric name → absolute bar (higher-better: minimum).
    pub bounds: HashMap<String, f64>,
    /// Append-only update log (reason + diff per entry).
    pub history: Vec<HistoryEntry>,
}

/// One reasoned update: what changed and why.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct HistoryEntry {
    /// UTC date (`YYYY-MM-DD`).
    pub date: String,
    /// Human reason for the update.
    pub reason: String,
    /// Metric → (old, new); old is `None` for first appearances.
    pub changes: HashMap<String, (Option<f64>, f64)>,
    /// Bound → (old, new): absolute-bar moves, replayed into the
    /// bounds map (empty in entries written before bounds updates
    /// existed — those replay bounds from the snapshot below).
    #[serde(default)]
    pub bounds_changes: HashMap<String, (Option<f64>, f64)>,
    /// Tolerances in force after this entry.
    pub tolerances: HashMap<String, f64>,
    /// Bounds in force after this entry.
    pub bounds: HashMap<String, f64>,
}

/// Ratchet status of one metric.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetricStatus {
    /// At or beyond baseline in the good direction.
    Pass,
    /// Below baseline: exits non-zero.
    Violation,
    /// No baseline value: reported, never a violation.
    NoBaseline,
}

/// One scored metric line.
#[derive(Debug, Clone)]
pub struct ScoredLine {
    /// Flat metric name.
    pub name: String,
    /// Measured value.
    pub value: f64,
    /// Baseline value, if any.
    pub baseline: Option<f64>,
    /// `value - baseline`, if any.
    pub delta: Option<f64>,
    /// Ratchet verdict.
    pub status: MetricStatus,
    /// One-line reproduction command.
    pub repro: String,
}

/// One of the worst regressions.
#[derive(Debug, Clone)]
pub struct Regression {
    /// Flat metric name.
    pub name: String,
    /// Adverse delta.
    pub delta: f64,
    /// One-line reproduction command.
    pub repro: String,
}

/// Scored tier: lines, worst regressions, process exit code.
#[derive(Debug, Clone, Default)]
pub struct Scorecard {
    /// One line per metric (violations first).
    pub lines: Vec<ScoredLine>,
    /// Worst regressions by adverse delta (at most three).
    pub regressions: Vec<Regression>,
    /// 0 clean, 2 on any ratchet violation.
    pub exit_code: i32,
}

/// Score measured values against the baseline: higher-better needs
/// `value + tol >= base` and `value >= bound`; lower-better needs
/// `value <= base + tol` and `value <= bound`. Missing baselines
/// report `NoBaseline` — never a silent pass, never a violation.
#[must_use]
pub fn score_metrics(measured: &[Measured], baseline: &Option<Baseline>) -> Scorecard {
    let mut lines: Vec<ScoredLine> = Vec::with_capacity(measured.len());
    let mut regressions: Vec<Regression> = Vec::new();
    for item in measured {
        let (base, tol, bound) = match baseline {
            Some(policy) => (
                policy.metrics.get(&item.name).copied(),
                policy.tolerances.get(&item.name).copied().unwrap_or(0.0),
                policy.bounds.get(&item.name).copied().unwrap_or({
                    if item.higher_is_better {
                        f64::NEG_INFINITY
                    } else {
                        f64::INFINITY
                    }
                }),
            ),
            None => (None, 0.0, f64::NEG_INFINITY),
        };
        let Some(base) = base else {
            lines.push(ScoredLine {
                name: item.name.clone(),
                value: item.value,
                baseline: None,
                delta: None,
                status: MetricStatus::NoBaseline,
                repro: item.repro.clone(),
            });
            continue;
        };
        let (pass, adverse) = if item.higher_is_better {
            (
                item.value + tol >= base && item.value >= bound,
                base - item.value,
            )
        } else {
            (
                item.value <= base + tol && item.value <= bound,
                item.value - base,
            )
        };
        let status = if pass {
            MetricStatus::Pass
        } else {
            MetricStatus::Violation
        };
        if status == MetricStatus::Violation {
            regressions.push(Regression {
                name: item.name.clone(),
                delta: adverse,
                repro: item.repro.clone(),
            });
        }
        lines.push(ScoredLine {
            name: item.name.clone(),
            value: item.value,
            baseline: Some(base),
            delta: Some(item.value - base),
            status,
            repro: item.repro.clone(),
        });
    }
    regressions.sort_by(|a, b| {
        b.delta
            .partial_cmp(&a.delta)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    regressions.truncate(3);
    let exit_code = if lines
        .iter()
        .any(|line| line.status == MetricStatus::Violation)
    {
        2
    } else {
        0
    };
    // Violations first (stable): the worst news reads first.
    lines.sort_by_key(|line| line.status != MetricStatus::Violation);
    Scorecard {
        lines,
        regressions,
        exit_code,
    }
}

/// Record measured values into the baseline under a reason. Blank
/// reasons refuse and write nothing; the date rides the entry so
/// replays stay deterministic in tests.
pub fn apply_baseline_update(
    baseline: &mut Baseline,
    reason: &str,
    measured: &[Measured],
    date: &str,
) -> Result<(), String> {
    if reason.trim().is_empty() {
        return Err("baseline update needs a non-blank --reason".to_string());
    }
    let mut changes: HashMap<String, (Option<f64>, f64)> = HashMap::new();
    for item in measured {
        let old = baseline.metrics.insert(item.name.clone(), item.value);
        changes.insert(item.name.clone(), (old, item.value));
    }
    baseline.history.push(HistoryEntry {
        date: date.to_string(),
        reason: reason.trim().to_string(),
        changes,
        bounds_changes: HashMap::new(),
        tolerances: baseline.tolerances.clone(),
        bounds: baseline.bounds.clone(),
    });
    Ok(())
}

/// Record measured values as the absolute bounds under a reason:
/// the escape hatch when reality moves under a stale floor (or
/// ceiling). Same discipline as metrics updates — blank reasons
/// refuse, every move rides a dated history entry, and the replay
/// check keeps covering all three maps. Metrics are untouched: the
/// ratchet center stays exact while the bars move deliberately.
/// The tolerance overlay (usually just probe noise) applies in the
/// same entry so policy never changes without a reason on record.
pub fn apply_bounds_update(
    baseline: &mut Baseline,
    reason: &str,
    measured: &[Measured],
    tolerances: &std::collections::HashMap<String, f64, impl std::hash::BuildHasher>,
    date: &str,
) -> Result<(), String> {
    if reason.trim().is_empty() {
        return Err("bounds update needs a non-blank --reason".to_string());
    }
    let mut bounds_changes: HashMap<String, (Option<f64>, f64)> = HashMap::new();
    for item in measured {
        let old = baseline.bounds.insert(item.name.clone(), item.value);
        bounds_changes.insert(item.name.clone(), (old, item.value));
    }
    for (name, tolerance) in tolerances {
        baseline.tolerances.insert(name.clone(), *tolerance);
    }
    baseline.history.push(HistoryEntry {
        date: date.to_string(),
        reason: reason.trim().to_string(),
        changes: HashMap::new(),
        bounds_changes,
        tolerances: baseline.tolerances.clone(),
        bounds: baseline.bounds.clone(),
    });
    Ok(())
}

/// Replay the history log against current values: a hand edit to
/// `metrics` (or policy) breaks the replay. Tolerances/bounds ride
/// each entry so policy edits break it too. Bound moves replay from
/// `bounds_changes`; entries predating that field replay bounds from
/// their snapshot, which is behavior-identical for them.
#[must_use]
pub fn baseline_replays(baseline: &Baseline) -> bool {
    let mut metrics: HashMap<String, f64> = HashMap::new();
    let mut tolerances: HashMap<String, f64> = HashMap::new();
    let mut bounds: HashMap<String, f64> = HashMap::new();
    for entry in &baseline.history {
        for (name, (_, value)) in &entry.changes {
            metrics.insert(name.clone(), *value);
        }
        if entry.bounds_changes.is_empty() {
            bounds.clone_from(&entry.bounds);
        } else {
            for (name, (_, value)) in &entry.bounds_changes {
                bounds.insert(name.clone(), *value);
            }
        }
        tolerances.clone_from(&entry.tolerances);
    }
    metrics == baseline.metrics && tolerances == baseline.tolerances && bounds == baseline.bounds
}

/// Human-readable rendering: one line per metric, worst news first.
#[must_use]
pub fn render_human(card: &Scorecard) -> String {
    let mut out = format!("scorecard: {} lines\n", card.lines.len());
    for line in &card.lines {
        let status = match line.status {
            MetricStatus::Pass => "pass",
            MetricStatus::Violation => "VIOLATION",
            MetricStatus::NoBaseline => "no-baseline",
        };
        let base = line.baseline.map_or("-".to_string(), |b| format!("{b:.4}"));
        let delta = line.delta.map_or("-".to_string(), |d| format!("{d:+.4}"));
        let _ = writeln!(
            out,
            "{status} {} value={:.4} baseline={base} delta={delta} ({})",
            line.name, line.value, line.repro
        );
    }
    out
}

/// JSON rendering for machine consumers.
#[must_use]
pub fn render_json(card: &Scorecard) -> String {
    let lines: Vec<serde_json::Value> = card
        .lines
        .iter()
        .map(|line| {
            let status = match line.status {
                MetricStatus::Pass => "pass",
                MetricStatus::Violation => "violation",
                MetricStatus::NoBaseline => "no-baseline",
            };
            serde_json::json!({
                "name": line.name,
                "value": line.value,
                "baseline": line.baseline,
                "delta": line.delta,
                "status": status,
                "repro": line.repro,
            })
        })
        .collect();
    serde_json::json!({
        "lines": lines,
        "regressions": card.regressions.iter().map(|item| serde_json::json!({
            "name": item.name, "delta": item.delta, "repro": item.repro,
        })).collect::<Vec<_>>(),
        "exit_code": card.exit_code,
    })
    .to_string()
}

/// Load a checked-in baseline. A missing file is `Ok(None)`: every
/// measured metric then reports `NoBaseline` instead of failing.
pub fn load_baseline(path: &std::path::Path) -> Result<Option<Baseline>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    serde_json::from_str::<Baseline>(&text)
        .map(Some)
        .map_err(|e| format!("cannot parse {}: {e}", path.display()))
}

/// Persist a baseline (pretty JSON, stable key order is not promised;
/// callers diff through `baseline_replays`, never raw text).
pub fn save_baseline(path: &std::path::Path, baseline: &Baseline) -> Result<(), String> {
    let text = serde_json::to_string_pretty(baseline)
        .map_err(|e| format!("cannot encode baseline: {e}"))?;
    std::fs::write(path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

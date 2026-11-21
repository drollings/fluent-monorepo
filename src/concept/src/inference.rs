//! Rule-based ontology inference: subclass-transitivity derivation over the
//! shared hierarchy.
//!
//! **Status: compatibility surface (scaffold).** Exercised by unit tests
//! today; kept as the stable home for rule-based derivation (new rule types
//! fail closed via [`InferenceError::UnsupportedRule`]) so inference never
//! grows a second implementation.
//!
//! **Breaking change (unreleased): `CapabilityInference` removed.** The
//! duck-typing capability index had zero in-tree consumers; subclass
//! reasoning now owns the only index via `fluent_dag::type_inference`.
//! External users needing it should vendor the deleted impl from git history
//! rather than depending on a restored shim.
//!
//! Live multi-consumer surface: [`yago`](crate::yago) (taxonomy loading),
//! [`taxonomy`](crate::taxonomy) (classification), and
//! [`plausibility`](crate::plausibility) (triple scoring).
use std::collections::{HashMap, HashSet};

use fluent_dag::type_inference::TypeInference;
use fluent_rdf::parser::Term;
use fluent_rdf::parser::Triple;
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RuleType {
    SubclassTransitivity,
    SubpropertyTransitivity,
    DomainRange,
    InverseOf,
}

#[derive(Debug, Clone)]
pub struct InferenceRule {
    pub rule_type: RuleType,
    pub trigger_predicate: String,
}

#[derive(Error, Debug)]
pub enum InferenceError {
    #[error("no triples provided")]
    EmptyInput,
    /// A rule the engine cannot execute. Only subclass transitivity is
    /// implemented; other rules fail closed instead of silently deriving
    /// nothing.
    #[error("unsupported rule: {0:?}")]
    UnsupportedRule(RuleType),
}

pub struct InferenceEngine {
    rules: Vec<InferenceRule>,
}

impl InferenceEngine {
    pub fn new() -> Self {
        Self { rules: Vec::new() }
    }

    pub fn add_rule(&mut self, rule: InferenceRule) {
        self.rules.push(rule);
    }

    pub fn infer(&self, triples: &[Triple]) -> Result<Vec<Triple>, InferenceError> {
        let mut derived: Vec<Triple> = Vec::new();

        for rule in &self.rules {
            match rule.rule_type {
                RuleType::SubclassTransitivity => {
                    infer_subclass_transitivity(triples, &mut derived, &rule.trigger_predicate);
                }
                other => return Err(InferenceError::UnsupportedRule(other)),
            }
        }

        Ok(derived)
    }
}

impl Default for InferenceEngine {
    fn default() -> Self {
        Self::new()
    }
}

/// Materialize every implied subclass edge absent from the input.
///
/// IRIs are interned to dense ids and closed with the shared
/// [`TypeInference`] index (single topological pass over the acyclic
/// majority, scoped fixpoint over cyclic leftovers) instead of the old
/// O(E²) String-key round-robin fixpoint. The derived SET is identical
/// (pinned by equivalence tests); emission order is deterministic
/// (sorted by subject, then object IRI) rather than fixpoint-discovery
/// order — no caller observes order (inference tests pin counts/sets).
///
/// Reflexive pairs need care: the index counts every class as its own
/// ancestor, but the old fixpoint derived `(a, a)` only for classes on a
/// genuine directed cycle (a length-≥1 path back to themselves). The
/// materialization keeps that rule — `(a, a)` is emitted exactly when
/// some *other* class is mutually reachable with `a`.
fn infer_subclass_transitivity(base: &[Triple], derived: &mut Vec<Triple>, predicate_iri: &str) {
    let mut id_of: HashMap<String, i64> = HashMap::new();
    let mut iris: Vec<String> = Vec::new();
    let mut edges: Vec<[i64; 2]> = Vec::new();
    let mut base_pairs: HashSet<(i64, i64)> = HashSet::new();
    for t in base.iter().chain(derived.iter()) {
        if !is_subclass_triple(t, predicate_iri) {
            continue;
        }
        if let (Some(s), Some(o)) = (triple_subject_iri(t), triple_object_iri(t)) {
            let sub = *id_of.entry(s.clone()).or_insert_with(|| {
                iris.push(s.clone());
                iris.len() as i64 - 1
            });
            let obj = *id_of.entry(o.clone()).or_insert_with(|| {
                iris.push(o.clone());
                iris.len() as i64 - 1
            });
            edges.push([sub, obj]);
            base_pairs.insert((sub, obj));
        }
    }
    if iris.is_empty() {
        return;
    }
    let class_ids: Vec<i64> = (0..iris.len() as i64).collect();
    let closure = TypeInference::build(&class_ids, &edges);
    // A class is on a genuine directed cycle exactly when some *other* class
    // is mutually reachable with it. Checked per node against the memoized
    // shared closure with early exit — no materialized ancestor-set map, no
    // pair loop. The diagonal reflexive check below is then O(1) per class.
    let on_cycle = |sub: i64| {
        closure
            .ancestors_arc(sub)
            .iter()
            .any(|&other| other != sub && closure.ancestors_arc(other).contains(&sub))
    };
    // Emit implied edges per node straight from the shared closure (one walk
    // per class, not one probe per class pair). The shared walk excludes the
    // queried node itself, so reflexive pairs never arise here — they are
    // added explicitly below under the preserved on-cycle rule.
    let mut implied: Vec<(String, String)> = Vec::new();
    for &sub in &class_ids {
        for obj in closure.ancestors_arc(sub).iter() {
            if *obj != sub && !base_pairs.contains(&(sub, *obj)) {
                implied.push((iris[sub as usize].clone(), iris[*obj as usize].clone()));
            }
        }
        if on_cycle(sub) && !base_pairs.contains(&(sub, sub)) {
            implied.push((iris[sub as usize].clone(), iris[sub as usize].clone()));
        }
    }
    implied.sort();
    for (sub, obj) in implied {
        derived.push(build_subclass_triple(&sub, predicate_iri, &obj));
    }
}

fn is_subclass_triple(t: &Triple, predicate_iri: &str) -> bool {
    matches!(&t.predicate, Term::Iri(s) if s == predicate_iri)
}

fn triple_subject_iri(t: &Triple) -> Option<String> {
    match &t.subject {
        Term::Iri(s) => Some(s.clone()),
        _ => None,
    }
}

fn triple_object_iri(t: &Triple) -> Option<String> {
    match &t.object {
        Term::Iri(s) => Some(s.clone()),
        _ => None,
    }
}

fn build_subclass_triple(subject_iri: &str, predicate_iri: &str, object_iri: &str) -> Triple {
    Triple {
        subject: Term::Iri(subject_iri.to_string()),
        predicate: Term::Iri(predicate_iri.to_string()),
        object: Term::Iri(object_iri.to_string()),
    }
}

#[cfg(test)]
#[path = "../tests/inference_golden.rs"]
mod inference_golden_tests;

#[cfg(test)]
#[path = "../tests/inference_equiv.rs"]
mod inference_equiv_tests;

//! Capability-aware dependency resolver.
//!
//! ## Two-phase design — read this before editing
//!
//! Resolution is deliberately split into **two phases**, and the boundary
//! between them is load-bearing. The two phases are NOT duplicates of each
//! other:
//!
//! 1. **Phase 1 — narrowing (semantic selection).** `resolve_narrow_one`
//!    decides *which* targets participate in the plan. Targets are
//!    duck-typed: an `Abstract` target provides a capability by **name**
//!    match rather than self-provision, and a capability can have multiple
//!    competing providers. So this phase *chooses* providers — it does not
//!    traverse a graph. It applies the narrowing pipeline (`narrowing.rs`),
//!    resolves implicit name self-provision (`closure.rs`), and records
//!    narrowing losers as capability-scoped `(capability, provider)`
//!    bindings so a loser can never re-enter through the capability it
//!    lost while staying eligible for capabilities it still provides.
//!
//! 2. **Phase 2 — pure Kahn's algorithm.** Once narrowing has reduced the
//!    ambiguous, multi-provider capability graph to a clean selection,
//!    `plan_from_set` topologically orders that *already-selected* set. It
//!    shares the Kahn loop with `DependencyGraph::topo_sort_inner` via
//!    `crate::dep_graph::kahn_sort` — only the edge derivation differs (this
//!    resolver resolves `depends` capability bits to their providers through
//!    the registry, then restricts to the selected set).
//!
//! `plan_from_set` cannot delegate wholesale to `DependencyGraph::topo_sort`
//! because (a) target ids and capability ids are two `usize` index spaces
//! that `DependencyGraph<K>`'s single key type would alias inside a single
//! registered graph, and (b) it must order exactly the selected set with no
//! re-expansion — re-expanding would re-introduce rejected (narrowing-loser)
//! targets through uncontested capabilities. The shared `kahn_sort` core
//! sidesteps both: it orders only the nodes handed to it, and each caller
//! builds its own `in_degree`/`adjacency` from its own source of truth.

use std::collections::{HashMap, HashSet};

use crate::closure::{self, ClosureCtx, RejectionFilter};
use crate::error::ResolverError;
use crate::narrowing;
use crate::target::{Target, TargetRegistry};
use common_core::interner::CapabilityInterner;
use fluent_types::TargetType;

#[derive(Debug, Clone)]
pub struct ExecutionPlan {
    pub order: Vec<usize>,
    pub target_names: Vec<String>,
}

impl ExecutionPlan {
    pub fn len(&self) -> usize {
        self.order.len()
    }
    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    /// Resolve the planned bit indices back to registry targets, skipping
    /// stale indices (registry changed since resolve). This keeps the plan
    /// a plain value while letting executors compose it without per-entry
    /// `get_by_bit_index` boilerplate at every call site.
    #[must_use]
    pub fn targets<'r>(
        &self,
        registry: &'r crate::target::TargetRegistry,
    ) -> Vec<&'r crate::target::Target> {
        self.order
            .iter()
            .filter_map(|bit| registry.get_by_bit_index(*bit))
            .collect()
    }

    /// Compose a plan back to registry names, skipping stale indices. The
    /// executor seam uses this instead of per-entry `get_by_bit_index`
    /// boilerplate; on a fresh registry it equals `target_names`.
    #[must_use]
    pub fn resolve_names(&self, registry: &crate::target::TargetRegistry) -> Vec<String> {
        self.targets(registry)
            .iter()
            .map(|t| t.name.to_string())
            .collect()
    }
}

/// Provider-selection policy for the resolver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderSelection {
    /// Classic include-all semantics: every provider produces a distinct
    /// artifact. Correct for build graphs where multiple providers for the
    /// same capability should all be included.
    All,
    /// Yamake capability-graph semantics: apply narrowing rules to pick
    /// exactly one provider per contested capability. Report structured
    /// ambiguity when narrowing fails.
    NarrowOne,
}

/// Resolves target dependencies into an execution order using Kahn's algorithm.
///
/// # Examples
///
/// ```no_run
/// use fluent_dag::resolver::DependencyResolver;
/// use fluent_dag::target::TargetRegistry;
///
/// let registry = TargetRegistry::new();
/// // ... register targets ...
/// let resolver = DependencyResolver::new(&registry);
/// let plan = resolver.resolve(&["build".into()]).unwrap();
/// assert!(!plan.is_empty());
/// ```
pub struct DependencyResolver<'a> {
    registry: &'a TargetRegistry,
    strict: bool,
    caps: Option<&'a CapabilityInterner>,
    selection: ProviderSelection,
}

impl<'a> DependencyResolver<'a> {
    /// Single home for seed→bit conversion (both `resolve` paths share it).
    fn seed_bits(&self, target_names: &[&str]) -> Result<Vec<usize>, ResolverError> {
        target_names
            .iter()
            .map(|name| {
                self.registry
                    .get(name)
                    .map(|t| t.id as usize)
                    .ok_or_else(|| ResolverError::TargetNotFound((*name).to_string()))
            })
            .collect()
    }

    pub fn new(registry: &'a TargetRegistry) -> Self {
        Self {
            registry,
            strict: true,
            caps: None,
            selection: ProviderSelection::All,
        }
    }

    pub fn with_narrowing(registry: &'a TargetRegistry, caps: &'a CapabilityInterner) -> Self {
        Self {
            registry,
            strict: true,
            caps: Some(caps),
            selection: ProviderSelection::NarrowOne,
        }
    }

    #[must_use]
    pub fn with_strict(mut self, strict: bool) -> Self {
        self.strict = strict;
        self
    }

    #[must_use]
    pub fn with_selection(mut self, sel: ProviderSelection) -> Self {
        self.selection = sel;
        self
    }

    pub fn resolve(&self, target_names: &[&str]) -> Result<ExecutionPlan, ResolverError> {
        if target_names.is_empty() {
            return Ok(ExecutionPlan {
                order: Vec::new(),
                target_names: Vec::new(),
            });
        }

        let seed_bits = self.seed_bits(target_names)?;

        match self.selection {
            ProviderSelection::All => self.resolve_all(seed_bits),
            ProviderSelection::NarrowOne => {
                let caps = self.caps.ok_or_else(|| {
                    ResolverError::MissingDependency(
                        "NarrowOne requires a CapabilityInterner".into(),
                    )
                })?;
                self.resolve_narrow_one(&seed_bits, target_names, caps)
            }
        }
    }

    /// Resolve seeds that may carry version constraints (`libBars/11`,
    /// `pkg/>=1.2`, `pkg/10..12`).
    ///
    /// Each constrained import pre-selects exactly one provider
    /// (match-or-refuse via `crate::version::select_provider`); the rewritten
    /// seed list then runs through the unchanged [`resolve`](Self::resolve)
    /// paths. Bare seeds pass through untouched, so unconstrained resolution
    /// behaves byte-identically to `resolve`. Provider versions come from the
    /// caller's `versions` map (target name → version) — the registry itself
    /// is untouched. A constrained import without a `CapabilityInterner`
    /// refuses with `MissingDependency` rather than guessing.
    /// Thin wrapper over [`preselect_versioned_seeds`](crate::version::preselect_versioned_seeds):
    /// the version-pin pre-selection lives in `version.rs`; this only
    /// rewrites the seeds and runs the unchanged [`resolve`](Self::resolve)
    /// paths.
    pub fn resolve_versioned(
        &self,
        seeds: &[&str],
        versions: &std::collections::HashMap<String, crate::version::Version>,
    ) -> Result<ExecutionPlan, ResolverError> {
        let (rewritten, excluded) =
            crate::version::preselect_versioned_seeds(self.registry, self.caps, seeds, versions)?;
        let refs: Vec<&str> = rewritten.iter().map(String::as_str).collect();
        let seed_bits = self.seed_bits(&refs)?;
        match self.selection {
            ProviderSelection::All => self.resolve_all_with(seed_bits, &excluded),
            ProviderSelection::NarrowOne => {
                let caps = self.caps.ok_or_else(|| {
                    ResolverError::MissingDependency(
                        "NarrowOne requires a CapabilityInterner".into(),
                    )
                })?;
                self.resolve_narrow_one_with(&seed_bits, &refs, caps, &excluded)
            }
        }
    }

    fn resolve_all(&self, seed_bits: Vec<usize>) -> Result<ExecutionPlan, ResolverError> {
        self.resolve_all_with(seed_bits, &HashSet::new())
    }

    /// `resolve_all` with an exclusion set: excluded targets never enter the
    /// plan through expansion (explicit seeds still resolve — seeds bypass
    /// the guard, matching `transitive_closure` seed semantics). An empty
    /// set behaves exactly like [`resolve`](Self::resolve).
    fn resolve_all_with(
        &self,
        seed_bits: Vec<usize>,
        excluded: &HashSet<usize>,
    ) -> Result<ExecutionPlan, ResolverError> {
        self.resolve_all_with_caps(seed_bits, None, excluded)
    }

    fn resolve_all_with_caps(
        &self,
        seed_bits: Vec<usize>,
        caps: Option<&CapabilityInterner>,
        excluded: &HashSet<usize>,
    ) -> Result<ExecutionPlan, ResolverError> {
        let ctx = ClosureCtx {
            registry: self.registry,
            caps,
            strict: self.strict,
        };
        let filter = RejectionFilter {
            excluded_targets: Some(excluded),
            rejected_bindings: None,
        };
        let needed = closure::transitive_closure(&ctx, seed_bits, None, &filter)?;
        self.plan_from_set_with_caps(&needed, caps, &HashMap::new())
    }

    /// Phase 1 of the two-phase design (see the module doc comment): narrow
    /// the duck-typed, multi-provider capability graph down to the set of
    /// targets that will execute.
    ///
    /// This is a *selection* pass (a fixpoint over provider contests), not a
    /// graph walk. It records narrowing losers as capability-scoped bindings
    /// so the Phase 2 Kahn sort (`plan_from_set`) never re-introduces them
    /// for the capability they lost. Keep it separate from the ordering
    /// phase — the two phases are deliberately distinct and must not be
    /// collapsed into one.
    fn resolve_narrow_one(
        &self,
        seed_bits: &[usize],
        target_names: &[&str],
        caps: &'a CapabilityInterner,
    ) -> Result<ExecutionPlan, ResolverError> {
        self.resolve_narrow_one_with(seed_bits, target_names, caps, &HashSet::new())
    }

    /// `resolve_narrow_one` with an exclusion set (version pins): excluded
    /// providers never contest a capability — every provider list is filtered
    /// before the fast-path check, the fixpoint expansion, and the abstract
    /// self-provision branch, and the final expansion filters losers through
    /// capability-scoped bindings so they stay out for the capability they
    /// lost. An empty set behaves exactly like [`resolve`](Self::resolve).
    fn resolve_narrow_one_with(
        &self,
        seed_bits: &[usize],
        target_names: &[&str],
        caps: &'a CapabilityInterner,
        excluded: &HashSet<usize>,
    ) -> Result<ExecutionPlan, ResolverError> {
        // Discovery context: deliberately non-strict. This closure only
        // finds candidates and detects contested capabilities; a missing
        // dependency of an *unselected alternative* must not refuse a valid
        // selection before narrowing has begun. Selected prerequisites are
        // validated strictly by the fixpoint and final expansion below.
        let discovery_ctx = ClosureCtx {
            registry: self.registry,
            caps: Some(caps),
            strict: false,
        };
        let ctx = ClosureCtx {
            registry: self.registry,
            caps: Some(caps),
            strict: self.strict,
        };

        let has_abstract_seed = target_names.iter().any(|name| {
            self.registry
                .get(name)
                .is_some_and(|t| t.target_type == TargetType::Abstract)
        });

        // Step 2: compute full closure to check for multi-provider caps.
        // Discovery only (see above): missing deps of unselected
        // alternatives are collected past, never fatal here.
        let closure_set = closure::transitive_closure(
            &discovery_ctx,
            seed_bits.iter().copied(),
            None,
            &RejectionFilter::none(),
        )?;

        let mut multi_provider_cap = false;
        for &bit in &closure_set {
            if excluded.contains(&bit) {
                continue;
            }
            if let Some(target) = self.registry.get_by_bit_index(bit) {
                for cap in target.depends.iter_ones() {
                    if live_providers(self.registry.get_providers(cap), excluded).len() > 1 {
                        multi_provider_cap = true;
                        break;
                    }
                }
            }
            if multi_provider_cap {
                break;
            }
        }

        // Transitive abstract guard: a concrete seed may depend through
        // other targets on an `Abstract` node with competing providers for
        // its self-named capability. The seed-only check above would miss
        // it and take the `All` fast path, skipping narrowing entirely.
        let mut transitive_abstract_contested = false;
        if !has_abstract_seed {
            for &bit in &closure_set {
                if excluded.contains(&bit) {
                    continue;
                }
                let Some(target) = self.registry.get_by_bit_index(bit) else {
                    continue;
                };
                if target.target_type != TargetType::Abstract {
                    continue;
                }
                let Some(cap_idx) = caps.get_index(&target.name) else {
                    continue;
                };
                if live_providers(self.registry.get_providers(cap_idx), excluded).len() > 1 {
                    transitive_abstract_contested = true;
                    break;
                }
            }
        }

        // Fast path: no ambiguity at all → delegate to All (zero narrowing overhead).
        // The discovered closure is reused directly when it is provably the
        // same set the strict recompute would produce: no version exclusions
        // to apply and a lenient resolver (in strict mode the recompute is
        // the missing-dependency check, so it must run).
        if !has_abstract_seed && !transitive_abstract_contested && !multi_provider_cap {
            if excluded.is_empty() && !self.strict {
                return self.plan_from_set_with_caps(&closure_set, Some(caps), &HashMap::new());
            }
            return self.resolve_all_with_caps(seed_bits.to_vec(), Some(caps), excluded);
        }

        let mut resolved_set: HashSet<usize> = seed_bits.iter().copied().collect();
        let mut rejected_bindings: HashSet<(usize, usize)> = HashSet::new();
        let mut narrowed_winners: HashMap<usize, Option<usize>> = HashMap::new();
        let mut changed = true;

        // Step 4: NarrowOne fixpoint loop. Visit order is sorted for
        // determinism: the same registry resolves identically regardless of
        // HashMap iteration order.
        while changed {
            changed = false;
            let full_provides = compute_full_provides(self.registry, &resolved_set);

            let mut snapshot: Vec<usize> = resolved_set.iter().copied().collect();
            snapshot.sort_unstable();

            for &bit_idx in &snapshot {
                let target = self
                    .registry
                    .get_by_bit_index(bit_idx)
                    .ok_or_else(|| ResolverError::TargetNotFound(format!("bit_index {bit_idx}")))?;

                let is_abstract = target.target_type == TargetType::Abstract;
                let deps_satisfied = target.depends.not_any()
                    || target
                        .depends
                        .iter_ones()
                        .all(|c| full_provides.contains(&c));

                if !deps_satisfied {
                    for cap_idx in target.depends.iter_ones() {
                        if narrowed_winners.contains_key(&cap_idx) {
                            continue;
                        }
                        if full_provides.contains(&cap_idx) {
                            continue;
                        }
                        let providers =
                            live_providers(self.registry.get_providers(cap_idx), excluded);
                        if providers.is_empty() {
                            if let Some(p_bit) =
                                closure::implicit_provider_bit(self.registry, Some(caps), cap_idx)
                            {
                                if resolved_set.insert(p_bit) {
                                    changed = true;
                                }
                                continue;
                            }
                            if self.strict {
                                return Err(narrowing::missing_provider_error(
                                    Some(caps),
                                    cap_idx,
                                    &target.name,
                                ));
                            }
                            continue;
                        }
                        if providers.len() == 1 {
                            if resolved_set.insert(providers[0].id as usize) {
                                changed = true;
                            }
                            continue;
                        }
                        if apply_narrowed(
                            target,
                            Some(caps),
                            cap_idx,
                            providers,
                            &full_provides,
                            EmptyNarrowing::Error,
                            &mut resolved_set,
                            &mut rejected_bindings,
                            &mut narrowed_winners,
                        )? {
                            changed = true;
                        }
                    }
                }

                // Abstract self-provision branch
                if is_abstract || target.depends.not_any() {
                    let cap_idx = caps.get_index(&target.name);
                    if let Some(ci) = cap_idx {
                        if narrowed_winners.contains_key(&ci) {
                            continue;
                        }
                        let providers = live_providers(self.registry.get_providers(ci), excluded);
                        if providers.len() > 1
                            && apply_narrowed(
                                target,
                                Some(caps),
                                ci,
                                providers,
                                &full_provides,
                                EmptyNarrowing::Ignore,
                                &mut resolved_set,
                                &mut rejected_bindings,
                                &mut narrowed_winners,
                            )?
                        {
                            changed = true;
                        }
                    }
                }
            }
        }

        // Step 5: Final expansion with satisfied + rejection guards
        let full_provides = compute_full_provides(self.registry, &resolved_set);
        let rejection = RejectionFilter {
            excluded_targets: Some(excluded),
            rejected_bindings: Some(&rejected_bindings),
        };
        let final_expansion = closure::transitive_closure(
            &ctx,
            resolved_set.iter().copied(),
            Some(&full_provides),
            &rejection,
        )?;
        let mut combined: HashSet<usize> = resolved_set;
        combined.extend(final_expansion);

        let final_full_provides = compute_full_provides(self.registry, &combined);
        let selected_edges = bind_selected_edges(
            self.registry,
            caps,
            &combined,
            excluded,
            &rejected_bindings,
            &narrowed_winners,
            &final_full_provides,
        );
        // Step 6: Kahn's topological sort — use the combined set directly
        // (no re-expansion: narrowing decisions must be preserved), ordering
        // by the recorded provider→consumer bindings.
        self.plan_from_set_with_caps(&combined, Some(caps), &selected_edges)
    }

    /// Phase 2 of the two-phase design (see the module doc comment): a pure
    /// Kahn's topological sort over the already-selected `needed` set.
    ///
    /// The Kahn loop itself is shared with `DependencyGraph::topo_sort_inner`
    /// via `crate::dep_graph::kahn_sort`; only the edge derivation differs
    /// (this method resolves a target's `depends` capability bits to their
    /// providers through the registry, then restricts to the already-selected
    /// `needed` set). It must not re-expand the set — narrowing losers in
    /// `rejected` stay out because `needed` is exactly the selection result,
    /// and `kahn_sort` only ever orders the nodes passed to it.
    /// Phase 2 with recorded bindings: edges the narrowing fixpoint selected
    /// (keyed `(consumer, capability)`) win over re-derivation, so a losing
    /// provider that remains in the set for independent reasons cannot regain
    /// its losing edge (which would reorder the plan or manufacture a
    /// cycle). Capabilities without a recording keep the legacy derivation —
    /// uncontested, implicit, and version-excluded behavior is unchanged.
    fn plan_from_set_with_caps(
        &self,
        needed: &HashSet<usize>,
        caps: Option<&CapabilityInterner>,
        selected: &HashMap<(usize, usize), usize>,
    ) -> Result<ExecutionPlan, ResolverError> {
        let mut in_degree: HashMap<usize, usize> = needed.iter().map(|&k| (k, 0)).collect();
        let mut adj: HashMap<usize, Vec<usize>> = HashMap::new();
        for &bit_idx in needed {
            let target =
                self.registry
                    .get_by_bit_index(bit_idx)
                    .ok_or(ResolverError::TargetNotFound(format!(
                        "bit_index {bit_idx}"
                    )))?;
            for cap_idx in target.depends.iter_ones() {
                if let Some(&winner) = selected.get(&(bit_idx, cap_idx)) {
                    if winner != bit_idx && needed.contains(&winner) {
                        adj.entry(winner).or_default().push(bit_idx);
                        *in_degree.entry(bit_idx).or_insert(0) += 1;
                    }
                    continue;
                }
                let providers = self.registry.get_providers(cap_idx);
                let mut any_explicit = false;
                for provider in providers {
                    let provider_bit_idx = provider.id as usize;
                    if needed.contains(&provider_bit_idx) && provider_bit_idx != bit_idx {
                        adj.entry(provider_bit_idx).or_default().push(bit_idx);
                        *in_degree.entry(bit_idx).or_insert(0) += 1;
                        any_explicit = true;
                    }
                }
                if !any_explicit
                    && let Some(c) = caps
                    && let Some(p_bit) =
                        closure::implicit_provider_bit(self.registry, Some(c), cap_idx)
                    && p_bit != bit_idx
                    && needed.contains(&p_bit)
                {
                    adj.entry(p_bit).or_default().push(bit_idx);
                    *in_degree.entry(bit_idx).or_insert(0) += 1;
                }
            }
        }
        let Ok(order) = crate::dep_graph::kahn_sort(&mut in_degree, &adj, needed.len()) else {
            return Err(ResolverError::CircularDependency);
        };
        let target_names = order
            .iter()
            .map(|&bit_idx| {
                self.registry
                    .get_by_bit_index(bit_idx)
                    .map_or_else(|| format!("bit_{bit_idx}"), |t| t.name.to_string())
            })
            .collect();
        Ok(ExecutionPlan {
            order,
            target_names,
        })
    }
}

/// How a contested capability with zero surviving providers resolves after
/// narrowing. The two narrowing call sites differ exactly here: the
/// dependency-driven branch treats it as a missing provider (strict error),
/// while the abstract self-provision branch ignores it (the capability may
/// simply have no other claimant).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EmptyNarrowing {
    Error,
    Ignore,
}

/// Apply one narrowing outcome: run the shared `narrow_providers` pipeline
/// over `providers`, insert a lone winner into `resolved_set`, record its
/// rivals as `(capability, provider)` bindings, and record the winner per
/// capability so the final binding pass orders every consumer by the
/// chosen edge.
fn apply_narrowed(
    target: &Target,
    caps: Option<&CapabilityInterner>,
    cap_idx: usize,
    providers: Vec<&Target>,
    full_provides: &HashSet<usize>,
    empty: EmptyNarrowing,
    resolved_set: &mut HashSet<usize>,
    rejected_bindings: &mut HashSet<(usize, usize)>,
    narrowed_winners: &mut HashMap<usize, Option<usize>>,
) -> Result<bool, ResolverError> {
    let narrowed = narrowing::narrow_providers(providers.clone(), full_provides);
    match narrowed.len() {
        0 => match empty {
            EmptyNarrowing::Error => Err(narrowing::missing_provider_error(
                caps,
                cap_idx,
                &target.name,
            )),
            EmptyNarrowing::Ignore => {
                narrowed_winners.insert(cap_idx, None);
                Ok(false)
            }
        },
        1 => {
            let mut changed = false;
            if resolved_set.insert(narrowed[0].id as usize) {
                changed = true;
            }
            for candidate in providers {
                if candidate.id != narrowed[0].id {
                    rejected_bindings.insert((cap_idx, candidate.id as usize));
                }
            }
            narrowed_winners.insert(cap_idx, Some(narrowed[0].id as usize));
            Ok(changed)
        }
        _ => Err(narrowing::ambiguous_error(caps, cap_idx, &narrowed)),
    }
}

fn bind_selected_edges(
    registry: &TargetRegistry,
    caps: &CapabilityInterner,
    combined: &HashSet<usize>,
    excluded: &HashSet<usize>,
    rejected_bindings: &HashSet<(usize, usize)>,
    narrowed_winners: &HashMap<usize, Option<usize>>,
    full_provides: &HashSet<usize>,
) -> HashMap<(usize, usize), usize> {
    let mut selected: HashMap<(usize, usize), usize> = HashMap::new();
    let mut ordered: Vec<usize> = combined.iter().copied().collect();
    ordered.sort_unstable();
    for bit_idx in ordered {
        let Some(target) = registry.get_by_bit_index(bit_idx) else {
            continue;
        };
        for cap_idx in target.depends.iter_ones() {
            if let Some(Some(winner)) = narrowed_winners.get(&cap_idx) {
                selected.insert((bit_idx, cap_idx), *winner);
                continue;
            }
            let live: Vec<usize> = registry
                .get_providers(cap_idx)
                .into_iter()
                .filter(|t| {
                    let b = t.id as usize;
                    combined.contains(&b)
                        && !excluded.contains(&b)
                        && !rejected_bindings.contains(&(cap_idx, b))
                })
                .map(|t| t.id as usize)
                .collect();
            if live.len() == 1 {
                selected.insert((bit_idx, cap_idx), live[0]);
            } else if live.len() > 1 {
                let candidates: Vec<&Target> = live
                    .iter()
                    .filter_map(|b| registry.get_by_bit_index(*b))
                    .collect();
                let narrowed = narrowing::narrow_providers(candidates, full_provides);
                if narrowed.len() == 1 {
                    selected.insert((bit_idx, cap_idx), narrowed[0].id as usize);
                }
            } else if let Some(p_bit) =
                closure::implicit_provider_bit(registry, Some(caps), cap_idx)
                && combined.contains(&p_bit)
            {
                selected.insert((bit_idx, cap_idx), p_bit);
            }
        }
    }
    selected
}

/// Providers surviving an exclusion set (version pins): drops every target
/// whose bit index is excluded. Empty exclusions return the input unchanged.
fn live_providers<'t>(
    providers: Vec<&'t Target>,
    excluded: &std::collections::HashSet<usize>,
) -> Vec<&'t Target> {
    providers
        .into_iter()
        .filter(|t| !excluded.contains(&(t.id as usize)))
        .collect()
}

fn compute_full_provides(registry: &TargetRegistry, target_set: &HashSet<usize>) -> HashSet<usize> {
    let mut provides: HashSet<usize> = HashSet::new();
    for &bit_idx in target_set {
        if let Some(target) = registry.get_by_bit_index(bit_idx) {
            for cap in target.provides.iter_ones() {
                provides.insert(cap);
            }
        }
    }
    provides
}

/// Build-graph resolver: no interner field exists, so the `All` path cannot
/// name a capability. Shares the single `DependencyResolver` core by
/// delegation; illegality is a compile error (no caps argument to forget).
pub struct ResolverAll<'a> {
    registry: &'a TargetRegistry,
    strict: bool,
}

impl<'a> ResolverAll<'a> {
    /// Build-graph resolver over `registry` (strict by default).
    pub fn new(registry: &'a TargetRegistry) -> Self {
        Self {
            registry,
            strict: true,
        }
    }

    /// Toggle strict missing-dependency errors (non-strict skips unresolvable
    /// deps, same as the legacy `All` path).
    #[must_use]
    pub fn with_strict(mut self, strict: bool) -> Self {
        self.strict = strict;
        self
    }

    /// Resolve seeds through the shared `All` core (include every provider).
    pub fn resolve(&self, target_names: &[&str]) -> Result<ExecutionPlan, ResolverError> {
        DependencyResolver::new(self.registry)
            .with_strict(self.strict)
            .resolve(target_names)
    }

    /// Version-constrained resolve through the shared `All` core.
    pub fn resolve_versioned(
        &self,
        seeds: &[&str],
        versions: &std::collections::HashMap<String, crate::version::Version>,
    ) -> Result<ExecutionPlan, ResolverError> {
        DependencyResolver::new(self.registry)
            .with_strict(self.strict)
            .resolve_versioned(seeds, versions)
    }
}

/// Capability-graph resolver: the interner is mandatory at construction, so
/// `NarrowOne` without capabilities cannot be expressed. Shares the single
/// `DependencyResolver` core by delegation; the legacy runtime-`None` guard
/// stays only in the deprecated alias and never fires here.
pub struct ResolverNarrow<'a> {
    registry: &'a TargetRegistry,
    caps: &'a CapabilityInterner,
    strict: bool,
}

impl<'a> ResolverNarrow<'a> {
    /// Capability-graph resolver over `registry` with mandatory `caps`.
    pub fn new(registry: &'a TargetRegistry, caps: &'a CapabilityInterner) -> Self {
        Self {
            registry,
            caps,
            strict: true,
        }
    }

    /// Toggle strict missing-provider errors.
    #[must_use]
    pub fn with_strict(mut self, strict: bool) -> Self {
        self.strict = strict;
        self
    }

    /// Resolve seeds through the shared `NarrowOne` core.
    pub fn resolve(&self, target_names: &[&str]) -> Result<ExecutionPlan, ResolverError> {
        DependencyResolver::with_narrowing(self.registry, self.caps)
            .with_strict(self.strict)
            .with_selection(ProviderSelection::NarrowOne)
            .resolve(target_names)
    }

    /// Version-constrained resolve through the shared `NarrowOne` core.
    pub fn resolve_versioned(
        &self,
        seeds: &[&str],
        versions: &std::collections::HashMap<String, crate::version::Version>,
    ) -> Result<ExecutionPlan, ResolverError> {
        DependencyResolver::with_narrowing(self.registry, self.caps)
            .with_strict(self.strict)
            .with_selection(ProviderSelection::NarrowOne)
            .resolve_versioned(seeds, versions)
    }
}

#[cfg(test)]
#[path = "../tests/resolver.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/type_state.rs"]
mod type_state_tests;

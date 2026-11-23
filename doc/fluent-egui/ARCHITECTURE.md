# fluent-egui — Architecture

> Pointer to the crate root (`src/fluent-egui/src/lib.rs`). Every type named
> below exists in `src/fluent-egui/src/`.

## Role

This crate is a **fluent-wvr control pane over egui components** — it is
not a UI framework and must never become one. Every user-facing value is a
`WvrComponent` (`WvrFieldAccess` + `WvrDescribable` + `WvrWorkUnit`): editors render
from the `describe()` schema, compute rides DAG plans, concurrency rides
`SupervisedBatch` and bounded pools. What the user sees is egui widgets;
what the workspace drives is the uniform component face. UI primitives
(`Ui`, `Painter`, `Layout`, `Context`, widgets, fonts, text shaping, the
event loop, textures) stay in the `egui` crate — this crate composes them,
never redefines them. A local `pub struct Ui` (or `Painter`, `Layout`,
`Context`, `FontDefinitions`, `Slider`, `Window`, `Response`) is how a
control pane silently becomes a framework; the `lib.rs` suite pins that
none exists.

## Module table

| Module | Purpose | Path |
|--------|---------|------|
| `config` | `PaneConfig` / `ThemeConfig` control-plane components (theme file loading, JSON) | `src/fluent-egui/src/config.rs` |
| `tokens` | Material token component: validated role table → one immutable scheme → `egui` visuals | `src/fluent-egui/src/tokens.rs` |
| `style` | `IndicatorStyle` component (colors, strokes as fields) | `src/fluent-egui/src/style.rs` |
| `fields` | Schema-driven editors: one editor per `describe()` field over `WvrFieldAccess` (sliders never clamp, refusals return named errors) | `src/fluent-egui/src/fields.rs` |
| `slot` | Hot-slot stack: isolated per-indicator configs behind `Box<dyn WvrComponent>`, overlay cards, settings panes | `src/fluent-egui/src/slot.rs` |
| `dialog` | Staged dialog lifecycle (drafts seed from live contracts, commit through them) | `src/fluent-egui/src/dialog.rs` |
| `modal` | Generic searchable catalog modal over shared registry + lowered-haystack primitives | `src/fluent-egui/src/modal.rs` |
| `notice` | Bounded notice queue (`Notice` component, dedupe, expiry, aborts) | `src/fluent-egui/src/notice.rs` |
| `table` | Virtualized table plan: column registry, sort state, sparse selection, O(visible) culled window (rows stay with the caller) | `src/fluent-egui/src/table.rs` |
| `plan` | `PanePlan`: DAG-ordered compute nodes, readiness, cancellation (no second scheduler) | `src/fluent-egui/src/plan.rs` |
| `feed` | Concurrency perimeter: `PaneWaveUnit` supervision waves, credit-bounded intake, refresh gates, abort handles | `src/fluent-egui/src/feed.rs` |
| `replay` | Replay checkpoints over the caller-built plan; toolbar-facing `ReplayState` component | `src/fluent-egui/src/replay.rs` |
| `paint` | Headless pane-local geometry builders + thin `egui::Painter` emitters (clip to rect, theme-resolved colors, display `f64` only) | `src/fluent-egui/src/paint.rs` |
| `fonts` | Font registration through egui's own `FontInsert` / `FontData` / `FontDefinitions` (bundled + custom) | `src/fluent-egui/src/fonts.rs` |
| `icons` | Shell-owned fingerprinted raster cache over an injected renderer; vector built-ins stay on the headless-geometry path | `src/fluent-egui/src/icons.rs` |
| `images` | Gated image ingestion: pool-bound fetch, validated bytes, caller-held textures | `src/fluent-egui/src/images.rs` |
| `wheel` | Region-aware wheel routing over headless rects (unit-testable, terminal never re-decides) | `src/fluent-egui/src/wheel.rs` |
| `error` | `EguiError` taxonomy | `src/fluent-egui/src/error.rs` |

## Load-bearing invariants

- Paint edge: `egui` (and the optional `eframe` demo shell) may be depended on only by this crate and the terminal crate — enforced by the `lib.rs` suite, including the split-repo terminal.
- One-way numeric boundary: `Decimal` becomes display `f64` upstream; no `f64` held here is ever parsed back into a decision.
- No paint dependency re-export from the crate root.
- `#![forbid(unsafe_code)]`.
- Headless-first: geometry, routing, and plans compute without a UI context so tests never need screenshots; painters take precomputed geometry plus theme colors.

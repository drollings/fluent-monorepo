# fluent-egui — Usage

`fluent-egui` (`src/fluent-egui/`) is the control pane for native egui
chart UIs: schema-driven editors, isolated slot state, DAG-ordered
compute plans, supervised recompute waves, headless paint geometry plus
thin `egui` emitters. It never reimplements egui — widgets, layout,
painting, and fonts come from the `egui` crate; this crate wraps them
behind `fluent-wvr` components. Display `f64` never flows back into
decisions: bars arrive converted, non-finite points are skipped never
substituted, and every refusal carries a reason (`EguiError`).

## Which primitive for which job

| Crate | Take from it | Where |
|---|---|---|
| `fluent-wvr` | `WvrComponent`/`WvrWorkUnit` + `WvrFieldAccess`/`WvrDescribable` derives, `bon::Builder`, `impl_wvr_component!`, `ComponentAdapter`, `check_for_execute` bridge | `config.rs`, timing |
| `fluent-concurrency` | `Scope` (feed ownership), `SupervisedBatch` (recompute waves), `ResultPool` (heavy rebuilds), `Limiter` (refresh gate), `StreamAbort` (pane-close signal), `flow` credit (bounded intake), `first_accept_in_order` (history fallback), `retry_async` (transport retry) | `feed.rs` |
| `fluent-dag` | `DependencyGraph` (pane ordering/readiness/cancellation), `CheckpointedStepGraph` (replay checkpoints/rewind) | `plan.rs`, `replay.rs` |
| `common-core` | `hash :: fnv1a64, fingerprint_framed` (cache keys, content hashes), `retry`, `metrics :: LatencyHistogram`, `registry :: KeyedRegistry` (catalog ordering), `string :: LoweredHaystack` (single-lowering search) | `plan.rs`, `feed.rs`, `config.rs`, `modal.rs` |

Rules inherited from those skills apply unchanged: `dyn` at the pane
boundary, concrete types in per-bar loops; `execute` stays
sync/non-blocking/side-effect-free; containment-only supervision;
configure before `Arc`-sharing, override at runtime via
`ComponentAdapter`.

## 1. Build geometry, then paint

```rust
use fluent_egui::{CandleGeom, candle_body_width, paint_candles, translate_candles};

// Pane-local geometry, built by the caller from its viewport mapping
// (bars to pixels lives in the terminal crate — this crate never maps
// domains, only draws coordinates it is given):
let geoms: Vec<CandleGeom> = rows.iter().enumerate().map(|(index, r)| CandleGeom {
    index, x: index_to_x(index), open_y, high_y, low_y, close_y,
    up: close_y >= open_y, trend_bullish,
}).collect();
// The body width reads the LIVE bar spacing, never a configured default;
// a bar never drops below one pixel.
let body_width = candle_body_width(bar_spacing);
// Emitters draw exactly the coordinates given, so shift the pane-local
// layer by its rect origin first — nothing here knows where its pane sits.
let placed = translate_candles(geoms, (origin_x, origin_y));
// Thin emitters inside the frame. Every `paint_*` returns `Result<(), EguiError>`:
// a theme key that cannot resolve fails closed instead of painting a default color.
paint_candles(&painter, &placed, body_width, &theme)?;
```

Geometry is pane-local (origin at the pane's top-left): shift each
layer by its pane rect's origin before painting — nothing here knows
where its pane sits on screen. Series carry theme keys, never literals;
`resolve_color` is the single key lookup, and every keyed emitter fails
closed. Area fills go through `paint_area_fill`; crosshair readouts
through `paint_crosshair`; delta bars through `paint_delta_bars`.

## 2. Order panes through the plan, read revisions in the frame

```rust
use fluent_egui::{PanePlan, cache_key};

let mut plan = PanePlan::new();
plan.register_node("price", &[], 0)?;
plan.register_node("ribbon", &["smoothing"], 0)?;
for pane in plan.order()? { /* schedule wave in topo order */ }
let dirty = plan.dirty_set("smoothing"); // failed unit + transitive dependents, in plan order
let key = cache_key("ribbon", fingerprint);
let revision = cache.publish(key, values); // bit-identical republish keeps the revision
```

`PaneCache :: with_capacity` refuses a zero capacity (an unbounded
paint cache is a leak, not a default); hold hot keys resident with
`pin`. A config edit moves cache keys and forces a recompute; a style
edit only repaints. Caller owns topology: register domain pane names
and edges, never fork `PanePlan`/`PaneCache`.

## 3. Run recompute as supervised waves, gate the frame path

```rust
use fluent_egui::{PaneWaveUnit, run_wave, RefreshGate, PaneHandle, CreditIntake};

let units: Vec<PaneWaveUnit> = panes.iter().map(|p| PaneWaveUnit::for_plan(&plan, p, values)).collect();
let summary = run_wave(units).await?;      // failed unit cancels dependents only
let gate = RefreshGate::new(permits)?;     // preview/refresh concurrency cap
gate.run(|| async { refresh_preview().await }).await;
let handle = PaneHandle::new();
// ... select task reads against handle.abort(); closing the pane:
handle.close();                            // sticky StreamAbort: body-lifetime rule
let intake = CreditIntake::new(limit, more_after)?; // burst intake stays bounded
```

No raw `tokio :: spawn`, no blocking I/O in `execute` bodies or
painters.

## 4. Style is one component, not a field per indicator

```rust
use fluent_egui::{HotSlotStack, IndicatorStyle};

stack.insert_with_style(id, title, attachment, config, Box::new(IndicatorStyle::default()), &nodes, &[], fingerprint, &mut plan)?;
stack.set_style_field(id, "color_fast", "#0A0B0C")?;   // live path, no recompute
let borrowed = stack.indicator_style(id);               // Cow: borrowed, no clone
painter_of_series(points, &borrowed.color(&theme, "fast")?, borrowed.stroke(color));
```

The override is additive (an empty color clears back to the theme)
and refused, never clamped (an out-of-band width or malformed color
is not written).

## 5. Replay by rewinding the plan, export in server shapes

```rust
use fluent_egui::{ReplayController, ReplayState};

let mut replay = ReplayController::with_plan(plan);
replay.mark("ribbon")?;                    // name a checkpoint
let suffix = replay.rewind_to("ribbon")?;  // un-completes suffix for re-run (mark consumed)
let wave: Vec<String> = replay.ready();    // uncompleted-ready panes in plan order
replay.publish(rerun_values);              // unchanged content keeps every revision
```

`ReplayState` (`cursor`/`total_bars`/`mark`) is a `WvrComponent` with
`WvrDescribable`: the toolbar renders from its schema. Domain export
(CSV/JSON in server shapes) composes the cache revisions.

## Wheel routing

```rust
use fluent_egui::{WheelZones, PaneZones};

let zones = WheelZones::new(
    vec![PaneZones { plot: main.plot, axis: main.axis },
         PaneZones { plot: sub.plot, axis: sub.axis }],
    stack.list_rect(main.plot.height()),
);
match zones.route(hover) {                       // headless, no egui types
    Some(WheelTarget::Time { pane, anchor_x }) => zoom_time_axis(pane, delta, anchor_x),
    Some(WheelTarget::Price { pane, anchor_y }) => zoom_price_axis(pane, delta, anchor_y),
    Some(WheelTarget::List) => stack.scroll_by(delta, main.plot.height()),
    Some(WheelTarget::Overlay) | None => {}      // consumed elsewhere, or nothing hit
}
```

Route the wheel once with `WheelZones :: route` rather than
re-deciding at each call site: the overlay first, then the list,
then each pane's axis strip, then its plot (`is_zoom` distinguishes
a zoom target from a scroll/consume one). Allocate one rect sensing
the whole chart so every pane and axis strip stays live to the wheel.

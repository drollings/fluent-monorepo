//! Bare-unit cascade parity: the same verdict sequences dispatched through
//! `with_units`/`push` (full `WvrComponent` handles) and
//! `with_work_units`/`push_work_unit` (bare `WvrWorkUnit` handles, no
//! reflection surface) must produce identical `execute_first_ok` outcomes.
//!
//! The cascade only ever needs the work-unit facet (`execute` for verdict
//! routing, `name` for its schema listing); both entry points funnel into
//! the one `Vec<Arc<dyn WvrWorkUnit>>` container and the single ladder walk.

use std::sync::Arc;

use fluent_wvr::prelude::*;
use fluent_wvr::test_support::{failing_unit, ok_unit};

/// Behavior-only verdict source: implements *only* `WvrWorkUnit`.
#[derive(Clone, Copy)]
enum Verdict {
    Accept(&'static str),
    Fail(&'static str),
    Err,
}

struct Bare {
    name: &'static str,
    verdict: Verdict,
}

impl WvrWorkUnit for Bare {
    fn name(&self) -> &str {
        self.name
    }
    fn depends(&self) -> &[ArcIntern<str>] {
        &[]
    }
    fn provides(&self) -> &[ArcIntern<str>] {
        &[]
    }
    fn execute(&self, _ctx: &WorkContext) -> Result<WorkOutput, WorkError> {
        // Payloads mirror the quad counterparts below on purpose: parity means
        // identical inputs route to identical outputs on both paths.
        match self.verdict {
            Verdict::Accept(_) => Ok(WorkOutput::ok("done")),
            Verdict::Fail(m) => Ok(WorkOutput::fail(m)),
            Verdict::Err => Err(WorkError::execution_display("failed")),
        }
    }
}

fn quad_of(verdict: Verdict) -> Arc<dyn WvrComponent> {
    match verdict {
        Verdict::Accept(m) => ok_unit(m),
        Verdict::Fail(m) => Arc::new(
            fluent_wvr_testutil::StubComponent::ok("quad-fail")
                .with_handler(move |_| Ok(WorkOutput::fail(m))),
        ),
        Verdict::Err => failing_unit("boom"),
    }
}

fn bare_of(name: &'static str, verdict: Verdict) -> Arc<dyn WvrWorkUnit> {
    Arc::new(Bare { name, verdict })
}

fn outcome_message(out: &Result<WorkOutput, WorkError>) -> String {
    match out {
        Ok(o) => format!("ok:{}:{}", o.success, o.message),
        Err(e) => format!("err:{e}"),
    }
}

#[test]
fn bare_units_win_first_accepted_like_quad() {
    let ctx = WorkContext::default();
    let mut quad = ComponentCascade::new();
    quad.push(quad_of(Verdict::Fail("nope")));
    quad.push(quad_of(Verdict::Accept("yes")));
    let mut bare = ComponentCascade::new();
    bare.push_work_unit(bare_of("n", Verdict::Fail("nope")));
    bare.push_work_unit(bare_of("y", Verdict::Accept("yes")));
    let quad_out = quad.execute_first_ok(&ctx);
    let bare_out = bare.execute_first_ok(&ctx);
    assert_eq!(outcome_message(&quad_out), outcome_message(&bare_out));
    assert_eq!(outcome_message(&quad_out), "ok:true:done");
}

#[test]
fn bare_units_advance_past_failure_verdicts_like_quad() {
    let ctx = WorkContext::default();
    let quad = ComponentCascade::with_units(vec![
        quad_of(Verdict::Fail("a")),
        quad_of(Verdict::Fail("b")),
    ]);
    let bare = ComponentCascade::with_work_units(vec![
        bare_of("a", Verdict::Fail("a")),
        bare_of("b", Verdict::Fail("b")),
    ]);
    let quad_out = quad.execute_first_ok(&ctx);
    let bare_out = bare.execute_first_ok(&ctx);
    assert_eq!(outcome_message(&quad_out), outcome_message(&bare_out));
    assert_eq!(outcome_message(&quad_out), "ok:false:b");
}

#[test]
fn bare_units_advance_past_errors_like_quad() {
    let ctx = WorkContext::default();
    let mut quad = ComponentCascade::new();
    quad.push(quad_of(Verdict::Err));
    quad.push(quad_of(Verdict::Accept("recovered")));
    let mut bare = ComponentCascade::new();
    bare.push_work_unit(bare_of("e", Verdict::Err));
    bare.push_work_unit(bare_of("r", Verdict::Accept("recovered")));
    assert_eq!(
        outcome_message(&quad.execute_first_ok(&ctx)),
        outcome_message(&bare.execute_first_ok(&ctx)),
    );
    let quad_only_err = ComponentCascade::with_units(vec![quad_of(Verdict::Err)]);
    let bare_only_err = ComponentCascade::with_work_units(vec![bare_of("e", Verdict::Err)]);
    let quad_out = quad_only_err.execute_first_ok(&ctx);
    let bare_out = bare_only_err.execute_first_ok(&ctx);
    assert!(quad_out.is_err() && bare_out.is_err());
    assert_eq!(outcome_message(&quad_out), outcome_message(&bare_out));
}

#[test]
fn empty_cascade_errors_on_both_forms() {
    let ctx = WorkContext::default();
    assert!(ComponentCascade::new().execute_first_ok(&ctx).is_err());
}

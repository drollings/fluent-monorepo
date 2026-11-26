//! Contract tests for the crate description string. Included via
//! `#[path]` forwarder, per repo convention. Hermetic: pure string
//! assertions, no I/O, no model.

use super::*;

#[test]
fn description_is_a_stable_single_line() {
    assert!(!DESCRIPTION.is_empty(), "description must not be empty");
    assert!(
        !DESCRIPTION.contains('\n'),
        "description must fit on one line"
    );
    assert_eq!(
        DESCRIPTION,
        DESCRIPTION.trim(),
        "description carries no surrounding whitespace"
    );
    for needle in ["Monorepo-native", "code intelligence"] {
        assert!(
            DESCRIPTION.contains(needle),
            "description dropped {needle:?}: {DESCRIPTION:?}"
        );
    }
}

use super::*;
use crate::metadata::DecomposerConfigView;
use fluent_wvr::{WvrDescribable, WvrFieldAccess};

fn view() -> DecomposerConfigView {
    DecomposerConfigView {
        api_url: "http://127.0.0.1:9/v1".to_string(),
        model: "llama3".to_string(),
        max_subtasks: 5,
        max_depth: 2,
    }
}

#[test]
fn three_surfaces_share_one_schema() {
    let item = view();
    let widget = widget_spec("decomposer", &item);
    let flags = cli_flags("decomposer", &item);
    let repl = repl_completions(&item);
    let schema = item.describe();
    assert_eq!(widget.get("schema").expect("schema"), &schema);
    assert_eq!(
        widget.get("name").and_then(|name| name.as_str()),
        Some("decomposer")
    );
    for field in item.field_names() {
        assert!(flags.iter().any(|flag| flag == &format!("--{field}")));
        assert!(repl.contains(&field.to_string()));
    }
    let golden = schema.to_string();
    assert_eq!(widget.get("schema").expect("schema").to_string(), golden);
}

#[test]
fn invalid_input_fails_identically_everywhere() {
    let mut bad = view();
    bad.api_url = "bad".to_string();
    bad.model = String::new();
    let direct = bad.validate().expect_err("must reject").to_string();
    let mut bad_widget = bad.clone();
    let via_widget = set_via_surface(&mut bad_widget, "api_url", "bad").expect_err("must reject");
    assert_eq!(direct, via_widget);
    let mut bad2 = view();
    let via_cli = set_via_surface(&mut bad2, "model", "").expect_err("must reject");
    assert!(via_cli.contains("model"));
}

#[test]
fn valid_input_yields_same_plan_order() {
    use crate::dag_match::{plan_matching, PlaceCandidate, PlaceNeed};
    use crate::purpose::{MediaKind, PurposeGate};
    let gate = PurposeGate::exact();
    let needs = vec![PlaceNeed {
        slot: "build".to_string(),
        capability: "fmt".to_string(),
        kind: MediaKind::Text,
    }];
    let candidates = vec![PlaceCandidate {
        name: "fmt-b".to_string(),
        capability: "fmt".to_string(),
        kind: MediaKind::Text,
        essential: false,
        depends: vec![],
    }];
    let first = plan_matching(&needs, &candidates, &gate, &["build"]).expect("resolves");
    let second = plan_matching(&needs, &candidates, &gate, &["build"]).expect("resolves");
    assert_eq!(first.order, second.order);
    assert_eq!(first.target_names, second.target_names);
}

#[test]
fn cli_spec_carries_types_and_bounds_from_the_same_schema() {
    use super::cli_spec;
    let item = view();
    let specs = cli_spec(&item);
    assert_eq!(specs.len(), item.field_names().len());
    let by_name = |name: &str| {
        specs
            .iter()
            .find(|spec| spec.name == name)
            .expect("field spec")
    };
    // Bounds ride the schema: max_subtasks declares min/max 1/100.
    let subtasks = by_name("max_subtasks");
    assert_eq!(subtasks.minimum, Some(1.0));
    assert_eq!(subtasks.maximum, Some(100.0));
    assert!(!subtasks.type_name.is_empty());
    // Descriptions ride the same schema the widget renders.
    let api = by_name("api_url");
    assert!(!api.description.is_empty());
    assert_eq!(api.type_name, "string");
    // Spec order follows field_names so positional renderers stay aligned.
    let names: Vec<&str> = specs.iter().map(|spec| spec.name.as_str()).collect();
    assert_eq!(names, item.field_names());
}

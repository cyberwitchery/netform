use netform_dialects::iosxe::parse as parse_iosxe;
use netform_dialects::junos::parse as parse_junos;
use netform_diff::{DiffOptions, build_comparison_view};

#[test]
fn receives_key_hints_from_dialect_documents() {
    let doc = parse_iosxe("interface Ethernet1\n  description uplink\n");
    let view = build_comparison_view(&doc, &DiffOptions::default());
    let first = view.lines.first().expect("first comparison line");
    assert_eq!(first.key_hint.as_deref(), Some("interface:Ethernet1"));
}

#[test]
fn a_document_serialized_before_dialect_properties_fails_to_load() {
    let json = serde_json::to_value(parse_junos("system {\n    host-name r1;\n}\n")).unwrap();
    for field in ["quotes_delimit_values", "annotations"] {
        let mut old = json.clone();
        old["metadata"].as_object_mut().unwrap().remove(field);

        let err = serde_json::from_value::<netform_ir::Document>(old).unwrap_err();
        assert_eq!(err.to_string(), format!("missing field `{field}`"));
    }
}

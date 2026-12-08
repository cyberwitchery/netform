use netform_diff::{DiffOptions, NormalizationStep, diff_documents};
use netform_ir::parse_generic;

#[test]
fn ignores_comments_when_configured() {
    let a = parse_generic("! generated\ninterface Ethernet1\n");
    let b = parse_generic("! changed comment\ninterface Ethernet1\n");

    let diff = diff_documents(
        &a,
        &b,
        DiffOptions::new(vec![NormalizationStep::IgnoreComments]),
    )
    .unwrap();

    assert!(diff.edits.is_empty());
}

#[test]
fn records_applied_normalization_steps() {
    let a = parse_generic("line  a\n");
    let b = parse_generic("line a\n");
    let options = DiffOptions::new(vec![NormalizationStep::CollapseInternalWhitespace]);

    let diff = diff_documents(&a, &b, options).unwrap();
    assert_eq!(
        diff.normalization_steps,
        vec![NormalizationStep::CollapseInternalWhitespace]
    );
}

#[test]
fn collapse_internal_whitespace_ignores_single_tab_separator() {
    let a = parse_generic("interface\tGi0/1\n");
    let b = parse_generic("interface Gi0/1\n");
    let options = DiffOptions::new(vec![NormalizationStep::CollapseInternalWhitespace]);

    let diff = diff_documents(&a, &b, options).unwrap();
    assert!(!diff.has_changes);
    assert!(diff.edits.is_empty());
}

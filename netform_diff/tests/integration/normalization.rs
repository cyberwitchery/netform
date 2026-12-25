use netform_dialects::fortios::parse as parse_fortios;
use netform_diff::{DiffOptions, NormalizationStep, build_comparison_view, diff_documents};
use netform_ir::{Document, parse_generic};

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
    let steps = vec![
        NormalizationStep::TrimTrailingWhitespace,
        NormalizationStep::CollapseInternalWhitespace,
    ];

    let diff = diff_documents(&a, &b, DiffOptions::new(steps.clone())).unwrap();
    assert_eq!(diff.normalization_steps, steps);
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

fn collapse(doc: &Document) -> String {
    let options = DiffOptions::new(vec![NormalizationStep::CollapseInternalWhitespace]);
    let view = build_comparison_view(doc, &options);
    view.lines[0].normalized.clone()
}

#[test]
fn collapse_internal_whitespace_cases() {
    for (input, expected) in [
        // leading indentation is kept (0.3.0 fix)
        ("    hello   world", "    hello world"),
        ("\thello   world", "\thello world"),
        ("hello   world", "hello world"),
        ("    ", "    "),
        ("  description   uplink   port", "  description uplink port"),
        // a single tab separator becomes a space (0.10.1)
        ("interface\tGi0/1", "interface Gi0/1"),
        ("set\tx\ty", "set x y"),
        ("  set\tx y\tz", "  set x y z"),
        ("a\x0bb\x0cc", "a b c"),
        ("  description uplink", "  description uplink"),
    ] {
        assert_eq!(collapse(&parse_generic(input)), expected, "{input:?}");
    }
}

#[test]
fn collapse_internal_whitespace_keeps_every_quoted_value() {
    for (input, expected) in [
        (
            r#"    set member "a"  "b  c"   "d   e"  f"#,
            r#"    set member "a" "b  c" "d   e" f"#,
        ),
        (r#"set x "a  b""c  d"  y"#, r#"set x "a  b""c  d" y"#),
        (r#"set x ""  "a  b"  ""  z"#, r#"set x "" "a  b" "" z"#),
        ("set x \"a\"\t\tb", "set x \"a\" b"),
        (r#"set x "a  b" "c  d  "#, r#"set x "a  b" "c  d  "#),
    ] {
        assert_eq!(collapse(&parse_fortios(input)), expected, "{input:?}");
    }
}

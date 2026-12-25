use netform_dialects::fortios::parse as parse_fortios;
use netform_dialects::iosxe::parse as parse_iosxe;
use netform_dialects::junos::parse as parse_junos;
use netform_diff::{
    DiffError, DiffOptions, DiffStats, KeyKind, NormalizationStep, build_comparison_view,
    derive_content_key, derive_occurrence_key, diff_documents,
};
use netform_ir::{NodeId, TriviaKind, parse_generic};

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

#[test]
fn a_view_lists_each_line_its_steps_keep_with_its_path_and_trivia() {
    use NormalizationStep::{IgnoreBlankLines, IgnoreComments};
    use TriviaKind::{Blank, Comment, Content};
    type Line = (&'static str, &'static [usize], TriviaKind);
    let mixed = "hostname r1\n! note\n\ninterface Eth1\n  # note\n  mtu 9000\nend\n";
    let cases: [(_, Vec<NormalizationStep>, &[Line]); 7] = [
        (parse_generic(""), vec![], &[]),
        (
            parse_generic(mixed),
            vec![],
            &[
                ("hostname r1", &[0], Content),
                ("! note", &[1], Comment),
                ("", &[2], Blank),
                ("interface Eth1", &[3], Content),
                ("  # note", &[3, 0], Comment),
                ("  mtu 9000", &[3, 1], Content),
                ("end", &[4], Content),
            ],
        ),
        (
            parse_generic(mixed),
            vec![IgnoreComments, IgnoreBlankLines],
            &[
                ("hostname r1", &[0], Content),
                ("interface Eth1", &[3], Content),
                ("  mtu 9000", &[3, 1], Content),
                ("end", &[4], Content),
            ],
        ),
        (
            parse_generic("parent\n  ! one\n  # two\n"),
            vec![IgnoreComments],
            &[("parent", &[0], Content)],
        ),
        (
            parse_generic("a\n b\n  c\n   d\n"),
            vec![],
            &[
                ("a", &[0], Content),
                (" b", &[0, 0], Content),
                ("  c", &[0, 0, 0], Content),
                ("   d", &[0, 0, 0, 0], Content),
            ],
        ),
        (
            parse_fortios("config system global\n    set timezone 04\nend\n"),
            vec![],
            &[
                ("config system global", &[0], Content),
                ("    set timezone 04", &[0, 0], Content),
                ("end", &[0, 1], Content),
            ],
        ),
        (
            parse_junos("foo {\n}\n"),
            vec![],
            &[("foo {", &[0], Content), ("}", &[0, 0], Content)],
        ),
    ];
    for (doc, steps, expected) in cases {
        let view = build_comparison_view(&doc, &DiffOptions::new(steps.clone()));
        let lines = view
            .lines
            .iter()
            .map(|line| {
                (
                    line.normalized.as_str(),
                    line.path.0.as_slice(),
                    line.trivia,
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(lines, expected, "{:?} with {steps:?}", doc.render());
    }
}

#[test]
fn a_node_id_the_document_lacks_is_left_out_of_the_view() {
    let mut doc = parse_generic("parent\n");
    doc.roots.push(NodeId(999));
    let view = build_comparison_view(&doc, &DiffOptions::default());
    assert_eq!(view.lines.len(), 1, "{:?}", view.lines);
}

#[test]
fn stats_count_each_edit_kind_and_its_lines() {
    let a = parse_generic("old\nkept 1\ngone\n child\nkept 2\nkept 3\n");
    let b = parse_generic("new\nnewer\nkept 1\nkept 2\nadded\nkept 3\nlast\n child\n");
    let diff = diff_documents(&a, &b, DiffOptions::default()).unwrap();
    assert_eq!(
        diff.stats,
        DiffStats {
            inserts: 2,
            deletes: 1,
            replaces: 1,
            inserted_lines: 3,
            deleted_lines: 2,
            replaced_old_lines: 1,
            replaced_new_lines: 2,
        }
    );
}

#[test]
fn quoted_values_and_annotations_come_from_the_dialect() {
    struct Marked;
    impl netform_ir::Dialect for Marked {
        fn classify_trivia(&self, raw: &str) -> TriviaKind {
            netform_ir::GenericDialect.classify_trivia(raw)
        }
        fn parse_parts(&self, raw: &str) -> Option<netform_ir::ParsedLineParts> {
            netform_ir::GenericDialect.parse_parts(raw)
        }
        fn quotes_delimit_values(&self) -> bool {
            true
        }
        fn annotations(&self) -> &[&str] {
            &["disabled", "disabled:"]
        }
    }

    let doc = netform_ir::parse_with_dialect(
        "motd \"two  spaces\"\nhostname r1\ndisabled: hostname r1\n",
        &Marked,
    );
    let options = DiffOptions::new(vec![NormalizationStep::CollapseInternalWhitespace]);
    let view = build_comparison_view(&doc, &options);

    assert_eq!(view.lines[0].normalized, "motd \"two  spaces\"");
    assert_eq!(view.lines[1].content_key, view.lines[2].content_key);
}

#[test]
fn derived_keys_are_stable() {
    // keys reach diff.json and plan.json, so the hashed bytes must not change.
    let content: &[(u64, KeyKind, TriviaKind, &str, u64)] = &[
        (
            0,
            KeyKind::Line,
            TriviaKind::Content,
            "permit any",
            18420076534913794359,
        ),
        (
            u64::MAX,
            KeyKind::BlockFooter,
            TriviaKind::Comment,
            "!",
            9519631589348862540,
        ),
        (
            999,
            KeyKind::Line,
            TriviaKind::Content,
            "a line with spaces and special chars: <>!@#$%",
            15485602688197948486,
        ),
    ];
    for &(parent, kind, trivia, text, expected) in content {
        assert_eq!(
            derive_content_key(parent, kind, trivia, text),
            expected,
            "parent={parent}, kind={kind:?}, trivia={trivia:?}, text={text:?}"
        );
    }

    let occurrence: &[(u64, u64, u64)] = &[
        (0, 1, 4451606278898456854),
        (12345, 2, 14900276132558513184),
        (u64::MAX, u64::MAX, 9254440888460041157),
        (42, 0, 698606325178909277),
        (999_999_999, 100, 4815748428849385786),
    ];
    for &(content_key, ordinal, expected) in occurrence {
        assert_eq!(
            derive_occurrence_key(content_key, ordinal),
            expected,
            "content_key={content_key}, ordinal={ordinal}"
        );
    }
}

#[test]
fn a_diff_error_names_its_side_and_counts() {
    let not_converged = DiffError::SesNotConverged {
        a_len: 42,
        b_len: 99,
    };
    assert_eq!(
        not_converged.to_string(),
        "Myers SES algorithm did not converge within expected steps (a_len=42, b_len=99)"
    );
    let inconsistent = DiffError::EditScriptInconsistency {
        op: "Equal",
        side: "left",
        a_count: 5,
        b_count: 3,
    };
    assert_eq!(
        inconsistent.to_string(),
        "diff engine inconsistency: left iterator exhausted on Equal op (a_count=5, b_count=3)"
    );
}

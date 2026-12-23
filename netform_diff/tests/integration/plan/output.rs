use netform_dialects::iosxe::parse as parse_iosxe;
use netform_diff::{
    Diff, DiffLine, Edit, EditAnchor, FindingLevel, OrderPolicy, PlanAction, PlanLineEditKind,
    build_plan, diff_documents, finding_code,
};
use netform_ir::{Path, Span};

use crate::support::with_policy;

fn span(line: usize) -> Span {
    Span {
        line,
        start_byte: 0,
        end_byte: 10,
    }
}

fn anchor(path: Vec<usize>, line: usize) -> EditAnchor {
    EditAnchor {
        path: Path(path),
        span: span(line),
    }
}

fn diff_line(text: &str, path: Vec<usize>, line: usize) -> DiffLine {
    DiffLine {
        content_key: 0,
        occurrence_key: 0,
        text: text.to_string(),
        path: Path(path),
        span: span(line),
    }
}

fn diff_with_edits(edits: Vec<Edit>) -> Diff {
    Diff {
        edits,
        ..Default::default()
    }
}

fn lines(specs: &[(&str, &[usize], usize)]) -> Vec<DiffLine> {
    specs
        .iter()
        .map(|(text, path, line)| diff_line(text, path.to_vec(), *line))
        .collect()
}

fn line_edits(action: &PlanAction) -> (&Path, Vec<(PlanLineEditKind, &str)>) {
    match action {
        PlanAction::ApplyLineEditsUnderContext {
            context_path,
            line_edits,
        } => (
            context_path,
            line_edits
                .iter()
                .map(|edit| (edit.kind.clone(), edit.text.as_str()))
                .collect(),
        ),
        other => panic!("expected ApplyLineEditsUnderContext, got {other:?}"),
    }
}

fn planned_line_edits(diff: &Diff) -> Vec<String> {
    build_plan(diff)
        .actions
        .iter()
        .flat_map(|action| match action {
            PlanAction::ApplyLineEditsUnderContext {
                context_path,
                line_edits,
            } => line_edits
                .iter()
                .map(|edit| format!("{:?} {:?} {}", context_path.0, edit.kind, edit.text))
                .collect::<Vec<_>>(),
            other => panic!("expected line edits, got {other:?}"),
        })
        .collect()
}

#[test]
fn a_single_line_edit_is_planned_under_its_left_context() {
    let cases = [
        (
            "replace",
            Edit::Replace {
                old_at_key: None,
                new_at_key: None,
                left_anchor: Some(anchor(vec![0, 1], 2)),
                right_anchor: None,
                old_lines: vec![diff_line("old", vec![0, 1], 2)],
                new_lines: vec![diff_line("new", vec![0, 1], 2)],
            },
            Path(vec![0]),
            (PlanLineEditKind::Replace, "new"),
        ),
        (
            // the context ([0, 4]) differs from the right parent
            // ([0, 1]), so placing inserts by their right-hand path fails.
            "insert",
            Edit::Insert {
                at_key: None,
                left_anchor: None,
                right_anchor: Some(anchor(vec![0, 1, 2], 5)),
                context_path: Some(Path(vec![0, 4])),
                lines: vec![diff_line("inserted line", vec![0, 1, 2], 5)],
            },
            Path(vec![0, 4]),
            (PlanLineEditKind::Insert, "inserted line"),
        ),
        (
            "delete",
            Edit::Delete {
                at_key: None,
                left_anchor: Some(anchor(vec![0, 3], 10)),
                right_anchor: None,
                lines: vec![diff_line("deleted line", vec![0, 3], 10)],
            },
            Path(vec![0]),
            (PlanLineEditKind::Delete, "deleted line"),
        ),
    ];
    for (name, edit, context, expected) in cases {
        let plan = build_plan(&diff_with_edits(vec![edit]));

        assert_eq!(plan.version, "v1", "{name}");
        assert!(plan.findings.is_empty(), "{name}");
        assert_eq!(plan.actions.len(), 1, "{name}");
        assert_eq!(
            line_edits(&plan.actions[0]),
            (&context, vec![expected]),
            "{name}"
        );
    }
}

#[test]
fn a_multi_line_replace_becomes_a_replace_block_at_its_left_anchor() {
    let cases = [
        (
            "two lines for two",
            vec![0, 1],
            2,
            lines(&[("old1", &[0, 1], 2), ("old2", &[0, 1], 3)]),
            lines(&[("new1", &[0, 1], 2), ("new2", &[0, 1], 3)]),
            vec!["new1", "new2"],
        ),
        (
            "one line for two",
            vec![0, 1],
            2,
            lines(&[("old", &[0, 1], 2)]),
            lines(&[("new1", &[0, 1], 2), ("new2", &[0, 1], 3)]),
            vec!["new1", "new2"],
        ),
        (
            // the target is the anchor itself, not its parent
            "two lines for one",
            vec![0, 1, 2],
            5,
            lines(&[("a", &[0, 1, 2], 5), ("b", &[0, 1, 2], 6)]),
            lines(&[("c", &[0, 1, 2], 5)]),
            vec!["c"],
        ),
        (
            "a header and its child",
            vec![1],
            4,
            lines(&[
                ("router bgp 65000", &[1], 4),
                ("  neighbor 10.0.0.1 remote-as 65001", &[1, 0], 5),
            ]),
            lines(&[
                ("router bgp 65100", &[1], 4),
                ("  neighbor 10.0.0.2 remote-as 65002", &[1, 0], 5),
            ]),
            vec!["router bgp 65100", "  neighbor 10.0.0.2 remote-as 65002"],
        ),
        (
            "one line for itself and a new sibling",
            vec![0, 1],
            2,
            lines(&[("  description old", &[0, 1], 2)]),
            lines(&[
                ("  description new-a", &[0, 1], 2),
                ("  description new-b", &[0, 2], 3),
            ]),
            vec!["  description new-a", "  description new-b"],
        ),
    ];
    for (name, path, line, old_lines, new_lines, intended) in cases {
        let diff = diff_with_edits(vec![Edit::Replace {
            old_at_key: None,
            new_at_key: None,
            left_anchor: Some(anchor(path.clone(), line)),
            right_anchor: None,
            old_lines,
            new_lines,
        }]);

        let plan = build_plan(&diff);

        assert!(plan.findings.is_empty(), "{name}");
        assert_eq!(
            plan.actions,
            vec![PlanAction::ReplaceBlock {
                target_path: Path(path),
                target_span: span(line),
                intended_lines: intended.iter().map(|text| text.to_string()).collect(),
            }],
            "{name}"
        );
    }
}

#[test]
fn an_edit_without_its_anchor_produces_a_missing_anchor_finding() {
    let cases = [
        (
            "replace",
            vec![Edit::Replace {
                old_at_key: None,
                new_at_key: None,
                left_anchor: None,
                right_anchor: None,
                old_lines: vec![diff_line("old", vec![0], 1)],
                new_lines: vec![diff_line("new", vec![0], 1)],
            }],
            0,
            vec![("replace", "left")],
        ),
        (
            "insert",
            vec![Edit::Insert {
                at_key: None,
                left_anchor: None,
                right_anchor: None,
                context_path: None,
                lines: vec![diff_line("new", vec![0], 1)],
            }],
            0,
            vec![("insert", "right")],
        ),
        (
            "delete",
            vec![Edit::Delete {
                at_key: None,
                left_anchor: None,
                right_anchor: None,
                lines: vec![diff_line("gone", vec![0], 1)],
            }],
            0,
            vec![("delete", "left")],
        ),
        (
            // a nested insert whose context has no left-side counterpart
            "nested insert",
            vec![Edit::Insert {
                at_key: None,
                left_anchor: None,
                right_anchor: Some(anchor(vec![0, 1, 2], 5)),
                context_path: None,
                lines: vec![diff_line("orphan", vec![0, 1, 2], 5)],
            }],
            0,
            vec![("insert", "left")],
        ),
        (
            "all three",
            vec![
                Edit::Replace {
                    old_at_key: None,
                    new_at_key: None,
                    left_anchor: None,
                    right_anchor: None,
                    old_lines: vec![],
                    new_lines: vec![],
                },
                Edit::Insert {
                    at_key: None,
                    left_anchor: None,
                    right_anchor: None,
                    context_path: None,
                    lines: vec![],
                },
                Edit::Delete {
                    at_key: None,
                    left_anchor: None,
                    right_anchor: None,
                    lines: vec![],
                },
            ],
            0,
            vec![("replace", "left"), ("insert", "right"), ("delete", "left")],
        ),
        (
            // an anchorless edit does not drop the planned ones
            "beside an anchored edit",
            vec![
                Edit::Replace {
                    old_at_key: None,
                    new_at_key: None,
                    left_anchor: Some(anchor(vec![0, 1], 2)),
                    right_anchor: None,
                    old_lines: vec![diff_line("old", vec![0, 1], 2)],
                    new_lines: vec![diff_line("new", vec![0, 1], 2)],
                },
                Edit::Insert {
                    at_key: None,
                    left_anchor: None,
                    right_anchor: None,
                    context_path: None,
                    lines: vec![diff_line("orphan", vec![0], 5)],
                },
            ],
            1,
            vec![("insert", "right")],
        ),
    ];
    for (name, edits, actions, expected) in cases {
        let plan = build_plan(&diff_with_edits(edits));

        assert_eq!(plan.actions.len(), actions, "{name}");
        assert_eq!(plan.findings.len(), expected.len(), "{name}");
        for (finding, (kind, side)) in plan.findings.iter().zip(expected) {
            assert_eq!(finding.code, finding_code::MISSING_ANCHOR, "{name}");
            assert_eq!(finding.level, Some(FindingLevel::Warning), "{name}");
            assert!(
                finding.message.contains(&format!("{kind} edit"))
                    && finding.message.contains(&format!("{side} anchor")),
                "{name}: {}",
                finding.message
            );
        }
    }
}

#[test]
fn empty_diff_produces_empty_plan() {
    let diff = diff_with_edits(vec![]);

    let plan = build_plan(&diff);

    assert_eq!(plan.version, "v1");
    assert!(plan.actions.is_empty());
    assert!(plan.findings.is_empty());
}

#[test]
fn lines_inside_a_new_block_follow_its_header() {
    let diff = diff_with_edits(vec![
        Edit::Insert {
            at_key: None,
            left_anchor: None,
            right_anchor: Some(anchor(vec![0, 1, 0], 3)),
            context_path: None,
            lines: vec![diff_line("  network 10.0.0.0/8", vec![0, 1, 0], 3)],
        },
        Edit::Insert {
            at_key: None,
            left_anchor: None,
            right_anchor: Some(anchor(vec![0, 1], 2)),
            context_path: Some(Path(vec![0])),
            lines: vec![diff_line(" address-family ipv4", vec![0, 1], 2)],
        },
        Edit::Insert {
            at_key: None,
            left_anchor: None,
            right_anchor: Some(anchor(vec![0, 2], 4)),
            context_path: Some(Path(vec![0])),
            lines: vec![diff_line(" neighbor 1.1.1.1", vec![0, 2], 4)],
        },
    ]);

    let plan = build_plan(&diff);

    assert!(plan.findings.is_empty());
    assert_eq!(plan.actions.len(), 1);
    assert_eq!(
        line_edits(&plan.actions[0]),
        (
            &Path(vec![0]),
            vec![
                (PlanLineEditKind::Insert, " address-family ipv4"),
                (PlanLineEditKind::Insert, "  network 10.0.0.0/8"),
                (PlanLineEditKind::Insert, " neighbor 1.1.1.1"),
            ]
        )
    );
}

#[test]
fn lines_inside_a_deleted_block_follow_its_header() {
    let diff = diff_with_edits(vec![
        Edit::Delete {
            at_key: None,
            left_anchor: Some(anchor(vec![1, 0], 3)),
            right_anchor: None,
            lines: vec![diff_line(" mtu 9000", vec![1, 0], 3)],
        },
        Edit::Delete {
            at_key: None,
            left_anchor: Some(anchor(vec![0], 1)),
            right_anchor: None,
            lines: vec![diff_line("hostname x", vec![0], 1)],
        },
        Edit::Delete {
            at_key: None,
            left_anchor: Some(anchor(vec![1], 2)),
            right_anchor: None,
            lines: vec![diff_line("interface Ethernet1", vec![1], 2)],
        },
    ]);

    let plan = build_plan(&diff);

    assert_eq!(plan.actions.len(), 1);
    assert_eq!(
        line_edits(&plan.actions[0]),
        (
            &Path(vec![]),
            vec![
                (PlanLineEditKind::Delete, "hostname x"),
                (PlanLineEditKind::Delete, "interface Ethernet1"),
                (PlanLineEditKind::Delete, " mtu 9000"),
            ]
        )
    );
}

#[test]
fn moved_children_are_planned_under_the_interfaces_they_left_and_joined() {
    let left = "hostname r1\ninterface Ethernet1\n description srv1\n switchport access vlan 10\ninterface Ethernet2\n";
    let right = "hostname r1\ninterface Ethernet1\ninterface Ethernet2\n description srv1\n switchport access vlan 10\n";
    let diff = diff_documents(
        &parse_iosxe(left),
        &parse_iosxe(right),
        with_policy(OrderPolicy::Unordered, Vec::new()),
    )
    .unwrap();

    assert_eq!(
        planned_line_edits(&diff),
        [
            "[1] Delete  description srv1",
            "[1] Delete  switchport access vlan 10",
            "[2] Insert  description srv1",
            "[2] Insert  switchport access vlan 10",
        ]
    );
}

#[test]
fn a_renamed_interface_is_planned_whole_under_unordered() {
    let diff = diff_documents(
        &parse_iosxe("hostname r1\ninterface Ethernet1\n shutdown\n"),
        &parse_iosxe("hostname r1\ninterface Ethernet10\n shutdown\n"),
        with_policy(OrderPolicy::Unordered, Vec::new()),
    )
    .unwrap();

    assert_eq!(
        planned_line_edits(&diff),
        [
            "[] Delete interface Ethernet1",
            "[] Delete  shutdown",
            "[] Insert interface Ethernet10",
            "[] Insert  shutdown",
        ]
    );
}

#[test]
fn preserves_first_seen_action_order_when_grouping_line_actions() {
    let line_anchor = EditAnchor {
        path: Path(vec![0, 1]),
        span: Span {
            line: 2,
            start_byte: 10,
            end_byte: 28,
        },
    };
    let block_anchor = EditAnchor {
        path: Path(vec![1]),
        span: Span {
            line: 10,
            start_byte: 100,
            end_byte: 120,
        },
    };

    let diff = Diff {
        edits: vec![
            Edit::Replace {
                old_at_key: Some(1),
                new_at_key: Some(2),
                left_anchor: Some(line_anchor.clone()),
                right_anchor: Some(line_anchor.clone()),
                old_lines: vec![DiffLine {
                    content_key: 1,
                    occurrence_key: 1,
                    text: "  description old".to_string(),
                    path: Path(vec![0, 1]),
                    span: line_anchor.span.clone(),
                }],
                new_lines: vec![DiffLine {
                    content_key: 2,
                    occurrence_key: 2,
                    text: "  description new".to_string(),
                    path: Path(vec![0, 1]),
                    span: line_anchor.span.clone(),
                }],
            },
            Edit::Replace {
                old_at_key: Some(3),
                new_at_key: Some(4),
                left_anchor: Some(block_anchor.clone()),
                right_anchor: Some(block_anchor),
                old_lines: vec![
                    DiffLine {
                        content_key: 3,
                        occurrence_key: 3,
                        text: "router bgp 65000".to_string(),
                        path: Path(vec![1]),
                        span: Span {
                            line: 10,
                            start_byte: 100,
                            end_byte: 114,
                        },
                    },
                    DiffLine {
                        content_key: 31,
                        occurrence_key: 31,
                        text: "  neighbor 192.0.2.1 remote-as 65100".to_string(),
                        path: Path(vec![1, 0]),
                        span: Span {
                            line: 11,
                            start_byte: 115,
                            end_byte: 149,
                        },
                    },
                ],
                new_lines: vec![
                    DiffLine {
                        content_key: 4,
                        occurrence_key: 4,
                        text: "router bgp 65000".to_string(),
                        path: Path(vec![1]),
                        span: Span {
                            line: 10,
                            start_byte: 100,
                            end_byte: 114,
                        },
                    },
                    DiffLine {
                        content_key: 41,
                        occurrence_key: 41,
                        text: "  neighbor 192.0.2.2 remote-as 65101".to_string(),
                        path: Path(vec![1, 0]),
                        span: Span {
                            line: 11,
                            start_byte: 115,
                            end_byte: 149,
                        },
                    },
                ],
            },
        ],
        ..Diff::default()
    };

    let plan = build_plan(&diff);
    assert_eq!(plan.actions.len(), 2);
    assert!(matches!(
        plan.actions[0],
        PlanAction::ApplyLineEditsUnderContext { .. }
    ));
    assert!(matches!(plan.actions[1], PlanAction::ReplaceBlock { .. }));
}

#[test]
fn build_plan_replace_of_sibling_lines_deletes_them_and_inserts_under_their_context() {
    let anchor = EditAnchor {
        path: Path(vec![0, 1]),
        span: Span {
            line: 2,
            start_byte: 10,
            end_byte: 27,
        },
    };
    let diff = Diff {
        edits: vec![Edit::Replace {
            old_at_key: Some(1),
            new_at_key: Some(2),
            left_anchor: Some(anchor),
            right_anchor: None,
            old_lines: vec![
                DiffLine {
                    content_key: 1,
                    occurrence_key: 1,
                    text: "  description old-a".to_string(),
                    path: Path(vec![0, 1]),
                    span: Span {
                        line: 2,
                        start_byte: 10,
                        end_byte: 29,
                    },
                },
                DiffLine {
                    content_key: 11,
                    occurrence_key: 11,
                    text: "  description old-b".to_string(),
                    path: Path(vec![0, 2]),
                    span: Span {
                        line: 3,
                        start_byte: 30,
                        end_byte: 49,
                    },
                },
            ],
            new_lines: vec![DiffLine {
                content_key: 2,
                occurrence_key: 2,
                text: "  description merged".to_string(),
                path: Path(vec![0, 1]),
                span: Span {
                    line: 2,
                    start_byte: 10,
                    end_byte: 30,
                },
            }],
        }],
        ..Diff::default()
    };

    let plan = build_plan(&diff);
    assert!(plan.findings.is_empty());
    assert_eq!(plan.actions.len(), 1);
    match &plan.actions[0] {
        PlanAction::ApplyLineEditsUnderContext {
            context_path,
            line_edits,
        } => {
            assert_eq!(context_path.0, vec![0]);
            let edits = line_edits
                .iter()
                .map(|edit| (edit.kind.clone(), edit.text.as_str()))
                .collect::<Vec<_>>();
            assert_eq!(
                edits,
                [
                    (PlanLineEditKind::Delete, "  description old-a"),
                    (PlanLineEditKind::Delete, "  description old-b"),
                    (PlanLineEditKind::Insert, "  description merged"),
                ]
            );
        }
        other => panic!("expected line edits under [0], got {other:?}"),
    }
}

#[test]
fn build_plan_mixed_edit_types_group_under_same_context() {
    let mk_anchor = |idx: usize| EditAnchor {
        path: Path(vec![0, idx]),
        span: Span {
            line: idx + 1,
            start_byte: idx * 20,
            end_byte: idx * 20 + 15,
        },
    };
    let mk_line = |key: u64, idx: usize, text: &str| DiffLine {
        content_key: key,
        occurrence_key: key,
        text: text.to_string(),
        path: Path(vec![0, idx]),
        span: Span {
            line: idx + 1,
            start_byte: idx * 20,
            end_byte: idx * 20 + text.len(),
        },
    };

    let diff = Diff {
        edits: vec![
            Edit::Delete {
                at_key: Some(1),
                left_anchor: Some(mk_anchor(1)),
                right_anchor: None,
                lines: vec![mk_line(1, 1, "  no shutdown")],
            },
            Edit::Insert {
                at_key: Some(2),
                left_anchor: None,
                right_anchor: Some(mk_anchor(2)),
                context_path: Some(Path(vec![0])),
                lines: vec![mk_line(2, 2, "  shutdown")],
            },
            Edit::Replace {
                old_at_key: Some(3),
                new_at_key: Some(4),
                left_anchor: Some(mk_anchor(3)),
                right_anchor: None,
                old_lines: vec![mk_line(3, 3, "  mtu 9000")],
                new_lines: vec![mk_line(4, 3, "  mtu 9216")],
            },
        ],
        ..Diff::default()
    };

    let plan = build_plan(&diff);
    assert_eq!(plan.actions.len(), 1);
    match &plan.actions[0] {
        PlanAction::ApplyLineEditsUnderContext {
            context_path,
            line_edits,
        } => {
            assert_eq!(context_path.0, vec![0]);
            let edits = line_edits
                .iter()
                .map(|edit| (edit.kind.clone(), edit.text.as_str()))
                .collect::<Vec<_>>();
            assert_eq!(
                edits,
                [
                    (PlanLineEditKind::Delete, "  no shutdown"),
                    (PlanLineEditKind::Replace, "  mtu 9216"),
                    (PlanLineEditKind::Insert, "  shutdown"),
                ]
            );
        }
        _ => panic!("expected single grouped line-edit action"),
    }
}

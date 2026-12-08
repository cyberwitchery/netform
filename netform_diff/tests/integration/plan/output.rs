use netform_diff::{
    Diff, DiffLine, DiffOptions, Edit, EditAnchor, PlanAction, PlanLineEditKind, build_plan,
    diff_documents,
};
use netform_ir::{Path, Span, parse_generic};

#[test]
fn generates_line_edit_plan_for_single_line_replace() {
    let a = parse_generic("interface Ethernet1\n  description old\n");
    let b = parse_generic("interface Ethernet1\n  description new\n");

    let diff = diff_documents(&a, &b, DiffOptions::default()).unwrap();
    let plan = build_plan(&diff);

    assert_eq!(plan.version, "v1");
    assert_eq!(plan.findings.len(), 0);
    assert_eq!(plan.actions.len(), 1);

    match &plan.actions[0] {
        PlanAction::ApplyLineEditsUnderContext {
            context_path,
            line_edits,
        } => {
            assert_eq!(context_path.0, vec![0]);
            assert_eq!(line_edits.len(), 1);
            assert_eq!(line_edits[0].kind, PlanLineEditKind::Replace);
            assert_eq!(line_edits[0].text, "  description new");
        }
        _ => panic!("expected line-edit action"),
    }
}

#[test]
fn generates_replace_block_plan_for_multi_line_replace() {
    let a = parse_generic("interface Ethernet1\n  description old\n  mtu 9000\n");
    let b = parse_generic("router bgp 65000\n  neighbor 10.0.0.1 remote-as 65001\n");

    let diff = diff_documents(&a, &b, DiffOptions::default()).unwrap();
    let plan = build_plan(&diff);

    assert_eq!(
        plan.actions,
        vec![PlanAction::ReplaceBlock {
            target_path: Path(vec![0]),
            target_span: Span {
                line: 1,
                start_byte: 0,
                end_byte: 19,
            },
            intended_lines: vec![
                "router bgp 65000".to_string(),
                "  neighbor 10.0.0.1 remote-as 65001".to_string(),
            ],
        }]
    );
    assert!(plan.findings.is_empty());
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

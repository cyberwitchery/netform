use netform_dialects::fortios::parse as parse_fortios;
use netform_dialects::iosxe::parse as parse_iosxe;
use netform_dialects::iosxr::parse as parse_iosxr;
use netform_dialects::junos::parse as parse_junos;
use netform_ir::{Path, Span, parse_generic};

use super::{
    Diff, DiffLine, DiffOptions, Edit, EditAnchor, FindingLevel, NormalizationStep, OrderPolicy,
    OrderPolicyConfig, OrderPolicyOverride, PlanAction, PlanLineEditKind, build_comparison_view,
    build_plan, diff_documents, format_markdown_report, format_unified_diff,
};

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

#[test]
fn block_aware_diff_only_reports_changed_children() {
    let a = parse_generic("interface Ethernet1\n  description old\n  mtu 9000\n");
    let b = parse_generic("interface Ethernet1\n  description new\n  mtu 9000\n");

    let diff = diff_documents(&a, &b, DiffOptions::default()).unwrap();
    assert_eq!(diff.edits.len(), 1);

    match &diff.edits[0] {
        Edit::Replace {
            old_lines,
            new_lines,
            ..
        } => {
            assert_eq!(old_lines.len(), 1);
            assert_eq!(new_lines.len(), 1);
            assert_eq!(old_lines[0].text, "  description old");
            assert_eq!(new_lines[0].text, "  description new");
        }
        _ => panic!("expected a replace edit"),
    }
}

#[test]
fn identical_duplicate_lines_raise_no_finding() {
    let a = parse_generic("line\nline\nline\n");
    let b = parse_generic("line\nline\nline\n");

    let diff = diff_documents(&a, &b, DiffOptions::default()).unwrap();
    assert!(!diff.has_changes);
    assert!(diff.findings.is_empty(), "{:?}", diff.findings);
}

#[test]
fn a_replacement_sharing_no_line_raises_no_fallback_finding() {
    let a = parse_generic("interface Ethernet1\n  description one\n");
    let b = parse_generic("router bgp 65000\n  neighbor 10.0.0.1 remote-as 65001\n");

    let diff = diff_documents(&a, &b, DiffOptions::default()).unwrap();
    let unreliable = diff
        .findings
        .iter()
        .filter(|f| f.code == crate::finding_code::DIFF_UNRELIABLE_REGION)
        .map(|f| f.path.clone())
        .collect::<Vec<_>>();
    assert_eq!(unreliable, []);
}

fn nested(depth: usize, leaves: &[&str]) -> String {
    let headers = (0..depth).map(|level| format!("{}level{level}\n", " ".repeat(level)));
    let leaves = leaves
        .iter()
        .map(|leaf| format!("{}{leaf}\n", " ".repeat(depth)));
    headers.chain(leaves).collect()
}

#[test]
fn lines_past_the_nesting_limit_are_flagged_and_count_as_changes_when_they_differ() {
    let cut = || vec![Path(vec![0; 127])];
    let changed: (&[&str], &[&str]) = (&["leaf old"], &["leaf new"]);
    let same: (&[&str], &[&str]) = (&["leaf old"], &["leaf old"]);
    let reordered: (&[&str], &[&str]) = (&["leaf one", "leaf two"], &["leaf two", "leaf one"]);
    let renamed: (&[&str], &[&str]) = (&["sub old", " leaf"], &["sub new", " leaf"]);
    let comment_to_line: (&[&str], &[&str]) = (&["sub", " ! note"], &["sub", " leaf"]);
    let comment_only_block: (&[&str], &[&str]) = (&["sub"], &["sub", " ! note"]);
    let swap_reversed: (&[&str], &[&str]) = (
        &["alpha", " a1", " a2", "beta", " b1"],
        &["beta", " b1", "alpha", " a2", " a1"],
    );
    let swapped: (&[&str], &[&str]) = (
        &["alpha", " a2", " a1", "beta", " b1"],
        &["beta", " b1", "alpha", " a2", " a1"],
    );
    let ordered = || with_policy(OrderPolicy::Ordered, Vec::new());
    let unordered = || with_policy(OrderPolicy::Unordered, Vec::new());
    let keyed_stable = || with_policy(OrderPolicy::KeyedStable, Vec::new());
    let left_alpha_ordered = |depth: usize| {
        let alpha = OrderPolicyOverride {
            context_prefix: vec![0; depth + 1],
            policy: OrderPolicy::Ordered,
        };
        with_policy(OrderPolicy::Unordered, vec![alpha])
    };
    let ignore_comments = || DiffOptions::new(vec![NormalizationStep::IgnoreComments]);
    let cut_126 = || vec![Path(vec![0; 127]), Path([vec![0; 126], vec![1]].concat())];
    let second_126 = || Path([vec![0; 126], vec![1]].concat());
    let emptied_same: (&[&str], &[&str]) =
        (&["dup", " ! c", "dup", " x"], &["dup", " ! c", "dup", " x"]);
    let leaf_moved: (&[&str], &[&str]) = (&["dup", "dup", " x"], &["dup", " x", "dup"]);
    let emptied_swapped: (&[&str], &[&str]) =
        (&["dup", " ! c", "dup", " x"], &["dup", " x", "dup", " ! c"]);
    let across_parents: (&[&str], &[&str]) = (
        &["P", " dup", "  x", "Q", " dup", "  y"],
        &["P", " dup", "  y", "Q", " dup", "  x"],
    );
    let dups: (&[&str], &[&str]) = (&["dup", " x", "dup", " y"], &["dup", " y", "dup", " x"]);
    let parent_ordered = || {
        let parent = OrderPolicyOverride {
            context_prefix: vec![0; 126],
            policy: OrderPolicy::Ordered,
        };
        with_policy(OrderPolicy::Unordered, vec![parent])
    };
    // one row per child order: which one needs the policy hashed depends on hash order.
    let mixed: [(&[&str], &[&str]); 4] = [
        (
            &["dup", " x 1", " x 2", "dup", " y 1", " y 2"],
            &["dup", " y 2", " y 1", "dup", " x 2", " x 1"],
        ),
        (
            &["dup", " x 1", " x 2", "dup", " y 2", " y 1"],
            &["dup", " y 1", " y 2", "dup", " x 2", " x 1"],
        ),
        (
            &["dup", " x 2", " x 1", "dup", " y 1", " y 2"],
            &["dup", " y 2", " y 1", "dup", " x 1", " x 2"],
        ),
        (
            &["dup", " x 2", " x 1", "dup", " y 2", " y 1"],
            &["dup", " y 1", " y 2", "dup", " x 1", " x 2"],
        ),
    ];
    let bodies_swapped: (&[&str], &[&str]) = (
        &["dup", " a", " b", "dup", " c"],
        &["dup", " c", "dup", " a", " b"],
    );
    let first_reversed: (&[&str], &[&str]) = (
        &["dup", " a", " b", "dup", " a", " b"],
        &["dup", " b", " a", "dup", " a", " b"],
    );
    let marked: &[&str] = &["P", " m1", " dup", "  x", "P", " m2", " dup", "  y"];
    let moved_with_marker: (&[&str], &[&str]) = (
        marked,
        &["P", " m2", " dup", "  y", "P", " m1", " dup", "  x"],
    );
    let moved_against_marker: (&[&str], &[&str]) = (
        marked,
        &["P", " m1", " dup", "  y", "P", " m2", " dup", "  x"],
    );
    let leaf_split: (&[&str], &[&str]) = (
        &["P", " dup", "P", " dup", "  x", " dup", "P", " dup"],
        &["P", " dup", "  x", "P", " dup", " dup", "P", " dup"],
    );
    let marked_cuts = || {
        let parent = |index| Path([vec![0; 125], vec![index, 1]].concat());
        vec![parent(0), parent(1)]
    };
    let dups_swapped: (&[&str], &[&str]) = (
        &["dup", " a", "  x 1", "  x 2", "dup", " y 1"],
        &["dup", " y 1", "dup", " a", "  x 1", "  x 2"],
    );
    let swapped_grandparents: (&[&str], &[&str]) = (
        &["G", " P", "  dup", "   a", "G", " P", "  dup", "   b"],
        &["G", " P", "  dup", "   b", "G", " P", "  dup", "   a"],
    );
    let moved_against_grandparent_markers: (&[&str], &[&str]) = (
        &[
            "G", " m1", " P", "  dup", "   a", "G", " m2", " P", "  dup", "   b",
        ],
        &[
            "G", " m2", " P", "  dup", "   a", "G", " m1", " P", "  dup", "   b",
        ],
    );
    let swapped_parents: (&[&str], &[&str]) = (
        &["P", " dup", "  a", "P", " dup", "  b"],
        &["P", " dup", "  b", "P", " dup", "  a"],
    );
    let first_reordered: (&[&str], &[&str]) = (
        &["P", " j", "  b", "  c", " j", "  b", "  c"],
        &["P", " j", "  c", "  b", " j", "  b", "  c"],
    );
    let parents_crossed: (&[&str], &[&str]) = (
        &[
            "G", " Q", "  dup", "   x", "  dup", "   y", " Q", "  dup", "   x", "  dup", "   y",
        ],
        &[
            "G", " Q", "  dup", "   y", "  dup", "   x", " Q", "  dup", "   x", "  dup", "   y",
        ],
    );
    let below_reordered: (&[&str], &[&str]) = (
        &[
            "G", " P", "  alt", "   j", "    b", "    c", "   j", "    b", "    c",
        ],
        &[
            "G", " P", "  alt", "   j", "    c", "    b", "   j", "    b", "    c",
        ],
    );
    let first_overridden = |default: OrderPolicy, len: usize, policy: OrderPolicy| {
        let first = OrderPolicyOverride {
            context_prefix: vec![0; len],
            policy,
        };
        with_policy(default, vec![first])
    };
    let first_unordered = |len| first_overridden(OrderPolicy::Ordered, len, OrderPolicy::Unordered);
    let at = |prefix: usize, tail: &[usize]| Path([vec![0; prefix], tail.to_vec()].concat());
    let g_cuts = || vec![Path(vec![0; 127]), at(124, &[1, 0, 0])];
    let marked_g_cuts = || vec![at(124, &[0, 1, 0]), at(124, &[1, 1, 0])];
    let p_cuts = || vec![Path(vec![0; 127]), at(125, &[1, 0])];
    let cases = [
        (126, changed, ordered(), true, 1, Vec::new()),
        (127, changed, ordered(), true, 0, cut()),
        (130, changed, ordered(), true, 0, cut()),
        (130, same, ordered(), false, 0, cut()),
        (130, reordered, ordered(), true, 0, cut()),
        (130, reordered, unordered(), false, 0, cut()),
        (130, renamed, ordered(), true, 0, cut()),
        (126, comment_to_line, ignore_comments(), true, 0, cut()),
        (127, comment_only_block, ignore_comments(), false, 0, cut()),
        (
            126,
            emptied_same,
            ignore_comments(),
            false,
            0,
            vec![second_126()],
        ),
        (
            126,
            emptied_swapped,
            ignore_comments(),
            true,
            2,
            vec![second_126()],
        ),
        (126, leaf_moved, ordered(), true, 2, vec![second_126()]),
        (
            126,
            dups,
            parent_ordered(),
            true,
            2,
            vec![second_126(), Path(vec![0; 127]), Path(vec![0; 127])],
        ),
        (
            125,
            across_parents,
            unordered(),
            true,
            0,
            vec![
                Path(vec![0; 127]),
                Path([vec![0; 125], vec![1, 0]].concat()),
            ],
        ),
        (130, swap_reversed, left_alpha_ordered(130), true, 0, cut()),
        // the override names alpha on the left and beta on the right, and lines past the limit
        // are hashed under their own side's paths: a change, where depth 3 sees none.
        (126, swapped, left_alpha_ordered(126), true, 0, cut_126()),
        (130, swapped, left_alpha_ordered(130), true, 0, cut()),
        (130, mixed[0], left_alpha_ordered(130), true, 0, cut()),
        (130, mixed[1], left_alpha_ordered(130), true, 0, cut()),
        (130, mixed[2], left_alpha_ordered(130), true, 0, cut()),
        (130, mixed[3], left_alpha_ordered(130), true, 0, cut()),
        (130, dups_swapped, unordered(), false, 0, cut()),
        (130, bodies_swapped, left_alpha_ordered(130), true, 0, cut()),
        (
            126,
            first_reversed,
            left_alpha_ordered(126),
            true,
            0,
            cut_126(),
        ),
        (125, moved_with_marker, unordered(), false, 0, marked_cuts()),
        (
            125,
            moved_with_marker,
            keyed_stable(),
            false,
            0,
            marked_cuts(),
        ),
        (
            125,
            moved_against_marker,
            unordered(),
            true,
            0,
            marked_cuts(),
        ),
        (
            125,
            leaf_split,
            unordered(),
            true,
            2,
            vec![Path([vec![0; 125], vec![1, 0]].concat())],
        ),
        (124, swapped_grandparents, unordered(), false, 0, g_cuts()),
        (
            124,
            swapped_grandparents,
            keyed_stable(),
            false,
            0,
            g_cuts(),
        ),
        (
            124,
            moved_against_grandparent_markers,
            unordered(),
            true,
            4,
            marked_g_cuts(),
        ),
        (
            124,
            moved_against_grandparent_markers,
            keyed_stable(),
            true,
            4,
            marked_g_cuts(),
        ),
        (125, swapped_parents, unordered(), false, 0, p_cuts()),
        (125, swapped_parents, keyed_stable(), false, 0, p_cuts()),
        (
            125,
            swapped_parents,
            first_overridden(OrderPolicy::Unordered, 126, OrderPolicy::Ordered),
            false,
            0,
            p_cuts(),
        ),
        // paired in place, both `j` blocks match under their left paths' policies: no change. depth
        // 3 pairs the identical pair first and then the ordered `j` with the reordered one.
        (
            125,
            first_reordered,
            first_unordered(127),
            false,
            0,
            cut_126(),
        ),
        // the second `Q`s pair as identical rather than the first left one with the second right
        // one, which leaves the first two to pair on key, and under the first's `unordered` its
        // reorder is no change.
        (
            124,
            parents_crossed,
            first_unordered(126),
            false,
            0,
            vec![
                Path(vec![0; 127]),
                at(126, &[1]),
                at(125, &[1, 0]),
                at(125, &[1, 1]),
            ],
        ),
        (124, below_reordered, first_unordered(128), false, 0, cut()),
    ];

    for (depth, (left, right), options, has_changes, edits, regions) in cases {
        let a = parse_generic(&nested(depth, left));
        let b = parse_generic(&nested(depth, right));
        let diff = diff_documents(&a, &b, options.clone()).unwrap();
        let case = format!("{depth} levels, {left:?} -> {right:?}, {options:?}");
        assert_eq!(
            (
                diff.has_changes,
                diff.edits.len(),
                unreliable_regions(&diff)
            ),
            (has_changes, edits, regions),
            "{case}"
        );
        // without overrides, the verdict is the one the same lines get under 3 levels.
        if options.order_policy.overrides.is_empty() {
            let a = parse_generic(&nested(3, left));
            let b = parse_generic(&nested(3, right));
            let at_3 = diff_documents(&a, &b, options.clone()).unwrap();
            assert_eq!(at_3.has_changes, has_changes, "{case}, at 3 levels");
        }
        let unified = format_unified_diff(&diff, "a", "b", 10);
        assert_eq!(unified.is_empty(), !has_changes, "{case}");
        assert_eq!(
            unified.contains("under `level126`"),
            has_changes && depth >= 127,
            "{case}"
        );
        assert_eq!(
            format_markdown_report(&diff, "a", "b", 10).contains("No changes detected."),
            !has_changes,
            "{case}"
        );
    }
}

#[test]
fn the_plan_reports_a_block_whose_lines_past_the_nesting_limit_differ() {
    let left_cut = Some(Path(vec![0; 127]));
    // left, right, the plan's finding paths, the diff's finding levels.
    type Case = (
        &'static [&'static str],
        &'static [&'static str],
        Vec<Option<Path>>,
        Vec<FindingLevel>,
    );
    let cases: [Case; 3] = [
        (
            &["sub", " old"],
            &["sub", " new"],
            vec![left_cut],
            vec![FindingLevel::Warning],
        ),
        (
            &["sub", " same"],
            &["sub", " same"],
            Vec::new(),
            vec![FindingLevel::Info],
        ),
        (
            &[],
            &["sub", " new"],
            vec![None],
            vec![FindingLevel::Warning],
        ),
    ];

    for (left, right, plan_paths, levels) in cases {
        let a = parse_generic(&nested(126, left));
        let b = parse_generic(&nested(126, right));
        let diff = diff_documents(&a, &b, DiffOptions::default()).unwrap();
        let plan = build_plan(&diff);
        let case = format!("{left:?} -> {right:?}");
        let diff_levels = diff
            .findings
            .iter()
            .filter(|finding| finding.code == crate::finding_code::DIFF_UNRELIABLE_REGION)
            .map(|finding| finding.level)
            .collect::<Vec<_>>();
        assert_eq!(diff_levels, levels, "{case}");
        let found = plan
            .findings
            .iter()
            .map(|finding| {
                assert_eq!(finding.code, crate::finding_code::DIFF_UNRELIABLE_REGION);
                assert!(finding.message.contains("under `sub`"), "{case}");
                finding.path.clone()
            })
            .collect::<Vec<_>>();
        assert_eq!(found, plan_paths, "{case}");
    }
}

#[test]
fn blocks_at_the_nesting_limit_pair_as_their_parent_policy_pairs_siblings() {
    let swapped: (&[&str], &[&str]) = (&["dup", " x", "dup", " y"], &["dup", " y", "dup", " x"]);
    let swapped_and_changed: (&[&str], &[&str]) =
        (&["dup", " x", "dup", " y"], &["dup", " y", "dup", " z"]);
    let cases = [
        (swapped, OrderPolicy::Unordered, false, 0, 2),
        (swapped, OrderPolicy::KeyedStable, false, 0, 2),
        (swapped, OrderPolicy::Ordered, true, 2, 3),
        (swapped_and_changed, OrderPolicy::Unordered, true, 1, 2),
        (swapped_and_changed, OrderPolicy::KeyedStable, true, 1, 2),
    ];

    for ((left, right), policy, has_changes, differing, regions) in cases {
        let a = parse_generic(&nested(126, left));
        let b = parse_generic(&nested(126, right));
        let diff = diff_documents(&a, &b, with_policy(policy, Vec::new())).unwrap();
        let differ = diff
            .findings
            .iter()
            .filter(|finding| finding.message.ends_with("and differ"))
            .count();
        assert_eq!(
            (diff.has_changes, differ, unreliable_regions(&diff).len()),
            (has_changes, differing, regions),
            "{left:?} -> {right:?}, {policy:?}"
        );
    }
}

#[test]
fn blocks_at_the_nesting_limit_pair_on_their_hidden_footers() {
    let junos = |footers: [&str; 2]| {
        let mut payload = vec!["P {"];
        for footer in footers {
            payload.extend([" dup {", "  k {", "   x;", footer, " }"]);
        }
        payload.push("}");
        let open = (0..125).map(|level| format!("{}level{level} {{\n", " ".repeat(level)));
        let payload = payload
            .into_iter()
            .map(|line| format!("{}{line}\n", " ".repeat(125)));
        let close = (0..125)
            .rev()
            .map(|level| format!("{}}}\n", " ".repeat(level)));
        open.chain(payload).chain(close).collect::<String>()
    };
    let a = parse_junos(&junos(["  }", "  };"]));
    let b = parse_junos(&junos(["  };", "  }"]));

    for policy in [OrderPolicy::Unordered, OrderPolicy::KeyedStable] {
        let diff = diff_documents(&a, &b, with_policy(policy, Vec::new())).unwrap();
        assert!(!diff.has_changes, "{policy:?}");
        assert_eq!(unreliable_regions(&diff).len(), 2, "{policy:?}");
    }
}

#[test]
fn an_empty_block_past_the_nesting_limit_differs_from_its_text_on_one_line() {
    let junos = |payload: &[&str]| {
        let open = (0..127).map(|level| format!("{}level{level} {{\n", " ".repeat(level)));
        let payload = payload
            .iter()
            .map(|line| format!("{}{line}\n", " ".repeat(127)));
        let close = (0..127)
            .rev()
            .map(|level| format!("{}}}\n", " ".repeat(level)));
        open.chain(payload).chain(close).collect::<String>()
    };
    let junos_line = format!("foo {{{}}}", " ".repeat(127));
    let fortios_line = format!("edit 1{}next", " ".repeat(127));
    let cases = [
        (
            parse_junos(&junos(&["foo {", "}"])),
            parse_junos(&junos(&[&junos_line])),
        ),
        (
            parse_fortios(&nested(127, &["edit 1", "next"])),
            parse_fortios(&nested(127, &[&fortios_line])),
        ),
    ];

    for (a, b) in cases {
        let diff = diff_documents(&a, &b, DiffOptions::default()).unwrap();
        assert_eq!(
            (diff.has_changes, unreliable_regions(&diff)),
            (true, vec![Path(vec![0; 127])]),
            "{:?}",
            a.metadata.dialect_hint
        );
    }
}

#[test]
fn a_cycle_past_the_nesting_limit_does_not_hang_the_diff() {
    let mut doc = parse_generic(&nested(130, &["leaf"]));
    let mut chain = vec![doc.roots[0]];
    while let Some(netform_ir::Node::Block(block)) = doc.node(*chain.last().unwrap()) {
        match block.children.first() {
            Some(&child) => chain.push(child),
            None => break,
        }
    }
    assert!(doc.add_child(chain[128], chain[127]));

    let diff = diff_documents(&doc, &doc, DiffOptions::default()).unwrap();
    assert_eq!(
        (diff.has_changes, unreliable_regions(&diff)),
        (false, vec![Path(vec![0; 127])])
    );
}

#[test]
fn parse_uncertainty_is_exposed_as_finding() {
    let a = parse_generic("  orphan-line\n");
    let b = parse_generic("  orphan-line\n");

    let diff = diff_documents(&a, &b, DiffOptions::default()).unwrap();
    assert!(
        diff.findings
            .iter()
            .any(|f| f.code == "unknown_unparsed_construct")
    );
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

#[test]
fn receives_key_hints_from_dialect_documents() {
    let doc = parse_iosxe("interface Ethernet1\n  description uplink\n");
    let view = build_comparison_view(&doc, &DiffOptions::default());
    let first = view.lines.first().expect("first comparison line");
    assert_eq!(first.key_hint.as_deref(), Some("interface:Ethernet1"));
}

#[test]
fn a_repeated_stanza_key_is_a_guess_only_where_its_candidates_differ() {
    let keyed_stable = |left: &str, right: &str| {
        let diff = diff_documents(
            &parse_iosxe(left),
            &parse_iosxe(right),
            DiffOptions::default().with_order_policy(OrderPolicyConfig {
                default: OrderPolicy::KeyedStable,
                overrides: Vec::new(),
            }),
        )
        .unwrap();
        findings_at(&diff, crate::finding_code::AMBIGUOUS_KEY_MATCH)
    };
    let first = "interface Ethernet1\n  description a\n";
    let second = |text: &str| format!("interface Ethernet1\n  description {text}\n");

    // the identical pair leaves one candidate a side, so the other pair is forced.
    assert_eq!(
        keyed_stable(
            &format!("{first}{}", second("b")),
            &format!("{first}{}", second("c"))
        ),
        Vec::<Path>::new()
    );
    assert_eq!(
        keyed_stable(
            &format!("{}{}", second("a"), second("b")),
            &format!("{}{}", second("c"), second("d"))
        ),
        vec![Path(vec![0]), Path(vec![1])]
    );
}

// three-policy comparison tests on parsed documents; see the view-level
// counterpart section in engine.rs.

#[test]
fn reordered_block_children_only_changed_under_ordered_policy() {
    // identical block children in swapped order.  Ordered treats this as
    // drift; Unordered and KeyedStable do not.
    let a = parse_generic("interface Ethernet1\n  description uplink\n  mtu 9000\n  no shutdown\n");
    let b = parse_generic("interface Ethernet1\n  no shutdown\n  description uplink\n  mtu 9000\n");

    let opts = |policy| {
        DiffOptions::default().with_order_policy(OrderPolicyConfig {
            default: policy,
            overrides: Vec::new(),
        })
    };

    let ordered = diff_documents(&a, &b, opts(OrderPolicy::Ordered)).unwrap();
    let unordered = diff_documents(&a, &b, opts(OrderPolicy::Unordered)).unwrap();
    let keyed = diff_documents(&a, &b, opts(OrderPolicy::KeyedStable)).unwrap();

    assert!(ordered.has_changes, "Ordered detects reordering as drift");
    assert!(!ordered.edits.is_empty());

    assert!(!unordered.has_changes, "Unordered ignores child reordering");
    assert!(unordered.edits.is_empty());

    assert!(!keyed.has_changes, "KeyedStable ignores child reordering");
    assert!(keyed.edits.is_empty());
}

#[test]
fn fortios_set_value_change_is_a_replace_unless_unordered() {
    // FortiOS `set` commands produce key_hints (e.g. `set:hostname`), which
    // give lines a stable content_key independent of the actual value.
    // nothing is reordered, so the changed value is the only drift to find
    // (0.8.0 regression for `set hostname`).
    //
    //   Ordered, KeyedStable → pair the two lines → Replace
    //   Unordered            → hashes normalized text → different buckets → Delete + Insert
    let a = parse_fortios("config system global\n    set hostname \"edge-1\"\nend\n");
    let b = parse_fortios("config system global\n    set hostname \"edge-2\"\nend\n");
    let replace = vec![(
        "replace",
        vec!["set hostname \"edge-1\"", "set hostname \"edge-2\""],
    )];
    let delete_insert = vec![
        ("delete", vec!["set hostname \"edge-1\""]),
        ("insert", vec!["set hostname \"edge-2\""]),
    ];

    for (options, expected) in [
        (DiffOptions::default(), &replace),
        (with_policy(OrderPolicy::Ordered, Vec::new()), &replace),
        (with_policy(OrderPolicy::KeyedStable, Vec::new()), &replace),
        (
            with_policy(OrderPolicy::Unordered, Vec::new()),
            &delete_insert,
        ),
    ] {
        let policy = options.order_policy.default;
        let diff = diff_documents(&a, &b, options).unwrap();
        assert!(diff.has_changes, "{policy:?}");
        assert_eq!(&edit_shapes(&diff), expected, "{policy:?}");
    }
}

#[test]
fn junos_set_value_change_reported_under_default_policy() {
    // Junos keys `set` lines by path, so this pair matches at the top level.
    let a = parse_junos("set system host-name edge-1\n");
    let b = parse_junos("set system host-name edge-2\n");

    let diff = diff_documents(&a, &b, DiffOptions::default()).unwrap();
    assert!(diff.has_changes);

    let [
        Edit::Replace {
            old_lines,
            new_lines,
            ..
        },
    ] = &diff.edits[..]
    else {
        panic!("expected a single Replace, got {:?}", diff.edits);
    };
    assert_eq!(old_lines[0].text, "set system host-name edge-1");
    assert_eq!(new_lines[0].text, "set system host-name edge-2");
}

#[test]
fn fortios_reorder_plus_value_change_three_way_contrast() {
    // two `set` fields under the same block: reordered AND one value changes.
    //
    // Ordered  → reports the moved hostname line as Delete + Insert.
    // Unordered → ignores reorder; sees value change as Delete + Insert.
    // KeyedStable → ignores reorder; sees value change as Replace.
    let a = parse_fortios(
        "config system global\n    set hostname \"edge-1\"\n    set timezone \"UTC\"\nend\n",
    );
    let b = parse_fortios(
        "config system global\n    set timezone \"UTC\"\n    set hostname \"edge-2\"\nend\n",
    );
    let delete_insert = vec![
        ("delete", vec!["set hostname \"edge-1\""]),
        ("insert", vec!["set hostname \"edge-2\""]),
    ];
    let replace = vec![(
        "replace",
        vec!["set hostname \"edge-1\"", "set hostname \"edge-2\""],
    )];

    for (policy, expected) in [
        (OrderPolicy::Ordered, &delete_insert),
        (OrderPolicy::Unordered, &delete_insert),
        (OrderPolicy::KeyedStable, &replace),
    ] {
        let diff = diff_documents(&a, &b, with_policy(policy, Vec::new())).unwrap();
        assert!(diff.has_changes, "{policy:?}");
        assert_eq!(&edit_shapes(&diff), expected, "{policy:?}");
    }
}

#[test]
fn fortios_block_footer_participates_in_comparison_and_diff() {
    // FortiOS `end` is captured as the config block's footer, so
    // it flows through the flattener as a KeyKind::BlockFooter line (keyed under
    // the block header, at path [block, children_len]) and takes part in diffs.
    let closed = parse_fortios("config system global\n    set hostname \"x\"\nend\n");

    let view = build_comparison_view(&closed, &DiffOptions::default());
    let footer = view.lines.last().expect("comparison view is non-empty");
    assert_eq!(footer.normalized, "end");
    // footer path is [config-block-index, children_len] == [0, 1].
    assert_eq!(footer.path, Path(vec![0, 1]));

    // dropping the `end` (leaving the block open) is a real, detected change.
    let open = parse_fortios("config system global\n    set hostname \"x\"\n");
    let diff = diff_documents(&closed, &open, DiffOptions::default()).unwrap();
    assert!(
        diff.has_changes,
        "the footer terminator should participate in the diff",
    );
    let mentions_end = diff.edits.iter().any(|e| match e {
        Edit::Delete { lines, .. } | Edit::Insert { lines, .. } => {
            lines.iter().any(|l| l.text == "end")
        }
        Edit::Replace {
            old_lines,
            new_lines,
            ..
        } => old_lines.iter().chain(new_lines).any(|l| l.text == "end"),
    });
    assert!(
        mentions_end,
        "the `end` footer should appear in the diff edits",
    );
}

fn with_policy(policy: OrderPolicy, overrides: Vec<OrderPolicyOverride>) -> DiffOptions {
    DiffOptions::default().with_order_policy(OrderPolicyConfig {
        default: policy,
        overrides,
    })
}

fn edited_texts(diff: &Diff) -> Vec<&str> {
    let mut texts = diff
        .edits
        .iter()
        .flat_map(|edit| match edit {
            Edit::Delete { lines, .. } | Edit::Insert { lines, .. } => lines.iter().collect(),
            Edit::Replace {
                old_lines,
                new_lines,
                ..
            } => old_lines.iter().chain(new_lines).collect::<Vec<_>>(),
        })
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>();
    texts.sort_unstable();
    texts
}

const SAME_HEADER_SIBLINGS: &str = "\
router bgp 65000
 address-family ipv4
  neighbor 10.0.0.1 activate
 address-family ipv4
  neighbor 10.0.0.2 activate
";

#[test]
fn reordered_same_header_siblings_cancel_under_unordered_and_keyed_stable() {
    let a = parse_generic(SAME_HEADER_SIBLINGS);
    let b = parse_generic(
        "router bgp 65000\n address-family ipv4\n  neighbor 10.0.0.2 activate\n address-family ipv4\n  neighbor 10.0.0.1 activate\n",
    );

    for policy in [OrderPolicy::Unordered, OrderPolicy::KeyedStable] {
        let diff = diff_documents(&a, &b, with_policy(policy, Vec::new())).unwrap();
        assert!(diff.edits.is_empty(), "{policy:?}: {:?}", diff.edits);
    }
}

#[test]
fn swapped_route_policy_statements_cancel_under_unordered_and_keyed_stable() {
    let gold = "  if community matches-any C-GOLD then\n    set local-preference 200\n  else\n    set local-preference 100\n  endif\n";
    let bogons = "  if destination in PS-BOGONS then\n    drop\n  else\n    pass\n  endif\n";
    let a = parse_iosxr(&format!("route-policy RP-IN\n{gold}{bogons}end-policy\n"));
    let b = parse_iosxr(&format!("route-policy RP-IN\n{bogons}{gold}end-policy\n"));

    let ordered = diff_documents(&a, &b, with_policy(OrderPolicy::Ordered, Vec::new())).unwrap();
    assert!(ordered.has_changes, "the swap is drift under ordered");
    for policy in [OrderPolicy::Unordered, OrderPolicy::KeyedStable] {
        let diff = diff_documents(&a, &b, with_policy(policy, Vec::new())).unwrap();
        assert!(diff.edits.is_empty(), "{policy:?}: {:?}", diff.edits);
    }
}

#[test]
fn same_header_siblings_swapped_and_reordered_inside_cancel() {
    let a = parse_generic(
        "router bgp 65000\n address-family ipv4\n  neighbor 10.0.0.1 activate\n  neighbor 10.0.0.2 activate\n address-family ipv4\n  neighbor 10.0.0.3 activate\n  neighbor 10.0.0.4 activate\n",
    );
    let b = parse_generic(
        "router bgp 65000\n address-family ipv4\n  neighbor 10.0.0.4 activate\n  neighbor 10.0.0.3 activate\n address-family ipv4\n  neighbor 10.0.0.2 activate\n  neighbor 10.0.0.1 activate\n",
    );

    for policy in [OrderPolicy::Unordered, OrderPolicy::KeyedStable] {
        let diff = diff_documents(&a, &b, with_policy(policy, Vec::new())).unwrap();
        assert!(diff.edits.is_empty(), "{policy:?}: {:?}", diff.edits);
    }
}

#[test]
fn same_header_siblings_with_new_lines_pair_in_document_order() {
    let a = parse_generic(SAME_HEADER_SIBLINGS);
    let b = parse_generic(
        "router bgp 65000\n address-family ipv4\n  neighbor 10.0.0.1 activate\n  neighbor 10.0.0.3 activate\n address-family ipv4\n  neighbor 10.0.0.2 activate\n  neighbor 10.0.0.4 activate\n",
    );

    for policy in [OrderPolicy::Unordered, OrderPolicy::KeyedStable] {
        let diff = diff_documents(&a, &b, with_policy(policy, Vec::new())).unwrap();
        assert_eq!(
            edited_texts(&diff),
            vec![
                "  neighbor 10.0.0.3 activate",
                "  neighbor 10.0.0.4 activate"
            ],
            "{policy:?}: {:?}",
            diff.edits
        );
    }
}

#[test]
fn actions_swapped_between_fortios_policies_report_four_edits_under_unordered() {
    let policies = |first: &str, second: &str| {
        parse_fortios(&format!(
            "config firewall policy\n    edit 1\n        set action {first}\n    next\n    edit 2\n        set action {second}\n    next\nend\n"
        ))
    };
    let a = policies("accept", "deny");
    let b = policies("deny", "accept");

    let diff = diff_documents(&a, &b, with_policy(OrderPolicy::Unordered, Vec::new())).unwrap();
    assert_eq!(diff.edits.len(), 4, "{:?}", diff.edits);
    assert_eq!(
        edited_texts(&diff),
        [
            "        set action accept",
            "        set action accept",
            "        set action deny",
            "        set action deny",
        ]
    );
}

const REPATCHED_A: &str = "hostname r1\ninterface Ethernet1\n description srv1\n switchport access vlan 10\ninterface Ethernet2\n";
const REPATCHED_B: &str = "hostname r1\ninterface Ethernet1\ninterface Ethernet2\n description srv1\n switchport access vlan 10\n";

fn in_vrf(config: &str) -> String {
    let body = config.lines().skip(1).map(|line| format!(" {line}\n"));
    format!(
        "hostname r1\nvrf definition X\n{}",
        body.collect::<String>()
    )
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
fn children_moved_to_an_empty_sibling_are_drift_under_every_policy() {
    let shapes = [
        (REPATCHED_A.to_string(), REPATCHED_B.to_string()),
        (in_vrf(REPATCHED_A), in_vrf(REPATCHED_B)),
    ];
    for (a, b) in &shapes {
        for parse in [parse_iosxe, parse_generic] {
            for policy in [
                OrderPolicy::Ordered,
                OrderPolicy::Unordered,
                OrderPolicy::KeyedStable,
            ] {
                let diff =
                    diff_documents(&parse(a), &parse(b), with_policy(policy, Vec::new())).unwrap();
                assert!(diff.has_changes, "{policy:?}:\n{a}");
                let headers_reported = edited_texts(&diff)
                    .iter()
                    .any(|text| text.trim() == "interface Ethernet1");
                assert!(!headers_reported, "{policy:?}: {:?}", diff.edits);
            }
        }
    }
}

#[test]
fn moved_children_are_planned_under_the_interfaces_they_left_and_joined() {
    let diff = diff_documents(
        &parse_iosxe(REPATCHED_A),
        &parse_iosxe(REPATCHED_B),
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
fn override_on_a_moved_block_follows_its_left_path() {
    let a = parse_generic("hostname r1\npolicy-map WAN\n class VOICE\n  police 8000\n  priority\n");
    let b = parse_generic("policy-map WAN\n class VOICE\n  priority\n  police 8000\nhostname r1\n");
    let options = with_policy(
        OrderPolicy::Unordered,
        vec![OrderPolicyOverride {
            context_prefix: vec![1, 0],
            policy: OrderPolicy::Ordered,
        }],
    );

    let diff = diff_documents(&a, &b, options).unwrap();
    assert_eq!(
        edited_texts(&diff),
        vec!["  police 8000", "  police 8000"],
        "{:?}",
        diff.edits
    );
}

#[test]
fn block_whose_partner_paired_by_contents_takes_the_next_one() {
    let a = parse_generic(
        "router bgp 65000\n address-family ipv4\n  neighbor 10.0.0.1 activate\n  neighbor 10.0.0.2 activate\n  neighbor 10.0.0.3 activate\n address-family ipv4\n  neighbor 10.0.0.9 activate\n",
    );
    let b = parse_generic(
        "router bgp 65000\n address-family ipv4\n  neighbor 10.0.0.9 activate\n address-family ipv4\n  neighbor 10.0.0.2 activate\n  neighbor 10.0.0.1 activate\n",
    );
    let options = with_policy(
        OrderPolicy::Unordered,
        vec![OrderPolicyOverride {
            context_prefix: vec![0, 0],
            policy: OrderPolicy::Ordered,
        }],
    );

    let diff = diff_documents(&a, &b, options).unwrap();
    assert_eq!(
        edited_texts(&diff),
        vec![
            "  neighbor 10.0.0.1 activate",
            "  neighbor 10.0.0.1 activate",
            "  neighbor 10.0.0.3 activate",
        ],
        "the override must apply to the block: {:?}",
        diff.edits
    );
}

const ROUTE_1: &str = "ip route 10.0.0.0 255.0.0.0 192.0.2.1";
const ROUTE_2: &str = "ip route 10.0.0.0 255.0.0.0 192.0.2.2";
const ROUTE_3: &str = "ip route 10.0.0.0 255.0.0.0 192.0.2.3";
const SEQ_5: &str = "ip prefix-list PL seq 5 permit 10.0.0.0/8";
const SEQ_5_DENY: &str = "ip prefix-list PL seq 5 deny 10.0.0.0/8";
const SEQ_10: &str = "ip prefix-list PL seq 10 permit 192.168.0.0/16";

type Parse = fn(&str) -> netform_ir::Document;

const IOS_LIKE: [(&str, Parse); 3] = [
    ("iosxe", parse_iosxe),
    ("eos", netform_dialects::eos::parse),
    ("nxos", netform_dialects::nxos::parse),
];

/// `hostname r1` then `lines`, at the top level and under `vrf definition X`.
fn top_level_and_nested(lines: &[&str]) -> (String, String) {
    let top = lines.iter().map(|line| format!("{line}\n"));
    let nested = lines.iter().map(|line| format!(" {line}\n"));
    (
        format!("hostname r1\n{}", top.collect::<String>()),
        format!(
            "hostname r1\nvrf definition X\n{}",
            nested.collect::<String>()
        ),
    )
}

fn unordered_top_level_diff(parse: Parse, a: &[&str], b: &[&str]) -> Diff {
    let (a, _) = top_level_and_nested(a);
    let (b, _) = top_level_and_nested(b);
    diff_documents(
        &parse(&a),
        &parse(&b),
        with_policy(OrderPolicy::Unordered, Vec::new()),
    )
    .unwrap()
}

#[test]
fn swapped_top_level_entries_cancel_under_unordered() {
    for (first, second) in [(ROUTE_1, ROUTE_2), (SEQ_5, SEQ_10)] {
        for (name, parse) in IOS_LIKE {
            let diff = unordered_top_level_diff(parse, &[first, second], &[second, first]);
            assert!(diff.edits.is_empty(), "{name}: {first}: {:?}", diff.edits);
        }
    }
}

#[test]
fn top_level_value_change_is_still_reported_under_unordered() {
    for (name, parse) in IOS_LIKE {
        for (old, new) in [(ROUTE_1, ROUTE_3), (SEQ_5, SEQ_5_DENY)] {
            let diff = unordered_top_level_diff(parse, &[old, SEQ_10], &[SEQ_10, new]);
            assert!(diff.has_changes, "{name}: {old} -> {new}");
            let mut expected = vec![old, new];
            expected.sort_unstable();
            assert_eq!(edited_texts(&diff), expected, "{name}: {:?}", diff.edits);
        }
    }
}

/// each edit's kind and its lines' trimmed text, sorted.
fn edit_shapes(diff: &Diff) -> Vec<(&'static str, Vec<&str>)> {
    fn texts(lines: &[DiffLine]) -> Vec<&str> {
        lines.iter().map(|line| line.text.trim()).collect()
    }
    let mut shapes = diff
        .edits
        .iter()
        .map(|edit| match edit {
            Edit::Insert { lines, .. } => ("insert", texts(lines)),
            Edit::Delete { lines, .. } => ("delete", texts(lines)),
            Edit::Replace {
                old_lines,
                new_lines,
                ..
            } => ("replace", [texts(old_lines), texts(new_lines)].concat()),
        })
        .collect::<Vec<_>>();
    shapes.sort_unstable();
    shapes
}

#[test]
fn unordered_top_level_and_nested_level_report_the_same_edits() {
    let cases: [(&[&str], &[&str]); 4] = [
        (&[ROUTE_1, ROUTE_2], &[ROUTE_2, ROUTE_1]),
        (&[SEQ_5, SEQ_10], &[SEQ_10, SEQ_5]),
        (&[ROUTE_1, ROUTE_2], &[ROUTE_2, ROUTE_3]),
        (&[SEQ_5, SEQ_10], &[SEQ_10, SEQ_5_DENY]),
    ];
    let options = || with_policy(OrderPolicy::Unordered, Vec::new());

    for (name, parse) in IOS_LIKE {
        for (left, right) in cases {
            let (a_top, a_nested) = top_level_and_nested(left);
            let (b_top, b_nested) = top_level_and_nested(right);
            let top = diff_documents(&parse(&a_top), &parse(&b_top), options()).unwrap();
            let nested = diff_documents(&parse(&a_nested), &parse(&b_nested), options()).unwrap();
            assert_eq!(
                edit_shapes(&top),
                edit_shapes(&nested),
                "{name}: {left:?} -> {right:?}"
            );
        }
    }
}

fn unreliable_regions(diff: &Diff) -> Vec<Path> {
    diff.findings
        .iter()
        .filter(|finding| finding.code == crate::finding_code::DIFF_UNRELIABLE_REGION)
        .filter_map(|finding| finding.path.clone())
        .collect()
}

#[test]
fn unordered_top_level_flags_the_regions_the_generic_dialect_flags() {
    let cases: [(&[&str], &[&str], Vec<Path>); 3] = [
        (&[ROUTE_1, ROUTE_2], &[ROUTE_2, ROUTE_1], Vec::new()),
        (&[ROUTE_1, SEQ_10], &[ROUTE_3, SEQ_10], Vec::new()),
        (
            &[ROUTE_1, ROUTE_2, SEQ_10],
            &[ROUTE_2, ROUTE_1, SEQ_5],
            Vec::new(),
        ),
    ];

    for (name, parse) in IOS_LIKE {
        for (left, right, expected) in &cases {
            let keyed = unordered_top_level_diff(parse, left, right);
            let generic = unordered_top_level_diff(parse_generic, left, right);
            assert_eq!(
                unreliable_regions(&keyed),
                *expected,
                "{name}: {left:?} -> {right:?}"
            );
            assert_eq!(
                unreliable_regions(&generic),
                *expected,
                "generic: {left:?} -> {right:?}"
            );
        }
    }
}

#[test]
fn ordered_override_on_a_top_level_block_holds_under_an_unordered_top_level() {
    let acl = |first: &str, second: &str| {
        format!(
            "ip access-list extended ACL\n permit tcp any any eq {first}\n permit tcp any any eq {second}\n"
        )
    };
    let a = parse_iosxe(&format!(
        "hostname r1\n{ROUTE_1}\n{ROUTE_2}\n{}",
        acl("443", "80")
    ));
    let b = parse_iosxe(&format!(
        "{}{ROUTE_2}\n{ROUTE_1}\nhostname r1\n",
        acl("80", "443")
    ));

    let silent = diff_documents(&a, &b, with_policy(OrderPolicy::Unordered, Vec::new())).unwrap();
    assert!(silent.edits.is_empty(), "{:?}", silent.edits);

    let acl_ordered = vec![OrderPolicyOverride {
        context_prefix: vec![3],
        policy: OrderPolicy::Ordered,
    }];
    let diff = diff_documents(&a, &b, with_policy(OrderPolicy::Unordered, acl_ordered)).unwrap();
    assert_eq!(
        edited_texts(&diff),
        vec![" permit tcp any any eq 443", " permit tcp any any eq 443"],
        "{:?}",
        diff.edits
    );
}

#[test]
fn inserts_into_a_block_only_the_right_side_has_get_no_context() {
    let a = parse_generic("router bgp 1\n  neighbor 1.1.1.1\n");
    let b = parse_generic(
        "router bgp 1\n  neighbor 1.1.1.1\n  vrf A\n    address-family ipv4\n      network 10.0.0.0/8\n",
    );

    let diff = diff_documents(&a, &b, with_policy(OrderPolicy::KeyedStable, Vec::new())).unwrap();
    let mut contexts = diff
        .edits
        .iter()
        .map(|edit| match edit {
            Edit::Insert {
                context_path,
                lines,
                ..
            } => (
                lines[0].text.as_str(),
                context_path.as_ref().map(|path| path.0.clone()),
            ),
            other => panic!("expected only inserts, got {other:?}"),
        })
        .collect::<Vec<_>>();
    contexts.sort();
    assert_eq!(
        contexts,
        [
            ("      network 10.0.0.0/8", None),
            ("    address-family ipv4", None),
            ("  vrf A", Some(vec![0])),
        ]
    );
}

#[test]
fn an_insert_names_the_left_side_node_its_first_line_goes_under() {
    use OrderPolicy::{KeyedStable, Ordered, Unordered};
    type Case<'a> = (
        &'a str,
        &'a [OrderPolicy],
        &'a str,
        &'a str,
        Vec<OrderPolicyOverride>,
        &'a [(&'a str, Option<&'a [usize]>)],
    );
    let bgp = "router bgp 1\n  neighbor 1.1.1.1\n";
    let new_block = "router bgp 1\n  neighbor 1.1.1.1\n  vrf A\n    rd 1:1\n";
    let afi = "router bgp 1\n  address-family ipv4\n    network 1\n";
    let override_at_1 = vec![OrderPolicyOverride {
        context_prefix: vec![1],
        policy: Unordered,
    }];
    let cases: [Case; 8] = [
        (
            "top level",
            &[Ordered, Unordered, KeyedStable],
            "hostname r1\n",
            "hostname r1\nntp server 1.1.1.1\n",
            Vec::new(),
            &[("ntp server 1.1.1.1", Some(&[]))],
        ),
        (
            "under a matched block",
            &[Ordered, Unordered, KeyedStable],
            bgp,
            "router bgp 1\n  neighbor 1.1.1.1\n  neighbor 2.2.2.2\n",
            Vec::new(),
            &[("  neighbor 2.2.2.2", Some(&[0]))],
        ),
        (
            "two blocks down",
            &[Ordered, Unordered, KeyedStable],
            afi,
            "router bgp 1\n  address-family ipv4\n    network 1\n    network 2\n",
            Vec::new(),
            &[("    network 2", Some(&[0, 0]))],
        ),
        (
            "by the block's left-side path",
            &[Ordered, Unordered, KeyedStable],
            "hostname r1\nrouter bgp 1\n  neighbor 1.1.1.1\n",
            "router bgp 1\n  neighbor 1.1.1.1\n  neighbor 2.2.2.2\n",
            Vec::new(),
            &[("  neighbor 2.2.2.2", Some(&[1]))],
        ),
        (
            "under a leaf that becomes a block",
            &[Ordered, Unordered, KeyedStable],
            "vrf A\nhostname r1\n",
            "vrf A\n  rd 1:1\nhostname r1\n",
            Vec::new(),
            &[("  rd 1:1", Some(&[0]))],
        ),
        (
            "a new block in one insert",
            &[Ordered, Unordered],
            bgp,
            new_block,
            Vec::new(),
            &[("  vrf A", Some(&[0]))],
        ),
        (
            "a new block's lines in separate inserts",
            &[KeyedStable],
            bgp,
            new_block,
            Vec::new(),
            &[("    rd 1:1", None), ("  vrf A", Some(&[0]))],
        ),
        (
            "under an unordered override",
            &[Ordered, KeyedStable],
            "hostname r1\nrouter bgp 1\n  neighbor 1.1.1.1\n",
            "hostname r1\nrouter bgp 1\n  neighbor 2.2.2.2\n  neighbor 1.1.1.1\n",
            override_at_1,
            &[("  neighbor 2.2.2.2", Some(&[1]))],
        ),
    ];
    for (name, policies, left, right, overrides, expected) in cases {
        for &policy in policies {
            let options = with_policy(policy, overrides.clone());
            let diff =
                diff_documents(&parse_generic(left), &parse_generic(right), options).unwrap();
            let mut contexts = diff
                .edits
                .iter()
                .filter_map(|edit| match edit {
                    Edit::Insert {
                        context_path,
                        lines,
                        ..
                    } => Some((
                        lines[0].text.as_str(),
                        context_path.as_ref().map(|path| path.0.as_slice()),
                    )),
                    _ => None,
                })
                .collect::<Vec<_>>();
            contexts.sort();
            assert_eq!(contexts, expected, "{name} under {policy:?}");
        }
    }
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

fn findings_at(diff: &Diff, code: &str) -> Vec<Path> {
    diff.findings
        .iter()
        .filter(|finding| finding.code == code)
        .filter_map(|finding| finding.path.clone())
        .collect()
}

/// the policies whose findings are the same at the top level and inside a block.
const ORDER_POLICIES: [OrderPolicy; 2] = [OrderPolicy::Ordered, OrderPolicy::Unordered];

/// each case at the top level and inside a block, with the paths of the block's children.
fn at_both_depths(left: &str, right: &str) -> [(&'static str, String, String, Vec<usize>); 2] {
    let nested = |config: &str| -> String {
        std::iter::once("blk\n".to_string())
            .chain(config.lines().map(|line| format!(" {line}\n")))
            .collect()
    };
    [
        ("top level", left.to_string(), right.to_string(), Vec::new()),
        ("nested", nested(left), nested(right), vec![0]),
    ]
}

fn diff_generic(left: &str, right: &str, policy: OrderPolicy) -> Diff {
    diff_documents(
        &parse_generic(left),
        &parse_generic(right),
        with_policy(policy, Vec::new()),
    )
    .unwrap()
}

/// the cases of #177 where pairing is forced, and some more.
const FORCED: [(&str, &str, &str); 6] = [
    ("pure insert", "a\nx\nx\nb\n", "a\nx\nx\nb\nc\n"),
    ("pure delete", "a\nx\nx\nb\nc\n", "a\nx\nx\nb\n"),
    ("reorder", "a 1\nb 2\nc 3\nd 4\n", "d 4\nb 2\nc 3\na 1\n"),
    ("a changed line", "a 1\nb 2\n", "a 1\nb 3\n"),
    ("unique-key change in place", "r\n 1\ns\n", "r\n 2\ns\n"),
    ("identical repeats", "r\n 1\nr\n 1\n", "r\n 1\nr\n 1\ns\n"),
];

/// siblings paired with one of several candidates that share their key and differ, and the
/// index of each left sibling so paired.
const GUESSES: [(&str, &str, &str, &[usize]); 3] = [
    (
        "#177's third case",
        "r\n 1\nr\n 2\n",
        "r\n 3\nr\n 4\n",
        &[0, 1],
    ),
    (
        "differing blocks against a leaf",
        "r\n 1\nr\n 2\n",
        "r\n",
        &[0],
    ),
    (
        "a leaf against differing blocks",
        "r\n",
        "r\n 1\nr\n 2\n",
        &[0],
    ),
];

fn assert_forced_pairings_raise_no_finding(policy: OrderPolicy) {
    for (name, left, right) in FORCED {
        for (depth, left, right, _) in at_both_depths(left, right) {
            let diff = diff_generic(&left, &right, policy);
            for code in [
                crate::finding_code::AMBIGUOUS_KEY_MATCH,
                crate::finding_code::DIFF_UNRELIABLE_REGION,
            ] {
                assert_eq!(
                    findings_at(&diff, code),
                    Vec::<Path>::new(),
                    "{policy:?}, {name}, {depth}: {code}"
                );
            }
        }
    }
}

fn assert_guesses_are_flagged(policy: OrderPolicy) {
    for (name, left, right, flagged) in GUESSES {
        for (depth, left, right, prefix) in at_both_depths(left, right) {
            let diff = diff_generic(&left, &right, policy);
            let at = |index: &usize| Path([prefix.clone(), vec![*index]].concat());
            assert_eq!(
                findings_at(&diff, crate::finding_code::AMBIGUOUS_KEY_MATCH),
                flagged.iter().map(at).collect::<Vec<_>>(),
                "{policy:?}, {name}, {depth}"
            );
            assert_eq!(
                findings_at(&diff, crate::finding_code::DIFF_UNRELIABLE_REGION),
                Vec::<Path>::new(),
                "{policy:?}, {name}, {depth}"
            );
        }
    }
}

#[test]
fn a_forced_pairing_raises_neither_finding_at_any_depth_under_ordered_and_unordered() {
    for policy in ORDER_POLICIES {
        assert_forced_pairings_raise_no_finding(policy);
    }
}

#[test]
fn a_pick_among_differing_same_key_candidates_is_a_guess_at_any_depth_under_ordered_and_unordered()
{
    for policy in ORDER_POLICIES {
        assert_guesses_are_flagged(policy);
    }
}

/// keyed-stable pairs the top level and a block's children by different rules, so its
/// findings can differ between the two (docs/diff.md); in these cases they agree.
#[test]
fn keyed_stable_flags_the_forced_and_guessed_cases_alike_at_both_depths() {
    assert_forced_pairings_raise_no_finding(OrderPolicy::KeyedStable);
    assert_guesses_are_flagged(OrderPolicy::KeyedStable);
}

/// a line in a comment or literal region keys apart from a content line of the same text, so
/// the in-order rule leaves the two unpaired, and an `unordered` override on their run makes the
/// fallback pair them on their text.
#[test]
fn a_region_line_the_fallback_pairs_with_a_content_line_is_recorded_at_its_path_at_any_depth() {
    let banner = (
        parse_iosxe("hostname r1\nbanner motd ^C\nfoo bar\n^C\nntp server 1.1.1.1\n"),
        parse_iosxe("hostname r1\nfoo bar\nntp server 1.1.1.1\n"),
        vec![1],
        Path(vec![2]),
    );
    let comment = (
        parse_junos("system {\n    host-name r1;\n    /*\n    foo;\n    */\n    ntp;\n}\n"),
        parse_junos("system {\n    host-name r1;\n    foo;\n    ntp;\n}\n"),
        vec![0, 1],
        Path(vec![0, 2]),
    );
    for (left, right, prefix, paired) in [banner, comment] {
        let run_policy = |policy| {
            with_policy(
                OrderPolicy::Ordered,
                vec![OrderPolicyOverride {
                    context_prefix: prefix.clone(),
                    policy,
                }],
            )
        };
        let diff = diff_documents(&left, &right, run_policy(OrderPolicy::Unordered)).unwrap();
        assert_eq!(
            findings_at(&diff, crate::finding_code::DIFF_UNRELIABLE_REGION),
            vec![paired],
            "{prefix:?}"
        );
        let diff = diff_documents(&left, &right, run_policy(OrderPolicy::Ordered)).unwrap();
        assert_eq!(
            findings_at(&diff, crate::finding_code::DIFF_UNRELIABLE_REGION),
            Vec::<Path>::new(),
            "without the override nothing pairs them: {prefix:?}"
        );
    }
}

fn under_policy(policy: OrderPolicy) -> DiffOptions {
    DiffOptions::new(Vec::new()).with_order_policy(OrderPolicyConfig {
        default: policy,
        overrides: Vec::new(),
    })
}

/// each edit as its kind and its old and new lines' unindented texts, sorted.
fn edits_by_text(diff: &Diff) -> Vec<(&'static str, Vec<&str>, Vec<&str>)> {
    fn texts(lines: &[DiffLine]) -> Vec<&str> {
        let mut texts = lines
            .iter()
            .map(|line| line.text.trim())
            .collect::<Vec<_>>();
        texts.sort_unstable();
        texts
    }
    let mut edits = diff
        .edits
        .iter()
        .map(|edit| match edit {
            Edit::Insert { lines, .. } => ("insert", Vec::new(), texts(lines)),
            Edit::Delete { lines, .. } => ("delete", texts(lines), Vec::new()),
            Edit::Replace {
                old_lines,
                new_lines,
                ..
            } => ("replace", texts(old_lines), texts(new_lines)),
        })
        .collect::<Vec<_>>();
    edits.sort();
    edits
}

#[test]
fn set_policies_pair_siblings_alike_at_the_top_level_and_inside_a_block() {
    let wrap = |text: &str| {
        std::iter::once("w\n".to_string())
            .chain(text.lines().map(|line| format!("  {line}\n")))
            .collect::<String>()
    };
    let codes = |diff: &Diff| {
        diff.findings
            .iter()
            .map(|finding| finding.code.clone())
            .collect::<Vec<_>>()
    };
    let cases = [
        ("r\n 1\nr\nt\n", "t\nr\n 3\n"),
        ("r\n 1\nr\n 2\n", "r\n 3\nr\n 4\n"),
        ("t\n x\nu\n", "t\nu\n y\n"),
        ("t\n t\n t\n x\n1\nx\n3\nt\n", "1\nx\n3\nt\n"),
    ];
    for policy in [OrderPolicy::Unordered, OrderPolicy::KeyedStable] {
        for (a, b) in cases.into_iter().flat_map(|(a, b)| [(a, b), (b, a)]) {
            let top =
                diff_documents(&parse_generic(a), &parse_generic(b), under_policy(policy)).unwrap();
            let nested = diff_documents(
                &parse_generic(&wrap(a)),
                &parse_generic(&wrap(b)),
                under_policy(policy),
            )
            .unwrap();
            assert_eq!(
                edits_by_text(&top),
                edits_by_text(&nested),
                "{a:?} -> {b:?} under {policy:?}"
            );
            assert_eq!(
                codes(&top),
                codes(&nested),
                "{a:?} -> {b:?} under {policy:?}"
            );
        }
    }
}

#[test]
fn an_identical_leaf_pairs_before_a_block_of_its_key_under_set_policies() {
    let block_and_leaf = parse_generic("t\n t\n t\n x\n1\nx\n3\nt\n");
    let leaf = parse_generic("1\nx\n3\nt\n");
    for policy in [OrderPolicy::Unordered, OrderPolicy::KeyedStable] {
        for (a, b) in [(&block_and_leaf, &leaf), (&leaf, &block_and_leaf)] {
            let diff = diff_documents(a, b, under_policy(policy)).unwrap();
            let paths = diff
                .edits
                .iter()
                .flat_map(|edit| match edit {
                    Edit::Insert { lines, .. } | Edit::Delete { lines, .. } => lines.iter(),
                    Edit::Replace { .. } => panic!("unexpected replace under {policy:?}"),
                })
                .map(|line| line.path.0.clone())
                .collect::<Vec<_>>();
            assert_eq!(paths.len(), 4, "{policy:?}: {paths:?}");
            assert!(
                paths.iter().all(|path| path[0] == 0),
                "{policy:?}: {paths:?}"
            );
        }
    }
}

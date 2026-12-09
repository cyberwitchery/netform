use netform_dialects::fortios::parse as parse_fortios;
use netform_dialects::iosxe::parse as parse_iosxe;
use netform_dialects::iosxr::parse as parse_iosxr;
use netform_dialects::junos::parse as parse_junos;
use netform_diff::{
    Diff, DiffLine, DiffOptions, Edit, OrderPolicy, OrderPolicyConfig, OrderPolicyOverride,
    PlanAction, build_comparison_view, build_plan, diff_documents,
};
use netform_ir::{Path, parse_generic};

use crate::support::{edits_by_text, unreliable_regions, with_policy};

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

/// `config firewall policy` with one `edit ID` / `set action ACTION` entry per pair.
fn firewall_policies(entries: [(&str, &str); 2]) -> netform_ir::Document {
    let body = entries
        .iter()
        .map(|(id, action)| format!("    edit {id}\n        set action {action}\n    next\n"))
        .collect::<String>();
    parse_fortios(&format!("config firewall policy\n{body}end\n"))
}

#[test]
fn actions_swapped_between_fortios_policies_are_reported_under_every_policy() {
    let a = firewall_policies([("1", "accept"), ("2", "deny")]);
    let b = firewall_policies([("1", "deny"), ("2", "accept")]);

    for policy in [
        OrderPolicy::Ordered,
        OrderPolicy::Unordered,
        OrderPolicy::KeyedStable,
    ] {
        let diff = diff_documents(&a, &b, with_policy(policy, Vec::new())).unwrap();
        assert_eq!(
            edited_texts(&diff),
            [
                "        set action accept",
                "        set action accept",
                "        set action deny",
                "        set action deny",
            ],
            "{policy:?}: {:?}",
            diff.edits
        );
        if policy == OrderPolicy::Unordered {
            assert_eq!(diff.edits.len(), 4, "{:?}", diff.edits);
        }
    }
}

#[test]
fn reordered_fortios_policies_cancel_under_unordered_and_keyed_stable() {
    let a = firewall_policies([("1", "accept"), ("2", "deny")]);
    let b = firewall_policies([("2", "deny"), ("1", "accept")]);

    for policy in [OrderPolicy::Unordered, OrderPolicy::KeyedStable] {
        let diff = diff_documents(&a, &b, with_policy(policy, Vec::new())).unwrap();
        assert!(diff.edits.is_empty(), "{policy:?}: {:?}", diff.edits);
    }
}

#[test]
fn keyed_stable_cancels_reordered_siblings_per_dialect() {
    let customer = "route-policy CUSTOMER-IN\n  pass\nend-policy\n";
    let transit = "prefix-set TRANSIT-PFX\n  10.0.0.0/8 le 24\nend-set\n";
    let cases: [(&str, Parse, String, String); 3] = [
        (
            "junos",
            parse_junos,
            "interfaces {\n    ge-0/0/0 {\n        description \"uplink\";\n        mtu 9000;\n    }\n}\n".into(),
            "interfaces {\n    ge-0/0/0 {\n        mtu 9000;\n        description \"uplink\";\n    }\n}\n".into(),
        ),
        (
            "nxos",
            netform_dialects::nxos::parse,
            "interface Ethernet1/1\n  description uplink\n  mtu 9000\n".into(),
            "interface Ethernet1/1\n  mtu 9000\n  description uplink\n".into(),
        ),
        (
            "iosxr",
            parse_iosxr,
            format!("{customer}{transit}"),
            format!("{transit}{customer}"),
        ),
    ];
    for (name, parse, a, b) in &cases {
        let diff = diff_documents(
            &parse(a),
            &parse(b),
            with_policy(OrderPolicy::KeyedStable, Vec::new()),
        )
        .unwrap();
        assert!(!diff.has_changes, "{name}");
        assert!(diff.edits.is_empty(), "{name}: {:?}", diff.edits);
        assert!(diff.findings.is_empty(), "{name}: {:?}", diff.findings);
    }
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

/// each edit's kind and its lines' trimmed text, in diff order.
fn edit_sequence(diff: &Diff) -> Vec<(&'static str, Vec<&str>)> {
    fn texts(lines: &[DiffLine]) -> Vec<&str> {
        lines.iter().map(|line| line.text.trim()).collect()
    }
    diff.edits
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
        .collect()
}

/// [`edit_sequence`], sorted.
fn edit_shapes(diff: &Diff) -> Vec<(&'static str, Vec<&str>)> {
    let mut shapes = edit_sequence(diff);
    shapes.sort_unstable();
    shapes
}

const HOST: &str = "set system host-name edge-1";
const DOMAIN: &str = "set system domain-name example.com";

#[test]
fn a_root_level_reorder_is_drift_only_under_ordered() {
    let a = parse_junos(&format!("{HOST}\n{DOMAIN}\n"));
    let b = parse_junos(&format!("{DOMAIN}\n{HOST}\n"));

    let ordered = diff_documents(&a, &b, with_policy(OrderPolicy::Ordered, Vec::new())).unwrap();
    assert_eq!(
        edit_sequence(&ordered),
        [("insert", vec![DOMAIN]), ("delete", vec![DOMAIN])]
    );
    for policy in [OrderPolicy::Unordered, OrderPolicy::KeyedStable] {
        let diff = diff_documents(&a, &b, with_policy(policy, Vec::new())).unwrap();
        assert!(!diff.has_changes, "{policy:?}");
        assert!(diff.edits.is_empty(), "{policy:?}: {:?}", diff.edits);
        assert!(diff.findings.is_empty(), "{policy:?}: {:?}", diff.findings);
    }
}

#[test]
fn a_root_level_reorder_with_a_value_change_reports_only_the_change() {
    let changed = "set system host-name edge-2";
    let a = parse_junos(&format!("{HOST}\n{DOMAIN}\n"));
    let b = parse_junos(&format!("{DOMAIN}\n{changed}\n"));

    for (policy, expected) in [
        (
            OrderPolicy::Unordered,
            vec![("delete", vec![HOST]), ("insert", vec![changed])],
        ),
        (
            OrderPolicy::KeyedStable,
            vec![("replace", vec![HOST, changed])],
        ),
    ] {
        let diff = diff_documents(&a, &b, with_policy(policy, Vec::new())).unwrap();
        assert_eq!(edit_shapes(&diff), expected, "{policy:?}");
    }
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

fn under_policy(policy: OrderPolicy) -> DiffOptions {
    DiffOptions::new(Vec::new()).with_order_policy(OrderPolicyConfig {
        default: policy,
        overrides: Vec::new(),
    })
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

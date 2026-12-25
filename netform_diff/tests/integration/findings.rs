use netform_dialects::iosxe::parse as parse_iosxe;
use netform_dialects::junos::parse as parse_junos;
use netform_diff::{
    Diff, DiffOptions, OrderPolicy, OrderPolicyConfig, OrderPolicyOverride, diff_documents,
};
use netform_ir::{Path, parse_generic};

use crate::support::{edits_by_text, with_policy};

#[test]
fn identical_duplicate_lines_raise_no_finding() {
    let a = parse_generic("line\nline\nline\n");
    let b = parse_generic("line\nline\nline\n");

    let diff = diff_documents(&a, &b, DiffOptions::default()).unwrap();
    assert!(!diff.has_changes);
    assert!(diff.findings.is_empty(), "{:?}", diff.findings);
}

#[test]
fn a_replacement_sharing_no_line_raises_no_unreliable_region_finding() {
    let a = parse_generic("interface Ethernet1\n  description one\n");
    let b = parse_generic("router bgp 65000\n  neighbor 10.0.0.1 remote-as 65001\n");

    let diff = diff_documents(&a, &b, DiffOptions::default()).unwrap();
    let unreliable = diff
        .findings
        .iter()
        .filter(|f| f.code == netform_diff::finding_code::DIFF_UNRELIABLE_REGION)
        .map(|f| f.path.clone())
        .collect::<Vec<_>>();
    assert_eq!(unreliable, []);
}

#[test]
fn findings_are_sorted_by_message_then_path() {
    let a = parse_generic("  orphan\nr\n r\n  1\n r\n  2\nr\n 3\n");
    let b = parse_generic("  orphan\nr\n r\n  4\n r\n  5\nr\n 6\n");

    let diff = diff_documents(&a, &b, DiffOptions::default()).unwrap();
    let findings = diff
        .findings
        .iter()
        .map(|finding| {
            let path = finding.path.as_ref().expect("path").0.as_slice();
            let line = finding.span.as_ref().expect("span").line;
            (finding.code.as_str(), finding.message.as_str(), path, line)
        })
        .collect::<Vec<_>>();
    let guess = |path, line| {
        let message =
            "`r` was paired with one of several siblings that share its key; which one is a guess";
        (
            netform_diff::finding_code::AMBIGUOUS_KEY_MATCH,
            message,
            path,
            line,
        )
    };
    let orphan = |message| {
        let code = netform_diff::finding_code::UNKNOWN_UNPARSED_CONSTRUCT;
        (code, message, &[0][..], 1)
    };
    assert_eq!(
        findings,
        [
            guess(&[1][..], 2),
            guess(&[1, 0], 3),
            guess(&[1, 1], 5),
            guess(&[2], 7),
            orphan(
                "left parse uncertainty [orphan-indentation]: indented content line without an open parent block; line kept as-is"
            ),
            orphan(
                "right parse uncertainty [orphan-indentation]: indented content line without an open parent block; line kept as-is"
            ),
        ]
    );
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
        findings_at(&diff, netform_diff::finding_code::AMBIGUOUS_KEY_MATCH)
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
                netform_diff::finding_code::AMBIGUOUS_KEY_MATCH,
                netform_diff::finding_code::DIFF_UNRELIABLE_REGION,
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
                findings_at(&diff, netform_diff::finding_code::AMBIGUOUS_KEY_MATCH),
                flagged.iter().map(at).collect::<Vec<_>>(),
                "{policy:?}, {name}, {depth}"
            );
            assert_eq!(
                findings_at(&diff, netform_diff::finding_code::DIFF_UNRELIABLE_REGION),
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

#[test]
fn an_override_on_a_region_line_run_leaves_it_deleted_and_inserted_at_any_depth() {
    let banner = (
        parse_iosxe("hostname r1\nbanner motd ^C\nfoo bar\n^C\nntp server 1.1.1.1\n"),
        parse_iosxe("hostname r1\nfoo bar\nntp server 1.1.1.1\n"),
        vec![1],
        (
            "replace",
            vec!["^C", "banner motd ^C", "foo bar"],
            vec!["foo bar"],
        ),
    );
    let comment = (
        parse_junos("system {\n    host-name r1;\n    /*\n    foo;\n    */\n    ntp;\n}\n"),
        parse_junos("system {\n    host-name r1;\n    foo;\n    ntp;\n}\n"),
        vec![0, 1],
        ("replace", vec!["*/", "/*", "foo;"], vec!["foo;"]),
    );
    for (left, right, prefix, expected) in [banner, comment] {
        for policy in [OrderPolicy::Unordered, OrderPolicy::Ordered] {
            let options = with_policy(
                OrderPolicy::Ordered,
                vec![OrderPolicyOverride {
                    context_prefix: prefix.clone(),
                    policy,
                }],
            );
            let diff = diff_documents(&left, &right, options).unwrap();
            assert_eq!(
                edits_by_text(&diff),
                vec![expected.clone()],
                "{prefix:?} {policy:?}"
            );
            assert_eq!(
                findings_at(&diff, netform_diff::finding_code::DIFF_UNRELIABLE_REGION),
                Vec::<Path>::new(),
                "{prefix:?} {policy:?}"
            );
        }
    }
}

use netform_diff::{
    ColorChoice, Diff, DiffOptions, Edit, Finding, FindingLevel, diff_documents,
    format_markdown_report, format_unified_diff, format_unified_diff_with_color,
};
use netform_ir::parse_generic;

use crate::support::nested;

fn diff_generic(left: &str, right: &str) -> Diff {
    diff_documents(
        &parse_generic(left),
        &parse_generic(right),
        DiffOptions::default(),
    )
    .unwrap()
}

/// `report` with each key replaced by the text of the line it belongs to.
fn name_keys(diff: &Diff, report: &str) -> String {
    let lines = diff.edits.iter().flat_map(|edit| match edit {
        Edit::Insert { lines, .. } | Edit::Delete { lines, .. } => vec![lines],
        Edit::Replace {
            old_lines,
            new_lines,
            ..
        } => vec![old_lines, new_lines],
    });
    lines.flatten().fold(report.to_string(), |report, line| {
        let key = format!("{:#018x}", line.occurrence_key);
        report.replace(&key, &format!("({})", line.text.trim()))
    })
}

#[test]
fn a_markdown_report_shows_each_edit_up_to_the_line_limit() {
    let left = "hostname r1\nno ip http server\nno ip finger\nvlan 10\nmtu 1500\nvlan 20\n\
        ntp server a\nntp server b\nntp server c\nvlan 30\n\
        logging host a\nlogging host b\nlogging host c\nlogging host d\nvlan 40\n\
        snmp-server host a\nsnmp-server host b\nsnmp-server host c\n";
    let right = "  orphan\nalias a\nalias b\nalias c\nhostname r1\nvlan 10\n\
        mtu 9000\nclock source\nvlan 20\nvlan 30\n\
        logging host e\nlogging host f\nlogging host g\nvlan 40\n\
        snmp-server host d\n";
    let diff = diff_generic(left, right);
    let report = format_markdown_report(&diff, "left.cfg", "right.cfg", 2);
    assert_eq!(
        name_keys(&diff, &report),
        "\
# Config Diff Report

- Left: `left.cfg`
- Right: `right.cfg`

## Stats

- Inserts: 1 (4 lines)
- Deletes: 2 (5 lines)
- Replaces: 3 (8 -> 6 lines)

## Edits

1. Insert 4 line(s) at key (orphan)
   - `+` L1:   orphan
   - `+` L2: alias a
   - `+` ... and 2 more
2. Delete 2 line(s) at key (no ip http server)
   - `-` L2: no ip http server
   - `-` L3: no ip finger
3. Replace 1 line(s) at key (mtu 1500) with 2 line(s) at key (mtu 9000)
   - `-` L5: mtu **1500**
   - `+` L7: mtu **9000**
   - `+` L8: clock source
4. Delete 3 line(s) at key (ntp server a)
   - `-` L7: ntp server a
   - `-` L8: ntp server b
   - `-` ... and 1 more
5. Replace 4 line(s) at key (logging host a) with 3 line(s) at key (logging host e)
   - `-` L11: logging host **a**
   - `-` L12: logging host **b**
   - `-` ... and 2 more
   - `+` L11: logging host **e**
   - `+` L12: logging host **f**
   - `+` ... and 1 more
6. Replace 3 line(s) at key (snmp-server host a) with 1 line(s) at key (snmp-server host d)
   - `-` L16: snmp-server host **a**
   - `-` L17: snmp-server host b
   - `-` ... and 1 more
   - `+` L15: snmp-server host **d**

## Findings

- warning [unknown_unparsed_construct] (line 1): right parse uncertainty [orphan-indentation]: indented content line without an open parent block; line kept as-is
"
    );
}

#[test]
fn a_unified_report_styles_each_role_only_with_color() {
    let [bold, dimmed, cyan, yellow] = ["1", "2", "36", "33"];
    let [red, red_changed, green, green_changed] = ["31", "31;1;4", "32", "32;1;4"];
    let lines: &[&[(&str, &str)]] = &[
        &[(bold, "--- a")],
        &[(bold, "+++ b")],
        &[(cyan, "@@ insert 2 line(s) at key (orphan) @@")],
        &[(green, "+   orphan")],
        &[(dimmed, "+ ... and 1 more")],
        &[(cyan, "@@ delete 3 line(s) at key (ntp a) @@")],
        &[(red, "- ntp a")],
        &[(dimmed, "- ... and 2 more")],
        &[(
            cyan,
            "@@ replace 1 line(s) at key (mtu 1500) -> 2 line(s) at key (mtu 9000) @@",
        )],
        &[(red, "- "), (red, "mtu"), (red, " "), (red_changed, "1500")],
        &[
            (green, "+ "),
            (green, "mtu"),
            (green, " "),
            (green_changed, "9000"),
        ],
        &[(dimmed, "+ ... and 1 more")],
        &[],
        &[(
            yellow,
            "warning [unknown_unparsed_construct]: right parse uncertainty [orphan-indentation]: indented content line without an open parent block; line kept as-is",
        )],
    ];
    let render = |styled: bool| -> String {
        let piece = |&(style, text): &(&str, &str)| match styled {
            true => format!("\x1b[{style}m{text}\x1b[0m"),
            false => text.to_string(),
        };
        let line = |line: &&[(&str, &str)]| line.iter().map(piece).collect::<String>() + "\n";
        lines.iter().map(line).collect()
    };

    let diff = diff_generic(
        "vlan 10\nntp a\nntp b\nntp c\nvlan 20\nmtu 1500\n",
        "  orphan\nalias\nvlan 10\nvlan 20\nmtu 9000\nshutdown\n",
    );
    let with_color = |color| {
        let report = format_unified_diff_with_color(&diff, "a", "b", 1, color);
        name_keys(&diff, &report)
    };
    assert_eq!(with_color(ColorChoice::Never), render(false));
    assert_eq!(with_color(ColorChoice::Always), render(true));
    assert_eq!(
        format_unified_diff(&diff, "a", "b", 1),
        format_unified_diff_with_color(&diff, "a", "b", 1, ColorChoice::Always)
    );
}

#[test]
fn markdown_escapes_config_text_and_labels_and_unified_does_not() {
    let diff = diff_generic(
        "set mtu  1500\nvlan 10\nset banner *old* [x]\n",
        "set mtu 1500\nvlan 10\nset banner *new* [x]\nbanner motd *** <b>halt</b> `now`\n",
    );
    let report = format_markdown_report(&diff, "a`b.cfg", "`c.cfg", 10);
    assert_eq!(
        name_keys(&diff, &report),
        r"# Config Diff Report

- Left: ``a`b.cfg``
- Right: `` `c.cfg ``

## Stats

- Inserts: 0 (0 lines)
- Deletes: 0 (0 lines)
- Replaces: 2 (2 -> 3 lines)

## Edits

1. Replace 1 line(s) at key (set mtu  1500) with 1 line(s) at key (set mtu 1500)
   - `-` L1: set mtu`  `1500
   - `+` L1: set mtu` `1500
2. Replace 1 line(s) at key (set banner *old* [x]) with 2 line(s) at key (set banner *new* [x])
   - `-` L3: set banner **\*old\*** \[x\]
   - `+` L3: set banner **\*new\*** \[x\]
   - `+` L4: banner motd \*\*\* \<b>halt\</b> \`now\`
"
    );
    let report = format_unified_diff_with_color(&diff, "a`b.cfg", "`c.cfg", 10, ColorChoice::Never);
    assert_eq!(
        name_keys(&diff, &report),
        "\
--- a`b.cfg
+++ `c.cfg
@@ replace 1 line(s) at key (set mtu  1500) -> 1 line(s) at key (set mtu 1500) @@
- set mtu  1500
+ set mtu 1500
@@ replace 1 line(s) at key (set banner *old* [x]) -> 2 line(s) at key (set banner *new* [x]) @@
- set banner *old* [x]
+ set banner *new* [x]
+ banner motd *** <b>halt</b> `now`
"
    );
}

#[test]
fn markdown_nests_the_lines_of_an_edit_under_its_number() {
    let config =
        |lines: &str| -> String { (1..=100).map(|n| format!("vlan {n}\n{lines}")).collect() };
    let diff = diff_generic(&config("mtu 1500\n"), &config("mtu 9000\nshutdown\nexit\n"));
    let report = format_markdown_report(&diff, "a", "b", 2);
    let report = name_keys(&diff, &report);
    for (number, indent) in [(9, "   "), (10, "    "), (99, "    "), (100, "     ")] {
        let (old, new) = (2 * number, 4 * number - 2);
        let expected = format!(
            "\n{number}. Replace 1 line(s) at key (mtu 1500) with 3 line(s) at key (mtu 9000)\n\
             {indent}- `-` L{old}: mtu **1500**\n\
             {indent}- `+` L{new}: mtu **9000**\n\
             {indent}- `+` L{}: shutdown\n\
             {indent}- `+` ... and 1 more\n",
            new + 1
        );
        assert!(report.contains(&expected), "{expected}\nnot in\n{report}");
    }
}

#[test]
fn a_report_without_edits_says_whether_there_are_changes() {
    let finding = "[diff_unreliable_region]";
    let message = "left document nests deeper than 127 levels under `level126`; those lines were compared as a whole and";
    for (depth, right, markdown, unified) in [
        (1, "a", "No changes detected.\n".to_string(), String::new()),
        (
            127,
            "a",
            format!(
                "No changes detected.\n\n## Findings\n\n- info {finding} (line 127): {message} match\n"
            ),
            String::new(),
        ),
        (
            127,
            "b",
            format!(
                "Changes were found that no edit shows; see Findings.\n\n## Findings\n\n- warning {finding} (line 127): {message} differ\n"
            ),
            format!("--- a\n+++ b\n\nwarning {finding}: {message} differ\n"),
        ),
    ] {
        let diff = diff_generic(&nested(depth, &["a"]), &nested(depth, &[right]));
        assert_eq!(
            format_markdown_report(&diff, "a", "b", 10),
            format!(
                "# Config Diff Report\n\n- Left: `a`\n- Right: `b`\n\n## Stats\n\n\
                 - Inserts: 0 (0 lines)\n- Deletes: 0 (0 lines)\n- Replaces: 0 (0 -> 0 lines)\n\n\
                 ## Edits\n\n{markdown}"
            )
        );
        assert_eq!(
            format_unified_diff_with_color(&diff, "a", "b", 10, ColorChoice::Never),
            unified
        );
        assert_eq!(
            format_unified_diff(&diff, "a", "b", 10).is_empty(),
            unified.is_empty()
        );
    }
}

/// a diff of two configs has a key for every edit and a line for every finding.
#[test]
fn an_edit_without_a_key_and_a_finding_without_a_line_are_shown() {
    let finding = |level, code: &str, message: &str| Finding {
        code: code.to_string(),
        level,
        message: message.to_string(),
        path: None,
        span: None,
    };
    let diff = Diff {
        edits: vec![
            Edit::Insert {
                at_key: None,
                left_anchor: None,
                right_anchor: None,
                context_path: None,
                lines: Vec::new(),
            },
            Edit::Delete {
                at_key: Some(42),
                left_anchor: None,
                right_anchor: None,
                lines: Vec::new(),
            },
        ],
        findings: vec![
            finding(FindingLevel::Warning, "missing_anchor", "no anchor"),
            finding(FindingLevel::Info, "ambiguous_key_match", "a guess"),
        ],
        ..Diff::default()
    };
    let markdown = format_markdown_report(&diff, "a", "b", 10);
    let (_, edits) = markdown.split_once("## Edits\n\n").unwrap();
    assert_eq!(
        edits,
        r"1. Insert 0 line(s) at key \<unknown>
2. Delete 0 line(s) at key 0x000000000000002a

## Findings

- warning [missing_anchor]: no anchor
- info [ambiguous_key_match]: a guess
"
    );
    assert_eq!(
        format_unified_diff_with_color(&diff, "a", "b", 10, ColorChoice::Never),
        "\
--- a
+++ b
@@ insert 0 line(s) at key <unknown> @@
@@ delete 0 line(s) at key 0x000000000000002a @@

warning [missing_anchor]: no anchor
info [ambiguous_key_match]: a guess
"
    );
}

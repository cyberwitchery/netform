use std::fs;
use std::path::Path;

use netform_diff::{
    Diff, DiffOptions, Edit, NormalizationStep, OrderPolicy, OrderPolicyConfig, diff_documents,
};
use serde_json::Value;

#[derive(serde::Deserialize)]
struct Fixture {
    name: String,
    #[serde(default = "generic")]
    dialect: String,
    intended: String,
    actual: String,
    normalization_steps: Vec<NormalizationStep>,
    order_policy: OrderPolicyConfig,
    expected: Expected,
}

#[derive(serde::Deserialize)]
struct Expected {
    has_changes: bool,
    edits: Value,
    finding_codes: Vec<String>,
}

fn generic() -> String {
    netform_dialects::GENERIC.name.to_string()
}

fn fixtures() -> Vec<Fixture> {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures");
    let mut paths = fs::read_dir(fixtures)
        .expect("read fixtures")
        .map(|entry| entry.expect("fixture entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect::<Vec<_>>();
    paths.sort();
    assert!(!paths.is_empty(), "no fixtures found");
    paths
        .iter()
        .map(|path| {
            serde_json::from_str(&fs::read_to_string(path).expect("read fixture"))
                .unwrap_or_else(|err| panic!("{}: {err}", path.display()))
        })
        .collect()
}

#[test]
fn every_fixture_replays_to_its_expected_diff() {
    for fixture in fixtures() {
        let parse = netform_dialects::find(&fixture.dialect)
            .unwrap_or_else(|| panic!("{}: unknown dialect {}", fixture.name, fixture.dialect))
            .parse;
        let options =
            DiffOptions::new(fixture.normalization_steps).with_order_policy(fixture.order_policy);
        let diff = diff_documents(&parse(&fixture.intended), &parse(&fixture.actual), options)
            .unwrap_or_else(|err| panic!("{}: {err}", fixture.name));

        let edits = serde_json::to_value(&diff.edits).expect("serialize edits");
        let finding_codes = diff
            .findings
            .iter()
            .map(|finding| finding.code.clone())
            .collect::<Vec<_>>();
        assert_eq!(
            diff.has_changes, fixture.expected.has_changes,
            "{}: has_changes",
            fixture.name
        );
        assert!(
            edits == fixture.expected.edits,
            "{}: edits differ, got:\n{}",
            fixture.name,
            serde_json::to_string_pretty(&diff.edits).expect("serialize edits")
        );
        assert_eq!(
            finding_codes, fixture.expected.finding_codes,
            "{}: finding codes",
            fixture.name
        );
    }
}

/// each changed line as (kind, text), sorted, with deletes and inserts swapped if `flip`.
fn changed_lines(diff: &Diff, flip: bool) -> Vec<(&'static str, &str)> {
    let (delete, insert) = if flip {
        ("insert", "delete")
    } else {
        ("delete", "insert")
    };
    let mut lines = diff
        .edits
        .iter()
        .flat_map(|edit| {
            let (kind, lines) = match edit {
                Edit::Insert { lines, .. } => (insert, lines.iter().collect::<Vec<_>>()),
                Edit::Delete { lines, .. } => (delete, lines.iter().collect()),
                Edit::Replace {
                    old_lines,
                    new_lines,
                    ..
                } => ("replace", old_lines.iter().chain(new_lines).collect()),
            };
            lines
                .into_iter()
                .map(move |line| (kind, line.text.as_str()))
        })
        .collect::<Vec<_>>();
    lines.sort_unstable();
    lines
}

#[test]
fn every_fixture_pairs_the_same_siblings_under_ordered_whichever_file_comes_first() {
    for fixture in fixtures() {
        let parse = netform_dialects::find(&fixture.dialect)
            .unwrap_or_else(|| panic!("{}: unknown dialect {}", fixture.name, fixture.dialect))
            .parse;
        let options =
            DiffOptions::new(fixture.normalization_steps).with_order_policy(OrderPolicyConfig {
                default: OrderPolicy::Ordered,
                overrides: Vec::new(),
            });
        let (intended, actual) = (parse(&fixture.intended), parse(&fixture.actual));
        let forward = diff_documents(&intended, &actual, options.clone()).expect("diff");
        let backward = diff_documents(&actual, &intended, options).expect("diff");
        assert_eq!(
            changed_lines(&forward, false),
            changed_lines(&backward, true),
            "{}",
            fixture.name
        );
    }
}

#[test]
fn every_fixture_pairs_the_same_siblings_under_set_policies_whichever_file_comes_first() {
    let codes = |diff: &Diff| {
        let mut codes = diff
            .findings
            .iter()
            .map(|finding| finding.code.clone())
            .collect::<Vec<_>>();
        codes.sort_unstable();
        codes
    };
    for fixture in fixtures() {
        let parse = netform_dialects::find(&fixture.dialect)
            .unwrap_or_else(|| panic!("{}: unknown dialect {}", fixture.name, fixture.dialect))
            .parse;
        let (intended, actual) = (parse(&fixture.intended), parse(&fixture.actual));
        for policy in [OrderPolicy::Unordered, OrderPolicy::KeyedStable] {
            let options = DiffOptions::new(fixture.normalization_steps.clone()).with_order_policy(
                OrderPolicyConfig {
                    default: policy,
                    overrides: Vec::new(),
                },
            );
            let forward = diff_documents(&intended, &actual, options.clone()).expect("diff");
            let backward = diff_documents(&actual, &intended, options).expect("diff");
            assert_eq!(
                changed_lines(&forward, false),
                changed_lines(&backward, true),
                "{} under {policy:?}",
                fixture.name
            );
            assert_eq!(
                codes(&forward),
                codes(&backward),
                "{} under {policy:?}",
                fixture.name
            );
        }
    }
}

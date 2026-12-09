use netform_diff::{
    Diff, DiffLine, DiffOptions, Edit, NormalizationStep, OrderPolicy, OrderPolicyConfig,
    OrderPolicyOverride, finding_code,
};
use netform_ir::Path;

pub fn ignore_comments() -> DiffOptions {
    DiffOptions::new(vec![NormalizationStep::IgnoreComments])
}

pub fn keyed_stable() -> DiffOptions {
    DiffOptions::default().with_order_policy(OrderPolicyConfig {
        default: OrderPolicy::KeyedStable,
        overrides: Vec::new(),
    })
}

pub fn generic() -> String {
    netform_dialects::GENERIC.name.to_string()
}

/// `leaves` under `depth` nested blocks.
pub fn nested(depth: usize, leaves: &[&str]) -> String {
    let headers = (0..depth).map(|level| format!("{}level{level}\n", " ".repeat(level)));
    let leaves = leaves
        .iter()
        .map(|leaf| format!("{}{leaf}\n", " ".repeat(depth)));
    headers.chain(leaves).collect()
}

pub fn edit_texts(diff: &Diff) -> Vec<String> {
    let mut out = Vec::new();
    for edit in &diff.edits {
        match edit {
            Edit::Insert { lines, .. } | Edit::Delete { lines, .. } => {
                out.extend(lines.iter().map(|line| line.text.clone()));
            }
            Edit::Replace {
                old_lines,
                new_lines,
                ..
            } => {
                out.extend(old_lines.iter().map(|line| line.text.clone()));
                out.extend(new_lines.iter().map(|line| line.text.clone()));
            }
        }
    }
    out
}

pub fn edit_paths(diff: &Diff) -> Vec<Path> {
    let mut out = Vec::new();
    for edit in &diff.edits {
        match edit {
            Edit::Insert { lines, .. } | Edit::Delete { lines, .. } => {
                out.extend(lines.iter().map(|line| line.path.clone()));
            }
            Edit::Replace {
                old_lines,
                new_lines,
                ..
            } => {
                out.extend(old_lines.iter().map(|line| line.path.clone()));
                out.extend(new_lines.iter().map(|line| line.path.clone()));
            }
        }
    }
    out
}

pub fn with_policy(policy: OrderPolicy, overrides: Vec<OrderPolicyOverride>) -> DiffOptions {
    DiffOptions::default().with_order_policy(OrderPolicyConfig {
        default: policy,
        overrides,
    })
}

pub fn unreliable_regions(diff: &Diff) -> Vec<Path> {
    diff.findings
        .iter()
        .filter(|finding| finding.code == finding_code::DIFF_UNRELIABLE_REGION)
        .filter_map(|finding| finding.path.clone())
        .collect()
}

/// each edit as its kind and its old and new lines' unindented texts, sorted.
pub fn edits_by_text(diff: &Diff) -> Vec<(&'static str, Vec<&str>, Vec<&str>)> {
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

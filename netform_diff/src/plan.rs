use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use netform_ir::Path;

use crate::findings::RIGHT_TRUNCATION;
use crate::flatten::MAX_NESTING_DEPTH;
use crate::model::{
    Diff, DiffLine, Edit, EditAnchor, Finding, FindingLevel, Plan, PlanAction, PlanFinding,
    PlanLineEdit, PlanLineEditKind, finding_code,
};
use crate::util::{parent_path, path_starts_with};

/// convert a [`Diff`] into a transport-neutral action plan.
///
/// every `context_path` and `target_path` in the plan names a node of the
/// original left-hand document, the one the plan is applied to, and actions
/// come deepest first. lines nested too deep to diff line by line get no
/// action: each block whose such lines differ is reported as a
/// `diff_unreliable_region` finding instead.
pub fn build_plan(diff: &Diff) -> Plan {
    let mut lines = PlanLines::default();
    let mut findings = diff
        .findings
        .iter()
        .filter_map(truncation_finding)
        .collect::<Vec<_>>();
    for (order, edit) in diff.edits.iter().enumerate() {
        lines.add(order, edit, &mut findings);
    }
    let actions = lines.into_actions(&mut findings);

    Plan {
        version: "v1".to_string(),
        actions,
        findings,
    }
}

/// the plan's finding for a diff finding on a truncated block whose lines differ.
///
/// a right-side block has no left-side path, so its finding has none.
fn truncation_finding(finding: &Finding) -> Option<PlanFinding> {
    let path = finding.path.as_ref()?;
    let truncated = finding.code == finding_code::DIFF_UNRELIABLE_REGION
        && finding.level == FindingLevel::Warning
        && path.0.len() == MAX_NESTING_DEPTH - 1;
    let left = !finding.message.starts_with(RIGHT_TRUNCATION);
    truncated.then(|| PlanFinding {
        code: finding.code.clone(),
        message: format!("{}; the plan cannot show them", finding.message),
        level: Some(FindingLevel::Warning),
        path: left.then(|| path.clone()),
        span: left.then(|| finding.span.clone()).flatten(),
    })
}

fn missing_anchor_finding(edit_kind: &str, anchor_side: &str) -> PlanFinding {
    PlanFinding {
        code: finding_code::MISSING_ANCHOR.to_string(),
        message: format!(
            "cannot create plan action for {edit_kind} edit without {anchor_side} anchor"
        ),
        level: Some(FindingLevel::Warning),
        path: None,
        span: None,
    }
}

/// where an inserted line goes unless it sits inside another inserted line.
#[derive(Clone)]
enum Destination {
    /// under this left-side context, or nowhere when the context has no left-side counterpart.
    Context(Option<Path>),
    /// into the intended lines of the `replace_block` action at this index.
    Block(usize),
}

struct Placed<'a> {
    order: usize,
    line: &'a DiffLine,
}

struct ReplacedLine<'a> {
    order: usize,
    left: &'a Path,
    context: Path,
    new_text: &'a str,
}

struct Block<'a> {
    order: usize,
    target: &'a EditAnchor,
    intended_lines: Vec<String>,
}

#[derive(Default)]
struct ContextEdits<'a> {
    order: usize,
    deleted: Vec<Vec<&'a DiffLine>>,
    replaced: Vec<(&'a Path, &'a str)>,
    inserted: Vec<Vec<&'a DiffLine>>,
}

#[derive(Default)]
struct Contexts<'a> {
    entries: Vec<(Path, ContextEdits<'a>)>,
    index: HashMap<Path, usize>,
}

impl<'a> Contexts<'a> {
    fn at(&mut self, path: Path, order: usize) -> &mut ContextEdits<'a> {
        let index = match self.index.get(&path) {
            Some(&index) => index,
            None => {
                self.index.insert(path.clone(), self.entries.len());
                self.entries.push((
                    path,
                    ContextEdits {
                        order,
                        ..Default::default()
                    },
                ));
                self.entries.len() - 1
            }
        };
        let edits = &mut self.entries[index].1;
        edits.order = edits.order.min(order);
        edits
    }
}

#[derive(Default)]
struct PlanLines<'a> {
    deleted: Vec<Placed<'a>>,
    replaced: Vec<ReplacedLine<'a>>,
    inserted: Vec<(Placed<'a>, Destination)>,
    blocks: Vec<Block<'a>>,
}

impl<'a> PlanLines<'a> {
    fn add(&mut self, order: usize, edit: &'a Edit, findings: &mut Vec<PlanFinding>) {
        match edit {
            Edit::Replace {
                left_anchor,
                old_lines,
                new_lines,
                ..
            } => {
                let Some(anchor) = left_anchor else {
                    findings.push(missing_anchor_finding("replace", "left"));
                    return;
                };
                let context = parent_path(&anchor.path);
                if let ([_], [new_line]) = (old_lines.as_slice(), new_lines.as_slice()) {
                    self.replaced.push(ReplacedLine {
                        order,
                        left: &anchor.path,
                        context,
                        new_text: &new_line.text,
                    });
                } else if old_lines
                    .iter()
                    .all(|line| path_starts_with(&line.path.0, &anchor.path.0))
                {
                    self.blocks.push(Block {
                        order,
                        target: anchor,
                        intended_lines: Vec::new(),
                    });
                    let block = Destination::Block(self.blocks.len() - 1);
                    self.insert(order, new_lines, block);
                } else {
                    self.delete(order, old_lines);
                    self.insert(order, new_lines, Destination::Context(Some(context)));
                }
            }
            Edit::Insert {
                right_anchor,
                context_path,
                lines,
                ..
            } => {
                if right_anchor.is_none() {
                    findings.push(missing_anchor_finding("insert", "right"));
                    return;
                }
                self.insert(order, lines, Destination::Context(context_path.clone()));
            }
            Edit::Delete {
                left_anchor, lines, ..
            } => {
                if left_anchor.is_some() {
                    self.delete(order, lines);
                } else {
                    findings.push(missing_anchor_finding("delete", "left"));
                }
            }
        }
    }

    fn delete(&mut self, order: usize, lines: &'a [DiffLine]) {
        self.deleted
            .extend(lines.iter().map(|line| Placed { order, line }));
    }

    /// records `lines`, whose first line sits directly under the context `destination` names.
    fn insert(&mut self, order: usize, lines: &'a [DiffLine], destination: Destination) {
        let Some(first) = lines.first() else {
            return;
        };
        let level = parent_path(&first.path);
        for line in lines {
            let destination = if parent_path(&line.path) == level {
                destination.clone()
            } else {
                Destination::Context(None)
            };
            self.inserted.push((Placed { order, line }, destination));
        }
    }

    fn into_actions(self, findings: &mut Vec<PlanFinding>) -> Vec<PlanAction> {
        let block_targets = self
            .blocks
            .iter()
            .map(|block| block.target.path.0.as_slice())
            .collect::<HashSet<_>>();
        let deleted = self
            .deleted
            .into_iter()
            .filter(|placed| {
                let path = &placed.line.path.0;
                !(0..=path.len()).any(|len| block_targets.contains(&path[..len]))
            })
            .map(|placed| (placed, ()))
            .collect();
        let mut blocks = self.blocks;
        let mut contexts = Contexts::default();

        for (order, fragment, ()) in subtrees(deleted) {
            let context = parent_path(&fragment[0].path);
            contexts.at(context, order).deleted.push(fragment);
        }
        for replaced in self.replaced {
            contexts
                .at(replaced.context, replaced.order)
                .replaced
                .push((replaced.left, replaced.new_text));
        }
        for (order, fragment, destination) in subtrees(self.inserted) {
            match destination {
                Destination::Context(Some(context)) => {
                    contexts.at(context, order).inserted.push(fragment);
                }
                Destination::Block(index) => blocks[index]
                    .intended_lines
                    .extend(fragment.iter().map(|line| line.text.clone())),
                Destination::Context(None) => {
                    findings.push(missing_anchor_finding("insert", "left"));
                }
            }
        }

        let mut actions = blocks
            .into_iter()
            .map(|block| {
                (
                    block.order,
                    PlanAction::ReplaceBlock {
                        target_path: block.target.path.clone(),
                        target_span: block.target.span.clone(),
                        intended_lines: block.intended_lines,
                    },
                )
            })
            .chain(contexts.entries.into_iter().map(|(context_path, edits)| {
                (
                    edits.order,
                    PlanAction::ApplyLineEditsUnderContext {
                        context_path,
                        line_edits: edits.into_line_edits(),
                    },
                )
            }))
            .collect::<Vec<_>>();
        actions.sort_by_key(|(order, action)| {
            let depth = match action {
                PlanAction::ReplaceBlock { target_path, .. } => target_path.0.len(),
                PlanAction::ApplyLineEditsUnderContext { context_path, .. } => context_path.0.len(),
            };
            (Reverse(depth), *order)
        });
        actions.into_iter().map(|(_, action)| action).collect()
    }
}

impl ContextEdits<'_> {
    /// deletes, then replaces, then inserts, each subtree whole and in document order.
    fn into_line_edits(mut self) -> Vec<PlanLineEdit> {
        self.deleted.sort_by(|a, b| a[0].path.0.cmp(&b[0].path.0));
        self.replaced.sort_by(|a, b| a.0.0.cmp(&b.0.0));
        self.inserted.sort_by(|a, b| a[0].path.0.cmp(&b[0].path.0));

        let line_edit = |kind: PlanLineEditKind, text: &str| PlanLineEdit {
            kind,
            text: text.to_string(),
        };
        let deleted = self
            .deleted
            .iter()
            .flatten()
            .map(|line| line_edit(PlanLineEditKind::Delete, &line.text));
        let replaced = self
            .replaced
            .iter()
            .map(|(_, text)| line_edit(PlanLineEditKind::Replace, text));
        let inserted = self
            .inserted
            .iter()
            .flatten()
            .map(|line| line_edit(PlanLineEditKind::Insert, &line.text));
        deleted.chain(replaced).chain(inserted).collect()
    }
}

/// splits lines into subtrees in document order, each a line whose parent is not among `lines`
/// followed by its descendants, with the earliest order among them and the root's tag.
fn subtrees<'a, T>(mut lines: Vec<(Placed<'a>, T)>) -> Vec<(usize, Vec<&'a DiffLine>, T)> {
    lines.sort_by(|a, b| a.0.line.path.0.cmp(&b.0.line.path.0));
    let members = lines
        .iter()
        .map(|(placed, _)| placed.line.path.clone())
        .collect::<HashSet<_>>();

    let mut out: Vec<(usize, Vec<&'a DiffLine>, T)> = Vec::new();
    for (placed, tag) in lines {
        let line = placed.line;
        match out.last_mut() {
            Some((order, fragment, _))
                if members.contains(&parent_path(&line.path))
                    && path_starts_with(&line.path.0, &fragment[0].path.0) =>
            {
                *order = (*order).min(placed.order);
                fragment.push(line);
            }
            _ => out.push((placed.order, vec![line], tag)),
        }
    }
    out
}

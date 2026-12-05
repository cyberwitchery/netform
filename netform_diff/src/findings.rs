use std::collections::{HashMap, HashSet};

use netform_ir::{Document, Path, Span};

use crate::engine::DiffComputation;
use crate::flatten::{Cut, MAX_NESTING_DEPTH};
use crate::model::{
    ComparisonView, DiffLine, Edit, EditAnchor, Finding, FindingLevel, finding_code,
};

#[derive(Debug)]
pub(crate) struct DiffContext {
    a_span_line_first_index: HashMap<usize, usize>,
    b_span_line_first_index: HashMap<usize, usize>,
}

impl DiffContext {
    pub(crate) fn from_views(a: &ComparisonView, b: &ComparisonView) -> Self {
        let first_index = |view: &ComparisonView| {
            let mut index: HashMap<usize, usize> = HashMap::new();
            for (idx, line) in view.lines.iter().enumerate() {
                index.entry(line.span.line).or_insert(idx);
            }
            index
        };
        Self {
            a_span_line_first_index: first_index(a),
            b_span_line_first_index: first_index(b),
        }
    }
}

/// a block whose children the view leaves out, and whether they differ from the other side's.
#[derive(Debug)]
pub(crate) struct TruncatedRegion {
    side: &'static str,
    header: String,
    path: Path,
    span: Span,
    pub(crate) differs: bool,
}

/// one side of a diff whose view has cut blocks.
pub(crate) struct CutSide<'a> {
    pub(crate) view: &'a ComparisonView,
    pub(crate) cuts: &'a [Cut],
}

/// takes the hidden lines of both sides' cut blocks out of `edits`, and reports each cut block
/// once: a left one with the right one the engine paired it with, then each right one paired with
/// none. a block differs when its hidden line, or its partner's, was in an edit.
pub(crate) fn truncated_regions(
    edits: &mut Vec<Edit>,
    left: CutSide<'_>,
    right: CutSide<'_>,
    cut_pairs: &[(Path, Path)],
) -> Vec<TruncatedRegion> {
    if left.cuts.is_empty() && right.cuts.is_empty() {
        return Vec::new();
    }
    let by_path = |side: &CutSide<'_>, line: fn(&Cut) -> usize| {
        side.cuts
            .iter()
            .enumerate()
            .map(|(index, cut)| (side.view.lines[line(cut)].path.clone(), index))
            .collect::<HashMap<_, _>>()
    };
    let hidden = (
        by_path(&left, |cut| cut.hidden),
        by_path(&right, |cut| cut.hidden),
    );
    let mut seen = (HashSet::new(), HashSet::new());
    *edits = std::mem::take(edits)
        .into_iter()
        .filter_map(|edit| without_hidden(edit, (&hidden.0, &hidden.1), &mut seen))
        .collect();

    let right_headers = by_path(&right, |cut| cut.header);
    let partners = cut_pairs
        .iter()
        .filter_map(|(left, right)| Some((left, *right_headers.get(right)?)))
        .collect::<HashMap<_, _>>();
    let region = |side, cut: &Cut, view: &ComparisonView, differs| {
        let header = &view.lines[cut.header];
        TruncatedRegion {
            side,
            header: header.original.trim().to_string(),
            path: header.path.clone(),
            span: header.span.clone(),
            differs,
        }
    };
    let mut paired = HashSet::new();
    let mut regions = Vec::new();
    for (index, cut) in left.cuts.iter().enumerate() {
        let partner = partners.get(&left.view.lines[cut.header].path).copied();
        paired.extend(partner);
        let differs =
            seen.0.contains(&index) || partner.is_some_and(|partner| seen.1.contains(&partner));
        regions.push(region("left", cut, left.view, differs));
    }
    for (index, cut) in right.cuts.iter().enumerate() {
        if !paired.contains(&index) && seen.1.contains(&index) {
            regions.push(region("right", cut, right.view, true));
        }
    }
    regions
}

/// `edit` without the hidden lines in `hidden`, recording the cut each belongs to in `seen`, or
/// `None` when it had no other lines.
fn without_hidden(
    edit: Edit,
    hidden: (&HashMap<Path, usize>, &HashMap<Path, usize>),
    seen: &mut (HashSet<usize>, HashSet<usize>),
) -> Option<Edit> {
    let strip =
        |lines: &mut Vec<DiffLine>, hidden: &HashMap<Path, usize>, seen: &mut HashSet<usize>| {
            let before = lines.len();
            lines.retain(|line| match hidden.get(&line.path) {
                Some(&cut) => {
                    seen.insert(cut);
                    false
                }
                None => true,
            });
            lines.len() != before
        };
    let first = |lines: &[DiffLine]| {
        lines.first().map(|line| {
            let anchor = EditAnchor {
                path: line.path.clone(),
                span: line.span.clone(),
            };
            (line.occurrence_key, anchor)
        })
    };
    match edit {
        Edit::Delete {
            right_anchor,
            mut lines,
            ..
        } => {
            strip(&mut lines, hidden.0, &mut seen.0);
            let (at_key, left_anchor) = first(&lines)?;
            Some(Edit::Delete {
                at_key: Some(at_key),
                left_anchor: Some(left_anchor),
                right_anchor,
                lines,
            })
        }
        Edit::Insert {
            left_anchor,
            context_path,
            mut lines,
            ..
        } => {
            strip(&mut lines, hidden.1, &mut seen.1);
            let (at_key, right_anchor) = first(&lines)?;
            Some(Edit::Insert {
                at_key: Some(at_key),
                left_anchor,
                right_anchor: Some(right_anchor),
                context_path,
                lines,
            })
        }
        Edit::Replace {
            old_at_key,
            new_at_key,
            left_anchor,
            right_anchor,
            mut old_lines,
            mut new_lines,
        } => {
            let stripped = strip(&mut old_lines, hidden.0, &mut seen.0)
                | strip(&mut new_lines, hidden.1, &mut seen.1);
            if !stripped {
                return Some(Edit::Replace {
                    old_at_key,
                    new_at_key,
                    left_anchor,
                    right_anchor,
                    old_lines,
                    new_lines,
                });
            }
            match (first(&old_lines), first(&new_lines)) {
                (None, None) => None,
                (Some((at_key, left_anchor)), None) => Some(Edit::Delete {
                    at_key: Some(at_key),
                    left_anchor: Some(left_anchor),
                    right_anchor: None,
                    lines: old_lines,
                }),
                (None, Some((at_key, right_anchor))) => Some(Edit::Insert {
                    at_key: Some(at_key),
                    left_anchor: None,
                    right_anchor: Some(right_anchor),
                    context_path: None,
                    lines: new_lines,
                }),
                (Some((old_at_key, left_anchor)), Some((new_at_key, right_anchor))) => {
                    Some(Edit::Replace {
                        old_at_key: Some(old_at_key),
                        new_at_key: Some(new_at_key),
                        left_anchor: Some(left_anchor),
                        right_anchor: Some(right_anchor),
                        old_lines,
                        new_lines,
                    })
                }
            }
        }
    }
}

pub(crate) fn collect_findings(
    a_doc: &Document,
    b_doc: &Document,
    a_view: &ComparisonView,
    b_view: &ComparisonView,
    ctx: &DiffContext,
    computation: &DiffComputation,
    truncated: &[TruncatedRegion],
) -> Vec<Finding> {
    let mut findings = Vec::new();
    collect_parse_findings(
        a_doc,
        a_view,
        "left",
        &ctx.a_span_line_first_index,
        &mut findings,
    );
    collect_parse_findings(
        b_doc,
        b_view,
        "right",
        &ctx.b_span_line_first_index,
        &mut findings,
    );
    collect_ambiguity_findings(a_view, &computation.guessed_pairs, &mut findings);
    collect_fallback_alignment_findings(&computation.fallback_contexts, &mut findings);
    collect_truncation_findings(truncated, &mut findings);
    findings.sort_by(|a, b| {
        let ap = a.path.as_ref().map(|p| p.0.as_slice()).unwrap_or(&[]);
        let bp = b.path.as_ref().map(|p| p.0.as_slice()).unwrap_or(&[]);
        (a.message.as_str(), ap).cmp(&(b.message.as_str(), bp))
    });
    findings
}

fn collect_parse_findings(
    doc: &Document,
    view: &ComparisonView,
    side: &str,
    span_line_first_index: &HashMap<usize, usize>,
    out: &mut Vec<Finding>,
) {
    for pf in &doc.metadata.parse_findings {
        let matched_path = span_line_first_index
            .get(&pf.span.line)
            .and_then(|&idx| view.lines.get(idx))
            .map(|line| line.path.clone());
        out.push(Finding {
            code: finding_code::UNKNOWN_UNPARSED_CONSTRUCT.to_string(),
            level: FindingLevel::Warning,
            message: format!("{side} parse uncertainty [{}]: {}", pf.code, pf.message),
            path: matched_path,
            span: Some(pf.span.clone()),
        });
    }
}

/// one warning for each left sibling the engine paired with one of several candidates
/// sharing its key, at its path.
fn collect_ambiguity_findings(a_view: &ComparisonView, guessed: &[Path], out: &mut Vec<Finding>) {
    if guessed.is_empty() {
        return;
    }
    let mut lines: HashMap<&Path, &crate::model::ComparisonLine> = HashMap::new();
    for line in &a_view.lines {
        lines.entry(&line.path).or_insert(line);
    }
    let mut seen = HashSet::new();
    for path in guessed {
        if !seen.insert(path) {
            continue;
        }
        let line = lines.get(path);
        out.push(Finding {
            code: finding_code::AMBIGUOUS_KEY_MATCH.to_string(),
            level: FindingLevel::Warning,
            message: format!(
                "`{}` was paired with one of several siblings that share its key; which one is a guess",
                line.map_or("", |line| line.original.trim())
            ),
            path: Some(path.clone()),
            span: line.map(|line| line.span.clone()),
        });
    }
}

fn collect_fallback_alignment_findings(contexts: &[Path], out: &mut Vec<Finding>) {
    for context in contexts {
        out.push(Finding {
            code: finding_code::DIFF_UNRELIABLE_REGION.to_string(),
            level: FindingLevel::Warning,
            message: "diff used fallback segment alignment for this context".to_string(),
            path: Some(context.clone()),
            span: None,
        });
    }
}

/// the start of a truncation finding's message on the right document, whose path is a right path.
pub(crate) const RIGHT_TRUNCATION: &str = "right document nests deeper than";

/// a truncated block whose lines differ is a warning, one whose lines match is info.
fn collect_truncation_findings(truncated: &[TruncatedRegion], out: &mut Vec<Finding>) {
    for region in truncated {
        out.push(Finding {
            code: finding_code::DIFF_UNRELIABLE_REGION.to_string(),
            level: match region.differs {
                true => FindingLevel::Warning,
                false => FindingLevel::Info,
            },
            message: format!(
                "{} document nests deeper than {} levels under `{}`; those lines were compared as a whole and {}",
                region.side,
                MAX_NESTING_DEPTH - 1,
                region.header,
                if region.differs { "differ" } else { "match" }
            ),
            path: Some(region.path.clone()),
            span: Some(region.span.clone()),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ComparisonLine;
    use netform_ir::{ParseFinding, Span, TriviaKind};

    fn line_at(content_key: u64, span_line: usize, path: Vec<usize>) -> ComparisonLine {
        ComparisonLine {
            content_key,
            occurrence_key: content_key,
            key_hint: None,
            normalized: format!("line-{content_key}"),
            original: format!("line-{content_key}"),
            path: Path(path),
            span: Span {
                line: span_line,
                start_byte: 0,
                end_byte: 1,
            },
            trivia: TriviaKind::Content,
        }
    }

    fn make_view(lines: Vec<ComparisonLine>) -> ComparisonView {
        ComparisonView { lines }
    }

    #[test]
    fn fallback_alignment_findings_emitted_per_context() {
        let contexts = vec![Path(vec![0]), Path(vec![1, 2])];
        let mut out = Vec::new();

        collect_fallback_alignment_findings(&contexts, &mut out);

        assert_eq!(out.len(), 2);
        assert!(
            out.iter()
                .all(|f| f.code == finding_code::DIFF_UNRELIABLE_REGION)
        );
        assert_eq!(out[0].path.as_ref().unwrap().0, vec![0]);
        assert_eq!(out[1].path.as_ref().unwrap().0, vec![1, 2]);
    }

    #[test]
    fn parse_findings_propagated_with_side_label() {
        let mut doc = Document::default();
        doc.metadata.parse_findings.push(ParseFinding {
            code: "orphan-indentation".to_string(),
            message: "indented content".to_string(),
            span: Span {
                line: 1,
                start_byte: 0,
                end_byte: 10,
            },
        });
        let v = make_view(vec![]);
        let ctx = DiffContext::from_views(&v, &make_view(vec![]));
        let mut out = Vec::new();

        collect_parse_findings(&doc, &v, "left", &ctx.a_span_line_first_index, &mut out);

        assert_eq!(out.len(), 1);
        assert!(out[0].message.starts_with("left"));
        assert!(out[0].message.contains("orphan-indentation"));
    }

    #[test]
    fn parse_findings_anchor_to_first_view_line_on_span() {
        let mut doc = Document::default();
        for line in [2usize, 2, 3] {
            doc.metadata.parse_findings.push(ParseFinding {
                code: "orphan-indentation".to_string(),
                message: "indented content".to_string(),
                span: Span {
                    line,
                    start_byte: 0,
                    end_byte: 1,
                },
            });
        }
        let view = make_view(vec![
            line_at(1, 2, vec![0]),
            line_at(2, 2, vec![1]),
            line_at(3, 3, vec![2]),
        ]);
        let ctx = DiffContext::from_views(&view, &make_view(vec![]));
        let mut out = Vec::new();

        collect_parse_findings(&doc, &view, "left", &ctx.a_span_line_first_index, &mut out);

        assert_eq!(out.len(), 3);
        assert_eq!(out[0].path.as_ref().unwrap().0, vec![0]);
        assert_eq!(out[1].path.as_ref().unwrap().0, vec![0]);
        assert_eq!(out[2].path.as_ref().unwrap().0, vec![2]);
    }

    #[test]
    fn collect_findings_sorts_by_message_then_path() {
        let a_doc = Document::default();
        let b_doc = Document::default();
        let a_view = make_view(vec![]);
        let b_view = make_view(vec![]);
        let ctx = DiffContext::from_views(&a_view, &b_view);
        let computation = DiffComputation {
            fallback_contexts: vec![Path(vec![1]), Path(vec![0])],
            ..Default::default()
        };

        let findings = collect_findings(&a_doc, &b_doc, &a_view, &b_view, &ctx, &computation, &[]);

        assert_eq!(findings.len(), 2);
        assert_eq!(findings[0].path.as_ref().unwrap().0, vec![0]);
        assert_eq!(findings[1].path.as_ref().unwrap().0, vec![1]);
    }
}

//! diff engine and reporting primitives for `netform_ir::Document`.
//!
//! this crate builds comparison views from lossless IR documents, applies
//! explicit normalization and ordering policies, and emits deterministic edits.
//!
//! primary entrypoints:
//! - [`diff_documents`]
//! - [`format_markdown_report`]
//! - [`build_plan`]
//!
//! # Example
//!
//! ```rust
//! use netform_diff::{diff_documents, DiffOptions};
//! use netform_ir::parse_generic;
//!
//! let left = parse_generic("hostname old\n");
//! let right = parse_generic("hostname new\n");
//! let diff = diff_documents(&left, &right, DiffOptions::default()).unwrap();
//! assert!(diff.has_changes);
//! ```

// compiles the README's examples as doctests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;

mod engine;
mod findings;
mod flatten;
mod inline;
mod model;
mod normalize;
mod plan;
mod report;
mod util;

pub use flatten::build_comparison_view;
#[allow(deprecated)]
pub use model::NormalizeOptions;
pub use model::{
    ComparisonLine, ComparisonView, Diff, DiffError, DiffLine, DiffOptions, DiffStats, Edit,
    EditAnchor, Finding, FindingLevel, KeyKind, NormalizationStep, OrderPolicy, OrderPolicyConfig,
    OrderPolicyOverride, Plan, PlanAction, PlanFinding, PlanLineEdit, PlanLineEditKind,
    derive_content_key, derive_occurrence_key, finding_code,
};
pub use plan::build_plan;
pub use report::{
    ColorChoice, DEFAULT_CONTEXT_LINES, format_markdown_report, format_unified_diff,
    format_unified_diff_with_color,
};

use netform_ir::Document;

/// compute a deterministic diff between two parsed documents.
pub fn diff_documents(a: &Document, b: &Document, options: DiffOptions) -> Result<Diff, DiffError> {
    let (a_view, a_cuts) = flatten::flatten_document(a, &options);
    let (b_view, b_cuts) = flatten::flatten_document(b, &options);
    let mut computation = engine::diff_views(&a_view, &b_view, &options)?;
    let truncated = findings::truncated_regions(
        &mut computation.edits,
        findings::CutSide {
            view: &a_view,
            cuts: &a_cuts,
        },
        findings::CutSide {
            view: &b_view,
            cuts: &b_cuts,
        },
        &computation.cut_pairs,
    );
    let a_view = flatten::without_hidden(a_view, &a_cuts);
    let b_view = flatten::without_hidden(b_view, &b_cuts);
    let ctx = findings::DiffContext::from_views(&a_view, &b_view);
    let stats = engine::build_stats(&computation.edits);
    let findings = findings::collect_findings(
        a,
        b,
        &a_view,
        &b_view,
        &ctx,
        &computation.fallback_contexts,
        &truncated,
    );
    let has_changes =
        !computation.edits.is_empty() || truncated.iter().any(|region| region.differs);

    Ok(Diff {
        normalization_steps: options.steps,
        order_policy: options.order_policy,
        has_changes,
        edits: computation.edits,
        stats,
        findings,
    })
}

#[cfg(test)]
mod tests;

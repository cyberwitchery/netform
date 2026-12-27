use std::borrow::Cow;
use std::fmt::Write;

use owo_colors::{OwoColorize, Style};

use crate::inline::TokenSpan;
use crate::model::{Diff, DiffLine, Edit};

/// default maximum number of lines shown per side of an edit before truncating.
pub const DEFAULT_CONTEXT_LINES: usize = 10;

/// whether a rendered report carries ANSI escape sequences.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorChoice {
    /// style the report with ANSI escapes.
    Always,
    /// emit plain text.
    Never,
}

/// the ANSI style of each role in the unified-diff report; a plain [`Style`]
/// writes no escapes, so color-off needs no second code path.
#[derive(Clone, Copy, Default)]
struct Palette {
    header: Style,
    hunk: Style,
    del: Style,
    del_changed: Style,
    ins: Style,
    ins_changed: Style,
    truncation: Style,
    finding: Style,
}

impl Palette {
    fn new(color: ColorChoice) -> Self {
        match color {
            ColorChoice::Always => Self {
                header: Style::new().bold(),
                hunk: Style::new().cyan(),
                del: Style::new().red(),
                del_changed: Style::new().red().bold().underline(),
                ins: Style::new().green(),
                ins_changed: Style::new().green().bold().underline(),
                truncation: Style::new().dimmed(),
                finding: Style::new().yellow(),
            },
            ColorChoice::Never => Self::default(),
        }
    }
}

/// format a markdown-oriented human report from a diff result.
///
/// `max_lines_shown` controls how many lines are printed per side of each edit
/// before the output is truncated with an "and N more" message.
///
/// configuration text and both labels are escaped, so markdown syntax in a
/// config renders as the literal text the device holds.
pub fn format_markdown_report(
    diff: &Diff,
    left_label: &str,
    right_label: &str,
    max_lines_shown: usize,
) -> String {
    let mut out = String::new();
    out.push_str("# Config Diff Report\n\n");
    writeln!(out, "- Left: {}", code_span(left_label)).unwrap();
    writeln!(out, "- Right: {}\n", code_span(right_label)).unwrap();

    out.push_str("## Stats\n\n");
    writeln!(
        out,
        "- Inserts: {} ({} lines)",
        diff.stats.inserts, diff.stats.inserted_lines
    )
    .unwrap();
    writeln!(
        out,
        "- Deletes: {} ({} lines)",
        diff.stats.deletes, diff.stats.deleted_lines
    )
    .unwrap();
    writeln!(
        out,
        "- Replaces: {} ({} -> {} lines)\n",
        diff.stats.replaces, diff.stats.replaced_old_lines, diff.stats.replaced_new_lines
    )
    .unwrap();

    out.push_str("## Edits\n\n");
    if diff.edits.is_empty() && diff.has_changes {
        out.push_str("Changes were found that no edit shows; see Findings.\n");
    } else if diff.edits.is_empty() {
        out.push_str("No changes detected.\n");
    } else {
        for (idx, edit) in diff.edits.iter().enumerate() {
            let ordinal = idx + 1;
            writeln!(
                out,
                "{ordinal}. {}",
                describe_edit(edit, ordinal, max_lines_shown)
            )
            .unwrap();
        }
    }

    if !diff.findings.is_empty() {
        out.push_str("\n## Findings\n\n");
        for finding in &diff.findings {
            if let Some(span) = &finding.span {
                writeln!(
                    out,
                    "- {} [{}] (line {}): {}",
                    finding.level, finding.code, span.line, finding.message
                )
                .unwrap();
            } else {
                writeln!(
                    out,
                    "- {} [{}]: {}",
                    finding.level, finding.code, finding.message
                )
                .unwrap();
            }
        }
    }

    out
}

/// format a colored unified-diff-style report from a diff result.
///
/// renders with ANSI escapes; call [`format_unified_diff_with_color`] to
/// choose.
pub fn format_unified_diff(
    diff: &Diff,
    left_label: &str,
    right_label: &str,
    max_lines_shown: usize,
) -> String {
    format_unified_diff_with_color(
        diff,
        left_label,
        right_label,
        max_lines_shown,
        ColorChoice::Always,
    )
}

/// format a unified-diff-style report, choosing whether it carries ANSI escapes.
///
/// `color` alone decides: nothing here consults the terminal or the
/// environment, and [`ColorChoice::Never`] output is byte-for-byte the
/// [`ColorChoice::Always`] output with every escape removed.
///
/// the styled roles are:
/// - `---`/`+++` file headers: bold
/// - `@@` hunk headers: cyan
/// - `-` deletion lines: red
/// - `+` insertion lines: green
/// - the tokens that differ within a replaced line: also bold and underlined
/// - `... and N more` truncation markers: dimmed
/// - findings: yellow
pub fn format_unified_diff_with_color(
    diff: &Diff,
    left_label: &str,
    right_label: &str,
    max_lines_shown: usize,
    color: ColorChoice,
) -> String {
    let mut out = String::new();
    if diff.edits.is_empty() && !diff.has_changes {
        return out;
    }

    let palette = Palette::new(color);
    let renderer = ColoredRenderer { palette };

    writeln!(
        out,
        "{}",
        format_args!("--- {left_label}").style(palette.header)
    )
    .unwrap();
    writeln!(
        out,
        "{}",
        format_args!("+++ {right_label}").style(palette.header)
    )
    .unwrap();

    for edit in &diff.edits {
        match edit {
            Edit::Insert { at_key, lines, .. } => {
                writeln!(
                    out,
                    "{}",
                    format_args!(
                        "@@ insert {} line(s) at key {} @@",
                        lines.len(),
                        crate::util::key_label(*at_key),
                    )
                    .style(palette.hunk)
                )
                .unwrap();
                walk_single(&mut out, &renderer, Side::New, lines, max_lines_shown);
            }
            Edit::Delete { at_key, lines, .. } => {
                writeln!(
                    out,
                    "{}",
                    format_args!(
                        "@@ delete {} line(s) at key {} @@",
                        lines.len(),
                        crate::util::key_label(*at_key),
                    )
                    .style(palette.hunk)
                )
                .unwrap();
                walk_single(&mut out, &renderer, Side::Old, lines, max_lines_shown);
            }
            Edit::Replace {
                old_at_key,
                new_at_key,
                old_lines,
                new_lines,
                ..
            } => {
                writeln!(
                    out,
                    "{}",
                    format_args!(
                        "@@ replace {} line(s) at key {} -> {} line(s) at key {} @@",
                        old_lines.len(),
                        crate::util::key_label(*old_at_key),
                        new_lines.len(),
                        crate::util::key_label(*new_at_key),
                    )
                    .style(palette.hunk)
                )
                .unwrap();
                walk_replace(&mut out, &renderer, old_lines, new_lines, max_lines_shown);
            }
        }
    }

    if !diff.findings.is_empty() {
        out.push('\n');
        for finding in &diff.findings {
            writeln!(
                out,
                "{}",
                format_args!("{} [{}]: {}", finding.level, finding.code, finding.message)
                    .style(palette.finding)
            )
            .unwrap();
        }
    }

    out
}

/// which side of an edit a rendered line belongs to: old lines carry the `-`
/// marker (red when colored), new lines carry `+` (green when colored).
#[derive(Clone, Copy)]
enum Side {
    Old,
    New,
}

/// per-format strategy for emitting a single diff line.
///
/// the walkers ([`walk_single`], [`walk_replace`]) own the shared control
/// skeleton — truncation counting and the paired/unpaired split — while an
/// implementation decides only how one line is formatted.
trait LineRenderer {
    /// emit a paired line with token-level inline highlighting.
    fn inline_line(&self, out: &mut String, side: Side, line: &DiffLine, spans: &[TokenSpan]);
    /// emit a line verbatim (a single-sided insert/delete, or the extra lines
    /// on the longer side of a replace).
    fn plain_line(&self, out: &mut String, side: Side, line: &DiffLine);
    /// emit the "... and N more" truncation marker for one side.
    fn truncation(&self, out: &mut String, side: Side, remaining: usize);
}

/// renders lines for the colored unified-diff report.
struct ColoredRenderer {
    palette: Palette,
}

impl ColoredRenderer {
    /// the marker and the unchanged/changed styles one side draws with.
    fn side_styles(&self, side: Side) -> (char, Style, Style) {
        match side {
            Side::Old => ('-', self.palette.del, self.palette.del_changed),
            Side::New => ('+', self.palette.ins, self.palette.ins_changed),
        }
    }
}

impl LineRenderer for ColoredRenderer {
    fn inline_line(&self, out: &mut String, side: Side, _line: &DiffLine, spans: &[TokenSpan]) {
        let (marker, plain, changed) = self.side_styles(side);
        write!(out, "{}", format_args!("{marker} ").style(plain)).unwrap();
        for span in spans {
            let style = if span.changed { changed } else { plain };
            write!(out, "{}", span.text.style(style)).unwrap();
        }
        writeln!(out).unwrap();
    }

    fn plain_line(&self, out: &mut String, side: Side, line: &DiffLine) {
        let (marker, plain, _) = self.side_styles(side);
        writeln!(
            out,
            "{}",
            format_args!("{marker} {}", line.text).style(plain)
        )
        .unwrap();
    }

    fn truncation(&self, out: &mut String, side: Side, remaining: usize) {
        let (marker, _, _) = self.side_styles(side);
        writeln!(
            out,
            "{}",
            format_args!("{marker} ... and {remaining} more").style(self.palette.truncation)
        )
        .unwrap();
    }
}

/// markdown openers that are significant anywhere in a line, not just at its start.
const INLINE_MARKDOWN: &[char] = &['\\', '`', '*', '_', '[', ']', '<', '&', '~'];

/// backslash-escape the inline markdown syntax in a run of configuration text.
fn escape_markdown(text: &str) -> Cow<'_, str> {
    if !text.contains(INLINE_MARKDOWN) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        if INLINE_MARKDOWN.contains(&c) {
            out.push('\\');
        }
        out.push(c);
    }
    Cow::Owned(out)
}

/// wrap text in a code span, widening the backtick fence past the longest run
/// inside it and padding when the content would otherwise merge with the fence.
///
/// empty text yields an empty string: CommonMark has no empty code span.
fn code_span(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let longest_run = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest_run + 1);
    let pad = text.starts_with('`')
        || text.ends_with('`')
        || (text.starts_with(' ') && text.ends_with(' ') && !text.trim().is_empty());
    if pad {
        format!("{fence} {text} {fence}")
    } else {
        format!("{fence}{text}{fence}")
    }
}

/// renders lines for the markdown report, nested under one numbered edit.
struct MarkdownRenderer {
    indent: usize,
}

impl MarkdownRenderer {
    /// a list item's content column is the width of its marker: `1. ` is 3, `10. ` is 4.
    fn for_ordinal(ordinal: usize) -> Self {
        Self {
            indent: ordinal.to_string().len() + 2,
        }
    }

    /// open a nested list item for one diff line; a bare `-`/`+` here would be
    /// eaten as the list marker, so the side marker rides in a code span.
    fn bullet(&self, side: Side) -> String {
        let marker = match side {
            Side::Old => '-',
            Side::New => '+',
        };
        format!("\n{:width$}- `{marker}`", "", width = self.indent)
    }
}

impl LineRenderer for MarkdownRenderer {
    fn inline_line(&self, out: &mut String, side: Side, line: &DiffLine, spans: &[TokenSpan]) {
        write!(out, "{} L{}: ", self.bullet(side), line.span.line).unwrap();
        for span in spans {
            let text = escape_markdown(span.text);
            match (span.changed, span.text.trim().is_empty()) {
                // `**` around whitespace is not emphasis under CommonMark's flanking rules.
                (true, true) => write!(out, "{}", code_span(span.text)),
                (true, false) => write!(out, "**{text}**"),
                (false, _) => write!(out, "{text}"),
            }
            .unwrap();
        }
    }

    fn plain_line(&self, out: &mut String, side: Side, line: &DiffLine) {
        write!(
            out,
            "{} L{}: {}",
            self.bullet(side),
            line.span.line,
            escape_markdown(&line.text)
        )
        .unwrap();
    }

    fn truncation(&self, out: &mut String, side: Side, remaining: usize) {
        write!(out, "{} ... and {remaining} more", self.bullet(side)).unwrap();
    }
}

/// walk a single-sided (insert or delete) edit, emitting each shown line then
/// a truncation marker once `max_lines_shown` is exceeded.
fn walk_single<R: LineRenderer>(
    out: &mut String,
    renderer: &R,
    side: Side,
    lines: &[DiffLine],
    max_lines_shown: usize,
) {
    let show = lines.len().min(max_lines_shown);
    for line in &lines[..show] {
        renderer.plain_line(out, side, line);
    }
    let remaining = lines.len().saturating_sub(max_lines_shown);
    if remaining > 0 {
        renderer.truncation(out, side, remaining);
    }
}

/// walk a replace edit: pair old/new lines for inline highlighting up to the
/// shorter length, render the extra lines on the longer side verbatim, and
/// emit a per-side truncation marker once `max_lines_shown` is exceeded.
fn walk_replace<R: LineRenderer>(
    out: &mut String,
    renderer: &R,
    old_lines: &[DiffLine],
    new_lines: &[DiffLine],
    max_lines_shown: usize,
) {
    let pair_count = old_lines.len().min(new_lines.len());
    let old_show = old_lines.len().min(max_lines_shown);
    let new_show = new_lines.len().min(max_lines_shown);

    let diff_count = pair_count.min(old_show.max(new_show));
    let diffs: Vec<_> = (0..diff_count)
        .map(|i| crate::inline::inline_diff(&old_lines[i].text, &new_lines[i].text))
        .collect();

    for i in 0..old_show {
        if i < pair_count {
            renderer.inline_line(out, Side::Old, &old_lines[i], &diffs[i].0);
        } else {
            renderer.plain_line(out, Side::Old, &old_lines[i]);
        }
    }
    let old_remaining = old_lines.len().saturating_sub(max_lines_shown);
    if old_remaining > 0 {
        renderer.truncation(out, Side::Old, old_remaining);
    }

    for i in 0..new_show {
        if i < pair_count {
            renderer.inline_line(out, Side::New, &new_lines[i], &diffs[i].1);
        } else {
            renderer.plain_line(out, Side::New, &new_lines[i]);
        }
    }
    let new_remaining = new_lines.len().saturating_sub(max_lines_shown);
    if new_remaining > 0 {
        renderer.truncation(out, Side::New, new_remaining);
    }
}

fn describe_edit(edit: &Edit, ordinal: usize, max_lines_shown: usize) -> String {
    let renderer = MarkdownRenderer::for_ordinal(ordinal);
    let mut out = String::new();
    match edit {
        Edit::Insert { at_key, lines, .. } => {
            write!(
                out,
                "Insert {} line(s) at key {}",
                lines.len(),
                escape_markdown(&crate::util::key_label(*at_key)),
            )
            .unwrap();
            walk_single(&mut out, &renderer, Side::New, lines, max_lines_shown);
        }
        Edit::Delete { at_key, lines, .. } => {
            write!(
                out,
                "Delete {} line(s) at key {}",
                lines.len(),
                escape_markdown(&crate::util::key_label(*at_key)),
            )
            .unwrap();
            walk_single(&mut out, &renderer, Side::Old, lines, max_lines_shown);
        }
        Edit::Replace {
            old_at_key,
            new_at_key,
            old_lines,
            new_lines,
            ..
        } => {
            write!(
                out,
                "Replace {} line(s) at key {} with {} line(s) at key {}",
                old_lines.len(),
                escape_markdown(&crate::util::key_label(*old_at_key)),
                new_lines.len(),
                escape_markdown(&crate::util::key_label(*new_at_key)),
            )
            .unwrap();
            walk_replace(&mut out, &renderer, old_lines, new_lines, max_lines_shown);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_markdown_escapes_every_inline_opener() {
        for (text, escaped) in [
            (
                "set mtu 1500 # comment | pipe",
                "set mtu 1500 # comment | pipe",
            ),
            (r"a\b`c*d_e[f]g<h&i~j", r"a\\b\`c\*d\_e\[f\]g\<h\&i\~j"),
        ] {
            assert_eq!(escape_markdown(text), escaped);
        }
    }

    #[test]
    fn code_span_outgrows_the_backticks_in_its_text_and_pads_it_off_the_fence() {
        for (text, span) in [
            ("a``b`c", "```a``b`c```"),
            ("`x", "`` `x ``"),
            ("x`", "`` x` ``"),
            (" x ", "`  x  `"),
            (" x", "` x`"),
            ("", ""),
        ] {
            assert_eq!(code_span(text), span);
        }
    }
}

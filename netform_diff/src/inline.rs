use crate::engine::{Op, compute_ops};

/// a span of text within a line, tagged with whether it differs from
/// the corresponding line in a replace pair.
pub(crate) struct TokenSpan<'a> {
    pub text: &'a str,
    pub changed: bool,
}

/// split a string into alternating whitespace / non-whitespace runs.
///
/// the concatenation of all returned slices equals the original string.
fn tokenize(s: &str) -> Vec<&str> {
    if s.is_empty() {
        return Vec::new();
    }
    let bytes = s.as_bytes();
    let mut tokens = Vec::new();
    let mut start = 0;
    let mut in_ws = bytes[0].is_ascii_whitespace();

    for (i, &b) in bytes.iter().enumerate().skip(1) {
        let ws = b.is_ascii_whitespace();
        if ws != in_ws {
            tokens.push(&s[start..i]);
            start = i;
            in_ws = ws;
        }
    }
    tokens.push(&s[start..]);
    tokens
}

/// compute token-level inline diff between two lines.
///
/// returns a pair of span vectors for the old and new lines. each span
/// carries a `changed` flag indicating whether that token differs between
/// the two lines. unchanged tokens appear in both vectors at corresponding
/// positions; changed tokens appear only on their respective side.
///
/// falls back to marking all tokens as changed if the Myers algorithm
/// does not converge (should not happen for typical config lines).
pub(crate) fn inline_diff<'a>(
    old: &'a str,
    new: &'a str,
) -> (Vec<TokenSpan<'a>>, Vec<TokenSpan<'a>>) {
    let old_tokens = tokenize(old);
    let new_tokens = tokenize(new);

    let old_keys: Vec<u64> = old_tokens
        .iter()
        .map(|t| xxhash_rust::xxh3::xxh3_64(t.as_bytes()))
        .collect();
    let new_keys: Vec<u64> = new_tokens
        .iter()
        .map(|t| xxhash_rust::xxh3::xxh3_64(t.as_bytes()))
        .collect();

    let ops = match compute_ops(&old_keys, &new_keys) {
        Ok(ops) => ops,
        Err(_) => {
            return (
                old_tokens
                    .into_iter()
                    .map(|t| TokenSpan {
                        text: t,
                        changed: true,
                    })
                    .collect(),
                new_tokens
                    .into_iter()
                    .map(|t| TokenSpan {
                        text: t,
                        changed: true,
                    })
                    .collect(),
            );
        }
    };

    let mut old_spans = Vec::new();
    let mut new_spans = Vec::new();
    let mut oi = 0;
    let mut ni = 0;

    for op in ops {
        match op {
            Op::Equal => {
                old_spans.push(TokenSpan {
                    text: old_tokens[oi],
                    changed: false,
                });
                new_spans.push(TokenSpan {
                    text: new_tokens[ni],
                    changed: false,
                });
                oi += 1;
                ni += 1;
            }
            Op::Delete => {
                old_spans.push(TokenSpan {
                    text: old_tokens[oi],
                    changed: true,
                });
                oi += 1;
            }
            Op::Insert => {
                new_spans.push(TokenSpan {
                    text: new_tokens[ni],
                    changed: true,
                });
                ni += 1;
            }
        }
    }

    (old_spans, new_spans)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenize_splits_where_whitespace_starts_or_ends() {
        for (line, tokens) in [
            ("hostname", &["hostname"][..]),
            ("mtu\t1500", &["mtu", "\t", "1500"]),
            (
                "  set hostname router1  ",
                &["  ", "set", " ", "hostname", " ", "router1", "  "],
            ),
        ] {
            assert_eq!(tokenize(line), tokens);
        }
    }

    #[test]
    fn inline_diff_marks_the_tokens_only_one_line_has() {
        let marked = |spans: Vec<TokenSpan>| -> String {
            let mark = |span: &TokenSpan| match span.changed {
                true => format!("<{}>", span.text),
                false => span.text.to_string(),
            };
            spans.iter().map(mark).collect()
        };
        for (old, new, old_marked, new_marked) in [
            (
                "set mtu 1500",
                "set mtu 1500",
                "set mtu 1500",
                "set mtu 1500",
            ),
            (
                "  set mtu 1500",
                "  set mtu 9000",
                "  set mtu <1500>",
                "  set mtu <9000>",
            ),
            ("permit any", "deny all", "<permit> <any>", "<deny> <all>"),
            ("", "set mtu", "", "<set>< ><mtu>"),
            ("set mtu", "", "<set>< ><mtu>", ""),
        ] {
            let (old_spans, new_spans) = inline_diff(old, new);
            assert_eq!(
                (marked(old_spans).as_str(), marked(new_spans).as_str()),
                (old_marked, new_marked),
                "{old:?} -> {new:?}"
            );
        }
    }
}

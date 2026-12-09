//! Fortinet FortiOS: parser and registry data.
//!
//! FortiOS is one of the two vendors whose grammar needs real code rather than
//! a rule table — `config`/`edit` blocks closed by bare `end`/`next`, and
//! quoted values that run past the end of a line.  its parser lives here
//! alongside its detection signals and sample, so the registry entry and the
//! code it points at are one module.
//!
//! # Example
//!
//! ```rust
//! use netform_dialects::fortios::parse;
//!
//! let cfg = "config system global\n    set hostname \"fw\"\nend\n";
//! let doc = parse(cfg);
//! assert_eq!(doc.render(), cfg);
//! ```

use crate::detect::{MODERATE_SIGNAL, STRONG_SIGNAL, Signal, Test, WEAK_SIGNAL};
use crate::junos::STANZA_NAMES as JUNOS_STANZA_NAMES;
use netform_ir::parse_parts_with_punctuation;
use netform_ir::{
    Dialect, DialectHint, Document, LiteralTerminator, ParsedLineParts, TriviaKind,
    classify_trivia_with_prefixes, ends_inside_quoted_value, parse_with_dialect,
};

/// dialect implementation for FortiOS configuration text.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct FortiosDialect;

/// parse text as FortiOS.
pub fn parse(input: &str) -> Document {
    parse_with_dialect(input, &FortiosDialect)
}

impl Dialect for FortiosDialect {
    fn dialect_hint(&self) -> DialectHint {
        DialectHint::Named("fortios".to_string())
    }

    fn classify_trivia(&self, raw: &str) -> TriviaKind {
        classify_fortios_trivia(raw)
    }

    fn parse_parts(&self, raw: &str) -> Option<ParsedLineParts> {
        parse_parts_with_punctuation(raw, &[])
    }

    fn key_hint(
        &self,
        _raw: &str,
        parsed: Option<&ParsedLineParts>,
        trivia: TriviaKind,
    ) -> Option<String> {
        if trivia != TriviaKind::Content {
            return None;
        }
        fortios_key_hint(parsed)
    }

    fn block_terminator(&self, raw: &str) -> bool {
        matches!(raw.trim(), "end" | "next")
    }

    fn empty_block(&self, opener: &str, terminator: &str) -> bool {
        matches!(
            (opener.split_whitespace().next(), terminator.trim()),
            (Some("config"), "end") | (Some("edit"), "next")
        )
    }

    fn block_opener(&self, raw: &str) -> bool {
        matches!(raw.split_whitespace().next(), Some("config" | "edit"))
    }

    fn literal_region(&self, raw: &str) -> Option<LiteralTerminator> {
        literal_region(raw)
    }

    fn quotes_delimit_values(&self) -> bool {
        true
    }
}

/// recognize a FortiOS line whose double-quoted value is still open at the end
/// of the line, and report what closes it.
///
/// certificates, private keys and replacement-message buffers are emitted as a
/// `set <field> "…"` whose value spans many physical lines; the value ends at
/// the next unescaped double quote.  a self-contained value (`set hostname
/// "FortiGate"`, `edit "port1"`) and a comment line open no region.
///
/// # Example
///
/// ```rust
/// use netform_dialects::fortios::literal_region;
///
/// let region = literal_region("    set private-key \"-----BEGIN KEY-----").unwrap();
/// assert!(region.terminates("-----END KEY-----\""));
/// assert!(literal_region("    set hostname \"FortiGate\"").is_none());
/// ```
pub fn literal_region(raw: &str) -> Option<LiteralTerminator> {
    if classify_fortios_trivia(raw) != TriviaKind::Content {
        return None;
    }

    ends_inside_quoted_value(raw).then_some(LiteralTerminator::UnescapedQuote)
}

/// the prefix that opens a comment line in FortiOS.
pub(crate) const COMMENT_PREFIXES: &[&str] = &["#"];

/// classify trivia for FortiOS configs.
///
/// lines starting with `#` (after leading whitespace) are comments;
/// blank/whitespace-only lines are blank; everything else is content.
fn classify_fortios_trivia(raw: &str) -> TriviaKind {
    classify_trivia_with_prefixes(raw, COMMENT_PREFIXES)
}

/// strip surrounding double-quotes from a token, if present.
fn unquote(s: &str) -> &str {
    s.strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(s)
}

/// derive a stable identity key for FortiOS configuration lines.
///
/// recognized patterns:
/// - `config <section> [<subsection>...]` → `config:<section>[:<subsection>...]`
/// - `edit <name>` → `edit:<name>` (quotes stripped)
/// - `set <field> ...` → `set:<field>` (stable across value changes)
/// - `unset <field>` → `unset:<field>`
/// - block markers (`end`, `next`) do not get key hints.
fn fortios_key_hint(parsed: Option<&ParsedLineParts>) -> Option<String> {
    let parsed = parsed?;
    let head = parsed.head.as_str();
    let args = parsed.args.as_slice();

    match head {
        "config" => {
            if args.is_empty() {
                return None;
            }
            let path = args
                .iter()
                .map(|a| unquote(a))
                .collect::<Vec<_>>()
                .join(":");
            Some(format!("config:{path}"))
        }
        "edit" => args.first().map(|name| format!("edit:{}", unquote(name))),
        "set" | "unset" => args
            .first()
            .map(|field| format!("{head}:{}", unquote(field))),
        _ => None,
    }
}

/// the patterns that make configuration text read as FortiOS: its
/// `config`/`edit` block structure, the bare `end`/`next` terminators that
/// close them, and plain `set <field> <value>` assignments.
pub(crate) const SIGNALS: &[Signal] = &[
    Signal {
        weight: STRONG_SIGNAL,
        tests: &[
            Test::StartsWithAny(&["config "]),
            Test::Not(&Test::ContainsAny(&["{"])),
            Test::MinWords(2),
        ],
    },
    Signal {
        weight: STRONG_SIGNAL,
        tests: &[Test::StartsWithAny(&["edit "])],
    },
    Signal {
        weight: MODERATE_SIGNAL,
        tests: &[Test::IsAny(&["end", "next"])],
    },
    Signal {
        weight: WEAK_SIGNAL,
        tests: &[
            Test::StartsWithAny(&["set ", "unset "]),
            Test::Not(&Test::WordIsAny(1, JUNOS_STANZA_NAMES)),
        ],
    },
];

/// a canonical FortiOS excerpt.
pub(crate) const SAMPLE: &str = "\
config system global
    set hostname \"fw-edge-01\"
    set timezone 26
end
config firewall address
    edit \"LAN\"
        set subnet 10.0.0.0 255.255.255.0
    next
end
";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_fortios_trivia_kinds() {
        for (line, expected) in [
            ("# comment", TriviaKind::Comment),
            ("    # indented comment", TriviaKind::Comment),
            ("", TriviaKind::Blank),
            ("   ", TriviaKind::Blank),
            ("config system global", TriviaKind::Content),
            ("    set hostname \"FGT\"", TriviaKind::Content),
            // FortiOS does not use `!` as a comment prefix (unlike IOS).
            ("! note", TriviaKind::Content),
        ] {
            assert_eq!(classify_fortios_trivia(line), expected, "{line:?}");
        }
    }

    #[test]
    fn fortios_tokenize() {
        let cases: &[(&str, &str, &[&str])] = &[
            ("config system global", "config", &["system", "global"]),
            (
                "    set hostname \"My FortiGate\"",
                "set",
                &["hostname", "\"My FortiGate\""],
            ),
            ("    edit \"all\"", "edit", &["\"all\""]),
            ("end", "end", &[]),
            (
                "    set subnet 10.0.0.0 255.255.255.0",
                "set",
                &["subnet", "10.0.0.0", "255.255.255.0"],
            ),
        ];
        for (line, head, args) in cases {
            let parsed = parse_parts_with_punctuation(line, &[]).expect("should parse");
            assert_eq!(parsed.head, *head, "{line:?}");
            assert_eq!(parsed.args, *args, "{line:?}");
        }
    }

    fn hint(line: &str) -> Option<String> {
        let parsed = parse_parts_with_punctuation(line, &[]);
        fortios_key_hint(parsed.as_ref())
    }

    #[test]
    fn fortios_key_hints() {
        for (line, expected) in [
            ("config system global", Some("config:system:global")),
            ("config firewall address", Some("config:firewall:address")),
            ("config system interface", Some("config:system:interface")),
            // bare `config` with no section must not panic.
            ("config", None),
            ("    edit \"port1\"", Some("edit:port1")),
            ("    edit 1", Some("edit:1")),
            ("    set hostname \"FGT\"", Some("set:hostname")),
            ("        set type ipmask", Some("set:type")),
            ("    set subnet 10.0.0.0 255.255.255.0", Some("set:subnet")),
            ("    set \"custom-field\" value", Some("set:custom-field")),
            // the key hint captures the parameter name, not the value.
            (
                "        set description \"Production web server\"",
                Some("set:description"),
            ),
            ("        set action accept", Some("set:action")),
            // bare `set`/`unset` with no field name must not panic.
            ("    set", None),
            ("    unset comments", Some("unset:comments")),
            ("        unset uuid", Some("unset:uuid")),
            ("    unset", None),
            ("end", None),
            ("    next", None),
        ] {
            assert_eq!(hint(line).as_deref(), expected, "{line:?}");
        }
        assert_eq!(fortios_key_hint(None), None);
    }

    #[test]
    fn parse_fortios_round_trip() {
        let cfg = "\
config system global
    set hostname \"FortiGate\"
    set timezone 04
end
config firewall address
    edit \"all\"
        set uuid abc123
        set type ipmask
        set subnet 0.0.0.0 0.0.0.0
    next
    edit \"google-play\"
        set uuid def456
        set type fqdn
        set fqdn \"play.google.com\"
    next
end
";
        let doc = parse(cfg);
        assert_eq!(doc.render(), cfg);
    }

    #[test]
    fn parse_fortios_with_comments() {
        let cfg = "# FortiOS configuration\nconfig system global\n    set hostname \"FGT\"\nend\n";
        let doc = parse(cfg);
        assert_eq!(doc.render(), cfg);
    }

    #[test]
    fn end_and_next_attach_as_block_footers() {
        use netform_ir::Node;

        let cfg = "\
config firewall address
    edit \"all\"
        set type ipmask
    next
end
";
        let doc = parse(cfg);
        assert_eq!(doc.render(), cfg, "round trip must stay byte-for-byte");

        // `end` closes the top-level `config` block and lands in its footer.
        assert_eq!(doc.roots.len(), 1, "the terminator is no longer a sibling");
        let Some(Node::Block(config)) = doc.node(doc.roots[0]) else {
            panic!("expected a config block at the root");
        };
        assert_eq!(config.header.raw, "config firewall address");
        assert_eq!(config.footer.as_ref().map(|f| f.raw.as_str()), Some("end"));

        // `next` closes the nested `edit` block and lands in *its* footer.
        assert_eq!(config.children.len(), 1);
        let Some(Node::Block(edit)) = doc.node(config.children[0]) else {
            panic!("expected an edit block nested in the config block");
        };
        assert_eq!(edit.header.raw, "    edit \"all\"");
        assert_eq!(
            edit.footer.as_ref().map(|f| f.raw.as_str()),
            Some("    next"),
        );
    }

    #[test]
    fn config_pairs_only_with_end_and_edit_only_with_next() {
        use netform_ir::Node;

        let rows: [(&str, &[&str]); 2] = [
            (
                "config firewall address\n    edit \"a\"\n        config sub\n        next\n    next\nend\n",
                &["config firewall address", "edit \"a\""],
            ),
            (
                "config firewall address\n    edit \"a\"\n    end\n",
                &["config firewall address"],
            ),
        ];
        for (cfg, expected) in rows {
            let doc = parse(cfg);
            let blocks: Vec<&str> = doc
                .arena
                .iter()
                .filter_map(|node| match node {
                    Node::Block(block) => Some(block.header.raw.trim()),
                    Node::Line(_) => None,
                })
                .collect();
            assert_eq!(blocks, expected, "{cfg:?}");
        }
    }

    /// each node's trimmed text, with a block's children in parentheses before its footer.
    fn outline(doc: &Document, ids: &[netform_ir::NodeId]) -> String {
        use netform_ir::Node;

        ids.iter()
            .map(|id| match doc.node(*id).expect("node in arena") {
                Node::Line(line) => line.raw.trim().to_string(),
                Node::Block(block) => {
                    let footer = block.footer.as_ref().map_or("", |footer| footer.raw.trim());
                    let children = outline(doc, &block.children);
                    format!("{} ({children}) {footer}", block.header.raw.trim())
                        .trim_end()
                        .to_string()
                }
            })
            .collect::<Vec<_>>()
            .join(" | ")
    }

    #[test]
    fn config_and_edit_nest_to_their_own_end_and_next() {
        let rows = [
            (
                "two vdoms",
                "config vdom\nedit root\nconfig firewall address\n    edit \"web\"\n        set subnet 10.0.0.10 255.255.255.255\n    next\nend\nnext\nedit dmz\nset x 1\nnext\nend\n",
                "config vdom (edit root (config firewall address (edit \"web\" (set subnet 10.0.0.10 255.255.255.255) next) end) next | edit dmz (set x 1) next) end",
            ),
            (
                "config global",
                "config global\n# note\nconfig system global\n    set hostname \"fw\"\nend\nconfig system interface\n    edit \"port1\"\n    next\nend\nend\n",
                "config global (# note | config system global (set hostname \"fw\") end | config system interface (edit \"port1\" () next) end) end",
            ),
            (
                "quoted value holding end and next",
                "config vdom\nedit root\n    set buffer \"a\nend\nnext\nb\"\nnext\nend\n",
                "config vdom (edit root (set buffer \"a | end | next | b\") next) end",
            ),
            (
                "indented lines under a set and after a next",
                "config vdom\nedit root\nset a\n    set b\nnext\n    # note\nend\n",
                "config vdom (edit root (set a (set b)) next | # note) end",
            ),
            (
                "unclosed wrapper",
                "config vdom\nedit root\nconfig system settings\n    set opmode nat\nend\nnext\n",
                "config vdom | edit root (config system settings (set opmode nat) end) next",
            ),
            (
                "terminator of another opener",
                "config vdom\nedit root\nend\nend\n",
                "config vdom | edit root | end | end",
            ),
            (
                "terminator at another indent",
                "config vdom\n  edit root\nnext\nend\n",
                "config vdom (edit root) next | end",
            ),
        ];
        for (case, cfg, expected) in rows {
            let doc = parse(cfg);
            assert_eq!(doc.render(), cfg, "{case}");
            assert_eq!(outline(&doc, &doc.roots), expected, "{case}");
        }
    }

    #[test]
    fn keyword_nesting_stops_at_the_depth_limit() {
        fn depth(doc: &Document, ids: &[netform_ir::NodeId]) -> usize {
            use netform_ir::Node;

            ids.iter()
                .map(|id| match doc.node(*id).expect("node in arena") {
                    Node::Line(_) => 0,
                    Node::Block(block) => 1 + depth(doc, &block.children),
                })
                .max()
                .unwrap_or(0)
        }
        let nested = |levels: usize| "config system a\n".repeat(levels) + &"end\n".repeat(levels);
        let doc = parse(&nested(64));
        assert_eq!(depth(&doc, &doc.roots), 64);
        let doc = parse(&nested(65));
        assert!(depth(&doc, &doc.roots) < 65);
    }

    #[test]
    fn literal_region_opens_on_an_unclosed_quoted_value() {
        assert_eq!(
            literal_region("        set private-key \"-----BEGIN KEY-----"),
            Some(LiteralTerminator::UnescapedQuote),
        );
        assert_eq!(
            literal_region("        set buffer \"<html>"),
            Some(LiteralTerminator::UnescapedQuote),
        );
    }

    #[test]
    fn literal_region_declines_self_contained_values() {
        assert_eq!(literal_region("    set hostname \"FortiGate\""), None);
        assert_eq!(literal_region("    edit \"port1\""), None);
        assert_eq!(literal_region("config system global"), None);
        assert_eq!(literal_region("    next"), None);
        assert_eq!(literal_region(""), None);
    }

    #[test]
    fn literal_region_opens_on_an_escaped_quote_in_the_opener() {
        assert_eq!(
            literal_region(r#"        set buffer "<a href=\"/help\">Help</a>"#),
            Some(LiteralTerminator::UnescapedQuote),
        );
        assert_eq!(
            literal_region(r#"        set comment "he said \"hi\"""#),
            None,
        );
    }

    #[test]
    fn literal_region_declines_a_comment_holding_an_odd_quote() {
        assert_eq!(literal_region("#config-version=FGT\"6.4"), None);
    }

    #[test]
    fn unclosed_config_block_has_no_footer() {
        use netform_ir::Node;

        // a config left open at EOF still parses; there is simply no footer.
        let cfg = "config system global\n    set hostname \"FGT\"\n";
        let doc = parse(cfg);
        assert_eq!(doc.render(), cfg);
        let Some(Node::Block(config)) = doc.node(doc.roots[0]) else {
            panic!("expected a config block");
        };
        assert!(config.footer.is_none());
    }
}

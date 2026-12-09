//! score-based dialect auto-detection from configuration text.
//!
//! this module is the scoring engine: the weights, the thresholds, the
//! line-shape tests a vendor's signals are written in, and the winner/margin
//! arithmetic.  it names no vendor: the signals, the interface types, the
//! comment prefixes and the banner opener are data the caller supplies — one
//! [`SignalTable`] per vendor — and live with the rest of that vendor's
//! description in [`crate::REGISTRY`]; [`crate::detect_dialect`] runs this over
//! every entry.
//!
//! [`detect_dialect`] accumulates a per-vendor score over the scorable lines
//! and returns the highest-scoring vendor as a [`DialectHint`].  the winner
//! must both meet `MIN_CONFIDENCE_SCORE` and outscore the runner-up by
//! `MARGIN_FACTOR`; otherwise the result is [`DialectHint::Generic`].
//!
//! # Example
//!
//! ```rust
//! use netform_dialects::detect::{MODERATE_SIGNAL, Signal, SignalTable, Test, detect_dialect};
//! use netform_ir::DialectHint;
//!
//! const BRACES: &[Signal] = &[Signal {
//!     weight: MODERATE_SIGNAL,
//!     tests: &[Test::EndsWithAny(&["{"])],
//! }];
//!
//! let tables = [SignalTable {
//!     name: "junos",
//!     signals: BRACES,
//!     interface_types: &[],
//!     comment_prefixes: &["#"],
//!     banner: None,
//! }];
//! let junos_cfg = "interfaces {\n    ge-0/0/0 {\n        unit 0 {\n";
//! assert_eq!(
//!     detect_dialect(junos_cfg, &tables),
//!     DialectHint::Named("junos".into()),
//! );
//!
//! assert_eq!(detect_dialect("", &tables), DialectHint::Generic);
//! ```

use netform_ir::{DialectHint, LiteralTerminator};

/// score for a highly distinctive, dialect-unique pattern (e.g. FortiOS
/// `config <section>`, NX-OS `feature <name>`, Junos top-level stanza names).
pub const STRONG_SIGNAL: i32 = 3;

/// score for a moderately distinctive pattern (e.g. FortiOS `end`/`next`,
/// Junos brace open/close, EOS non-slot and IOS XE speed-prefixed Ethernet
/// interfaces).
pub const MODERATE_SIGNAL: i32 = 2;

/// score for a pattern that weakly suggests a dialect (e.g. Junos trailing
/// semicolons, FortiOS plain `set <field>`, IOS XE wildcard masks in ACLs).
pub const WEAK_SIGNAL: i32 = 1;

/// minimum total score a dialect must reach to be considered detected (at
/// least one strong signal or multiple weaker ones).  below this threshold,
/// the input is too short or too ambiguous to identify.
const MIN_CONFIDENCE_SCORE: i32 = 3;

/// the winning dialect must outscore the runner-up by at least this factor.
/// a value of 2 means the winner needs ≥ 2× the runner-up's score.
const MARGIN_FACTOR: i32 = 2;

/// one thing a scorable line can be asked about.
///
/// a [`Signal`] holds several; the line must satisfy all of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Test {
    /// the line starts with one of these.
    StartsWithAny(&'static [&'static str]),
    /// the line is exactly one of these.
    IsAny(&'static [&'static str]),
    /// the line ends with one of these.
    EndsWithAny(&'static [&'static str]),
    /// the line contains one of these.
    ContainsAny(&'static [&'static str]),
    /// the line carries at least this many whitespace-separated words.
    MinWords(usize),
    /// the word at this index parses as a `u32`.
    WordIsNumber(usize),
    /// the word at this index is a dotted-decimal subnet or wildcard mask.
    WordIsDottedMask(usize),
    /// the word at this index contains a `/`.
    WordContainsSlash(usize),
    /// some word is a dotted-decimal subnet or wildcard mask.
    AnyWordIsDottedMask,
    /// the word at this index is one of these.
    WordIsAny(usize, &'static [&'static str]),
    /// the line is an `interface` line whose name has this shape.
    InterfaceName(NameShape),
    /// the line does not satisfy this test.
    Not(&'static Test),
}

/// the shape of the interface name on an `interface` line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameShape {
    /// the name starts with one of these, case-sensitively.
    StartsWithAny(&'static [&'static str]),
    /// the name contains a `/`, i.e. it carries slot notation.
    ContainsSlash,
    /// the name starts with one of these, whatever its case.  the prefixes
    /// are written in lowercase.
    StartsWithAnyIgnoreCase(&'static [&'static str]),
    /// the name ends in four `/`-separated numeric components
    /// (`rack/slot/instance/port`), ignoring any `.subinterface` suffix.
    FourPartSlot,
    /// the name starts with an interface type another vendor in the running
    /// lists in its [`SignalTable::interface_types`], whatever its case.
    OtherDialectType,
}

/// one pattern a vendor's configuration text carries, and what it is worth.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Signal {
    /// what a matching line adds to this vendor's score, normally one of
    /// [`STRONG_SIGNAL`], [`MODERATE_SIGNAL`] and [`WEAK_SIGNAL`].
    pub weight: i32,
    /// the tests a line must all satisfy to match.
    pub tests: &'static [Test],
}

/// reports whether a line opens a banner, and what closes it.
pub type BannerOpener = fn(&str) -> Option<LiteralTerminator>;

/// the signals one vendor is scored on, and the lines it keeps out of scoring.
#[derive(Debug, Clone, Copy)]
pub struct SignalTable {
    /// the name [`DialectHint::Named`] carries when this vendor wins.
    pub name: &'static str,
    /// every pattern that scores for this vendor.
    pub signals: &'static [Signal],
    /// the interface types this vendor spells, in lowercase.  the other
    /// vendors' [`NameShape::OtherDialectType`] reads them.
    pub interface_types: &'static [&'static str],
    /// the prefixes that open a comment line in this vendor's text.  a line
    /// any vendor in the running reads as a comment scores for none of them.
    pub comment_prefixes: &'static [&'static str],
    /// how this vendor opens a banner, if it has one.  a banner's body is
    /// prose, so the lines of a banner any vendor in the running opens score
    /// for none of them.
    pub banner: Option<BannerOpener>,
}

impl Test {
    fn holds(&self, line: &str, words: &[&str], other_types: &[&str]) -> bool {
        match self {
            Test::StartsWithAny(prefixes) => prefixes.iter().any(|p| line.starts_with(p)),
            Test::IsAny(literals) => literals.contains(&line),
            Test::EndsWithAny(suffixes) => suffixes.iter().any(|s| line.ends_with(s)),
            Test::ContainsAny(needles) => needles.iter().any(|n| line.contains(n)),
            Test::MinWords(count) => words.len() >= *count,
            Test::WordIsNumber(index) => {
                words.get(*index).is_some_and(|w| w.parse::<u32>().is_ok())
            }
            Test::WordIsDottedMask(index) => {
                words.get(*index).is_some_and(|w| looks_like_dotted_mask(w))
            }
            Test::WordContainsSlash(index) => words.get(*index).is_some_and(|w| w.contains('/')),
            Test::AnyWordIsDottedMask => words.iter().any(|w| looks_like_dotted_mask(w)),
            Test::WordIsAny(index, literals) => {
                words.get(*index).is_some_and(|w| literals.contains(w))
            }
            Test::InterfaceName(shape) => match interface_name(line) {
                Some(name) => shape.holds(name, other_types),
                None => false,
            },
            Test::Not(test) => !test.holds(line, words, other_types),
        }
    }
}

impl NameShape {
    fn holds(&self, name: &str, other_types: &[&str]) -> bool {
        match self {
            NameShape::StartsWithAny(prefixes) => prefixes.iter().any(|p| name.starts_with(p)),
            NameShape::ContainsSlash => name.contains('/'),
            NameShape::StartsWithAnyIgnoreCase(prefixes) => {
                starts_with_any_lowercase(name, prefixes)
            }
            NameShape::FourPartSlot => has_four_part_slot(name),
            NameShape::OtherDialectType => starts_with_any_lowercase(name, other_types),
        }
    }
}

impl Signal {
    fn matches(&self, line: &str, words: &[&str], other_types: &[&str]) -> bool {
        self.tests
            .iter()
            .all(|test| test.holds(line, words, other_types))
    }
}

/// detect the likely network-device dialect from configuration text.
///
/// `dialects` is the set of vendors in the running, each with the signals its
/// configuration text carries.  returns [`DialectHint::Named`] with the
/// winner's name, or [`DialectHint::Generic`] when no vendor scores high
/// enough or the runner-up is too close.
pub fn detect_dialect(input: &str, dialects: &[SignalTable]) -> DialectHint {
    let lines: Vec<&str> = input.lines().map(str::trim).collect();
    let mut scores = vec![0i32; dialects.len()];
    let other_types: Vec<Vec<&str>> = (0..dialects.len())
        .map(|own| interface_types_of_the_others(dialects, own))
        .collect();

    for (&line, scorable) in lines.iter().zip(scorable_lines(&lines, dialects)) {
        if !scorable {
            continue;
        }

        let words: Vec<&str> = line.split_whitespace().collect();
        for ((score, table), other_types) in scores.iter_mut().zip(dialects).zip(&other_types) {
            for signal in table.signals {
                if signal.matches(line, &words, other_types) {
                    *score += signal.weight;
                }
            }
        }
    }

    let mut ranked: Vec<(&str, i32)> = dialects
        .iter()
        .map(|table| table.name)
        .zip(scores)
        .collect();
    ranked.sort_by_key(|candidate| std::cmp::Reverse(candidate.1));

    let Some(&(best_name, best_score)) = ranked.first() else {
        return DialectHint::Generic;
    };
    let second_score = ranked.get(1).map_or(0, |candidate| candidate.1);

    if best_score < MIN_CONFIDENCE_SCORE {
        return DialectHint::Generic;
    }
    if best_score < second_score * MARGIN_FACTOR {
        return DialectHint::Generic;
    }

    DialectHint::Named(best_name.to_string())
}

/// the interface name on an `interface` line, or `None` for any other line.
fn interface_name(line: &str) -> Option<&str> {
    line.starts_with("interface ")
        .then(|| line.trim_start_matches("interface "))
}

/// marks the lines that carry configuration syntax; blank lines, comments and
/// banner bodies are excluded.  banners are walked with a cursor, as the parser
/// walks them, so a line inside a body never opens a banner of its own.
fn scorable_lines(lines: &[&str], dialects: &[SignalTable]) -> Vec<bool> {
    let mut scorable: Vec<bool> = lines
        .iter()
        .map(|line| !line.is_empty() && !is_comment(line, dialects))
        .collect();

    let mut idx = 0usize;
    while idx < lines.len() {
        match banner_body_end(lines, idx, dialects) {
            Some(end) => {
                scorable[idx + 1..=end].fill(false);
                idx = end + 1;
            }
            None => idx += 1,
        }
    }

    scorable
}

/// returns `true` if `line` opens a comment in one of `dialects`.
fn is_comment(line: &str, dialects: &[SignalTable]) -> bool {
    dialects
        .iter()
        .flat_map(|table| table.comment_prefixes)
        .any(|prefix| line.starts_with(prefix))
}

/// returns the index of the line closing the banner one of `dialects` opens
/// at `idx`, so its body spans `idx + 1 ..= end`.  `None` when `idx` opens no
/// banner or the delimiter never reappears.
fn banner_body_end(lines: &[&str], idx: usize, dialects: &[SignalTable]) -> Option<usize> {
    let terminator = dialects
        .iter()
        .filter_map(|table| table.banner)
        .find_map(|opens| opens(lines[idx]))?;

    lines[idx + 1..]
        .iter()
        .position(|line| terminator.terminates(line))
        .map(|offset| idx + 1 + offset)
}

/// the interface types every table but the one at `own` lists.
fn interface_types_of_the_others(dialects: &[SignalTable], own: usize) -> Vec<&'static str> {
    dialects
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != own)
        .flat_map(|(_, table)| table.interface_types.iter().copied())
        .collect()
}

/// returns `true` if `name`, lowercased, starts with one of `prefixes`.
fn starts_with_any_lowercase(name: &str, prefixes: &[&str]) -> bool {
    let lower = name.to_ascii_lowercase();
    prefixes.iter().any(|prefix| lower.starts_with(prefix))
}

/// returns `true` if `name` ends in four `/`-separated numeric components,
/// ignoring any `.subinterface` suffix.
fn has_four_part_slot(name: &str) -> bool {
    let base = name.split('.').next().unwrap_or(name);
    let slots: Vec<&str> = base.split('/').collect();

    slots.len() == 4
        && slots[1..].iter().all(|slot| slot.parse::<u32>().is_ok())
        && slots[0]
            .trim_start_matches(|c: char| !c.is_ascii_digit())
            .parse::<u32>()
            .is_ok()
}

/// returns `true` if `s` looks like a dotted-decimal subnet or wildcard mask
/// (e.g. `255.255.255.0` or `0.0.0.255`).
fn looks_like_dotted_mask(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    parts.len() == 4 && parts.iter().all(|p| p.parse::<u8>().is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEYWORD: &[Signal] = &[Signal {
        weight: STRONG_SIGNAL,
        tests: &[Test::StartsWithAny(&["feature "])],
    }];

    /// a table scored on [`KEYWORD`] that keeps nothing out of scoring.
    fn table(name: &'static str) -> SignalTable {
        SignalTable {
            name,
            signals: KEYWORD,
            interface_types: &[],
            comment_prefixes: &[],
            banner: None,
        }
    }

    /// opens a banner on a `motd <delimiter>` line, closed by its delimiter.
    fn motd(line: &str) -> Option<LiteralTerminator> {
        line.strip_prefix("motd ")
            .map(|delimiter| LiteralTerminator::Contains(delimiter.to_string()))
    }

    #[test]
    fn scorable_lines_does_not_reopen_a_banner_inside_a_banner_body() {
        let tables = [SignalTable {
            banner: Some(motd),
            ..table("left")
        }];
        let lines = ["motd ^C", "motd set by netops", "^C", "feature bgp", "x"];
        assert_eq!(
            scorable_lines(&lines, &tables),
            [true, false, false, true, true],
        );
    }

    #[test]
    fn a_comment_in_one_table_scores_for_none() {
        let tables = [
            SignalTable {
                comment_prefixes: &["%"],
                ..table("left")
            },
            table("right"),
        ];
        let lines = ["% feature bgp", "feature bgp", "", "! feature bgp"];
        assert_eq!(scorable_lines(&lines, &tables), [false, true, false, true],);
    }

    #[test]
    fn a_banner_one_table_opens_scores_for_none() {
        let tables = [
            table("left"),
            SignalTable {
                banner: Some(motd),
                ..table("right")
            },
        ];
        let banner = "motd ^C\nfeature bgp\n^C\n";
        assert_eq!(detect_dialect(banner, &tables), DialectHint::Generic);
        assert_eq!(
            scorable_lines(&["motd ^C", "feature bgp"], &tables),
            [true, true],
            "a banner that never closes hides nothing",
        );
    }

    #[test]
    fn without_a_banner_opener_no_line_is_hidden() {
        let lines = ["motd ^C", "feature bgp", "^C"];
        assert_eq!(scorable_lines(&lines, &[table("left")]), [true; 3]);
    }

    #[test]
    fn an_empty_table_set_detects_nothing() {
        assert_eq!(detect_dialect("feature bgp\n", &[]), DialectHint::Generic);
    }

    #[test]
    fn a_lone_table_needs_no_runner_up() {
        assert_eq!(
            detect_dialect("feature bgp\n", &[table("nxos")]),
            DialectHint::Named("nxos".into()),
        );
    }

    #[test]
    fn a_word_test_reads_the_word_at_its_index() {
        let test = Test::WordIsAny(1, &["interfaces", "protocols"]);
        assert!(test.holds("set interfaces", &["set", "interfaces"], &[]));
        assert!(!test.holds("set hostname", &["set", "hostname"], &[]));
        assert!(!test.holds("interfaces", &["interfaces"], &[]));
    }

    #[test]
    fn a_name_prefix_ignores_case_only_when_asked_to() {
        let exact = NameShape::StartsWithAny(&["Bundle-Ether"]);
        let any_case = NameShape::StartsWithAnyIgnoreCase(&["bundle-ether"]);
        assert!(exact.holds("Bundle-Ether1", &[]));
        assert!(!exact.holds("bundle-ether1", &[]));
        assert!(any_case.holds("Bundle-Ether1", &[]));
        assert!(any_case.holds("BUNDLE-ETHER1", &[]));
        assert!(!any_case.holds("Ethernet1", &[]));
    }

    #[test]
    fn a_four_part_slot_is_four_numbers_before_any_subinterface() {
        let shape = NameShape::FourPartSlot;
        assert!(shape.holds("TenGigE0/0/0/1", &[]));
        assert!(shape.holds("TenGigE0/0/0/1.100", &[]));
        assert!(!shape.holds("TenGigE0/0/1", &[]));
        assert!(!shape.holds("TenGigE0/0/0/0/1", &[]));
        assert!(!shape.holds("TenGigE0/RP0/CPU0/1", &[]));
        assert!(!shape.holds("TenGigE/0/0/1", &[]));
    }

    #[test]
    fn a_table_sees_the_other_tables_interface_types_and_not_its_own() {
        const FOREIGN: &[Signal] = &[Signal {
            weight: STRONG_SIGNAL,
            tests: &[Test::InterfaceName(NameShape::OtherDialectType)],
        }];
        let tables = [
            SignalTable {
                signals: FOREIGN,
                interface_types: &["ethernet"],
                ..table("left")
            },
            SignalTable {
                signals: FOREIGN,
                interface_types: &["serial"],
                ..table("right")
            },
        ];
        assert_eq!(
            detect_dialect("interface Ethernet1\n", &tables),
            DialectHint::Named("right".into()),
        );
        assert_eq!(
            detect_dialect("interface SERIAL1\n", &tables),
            DialectHint::Named("left".into()),
        );
        assert_eq!(
            detect_dialect("interface Loopback0\n", &tables),
            DialectHint::Generic,
        );
    }

    #[test]
    fn interface_name_strips_every_leading_keyword() {
        assert_eq!(interface_name("interface Ethernet1"), Some("Ethernet1"));
        assert_eq!(
            interface_name("interface interface Ethernet1"),
            Some("Ethernet1"),
        );
        assert_eq!(interface_name("ip address 10.0.0.1/24"), None);
    }
}

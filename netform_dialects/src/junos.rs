//! Juniper Junos: parser and registry data.
//!
//! Junos is one of the two vendors whose grammar needs real code rather than a
//! rule table — brace blocks, `/* … */` comment regions spanning lines, and
//! quoted values that run past the end of a line.  its parser lives here
//! alongside its detection signals and sample, so the registry entry and the
//! code it points at are one module.
//!
//! # Example
//!
//! ```rust
//! use netform_dialects::junos::parse;
//!
//! let cfg = "interfaces {\n    ge-0/0/0 {\n        disable;\n    }\n}\n";
//! let doc = parse(cfg);
//! assert_eq!(doc.render(), cfg);
//! ```

use crate::detect::{MODERATE_SIGNAL, STRONG_SIGNAL, Signal, Test, WEAK_SIGNAL};
use netform_ir::{
    Dialect, DialectHint, Document, LiteralTerminator, ParsedLineParts, TriviaKind,
    classify_trivia_with_prefixes, ends_inside_quoted_value, parse_parts_with_punctuation,
    parse_with_dialect,
};

/// dialect implementation for Junos-like configuration text.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct JunosDialect;

/// parse text as Junos.
pub fn parse(input: &str) -> Document {
    parse_with_dialect(input, &JunosDialect)
}

impl Dialect for JunosDialect {
    fn dialect_hint(&self) -> DialectHint {
        DialectHint::Named("junos".to_string())
    }

    fn classify_trivia(&self, raw: &str) -> TriviaKind {
        classify_junos_trivia(raw)
    }

    fn parse_parts(&self, raw: &str) -> Option<ParsedLineParts> {
        parse_parts_with_punctuation(raw, PUNCTUATION)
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
        junos_key_hint(parsed)
    }

    fn block_terminator(&self, raw: &str) -> bool {
        matches!(raw.trim(), "}" | "};")
    }

    fn empty_block(&self, opener: &str, _terminator: &str) -> bool {
        opener.trim_end().ends_with('{')
    }

    fn literal_region(&self, raw: &str) -> Option<LiteralTerminator> {
        literal_region(raw)
    }

    fn comment_region(&self, raw: &str) -> Option<LiteralTerminator> {
        comment_region(raw)
    }

    fn quotes_delimit_values(&self) -> bool {
        true
    }

    fn annotations(&self) -> &[&str] {
        ANNOTATIONS
    }
}

/// recognize a Junos line whose double-quoted value is still open at the end of
/// the line, and report what closes it.
///
/// certificates, ssh keys and login banners are emitted as a quoted value
/// spanning many physical lines, in both the braced and the `set` form; the
/// value ends at the next unescaped double quote, wherever on its line that
/// falls.  a self-contained value (`description "uplink";`) and a comment line
/// open no region.
///
/// # Example
///
/// ```rust
/// use netform_dialects::junos::literal_region;
///
/// let region = literal_region("    certificate \"-----BEGIN CERTIFICATE-----").unwrap();
/// assert!(region.terminates("-----END CERTIFICATE-----\";"));
/// assert!(literal_region("    description \"uplink\";").is_none());
/// ```
pub fn literal_region(raw: &str) -> Option<LiteralTerminator> {
    if classify_junos_trivia(raw) != TriviaKind::Content {
        return None;
    }

    ends_inside_quoted_value(raw).then_some(LiteralTerminator::UnescapedQuote)
}

/// recognize a Junos line opening a `/* … */` comment that runs past the end of
/// the line, and report what closes it.
///
/// only a line whose first non-blank text is `/*` opens one, matching what
/// `classify_trivia` already reads as a comment; a trailing `/*` after
/// configuration text opens nothing.
///
/// # Example
///
/// ```rust
/// use netform_dialects::junos::comment_region;
///
/// let region = comment_region("/* rack notes").unwrap();
/// assert!(region.terminates("   row B */"));
/// assert!(comment_region("/* rack notes */").is_none());
/// ```
pub fn comment_region(raw: &str) -> Option<LiteralTerminator> {
    let after_opener = raw.trim_start().strip_prefix("/*")?;

    (!after_opener.contains("*/")).then(|| LiteralTerminator::Contains("*/".to_string()))
}

/// the prefix that opens a Junos line comment.  detection keeps these lines
/// out of scoring; the lines of a `/* … */` comment still score.
pub(crate) const LINE_COMMENT_PREFIXES: &[&str] = &["#"];

fn classify_junos_trivia(raw: &str) -> TriviaKind {
    classify_trivia_with_prefixes(raw, &["#", "/*", "* ", "*/"])
}

const PUNCTUATION: &[char] = &['{', '}', ';'];

/// the marks Junos puts before a statement without changing which statement it is.
const ANNOTATIONS: &[&str] = &["inactive:", "protect:"];

/// the well-known Junos top-level stanza names, each keyed by its own name.
pub(crate) const STANZA_NAMES: &[&str] = &[
    "interfaces",
    "protocols",
    "routing-instances",
    "policy-options",
    "firewall",
    "security",
    "snmp",
    "vlans",
    "chassis",
    "class-of-service",
    "forwarding-options",
    "applications",
    "groups",
    "system",
    "routing-options",
];

fn junos_key_hint(parsed: Option<&ParsedLineParts>) -> Option<String> {
    let parsed = parsed?;
    let mut tokens = std::iter::once(&parsed.head)
        .chain(&parsed.args)
        .map(String::as_str)
        .skip_while(|token| ANNOTATIONS.contains(token));
    let head = tokens.next()?;
    let args = tokens.collect::<Vec<_>>();

    match head {
        _ if STANZA_NAMES.contains(&head) => Some(head.to_string()),
        "set" => set_style_key_hint(&args),
        _ => None,
    }
}

fn set_style_key_hint(args: &[&str]) -> Option<String> {
    match args {
        ["groups", name, rest @ ..] if !matches!(rest, ["groups", ..]) => {
            set_style_key_hint(rest).map(|inner| format!("set-groups:{name}:{inner}"))
        }
        ["routing-instances", name, rest @ ..]
            if matches!(rest, ["protocols" | "routing-options", ..]) =>
        {
            set_style_key_hint(rest).map(|inner| format!("set-routing-instances:{name}:{inner}"))
        }
        [section, rest @ ..] => set_identity_len(section, rest)
            .and_then(|len| rest.get(..len))
            .map(|identity| set_hint(section, identity)),
        [] => None,
    }
}

/// number of leading tokens in a `set` statement's section-relative arguments
/// that form its identity; the remaining tokens are its value.
///
/// `None` means the statement keys on its full text instead.  That is the
/// default because a Junos leaf just as often ends in a set member
/// (`... system-services ssh`) as in a value, and truncating a member would
/// merge distinct statements onto one key.
///
/// a returned length can drop a trailing value (`next-hop <addr>`, bare
/// `qualified-next-hop <addr>`); statements differing only in that value
/// collide on one key, accepted so a value change diffs as an edit rather
/// than an add/remove pair.
fn set_identity_len(section: &str, args: &[&str]) -> Option<usize> {
    match section {
        "system" => system_identity_len(args),
        "security" => security_identity_len(args),
        "snmp" => snmp_identity_len(args),
        "chassis" => chassis_identity_len(args),
        "class-of-service" => class_of_service_identity_len(args),
        "forwarding-options" => forwarding_options_identity_len(args),
        "routing-options" => routing_options_identity_len(args),
        "interfaces" => interfaces_identity_len(args),
        "routing-instances" => routing_instances_identity_len(args),
        "protocols" => protocols_identity_len(args),
        "firewall" => firewall_identity_len(args),
        "vlans" => vlans_identity_len(args),
        "applications" => applications_identity_len(args),
        "policy-options" => policy_options_identity_len(args),
        _ => None,
    }
}

fn system_identity_len(args: &[&str]) -> Option<usize> {
    match args {
        ["host-name" | "domain-name" | "time-zone", _] => Some(1),
        ["location", _, _] => Some(2),
        ["root-authentication", "encrypted-password", _] => Some(2),
        [
            "services",
            "ssh",
            "ciphers" | "macs" | "key-exchange" | "hostkey-algorithm",
            _,
        ] => None,
        ["services", _, _, _] => Some(3),
        [
            "login",
            "user",
            _,
            "authentication",
            "encrypted-password",
            _,
        ] => Some(5),
        ["login", "user", _, "authentication", ..] => None,
        ["login", "user", _, _, ..] => Some(4),
        ["syslog", "host" | "file" | "user", _, _, _] => Some(4),
        _ => None,
    }
}

fn security_identity_len(args: &[&str]) -> Option<usize> {
    match args {
        ["policies", "default-policy", _] => Some(2),
        ["zones", "security-zone", _, "description" | "screen", _] => Some(4),
        ["address-book", _, "address", _, _] => Some(4),
        _ => None,
    }
}

fn snmp_identity_len(args: &[&str]) -> Option<usize> {
    match args {
        ["contact" | "location" | "name", _] => Some(1),
        ["community", _, "authorization", _] => Some(3),
        _ => None,
    }
}

fn chassis_identity_len(args: &[&str]) -> Option<usize> {
    match args {
        ["alarm", _, _, _] => Some(3),
        ["aggregated-devices", _, "device-count", _] => Some(3),
        _ => None,
    }
}

fn class_of_service_identity_len(args: &[&str]) -> Option<usize> {
    match args {
        ["interfaces", _, "scheduler-map", _] => Some(3),
        ["interfaces", _, "unit", _, "scheduler-map", _] => Some(5),
        _ => None,
    }
}

fn forwarding_options_identity_len(args: &[&str]) -> Option<usize> {
    match args {
        ["sampling", "input", _, _] => Some(3),
        _ => None,
    }
}

fn routing_options_identity_len(args: &[&str]) -> Option<usize> {
    match args {
        ["autonomous-system" | "router-id", _] => Some(1),
        ["rib", _, route @ ..] => route_identity_len(route).map(|len| len + 2),
        route => route_identity_len(route),
    }
}

/// a `static`, `aggregate` or `generate` route, at the top of
/// `routing-options` or under one of its `rib`s.
fn route_identity_len(args: &[&str]) -> Option<usize> {
    match args {
        [
            "static" | "aggregate" | "generate",
            "route",
            _,
            "discard" | "reject" | "receive",
        ] => Some(3),
        [
            "static" | "aggregate" | "generate",
            "route",
            _,
            "qualified-next-hop",
            _,
            _,
            ..,
        ] => Some(6),
        ["static" | "aggregate" | "generate", "route", _, _, ..] => Some(4),
        _ => None,
    }
}

fn interfaces_identity_len(args: &[&str]) -> Option<usize> {
    match args {
        [_, "description" | "mtu", _] => Some(2),
        [_, "unit", _, "description" | "vlan-id", _] => Some(4),
        [_, "unit", _, "family", _, "mtu", _] => Some(6),
        [_, "unit", _, "family", _, "filter", "input" | "output", _] => Some(7),
        _ => None,
    }
}

fn routing_instances_identity_len(args: &[&str]) -> Option<usize> {
    match args {
        [
            _,
            "instance-type" | "route-distinguisher" | "description",
            _,
        ] => Some(2),
        _ => None,
    }
}

fn protocols_identity_len(args: &[&str]) -> Option<usize> {
    match args {
        [
            "bgp",
            "group",
            _,
            "type" | "peer-as" | "local-address" | "description",
            _,
        ] => Some(4),
        [
            "bgp",
            "group",
            _,
            "neighbor",
            _,
            "peer-as" | "local-address" | "description",
            _,
        ] => Some(6),
        ["ospf" | "ospf3", "area", _, "interface", _, "metric", _] => Some(6),
        _ => None,
    }
}

fn firewall_identity_len(args: &[&str]) -> Option<usize> {
    match args {
        [
            "policer",
            _,
            "if-exceeding",
            "bandwidth-limit" | "burst-size-limit",
            _,
        ] => Some(4),
        _ => None,
    }
}

fn vlans_identity_len(args: &[&str]) -> Option<usize> {
    match args {
        [_, "vlan-id" | "description" | "l3-interface", _] => Some(2),
        [_, "vxlan", "vni", _] => Some(3),
        _ => None,
    }
}

fn applications_identity_len(args: &[&str]) -> Option<usize> {
    match args {
        [
            "application",
            _,
            "protocol" | "source-port" | "destination-port",
            _,
        ] => Some(3),
        _ => None,
    }
}

fn policy_options_identity_len(args: &[&str]) -> Option<usize> {
    match args {
        ["as-path", _, _] => Some(2),
        _ => None,
    }
}

fn set_hint(section: &str, identity: &[&str]) -> String {
    let mut hint = format!("set-{section}");
    for token in identity {
        hint.push(':');
        hint.push_str(token);
    }
    hint
}

/// the patterns that make configuration text read as Junos: its top-level
/// stanza names in either the hierarchical or the `set` form, and the
/// brace-and-semicolon syntax the hierarchical form is written in.
pub(crate) const SIGNALS: &[Signal] = &[
    Signal {
        weight: STRONG_SIGNAL,
        tests: &[
            Test::StartsWithAny(&["set ", "unset "]),
            Test::WordIsAny(1, STANZA_NAMES),
        ],
    },
    Signal {
        weight: STRONG_SIGNAL,
        tests: &[Test::WordIsAny(0, STANZA_NAMES)],
    },
    Signal {
        weight: MODERATE_SIGNAL,
        tests: &[Test::EndsWithAny(&["{"])],
    },
    Signal {
        weight: MODERATE_SIGNAL,
        tests: &[Test::IsAny(&["}"])],
    },
    Signal {
        weight: MODERATE_SIGNAL,
        tests: &[Test::EndsWithAny(&["};"])],
    },
    Signal {
        weight: WEAK_SIGNAL,
        tests: &[
            Test::EndsWithAny(&[";"]),
            Test::Not(&Test::EndsWithAny(&["};"])),
        ],
    },
];

/// a canonical Junos excerpt.
pub(crate) const SAMPLE: &str = "\
interfaces {
    ge-0/0/0 {
        description uplink-core-a;
        unit 0 {
            family inet {
                address 192.0.2.2/30;
            }
        }
    }
}
protocols {
    bgp {
        group underlay {
            peer-as 65001;
        }
    }
}
";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn junos_comment_classification_supports_hash_and_block_styles() {
        assert_eq!(classify_junos_trivia("# note"), TriviaKind::Comment);
        assert_eq!(classify_junos_trivia("/* note */"), TriviaKind::Comment);
        assert_eq!(classify_junos_trivia("*/"), TriviaKind::Comment);
        assert_eq!(
            classify_junos_trivia("  * continuation"),
            TriviaKind::Comment
        );
        assert_eq!(classify_junos_trivia("interfaces {"), TriviaKind::Content);
    }

    #[test]
    fn star_without_trailing_space_is_not_a_comment() {
        assert_eq!(classify_junos_trivia("*10.0.0.0/8"), TriviaKind::Content);
        assert_eq!(classify_junos_trivia("*[BGP/170]"), TriviaKind::Content);
    }

    #[test]
    fn literal_region_opens_on_an_unclosed_quoted_value() {
        assert_eq!(
            literal_region("                certificate \"-----BEGIN CERTIFICATE-----"),
            Some(LiteralTerminator::UnescapedQuote),
        );
        assert_eq!(
            literal_region("        ssh-rsa \"ssh-rsa AAAAB3Nz"),
            Some(LiteralTerminator::UnescapedQuote),
        );
        assert_eq!(
            literal_region("set system login announcement \"Authorized use only"),
            Some(LiteralTerminator::UnescapedQuote),
        );
    }

    #[test]
    fn literal_region_declines_self_contained_values() {
        assert_eq!(literal_region("    description \"uplink\";"), None);
        assert_eq!(literal_region("set snmp location \"rack 4\""), None);
        assert_eq!(literal_region("interfaces {"), None);
        assert_eq!(literal_region("    }"), None);
        assert_eq!(literal_region("};"), None);
        assert_eq!(literal_region(""), None);
    }

    #[test]
    fn literal_region_declines_unquoted_junos_statements() {
        assert_eq!(literal_region("    apply-groups GRP-DEFAULTS;"), None);
        assert_eq!(literal_region("    apply-groups-except RE1;"), None);
        assert_eq!(
            literal_region("annotate interfaces \"managed by netops\""),
            None,
        );
        assert_eq!(literal_region("    inactive: disable;"), None);
        assert_eq!(
            literal_region("set protocols bgp group PEERS neighbor 10.0.0.1"),
            None,
        );
    }

    #[test]
    fn literal_region_opens_on_an_escaped_quote_in_the_opener() {
        assert_eq!(
            literal_region(r#"    message "say \"hello\" first"#),
            Some(LiteralTerminator::UnescapedQuote),
        );
        assert_eq!(
            literal_region(r#"    message "say \"hello\" first";"#),
            None,
        );
    }

    #[test]
    fn literal_region_declines_a_comment_holding_an_odd_quote() {
        assert_eq!(literal_region("## Last changed by \"admin"), None);
        assert_eq!(literal_region("# unbalanced \" here"), None);
        assert_eq!(literal_region("/* he said \" and left"), None);
        assert_eq!(literal_region(" * still a \" comment"), None);
        assert_eq!(literal_region("*/ trailing \""), None);
    }

    fn comment_terminator() -> Option<LiteralTerminator> {
        Some(LiteralTerminator::Contains("*/".to_string()))
    }

    #[test]
    fn comment_region_opens_on_an_unclosed_block_comment() {
        assert_eq!(comment_region("/* site notes"), comment_terminator());
        assert_eq!(comment_region("    /* uplink notes"), comment_terminator(),);
        assert_eq!(comment_region("/*"), comment_terminator());
    }

    #[test]
    fn comment_region_declines_a_self_contained_block_comment() {
        assert_eq!(comment_region("/* one line */"), None);
        assert_eq!(comment_region("/**/"), None);
        assert_eq!(comment_region("/* a */ /* b"), None);
    }

    #[test]
    fn comment_region_declines_anything_not_opening_with_a_block_comment() {
        assert_eq!(comment_region("## Last changed by admin"), None);
        assert_eq!(comment_region(" * continuation"), None);
        assert_eq!(comment_region("*/"), None);
        assert_eq!(comment_region("interfaces {"), None);
        assert_eq!(comment_region("    host-name router-1; /* note"), None);
        assert_eq!(comment_region(""), None);
    }

    #[test]
    fn a_comment_region_terminator_matches_a_closer_anywhere_on_its_line() {
        let region = comment_region("/* site notes").expect("an open comment");
        assert!(region.terminates(" */"));
        assert!(region.terminates("   row B */"));
        assert!(!region.terminates("   Rack 4, 19\" cabinet"));
    }

    #[test]
    fn junos_tokenization_keeps_brace_and_semicolon_tokens() {
        let parsed = parse_parts_with_punctuation("interfaces {", PUNCTUATION)
            .expect("content should parse");
        assert_eq!(parsed.head, "interfaces");
        assert_eq!(parsed.args, vec!["{"]);

        let parsed = parse_parts_with_punctuation("description \"Uplink to core\";", PUNCTUATION)
            .expect("content should parse");
        assert_eq!(parsed.head, "description");
        assert_eq!(parsed.args, vec!["\"Uplink to core\"", ";"]);
    }

    #[test]
    fn parse_junos_sets_named_dialect_hint() {
        let doc = parse("set system host-name router-1\n");
        assert_eq!(
            doc.metadata.dialect_hint,
            DialectHint::Named("junos".into())
        );
    }

    fn hint(line: &str) -> Option<String> {
        let parsed = parse_parts_with_punctuation(line, PUNCTUATION);
        junos_key_hint(parsed.as_ref())
    }

    /// every distinct statement must land on a distinct key.
    fn assert_all_distinct(lines: &[&str]) {
        let mut seen: Vec<(&str, String)> = Vec::new();
        for line in lines {
            let key = hint(line).unwrap_or_else(|| line.to_string());
            if let Some((other, _)) = seen.iter().find(|(_, k)| *k == key) {
                panic!("`{line}` and `{other}` collide on key `{key}`");
            }
            seen.push((line, key));
        }
    }

    #[test]
    fn key_hint_stanza_headers() {
        for (header, expected) in [
            ("interfaces {", Some("interfaces")),
            ("protocols {", Some("protocols")),
            ("routing-instances {", Some("routing-instances")),
            ("policy-options {", Some("policy-options")),
            ("firewall {", Some("firewall")),
            ("security {", Some("security")),
            ("snmp {", Some("snmp")),
            ("vlans {", Some("vlans")),
            ("chassis {", Some("chassis")),
            ("class-of-service {", Some("class-of-service")),
            ("forwarding-options {", Some("forwarding-options")),
            ("applications {", Some("applications")),
            ("groups {", Some("groups")),
            ("system {", Some("system")),
            ("routing-options {", Some("routing-options")),
            ("inactive: interfaces {", Some("interfaces")),
            ("protect: system {", Some("system")),
            ("protect: inactive: protocols {", Some("protocols")),
            ("inactive: protect: firewall {", Some("firewall")),
            // not a keyed stanza.
            ("event-options {", None),
        ] {
            assert_eq!(hint(header).as_deref(), expected, "{header}");
        }
    }

    #[test]
    fn key_hint_set_statements() {
        for (line, expected) in [
            (
                "set interfaces ge-0/0/0 mtu 9192",
                "set-interfaces:ge-0/0/0:mtu",
            ),
            (
                "set interfaces ge-0/0/1 unit 100 vlan-id 100",
                "set-interfaces:ge-0/0/1:unit:100:vlan-id",
            ),
            (
                "set interfaces ge-0/0/0 unit 0 family inet mtu 1500",
                "set-interfaces:ge-0/0/0:unit:0:family:inet:mtu",
            ),
            (
                "set interfaces lo0 unit 0 family inet filter input PROTECT-RE",
                "set-interfaces:lo0:unit:0:family:inet:filter:input",
            ),
            (
                "set routing-instances VRF1 instance-type vrf",
                "set-routing-instances:VRF1:instance-type",
            ),
            (
                "set routing-instances VRF1 protocols bgp group CE neighbor 192.0.2.2 peer-as 64600",
                "set-routing-instances:VRF1:set-protocols:bgp:group:CE:neighbor:192.0.2.2:peer-as",
            ),
            (
                "set protocols bgp group EXT type external",
                "set-protocols:bgp:group:EXT:type",
            ),
            (
                "set protocols bgp group EXT neighbor 192.0.2.1 peer-as 65100",
                "set-protocols:bgp:group:EXT:neighbor:192.0.2.1:peer-as",
            ),
            (
                "set protocols ospf area 0.0.0.0 interface ge-0/0/0.0 metric 10",
                "set-protocols:ospf:area:0.0.0.0:interface:ge-0/0/0.0:metric",
            ),
            (
                "set firewall policer RATE-LIMIT if-exceeding bandwidth-limit 1m",
                "set-firewall:policer:RATE-LIMIT:if-exceeding:bandwidth-limit",
            ),
            (
                "set security zones security-zone TRUST description \"trusted\"",
                "set-security:zones:security-zone:TRUST:description",
            ),
            (
                "set security address-book global address WEB 10.0.0.1/32",
                "set-security:address-book:global:address:WEB",
            ),
            (
                "set security policies default-policy deny-all",
                "set-security:policies:default-policy",
            ),
            ("set vlans VLAN100 vlan-id 100", "set-vlans:VLAN100:vlan-id"),
            (
                "set vlans VLAN100 vxlan vni 10100",
                "set-vlans:VLAN100:vxlan:vni",
            ),
            (
                "set applications application HTTP destination-port 80",
                "set-applications:application:HTTP:destination-port",
            ),
            (
                "set groups re0 system host-name r1-re0",
                "set-groups:re0:set-system:host-name",
            ),
            (
                "set policy-options as-path TRANSIT \"^64500 .*\"",
                "set-policy-options:as-path:TRANSIT",
            ),
            (
                "set snmp community public authorization read-only",
                "set-snmp:community:public:authorization",
            ),
            ("set snmp location \"rack 4\"", "set-snmp:location"),
            (
                "set chassis alarm management-ethernet link-down ignore",
                "set-chassis:alarm:management-ethernet:link-down",
            ),
            (
                "set chassis aggregated-devices ethernet device-count 8",
                "set-chassis:aggregated-devices:ethernet:device-count",
            ),
            (
                "set class-of-service interfaces ge-0/0/0 scheduler-map SCHED",
                "set-class-of-service:interfaces:ge-0/0/0:scheduler-map",
            ),
            (
                "set class-of-service interfaces ge-0/0/0 unit 0 scheduler-map SCHED",
                "set-class-of-service:interfaces:ge-0/0/0:unit:0:scheduler-map",
            ),
            (
                "set forwarding-options sampling input rate 1000",
                "set-forwarding-options:sampling:input:rate",
            ),
            ("set system host-name router-1", "set-system:host-name"),
            (
                "set system domain-name example.com",
                "set-system:domain-name",
            ),
            ("set system time-zone UTC", "set-system:time-zone"),
            (
                "set system location building \"HQ\"",
                "set-system:location:building",
            ),
            (
                "set system root-authentication encrypted-password \"$6$abc\"",
                "set-system:root-authentication:encrypted-password",
            ),
            (
                "set system services ssh root-login deny",
                "set-system:services:ssh:root-login",
            ),
            (
                "set system login user admin class super-user",
                "set-system:login:user:admin:class",
            ),
            (
                "set system login user admin authentication encrypted-password \"$6$abc\"",
                "set-system:login:user:admin:authentication:encrypted-password",
            ),
            (
                "set system syslog host 10.0.0.2 any any",
                "set-system:syslog:host:10.0.0.2:any",
            ),
            (
                "set system syslog file messages authorization info",
                "set-system:syslog:file:messages:authorization",
            ),
            // static routes key on prefix and attribute.
            (
                "set routing-options static route 0.0.0.0/0 next-hop 10.0.0.1",
                "set-routing-options:static:route:0.0.0.0/0:next-hop",
            ),
            (
                "set routing-options static route 0.0.0.0/0 preference 5",
                "set-routing-options:static:route:0.0.0.0/0:preference",
            ),
            (
                "set routing-options rib inet6.0 static route ::/0 next-hop 2001:db8::1",
                "set-routing-options:rib:inet6.0:static:route:::/0:next-hop",
            ),
            (
                "set routing-options rib inet6.0 static route ::/0 discard",
                "set-routing-options:rib:inet6.0:static:route:::/0",
            ),
            (
                "set routing-options aggregate route 10.0.0.0/8 policy AGG",
                "set-routing-options:aggregate:route:10.0.0.0/8:policy",
            ),
            (
                "set routing-options generate route 0.0.0.0/0 policy GEN",
                "set-routing-options:generate:route:0.0.0.0/0:policy",
            ),
            (
                "set routing-options autonomous-system 65001",
                "set-routing-options:autonomous-system",
            ),
            (
                "set routing-options router-id 10.0.0.1",
                "set-routing-options:router-id",
            ),
            (
                "set routing-options static route 10.0.0.0/8 qualified-next-hop 192.0.2.1 preference 10",
                "set-routing-options:static:route:10.0.0.0/8:qualified-next-hop:192.0.2.1:preference",
            ),
            (
                "set routing-options rib inet6.0 static route ::/0 qualified-next-hop 2001:db8::1 metric 5",
                "set-routing-options:rib:inet6.0:static:route:::/0:qualified-next-hop:2001:db8::1:metric",
            ),
            // a bare qualified-next-hop keys on the attribute: a documented
            // collision, as for `next-hop`.
            (
                "set routing-options static route 10.0.0.0/8 qualified-next-hop 192.0.2.1",
                "set-routing-options:static:route:10.0.0.0/8:qualified-next-hop",
            ),
        ] {
            assert_eq!(hint(line).as_deref(), Some(expected), "{line}");
        }
    }

    #[test]
    fn key_hint_set_statements_keyed_on_full_text() {
        for line in [
            // membership leaves: one statement per member.
            "set security zones security-zone TRUST host-inbound-traffic system-services dhcp",
            "set security nat source rule-set NAT-OUT from zone TRUST",
            "set system name-server 8.8.8.8",
            "set system ntp server 10.0.0.1",
            "set system authentication-order radius",
            "set system no-redirects",
            "set interfaces ge-0/0/0 unit 0 family inet address 10.0.0.1/24",
            "set routing-instances VRF1 interface ge-0/0/0.0",
            "set protocols bgp group EXT neighbor 192.0.2.1",
            "set protocols ospf area 0.0.0.0 interface ge-0/0/0.0",
            "set firewall filter PROTECT-RE term 10 from protocol tcp",
            "set firewall filter PROTECT-RE term 10 then accept",
            "set applications application-set WEB-APPS application HTTP",
            "set policy-options prefix-list INTERNAL 10.0.0.0/8",
            "set policy-options community CUST-A members 65001:100",
            "set policy-options policy-statement EXPORT-BGP term 10 then accept",
            "set groups GRP-DEFAULTS system services ssh",
            // multi-value leaves.
            "set protocols bgp group EXT import TRANSIT-IN",
            "set routing-instances VRF1 vrf-target target:65001:1",
            "set system services ssh ciphers aes256-ctr",
            "set system services ssh macs hmac-sha2-256",
            "set system services ssh key-exchange ecdh-sha2-nistp256",
            "set system services ssh hostkey-algorithm ssh-ed25519",
            // ssh keys: a root or user stanza carries several of each kind.
            "set system root-authentication ssh-rsa \"AAAAB3NzaC1yc2E\"",
            "set system root-authentication ssh-ed25519 \"AAAAB3NzaC1yc2E\"",
            "set system root-authentication ssh-ecdsa \"AAAAB3NzaC1yc2E\"",
            "set system root-authentication ssh-dss \"AAAAB3NzaC1yc2E\"",
            "set system login user admin authentication ssh-rsa \"AAAAB3NzaC1yc2E\"",
            "set system login user admin authentication ssh-ed25519 \"AAAAC3NzaC1lZDI\"",
            // bare routes.
            "set routing-options static route 10.0.0.0/8",
            "set routing-options rib inet6.0 static route ::/0",
            // unknown section.
            "set event-options policy DUMP-ON-SNMPD",
            "set groups a groups b system host-name r1",
        ] {
            assert_eq!(hint(line), None, "{line}");
        }
    }

    #[test]
    fn key_hint_set_statements_under_one_object_stay_distinct() {
        assert_all_distinct(&[
            "set interfaces ge-0/0/0 description uplink",
            "set interfaces ge-0/0/0 mtu 9192",
            "set interfaces ge-0/0/0 unit 0 description core",
            "set interfaces ge-0/0/0 unit 0 family inet mtu 1500",
            "set interfaces ge-0/0/0 unit 0 family inet6 mtu 1500",
            "set interfaces lo0 unit 0 family inet filter input PROTECT-RE",
            "set interfaces lo0 unit 0 family inet filter output EGRESS",
            "set routing-instances VRF1 instance-type vrf",
            "set routing-instances VRF1 route-distinguisher 65001:1",
            "set routing-instances VRF2 route-distinguisher 65001:2",
            "set protocols bgp group EXT type external",
            "set protocols bgp group EXT peer-as 65100",
            "set protocols bgp group EXT neighbor 192.0.2.1 peer-as 65100",
            "set protocols bgp group EXT neighbor 192.0.2.2 peer-as 65200",
            "set routing-instances VRF1 protocols bgp group EXT neighbor 192.0.2.1 peer-as 65100",
            "set firewall policer LIMIT if-exceeding bandwidth-limit 1m",
            "set firewall policer LIMIT if-exceeding burst-size-limit 15k",
            "set vlans V100 vlan-id 100",
            "set vlans V100 l3-interface irb.100",
            "set vlans V200 vlan-id 200",
            "set applications application WEB protocol tcp",
            "set applications application WEB destination-port 8080",
            "set groups re0 system host-name r1-re0",
            "set groups re1 system host-name r1-re1",
            "set system host-name r1",
        ]);
    }

    #[test]
    fn key_hint_set_snmp_distinguishes_communities() {
        assert_all_distinct(&[
            "set snmp community public authorization read-only",
            "set snmp community private authorization read-write",
            "set snmp location \"rack 4\"",
            "set snmp contact ops@example.com",
        ]);
    }

    #[test]
    fn key_hint_set_class_of_service_distinguishes_interfaces() {
        assert_all_distinct(&[
            "set class-of-service interfaces ge-0/0/0 scheduler-map SCHED-A",
            "set class-of-service interfaces ge-0/0/1 scheduler-map SCHED-B",
            "set class-of-service interfaces ge-0/0/0 unit 0 scheduler-map SCHED-C",
        ]);
    }

    #[test]
    fn key_hint_set_system_root_authentication_distinguishes_entries() {
        assert_all_distinct(&[
            "set system root-authentication encrypted-password \"$6$abc\"",
            "set system root-authentication ssh-rsa \"AAAAB3NzaC1yc2E ops@a\"",
            "set system root-authentication ssh-rsa \"AAAAB3NzaC1yc2E ops@b\"",
            "set system root-authentication ssh-ed25519 \"AAAAC3NzaC1lZDI\"",
        ]);
    }

    #[test]
    fn key_hint_set_system_services_distinguishes_multi_value_leaves() {
        assert_all_distinct(&[
            "set system services ssh root-login deny",
            "set system services ssh ciphers aes256-ctr",
            "set system services ssh ciphers aes128-ctr",
            "set system services ssh macs hmac-sha2-256",
            "set system services ssh macs hmac-sha2-512",
            "set system services ssh key-exchange ecdh-sha2-nistp256",
            "set system services ssh key-exchange group14-sha1",
            "set system services ssh hostkey-algorithm ssh-rsa",
            "set system services ssh hostkey-algorithm ssh-ed25519",
        ]);
    }

    #[test]
    fn key_hint_set_system_login_distinguishes_authentication_entries() {
        assert_all_distinct(&[
            "set system login user admin class super-user",
            "set system login user admin authentication encrypted-password \"$6$abc\"",
            "set system login user admin authentication ssh-rsa \"AAAAB3NzaC1yc2E ops@a\"",
            "set system login user admin authentication ssh-rsa \"AAAAB3NzaC1yc2E ops@b\"",
            "set system login user admin authentication ssh-ed25519 \"AAAAC3NzaC1lZDI\"",
            "set system login user ops authentication encrypted-password \"$6$def\"",
        ]);
    }

    #[test]
    fn key_hint_set_system_distinguishes_statements() {
        assert_all_distinct(&[
            "set system host-name router-1",
            "set system domain-name example.com",
            "set system time-zone UTC",
            "set system name-server 8.8.8.8",
            "set system name-server 1.1.1.1",
            "set system services ssh root-login deny",
            "set system services ssh protocol-version v2",
            "set system services netconf ssh",
            "set system login user admin class super-user",
            "set system login user admin uid 2000",
            "set system login user ops class read-only",
            "set system syslog host 10.0.0.2 any any",
            "set system syslog host 10.0.0.2 authorization info",
            "set system syslog host 10.0.0.3 any any",
            "set system ntp server 10.0.0.1",
            "set system ntp server 10.0.0.2",
        ]);
    }

    #[test]
    fn key_hint_set_routing_options_next_hop_type_flag_keys_on_prefix() {
        for flag in ["discard", "reject", "receive"] {
            assert_eq!(
                hint(&format!(
                    "set routing-options static route 10.0.0.0/8 {flag}"
                )),
                Some("set-routing-options:static:route:10.0.0.0/8".into()),
                "`{flag}` must key on the route so swapping one for another is a value change",
            );
        }
    }

    #[test]
    fn key_hint_set_routing_options_distinguishes_statements() {
        assert_all_distinct(&[
            "set routing-options autonomous-system 65001",
            "set routing-options router-id 10.0.0.1",
            "set routing-options static route 0.0.0.0/0 next-hop 10.0.0.1",
            "set routing-options static route 10.0.0.0/8 next-hop 10.0.0.2",
            "set routing-options rib inet6.0 static route ::/0 next-hop 2001:db8::1",
            "set routing-options forwarding-table export LOAD-BALANCE",
        ]);
    }

    #[test]
    fn key_hint_set_routing_options_distinguishes_route_attributes() {
        assert_all_distinct(&[
            "set routing-options static route 10.0.0.0/8 next-hop 192.0.2.1",
            "set routing-options static route 10.0.0.0/8 preference 5",
            "set routing-options static route 10.0.0.0/8 metric 10",
            "set routing-options static route 10.0.0.0/8 tag 100",
            "set routing-options static route 10.0.0.0/8 no-readvertise",
            "set routing-options static route 10.0.0.0/8 resolve",
            "set routing-options rib inet6.0 static route ::/0 next-hop 2001:db8::1",
            "set routing-options rib inet6.0 static route ::/0 preference 5",
        ]);
    }

    #[test]
    fn key_hint_set_routing_options_distinguishes_qualified_next_hop_attributes() {
        assert_all_distinct(&[
            "set routing-options static route 10.0.0.0/8 preference 5",
            "set routing-options static route 10.0.0.0/8 qualified-next-hop 192.0.2.1 preference 10",
            "set routing-options static route 10.0.0.0/8 qualified-next-hop 192.0.2.1 metric 5",
            "set routing-options static route 10.0.0.0/8 qualified-next-hop 192.0.2.2 preference 20",
            "set routing-options rib inet6.0 static route ::/0 qualified-next-hop 2001:db8::1 preference 10",
            "set routing-options rib inet6.0 static route ::/0 qualified-next-hop 2001:db8::1 metric 5",
        ]);
    }

    #[test]
    fn key_hint_set_routing_options_value_change_keeps_identity() {
        assert_eq!(
            hint("set routing-options static route 0.0.0.0/0 next-hop 10.0.0.1"),
            hint("set routing-options static route 0.0.0.0/0 next-hop 10.0.0.9"),
        );
    }

    #[test]
    fn key_hint_none_on_empty() {
        assert_eq!(junos_key_hint(None), None);
    }

    #[test]
    fn only_an_opener_directly_above_its_closer_is_an_empty_block() {
        use netform_ir::Node;

        let rows: [(&str, &[&str]); 4] = [
            (
                "interfaces {\n    ge-0/0/0 { \n    }\n}\n",
                &["interfaces {", "ge-0/0/0 {"],
            ),
            ("interfaces {\n    ge-0/0/0 {\n}\n", &["interfaces {"]),
            ("ge-0/0/0 {\nunit 0;\n}\n", &[]),
            (
                "interfaces {\n    ge-0/0/0 {\n    disable;\n    }\n}\n",
                &["interfaces {"],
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

    #[test]
    fn closing_braces_attach_as_block_footers() {
        use netform_ir::Node;

        let cfg = "\
interfaces {
    ge-0/0/0 {
        disable;
    }
}
";
        let doc = parse(cfg);
        assert_eq!(doc.render(), cfg, "round trip must stay byte-for-byte");

        // the outer `}` closes `interfaces` and lands in its footer.
        assert_eq!(doc.roots.len(), 1, "the terminator is no longer a sibling");
        let Some(Node::Block(interfaces)) = doc.node(doc.roots[0]) else {
            panic!("expected an interfaces block at the root");
        };
        assert_eq!(interfaces.header.raw, "interfaces {");
        assert_eq!(
            interfaces.footer.as_ref().map(|f| f.raw.as_str()),
            Some("}"),
        );

        // the inner `}` closes the nested `ge-0/0/0` block.
        assert_eq!(interfaces.children.len(), 1);
        let Some(Node::Block(intf)) = doc.node(interfaces.children[0]) else {
            panic!("expected a ge-0/0/0 block nested in interfaces");
        };
        assert_eq!(intf.header.raw, "    ge-0/0/0 {");
        assert_eq!(intf.footer.as_ref().map(|f| f.raw.as_str()), Some("    }"));
    }

    #[test]
    fn semicolon_brace_terminator_attaches_as_footer() {
        use netform_ir::Node;

        // some Junos stanzas close with `};`; it is treated as a terminator too.
        let cfg = "policy-options {\n    community NO-EXPORT members no-export;\n};\n";
        let doc = parse(cfg);
        assert_eq!(doc.render(), cfg);
        let Some(Node::Block(block)) = doc.node(doc.roots[0]) else {
            panic!("expected a policy-options block");
        };
        assert_eq!(block.footer.as_ref().map(|f| f.raw.as_str()), Some("};"));
    }
}

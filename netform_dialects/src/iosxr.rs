//! Cisco IOS XR as registry data.

use crate::IosRules;
use crate::detect::{MODERATE_SIGNAL, NameShape, STRONG_SIGNAL, Signal, Test};
use crate::ios_like::IosLikeDialect;
use crate::iosxe::UNPARSED_INTERFACE_TYPES as UNPARSED_IOSXE_INTERFACE_TYPES;
use crate::rules::{ArgGuard, KeyRule, KeyRuleAction};
use netform_ir::{Document, ParsedLineParts, parse_with_dialect};

/// IOS XR key-hint data.
pub(crate) const RULES: IosRules = IosRules {
    interface_types: &[
        "gigabitethernet",
        "bundle-ether",
        "hundredgige",
        "fortygige",
        "tunnel-ip",
        "loopback",
        "pw-ether",
        "mgmteth",
        "tengige",
        "bvi",
        "nve",
    ],
    vrf_keyword: "vrf",
    extra_router_protos: &["isis"],
    route_distance_is_identity: false,
    key_rules: &[
        KeyRule {
            head: "route-policy",
            guards: &[],
            action: KeyRuleAction::key("route-policy", &[0]),
        },
        KeyRule {
            head: "prefix-set",
            guards: &[],
            action: KeyRuleAction::key("prefix-set", &[0]),
        },
        KeyRule {
            head: "as-path-set",
            guards: &[],
            action: KeyRuleAction::key("as-path-set", &[0]),
        },
        KeyRule {
            head: "community-set",
            guards: &[],
            action: KeyRuleAction::key("community-set", &[0]),
        },
        KeyRule {
            head: "extcommunity-set",
            guards: &[],
            action: KeyRuleAction::key("extcommunity-set", &[0, 1]),
        },
        KeyRule {
            head: "extcommunity-set",
            guards: &[],
            action: KeyRuleAction::key("extcommunity-set", &[0]),
        },
        KeyRule {
            head: "rd-set",
            guards: &[],
            action: KeyRuleAction::key("rd-set", &[0]),
        },
        KeyRule {
            head: "neighbor-group",
            guards: &[],
            action: KeyRuleAction::key("neighbor-group", &[0]),
        },
        KeyRule {
            head: "af-group",
            guards: &[],
            action: KeyRuleAction::key("af-group", &[0]),
        },
        KeyRule {
            head: "session-group",
            guards: &[],
            action: KeyRuleAction::key("session-group", &[0]),
        },
        KeyRule {
            head: "ipv4",
            guards: &[ArgGuard::new(0, &["access-list"])],
            action: KeyRuleAction::key("ipv4-access-list", &[1]),
        },
    ],
};

/// the IOS XR dialect profile, including its delimiter-terminated policy and
/// set blocks.
pub(crate) const DIALECT: IosLikeDialect = IosLikeDialect::new("iosxr", key_hint)
    .with_block_terminator(is_block_terminator)
    .with_empty_block(is_empty_block);

/// report whether `raw` closes an IOS XR block.
///
/// a bare `end` is not one: it closes the configuration session.
fn is_block_terminator(raw: &str) -> bool {
    matches!(
        raw.trim(),
        "end-policy" | "end-set" | "end-class-map" | "end-policy-map" | "end-group"
    )
}

/// report whether `opener` heads the kind of block that `terminator` closes.
fn is_empty_block(opener: &str, terminator: &str) -> bool {
    let Some(head) = opener.split_whitespace().next() else {
        return false;
    };
    match terminator.trim() {
        "end-policy" => head == "route-policy",
        "end-set" => head.ends_with("-set") && head != "end-set",
        "end-class-map" => head == "class-map",
        "end-policy-map" => head == "policy-map",
        "end-group" => head == "group",
        _ => false,
    }
}

/// derive a stable identity key for an IOS XR configuration line.
pub(crate) fn key_hint(parsed: Option<&ParsedLineParts>) -> Option<String> {
    RULES.key_hint(parsed)
}

/// parse text as IOS XR.
pub fn parse(input: &str) -> Document {
    parse_with_dialect(input, &DIALECT)
}

/// the interface types only IOS XR spells, in lowercase.
const XR_ONLY_INTERFACE_TYPES: &[&str] =
    &["bundle-ether", "bvi", "mgmteth", "pw-ether", "tunnel-ip"];

/// the patterns that make configuration text read as IOS XR: Routing Policy
/// Language and its `*-set` families, the BGP group templates, `ipv4`-scoped
/// addressing, and the interface names only XR spells.
pub(crate) const SIGNALS: &[Signal] = &[
    Signal {
        weight: STRONG_SIGNAL,
        tests: &[Test::InterfaceName(NameShape::StartsWithAnyIgnoreCase(
            XR_ONLY_INTERFACE_TYPES,
        ))],
    },
    // a name in XR's four-part rack/slot/instance/port notation whose type no
    // other vendor spells.  it leaves out the names the signal above scores,
    // so no interface line counts twice.
    Signal {
        weight: STRONG_SIGNAL,
        tests: &[
            Test::InterfaceName(NameShape::FourPartSlot),
            Test::Not(&Test::InterfaceName(NameShape::StartsWithAnyIgnoreCase(
                XR_ONLY_INTERFACE_TYPES,
            ))),
            Test::Not(&Test::InterfaceName(NameShape::OtherDialectType)),
            Test::Not(&Test::InterfaceName(NameShape::StartsWithAnyIgnoreCase(
                UNPARSED_IOSXE_INTERFACE_TYPES,
            ))),
        ],
    },
    Signal {
        weight: STRONG_SIGNAL,
        tests: &[Test::StartsWithAny(&[
            "route-policy ",
            "prefix-set ",
            "as-path-set ",
            "community-set ",
            "extcommunity-set ",
            "rd-set ",
        ])],
    },
    Signal {
        weight: MODERATE_SIGNAL,
        tests: &[Test::IsAny(&["end-policy", "end-set"])],
    },
    Signal {
        weight: STRONG_SIGNAL,
        tests: &[Test::StartsWithAny(&[
            "neighbor-group ",
            "af-group ",
            "session-group ",
        ])],
    },
    Signal {
        weight: MODERATE_SIGNAL,
        tests: &[Test::StartsWithAny(&["ipv4 address ", "ipv4 access-list "])],
    },
];

/// a canonical IOS XR excerpt.
pub(crate) const SAMPLE: &str = "\
interface HundredGigE0/0/0/0
 description spine-uplink-1
 ipv4 address 192.0.2.2 255.255.255.252
interface Bundle-Ether10
 description core-bundle
route-policy PASS-ALL
  pass
end-policy
prefix-set CUSTOMER-V4
  198.51.100.0/24
end-set
";

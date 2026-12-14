//! The `${VAR}` placeholder vocabulary and grammar (ADR-0161 Decision 10) —
//! the single home of the syntax every plugin-declared value may embed:
//!
//! - built-ins: `${PLUGIN_ROOT}` / `${PLUGIN_DATA}`, plus the `CLAUDE_*`
//!   aliases so Claude-format packages resolve the same roots;
//! - user variables: `${NAME}` / `${NAME:-default}`, resolved at install
//!   time from the consent dialog's opt-in, then the host environment, then
//!   the declared `:-` default ([`replacement`]);
//! - grammar: [`scan`] walks a value once and hands back every `${...}`
//!   occurrence with a typed [`Violation`] verdict; [`user_tokens`],
//!   [`user_names`], and [`validate_grammar`] all derive from it, so "what
//!   is a placeholder" and "which shapes are legal" cannot disagree.
//!
//! Behavior red line: an unterminated `${` (no closing `}`) is NOT a
//! violation — the scan stops there and reports nothing for it. [`scan`]
//! preserves that semantics bit for bit; loosening it is a behavior change,
//! not a cleanup.
//!
//! The module speaks typed verdicts only. Error construction (the
//! `invalid_mcp` phrasing with its field / server / path attribution) stays
//! with the consumers in `format.rs` / `install.rs`.

use std::path::Path;

/// Which base directory a built-in spelling expands to at install time.
#[derive(Clone, Copy)]
pub(crate) enum BuiltinBase {
    Root,
    Data,
}

/// The built-in variable roster: every spelling, paired with the base it
/// expands to. All matching and expansion routes through this one list.
pub(crate) const BUILTIN_SPELLINGS: [(&str, BuiltinBase); 4] = [
    ("PLUGIN_ROOT", BuiltinBase::Root),
    ("CLAUDE_PLUGIN_ROOT", BuiltinBase::Root),
    ("PLUGIN_DATA", BuiltinBase::Data),
    ("CLAUDE_PLUGIN_DATA", BuiltinBase::Data),
];

/// Whether `name` (bare, no sigils) is a built-in variable spelling.
fn is_builtin_name(name: &str) -> bool {
    BUILTIN_SPELLINGS.iter().any(|(known, _)| *known == name)
}

/// The full `${NAME}` token for a bare spelling.
pub(crate) fn builtin_token(name: &str) -> String {
    format!("${{{name}}}")
}

/// A grammar verdict for one `${...}` occurrence. The install-time ladder
/// substitutes `:-` defaults verbatim and never rescans, so a nested
/// placeholder in the default (the scan cuts at the first `}` and the
/// install would substitute the truncated fragment) or a default on a
/// built-in would land in the persisted config as a literal `${...}` token.
/// An empty variable name is refused with or without a default: `${}` would
/// otherwise persist verbatim, invisible on the consent face and in the
/// installed result (#1795).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Violation {
    EmptyName,
    NestedDefault,
    DefaultOnBuiltin,
}

impl Violation {
    /// The refusal phrase, embedded verbatim in the parse-time message.
    pub(crate) fn why(&self) -> &'static str {
        match self {
            Violation::EmptyName => "an empty variable name; the placeholder must name a variable",
            Violation::NestedDefault => {
                "a nested placeholder in the default; defaults must be plain text"
            }
            Violation::DefaultOnBuiltin => {
                "a default on a built-in variable; defaults must be plain text"
            }
        }
    }
}

/// One `${...}` occurrence: the variable name, the `:-` fallback when the
/// declaration carries one, the exact `${...}` text for substitution, and
/// the grammar verdict (`None` = legal shape).
pub(crate) struct Occurrence<'a> {
    pub name: &'a str,
    pub default: Option<&'a str>,
    pub token: &'a str,
    pub violation: Option<Violation>,
}

/// Every `${...}` occurrence in order, built-ins and malformed shapes
/// included. The one scan loop in the codebase: unterminated `${` stops the
/// walk (see the module red line), and each occurrence is cut at its first
/// `}`.
fn scan(value: &str) -> Vec<Occurrence<'_>> {
    let mut out = Vec::new();
    let mut rest = value;
    while let Some(start) = rest.find("${") {
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            break;
        };
        let inner = &after[..end];
        let (name, default) = match inner.split_once(":-") {
            Some((name, default)) => (name, Some(default)),
            None => (inner, None),
        };
        let violation = if name.is_empty() {
            Some(Violation::EmptyName)
        } else {
            match default {
                Some(d) if d.contains("${") => Some(Violation::NestedDefault),
                Some(_) if is_builtin_name(name) => Some(Violation::DefaultOnBuiltin),
                _ => None,
            }
        };
        out.push(Occurrence {
            name,
            default,
            token: &rest[start..start + 2 + end + 1],
            violation,
        });
        rest = &after[end + 1..];
    }
    out
}

/// The first grammar violation as the consumers phrase it: the offending
/// `${...}` token plus its typed verdict.
pub(crate) struct GrammarVerdict<'a> {
    pub token: &'a str,
    pub violation: Violation,
}

/// The first grammar violation in the value, if any.
pub(crate) fn validate_grammar(value: &str) -> Option<GrammarVerdict<'_>> {
    scan(value).into_iter().find_map(|o| {
        Some(GrammarVerdict {
            token: o.token,
            violation: o.violation?,
        })
    })
}

/// Every legal non-built-in `${NAME}` / `${NAME:-default}` occurrence in
/// order — the scan minus built-ins and grammar-violating shapes, filtered
/// here and only here. The parse refuses violating values before any
/// consumer runs, so the install ladder only ever sees this list.
pub(crate) fn user_tokens(value: &str) -> Vec<Occurrence<'_>> {
    scan(value)
        .into_iter()
        .filter(|o| o.violation.is_none() && !is_builtin_name(o.name))
        .collect()
}

/// Every distinct legal non-built-in variable name, in first-seen order.
pub(crate) fn user_names(value: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for occurrence in user_tokens(value) {
        if !out.iter().any(|known| known == occurrence.name) {
            out.push(occurrence.name.to_string());
        }
    }
    out
}

/// Expand the install-time built-ins (ADR-0161 Decision 10). Paths are
/// absolute by construction (the plugins root resolves through app-data).
/// The Claude spellings are accepted as aliases so Claude-format packages
/// resolve their own root/data the same way.
pub(crate) fn expand_builtins(value: &str, root: &Path, data: &Path) -> String {
    let root = root.to_string_lossy();
    let data = data.to_string_lossy();
    let mut expanded = value.to_string();
    for (name, base) in BUILTIN_SPELLINGS {
        let target = match base {
            BuiltinBase::Root => root.as_ref(),
            BuiltinBase::Data => data.as_ref(),
        };
        expanded = expanded.replace(&builtin_token(name), target);
    }
    expanded
}

/// The replacement text for one placeholder occurrence: the host value when
/// the user opted in and the variable is set, else the declared `:-`
/// default. `None` leaves the token unresolved — the caller refuses or
/// queues the keychain fill.
pub(crate) fn replacement(var: &str, default: Option<&str>, opted_in: bool) -> Option<String> {
    if opted_in {
        std::env::var(var)
            .ok()
            .or_else(|| default.map(str::to_string))
    } else {
        default.map(str::to_string)
    }
}

/// The token's inner text when the whole value is exactly one
/// non-built-in `${...}` — the variable name alone for a bare
/// `${NAME}`, the `NAME:-default` text for a default-carrying one.
pub(crate) fn exact_placeholder(value: &str) -> Option<&str> {
    let inner = value.strip_prefix("${")?.strip_suffix('}')?;
    if inner.is_empty() || inner.contains(['{', '}', '$']) || is_builtin_name(inner) {
        return None;
    }
    Some(inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_reports_each_occurrence_with_its_verdict() {
        // Clean values: user variables, built-ins, and `:-` defaults all
        // scan, with the exact token slices for substitution.
        let got: Vec<(&str, Option<&str>, &str, bool)> =
            scan("${FOO:-bar} mid ${PLUGIN_ROOT} t ${FOO}")
                .into_iter()
                .map(|o| (o.name, o.default, o.token, o.violation.is_some()))
                .collect();
        assert_eq!(
            got,
            vec![
                ("FOO", Some("bar"), "${FOO:-bar}", false),
                ("PLUGIN_ROOT", None, "${PLUGIN_ROOT}", false),
                ("FOO", None, "${FOO}", false),
            ]
        );

        // Red line: an unterminated `${` is not a violation; the walk stops.
        assert!(scan("lead ${FOO").is_empty());
        assert!(validate_grammar("lead ${FOO").is_none());

        // Each violation kind with its exact refusal phrase.
        let cases = [
            ("${}", Violation::EmptyName.why()),
            ("${:-safe}", Violation::EmptyName.why()),
            ("x ${FOO:-${BAR}} y", Violation::NestedDefault.why()),
            ("${PLUGIN_ROOT:-/tmp}", Violation::DefaultOnBuiltin.why()),
            (
                "${CLAUDE_PLUGIN_DATA:-x}",
                Violation::DefaultOnBuiltin.why(),
            ),
        ];
        for (value, why) in cases {
            let verdict = validate_grammar(value)
                .unwrap_or_else(|| panic!("expected a violation for {value}"));
            assert_eq!(verdict.violation.why(), why, "verdict for {value}");
            assert!(
                value.contains(verdict.token),
                "token `{}` not in `{value}`",
                verdict.token
            );
        }

        // The first violation in scan order wins; a clean mix stays clean.
        // The token is cut at the FIRST `}` — the truncated fragment the
        // install would substitute is exactly why the verdict exists.
        assert_eq!(
            validate_grammar("pre ${FOO:-${BAR}} post ${}")
                .unwrap()
                .token,
            "${FOO:-${BAR}"
        );
        assert!(validate_grammar("${FOO:-bar} ${PLUGIN_ROOT}").is_none());
    }

    #[test]
    fn user_tokens_drop_builtins_and_violations_and_names_dedupe() {
        let value = "${PLUGIN_ROOT}/bin ${FOO:-1} ${BAR} ${FOO} ${} ${Q:-${Z}}";
        let got: Vec<(&str, Option<&str>, &str)> = user_tokens(value)
            .into_iter()
            .map(|o| (o.name, o.default, o.token))
            .collect();
        assert_eq!(
            got,
            vec![
                ("FOO", Some("1"), "${FOO:-1}"),
                ("BAR", None, "${BAR}"),
                ("FOO", None, "${FOO}"),
            ]
        );
        assert_eq!(
            user_names(value),
            vec!["FOO".to_string(), "BAR".to_string()]
        );
    }

    #[test]
    fn the_roster_expands_and_classifies_as_one() {
        for name in [
            "PLUGIN_ROOT",
            "PLUGIN_DATA",
            "CLAUDE_PLUGIN_ROOT",
            "CLAUDE_PLUGIN_DATA",
        ] {
            assert!(is_builtin_name(name), "{name} fell off the roster");
        }
        assert!(!is_builtin_name("plugin_root"), "roster is case-sensitive");
        assert!(!is_builtin_name("FOO"));

        let root = Path::new("/plugins/p1/versions/1.0.0");
        let data = Path::new("/appdata/plugins/p1");
        assert_eq!(
            expand_builtins(
                "${PLUGIN_ROOT}/b ${CLAUDE_PLUGIN_ROOT}/x ${PLUGIN_DATA}/d ${CLAUDE_PLUGIN_DATA}/y",
                root,
                data
            ),
            "/plugins/p1/versions/1.0.0/b /plugins/p1/versions/1.0.0/x \
             /appdata/plugins/p1/d /appdata/plugins/p1/y"
        );
        assert_eq!(expand_builtins("plain ${FOO}", root, data), "plain ${FOO}");

        assert_eq!(exact_placeholder("${FOO}"), Some("FOO"));
        assert_eq!(exact_placeholder("${FOO:-d}"), Some("FOO:-d"));
        assert_eq!(exact_placeholder("pre ${FOO}"), None);
        assert_eq!(exact_placeholder("${FOO} post"), None);
        assert_eq!(exact_placeholder("${PLUGIN_ROOT}"), None);
        assert_eq!(exact_placeholder("${}"), None);
        assert_eq!(exact_placeholder("${F}O"), None);
    }

    #[test]
    fn each_roster_name_pins_exactly_one_base() {
        for (name, _) in BUILTIN_SPELLINGS {
            let count = BUILTIN_SPELLINGS
                .iter()
                .filter(|(known, _)| *known == name)
                .count();
            assert_eq!(
                count, 1,
                "{name} appears {count} times; each name must pin exactly one base"
            );
        }
    }

    #[test]
    fn replacement_reads_opt_in_then_env_then_default() {
        // The var stays unset for the whole table; the opt-in env-hit path
        // is pinned end to end by the install ladder legs.
        const UNSET: &str = "TOPTOP_DUCK_PLACEHOLDER_UNSET_1805";
        // Unselected: only the declared default can fill the token.
        assert_eq!(replacement(UNSET, None, false), None);
        assert_eq!(replacement(UNSET, Some("d"), false), Some("d".to_string()));
        // Opted in but unset: the default falls back, or nothing without one.
        assert_eq!(replacement(UNSET, Some("d"), true), Some("d".to_string()));
        assert_eq!(replacement(UNSET, None, true), None);
    }
}

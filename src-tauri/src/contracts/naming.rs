//! MCP tool-handle naming vocabulary (`mcp__<slug>__<tool>`).
//!
//! Pure string shapes shared by the MCP aggregator, the dispatch guard, and
//! the outcome merge. They live in the contract layer so the merge can read
//! the handle shape without depending on the aggregator's execution graph.

/// The prefix marking a gateway-aggregated external tool name. The bridge /
/// built-in LLM sees `mcp__<server_slug>__<tool>`; the gateway parses the
/// prefix to route, then forwards the bare `<tool>` to the server. Pinned here
/// so the trace filter (ADR-0085) + classify + parse all agree on the token.
/// pub(crate): the gateway's spill arm (issue #1218) strips it so the
/// spill stem names `<slug>__<tool>`, not the wire handle.
pub(crate) const NAMESPACED_PREFIX: &str = "mcp__";

/// The separator between the server slug and the server-native tool name
/// within a namespaced name (`mcp__<slug>__<tool>`).
pub(crate) const NAMESPACED_SEP: &str = "__";

/// The `mcp_invoke` tool name: dispatch a backend tool call by handle.
pub(crate) const META_INVOKE: &str = "mcp_invoke";

/// Compose the gateway handle for one server-native tool:
/// `mcp__<server_slug>__<tool>`. This is a HANDLE, not an advertised name
/// (ADR-0105): the search card's `tool` field and `mcp_invoke`'s addressing
/// argument both carry this string verbatim, and routing parses it back
/// apart.
pub fn namespaced_name(slug: &str, tool: &str) -> String {
    format!("{NAMESPACED_PREFIX}{slug}{NAMESPACED_SEP}{tool}")
}

/// Split a namespaced name into its non-empty `(slug, tool)` parts WITHOUT
/// allocating -- `None` for any name that is not a well-formed handle. Both
/// [`parse_namespaced`] and [`is_namespaced`] route through here so the shape
/// rule lives once.
fn namespaced_parts(name: &str) -> Option<(&str, &str)> {
    let rest = name.strip_prefix(NAMESPACED_PREFIX)?;
    let (slug, tool) = rest.split_once(NAMESPACED_SEP)?;
    (!slug.is_empty() && !tool.is_empty()).then_some((slug, tool))
}

/// Parse a gateway-advertised name back into `(server_slug, server-native
/// tool)`. Returns `None` if the name is not a namespaced MCP tool (the
/// built-in tools, or a stray name) -- the gateway treats those as built-in
/// dispatch candidates.
pub fn parse_namespaced(name: &str) -> Option<(String, String)> {
    namespaced_parts(name).map(|(slug, tool)| (slug.to_string(), tool.to_string()))
}

/// Non-allocating shape test for a namespaced MCP handle -- the guard /
/// routing discriminator at the dispatch sites. [`parse_namespaced`]
/// allocates the split pair; a site that only needs the shape (the pre-gate
/// refusal guard, the route-by-name discriminator) pays no allocation for it.
pub fn is_namespaced(name: &str) -> bool {
    namespaced_parts(name).is_some()
}

#[cfg(test)]
mod tests {
    use super::{namespaced_name, parse_namespaced};

    // --- namespaced name round-trip -----------------------------------------

    #[test]
    fn namespaced_name_round_trips_via_parse() {
        let name = namespaced_name("github", "search");
        assert_eq!(name, "mcp__github__search");
        assert_eq!(
            parse_namespaced(&name),
            Some(("github".into(), "search".into()))
        );
    }

    #[test]
    fn parse_returns_none_for_bare_names() {
        // Built-in tools + stray names are not namespaced -- the gateway treats
        // them as built-in dispatch candidates.
        assert_eq!(parse_namespaced("explore"), None);
        assert_eq!(parse_namespaced("materialize"), None);
        assert_eq!(parse_namespaced(""), None);
    }

    #[test]
    fn parse_returns_none_for_empty_slug_or_tool() {
        assert_eq!(parse_namespaced("mcp___search"), None);
        assert_eq!(parse_namespaced("mcp__github__"), None);
    }

    #[test]
    fn namespaced_separator_only_splits_once_at_first_double_underscore() {
        // A server-native tool name that itself contains `__` must survive:
        // splitn(2) keeps the tail verbatim so the server sees its real name.
        let name = namespaced_name("github", "repo__search");
        assert_eq!(name, "mcp__github__repo__search");
        assert_eq!(
            parse_namespaced(&name),
            Some(("github".into(), "repo__search".into()))
        );
    }
}

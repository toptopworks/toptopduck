// Shared TanStack query key for the configured MCP server list (ADR-0166).
// The MCP settings pane is the primary reader; plugin writes (install /
// update / repair / rollback / uninstall) also change the registry in Rust,
// so the shared post-write refresh invalidates this key too.
export const MCP_SERVERS_QUERY_KEY = ["mcp-servers"] as const;
export const MCP_OAUTH_STATUSES_QUERY_KEY = ["mcp-oauth-statuses"] as const;

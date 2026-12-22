// Pure mirror-list helpers for the MCP settings pane (#659). Split out of the
// component file so the component module only exports components
// (react-refresh) and the list semantics stay testable in isolation. Since
// ADR-0166 the pane's cache is fed by the independent listMcpServers IPC
// instead of an AppConfig mirror, so only the in-place upsert helper remains.

import type { McpServerConfig } from "../../types/mcp";

/** Upsert one server into a mirror list preserving row order: an existing id
 *  replaces in place, a new id appends — the same semantics as the backend
 *  registry's upsert, so the React mirror never reorders rows the disk kept
 *  in place (#659; a restart would otherwise snap the row back). */
export function upsertMirror(
  servers: McpServerConfig[],
  next: McpServerConfig,
): McpServerConfig[] {
  return servers.some((s) => s.id === next.id)
    ? servers.map((s) => (s.id === next.id ? next : s))
    : [...servers, next];
}

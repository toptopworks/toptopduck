import type { QueryClient } from "@tanstack/react-query";

import { invalidateSkills } from "../skills/registry";
import type { PluginListing } from "../types/plugins";
import { MCP_SERVERS_QUERY_KEY } from "./mcp-query";

/** The shared TanStack query key for the plugin install listing. Both the
 *  plugins pane and the MCP pane's owner annotations read the same cache
 *  (#1757); keep one key so an install refreshes both. */
export const PLUGINS_QUERY_KEY = ["plugins"] as const;

export interface PluginWrite {
  /** The listing a write command returned; when present it replaces the
   *  shared cache in place (the command already read it). */
  fresh?: PluginListing;
  /** The write also changed the MCP registry in Rust (install / update /
   *  repair / rollback / uninstall), so the shared MCP server-list query is
   *  invalidated (ADR-0166: the registry is its own file, no longer part of
   *  the app-config snapshot). */
  touchesMcp?: boolean;
}

/** The one post-write refresh for the plugin cache (issue #1803): every
 *  successful plugin write lands its returned listing (or invalidates the key
 *  when the command returned none), invalidates the skills registry, and
 *  invalidates the MCP server list when the write touched MCP servers. The
 *  plugins pane is the first reader; the MCP pane's owner annotations and
 *  server list are the next seams, so this stays the cache-write owner rather
 *  than a pane helper. */
export function applyPluginWrite(
  queryClient: QueryClient,
  write: PluginWrite,
): void {
  if (write.fresh !== undefined) {
    queryClient.setQueryData(PLUGINS_QUERY_KEY, write.fresh);
  } else {
    void queryClient.invalidateQueries({ queryKey: PLUGINS_QUERY_KEY });
  }
  invalidateSkills(queryClient);
  if (write.touchesMcp === true) {
    void queryClient.invalidateQueries({ queryKey: MCP_SERVERS_QUERY_KEY });
  }
}

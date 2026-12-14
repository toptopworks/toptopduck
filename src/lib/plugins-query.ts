import type { QueryClient } from "@tanstack/react-query";

import { invalidateSkills } from "../skills/registry";
import type { PluginListing } from "../types/plugins";

/** The shared TanStack query key for the plugin install listing. Both the
 *  plugins pane and the MCP pane's owner annotations read the same cache
 *  (#1757); keep one key so an install refreshes both. */
export const PLUGINS_QUERY_KEY = ["plugins"] as const;

export interface PluginWrite {
  /** The listing a write command returned; when present it replaces the
   *  shared cache in place (the command already read it). */
  fresh?: PluginListing;
  /** Forward the shell's app-config re-read: install / update / repair /
   *  rollback / uninstall write MCP servers in Rust (issue #1757). */
  notifyAppConfig?: boolean;
}

/** The one post-write refresh for the plugin cache (issue #1803): every
 *  successful plugin write lands its returned listing (or invalidates the key
 *  when the command returned none), invalidates the skills registry, and
 *  forwards the app-config re-read when the write touched MCP servers. The
 *  plugins pane is the first reader; the MCP pane's owner annotations are the
 *  next seam, so this stays the cache-write owner rather than a pane helper. */
export function applyPluginWrite(
  queryClient: QueryClient,
  write: PluginWrite,
  { onAppConfigChanged }: { onAppConfigChanged?: () => void } = {},
): void {
  if (write.fresh !== undefined) {
    queryClient.setQueryData(PLUGINS_QUERY_KEY, write.fresh);
  } else {
    void queryClient.invalidateQueries({ queryKey: PLUGINS_QUERY_KEY });
  }
  invalidateSkills(queryClient);
  if (write.notifyAppConfig === true) {
    onAppConfigChanged?.();
  }
}

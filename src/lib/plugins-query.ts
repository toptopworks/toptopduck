/** The shared TanStack query key for the plugin install listing. Both the
 *  plugins pane and the MCP pane's owner annotations read the same cache
 *  (#1757); keep one key so an install refreshes both. */
export const PLUGINS_QUERY_KEY = ["plugins"] as const;

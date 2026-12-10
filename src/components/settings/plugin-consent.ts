import type {
  PluginMcpConfigRequest,
  PluginPreviewMcpTransport,
} from "../../types/plugins";

/** One config request's stable identity (server + face + key + var). */
export function requestKey(request: PluginMcpConfigRequest): string {
  return [request.server, request.face, request.key, request.var].join("\u0000");
}

/** The transport summary: the full stdio command line (+ cwd) or the URL.
 *  Never translated -- these are package values. */
export function transportSummary(
  transport: PluginPreviewMcpTransport,
): string {
  if (transport.kind === "remote") return transport.url;
  const argv = [transport.command, ...transport.args].join(" ");
  return transport.cwd ? `${argv}  (cwd: ${transport.cwd})` : argv;
}

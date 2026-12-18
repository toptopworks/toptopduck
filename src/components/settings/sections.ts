// Section navigation model for the in-app settings overlay (ADR-0065, issue
// #151; ADR-0075, issue #281). Kept out of the component so the id set lives in
// one place and stays stable across renders.
//
// ADR-0075 retired the shared mutable SettingsForm bag (the global draft): every
// pane now self-persists through the parent's commit helper, so this module only
// carries the section id set + order.

/** The settings panes (ADR-0065 + #362 skills + #387 MCP + ADR-0091 rename +
 *  reorder + #932 agents + #1509 about + #1531 user memory): General /
 *  Runtime / Plugins / Skills / Agents / MCP / CLI Tools / Database Engine /
 *  User Memory / Privacy / About. */
export type SettingsSection =
  | "general"
  | "runtime"
  | "skills"
  | "agents"
  | "plugins"
  | "mcp"
  | "cli-tools"
  | "database-engine"
  | "memory"
  | "privacy"
  | "about";

/** The ordered set of settings sections rendered into the left rail. Drives
 *  ORDER + state only; the visible label for each id is rendered by SectionLabel
 *  in SettingsView (a static <FormattedMessage id="..."> per case so formatjs
 *  extract resolves every settings.nav.* id statically -- ADR-0052: a variable
 *  id, or a helper returning {id}, would let the i18n:check CI gate fail). */
export const SETTINGS_SECTIONS: ReadonlyArray<SettingsSection> = [
  "general",
  "runtime",
  "plugins",
  "skills",
  "agents",
  "mcp",
  "cli-tools",
  "database-engine",
  "memory",
  "privacy",
  "about",
];

/** The pane IPC channels whose in-flight state blocks the settings close
 *  guard (ADR-0075): each is owned by a pane child (key / test by the
 *  Profiles pane's field IPCs, sessionsDir by General, probe by the local
 *  CLI tab's adapter probe, defaultRuntime by the default-runtime control's
 *  Save, issue #571) and mirrored up through a single reporter. */
export type IpcChannel = "key" | "test" | "sessionsDir" | "probe" | "defaultRuntime" | "userAdapter";

/** Why the user is leaving the overlay for the workspace (issue #1040):
 *  "new-skill" is the Skills pane's New button -- the shell answers it by
 *  staging the skill-creator teaching skill on the workspace composer. A
 *  close call without one is a plain exit (the rail back button / ESC) and
 *  stages nothing. */
export type WorkspaceExitIntent = "new-skill";

/** Reports one channel's busy transition. Panes declare a narrower channel
 *  set than IpcChannel (e.g. Profiles: "key" | "test") so the contract stays
 *  local to what the pane actually fires. */
export type IpcBusyReporter = <C extends IpcChannel>(
  channel: C,
  busy: boolean,
) => void;

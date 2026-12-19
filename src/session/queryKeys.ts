// TanStack Query key factory (ADR-0051). Every session-scoped query keys off
// `['session', sessionId, ...]` so a session close can `removeQueries({ prefix
// })` to drop the whole cache at once (ADR-0055 close tab -> removeQueries),
// and so refetch/ invalidate targets a precise slice. Session-AGNOSTIC queries
// (provider config / app config) use a different prefix and are NOT here.

/** The cold-start key sentinel (ADR-0092): cannot collide with a real UUID
 *  session id; inert -- never fetched, never cleaned up. */
export const COLD_START_SESSION_ID = "__cold_start__";

export const sessionKeys = {
  all: (sessionId: string) => ["session", sessionId] as const,
  workingSet: (sessionId: string) => ["session", sessionId, "workingSet"] as const,
  /** The detail pane's live sample preview (issue #1061): one fixed first
   *  window of the picked dataset, read through the paged channel. Nested
   *  under the workingSet prefix so the working-set mutations' invalidation
   *  refreshes it alongside the descriptor (staleTime is Infinity, ADR-0051)
   *  -- the cascade's authoritative narrative lives in the useWorkingSet
   *  module header (ADR-0123). Keyed by reference name only: the window is a
   *  fixed first-rows cap (the limit constant lives with the query owner in
   *  useWorkingSet), so there is no offset axis to distinguish. */
  previewRows: (sessionId: string, referenceName: string) =>
    ["session", sessionId, "workingSet", "previewRows", referenceName] as const,
  /** The delete-confirm dialogs' cascade-impact preview (issue #1063): the
   *  live results a source removal would mark stale, resolved to display
   *  labels. Nested under the workingSet prefix like `previewRows` so the
   *  working-set mutations' invalidation refreshes it (staleTime is
   *  Infinity, ADR-0051). Keyed by reference name; the dialog's conditional
   *  mount gates the query, so with no dialog open it simply never
   *  fetches. */
  deleteImpact: (sessionId: string, referenceName: string) =>
    ["session", sessionId, "workingSet", "deleteImpact", referenceName] as const,
  /** The discard-confirm dialog's preview (issue #1712): downstream results +
   *  the next default target. Nested under the workingSet prefix like
   *  `deleteImpact`, so a mutation's invalidation refreshes it; the dialog's
   *  conditional mount gates the query. */
  discardImpact: (sessionId: string, referenceName: string) =>
    ["session", sessionId, "workingSet", "discardImpact", referenceName] as const,
  /** The result detail's read-only upstream lineage view (ADR-0159 D6),
   *  nested under the workingSet prefix so a mutation's invalidation refreshes
   *  it -- a source delete/replace or a discard changes stale anchors and
   *  edges. */
  lineage: (sessionId: string, referenceName: string) =>
    ["session", sessionId, "workingSet", "lineage", referenceName] as const,
  active: (sessionId: string) => ["session", sessionId, "active"] as const,
  thread: (sessionId: string) => ["session", sessionId, "thread"] as const,
  /** The in-flight turn's latest StatsSnapshot (ADR-0164 Decision 7,
   *  issue #1836): the shell-level stats dock reads it alongside the thread
   *  cache, so the live overlay reaches the dock without a second
   *  turn-progress listener. Written by useTurnFlow's phase listener, cleared
   *  at submit (a fresh turn starts with no stale overlay) and at settle
   *  (the refetched turn row carries the persisted values). Under
   *  the session prefix: a close's removeQueries drops it with the rest. */
  liveStats: (sessionId: string) => ["session", sessionId, "liveStats"] as const,
  /** The per-session row tuple (ADR-0051 row pages), read through the
   * useRowPage seam (issue #1079) -- a SNAPSHOT read that never joins an
   * invalidation cascade (narrative: the useRowPage module header). The
   * offset is part of the key so each page caches independently and
   * `placeholderData: keepPreviousData` can show the prior page while the
   * next loads; the limit is keyed too -- the page size is caller-variable,
   * and a differently-sized fetch must never be served from the same
   * window's cache. */
  rows: (
    sessionId: string,
    referenceName: string,
    offset: number,
    limit: number,
  ) => ["session", sessionId, "rows", referenceName, offset, limit] as const,
  /** Per-session authorization posture (ADR-0080, issue #352) -- the composer
   *  auth-mode chip's read. Lives under the session prefix so a close's
   *  removeQueries drops it with the rest; a resume lands the reset value via
   *  the fresh SessionPane mount (the resume-path invalidateQueries fires
   *  against a not-yet-mounted key and is a no-op). */
  authMode: (sessionId: string) => ["session", sessionId, "authMode"] as const,
  /** Per-session "always allow" trust set (ADR-0080 Decision 3, issue #1369)
   *  -- the auth chip's trust-management read. Session-prefixed like
   *  `authMode`: a close's removeQueries drops it with the rest, and a resume
   *  (a NEW session id) starts from an empty set via the fresh mount's read.
   *  Cache-filtered in place on revoke-success (the write is the truth
   *  source -- no refetch); refetched on each always_allow
   *  `approval-resolved` event. */
  sessionTrust: (sessionId: string) =>
    ["session", sessionId, "sessionTrust"] as const,
  /** Cold-start placeholder (ADR-0092), paired with `coldStartAuthMode`: the
   *  shell-level bar has no session id, so the chip's trust read is always
   *  disabled and the trust set reads empty (no badge, no panel section).
   *  Same inert sentinel as `coldStartAuthMode`. */
  coldStartSessionTrust: () =>
    ["session", COLD_START_SESSION_ID, "sessionTrust"] as const,
  /** Per-session runtime choice (issue #353) -- the composer runtime picker's
   *  read. Lives under the session prefix so a close's removeQueries drops it
   *  with the rest; a resume lands the RESTORED last runtime via the fresh
   *  SessionPane mount (ADR-0102 segment continuation -- unlike authMode,
   *  the runtime survives the resume; an undetected recorded adapter or a
   *  pre-#589 recipe lands built-in / the default runtime instead). */
  runtime: (sessionId: string) => ["session", sessionId, "runtime"] as const,
  /** Per-session external-runtime model config (ADR-0095, issue #527) -- the
   *  model / thought-level selectors' read (selections + the cached discovery
   *  catalog). Session-prefixed like `runtime`; a resume restores the persisted
   *  trio so the fresh mount's refetch lands the recipe values, and a runtime
   *  switch re-seeds the pair from the target adapter's backfill entry
   *  (ADR-0102 Decision 3) so the switch's invalidate lands the seeded pair. */
  modelConfig: (sessionId: string) =>
    ["session", sessionId, "modelConfig"] as const,
  /** Cold-start placeholder (ADR-0092): the shell-level bar has no session id
   *  before the first submit. The query is always enabled:false so the queryFn
   *  never runs -- the key exists only to satisfy useQuery's queryKey
   *  requirement. The sentinel segment cannot collide with a real UUID session
   *  id and is inert (never fetched, never cleaned up). */
  coldStartAuthMode: () =>
    ["session", COLD_START_SESSION_ID, "authMode"] as const,
} as const;

/** Session-AGNOSTIC adapter table (issue #353) -- the composer runtime picker's
 *  list / rescan read. NOT under the session prefix: the v1 adapter table +
 *  the PATH scan are process-global, shared by every mounted picker. Kept
 *  here for discoverability alongside the session keys. */
export const adapterKeys = {
  all: () => ["adapters"] as const,
  /** Probe-catalog cache (ADR-0096 D5, issue #536): the app-data sidecar
   *  read powering the settings tab's "last tested" display. Under the
   *  adapters prefix so it groups with the adapter surface; a successful
   *  probe writes the entry back via setQueryData (the backend cache write
   *  and this key update are the same event). */
  catalogs: () => ["adapters", "catalogs"] as const,
  /** User-defined adapter registry (issue #1341): the management-face list
   *  (every user row, disabled included). CRUD mutations invalidate BOTH
   *  this and `all()` -- the picker projection is the merged view, so a row
   *  change must land on both surfaces at once. */
  user: () => ["adapters", "user"] as const,
  /** One adapter's startup model-posture backfill entry (ADR-0100, issue
   *  #581): the model + thought-level a NEW session on that adapter starts
   *  with. Keyed per adapter id (postures are adapter-namespaced, Decision
   *  2); read by the cold-start composer bar, wiped by the posture
   *  cascade's clearing row via the #581 clear IPC. Not under the session
   *  prefix: the entry is process-global, like the adapter table. */
  posture: (adapterId: string) => ["adapters", "posture", adapterId] as const,
  /** The prefix of every built-in startup-entry read (ADR-0154); the
   *  invalidations after a built-in set ride it. */
  builtinPostureFamily: () => ["adapters", "builtinPosture"] as const,
  /** The built-in runtime's startup model-posture entry (ADR-0154): the
   *  pair a NEW built-in session on the ACTIVE endpoint starts with. Read
   *  through the argument-less IPC (the backend alone derives the entry
   *  from the active profile); this key only tells the cache which endpoint
   *  the cached answer was for -- the raw app-config spelling the built-in
   *  catalog key already uses, so an endpoint edit reads the new endpoint's
   *  entry instead of lingering on the old one. */
  builtinPosture: (endpoint: string) =>
    ["adapters", "builtinPosture", endpoint] as const,
  /** The built-in runtime's posture-menu catalog (issue #1639, ADR-0153):
   *  the active profile endpoint's first-hand model list. Session-agnostic
   *  and process-global like `posture`. Keyed by the endpoint identity
   *  (protocol + base_url, raw app-config spelling here) so a settings edit
   *  on the profile re-fetches on the NEXT menu open -- the arm is
   *  endpoint-scoped in the picker, so the new key never fires on a mere
   *  re-render. The backend's in-process cache (keyed by protocol + list
   *  URL) absorbs repeat opens. staleTime Infinity: one fetch per endpoint
   *  per arm while the answer is non-empty; the picker re-asks explicitly
   *  on every open that follows an empty answer (it may be a failed probe,
   *  which the backend leaves uncached). */
  builtinPostureCatalog: (endpoint: string) =>
    ["adapters", "builtinPostureCatalog", endpoint] as const,
} as const;

/** Session-AGNOSTIC skills registry (issue #362, ADR-0086) -- the keys the
 *  registry seam (src/skills/registry.ts, issue #1077) reads and invalidates.
 *  NOT under the session prefix: the registry is process-global (one root
 *  shared by every session). A close's removeQueries does not touch it. */
export const skillKeys = {
  all: () => ["skills"] as const,
  /** Import-dialog source discovery (issue #367) -- the two-stage drill-down's
   *  source-list read. Keyed by the custom-paths tuple so adding a custom path
   *  re-fetches; the standard sources (Claude Code / Codex CLI) are resolved
   *  server-side off the home dir, so the key only needs the user-controlled
   *  tail. Lives under the "skills" prefix so the registry seam's one
   *  invalidation cascades here too -- the contract's authoritative narrative
   *  lives in the registry module header. */
  sources: (customPaths: readonly string[]) =>
    ["skills", "sources", customPaths] as const,
} as const;

/** Session-AGNOSTIC agent-definitions registry (issue #932, ADR-0117) -- the
 *  settings AgentsSection list read + the create / update / delete /
 *  enablement invalidation target. Same posture as skillKeys: process-global,
 *  not under the session prefix. */
export const agentKeys = {
  all: () => ["agents"] as const,
} as const;

/** Artifact render-time facts (ADR-0124 Decision 2/4, issue #1088), keyed by
 *  ABSOLUTE PATH -- a filesystem fact, not a session slice, so two views of
 *  the same delivered file share one cache entry. NOT under the session
 *  prefix: the facts outlive any single pane mount, and a close's
 *  removeQueries dropping them is harmless (the next check re-runs). */
export const artifactKeys = {
  exists: (path: string) => ["artifact", "exists", path] as const,
  /** One delivery's text read: the delivery pin (the delivering turn's
   *  thread position) re-keys the read when the same path is re-delivered --
   *  a regenerated file refetches despite the md read's staleTime Infinity,
   *  which never re-reads a same-key entry. */
  text: (path: string, delivery: number) =>
    ["artifact", "text", path, delivery] as const,
  /** The path family -- the invalidate/remove target that sweeps every
   *  delivery of one file (the refresh verb, the retry-after-crash
   *  cleanup). */
  textFamily: (path: string) => ["artifact", "text", path] as const,
} as const;

/** Session-AGNOSTIC workspace registry (ADR-0138, issue #1384) -- the
 *  session-creation selector's recent list. NOT under the session prefix:
 *  the registry is process-global like the adapter table. The records
 *  change on every session bind/mint, so each popover open refetches (the
 *  query is enabled only while open). */
export const workspaceKeys = {
  all: () => ["workspaces"] as const,
} as const;

/** The shared-dataset panel's listing (ADR-0141): keyed by the workspace's
 *  canonical path -- a filesystem fact, not a session slice, so the panel's
 *  listing and every mutation invalidation target the same family. The
 *  app-wide staleTime Infinity makes the mutations' invalidation the ONLY
 *  refetch trigger (#1491/#1492), which is why the key factory lives in the
 *  one place every writer reads. */
export const workspaceDatasetKeys = {
  listing: (workspace: string) => ["workspace-datasets", workspace] as const,
} as const;

/** The workspace memory panel's reads (issue #1529): the same filesystem-fact
 *  posture as the dataset listing -- keyed by the workspace's canonical
 *  path under ONE root (the sibling's shape), session-agnostic. The toggle
 *  is its own leaf so its invalidation never cascades into the listing. */
export const workspaceMemoryKeys = {
  listing: (workspace: string) => ["workspace-memory", workspace] as const,
  enabled: (workspace: string) => ["workspace-memory", workspace, "enabled"] as const,
  /** The extraction toggle + status leaves (issue #1530): own leaves so a
   *  toggle write invalidates exactly its face, never the listing. */
  autoExtraction: (workspace: string) =>
    ["workspace-memory", workspace, "auto-extraction"] as const,
  extractionStatus: (workspace: string) =>
    ["workspace-memory", workspace, "extraction-status"] as const,
} as const;

/** The USER-level memory listing (issue #1531): app-global -- not keyed by
 *  any workspace (the layer rides every workspace's injection). Session-
 *  agnostic like the sibling above. */
export const userMemoryKeys = {
  listing: () => ["user-memory"] as const,
} as const;

/** The update-check slice (ADR-0143, issue #1509): one process-wide cached
 *  check -- the startup auto-check populates it; the sidebar indicator and
 *  the settings block subscribe (enabled:false reads, no mount refetch) and
 *  the settings button re-fetches through fetchQuery. Session-agnostic like
 *  the adapter table / workspace registry above. */
export const updateKeys = {
  check: () => ["update-check"] as const,
  /** The install-in-flight slice: `{ percent: number | null } | null`. An
   *  install is process-wide (the Rust chain replaces the process), so the
   *  downloading state lives in the shared cache -- every update face (the
   *  sidebar indicator, the About button, the install overlay) reads one
   *  truth, and no face can start a second install while one runs. */
  install: () => ["update-install"] as const,
} as const;

//! Tauri command boundary (frontend <-> Rust). Thin wrappers over the
//! multi-session [`SessionStore`](crate::session::store::SessionStore) (ADR-0056):
//! every session-scoped command takes `session_id` as its first parameter,
//! parses it into a typed [`SessionId`] (a malformed id surfaces as
//! [`SessionError::InvalidId`], distinct from a closed session's
//! [`SessionError::NotFound`] -- issue #73), looks up the target
//! handle, and runs against it. The store lock is held only for the brief
//! lookup; long turns run against a cloned `Arc<SessionHandle>` with no store
//! lock held (ADR-0056 concurrency model). Session-scoped commands return
//! `Result<T, SessionError>` for IPC (issue #119): [`SessionError`] is
//! serde-structured (`#[serde(tag = "kind", content = "data")]`) so the
//! frontend narrows on `kind` and renders a locale message -- the Chinese
//! wording no longer crosses IPC. Session-AGNOSTIC commands (api key /
//! provider / app config / session listing) return
//! `Result<T, StoreCommandError>` for the cold-store subset (issue #130):
//! [`StoreCommandError`] is serde-structured like [`SessionError`], so the
//! frontend narrows on `kind` and renders a locale message -- the Chinese
//! wording no longer crosses IPC. The cold-store subset covers `delete_session`
//! / `rename_persisted_session` (a cross-session `recipe.json` file), the keychain
//! commands, and `set_provider_config` / `set_app_config`. The remaining
//! session-agnostic commands (read-only listing / has-key) cannot
//! fail with a user-facing refusal and keep returning `Result<T, String>`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tauri::{Emitter, Manager, State};

use crate::app_config::{AppConfig, DefaultRuntime, ModelPosture};
use crate::approval::{
    ApprovalRequestBody, ApprovalResponse, ApprovalSink, AuthMode, ParamValue, ToolKey,
};
use crate::cancel::CancelToken;
use crate::contracts::loop_contract::DiscoveredRuntime;
use crate::mcp::config::{McpServerConfig, McpServerId};
use crate::mcp::McpClient;
use crate::model::{
    DatasetDescriptor, DatasetPrivacy, DeleteImpactEntry, DiscardImpactPreview, GuidanceRequest,
    LoadOutcome, ProfileId, ProfileKeyStatus, ProfileTestOutcome, Protocol, ProviderConfig,
    ProviderConfigView, RemoveSourceError, RowPage, SessionNamedPayload, SheetGuidance,
    ThreadEntry, TurnOutcome, TurnProgress, WorkingSetRow,
};
use crate::persistence::recipe::LastRuntime;
use crate::persistence::{
    default_sessions_root, scan_sessions_dir, scan_sessions_dir_including_archived,
    validate_sessions_dir, SaveError, SessionMetadata, SessionsRoot, RECIPE_FILE_NAME,
};
use crate::plugins::{
    InstallReport, PluginError, PluginListing, PluginMcpHostRead, PluginPreview, PluginUpdateCheck,
    PluginUpdateOutcome, PluginsRoot,
};
use crate::provider::live_config::{ActiveKeyError, LiveProviderConfig};
use crate::runtime::acp::adapter::{
    detect_adapter, v1_adapters, AdapterId, AdapterSpec, StreamFormat,
};
use crate::runtime::acp::catalog_store::{
    now_millis, AdapterCatalogEntry, AdapterCatalogStore, AdapterCatalogs, CachedOutcome,
};
use crate::runtime::acp::user_adapter_store::{
    is_valid_command_token, mint_user_adapter_id, UserAdapterRow, UserAdapterStore,
};
use crate::session::store::{SessionError, SessionHandle, SessionId, SessionStore};
use crate::session::{
    PosturePair, RenameSessionError, ResumeEvent, ResumeProgress, Session, SessionRuntimeFacts,
    StampedPosture, TurnDeps, TurnPorts,
};
use crate::skills::{
    discover_skill_sources, import_skills as import_skills_impl, ImportItem, ImportMode,
    ImportOutcome, SkillError, SkillListing, SkillSource, SkillSourceCandidate, SkillsRoot,
};

/// ADR-0063: the close-and-wait-release variant's wait ceiling. Aligned to
/// ADR-0021's `REQUEST_TIMEOUT` (120s, the in-flight ask's longest possible
/// tail -- an HTTP soft-cancel). On timeout, the delete path surfaces an error
/// so the user can retry; the single-writer gate is NOT weakened (the canonical
/// key stays the sole release point in `Session::Drop`).
const CLOSE_WAIT_RELEASE_TIMEOUT: Duration = Duration::from_secs(120);

/// A session-AGNOSTIC cold-store command failed (issue #130). The cold-store
/// commands -- `delete_session` / `rename_persisted_session` (a cross-session
/// `recipe.json` file), `set_api_key` / `clear_api_key` (the OS keychain), and
/// `set_provider_config` / `set_app_config` (an app-config write) -- reject with
/// this typed enum instead of a free-text `String`, so the frontend renders each
/// refusal through the locale catalog (ADR-0052 layer 2) and the Chinese wording
/// no longer crosses IPC. Adjacently-tagged (`#[serde(tag = "kind", content =
/// "data")]`) like [`SessionError`]; the top-level `kind` set is disjoint from
/// every other typed IPC error's, so the frontend's kind dispatch is unambiguous.
///
/// `BlankName` wraps [`RenameSessionError`] so the blank-name refusal has ONE
/// typed shape across `rename_session` (open) and `rename_persisted_session`
/// (cold) -- the frontend renders the same catalog id for both. The three
/// failure variants carry the English technical detail for the fold; user-facing
/// wording lives in the catalog, not the backend string (ADR-0052).
///
/// `Display` is Rust-log-only -- NOT the IPC contract (the frontend reads the
/// serde `kind`, never this string).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", content = "data")]
pub enum StoreCommandError {
    /// A delete / cold-rename targeted a `recipe.json` path an open in-memory session
    /// owns. The single-writer canonical-key gate refused it (ADR-0035 Decision
    /// 3); the frontend closes the session first.
    #[error("session is open; close it first")]
    OpenConflict,
    /// A cold-rename was given a blank name. Wraps
    /// [`RenameSessionError::EmptyName`] (issue #130 AC: the blank-name refusal
    /// is typed-identical to `rename_session`'s, not a second shape).
    #[error("{0}")]
    BlankName(RenameSessionError),
    /// An underlying IO failure (canonicalize / read / atomic-save / file
    /// remove) carrying the English technical detail for the fold.
    #[error("{0}")]
    IoFailure(String),
    /// The OS keychain access failed (ADR-0029 trust root). Carries the English
    /// technical detail; no key is ever leaked in the message.
    #[error("{0}")]
    KeychainFailure(String),
    /// An app-config write failed (read / serialize / temp-write / rename).
    /// Carries the English technical detail for the fold; the four WriteError
    /// stages are one refusal to the user, not four messages.
    #[error("{0}")]
    ConfigWriteFailure(String),
    /// An active-profile key write (`set_api_key` / `clear_api_key`) was refused
    /// because there is no active profile to address (ADR-0098 zero-profile
    /// state or null pointer). A user-correctable refusal like [`OpenConflict`]
    /// -- the OS keychain was never touched, so this is NOT a
    /// [`KeychainFailure`]; the remedy is creating/activating a profile.
    #[error("no active provider profile to write the key for")]
    NoActiveProfile,
    /// A `set_default_runtime` call named an adapter id outside the v1 adapter
    /// table (issue #569, ADR-0098 Decision 2). A client bug / stale picker,
    /// not a user mistake -- the settings control only offers `list_adapters`
    /// ids. The app-config was never touched. Carries the offending id for
    /// the technical-details fold.
    #[error("unknown adapter id: {0}")]
    UnknownAdapter(String),
    /// A `upsert_cli_tool` call failed entry validation (issue #671,
    /// ADR-0108 Decision 2: name shape / reserved-name collision / template
    /// inconsistency). User-correctable: the registry was never touched.
    /// Carries the validation detail.
    #[error("{0}")]
    InvalidCliTool(String),
    /// The independent MCP registry (`<app_data>/mcp.json`, ADR-0166) could
    /// not be read: corrupt JSON, unknown `format_version`, a secret-named
    /// field, or a malformed header. Carries the English technical detail;
    /// the settings page surfaces it with the reset entry. Other preferences
    /// are unaffected (app-config is a separate file).
    #[error("{0}")]
    McpRegistryUnreadable(String),
    /// An MCP OAuth sign-in attempt failed or was refused (issue #1868).
    /// Carries a sanitized English detail; tokens never appear here.
    #[error("{0}")]
    McpOAuthFailed(String),
}

/// The CLI-tool registry's typed error folds into the command lane once:
/// the validation refusal maps to [`StoreCommandError::InvalidCliTool`],
/// the app-config fault to [`StoreCommandError::ConfigWriteFailure`]
/// (every CLI command shares this; the single `From` keeps the four call
/// sites from drifting apart).
impl From<crate::provider::live_config::CliToolWriteError> for StoreCommandError {
    fn from(e: crate::provider::live_config::CliToolWriteError) -> Self {
        match e {
            crate::provider::live_config::CliToolWriteError::Invalid(detail) => {
                StoreCommandError::InvalidCliTool(detail)
            }
            crate::provider::live_config::CliToolWriteError::Write(e) => {
                StoreCommandError::ConfigWriteFailure(e.to_string())
            }
        }
    }
}

/// The MCP registry's typed error folds into the command lane once: a read
/// half failure (corrupt/unreadable file) surfaces as
/// [`StoreCommandError::McpRegistryUnreadable`] so the settings page can
/// offer the reset entry, while every other stage / validation keeps the
/// existing `ConfigWriteFailure` lane.
impl From<crate::mcp::store::McpStoreWriteError> for StoreCommandError {
    fn from(e: crate::mcp::store::McpStoreWriteError) -> Self {
        match e {
            crate::mcp::store::McpStoreWriteError::Read(detail) => {
                StoreCommandError::McpRegistryUnreadable(detail)
            }
            other => StoreCommandError::ConfigWriteFailure(other.to_string()),
        }
    }
}

/// Reject a mutating command while THIS session is resuming (ADR-0053, made
/// per-session by ADR-0056). `open_recipe(session_id, ...)` rebuilds that one
/// session's contents off-thread; a concurrent mutating command targeting the
/// SAME session would silently operate on the stale pre-resume session and be
/// overwritten when `*s = new_session` lands. The frontend's shared `loading`
/// flag is the primary defense; this per-session check is the Rust-side
/// backstop for races the frontend cannot see (a second window, an IPC
/// replay). A DIFFERENT session's resume does NOT block this command -- the
/// flag is per-handle, not process-global. Returns the typed
/// [`SessionError::Resuming`] so the command boundary's `?` maps it to the
/// user-facing Chinese error string the frontend renders.
fn reject_if_resuming(handle: &SessionHandle) -> Result<(), SessionError> {
    if handle.is_resuming() {
        return Err(SessionError::Resuming);
    }
    Ok(())
}

/// Reject a second turn on the SAME session while one is in flight (ADR-0021
/// single-flight, per session via ADR-0056). Read from the session's cancel
/// token via the handle accessor (no session lock needed -- the token is
/// `Arc`-shared). A DIFFERENT session's in-flight turn never trips this --
/// each session has its own token. The session `Mutex` is the correctness
/// backstop for the check-then-acquire race; this fast-path keeps a stray
/// second call from blocking <=120s on the first turn's HTTP. Returns the
/// typed [`SessionError::InFlight`].
fn reject_if_in_flight(handle: &SessionHandle) -> Result<(), SessionError> {
    if handle.is_in_flight() {
        return Err(SessionError::InFlight);
    }
    Ok(())
}

/// Resolve a session id string to its live session handle in one step
/// (issue #1412): parse the id (a malformed string surfaces as
/// [`SessionError::InvalidId`], distinct from a closed session's
/// [`SessionError::NotFound`] -- issue #73) then look it up in the store,
/// which releases the store lock before returning (the ADR-0056 brief-lock
/// invariant: the calling command uses the cloned handle within this one
/// invocation and must drop it before returning).
fn resolve_session(
    store: &SessionStore,
    session_id: &str,
) -> Result<Arc<SessionHandle>, SessionError> {
    let id = SessionId::parse(session_id)?;
    store.get(&id)
}

/// Run `op` against the locked [`Session`] (issue #1412): take the
/// per-session single-flight gate (ADR-0021; a poisoned mutex surfaces as
/// [`SessionError::Engine`]), hand the guard to `op`, and return `op`'s
/// result. The guard drops when `op` returns, so the lock never outlives the
/// closure. The closure must not re-enter the session gate through the
/// captured handle -- the mutex is non-reentrant, so a nested
/// [`SessionHandle::session_lock`] deadlocks rather than erroring (locking a
/// different mutex on the handle, such as the runtime-posture slot, stays
/// fine). Deliberately the sync-command shape only: issue #1412 keeps the
/// `spawn_blocking` task bodies on their hand-written lock, and a blocking
/// task that ever adopts this helper must clone the `Arc<SessionHandle>`
/// and call it inside the task (the guard is `!Send`). An IPC command whose
/// body merely WAITS on the gate uses the async twin
/// [`with_session_lock_off_thread`] instead (issue #1486).
fn with_session_lock<T>(
    handle: &SessionHandle,
    op: impl FnOnce(&mut Session) -> Result<T, SessionError>,
) -> Result<T, SessionError> {
    let mut s = handle.session_lock()?;
    op(&mut s)
}

/// Async twin of [`with_session_lock`] (issue #1486): take the per-session
/// gate on a blocking-pool thread, never on the calling (IPC) thread. A
/// sync command that waits on this mutex parks the OS message pump behind it
/// -- the "not responding" window while an ingest or a whole turn holds the
/// gate (ADR-0021) -- so every command whose body merely WAITS on the gate
/// routes through here: clone the `Arc<SessionHandle>` into the task, lock
/// inside, and await (the `ingest_file` pattern, converged into one helper;
/// the #1412 hand-written `spawn_blocking` bodies keep their own locks). The
/// closure must own its captures (`move`), and both it and the result must
/// be `Send` (they cross a thread boundary); the `!Send` guard never leaves
/// the task.
async fn with_session_lock_off_thread<T>(
    handle: &Arc<SessionHandle>,
    op: impl FnOnce(&mut Session) -> Result<T, SessionError> + Send + 'static,
) -> Result<T, SessionError>
where
    T: Send + 'static,
{
    let handle = Arc::clone(handle);
    tauri::async_runtime::spawn_blocking(move || {
        let mut s = handle.session_lock()?;
        op(&mut s)
    })
    .await
    .map_err(|e| SessionError::Engine(e.to_string()))?
}

/// The wire reply from `create_session` (ADR-0089): the runtime session id +
/// the bound `recipe.json` path. The frontend stores both so every open
/// session is known-persisted from creation.
#[derive(Debug, Clone, serde::Serialize)]
pub struct CreateSessionReply {
    pub session_id: SessionId,
    pub recipe_path: String,
}

/// Create a new session (ADR-0056/0089): the backend builds an independent
/// in-memory DuckDB instance (ADR-0012/0027), allocates a per-session cancel
/// token (ADR-0021), binds them to a backend-generated id (UUID v4), and
/// immediately persists by creating a per-session directory + initial
/// `recipe.json` under the managed sessions root (ADR-0089 Decision 1). The
/// session is bound from creation -- no pure-memory phase, no manual first
/// save. Returns the id + the bound path so the frontend tracks a
/// known-persisted session.
// Eight Tauri-injected params (the State bundle grew with the workspace
// registry, issue #1384); the #774 allow is the precedent.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub fn create_session(
    app: tauri::AppHandle,
    store: State<'_, Arc<SessionStore>>,
    live: State<'_, LiveProviderConfig>,
    sessions_root: State<'_, SessionsRoot>,
    skills_root: State<'_, SkillsRoot>,
    plugins_root: State<'_, PluginsRoot>,
    user_store: State<'_, UserAdapterStore>,
    registry: State<'_, Arc<crate::workspace::WorkspaceRegistry>>,
    workspace: Option<String>,
) -> Result<CreateSessionReply, SessionError> {
    let cancel = Arc::new(CancelToken::new());
    // The real LLM provider (ADR-0007/0064): a LiveProvider router that reads
    // the active profile's protocol per turn and dispatches to the anthropic
    // or openai adapter. Reads the API key from the OS keychain and the
    // endpoint config from app-config (ADR-0038) via the shared
    // LiveProviderConfig. A fresh session starts usable once a key is stored;
    // before that every turn refuses honestly as not-wired.
    let provider = Box::new(crate::LiveProvider::new(live.inner().clone()));
    // Session-level engine-defaults snapshot (issue #741): read the CURRENT
    // app-config at the construction point -- later settings changes only
    // reach sessions created after them.
    let engine_defaults = live.load().engine.clone();
    let id = store.create(cancel, provider, engine_defaults)?;
    // ADR-0098 Decision 2 (issue #569): a fresh session starts on the
    // RESOLVED default runtime, not the hardcoded built-in -- the same
    // resolution resume falls back to (`startup_runtime_choice`), so both
    // startup points share one degrade rule (undetected default -> built-in
    // for this session only, config field untouched).
    let startup = startup_runtime_choice(live.inner(), &user_store);
    let handle = store.get(&id)?;
    // ADR-0100 Decision 1 (issue #581): the fresh session's startup model /
    // thought-level = the startup adapter's backfill entry -- SELECTED +
    // injected, not a display-only hint. The pair lands on BOTH slots (the
    // handle mirror the lock-light reads serve + the Session storage the
    // recipe persists) BEFORE the initial bind -- see
    // [`apply_startup_posture`] -- so the first recipe already carries it
    // and a restart before the first turn resumes selected (ADR-0095
    // Decision 6). No entry (never chosen / cleared) stays unselected. A
    // degraded built-in start reads the ACTIVE endpoint's entry instead
    // (ADR-0154), scoped to that endpoint. Resume never lands here: it
    // restores the session's own posture and never consults the backfill
    // map.
    let posture = segment_start_posture(startup.as_ref(), live.inner());
    handle.set_runtime_choice(startup);
    // ADR-0089: per-session directory `{sessions_root}/{uuid}/`. The UUID
    // directory name is the stable identity; the fixed recipe filename is
    // `recipe.json` (ADR-0136 D5 -- the recipe is JSON text and real database
    // files live beside it).
    let session_dir = sessions_root.path().join(id.to_string());
    let recipe_path = session_dir.join(RECIPE_FILE_NAME);

    // Rollback closure: if any step after store.create() fails, the handle is
    // already in the store map (with a live DuckDB instance + cancel token).
    // The frontend never receives the id on failure, so it cannot close the
    // session itself. We must tear it down here to avoid a resource leak +
    // a held canonical-writer key (C1).
    let result = (|| -> Result<CreateSessionReply, SessionError> {
        std::fs::create_dir_all(&session_dir)
            .map_err(|e| SessionError::Engine(format!("failed to create session dir: {e}")))?;
        // Bind immediately (ADR-0089 Decision 1): empty session_name is the
        // placeholder; the first question's acceptance auto-names the session
        // (ADR-0089 Decision 4).
        let handle = store.get(&id)?;
        // Seat the backfill posture BEFORE the bind so the initial recipe
        // persists it (ADR-0100 Decision 1; see the helper's doc).
        apply_startup_posture(&handle, &posture)?;
        with_session_lock(&handle, |s| {
            // Discovery snapshot (issue #961, ADR-0118 Decision 1; the #677
            // builtin auto-include generalized; ADR-0119 Decision 3, issue
            // #983): the registry INTERSECT the enablement axis materializes
            // the session's discovery snapshot -- the enabled set at creation,
            // immutable within the session, persisted explicitly in the recipe
            // header. A CLI-companion builtin additionally requires its
            // companion CLI entry detected + enabled (the #677 two-axis
            // conjunction); a knowledge-only skill (ADR-0120 Decision 7) rides
            // the app version and takes no CLI conjunct. The builtin gate rides
            // the BUILTIN arm only (ADR-0121: the reserved-subtree row,
            // location-derived): a local fork owning the name shadows the
            // builtin -- it reads `acquired: local` and rides the user arm,
            // discoverable like any user skill unless disabled (ADR-0118
            // Decision 1).
            let cfg = live.load();
            let seed = crate::skills::seed_from_config(
                &cfg,
                &live.cli_tools(),
                &skills_root.0,
                &plugins_root.0,
            );
            s.set_discovery_snapshot(seed);
            // #1446: the configured GC valve rides the same
            // construction-point snapshot as the engine defaults above --
            // later settings changes reach later sessions only.
            s.set_result_count_cap(cfg.tunables.result_count_cap as usize);
            // #1445: the configured window size rides the same snapshot --
            // the turn runner windows every assembly with this value for the
            // session's whole life.
            s.set_window_turns(cfg.tunables.window_turns as usize);
            // ADR-0137 (issue #1381): seat the workspace axis BEFORE the bind so
            // the initial recipe carries the binding. An explicitly selected
            // directory binds canonicalized (Windows 8.3 short paths would let
            // one directory appear under two spellings, breaking path
            // comparison + multi-session dedup); no selection seats only the
            // lazy-mint source -- the first disk-need moment (external turn
            // spawn / built-in CLI tool launch) mints the default timestamped
            // workspace, and a pure-chat session stays dirless. The mint source
            // is FIXED in the product's Documents domain (the default sessions
            // root's sibling): workspaces are user assets and do not follow a
            // user-overridden sessions dir.
            s.set_workspaces_root(Some(crate::persistence::default_workspaces_root(&app)));
            // #1531 (ADR-0147): seat the user-layer memory root beside the
            // mint source -- the built-in engine's injection reads it as the
            // user layer on every turn. Same fixed product-domain placement
            // (the default sessions root's sibling), so it too ignores a
            // user-overridden sessions dir.
            s.set_user_memory_root(Some(crate::persistence::default_user_memory_root(&app)));
            // ADR-0138 (issue #1384): seat the registry before the bind below
            // records the explicit selection, and for the close-time reclaim's
            // record removal. Seated unconditionally -- the lazy-mint path
            // records on the session's first disk need instead.
            s.set_workspace_registry(Some(Arc::clone(registry.inner())));
            if let Some(dir) = &workspace {
                let canonical = std::fs::canonicalize(dir).map_err(|e| {
                    // Distinct from launch_cwd's mkdir-failure wording: this is
                    // the create-time "the selected directory cannot be opened"
                    // verdict, not a mint/materialize fault. The io error's
                    // Display carries no path -- name the user's selection.
                    SessionError::Engine(format!("cannot open workspace directory {dir}: {e}"))
                })?;
                if !canonical.is_dir() {
                    // canonicalize succeeds on a file; binding one would fail
                    // at the first launch with the workspace-unavailable error
                    // -- reject it at this create-time verdict instead.
                    return Err(SessionError::Engine(format!(
                        "workspace path is not a directory: {dir}"
                    )));
                }
                s.set_workspace(canonical);
            }
            s.bind_recipe(recipe_path.clone(), String::new())
                .map_err(|e| SessionError::Engine(e.to_string()))?;
            Ok(CreateSessionReply {
                session_id: id.clone(),
                recipe_path: recipe_path.to_string_lossy().into_owned(),
            })
        })
    })();

    if result.is_err() {
        // Best-effort rollback: drop the handle from the store (releases the
        // DuckDB instance + cancel token + canonical key via Session::Drop),
        // then remove the partially-created directory if it exists.
        let _ = store.close(&id);
        let _ = std::fs::remove_dir_all(&session_dir);
    }

    result
}

/// One recent-workspace row for the session-creation selector (ADR-0138,
/// issue #1384): the canonical path (the `create_session` binding value)
/// and the display label (the record's title, defaulting to the directory
/// tail -- a full path is never the display face). `explicit` gates the
/// three user-facing surfaces that list registry records -- the sidebar's
/// workspace section, the tray suffix, and the session-creation picker
/// (issue #1392); `exists` lets the frontend keep the selector's existence
/// filter on the now-unfiltered listing.
#[derive(Debug, Clone, serde::Serialize)]
pub struct RecentWorkspace {
    pub path: String,
    pub label: String,
    pub explicit: bool,
    pub exists: bool,
}

/// The wire projection of one registry record (the listing's row; the
/// create command inlines its reply).
fn workspace_row(r: &crate::workspace::WorkspaceRecord) -> RecentWorkspace {
    RecentWorkspace {
        path: r.path.display().to_string(),
        label: r.label(),
        explicit: r.explicit,
        exists: r.path.exists(),
    }
}

/// The wire envelope of the registry listing (issue #1481): the rows plus
/// the degraded flag -- `true` only when the tolerant read fell back to
/// empty on an unreadable file, which a genuinely empty registry (a fresh
/// install, a fully-removed set) never sets.
#[derive(Debug, Clone, serde::Serialize)]
pub struct WorkspaceListing {
    pub workspaces: Vec<RecentWorkspace>,
    pub degraded: bool,
}

/// The workspace registry's LRU view (ADR-0138, issue #1384): EVERY record,
/// most recently used first -- dangling directories included, so the
/// sidebar's workspace section can keep a missing-directory group with a
/// state hint (issue #1392). The selector filters on `exists` and slices
/// its top 10; older workspaces resurface through the folder browse.
/// Read-only and tolerant -- an unreadable registry lists empty, and the
/// envelope's `degraded` flag is the only way the wire can tell that
/// fallback from a genuinely empty registry (issue #1481).
/// The plain body of the `list_workspaces` command (issue #1481): the
/// tuple-to-envelope projection, extracted so the flag's only wire hop
/// pins without a running app.
fn workspace_listing(registry: &crate::workspace::WorkspaceRegistry) -> WorkspaceListing {
    let (records, degraded) = registry.all();
    WorkspaceListing {
        workspaces: records.iter().map(workspace_row).collect(),
        degraded,
    }
}

#[tauri::command]
pub fn list_workspaces(
    registry: State<'_, Arc<crate::workspace::WorkspaceRegistry>>,
) -> WorkspaceListing {
    workspace_listing(&registry)
}

/// Mint a NAMED workspace for the session-creation selector (issue #1393):
/// `{workspaces root}/<name>/`, recorded with the name as the record's
/// `title`. The name is re-validated here (the frontend guard is not a trust
/// boundary) and rejected -- never rewritten. A same-name directory that
/// already exists selects it instead (the "pick the existing one" ruling):
/// no new title, the existing record's label is returned (falling back to
/// the directory tail for a never-recorded directory), and only the LRU bump
/// lands. On a fresh mint the titled record is part of the command, so a
/// refused write fails the reply (the directory stays minted; a retry of the
/// same name takes the existing-directory branch). The reply is the same
/// projection the recent list uses, so the
/// frontend seats it as the pending selection unchanged.
#[tauri::command]
pub fn create_workspace(
    app: tauri::AppHandle,
    registry: State<'_, Arc<crate::workspace::WorkspaceRegistry>>,
    name: String,
) -> Result<RecentWorkspace, String> {
    let root = crate::persistence::default_workspaces_root(&app);
    let (canonical, created) = crate::session::workspace::mint_named_workspace(&root, &name)?;
    let label = if created {
        // The record IS the command the user asked for (ADR-0138's
        // best-effort stance covers the session-event mounts only): a
        // refused write surfaces instead of reporting a successful create
        // the registry cannot show. The minted directory stays; retrying
        // the same name takes the existing-directory branch.
        registry
            .record_explicit(&canonical, Some(name.trim()))
            .map_err(|detail| format!("workspace created but the record failed: {detail}"))?;
        name.trim().to_string()
    } else {
        // Selecting the existing directory is an explicit choice too
        // (issue #1392): the record joins the sidebar's workspace section.
        registry.record_selected(&canonical);
        registry.label_of(&canonical)
    };
    Ok(RecentWorkspace {
        path: canonical.display().to_string(),
        label,
        explicit: true,
        exists: true,
    })
}

/// The register-an-existing-directory reply (issue #1477): the listing
/// projection plus the honest idempotency marker -- `record_existed` true
/// means the directory already carried a registry record (the LRU bump +
/// one-way explicit upgrade path, the title kept), false a freshly seated
/// one.
#[derive(Debug, serde::Serialize)]
pub struct RegisteredWorkspace {
    #[serde(flatten)]
    pub workspace: RecentWorkspace,
    pub record_existed: bool,
}

/// The register command's validation face (issue #1477), extracted as a
/// plain helper so its refusal arms are pinnable: the strict validation
/// [`register_workspace_directory`]'s doc describes, returning the
/// canonical directory and the normalized title (None = blank, the label
/// lands on the directory tail).
fn validated_registration<'a>(
    path: &str,
    title: Option<&'a str>,
) -> Result<(std::path::PathBuf, Option<&'a str>), String> {
    let canonical =
        std::fs::canonicalize(path).map_err(|e| format!("workspace directory unavailable: {e}"))?;
    if !canonical.is_dir() {
        return Err(format!("not a directory: {}", canonical.display()));
    }
    let title = title.map(str::trim).filter(|t| !t.is_empty());
    if let Some(t) = title {
        crate::session::workspace::validate_workspace_name(t)?;
    }
    Ok((canonical, title))
}

/// Register an existing directory as a workspace (issue #1477): the
/// no-session registration path behind the create modal's source-folder
/// branch, so datasets can be pre-loaded before any session opens. Strict
/// validation: the directory must exist (canonicalize refuses a missing
/// path -- no stray directory is minted -- and expands the Windows 8.3
/// short spelling away, so one directory cannot register under two
/// spellings) and be a directory. Zero writes at the target -- only the
/// app-side registry file changes. An already-recorded directory is
/// idempotent success: the LRU bump, the one-way explicit upgrade, the
/// title kept (ADR-0138 Decision 3). A blank title falls to the directory
/// tail; a non-blank one faces the full named-workspace rule -- the
/// backend is the trust boundary, the error face mirroring
/// [`create_workspace`]'s String channel.
#[tauri::command]
pub fn register_workspace_directory(
    registry: State<'_, Arc<crate::workspace::WorkspaceRegistry>>,
    path: String,
    title: Option<String>,
) -> Result<RegisteredWorkspace, String> {
    let (canonical, title) = validated_registration(&path, title.as_deref())?;
    let record_existed = registry
        .record_explicit(&canonical, title)
        .map_err(|detail| format!("workspace registration failed: {detail}"))?;
    Ok(RegisteredWorkspace {
        workspace: RecentWorkspace {
            path: canonical.display().to_string(),
            label: registry.label_of(&canonical),
            explicit: true,
            exists: true,
        },
        record_existed,
    })
}

/// Resolve the registry key for a path the frontend echoes back from a
/// listing projection: canonicalize when the directory exists (the bound
/// spelling rule), fall back to the verbatim string for a dangling record
/// -- a missing directory cannot canonicalize, but its record stays
/// renameable and removable (issue #1392).
fn resolve_registry_key(path: &str) -> std::path::PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| std::path::PathBuf::from(path))
}

/// Rename a workspace record (issue #1392): overwrites the display `title`
/// only -- the directory and its path are never touched, duplicate titles
/// are allowed, and the pill / popover / sidebar faces all re-derive from
/// the registry on the next fetch. Strict: a missing record or a refused
/// write surfaces to the user.
/// The rename face's server-side guard: trim + non-empty only. The full
/// naming rule (length cap, illegal characters, trailing dot) is the mint
/// path's contract -- there the name becomes a directory; a rename writes
/// the display title only, so the shared frontend guard is that rule's
/// only enforcer on this face (issue #1392 review).
fn rename_title(title: &str) -> Result<&str, String> {
    let title = title.trim();
    if title.is_empty() {
        return Err("workspace title must not be empty".to_string());
    }
    Ok(title)
}

/// Apply the rename for a path the frontend echoes back from a listing
/// projection. The echo is the recorded spelling by construction, but a
/// directory re-created in a different case (or a junction swapped under
/// the path) canonicalizes AWAY from the stored key -- on a canonical-key
/// miss, retry the verbatim echo before surfacing the refusal (issue
/// #1392 review).
fn rename_registry_record(
    registry: &crate::workspace::WorkspaceRegistry,
    path: &str,
    title: &str,
) -> Result<(), String> {
    let key = resolve_registry_key(path);
    let attempt = registry.rename(&key, title);
    if attempt.is_err() && key != std::path::Path::new(path) {
        return registry.rename(std::path::Path::new(path), title);
    }
    attempt
}

/// Apply the remove-from-list for an echoed path: the same dual-spelling
/// rule as the rename -- the idempotent miss would otherwise report
/// success for a record the re-canonicalized key never found, leaving the
/// group standing in the section (issue #1392 review).
fn remove_registry_record(
    registry: &crate::workspace::WorkspaceRegistry,
    path: &str,
) -> Result<(), String> {
    let key = resolve_registry_key(path);
    if !registry.remove_record(&key)? && key != std::path::Path::new(path) {
        registry.remove_record(std::path::Path::new(path))?;
    }
    Ok(())
}

/// Apply a strict per-record registry write for an echoed path under the
/// dual-spelling rule (the rename face's, issue #1392): a record stored
/// under a spelling the re-canonicalized key misses (a junction swapped
/// under the path, a record predating the filesystem's final form) must
/// not strand the write -- retry the verbatim echo before surfacing the
/// refusal. Shared by the memory + extraction toggles (issue #1530).
fn set_registry_toggle_dual_spelling(
    registry: &crate::workspace::WorkspaceRegistry,
    workspace: &str,
    write: impl Fn(&crate::workspace::WorkspaceRegistry, &std::path::Path) -> Result<(), String>,
) -> Result<(), String> {
    let key = resolve_registry_key(workspace);
    let attempt = write(registry, &key);
    if attempt.is_err() && key != std::path::Path::new(workspace) {
        return write(registry, std::path::Path::new(workspace));
    }
    attempt
}

/// The memory toggle's command face (issue #1529) over the shared
/// dual-spelling rule.
fn set_memory_registry_toggle(
    registry: &crate::workspace::WorkspaceRegistry,
    workspace: &str,
    enabled: bool,
) -> Result<(), String> {
    set_registry_toggle_dual_spelling(registry, workspace, |registry, key| {
        registry.set_memory_enabled(key, enabled)
    })
}

#[tauri::command]
pub fn rename_workspace(
    registry: State<'_, Arc<crate::workspace::WorkspaceRegistry>>,
    path: String,
    title: String,
) -> Result<(), String> {
    rename_registry_record(&registry, &path, rename_title(&title)?)
}

/// Remove a workspace record (issue #1392): a ledger edit, not a filesystem
/// delete -- the directory stays and the sessions bound to it fall back to
/// the sidebar's recent list (membership derives from the session header).
/// Idempotent on an unknown path.
#[tauri::command]
pub fn remove_workspace(
    registry: State<'_, Arc<crate::workspace::WorkspaceRegistry>>,
    path: String,
) -> Result<(), String> {
    remove_registry_record(&registry, &path)
}

/// Why a workspace-dataset command failed (ADR-0141): the adjacently-tagged
/// `{kind, data}` shape the other command errors use, so the panel can render
/// the xlsx redirect and the corrupt-manifest posture distinctly instead of a
/// bare engine string.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(tag = "kind", content = "data")]
pub enum WorkspaceDatasetError {
    /// The direct add and replace faces refuse workbooks (ADR-0141 D11 as
    /// revised, #1552): the catalog owns the guided-dialog redirect and
    /// remove-then-reimport wording this kind triggers.
    XlsxRejected,
    LegacyExcel,
    UnsupportedFormat(String),
    /// The manifest exists but does not parse (preserved as `.corrupt` and
    /// refused, ADR-0141 D8).
    ManifestCorrupt(String),
    NotFound,
    /// A rename arrived with a blank display label.
    InvalidLabel,
    /// The rename's label is already shown by another entry.
    DisplayTaken(String),
    /// The engine could not parse the source file (issue #1483): the panel
    /// renders its own sentence, this detail rides after it.
    DataUnreadable(String),
    Io(String),
}

impl From<crate::workspace::datasets::StoreError> for WorkspaceDatasetError {
    fn from(e: crate::workspace::datasets::StoreError) -> Self {
        use crate::workspace::datasets::StoreError;
        match e {
            StoreError::XlsxRejected => WorkspaceDatasetError::XlsxRejected,
            StoreError::LegacyExcel => WorkspaceDatasetError::LegacyExcel,
            StoreError::UnsupportedFormat { requested } => {
                WorkspaceDatasetError::UnsupportedFormat(requested)
            }
            StoreError::ManifestCorrupt { detail } => {
                WorkspaceDatasetError::ManifestCorrupt(detail)
            }
            StoreError::NotFound => WorkspaceDatasetError::NotFound,
            StoreError::InvalidLabel => WorkspaceDatasetError::InvalidLabel,
            StoreError::DisplayTaken(label) => WorkspaceDatasetError::DisplayTaken(label),
            StoreError::DataUnreadable { detail } => WorkspaceDatasetError::DataUnreadable(detail),
            StoreError::Io { detail } => WorkspaceDatasetError::Io(detail),
        }
    }
}

/// The shared-dataset panel's list face (ADR-0141 D4/D8): every manifest
/// entry, flagged (not hidden) when its store file is missing.
#[tauri::command]
pub fn list_workspace_datasets(
    workspace: String,
) -> Result<Vec<crate::workspace::ListedDataset>, WorkspaceDatasetError> {
    crate::workspace::datasets::list(std::path::Path::new(&workspace)).map_err(Into::into)
}

/// Composer "@" file-reference candidates (ADR-0160 D4): non-data files and
/// directories inside a workspace, ranked and capped. Read-only -- the walk
/// writes nothing and follows no symlink. Runs off the async/UI thread
/// because a large tree walk reads directory entries synchronously.
#[tauri::command]
pub async fn search_workspace_references(
    root: String,
    query: String,
    limit: usize,
) -> Result<Vec<crate::workspace::WorkspaceReferenceRow>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::workspace::references::search(std::path::Path::new(&root), &query, limit)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Add a source file to the workspace store (ADR-0141 D2): runs the DuckDB
/// copy-in off the async/UI thread (a large first-time source converts for
/// minutes, the same AC the session ingest has).
#[tauri::command]
pub async fn add_workspace_dataset(
    workspace: String,
    path: String,
) -> Result<crate::workspace::DatasetEntry, WorkspaceDatasetError> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::workspace::datasets::add(
            std::path::Path::new(&workspace),
            std::path::Path::new(&path),
        )
        .map_err(Into::into)
    })
    .await
    .map_err(|e| WorkspaceDatasetError::Io(e.to_string()))?
}

/// Remove a shared dataset (ADR-0141 D7): the manifest drops the name at
/// once; bound sessions keep their hard links until they end. Runs off the
/// async/UI thread -- the manifest mutation lock may be held by a converting
/// add for minutes.
#[tauri::command]
pub async fn remove_workspace_dataset(
    workspace: String,
    reference_name: String,
) -> Result<(), WorkspaceDatasetError> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::workspace::datasets::remove(std::path::Path::new(&workspace), &reference_name)
            .map_err(Into::into)
    })
    .await
    .map_err(|e| WorkspaceDatasetError::Io(e.to_string()))?
}

/// Replace a shared dataset's content under the stable name (ADR-0141 D7).
/// Copy-in runs off the async/UI thread.
#[tauri::command]
pub async fn replace_workspace_dataset(
    workspace: String,
    reference_name: String,
    path: String,
) -> Result<crate::workspace::DatasetEntry, WorkspaceDatasetError> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::workspace::datasets::replace(
            std::path::Path::new(&workspace),
            &reference_name,
            std::path::Path::new(&path),
        )
        .map_err(Into::into)
    })
    .await
    .map_err(|e| WorkspaceDatasetError::Io(e.to_string()))?
}

/// Read a workbook parked for the shared face's guided import (ADR-0141 D11
/// as revised, issue #1552) and return its confirmation payload: every
/// visible non-blank sheet's two-state + previews. The parse parks in-process keyed by
/// (workspace, path) so the dialog's paging never re-reads the file; a
/// superseding preview replaces the entry, a landed or cancelled import
/// drops it. Runs the parse off the async/UI thread (AC8's shared-face
/// posture).
#[tauri::command]
pub async fn preview_workspace_dataset(
    workspace: String,
    path: String,
) -> Result<GuidanceRequest, WorkspaceDatasetError> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::workspace::datasets::preview(
            std::path::Path::new(&workspace),
            std::path::Path::new(&path),
        )
        .map_err(Into::into)
    })
    .await
    .map_err(|e| WorkspaceDatasetError::Io(e.to_string()))?
}

/// Add a workbook's checked sheets as shared datasets, after a
/// `preview_workspace_dataset` round trip gathered the user's per-sheet
/// rectify choices. Reuses the preview's parked parse (issue #1554); a miss
/// falls back to a fresh parse. Runs the copy-in off the async/UI thread.
#[tauri::command]
pub async fn add_workspace_dataset_guided(
    workspace: String,
    path: String,
    guidance: Vec<SheetGuidance>,
) -> Result<Vec<crate::workspace::DatasetEntry>, WorkspaceDatasetError> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::workspace::datasets::add_guided(
            std::path::Path::new(&workspace),
            std::path::Path::new(&path),
            &guidance,
        )
        .map_err(Into::into)
    })
    .await
    .map_err(|e| WorkspaceDatasetError::Io(e.to_string()))?
}

/// Serve one preview window for a sheet parked by
/// `preview_workspace_dataset` (issue #1552), from the retained parse --
/// zero workbook re-parse per page. A miss (committed, discarded, or
/// superseded) rejects so a stale dialog can never render window rows from
/// a different workbook.
#[tauri::command]
pub async fn workspace_dataset_preview_window(
    workspace: String,
    path: String,
    sheet_name: String,
    offset: usize,
    limit: usize,
) -> Result<Vec<Vec<String>>, WorkspaceDatasetError> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::workspace::datasets::parked_window(
            std::path::Path::new(&workspace),
            std::path::Path::new(&path),
            &sheet_name,
            offset,
            limit,
        )
        .ok_or_else(|| {
            WorkspaceDatasetError::Io(format!(
                "no parked preview for sheet \"{sheet_name}\" of {path} (already committed, discarded, or superseded)"
            ))
        })
    })
    .await
    .map_err(|e| WorkspaceDatasetError::Io(e.to_string()))?
}

/// Drop a parked preview parse (the dialog-cancel path, issue #1552).
/// Idempotent.
#[tauri::command]
pub async fn discard_workspace_dataset_preview(
    workspace: String,
    path: String,
) -> Result<(), WorkspaceDatasetError> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::workspace::datasets::discard_parked(
            std::path::Path::new(&workspace),
            std::path::Path::new(&path),
        );
        Ok::<(), WorkspaceDatasetError>(())
    })
    .await
    .map_err(|e| WorkspaceDatasetError::Io(e.to_string()))?
}

/// Rename a shared dataset's display label (ADR-0037's dual-name scheme on
/// the shared face): the reference name, the resume triple and the injection
/// card are untouched. Runs off the async/UI thread like the other mutators
/// (the shared manifest lock).
#[tauri::command]
pub async fn rename_workspace_dataset(
    workspace: String,
    reference_name: String,
    new_display: String,
) -> Result<crate::workspace::DatasetEntry, WorkspaceDatasetError> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::workspace::datasets::rename(
            std::path::Path::new(&workspace),
            &reference_name,
            &new_display,
        )
        .map_err(Into::into)
    })
    .await
    .map_err(|e| WorkspaceDatasetError::Io(e.to_string()))?
}

/// Update a shared dataset's privacy (ADR-0141 D10): a workspace-level asset
/// attribute, effective for every bound session on its next turn. Runs off
/// the async/UI thread like the other mutators (the shared manifest lock).
#[tauri::command]
pub async fn set_workspace_dataset_privacy(
    workspace: String,
    reference_name: String,
    privacy: crate::model::DatasetPrivacy,
) -> Result<crate::workspace::DatasetEntry, WorkspaceDatasetError> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::workspace::datasets::set_privacy(
            std::path::Path::new(&workspace),
            &reference_name,
            privacy,
        )
        .map_err(Into::into)
    })
    .await
    .map_err(|e| WorkspaceDatasetError::Io(e.to_string()))?
}

/// The memory panel's full read (issue #1529, calibrated by #1530): the
/// workspace's memory rows (title, category, hook, absolute reveal target)
/// plus the index usage percentage the color scale renders. A missing
/// memory directory lists empty (zero-footprint fresh workspace).
#[tauri::command]
pub fn list_workspace_memory(
    workspace: String,
) -> Result<crate::persistence::memory::ListedMemorySection, String> {
    Ok(crate::persistence::memory::list_section(
        &crate::persistence::memory::workspace_memory_dir(std::path::Path::new(&workspace)),
    ))
}

/// The memory panel's USER-layer read (issue #1531): the app-domain
/// user memories, listed beside the workspace section. Read-only -- the
/// user layer has no create form (hand-written files only, D4), so this
/// and the folder open below are the layer's whole panel surface.
#[tauri::command]
pub fn list_user_memory(
    app: tauri::AppHandle,
) -> Result<crate::persistence::memory::ListedMemorySection, String> {
    Ok(crate::persistence::memory::list_section(
        &crate::persistence::default_user_memory_root(&app),
    ))
}

/// Create a memory from the panel's form (issue #1538): the host stamps
/// `source: manual` + today's date; the type arrives as the enum itself --
/// serde refuses an unknown variant at the IPC boundary, so no string
/// mapping lives here.
#[tauri::command]
pub fn create_workspace_memory(
    workspace: String,
    title: String,
    description: String,
    memory_type: crate::persistence::memory::MemoryType,
) -> Result<(), String> {
    crate::persistence::memory::create_entry(
        &crate::persistence::memory::workspace_memory_dir(std::path::Path::new(&workspace)),
        &title,
        &description,
        memory_type,
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

/// Delete a memory file from the panel's row action (issue #1591): the
/// store takes the file name (guard inside), the index self-heals on the
/// next read. Workspace-layer only -- the user layer's panel has no
/// delete (the hand-written-files ruling, #1531 D4).
#[tauri::command]
pub fn delete_workspace_memory(workspace: String, file: String) -> Result<(), String> {
    crate::persistence::memory::delete_entry(
        &crate::persistence::memory::workspace_memory_dir(std::path::Path::new(&workspace)),
        &file,
    )
    .map_err(|e| e.to_string())
}

/// Open the workspace's memory directory (issue #1538): create the family
/// on demand (the zero-footprint fresh workspace included) and hand back
/// the absolute path for the front-end opener.
#[tauri::command]
pub fn open_workspace_memory_dir(workspace: String) -> Result<String, String> {
    let dir = crate::persistence::memory::workspace_memory_dir(std::path::Path::new(&workspace));
    crate::persistence::memory::ensure_memory_dir(&dir)
        .map(|p| p.to_string_lossy().into_owned())
        // An io::Error carries no path -- name the directory so the
        // surfaced failure (and the log) is diagnosable.
        .map_err(|e| format!("failed to create the memory folder {}: {e}", dir.display()))
}

/// Open the user-layer memory directory (issue #1531): the app-domain
/// `memory/` root, created on demand -- the user layer's hand-write
/// entry point (any editor, via the folder).
#[tauri::command]
pub fn open_user_memory_dir(app: tauri::AppHandle) -> Result<String, String> {
    let dir = crate::persistence::default_user_memory_root(&app);
    crate::persistence::memory::ensure_memory_dir(&dir)
        .map(|p| p.to_string_lossy().into_owned())
        // Same as the workspace twin: the io::Error names no directory.
        .map_err(|e| format!("failed to create the memory folder {}: {e}", dir.display()))
}

/// Read a workspace's memory toggle (issue #1529): `true` unless the record
/// opted out. A missing record reads the default-on posture.
#[tauri::command]
pub fn get_workspace_memory_enabled(
    registry: State<'_, Arc<crate::workspace::WorkspaceRegistry>>,
    workspace: String,
) -> bool {
    registry.memory_enabled(&resolve_registry_key(&workspace))
}

/// Write a workspace's memory toggle (issue #1529): gates the built-in
/// engine's memory injection and deactivates the panel. Strict -- a
/// missing record or refused write surfaces; the dual-spelling retry is
/// [`set_memory_registry_toggle`], the rename face's echoed-path rule.
#[tauri::command]
pub fn set_workspace_memory_enabled(
    registry: State<'_, Arc<crate::workspace::WorkspaceRegistry>>,
    workspace: String,
    enabled: bool,
) -> Result<(), String> {
    set_memory_registry_toggle(&registry, &workspace, enabled)
}

/// Read a workspace's extraction toggle (issue #1530): OFF unless the
/// record opted in (ADR-0147 Decision 6 -- the write path's own gate,
/// deliberately separate from the memory read toggle).
#[tauri::command]
pub fn get_workspace_auto_extraction(
    registry: State<'_, Arc<crate::workspace::WorkspaceRegistry>>,
    workspace: String,
) -> bool {
    registry.auto_extraction(&resolve_registry_key(&workspace))
}

/// Write a workspace's extraction toggle (issue #1530). Strict like the
/// memory toggle's write, on the same dual-spelling rule.
#[tauri::command]
pub fn set_workspace_auto_extraction(
    registry: State<'_, Arc<crate::workspace::WorkspaceRegistry>>,
    workspace: String,
    enabled: bool,
) -> Result<(), String> {
    set_registry_toggle_dual_spelling(&registry, &workspace, |registry, key| {
        registry.set_auto_extraction(key, enabled)
    })
}

/// The panel's extraction face (issue #1530): the workspace's latest
/// extraction status (running / skipped + reason / no new facts /
/// extracted titles / failed detail). `None` = no extraction ever ran.
/// The lookup rides the same canonical key discipline as the toggle faces
/// (issue #1530 review: a raw-spelling miss would silently blank the
/// status line).
#[tauri::command]
pub fn get_workspace_extraction_status(
    hub: State<'_, Arc<crate::workspace::extract_runtime::ExtractionHub>>,
    workspace: String,
) -> Option<crate::workspace::extract_runtime::ExtractionStatus> {
    hub.status(&resolve_registry_key(&workspace))
}

/// Close a session (ADR-0055): mark closing, fire cancel, and remove the entry
/// from the store. Returns immediately -- it does NOT wait for an in-flight
/// ask. If a turn is in flight, cancel fires (HTTP still runs to completion
/// <=120s, ADR-0021 soft-cancel) and the ask's post-turn check sees `closing`
/// and discards the outcome (no thread append, no recipe persist). New commands
/// targeting this id after close reject as unknown session. The DuckDB instance
/// + the bound `recipe.json` canonical-writer key are released when the last
/// `Arc<SessionHandle>` drops (immediately if no ask is in flight, or when the
/// in-flight ask's clone drops after its discard).
///
/// ADR-0089 Decision 6: if the timeline is completely empty (no turns, no
/// source lifecycle, attach, or discard events), the per-session
/// directory is deleted so empty sessions do not linger as sidebar entries.
/// Uses `try_lock` so the close never blocks on an in-flight ask (ADR-0055).
/// Returns `true` when cleanup happened, `false` for a normal close or when
/// the lock was unavailable (ask in flight).
#[tauri::command]
pub async fn close_session(
    store: State<'_, Arc<SessionStore>>,
    extraction: State<'_, Arc<crate::workspace::extract_runtime::ExtractionHub>>,
    session_id: String,
) -> Result<bool, SessionError> {
    // Issue #1530: abort + bounded-drain the session's extraction lane
    // first (in-flight model calls void on the generation bump; the drain
    // waits at most a bounded window, so a close never hangs on a slow
    // call).
    extraction.close_and_drain(&session_id);
    // Exempt from resolve_session (issue #1412): the typed id keys into
    // close_and_cleanup_empty, which addresses by id, not by handle.
    let id = SessionId::parse(&session_id)?;
    store.close_and_cleanup_empty(&id)
}

/// The wire row from `list_live_sessions` (issue #842): one live session the
/// reloaded frontend can re-adopt (or, for `in_flight`, close and re-open
/// from disk). Mirrors [`crate::LiveSessionSnapshot`] with the `recipe.json` path
/// flattened to a lossy string, the same conversion `create_session`'s reply
/// uses.
#[derive(Debug, Clone, serde::Serialize)]
pub struct LiveSessionEntry {
    pub session_id: SessionId,
    pub recipe_path: Option<String>,
    pub session_name: Option<String>,
    pub in_flight: bool,
}

/// Enumerate the store's live sessions for the frontend's startup re-adoption
/// sweep (issue #842). Read-only; an empty reply (the normal cold start --
/// no webview reload happened) leaves the caller's open-session set
/// untouched.
#[tauri::command]
pub fn list_live_sessions(
    store: State<'_, Arc<SessionStore>>,
) -> Result<Vec<LiveSessionEntry>, SessionError> {
    Ok(store
        .list_live()?
        .into_iter()
        .map(|row| LiveSessionEntry {
            session_id: row.session_id,
            recipe_path: row.recipe_path.map(|p| p.to_string_lossy().into_owned()),
            session_name: row.session_name,
            in_flight: row.in_flight,
        })
        .collect())
}

/// Close a session AND block until the canonical single-writer key is released
/// (ADR-0063). The delete path's variant of close: `delete_session`'s
/// `try_acquire` gate (ADR-0035) succeeds only once [`Session::Drop`] has run,
/// so a delete that races an in-flight ask must wait for the ask's `Arc` clone
/// to drop. The pure-close variant ([`close_session`]) stays fire-and-forget
/// (ADR-0055) -- this command is the wait variant the delete path uses.
///
/// Resolves immediately when no ask is in flight (detach drops the last `Arc` ->
/// `Session::Drop` fires before `recv_timeout` starts). Resolves when the
/// in-flight ask's post-turn discard drops its clone. Times out at
/// [`CLOSE_WAIT_RELEASE_TIMEOUT`] (120s) -> the caller surfaces an error so the
/// user can retry; the single-writer gate is NOT bypassed.
#[tauri::command]
pub async fn close_session_and_wait_release(
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
) -> Result<(), SessionError> {
    // Exempt from resolve_session (issue #1412): the typed id keys into
    // detach, which addresses by id, not by handle.
    let id = SessionId::parse(&session_id)?;
    // Detach: mark closing + fire cancel + remove from the map + return the
    // handle. After this, no new commands can target the id (get -> NotFound).
    let detached = store.detach(&id)?;
    // Take the drop-signal receiver BEFORE releasing our handle clone so the
    // channel stays open regardless of refcount changes. A None here means a
    // second close-wait raced us -- the frontend calls once, so this is a
    // defensive refusal.
    let rx = detached.take_drop_signal()?.ok_or_else(|| {
        SessionError::Engine(
            "close-wait conflict (concurrent close-and-wait-release); retry shortly".into(),
        )
    })?;
    // Drop our handle reference. If no in-flight ask holds a clone, this is the
    // last Arc -> Session::Drop fires -> sender signals -> rx resolves at once.
    // If an ask is in flight, the signal fires when the ask's clone drops after
    // its post-turn discard (closing was set before cancel, so the discard is
    // guaranteed).
    drop(detached);
    // Block on a worker thread (std mpsc::recv_timeout is blocking); the
    // canonical key is released in Session::Drop on this same drop chain.
    // Disconnected (without a prior Ok) means the sender was never armed -- a
    // test Session outside any store -- treat as released (no key to wait on).
    let waited = tauri::async_runtime::spawn_blocking(move || {
        match rx.recv_timeout(CLOSE_WAIT_RELEASE_TIMEOUT) {
            Ok(()) => Ok(()),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(SessionError::Engine(
                "close-wait timed out (in-flight ask unfinished after 120s); retry shortly".into(),
            )),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Ok(()),
        }
    })
    .await
    .map_err(|e| SessionError::Engine(e.to_string()))?;
    waited
}

/// Ingest a file into the named session. Runs the DuckDB copy-in off the
/// async/UI thread (AC8: does not freeze the app) and returns the outcome
/// descriptor or a clear error.
#[tauri::command]
pub async fn ingest_file(
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
    path: String,
) -> Result<LoadOutcome, SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    reject_if_resuming(&handle)?;
    let handle = Arc::clone(&handle);
    let outcome = tauri::async_runtime::spawn_blocking(move || {
        let mut s = handle.session_lock()?;
        Ok::<LoadOutcome, SessionError>(s.ingest(Path::new(&path)))
    })
    .await
    .map_err(|e| SessionError::Engine(e.to_string()))??;
    Ok(outcome)
}

/// Ingest an external directory as a reference-form dataset (ADR-0156) into
/// the named session: the user-exclusive creation face (directory picker +
/// dedicated command -- the agent's DDL-banned SQL face never routes here).
/// Footer-level validation + metadata compute may walk thousands of files,
/// so it runs off the async/UI thread like `ingest_file`. Returns the
/// outcome descriptor or a self-correcting error (zero match / schema
/// mismatch, D2).
#[tauri::command]
pub async fn ingest_directory(
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
    path: String,
) -> Result<LoadOutcome, SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    reject_if_resuming(&handle)?;
    let handle = Arc::clone(&handle);
    let outcome = tauri::async_runtime::spawn_blocking(move || {
        let mut s = handle.session_lock()?;
        Ok::<LoadOutcome, SessionError>(s.ingest_directory(Path::new(&path)))
    })
    .await
    .map_err(|e| SessionError::Engine(e.to_string()))??;
    Ok(outcome)
}

/// Re-ingest an Excel workbook with the user's guided rectify choices
/// (ADR-0015/0042) into the named session. Called after a `NeedsGuidance`
/// outcome once the UI has gathered header/skip choices per sheet. Runs off the
/// async/UI thread (AC8).
#[tauri::command]
pub async fn ingest_file_guided(
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
    path: String,
    guidance: Vec<SheetGuidance>,
) -> Result<LoadOutcome, SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    reject_if_resuming(&handle)?;
    let handle = Arc::clone(&handle);
    let outcome = tauri::async_runtime::spawn_blocking(move || {
        let mut s = handle.session_lock()?;
        Ok::<LoadOutcome, SessionError>(s.ingest_guided(Path::new(&path), &guidance))
    })
    .await
    .map_err(|e| SessionError::Engine(e.to_string()))??;
    Ok(outcome)
}

/// Fetch one preview window for a sheet parked on the guided-load dialog
/// (issue #750): rows `[offset .. offset + limit)` rendered as strings, served
/// from the parse the `NeedsGuidance` outcome retained on the session -- zero
/// workbook re-parse per page. The (path, sheet) pair must match the retained
/// guidance; a miss (committed, discarded, or superseded) rejects so a stale
/// dialog can never render window rows from a different workbook. Read-only:
/// takes the session lock like any command, but holds it only for the
/// retention read (not a SessionHandle lock-light read).
#[tauri::command]
pub async fn guidance_window(
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
    path: String,
    sheet_name: String,
    offset: usize,
    limit: usize,
) -> Result<Vec<Vec<String>>, SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    with_session_lock_off_thread(&handle, move |s| {
        s.guidance_window(&path, &sheet_name, offset, limit).ok_or_else(|| {
            SessionError::Engine(format!(
                "no retained guidance for sheet \"{sheet_name}\" of {path} (already committed, discarded, or superseded)"
            ))
        })
    })
    .await
}

/// Drop the session's retained guided-load parse (issue #750): the dialog's
/// cancel path frees the retained sheets (commit already drops them
/// server-side). Idempotent; the frontend fires it best-effort on cancel.
#[tauri::command]
pub async fn discard_guided_retention(
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
) -> Result<(), SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    with_session_lock_off_thread(&handle, |s| {
        s.discard_guidance_retention();
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn list_working_set(
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
) -> Result<Vec<WorkingSetRow>, SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    with_session_lock_off_thread(&handle, |s| Ok(s.list_rows())).await
}

/// The composer `@` picker's candidate list (ADR-0160 D3): the session's
/// non-stale working-set rows (active first) plus the bound workspace's
/// shared entries not attached here, each carrying its session-side
/// authoritative name. Pre-assigns those names (the dead-card reservation),
/// so this read face is not side-effect free -- the alias it shows is the
/// alias the first SQL reference resolves to.
#[tauri::command]
pub async fn list_mention_datasets(
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
) -> Result<Vec<crate::model::MentionDatasetRow>, SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    with_session_lock_off_thread(&handle, |s| Ok(s.mention_datasets())).await
}

#[tauri::command]
pub async fn active_dataset(
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
) -> Result<Option<DatasetDescriptor>, SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    with_session_lock_off_thread(&handle, |s| Ok(s.active())).await
}

#[tauri::command]
pub async fn get_dataset(
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
    reference_name: String,
) -> Result<Option<DatasetDescriptor>, SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    with_session_lock_off_thread(&handle, move |s| Ok(s.get(&reference_name))).await
}

/// Rename a dataset's display label (ADR-0037, slice 4a issue #8): display-only
/// -- the reference name is untouched, so SQL / recipe / active references stay
/// valid. No copy-in, just an in-memory label swap, but the gate wait still
/// runs off the IPC thread like every gate-waiting command (issue #1486).
/// Rejects an unknown reference or a label already shown by another dataset.
#[tauri::command]
pub async fn rename_dataset(
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
    reference_name: String,
    new_display: String,
) -> Result<DatasetDescriptor, SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    reject_if_resuming(&handle)?;
    with_session_lock_off_thread(&handle, move |s| {
        s.rename_display(&reference_name, &new_display)
            .map_err(SessionError::RenameDataset)
    })
    .await
}

/// Re-upload a file onto an existing dataset's reference name (ADR-0042, issue
/// #11 slice 4b): a fresh snapshot takes over the name and the old one is
/// discarded. Distinct entry from `ingest_file` (add) -- the reference name to
/// take over is explicit. Runs the copy-in off the async/UI thread (AC8).
#[tauri::command]
pub async fn replace_source(
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
    reference_name: String,
    path: String,
) -> Result<LoadOutcome, SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    reject_if_resuming(&handle)?;
    let handle = Arc::clone(&handle);
    let outcome = tauri::async_runtime::spawn_blocking(move || {
        let mut s = handle.session_lock()?;
        Ok::<LoadOutcome, SessionError>(s.replace_source(&reference_name, Path::new(&path)))
    })
    .await
    .map_err(|e| SessionError::Engine(e.to_string()))??;
    Ok(outcome)
}

/// Map a working-set privacy outcome to the typed IPC result (issue #127).
/// [`Session::set_privacy`] returns `None` for an unknown reference name; this
/// maps that `None` to [`SessionError::RemoveSource`](
/// [`RemoveSourceError::NotFound`]) so the frontend renders the shared
/// `error.dataset.notFound` locale message instead of a free-text Engine
/// string. Extracted from the command so the unit test exercises the real
/// mapping path, not an inlined copy (the command's `State` arg blocks a
/// direct call).
fn privacy_update_to_result(
    outcome: Option<DatasetDescriptor>,
    reference_name: &str,
) -> Result<DatasetDescriptor, SessionError> {
    outcome.ok_or_else(|| {
        SessionError::RemoveSource(RemoveSourceError::NotFound(reference_name.to_string()))
    })
}

/// Set a dataset's privacy controls. See [`Session::set_privacy`]
/// -- this is the Tauri/IPC command boundary wrapper. Rejects an unknown
/// reference name as a typed [`RemoveSourceError::NotFound`] (issue #127),
/// reusing the source-management domain error so the frontend renders the
/// shared `error.dataset.notFound` locale message instead of a free-text
/// Engine string.
#[tauri::command]
pub async fn set_dataset_privacy(
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
    reference_name: String,
    privacy: DatasetPrivacy,
) -> Result<DatasetDescriptor, SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    reject_if_resuming(&handle)?;
    with_session_lock_off_thread(&handle, move |s| {
        privacy_update_to_result(s.set_privacy(&reference_name, privacy), &reference_name)
    })
    .await
}

/// Remove a source Dataset from the working set (issue #38, ADR-0040).
/// Detaches the snapshot, deletes its file, drops the reference name from the
/// shared namespace, and appends a `Deleted` source lifecycle event to the
/// thread. Removal is a plain management action (ADR-0158): any source can be
/// removed, including the most recently uploaded one; dependent results are
/// marked stale by the #40 cascade rather than blocking the delete. The session
/// Mutex still serializes this against an in-flight turn (correctness), but
/// since issue
/// #1486 the gate wait runs off the IPC thread; the frontend additionally
/// disables source management via its shared `loading` flag during the
/// ADR-0040 execution window (UX) -- the two layers are independent. The
/// only I/O is a best-effort DETACH + remove_file.
#[tauri::command]
pub async fn remove_source(
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
    reference_name: String,
) -> Result<(), SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    reject_if_resuming(&handle)?;
    with_session_lock_off_thread(&handle, move |s| {
        s.remove_source(&reference_name)
            .map_err(SessionError::RemoveSource)
    })
    .await
}

/// Discard a materialized result (issue #1712): soft-invalidate the result
/// and its transitive downstream results. The descriptor, visible row, and
/// physical table stay; tool references and the LLM window drop it, and GC
/// may reclaim it later (ADR-0013). No source lifecycle event is appended --
/// discard is not a source event; it appends the non-rendered `Discard`
/// transcript event (ADR-0163 D3/D8). Typed refusals mirror `remove_source`:
/// unknown name / non-result name ride [`SessionError::DiscardResult`].
#[tauri::command]
pub async fn discard_result(
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
    reference_name: String,
) -> Result<(), SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    reject_if_resuming(&handle)?;
    with_session_lock_off_thread(&handle, move |s| {
        s.discard_result(&reference_name)
            .map_err(SessionError::DiscardResult)
    })
    .await
}

/// Preview the discard impact of one result (issue #1712): the live
/// downstream results a discard would mark stale, plus the table that would
/// become the next question's default. Read-only and lenient like
/// `preview_delete_impact`, so a failed preview never blocks the discard
/// (the commit path reports the typed refusal).
#[tauri::command]
pub async fn preview_discard_impact(
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
    reference_name: String,
) -> Result<DiscardImpactPreview, SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    with_session_lock_off_thread(&handle, move |s| {
        Ok(s.discard_impact_preview(&reference_name))
    })
    .await
}

/// The read-only upstream lineage view for one result (ADR-0159 D6): direct
/// and transitive dependencies with their precision, conservative nodes
/// terminating with a sentinel, and the invalidating event for a stale node.
/// Derived from the runtime graph -- no persistence, no mutation. Usable
/// while resuming, like the other read-only working-set commands.
#[tauri::command]
pub async fn result_lineage(
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
    reference_name: String,
) -> Result<crate::model::LineageView, SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    with_session_lock_off_thread(&handle, move |s| {
        s.result_lineage(&reference_name).ok_or_else(|| {
            SessionError::Engine(format!(
                "unknown dataset: `{reference_name}` is not in the working set"
            ))
        })
    })
    .await
}

/// Preview the delete impact of one source (issue #1063): the live results a
/// removal would mark stale, resolved to display labels in ascending
/// `result_N` order. Read-only and lenient -- an unknown reference yields an
/// empty list -- so the delete-confirm dialogs render it as the cascade-
/// impact list while a failed or empty preview never blocks the delete
/// itself (the removal path reports `NotFound`). Usable while resuming,
/// like the other read-only working-set commands.
#[tauri::command]
pub async fn preview_delete_impact(
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
    reference_name: String,
) -> Result<Vec<DeleteImpactEntry>, SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    with_session_lock_off_thread(&handle, move |s| {
        Ok(s.delete_impact_preview(&reference_name))
    })
    .await
}

/// Ask one question (PRD #1) against the named session: run one agent turn
/// (multi-step tool calls with model-driven self-correction, ADR-0077/0081)
/// and return its ADR-0028 outcome (result / textual / failed / cancelled).
/// Runs off the async/UI thread (AC8) so a slow provider never freezes the
/// app. A turn always produces an outcome; the only `Err` here is an unknown
/// session, a resume guard rejection, an in-flight guard rejection, or a
/// session-lock failure (not a turn failure -- that is a `Failed` outcome).
/// ADR-0055: if the session was closed while this turn was in flight, the
/// outcome is discarded
/// inside `ask_with_phase` (no thread append, no recipe persist).
// Tauri command wiring keeps the per-command states + the IPC params flat;
// the 8th param is the optional invocation list (ADR-0119). Same posture as
// the dispatch core's `#[allow(clippy::too_many_arguments)]`.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn ask(
    app: tauri::AppHandle,
    store: State<'_, Arc<SessionStore>>,
    live: State<'_, LiveProviderConfig>,
    skills_root: State<'_, SkillsRoot>,
    plugins_root: State<'_, PluginsRoot>,
    agents_root: State<'_, crate::agents::AgentsRoot>,
    extraction: State<'_, Arc<crate::workspace::extract_runtime::ExtractionHub>>,
    session_id: String,
    question: String,
    // The user's staged skill names (ADR-0112 picker channel, calibrated by
    // ADR-0119: submit-time invocation materialization). Optional; absent and
    // an empty list are equivalent -- the fold in the body is the single
    // normalization point, so the frontend sends the array unconditionally
    // (issue #992).
    skill_invocations: Option<Vec<String>>,
) -> Result<TurnOutcome, SessionError> {
    // The id outlives the addressing ritual (the sink / turn-progress /
    // session-named emits below address by it), so this handler keeps the
    // hand-written parse + lookup instead of [`resolve_session`].
    let id = SessionId::parse(&session_id)?;
    let handle = store.get(&id)?;
    reject_if_resuming(&handle)?;
    reject_if_in_flight(&handle)?;
    // Issue #1530: the after-turn extraction's gate inputs, read before the
    // turn -- external ACP turns never extract (the follow-up ticket's
    // scope), and only a bound workspace has a memory store to write.
    let is_external_turn = handle.runtime_and_posture().0.is_some();
    let bound_workspace = handle
        .session_lock()
        .ok()
        .and_then(|s| s.workspace().map(std::path::Path::to_path_buf));
    // The turn body moves `question` into its closure; the extraction fire
    // below needs it after the settle.
    let question_for_extraction = question.clone();
    // ADR-0080/0083: the session's tiered-approval gateway rides the turn.
    // The store-attached ApprovalState is the SAME instance the
    // `respond_tool_approval` command wakes, so an in-flow approval card
    // suspends + resumes this turn; the TauriApprovalSink emits the card
    // events addressed by sessionId. Both are built here at the command
    // boundary (the only layer holding an AppHandle, ADR-0029) and borrowed
    // per turn, so the Session stays AppHandle-free.
    let approval = handle.approval_state();
    let sink = TauriApprovalSink::new(app.clone(), id.clone());
    let handle = Arc::clone(&handle);
    // The user's configured external MCP servers ride the turn (issue #301
    // slice C-gw): the gateway connects each one per turn (ADR-0076 Q2). A
    // cheap LiveProviderConfig clone (stateless keychain + PathBuf) carries the
    // keychain borrow into the spawn_blocking closure so get_mcp_secret can
    // read each server's secret env at spawn (ADR-0029 -- the value never
    // crosses IPC back out).
    let live = live.inner().clone();
    // The plugins root is read below to close the plugin-level master switch
    // over the effective MCP set, and moves beside the skills root into the
    // turn's deps; clone it first.
    let plugins_root = plugins_root.0.clone();
    // ADR-0106: the effective set starts from config-level enablement (see
    // [`LiveProviderConfig::enabled_mcp_servers`]) -- a fresh per-turn
    // snapshot, so an edit between turns is reflected next turn. ADR-0161
    // Decision 13 subtracts the MCP servers owned by a disabled plugin: the
    // plugin master switch is absolute, applied here at the command boundary
    // (the same seam as the skills enablement overlay).
    let mcp_servers =
        crate::plugins::filter_plugin_disabled_servers(&plugins_root, live.enabled_mcp_servers());
    // ADR-0059: build the side-channel `turn-progress` emit callback here at the
    // command boundary (the only layer allowed to hold a Tauri AppHandle,
    // ADR-0029) and inject it into the turn via Session::ask_with_phase. Each
    // discrete event (Thinking + the tool-call started/completed stream,
    // ADR-0078) is emitted addressed by sessionId so a multi-session frontend
    // filters the global broadcast to its own pane (ADR-0056/0059). Cloning
    // AppHandle + the id string is cheap; the closure is FnMut (called once
    // per wait boundary + per tool call, across every loop step).
    let app_for_cb = app.clone();
    // ADR-0124 (issue #1087): the same AppHandle clone grants the asset
    // protocol scope after the turn settles, so a freshly materialized
    // artifact is iframe-servable before the card can render.
    let app_for_scope = app.clone();
    let sid = id.clone();
    // Issue #1353 (ADR-0089 Decision 4 calibrated): the same-boundary
    // AppHandle clone emits the `session-named` push -- fired exactly once
    // by `ask_with_phase_and_auto_name` when the session's first question is
    // accepted, so the sidebar row + session header update without waiting
    // for the terminal-state sync chain.
    let app_for_named = app.clone();
    let sid_for_named = id.clone();
    // Clone the skills-root path off the managed State so it can move into the
    // spawn_blocking closure (the State borrow does not cross the await). The
    // registry root is read below to resolve each mounted skill's SKILL.md body
    // + whole-file SHA-256 for prompt injection + provenance (issue #364).
    let skills_root = skills_root.0.clone();
    // The plugins root (cloned above for the MCP gate) also rides beside the
    // skills root (ADR-0161): per-turn skill resolution reads the install
    // record for qualified ids.
    // Clone the agents-root path the same way (issue #933): the turn's
    // delegation assembly scans the agent-definitions registry under the
    // held session lock below, next to the skills + CLI reads.
    let agents_root = agents_root.0.clone();
    // Issue #1414: the pure-data half of the session-side turn entry's
    // inputs, assembled here at the boundary (the MCP snapshot read before
    // the blocking window -- ADR-0106's fresh-per-turn read) and moved in
    // as one bundle.
    let deps = TurnDeps {
        live,
        mcp_servers,
        skills_root,
        plugins_root,
        agents_root,
    };
    let outcome = tauri::async_runtime::spawn_blocking(move || {
        // Issue #1414: the domain-side turn entry consumes the transport-
        // built ports (the approval gateway halves plus the three boundary
        // closures), so the orchestration -- mirror pair, assembly, turn,
        // mirror-back, grant -- runs testable without an AppHandle. The
        // `skill_invocations` fold here stays the single normalization
        // point (issue #992).
        handle.run_turn(
            &question,
            skill_invocations.as_deref().unwrap_or(&[]),
            &deps,
            TurnPorts {
                approval: &approval,
                sink: &sink,
                on_phase: Box::new(move |phase| {
                    // Fire-and-forget by design: the turn result rides the command
                    // reply, not this channel. But a failing sink must not be
                    // invisible -- a stuck live card with no trail is undiagnosable,
                    // so log the emit error (ADR-0029 honest-degrade; debug, since a
                    // torn-down webview fails every emit and is the expected case).
                    if let Err(e) = app_for_cb.emit(
                        "turn-progress",
                        &TurnProgress {
                            session_id: sid.clone(),
                            phase,
                        },
                    ) {
                        log::debug!(
                            target: "toptopduck::commands",
                            "turn-progress emit failed (likely a torn-down webview): {e}"
                        );
                    }
                }),
                on_named: Box::new(move |name| {
                    // Issue #1353: the turn-start auto-name push. Fire-and-forget
                    // like turn-progress above -- the name also lands through the
                    // terminal-state sync chain (syncSessionName), so a dropped
                    // event is a missed early update, not a lost one. Debug-level
                    // for the same reason (a torn-down webview fails every emit).
                    if let Err(e) = app_for_named.emit(
                        "session-named",
                        &SessionNamedPayload {
                            session_id: sid_for_named.clone(),
                            name: name.to_string(),
                        },
                    ) {
                        log::debug!(
                            target: "toptopduck::commands",
                            "session-named emit failed (likely a torn-down webview): {e}"
                        );
                    }
                }),
                grant_scope: Box::new(move |paths| {
                    grant_artifact_asset_scope(&app_for_scope, paths)
                }),
            },
        )
    })
    .await
    .map_err(|e| SessionError::Engine(e.to_string()))??;
    // Issue #1530: fire-and-forget the after-turn extraction. Only a
    // SETTLED built-in turn with a bound workspace fires -- Failed and
    // Cancelled turns carry no settled facts. The reply never waits on
    // this: the hub's scheduler owns its own thread, and a close aborts +
    // drains it bounded.
    if !is_external_turn {
        if let Some(workspace) = bound_workspace {
            if let Some(response_text) = settled_reply_for_extraction(&outcome) {
                extraction.submit_turn(
                    &session_id,
                    &workspace,
                    &question_for_extraction,
                    &response_text,
                    // v1's built-in table has no memory-write tool (the
                    // guard's reserved names fire only when that tool
                    // exists); the turn's tool names arrive as the empty
                    // set by construction.
                    Vec::new(),
                );
            }
        }
    }
    Ok(outcome)
}

/// Issue #1530's firing contract, extracted for its truth-table pin: the
/// settled-reply projection. `Some(text)` only for a settled outcome --
/// Failed and Cancelled turns carry no settled facts, so they never fire
/// an extraction. The caller additionally gates on the turn being built-in
/// (external ACP turns never fire) and a bound workspace.
fn settled_reply_for_extraction(outcome: &TurnOutcome) -> Option<String> {
    match outcome {
        TurnOutcome::Materialized { body, .. } => Some(body.clone().unwrap_or_default()),
        TurnOutcome::Textual { body, .. } => Some(body.clone()),
        TurnOutcome::Failed(_) | TurnOutcome::Cancelled(_) => None,
    }
}

/// Cancel the named session's in-flight turn (ADR-0021, issue #28). Fires THAT
/// session's cancel token, which sets the cooperative flag AND interrupts the
/// running DuckDB query; the in-flight `ask` lands as a Cancelled outcome at
/// its next check. Addressed by `session_id` (ADR-0056): each session has its
/// own token, so a cancel reaches exactly one session's turn without touching
/// any other. Safe when no turn is in flight (sets a flag the next `ask`
/// resets before it starts). Always succeeds once the session is known: cancel
/// is a best-effort signal, not a transaction.
#[tauri::command]
pub fn cancel(store: State<'_, Arc<SessionStore>>, session_id: String) -> Result<(), SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    handle.fire_cancel();
    Ok(())
}

/// Read the named session's conversation thread (ADR-0028/0039/0040): the
/// unified timeline of turns AND source lifecycle events, in order.
/// A snapshot read of the session history with no copy-in; the gate wait
/// runs off the IPC thread like every gate-waiting command (issue #1486). The
/// frontend renders this as the always-visible thread (turns + source events);
/// the window assembler reads only the turns (the session filters source events
/// out before assembly), so source events never enter the LLM payload.
#[tauri::command]
pub async fn conversation(
    app: tauri::AppHandle,
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
) -> Result<Vec<ThreadEntry>, SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    let entries = with_session_lock_off_thread(&handle, |s| Ok(s.conversation())).await?;
    // ADR-0124 (issue #1087), tightened to a file-level allowlist by
    // ADR-0137 Decision 6 (#1383): every manifest-named file must be
    // iframe-servable before a card can render -- the whitelist is
    // re-granted on every thread read (session open / remount; idempotent
    // by pattern). Deliberately post-lock (issue #1412's one reordering):
    // the grant derives from the owned snapshot above and takes no lock the
    // session gate orders against, so holding the guard across the
    // app-handle call would only widen ADR-0056's window.
    grant_artifact_asset_scope(&app, &crate::session::artifacts::referenced_paths(&entries));
    Ok(entries)
}

/// Upper bound on the md text `read_artifact_text` returns: the md-via-IPC
/// ruling is ADR-0124 Decision 4; the byte value itself is an implementation
/// parameter (a bounded inline report, not an arbitrary file read). Beyond
/// the cap the command refuses rather than materializing an unbounded
/// payload into the webview.
const ARTIFACT_TEXT_MAX_BYTES: u64 = 2 * 1024 * 1024;

/// Widen the asset protocol's runtime scope to exactly the thread's
/// manifest-referenced files (ADR-0137 Decision 6, tightening ADR-0124
/// Decision 4: the file-level allowlist behind iframe embeds -- a
/// manifest-named file becomes iframe-servable wherever it lives,
/// including a user-directory original, while the workspace directory
/// as a whole is deliberately NOT granted). Idempotent: the scope is a
/// pattern set, re-granting adds nothing. Failures log and degrade: the
/// iframe render then fails honest (whether the card offers an
/// external-open fallback is #1088's render-time concern, not a
/// grant-time fact).
fn grant_artifact_asset_scope(app: &tauri::AppHandle, paths: &[PathBuf]) {
    // ADR-0137 Decision 6 (issue #1383): file-level allowlist -- exactly
    // the files the thread's artifact manifests have referenced. The
    // session workspace directory as a whole is deliberately NOT granted
    // (an arbitrary html beside a deliverable must not become
    // iframe-renderable by proximity); a legacy manifest pointing into
    // the per-session `artifacts/` directory names files like any other,
    // so it stays servable unchanged.
    for path in paths {
        if let Err(e) = app.asset_protocol_scope().allow_file(path) {
            log::warn!(
                target: "toptopduck::commands",
                "failed to grant asset scope for {}: {e}",
                path.display()
            );
        }
    }
}

/// Whether an artifact manifest entry's file still exists (ADR-0124
/// Decision 2: existence is a runtime fact checked at render time -- a
/// deleted / moved file degrades the card to not-openable; the manifest is
/// never rewritten). Plain `bool`: a missing file is an answer, not an
/// error.
#[tauri::command]
pub fn artifact_exists(path: String) -> bool {
    Path::new(&path).is_file()
}

/// Read one markdown artifact's text for inline rendering (ADR-0124
/// Decision 4: md renders through IPC + the prose renderer, never the
/// asset protocol). Paths are manifest entries -- backend-computed at
/// settle, including user-directory in-place hits (ADR-0124 Decision 2,
/// which is why this must accept paths outside the sessions root). The
/// trust boundary is the extension pin (md only) + the payload cap at
/// [`ARTIFACT_TEXT_MAX_BYTES`]: a compromised webview could probe any
/// path, but it can already call `opener:allow-open-path` with `**`, so
/// this adds no new exposure class.
#[tauri::command]
pub fn read_artifact_text(path: String) -> Result<String, String> {
    let path = Path::new(&path);
    let is_md = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("md"));
    if !is_md {
        return Err("artifact text reads are limited to markdown files".to_string());
    }
    let meta = std::fs::metadata(path).map_err(|e| format!("cannot read artifact: {e}"))?;
    if !meta.is_file() {
        return Err("artifact is not a file".to_string());
    }
    if meta.len() > ARTIFACT_TEXT_MAX_BYTES {
        return Err(format!(
            "artifact exceeds the {ARTIFACT_TEXT_MAX_BYTES}-byte render cap"
        ));
    }
    std::fs::read_to_string(path).map_err(|e| format!("cannot read artifact: {e}"))
}

/// Write one export payload (the chart PNG / SVG, issue #1093) to a
/// user-chosen path. The native save dialog runs before this call, so
/// `path` is always an explicit user pick -- the write lane the WebView2
/// default download channel could not be (it completed silently into the
/// OS Downloads folder with no in-app feedback, reading as a dead button).
/// A plain `String` error rides `read_artifact_text`'s precedent: the
/// failure lane is the plugin log sink, not a user-facing category.
#[tauri::command]
pub fn write_export_file(path: String, bytes: Vec<u8>) -> Result<(), String> {
    std::fs::write(&path, &bytes).map_err(|e| format!("cannot write export {path}: {e}"))
}

/// Copy one artifact file to a user-chosen path (issue #1317): the save-as
/// lane behind the stage header's more menu. The native save dialog runs
/// before this call (the [`write_export_file`] posture), so a cancel never
/// reaches the backend. `src` is a manifest entry path (settle-time
/// backend-computed, ADR-0124) -- the same input class as
/// [`read_artifact_text`], but deliberately without that command's extension
/// pin or byte cap (every artifact kind copies, binaries included; a
/// compromised webview can already write anywhere via [`write_export_file`]
/// and reach any path via `opener:allow-open-path` with `**`). A plain
/// `String` error rides the plugin log sink.
#[tauri::command]
pub fn copy_artifact_file(src: String, dest: String) -> Result<(), String> {
    std::fs::copy(&src, &dest)
        .map(|_| ())
        .map_err(|e| format!("cannot copy artifact to {dest}: {e}"))
}

/// Read one page of a dataset's rows from the named session (ADR-0024 windowed
/// display). Runs off the async/UI thread (AC8) like `ask`: a large OFFSET is
/// an O(offset) scan, so holding the session lock on the IPC path would block
/// every other command on that session. Rejects an unknown session as a typed
/// `SessionError`; an unknown reference name / engine error crosses IPC as the
/// typed `SessionError::RowRead(RowReadError)` (issue #121).
#[tauri::command]
pub async fn read_rows(
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
    reference_name: String,
    offset: u64,
    limit: u64,
) -> Result<RowPage, SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    let handle = Arc::clone(&handle);
    tauri::async_runtime::spawn_blocking(move || {
        let s = handle.session_lock()?;
        s.read_rows(&reference_name, offset, limit)
            .map_err(SessionError::RowRead)
    })
    .await
    .map_err(|e| SessionError::Engine(e.to_string()))?
}

/// Export every row of a dataset from the named session as UTF-8 CSV (BOM +
/// header row + all rows, no `MAX_READ_ROWS` clamp) to the user-chosen `path`
/// (issue #769): the native save dialog already ran frontend-side, so a
/// cancel never reaches here. Runs off the async/UI thread and under the
/// session lock like `read_rows` -- a full-result scan is the same blocking
/// class as a large-OFFSET page. A result over the confirm threshold refuses
/// with `RowReadError::TooLarge` until re-sent with `confirmed: true`, and a
/// cancel observed mid-scan stops the scan with `RowReadError::Cancelled`
/// (issue #779 -- the token fires without the session lock, so the export's
/// lock hold does not shield it). Failures cross IPC as the typed
/// `SessionError::Export` (`ExportRowsError`): the data-source half mirrors
/// `read_rows`, the destination half carries the step / path / detail for the
/// export-domain locale message.
#[tauri::command]
pub async fn export_rows_csv(
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
    reference_name: String,
    path: String,
    confirmed: bool,
) -> Result<(), SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    let handle = Arc::clone(&handle);
    tauri::async_runtime::spawn_blocking(move || {
        let s = handle.session_lock()?;
        s.export_rows_csv(&reference_name, &path, confirmed)
            .map_err(SessionError::Export)
    })
    .await
    .map_err(|e| SessionError::Engine(e.to_string()))?
}

/// Read every row of a dataset from the named session as TSV text (header row
/// leading, no `MAX_READ_ROWS` clamp) -- the full-result clipboard payload
/// (issue #769). Same blocking / lock class and typed-error contract as
/// `read_rows`. The full-path guardrails of issue #779 apply: the confirm
/// threshold refuses with `RowReadError::TooLarge` until re-sent with
/// `confirmed: true`, and a cancel observed mid-scan stops with
/// `RowReadError::Cancelled`.
#[tauri::command]
pub async fn read_rows_tsv(
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
    reference_name: String,
    confirmed: bool,
) -> Result<String, SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    let handle = Arc::clone(&handle);
    tauri::async_runtime::spawn_blocking(move || {
        let s = handle.session_lock()?;
        s.read_rows_tsv(&reference_name, confirmed)
            .map_err(SessionError::RowRead)
    })
    .await
    .map_err(|e| SessionError::Engine(e.to_string()))?
}

// --- LLM provider key + endpoint config (issue #29/#53, ADR-0007/0019/0029/0038) ---
//
// Session-AGNOSTIC commands (ADR-0056 Decision 4): the API key, the provider
// endpoint, and the app-level config are NOT tied to any one session, so they
// take no `session_id`. The API key crosses IPC exactly once (frontend -> Rust,
// stored), and thereafter the frontend learns only a boolean. The non-secret
// endpoint config (base URL + model) crosses both ways. As of ADR-0038 the key
// lives in the OS keychain and the endpoint config lives in the app-config
// file -- both reached through the single managed [`LiveProviderConfig`] (the
// key never enters app-config; the endpoint never enters the keychain).

/// Store the API key the frontend collected (ADR-0029: a one-shot
/// frontend-to-Rust transfer; the key is never returned back across IPC).
#[tauri::command]
pub fn set_api_key(
    live: State<'_, LiveProviderConfig>,
    key: String,
) -> Result<(), StoreCommandError> {
    live.set_key(&key).map_err(store_key_error)
}

/// Remove the stored API key. Idempotent: a missing entry is success; a real
/// keychain error propagates so the frontend can tell the user the key did not
/// come out. After a successful clear, the active profile's `has_key` is false
/// and the next turn refuses honestly as not-wired.
#[tauri::command]
pub fn clear_api_key(live: State<'_, LiveProviderConfig>) -> Result<(), StoreCommandError> {
    live.clear_key().map_err(store_key_error)
}

/// Map an active-profile key write failure onto the IPC error contract: the
/// no-active-profile refusal is a config-state rejection
/// ([`StoreCommandError::NoActiveProfile`] -- the OS keychain was never
/// touched), distinct from a real OS keychain fault
/// ([`StoreCommandError::KeychainFailure`], ADR-0029).
fn store_key_error(e: ActiveKeyError) -> StoreCommandError {
    match e {
        ActiveKeyError::NoActiveProfile => StoreCommandError::NoActiveProfile,
        ActiveKeyError::Keychain(detail) => StoreCommandError::KeychainFailure(detail),
    }
}

/// Read the effective provider endpoint + the active profile's key status
/// (ADR-0019/0029/0038/0064/0098). The base URL + model come from the ACTIVE
/// profile in app-config -- `null` when there is no active profile (the legal
/// zero-profile state, ADR-0098: no endpoint to read, exposed honestly rather
/// than masked by canonical defaults). The key does not cross IPC -- only a
/// boolean + a keychain read-fault detail, from the active profile's keychain
/// slot `key-<active_profile_id>` (issue #275: a read fault rides
/// `keychain_fault` so the header indicator renders "keychain unavailable",
/// not "no key").
#[tauri::command]
pub fn get_provider_config(
    live: State<'_, LiveProviderConfig>,
) -> Result<ProviderConfigView, String> {
    let cfg = live.load();
    // view() single-sources the empty-state policy for both provider-config
    // IPCs: null endpoints when no profile is active (ADR-0098).
    Ok(cfg.provider.view(live.has_key()))
}

/// Save the non-secret provider config (ADR-0019/0038/0064/0098) into
/// app-config -- the multi-profile shape `{profiles, active_profile}`. An
/// empty profiles list + a null active pointer is a legal save (ADR-0098);
/// normalize clamps the active profile's empty endpoint fields to the
/// canonical defaults and nulls a dangling active id. The API key never
/// enters this path (ADR-0029/0038: key confined to the OS keychain;
/// app-config has no key field at all).
#[tauri::command]
pub fn set_provider_config(
    live: State<'_, LiveProviderConfig>,
    config: ProviderConfig,
) -> Result<ProviderConfigView, StoreCommandError> {
    let stored = live
        .set_provider_section(config)
        .map_err(|e| StoreCommandError::ConfigWriteFailure(e.to_string()))?;
    Ok(stored.provider.view(live.has_key()))
}

/// Per-profile key status overlay (issue #153, ADR-0064/0029). Returns one
/// entry per profile currently in app-config: the profile id plus whether its
/// keychain slot (`key-<id>`) holds a key (a boolean, never the key). The
/// Profiles UI seeds its `has_key` view from this; profile records themselves
/// come from app-config (single-sourced). A profile minted client-side but not
/// yet saved is absent here -- the UI defaults it to `has_key=false` until
/// `set_profile_key` returns `true`. Read-only: cannot fail with a user-facing
/// refusal, so it returns `Result<_, String>`.
#[tauri::command]
pub fn list_provider_profiles(
    live: State<'_, LiveProviderConfig>,
) -> Result<Vec<ProfileKeyStatus>, String> {
    Ok(live.list_profile_key_status())
}

/// Store the API key for the named profile (issue #153, ADR-0029 one-shot
/// frontend -> Rust transfer; ADR-0064 per-profile slot `key-<profile_id>`).
/// Returns the NEW `has_key` (true on success) so the frontend updates its
/// overlay without a re-fetch. `profileId` is the opaque profile id; it need not
/// match a saved profile yet (a freshly-minted id before Save is a valid target
/// -- the key lands in its slot and the profile's later Save references it).
#[tauri::command]
pub fn set_profile_key(
    live: State<'_, LiveProviderConfig>,
    profile_id: String,
    key: String,
) -> Result<bool, StoreCommandError> {
    let id = ProfileId(profile_id);
    live.set_profile_key(&id, &key)
        .map_err(StoreCommandError::KeychainFailure)
}

/// Remove the key for the named profile (issue #153). Idempotent: a missing
/// entry is success. Returns the NEW `has_key` (false on success). A real
/// keychain error propagates so the frontend can tell the user the key did not
/// come out (ADR-0029 trust root -- a failed delete must not read as "removed").
#[tauri::command]
pub fn clear_profile_key(
    live: State<'_, LiveProviderConfig>,
    profile_id: String,
) -> Result<bool, StoreCommandError> {
    let id = ProfileId(profile_id);
    live.clear_profile_key(&id)
        .map_err(StoreCommandError::KeychainFailure)
}

/// Upsert one MCP server into the independent registry (issue #301, ADR-0076,
/// ADR-0166). The frontend sends a [`McpServerConfig`] with an EMPTY id for a
/// new server (Rust mints a uuid v4) or the existing id for an edit; Rust
/// fills an empty `display_name` from the id, then replaces/appends. Returns
/// the finalized config (with the stable id) so the frontend can reference
/// the server in subsequent secret / remove calls.
#[tauri::command]
pub fn upsert_mcp_server(
    live: State<'_, LiveProviderConfig>,
    server: McpServerConfig,
) -> Result<McpServerConfig, StoreCommandError> {
    // The header-face guard runs inside `live.upsert_mcp_server` (issue
    // #901): the deepest write boundary, so every path that persists a
    // server refuses an invalid header face, and the user-correctable
    // message surfaces through ConfigWriteFailure.
    live.upsert_mcp_server(server)
        .map_err(StoreCommandError::from)
}

/// List every configured MCP server (ADR-0166). A missing registry file is
/// the empty list; a corrupt/unknown-version file surfaces as the typed
/// [`StoreCommandError::McpRegistryUnreadable`] so the settings page renders
/// the error + reset entry instead of mistaking the failure for an empty
/// registry.
#[tauri::command]
pub fn list_mcp_servers(
    live: State<'_, LiveProviderConfig>,
) -> Result<Vec<McpServerConfig>, StoreCommandError> {
    live.try_mcp_servers()
        .map_err(StoreCommandError::McpRegistryUnreadable)
}

/// Delete one MCP server by id (ADR-0166). Idempotent: an unknown id is
/// ignored. Returns the updated full list so the settings page syncs without
/// a re-fetch.
#[tauri::command]
pub fn delete_mcp_server(
    live: State<'_, LiveProviderConfig>,
    id: McpServerId,
) -> Result<Vec<McpServerConfig>, StoreCommandError> {
    live.remove_mcp_server(&id).map_err(StoreCommandError::from)
}

/// Reset the MCP registry to the empty document (ADR-0166). The explicit
/// healing entry for a corrupt/unknown-version registry: overwrites the file
/// atomically and returns the empty list.
#[tauri::command]
pub fn reset_mcp_registry(
    live: State<'_, LiveProviderConfig>,
) -> Result<Vec<McpServerConfig>, StoreCommandError> {
    live.reset_mcp_registry().map_err(StoreCommandError::from)
}

/// Upsert one CLI tool registration (issue #671, ADR-0108). Validates the
/// entry (kebab-case name, reserved-name collisions, template/param-table
/// consistency) then read-modify-writes the app-config registry. Returns the
/// updated FULL app-config so the frontend syncs its snapshot without a
/// re-fetch (ADR-0109 Decision 9).
#[tauri::command]
pub fn upsert_cli_tool(
    live: State<'_, LiveProviderConfig>,
    tool: crate::cli_tools::config::CliToolConfig,
) -> Result<AppConfig, StoreCommandError> {
    live.upsert_cli_tool(tool).map_err(StoreCommandError::from)
}

/// Remove one CLI tool registration by name (issue #671). Idempotent.
/// A BUILTIN entry is refused (ADR-0109 Decision 2, issue #676 -- disabling
/// is the single shutdown axis); the refusal surfaces through the
/// InvalidCliTool lane. Returns the updated FULL app-config (ADR-0109
/// Decision 9).
#[tauri::command]
pub fn remove_cli_tool(
    live: State<'_, LiveProviderConfig>,
    name: String,
) -> Result<AppConfig, StoreCommandError> {
    live.remove_cli_tool(&name).map_err(StoreCommandError::from)
}

/// Restore one builtin CLI registration to the shipped definition (issue
/// #676, ADR-0109 Decision 2): the four tracked fields are rewritten, the
/// entry returns to FOLLOWING (upgrades follow the baseline again), and the
/// machine-local `executable` + `enabled` state stay. Refusals (a user
/// entry, an unregistered or unknown name) surface through the
/// InvalidCliTool lane. Returns the updated FULL app-config (ADR-0109
/// Decision 9).
#[tauri::command]
pub fn restore_builtin_cli_tool(
    live: State<'_, LiveProviderConfig>,
    name: String,
) -> Result<AppConfig, StoreCommandError> {
    live.restore_builtin_cli_tool(&name)
        .map_err(StoreCommandError::from)
}

/// The manual rescan (issue #675): detect the shipped builtin definitions'
/// executables on PATH (existence only, never a spawn) and auto-register
/// the hits in one read-modify-write. Also the conflict catch-up point:
/// after the user renames or removes an entry that owned a builtin name,
/// this registers the deferred builtin. Returns the updated full config
/// plus the detection snapshot (the frontend syncs both from the return).
#[tauri::command]
pub fn rescan_builtin_cli_tools(
    live: State<'_, LiveProviderConfig>,
    skills_root: State<'_, SkillsRoot>,
) -> Result<crate::cli_tools::builtin::BuiltinScanResult, StoreCommandError> {
    live.scan_and_register(None, &skills_root.0)
        .map_err(StoreCommandError::from)
}

/// Store one MCP server secret in the OS keychain under `mcp-<id>-<env_key>`
/// (issue #301, ADR-0029 one-shot frontend -> Rust transfer). The value never
/// crosses IPC back out.
#[tauri::command]
pub fn set_mcp_server_secret(
    live: State<'_, LiveProviderConfig>,
    id: McpServerId,
    env_key: String,
    value: String,
) -> Result<(), StoreCommandError> {
    live.set_mcp_secret(&id, &env_key, &value)
        .map_err(StoreCommandError::KeychainFailure)
}

/// Remove one MCP server secret (idempotent). A real keychain error surfaces
/// (ADR-0029 trust root) so the frontend can tell the user the secret did not
/// come out.
#[tauri::command]
pub fn clear_mcp_server_secret(
    live: State<'_, LiveProviderConfig>,
    id: McpServerId,
    env_key: String,
) -> Result<(), StoreCommandError> {
    live.clear_mcp_secret(&id, &env_key)
        .map_err(StoreCommandError::KeychainFailure)
}

/// Store one MCP server request-header secret in the OS keychain under
/// `mcp-<id>-header-<name>` (issue #901, ADR-0029 one-shot transfer; the
/// header- infix keeps the account distinct from the same-named env key's).
/// The value never crosses IPC back out.
#[tauri::command]
pub fn set_mcp_server_header_secret(
    live: State<'_, LiveProviderConfig>,
    id: McpServerId,
    header_name: String,
    value: String,
) -> Result<(), StoreCommandError> {
    live.set_mcp_header_secret(&id, &header_name, &value)
        .map_err(StoreCommandError::KeychainFailure)
}

/// Remove one MCP server request-header secret (idempotent; issue #901). A
/// real keychain error surfaces (ADR-0029 trust root).
#[tauri::command]
pub fn clear_mcp_server_header_secret(
    live: State<'_, LiveProviderConfig>,
    id: McpServerId,
    header_name: String,
) -> Result<(), StoreCommandError> {
    live.clear_mcp_header_secret(&id, &header_name)
        .map_err(StoreCommandError::KeychainFailure)
}

/// The result of a manual connection probe (issue #387). The settings page's
/// per-row Test button triggers this: spawn the server, initialize, list tools,
/// teardown, and return the outcome so the status dot + expandable tool list
/// update without a full turn. Mirrors the shape the per-turn aggregator
/// produces but is a standalone global IPC (not session-scoped).
#[derive(Debug, Clone, serde::Serialize)]
pub struct McpProbeResult {
    /// Whether the spawn + initialize + tools/list cycle succeeded.
    pub connected: bool,
    /// The tools the server advertised (name + description only; empty when not
    /// connected).
    pub tools: Vec<crate::mcp::aggregator::McpToolInfo>,
    /// The error message when `connected: false` (`None` on success).
    pub error: Option<String>,
    /// Typed OAuth authorization state (issue #1868): present only when the
    /// server takes part in OAuth (omitted from the wire when absent, so
    /// static/stdio probe payloads keep their existing shape).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_status: Option<crate::mcp::oauth::McpAuthStatus>,
}

/// Default probe deadline when [`McpServerConfig::timeout_ms`] is `None`
/// (issue #392). Generous enough for a well-behaved stdio server's spawn +
/// initialize + tools/list cycle on a cold start.
const PROBE_DEFAULT_TIMEOUT_MS: u32 = 30_000;

/// Map a timeout-bounded probe outcome to an [`McpProbeResult`]. Every
/// transport produces the same shape: `Result<Vec<Value>, ClientError>`
/// (tools on success, error on failure) wrapped in `tokio::time::timeout`.
/// This helper consolidates the three-arm match (success / error / timeout);
/// the OAuth-aware callers layer the stored-status enrichment on top.
fn probe_result_from_outcome(
    outcome: Result<
        Result<Vec<serde_json::Value>, crate::mcp::client::ClientError>,
        tokio::time::error::Elapsed,
    >,
    server_id: &str,
    deadline_ms: u32,
) -> McpProbeResult {
    match outcome {
        Ok(Ok(tools)) => McpProbeResult {
            connected: true,
            tools: crate::mcp::aggregator::extract_tool_info(&tools),
            error: None,
            auth_status: None,
        },
        Ok(Err(e)) => {
            let auth_status = match &e {
                crate::mcp::client::ClientError::AuthorizationRequired { status } => {
                    Some(status.clone())
                }
                _ => None,
            };
            log::warn!(target: "toptopduck::mcp", "probe for server {server_id} failed: {e}");
            McpProbeResult {
                connected: false,
                tools: Vec::new(),
                error: Some(e.to_string()),
                auth_status,
            }
        }
        Err(_) => {
            log::warn!(
                target: "toptopduck::mcp",
                "probe for server {server_id} timed out after {deadline_ms} ms"
            );
            McpProbeResult {
                connected: false,
                tools: Vec::new(),
                error: Some(format!("probe timed out after {deadline_ms} ms")),
                auth_status: None,
            }
        }
    }
}

fn probe_stored_status(
    store: std::sync::Arc<dyn crate::mcp::oauth::SecretStore>,
    server: &McpServerConfig,
) -> Option<crate::mcp::oauth::McpAuthStatus> {
    let url = match crate::mcp::oauth::McpAuthMode::of(server) {
        crate::mcp::oauth::McpAuthMode::Oauth(url) => url,
        _ => return None,
    };
    let binding = crate::mcp::oauth::OAuthBinding::new(store, server.id.clone(), url.to_string());
    match binding.status() {
        Ok(status) => status,
        Err(e) => {
            log::warn!(
                target: "toptopduck::mcp",
                "probe status read for server {} failed: {e}",
                server.id
            );
            None
        }
    }
}

/// The shared probe implementation (probe IPC + post-sign-in reconnect).
async fn probe_server(live: &LiveProviderConfig, server: McpServerConfig) -> McpProbeResult {
    let secrets = crate::mcp::aggregator::collect_secrets(live.keychain(), &server);
    let header_secrets = crate::mcp::aggregator::collect_header_secrets(live.keychain(), &server);
    let deadline_ms = server.timeout_ms.unwrap_or(PROBE_DEFAULT_TIMEOUT_MS);
    let deadline = Duration::from_millis(deadline_ms as u64);
    let server_id = server.id.as_str().to_string();
    let server_label = server.display_name.clone();
    let oauth_store = live.oauth_store();

    // Every transport rides the bridge runtime (the rmcp worker task and any
    // stdio child register there), so the connect + tools/list cycle is
    // spawned as a task and the deadline races the join. On expiry the kill
    // slot cancels the lifecycle (terminating a stdio child's whole process
    // tree); the task is then awaited briefly so teardown settles before we
    // return.
    let kill_slot: crate::mcp::client::KillSlot =
        std::sync::Arc::new(crate::mcp::client::ConnectKill::default());
    let slot_for_task = std::sync::Arc::clone(&kill_slot);
    let server_for_task = server.clone();
    let mut task = crate::mcp::client::spawn_transport_task(async move {
        // The store is passed unconditionally: the transport decides from the
        // config face (stdio ignores it; a static-Authorization HTTP server
        // never builds an OAuth context), the same rule the aggregator's
        // production path applies.
        let request = crate::mcp::client::ConnectRequest {
            secrets,
            header_secrets,
            kill_slot: Some(slot_for_task),
            oauth_store: Some(oauth_store),
            ..Default::default()
        };
        let mut client = crate::mcp::client::connect_transport(&server_for_task, &request).await?;
        client.list_tools(&server_label).await
    });
    let outcome = tokio::time::timeout(deadline, &mut task)
        .await
        .map(|joined| {
            joined
                .map_err(|e| crate::mcp::client::ClientError::Transport(e.to_string()))
                .and_then(|result| result)
        });
    if outcome.is_err() {
        kill_slot.expire();
        let _ = tokio::time::timeout(crate::mcp::client::PROBE_REAP_TIMEOUT, &mut task).await;
    }
    let mut result = probe_result_from_outcome(outcome, &server_id, deadline_ms);
    if result.auth_status.is_none() {
        result.auth_status = if result.connected {
            match crate::mcp::oauth::McpAuthMode::of(&server) {
                crate::mcp::oauth::McpAuthMode::Oauth(url) => crate::mcp::oauth::OAuthBinding::new(
                    live.oauth_store(),
                    server.id.clone(),
                    url.to_string(),
                )
                .success_status()
                .ok()
                .flatten(),
                _ => None,
            }
        } else {
            probe_stored_status(live.oauth_store(), &server)
        };
    }
    result
}

/// Probe one MCP server's connectivity (issue #387). Global (not
/// session-scoped): the settings page calls this to test a configured server
/// without starting a turn. Connects via the rmcp transport dispatcher
/// (stdio / Streamable HTTP), negotiates the lifecycle + lists tools, then
/// tears down. Receives the full [`McpServerConfig`], resolves the server's
/// secret env values from the keychain
/// ([`McpServerConfig::keychain_env_keys`], ADR-0029 -- values never cross
/// IPC), connects, lists tools, then tears down. Returns the outcome so the
/// UI can render a status dot + expandable tool list.
///
/// Async + deadline-bounded (issue #392): the entire spawn + initialize +
/// tools/list cycle is wrapped in `tokio::time::timeout` with a deadline
/// from `server.timeout_ms` (or the 30 s default). The connect task rides
/// the bridge runtime and the kill slot cancels its rmcp lifecycle on
/// expiry, which terminates a stdio child's whole process tree.
///
/// Since #1868, Streamable HTTP servers without a static `Authorization`
/// header connect through the OAuth-aware transport and the result carries a
/// typed `auth_status` (a 401 Bearer challenge surfaces as
/// `AuthorizationRequired` with the classified reason).
#[tauri::command]
pub async fn probe_mcp_server(
    live: State<'_, LiveProviderConfig>,
    server: McpServerConfig,
) -> Result<McpProbeResult, StoreCommandError> {
    Ok(probe_server(&live, server).await)
}

/// Run the explicit OAuth sign-in flow for one server, then reconnect-probe
/// it (ADR-0166 Decision 4, issue #1868). Refuses stdio servers and servers
/// carrying a static `Authorization` header (mutual exclusion); the loopback
/// listener exists only for this attempt and is closed on success, failure,
/// timeout (10 minutes) or cancellation.
#[tauri::command]
pub async fn mcp_oauth_sign_in(
    live: State<'_, LiveProviderConfig>,
    id: McpServerId,
) -> Result<McpProbeResult, StoreCommandError> {
    let servers = live
        .try_mcp_servers()
        .map_err(StoreCommandError::McpRegistryUnreadable)?;
    let server = servers
        .into_iter()
        .find(|server| server.id == id)
        .ok_or_else(|| StoreCommandError::McpOAuthFailed("unknown MCP server".to_string()))?;
    let url = match crate::mcp::oauth::McpAuthMode::of(&server) {
        crate::mcp::oauth::McpAuthMode::Oauth(url) => url.to_string(),
        crate::mcp::oauth::McpAuthMode::Static => {
            return Err(StoreCommandError::McpOAuthFailed(
                "a static Authorization header and OAuth are mutually exclusive".to_string(),
            ));
        }
        crate::mcp::oauth::McpAuthMode::NotApplicable => {
            return Err(StoreCommandError::McpOAuthFailed(
                "OAuth sign-in is only supported for Streamable HTTP servers".to_string(),
            ));
        }
    };
    let headers: std::collections::BTreeMap<String, String> = match &server.transport {
        crate::mcp::config::McpTransport::Http { headers, .. } => {
            let mut merged = headers.clone();
            merged.extend(crate::mcp::aggregator::collect_header_secrets(
                live.keychain(),
                &server,
            ));
            merged
        }
        _ => Default::default(),
    };
    let store = live.oauth_store();
    let id_for_flow = id.clone();
    let url_for_flow = url.clone();
    crate::mcp::client::spawn_transport_task(async move {
        crate::mcp::oauth::sign_in(
            store,
            &id_for_flow,
            &url_for_flow,
            &headers,
            crate::mcp::oauth::SignInOptions::default(),
        )
        .await
    })
    .await
    .map_err(|e| StoreCommandError::McpOAuthFailed(format!("authorization task failed: {e}")))?
    .map_err(|e| StoreCommandError::McpOAuthFailed(e.to_string()))?;
    // Re-check the registry after the browser flow (ADR-0166 Decision 4): a
    // concurrent edit may have added a static `Authorization` header, changed
    // the URL, or removed the server while the flow was waiting on the
    // browser. The new configuration then wins and the fresh grant is
    // dropped rather than stranded in the keychain behind an unreachable
    // Sign out.
    let servers = live
        .try_mcp_servers()
        .map_err(StoreCommandError::McpRegistryUnreadable)?;
    let still_candidate = servers.into_iter().any(|current| {
        current.id == id
            && match crate::mcp::oauth::McpAuthMode::of(&current) {
                crate::mcp::oauth::McpAuthMode::Oauth(current_url) => current_url == url,
                _ => false,
            }
    });
    if !still_candidate {
        // Account-level transfer: the whole record goes regardless of URL.
        crate::mcp::oauth::OAuthBinding::account(live.oauth_store(), id.clone())
            .clear()
            .map_err(StoreCommandError::KeychainFailure)?;
        return Err(StoreCommandError::McpOAuthFailed(
            "the server configuration changed during sign-in; the OAuth grant was not kept"
                .to_string(),
        ));
    }
    Ok(probe_server(&live, server).await)
}

/// Cancel an in-flight OAuth sign-in attempt (closes its loopback listener).
/// Idempotent no-op when nothing is active.
#[tauri::command]
pub fn cancel_mcp_oauth(id: McpServerId) -> Result<(), StoreCommandError> {
    crate::mcp::oauth::cancel_sign_in(&id);
    Ok(())
}

/// Sign out of one MCP server's OAuth grant: clears credentials only and
/// keeps the dynamic client registration + cached metadata (ADR-0166
/// Decision 5). Returns the resulting typed status for the settings row.
#[tauri::command]
pub fn mcp_oauth_sign_out(
    live: State<'_, LiveProviderConfig>,
    id: McpServerId,
) -> Result<crate::mcp::oauth::McpAuthStatus, StoreCommandError> {
    // Account-level transfer: sign-out ignores the URL binding, so no server
    // lookup is needed to clear the stored credentials.
    let binding = crate::mcp::oauth::OAuthBinding::account(live.oauth_store(), id);
    binding
        .sign_out()
        .map_err(StoreCommandError::KeychainFailure)?;
    Ok(crate::mcp::oauth::McpAuthStatus::Unauthorized)
}

/// Typed OAuth status for every configured server (issue #1868): stdio and
/// static-Authorization servers report `NotRequired`; OAuth-capable servers
/// report their stored record's status (or `NotRequired` before any state
/// exists).
#[tauri::command]
pub fn list_mcp_oauth_statuses(
    live: State<'_, LiveProviderConfig>,
) -> Result<std::collections::BTreeMap<String, crate::mcp::oauth::McpAuthStatus>, StoreCommandError>
{
    let servers = live
        .try_mcp_servers()
        .map_err(StoreCommandError::McpRegistryUnreadable)?;
    let store = live.oauth_store();
    let mut statuses = std::collections::BTreeMap::new();
    for server in servers {
        let status = match crate::mcp::oauth::McpAuthMode::of(&server) {
            crate::mcp::oauth::McpAuthMode::Oauth(url) => crate::mcp::oauth::OAuthBinding::new(
                store.clone(),
                server.id.clone(),
                url.to_string(),
            )
            .status()
            .map_err(StoreCommandError::KeychainFailure)?
            .unwrap_or(crate::mcp::oauth::McpAuthStatus::NotRequired),
            _ => crate::mcp::oauth::McpAuthStatus::NotRequired,
        };
        statuses.insert(server.id.as_str().to_string(), status);
    }
    Ok(statuses)
}

/// Discover MCP servers from an external tool's config (issue #390). Reads the
/// source's local config file (Claude Desktop / Codex), parses server
/// definitions, and returns them as [`DiscoveredServer`] entries for the
/// frontend to show in an import checklist. Returns an empty vec when the
/// config file is not found (this is NOT an error; the frontend hides a
/// source only when it has neither servers nor a discovery error). A parse
/// error (malformed file) returns an error string.
#[tauri::command]
pub fn discover_mcp_servers(
    source: crate::mcp::import::ImportSource,
) -> Result<crate::mcp::import::DiscoveryResult, String> {
    crate::mcp::import::discover(source)
}

/// Run a connection preflight against the named profile (ADR-0070, issue
/// #236). Reads the profile's stored key from the OS keychain by `profile_id`
/// (ADR-0029 -- the stored key never crosses IPC back to the frontend) and
/// probes the caller-supplied endpoint (`protocol` + `base_url` + `model` =
/// the frontend's current edit values, so a user who edits base_url and
/// re-tests does not have to save first; `model` is the pinned model or
/// None for an unpinned profile, ADR-0154) via `GET /models` with a
/// minimal-turn ping fallback (skipped when there is no model to ping with). A failed keychain read short-circuits to
/// `KeychainUnavailable` before any HTTP (issue #243 -- previously swallowed
/// into `None` and misclassified as `KeyRejected`). `key` is the optional
/// one-shot add-mode override (issue #735, ADR-0070 calibration): the add
/// form's buffered draft key, which has not reached the keychain yet -- when
/// it trims non-empty it wins over the keychain read (the keychain is never
/// consulted), otherwise the probe falls back to the keychain read verbatim.
/// The transfer is frontend -> Rust, one request, never persisted and never
/// echoed back. Returns the six-state [`ProfileTestOutcome`] so the
/// frontend renders the result and feeds the listed models to the model
/// dropdown (the list is NOT persisted -- ADR-0038). Runs off the async/UI
/// thread (the probe is two blocking HTTP calls up to the 30s ceiling); the
/// only `Err` is a spawn-blocking join failure -- every preflight verdict
/// (including KeyRejected / KeychainUnavailable / EndpointUnreachable /
/// InvalidEndpoint / Incompatible) is an `Ok(ProfileTestOutcome)`.
#[tauri::command]
pub async fn test_profile(
    live: State<'_, LiveProviderConfig>,
    profile_id: String,
    protocol: Protocol,
    base_url: String,
    model: Option<String>,
    key: Option<String>,
) -> Result<ProfileTestOutcome, String> {
    let live = live.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let id = ProfileId(profile_id);
        // Lazy closure: the keychain read runs only in the fallback arm, so
        // an add-mode probe with an explicit key never touches the keychain
        // at all.
        let key_read = crate::provider::preflight::resolve_probe_key(key.as_deref(), || {
            live.key_for_profile(&id)
        });
        // An unpinned profile probes with no model (ADR-0154): the list
        // path runs as usual; the turn check it cannot ping is skipped.
        crate::provider::preflight::run(
            key_read,
            protocol,
            &base_url,
            model.as_deref().unwrap_or(""),
        )
    })
    .await
    .map_err(|e| format!("test_profile task failed: {e}"))
}

// --- App-level config (issue #53, ADR-0038) --------------------------------
//
// The second at-rest artifact: preferences, defaults, and the no-key endpoint
// config. Lives in the OS app-data directory, orthogonal to the portable
// `recipe.json`. Honest-degrades to defaults on any read failure (missing/corrupt ->
// built-in defaults, never a crash). The frontend loads it on startup (theme +
// locale) and persists edits through `set_app_config`.

/// Read the full app-config (ADR-0038). Honest-degrades to built-in defaults on
/// any failure, so the frontend always receives a usable config. On the first
/// launch after the ADR-0038 move, seeds the endpoint section from the legacy
/// keychain blob if one exists (one-time migration inside [`LiveProviderConfig`]).
#[tauri::command]
pub fn get_app_config(live: State<'_, LiveProviderConfig>) -> Result<AppConfig, String> {
    Ok(live.load())
}

/// Persist the full app-config atomically (ADR-0038). Normalizes (empty endpoint
/// -> defaults, threads/window_turns clamped to >=1) so the stored file is always
/// valid, and returns the normalized value that landed on disk. The key never
/// enters app-config -- the [`AppConfig`] model has no key field, and the write
/// path cannot synthesize one.
#[tauri::command]
pub fn set_app_config(
    live: State<'_, LiveProviderConfig>,
    config: AppConfig,
) -> Result<AppConfig, StoreCommandError> {
    live.store(config)
        .map_err(|e| StoreCommandError::ConfigWriteFailure(e.to_string()))
}

/// List every persisted session's metadata for the cold-start left sidebar
/// (ADR-0060/0061/0089). Scans the managed sessions directory for per-session
/// `*/recipe.json` recipes (ADR-0089), replacing the former app-config
/// `recent_files` approach. A recipe that is no longer readable is skipped
/// (the listing never fabricates metadata). Runs the per-entry file reads off
/// the async/UI thread (AC8): a cold start over slow or network-mounted
/// storage must not freeze the main window while the sidebar list is being
/// derived.
#[tauri::command]
pub async fn list_sessions(
    sessions_root: State<'_, SessionsRoot>,
    include_archived: Option<bool>,
) -> Result<Vec<SessionMetadata>, String> {
    let dir = sessions_root.path();
    let list = tauri::async_runtime::spawn_blocking(move || {
        if include_archived.unwrap_or(false) {
            scan_sessions_dir_including_archived(&dir)
        } else {
            scan_sessions_dir(&dir)
        }
    })
    .await
    .map_err(|e| e.to_string())?;
    Ok(list)
}

/// Pin or unpin a persisted session (ADR-0127, issue #1174). Organization
/// state lives in the `sessions_root/index.json` sidecar, keyed by the
/// session-directory uuid -- never in the `recipe.json` (no recipe rewrite, no
/// mtime disturbance, no single-writer gate). Path guard mirrors
/// `delete_session` (canonicalize + under-root check); unknown uuids are
/// idempotent no-ops. Pinning an archived session is a no-op (mutual
/// exclusion, enforced backend-side in the same atomic write).
#[tauri::command]
pub async fn set_session_pinned(
    sessions_root: State<'_, SessionsRoot>,
    path: String,
    pinned: bool,
) -> Result<(), StoreCommandError> {
    let root = sessions_root.path();
    tauri::async_runtime::spawn_blocking(move || {
        let uuid = session_dir_uuid_under_root(&root, &path)?;
        crate::persistence::organization::set_pinned(&root, &uuid, pinned)
            .map_err(|e| StoreCommandError::IoFailure(e.to_string()))
    })
    .await
    .map_err(|e| StoreCommandError::IoFailure(e.to_string()))?
}

/// Archive or restore a persisted session (ADR-0127, issue #1174). Archiving
/// removes the session from `pinned` and adds it to `archived` in the SAME
/// atomic sidecar write, so an archived-but-pinned intermediate is never
/// observable. Same path guard and idempotence posture as
/// [`set_session_pinned`].
#[tauri::command]
pub async fn set_session_archived(
    sessions_root: State<'_, SessionsRoot>,
    path: String,
    archived: bool,
) -> Result<(), StoreCommandError> {
    let root = sessions_root.path();
    tauri::async_runtime::spawn_blocking(move || {
        let uuid = session_dir_uuid_under_root(&root, &path)?;
        crate::persistence::organization::set_archived(&root, &uuid, archived)
            .map_err(|e| StoreCommandError::IoFailure(e.to_string()))
    })
    .await
    .map_err(|e| StoreCommandError::IoFailure(e.to_string()))?
}

/// Resolve a `recipe.json` path to its sidecar key (the `{uuid}` directory name,
/// ADR-0089) after the under-root guard. Mirrors `delete_session`'s approach:
/// canonicalize the recipe path (parent-dir fallback), require the parent
/// directory to sit under the canonicalized sessions root. Every sidecar write
/// that can ADD a key (pin / archive) goes through this guard; the
/// open-is-unarchive path does not, but it only removes, so a key it fails to
/// address is inert -- same posture as the unknown-uuid no-op.
fn session_dir_uuid_under_root(
    root: &Path,
    recipe_path: &str,
) -> Result<String, StoreCommandError> {
    use crate::persistence::canonicalize_recipe;
    let trimmed = recipe_path.trim();
    if trimmed.is_empty() {
        return Err(StoreCommandError::IoFailure(
            "empty session path; cannot resolve the sidecar key".into(),
        ));
    }
    let canonical = canonicalize_recipe(Path::new(trimmed)).map_err(|e| {
        StoreCommandError::IoFailure(format!("cannot canonicalize session path {trimmed}: {e}"))
    })?;
    let canonical_root = std::fs::canonicalize(root).map_err(|e| {
        StoreCommandError::IoFailure(format!(
            "cannot canonicalize sessions root {}: {e}",
            root.display()
        ))
    })?;
    let session_dir = canonical.parent().ok_or_else(|| {
        StoreCommandError::IoFailure(
            "path has no parent directory; cannot resolve the sidecar key".into(),
        )
    })?;
    if !session_dir.starts_with(&canonical_root) {
        return Err(StoreCommandError::IoFailure(format!(
            "session dir {} is not under the managed sessions root {}",
            session_dir.display(),
            canonical_root.display()
        )));
    }
    // The parent of the {uuid} dir is the root itself for a loose root-level
    // recipe -- the file_name then names the root, which is never a scan row's
    // key (rows key on the root's CHILD directory names), so the write is an
    // inert miss the next sweep prunes. No special case needed.
    session_dir
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_owned)
        .ok_or_else(|| {
            StoreCommandError::IoFailure(format!(
                "session dir name is not valid UTF-8: {}",
                session_dir.display()
            ))
        })
}

/// ADR-0127 Decision 4: open-is-unarchive. After a successful bind, an
/// archived membership is contradictory ("active but invisible"), so the
/// sidecar drops it in one write -- file-picker / OS-association entry
/// points thereby auto-restore without the sidebar. Only recipes under the
/// managed sessions root are sidecar business: an out-of-root recipe is
/// skipped, so a parent-name collision cannot cross-unarchive a managed
/// session. Best-effort: the resume already succeeded, an
/// organization-write failure only logs. Extracted so the wiring is testable
/// without an AppHandle (the `rename_persisted_session_blocking` precedent).
fn unarchive_after_open(sessions_root: &Path, recipe_path: &Path) {
    let uuid = match session_dir_uuid_under_root(sessions_root, &recipe_path.to_string_lossy()) {
        Ok(uuid) => uuid,
        Err(_) => return,
    };
    if let Err(e) = crate::persistence::organization::set_archived(sessions_root, &uuid, false) {
        log::warn!(
            target: "toptopduck::session",
            "open_recipe: failed to unarchive {uuid}: {e}"
        );
    }
}

/// Delete a persisted session (ADR-0060/0089, issue #81). The frontend closes
/// the session FIRST when it is open (so no canonical-writer key is held and
/// the in-memory instance is gone), then calls this. Removes the entire
/// per-session directory (`{uuid}/` containing `recipe.json` + optional
/// `assets/`) so the next `list_sessions` (directory scan) no longer lists it.
/// Irreversible -- the frontend gates it behind a strong confirm.
///
/// A missing directory is NOT an error: the outcome the user wants (the session
/// is gone from the sidebar) already holds, and an idempotent delete tolerates a
/// stray double-call. Any OTHER removal failure (permission denied, path busy)
/// IS surfaced -- swallowing it would betray the strong-confirm contract.
///
/// The canonical-writer gate mirrors `rename_persisted_session`: a held key
/// means an open in-memory session owns this path. The frontend closes first;
/// this is the backend guard for a broken frontend contract. Runs the IO off
/// the async/UI thread (AC8).
#[tauri::command]
pub async fn delete_session(
    sessions_root: State<'_, SessionsRoot>,
    path: String,
) -> Result<(), StoreCommandError> {
    use crate::persistence::{canonicalize_recipe, release, try_acquire};
    let trimmed = path.trim().to_string();
    let root = sessions_root.path();
    tauri::async_runtime::spawn_blocking(move || -> Result<(), StoreCommandError> {
        if trimmed.is_empty() {
            return Ok(());
        }
        let path = PathBuf::from(&trimmed);
        // Canonicalize the recipe.json for the single-writer gate. canonicalize_recipe
        // succeeds even when the file itself is gone (it canonicalizes the
        // parent dir and rejoins the file name), so an Err means the parent is
        // gone too -- the session is definitely absent; idempotent success.
        // Log the error so a fabricated success (e.g. permission denied on the
        // parent) is diagnosable instead of silently lost.
        let canonical = match canonicalize_recipe(&path) {
            Ok(c) => c,
            Err(e) => {
                log::warn!(
                    target: "toptopduck::session",
                    "delete_session: canonicalize_recipe failed for {}: {e}",
                    path.display()
                );
                return Ok(());
            }
        };
        // ADR-0089: delete the per-session directory (recipe.json + assets/),
        // not just the recipe.json file. The recipe.json's parent is `{uuid}/`. Derive from
        // the canonical path (not the raw input) so the starts_with check below
        // matches the also-canonicalized root — on Windows, canonicalize adds
        // the `\\?\` verbatim prefix, and a non-prefixed path would never
        // starts_with a prefixed root.
        let Some(session_dir) = canonical.parent().map(PathBuf::from) else {
            return Err(StoreCommandError::IoFailure(
                "path has no parent directory; cannot locate session dir".into(),
            ));
        };
        // Guard against a path whose parent is not under the managed sessions
        // root (M2). Without this, a malformed or future caller passing
        // `sessions_root/recipe.json` would wipe the entire root. Propagate
        // canonicalize errors rather than falling back to the raw root — a
        // non-prefixed fallback would cause starts_with to fail against the
        // canonical session_dir on Windows.
        let canonical_root = std::fs::canonicalize(&root).map_err(|e| {
            StoreCommandError::IoFailure(format!(
                "cannot canonicalize sessions root {}: {e}",
                root.display()
            ))
        })?;
        if !session_dir.starts_with(&canonical_root) {
            return Err(StoreCommandError::IoFailure(format!(
                "session dir {} is not under the managed sessions root {}",
                session_dir.display(),
                canonical_root.display()
            )));
        }
        // Gate: a held canonical key means an open session owns this path.
        if !try_acquire(&canonical) {
            return Err(StoreCommandError::OpenConflict);
        }
        let outcome = match std::fs::remove_dir_all(&session_dir) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(StoreCommandError::IoFailure(e.to_string())),
        };
        release(&canonical);
        outcome
    })
    .await
    .map_err(|e| StoreCommandError::IoFailure(e.to_string()))?
}

/// Rename the OPEN session bound to `session_id` (ADR-0060, issue #81). Sets the
/// user-facing session_name and rewrites the bound `recipe.json` recipe header; the
/// bound path is untouched, so sidebar addressing stays stable. Rejects a blank
/// name. Delegates to [`Session::rename`].
#[tauri::command]
pub async fn rename_session(
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
    new_name: String,
) -> Result<String, SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    reject_if_resuming(&handle)?;
    with_session_lock_off_thread(&handle, move |s| {
        s.rename(&new_name).map_err(SessionError::RenameSession)
    })
    .await
}

/// Read the OPEN session's current display name (ADR-0089 Decision 4). The
/// first question's acceptance auto-names the session; the frontend uses
/// this on the terminal-state chain to refresh the sidebar entry + the
/// session header without re-reading the
/// `recipe.json` file from disk. Returns the name carried by the in-memory
/// persister (the same value the next atomic write will persist).
#[tauri::command]
pub async fn get_session_name(
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
) -> Result<String, SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    with_session_lock_off_thread(&handle, |s| {
        Ok(s.session_name().unwrap_or_default().to_string())
    })
    .await
}

/// The cold-rename file operation, extracted so the blank-name short-circuit
/// and gate ordering are unit-testable without a Tauri / async runtime (issue
/// #130). The command wrapper just moves this onto a blocking thread; every
/// behavioral branch -- BlankName before canonicalize, the OpenConflict gate,
/// and `release` on every post-acquire path -- lives here.
fn rename_persisted_session_blocking(path: &Path, new_name: &str) -> Result<(), StoreCommandError> {
    use crate::persistence::{
        canonicalize_recipe, read_recipe_document, release, try_acquire, write_recipe_header,
    };
    let trimmed = new_name.trim();
    if trimmed.is_empty() {
        return Err(StoreCommandError::BlankName(RenameSessionError::EmptyName));
    }
    let canonical =
        canonicalize_recipe(path).map_err(|e| StoreCommandError::IoFailure(e.to_string()))?;
    // Gate: try_acquire returns false when the canonical path is already
    // held -- an open session owns it. Refuse rather than race its writer.
    if !try_acquire(&canonical) {
        return Err(StoreCommandError::OpenConflict);
    }
    let outcome = (|| -> Result<(), StoreCommandError> {
        let doc =
            read_recipe_document(path).map_err(|e| StoreCommandError::IoFailure(e.to_string()))?;
        let mut recipe = doc.recipe;
        recipe.session_name = trimmed.to_string();
        // ADR-0163 D4/D5: header-only edit -- a v8 document rewrites only
        // recipe.json (no seq consumed, no transcript append); a pre-v8
        // document lazily upgrades (migrated transcript atomically first,
        // then recipe.json as v8).
        write_recipe_header(path, &recipe, doc.legacy_transcript.as_deref())
            .map_err(|e| StoreCommandError::IoFailure(e.to_string()))
    })();
    release(&canonical);
    outcome
}

/// Rename a CLOSED `recipe.json` recipe's session_name in place (ADR-0060, issue #81).
/// For a session that is not currently open: read the recipe, rewrite the
/// session_name header, atomic-save -- no DuckDB instance is built. The
/// canonical-writer key doubles as the "is this path open in a running session"
/// gate: a held key means an in-memory writer owns it, so a file-level rename
/// here would race that writer and is refused (the frontend renames open
/// sessions via `rename_session` by id). Runs the file IO off the async/UI
/// thread (AC8), like `list_sessions`.
#[tauri::command]
pub async fn rename_persisted_session(
    path: String,
    new_name: String,
) -> Result<(), StoreCommandError> {
    let path = PathBuf::from(path);
    tauri::async_runtime::spawn_blocking(move || {
        rename_persisted_session_blocking(&path, &new_name)
    })
    .await
    .map_err(|e| StoreCommandError::IoFailure(e.to_string()))?
}

// --- Cross-session persistence (issue #48, ADR-0034/0036) -------------------
//
// Save / open a `recipe.json` recipe document. Save binds the live session to a
// path (every subsequent terminal turn atomically rewrites it). Open resumes
// the session across the restart boundary WITHIN THE SAME session_id
// (ADR-0056: tab <-> sessionId binding is stable; open_recipe reuses the id and
// replaces the session's contents, it does NOT mint a new id -- that is
// create_session's job): each source is re-read + fingerprint-verified, the
// productive SQL chain is eagerly re-executed LLM-free, and the conversation
// thread is restored. Resume progress is emitted as a
// `resume-progress` Tauri event the frontend renders.

/// Set the managed sessions directory (issue #452, ADR-0089 Decision 2).
/// Validates the path exists + is writable, persists to app-config via RMW
/// under the app-config write-lock, and updates the in-memory
/// `SessionsRoot` live — no restart needed. New sessions land in the new
/// directory immediately; already-open sessions stay in place (their bound
/// `recipe_path` is unchanged). The sidebar re-scans the new directory on the
/// frontend's next `list_sessions` call. Returns the updated `AppConfig`.
///
/// `path = None` clears the override (falls back to the computed default).
/// The frontend always sends `Some(path)` (there is no reset button — the
/// user can navigate to the default path via the directory picker instead),
/// but the IPC contract accepts `None` for completeness.
#[tauri::command]
pub async fn set_sessions_dir(
    app_handle: tauri::AppHandle,
    live: State<'_, LiveProviderConfig>,
    sessions_root: State<'_, SessionsRoot>,
    path: Option<String>,
) -> Result<AppConfig, StoreCommandError> {
    let normalized = path.map(|p| p.trim().to_string()).filter(|p| !p.is_empty());

    let new_root = match &normalized {
        Some(p) => {
            let dir = PathBuf::from(p);
            validate_sessions_dir(&dir).map_err(StoreCommandError::IoFailure)?;
            dir
        }
        None => default_sessions_root(&app_handle),
    };

    let cfg = live
        .set_sessions_dir(normalized)
        .map_err(|e| StoreCommandError::ConfigWriteFailure(e.to_string()))?;
    sessions_root.set(new_root);
    Ok(cfg)
}

/// Read the current managed sessions directory (issue #452). Returns the
/// resolved path string the frontend displays + uses for `revealItemInDir`
/// and the directory-picker's `defaultPath`. Always non-null — the root is
/// always resolved (to a default or a user-chosen path) at setup.
#[tauri::command]
pub fn get_sessions_dir(sessions_root: State<'_, SessionsRoot>) -> Result<String, String> {
    Ok(sessions_root.path().to_string_lossy().into_owned())
}

/// Best-effort removal of the orphaned empty per-session directory left when
/// `open_recipe` rebinds a session from the `create_session`-generated path to
/// the resume target (ADR-0089 Decision 6 parity for the open path, matching
/// `close_and_cleanup_empty` for the close path).
///
/// Guards (all best-effort — a failure logs a warning and the caller's resume
/// continues):
/// - `was_empty`: skip if the stale session carried any content (data-loss
///   guard — a non-empty session's directory must survive a rebind).
/// - Path equality: skip if the stale binding resolves to the same path as the
///   resume target (prevents deleting the directory the resume target lives
///   in). Uses direct `==` then `canonicalize` fallback for Windows path-
///   format differences (separator case, `\\?\` prefix, `..` components). If
///   either `canonicalize` fails, equality is indeterminate — skip cleanup
///   rather than risk deleting an equivalent path's parent.
/// - `starts_with(sessions_root)`: skip if the stale directory is outside the
///   managed sessions root (defense-in-depth, matches `delete_session`'s M2
///   under-root guard — an external `recipe.json` rebind must never trigger
///   deletion of a user-chosen parent directory).
fn cleanup_orphaned_session_dir(
    stale_recipe_path: Option<&Path>,
    resume_target: &Path,
    was_empty: bool,
    sessions_root: &Path,
) {
    let Some(stale) = stale_recipe_path else {
        return;
    };
    if !was_empty {
        return;
    }
    // Path equality — prevents self-deletion of the resume target's parent.
    if stale == resume_target {
        return;
    }
    match (
        std::fs::canonicalize(stale),
        std::fs::canonicalize(resume_target),
    ) {
        (Ok(a), Ok(b)) if a == b => return,
        (Err(e), _) | (_, Err(e)) => {
            log::warn!(
                target: "toptopduck::session",
                "cleanup_orphaned_session_dir: cannot canonicalize for equality check, \
                 skipping: {e}",
            );
            return;
        }
        _ => {}
    }
    let Some(stale_dir) = stale.parent() else {
        log::warn!(
            target: "toptopduck::session",
            "cleanup_orphaned_session_dir: stale recipe_path has no parent, skipping: {}",
            stale.display(),
        );
        return;
    };
    // Canonicalize both sides for starts_with — on Windows, canonicalize adds
    // the `\\?\` verbatim prefix, and a non-prefixed path would never
    // starts_with a prefixed root (matching delete_session's approach).
    let stale_dir_canonical = match std::fs::canonicalize(stale_dir) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => {
            log::warn!(
                target: "toptopduck::session",
                "cleanup_orphaned_session_dir: cannot canonicalize stale_dir, skipping: {e}",
            );
            return;
        }
    };
    let root_canonical = match std::fs::canonicalize(sessions_root) {
        Ok(c) => c,
        Err(e) => {
            log::warn!(
                target: "toptopduck::session",
                "cleanup_orphaned_session_dir: cannot canonicalize sessions_root, skipping: {e}",
            );
            return;
        }
    };
    if !stale_dir_canonical.starts_with(&root_canonical) {
        log::warn!(
            target: "toptopduck::session",
            "cleanup_orphaned_session_dir: stale_dir {} is not under sessions_root {}, \
             skipping",
            stale_dir.display(),
            sessions_root.display(),
        );
        return;
    }
    if let Err(e) = std::fs::remove_dir_all(stale_dir) {
        if e.kind() != std::io::ErrorKind::NotFound {
            log::warn!(
                target: "toptopduck::session",
                "cleanup_orphaned_session_dir: failed to remove orphaned session dir {}: {e}",
                stale_dir.display(),
            );
        }
    }
}

/// Open a `recipe.json` and resume the named session across the restart boundary
/// (ADR-0034/0056). Runs off the async/UI thread (AC8): resume re-reads every
/// source and re-executes the productive SQL chain, which can take seconds.
/// Progress is emitted as a `resume-progress` event per source verification
/// and per replayed turn (ADR-0034 visible progress). On success the session's
/// CONTENTS are replaced with the resumed ones (ADR-0056: the SAME session_id
/// is reused -- tab <-> id binding is stable; open does NOT create a new
/// session). The resumed session inherits the handle's cancel token + closing
/// flag, so a `cancel` / `close_session` during or after resume still reaches
/// the right session.
// Same State-bundle shape as create_session (the registry joined, #1384).
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn open_recipe(
    app: tauri::AppHandle,
    store: State<'_, Arc<SessionStore>>,
    live: State<'_, LiveProviderConfig>,
    sessions_root: State<'_, SessionsRoot>,
    user_store: State<'_, UserAdapterStore>,
    registry: State<'_, Arc<crate::workspace::WorkspaceRegistry>>,
    session_id: String,
    path: String,
) -> Result<(), SessionError> {
    // Addressing failures (invalid id / unknown session / resuming) stay typed
    // as SessionError variants; the resume-domain failure rides SessionError::
    // Resume (issue #120) -- both stay serde-structured across IPC. The id
    // outlives the addressing ritual (the resume-progress emit + the resumed
    // identity stamp below address by it), so this handler keeps the
    // hand-written parse + lookup instead of [`resolve_session`].
    let id = SessionId::parse(&session_id)?;
    let handle = store.get(&id)?;
    reject_if_resuming(&handle)?;
    // Symmetric with `ask` (which applies the same guard before entering a
    // turn): refuse resume while a turn is in flight. A turn blocked in the
    // approval gate still holds session_lock, so without this guard
    // open_recipe's spawn_blocking would block on session_lock with resuming
    // latched, freezing every mutating command via reject_if_resuming until
    // the turn is respond/cancel unstuck. The frontend `busy` flag is the
    // primary defense; this is the Rust-side backstop for a second window /
    // IPC replay / automation that triggers resume during an approval-pending
    // turn.
    reject_if_in_flight(&handle)?;
    handle.set_resuming(true);
    let path = PathBuf::from(path);
    // Pull the handle's shared tokens out via accessors (the fields
    // are private). The resumed session reuses the SAME cancel token + closing
    // flag so a close/cancel during or after resume reaches it; the closing
    // flag is monotonic (ClosingFlag), so re-attaching it cannot weaken the
    // once-closing invariant.
    let cancel_token = handle.cancel_token();
    let closing_flag = handle.closing_flag();
    let handle_for_task = Arc::clone(&handle);
    // The resumed session reuses the SAME provider wiring as a fresh session
    // (ADR-0007/0064): a LiveProvider router that dispatches to the anthropic
    // or openai adapter based on the active profile's protocol, reading the
    // key from the OS keychain and the endpoint from app-config (ADR-0038),
    // via the shared LiveProviderConfig. Resume itself is LLM-free (it
    // re-executes stored SQL), but the next new turn after resume must reach a
    // live provider -- so the provider is wired at open time, not deferred.
    let provider = Box::new(crate::LiveProvider::new(live.inner().clone()));
    let app_for_cb = app.clone();
    let sid = id.clone();
    let sessions_root_path = sessions_root.path();
    // ADR-0137 (issue #1381): the mint source resolves OUTSIDE the blocking
    // task (plain data crossing, the sessions_root_path pattern) -- FIXED in
    // the product's Documents domain, never derived from the (possibly
    // user-overridden) sessions root.
    let workspaces_root_path = crate::persistence::default_workspaces_root(&app);
    // Owned Arc: the spawn_blocking closure below is 'static, so the State
    // borrow itself cannot cross (the registry is seated inside).
    let workspace_registry = Arc::clone(registry.inner());
    // ADR-0102 Decision 1/4 (issue #589): resume restores the session's LAST
    // runtime (segment continuation) instead of resetting to the default. The
    // default resolution is still computed here BEFORE the swap closure (the
    // State handle must not cross into the 'static blocking task; the
    // resolved spec is plain data) -- it is the fallback for a pre-#589
    // recipe whose header carries no `last_runtime` (the ADR-0098 Decision 2
    // semantics, unchanged for old files). The merged adapter table is
    // captured here for the same reason (issue #1341): plain data crossing
    // into the task, so the resume resolution sees user-defined rows too.
    let merged = merged_adapters(&user_store);
    let startup = resolve_default_runtime(&live.load().default_runtime, &merged, |spec| {
        detect_adapter(spec).is_some()
    });
    // One config read feeds both the session-level engine-defaults snapshot
    // (issue #741: same source as create_session, resolved BEFORE the
    // blocking task -- the State handle must not cross into the 'static
    // closure; the snapshot is plain data) and the auto-include fold below.
    let cfg = live.load();
    let engine_defaults = cfg.engine.clone();
    // #1446: the count-cap snapshot crosses into the 'static closure as plain
    // data, same as the engine defaults, and is applied below before the
    // session lands in the store -- the resumed session takes the CURRENT
    // config exactly like a new one from its first live turn (the recipe
    // carries no tunables). The replay inside open_recipe still runs on the
    // bare default seed; that window is inert (replay registers only active
    // results, so its GC finds no stale candidates) -- if replay ever sees
    // stale registrations, the cap must cross as an open_recipe argument
    // instead, beside the engine defaults.
    let result_count_cap = cfg.tunables.result_count_cap as usize;
    // #1445: the window snapshot crosses the same way -- plain data, applied
    // below beside the count cap. The replay inside open_recipe assembles no
    // provider payload (it re-registers results, asks nothing), so the bare
    // default seed during replay is inert for the window too.
    let window_turns = cfg.tunables.window_turns as usize;
    let inner = tauri::async_runtime::spawn_blocking(move || {
        let mut new_session = Session::open_recipe(
            &path,
            cancel_token,
            provider,
            engine_defaults,
            |ev: ResumeEvent| {
                // ADR-0056 (issue #76): address the resume-progress event by
                // sessionId so a multi-session frontend filters the global
                // broadcast to the one SessionPane that owns the resume. v1
                // emitted a bare ResumeEvent -- a single-session legacy.
                let _ = app_for_cb.emit(
                    "resume-progress",
                    &ResumeProgress {
                        session_id: sid.clone(),
                        event: ev,
                    },
                );
            },
            // Issue #49 honest-degrade callback: the engine surfaces Missing /
            // Unreadable / Drift decisions to the caller. The re-link UI is
            // deferred to a follow-up of #49 (not yet scheduled -- the engine +
            // test seam land in this slice, the frontend dialogs do not) --
            // until then any issue aborts resume (matching the prior
            // all-or-nothing behavior). The engine never silently picks, so
            // the typed ResumeError::Aborted surfaces to the user as "resume
            // stopped" rather than a guess.
            |_| crate::SourceResolution::Abort,
        )
        .map_err(SessionError::Resume)?;
        // Re-attach the handle's closing flag so a close_session after resume
        // still discards in-flight turns on this session (ADR-0055). The cancel
        // token was already shared via cancel_token above. The flag is the
        // monotonic ClosingFlag, so this re-attach preserves once-closing.
        new_session.set_closing_flag(closing_flag);
        // Stamp the resumed session's identity (#886): a resumed Session
        // reopens under the SAME id, so its no-progress kill log attributes
        // to the session the file belongs to.
        stamp_resumed_identity(&mut new_session, &sid);
        // ADR-0137 (issue #1381): seat the lazy-mint source on the resumed
        // session too, so a pre-#1381 recipe (no `workspace` header) behaves
        // like a fresh directory-less session -- its next disk-need moment
        // mints a default workspace. A recipe WITH a workspace restores the
        // binding inside open_recipe; this root only ever mints. Same FIXED
        // product-domain placement as create_session.
        new_session.set_workspaces_root(Some(workspaces_root_path));
        // #1531 (ADR-0147): seat the user-layer memory root on the resumed
        // session too -- same construction-point wiring as create_session.
        new_session.set_user_memory_root(Some(crate::persistence::default_user_memory_root(&app)));
        // #1446: apply the count-cap snapshot before the session lands in the
        // store -- identical semantics to create_session's construction-point
        // wiring.
        new_session.set_result_count_cap(result_count_cap);
        // #1445: same construction-point snapshot as above -- the resumed
        // session windows with the CURRENT config from its first turn.
        new_session.set_window_turns(window_turns);
        // ADR-0138 (issue #1384): seat the registry on the resumed session
        // too -- a later first disk-need mint records, and the close-time
        // reclaim removes. The restored binding itself never re-records
        // (resume restores through the facts literal, not set_workspace).
        new_session.set_workspace_registry(Some(workspace_registry));
        // ADR-0063: re-arm the close-and-wait-release drop signal for the
        // resumed session. Install a fresh (sender, receiver) pair: the sender
        // goes into the NEW session (its Drop will fire it after the canonical
        // key release), the receiver replaces the handle's stale slot. The OLD
        // session's sender (still in the pre-swap Session) fires into a closed
        // receiver once `*s = new_session` lands -- a harmless no-op. Ordering
        // matters: install the new receiver on the handle BEFORE the swap so
        // a concurrent close-wait never observes a None slot. close-wait does
        // NOT call reject_if_resuming (close is terminal, not a mutating
        // command -- the pure close variant does not either); the frontend's
        // `busy` flag is the primary defense, and this ordering is the
        // Rust-side backstop for races the frontend cannot see (a second
        // window, an IPC replay).
        let (drop_tx, drop_rx) = std::sync::mpsc::channel();
        new_session.set_drop_signal(drop_tx);
        handle_for_task.set_drop_signal_rx(drop_rx);
        // ADR-0095 Decision 6: capture the resumed Session's recipe-header
        // runtime facts BEFORE the swap consumes new_session (the Session's
        // accessor borrows it). Restored onto the handle after the reset
        // batch below so the model / thought-level selections + the discovery
        // cache survive the resume (unlike the reset-to-default postures).
        let runtime_facts = new_session.runtime_facts().clone();
        let mut s = handle_for_task.session_lock()?;
        // Capture the pre-resume binding before the rebind. create_session
        // bound a fresh empty recipe.json in a new per-session directory;
        // open_recipe rebinds the session to `path` (the resume target),
        // orphaning that directory. Without cleanup, list_sessions surfaces a
        // phantom empty sidebar entry that multiplies on each click.
        let stale_recipe_path = s.recipe_path().map(|p| p.to_path_buf());
        let stale_was_empty = s.is_timeline_empty();
        *s = new_session;
        // Release the session lock before filesystem cleanup.
        drop(s);
        // The resumed postures in one batch: the security-plane resets
        // (approval + MCP enablement) fire first, then the execution-plane
        // restore -- the runtime continuation + the ADR-0095 posture trio,
        // restored after the resets so the restored values win. Extracted
        // into `apply_resumed_postures` so the wiring is testable without
        // an AppHandle.
        apply_resumed_postures(&handle_for_task, runtime_facts, startup, &merged, |spec| {
            detect_adapter(spec).is_some()
        });
        // Remove the orphaned empty per-session directory create_session made
        // when open_recipe rebinds to a different resume target path. The old
        // Session::Drop (fired by the `*s = new_session` assignment above)
        // already released the canonical single-writer key, so remove_dir_all
        // cannot race a writer. Best-effort: a failure logs a warning (the
        // orphan is a cosmetic sidebar issue, not a correctness problem).
        cleanup_orphaned_session_dir(
            stale_recipe_path.as_deref(),
            &path,
            stale_was_empty,
            &sessions_root_path,
        );
        // ADR-0127 Decision 4: open-is-unarchive. The resume succeeded, so
        // any archived membership is now contradictory ("active but
        // invisible"); remove it from the sidecar in one write.
        unarchive_after_open(&sessions_root_path, &path);
        Ok::<(), SessionError>(())
    })
    .await;
    // Clear the per-session resume flag on EVERY exit (success, resume error,
    // join panic) before propagating -- a stuck flag would reject every later
    // mutating command on this session (ADR-0053).
    handle.set_resuming(false);
    inner.map_err(|e| SessionError::Engine(e.to_string()))??;
    Ok(())
}

/// Read + clear the named session's most recent per-turn persistence failure,
/// if any (ADR-0034/0035 honest signal). The frontend polls this after each
/// turn / source event / resume: a non-blocking unsaved-to-disk banner surfaces
/// the disk-vs-memory drift so the user knows a save dropped (instead of
/// relying on the next successful write to silently self-heal, which would mask
/// the window where closing the app loses the unsaved turns). Returns the typed
/// [`SaveError`] (issue #120) so the frontend narrows on `kind` and renders a
/// locale message; `None` after a clean save or after a prior read cleared the
/// failure. The outer [`SessionError`] is the addressing failure (invalid id /
/// unknown session / lock poison) -- distinct from the persist error itself.
#[tauri::command]
pub async fn take_persist_error(
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
) -> Result<Option<SaveError>, SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    with_session_lock_off_thread(&handle, |s| Ok(s.take_persist_error())).await
}

/// Read + clear the named session's resume-hit source status notices
/// (ADR-0136 D3): a watermark-hit resume opens even when a source file was
/// moved/deleted/changed since settle -- the working set is the ingest-time
/// snapshot -- and these notices are the honest "the file no longer backs
/// the loaded data" signal for that path. The frontend drains them once
/// after an open; every subsequent call returns an empty vec. Empty for
/// every replay-path resume (the replay path's blocking semantics are
/// unchanged, ADR-0035).
#[tauri::command]
pub async fn take_source_notices(
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
) -> Result<Vec<crate::SourceNotice>, SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    with_session_lock_off_thread(&handle, |s| Ok(s.take_source_notices())).await
}

/// Read + clear the named session's pending external-change conflict, if any
/// (ADR-0035 Decision 3 / issue #50): a non-`None` value means the auto-write
/// was suspended because the `recipe.json` file's on-disk hash diverged from
/// the session's baseline (another window, a text editor, or a sync tool
/// edited the file). RESERVED for decision actions -- the frontend's poll
/// channel is the non-consuming `peek_pending_conflict` below (issue #1715);
/// polling THIS consuming read would drop the signal between polls. The
/// frontend surfaces a three-option conflict UI (reload / keep mine / save as
/// new); the engine NEVER silently clobbers the externally-edited file.
/// Returns `None` when no conflict is pending or after a prior read
/// cleared it.
#[tauri::command]
pub async fn take_pending_conflict(
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
) -> Result<Option<crate::PendingConflict>, SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    with_session_lock_off_thread(&handle, |s| Ok(s.take_pending_conflict())).await
}

/// NON-consuming snapshot of the named session's pending external-change
/// conflict (issue #1715): the frontend's poll channel. Unlike
/// [`take_pending_conflict`] (read + clear, reserved for decision actions)
/// this keeps the poll idempotent: while the slot is occupied the suspended
/// write never even runs the external-change check, so a taken-and-lost
/// value leaves the UI reading auto-saved until the NEXT settle's auto-write
/// re-arms the conflict (the clobber itself stays unreachable -- the
/// re-armed write withholds again). Returns `None` while no conflict is
/// pending.
#[tauri::command]
pub async fn peek_pending_conflict(
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
) -> Result<Option<crate::PendingConflict>, SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    with_session_lock_off_thread(&handle, |s| Ok(s.peek_pending_conflict())).await
}

/// Resolve a pending external-change conflict with "Keep Mine"
/// (ADR-0035 Decision 3 / issue #1715): force-write the in-memory recipe
/// over the externally-edited file, refresh the baseline hash, and clear the
/// conflict so auto-writes resume. The write outcome rides the payload, not
/// a reject, mirroring [`take_persist_error`]: `None` = resolved (including
/// the nothing-pending no-op -- a stale second decision must not force-write
/// past the ADR-0035 hash gate), `Some(SaveError)` = the resolution write
/// itself failed (the conflict stays pending).
#[tauri::command]
pub async fn conflict_keep_mine(
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
) -> Result<Option<SaveError>, SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    reject_if_resuming(&handle)?;
    with_session_lock_off_thread(&handle, |s| {
        Ok(match s.conflict_keep_mine_if_pending() {
            None => None,
            Some(result) => result.err(),
        })
    })
    .await
}

/// Resolve a pending external-change conflict with "Save As New"
/// (ADR-0035 Decision 3 / issue #1715): write the in-memory recipe to
/// `new_path`, re-bind the session to it, and release the old single-writer
/// key. The frontend runs the native save dialog first, so a cancel never
/// reaches this call. Payload semantics mirror [`conflict_keep_mine`]:
/// `None` = resolved (re-bound), `Some(SaveError)` = failed -- a failed
/// write releases the just-acquired new-path key (the `AlreadyOpen`
/// rejections happen before any key is held), and the conflict stays
/// pending on the old binding.
#[tauri::command]
pub async fn conflict_save_as_new(
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
    new_path: String,
) -> Result<Option<SaveError>, SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    reject_if_resuming(&handle)?;
    let new_path = std::path::PathBuf::from(new_path);
    with_session_lock_off_thread(&handle, move |s| Ok(s.conflict_save_as_new(new_path).err())).await
}

// --- Tiered tool approval (ADR-0080, issue #294) -------------------------
//
// The IPC contract for the in-flow approval card (ADR-0083): one command for
// the user's answer, two for the authorization-mode selector, two for
// inspecting / revoking session trust, and the `approval-request` /
// `approval-resolved` events emitted by [`TauriApprovalSink`]. The frontend
// rendering (pending/resolved trace entries, three-button card, unanswered
// badge) lands in #297 / #298; the auth-mode selector UI lands in #302. This
// slice owns the wire contract + the gateway mechanism only.

/// Tauri-backed [`ApprovalSink`] (ADR-0083). Built at the command boundary
/// (where the `AppHandle` lives, ADR-0029) with the session id baked in; the
/// agent loop (#295) and the external-tool bridge (#299) construct one per
/// turn and pass it to [`crate::approval::ApprovalState::gate`].
///
/// `session_id` is closed over (not derived per event) so the gate -- which
/// does not know its own session id -- emits events addressed correctly for a
/// multi-session frontend to filter (ADR-0056, mirroring the `turn-progress`
/// callback's `sid.clone()`).
pub struct TauriApprovalSink {
    app: tauri::AppHandle,
    session_id: SessionId,
}

impl TauriApprovalSink {
    pub fn new(app: tauri::AppHandle, session_id: SessionId) -> Self {
        Self { app, session_id }
    }
}

impl ApprovalSink for TauriApprovalSink {
    fn emit_request(&self, body: &ApprovalRequestBody) {
        // Best-effort UI delivery like `turn-progress`: a frontend that is
        // not yet listening (the card UI is #297) drops the event. Unlike
        // turn-progress, approval-request is a BLOCKING synchronous signal --
        // the turn stays suspended on the gate condvar until respond / cancel
        // wakes it -- so log the drop so a listener-less build is diagnosable
        // rather than hanging silently.
        if let Err(e) = self.app.emit(
            "approval-request",
            &crate::approval::ApprovalRequestPayload {
                session_id: self.session_id.clone(),
                request_id: body.request_id.clone(),
                server: body.server.clone(),
                tool: body.tool.clone(),
                operation_kind: body.operation_kind,
                summary: body.summary.clone(),
                param_values: body.param_values.clone(),
                origin_agent: body.origin_agent.clone(),
            },
        ) {
            log::warn!(
                target: "approval",
                "approval-request emit failed (session {}); turn stays suspended until respond/cancel: {}",
                self.session_id,
                e,
            );
        }
    }

    fn emit_resolved(&self, body: &ApprovalRequestBody, response: ApprovalResponse) {
        // A dropped resolved event leaves a stale pending card in the
        // frontend; the gateway's own state is already advanced, so this is
        // purely a UI reconciliation loss -- log for diagnosability.
        if let Err(e) = self.app.emit(
            "approval-resolved",
            &crate::approval::ApprovalResolvedPayload {
                session_id: self.session_id.clone(),
                request_id: body.request_id.clone(),
                response,
            },
        ) {
            log::warn!(
                target: "approval",
                "approval-resolved emit failed (session {}, request {}); frontend may show a stale pending card: {}",
                self.session_id,
                body.request_id,
                e,
            );
        }
    }

    fn emit_abandoned(&self, body: &ApprovalRequestBody) {
        // Same reconciliation stakes as a dropped resolved event: a dropped
        // abandonment leaves a stale pending card (issue #1267) -- the
        // gateway's state is already advanced, so log for diagnosability.
        if let Err(e) = self.app.emit(
            "approval-abandoned",
            &crate::approval::ApprovalAbandonedPayload {
                session_id: self.session_id.clone(),
                request_id: body.request_id.clone(),
            },
        ) {
            log::warn!(
                target: "approval",
                "approval-abandoned emit failed (session {}, request {}); frontend may show a stale pending card: {}",
                self.session_id,
                body.request_id,
                e,
            );
        }
    }
}

/// Answer the session's in-flight approval request (ADR-0083 three-button
/// card). The request id is the one carried by the `approval-request` event
/// the frontend received; the response is `allow_once` / `always_allow` /
/// `deny`. `always_allow` escalates the `server::tool` to session-level trust
/// (resume resets it). A respond that lands after the turn was cancelled, or a
/// duplicate answer, rejects with a [`SessionError::Engine`] carrying the
/// `Debug` representation of the underlying `RespondError` (the frontend
/// reconciles via the `approval-resolved` event rather than branching on this
/// string).
#[tauri::command]
pub fn respond_tool_approval(
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
    request_id: String,
    response: ApprovalResponse,
) -> Result<(), SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    reject_if_resuming(&handle)?;
    let request_uuid = uuid::Uuid::parse_str(&request_id)
        .map_err(|_| SessionError::Engine("approval request id malformed".into()))?;
    let approval = handle.approval_state();
    approval
        .respond(request_uuid, response)
        .map_err(|e| SessionError::Engine(format!("{e:?}")))?;
    Ok(())
}

/// Fetch the full (pre-truncation) delivered param values for the session's
/// in-flight approval request (issue #1009, ADR-0109 Decision 8): the
/// `approval-request` broadcast caps each param value at
/// `PARAM_VALUE_MAX_CHARS` as a budget (the ADR-0056 cross-pane surface),
/// so the card's expand view pulls the uncut originals through this command
/// while the turn is suspended on the gate. The full snapshot lives exactly
/// as long as the pending slot: once answered or cancelled this rejects (a
/// `SessionError::Engine` carrying the `RespondError` `Debug` form, mirroring
/// `respond_tool_approval`), and the card falls back to the capped broadcast
/// copy. Read-only -- no resuming guard (mirrors `get_authorization_mode`).
#[tauri::command]
pub fn get_approval_param_values(
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
    request_id: String,
) -> Result<Vec<ParamValue>, SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    let request_uuid = uuid::Uuid::parse_str(&request_id)
        .map_err(|_| SessionError::Engine("approval request id malformed".into()))?;
    handle
        .approval_state()
        .pending_param_values(request_uuid)
        .map_err(|e| SessionError::Engine(format!("{e:?}")))
}

/// Read the session's authorization posture (ADR-0080 Decision 4):
/// `per_call` (default) or `no_confirmation`. Session-level; resumes as
/// `per_call`. Drives the composer auth-mode selector (#302) + the warning
/// color while in no-confirmation mode.
#[tauri::command]
pub fn get_authorization_mode(
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
) -> Result<AuthMode, SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    Ok(handle.approval_state().auth_mode())
}

/// Switch the session's authorization posture (ADR-0080 Decision 4). Only
/// `per_call` <-> `no_confirmation` is accepted; both resume to `per_call`.
/// Rejected while resuming (the session contents are mid-swap).
#[tauri::command]
pub fn set_authorization_mode(
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
    mode: AuthMode,
) -> Result<(), SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    reject_if_resuming(&handle)?;
    handle.approval_state().set_auth_mode(mode);
    Ok(())
}

/// Snapshot the session's "always allow" trust set (ADR-0080 Decision 3),
/// keyed by `server::tool`. Each entry is one tool the user escalated to
/// session-level trust via an `always_allow` answer. Resumes empty.
#[tauri::command]
pub fn list_session_trust(
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
) -> Result<Vec<ToolKey>, SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    Ok(handle.approval_state().trust_list())
}

/// Revoke one tool's session-level trust (ADR-0080 Decision 3). The next call
/// to that tool re-enters per-call confirmation. Rejected while resuming.
#[tauri::command]
pub fn revoke_session_trust(
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
    server: String,
    tool: String,
) -> Result<(), SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    reject_if_resuming(&handle)?;
    handle.approval_state().revoke(&ToolKey { server, tool });
    Ok(())
}

// --- Runtime selector (issue #353, ADR-0076/0081/0083) ----------------------
//
// The composer runtime picker's IPC surface: the v1 adapter table with live
// PATH-scan detection (list / rescan) + the per-session runtime choice
// (get / set). The choice rides the SessionHandle (lock-light); `ask` mirrors
// it into the Session at turn top, so a switch takes effect exactly at the
// turn boundary. Adding a CLI never touches this surface -- the adapter table
// is the pure-data `v1_adapters()` projection (ADR-0081 zero per-CLI code).

/// The session's runtime selection for the next turn (issue #353, ADR-0076/
/// 0081/0083), in wire form. Adjacently tagged like the rest of the wire
/// contract: `{"kind":"built_in"}` for the built-in BYOK loop (the default),
/// `{"kind":"external","data":"<id>"}` for one external ACP CLI whose id
/// resolves against [`v1_adapters`]. The `kind` values are snake_case to
/// match the auth-mode chip's IPC enum (`AuthMode`); the `content` key is the
/// repo's generic `"data"` (consistent with every other tagged enum here).
/// The frontend mirrors the shape in `src/types/runtime.ts`; the wire
/// literals are pinned in `tests/ipc_contract.rs`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", content = "data")]
#[serde(rename_all = "snake_case")]
pub enum SessionRuntimeChoice {
    /// The built-in BYOK Rust agent loop (ADR-0081) -- the honest default.
    BuiltIn,
    /// The external ACP engine driving the named adapter id (ADR-0085).
    External(String),
}

/// One v1 adapter projected for the composer runtime picker (issue #353,
/// ADR-0083) and the settings adapter panel (issue #489): the stable id (the
/// `set_session_runtime` key), the display name (the row label), the current
/// PATH-scan detection state, and the resolved binary path (shown in the
/// settings panel when detected). Detected rows are selectable; undetected
/// rows render disabled + "not installed" -- the picker never hardcodes the
/// list, it renders this table verbatim.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AdapterEntry {
    /// The adapter's stable id (provenance + set key; [`AdapterSpec::id`]).
    pub id: String,
    /// Human-readable picker label ([`AdapterSpec::display_name`]).
    pub display_name: String,
    /// Whether the PATH scan resolved one of the adapter's binary names.
    pub detected: bool,
    /// The absolute path of the resolved binary (`None` when not detected).
    /// Surfaced to the settings adapter panel so the user can verify WHICH
    /// binary was found (issue #489).
    #[serde(default)]
    pub binary_path: Option<PathBuf>,
    /// The adapter's stream format (ADR-0095): the composer's model /
    /// thought-level selectors render per format -- ACP adapters get
    /// dropdowns fed by handshake discovery; the non-ACP formats
    /// (CodexAppServer / ClaudeStreamJson) get probe-cache-fed per-model
    /// dropdowns once tested, read-only CLI-default labels before.
    /// `#[serde(default)]` so an older payload omitting the field degrades
    /// to the ACP surface.
    #[serde(default)]
    pub stream_format: StreamFormat,
}

/// Project every v1 adapter to a picker entry with a FRESH PATH-scan
/// detection state (ADR-0083). Detection is deliberately uncached -- the
/// composer re-scans on demand (the user may install a CLI between scans) --
/// so `list_adapters` and `rescan_adapters` share this one projection.
fn scan_adapters(user: &UserAdapterStore) -> Vec<AdapterEntry> {
    let specs: Vec<AdapterSpec> = v1_adapters()
        .iter()
        .cloned()
        .chain(
            user.load_for_picker()
                .iter()
                .filter(|row| row.enabled)
                .map(user_row_to_spec),
        )
        .collect();
    let mut entries: Vec<AdapterEntry> = specs
        .iter()
        .map(|spec| {
            let binary = detect_adapter(spec);
            AdapterEntry {
                id: spec.id.as_str().to_string(),
                display_name: spec.display_name.clone(),
                detected: binary.is_some(),
                binary_path: binary,
                stream_format: spec.stream_format,
            }
        })
        .collect();
    entries.sort_by(|a, b| cmp_display_order((&a.display_name, &a.id), (&b.display_name, &b.id)));
    entries
}

/// Project a user-defined registry row onto the engine's spec (issue #1341):
/// the command doubles as the single binary-name candidate (a bare name
/// resolves through the PATH scan, an absolute path is used verbatim --
/// `detect_adapter`), the row's args ride verbatim as the argv prefix, and
/// no per-CLI injection surface exists (ADR-0081's zero per-CLI code
/// preserved -- the row's env is data, not code).
fn user_row_to_spec(row: &UserAdapterRow) -> AdapterSpec {
    AdapterSpec {
        id: AdapterId::new(row.id.clone()),
        display_name: row.name.clone(),
        binary_names: vec![row.command.clone()],
        argv: row.args.clone(),
        probe_argv: None,
        stream_format: StreamFormat::Acp,
        model_arg: None,
        effort: None,
        env: row.env.clone(),
    }
}

/// The merged table's display order (issue #1341): alphabetical on the
/// display name, the id as the stable tiebreaker. One comparator so the
/// picker projection and the settings management list cannot drift; both
/// frontends render the projections verbatim.
fn cmp_display_order(a: (&str, &str), b: (&str, &str)) -> std::cmp::Ordering {
    a.0.cmp(b.0).then_with(|| a.1.cmp(b.1))
}

/// The full merged table (the resolution face, issue #1341): every built-in
/// spec ++ every user-defined row, enabled AND disabled -- the PICKER
/// projection filters `enabled`; resolution keeps a disabled row resolvable
/// for sessions / defaults that already name it.
fn merged_adapters(user: &UserAdapterStore) -> Vec<AdapterSpec> {
    v1_adapters()
        .iter()
        .cloned()
        .chain(user.load_for_picker().iter().map(user_row_to_spec))
        .collect()
}

/// Resolve a wire adapter id to its v1 [`AdapterSpec`]. Unknown ids resolve
/// to `None` and the command boundary rejects them -- the frontend only ever
/// offers ids that `list_adapters` returned, so an unknown id is a stale /
/// buggy client, not a user mistake.
fn resolve_adapter(id: &str, merged: &[AdapterSpec]) -> Option<AdapterSpec> {
    merged.iter().find(|spec| spec.id.as_str() == id).cloned()
}

/// Map the handle's storage form (`None` = built-in) onto the wire choice.
fn runtime_choice_to_wire(spec: Option<AdapterSpec>) -> SessionRuntimeChoice {
    match spec {
        None => SessionRuntimeChoice::BuiltIn,
        Some(spec) => SessionRuntimeChoice::External(spec.id.as_str().to_string()),
    }
}

/// Resolve a wire choice onto the handle's storage form. An unknown external
/// adapter id rejects with the English technical detail (the frontend renders
/// its resync path off the reject, ADR-0052 -- the wording never crosses IPC
/// as user-facing text).
fn resolve_runtime_choice(
    runtime: SessionRuntimeChoice,
    merged: &[AdapterSpec],
) -> Result<Option<AdapterSpec>, SessionError> {
    Ok(match runtime {
        SessionRuntimeChoice::BuiltIn => None,
        SessionRuntimeChoice::External(adapter_id) => {
            Some(resolve_adapter(&adapter_id, merged).ok_or_else(|| {
                SessionError::Engine(format!("unknown adapter id `{adapter_id}`"))
            })?)
        }
    })
}

/// List every v1 adapter with its live detection state (issue #353, AC:
/// expose `list_adapters` with detection to the frontend). Session-AGNOSTIC:
/// the adapter table + the PATH scan are process-global, not per-session.
/// Read-only -- cannot refuse. The composer runtime picker renders this
/// verbatim; adding a CLI upstream (`v1_adapters()`) grows the list with
/// zero frontend change.
#[tauri::command]
pub fn list_adapters(user_store: State<'_, UserAdapterStore>) -> Vec<AdapterEntry> {
    scan_adapters(&user_store)
}

/// Re-run the adapter PATH scan on demand (issue #353, AC: rescan IPC) -- the
/// composer's ↻ entry. Detection is uncached, so this is the same projection
/// as [`list_adapters`], exposed as its own command so the user-driven
/// re-detect is an explicit wire action (and a future cached scan has the
/// invalidation seam already).
#[tauri::command]
pub fn rescan_adapters(user_store: State<'_, UserAdapterStore>) -> Vec<AdapterEntry> {
    scan_adapters(&user_store)
}

// --- User-defined adapter registry (issue #1341) ---------------------------

/// The create/update wire payload: everything the user edits. The id and the
/// enabled flag are store-owned (minted at create / flipped by its own
/// command), and `stream_format` is not wire-settable at all -- this knife
/// adds user rows on the ACP channel alone.
#[derive(Debug, serde::Deserialize)]
pub struct UserAdapterDraft {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: std::collections::BTreeMap<String, String>,
}

/// Validate a draft at the backend boundary (the form validates first; this
/// is the IPC backstop): a non-empty name and a single-token command.
fn validate_user_adapter_draft(draft: &UserAdapterDraft) -> Result<(), String> {
    if draft.name.trim().is_empty() {
        return Err("name must not be empty".to_string());
    }
    if !is_valid_command_token(draft.command.trim()) {
        return Err(format!(
            "command must be one token without whitespace or quotes: `{}`",
            draft.command
        ));
    }
    Ok(())
}

/// Create a user-defined adapter (issue #1341): mint a fresh `user:` id,
/// enabled by default, on the ACP channel. Returns the stored row.
#[tauri::command]
pub fn create_user_adapter(
    user_store: State<'_, UserAdapterStore>,
    draft: UserAdapterDraft,
) -> Result<UserAdapterRow, String> {
    validate_user_adapter_draft(&draft)?;
    let name = draft.name.trim().to_string();
    let command = draft.command.trim().to_string();
    user_store.mutate(|rows| {
        // Id minting re-rolls on collision with an existing row (a 8-hex
        // space, so this loop virtually never iterates).
        let id = loop {
            let id = mint_user_adapter_id();
            if !rows.iter().any(|r| r.id == id) {
                break id;
            }
        };
        let row = UserAdapterRow {
            id,
            name,
            command,
            args: draft.args,
            env: draft.env,
            enabled: true,
            stream_format: StreamFormat::Acp,
        };
        rows.push(row.clone());
        Ok(row)
    })
}

/// Update a user-defined adapter's editable fields (issue #1341). The id,
/// the enabled flag, and the stream format are store-owned and ride
/// unchanged.
#[tauri::command]
pub fn update_user_adapter(
    user_store: State<'_, UserAdapterStore>,
    adapter_id: String,
    draft: UserAdapterDraft,
) -> Result<UserAdapterRow, String> {
    validate_user_adapter_draft(&draft)?;
    let name = draft.name.trim().to_string();
    let command = draft.command.trim().to_string();
    user_store.mutate(|rows| {
        let row = rows
            .iter_mut()
            .find(|r| r.id == adapter_id)
            .ok_or_else(|| format!("unknown user adapter id `{adapter_id}`"))?;
        row.name = name;
        row.command = command;
        row.args = draft.args;
        row.env = draft.env;
        Ok(row.clone())
    })
}

/// Delete a user-defined adapter (issue #1341) and its catalog-cache entry
/// (no stale probe result outlives its id). A `default_runtime` naming the
/// deleted row degrades per-start to built-in through the existing
/// resolution -- the config field itself is never rewritten, so recreating
/// the row with the same id restores the default (ADR-0098 Decision 3
/// semantics).
///
/// The body lives in [`delete_user_adapter_impl`] (the `State` shell minus
/// the shell) so the registry removal and the cache removal are testable as
/// one unit over real stores.
fn delete_user_adapter_impl(
    user_store: &UserAdapterStore,
    catalog_store: &AdapterCatalogStore,
    adapter_id: &str,
) -> Result<(), String> {
    user_store.mutate(|rows| {
        let before = rows.len();
        rows.retain(|r| r.id != adapter_id);
        if rows.len() == before {
            return Err(format!("unknown user adapter id `{adapter_id}`"));
        }
        Ok(())
    })?;
    catalog_store.remove_entry(adapter_id);
    Ok(())
}

#[tauri::command]
pub fn delete_user_adapter(
    user_store: State<'_, UserAdapterStore>,
    catalog_store: State<'_, AdapterCatalogStore>,
    adapter_id: String,
) -> Result<(), String> {
    delete_user_adapter_impl(&user_store, &catalog_store, &adapter_id)
}

/// Flip a user-defined adapter's enabled flag (issue #1341): `false` keeps
/// the row out of the picker projection while it stays resolvable for
/// sessions / defaults that already name it.
#[tauri::command]
pub fn set_user_adapter_enabled(
    user_store: State<'_, UserAdapterStore>,
    adapter_id: String,
    enabled: bool,
) -> Result<(), String> {
    user_store.mutate(|rows| {
        let row = rows
            .iter_mut()
            .find(|r| r.id == adapter_id)
            .ok_or_else(|| format!("unknown user adapter id `{adapter_id}`"))?;
        row.enabled = enabled;
        Ok(())
    })
}

/// The management-face list (issue #1341): every user row, disabled ones
/// included, in the same alphabetical display order as the picker (the
/// shared comparator -- the two faces cannot drift). A corrupt registry is
/// an EXPLICIT error here: the settings tab surfaces it, and the file is
/// never rewritten on a failed read.
#[tauri::command]
pub fn list_user_adapters(
    user_store: State<'_, UserAdapterStore>,
) -> Result<Vec<UserAdapterRow>, String> {
    let mut rows = user_store.list()?;
    rows.sort_by(|a, b| cmp_display_order((&a.name, &a.id), (&b.name, &b.id)));
    Ok(rows)
}

/// Run the adapter diagnostic probe (ADR-0096, issues #534/#535): a session-
/// agnostic, one-shot spawn of the detected CLI in its probe mode -> a
/// per-format catalog query -> terminate. ACP adapters run the initialize +
/// `session/new` handshake; CodexAppServer adapters (codex) run the
/// `app-server` `model/list` query; ClaudeStreamJson adapters (claude-code)
/// run the stream-json control-plane `initialize` read (ADR-0097 Decision
/// 5). The catalog result caches to the app-data sidecar (ADR-0096 D5).
///
/// Async + deadline-bounded, the `probe_mcp_server` layering (issue #392):
/// the child is spawned in the async scope so the `Child` handle stays OUT
/// of the `spawn_blocking` closure (blocking tasks are not cancellable --
/// this is the only way to guarantee a hung CLI is reaped after the
/// timeout), the blocking query runs under `spawn_blocking`, and the wall
/// clock is [`PROBE_TIMEOUT`] (45s: generous for node-CLI cold starts, still
/// bounded for a hung one). Every exit path kills + reaps the child.
///
/// Refusals are typed ([`ProbeError`], a `kind`-tagged enum disjoint from
/// every other typed IPC error): unknown id / not currently detected reject
/// before any spawn; spawn + query failures carry the English technical
/// detail for the fold. A codex `model/list` RPC error is NOT a refusal -- it
/// degrades to a [`ProbeOk::CodexAppServer`] carrying `Unavailable`
/// (ADR-0096 D2); a claude-code control-plane error response degrades to a
/// [`ProbeOk::ClaudeStreamJson`] carrying `Unavailable`, and a silent /
/// EOF-ing claude child degrades to an EMPTY catalog (ADR-0097 Decision 5).
#[tauri::command]
pub async fn probe_adapter(
    catalog_store: State<'_, AdapterCatalogStore>,
    user_store: State<'_, UserAdapterStore>,
    adapter_id: String,
) -> Result<crate::runtime::acp::probe::ProbeOk, crate::runtime::acp::probe::ProbeError> {
    use crate::runtime::acp::probe::{self, ProbeError, PROBE_TIMEOUT};

    let spec = resolve_adapter(&adapter_id, &merged_adapters(&user_store));
    // Fresh detection, never the frontend's possibly-stale table state. An
    // unknown id (None) is a stale / buggy client (the settings tab only
    // offers `list_adapters` ids) -- same refusal shape as a vanished
    // binary, not a separate channel.
    let binary = spec.as_ref().and_then(detect_adapter);
    let (spec, binary) = match (spec, binary) {
        (Some(spec), Some(binary)) => (spec, binary),
        (Some(spec), None) => return Err(ProbeError::NotDetected(spec.id.to_string())),
        (None, _) => return Err(ProbeError::NotDetected(adapter_id)),
    };
    // The one shared spawn point (the per-format probe argv on the spec), with
    // the Child handle staying in the async scope (blocking tasks are not
    // cancellable, so the handle must stay outside them for the kill-on-timeout).
    let mut child = probe::spawn_child(&spec, Some(&binary))?;
    let (stdin, stdout, stderr_tail) = child.take_pipes();
    // The stderr tail travels with the blocking query (issue #542): the CLI's
    // own diagnosis lands in the failure detail, not the packaged app's
    // absent console. A clone stays in the async scope for the outer-timeout
    // path (see below).
    let timeout_tail = stderr_tail.clone();
    // ADR-0096 D2: dispatch the per-format query on the spec's stream format,
    // never the CLI's identity (zero per-CLI code).
    let join = tauri::async_runtime::spawn_blocking(move || match spec.stream_format {
        StreamFormat::Acp => {
            probe::handshake_with(stdin, stdout, stderr_tail, &spec, PROBE_TIMEOUT)
                .map(|discovered| probe::ProbeOk::Acp { discovered })
        }
        StreamFormat::CodexAppServer => crate::runtime::acp::app_server::query_catalog(
            stdin,
            stdout,
            stderr_tail,
            PROBE_TIMEOUT,
        )
        .map(|outcome| probe::ProbeOk::CodexAppServer { outcome }),
        StreamFormat::ClaudeStreamJson => crate::runtime::acp::claude_control::query_catalog(
            stdin,
            stdout,
            stderr_tail,
            PROBE_TIMEOUT,
        )
        .map(|outcome| probe::ProbeOk::ClaudeStreamJson { outcome }),
    });
    let outcome = tokio::time::timeout(PROBE_TIMEOUT, join).await;
    // A tokio timeout surfaces as ProbeError::Timeout; the blocking task
    // itself resolves (or lingers on a blocked read until the kill's EOF
    // wakes it) -- either way the child is dead before we return.
    let (result, outer_timeout) = match outcome {
        Ok(Ok(r)) => (r, false),
        Ok(Err(join_err)) => (
            Err(ProbeError::HandshakeFailure(format!(
                "probe task failed: {join_err}"
            ))),
            false,
        ),
        Err(_) => (Err(ProbeError::Timeout), true),
    };
    child.kill_and_wait();
    // The outer timeout drops the join, so the blocking task's
    // `attach_stderr_tail` never runs -- log the clone's tail here, after the
    // kill (the kill's EOF drains the pipe's final bytes into the reader).
    // Inner-timeout races are left to the blocking task's own log.
    if outer_timeout {
        timeout_tail.log_tail("probe timed out");
    }
    // Cache the catalog on success (ADR-0096 D5, issue #536): the probe
    // click is the cache's ONLY write point, overwriting just this
    // adapter's entry. Only a usable catalog caches -- the per-model
    // degraded state (`Unavailable`) keeps the last good entry. Write
    // failures are swallowed inside `store_entry` (the cache never gates
    // the probe's own answer); the write happens after the kill so the
    // child is always dead first, timeout path included.
    if let Ok(ok) = &result {
        if let Some((probe_kind, outcome)) = CachedOutcome::from_probe(ok) {
            catalog_store.store_entry(
                &adapter_id,
                AdapterCatalogEntry {
                    probe_kind,
                    outcome,
                    probed_at_millis: now_millis(),
                },
            );
        }
    }
    result
}

/// Read the adapter catalog cache (ADR-0096 D5/D6, issue #536): the
/// settings tab's "last tested" display and the composer picker's
/// global-cache fallback. Lock-light -- reads the sidecar file with no
/// process-wide lock held and never touches any session lock, so a call
/// during an in-flight turn never blocks. Honest-degrade: a missing or
/// corrupt file reads as empty (the consumer renders its empty state);
/// never refuses.
#[tauri::command]
pub fn get_adapter_catalogs(catalog_store: State<'_, AdapterCatalogStore>) -> AdapterCatalogs {
    catalog_store.load()
}

/// Read the session's runtime selection (issue #353). Lock-light: reads the
/// handle's choice, never the session lock an in-flight turn holds. Returns
/// the startup default for a fresh session; a resumed session returns the
/// restored last runtime (ADR-0102) -- degraded to the built-in start when
/// the recorded adapter is not detected, or the resolved default when the
/// recipe predates the field.
#[tauri::command]
pub fn get_session_runtime(
    store: State<'_, Arc<SessionStore>>,
    session_id: String,
) -> Result<SessionRuntimeChoice, SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    Ok(runtime_choice_to_wire(handle.runtime_choice()))
}

/// Set the session's runtime selection (issue #353, AC: a switch takes effect
/// at the turn boundary). The choice lands on the handle (lock-light, never
/// blocks on an in-flight turn); `ask` mirrors it into the Session at the NEXT
/// turn top, so the switch takes effect exactly at the turn boundary --
/// the in-flight turn, if any, finishes on the runtime it started on. The
/// switch also opens a new segment, so the model-posture slot re-seeds from
/// the target adapter's backfill entry (ADR-0102 Decision 3, issue #590 --
/// [`apply_runtime_switch`]); the same handle-only write carries it into the
/// Session at the next turn top. Selecting an unknown adapter
/// id rejects (the picker only offers `list_adapters` ids). Rejected while
/// resuming (the session contents are mid-swap).
#[tauri::command]
pub fn set_session_runtime(
    store: State<'_, Arc<SessionStore>>,
    live: State<'_, LiveProviderConfig>,
    user_store: State<'_, UserAdapterStore>,
    session_id: String,
    runtime: SessionRuntimeChoice,
) -> Result<(), SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    reject_if_resuming(&handle)?;
    let spec = resolve_runtime_choice(runtime, &merged_adapters(&user_store))?;
    apply_runtime_switch(&handle, spec, live.inner());
    Ok(())
}

/// Seat an in-session runtime switch on the handle (ADR-0102 Decision 3,
/// issue #590): the runtime choice + the new segment's seeded posture, one
/// handle-only step. A switch opens a new segment whose posture slot starts
/// from the TARGET adapter's backfill entry ([`segment_start_posture`] --
/// external := the adapter's `last_model_postures` entry, absent =
/// unselected; built-in := the active endpoint's entry under its endpoint
/// identity, scoped to that endpoint, ADR-0154 -- model ids are
/// runtime-namespaced AND endpoint facts), so
/// a stale model id held under the OLD adapter's namespace never injects
/// into the new CLI, and a switch back to a previously used adapter
/// recovers its held selection. The runtime choice + the seeded posture land
/// under the ONE slot lock (issue #600 folded the two former slot mutexes):
/// every reader (the `ask` mirror, the set command) takes the same lock, so
/// no reader can observe the new runtime paired with the old posture -- a
/// torn pair would inject the stale id into the new CLI for one turn and
/// persist into the recipe. Handle-only (lock-light): the pair reaches the Session
/// -- and the recipe -- at the NEXT turn top via the same `ask` mirror that
/// lands the runtime choice, so the switch never blocks on an in-flight
/// turn. Resume never lands here: it restores the session's own persisted
/// pair (segment continuation, issue #589), never the backfill map.
fn apply_runtime_switch(
    handle: &SessionHandle,
    spec: Option<AdapterSpec>,
    live: &LiveProviderConfig,
) {
    let posture = segment_start_posture(spec.as_ref(), live);
    handle.set_runtime_and_posture(spec, posture);
}

// --- Default runtime + startup resolution (ADR-0098 Decision 2/3, #569) -----

/// Resolve the app-config `default_runtime` (ADR-0098 Decision 2/3, issue
/// #569) onto the session-handle storage form (`None` = built-in) for ONE
/// startup -- a fresh session's creation or a pre-#589 recipe's resume
/// fallback (a recorded `last_runtime` continues otherwise).
/// `BuiltIn` passes through as `None`. `External(id)` resolves the id
/// against the v1 adapter table and degrades to `None` when the adapter is
/// unknown or not detected -- never to another detected adapter (the user
/// picked a specific CLI, not "some external runtime"). Detection is
/// INJECTED so the pure resolution stays PATH-scan-free for tests; the
/// command path ([`startup_runtime_choice`]) injects the same fresh
/// `detect_adapter` scan the picker's `scan_adapters` uses (the ADR-0092
/// "an undetected runtime is unselectable" signal, applied at startup). The
/// config field is NEVER rewritten by resolution: a degraded start is
/// per-startup only, so an environment restore (reinstall) auto re-enables
/// the external start with no re-configuration. Each degrade leaves a
/// diagnostic log line (warn for an out-of-table id, info for an
/// undetected adapter) so a "starts built-in despite my default" report
/// has something to look at in the log dir.
fn resolve_default_runtime(
    default: &DefaultRuntime,
    merged: &[AdapterSpec],
    detected: impl Fn(&AdapterSpec) -> bool,
) -> Option<AdapterSpec> {
    match default {
        DefaultRuntime::BuiltIn => None,
        DefaultRuntime::External(id) => {
            let Some(spec) = resolve_adapter(id, merged) else {
                // A hand-edited config (set_default_runtime rejects unknown
                // ids) or a retired id set while it was in the v1 table (e.g.
                // gemini-cli, replaced by antigravity-cli) reaches here; warn
                // on the out-of-table id either way.
                log::warn!(
                    "default_runtime names an adapter outside the v1 table ({id}); \
                     degrading this start to the built-in runtime"
                );
                return None;
            };
            if !detected(&spec) {
                // The specced common case (ADR-0098 Decision 3): the CLI is
                // not installed right now. Info, not warn -- the degrade is
                // per-startup and the field is kept for the environment's
                // return.
                log::info!(
                    "default_runtime names {id}, which is not currently detected; \
                     degrading this start to the built-in runtime (field kept)"
                );
                return None;
            }
            Some(spec)
        }
    }
}

/// The command-path resolution: an honest-degrade app-config read
/// (lock-light -- [`LiveProviderConfig::load`] takes no lock) + a fresh PATH
/// scan per candidate adapter. Shared by `create_session` and `open_recipe` so
/// both startup points apply ONE degrade rule.
fn startup_runtime_choice(
    live: &LiveProviderConfig,
    user: &UserAdapterStore,
) -> Option<AdapterSpec> {
    resolve_default_runtime(
        &live.load().default_runtime,
        &merged_adapters(user),
        |spec| detect_adapter(spec).is_some(),
    )
}

/// Resolve the recipe-header `last_runtime` into the resumed session's
/// runtime choice (ADR-0102 Decision 1/4, issue #589). Segment continuation:
/// the session's own last runtime wins over the machine-level default. A
/// pre-#589 recipe (`None`) falls back to the caller's RESOLVED default
/// runtime (the ADR-0098 Decision 2 semantics); an adapter that is not
/// currently detected degrades THIS resume to the built-in start (mirroring
/// [`resolve_default_runtime`]'s rule) while the persisted value survives on
/// the recipe header -- a re-detected CLI is honored by the next resume.
fn resume_runtime_choice(
    last: Option<&LastRuntime>,
    default: Option<AdapterSpec>,
    merged: &[AdapterSpec],
    detected: impl Fn(&AdapterSpec) -> bool,
) -> Option<AdapterSpec> {
    match last {
        // Pre-#589 recipe: no recorded runtime -- the old default-runtime
        // resolution applies unchanged.
        None => default,
        Some(LastRuntime::BuiltIn) => None,
        Some(LastRuntime::External(id)) => {
            let Some(spec) = resolve_adapter(id, merged) else {
                // A hand-edited recipe (the stamp records a v1-table id) or a
                // retired id stamped while it was in the table (e.g.
                // gemini-cli, replaced by antigravity-cli) reaches here; warn
                // on the out-of-table id. The field is kept on disk --
                // resolution degrades, never rewrites.
                log::warn!(
                    "recipe last_runtime names an adapter outside the v1 table ({id}); \
                     degrading this resume to the built-in runtime"
                );
                return None;
            };
            if !detected(&spec) {
                // The specced common case (ADR-0102 Decision 4): the CLI is
                // not installed right now. Info, not warn -- the degrade is
                // per-resume and the persisted value is kept for the
                // environment's return.
                log::info!(
                    "recipe last_runtime names {id}, which is not currently detected; \
                     degrading this resume to the built-in runtime (persisted value kept)"
                );
                return None;
            }
            Some(spec)
        }
    }
}

/// Stamp the resumed session's identity (#886, the seam split of #890): a
/// reopened Session keeps the SAME id, so its no-progress kill log
/// attributes to the session the file belongs to. Extracted from the resume
/// closure so the wiring is testable without an AppHandle (the
/// [`apply_resumed_postures`] precedent); the closure's CALL of this seam
/// stays an accepted blind spot, same as the postures seam.
fn stamp_resumed_identity(session: &mut Session, sid: &SessionId) {
    session.set_session_id(sid.clone());
}

/// Apply the resumed session's postures to the handle after the swap
/// (`open_recipe`). The whole reset + restore batch in one free function so
/// the command-layer wiring is testable without an AppHandle: the
/// security-plane resets fire first, then the execution-plane continuation,
/// then the ADR-0095 trio -- restored last so the restored values win.
/// `detected` is the same PATH-scan-free seam [`resume_runtime_choice`]
/// injects.
fn apply_resumed_postures(
    handle: &SessionHandle,
    runtime_facts: SessionRuntimeFacts,
    startup: Option<AdapterSpec>,
    merged: &[AdapterSpec],
    detected: impl Fn(&AdapterSpec) -> bool,
) {
    // ADR-0080 (issue #294): resume zeroes trust. Trust state is
    // session-level and must not survive a resume (it is not in the recipe /
    // app-config), so the moment the resumed contents are live, drop the
    // authorization mode + trust set back to the default PerCall posture.
    // Reset is independent of the session rebind -- the approval state lives
    // on the handle, not inside the Session mutex.
    handle.reset_approval();
    // ADR-0102 Decision 2 (issue #589): the runtime choice is
    // execution-plane session state, so the resume continues the session's
    // OWN last runtime (unlike the approval reset above, the
    // security-plane posture). A pre-#589 recipe without `last_runtime`
    // keeps the old semantics (the resolved default runtime); an undetected
    // adapter degrades THIS resume to the built-in start while the persisted
    // value survives on the Session's recipe-header facts -- restored inside
    // `Session::open_recipe`, whose phase-5 rewrite already re-emitted it
    // unchanged, so a re-detected CLI is honored by the next resume.
    handle.set_runtime_choice(resume_runtime_choice(
        runtime_facts.last_runtime.as_ref(),
        startup,
        merged,
        detected,
    ));
    // ADR-0095 Decision 6: restore the model config AFTER the reset batch
    // (the restored values win over any stale pre-resume state).
    // ADR-0154: the restored pair keeps its persisted endpoint scope -- a
    // built-in turn injects it only while that scope is the active endpoint
    // (a pair restored onto a degraded built-in start carries no scope and
    // stays dormant).
    handle.restore_runtime_model_config(
        runtime_facts.stamped_posture(),
        runtime_facts.cached_discovered,
    );
}

/// Set the default runtime new sessions start on (ADR-0098 Decision 2, issue
/// #569; since ADR-0102 a resume continues the session's own last runtime
/// instead -- the default stays the fallback for a pre-#589 recipe whose
/// header carries no `last_runtime`). Returns the updated AppConfig so the
/// frontend syncs state
/// without a re-fetch (same shape as `set_sessions_dir`). Lock-light: the
/// only serialization is the config write lock inside the read-modify-write.
/// An `External` id must name a v1 adapter -- the settings control only
/// offers `list_adapters` ids, so an unknown id is a stale / buggy client,
/// not a user mistake. The check is a picker contract, NOT a model
/// invariant: `set_app_config` full-document writes intentionally skip it
/// (the config outlives any one build's adapter table), and startup
/// resolution covers an out-of-table id by degrading. The adapter does NOT
/// need to be detected: ADR-0098 Decision 3 declines write-time validation
/// so an absent environment (CLI uninstalled) never destroys the
/// preference; the startup resolution degrades per-start instead.
#[tauri::command]
pub fn set_default_runtime(
    live: State<'_, LiveProviderConfig>,
    user_store: State<'_, UserAdapterStore>,
    runtime: DefaultRuntime,
) -> Result<AppConfig, StoreCommandError> {
    if let DefaultRuntime::External(id) = &runtime {
        if resolve_adapter(id, &merged_adapters(&user_store)).is_none() {
            return Err(StoreCommandError::UnknownAdapter(id.clone()));
        }
    }
    live.set_default_runtime(runtime)
        .map_err(|e| StoreCommandError::ConfigWriteFailure(e.to_string()))
}

// --- Startup model posture backfill (ADR-0100, issue #581) ------------------

/// The segment-start model posture (ADR-0100 Decision 1, extended to
/// in-session switches by ADR-0102 Decision 3, and to the built-in runtime
/// by ADR-0154), carrying the scope it belongs to: an external target :=
/// the adapter's backfill entry, unscoped (the runtime choice already
/// namespaces it); the built-in runtime (or a start degraded to it) := the
/// ACTIVE endpoint's backfill entry, scoped to that endpoint's identity.
/// No entry reads as the empty posture -- unselected. Serves both segment
/// starts: a fresh session's creation (`create_session`) and an in-session
/// runtime switch ([`apply_runtime_switch`]); resume restores the session's
/// own pair and never reads this. Lock-light: honest-degrade config reads.
fn segment_start_posture(
    target: Option<&AdapterSpec>,
    live: &LiveProviderConfig,
) -> StampedPosture {
    match target {
        None => match live.builtin_backfill() {
            Some((key, entry)) => StampedPosture::scoped(session_posture(entry), key),
            None => StampedPosture::default(),
        },
        Some(spec) => {
            StampedPosture::unscoped(session_posture(live.last_model_posture(spec.id.as_str())))
        }
    }
}

/// Convert the app-config posture (the backfill map's value shape) onto the
/// session-local pair (the handle slot / Session storage shape): the
/// boundary conversion lives here because `session::store` deliberately
/// imports no app-config posture types -- the two shapes are structurally
/// identical but never aliased.
fn session_posture(p: ModelPosture) -> PosturePair {
    PosturePair {
        model: p.model,
        thought_level: p.thought_level,
    }
}

/// Seat the resolved startup posture on a fresh session (ADR-0100 Decision 1,
/// issue #581): the pair lands on BOTH slots at once -- the handle-held slot
/// the lock-light reads serve and the Session storage the recipe persists.
/// Called before the initial `bind_recipe`, so the first recipe already carries
/// the posture: without the Session-side half the injection would reach the
/// recipe only at the first turn top (the `ask` mirror), and a restart
/// before then would resume the session unselected even though the backfill
/// entry exists (ADR-0095 Decision 6 keeps only what the recipe holds).
/// Unconditional: the empty posture rewrites the same (None, None) a fresh
/// session starts with, so an absent / cleared entry keeps the session
/// unselected without a guard.
fn apply_startup_posture(
    handle: &SessionHandle,
    posture: &StampedPosture,
) -> Result<(), SessionError> {
    handle.set_external_model_config(posture.clone());
    with_session_lock(handle, |s| {
        s.set_external_model_config(posture.clone());
        Ok(())
    })
}

/// Read one adapter's backfill posture entry (ADR-0100, issue #581): the
/// startup model / thought-level a NEW session on that adapter starts with.
/// The cold-start composer bar seeds its pending posture from this entry.
/// Lock-light honest-degrade read; no entry (or a cleared one) reads as the
/// empty posture -- this command never refuses.
#[tauri::command]
pub fn get_last_model_posture(
    live: State<'_, LiveProviderConfig>,
    adapter_id: String,
) -> ModelPosture {
    live.last_model_posture(&adapter_id)
}

/// Clear one adapter's backfill posture (ADR-0100 Decision 3, issue #581):
/// the posture cascade's "default (recommended)" row -- the NEXT new session
/// on that adapter starts unselected again, so the backfill never makes an
/// explicit clear pointless. The `adapter_id` must name a v1 adapter (the
/// picker contract, the same table-membership check as `set_default_runtime`);
/// detection is NOT required -- an installed-but-absent CLI's entry is exactly
/// the dangling case the ADR keeps. Returns the updated AppConfig so the
/// frontend syncs state without a re-fetch (same shape as
/// `set_default_runtime`).
#[tauri::command]
pub fn clear_last_model_posture(
    live: State<'_, LiveProviderConfig>,
    user_store: State<'_, UserAdapterStore>,
    adapter_id: String,
) -> Result<AppConfig, StoreCommandError> {
    if resolve_adapter(&adapter_id, &merged_adapters(&user_store)).is_none() {
        return Err(StoreCommandError::UnknownAdapter(adapter_id));
    }
    live.set_last_model_posture(&adapter_id, ModelPosture::default())
        .map_err(|e| StoreCommandError::ConfigWriteFailure(e.to_string()))
}

/// Read the built-in runtime's startup posture (ADR-0154): the model /
/// thought-level a NEW built-in session on the active endpoint starts with.
/// The cold-start composer bar seeds its pending posture from this entry.
/// No arguments on purpose: the backend derives the entry's key from the
/// active profile's endpoint, so the frontend carries no key knowledge and
/// the read can never target another endpoint's entry. Lock-light
/// honest-degrade read; no entry, or no active profile, reads as the empty
/// posture -- this command never refuses.
#[tauri::command]
pub fn get_builtin_last_model_posture(live: State<'_, LiveProviderConfig>) -> ModelPosture {
    live.builtin_last_model_posture()
}

/// The built-in posture menu's catalog (#1639, ADR-0153): the active
/// profile's first-hand model list merged with the model catalog's
/// metadata (display names, effort tiers). The posture menu's ONLY
/// egress point -- the frontend arms it on menu open, the in-process
/// cache absorbs every later call, and a keyless / zero-profile state
/// answers the empty catalog without any probe. No probe outcome refuses
/// -- a failed probe degrades to the empty list (the menu's fallback
/// shape), never an error surface; only a panicking blocking task
/// surfaces, as the join failure the Result carries.
#[tauri::command]
pub async fn get_builtin_posture_catalog(
    live: State<'_, LiveProviderConfig>,
) -> Result<crate::provider::profile_models::BuiltinPostureCatalog, SessionError> {
    let live = live.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        crate::provider::profile_models::builtin_posture_catalog(&live)
    })
    .await
    .map_err(|e| SessionError::Engine(e.to_string()))
}

// --- External-runtime model + thought level (ADR-0095, issue #527) ---------

/// The wire read shape for the session's external-runtime model config: the
/// two selections plus the cached discovered catalog, and whether the held
/// pair is in scope for the next turn. Mirrors the handle-held trio plus
/// the scope verdict; serialized camelCase-free (plain snake_case field
/// names via serde default) so the frontend type is a direct mirror.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SessionModelConfig {
    pub model: Option<String>,
    pub thought_level: Option<String>,
    pub cached_discovered: Option<DiscoveredRuntime>,
    /// Whether the held pair injects on the next turn as displayed
    /// (ADR-0154) -- the picker's display predicate, the same verdict the
    /// turn's scope gate reaches: always true on an external runtime (its
    /// pair is adapter-namespaced, not endpoint-scoped); on the built-in
    /// runtime true only while the pair's stamped endpoint identity equals
    /// the active profile's endpoint. False means the button must render
    /// the unselected state, never a model the next turn would not inject.
    pub in_scope: bool,
}

/// The scope verdict behind [`SessionModelConfig::in_scope`] (ADR-0154):
/// [`StampedPosture::matches_endpoint`] -- the turn gate's own predicate --
/// read against the active profile's endpoint. `active_endpoint` is read
/// lazily: an external runtime's pair needs no endpoint at all.
fn posture_in_scope(
    runtime: Option<&AdapterSpec>,
    posture: &StampedPosture,
    active_endpoint: impl FnOnce() -> Option<String>,
) -> bool {
    if runtime.is_some() {
        return true;
    }
    // An unstamped pair has no known provenance: never in scope.
    posture.matches_endpoint(active_endpoint().as_deref())
}

/// The persist-now verdict a successful set command carries back (issue
/// #529): read in-process, in the same critical section as the set, so the
/// selection's own persist outcome cannot be mis-attributed or swallowed
/// (no post-hoc shared-slot read racing the session banner poll).
/// `persist_error` is the typed [`SaveError`] of a failed write;
/// `persist_suspended` is true when the write was withheld because an
/// ADR-0035 pending conflict (externally modified recipe.json) suspends the
/// auto-write. Both None/false = the write landed (or the session is
/// unbound, in-memory-only, nothing to persist).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SetPosturePersistOutcome {
    pub persist_error: Option<SaveError>,
    pub persist_suspended: bool,
}

/// Project the Session's non-consuming persist snapshot (issue #529) onto
/// the wire verdict: Err = a typed write failure, Ok(false) = suspended on
/// a pending ADR-0035 conflict, Ok(true) = landed (or unbound).
fn persist_outcome(s: &crate::session::Session) -> SetPosturePersistOutcome {
    match s.persist_outcome() {
        Err(e) => SetPosturePersistOutcome {
            persist_error: Some(e),
            persist_suspended: false,
        },
        Ok(false) => SetPosturePersistOutcome {
            persist_error: None,
            persist_suspended: true,
        },
        Ok(true) => SetPosturePersistOutcome {
            persist_error: None,
            persist_suspended: false,
        },
    }
}

/// Read the session's external-runtime model config (ADR-0095). Lock-light:
/// reads the handle's own mutexes, never the session lock an in-flight turn
/// holds. `cached_discovered` is `None` until the first ACP turn (and is
/// restored from the recipe on resume). After an in-session runtime switch
/// it may still carry the PREVIOUS adapter's catalog -- retained by design
/// until the new runtime's first turn replaces it; the picker discriminates
/// it via `DiscoveredRuntime.adapter_id` (issue #529 provenance).
#[tauri::command]
pub fn get_session_model_config(
    store: State<'_, Arc<SessionStore>>,
    live: State<'_, LiveProviderConfig>,
    session_id: String,
) -> Result<SessionModelConfig, SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    Ok(read_session_model_config(&handle, &live))
}

/// The read command's body (ADR-0154), split out for the execution seam:
/// the pair read takes the slot lock once -- a concurrent set lands
/// entirely before or after this read, never as a torn (old, new) mix --
/// and the runtime comes off the same read, feeding the scope verdict's
/// lazy endpoint derivation off the live config.
fn read_session_model_config(
    handle: &SessionHandle,
    live: &LiveProviderConfig,
) -> SessionModelConfig {
    let (runtime, posture) = handle.runtime_and_posture();
    let in_scope = posture_in_scope(runtime.as_ref(), &posture, || live.builtin_posture_key());
    SessionModelConfig {
        model: posture.pair.model,
        thought_level: posture.pair.thought_level,
        cached_discovered: handle.cached_discovered(),
        in_scope,
    }
}

/// Set the session's model + thought-level selections for the next
/// external-runtime turn (ADR-0095; a single full-pair command since issue
/// #603). The pair crosses as ONE struct argument (`PosturePair`, issue
/// #606) -- field-keyed, so the transposition protection holds at this
/// boundary too. The wire IS the complete posture: every field is an
/// explicit intent value -- `None` is the user's explicit clear (the CLI's
/// own default) and an untouched field arrives as its current value -- so
/// the backend never derives off the held slot (two concurrent sets cannot
/// interleave a read-modify-write; the #600 conditional write-back keeps
/// guarding the set-vs-switch direction). Takes effect at the next turn
/// boundary. The model id is NOT validated against the discovered catalog
/// at this boundary (ADR-0095 Decision 7): the picker only offers
/// discovered ids, so an unknown id means a stale cache or a manual call --
/// the CLI deals with it at spawn.
///
/// Persistence: the selection is mirrored into the Session's recipe-header
/// facts + persisted immediately, so a close-without-another-turn keeps the
/// resume promise (Decision 6). The same persist-now batch stamps the
/// handle's runtime choice into `last_runtime` (ADR-0102 Decision 1, the
/// last effective segment header) -- the persisted pair always travels under
/// its own runtime, so a switch followed by a selection and a close
/// without a turn resumes on the runtime the pair belongs to. Rejected
/// with a typed error while resuming or while a turn is in flight (the
/// same `reject_if_*` guards every other session-mutating command has);
/// on pass, the session lock is taken only briefly for the small atomic
/// write.
///
/// Backfill (ADR-0100 Decision 3, issue #581): a successful set also lands
/// the new pair on the session's runtime adapter's app-config entry (the
/// single write point shared with the cold-start pre-selection) via
/// [`record_last_model_posture`] -- best-effort, never fails this command.
/// The runtime choice comes off the ONE slot read (issue #600): the header
/// stamp, the write-back guard, and the backfill entry all key off that
/// atomic read, so a concurrent switch can never interleave between them
/// and pair this set's posture with the other runtime's namespace. The
/// handle write-back that follows is conditional on the runtime being
/// unchanged, so a switch landing mid-set keeps its own seeded pair.
///
/// Returns the persist-now verdict (issue #529): the write failure or the
/// ADR-0035 suspension read in-process right after the persist, so the
/// picker can warn without a second IPC racing the banner poll.
#[tauri::command]
pub async fn set_session_posture(
    store: State<'_, Arc<SessionStore>>,
    live: State<'_, LiveProviderConfig>,
    session_id: String,
    posture: PosturePair,
) -> Result<SetPosturePersistOutcome, SessionError> {
    let handle = resolve_session(&store, &session_id)?;
    // issue #1486: the pair write + persist-now batch inside takes the
    // session gate, so the whole body runs on the blocking pool. The config
    // handle is cloned out of `State` first -- the `spawn_blocking` closure
    // must be `'static`, and a `State` borrow lives only as long as the
    // command invocation.
    let live = live.inner().clone();
    tauri::async_runtime::spawn_blocking(move || apply_posture_set(&handle, &live, posture))
        .await
        .map_err(|e| SessionError::Engine(e.to_string()))?
}

/// The set command's body (issue #600, single full-pair command since
/// #603): guards, then ONE atomic slot read -- the runtime choice and the
/// held pair off the single handle slot, so a concurrent switch can never
/// interleave between the two and pair this set's write with the other
/// runtime's seed -- then the session-side pair write + segment-header
/// stamp + persist-now batch, the CONDITIONAL handle slot write (dropped
/// when a switch re-seeded the slot since the read), and the adapter
/// backfill entry. The submitted pair is the COMPLETE posture: every field
/// lands verbatim, never mixed with the slot's held value.
fn apply_posture_set(
    handle: &SessionHandle,
    live: &LiveProviderConfig,
    posture: PosturePair,
) -> Result<SetPosturePersistOutcome, SessionError> {
    reject_if_resuming(handle)?;
    reject_if_in_flight(handle)?;
    // One atomic slot read: the runtime and the held pair are one unit (the
    // pair is namespaced by the runtime it was selected under). Every
    // runtime consumer below keys off THIS read -- the segment-header
    // stamp, the conditional write-back guard's expected runtime, and the
    // backfill entry's namespace -- so the set's writes always land under
    // the runtime it was read on. The held pair itself never feeds the
    // write: the pair comes whole off the wire (issue #603), unmixed with
    // the slot's held value.
    let (runtime, _) = handle.runtime_and_posture();
    // ADR-0154: the backend stamps the scope -- never the wire. A built-in
    // pair is scoped to the active endpoint's identity; an external
    // runtime's pair carries none (the runtime choice namespaces it).
    let stamped = StampedPosture {
        pair: posture,
        endpoint: if runtime.is_none() {
            live.builtin_posture_key()
        } else {
            None
        },
    };
    with_session_lock(handle, |s| {
        s.set_external_model_config(stamped.clone());
        // Segment-header stamp (ADR-0102 Decision 1): same batch as the pair +
        // the persist below.
        s.stamp_last_runtime(runtime.clone());
        // Persist now (via the shared auto-write path) so a selection made
        // without a following turn survives a close (ADR-0095 Decision 6).
        s.persist_if_bound();
        // Snapshot the persist verdict BEFORE releasing the lock (issue #529):
        // in-process, non-consuming -- the banner's take_persist_error channel
        // is untouched.
        let outcome = persist_outcome(s);
        // The handle write-back is conditional: a switch landing between the
        // atomic read above and this write has already re-seeded the slot with
        // the target adapter's posture -- dropping the stale-namespace write
        // keeps the slot on the switch's segment (the #590 seeding semantics).
        handle.set_posture_if_runtime(&runtime, stamped.clone());
        // ADR-0100 Decision 3 (issue #581): record the post-set pair as the
        // runtime's startup backfill entry (the single write point shared
        // with the cold-start pre-selection) -- best-effort, never fails the
        // set.
        record_last_model_posture(live, runtime.as_ref(), &stamped);
        Ok(outcome)
    })
}

/// The single backfill write point (ADR-0100 Decision 3, issue #581;
/// extended to the built-in runtime by ADR-0154): every successful posture
/// set lands the new pair on the session's runtime's app-config entry, so a
/// session-level selection and the cold-start pre-selection (which reaches
/// the set IPC right after session creation) share one writer. An external
/// runtime records under its adapter id; the built-in runtime under the
/// active endpoint's identity -- the same key its segment start reads back,
/// so a selection made on one endpoint starts the next session on that
/// endpoint and no other. With no active profile a built-in pair has no
/// endpoint to record under: skipped, not refused. Best-effort: the session
/// posture itself already landed and was persisted per its own verdict, so
/// a config-write failure only costs the NEXT startup's convenience
/// injection -- warn, never fail the set.
fn record_last_model_posture(
    live: &LiveProviderConfig,
    runtime: Option<&AdapterSpec>,
    posture: &StampedPosture,
) {
    let key = match runtime {
        Some(spec) => spec.id.as_str().to_string(),
        // The built-in pair carries the endpoint it was stamped with: that
        // scope IS the entry's key, read off the same stamp -- never a
        // second config read that could name another endpoint. Unstamped
        // (no active profile): no endpoint to record under.
        None => match posture.endpoint.clone() {
            Some(key) => key,
            None => return,
        },
    };
    if let Err(e) = live.set_last_model_posture(
        &key,
        ModelPosture {
            model: posture.pair.model.clone(),
            thought_level: posture.pair.thought_level.clone(),
        },
    ) {
        log::warn!(
            target: "toptopduck::session",
            "failed to persist the {key} model-posture backfill entry: {e}"
        );
    }
}

// --- Skills registry (issue #362, ADR-0086) ---------------------------------
//
// Reads + row-level governance over the Agent Skills registry under
// `<app_data_dir>/skills`. Session-AGNOSTIC: the registry is process-global
// (one root shared by every session), addressed through the managed
// [`SkillsRoot`] state. The directory scan IS the registry (no sidecar, no
// app-config entry); a directory is a skill iff it holds a spec-valid
// `SKILL.md`. Creation rides the model-face `create_skill` meta-tool
// (ADR-0122 Decision 1) and edits happen in the external editor the
// detail dialog's SKILL.md path bar opens (issue #1033) -- no
// form-shaped write commands remain. Rejects are the typed [`SkillError`] (adjacently tagged like
// every other typed IPC error) so the frontend renders each refusal
// through the locale catalog (ADR-0052).

/// List every spec-valid skill in the registry plus the directories the scan
/// skipped (issue #362 / #373). Skipped directories carry the English technical
/// reason so the settings UI can surface WHY a directory disappeared; the
/// spec-valid `skills` list keeps its sorted semantics. A never-created
/// registry lists empty. Read-only -- cannot refuse.
#[tauri::command]
pub fn list_skills(
    root: State<'_, SkillsRoot>,
    plugins: State<'_, PluginsRoot>,
    live: State<'_, LiveProviderConfig>,
) -> SkillListing {
    // The builtin mark comes from the app-config side table so a
    // materialized builtin skill reads `acquired: builtin` while a user's
    // pre-existing same-named skill keeps its own source (issue #677).
    // The enablement overlay (issue #961) rides the same config read: each
    // row's `enabled` = NOT in the disabled-name set (default-on), AND-ed
    // with a plugin row's plugin-level switch (ADR-0161 Decision 13). Both
    // registry roots feed the one snapshot via the config-bound helper.
    crate::skills::list_with_enablement(&live.load(), &root.0, &plugins.0)
}

/// List installed plugins (ADR-0161 Decision 7). The install record is the
/// authority: a corrupt / unsupported-version record yields `error` and no
/// rows (with the repair path stated by the page), while a missing record is
/// the valid empty install. Read-only -- cannot refuse.
#[tauri::command]
pub fn list_plugins(
    plugins: State<'_, PluginsRoot>,
    live: State<'_, LiveProviderConfig>,
) -> PluginListing {
    crate::plugins::list_plugins(&plugins.0, &live)
}

/// Flip one plugin's master switch (ADR-0161 Decision 13): a disabled
/// plugin's skills go dormant -- they stay in the settings listing with the
/// switch locked, leave the new-session seed, and are refused at the
/// invocation gate -- and its MCP servers leave the turn's effective set.
/// Component-level state is preserved untouched. Returns the fresh listing
/// -- the record stays the authority.
#[tauri::command]
pub fn set_plugin_enabled(
    plugins: State<'_, PluginsRoot>,
    live: State<'_, LiveProviderConfig>,
    id: String,
    enabled: bool,
) -> Result<PluginListing, PluginError> {
    crate::plugins::set_plugin_enabled(&plugins.0, &id, enabled, &live)
}

/// Preview a local plugin source before installing (ADR-0161 Decision 9): a
/// pure-skills directory or either manifest layout (issue #1755). The consent
/// dialog lists the skills that will install, those that will be skipped
/// (with the reason), the components the layout declares but this build does
/// not import, and any same-name conflict. No writes.
#[tauri::command]
pub fn preview_plugin_local_dir(source_dir: String) -> Result<PluginPreview, PluginError> {
    crate::plugins::preview_local_dir(std::path::Path::new(&source_dir))
}

/// Install a local plugin source as one plugin (ADR-0161 Decisions 3/7/8): a
/// pure-skills directory or either manifest layout (issue #1755) --
/// whole-package copy, staging validated before the record write. The
/// user-confirmed name seeds the slug; a slug conflict, invalid name, or
/// malformed manifest is a typed refusal the dialog renders.
#[tauri::command]
pub fn install_plugin_local_dir(
    plugins: State<'_, PluginsRoot>,
    live: State<'_, crate::provider::live_config::LiveProviderConfig>,
    source_dir: String,
    name: String,
    env_reads: Vec<PluginMcpHostRead>,
) -> Result<InstallReport, PluginError> {
    crate::plugins::install_local_dir(
        &plugins.0,
        std::path::Path::new(&source_dir),
        Some(&name),
        &live,
        &env_reads,
    )
}

/// Preview a public GitHub repository source (issue #1756): the repository
/// (or a subdirectory / ref inside it) is fetched to a temporary directory and
/// scanned through the same consent pipeline as a local folder. Async so the
/// blocking fetch runs off the main thread.
#[tauri::command]
pub async fn preview_plugin_github(
    url: String,
    git_ref: String,
    subdir: String,
) -> Result<PluginPreview, PluginError> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::plugins::preview_github(&url, &git_ref, &subdir)
    })
    .await
    .map_err(|e| PluginError::FileFailure(format!("GitHub preview task failed: {e}")))?
}

/// Install a public GitHub repository source as one plugin (issue #1756).
/// The record stores the repository coordinates plus the resolved commit SHA;
/// the temporary extraction directory never lands in it.
#[tauri::command]
pub async fn install_plugin_github(
    plugins: State<'_, PluginsRoot>,
    live: State<'_, crate::provider::live_config::LiveProviderConfig>,
    url: String,
    git_ref: String,
    subdir: String,
    name: String,
    env_reads: Vec<PluginMcpHostRead>,
) -> Result<InstallReport, PluginError> {
    let root = plugins.0.clone();
    let live = live.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        crate::plugins::install_github(
            &root,
            &url,
            &git_ref,
            &subdir,
            Some(&name),
            &live,
            &env_reads,
        )
    })
    .await
    .map_err(|e| PluginError::FileFailure(format!("GitHub install task failed: {e}")))?
}

/// Re-fetch one installed plugin's source and report whether it changed
/// (ADR-0161 Decision 11, issue #1759). Read-only: the active version keeps
/// working when the source is unreachable. Async so a GitHub fetch runs off
/// the main thread.
#[tauri::command]
pub async fn check_plugin_update(
    plugins: State<'_, PluginsRoot>,
    id: String,
) -> Result<PluginUpdateCheck, PluginError> {
    let root = plugins.0.clone();
    tauri::async_runtime::spawn_blocking(move || crate::plugins::check_update(&root, &id))
        .await
        .map_err(|e| PluginError::FileFailure(format!("plugin update check task failed: {e}")))?
}

/// Apply a previewed plugin update (ADR-0161 Decision 11, issue #1759).
/// `expected_digest` pins the previewed candidate; `consented` records the
/// user's review of the capability-surface diff. Neither a moved source nor a
/// missing consent switches the active version.
#[tauri::command]
pub async fn update_plugin(
    plugins: State<'_, PluginsRoot>,
    live: State<'_, LiveProviderConfig>,
    id: String,
    expected_digest: String,
    consented: bool,
    env_reads: Vec<PluginMcpHostRead>,
) -> Result<PluginUpdateOutcome, PluginError> {
    let root = plugins.0.clone();
    let live = live.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        crate::plugins::update_plugin(&root, &id, &expected_digest, consented, &env_reads, &live)
    })
    .await
    .map_err(|e| PluginError::FileFailure(format!("plugin update task failed: {e}")))?
}

/// Switch one plugin back to its retained previous version (ADR-0161
/// Decision 11, issue #1759). The retained directory stays on disk; the
/// `previous` slot then holds the version rolled away from.
#[tauri::command]
pub fn rollback_plugin(
    plugins: State<'_, PluginsRoot>,
    live: State<'_, LiveProviderConfig>,
    id: String,
) -> Result<PluginListing, PluginError> {
    crate::plugins::rollback_plugin(&plugins.0, &id, &live)
}

/// Hard-delete one plugin (ADR-0161 Decision 12, issue #1760): its directory,
/// its record-owned MCP entries, and their keychain credentials. The record
/// entry is removed last, so a failure leaves the plugin listed and a retry
/// resumes the cleanup. Returns the fresh listing.
#[tauri::command]
pub fn uninstall_plugin(
    plugins: State<'_, PluginsRoot>,
    live: State<'_, LiveProviderConfig>,
    id: String,
) -> Result<PluginListing, PluginError> {
    crate::plugins::uninstall_plugin(&plugins.0, &id, &live)
}

/// Repair one plugin (issue #1761): reconcile its record-owned MCP servers
/// from their retained configs, and re-materialize the recorded source when
/// the active version directory is unreadable. Async so a GitHub re-fetch
/// runs off the main thread.
#[tauri::command]
pub async fn repair_plugin(
    plugins: State<'_, PluginsRoot>,
    live: State<'_, LiveProviderConfig>,
    id: String,
) -> Result<PluginListing, PluginError> {
    let root = plugins.0.clone();
    let live = live.inner().clone();
    tauri::async_runtime::spawn_blocking(move || crate::plugins::repair_plugin(&root, &id, &live))
        .await
        .map_err(|e| PluginError::FileFailure(format!("plugin repair task failed: {e}")))?
}

/// Back up the install record and start over (issue #1761): `installed.json`
/// moves to `installed.json.bak` and an empty record is written. Plugin
/// directories and MCP entries / credentials cannot be attributed once the
/// record is gone; the settings page states that.
#[tauri::command]
pub fn reset_plugin_record(
    plugins: State<'_, PluginsRoot>,
    live: State<'_, LiveProviderConfig>,
) -> Result<PluginListing, PluginError> {
    crate::plugins::reset_record(&plugins.0, &live)
}

/// Replace an installed plugin from a local folder (issue #1761): same record
/// id, slug, display name, enable state, and component switches; the new
/// source's components and MCP servers replace the old ones.
#[tauri::command]
pub fn reinstall_plugin_local_dir(
    plugins: State<'_, PluginsRoot>,
    live: State<'_, LiveProviderConfig>,
    id: String,
    source_dir: String,
    env_reads: Vec<PluginMcpHostRead>,
) -> Result<InstallReport, PluginError> {
    crate::plugins::reinstall_local_dir(
        &plugins.0,
        &id,
        std::path::Path::new(&source_dir),
        &live,
        &env_reads,
    )
}

/// Replace an installed plugin from a public GitHub repository (issue #1761).
#[tauri::command]
pub async fn reinstall_plugin_github(
    plugins: State<'_, PluginsRoot>,
    live: State<'_, LiveProviderConfig>,
    id: String,
    url: String,
    git_ref: String,
    subdir: String,
    env_reads: Vec<PluginMcpHostRead>,
) -> Result<InstallReport, PluginError> {
    let root = plugins.0.clone();
    let live = live.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        crate::plugins::reinstall_github(&root, &id, &url, &git_ref, &subdir, &live, &env_reads)
    })
    .await
    .map_err(|e| PluginError::FileFailure(format!("plugin reinstall task failed: {e}")))?
}

/// Set one skill's machine-level enablement (issue #961, ADR-0118 Decision
/// 2): the app-config disabled-name set is the single axis. Disabled =
/// dormant (out of the new-session seed, grayed in the settings pane; the
/// directory stays). Returns the updated FULL app-config (the frontend-sync
/// contract, the agent-definitions precedent).
#[tauri::command]
pub fn set_skill_enabled(
    live: State<'_, LiveProviderConfig>,
    id: String,
    enabled: bool,
) -> Result<crate::app_config::AppConfig, crate::skills::SkillError> {
    live.set_skill_enabled(&id, enabled)
        .map_err(|e| crate::skills::SkillError::FsFailure(e.to_string()))
}

/// Delete a skill from the registry (issue #362). A `local` skill's directory
/// is removed with all its contents; a `linked` skill's LINK is removed
/// without touching the external source directory. The delete is composite
/// with a stale-disabled-entry drop, so a same-name rebirth after the delete
/// lands enabled (issue #961).
#[tauri::command]
pub fn delete_skill(
    root: State<'_, SkillsRoot>,
    live: State<'_, LiveProviderConfig>,
    id: String,
) -> Result<(), SkillError> {
    live.delete_skill(&root.0, &id)
}

/// The skills registry root as an absolute path string, for the detail
/// dialog's SKILL.md path bar (issue #1033): a `local` row's bar shows
/// `<root>/<name>/SKILL.md` and opens the file in the OS default editor.
/// The backend is the path authority (the sessions_dir resolve posture) --
/// the frontend never re-derives app-data layout. Always non-null -- the
/// root is resolved at setup, mirroring `get_agents_dir`.
#[tauri::command]
pub fn get_skills_dir(root: State<'_, SkillsRoot>) -> Result<String, String> {
    Ok(root.0.to_string_lossy().into_owned())
}

// The agent-definitions commands (issue #932, ADR-0117) are thin shells:
// every composite -- the read-merge, the create-lands-enabled pair, the
// rename carry, the delete stale-entry drop -- lives on LiveProviderConfig
// (the cli_tools precedent: the config layer is the
// testable seam, and Tauri commands are not).

/// List the agent-definitions registry (issue #932): the scan merged with
/// the enablement set, the builtin mark, and the skill-mark partition.
/// Read-only -- cannot refuse.
#[tauri::command]
pub fn list_agents(
    agents_root: State<'_, crate::agents::AgentsRoot>,
    skills_root: State<'_, SkillsRoot>,
    plugins_root: State<'_, PluginsRoot>,
    live: State<'_, LiveProviderConfig>,
) -> crate::agents::AgentListing {
    live.list_agents(&agents_root.0, &skills_root.0, &plugins_root.0)
}

/// The agents-definitions registry root as an absolute path string, for the
/// settings pane's reveal-in-folder affordance. The backend is the path
/// authority (the sessions_dir resolve posture) -- the frontend never
/// re-derives app-data layout. Always non-null -- the root is resolved at
/// setup, mirroring `get_sessions_dir`.
#[tauri::command]
pub fn get_agents_dir(agents_root: State<'_, crate::agents::AgentsRoot>) -> Result<String, String> {
    Ok(agents_root.0.to_string_lossy().into_owned())
}

/// Mint a new user agent definition (issue #932): a fresh mint lands
/// ENABLED (the explicit create is explicit intent). Returns the entry read
/// back from disk.
#[tauri::command]
pub fn create_agent(
    agents_root: State<'_, crate::agents::AgentsRoot>,
    skills_root: State<'_, SkillsRoot>,
    plugins_root: State<'_, PluginsRoot>,
    live: State<'_, LiveProviderConfig>,
    name: String,
    description: String,
    preamble: String,
) -> Result<crate::agents::AgentEntry, crate::agents::AgentError> {
    live.create_agent(
        &agents_root.0,
        &skills_root.0,
        &plugins_root.0,
        &name,
        &description,
        &preamble,
    )
}

/// Rewrite one user/builtin agent definition (issue #932): a rename carries
/// the enablement entry with it. Returns the entry for the written
/// definition (read back, or derived from the written payload on a
/// transient read-back failure).
#[tauri::command]
pub fn update_agent(
    agents_root: State<'_, crate::agents::AgentsRoot>,
    skills_root: State<'_, SkillsRoot>,
    plugins_root: State<'_, PluginsRoot>,
    live: State<'_, LiveProviderConfig>,
    name: String,
    update: crate::agents::AgentUpdate,
) -> Result<crate::agents::AgentEntry, crate::agents::AgentError> {
    live.update_agent(
        &agents_root.0,
        &skills_root.0,
        &plugins_root.0,
        &name,
        update,
    )
}

/// Delete one agent definition file (issue #932): a user file is removed, a
/// linked definition's LINK is removed, a materialized builtin is refused.
/// The stale enablement entry drops best-effort. Returns the updated full
/// app-config (the ADR-0109 Decision 9 sync contract).
#[tauri::command]
pub fn delete_agent(
    agents_root: State<'_, crate::agents::AgentsRoot>,
    live: State<'_, LiveProviderConfig>,
    name: String,
) -> Result<crate::app_config::AppConfig, crate::agents::AgentError> {
    live.delete_agent(&agents_root.0, &name)
}

/// Set one agent definition's machine-level enablement (issue #932,
/// ADR-0117 Decision 2): the app-config name set is the single axis.
/// Returns the updated FULL app-config (the frontend-sync contract).
#[tauri::command]
pub fn set_agent_enabled(
    live: State<'_, LiveProviderConfig>,
    name: String,
    enabled: bool,
) -> Result<crate::app_config::AppConfig, crate::agents::AgentError> {
    live.set_agent_enabled(&name, enabled)
        .map_err(|e| crate::agents::AgentError::FsFailure(e.to_string()))
}

/// Discover external skill sources for the import dialog (issue #367,
/// ADR-0086). Resolves the standard agent skill libraries -- Claude Code
/// (`~/.claude/skills`), Codex CLI (`~/.codex/skills`) -- off the Tauri
/// home-dir path, appends the user-supplied `custom_paths` (each an absolute
/// OS path the frontend collected via the directory picker), and projects the
/// union through [`discover_skill_sources`]. A source that does not exist is
/// dropped silently (the "show only if it exists" rule, issue #367); each
/// surviving source's resident skills are classified `importable` / `already_exists` /
/// `invalid` against the CURRENT registry name set (a snapshot taken fresh per
/// call so a create / delete between calls is reflected). Read-only -- never
/// refuses.
#[tauri::command]
pub fn list_skill_sources(
    app: tauri::AppHandle,
    root: State<'_, SkillsRoot>,
    custom_paths: Vec<String>,
) -> Vec<SkillSource> {
    // The existing-name snapshot is read once per call so a create / delete
    // that lands between this call and the subsequent `import_skills` is
    // reflected (import re-checks at commit too -- the snapshot is for the
    // dialog's PREVIEW only, never an authority).
    let existing: std::collections::HashSet<String> = crate::skills::registry::list_skills(&root.0)
        .skills
        .iter()
        // Discovery classifies an external source directory by its SPEC name
        // (the import's filesystem identity), so this set stays the spec-name
        // space even though runtime consumers key on `id`.
        .map(|s| s.name.clone())
        .collect();
    let candidates = build_skill_source_candidates(&app, &custom_paths);
    discover_skill_sources(&candidates, &existing)
}

/// Import a batch of skills into the registry (issue #367, ADR-0086). Each
/// item is an absolute source directory; `mode` is shared across the batch
/// (the dialog's bottom dropdown). The result parallels the input so a
/// per-item failure never aborts the rest -- the frontend folds each `Failed`
/// through `fmtError` and invalidates the skills query once for the whole
/// batch. Each item is re-validated + name-re-checked at commit time (no
/// cached discovery status crosses the wire). Every `Imported` outcome is
/// additionally composite with a stale-disabled-entry clear, so a same-name
/// rebirth via import lands enabled (issue #961, ADR-0118 Decision 2).
#[tauri::command]
pub fn import_skills(
    root: State<'_, SkillsRoot>,
    live: State<'_, LiveProviderConfig>,
    items: Vec<ImportItem>,
    mode: ImportMode,
) -> Vec<ImportOutcome> {
    let outcomes = import_skills_impl(&root.0, &items, mode);
    // Lands-enabled, best-effort per item: a failed clear degrades with a
    // warn (the import itself landed).
    for outcome in &outcomes {
        if let ImportOutcome::Imported(entry) = outcome {
            if let Err(e) = live.set_skill_enabled(&entry.id, true) {
                log::warn!(
                    "imported skill `{}` but failed to clear a stale disabled entry \
                     (flip the switch in the Skills pane): {e}",
                    entry.name
                );
            }
        }
    }
    outcomes
}

/// Build the candidate source list for discovery (issue #367). The two
/// standard agent skill libraries live under the home dir; each `custom_paths`
/// entry is appended as its own candidate (id = path string for stable
/// expand/collapse state across re-discoveries, label = the directory's file
/// name so the row reads naturally). Duplicates are harmless -- discovery
/// filters by existence + the frontend keys off the id.
fn build_skill_source_candidates(
    app: &tauri::AppHandle,
    custom_paths: &[String],
) -> Vec<SkillSourceCandidate> {
    let mut candidates = Vec::new();
    let home = app.path().home_dir().ok();
    if let Some(home) = home.as_deref() {
        candidates.push(SkillSourceCandidate {
            id: "claude-code".into(),
            label: "Claude Code".into(),
            path: home.join(".claude").join("skills"),
        });
        candidates.push(SkillSourceCandidate {
            id: "codex-cli".into(),
            label: "Codex CLI".into(),
            path: home.join(".codex").join("skills"),
        });
        // Codex nests built-in system skills under `~/.codex/skills/.system/`.
        // The parent `skills/` dir holds user-installed skills as direct
        // children; `.system` is a hidden directory that
        // `scan_source_children` skips, so the two tiers surface as independent
        // sources in the import dialog (issue #418).
        candidates.push(SkillSourceCandidate {
            id: "codex-cli-system".into(),
            label: "Codex CLI (system)".into(),
            path: home.join(".codex").join("skills").join(".system"),
        });
    }
    for raw in custom_paths {
        let path = std::path::PathBuf::from(raw);
        let label = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| raw.clone());
        candidates.push(SkillSourceCandidate {
            id: raw.clone(),
            label,
            path,
        });
    }
    candidates
}

/// The tray-ready handshake (issue #1142): the frontend calls this once
/// its tray listeners are registered (cold start + each webview reload).
/// The backend replays the single session action, if any, that was
/// clicked before that point -- the pre-registration window otherwise
/// loses it without a trace (`app.emit` returns `Ok` with zero
/// listeners). Desktop-only, like the tray surface itself.
#[cfg(desktop)]
#[tauri::command]
pub fn tray_ready(app: tauri::AppHandle, readiness: State<'_, crate::tray::TrayReadiness>) {
    if let Some(action) = readiness.mark_ready() {
        crate::tray::emit_session_action(&app, &action);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::store::UNKNOWN_SESSION;
    use crate::CancelToken;

    // ADR-0124 (issue #1087): the artifact presentation commands -- exists
    // degrades honestly, the md read is extension-pinned and size-capped.
    #[test]
    fn artifact_exists_reports_file_presence() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pdf = dir.path().join("report.pdf");
        std::fs::write(&pdf, "x").expect("write");
        assert!(artifact_exists(pdf.to_string_lossy().into_owned()));
        // Deleted / moved -> false, never an error (the card degrades).
        assert!(!artifact_exists(
            dir.path().join("gone.pdf").to_string_lossy().into_owned()
        ));
    }

    #[test]
    fn read_artifact_text_serves_md_and_refuses_other_extensions() {
        let dir = tempfile::tempdir().expect("tempdir");
        let md = dir.path().join("notes.md");
        std::fs::write(&md, "# notes").expect("write");
        assert_eq!(
            read_artifact_text(md.to_string_lossy().into_owned()).expect("md reads"),
            "# notes"
        );
        let html = dir.path().join("page.html");
        std::fs::write(&html, "<html/>").expect("write");
        assert!(
            read_artifact_text(html.to_string_lossy().into_owned()).is_err(),
            "non-md artifacts never read as text"
        );
        assert!(
            read_artifact_text(dir.path().join("missing.md").to_string_lossy().into_owned())
                .is_err()
        );
    }

    #[test]
    fn read_artifact_text_refuses_past_the_size_cap() {
        let dir = tempfile::tempdir().expect("tempdir");
        let md = dir.path().join("big.md");
        // One byte over the cap: len() > cap refuses.
        let oversized = vec![b'#'; ARTIFACT_TEXT_MAX_BYTES as usize + 1];
        std::fs::write(&md, &oversized).expect("write");
        assert!(
            read_artifact_text(md.to_string_lossy().into_owned()).is_err(),
            "an oversized artifact refuses rather than materializing"
        );
    }

    /// The cap's boundary is inclusive (#1090): a report of exactly the
    /// cap reads whole (the check is `>`, not `>=`); and an md whose bytes
    /// are not UTF-8 refuses rather than serving a lossy read.
    #[test]
    fn read_artifact_text_accepts_exactly_the_cap_and_refuses_non_utf8() {
        let dir = tempfile::tempdir().expect("tempdir");
        let at_cap = dir.path().join("at_cap.md");
        std::fs::write(&at_cap, vec![b'#'; ARTIFACT_TEXT_MAX_BYTES as usize]).expect("write");
        assert_eq!(
            read_artifact_text(at_cap.to_string_lossy().into_owned())
                .expect("an at-cap artifact reads")
                .len(),
            ARTIFACT_TEXT_MAX_BYTES as usize,
            "exactly at the cap is in bounds"
        );
        let binary = dir.path().join("binary.md");
        std::fs::write(&binary, [0xFF, 0xFE, 0x00]).expect("write");
        assert!(
            read_artifact_text(binary.to_string_lossy().into_owned()).is_err(),
            "non-UTF-8 bytes refuse rather than lossy-read"
        );
    }

    /// The export write lane (#1093): bytes land verbatim at the user-picked
    /// path, and an impossible destination errors naming the lane (the
    /// frontend surfaces the failure; this end only refuses).
    #[test]
    fn write_export_file_lands_bytes_verbatim() {
        let dir = tempfile::tempdir().expect("tempdir");
        let out = dir.path().join("chart.svg");
        let payload = vec![b'<', b's', b'v', b'g', b'>'];
        write_export_file(out.to_string_lossy().into_owned(), payload.clone())
            .expect("the picked path writes");
        assert_eq!(
            std::fs::read(&out).expect("read back"),
            payload,
            "the export payload lands byte-for-byte"
        );
    }

    #[test]
    fn write_export_file_errors_on_missing_parent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("no-such-dir").join("chart.png");
        let err = write_export_file(missing.to_string_lossy().into_owned(), vec![1, 2, 3])
            .expect_err("a missing parent refuses");
        assert!(
            err.contains("cannot write export"),
            "the error names the lane: {err}"
        );
    }

    // Issue #1477: the register command's validation face as a plain
    // helper -- the refusal arms the State-taking command could never pin.
    #[test]
    fn validated_registration_refuses_a_missing_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let err = validated_registration(dir.path().join("gone").to_str().expect("utf-8"), None)
            .expect_err("a missing path refuses");
        assert!(
            err.starts_with("workspace directory unavailable"),
            "the refusal names the unavailable directory: {err}"
        );
    }

    #[test]
    fn validated_registration_refuses_a_file_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("file.txt");
        std::fs::write(&file, "x").expect("write");
        let err = validated_registration(file.to_str().expect("utf-8"), None)
            .expect_err("a file path never registers");
        assert!(
            err.starts_with("not a directory"),
            "the refusal names the non-directory: {err}"
        );
    }

    #[test]
    fn validated_registration_trims_the_title_and_blanks_fall_to_none() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_str().expect("utf-8");
        let (canonical, title) = validated_registration(root, Some("  named  "))
            .expect("an existing directory with a valid title validates");
        assert!(canonical.is_dir());
        assert_eq!(title, Some("named"), "the title lands trimmed");
        let (_, blank) = validated_registration(root, Some("   "))
            .expect("a blank title is legal on the register path");
        assert_eq!(blank, None, "the label falls back to the directory tail");
    }

    #[test]
    fn validated_registration_faces_the_full_name_guard() {
        let dir = tempfile::tempdir().expect("tempdir");
        let err = validated_registration(dir.path().to_str().expect("utf-8"), Some("a/b"))
            .expect_err("an illegal title refuses through the backend guard");
        assert_eq!(
            err,
            "workspace name contains a path-illegal or control character"
        );
    }

    /// The save-as copy lane (#1317): the manifest entry lands verbatim at
    /// the user-picked path, and a missing source errors naming the lane.
    #[test]
    fn copy_artifact_file_lands_bytes_verbatim() {
        let dir = tempfile::tempdir().expect("tempdir");
        let src = dir.path().join("report.html");
        let payload = b"<html><body>report</body></html>".to_vec();
        std::fs::write(&src, &payload).expect("write");
        let dest = dir.path().join("copy.html");
        copy_artifact_file(
            src.to_string_lossy().into_owned(),
            dest.to_string_lossy().into_owned(),
        )
        .expect("the picked path receives the copy");
        assert_eq!(
            std::fs::read(&dest).expect("read back"),
            payload,
            "the copy lands byte-for-byte"
        );
    }

    #[test]
    fn copy_artifact_file_errors_on_missing_source() {
        let dir = tempfile::tempdir().expect("tempdir");
        let err = copy_artifact_file(
            dir.path().join("gone.md").to_string_lossy().into_owned(),
            dir.path().join("out.md").to_string_lossy().into_owned(),
        )
        .expect_err("a missing source refuses");
        assert!(
            err.contains("cannot copy artifact"),
            "the error names the lane: {err}"
        );
    }

    // ADR-0127 (issue #1174): the sidecar key guard. A recipe under the managed
    // root resolves to its {uuid} directory name; anything else refuses with
    // the StoreCommandError::IoFailure convention the other store commands use.
    #[test]
    fn session_dir_uuid_under_root_resolves_the_uuid_directory() {
        let root = tempfile::tempdir().expect("tempdir");
        let recipe_path = root.path().join("abc-123").join("recipe.json");
        std::fs::create_dir_all(recipe_path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&recipe_path, "").expect("write");
        let uuid = session_dir_uuid_under_root(root.path(), &recipe_path.to_string_lossy())
            .expect("under-root recipe resolves");
        assert_eq!(uuid, "abc-123");
        // Whitespace is trimmed, mirroring delete_session's input posture.
        assert_eq!(
            session_dir_uuid_under_root(
                root.path(),
                &format!("  {}  ", recipe_path.to_string_lossy())
            )
            .expect("trimmed path resolves"),
            "abc-123"
        );
    }

    #[test]
    fn session_dir_uuid_under_root_refuses_paths_outside_the_root() {
        let root = tempfile::tempdir().expect("tempdir");
        let outside = tempfile::tempdir().expect("tempdir");
        let recipe_path = outside.path().join("abc-123").join("recipe.json");
        std::fs::create_dir_all(recipe_path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&recipe_path, "").expect("write");
        let err = session_dir_uuid_under_root(root.path(), &recipe_path.to_string_lossy())
            .expect_err("an outside-root recipe refuses");
        assert!(
            matches!(err, StoreCommandError::IoFailure(_)),
            "typed as the store-command IO lane: {err:?}"
        );
        assert!(
            err.to_string()
                .contains("not under the managed sessions root"),
            "the error names the guard: {err}"
        );
        // A blank path is a caller bug, refused the same way.
        assert!(session_dir_uuid_under_root(root.path(), "  ").is_err());
    }

    #[test]
    fn session_dir_uuid_under_root_refuses_unresolvable_paths() {
        // The canonicalize-Err arm is the line that keeps a `root/..`
        // spelling from degrading to a lexical starts_with (which would
        // pass such a prefix): an in-root ghost and a root-escape spelling
        // both refuse with the typed IO lane rather than resolve lexically.
        let root = tempfile::tempdir().expect("tempdir");
        let ghost = root.path().join("ghost").join("recipe.json");
        for path in [
            ghost.to_string_lossy().into_owned(),
            format!("{}/../../elsewhere/recipe.json", root.path().display()),
        ] {
            let err = session_dir_uuid_under_root(root.path(), &path)
                .expect_err("an unresolvable path refuses");
            assert!(
                matches!(err, StoreCommandError::IoFailure(_)),
                "typed as the store-command IO lane: {err:?}"
            );
        }
    }

    // ADR-0127 Decision 4 wiring (review Important 1): the seam is what
    // open_recipe calls after a successful bind -- pinned here so deleting the
    // call can never again pass silently.
    #[test]
    fn unarchive_after_open_removes_archived_membership_under_the_root() {
        let root = tempfile::tempdir().expect("tempdir");
        let recipe_path = root.path().join("arch-1").join("recipe.json");
        std::fs::create_dir_all(recipe_path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&recipe_path, "").expect("write");
        std::fs::create_dir_all(root.path().join("pin-1")).expect("mkdir pin-1");
        std::fs::write(
            root.path()
                .join(crate::persistence::organization::SIDECAR_NAME),
            r#"{"format":1,"pinned":["pin-1"],"archived":["arch-1"]}"#,
        )
        .expect("write sidecar");
        unarchive_after_open(root.path(), &recipe_path);
        let sidecar = std::fs::read_to_string(
            root.path()
                .join(crate::persistence::organization::SIDECAR_NAME),
        )
        .expect("read sidecar");
        assert!(
            sidecar.contains("\"pin-1\""),
            "the unrelated pin is undisturbed: {sidecar}"
        );
        assert!(
            !sidecar.contains("arch-1"),
            "the archived membership is dropped: {sidecar}"
        );
    }

    #[test]
    fn unarchive_after_open_skips_out_of_root_recipes_and_non_members() {
        // An out-of-root recipe whose parent name collides with an archived
        // managed session's uuid must not cross-unarchive it; a non-member
        // under the root writes nothing at all.
        let managed = tempfile::tempdir().expect("tempdir");
        let elsewhere = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(managed.path().join("arch-1")).expect("mkdir managed");
        std::fs::write(
            managed
                .path()
                .join(crate::persistence::organization::SIDECAR_NAME),
            r#"{"format":1,"pinned":[],"archived":["arch-1"]}"#,
        )
        .expect("write sidecar");
        let foreign = elsewhere.path().join("arch-1").join("recipe.json");
        std::fs::create_dir_all(foreign.parent().expect("parent")).expect("mkdir foreign");
        std::fs::write(&foreign, "").expect("write foreign");
        unarchive_after_open(managed.path(), &foreign);
        let sidecar = std::fs::read_to_string(
            managed
                .path()
                .join(crate::persistence::organization::SIDECAR_NAME),
        )
        .expect("read sidecar");
        assert!(
            sidecar.contains("arch-1"),
            "no cross-root unarchive on a uuid collision: {sidecar}"
        );
        let quiet = tempfile::tempdir().expect("tempdir");
        let recipe_path = quiet.path().join("plain").join("recipe.json");
        std::fs::create_dir_all(recipe_path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&recipe_path, "").expect("write");
        unarchive_after_open(quiet.path(), &recipe_path);
        assert!(
            !quiet
                .path()
                .join(crate::persistence::organization::SIDECAR_NAME)
                .exists(),
            "an idempotent no-op never creates the sidecar"
        );
    }

    // --- default runtime startup resolution (issue #569, ADR-0098 D2/D3) ----

    /// A detected-fn keyed by adapter id: the pure-seam stand-in for the PATH
    /// scan, so the resolution tests never touch process-global state.
    fn detected_ids<'a>(ids: &'a [&'a str]) -> impl Fn(&AdapterSpec) -> bool + 'a {
        move |spec| ids.contains(&spec.id.as_str())
    }

    /// A draft fixture (issue #1341): a valid single-token command + name.
    fn valid_draft() -> UserAdapterDraft {
        UserAdapterDraft {
            name: "My CLI".to_string(),
            command: "my-cli".to_string(),
            args: vec!["--acp".to_string()],
            env: Default::default(),
        }
    }

    /// The backend boundary of the form's gating (issue #1341): an empty
    /// name or a multi-token command rejects at the IPC backstop.
    #[test]
    fn user_adapter_draft_validation_rejects_empty_name_and_multi_token_commands() {
        assert!(validate_user_adapter_draft(&valid_draft()).is_ok());
        let mut spaced = valid_draft();
        spaced.command = "my cli".into();
        assert!(validate_user_adapter_draft(&spaced).is_err());
        let mut quoted = valid_draft();
        quoted.command = "\"my-cli\"".into();
        assert!(validate_user_adapter_draft(&quoted).is_err());
        let mut nameless = valid_draft();
        nameless.name = "   ".into();
        assert!(validate_user_adapter_draft(&nameless).is_err());
    }

    /// Issue #1341: deleting a user row a `default_runtime` names degrades
    /// the start to built-in through the existing resolution (the config
    /// value rides unchanged -- never rewritten), and recreating the same
    /// id restores it.
    #[test]
    fn deleting_a_referenced_user_adapter_degrades_and_readding_restores() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = UserAdapterStore::new(dir.path().join("user-adapters.json"));
        let seed = |user: &UserAdapterStore| {
            user.mutate(|rows| {
                rows.push(user_row_fixture("user:deadbeef", "beta-cli", true));
                Ok(())
            })
            .expect("seed row");
        };
        seed(&user);
        let default = DefaultRuntime::External("user:deadbeef".into());
        let with_row = resolve_default_runtime(
            &default,
            &merged_adapters(&user),
            detected_ids(&["user:deadbeef"]),
        );
        assert_eq!(
            with_row.map(|spec| spec.id.as_str().to_string()),
            Some("user:deadbeef".to_string()),
            "a detected user row serves as the default runtime"
        );
        user.mutate(|rows| {
            rows.retain(|r| r.id != "user:deadbeef");
            Ok(())
        })
        .expect("delete row");
        assert!(
            resolve_default_runtime(
                &default,
                &merged_adapters(&user),
                detected_ids(&["user:deadbeef"])
            )
            .is_none(),
            "the deleted default degrades to built-in while the field stays as written"
        );
        seed(&user);
        assert!(
            resolve_default_runtime(
                &default,
                &merged_adapters(&user),
                detected_ids(&["user:deadbeef"])
            )
            .is_some(),
            "recreating the same id restores the default"
        );
    }

    /// Issue #1341: the delete command frees the deleted row's catalog-cache
    /// entry and ONLY that entry -- the command-level wiring (a store-level
    /// remove alone does not prove the two travel together).
    #[test]
    fn delete_user_adapter_frees_exactly_the_deleted_catalog_entry() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = UserAdapterStore::new(dir.path().join("user-adapters.json"));
        let catalog = AdapterCatalogStore::new(
            dir.path()
                .join(crate::runtime::acp::catalog_store::CATALOGS_FILE_NAME),
        );
        user.mutate(|rows| {
            rows.push(user_row_fixture("user:deadbeef", "beta-cli", true));
            Ok(())
        })
        .expect("seed row");
        let entry = AdapterCatalogEntry {
            probe_kind: crate::runtime::acp::catalog_store::ProbeKind::CodexAppServer,
            outcome: CachedOutcome::CodexAppServer { models: Vec::new() },
            probed_at_millis: now_millis(),
        };
        catalog.store_entry("user:deadbeef", entry.clone());
        catalog.store_entry("user:11111111", entry);

        delete_user_adapter_impl(&user, &catalog, "user:deadbeef").expect("delete");

        assert!(user.list().expect("list").is_empty());
        let catalogs = catalog.load();
        assert!(
            !catalogs.contains_key("user:deadbeef"),
            "the deleted id's cache entry is gone"
        );
        assert!(
            catalogs.contains_key("user:11111111"),
            "the sibling entry stays"
        );

        // An unknown id refuses and touches neither store.
        let err = delete_user_adapter_impl(&user, &catalog, "user:nosuch").expect_err("unknown id");
        assert!(err.contains("unknown user adapter id"), "{err}");
        assert!(
            catalog.load().contains_key("user:11111111"),
            "a refused delete leaves the cache untouched"
        );
    }

    /// A user-registry row fixture (issue #1341) -- the command is a bare
    /// name so the PATH scan decides detection, matching the fixture binary's
    /// shape in the wiring suites.
    fn user_row_fixture(id: &str, name: &str, enabled: bool) -> UserAdapterRow {
        UserAdapterRow {
            id: id.to_string(),
            name: name.to_string(),
            command: "acp-fake-cli".to_string(),
            args: vec!["--acp".to_string()],
            env: Default::default(),
            enabled,
            stream_format: StreamFormat::Acp,
        }
    }

    /// Issue #1341: user-defined rows merge into the picker projection in
    /// the shared alphabetical display order, and `enabled: false` keeps a
    /// row out of the picker while staying resolvable (sessions / defaults
    /// that already name it keep working).
    #[test]
    fn user_rows_merge_into_the_picker_in_display_order() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = UserAdapterStore::new(dir.path().join("user-adapters.json"));
        user.mutate(|rows| {
            rows.push(user_row_fixture("user:aaaaaaaa", "zeta-cli", true));
            rows.push(user_row_fixture("user:bbbbbbbb", "alpha-cli", true));
            rows.push(user_row_fixture("user:cccccccc", "hidden-cli", false));
            Ok(())
        })
        .expect("seed user rows");
        let entries = scan_adapters(&user);
        let names: Vec<&str> = entries.iter().map(|e| e.display_name.as_str()).collect();
        assert!(
            !names.contains(&"hidden-cli"),
            "disabled rows stay out of the picker"
        );
        let mut expected: Vec<&str> = v1_adapters()
            .iter()
            .map(|s| s.display_name.as_str())
            .chain(["alpha-cli", "zeta-cli"])
            .collect();
        expected.sort();
        assert_eq!(
            names, expected,
            "built-ins and user rows share one alphabetical order"
        );
        // Resolution sees BOTH enabled and disabled user rows.
        let merged = merged_adapters(&user);
        assert!(resolve_adapter("user:aaaaaaaa", &merged).is_some());
        assert!(
            resolve_adapter("user:cccccccc", &merged).is_some(),
            "a disabled row stays resolvable"
        );
    }

    #[test]
    fn default_runtime_built_in_resolves_to_none() {
        // The fresh-install default keeps the pre-#569 start: built-in (None
        // on the handle). The detected signal is irrelevant for BuiltIn.
        assert_eq!(
            resolve_default_runtime(
                &DefaultRuntime::BuiltIn,
                v1_adapters(),
                detected_ids(&["antigravity-cli"])
            ),
            None
        );
    }

    #[test]
    fn default_runtime_detected_external_resolves_to_that_cli() {
        // A default naming a DETECTED adapter starts every session on that
        // exact CLI (issue #569 AC2).
        let spec = resolve_default_runtime(
            &DefaultRuntime::External("antigravity-cli".into()),
            v1_adapters(),
            detected_ids(&["antigravity-cli"]),
        )
        .expect("detected default resolves external");
        assert_eq!(spec.id.as_str(), "antigravity-cli");
    }

    #[test]
    fn default_runtime_undetected_degrades_field_effective_again_on_reprobe() {
        // AC3/AC4: an undetected default degrades this start to built-in;
        // re-detection (the environment restored) makes the very same config
        // value resolve external again -- the field was never rewritten.
        let default = DefaultRuntime::External("antigravity-cli".into());
        assert_eq!(
            resolve_default_runtime(&default, v1_adapters(), detected_ids(&[])),
            None,
            "undetected default degrades to built-in for this start"
        );
        let spec =
            resolve_default_runtime(&default, v1_adapters(), detected_ids(&["antigravity-cli"]))
                .expect("re-detected default resolves external again");
        assert_eq!(spec.id.as_str(), "antigravity-cli");
    }

    #[test]
    fn default_runtime_never_resolves_to_a_different_detected_cli() {
        // AC4: the default names a SPECIFIC CLI -- a missing one degrades to
        // built-in, never silently to another detected adapter (here codex is
        // detected but the default names antigravity-cli).
        assert_eq!(
            resolve_default_runtime(
                &DefaultRuntime::External("antigravity-cli".into()),
                v1_adapters(),
                detected_ids(&["codex"])
            ),
            None
        );
        // An id outside the v1 table (hand-edited config) degrades the same
        // way -- resolution is total, the config field stays as written.
        assert_eq!(
            resolve_default_runtime(
                &DefaultRuntime::External("no-such-cli".into()),
                v1_adapters(),
                detected_ids(&["antigravity-cli", "codex"])
            ),
            None
        );
        // The retired gemini-cli id is outside the table the same way: a
        // persisted default degrades to built-in even with antigravity-cli
        // detected.
        assert_eq!(
            resolve_default_runtime(
                &DefaultRuntime::External("gemini-cli".into()),
                v1_adapters(),
                detected_ids(&["antigravity-cli"])
            ),
            None
        );
    }

    // --- resume runtime continuation (issue #589, ADR-0102 D1/D4) ----------

    #[test]
    fn resume_continues_the_sessions_last_runtime() {
        // D1 segment continuation: a recorded external runtime resolves to
        // that exact CLI, and a recorded built-in runtime resumes built-in --
        // the machine-level default never overrides the session's own state.
        let spec = resume_runtime_choice(
            Some(&LastRuntime::External("antigravity-cli".into())),
            None,
            v1_adapters(),
            detected_ids(&["antigravity-cli"]),
        )
        .expect("a recorded detected runtime continues the session");
        assert_eq!(spec.id.as_str(), "antigravity-cli");
        assert_eq!(
            resume_runtime_choice(
                Some(&LastRuntime::BuiltIn),
                Some(spec.clone()),
                v1_adapters(),
                detected_ids(&["antigravity-cli"]),
            ),
            None,
            "a recorded built-in runtime resumes built-in, default ignored"
        );
    }

    #[test]
    fn resume_without_the_field_falls_back_to_the_default_runtime() {
        // Old-recipe compatibility (AC5): a pre-#589 recipe carries no
        // `last_runtime`, so the resume keeps the ADR-0098 Decision 2
        // semantics -- the RESOLVED default runtime, whatever it resolved to.
        let fallback = crate::runtime::acp::adapter::antigravity_cli();
        assert_eq!(
            resume_runtime_choice(
                None,
                Some(fallback.clone()),
                v1_adapters(),
                detected_ids(&[])
            ),
            Some(fallback),
            "no recorded runtime -> the resolved default lands verbatim"
        );
        assert_eq!(
            resume_runtime_choice(
                None,
                None,
                v1_adapters(),
                detected_ids(&["antigravity-cli"])
            ),
            None,
            "no recorded runtime + built-in default -> built-in"
        );
    }

    #[test]
    fn resume_undetected_adapter_degrades_but_never_substitutes() {
        // D4: an undetected adapter degrades THIS resume to the built-in
        // start (the persisted value itself is disk-side, untouched here);
        // re-detection makes the same recorded value resolve external again.
        // Resolution also never substitutes a different detected CLI.
        let last = LastRuntime::External("antigravity-cli".into());
        assert_eq!(
            resume_runtime_choice(Some(&last), None, v1_adapters(), detected_ids(&[])),
            None,
            "undetected runtime degrades this resume to built-in"
        );
        assert_eq!(
            resume_runtime_choice(Some(&last), None, v1_adapters(), detected_ids(&["codex"])),
            None,
            "a missing CLI never silently resumes on another detected adapter"
        );
        let spec = resume_runtime_choice(
            Some(&last),
            None,
            v1_adapters(),
            detected_ids(&["antigravity-cli"]),
        )
        .expect("re-detected runtime resolves external again");
        assert_eq!(spec.id.as_str(), "antigravity-cli");
        // An id outside the v1 table (hand-edited recipe) degrades the same
        // way -- resolution is total, the persisted field stays as written.
        assert_eq!(
            resume_runtime_choice(
                Some(&LastRuntime::External("no-such-cli".into())),
                None,
                v1_adapters(),
                detected_ids(&["antigravity-cli", "codex"])
            ),
            None
        );
        // The retired gemini-cli id resolves the same way: a persisted recipe
        // value degrades to built-in without blocking the resume.
        assert_eq!(
            resume_runtime_choice(
                Some(&LastRuntime::External("gemini-cli".into())),
                None,
                v1_adapters(),
                detected_ids(&["antigravity-cli"])
            ),
            None
        );
    }

    /// #890: the resume seam stamps the SAME id onto the reopened Session
    /// -- the kill log's session attribution on a resumed turn rides this
    /// stamp (#886), and nothing else would catch its deletion (the store's
    /// create half is pinned in session::store; this is the resume half).
    /// The closure's CALL of the seam is the accepted blind spot declared
    /// on the seam (the `apply_resumed_postures` precedent).
    #[test]
    fn resume_stamp_carries_the_sessions_id_onto_the_reopened_session() {
        let mut session = Session::with_provider_and_cancel(
            Box::new(crate::UnwiredProvider),
            Arc::new(CancelToken::new()),
            Default::default(),
        )
        .expect("a bare session wires without a store");
        assert_eq!(
            session.session_id(),
            None,
            "a store-less Session is unstamped before the resume seam runs"
        );
        let id = SessionId::parse("550e8400-e29b-41d4-a716-446655440000")
            .expect("well-formed id parses");
        stamp_resumed_identity(&mut session, &id);
        assert_eq!(
            session.session_id(),
            Some(&id),
            "the reopened Session carries the SAME id the handle knows"
        );
    }

    #[test]
    fn apply_resumed_postures_lands_the_resume_continuation_on_the_handle() {
        // The open_recipe wiring -- the command itself needs an AppHandle, so
        // the batch lives in a free function (issue #589): the stale
        // pre-resume choice is OVERWRITTEN by the resume continuation, the
        // ADR-0095 trio restores after the resets, a pre-#589 recipe falls
        // back to the resolved default, and an undetected adapter degrades
        // to the built-in start.
        let store = SessionStore::new();
        let id = store
            .create(
                Arc::new(CancelToken::new()),
                Box::new(crate::UnwiredProvider),
                Default::default(),
            )
            .expect("create session");
        let handle = store.get(&id).expect("get handle");
        let antigravity = crate::runtime::acp::adapter::antigravity_cli();

        // A stale pre-resume external choice + model -- the batch overwrites
        // both, never merges.
        handle.set_runtime_choice(Some(crate::runtime::acp::adapter::codex()));
        handle.set_external_model_config(StampedPosture::unscoped(PosturePair {
            model: Some("stale-model".into()),
            thought_level: None,
        }));

        // Continuation (D1): the recorded detected runtime replaces the
        // stale choice; the startup default is never consulted; the restored
        // trio wins over the stale model.
        apply_resumed_postures(
            &handle,
            SessionRuntimeFacts {
                last_runtime: Some(LastRuntime::External("antigravity-cli".into())),
                model: Some("fake-opus".into()),
                ..Default::default()
            },
            Some(crate::runtime::acp::adapter::codex()),
            v1_adapters(),
            detected_ids(&["antigravity-cli"]),
        );
        assert_eq!(
            handle
                .runtime_choice()
                .expect("the continuation lands")
                .id
                .as_str(),
            "antigravity-cli",
            "the recorded detected runtime overwrites the stale choice"
        );
        assert_eq!(
            handle.external_model_config().model.as_deref(),
            Some("fake-opus"),
            "the restored trio wins over the stale model"
        );

        // Pre-#589 recipe (no recorded runtime): the resolved default
        // runtime -- the ADR-0098 Decision 2 semantics.
        apply_resumed_postures(
            &handle,
            SessionRuntimeFacts::default(),
            Some(antigravity.clone()),
            v1_adapters(),
            detected_ids(&[]),
        );
        assert_eq!(
            handle
                .runtime_choice()
                .expect("the fallback lands")
                .id
                .as_str(),
            "antigravity-cli",
            "a pre-#589 recipe resumes on the resolved default"
        );

        // D4: an undetected recorded adapter degrades THIS resume to the
        // built-in start -- never to the startup default, never to another
        // detected CLI.
        apply_resumed_postures(
            &handle,
            SessionRuntimeFacts {
                last_runtime: Some(LastRuntime::External("antigravity-cli".into())),
                ..Default::default()
            },
            Some(antigravity.clone()),
            v1_adapters(),
            detected_ids(&[]),
        );
        assert!(
            handle.runtime_choice().is_none(),
            "an undetected recorded runtime degrades the resume to built-in"
        );
    }

    #[test]
    fn apply_resumed_postures_restores_the_built_in_pair_without_reading_the_backfill() {
        // ADR-0154 / ADR-0100: resume restores the session's OWN pair with
        // its endpoint scope and never consults the backfill map -- the
        // active endpoint's entry here names another model, and the restored
        // pair is still the recipe's.
        let (_dir, live) = posture_live_with_profile();
        live.set_last_model_posture(
            TEST_ENDPOINT,
            ModelPosture {
                model: Some("entry-model".into()),
                thought_level: Some("low".into()),
            },
        )
        .expect("seed the endpoint entry");
        let (_store, handle) = posture_handle();
        apply_resumed_postures(
            &handle,
            SessionRuntimeFacts {
                last_runtime: Some(LastRuntime::BuiltIn),
                model: Some("resumed-model".into()),
                thought_level: Some("high".into()),
                posture_endpoint: Some(TEST_ENDPOINT.into()),
                ..Default::default()
            },
            None,
            v1_adapters(),
            detected_ids(&[]),
        );
        assert!(
            handle.runtime_choice().is_none(),
            "a built-in segment continues built-in"
        );
        assert_eq!(
            handle.stamped_posture(),
            StampedPosture::scoped(
                PosturePair {
                    model: Some("resumed-model".into()),
                    thought_level: Some("high".into()),
                },
                TEST_ENDPOINT,
            ),
            "the session's own pair + scope come back; the endpoint entry is never read"
        );
    }

    #[test]
    fn startup_runtime_choice_reads_the_real_config_and_degrades_unknown_ids() {
        // The command-path helper through a real config file (the two cases
        // that are PATH-independent, so the test is deterministic on any
        // machine): a fresh-install config resolves to built-in regardless of
        // what is installed, and a hand-edited unknown adapter id degrades
        // without the PATH scan ever deciding anything. The
        // detected-external case is environment-bound (antigravity-cli may or may
        // not be on the dev box's PATH) and stays covered by the injected
        // seam tests above.
        let dir = tempfile::tempdir().expect("tempdir");
        let live = LiveProviderConfig::new(
            crate::provider::keychain::KeychainStore::new(),
            dir.path().join("config.json"),
        );
        let user = UserAdapterStore::new(dir.path().join("user-adapters.json"));
        assert_eq!(
            startup_runtime_choice(&live, &user),
            None,
            "fresh-install config starts built-in (AC1)"
        );
        live.set_default_runtime(DefaultRuntime::External("no-such-cli".into()))
            .expect("the store persists the value verbatim");
        assert_eq!(
            startup_runtime_choice(&live, &user),
            None,
            "an id outside the v1 table degrades to built-in at startup"
        );
        // AC3's field-unchanged clause as an observable assertion, not just
        // the &DefaultRuntime type shape: the degrade never rewrote the
        // config (ADR-0098 Decision 3).
        assert_eq!(
            live.load().default_runtime,
            DefaultRuntime::External("no-such-cli".into()),
            "resolution never rewrites the config field"
        );
    }

    // --- startup model posture backfill (issue #581, ADR-0100) ---------------

    /// A LiveProviderConfig bound to a temp-dir config path (the same fixture
    /// shape as the startup-resolution test above).
    fn posture_live() -> (tempfile::TempDir, LiveProviderConfig) {
        let dir = tempfile::tempdir().expect("tempdir");
        let live = LiveProviderConfig::new(
            crate::provider::keychain::KeychainStore::new(),
            dir.path().join("config.json"),
        );
        (dir, live)
    }

    /// `posture_live()` plus one ACTIVE profile -- the endpoint the built-in
    /// backfill keys on (ADR-0154): anthropic protocol on a fixed test base
    /// URL, unpinned.
    fn posture_live_with_profile() -> (tempfile::TempDir, LiveProviderConfig) {
        let (dir, live) = posture_live();
        let profile = crate::model::ProviderProfile {
            id: crate::model::ProfileId("__test_builtin_endpoint".into()),
            display_name: "Gateway".into(),
            protocol: Protocol::Anthropic,
            base_url: "https://gateway.example.test".into(),
            model: None,
        };
        let mut cfg = AppConfig::defaults();
        cfg.provider.active_profile = Some(profile.id.clone());
        cfg.provider.profiles.push(profile);
        live.store(cfg).expect("seed the active profile");
        (dir, live)
    }

    /// The active profile's endpoint identity on the
    /// `posture_live_with_profile` fixture: the backfill key AND the scope
    /// of a built-in pair (ADR-0154).
    const TEST_ENDPOINT: &str = "builtin:anthropic|https://gateway.example.test";

    #[test]
    fn segment_start_posture_built_in_start_reads_the_active_endpoints_entry() {
        // A built-in start (fresh install, or an external default degraded
        // for this start) reads the ACTIVE endpoint's backfill entry and
        // carries that endpoint's identity as its scope (ADR-0154). With no
        // active profile there is no endpoint to read: the empty posture,
        // unscoped (issue #581 AC3's degrade clause).
        let (_dir, live) = posture_live();
        assert_eq!(
            segment_start_posture(None, &live),
            StampedPosture::default(),
            "no active profile: no endpoint, no entry, no scope"
        );

        let (_dir, live) = posture_live_with_profile();
        // No entry yet: the empty posture, already scoped to the endpoint.
        assert_eq!(
            segment_start_posture(None, &live),
            StampedPosture {
                pair: PosturePair::default(),
                endpoint: Some(TEST_ENDPOINT.into()),
            }
        );
        // An entry on ANOTHER endpoint never leaks (per-endpoint
        // namespacing); the active endpoint's entry injects.
        live.set_last_model_posture(
            "builtin:openai|https://other.example.test",
            ModelPosture {
                model: Some("gpt-other".into()),
                thought_level: None,
            },
        )
        .expect("seed the other endpoint");
        live.set_last_model_posture(
            TEST_ENDPOINT,
            ModelPosture {
                model: Some("gateway-model".into()),
                thought_level: Some("high".into()),
            },
        )
        .expect("seed the active endpoint");
        assert_eq!(
            segment_start_posture(None, &live),
            StampedPosture {
                pair: PosturePair {
                    model: Some("gateway-model".into()),
                    thought_level: Some("high".into()),
                },
                endpoint: Some(TEST_ENDPOINT.into()),
            },
            "the active endpoint's entry injects, scoped to that endpoint"
        );
    }

    #[test]
    fn a_same_endpoint_profile_switch_shares_the_entry_and_an_endpoint_edit_leaves_it_dangling() {
        // The entry is keyed by ENDPOINT, not profile (ADR-0154): switching
        // to another profile on the same endpoint reads the same entry back,
        // and editing the endpoint leaves the old entry dangling -- kept,
        // not cleared (the ADR-0100 Decision 4 posture) -- while the new
        // endpoint starts unselected.
        let (_dir, live) = posture_live_with_profile();
        live.set_last_model_posture(
            TEST_ENDPOINT,
            ModelPosture {
                model: Some("gateway-model".into()),
                thought_level: None,
            },
        )
        .expect("seed the endpoint entry");
        {
            let mut cfg = live.load();
            let second = crate::model::ProfileId("__test_same_endpoint".into());
            cfg.provider.profiles[0].id = second.clone();
            cfg.provider.profiles[0].display_name = "Same endpoint".into();
            cfg.provider.active_profile = Some(second);
            live.store(cfg).expect("switch to a same-endpoint profile");
        }
        assert_eq!(
            live.builtin_last_model_posture().model.as_deref(),
            Some("gateway-model"),
            "a same-endpoint profile switch shares the entry"
        );
        {
            let mut cfg = live.load();
            cfg.provider.profiles[0].base_url = "https://moved.example.test".into();
            live.store(cfg).expect("edit the endpoint");
        }
        assert_eq!(
            live.builtin_last_model_posture(),
            ModelPosture::default(),
            "the new endpoint starts unselected"
        );
        assert_eq!(
            live.last_model_posture(TEST_ENDPOINT).model.as_deref(),
            Some("gateway-model"),
            "the old endpoint's entry is kept (dangling)"
        );
    }

    #[test]
    fn segment_start_posture_reads_the_target_adapters_entry() {
        // The posture map is keyed by adapter id, so the read follows the
        // segment-start adapter exactly: an entry on it injects, an entry
        // on a sibling adapter never leaks across namespaces (ADR-0100
        // Decision 2).
        let (_dir, live) = posture_live();
        live.set_last_model_posture(
            "antigravity-cli",
            ModelPosture {
                model: Some("gemini-2.5-pro".into()),
                thought_level: Some("high".into()),
            },
        )
        .expect("seed antigravity-cli posture");
        let antigravity = resolve_adapter("antigravity-cli", v1_adapters()).expect("v1 adapter");
        assert_eq!(
            segment_start_posture(Some(&antigravity), &live),
            StampedPosture::unscoped(PosturePair {
                model: Some("gemini-2.5-pro".into()),
                thought_level: Some("high".into()),
            }),
            "the segment-start adapter's entry injects, unscoped"
        );
        let codex = resolve_adapter("codex", v1_adapters()).expect("v1 adapter");
        assert_eq!(
            segment_start_posture(Some(&codex), &live),
            StampedPosture::default(),
            "a sibling adapter's entry does not leak"
        );
    }

    /// A fresh session handle for the injection seam tests (the store is
    /// returned alongside so it outlives the handle the test drives).
    fn posture_handle() -> (SessionStore, Arc<SessionHandle>) {
        let store = SessionStore::new();
        let id = store
            .create(
                Arc::new(CancelToken::new()),
                Box::new(crate::UnwiredProvider),
                Default::default(),
            )
            .expect("create session");
        let handle = store.get(&id).expect("handle");
        (store, handle)
    }

    #[test]
    fn apply_startup_posture_seats_the_entry_on_both_slots() {
        // The injection join (ADR-0100 Decision 1): the pair lands on the
        // handle-held slot the lock-light reads serve AND the Session
        // storage the recipe persists -- so the initial bind already
        // carries the posture and a pre-first-turn restart resumes
        // selected (ADR-0095 Decision 6).
        let (_store, handle) = posture_handle();
        apply_startup_posture(
            &handle,
            &StampedPosture::scoped(
                PosturePair {
                    model: Some("gemini-2.5-pro".into()),
                    thought_level: Some("high".into()),
                },
                TEST_ENDPOINT,
            ),
        )
        .expect("apply the startup posture");
        assert_eq!(
            handle.external_model_config(),
            PosturePair {
                model: Some("gemini-2.5-pro".into()),
                thought_level: Some("high".into())
            },
            "the handle slot serves the lock-light reads"
        );
        let s = handle.session_lock().expect("session lock");
        assert_eq!(
            s.runtime_facts().model.as_deref(),
            Some("gemini-2.5-pro"),
            "the Session storage feeds the recipe"
        );
        assert_eq!(
            s.runtime_facts().thought_level.as_deref(),
            Some("high"),
            "the Session storage feeds the recipe"
        );
        assert_eq!(
            s.runtime_facts().posture_endpoint.as_deref(),
            Some(TEST_ENDPOINT),
            "the scope lands beside the pair (ADR-0154)"
        );
    }

    #[test]
    fn apply_startup_posture_empty_entry_keeps_the_session_unselected() {
        // An absent / cleared entry applies the empty posture, which
        // rewrites the fresh session's own (None, None) -- the session
        // starts unselected without a guard (the "default (recommended)"
        // start).
        let (_store, handle) = posture_handle();
        apply_startup_posture(&handle, &StampedPosture::default())
            .expect("apply the empty posture");
        assert_eq!(handle.external_model_config(), PosturePair::default());
        let s = handle.session_lock().expect("session lock");
        assert!(s.runtime_facts().model.is_none());
        assert!(s.runtime_facts().thought_level.is_none());
    }

    // --- in-session switch re-seeding (issue #590, ADR-0102 Decision 3) ------

    #[test]
    fn apply_runtime_switch_seeds_the_target_adapters_entry() {
        // Issue #590 AC1: switching to an external runtime seats that
        // adapter's backfill entry on the posture slot -- the pair held
        // under the OLD adapter's namespace never injects into the new CLI
        // (the pre-#590 dangling state the re-seed replaces).
        let (_dir, live) = posture_live();
        live.set_last_model_posture(
            "antigravity-cli",
            ModelPosture {
                model: Some("gemini-2.5-pro".into()),
                thought_level: Some("high".into()),
            },
        )
        .expect("seed antigravity-cli posture");
        let (_store, handle) = posture_handle();
        handle.set_external_model_config(StampedPosture::unscoped(PosturePair {
            model: Some("claude-opus-4-5".into()),
            thought_level: Some("max".into()),
        }));
        let antigravity = resolve_adapter("antigravity-cli", v1_adapters()).expect("v1 adapter");
        apply_runtime_switch(&handle, Some(antigravity.clone()), &live);
        assert_eq!(handle.runtime_choice(), Some(antigravity));
        assert_eq!(
            handle.external_model_config(),
            PosturePair {
                model: Some("gemini-2.5-pro".into()),
                thought_level: Some("high".into())
            },
            "the slot serves the target adapter's entry, not the stale pair"
        );
        // Issue #590 AC4: the switch path only READS the backfill map --
        // the seeded entry keeps exactly what was set and no new key
        // appears (a read-after-write here would rewrite the entry it just
        // served and break the single-write-point contract).
        let stored = live.load().last_model_postures;
        assert_eq!(stored.len(), 1, "the switch adds no backfill entries");
        assert_eq!(
            stored
                .get("antigravity-cli")
                .map(|p| (&p.model, &p.thought_level)),
            Some((&Some("gemini-2.5-pro".into()), &Some("high".into()))),
            "the switch never writes the backfill map"
        );
    }

    #[test]
    fn apply_runtime_switch_without_an_entry_clears_the_slot() {
        // Issue #590 AC1 (no entry) + AC2 (built-in): both seed the empty
        // posture -- unselected, the CLI's own defaults. A target adapter
        // with no entry (never chosen / cleared) clears whatever was held,
        // and the built-in runtime does too (the namespace reset: model ids
        // are runtime-namespaced; the built-in start reads the active
        // endpoint's entry -- empty here, no active profile, ADR-0154).
        let (_dir, live) = posture_live();
        let (_store, handle) = posture_handle();
        handle.set_external_model_config(StampedPosture::unscoped(PosturePair {
            model: Some("gemini-2.5-pro".into()),
            thought_level: Some("high".into()),
        }));
        let codex = resolve_adapter("codex", v1_adapters()).expect("v1 adapter");
        apply_runtime_switch(&handle, Some(codex), &live);
        assert_eq!(
            handle.external_model_config(),
            PosturePair::default(),
            "an entry-less external target starts the segment unselected"
        );
        // Re-hold a pair, then switch to the built-in runtime: cleared again.
        handle.set_external_model_config(StampedPosture::unscoped(PosturePair {
            model: Some("gpt-5.1-codex".into()),
            thought_level: None,
        }));
        apply_runtime_switch(&handle, None, &live);
        assert_eq!(handle.runtime_choice(), None);
        assert_eq!(handle.external_model_config(), PosturePair::default());
    }

    #[test]
    fn apply_runtime_switch_back_recovers_the_held_selection() {
        // Issue #590 AC3: switching back to a previously used adapter
        // recovers its held selection -- the single write point
        // (`record_last_model_posture`) keeps the entry synced with every
        // successful set made while on that adapter, so the re-seed reads
        // the last selection back.
        let (_dir, live) = posture_live();
        let (_store, handle) = posture_handle();
        let antigravity = resolve_adapter("antigravity-cli", v1_adapters()).expect("v1 adapter");
        let codex = resolve_adapter("codex", v1_adapters()).expect("v1 adapter");
        apply_runtime_switch(&handle, Some(antigravity.clone()), &live);
        // An explicit selection while on antigravity lands on its entry (the
        // same helper the set command calls -- the write point stays ONE).
        record_last_model_posture(
            &live,
            Some(&antigravity),
            &StampedPosture::unscoped(PosturePair {
                model: Some("gemini-2.5-flash".into()),
                thought_level: None,
            }),
        );
        // Switch away (codex has no entry -> the slot clears) and back.
        apply_runtime_switch(&handle, Some(codex), &live);
        assert_eq!(handle.external_model_config(), PosturePair::default());
        apply_runtime_switch(&handle, Some(antigravity), &live);
        assert_eq!(
            handle.external_model_config(),
            PosturePair {
                model: Some("gemini-2.5-flash".into()),
                thought_level: None
            },
            "the adapter's held selection recovers on the switch back"
        );
    }

    #[test]
    fn apply_runtime_switch_leaves_the_session_storage_alone() {
        // Issue #590 AC6: the switch lands on the HANDLE only -- the Session
        // (and the recipe it persists) keeps the old pair until the `ask`
        // mirror at the next turn top, exactly like the runtime choice
        // itself; the write therefore never blocks on an in-flight turn
        // holding the session lock.
        let (_dir, live) = posture_live();
        let (_store, handle) = posture_handle();
        {
            let mut s = handle.session_lock().expect("session lock");
            s.set_external_model_config(StampedPosture::unscoped(PosturePair {
                model: Some("old-namespace-model".into()),
                thought_level: Some("old-level".into()),
            }));
        }
        let antigravity = resolve_adapter("antigravity-cli", v1_adapters()).expect("v1 adapter");
        apply_runtime_switch(&handle, Some(antigravity), &live);
        let s = handle.session_lock().expect("session lock");
        assert_eq!(
            s.runtime_facts().model.as_deref(),
            Some("old-namespace-model"),
            "the Session keeps the pre-switch pair until the turn-top mirror"
        );
        assert_eq!(
            handle.external_model_config(),
            PosturePair::default(),
            "the handle slot already serves the seeded (empty) posture"
        );
    }

    #[test]
    fn record_last_model_posture_lands_the_pair_under_the_adapter() {
        // The single write point: the post-set pair lands on the runtime
        // adapter's entry and survives a reload (issue #581 AC2).
        let (_dir, live) = posture_live();
        let antigravity = resolve_adapter("antigravity-cli", v1_adapters()).expect("v1 adapter");
        record_last_model_posture(
            &live,
            Some(&antigravity),
            &StampedPosture::unscoped(PosturePair {
                model: Some("gemini-2.5-pro".into()),
                thought_level: Some("high".into()),
            }),
        );
        assert_eq!(
            live.last_model_posture("antigravity-cli"),
            ModelPosture {
                model: Some("gemini-2.5-pro".into()),
                thought_level: Some("high".into()),
            }
        );
    }

    #[test]
    fn record_last_model_posture_lands_the_built_in_pair_under_its_stamped_endpoint() {
        // The built-in half of the single write point (ADR-0154): a built-in
        // pair records under the endpoint it was STAMPED with -- its scope
        // IS the entry's key, read off the same stamp, never a second config
        // read that could name another endpoint. An unstamped built-in pair
        // has no endpoint to record under: nothing is written. The stamp
        // itself comes from the active profile (the set command's test).
        let (_dir, live) = posture_live();
        record_last_model_posture(
            &live,
            None,
            &StampedPosture::unscoped(PosturePair {
                model: Some("some-model".into()),
                thought_level: None,
            }),
        );
        assert!(
            live.load().last_model_postures.is_empty(),
            "unstamped: no endpoint to record under"
        );

        record_last_model_posture(
            &live,
            None,
            &StampedPosture::scoped(
                PosturePair {
                    model: Some("some-model".into()),
                    thought_level: Some("high".into()),
                },
                TEST_ENDPOINT,
            ),
        );
        assert_eq!(
            live.last_model_posture(TEST_ENDPOINT),
            ModelPosture {
                model: Some("some-model".into()),
                thought_level: Some("high".into()),
            }
        );
        assert_eq!(
            live.load().last_model_postures.len(),
            1,
            "exactly one entry: the stamped endpoint's"
        );
    }

    #[test]
    fn record_last_model_posture_never_fails_the_set_on_config_write_failure() {
        // The best-effort contract (ADR-0100 Decision 3): the session
        // posture already landed, so a config-write failure only costs the
        // NEXT startup's convenience injection -- warn, never fail the set.
        // A config path under a nonexistent parent directory makes write_at
        // fail deterministically on every platform; the helper must return
        // normally. The `-> ()` signature is the compile-time pin: error
        // propagation would need a signature change that turns this call
        // red.
        let dir = tempfile::tempdir().expect("tempdir");
        let live = LiveProviderConfig::new(
            crate::provider::keychain::KeychainStore::new(),
            dir.path().join("nonexistent").join("config.json"),
        );
        let antigravity = resolve_adapter("antigravity-cli", v1_adapters()).expect("v1 adapter");
        record_last_model_posture(
            &live,
            Some(&antigravity),
            &StampedPosture::unscoped(PosturePair {
                model: Some("gemini-2.5-pro".into()),
                thought_level: Some("high".into()),
            }),
        );
        // The failed write landed nothing: the honest-degrade read sees no
        // map at all.
        assert!(live.load().last_model_postures.is_empty());
    }

    #[test]
    fn apply_posture_set_lands_the_submitted_pair_verbatim() {
        // The set command's body (issues #600 + #603): the submitted pair is
        // the COMPLETE posture -- every field lands verbatim, never mixed
        // with the slot's held value. The first set clears the held thought
        // level (`None` must NOT pass the old slot value through -- the
        // retired read-modify-write behavior this test pins dead); the
        // second carries a retained-value field, landing both dimensions.
        // The pair write, the segment-header stamp (ADR-0102 Decision 1),
        // and the backfill entry all key off the ONE atomic slot read -- so
        // the persisted pair travels under the runtime it was selected on.
        // Unbound session -> persist_if_bound is a no-op, the Session facts
        // are the observable.
        let (_dir, live) = posture_live();
        let (_store, handle) = posture_handle();
        let antigravity = resolve_adapter("antigravity-cli", v1_adapters()).expect("v1 adapter");
        handle.set_runtime_and_posture(
            Some(antigravity),
            StampedPosture::unscoped(PosturePair {
                model: Some("old-model".into()),
                thought_level: Some("low".into()),
            }),
        );

        apply_posture_set(
            &handle,
            &live,
            PosturePair {
                model: Some("gemini-2.5-flash".into()),
                thought_level: None,
            },
        )
        .expect("set the posture");

        // The session side: the submitted pair lands verbatim -- the clear
        // is not filled back from the held `low` -- stamped with the pair's
        // own runtime.
        let s = handle.session_lock().expect("session lock");
        assert_eq!(s.runtime_facts().model.as_deref(), Some("gemini-2.5-flash"));
        assert_eq!(s.runtime_facts().thought_level.as_deref(), None);
        assert_eq!(
            s.runtime_facts().last_runtime,
            Some(LastRuntime::External("antigravity-cli".into()))
        );
        drop(s);
        // The handle slot serves the new pair to the lock-light reads.
        assert_eq!(
            handle.external_model_config(),
            PosturePair {
                model: Some("gemini-2.5-flash".into()),
                thought_level: None,
            }
        );
        assert_eq!(
            handle.stamped_posture().endpoint,
            None,
            "an external runtime's pair carries no endpoint scope (ADR-0154)"
        );
        // The backfill entry lands under the READ runtime's namespace
        // (ADR-0100 Decision 3).
        assert_eq!(
            live.last_model_posture("antigravity-cli"),
            ModelPosture {
                model: Some("gemini-2.5-flash".into()),
                thought_level: None,
            }
        );

        // A retained-value second set: both fields land verbatim.
        apply_posture_set(
            &handle,
            &live,
            PosturePair {
                model: Some("gemini-2.5-flash".into()),
                thought_level: Some("high".into()),
            },
        )
        .expect("set the posture again");
        let s = handle.session_lock().expect("session lock");
        assert_eq!(s.runtime_facts().model.as_deref(), Some("gemini-2.5-flash"));
        assert_eq!(s.runtime_facts().thought_level.as_deref(), Some("high"));
        drop(s);
        assert_eq!(
            handle.external_model_config(),
            PosturePair {
                model: Some("gemini-2.5-flash".into()),
                thought_level: Some("high".into()),
            }
        );
        assert_eq!(
            live.last_model_posture("antigravity-cli"),
            ModelPosture {
                model: Some("gemini-2.5-flash".into()),
                thought_level: Some("high".into()),
            }
        );
    }

    #[test]
    fn apply_posture_set_stamps_built_in_scope_and_records_the_endpoint_entry() {
        // The built-in half of the stamp (ADR-0154): `None` is the built-in
        // runtime and stamps `BuiltIn`; the backend stamps the pair's scope
        // from the active endpoint (never the wire) onto both the session
        // facts and the handle slot, and the backfill entry lands under that
        // endpoint's identity. With no active profile there is no endpoint:
        // no scope, no entry.
        let (_dir, live) = posture_live_with_profile();
        let (_store, handle) = posture_handle();
        apply_posture_set(
            &handle,
            &live,
            PosturePair {
                model: Some("some-model".into()),
                thought_level: None,
            },
        )
        .expect("set the posture");
        let s = handle.session_lock().expect("session lock");
        assert_eq!(s.runtime_facts().last_runtime, Some(LastRuntime::BuiltIn));
        assert_eq!(
            s.runtime_facts().posture_endpoint.as_deref(),
            Some(TEST_ENDPOINT),
            "the session facts carry the stamped scope"
        );
        drop(s);
        assert_eq!(
            handle.stamped_posture().endpoint.as_deref(),
            Some(TEST_ENDPOINT),
            "the handle slot carries the same scope"
        );
        assert_eq!(
            live.builtin_last_model_posture(),
            ModelPosture {
                model: Some("some-model".into()),
                thought_level: None,
            }
        );

        let (_dir, live) = posture_live();
        let (_store, handle) = posture_handle();
        apply_posture_set(
            &handle,
            &live,
            PosturePair {
                model: Some("some-model".into()),
                thought_level: None,
            },
        )
        .expect("set the posture");
        assert_eq!(handle.stamped_posture().endpoint, None);
        assert!(live.load().last_model_postures.is_empty());
    }

    #[test]
    fn posture_in_scope_follows_the_runtime_and_the_stamped_endpoint() {
        // The IPC read's verdict (ADR-0154), the picker's display predicate:
        // an external runtime's pair is never endpoint-scoped; a built-in
        // pair is in scope only while its stamped endpoint IS the active
        // one; an unstamped pair (a recipe persisted before the scope, or an
        // external pair restored onto a degraded built-in start) is never
        // in scope.
        let scoped = StampedPosture::scoped(PosturePair::default(), TEST_ENDPOINT);
        let antigravity = resolve_adapter("antigravity-cli", v1_adapters()).expect("v1 adapter");
        assert!(
            posture_in_scope(Some(&antigravity), &scoped, || None),
            "an external runtime's pair needs no endpoint"
        );
        assert!(posture_in_scope(None, &scoped, || Some(
            TEST_ENDPOINT.into()
        )));
        assert!(!posture_in_scope(None, &scoped, || {
            Some("builtin:anthropic|https://other.example.test".into())
        }));
        assert!(
            !posture_in_scope(None, &scoped, || None),
            "no active endpoint: nothing to match"
        );
        let unstamped = StampedPosture::unscoped(PosturePair {
            model: Some("legacy-model".into()),
            thought_level: None,
        });
        assert!(!posture_in_scope(None, &unstamped, || Some(
            TEST_ENDPOINT.into()
        )));
    }

    #[test]
    fn read_session_model_config_derives_the_scope_from_the_live_config() {
        // The read command's own body (ADR-0154): the lazy endpoint read
        // rides the live config, not a hand-fed closure -- the wiring the
        // picker's display verdict depends on. A pair stamped for the
        // ACTIVE endpoint reads back in scope with its model; a pair
        // stamped elsewhere is held but reads out of scope, so the bar
        // renders the unselected state while the stored pair survives.
        let (_dir, live) = posture_live_with_profile();
        let (_store, handle) = posture_handle();
        handle.set_external_model_config(StampedPosture::scoped(
            PosturePair {
                model: Some("gateway-model".into()),
                thought_level: Some("high".into()),
            },
            TEST_ENDPOINT,
        ));
        let read = read_session_model_config(&handle, &live);
        assert_eq!(read.model.as_deref(), Some("gateway-model"));
        assert!(
            read.in_scope,
            "the active endpoint's own pair reads in scope"
        );

        handle.set_external_model_config(StampedPosture::scoped(
            PosturePair {
                model: Some("other-model".into()),
                thought_level: None,
            },
            "builtin:anthropic|https://other.example.test",
        ));
        let read = read_session_model_config(&handle, &live);
        assert_eq!(
            read.model.as_deref(),
            Some("other-model"),
            "the pair is held"
        );
        assert!(!read.in_scope, "another endpoint's pair reads out of scope");
    }

    #[test]
    fn set_posture_if_runtime_drops_the_write_when_the_runtime_moved() {
        // The conditional write-back guard (issues #600 + #603): the set
        // command writes its pair back through this primitive with the
        // runtime it read the pair under, so a switch landing between the
        // atomic read and the write-back (already re-seeding the slot with
        // the target adapter's posture, the #590 segment semantics) makes
        // the stale-namespace write a no-op -- the slot stays on the
        // switch's segment while a matching runtime lets the write land.
        let (_dir, live) = posture_live();
        let (_store, handle) = posture_handle();
        let antigravity = resolve_adapter("antigravity-cli", v1_adapters()).expect("v1 adapter");
        let codex = resolve_adapter("codex", v1_adapters()).expect("v1 adapter");
        handle.set_runtime_and_posture(
            Some(antigravity),
            StampedPosture::unscoped(PosturePair {
                model: Some("old-model".into()),
                thought_level: None,
            }),
        );
        let (read_runtime, _) = handle.runtime_and_posture();

        // A switch lands before the write-back: the slot re-seeds under
        // codex (no entry -> unselected), and the stale write is dropped.
        apply_runtime_switch(&handle, Some(codex.clone()), &live);
        assert!(!handle.set_posture_if_runtime(
            &read_runtime,
            StampedPosture::unscoped(PosturePair {
                model: Some("gemini-2.5-flash".into()),
                thought_level: None,
            })
        ));
        assert_eq!(handle.runtime_choice(), Some(codex));
        assert_eq!(
            handle.external_model_config(),
            PosturePair::default(),
            "the stale-namespace write-back is dropped"
        );

        // A write under the CURRENT runtime lands.
        let (current, _) = handle.runtime_and_posture();
        assert!(handle.set_posture_if_runtime(
            &current,
            StampedPosture::unscoped(PosturePair {
                model: Some("codex-model".into()),
                thought_level: Some("high".into()),
            })
        ));
        assert_eq!(
            handle.external_model_config(),
            PosturePair {
                model: Some("codex-model".into()),
                thought_level: Some("high".into()),
            }
        );
    }

    /// The per-session resume guard rejects a mutating command while THAT
    /// session is resuming. Pin the rejection branch itself (the happy path is
    /// exercised implicitly by every command that drives a live session).
    #[test]
    fn reject_if_resuming_blocks_while_the_session_is_resuming() {
        let store = SessionStore::new();
        let cancel = Arc::new(CancelToken::new());
        let id = store
            .create(cancel, Box::new(crate::UnwiredProvider), Default::default())
            .expect("create session");
        let handle = store.get(&id).expect("handle");
        handle.set_resuming(true);
        let err = reject_if_resuming(&handle).unwrap_err();
        assert_eq!(err, SessionError::Resuming);
    }

    /// A second session's resume flag is independent: resuming one session does
    /// NOT block a mutating command on another (ADR-0056 per-session isolation).
    #[test]
    fn resume_flag_is_per_session_not_global() {
        let store = SessionStore::new();
        let a = store
            .create(
                Arc::new(CancelToken::new()),
                Box::new(crate::UnwiredProvider),
                Default::default(),
            )
            .expect("create a");
        let b = store
            .create(
                Arc::new(CancelToken::new()),
                Box::new(crate::UnwiredProvider),
                Default::default(),
            )
            .expect("create b");
        store.get(&a).expect("a handle").set_resuming(true);
        // Session b is NOT resuming -- a mutating command on b proceeds.
        reject_if_resuming(&store.get(&b).expect("b handle")).expect("b not blocked");
    }

    /// ADR-0021 single-flight (per session, ADR-0056): while a turn is in
    /// flight on a session, a second ask on the SAME session rejects. The guard
    /// keeps in_flight true for the scope of the simulated turn.
    #[test]
    fn second_ask_on_same_session_rejects_while_one_is_in_flight() {
        let store = SessionStore::new();
        let cancel = Arc::new(CancelToken::new());
        let id = store
            .create(cancel, Box::new(crate::UnwiredProvider), Default::default())
            .expect("create session");
        let handle = store.get(&id).expect("handle");
        // Without a turn in flight, an ask is allowed.
        reject_if_in_flight(&handle).expect("first ask allowed");
        // Simulate turn in flight via the token directly (ask does this via
        // the agent loop's begin_turn internally); the handle shares the same
        // Arc<CancelToken>.
        {
            let _guard = handle.cancel_token().clone().begin_turn();
            assert!(handle.is_in_flight());
            let err = reject_if_in_flight(&handle).unwrap_err();
            assert_eq!(err, SessionError::InFlight);
        }
        // Guard dropped -> in_flight clears -> a later ask is allowed again.
        assert!(!handle.is_in_flight());
        reject_if_in_flight(&handle).expect("ask allowed after turn ends");
    }

    /// An unknown / closed session_id rejects with NotFound. The
    /// malformed-id path (InvalidId) is covered in session::store tests; this
    /// pins the NotFound branch the command boundary surfaces.
    #[test]
    fn unknown_session_id_rejects_not_found() {
        let store = SessionStore::new();
        let parsed = SessionId::parse("550e8400-e29b-41d4-a716-446655440000")
            .expect("well-formed id parses");
        let err = store.get(&parsed).err().expect("expected not-found error");
        assert_eq!(err, SessionError::NotFound);
        assert_eq!(err.to_string(), UNKNOWN_SESSION);
    }

    /// A malformed id is InvalidId at the parse step, distinct from NotFound
    /// -- the command boundary surfaces the distinction so a typo
    /// reads differently from a closed session. Pins the command-layer parse
    /// the typed store cannot express (the store takes a typed SessionId).
    #[test]
    fn malformed_session_id_is_invalid_not_not_found() {
        let err = SessionId::parse("not-a-uuid").expect_err("malformed id rejects");
        assert_eq!(err, SessionError::InvalidId);
        assert_ne!(err, SessionError::NotFound);
    }

    /// The two-piece session ritual composes (issue #1412): resolve_session
    /// parses + looks up in one step, with_session_lock runs the closure
    /// under the gate, and the closure's return value crosses both layers
    /// unchanged -- the happy path every migrated sync handler rides. The
    /// error arms pin the mappings: a malformed id is InvalidId before the
    /// store is touched, a well-formed unknown id is NotFound, and the
    /// closure's typed Err crosses with_session_lock whole.
    #[test]
    fn resolve_and_lock_round_trip_carries_closure_value() {
        let store = SessionStore::new();
        let id = store
            .create(
                Arc::new(CancelToken::new()),
                Box::new(crate::UnwiredProvider),
                Default::default(),
            )
            .expect("create session");
        let handle = resolve_session(&store, &id.to_string()).expect("resolve");
        // The write side: the closure's Result crosses with_session_lock whole.
        with_session_lock(&handle, |s| {
            s.rename("combo").map_err(SessionError::RenameSession)
        })
        .expect("lock + rename");
        // The read side: the same two-piece path returns the closure's value.
        let name = with_session_lock(&handle, |s| Ok(s.session_name().map(str::to_string)))
            .expect("lock + read");
        assert_eq!(name.as_deref(), Some("combo"));
        // The closure's typed Err crosses with_session_lock whole, not
        // flattened into Engine: the rename refusal keeps its variant.
        let err = with_session_lock(&handle, |s| {
            s.rename("   ").map_err(SessionError::RenameSession)
        })
        .expect_err("blank rename rejects");
        assert_eq!(
            err,
            SessionError::RenameSession(RenameSessionError::EmptyName)
        );
        // A well-formed unknown id reaches the store and surfaces NotFound
        // -- the #73 invalid-vs-closed distinction the helper standardizes.
        match resolve_session(&store, "550e8400-e29b-41d4-a716-446655440000") {
            Err(e) => assert_eq!(e, SessionError::NotFound),
            Ok(_) => panic!("unknown id must reject"),
        }
        // The parse step's refusal surfaces as InvalidId through the helper.
        match resolve_session(&store, "not-a-uuid") {
            Err(e) => assert_eq!(e, SessionError::InvalidId),
            Ok(_) => panic!("malformed id must reject"),
        }
    }

    /// Issue #1486 regression pin: the async twin parks its lock WAIT on the
    /// blocking pool, never on the calling (IPC) thread. While another
    /// thread holds the session gate, one poll of the helper's future must
    /// come back `Pending` promptly -- a caller-thread lock wait would park
    /// the poller on the gate (the frozen-window failure mode) and the
    /// watchdog fires instead -- and once the gate releases, the helper
    /// completes with the closure's value.
    #[test]
    fn with_session_lock_off_thread_waits_on_the_blocking_pool_not_the_caller() {
        use std::future::Future;
        use std::sync::mpsc;
        use std::task::{Context, Waker};
        use std::time::Duration;

        const POLL_WATCHDOG: Duration = Duration::from_secs(5);
        const DONE_WATCHDOG: Duration = Duration::from_secs(10);

        let store = SessionStore::new();
        let id = store
            .create(
                Arc::new(CancelToken::new()),
                Box::new(crate::UnwiredProvider),
                Default::default(),
            )
            .expect("create session");
        let handle = store.get(&id).expect("handle for the minted id");

        // Gate holder: lock, confirm held, hold until the release signal,
        // then drop the guard.
        let (held_tx, held_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let holder_handle = Arc::clone(&handle);
        let holder = std::thread::spawn(move || {
            let guard = holder_handle.session_lock().expect("holder takes the gate");
            held_tx.send(()).expect("held signal");
            release_rx.recv().expect("release signal");
            drop(guard);
        });
        held_rx.recv().expect("gate is held before the poll");

        // Poller: one poll under a held gate (the caller-side-park probe),
        // then drive the future to completion once this thread releases.
        let (pending_tx, pending_rx) = mpsc::channel::<bool>();
        let (done_tx, done_rx) = mpsc::channel::<Result<Vec<DatasetDescriptor>, SessionError>>();
        let poll_handle = Arc::clone(&handle);
        let poller = std::thread::spawn(move || {
            let mut fut = Box::pin(with_session_lock_off_thread(&poll_handle, |s| Ok(s.list())));
            let mut cx = Context::from_waker(Waker::noop());
            let is_pending = fut.as_mut().poll(&mut cx).is_pending();
            pending_tx.send(is_pending).expect("poll verdict");
            let outcome = tauri::async_runtime::block_on(fut);
            done_tx.send(outcome).expect("done verdict");
        });
        let is_pending = pending_rx
            .recv_timeout(POLL_WATCHDOG)
            .expect("one poll returns while the gate is held");
        assert!(
            is_pending,
            "a held gate parks the pool task, not the caller"
        );
        release_tx.send(()).expect("release the gate");
        let datasets = done_rx
            .recv_timeout(DONE_WATCHDOG)
            .expect("helper completes after the gate releases")
            .expect("closure value crosses whole");
        assert!(
            datasets.is_empty(),
            "a fresh session lists an empty working set"
        );
        holder.join().expect("holder exits cleanly");
        poller.join().expect("poller exits cleanly");
    }

    /// set_dataset_privacy rejects an unknown reference name as the typed
    /// RemoveSourceError::NotFound (issue #127), not a free-text Engine
    /// string. The working-set layer returns None for an unknown name; the
    /// command boundary maps that None to the typed variant so the frontend
    /// renders the shared `error.dataset.notFound` locale message.
    #[test]
    fn set_privacy_unknown_reference_maps_to_typed_remove_source_error() {
        let store = SessionStore::new();
        let id = store
            .create(
                Arc::new(CancelToken::new()),
                Box::new(crate::UnwiredProvider),
                Default::default(),
            )
            .expect("create session");
        let handle = store.get(&id).expect("handle");
        let mut s = handle.session_lock().expect("lock");
        // Working-set layer: an unregistered reference name yields None.
        let outcome = s.set_privacy("nope", DatasetPrivacy::default());
        assert!(outcome.is_none());
        // Command-boundary mapping via the shared helper: None -> typed
        // NotFound -> RemoveSource (issue #127). Calls the real production
        // path -- a regression to a free-text Engine string here fails the
        // assertion (the command's State arg blocks a direct call).
        let err = privacy_update_to_result(outcome, "nope").unwrap_err();
        assert_eq!(
            err,
            SessionError::RemoveSource(RemoveSourceError::NotFound("nope".into())),
        );
    }

    /// Blank name short-circuits to BlankName BEFORE canonicalize runs (issue
    /// #130). The path's parent does not exist, so a reorder that canonicalized
    /// first would surface IoFailure instead -- pinning the result as BlankName
    /// also pins the ordering. Exercises the extracted blocking helper directly;
    /// the command wrapper only moves it onto a blocking thread.
    #[test]
    fn rename_persisted_session_blank_name_short_circuits_before_canonicalize() {
        let dir = tempfile::tempdir().expect("tempdir");
        // `no_such_subdir` was never created -> canonicalize_recipe (which
        // canonicalizes the parent dir) would fail here.
        let missing_parent = dir.path().join("no_such_subdir").join("file.json");
        let err = rename_persisted_session_blocking(&missing_parent, "   ")
            .expect_err("blank name rejects");
        assert_eq!(
            err,
            StoreCommandError::BlankName(RenameSessionError::EmptyName)
        );
    }

    /// The complement: a non-blank name on the same missing-parent path reaches
    /// canonicalize and maps to IoFailure -- confirming the blank-name check is
    /// what differentiates the two outcomes, and that a canonicalize failure
    /// folds to IoFailure (not a later stage that never runs).
    #[test]
    fn rename_persisted_session_nonblank_name_reaches_canonicalize() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing_parent = dir.path().join("no_such_subdir").join("file.json");
        let err = rename_persisted_session_blocking(&missing_parent, "new name")
            .expect_err("missing parent rejects");
        assert!(
            matches!(err, StoreCommandError::IoFailure(_)),
            "non-blank name with a missing-parent path should be IoFailure, got {err:?}",
        );
    }

    /// A held canonical key (an open session owns the path) makes try_acquire
    /// fail and the helper refuses with OpenConflict (ADR-0035 single-writer
    /// gate). Also pins that the OpenConflict path does NOT release a key it
    /// never acquired, and that the gate runs only after canonicalize succeeds.
    #[test]
    fn rename_persisted_session_held_key_yields_open_conflict() {
        use crate::persistence::{canonicalize_recipe, release, try_acquire};
        let dir = tempfile::tempdir().expect("tempdir");
        // Parent (dir) exists, so canonicalize_recipe succeeds even though the
        // file itself is absent (it canonicalizes the parent + rejoins the name).
        let file = dir.path().join("held.json");
        let canonical = canonicalize_recipe(&file).expect("canonicalize (parent-based)");
        assert!(try_acquire(&canonical), "test takes the canonical key");
        let err =
            rename_persisted_session_blocking(&file, "new name").expect_err("held key rejects");
        assert_eq!(err, StoreCommandError::OpenConflict);
        release(&canonical);
    }

    // --- Runtime selector helpers (issue #353) ------------------------------

    /// scan_adapters projects the merged table (count-agnostic), each entry
    /// carrying its id + display name + a fresh PATH-scan detection flag + the
    /// resolved binary path, in the merged alphabetical display order (issue
    /// #1341). The composer picker + the settings adapter panel render this
    /// table verbatim -- a CLI added upstream never touches either.
    #[test]
    fn scan_adapters_projects_the_v1_table_with_detection_state() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = UserAdapterStore::new(dir.path().join("user-adapters.json"));
        let entries = scan_adapters(&user);
        let adapters = v1_adapters();
        assert_eq!(entries.len(), adapters.len(), "one entry per v1 adapter");
        // The display order is the projection's alphabetical sort, not the
        // registration array's order (issue #1341) -- sort the specs by the
        // same comparator before zipping.
        let mut sorted: Vec<&AdapterSpec> = adapters.iter().collect();
        sorted.sort_by(|a, b| {
            cmp_display_order(
                (&a.display_name, a.id.as_str()),
                (&b.display_name, b.id.as_str()),
            )
        });
        for (entry, spec) in entries.iter().zip(sorted.iter()) {
            assert_eq!(entry.id, spec.id.as_str(), "id round-trips");
            assert_eq!(
                entry.display_name, spec.display_name,
                "display_name round-trips"
            );
            let live = detect_adapter(spec);
            assert_eq!(
                entry.detected,
                live.is_some(),
                "detected mirrors the live PATH scan"
            );
            assert_eq!(
                entry.binary_path, live,
                "binary_path mirrors the live PATH scan"
            );
        }
    }

    /// resolve_adapter round-trips every known id and rejects an unknown one --
    /// the picker only offers v1 ids, so an unknown id is a stale / buggy
    /// client and the command boundary must surface it (no silent fallback to
    /// the built-in runtime).
    #[test]
    fn resolve_adapter_round_trips_known_ids_and_rejects_unknown() {
        for spec in v1_adapters() {
            let resolved =
                resolve_adapter(spec.id.as_str(), v1_adapters()).expect("known id resolves");
            assert_eq!(resolved.id, spec.id);
        }
        assert!(
            resolve_adapter("definitely-not-an-adapter", v1_adapters()).is_none(),
            "unknown ids do not resolve"
        );
    }

    /// The wire <-> storage mapping round-trips every choice shape (issue #353):
    /// built-in maps to / from None, a known external id maps to / from its
    /// spec, and an unknown external id rejects. The compose picker offers only
    /// known ids, so the reject branch is the buggy-client backstop.
    #[test]
    fn runtime_choice_maps_round_trips_and_rejects_unknown_ids() {
        // None <-> BuiltIn.
        assert_eq!(runtime_choice_to_wire(None), SessionRuntimeChoice::BuiltIn);
        assert_eq!(
            resolve_runtime_choice(SessionRuntimeChoice::BuiltIn, v1_adapters()).unwrap(),
            None
        );
        // A known external id round-trips through both maps.
        let spec = v1_adapters()[0].clone();
        assert_eq!(
            runtime_choice_to_wire(Some(spec.clone())),
            SessionRuntimeChoice::External(spec.id.as_str().to_string())
        );
        let back = resolve_runtime_choice(
            SessionRuntimeChoice::External(spec.id.as_str().into()),
            v1_adapters(),
        )
        .expect("known id resolves");
        assert_eq!(back.unwrap().id, spec.id);
        // An unknown external id rejects (Engine -- the frontend resync path
        // drives off the reject).
        let err = resolve_runtime_choice(
            SessionRuntimeChoice::External("definitely-not-an-adapter".into()),
            v1_adapters(),
        )
        .expect_err("unknown id rejects");
        assert!(
            matches!(err, SessionError::Engine(_)),
            "unknown adapter id surfaces as Engine, got {err:?}"
        );
    }

    // -----------------------------------------------------------------------
    // probe_result_from_outcome (issue #392)
    // -----------------------------------------------------------------------

    /// Produce a `tokio::time::error::Elapsed` for testing (no public
    /// constructor — obtained from a zero-duration timeout on a pending
    /// future via a throwaway current-thread runtime).
    fn make_elapsed() -> tokio::time::error::Elapsed {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("build test runtime");
        rt.block_on(async {
            tokio::time::timeout(
                std::time::Duration::from_nanos(0),
                std::future::pending::<()>(),
            )
            .await
            .unwrap_err()
        })
    }

    #[test]
    fn probe_outcome_success_maps_to_connected_with_tools() {
        let tools = vec![serde_json::json!({"name": "echo", "description": "d"})];
        let result = probe_result_from_outcome(Ok(Ok(tools)), "srv", 30_000);
        assert!(result.connected);
        assert!(result.error.is_none());
        assert_eq!(result.tools.len(), 1);
    }

    #[test]
    fn probe_outcome_error_maps_to_disconnected_with_message() {
        let result = probe_result_from_outcome(
            Ok(Err(crate::mcp::client::ClientError::Transport(
                "handshake failed".to_string(),
            ))),
            "srv",
            30_000,
        );
        assert!(!result.connected);
        assert!(result.tools.is_empty());
        assert_eq!(
            result.error.as_deref(),
            Some("MCP transport error: handshake failed")
        );
    }

    #[test]
    fn probe_outcome_timeout_maps_to_disconnected_with_deadline() {
        let result = probe_result_from_outcome(Err(make_elapsed()), "srv", 5000);
        assert!(!result.connected);
        assert!(result.tools.is_empty());
        let error = result.error.expect("timeout produces an error");
        assert!(
            error.contains("5000 ms"),
            "error should include the deadline, got: {error}"
        );
    }

    #[test]
    fn probe_outcome_authorization_required_carries_auth_status() {
        let result = probe_result_from_outcome(
            Ok(Err(
                crate::mcp::client::ClientError::AuthorizationRequired {
                    status: crate::mcp::oauth::McpAuthStatus::Expired,
                },
            )),
            "srv",
            30_000,
        );
        assert!(!result.connected);
        assert!(result.tools.is_empty());
        assert_eq!(
            result.auth_status,
            Some(crate::mcp::oauth::McpAuthStatus::Expired),
            "the typed reason rides the probe result"
        );
        let error = result.error.expect("auth failure produces an error");
        assert!(
            error.contains("authorization required") && error.contains("Sign in"),
            "error points at the Settings sign-in entry, got: {error}"
        );
    }

    // --- cleanup_orphaned_session_dir (ADR-0089 D6 parity for open_recipe) ---

    /// Helper: create a sessions-root-like temp tree with a stale session
    /// directory containing a `recipe.json` placeholder.
    fn make_stale_session(root: &Path, uuid: &str) -> PathBuf {
        let dir = root.join(uuid);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("recipe.json"), b"{}").unwrap();
        dir
    }

    #[test]
    fn cleanup_removes_empty_orphan_under_sessions_root() {
        // AC#1: empty stale session, different resume target → orphan deleted.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("sessions");
        std::fs::create_dir_all(&root).unwrap();
        let stale_dir = make_stale_session(&root, "uuid-a");
        let stale_recipe_path = stale_dir.join("recipe.json");
        let resume_target = tmp.path().join("external.json");
        std::fs::write(&resume_target, b"{}").unwrap();

        cleanup_orphaned_session_dir(Some(&stale_recipe_path), &resume_target, true, &root);
        assert!(!stale_dir.exists(), "orphan dir should be deleted");
    }

    #[test]
    fn cleanup_preserves_non_empty_stale_dir() {
        // AC#2: non-empty stale session → directory survives (data-loss guard).
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("sessions");
        std::fs::create_dir_all(&root).unwrap();
        let stale_dir = make_stale_session(&root, "uuid-b");
        let stale_recipe_path = stale_dir.join("recipe.json");
        let resume_target = tmp.path().join("other.json");
        std::fs::write(&resume_target, b"{}").unwrap();

        cleanup_orphaned_session_dir(
            Some(&stale_recipe_path),
            &resume_target,
            false, // non-empty
            &root,
        );
        assert!(stale_dir.exists(), "non-empty dir must survive");
    }

    #[test]
    fn cleanup_skips_when_resume_target_is_same_path() {
        // AC#3: stale == resume target (direct ==) → no deletion.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("sessions");
        std::fs::create_dir_all(&root).unwrap();
        let stale_dir = make_stale_session(&root, "uuid-c");
        let stale_recipe_path = stale_dir.join("recipe.json");

        cleanup_orphaned_session_dir(
            Some(&stale_recipe_path),
            &stale_recipe_path, // same path
            true,
            &root,
        );
        assert!(stale_dir.exists(), "same-path must not trigger deletion");
    }

    #[test]
    fn cleanup_skips_dir_outside_sessions_root() {
        // C1 guard: stale dir outside sessions root → no deletion.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("sessions");
        std::fs::create_dir_all(&root).unwrap();
        let external_dir = tmp.path().join("external-session");
        std::fs::create_dir_all(&external_dir).unwrap();
        let external_recipe_path = external_dir.join("recipe.json");
        std::fs::write(&external_recipe_path, b"{}").unwrap();
        let resume_target = tmp.path().join("other.json");
        std::fs::write(&resume_target, b"{}").unwrap();

        cleanup_orphaned_session_dir(Some(&external_recipe_path), &resume_target, true, &root);
        assert!(
            external_dir.exists(),
            "dir outside sessions_root must not be deleted"
        );
    }

    #[test]
    fn cleanup_skips_when_stale_recipe_path_is_none() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("sessions");
        std::fs::create_dir_all(&root).unwrap();

        // No stale recipe path → pure no-op, must not panic.
        cleanup_orphaned_session_dir(None, &tmp.path().join("resume.json"), true, &root);
    }

    #[test]
    fn cleanup_silent_when_dir_already_gone() {
        // NotFound on remove_dir_all → silent, no panic.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("sessions");
        std::fs::create_dir_all(&root).unwrap();
        // Create then manually delete to simulate "already gone".
        let stale_dir = make_stale_session(&root, "uuid-d");
        let stale_recipe_path = stale_dir.join("recipe.json");
        std::fs::remove_dir_all(&stale_dir).unwrap();
        let resume_target = tmp.path().join("other.json");
        std::fs::write(&resume_target, b"{}").unwrap();

        // stale recipe path still points to the gone dir; canonicalize of the
        // stale_dir will return NotFound → silent return.
        cleanup_orphaned_session_dir(Some(&stale_recipe_path), &resume_target, true, &root);
        // Should not panic — that's the assertion.
    }

    #[test]
    fn cleanup_skips_when_stale_and_target_share_parent() {
        // Parent-equality edge: stale and resume target in the same parent
        // directory but different filenames. The sessions-root guard already
        // prevents deletion here because the shared parent IS the sessions
        // root in this contrived case — but a deeper nesting under root still
        // allows the orphan to be cleaned (they are in different uuid dirs).
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("sessions");
        std::fs::create_dir_all(&root).unwrap();
        // Two sessions under the same root, different uuid dirs.
        let stale_dir = make_stale_session(&root, "uuid-e");
        let target_dir = make_stale_session(&root, "uuid-f");
        let stale_recipe_path = stale_dir.join("recipe.json");
        let resume_target = target_dir.join("recipe.json");

        cleanup_orphaned_session_dir(Some(&stale_recipe_path), &resume_target, true, &root);
        assert!(!stale_dir.exists(), "stale orphan should be deleted");
        assert!(target_dir.exists(), "resume target dir must be preserved");
    }
    // ---- workspace record commands (issue #1392 review) ----

    #[test]
    fn resolve_registry_key_canonicalizes_live_paths_and_keeps_dangling_verbatim() {
        let root = tempfile::tempdir().expect("tempdir");
        let live = root.path().join("live");
        std::fs::create_dir(&live).expect("mkdir");
        assert_eq!(
            resolve_registry_key(live.to_str().expect("utf8")),
            std::fs::canonicalize(&live).expect("canonicalize"),
            "an existing directory resolves to its canonical spelling"
        );
        let gone = root.path().join("gone");
        assert_eq!(
            resolve_registry_key(gone.to_str().expect("utf8")),
            gone,
            "a dangling echo stays verbatim (the recorded spelling)"
        );
    }

    #[test]
    fn rename_title_trims_and_refuses_empty() {
        assert_eq!(rename_title("  New  "), Ok("New"));
        assert!(rename_title("   ").is_err());
        assert!(rename_title("").is_err());
    }

    #[test]
    fn echoed_renames_and_removes_survive_a_canonical_drift_between_key_and_disk() {
        // The listing echoes the RECORDED spelling; a spelling that
        // canonicalizes to something OTHER than the stored key (a
        // junction swapped under the path, or a record whose stored
        // spelling predates the filesystem's final form -- on Windows the
        // canonical form carries the verbatim prefix) must not strand the
        // user action: the rename and the remove both retry the verbatim
        // echo on a canonical-key miss.
        let root = tempfile::tempdir().expect("registry dir");
        let registry = crate::workspace::WorkspaceRegistry::new(
            root.path().join(crate::workspace::WORKSPACES_FILE_NAME),
        );
        let dir = root.path().join("Real");
        std::fs::create_dir(&dir).expect("mkdir");
        // A record whose stored spelling is NOT the directory's canonical
        // form (canonicalize below returns a different spelling than the
        // plain one stored here).
        registry
            .record_at(&dir, Some("Seed"), true, 1_000)
            .expect("record");

        let echo = dir.to_string_lossy().into_owned();
        rename_registry_record(&registry, &echo, "T").expect("rename lands");
        assert_eq!(registry.all().0[0].title.as_deref(), Some("T"));
        remove_registry_record(&registry, &echo).expect("remove lands");
        assert!(
            registry.all().0.is_empty(),
            "the record is gone despite the drift"
        );
    }

    #[test]
    fn echoed_memory_toggles_survive_a_canonical_drift_between_key_and_disk() {
        // The same echoed-path rule as the rename and remove faces, mounted
        // for the memory toggle (issue #1529): a record stored under a
        // spelling the re-canonicalized key misses must not strand the
        // toggle -- the strict write retries the verbatim echo before
        // surfacing the refusal.
        let root = tempfile::tempdir().expect("registry dir");
        let registry = crate::workspace::WorkspaceRegistry::new(
            root.path().join(crate::workspace::WORKSPACES_FILE_NAME),
        );
        let dir = root.path().join("Real");
        std::fs::create_dir(&dir).expect("mkdir");
        registry
            .record_at(&dir, Some("Seed"), true, 1_000)
            .expect("record");

        let echo = dir.to_string_lossy().into_owned();
        set_memory_registry_toggle(&registry, &echo, false).expect("toggle lands");
        assert!(
            !registry.memory_enabled(std::path::Path::new(&echo)),
            "the opt-out landed despite the drift"
        );
        set_memory_registry_toggle(&registry, &echo, true).expect("toggle back");
        assert!(
            registry.memory_enabled(std::path::Path::new(&echo)),
            "the opt-in landed despite the drift"
        );
    }

    // Issue #1481: the flag's only wire hop. The envelope projection must
    // carry the degraded flag through, or the sweep judges on a
    // permanently-false flag -- pinned here at the command's plain body,
    // one layer above the registry's three-face test.
    #[test]
    fn the_listing_command_carries_the_degraded_flag_onto_the_wire() {
        let root = tempfile::tempdir().expect("registry dir");
        let registry = crate::workspace::WorkspaceRegistry::new(
            root.path().join(crate::workspace::WORKSPACES_FILE_NAME),
        );
        let dir = root.path().join("Alpha");
        std::fs::create_dir(&dir).expect("mkdir");
        registry
            .record_at(&dir, Some("Seed"), true, 1_000)
            .expect("record");
        let listing = workspace_listing(&registry);
        assert_eq!(listing.workspaces.len(), 1);
        assert!(!listing.degraded, "a healthy read carries the flag false");
        std::fs::write(
            root.path().join(crate::workspace::WORKSPACES_FILE_NAME),
            "{ not json",
        )
        .expect("corrupt");
        let listing = workspace_listing(&registry);
        assert!(
            listing.workspaces.is_empty(),
            "the tolerant read still empties the rows"
        );
        assert!(
            listing.degraded,
            "the corrupt read carries the flag true -- the tell"
        );
    }

    // Issue #1530's firing contract, pinned as a truth table: the settled
    // outcomes (Materialized and Textual) project their reply text; Failed
    // and Cancelled carry no settled facts and never fire an extraction.
    // (The command's remaining gates -- the external-turn arm and the
    // bound workspace -- wrap this projection; they are wiring, not
    // decision, and ride the fire block they guard.)
    #[test]
    fn the_extraction_firing_contract_projects_settled_replies_only() {
        let materialized = TurnOutcome::Materialized {
            promotions: vec![],
            viz: None,
            body: Some("settled materialized".to_string()),
            assumption: None,
        };
        assert_eq!(
            settled_reply_for_extraction(&materialized).as_deref(),
            Some("settled materialized")
        );
        let textual = TurnOutcome::Textual {
            text_kind: crate::model::TextKind::Agent,
            body: "settled textual".to_string(),
            assumption: None,
        };
        assert_eq!(
            settled_reply_for_extraction(&textual).as_deref(),
            Some("settled textual")
        );
        let failed = TurnOutcome::Failed(crate::model::TurnFailure::Execute {
            detail: "step cap".to_string(),
        });
        assert!(
            settled_reply_for_extraction(&failed).is_none(),
            "a failed turn carries no settled facts"
        );
        assert!(
            settled_reply_for_extraction(&TurnOutcome::Cancelled(None)).is_none(),
            "a cancelled turn carries no settled facts"
        );
    }
}

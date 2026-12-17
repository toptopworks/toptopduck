//! Cross-session persistence (ADR-0034/0036/0042): the `recipe.json` recipe.
//!
//! A session bound to a `recipe.json` path rewrites the whole recipe atomically on
//! every terminal turn / source lifecycle event (ADR-0034 per-turn atomic
//! write). Resume reads the recipe back, verifies each source's fingerprint
//! (ADR-0035/0042; the v2 source hash, with a pre-v2 bare hash allowed as an
//! algorithm upgrade), and eagerly re-executes the productive SQL
//! chain (ADR-0034) -- LLM-free, the SQL and disambiguation choices already
//! live in the recipe.
//!
//! - [`recipe`] -- the durable model (what persists, what does NOT).
//! - [`io`] -- atomic temp+rename whole-file write + version-checked read.
//! - [`listing`] -- session-list metadata derivation from a sessions-root scan.
//! - [`migration`] -- forward migration pipeline for older `format_version`
//!   (ADR-0036 Decision 1).
//! - [`organization`] -- pin/archive sidecar `index.json` (ADR-0127): shell
//!   layer organization state, outside the `recipe.json` content domain.
//! - [`registry`] -- in-process single-writer enforcement (ADR-0035 Decision 3, #50):
//!   tracks the canonical `recipe.json` paths currently open in this process.

pub mod io;
pub mod listing;
pub mod memory;
pub mod migration;
pub mod organization;
pub mod recipe;
pub mod registry;
pub mod transcript;

pub use io::{
    read_recipe, read_recipe_document, read_session, save_atomic, write_recipe_header, LoadError,
    LoadedSession, RecipeDocument, SaveError,
};
pub(crate) use listing::{
    default_sessions_root, default_user_memory_root, default_workspaces_root, validate_sessions_dir,
};
pub use listing::{
    list_session_metadata, scan_sessions_dir, scan_sessions_dir_including_archived, RecipePath,
    SessionMetadata, SessionsRoot, SourceSummary,
};
pub use migration::{migrate_to_v7, split_v7_to_v8, MigrationError};
pub use recipe::{
    ProductiveTurn, Recipe, RecipeError, RecipeOutcome, RecipePromotion, RecipeTurn,
    RecipeTurnPromotions, SourceRef, LEGACY_RECIPE_FILE_NAME, RECIPE_FILE_NAME,
    RECIPE_FORMAT_VERSION,
};
pub use registry::{canonicalize_recipe, release, try_acquire};
pub use transcript::{transcript_path_for, TranscriptEntry, TranscriptLine, TRANSCRIPT_FILE_NAME};

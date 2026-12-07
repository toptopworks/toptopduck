// Workspace reference candidates for the composer "@" picker (ADR-0160 D4),
// mirroring the Rust `workspace::references::WorkspaceReferenceRow`.

export interface WorkspaceReferenceRow {
  // Workspace-relative path with `/` separators -- the spelling the
  // model-facing read tools consume.
  path: string;
  // The final path segment (the picker's name column).
  name: string;
  is_dir: boolean;
}

# Contributing to TOPTOPDuck

Thanks for taking a look at TOPTOPDuck. Whether you fix a typo, improve docs, or tackle an analysis bug, every contribution helps.

## Where to Start

1. Browse [open issues](https://github.com/toptopworks/toptopduck/issues) and pick one that is not already assigned or in progress. Read the full report and comments, not just the labels.
2. Comment on the issue to align on scope before writing code, so nobody duplicates the effort.
3. Fork the repo and create a branch following the [git-flow conventions](./docs/agents/git-flow.md) (see [Branch Naming](#branch-naming) below).
4. Open a PR against `develop` with `Closes #<issue>` in the description.
5. If you are not sure what to pick, start with an issue that has clear reproduction steps or a small, well-scoped change.

## Development Setup

### Prerequisites

- Node.js 22 (with npm)
- Rust `1.98.0` — pinned by [`rust-toolchain.toml`](./rust-toolchain.toml) ([`rustup`](https://rustup.rs) recommended)
- [Tauri v2 system dependencies](https://tauri.app/start/prerequisites/)

### Run Locally

```sh
npm install            # Install frontend dependencies
npm run tauri dev      # Launch the desktop app (dev mode)
```

Useful commands:

```sh
npm run dev            # Frontend only (Vite, port 1420)
npm run build          # Type check + frontend build
npm test               # Frontend tests (Vitest)
npm run rust:test      # Rust tests (builds and stages the acp-bridge sidecar first)
npm run check:all      # Full gate before opening a PR
```

See [README.md](./README.md#available-scripts) for the complete script list.

## Project Layout

| Path | Purpose |
|---|---|
| `src/` | React frontend (Vite, TypeScript, Tailwind CSS, Radix UI) |
| `src-tauri/` | Tauri v2 shell and Rust core (sessions, runtime, gateway, plugins, skills) |
| `crates/acp-bridge/` | Transport sidecar that bridges external CLI runtimes back to the app gateway |
| `crates/bounded-line/` | Bounded line-reading helper crate |
| `docs/adr/` | Architecture decision records |
| `docs/agents/` | Collaboration conventions (branching, issues, triage, domain docs) |
| `scripts/` | Build, staging, and check scripts |
| `src/locales/` | UI string catalogs (`en-US.json`, `zh-CN.json`) |

## Making Changes

### Branch Naming

This repo uses git-flow (AVH edition) on top of GitHub issues. Tie every feature or bugfix branch to an issue:

- `feature/<issue#>-<slug>` — e.g. `feature/42-excel-rectify`
- `bugfix/<issue#>-<slug>`
- `release/<version>` / `hotfix/<version>` — maintainers only

See [docs/agents/git-flow.md](./docs/agents/git-flow.md) for the full lifecycle.

### Scope

Keep PRs focused. A docs-only PR should not include unrelated code changes. A bug fix should not also refactor nearby modules unless that refactor is required for the fix.

### Commits

Use Conventional Commits — `type(scope): subject`, matching the existing log:

- `docs(adr): record session storage split`
- `fix(composer): reopen the @ picker on edits inside a reference token`
- `feat(plugins): install plugins from public GitHub repositories`

### Tests

Run the checks that match your change; before opening a PR, run the full gate:

```sh
npm run check:all
```

This covers the frontend build, lint, i18n parity, design lint, Vitest, and Rust fmt / clippy / test. For faster iteration:

```sh
npm test
npm run lint
npm run rust:test
npm run rust:fmt:check
npm run rust:clippy
```

Test quality matters more than test count:

- Exercise production code or mounted components and assert observable behavior, state changes, or errors. Mock external boundaries (keychain, filesystem, network), not the behavior under test.
- For a regression, extend the existing behavior suite instead of adding a second snapshot of the same wiring.
- Tests should fail for the right reason: if you change the logic under test and the test still passes, it is not pinning anything.
- New UI strings must be added to both `src/locales/en-US.json` and `src/locales/zh-CN.json` (`npm run i18n:check` gates parity).

### Documentation

- User-facing docs: `README.md` and `README.zh-CN.md` (keep both in sync)
- Contributor docs: this file, `AGENTS.md`, and `docs/agents/`
- Domain and design docs: `CONTEXT.md`, `docs/adr/`, and `DESIGN.md`

### Architecture Changes

If your change reverses or establishes a recorded decision, open or update an ADR in `docs/adr/` before merge. Flag conflicts with existing ADRs rather than silently overriding them. For UI work, follow the design system in `DESIGN.md` — read the relevant sections before writing `.tsx` / `.css`, and self-audit against its tokens afterwards.

## Pull Requests

1. Push your branch to your fork.
2. Open a PR against `develop`.
3. Link the related issue in the PR description (`Closes #<issue>`).
4. Explain what changed, how you tested it, and include screenshots for UI changes.
5. Keep the PR small and focused; smaller PRs are easier to review and merge.

## What We Are Looking For

- Documentation improvements and English / Simplified Chinese translations
- Reproducible bug fixes with clear before/after behavior
- Tests for non-trivial logic changes
- Plugin, skill, and MCP server examples that exercise the extensibility surface
- UI fixes that follow `DESIGN.md`

## Community

- [GitHub Issues](https://github.com/toptopworks/toptopduck/issues) — bug reports, feature requests, and discussion
- [Releases](https://github.com/toptopworks/toptopduck/releases) — pre-built installers and release notes

## Documentation Map

- [CONTEXT.md](./CONTEXT.md) — domain language and unified context
- [docs/adr/](./docs/adr/) — architecture decision records
- [docs/agents/](./docs/agents/) — agent collaboration conventions (branching, issues, triage, domain docs)
- [DESIGN.md](./DESIGN.md) — design system for UI work
- [AGENTS.md](./AGENTS.md) — instructions for AI coding agents working in this repo

## License

By contributing, you agree that your contributions are licensed under the [GNU Affero General Public License v3.0](./LICENSE).

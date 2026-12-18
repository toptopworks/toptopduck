# TOPTOPDuck

<div align="center">

<img src="src-tauri/icons/icon.png" width="160" />

**Local-first AI data analysis agent for your desktop — your datasets stay on your machine; only what you send to your LLM leaves it.**

[![CI](https://github.com/toptopworks/toptopduck/actions/workflows/ci.yml/badge.svg)](https://github.com/toptopworks/toptopduck/actions/workflows/ci.yml)
[![License: AGPL-3.0](https://img.shields.io/badge/License-AGPL--3.0-blue.svg)](./LICENSE)
[![Release](https://img.shields.io/github/v/release/toptopworks/toptopduck)](https://github.com/toptopworks/toptopduck/releases)
![Platform](https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux-lightgrey)
![Built with Tauri v2](https://img.shields.io/badge/built%20with-Tauri%20v2-24C8D8?logo=tauri&logoColor=white)

[Features](#features) • [Privacy](#how-the-privacy-boundary-works) • [Installation](#installation) • [Quick Start](#quick-start) • [Scripts](#available-scripts) • [Tech stack](#tech-stack) • [Contributing](#contributing) • [License](#license)

English | [简体中文](./README.zh-CN.md)

<!-- TODO: app screenshot once available
![TOPTOPDuck](docs/assets/screenshot.png)
-->

</div>

TOPTOPDuck is a data analysis agent: ask questions in natural language, and the agent autonomously picks the right tools to get the job done. Built-in DuckDB SQL tools cover querying, cleaning, aggregation, and descriptive statistics. The toolbox extends through MCP servers, CLI tools (including auto-detected built-in ones), agent skills, and installable plugins. Sessions run on the built-in bring-your-own-key (BYOK) agent loop or on external CLI agents. Your datasets stay local — only the schema, a small sample, and the query go to the LLM you configure.

## Features

### Analysis

- **Built-in DuckDB SQL tools** — query, clean, aggregate, and run descriptive statistics; results can be materialized as named intermediate results with lineage.
- **Directory datasets** — reference a directory's parquet files recursively as a dataset without copying; the definition tracks the directory's current contents.
- **Vega-Lite charts** — schema-validated JSON specs rendered in the app.
- **Deliverable artifacts** — HTML and Markdown previewed inline; PDF, DOCX, XLSX, and PPTX shown as cards and opened externally.
- **Honest capability boundaries** — default capabilities are bounded by native DuckDB SQL; with no matching tool it says no and suggests in-scope alternatives instead of making things up.
- **Offline by default** — DuckDB extensions ship bundled with the app and loading data requires no network; extension installs are opt-in (default: off).

### Agent & runtimes

- **A real analysis agent** — the agent chooses tools on its own per question: tabular analysis defaults to built-in DuckDB SQL; beyond DuckDB's reach it automatically reaches for configured external tools (MCP servers or CLI tools).
- **Dual agent runtimes** — sessions run on the built-in BYOK agent loop or on an external CLI agent (Claude Code, Codex, Gemini CLI, Qwen Code, opencode, or custom ACP-compatible adapters); runtimes can be switched at any turn boundary.
- **Sub-agent delegation** — the built-in runtime can delegate work to sub-agents defined as single Markdown files.

### Extensibility

- **MCP servers** — stdio, SSE, and HTTP transports; secret values live in the OS keychain and non-secret config in the app config.
- **CLI tools** — user-registered definitions plus built-in ones auto-detected on PATH; executed directly via argv, never through a shell.
- **Skills** — prompt bundles following the Agent Skills specification; picked with `/` (all) or `$` (skills) and loaded progressively (metadata always, body on invoke, companion files on demand); built-in skills ship with the app.
- **Plugins** — install a local skill bundle or a public GitHub repository; a plugin packages skills and MCP servers as one distribution unit, with update, rollback, uninstall, and per-component enablement. A plugin marketplace is coming soon.

### Sessions & workspace

- **Resumable sessions** — every session persists its recipe locally and replays it on reopen.
- **Workspaces & `@` references** — each session binds an immutable working directory (user folder, recent workspace, or a named workspace); in the composer, `@` references datasets and workspace files or directories as plain text.
- **Cross-session memory** — workspace-level and user-level memory stored as local Markdown files; memory injection is on by default, automatic extraction is off by default.
- **Desktop integration** — tray residency, signed auto-update with an in-app update notes dialog, and an English / Simplified Chinese UI.

## How the privacy boundary works

| Stays on your machine | Sent to the LLM |
|---|---|
| Full datasets (Excel / CSV / JSON / Parquet) | Table schema |
| DuckDB queries and results | Minimal sample rows (adjustable) |
| Generated results and artifacts | Your natural-language question |

LLM access is BYOK: you configure your own API profiles (Anthropic protocol or any OpenAI-compatible endpoint — DeepSeek, GLM, Qwen, Ollama, etc.), and keys are stored in the OS keychain.

- App-initiated network access is limited to the configured LLM endpoint and any MCP servers you enable.
- External CLI runtimes and CLI tools run as separate third-party processes with their own network behavior.
- DuckDB extension installs are opt-in (default: off).

## Installation

### Pre-built binaries

Download the latest release for your platform from [Releases](https://github.com/toptopworks/toptopduck/releases):

- **macOS**: `.dmg` (Universal)
- **Windows**: `.msi` / `.exe`
- **Linux**: `.deb` / `.rpm` / `.AppImage`

### Build from source

Prerequisites: Node.js 22 (with npm), the Rust toolchain pinned to `1.98.0` by `rust-toolchain.toml` ([`rustup`](https://rustup.rs) recommended), and the [Tauri v2 system dependencies](https://tauri.app/start/prerequisites/).

```sh
npm install            # Install frontend dependencies
npm run tauri dev      # Launch the desktop app (dev mode)
npm run tauri build    # Build the desktop installer
```

## Quick Start

1. Launch the app and open **Settings** — configure an API profile (Anthropic protocol or any OpenAI-compatible endpoint — DeepSeek, GLM, Qwen, Ollama, etc.); keys are stored in the OS keychain.
2. Import a dataset — Excel, CSV, JSON, or Parquet. A directory of parquet files can be added as a directory dataset, and Excel imports ask you to confirm which sheets to include.
3. Ask a question in natural language — the agent picks tools on its own and answers from your local data.

### Extend (optional)

In **Settings** you can install plugins, manage skills, enable automatic memory extraction, and pick an external CLI runtime if you use one.

### Local tools (optional)

Install any of these on your `PATH` and the app detects and registers them automatically as built-in CLI tools:

- **Python** — run data cleaning and transformation scripts. No library ecosystem is bundled; packages install into the session directory without touching the global environment.
- **pandoc** — convert documents between formats (Markdown, HTML, DOCX, PPTX, and more).
- **office-cli** — process and generate Office documents.

## Available scripts

| Command | Description |
|---|---|
| `npm run dev` | Frontend only (Vite, port 1420) |
| `npm run tauri dev` | Full Tauri app |
| `npm run build` | Type check + frontend build |
| `npm run tauri build` | Desktop installer |
| `npm test` | Frontend tests (Vitest) |
| `npm run lint` | Frontend lint (ESLint) |
| `npm run format` | Frontend lint auto-fix |
| `npm run i18n:check` | Locale parity check |
| `npm run i18n:extract` | Extract UI strings to `src/locales/en-US.json` |
| `npm run rust:test` | Rust tests (repo root, includes `crates/*` members and feature-gated test fixtures; builds and stages the `acp-bridge` sidecar first) |
| `npm run rust:fmt:check` | Rust formatting check |
| `npm run rust:clippy` | Rust lint across the workspace (`-D warnings`) |
| `npm run check:all` | Full gate: build + lint + i18n check + design lint + frontend tests + Rust fmt / clippy / test |
| `npm run knip` | Unused files and exports check |
| `npm run jscpd` | Duplicate-code scan |

## Tech stack

| Layer | Technology |
|---|---|
| Desktop framework | Tauri v2 (Rust core + web frontend) |
| Data engine | Embedded DuckDB (official Rust binding, bundled) |
| Frontend | React 19 + Vite + TypeScript + Tailwind CSS v4 + Radix UI; react-intl for English / Simplified Chinese |
| Visualization | Vega-Lite (JSON, schema-validated) + Vega-Embed |
| LLM access | Built-in BYOK agent loop + external CLI runtimes (ACP / native protocols) + MCP / CLI tool gateway |
| Runtime bridge & plugins | `crates/acp-bridge` (external runtime → gateway transport) + in-app plugin / skill engine |
| Testing | Vitest (frontend) / `npm run rust:test` (Rust) |

## Contributing

Contributions are welcome — see [CONTRIBUTING.md](./CONTRIBUTING.md) for development setup, branching, tests, and documentation links.

## License

This project is licensed under the GNU Affero General Public License v3.0 — see [LICENSE](./LICENSE) for details.

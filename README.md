# TOPTOPDuck

<div align="center">

<img src="src-tauri/icons/icon.png" width="160" />

**Local-first AI data analysis agent for your desktop — your data stays on your machine.**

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

TOPTOPDuck is a desktop data analysis agent. Ask a question in plain language and it chooses the tools it needs to answer. Built-in DuckDB SQL tools handle querying, cleaning, aggregation, and descriptive statistics; MCP servers, CLI tools (including built-in ones detected on your machine), skills, and plugins add anything else. Sessions run either on the built-in agent loop with your own LLM key (BYOK) or on an external CLI agent. Your data stays local — only the table schema, a small sample, and the question go to the LLM you configure.

## Features

### Analysis

- **DuckDB SQL tools**: query, clean, aggregate, and summarize data. Results can be materialized as named intermediate results, with their derivation kept.
- **Directory datasets**: treat a directory of parquet files as one dataset, read recursively and without copying. The dataset follows whatever is in the directory.
- **Charts**: Vega-Lite JSON specs (schema-validated) render inside the app.
- **Deliverable files**: HTML and Markdown preview inline; PDF, DOCX, XLSX, and PPTX appear as cards and open in external apps.
- **Capability limits**: the default toolset stops at DuckDB SQL. When no configured tool can answer, the agent says so and suggests what it can do instead.
- **Offline by default**: DuckDB extensions are bundled, so loading data needs no network. Installing new extensions is opt-in and off by default.

### Agent & runtimes

- **Tool selection**: the agent picks tools per question. Tabular work goes to DuckDB SQL first; when a task needs more, it uses configured MCP servers or CLI tools.
- **Two runtimes**: use the built-in BYOK loop or an external CLI agent (Claude Code, Codex, Antigravity CLI, Qwen Code, opencode, or a custom ACP-compatible adapter). You can switch runtimes between turns.
- **Sub-agents**: the built-in runtime can hand work to sub-agents, each defined in a single Markdown file.

### Extensibility

- **MCP servers**: stdio, SSE, or HTTP. Secrets go to the OS keychain; the rest of the config stays in application settings.
- **CLI tools**: register your own, or let the app pick up built-in ones found on your PATH. Commands run directly with argv, without a shell.
- **Skills**: prompt bundles in the Agent Skills format. Open the picker with `/` for all skills or `$` for skills only; metadata is always loaded, the body loads on invoke, and companion files load on demand. A set of built-in skills ships with the app.
- **Plugins**: install from a local bundle or a public GitHub repository. One plugin can package skills and MCP servers together, and you can update it, roll back, uninstall, or toggle components individually. A plugin marketplace is coming soon.

### Sessions & workspace

- **Sessions**: saved locally and resumed later by replaying their recipe.
- **Workspaces and `@` references**: each session has one fixed working directory (your chosen folder, a recent workspace, or a named workspace). In the composer, type `@` to reference a dataset or a workspace file or folder as plain text.
- **Memory**: workspace and user memory are kept as local Markdown files. Memory is injected by default; automatic extraction is off unless you turn it on.
- **Desktop behavior**: closing the window keeps the app in the system tray; updates are signed and include in-app release notes; the UI is available in English and Simplified Chinese.

## How the privacy boundary works

| Stays on your machine | Sent to the LLM |
|---|---|
| Full datasets (Excel / CSV / JSON / Parquet) | Table schema |
| DuckDB queries and results | Minimal sample rows (adjustable) |
| Generated results and artifacts | Your natural-language question |

LLM access is BYOK: add your own API profiles — Anthropic protocol or any OpenAI-compatible endpoint such as DeepSeek, GLM, Qwen, or Ollama. Keys are stored in the OS keychain.

- The app itself only connects to the LLM endpoint you configure and any MCP servers you enable.
- External CLI runtimes and CLI tools are separate third-party processes; their network activity is outside the app's control.
- DuckDB extension installation is opt-in and off by default.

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

1. Launch the app and open **Settings**. Add an API profile (Anthropic protocol or any OpenAI-compatible endpoint, such as DeepSeek, GLM, Qwen, or Ollama). Keys are stored in the OS keychain.
2. Import a dataset: Excel, CSV, JSON, or Parquet. You can also add a folder of parquet files as a directory dataset. For Excel, confirm the sheets you want.
3. Ask a question in natural language. The agent picks tools and answers from your local data.

### Extend (optional)

Settings also lets you install plugins, manage skills, turn on automatic memory extraction, and choose an external CLI runtime.

### Local tools (optional)

If any of these are on your `PATH`, the app detects them and registers them as built-in CLI tools:

- **Python**: run data cleaning and transformation scripts. No libraries are bundled; packages install into the session directory and leave your global environment untouched.
- **pandoc**: convert between document formats such as Markdown, HTML, DOCX, and PPTX.
- **office-cli**: work with and generate Office documents.

## Available scripts

| Command | Description |
|---|---|
| `npm run dev` | Frontend only (Vite, port 1420) |
| `npm run tauri dev` | Full Tauri app |
| `npm run build` | Type check + frontend build |
| `npm run tauri build` | Desktop installer |
| `npm test` | Frontend tests (Vitest) |
| `npm run rust:test` | Rust tests (`acp-bridge` built first) |
| `npm run check:all` | Full check: build, lint, i18n, all tests |

`rust:test` covers all workspace members under `crates/*` and the feature-gated test fixtures; `check:all` also runs design lint and Rust fmt / clippy.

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

See [CONTRIBUTING.md](./CONTRIBUTING.md) for development setup, branching, tests, and links to the architecture and design docs.

## License

Released under the GNU Affero General Public License v3.0. See [LICENSE](./LICENSE).

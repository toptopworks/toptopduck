# TOPTOPDuck

<div align="center">

<img src="src-tauri/icons/icon.png" width="160" />

**本地优先的 AI 数据分析 agent 桌面工具——数据集留在你的本机，只有你发给所配 LLM 的内容才会离开。**

[![CI](https://github.com/toptopworks/toptopduck/actions/workflows/ci.yml/badge.svg)](https://github.com/toptopworks/toptopduck/actions/workflows/ci.yml)
[![License: AGPL-3.0](https://img.shields.io/badge/License-AGPL--3.0-blue.svg)](./LICENSE)
[![Release](https://img.shields.io/github/v/release/toptopworks/toptopduck)](https://github.com/toptopworks/toptopduck/releases)
![Platform](https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux-lightgrey)
![Built with Tauri v2](https://img.shields.io/badge/built%20with-Tauri%20v2-24C8D8?logo=tauri&logoColor=white)

[核心特性](#核心特性) • [隐私边界](#隐私边界如何工作) • [安装](#安装) • [快速上手](#快速上手) • [常用脚本](#常用脚本) • [技术栈](#技术栈) • [贡献](#贡献) • [License](#license)

[English](./README.md) | 简体中文

<!-- TODO: 应用截图待补
![TOPTOPDuck](docs/assets/screenshot.png)
-->

</div>

TOPTOPDuck 是一个数据分析 agent：用自然语言提问，agent 自主选用合适的工具完成分析。内置 DuckDB SQL 工具覆盖查询、清洗、聚合与描述性统计；工具箱可通过 MCP 服务器、CLI 工具（含自动检测的内置项）、agent 技能与可安装插件扩展。会话由内置自带密钥（BYOK）agent 循环或外部 CLI agent 驱动。你的数据集留在本地——只有 schema、最小样本行和查询会发送给你配置的 LLM。

## 核心特性

### 分析

- **内置 DuckDB SQL 工具** —— 查询、清洗、聚合与描述性统计；结果可显式物化为具名中间结果并保留谱系。
- **目录数据集** —— 将一个目录下的 parquet 文件递归并集为数据集，不拷贝文件；定义每次读取目录现状。
- **Vega-Lite 图表** —— 经 schema 校验的 JSON 图表规格，在应用内渲染。
- **产物交付** —— HTML 与 Markdown 内嵌预览；PDF、DOCX、XLSX、PPTX 以卡片呈现并外部打开。
- **诚实的能力边界** —— 默认能力以原生 DuckDB SQL 为界；无匹配工具时诚实拒绝并给出 in-scope 替代，绝不编造结果。
- **默认离线** —— DuckDB 扩展随应用预打包，加载数据无需联网；扩展安装显式可选（默认 off）。

### Agent 与运行时

- **数据分析 agent** —— agent 根据提问自主选用工具：表格型分析默认走内置 DuckDB SQL，超出 DuckDB 能力时自动使用已配置的外部工具（MCP 服务器或 CLI 工具）。
- **双 agent 运行时** —— 会话由内置 BYOK agent 循环驱动，也可换选外部 CLI agent（Claude Code、Codex、Gemini CLI、Qwen Code、opencode 或自定义 ACP 兼容适配器）；任意轮次边界均可切换运行时。
- **子智能体委派** —— 内置运行时可将工作委派给以单个 Markdown 文件定义的子智能体。

### 扩展能力

- **MCP 服务器** —— stdio、SSE、HTTP 传输；秘密值存于 OS keychain，非秘密配置存于应用配置。
- **CLI 工具** —— 用户注册的定义，加上在 PATH 上自动检测的内置项；直接按 argv 执行，不经 shell。
- **技能** —— 遵循 Agent Skills 规范的提示包；经 `/`（全部）或 `$`（技能）选择，渐进披露（元数据常驻、正文调用时展开、附带文件按需读取）；内置技能随应用发行。
- **插件** —— 从本地技能包目录或 GitHub 公开仓库安装；一个插件把技能与 MCP 服务器打包为同一分发单位，支持更新、回滚、卸载与组件级启用。插件市场即将上线。

### 会话与工作区

- **可恢复会话** —— 每个会话在本地持久化其 recipe，重新打开时重放。
- **工作区与 `@` 引用** —— 每个会话绑定一个不可变工作目录（用户目录、最近工作区或命名工作区）；在 composer 中，`@` 以纯文本引用数据集与工作区文件或目录。
- **跨会话记忆** —— 工作区层与用户层记忆以本地 Markdown 文件存储；记忆注入默认开，自动提取默认关。
- **桌面集成** —— 托盘驻留、签名自动更新（含应用内更新说明弹窗）、英文 / 简体中文界面。

## 隐私边界如何工作

| 留在你的机器上 | 发送给 LLM |
|---|---|
| 完整数据集（Excel / CSV / JSON / Parquet） | 表结构（schema） |
| DuckDB 查询与结果 | 最小样本行（可调） |
| 生成的结果与产物 | 你的自然语言提问 |

LLM 接入为 BYOK：自行配置接入档案（Anthropic 协议或任意 OpenAI 兼容端点——DeepSeek、GLM、Qwen、Ollama 等），密钥存于 OS keychain。

- 应用主动联网仅限配置的 LLM 端点与你启用的 MCP 服务器。
- 外部 CLI 运行时与 CLI 工具是各自独立的第三方进程，网络行为归其自身。
- DuckDB 扩展安装显式可选（默认 off）。

## 安装

### 预编译安装包

从 [Releases](https://github.com/toptopworks/toptopduck/releases) 下载对应平台的最新安装包：

- **macOS**：`.dmg`（Universal）
- **Windows**：`.msi` / `.exe`
- **Linux**：`.deb` / `.rpm` / `.AppImage`

### 从源码构建

前置条件：Node.js 22（含 npm）、由 `rust-toolchain.toml` 锁定为 `1.98.0` 的 Rust 工具链（推荐 [`rustup`](https://rustup.rs)）、Tauri v2 系统依赖（[Tauri prerequisites](https://tauri.app/start/prerequisites/)）。

```sh
npm install            # 安装前端依赖
npm run tauri dev      # 启动桌面应用（开发模式）
npm run tauri build    # 产出桌面安装包
```

## 快速上手

1. 启动应用，打开 **设置** 配置 API 档案（Anthropic 协议或任意 OpenAI 兼容端点——DeepSeek、GLM、Qwen、Ollama 等）；密钥存于 OS keychain。
2. 导入数据——支持 Excel、CSV、JSON、Parquet。parquet 目录可作为目录数据集接入；Excel 导入会要求确认包含哪些 sheet。
3. 用自然语言提问——agent 自主选用工具，基于本地数据作答。

### 扩展能力（可选）

在 **设置** 中可安装插件、管理技能、开启记忆自动提取，或按需选用外部 CLI 运行时。

### 本地工具（可选）

将以下任一工具安装到 `PATH` 上，应用会自动检测并注册为内置 CLI 工具：

- **Python** —— 运行数据清洗与转换脚本。应用不捆绑库生态；依赖装在会话目录内，不污染全局环境。
- **pandoc** —— 文档格式互转（Markdown、HTML、DOCX、PPTX 等）。
- **office-cli** —— 处理与生成 Office 文档。

## 常用脚本

| 命令 | 说明 |
|---|---|
| `npm run dev` | 仅启动前端（Vite，端口 1420） |
| `npm run tauri dev` | 启动完整 Tauri 应用 |
| `npm run build` | 类型检查 + 前端构建 |
| `npm run tauri build` | 产出桌面安装包 |
| `npm test` | 运行前端测试（Vitest） |
| `npm run lint` | 前端静态检查（ESLint） |
| `npm run format` | 前端 lint 自动修复 |
| `npm run i18n:check` | 语言包一致性检查 |
| `npm run i18n:extract` | 提取界面文案到 `src/locales/en-US.json` |
| `npm run rust:test` | 运行 Rust 测试（仓库根执行，含 `crates/*` 成员与 feature 门控的测试夹具；先构建并 stage `acp-bridge` sidecar） |
| `npm run rust:fmt:check` | Rust 格式检查 |
| `npm run rust:clippy` | 全 workspace 的 Rust lint（`-D warnings`） |
| `npm run check:all` | 全量门禁：build + lint + i18n 检查 + design lint + 前端测试 + Rust fmt / clippy / test |
| `npm run knip` | 未使用的文件与导出检查 |
| `npm run jscpd` | 重复代码扫描 |

## 技术栈

| 层 | 技术 |
|---|---|
| 桌面框架 | Tauri v2（Rust 核心 + Web 前端） |
| 数据引擎 | 嵌入式 DuckDB（官方 Rust binding，bundled） |
| 前端 | React 19 + Vite + TypeScript + Tailwind CSS v4 + Radix UI；react-intl 支持英文 / 简体中文 |
| 可视化 | Vega-Lite（JSON、schema 校验）+ Vega-Embed |
| LLM 接入 | 内置 BYOK agent 循环 + 外部 CLI 运行时（ACP / 原生协议）+ MCP / CLI 工具网关 |
| 运行时桥接与插件 | `crates/acp-bridge`（外部运行时 → 网关传输）+ 应用内插件 / 技能引擎 |
| 测试 | Vitest（前端）/ `npm run rust:test`（Rust） |

## 贡献

欢迎贡献——开发环境、分支规范、测试与文档入口见 [CONTRIBUTING.md](./CONTRIBUTING.md)。

## License

本项目基于 GNU Affero General Public License v3.0 授权——详见 [LICENSE](./LICENSE)。

# TOPTOPDuck

<div align="center">

<img src="src-tauri/icons/icon.png" width="160" />

**本地优先的 AI 数据分析 agent 桌面工具——数据留在你的本机。**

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

TOPTOPDuck 是一款桌面端数据分析 agent。用自然语言提问，它会自己挑选合适的工具来回答。内置的 DuckDB SQL 工具负责查询、清洗、聚合和描述性统计；MCP 服务器、CLI 工具（含本机自动检测到的内置工具）、技能和插件可以继续扩展能力。会话可以跑在内置的 BYOK agent 循环上，也可以交给外部 CLI agent。数据保存在本地，只有表结构、少量样本行和提问会发给你配置的 LLM。

## 核心特性

### 分析

- **DuckDB SQL 工具**：查询、清洗、聚合和汇总数据；结果可以物化为具名中间结果，并保留计算来源。
- **目录数据集**：把某个目录下的 parquet 文件当成一个数据集，递归读取、不拷贝文件，内容随目录现状变化。
- **图表**：应用内渲染 Vega-Lite JSON 图表，规格经 schema 校验。
- **产物文件**：HTML 和 Markdown 可在应用内直接预览；PDF、DOCX、XLSX、PPTX 以卡片显示，点击用外部程序打开。
- **能力边界**：默认工具以 DuckDB SQL 为限；没有可用工具时，agent 会直接说明，并给出它能做的替代方案。
- **默认离线**：DuckDB 扩展随应用捆绑，加载数据不需要联网；新扩展的安装需要手动开启，默认关闭。

### Agent 与运行时

- **自主选工具**：agent 按问题选择工具。表格类分析优先用 DuckDB SQL；超出其能力时，再调用已配置的 MCP 服务器或 CLI 工具。
- **两种运行时**：可以用内置的 BYOK agent 循环，也可以用外部 CLI agent（Claude Code、Codex、Antigravity CLI、Qwen Code、opencode 或自定义 ACP 兼容适配器）。轮次之间可以切换。
- **子智能体**：内置运行时可以把任务委派给子智能体，每个子智能体就是一个 Markdown 文件。

### 扩展能力

- **MCP 服务器**：支持 stdio、SSE 和 HTTP 传输。密钥存在 OS keychain，其他配置存在应用设置里。
- **CLI 工具**：可以自己注册，也会自动发现 PATH 上的内置工具。命令直接按 argv 执行，不经过 shell。
- **技能**：遵循 Agent Skills 规范的提示包。输入 `/` 查看全部技能，输入 `$` 只看技能；元数据常驻，正文在调用时加载，附带文件按需读取。应用自带一批内置技能。
- **插件**：可以从本地技能包或 GitHub 公开仓库安装。一个插件可以把技能和 MCP 服务器打包在一起，支持更新、回滚、卸载和按组件启用。插件市场即将上线。

### 会话与工作区

- **会话**：会话保存在本地，重新打开时按 recipe 重放恢复。
- **工作区与 `@` 引用**：每个会话绑定一个固定工作目录，可选用户目录、最近工作区或命名工作区。在输入框里输入 `@`，可以按纯文本引用数据集、工作区文件或目录。
- **记忆**：工作区和用户两级记忆都存为本地 Markdown 文件。记忆注入默认开启，自动提取默认关闭。
- **桌面体验**：关闭窗口后应用留在系统托盘；更新包带签名，应用内可查看更新说明；界面支持英文和简体中文。

## 隐私边界如何工作

| 留在你的机器上 | 发送给 LLM |
|---|---|
| 完整数据集（Excel / CSV / JSON / Parquet） | 表结构（schema） |
| DuckDB 查询与结果 | 最小样本行（可调） |
| 生成的结果与产物 | 你的自然语言提问 |

LLM 接入采用 BYOK：在设置里添加自己的 API 档案，协议可选 Anthropic 或任意 OpenAI 兼容端点（DeepSeek、GLM、Qwen、Ollama 等）。密钥保存在 OS keychain。

- 应用本身只会连接你配置的 LLM 端点和启用的 MCP 服务器。
- 外部 CLI 运行时和 CLI 工具是独立的第三方进程，其网络行为不受应用控制。
- DuckDB 扩展安装需要手动开启，默认关闭。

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

1. 启动应用，打开**设置**，添加 API 档案（Anthropic 协议或任意 OpenAI 兼容端点，如 DeepSeek、GLM、Qwen、Ollama）。密钥保存在 OS keychain。
2. 导入数据集，支持 Excel、CSV、JSON、Parquet；也可以把存放 parquet 的目录作为目录数据集添加。导入 Excel 时会让你确认包含哪些 sheet。
3. 用自然语言提问。agent 会自行选择工具，基于本地数据给出答案。

### 扩展能力（可选）

在**设置**里还可以安装插件、管理技能、开启自动记忆提取，以及选用外部 CLI 运行时。

### 本地工具（可选）

把以下任意工具装到 `PATH` 上，应用会自动检测并注册为内置 CLI 工具：

- **Python**：运行数据清洗、转换脚本。应用不捆绑第三方库；依赖安装在会话目录里，不影响全局环境。
- **pandoc**：文档格式互转，如 Markdown、HTML、DOCX、PPTX。
- **office-cli**：处理和生成 Office 文档。

## 常用脚本

| 命令 | 说明 |
|---|---|
| `npm run dev` | 仅启动前端（Vite，端口 1420） |
| `npm run tauri dev` | 启动完整 Tauri 应用 |
| `npm run build` | 类型检查 + 前端构建 |
| `npm run tauri build` | 产出桌面安装包 |
| `npm test` | 运行前端测试（Vitest） |
| `npm run rust:test` | Rust 测试（先构建 `acp-bridge`） |
| `npm run check:all` | 全量检查：构建、lint、i18n、全部测试 |

`rust:test` 覆盖 `crates/*` 下全部 workspace 成员与 feature 门控测试夹具；`check:all` 另含 design lint 与 Rust fmt / clippy。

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

开发环境搭建、分支规范、测试和架构 / 设计文档入口见 [CONTRIBUTING.md](./CONTRIBUTING.md)。

## License

本项目采用 GNU Affero General Public License v3.0 授权，详见 [LICENSE](./LICENSE)。

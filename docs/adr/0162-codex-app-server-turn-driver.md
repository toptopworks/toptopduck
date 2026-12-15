# codex 运行时:app-server 轮次驱动与真实上下文占用

## Decision

1. **codex 轮次驱动整体切到 `codex app-server`。** 内置 codex 适配器单通道替换：不再走 `codex exec --json`，不做双通道回退；老版本或协议不兼容按 Runtime 失败显式暴露（日志带握手/方法名）。不引入 `codex-acp` 进程或 npm 依赖，只参考其 app-server 用法。
2. **每轮 spawn 一个 `codex app-server` 进程 + 新建 thread。** 保持 ADR-0076/0097 的无状态形态：每轮按 app 侧装配好的完整窗口作为 `turn/start` 的 user input；进程随轮结束退出，取消/看门狗沿用现有杀进程路径。不造常驻进程的空闲回收、崩溃重连、并发会话隔离面。
3. **Thread 不落盘。** `thread/start` 传 `ephemeral: true`，恢复无 rollout 残留形态（ADR-0128 为 `exec resume` 预留去掉 `--ephemeral` 的代价随通道退役一起回收）。
4. **协议建模与代码落点。** `StreamFormat` 新增 `CodexAppServer`、退役 `CodexEventStream`；codex 适配器 `argv = ["app-server"]`、`probe_argv = None`（轮次驱动与目录探测共用同一协议面）。新建 `codex_app_server.rs` 轮次驱动，复用共享的 `ndjson::NdjsonIo` / `process` 传输层；`app_server.rs` 保留探针的 `model/list` 查询（与轮次驱动遵守同一 app-server wire 约定）。删除 `codex_event_stream.rs` 及其 exec 专用解析。模型与思考强度走 `thread/start` / `turn/start` 参数（`model` / `effort`），不走 argv 覆盖；旧目录缓存因 wire tag 变化按既有损坏降级路径重探测。
5. **最小等价消费面。** 只消费支撑现有产品语义的通知：`item/completed` → 现有 trace/prose 映射（`agentMessage` / `reasoning` / `commandExecution` / `mcpToolCall`）；`thread/tokenUsage/updated` → 轮次账单 + 上下文占用；`turn/completed` / `turn/failed` → 终止判定。不接 item delta 流式、plan、compaction、审批请求 UI；app-server 发来的任何未建模 server request 一律拒绝并记日志，绝不挂起等待。gateway 工具审批仍走网关 inline。
6. **安全与注入姿态等价映射。** 启动参数仅注入 `-c projects={ "<cwd>" = { "trust_level" = "trusted" } }`（TOML 行内表，仅本会话、不落用户配置，对齐原 `--skip-git-repo-check`）；`thread/start` 传 `cwd`、`sandbox: "read-only"`、`approvalPolicy: "never"`、`ephemeral: true`、`model`、`config`（`mcp_servers` 桥接改用嵌套对象，保留 gateway 的 `default_tools_approval_mode = "approve"` 与 `model_reasoning_summary = "detailed"`）；`turn/start` 传 `threadId`、`input`（扁平化窗口文本）、`effort`。
7. **用量与占用口径取自真实通知。** 轮次账单取最新 `tokenUsage.total` 归一化为 ADR-0129 五字段（`input_tokens = inputTokens` 直取、缓存读写为子集、`reasoning` 为 0 时 `None`）；每轮新建 ephemeral thread，`total` 从 0 起算，终值即整轮累计值。上下文占用取最新 `tokenUsage.last` 归一化后的派生总量（`input_tokens + output_tokens`，与线上 `totalTokens` 等值）作分子、`modelContextWindow`（> 0 时）作分母，分母缺省才回落目录 stamp（ADR-0130）。无 `thread/tokenUsage/updated` 即该轮 usage 为 `None`、无占用（fail-closed，不落零账单/零占用）；后续出现 `total` 负差按断基线语义令该轮 usage 为 `None`、占用保留已得读数。
8. **测试与留档。** fake app-server（NDJSON JSON-RPC）夹具覆盖握手、`thread/start`、`turn/start`、item 映射、usage→账单+占用、fail-closed、终止、取消；删除 exec 专用测试。本机 codex 0.177.4 做不耗 token 的协议冒烟；真实模型轮次要另经确认。

## Context

codex 通道本轮出现「只问一个问题，占用环就 100%」的缺陷。实测会话（codex 0.177.4）一轮内发生 27 次模型往返：整轮累计 `input = 1,140,470`、`output = 19,848`（96.3% 缓存读），而最后一次请求的 `last_token_usage` 仅 `58,412 + 437 = 58,849` 输入输出。旧实现把 `turn.completed.usage` 当作「末个完成窗口的 occupancy 快照」，但该字段是整个 turn 所有往返的累计值，导致分子被放大 20 倍并越过窗口。

同时实证 `codex exec --json` 的 `ThreadEvent` 枚举只输出 `thread.started` / `turn.started` / `turn.completed` / `turn.failed` / `item.*` / `Error`，没有 `token_count`、`last_token_usage` 或 `model_context_window`；旧代码中 `token_count.updated` 兜底分支在 exec 流里永不命中。真实数据只在 codex app-server 协议面：`thread/tokenUsage/updated` 通知携带 `tokenUsage.last`、`tokenUsage.total` 与 `modelContextWindow`（参考实现 `codex-acp` 正是据此发 ACP `usage_update`，`used = last.totalTokens`、`size = modelContextWindow`）。

## Why

1. **协议面是唯一能同时给对账单和上下文的数据源。** exec 流只有整轮累计值；继续拿它当占用分子必然复现假 100%。app-server 的 `last` / `total` / `modelContextWindow` 三件套一次对齐两套语义。
2. **单通道替换优于双轨。** 保留 exec 回退意味着两套事件映射、两套测试/漂移面，且回退时占用又回到不可信状态；显式失败比静默降级诚实。
3. **每轮新进程 + ephemeral thread 与 app 侧全量窗口装配同构。** 不引入常驻进程生命周期，也不在 `CODEX_HOME` 留下与 app 会话重复的 rollout 文件。
4. **最小等价消费面控制迁移风险。** app-server 通知面远大于 exec；先对齐现状的 trace/prose/终止/账单/占用语义，新能力（delta、plan、审批 UI）另案，避免修 bug 变成产品迭代。
5. **服务端自报窗口优于目录表。** `modelContextWindow` 反映用户配置与 provider 生效值（例如配置 `model_context_window = 1,000,000` 后直接回传），目录表只能作为未上报时的兜底。

## Considered options

- **仅 fail-closed：codex 通道不出占用读数，保留 exec 驱动。** 改动最小、诚实，但丢失占用环这一产品面，且用户明确要走 app-server 拿真实读数。否决。
- **把 `codex-acp` 作为 ACP 适配器/依赖接入。** 现成可用，但引入 Node/npm 进程依赖，且其会话/权限/配置面与内置 codex 通道的网关注入、无状态窗口契约不一致；参考实现足够，不采纳为运行依赖。否决。
- **在 `exec --json` 流里继续等 `token_count`，或旁读 `~/.codex/sessions/*.jsonl`。** exec 流不发该事件；旁读依赖 codex 私有落盘格式与路径，最脆弱。否决。
- **常驻 app-server 进程跨轮复用 thread。** 省一次启动，但要造空闲回收、崩溃重连、会话切换隔离，且与 app 侧每轮全量窗口喂入契约冲突。否决。
- **保留 `exec --json` 回退路径。** 兼容旧版 codex，但维护两套驱动与失败判定面，静默降级会掩盖协议漂移。否决。
- **一次性接入 delta 流式 / plan / compaction / app-server 审批 UI。** 范围膨胀，与占用缺陷修复捆绑；未知 server request 拒绝并记日志即可避免挂死。否决（留候未来需求）。
- **继续用目录 stamp 作唯一分母。** 会忽略配置覆盖与 provider 生效窗口，且本次 `gpt-6.3-astra` 目录值 1,050,000 与 codex 生效值不一致。否决——通道自报优先、目录兜底。

## Consequences

- **取代/修订**：ADR-0094（codex `exec --json` 直连与 argv 注入）、ADR-0096 Decision 2（codex 探测专用面，现与 turn 共用 app-server）、ADR-0097 Decision 2（`CodexEventStream` 枚举更名 `CodexAppServer`）、ADR-0128（`exec resume` 续跑预留退役，rollout 落盘代价回收）、ADR-0129 Decision 2（codex 通道改为 `thread/tokenUsage/updated` 轮次终值）、ADR-0130 Decision 2（codex 占用分子取自 `last`、分母优先自报窗口）。
- **协议钉死面**：`initialize` / `thread/start` 线形已在本机 codex 0.177.4 真机冒烟；`turn/start` 与 `thread/tokenUsage/updated` / `item/completed` / `turn/completed` / `turn/failed` 通知线形按参考实现生成类型与 fake 夹具钉死（真实模型轮次尚未实跑）。后续 codex 协议漂移按 Runtime 失败暴露。
- **旧版 codex**：不具备 app-server 轮次协议（或握手/方法失败）时 codex 通道不可用，显式报 Runtime 失败；不提供 exec 回退。
- **turn-limit 续窗退役**：codex 自报 turn-limit（`turn/completed` failed）不再走 `exec resume` 续窗，直接按 Runtime 失败暴露——该信号无 live 来源（openai/codex#12336），原 `exec resume` 续跑通道随 exec 通道一并退役。
- **测试面**：`codex_event_stream` 集成测试与 `codex_fake_cli` 夹具改为 fake app-server JSON-RPC（并入既有 `codex_app_server_fake` 夹具）；`codex_probe` 探针测试面不变（仅枚举更名随目录缓存重构）。
- **占用与账单**：占用环恢复为真实上下文规模；轮卡账单仍为整轮累计值（与占用语义分离）；无用量通知的轮次保持 fail-closed。

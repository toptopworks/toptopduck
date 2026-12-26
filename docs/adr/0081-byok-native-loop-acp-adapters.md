# 运行时实现:BYOK Rust 原生循环 + ACP 优先 CLI 适配器

> 本 ADR「内置运行时 = Rust 原生 agent 循环」的实现形态决策**被 ADR-0107 取代**为 yoagent 进程内 agent 循环 crate；本 ADR「外部运行时 = 数据定义适配器引擎」、执行级兜底帽值（24 步 / 120s / 整轮取消）与对「借壳第三方 agent 进程」的否决**保留**——该否决的理由（key 过界、二进制依赖、他进程自觉）对第三方进程仍然成立，yoagent 是进程内 crate、非第三方进程。见 ADR-0107。

> 部分被 [ADR-0115](./0115-turn-watchdog-no-progress-replaces-whole-turn-wall-clock.md) 取代：Decision「墙钟 watchdog（默认 120s，对齐 ADR-0021 `REQUEST_TIMEOUT`）」**重写**为无进展看门狗——仅对 agent 自由活动段（生成）计时，轮次等待外部主体的段冻结；步数上限（24）、cancel = 整轮中止与 ADR-0021 对齐**保留**。详见 ADR-0115。

> 部分被 [ADR-0128](./0128-step-cap-window-continuation-native-resume.md) 取代：Decision「执行级兜底」中「步数上限（默认 24）」的触顶语义**重写**为触顶自动续窗（收敛提示 + 每轮次最多续 3 窗，第 4 次触顶仍 failed）；「步数上限（默认 24）」降为窗粒度预算保留，无进展看门狗与 cancel = 整轮中止**保留**。详见 ADR-0128。

## Decision

**内置运行时 = Rust 原生 agent 循环**，驱动现有 Provider 层（ADR-0064 anthropic/openai 协议，用各协议**原生 tool-calling**）；key 永不出进程（ADR-0029 不变量完整）。**外部运行时 = 数据定义适配器引擎**：每 CLI 一个纯数据定义（bin / argv builder / 流格式 / MCP 注入方式），通用引擎统一做检测 / 启动 / 解析；传输**优先 ACP**（stdio JSON-RPC；MCP server 描述符经 `session/new` 注入；`session/update` 的 tool_call 系列天然映射执行轨迹）；**每轮恒 `session/new` + 喂全量窗口化上下文**，不持 upstream session handle（运行时无状态，ADR-0076）。v1 验证 ACP 三件套 claude-code / gemini-cli / codex；qwen-code 列二批。**执行级兜底**：步数上限（默认 24）+ 墙钟 watchdog（默认 120s，对齐 ADR-0021 `REQUEST_TIMEOUT`），触顶该轮 failed/cancelled；cancel = 整轮中止（内置：interrupt token 扩至循环；外部：ACP `session/cancel` + SIGTERM fallback）。

## Context

ADR-0076 定双运行时；本 ADR 定两运行时的实现形态。内置循环两候选：Rust 自写，或拉起第三方 agent 进程注入 BYOK 配置（key 经环境变量过界、循环借壳）。外部运行时两候选：per-CLI 定制协议 plumbing，或数据定义适配器引擎 + 标准传输优先。ACP（stdio JSON-RPC 开放标准）自 2026 年起被 claude-code / gemini-cli / codex / copilot 等原生支持，MCP 注入与工具调用通知在协议内。

## Why

1. **Rust 原生循环守 ADR-0029**：key 仅在 Rust 进程，不过界；借壳方案要把 key 经环境变量交给第三方进程，是隐私边界实质性放宽。两协议皆有原生 tool-calling，循环本身并非最高成本项。
2. **M 契约纪律靠 system prompt + 网关强制**：自建循环可精确控制工具表装配与晋升纪律；借壳循环只能依赖对方进程的 prompt 遵守度。
3. **数据定义适配器**：加一个 CLI = 一个文件变更，通用引擎零 per-CLI 代码；ACP 优先使三个顶级 CLI 共享一套传输解析，per-CLI 验证成本压到行为层（历史失效开关、权限请求处置）。
4. **无状态 session/new 每轮**：resume / 切换 / 窗口管理全在 app 侧，与运行时正交（ADR-0076）；ACP 的 `session/load`（upstream 持久会话）刻意不用。
5. **执行级兜底是盲重试废止（ADR-0077）后的安全网**：agent 可能不收敛，步数 + 墙钟是最后防线；取值对齐 ADR-0021 复用既有超时语义。

## Considered options

- **BYOK 借壳第三方 agent 进程（配置注入 + 环境变量 key）**：循环免费但 key 过界、重依赖第三方二进制、M 纪律靠他进程自觉。**否决**。
- **借壳与自建双提供**：双路径的 M 契约 / 审批语义双轨维护。**否决**。
- **per-CLI 定制 plumbing（不 ACP 优先）**：三套流解析 + 三套 MCP 注入 plumbing，新增 CLI 再逐个加。**否决**。
- **v1 验证国内优先 CLI（qwen-code 等）**：qwen-code 不支持 ACP、需定制传输，首批验证成本最高；ACP 三件套以最低成本覆盖高端 + 全球免费档。**否决**——二批补。
- **无执行级上限（靠 agent 自律）**：runaway 循环成本 / 时长无界，违 ADR-0005 谱系。**否决**。

## Consequences

- **校准 ADR-0064**：Profile/Provider 层降为内置运行时的接入层（取代立场见 ADR-0076）；preflight（ADR-0070）语义不变。
- **延伸 ADR-0021**：cancel token 从单 SQL 中断扩至整轮中止（循环 + in-flight 工具调用）；`REQUEST_TIMEOUT` 升为执行级墙钟默认值。
- **校准 ADR-0044**：provider 错误分类并入传输层重试语义（瞬时 / 永久分类保留，不上达 agent）。
- **key 分发边界**：外部运行时用其自身鉴权（其自有登录 / 配置），app 的 Profile key 不注入外部运行时进程。
- **未决（实施期）**：适配器引擎模块边界、桥接进程形态、ACP `session/request_permission` 与网关审批对应（自动选取允许项，无可选项 = fail-fast）。
- **被 ADR-0095 校准**：wire 类型扩展（`NewSessionResult.config_options`）与 `AdapterSpec` 新增字段（`model_arg` / `effort_config_key`）均为纯数据增量；ACP 路径握手后追加的 `session/set_config_option` 是握手扩展步骤，不引入 upstream session 状态——「每轮恒 `session/new` + 不持 upstream session handle」的无状态语义不变。
- **被 ADR-0094 / ADR-0097 校准**：初版 v1 三件套中的 codex 经实测无原生 ACP 模式，改经原生 `exec --json` JSON 事件流直连（ADR-0094）；claude-code 的 `--acp` flag 经实测不存在，自 ACP 适配器集合移除，改经 stream-json 直连接入（ADR-0097）。ACP 适配器集合现为 antigravity-cli / qwen-code / opencode（原 gemini-cli 因上游弃用由 antigravity-cli 取代：binary `antigravity-cli`，argv `acp` 子命令）；「传输优先 ACP」由 ADR-0094 的流格式数据字段分派取代，零 per-CLI 代码不变量不变。
- **外部 CLI 权限层对网关桥接工具放行**：网关工具不得在到达网关前被 CLI 自身权限层预先拒绝——claude-code 以 `--allowedTools` 开放网关 server（deny 清单并存时 deny 优先，原生工具仍封死）、ACP 权限握手将携带网关 server 名前缀的工具名按内置信任面自动放行（对齐 ADR-0080 Decision 1 的四件套零审批）、codex 以 server 级 `default_tools_approval_mode="approve"` 豁免 exec 审批门（不动 shell 审批与 read-only 沙箱姿势，ADR-0094）；各 CLI 自身工具仍由各自权限层处置（ACP 权限握手 `NeedsApproval` 挂起既有 in-flow 审批卡、无超时上界），网关 gate 仍是调用时唯一强制点。
- **被 ADR-0115 校准**：墙钟 watchdog 重定义为无进展看门狗——仅对 agent 自由活动段（生成）计时；网关工具执行、审批挂起与外部适配器自身工具执行段冻结；帽值 120s 与 ADR-0021 对齐保留，判据由「整轮 120s」改为「生成段无进展 120s」。未决项「ACP `session/request_permission` 与网关审批对应」的墙钟相斥面随之闭合：审批挂起是冻结相位、无超时上界。
- **ACP 权限握手**：ACP `session/request_permission` 与网关审批的对应为单键 `classify` 裁决（取会话 posture 与信任集快照逐键判定）；`Allow` 就地选 allow 选项（`auto_allowed` 已退役），`NeedsApproval` **挂起在既有 in-flow 审批卡上、无超时上界**。事实前提：opencode ACP 对 `session/request_permission` 的响应无客户端超时（`permission.asked` 等待回答或会话 cancel）；客户端不设超时自动转 deny。挂起复用既有 in-flow 审批卡的单 pending 槽与回答通道（前端卡片、事件通道不变）：挂起期间 ACP 泵继续读流（折叠 `session/update`、感知 EOF、接收审批响应与 cancel），并持 ADR-0115 的冻结相位（看门狗不打断读卡）。覆盖握手路径全部 `NeedsApproval`（外部 CLI 原生工具与 gated 内置元工具如未信任 `create_skill`）。外部工具会话信任身份取 `toolCall.name`（ACP 适配器扩展字段，如 opencode 的 `write`/`bash`），缺失回退 `title` → `tool_call_id`；卡片显示仍按既有 `title` 派生以保持 trace 行合并语义。三答映射：`AllowOnce`→优先 `allow_once`（退化任一 allow）；`AlwaysAllow`→优先 `allow_always` 退化 `allow_once`，**无论上游是否提供 `allow_always` 均铸造会话信任**；`Deny`→优先 `reject_once`（退化任一 reject）；无匹配方向选项时回 `Cancelled` 且不铸信任（卡结算为 Deny）。收束语义：上游断连或 EOF → 卡置为 abandoned 态、槽清空、轮次按普通 EOF 失败终止；用户 cancel → 卡置为 resolved（Deny）态、向 agent 回 `Cancelled` outcome、轮次 `Cancelled`；reset 或关闭沿用 interrupt 语义。单 pending 槽纪律：挂起期间第二个 permission 请求立即回 `Cancelled` outcome 并告警，不覆盖首个槽；不排队、不多槽。

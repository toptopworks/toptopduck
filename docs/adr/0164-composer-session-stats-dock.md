# Composer 底部会话统计栏：三枚读数药丸、弹层与实时快照

## Decision

1. **落位与三枚读数。** composer 卡片下方新增会话统计 dock 行，活跃会话时恒占 22px 最小行高（20px 行高 + 1px 上下内边距，读数到达不推高 composer），冷启动（无会话）整行隐藏。行内三枚读数按 **活动 / 用量 / 上下文** 排序、居中、间距 12px：12px/20px、静息 `label-tertiary`、hover/展开 `interactive-bg-hover` + `label-secondary`、图标 14px、pill 内边距 `1px 8px`、数字 `tabular-nums`、段间 `·` 对读屏隐藏。占用环从 QuestionBar trailing 簇（发送簇行首）迁入该 dock 行（修订 ADR-0130 Decision 1 的位置条款）。
2. **活动药丸与「会话统计」弹层。** 药丸文本 `{turns} 轮 {steps} 步 · {tps} tok/s`，仅在 `steps > 0` 时渲染（首步关闭前不出现；旧会话无 `TurnStats` 整枚隐藏）。点击弹层「会话统计」：标题行右重复 `{turns} 轮 {steps} 步`，正文行含模型用时、工具调用用时、首 token 平均（TTFT）、输出速度（TPS），缺失事实省略行；四行全缺时退化为不可点的静态 span（仅 tooltip）。口径逐条对齐：**步** = 一次模型往返（含失败 / 取消 / max-tokens 的已关闭往返，与 live `Thinking.attempt` 的步号一致）；**轮** = 至少关闭过一步的轮次（`NoModel` / 预检失败等无模型调用的轮次不计）；**模型用时** = 往返开始 → 最终 `assistant/message`（无 message 的失败 / 取消往返不计）；**工具调用用时** = 过批准门后开始执行 → 结果落定（批准等待不计）；**首 token** = 首个非空 text / reasoning delta 或 tool-call 片段（含名称）；**输出速度** = 有首 token 且上报 usage 的往返的 `decodeTokens ÷ decodeMs`，全会话累计均值而非瞬时速率。
3. **用量药丸与「Token 用量」弹层。** 药丸文本 `{total} tok · 缓存命中 {pct}%`；`total` = 全会话有证据轮次 `usage.total`（含内置子代理）的输入 + 输出求和（ADR-0129 Decision 4 的纯派生合计不变）；缓存命中 = `cache_read_tokens ÷ input_tokens`，`input_tokens` 为零或零账单隐藏。弹层用分桶行集：缓存命中、未缓存输入（= `input_tokens − cache_read_tokens − cache_write_tokens`）、缓存读取、缓存写入（为 0 省略）、输出（存在 `reasoning_tokens` 时带思考行）；精确值用千分位分组。轮卡 `UsageFooter` 与用量弹层共用同一 `StatDialogContent` 皮肤与分桶行集（轮次账单与会话合计仍是两个事实域）。
4. **上下文药丸与弹层。** 药丸 = 占用环 + 百分比文字；保留 ADR-0130 三态契约（无分子不渲染；无分母渲染空心环、不附百分比、现有“已使用 N tokens · 上下文窗口未知”tooltip、不可点；全环渲染弧 + 百分比）与 70% / 90% 警示色。hover 出完整句子 tooltip（弹层打开时禁用），click 打开弹层（推翻 ADR-0130 Considered options 中“click 触发弹层”的否决）。弹层表头左「上下文已用 X%」、右 `used / limit`，**不加 `~`**（分子为 provider 实测、分母为通道自报或目录 stamp，均非估算）；下方 4px 分段进度条总长取精确百分比，组成明细（系统提示词 / 工具定义 / 对话消息）按启发式占比着色并配三行 `~` 前缀明细（8×8 同源色块；估算只服务比例、不与 provider 读数对账），无估算时退回 `occupancy-system` 单色段且不渲染明细行。
5. **弹层底座、皮肤与可访问性。** 三枚药丸的弹层共用仓内 Radix Popover 底座；活动与用量弹层共用 `StatDialogContent` 皮肤（按 `DESIGN.md` token：标题行左图标 + 标题、右 scope 代表值、0.5px 分隔线、两列 `dl` 左标签右数值），上下文弹层单独成面（264px / `p-3` / 12px-20px，无标题图标与分隔线，headline「上下文已用」tertiary + 百分比 primary 500、scope 右贴 primary 500，`dt` secondary / `dd` primary 右对齐 tabular，8×8 色块圆角 2px，颜色走 `occupancy-system` / `occupancy-tools` / `occupancy-messages` 三枚 mode-invariant token）；不复刻手写 CSS anchor 定位。药丸在弹层打开时取展开高亮态；`aria-haspopup="dialog"` / `aria-expanded` 完整；同一时刻至多一层（外部点击关旧开新、Escape 关闭）；标签被截断时以 tooltip 出全文。不设 compact / detailed 设置档：三枚药丸恒为上述详细形态。
6. **数字格式。** 沿用 ADR-0130 Decision 5 的格式单咽喉：固定 K/M 向下截断一位小数、剥尾零；百分比向下截断一位小数、百封顶。缓存命中率直接路由现有 `formatPercent`（向下截断天然保证部分命中不会显示为 100%）；不引入四舍五入或按需升小数规则。
7. **持久与实时。** `TurnRecord` 增可选字段 `stats: TurnStats`，字段为 `{ steps, llm_ms, tool_ms, ttft_ms, ttft_steps, decode_ms, decode_tokens }`（serde default、缺席省略、旧 transcript 零迁移，随 `transcript.jsonl` 的 `Turn` 行落盘）。实时经 `TurnPhase` 新增一个**快照变体**（当前轮完整 `stats` + 可选 `usage` + 可选 `occupancy`），只在边界事件发射：往返结算（`assistant/message` / 携带 usage 的 `assistant/attempt`）与每个工具结果落定；**不逐 delta 发射**。前端 `useSessionStats` = 已结算轮次统计求和 + live 快照叠加，轮末 refetch 收敛到持久值。委派轮 live 只含主链 usage，子代理用量仍由轮末 `TurnUsage::compose` 并入 `usage.total`。
8. **外部运行时降级与边界。** 内置循环全量采集；claude stream-json（逐 assistant 帧 usage）与 codex app-server（`thread/tokenUsage/updated` 的 `total` / `last`）按各自可测性接入，缺字段整行 / 整块省略；ACP 维持占用快照-only 与轮次账单 fail-closed，本次不接 draft `token-usage` 协议的 `token_usage` / `cumulativeUsage` / `clientCapabilities.session.tokenUsage`（留后续票）。不建立持久投影注册表，不引入 `projectedTokens` 估值口径。

## Context

会话级运行读数目前分散且缺失：composer 发送簇行首只有占用环（hover 单行 tooltip，无点击弹层，ADR-0130 曾裁决会话合计无独立显示面）；每轮 token 用量只在轮卡 `UsageFooter` 药丸上；会话级轮次 / 步数、速度、模型与工具用时、首 token 延迟与缓存命中没有任何显示面；实时侧 `turn-progress` 只有阶段事件（`Thinking{attempt}`、`ToolCallStarted/Completed`、文本/思考 delta、`ThinkingCompleted`），不含 usage、占用与计时，所有用量与占用都在轮末 refetch 才更新。

同类桌面端形态把三组读数收在 composer 下方一行静默遥测：活动（轮/步 + 速度）、用量（会话总量 + 缓存命中）、上下文（环 + 百分比），每枚以最小读数常驻、点击给弹层明细，数据以“每次提交即推完整快照”的方式随轮次执行实时跳动。本仓具备落位所需的全部前提：`conversation()` 返回全量时间线（会话合计可纯派生）、`TurnRecord.usage` 已持久、`OccupancySnapshot` 已有占用通道、`TurnPhase` 已是 per-session 事件流、Radix Popover 与 `DESIGN.md` 已在用。

## Why

1. **消费时机在 composer。** 下一轮要不要继续、上下文多满、这轮花了多少，都在提交前决策；把三组读数收在 composer 下方一行，比分散在轮卡与发送簇更贴近决策点，也让轮卡回归“每轮账单”单一语义。
2. **纯派生合计维持单一事实源。** 会话合计恒由有证据轮次求和，不落聚合值（ADR-0129 Decision 4）；新增的只有每轮计时实测值，不外推、不估算。
3. **诚实降级优先于视觉完整。** 步数为 0 或旧会话无 `TurnStats` 时不给假药丸；缺失事实省略行；无分母保留空心环；外部运行时按可测性给数。口径逐条与实测来源对齐，避免“看起来有数”。
4. **快照事件而非增量事件。** 边界处一次发当前轮完整值：幂等、无乱序与重复计数风险，前端只做覆盖叠加，轮末 refetch 天然收敛；只在往返结算与工具结果处发，不逐 token 触发重渲染。
5. **复用仓内底座与格式单咽喉。** Radix Popover + `DESIGN.md` token 与既有格式器避免引入第二套弹层机制或第二套数字形状；ADR-0130 的三态环、70/90 警示色与占用/账单分界继续成立。
6. **口径写死在决策里而非界面里。** “步=模型往返、轮=至少关闭过一步、批准等待不计工具用时”等定义决定了跨运行时不可比的根源，必须是一次性裁决而不是实现细节。

## Considered options

- **占用环留在发送簇，另起两药丸行。** 保留 ADR-0130 原文位置，但上下文 UI 分裂两处、与用量药丸不同行，否决；以本 ADR 修订位置条款。
- **仅前端推算、不持久化计时。** 省后端埋点，但刷新 / 重开即丢失速度、TTFT、工具用时，且客户端时钟推 TTFT 与工具内部执行不同源，否决。
- **建立持久投影注册表或把会话合计入库。** 为三个读数引入新子系统 / 第二事实源，与 ADR-0129 Decision 4 冲突，否决。
- **实时用细粒度增量事件（UsageUpdated / ToolFinished 各自载荷）。** 前端要累加且易重复 / 乱序，否决；快照事件幂等且与轮末 refetch 同形。
- **照搬手写 CSS anchor 定位与弹层实现。** 与本仓 Radix 栈和 `DESIGN.md` 冲突且要自建关闭 / 回退逻辑，否决。
- **设置项 compact / detailed 档。** 新增持久化偏好、设置行与测试矩阵，当前无诉求，否决；需要时再加。
- **照搬四舍五入与缓存命中按需升小数格式。** 与 ADR-0130 格式单咽喉冲突且引入低位抖动；向下截断已保证部分命中不报 100%，否决。
- **上下文缺分母就不渲染，或表头加 `~`。** 破坏 ADR-0130 三态契约，或把实测数伪装成估算，均否决。
- **会话弹层沿用轮卡“输入（total-side）/缓存/缓存写入/输出”行集。** “输入”与缓存子集并列易被读作可相加；分桶行集（未缓存输入 + 缓存读取 + 缓存写入 + 输出）可相加闭环等于总量，否决沿用；同时不顺带改轮卡。
- **活动药丸在无 `stats` 时退化只显轮数。** 同一药丸跨会话形态不一致，且旧会话无计时数据易被误读为 0，否决。
- **本次接入 ACP draft token usage 协议。** 该协议仍为 Draft、各实现方上报准确度与支持面差异大（需 `clientCapabilities.session.tokenUsage` opt-in 且部分运行时只报累计 / 缺模型），本次不引入；维持 ACP 占用-only 与账单 fail-closed，留后续票。
- **运行时统计与轮次统计写入同一持久格或复用 `usage` 字段。** 计时是执行耗时事实、usage 是计费事实，混写会污染 ADR-0129 的五字段不变量，否决。

## Consequences

- **修订 ADR-0130**：Decision 1 的占用环位置由发送簇行首改为 composer 下方统计 dock 行；Considered options 中“click 触发弹层”的否决被推翻；“会话合计无独立显示面”（Decision 1 尾部与 Consequences 两处同句）由 dock 用量药丸恢复。三态环契约、70/90 警示色、占用/账单分界与格式规则不变。
- **ADR-0129 不变**：五字段归一化、轮次持久与纯派生会话合计条款原样成立；新增的 `TurnStats` 仅作每轮执行计时事实，与用量字段分离。
- 旧会话与新版本前的轮次无 `TurnStats`：活动药丸整枚不显示（诚实降级），不补历史、不伪造步数与耗时；用量与上下文仍按既有 `usage` / `occupancy` 显示。
- 活动药丸的首次出现固定在首个已关闭往返之后；轮内实时跳动发生在往返结算与每个工具结果落定边界，流式生成中读数静止。
- 委派轮内实时总量暂时只含主链 usage，子代理用量在轮末并入；live 与 settled 的短暂差额在 refetch 后收敛。
- 外部运行时覆盖：内置全量；claude stream-json 与 codex 按可测部分接入；ACP 仅占用、无 usage。
- **后续票**：① 上下文弹层组成明细（已落地）：实际派发请求处启发式估算 system / tools / messages（模型探针逐往返采样，末次往返即分子所测的那次请求），作为 `OccupancySnapshot.breakdown` 可选字段；估算行 / 分段比例带 `~`，精确表头不带；无估算退回 `occupancy-system` 单色段；② ACP token usage 接入（待 draft 协议稳定或按真实适配器实测后另立 ADR / 修订）。
- 测试面：`useSessionStats` 纯派生与格式化；`ComposerStatsDock` 及三枚药丸 / 弹层组件与样式契约；a11y（`aria-haspopup` / `aria-expanded` / tooltip 关闭态）；Rust 计时可用注入时钟，`TurnStats` 持久化 round-trip，`TurnPhase` 快照事件与 live 合并、轮末收敛；外部 runtime 缺字段降级用例。

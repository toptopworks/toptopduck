# 会话存储：拆分 `recipe.json`（当前态真源）与 `transcript.jsonl`（追加式事件日志）

## Decision

1. **会话持久化拆成两个文件，会话目录 = 可移植单元。** `{uuid}/recipe.json` 是当前态真源 + 提交记录——`format_version`（8）、会话头、`last_seq`、当前 `sources`、按轮分组的 `promotions` 重放链；`{uuid}/transcript.jsonl` 是按序追加的完整事件日志——展示/审计内容、对话输入与历史事件。会话不再是一个 JSON 文档；`recipe.json` 仍不存物化数据、viz、密钥（ADR-0004/0033/0036），`transcript.jsonl` 同样 secrets-never。
2. **版本权威唯一在 `recipe.json`。** 目标格式 `RECIPE_FORMAT_VERSION = 8`；`transcript.jsonl` 不带 header/footer、无独立版本字段，读 transcript 永远先从 `recipe.json` 路由。`Recipe::build` 的私有 `format_version` 不变量、重复 `reference_name` 校验保持。
3. **`recipe.json` 收窄为会话头 + 提交记录 + 重放链的当前态小文档。** 会话头字段不变（`session_name`、`model`、`thought_level`、`cached_discovered`、`last_runtime`、`posture_endpoint`、`workspace`、`discovery_snapshot`）；`last_seq` 记已提交事件的最高 `seq`（提交边界，见 Decision 4）；`sources` 保持当前源集不变；`turns: Vec<RecipeTurnPromotions>` 按轮分组重放链，每项 `{ turn_seq, promotions }` 只为有晋升的轮次出现，`turn_seq` 指向该轮在 transcript 的 `seq`，promotion 沿用 `{ reference_name, display_name, sql, stale }` 并含已失效轮（stale 轮保留用于展示与历史重建，重放链仍按 `stale.is_none()` 展平）；`StaleAnchor` 增可选 `at_seq`（serde default、缺席省略）——使其失效的事件 `seq`（源事件或 `Discard` 事件）；删除 `history` 字段，`turn_count` 字段与侧栏展示一并删除（见 Decision 7）。
4. **`transcript.jsonl` 是按序追加的事件日志，与 `recipe.json` 经单一提交协议收敛。** 每行一个自描述事件对象 `{"seq": u64, "ts": Option<u64>, "entry": "Turn"|"Source"|"SharedAttach"|"Discard", "data": {...}}`——沿用现有 `RecipeEntry` / IPC `ThreadEntry` 的 adjacently-tagged PascalCase 约定；`seq` 从 1 单调递增，`ts` 为写入时刻 Unix ms（空值省略）；无 Skill 事件（见 Decision 6）。`Turn` 承载 `question`、outcome（`Materialized { body, assumption }` **不含 promotions**，结果卡展示按 `turn_seq` join recipe；`Textual`/`Failed`/`Cancelled` 形状不变）、`trace`、`provenance`、`asked_at`/`settled_at`、`invocations`、`usage`、`occupancy`、`artifacts`；`Source` 在现有 `{ kind, reference_name, display_name }` 上增可选 `source: Option<SourceRef>`（serde default、缺席省略），新写入端恒填 `Some`——`Added` = 新源、`Replaced` = 接管引用名的新源、`Deleted` = 删除时刻该源的最后规格（支持未来按事件序列重建任意轮次源集）；`SharedAttach` 沿用现有 `SharedAttachEvent`（resume 从事件折叠当前 attach，不进 recipe）；`Discard` 是新增非渲染事件 `{ reference_name, display_name }`（`reference_name` 指向被弃用的结果，`display_name` 为该结果弃用时刻标签，与 `StaleAnchor` 同口径），记录用户结果弃用这一此前无事件的动作，给失效因果一个 `seq`。终态写入协议：先向 transcript 追加一行（`seq = last_seq + 1`）并落盘，再原子重写 `recipe.json`（更新状态 + 推进 `last_seq`）——所有终态事件统一走此协议，包括工作集不变的纯文本/失败/取消轮（recipe 现在很小，小文件原子重写换取单一提交点）。读取规则：以 `recipe.last_seq` 为提交边界，`seq > last_seq` 的尾行视为未提交、忽略（下次写前截掉未提交尾，避免 `seq` 重复），`seq ≤ last_seq` 的缺失、截断或坏行属真损坏，走诚实错误，不静默丢弃。头部修改（改名、切模型/思考档、设 posture、绑 workspace）仅原子重写 `recipe.json`，不占 `seq`、不写 transcript，不造 meta 事件。
5. **v7 → 目标格式走读时内存迁移 + 惰性升格。** 读者同时识别 v7 单文件与双文件布局：v7 读入后内存迁移——`history` 拆分为 transcript 行（按原顺序 `seq = 1..N`）与 recipe `turns`（按 `turn_seq` 关联），源事件 `source = None`、`StaleAnchor.at_seq = None`、迁移行 `ts = None`（诚实降级），旧 `Skill` 条目丢弃，`last_seq = N`。旧会话不在打开时重写；下次发生任意持久化写入（终态事件/头部修改）时惰性写成新布局——先以临时文件 + rename 生成 `transcript.jsonl`，再原子重写 `recipe.json`（崩溃于两步之间时旧 v7 recipe 仍完整，孤儿 transcript 下次升格覆盖）。旧历史不补数据、不做有损 fabricated 迁移：迁移前的任意历史点分支能力按不可用/保守降级处理。
6. **legacy Skill 事件全链路退役。** 持久化层（`RecipeEntry::Skill`）、内存层（`TimelineEntry::Skill`）、IPC（`ThreadEntry::Skill`）、前端 TS 联合类型与 `SkillLifecycleEvent` 类型、对应测试一并删除；`SkillProvenance` / `SkillInvocation` 不动。迁移旧文件时丢弃该死数据（无写入方、无渲染、无折叠，行为不变）。
7. **列表与文档面随载体切换收口。** 侧栏列表只读 `recipe.json`（v7 文件走内存迁移读路径），不解析 transcript；`turn_count` 展示与字段（`SourceSummary.turn_count`、IPC `SessionMetadata`、TS 类型、fixture、测试）整体删除——产品判定其为低价值派生计数；可移植性单位 = 会话目录（`recipe.json` + `transcript.jsonl`），复制/归档/移动以目录为单位，ADR-0034 Decision 3 的「单文件用户文档」表述（经 ADR-0089/0136 迁为 `recipe.json` 单文件）由本条校准。
8. **分支（未来）的数据前提先写对，功能后置。** 分支语义（将来实现）：从任意历史轮次 N 派生新会话 = 取 transcript `seq ≤ N` 的前缀（可裁剪），并用事件 + recipe 重建 N 时工作集（源集、有效/失效晋升、`at_seq` 判定）；新写入端已提供所需数据——`turn_seq`、`SourceRef`（源事件）、`StaleAnchor.at_seq`、`Discard` 事件。不采用 `uuid`/`parentUuid` 组成的 DAG 信封：分支以独立会话承载，线性 `seq` 足够，将来若需同日志内树状分支再加法扩展。本次不实现分支 UI/入口/裁剪逻辑。

## Context

现行 `recipe.json` 从 ADR-0034 的「工作集配方」逐步演化为「配方 + 展示/审计日志」混合体：ADR-0078 写入 trace，ADR-0103 写入 thinking 原文与时间戳，ADR-0119 写入 invocations，ADR-0124 写入 artifacts，ADR-0129/0130 写入 usage/occupancy。实际形状混了三类生命周期不同的数据：

1. **可重建工作集真源**：`sources`、`promotions`（SQL、stale）、`SharedAttach`；
2. **会话头/偏好**：`session_name`、`model`、`thought_level`、`last_runtime`、`posture_endpoint`、`workspace`、`cached_discovered`；
3. **对话记录与审计日志**：`question`、outcome 文本、`trace`（含 thinking 原文）、`provenance`、时间戳、`invocations`、`usage`、`occupancy`、`artifacts`。

具体代价：

- **写放大**：整文件原子重写，每轮终态重写整段 transcript（thinking 原文等大文本反复序列化）；
- **列表读放大**：`listing.rs` 为取 `session_name`/源摘要/workspace 全量解析整个 recipe；
- **版本耦合**：重放关键形状与展示/审计字段共用一个 `format_version` 与同一条迁移链（源码中大量「Still v7 / no format_version bump」的逐字段论证）；
- **契约漂移**：`recipe.rs` 头部文档仍写「never execution metadata」，而 usage/occupancy/trace 已入驻。

## Why

1. **拆分的收益是读写分离与版本解耦，代价在用户尚少时最低。** 大文本日志变追加写，recipe 变小的当前态文档；列表只读 recipe；两文件各按自身演化节奏。现在迁移面小、无兼容包袱，是把数据模型一次做对的窗口。
2. **接缝按「真源 vs 日志」切，不按「元数据 vs 聊天」切。** 会话头与工作集共享同一生命周期与原子重写单元，再拆第三文件只会制造跨文件一致性；transcript 只能是完整事件日志——若只搬文本而 trace/usage 留 recipe，等于没有搬走聊天记录。
3. **`recipe.json` 作提交记录让双文件收敛规则只剩一行。** 原子 rename 天然是提交点：`last_seq` 之前有效、之后忽略；协议与现有「崩溃最多丢在飞轮」的诚实降级（ADR-0034 Decision 5）等价。
4. **两文件协议不该升级为事务子系统。** 双文件两阶段提交/显式 journal 对单写者本地应用不成比例；transcript 自提交会让状态偏斜散落到恢复逻辑里。
5. **死数据顺手清理，派生低价值展示去掉。** legacy Skill 事件已无写入方/渲染/折叠；`turn_count` 仅悬停卡片一行且无产品价值——都不值得带进新格式。
6. **分支是真实场景（回溯换走法），但功能可后置；数据必须一次写对。** `StaleAnchor` 现无因果位置、`Discarded` 无事件，未来无法判断某次失效发生在分支点前后；`at_seq` + `Discard` 事件 + 完整源规格补齐后，任意轮次分支只需过滤/重算，无需再改数据模型。DAG 信封属未立项形态，YAGNI。

## Considered options

- **保持单文件，仅做类型分层/命名校准**：零一致性成本，但写放大、列表读放大与版本耦合原样保留；拆分在用户少时收益/成本比最高，否决。
- **三文件（`metadata.json` + `recipe.json` + `transcript.jsonl`）**：会话头与工作集同写同源，多一份文件只增加一致性与 rename 跨文件写，否决。
- **只切体验展示（transcript 只放聊天文本，trace/usage 等留 recipe）**：事实仍跨文件且写放大未解，否决。
- **transcript = 唯一真源，recipe = 派生快照**：引入快照/日志漂移，重放链回到「历史账本重放」模型，违 ADR-0034 当前态组织，否决。
- **`transcript.jsonl` 自提交（recipe 只在状态变化时写）**：留下「有轮无 promotion」偏斜，恢复需倒推状态，否决。
- **双文件两阶段提交/journal**：过度工程，否决。
- **transcript 行信封带 `uuid`/`parentUuid` 组成 DAG（主流 agent 客户端的常见做法）**：分支以独立会话承载、线性 `seq` 足够；DAG 为不存在的同日志内分支形态付费，否决（可加法后补）。
- **头部变更写成 meta 事件行（把状态变化追加为日志行）**：会话头是偏好/当前值、非重放真源；事件化增加格式与折叠面而无对应收益，否决。
- **每条 promotion 平铺列表 + 各自 `turn_seq`**：同一轮的归属散到多条记录，校验与分支重建多一层归组，采用按轮分组（Decision 3），否决平铺。
- **保留 `turn_count` 字段并列表展示**：无消费价值且需跨文件维护派生计数，否决（删除展示与字段）。
- **保留 legacy Skill 变体只为旧文件保真**：死数据永久进新 schema，否决。
- **任意历史点分支时再补因果数据**：会留下一段时期的会话永久缺分支能力或再开下一迁移；用户少时在写入端一次做对，否决拖延。
- **迁移时用 `asked_at`/`settled_at`/mtime 伪造行级 `ts`**：语义失真且消费端要区分混合来源；保留 `Option<u64>` 缺席（诚实降级），否决伪造。

## Consequences

- **校准 ADR-0034**：Decision 2 的「当前态组织」保持，但物理载体从单文件变为 recipe（当前态）+ transcript（事件日志）；Decision 3 的「单文件可移植文档」改为「会话目录可移植」；Decision 5 每轮终态的「整文件重写」由 transcript 追加 + recipe 小文件原子重写替代。
- **校准 ADR-0036**：`format_version` 保留在 recipe 并升版，版本权威唯一；内容边界中「展示部分/全量对话历史」移入 transcript，secrets-never 仍覆盖两文件；迁移管线新增 v7→新布局的拆分（内存）。
- **校准 ADR-0040 / 0078 / 0103 / 0119 / 0124 / 0129 / 0130**：源/技能事件与轮次展示/审计字段落 transcript；skill 事件类型退役（ADR-0119 的兼容遗留随之关闭）；`Discard` 成为新的 non-rendered 事件（校准 ADR-0158 的「弃用无事件」表述仅指无源生命周期事件）。
- **兼容面**：v7 单文件可读；读时内存迁移 + 惰性升格；旧历史不补 `source`/`at_seq`/`ts`，任意历史点分支对迁移前轮次保守降级。
- **测试面**：拆分 round-trip、提交边界（未提交尾忽略/坏行报错/写前截断）、v7→新布局内存迁移与惰性升格、`at_seq`/`Discard`/完整源事件写入、按 `turn_seq` join 展示、`turn_count` 与 Skill 类型删除后的编译/类型检查。
- **行为不变面**：resume 重放语义、eager 重放、指纹校验、诚实降级、源生命周期事件渲染、外部运行时/内置运行时恢复、列表排序/组织不变。
- **分支能力**：任意历史轮次分支的数据前提就绪；分支 UI、前缀裁剪入口与重建实现另立 issue。

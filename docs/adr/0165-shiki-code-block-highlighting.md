# 代码块 shiki 语法高亮：共享细粒度高亮底座与 CSS 变量主题

## Decision

1. **前端代码高亮采用一套共享的细粒度 shiki 底座，首个消费面是 `RoundProse` 围栏代码块。** 以 `shiki/core` 与 `@shikijs/langs` 组装高亮模块：`createHighlighterCoreSync` 搭配 `createJavaScriptRegexEngine({ forgiving: true })`，同步建立单例，不引入 oniguruma WASM，也没有异步初始化；新增直接依赖 `shiki` 与 `@shikijs/langs`。**不接入 `@streamdown/code`，也不迁移到 streamdown 内置代码块。** `RoundProse` 的 `SettledPre` / `LivePre` 双门与自绘 `CodeBlock` 壳（`{colors.muted}` 表面、`{rounded.md}` 圆角、`{typography.code}` 13px 等宽、右上角语言标签、hover `CopyButton`、i18n 文案、vega-lite 双门）保持不变，仅替换代码文本的渲染。模块与渲染壳的分工固定如下：高亮模块独占语言解析与白名单、懒加载 grammar 注册与订阅、同步 token 化并按行产出带样式的 span、主题 CSS 变量与长行上限；`CodeBlock` 只是 Markdown 围栏的渲染壳，消费 span 结果，不持有语言表、引擎或色值。其他代码表面（工具调用正文、参数面板、读取视图等）后续接入时复用同一模块、同一懒加载机制与同一 `--shiki-*` 色板，不另起高亮器或第二套主题。
2. **基础高亮不包含流式增量与视口激活。** 流式围栏每个 delta 用 `useMemo` 对当前完整代码重新 tokenize（与 streamdown 的按块重渲一致）。流式增量高亮会话（逐帧复用已完成行的 grammar state 与 React 分组 reconcile）与视口激活高亮（`IntersectionObserver` 首次相交后才 tokenize）是彼此独立的演进方向，待长围栏流式卡顿或长对话屏外代码块负担有实测证据时再引入。其他代码表面不在本次接入范围，仍保持现状的纯文本等宽渲染；接入时只组合共享模块的 token 结果，不重新决策引擎、语言集或主题。
3. **语言集合为固定 boot 集合加完整懒加载白名单。**
   - boot 集合（作为高亮模块 chunk 的静态 import 随模块加载，并在 idle 预热）：`python`、`sql`、`typescript`（覆盖 js/jsx/ts/tsx，JSX/TSX 近似）、`json`、`shellscript`，对应数据分析工作台的核心载荷。
   - 懒加载集合（除 boot 外其余 55 种：ruby、go、rust、java、c、cpp、csharp、kotlin、swift、php、yaml、toml、ini、markdown、mdx、html、css、scss、less、xml、lua、bat、powershell、fish、dotenv、log、csv、diff、http、rst、latex、bibtex、asciidoc、r、julia、dart、scala、clojure、erlang、elixir、haskell、fsharp、vb、perl、verilog、system-verilog、graphql、proto、hcl、nix、vue、svelte、make、cmake、groovy），逐个 dynamic `import('@shikijs/langs/<lang>')`，各自独立 chunk。
   - 移植 Go 语法的回溯补丁（`struct_variables_types_fields` 规则）与 Perl 裸 `/…/` 规则补丁及其测试，消除已知回溯与误分词。
   - 别名表用 `Map` 而非普通对象：fence 信息串由 assistant 撰写，`constructor` / `__proto__` 等标签必须落空而不是解析到继承属性；解析大小写不敏感。未知语言保持纯文本代码块并保留语言标签，缺失语言的 fence 维持纯文本无标签，不猜语言。
   - 正则引擎 eager compile（`lazyCompileLength: Infinity`）：shiki 默认把超长模式推迟到首次匹配时编译，会计入单行 500ms 预算并可能产出部分 token 流；提前编译把预算留给用户内容扫描。
4. **主题：CSS 自定义属性承载全部 token 颜色。** 使用 `createCssVariablesTheme({ name: "css-variables", variablePrefix: "--shiki-", fontStyle: true })`。`--shiki-foreground` 别名 `var(--foreground)`（`{colors.ink}`）、`--shiki-background` 别名 `var(--muted)`（`{colors.muted}`），随 `.dark` 自动切换；其余取值定义在全局样式表（`app.css`）的 `:root`（亮）与 `.dark`（暗）各一套，组件与 TS 代码中零颜色字面量。语法色板作为独立色域登记进 `DESIGN.md`：
   - 亮色：constant `#1c7ed6`、string `#2f9e44`、string-expression `#2b8a3e`、comment `#868e96`、keyword `#d6336c`、parameter `#e8590c`、function `#6741d9`、punctuation `#495057`、link `#1971c2`
   - 暗色：constant `#4dabf7`、string `#69db7c`、string-expression `#8ce99a`、comment `#adb5bd`、keyword `#faa2c1`、parameter `#ffa94d`、function `#b197fc`、punctuation `#ced4da`、link `#74c0fc`
5. **token 渲染只用 React span。** 高亮模块调 `codeToTokensBase` 取 token 并按行产出 `{ text, style }` span（颜色走 `--shiki-*` 变量，保留 bold/italic/underline/line-through 字体位）；`CodeBlock` 只负责把这些 span 与换行映射为 React `<span>` 树，**不使用** `dangerouslySetInnerHTML`，也不走 `codeToHtml`。定稿与流式共用同一渲染器，相同代码产出相同 markup。单行长度 ≥ 1000 UTF-16 单位的行渲染为纯文本（JS regex 引擎在 1k/10k 字符行的成本量级为几十至数千毫秒，该上限把单行约束在数帧内）。
6. **高亮模块整体按需加载。** 高亮模块（shiki/core + 正则引擎 + boot grammars + 别名表 + 单例）整体放在动态 `import()` 的独立 chunk：首个代码块出现时按需加载；应用启动后在 `requestIdleCallback`（无则 `setTimeout`）预取该 chunk 并预热单例。模块或语法未就绪时渲染纯文本臂，就绪或懒加载语法注册完成经 `useSyncExternalStore` 订阅触发**单向**纯文本→高亮切换，不闪回。生产构建的入口 chunk 不得包含 `shiki` 字节；高亮器惰性 chunk 与各 grammar chunk 各自独立成块。
7. **设计规格同步修订。** `DESIGN.md` 的 `code-block` 与 `chat-exchange` 段更新：移除「No syntax highlighting and no long-block folding in v1.」的表述，登记语法色板与「代码表面只用 CSS 变量、色值只在 token 表」的约定，修订 v1 范围中不做语法高亮的裁决。
8. **行为契约。** 既有 `RoundProse` 行为不回归：vega-lite 流式占位与定稿图表双门（ADR-0120）、表格横向滚动帽、`CopyButton` hover 与复制原文载荷、未闭合 fence 内 caret 隐藏、animate 跳过代码块、内嵌 HTML 原文显示、模块级 components 映射的流式原地 reconcile 契约；新行为由组件级测试锁定 token span 结构、别名与未知语言回退、懒加载切换、长行上限、主题 CSS 变量与定稿/流式同形。

## Context

`RoundProse` 的 markdown 管线此前裁决不做语法高亮、不做长块折叠；换装 streamdown 并统一 live/settled 管线时同样不引入 shiki，将代码高亮留作独立决策。早期方案以 `@streamdown/code` 为候选路径。

当前 `RoundProse`（streamdown 2.6.0）经自定义 `pre` 门把 `vega-lite` fence 交给图表/占位，其余 fence 交给自绘 `CodeBlock` 纯文本渲染。streamdown 的内置高亮只走其默认 `pre → code → 内置 CodeBlock` 路径（默认 `pre` 给内层 `code` 打 `data-block`，内置 `CodeBlock` 再经懒加载的 `HighlightedCodeBlockBody` 消费插件）；自定义 `pre` 门绕过了整条路径，直接传 `plugins={{ code }}` 不会生效。

候选方案的现行为：`@streamdown/code` 是极薄的插件包装（当前版本约 2.5KB），依赖完整 `shiki`（语言元数据全量进包），逐语言异步创建 highlighter（首帧必然纯文本再回调），无增量流式、无视口激活、无长行上限。streamdown 内置代码块容器为 `my-4 rounded-xl border border-border bg-sidebar p-2`、主体 `rounded-md border border-border bg-background p-4 text-sm`、默认 `lineNumbers=true`、带 sticky 操作栏（含下载按钮），与 `DESIGN.md` 的 `code-block`（`bg-muted`、`rounded-md`、无边框、13px 等宽、右侧 caption 语言标签与 hover 现有 `CopyButton`）冲突，且内置块没有 `className` 注入点，无法通过组件映射改样式。

设计系统与安全约束：`DESIGN.md` 仅有 teal（明写「绝不装饰性使用」）、ink、muted-foreground、destructive、warning、info 等语义色，不足以区分语法 token 类别；其 token 模型要求亮/暗经 CSS 变量在 `.dark` 下切换、组件只用变量不用字面量；Tauri CSP 允许 `style-src 'unsafe-inline'`，shiki 的 CSS 变量主题只输出 style 属性。`RoundProse` 既有约定为文本以 React 元素渲染、不使用 innerHTML，仓库 React 安全规则把 `dangerouslySetInnerHTML` 视为 CRITICAL 审查项。

同类流式对话客户端已验证的形态是「同步 `shiki/core` 单例 + `createCssVariablesTheme` + boot 语法集 + 懒加载 grammar + `Map` 别名 + idle 预热 + 长行上限」，并将同一 tokenizer 作为共享原语供读取视图、代码面板等表面复用（需要行号或 diff 行的表面只在 token 结果之上组合），其流式增量高亮与视口激活是在基础高亮之后再演的独立演进。本仓除 `RoundProse` 围栏外，工具调用正文、参数面板与其他代码表面目前均为纯文本等宽显示，尚无共享高亮原语。本仓 `RoundProse` 被主线程静态引用，静态 import shiki 会把 core、引擎与 boot grammar 直接带进入口 chunk，与懒加载和首屏不阻塞的诉求冲突。

## Why

1. **保住既有视觉、i18n 与测试面。** 保留 `CodeBlock` 壳只替换内部文本渲染路径，未改动的外壳与交互由既有测试继续锁定，回归面最小。
2. **主题贴合 Design System 的唯一真源。** 全部颜色经 `--shiki-*` 变量，取值与 `.dark` 覆盖和现有 token 同住 `app.css`，组件零字面量；背景与前景别名既有 token，高亮块和纯文本块彼此一致；独立语法色板避免把语义色或品牌 teal 挪作装饰。
3. **细粒度同步形态对启动与首块最友好。** 依赖面仅限 core、JS regex 引擎与实际用到的 grammar；同步 tokenize，boot 语言在模块就绪后立即着色，没有异步引擎等待或首帧纯文本闪变。
4. **入口 chunk 不背高亮成本。** 动态 chunk 与 idle 预取把 shiki 移出首屏关键路径；对话首块到达前通常已预热，加载前纯文本、就绪后单向切换不闪回；预算可用构建产物体积直接核验。
5. **React span 单一渲染器守住安全姿态并简化一致性。** 文本继续以 React 元素渲染，符合 `RoundProse` 既有约定；定稿与流式同形天然成立，无需维护两条渲染臂的对齐测试。
6. **范围克制换可控边界。** 基础高亮只承担围栏着色；流式增量与视口激活各有独立正确性约束与验证面，留在后续演进，当前决策范围清晰可验。
7. **边界防护覆盖已知运行风险。** `Map` 别名挡住 assistant 撰写标签的原型查询；1000 字符长行上限约束 JS regex 引擎在超长行上的扫描成本；eager compile 避免部分 token 流；Go/Perl 补丁消除已知语法回溯与误分词。

## Considered options

- **`@streamdown/code` 插件路径（插件 + 自绘 `CodeBlock` 壳 / 插件 + streamdown 内置代码块 / CSS 覆写内置块）**：插件只提供 `highlight()` 调用的薄封装，仍要自绘 token 渲染来保住外观、主题与 i18n；完整 shiki 元数据入包而且逐语言异步创建 highlighter，首帧纯文本回调，无增量、视口与长行上限；内置块的外观、操作栏、行号默认值与 `DESIGN.md` 及现有 `CopyButton` 冲突，覆写上游 DOM 又易随升级破碎。**否决**——自建细粒度 `shiki/core` 单例并保留自绘 `CodeBlock` 壳。
- **`rehype-highlight` / lowlight**：基于正则的语法在 TypeScript 等载荷上保真度更差，且为单一表面引入第二套高亮词汇与主题化方式。**否决**——shiki TextMate 语法与单套 CSS 变量主题。
- **完整 `shiki` bundle / oniguruma WASM 引擎**：全量语法与主题进包，或需异步初始化，与首屏预算和同步启动冲突。**否决**——细粒度 core 与 JS regex 引擎按需加载。
- **`codeToHtml` + `dangerouslySetInnerHTML` 作为定稿臂（双路径渲染）**：避免 DOM 翻搅的收益只在增量流式场景成立；基础高亮不带增量，双路径只增加一条需论证的 API 与对齐测试成本，并与 `RoundProse` 的无 innerHTML 姿态冲突。**否决**——统一 React span。
- **在基础高亮中一并引入流式增量高亮会话 / 视口激活高亮**：前者需要缓存已完成行 span 与 grammar state、保证结果与全量 tokenize 逐 token 一致、React 分组保留 DOM、处理非追加输入与语法切换重置；后者需要共享 `IntersectionObserver`、单向激活与无 API 回退；两者各有独立正确性约束，当前没有实测负担。**否决**——留作后续独立演进。
- **boot 只放 3 种语言（SQL/Python 也懒加载） / 全部语言静态引入、不做白名单**：前者让数据分析工作台最高频的 SQL/Python 首次出现先纯文本再切换；后者每个 grammar 都入首包并拖慢预热，且失去跨版本稳定的显式白名单。**否决**——boot 5 种加 55 种懒加载白名单。
- **严格复用现有 DESIGN 语义色映射语法类别 / 直接使用 shiki 内置 `github-light` 与 `github-dark`**：前者色彩类别不足且让品牌 teal 装饰化，后者背景与前景和 DESIGN token 脱节。**否决**——独立语法色板经 CSS 变量。
- **不写 ADR，仅代码注释记账**：选型偏离流式渲染库的现成路径且是真实取舍，代码注释不足以记录被否决的替代方案。**否决**——独立 ADR 记录取舍。

## Consequences

- **v1 范围修订。** 既有的代码块 v1 范围裁决由本条修订：已知语言的围栏代码块获得着色，长块折叠仍不做；`DESIGN.md` 的 `code-block` 与 `chat-exchange` 段与语法色板同步落档。ADR-0120（vega-lite 双门）与 ADR-0103（settle swap 标记一致）的既有契约不变。
- **新增依赖与产物体积。** 前端新增直接依赖 `shiki` 与 `@shikijs/langs`；入口 chunk 不含 `shiki`，高亮模块惰性 chunk 与 55 个懒加载 grammar 各自成块，某语言首次出现时才拉取其 grammar 并在就绪后单向切换为高亮；boot 5 种随高亮模块 chunk 一同到位。
- **主题表面。** `app.css` 新增 `--shiki-*` 自定义属性（`:root` 与 `.dark` 两套），`DESIGN.md` 登记独立语法色板；组件与 TS 侧不出现颜色字面量。后续换肤或调色只动 CSS 变量与 DESIGN token 表。
- **渲染与安全姿态。** 代码块文本继续以 React 元素渲染（无 `dangerouslySetInnerHTML`）；定稿与流式共用同一 span 渲染器，`RoundProse` 的流式契约与模块级 components 映射身份保持不变。
- **共享底座与扩展面。** 语言表、引擎单例、懒加载订阅、span 产出、主题变量与长行上限集中在共享高亮模块；新增代码表面只需消费其 token 结果并自行组合展示（如行号栏、diff 行底色、高度上限），不需要重新选型或复制色板。本轮未接入的代码表面维持纯文本等宽，后续接入只增渲染壳，不改本轮裁决。
- **已知边界。** 长度 ≥ 1000 UTF-16 单位的单行不做着色（且不改变 shiki 语法状态跨行传递的现状）；未知或缺失语言为纯文本；流式长围栏在每个 delta 重新 tokenize，总成本随围栏长度平方增长；长对话中屏外代码块仍会在挂载时 tokenize 并创建 span。前两项是本次明确的覆盖边界；后两项分别由「流式增量高亮会话」与「视口激活高亮」两个独立演进方向解决，本条不承诺其时机，届时不改本条的接口与主题形态。
- **测试面。** 新增覆盖 token span 结构、别名与原型安全、未知或缺失语言回退、懒加载单向切换、长行上限、主题 CSS 变量取值、定稿与流式同形；既有 vega-lite 双门、表格横向滚动帽、`CopyButton` hover 与复制载荷、未闭合 fence 内 caret 隐藏、animate 跳过代码块、内嵌 HTML 原文显示的回归测试保持全绿。
- **后续演进。** 流式增量高亮（缓存已完成行 span 与 grammar state、React 分组 reconcile）与视口激活（共享 `IntersectionObserver`、单向激活）留待有实测卡顿或规模证据时另行决策；Go/Perl 语法补丁需随 `@shikijs/langs` 升级复核，上游收纳相应修复后可删除本地补丁（实施时 `@shikijs/langs` 4.7.0 的 Go 语法已收纳修复规则，Go 加载器对已修复规则原样通过、仅旧规则命中时替换；Perl 补丁仍生效）。

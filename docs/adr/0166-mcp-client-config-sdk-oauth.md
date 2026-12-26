# MCP 客户端：独立配置、rmcp 内核与远程 OAuth

## Decision

1. **MCP 注册表独立为版本化文件。** 用户配置的外部 MCP 服务器从 app-config 移至 `<app_data>/mcp.json`（`format_version` 加 `servers`），拥有独立的原子写、写锁、header 校验与密钥名扫描；app-config 只保留偏好与默认值（ADR-0038）。不迁移旧 app-config 中的 `mcp_servers` 键：无外部用户，旧键按未知字段忽略，用户手动重新添加。
2. **MCP 协议内核采用官方 Rust SDK `rmcp 3.16`。** stdio 与 Streamable HTTP 统一经 `rmcp` 连接，生命周期取 `Auto`（2026-07-28 优先，2025-11-25 legacy 回退）；协议协商、标准 HTTP 头、会话、分页、取消与输出校验归 SDK。每轮连接模型、`mcp__<slug>__<tool>` 工具命名、超时与取消（stdio 整棵进程树终止）、`tools/call` 结果信封（`content` / `isError` / `structuredContent`）透传与既有分页上限语义保持不变。
3. **SSE 传输退役。** `McpTransport::Sse`、SSE 客户端、前端 SSE 选项、JSON 导入的 sse 分支与相关类型全部移除；旧 `mcp.json` 含 `sse` 时走类型化读取错误与重置入口；插件导入中的 `sse` MCP 声明按新增不支持组件呈现并跳过该 server，包内其余技能与 MCP 正常安装。
4. **远程 MCP 采用 OAuth 2.1 显式授权。** Streamable HTTP 服务器未配置静态 `Authorization` header（含 keychain secret header）时自动支持 OAuth：连接或探测遇到 401 Bearer challenge（带 `resource_metadata`）标为需要授权；设置页行内提供显式的授权与登出操作，不在回合中自动打开浏览器。动态客户端注册、PKCE `S256`、`resource` 参数与 scope 自动选择归 `rmcp` 的 auth 状态机。授权回调使用仅在一次授权尝试期间存在的 loopback 监听：优先固定端口，端口占用时回退临时端口并用新 redirect_uri 重新动态注册；静态 `Authorization` header 与 OAuth 互斥，保存时校验拒绝并存。
5. **OAuth 凭据存 keychain 单记录。** 每个 OAuth server 使用一个 keychain 账号 `mcp-<id>-oauth`，值为 JSON 记录：`credentials`（`StoredCredentials`：client_id、token、granted_scopes、token_received_at、issuer）、`metadata`（缓存的授权服务器与 protected resource 元数据）、`client`（动态注册信息与 redirect_uri）、`server_url`（绑定端点）。token 不进配置、日志、错误文案与工具结果；登出只清 `credentials` 并保留 client 注册与 metadata；删除 server 清整个账号；`server_url` 变更作废旧 grant 并标为需要授权；刷新按 server 串行化。
6. **MSRV 提升到 1.88。** `rmcp 3.16` 声明 MSRV 1.88（edition 2024）；`rust-version` 声明由 1.86 提升到 1.88，更高的 MSRV 需求另行决策。

## Context

现行 MCP 客户端是自研实现：`src-tauri/src/mcp/client.rs` 的 `McpClient` trait 与 `StdioClient` / `HttpClient` / `SseClient`，握手固定发送 `protocolVersion = "2024-11-05"`，POST 不带 `Accept: application/json, text/event-stream`，不处理 `Mcp-Session-Id` 与 `MCP-Protocol-Version`，也没有 OAuth 能力，无法连接要求 OAuth 2.1 的远程 Streamable HTTP MCP 端点。

外部 MCP 服务器注册表目前作为 `AppConfig.mcp_servers` 存在 app-config 中，前端经整份 app-config 镜像读写；`src-tauri/src/app_config/io.rs` 的读路径对任何解析失败（包括 transport 枚举变化）都 honest-degrade 为默认配置，MCP 注册表即将承接 transport 退役、协议升级与 OAuth 字段等 schema 变动，坏条目会连带重置 profile 等偏好。

官方 Rust SDK `rmcp 3.16` 实现稳定版 2026-07-28 协议并兼容 2025-11-25 及更早版本，内置 stdio 与 Streamable HTTP 客户端，提供协议协商、标准 HTTP 头、会话、分页、取消、输出校验，以及按 MCP 2026-07-28 authorization 规范的 OAuth 2.1 状态机（RFC 9728 protected resource metadata、RFC 8414 与 OIDC 授权服务器元数据、RFC 7591 动态客户端注册、CIMD、PKCE `S256`、RFC 8707 `resource`、scope 自动选择与升级、自动刷新）和 `CredentialStore` / `StateStore` 接口；它不提供 legacy SSE 客户端传输，也不提供浏览器回调监听、keychain 存储实现与设置页授权入口。

远程 OAuth MCP 端点通常返回 `401` 与 `WWW-Authenticate: Bearer resource_metadata=...`，要求短时效 access token 与轮换 refresh token；授权需要显式浏览器交互、凭据持久化、刷新与失效后的重新授权路径。MSRV 1.86 由 ADR-0116 确定（rig edition 2024 地板 1.85），而 `rmcp 3.16` 要求 1.88。

## Why

1. **MCP 注册表与偏好分文件隔离故障域。** transport 与 OAuth 字段持续演进，独立文件加独立版本与类型化错误让坏配置只影响 MCP 列表，不再连带重置 profile 等偏好；MCP 编辑也不再重写整份 app-config。
2. **官方 SDK 承担协议与授权状态机。** 协议协商、标准头、会话、分页、输出校验与 OAuth 发现、注册、PKCE、刷新由维护中的实现承载；`Auto` 生命周期同时覆盖现代服务器与旧版 `initialize` 服务器。
3. **SSE 退役收窄维护面。** legacy SSE 已无主流服务商使用，SDK 也不提供对应客户端；删除整套传输实现与前端入口后，维护面收敛为 stdio 与 Streamable HTTP，插件中的 sse 声明透明报告为不支持组件，不阻断整包安装。
4. **显式 OAuth 授权与隔离的凭据存储。** 授权由用户在设置页显式触发，不在回合中自动打开浏览器；token 只进 keychain 单记录，刷新串行化、URL 变更失效与登出清理语义明确；scope 由元数据自动选择，不增加配置面。
5. **MSRV 跟随依赖的真实地板。** `rmcp 3.16` 需要 1.88，提升到最低可用值即可，后续需要更高版本时另行调整。
6. **不做数据迁移。** 当前无外部用户，旧 `mcp_servers` 键忽略让用户重加，省去一次性迁移代码与测试，也避免迁移窗口的配置损坏风险。

## Considered options

- **保留自研 MCP 客户端，仅补协议头、会话与 OAuth**：需长期维护协议协商与 OAuth 两套实现，且容易与 MCP 规范演进漂移。**否决**——采用官方 Rust SDK。
- **继续把 MCP 注册表放在 app-config，仅让 transport 反序列化宽容**：后续 OAuth 字段仍存放在 preferences 文件，故障域不隔离，坏条目仍可能重置整份配置。**否决**——独立 `mcp.json`。
- **仅让带 OAuth 的远程 Streamable HTTP 走新 SDK，其余保留旧实现**：双栈意味着两套协议实现、两套测试与两套失败语义。**否决**——stdio 与 Streamable HTTP 统一迁移。
- **保留 legacy SSE 客户端或 SSE 兼容解析**：无主流服务商使用，SDK 无对应 transport，保留只增加维护与测试面。**否决**——SSE 退役。
- **对旧 app-config `mcp_servers` 做数据迁移**：无外部用户，一次性迁移代码与测试成本高于让用户手动重加。**否决**——忽略旧键。
- **OAuth 在回合内自动弹浏览器 / 增加显式 OAuth 配置开关**：前者打断回合执行，后者增加表单与配置面；按 401 challenge 自动识别并在行内提供显式授权即可。**否决**——显式行内授权。
- **把 OAuth 凭据写进 `mcp.json` / 拆成多个 keychain 账号**：token 是密值，不能进配置文件；多账号引入一致性维护。**否决**——单 keychain JSON 记录。
- **回调每次使用临时端口 / 常驻回调端口**：每次临时端口导致重复动态注册，常驻端口增加暴露面与生命周期管理。**否决**——固定端口优先、占用回退临时端口且仅尝试期间监听。
- **MSRV 一次提升到 1.97.1**：超出 `rmcp 3.16` 的最低要求，属预支更高的工具链门槛。**否决**——最小提升到 1.88。

## Consequences

- **校准 ADR-0038**：app-config 保持 preferences-only；MCP 注册表移至独立 `<app_data>/mcp.json`，旧键不迁移。
- **校准 ADR-0076**：MCP 网关的服务器配置存储改为独立文件；客户端协议内核改为官方 Rust SDK，SSE 传输退役；工具面命名、每轮连接、审批与结果透传语义不变。
- **校准 ADR-0116**：MSRV 由 1.86 提升为 1.88（`rmcp 3.16` 的最低要求）。
- **校准 ADR-0029**：OAuth token 存入 keychain 账号 `mcp-<id>-oauth`，不进配置、日志、错误文案与工具结果；登出与删除 server 的清理语义明确。
- **新增依赖与工具链**：新增 `rmcp 3.16`（`client`、`transport-child-process`、`transport-streamable-http-client-reqwest`、`auth` feature；`auth` 随后续 OAuth 票启用）；reqwest 仍为 0.13 同线；MSRV 1.88。
- **兼容面**：不迁移旧 `mcp_servers`；旧 `mcp.json` 含 `sse` 走类型化读取错误与重置；插件导入的 sse 声明按不支持组件呈现并跳过，不阻断整包安装。
- **行为不变面**：`mcp__<slug>__<tool>` 命名、每轮连接模型、超时与取消（stdio 整棵进程树终止）、`tools/call` 结果信封透传、分页上限与插件归属诊断。
- **测试面**：协议协商的现代与 legacy 回退、stdio 进程树终止、OAuth 401 识别、回调 `state` 与 `iss` 校验、端口占用回退、刷新与失效转需要授权、登出与删除清理、URL 变更失效、静态 `Authorization` 互斥、插件 sse 预览。
- **后续**：OAuth 端到端验收依赖外部要求 OAuth 2.1 的远程 Streamable HTTP MCP 端点；更高的 MSRV 需求另行决策。

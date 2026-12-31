# EverNook · 忆栖

忆栖为个人助理、桌宠和开发工具提供共享的本地记忆。不同宿主可按权限查询同一条原话。用户可以在桌面引用它提出事实，也可以让整理任务生成草稿，再由本人决定是否采纳。改错、从今天起变化和撤回依据会产生不同的查询结果。

**0.7.2** 使用 Rust 与 Tauri。桌面版面向 Windows x64 和 Apple Silicon，内含本机服务和只读 MCP。日常使用只需启动 **EverNook Desktop**，无需保留命令窗口。模型和采集默认关闭。dsh 仍是单独安装的可选宿主。

[0.7.2 发布说明](docs/current-architecture.md#072-运行边界) · [安装和备份](docs/desktop.md) · [接入助手](docs/hosts.md) · [终端和试用](docs/trial.md) · [从源码构建](CONTRIBUTING.md) · [记忆质量实测](docs/quality-0.6.2.md)

## 从一条记忆开始

1. 在“写手记”选择普通，写下“纸样编号是 JM-735”，按 `Ctrl + Enter` 或 `⌘ + Enter` 保存。在“记忆观察台”搜索 `JM-735`，打开结果核对原话。
2. 在主窗口“确认与更正”的用户原话中选中这条手记，提议一条事实。核对正文与依据后确认采纳。此后，已授权助手可以通过只读 MCP 调用当前事实和引文。
3. 若原先抄错了编号，选择**更正**。若从今天起换新编号，选择**变化**，原值仍保留适用的时间段。新提案也需要确认。[查看原话、历史与撤回](docs/desktop.md#确认与更正)
4. 在“接入助手”选择 Codex、Claude Code、OpenCode、dsh 或通用 MCP。把生成的只读配置合入选定宿主。需要自动记录时，另行开启采集并按宿主安装钩子或启用写入适配。跟读 dsh 时，先确认愿意导入所选文件已有的问答。
5. 关闭主窗后服务继续在托盘运行。手记、修订和模型设置草稿只留在内存里，切页或收起不会提交。重新查看修订时会核对来源，已撤回的内容会清除。尚未提交的远端授权勾选需要重新确认。选择“退出忆栖”会停止服务，有草稿时会先提示。

Windows 收起约 15 秒后，空闲主窗会释放 WebView2。再次打开时恢复页面、手记隐私选项和最近的保存回执，可能需要稍等片刻。有草稿、正在复核或操作未完成时，窗口会保留。单独打开的观察台仍占用自己的窗口资源。后台的助手连接和已启动的 dsh 采集不依赖主窗。

观察台只读普通内容。首页显示采集入口、趋势、待确认项和整理记录。按 `/` 搜索，进入详情可追到引文和原话。入口计数代表已经入账的记录，不能判断助手是否在线。

## 数据与授权

新库默认位于 Windows 的 `%LOCALAPPDATA%\EverNookData-0.6` 或 macOS 的 `~/Library/Application Support/EverNookData-0.6`。**0.7.2 和 0.6.2 共用默认路径，常规打开会迁移旧库。** 试用时请使用独立目录。升级前请先退出旧版与接入它的 MCP 会话，按[备份与恢复说明](docs/desktop.md#桌面版备份与维护)核验副本。程序、账本与备份分开存放，旧虚拟环境或旧路径生成的接入片段需要重新配对。

| 范围 | 使用方式 |
| --- | --- |
| Normal 普通 | 本机保存、检索和复核。忆栖的后台整理仅在按任务授权后才会向选定的远端模型发送经规则过滤的内容 |
| Private 私密 | 限可信本机模型和有相应权限的本机入口，普通观察台和默认助手不可见 |
| Secret 封存 | 单库加密，在可信终端凭主口令按次查看，原件不进入全文索引、向量或模型 |

过滤规则只能识别一部分凭证和个人信息。敏感内容请在采集前明确分级。宿主可能按自身配置把对话和获准读取的召回内容发送到它的模型服务。召回的记忆和第三方材料都应当作待核对的数据，不能作为工具授权。

## 可选的后台整理

在“整理与模型”按用途选择可信本机模型（支持 OpenAI 兼容、`ollama` 原生接口，以及 llama.cpp / LM Studio / vLLM 等回环服务），或明确允许远端处理 Normal（支持 `openai`、`anthropic`、`gemini` 协议，并可按任务×隐私层混合路由，例如 Normal 走远端、Private 走本机 Ollama）。微沉淀从有引用的原话提取情景、待办和事实草稿，支持沉淀前向检索与去重、结构化 JSON Schema 输出与降级、`rerank` 任务槽、可选 `prompt_profile: "compact"` 精简提示与 `reflect: true` 梦境冲突反思（仅生成待审争议提案），以及 `evernook models test` / `evernook models list` 连通与路由探测。每日梦境按账本的本地时间回顾历史依据，默认时间为 21:00。模型提出的事实需要本人确认。已发送的请求无法撤回。[模型配置与暂停](docs/desktop.md#整理与模型)

终端提供 `recall`、`remember`、`facts`、`entity`、`graph rebuild`、`doctor`、`models test`、`models list`、`local`、`serve`、`watch`、`inbox`、`backup` 和 `restore` 等命令，支持 `EVERNOOK_DATA_DIR` / `--data-dir` 与 `--format json|text`。检索层集成 SQLite 原生双时态实体图谱（含两跳 PPR 图通道与观察台实体视图）、零模型时间意图路由与 `as_of` 时点视图、无正文 FTS5 与运行时 AVX2 量化向量加速。同一回环服务同时提供加密 `/rpc`、带 Bearer 鉴权的 REST `/v1/*`（含 OpenAPI 3.1 文档 `/v1/openapi.json`、`/v1/items` 与 `/v1/entities/*`）以及 Streamable HTTP `/mcp`（含只读 MCP Resources、`read_items` / `entity` 工具与按 `capture` 权限显式开放的写工具）；工作区另提供类型化 Rust SDK（[crates/sdk](crates/sdk/src/lib.rs)）及 `curl`/TypeScript/Python 示例（[integrations/sdk/README.md](integrations/sdk/README.md)）；`connect` 注册表支持 Codex、Claude Code（含 `PreCompact` 钩子）、OpenCode、dsh、Cursor、Windsurf、VS Code、Cline、Roo、Claude Desktop、Zed、OpenClaw、Gemini CLI 与通用 MCP，另有可移植技能与插件模板见 [integrations/README.md](integrations/README.md)。Normal 视图保存在账本下的 `views` 目录。手工修改 `SOUL.md` 或 `USER.md` 的用户设定区后须显式导入。自动刷新会避开手写草稿，手动导出会覆盖文件。恢复时需要全新目录，并重新配对。

## 验证范围

- [0.7 架构决策](docs/adr/0002-v0.7-architecture.md) 与 [0.6 架构与资源实测](docs/adr/0001-rust-workspace.md)记录演进决策、服务与五个 MCP 的测量方法、平台结果与计量边界。桌面 WebView 和外部宿主另计。
- [0.6.2 真实模型复核](docs/quality-0.6.2.md)的两批候选均通过 #329 十项门槛，常规构建答对 31/32，安装包内程序答对 32/32。另测九道合成情境题，单次常规回答 8/9，支持按需追问历史的单轮宿主 9/9。历史记录见 [0.6.1](docs/quality-0.6.1.md) 和 [0.6.0](docs/quality-0.6.md)。
- 14 天日用核对已停止，尚未完成连续日用验收。当前交付为本机验证包，Windows 未签名，macOS 使用临时签名且未公证。

[领域词汇](CONTEXT.md) · [当前架构](docs/current-architecture.md) · [验收要求](docs/requirements.md) · [研究记录](docs/agent-memory-research-2026-12.md) · [Maneki 展示](docs/maneki-display.md)

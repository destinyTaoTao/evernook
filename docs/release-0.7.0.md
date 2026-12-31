# EverNook 0.7.0 发布说明

EverNook 0.7.0 在保持本地优先、单 SQLite 账本、原始证据不可篡改与三层隐私隔离（Normal / Private / Secret）的前提下，完成了性能与存储架构、检索与实体图谱、多协议模型层、标准对外接口和客户端生态的全面升级。架构细节与实测对照见 [ADR 0002](adr/0002-v0.7-architecture.md)。

> 0.7.1 勘误。0.7.0 的备份命令会先迁移原库。保留旧版日用时请避免用 0.7.0 打开旧库。并发重排、撤回重试、去重和时间线等修复见 [0.7.1 说明](release-0.7.1.md)。

## 主要变化

### 1. 存储引擎与运行性能
- **版本化 SQLite 迁移（`user_version` 1 → 4）**：旧版 0.6.x 账本打开时自动幂等升级。新增 4 条窄/部分查询索引、5 张可重建实体图谱表以及无正文 FTS5（`content='', contentless_delete=1`）。
- **无正文 FTS5 磁盘瘦身**：`original_search` 与 `memory_search` 不再在 FTS5 `_content` 中重复保存十六进制词元串，在 10,000 条原话 + 2,000 条记忆的合成账本上（`VACUUM` 后）总库体积减小约 64%。
- **连接池与回环服务提速**：长驻服务启用有界 SQLite 读写连接池（保留每次事务的原生路径 ACL 核验与 128 条语句缓存）、HTTP/1.1 Keep-Alive、8 线程工作池、凭据密钥缓存与水位/时间边界读缓存，并将 `scale-v1` 万条词法召回 P95 在加固版实测为 9.35 ms（预算 ≤ 200 ms），同时核心工作集实测为 16.16 MiB（预算 ≤ 20 MiB）。
- **变更日志定期维护**：长驻服务每 30 分钟执行水位安全的 `prune_catalog_changes(10_000)`，控制 `catalog_changes` 增长且不回退外部同步游标。

### 2. 检索、实体图谱与时间路由
- **SQLite 原生双时态实体图谱**：自动从可见 Normal / Private 记忆提取实体、别名、提及、双时态关系边与记忆关联（Secret 永不入图，全部 `ON DELETE CASCADE` 可随时重建），提供两跳个性化 PageRank 图检索通道、`entity` / `entity_timeline` 查询和观察台实体视图。
- **零模型时间意图路由与 `as_of`**：自动识别编号查询与中英文绝对/相对时间表达，支持 `context(as_of=...)` 按指定历史时点核查有效事实。
- **模块化检索流水线与渐进披露**：加权 RRF（保留完整编号优先级）、紧预算 token-Jaccard MMR 去重、按账本隔离的 ACT-R 热度、`detail=index|summary|full` 分层召回与 `read_items` 批量回读。

### 3. 向量索引、多协议模型与沉淀增强
- **量化增量向量与运行时 AVX2 SIMD**：USearch HNSW 支持 `F32`/`F16`/`I8`（默认 `F16`，SQLite 保留权威 `f32`）、在线增量增删、1× 内存流式校验读写与零依赖运行时 AVX2+FMA 向量内核。
- **多协议提供方与混合路由**：支持 `openai`、`ollama`、`anthropic`、`gemini` 四种协议、按任务×隐私层混合路由（如 Normal 走远端、Private 走本机 Ollama）、`rerank` 任务槽、结构化 JSON Schema 输出及降级、遵循 #335 租约/时间边界的 429/5xx 退避重试与模型连通探测。
- **沉淀质量工具**：微沉淀与每日梦境在选材阶段结合语义向量 + 实体图谱前向检索历史相关事实；发布前执行规范化正文 + 余弦 ≥ 0.95 确定性去重；支持可选 `reflect: true` 梦境冲突反思（仅生成待审 `dispute` 提案，绝不自动覆盖）与 `prompt_profile: "compact"` 精简提示。

### 4. 标准接口、SDK、宿主适配、CLI 与桌面/观察台
- **REST `/v1/*` 与 OpenAPI 3.1**：与加密 `/rpc` 共用同一回环端口和 `clients` Bearer 令牌作用域，提供 `/v1/health`、`/v1/openapi.json`（见 [openapi.yaml](openapi.yaml)）、`/v1/recall`、`/v1/items`、`/v1/entities/{entity}`、`/v1/entities/{entity}/timeline`、`/v1/map`、`/v1/topics/{topic}`、`/v1/facts/{slot}`、`/v1/turns`、`/v1/evidence`、`/v1/proposals`、`/v1/changes`。
- **Streamable HTTP `/mcp` 与扩展 MCP 工具**：支持 stdio 与 Streamable HTTP 两种传输、只读 MCP Resources（`evernook://views/*`、`evernook://topics/*`）、6 个默认只读工具（`recall`、`read_items`、`entity`、`memory_map`、`read_topic`、`read_fact`）及仅在令牌具备 `capture` 权限时开放的受限写工具（`remember`、`propose_fact`、`forget`）。
- **类型化 SDK 与多语言示例**：工作区新增 Rust SDK `crates/sdk`（`evernook-sdk`：远程 `EverNookClient` + 内嵌 `EmbeddedEngine`），并在 [integrations/sdk/README.md](../integrations/sdk/README.md) 提供 `curl` / TypeScript / Python 调用示例。
- **14 个宿主适配与便携模板**：`connect` 统一注册表覆盖 `codex`、`claude`（含 `PreCompact` 钩子）、`opencode`、`dsh`、`generic`、`cursor`、`windsurf`、`vscode`、`cline`、`roo`、`claude-desktop`、`zed`、`openclaw`、`gemini-cli`，配套 [integrations/](../integrations/README.md) 便携技能与 Claude Code 插件模板。
- **CLI 与 UI**：CLI 支持 `EVERNOOK_DATA_DIR` / `--data-dir`、`--format json|text` 及 `recall`、`remember`、`facts`、`entity`、`graph rebuild`、`doctor`、`models list`、`models test`；桌面“整理与模型”新增多协议混合路由与探测。`prompt_profile` 和 `reflect` 的表单读写在 0.7.1 补齐；观察台新增实体与关系浏览视图。

## 从 0.6.x 升级说明

1. **先停止旧进程再升级**：退出正在运行的 0.6.x 桌面应用/核心服务以及已连接的 MCP 子进程，请用旧版或 0.7.1 的 `evernook backup` 留存一份加密备份。
2. **原地沿用默认账本目录与自动迁移**：0.7.0 继续默认使用 `EverNookData-0.6`。首次用 0.7.0 打开现有 0.6.x 账本时，会自动按事务幂等执行 `user_version` 1 → 4 迁移（建立索引、实体图谱表并重建无正文 FTS5）。迁移完成后旧版 0.6.x 程序将不再打开已升至 v4 的账本。
3. **旧库释放磁盘空间的说明**：从 v1–v3 原地升级到 v4 时，旧 FTS5 释放的 SQLite 页会回到空闲页列表供后续写入复用，磁盘文件大小不会立即收缩；上面的体积数据来自执行 `VACUUM` 后的合成库。备份恢复不保证缩小文件。全新初始化的 0.7.0 账本直接享有精简体积。
4. **重建存量记忆的实体图谱**：旧账本升级到 v3/v4 后，已有历史记忆默认尚未写入实体图谱；可执行 `evernook graph rebuild <账本目录>` 一次性从可见原话与记忆重建实体与关系（Secret 自动跳过）。
5. **配置与宿主配对兼容性**：既有 0.6.x 的模型配置文件、桌面 `desktop-models.json` 以及 Codex / Claude / OpenCode / dsh 只读配对片段继续兼容；旧版 F32 向量索引会在后台按新默认 F16 格式重建，SQLite 中的权威 f32 嵌入无需重新向模型请求。

## 验证范围与已知边界

- 自动化回归覆盖格式检查、严格 Clippy、全工作区 Rust 测试、前端与守卫 Node 测试，以及 Windows x64 Release 下的 `evernook-bench --enforce`（内存/延迟预算）与 `evernook-scale`（10k 原话 + 2k 情景召回）和 Stage 4 独立黑盒端到端及安全审计。
- 本次自动化验证均基于本机合成语料与确定性模型替身，不替代真实大模型 #329 质量复核、14 天连续日用验收、macOS Apple Silicon 签名/公证或 WebView2 端到端界面点击测试。
- Windows 安装包未代码签名，macOS 应用包仅使用临时签名且未公证，仍按本机验证包口径交付。

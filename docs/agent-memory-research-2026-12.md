# 个人助理共享记忆研究与取舍

2026-12-05。优先让助理能核对过去事实的原话，并在当下取到与问题相关、已经确认的用户画像。桌宠、终端与 IDE 共享本机 SQLite 账本，原话、当前版本与历史版本可追查，Markdown 是可重建的投影。先补现有读取路径，再用对话验证助理是否在合适的时候使用记忆。 [当前架构](current-architecture.md) · [宿主协议](hosts.md)

## 论文与项目带来的取舍

- **TransMem（11-07）**把偏好变化单独保存，检索到事实后再找相关变化。EverNook 已支持按生效时间与获知时间查事实，以及 `read_fact(previous=true)`。采用可核对的历史读取，先补所选事实版本的直接引文。偏好变化图等到真实用例需要跨多次变更解释时再评估。 [论文](https://arxiv.org/abs/2611.10683)
- **ContextFact（11-22）**发现，相邻轮次组合在相同轮次预算下改善证据可达性，扩大窗口的效果不稳定。EverNook 已存双角色原话，并能返回带位置的节选。先验证能否找回解释事实所需的最小证据组合，延后按相邻轮自动展开和跨会话实体图。 [论文](https://arxiv.org/abs/2611.29155)
- **When Users Don’t Ask（09-03）**用隐式提问和多线索组合测自然对话，分别看检索和回答。采用这种成对评测，加入该克制及本轮要求覆盖历史的用例。查询重写先等对照明确损失发生在召回阶段，避免给每轮加模型调用。 [论文](https://arxiv.org/abs/2609.03467)
- **PRISM（11-30）**分别维护用户信息与从交互反馈学得的助理策略。EverNook 已有用户确认、原话依据和后台沉淀。保留画像确认边界。自动学习助理策略涉及反馈质量、权限和回滚，等长期试用中出现可重复的失效再评估。 [论文](https://arxiv.org/abs/2611.41123)
- **GAPMem（12-03）**在偏好进入候选前核对适用场景、排除条件与冲突关系。作者只报告了三个 CUPID 探索样例，图约束的独立作用与端到端个性化效果仍待验证。用这三个维度设计后续正反对照，检查同一偏好何时该用、何时应省略、与本轮要求冲突时谁优先。图依赖延后评估。 [论文](https://arxiv.org/abs/2612.05422)

GitHub 活跃度为 12-05 查询快照。各项日期为默认分支最近提交的 UTC 日期，星数用于辅助判断关注度。

| 项目 | 星数 · 最近提交 | 对 EverNook 的启发 |
| --- | --- | --- |
| [Honcho](https://github.com/plastic-labs/honcho) | 8,392 · 12-04 | 记录双角色原话、异步形成用户表示，dsh 插件按当前消息取用户上下文。采用按当前问题优先挑选已确认画像，已有隔离采集与按需读取，延后逐轮画像推理调用。 [记忆技能](https://github.com/plastic-labs/honcho/blob/5a6e523534e884b0b1535f423f06d91d31561750/skills/honcho-memory/SKILL.md) · [dsh 插件](https://github.com/plastic-labs/dsh-honcho/blob/22c6df79c2d95ced6a92f4a4b5c4ed6d2052eca5/README.md) |
| [Mem0](https://github.com/mem0ai/mem0) | 70,066 · 11-27 | `add` 支持结构化提取与直接保存两种模式。EverNook 已将可靠保存与后台沉淀分开，并在发布派生记忆前回查来源。复用现有账本，当前没有接入另一套存储和提取流水线的需求。 [写入文档](https://github.com/mem0ai/mem0/blob/cae3d8cda89437863e047a311688d7f44cceef60/docs/core-concepts/memory-operations/add.mdx) |
| [Letta Code](https://github.com/letta-ai/letta-code) | 3,966 · 12-05 | 共享记忆仓库用 Letta Cloud 托管的 Git 和可挂载文件投影。EverNook 已有本机账本、Markdown 投影与按权限的变更游标。延后跨设备同步，以免提前引入共享写入冲突与撤回传播问题。 [共享记忆技能](https://github.com/letta-ai/letta-code/blob/08b82fcf113a52d12a4ac9b77b209d00c6121dae/src/skills/builtin/letta/managing-shared-memory/SKILL.md) |

## 本轮落点

- **历史事实引文。** 按已有时间选择规则读取事实，再精确核对该版本的直接引文、来源和字符范围。用两次变更和一次更正的合成记录检查旧值与新值的引文归属，同时核对撤回、隐私和紧预算。验证边界是账本读取与宿主可见结果，模型如何引用需另测。 [#288](https://github.com/destinyTaoTao/evernook/issues/288)
- **按问题取已确认画像。** 优先选择与当前查询匹配且当前可见的已确认画像，覆盖目标早于最近 40 个候选的情况。用较早匹配项和超过 40 条较新干扰项复查，再核对待确认或已失效条目、空查询与紧预算。验证边界是上下文封包，长期个性化收益待实测。 [#289](https://github.com/destinyTaoTao/evernook/issues/289)
- **相邻问答暂缓自动扩展。** 每行使用独立临时账本，按序将两句写入同一会话，不做沉淀。以另一召回身份调用 `context(query=查询, deep=True, egress=True, budget=2048)`，核对 `evidence` 的原话和角色。

| 第一句 | 第二句（用户） | 查询 | 实际入包 |
| --- | --- | --- | --- |
| 助手：花梨木展柜提货凭据是哪一个？ | 给工作人员看 KL-7824。 | 花梨木展柜提货凭据 | 仅助手提问 |
| 助手：白瓷展架布置要留哪一侧？ | 它得靠着南墙。 | 白瓷展架布置 | 仅助手提问 |
| 用户：黄松样柜的编号为 ZQ-713。 | 另外，午餐预订号是 FH-409。 | 黄松样柜的编号 | 仅样柜原话 |

两组正例均漏掉用户短答，转题对照中的午餐预订号未误入。自动拼接下一句会补足前两例，也会让第三例带入无关信息。账本目前缺少可靠的回复关联，暂时保留原有查询行为。

## 复测与下一步

在 `8636e0d` 的源码环境，用 Python 3.14 运行 `./.venv/Scripts/python.exe scripts/eval_situated.py`。脚本用独立临时合成账本，逐行输出 `arm` 和 `exact_original`。无模型基线中，普通召回有 3/9 条目标原话进入最终输入，人工补入目标原话的 oracle 为 9/9。九例中包含应该克制的提问和本轮明确改要求的提问，这两个场景都可能适合省略旧记忆。命中计数用于定位输入缺口，产品指标应看回答是否适时采用记忆。 [评测脚本](https://github.com/destinyTaoTao/evernook/blob/78aa8fd8736c2c14cd8387e18850d49a87cc3d60/scripts/eval_situated.py) · [试用记录](https://github.com/destinyTaoTao/evernook/blob/78aa8fd8736c2c14cd8387e18850d49a87cc3d60/docs/trial.md#自然对话怎样使用记忆2026-12-02-源码实验)

2026-12-05 已用真实 dsh 在隔离账本上完成跨宿主对照。自然排列、转题广播和本轮改口分别核对了模型收到的内容、实际工具调用和最终答案。原生宿主有一次读到了偏好并排对顺序，仍自行添加核对流程。扩大检索范围不能单独解决这个交付问题。真实长期使用的收益仍待验证。[三种场景的结果与复测命令](https://github.com/destinyTaoTao/evernook/blob/78aa8fd8736c2c14cd8387e18850d49a87cc3d60/docs/trial.md#真实-dsh-怎样使用已确认的偏好)

## 对标报告核验（2026-12-13）

以 EverNook `ca07a88` 为核验基点。外部资料能验证各系统如何工作。要判断哪种做法适合这个本机账本，仍需用相同证据、宿主和预算做对照。

- **Mem0。** 2025 论文先检索相似旧记忆，再由模型选择新增、更新、删除或跳过。开源版 v3 的自动提取已改为单次模型调用、只新增，旧记忆用作去重上下文，原有外部图存储也已移除。EverNook 可借鉴写入前找旧事实的思路，先用同主题不同实体、同一事实多次改口和超出最近 12 条窗口的样例，核对能否找对事实槽并保留版本及引文。[论文 §2.1](https://arxiv.org/html/2504.19413v1) · [开源版迁移说明](https://docs.mem0.ai/migration/oss-v2-to-v3) · [写入源码](https://github.com/mem0ai/mem0/blob/cae3d8cda89437863e047a311688d7f44cceef60/mem0/memory/main.py#L881-L1084)
- **Hermes。** 会话开始时冻结进入系统提示的 `MEMORY.md` 和 `USER.md`，会话中写盘的变更到下次会话才体现在该前缀。Curator 的 14/30 天是技能未使用后标记陈旧、可恢复归档的可配置默认值，默认管理助手创建的技能。EverNook 若试快照，应先确定宿主将记忆放在消息的什么位置，实测缓存读取量，并验证会话中撤回来源后下次请求的可见性。技能闲置天数不能说明一段个人经历已失效。[会话记忆](https://hermesagent.com/docs/user-guide/features/memory) · [Curator](https://hermesagent.com/docs/user-guide/features/curator)
- **Claude。** 官方发布包 2.1.84 的 `package/cli.js` 确有 Orient、Gather recent signal、Consolidate、Prune and index 四阶段提示。Claude Code 的 auto memory 可积累纠正和偏好，官方文档说明启动时最多读取索引前 200 行，另有大小限制。2.1.84 的实现按字符串长度截断，不能将文档中的 25 KB 直接当成中文的 UTF-8 字节预算。Claude API 的 Memory Tool 则由客户端执行文件操作并负责存储。三者分别能说明如何整理、加载和操作记忆。EverNook 是否放宽事实审批，仍需测量提案数量、误采纳和纠错成本。[版本发布包](https://registry.npmjs.org/@anthropic-ai/claude-code/-/claude-code-2.1.84.tgz) · [Claude Code 记忆](https://code.claude.com/docs/en/memory) · [API Memory Tool](https://platform.claude.com/docs/en/agents-and-tools/tool-use/memory-tool)
- **Letta 与 Graphiti。** Letta SDK 的常驻记忆块可按字符限长，后台 dreaming 可整理近期对话。若试预合成摘要，先测来源撤回、事实更正后各宿主能否同步失效。Zep 的双时间图有论文依据。Graphiti 将全文、向量、图遍历及重排做成多套配置，RRF 与 MMR 各有配方。可固定候选与字节预算，分别比较当前排序、RRF 和多样性重排带来的正确引文与误召变化。[Letta 记忆块](https://docs.letta.com/v1-sdk/memory/memory-blocks) · [Dreaming](https://docs.letta.com/configuration/memory) · [Zep 论文](https://arxiv.org/html/2501.13956v1) · [Graphiti 检索配置](https://help.getzep.com/v2/graphiti/working-with-data/searching)
- **GAPMem、Honcho 与跨消息关联。** GAPMem 的适用场景、排除条件、冲突关系只在三个 CUPID 案例上探索。Honcho 区分显式陈述与推理所得。可先用同一偏好的适用、例外及当轮改口构造对照，观察助手能否克制。HippoRAG 2 结合段落、图与 Personalized PageRank。A-MEM 由模型给笔记建链接并更新上下文。两篇都不能证明相邻消息有回复关系。已有短答漏召和转题反例，优先验证宿主能否提供可靠的回复标识，再考虑图扩展。[GAPMem v2](https://arxiv.org/abs/2612.05422v2) · [Honcho 的推理分层](https://honcho.dev/blog/blog/neuromancer-xr) · [HippoRAG 2](https://arxiv.org/abs/2502.14802) · [A-MEM](https://arxiv.org/abs/2502.12110)

LongMemEval 的知识更新、跨会话推理和无据克制可用于设计留出题。应分别记录原话入包、回答正确并引用依据、该省略时是否省略。本次未做同条件竞品或容量压测，无法据此给出行业排名、十万条亚百毫秒或缓存命中率结论。[LongMemEval](https://arxiv.org/abs/2410.10813) · [本项目已有实测](current-architecture.md)

### 对照本地代码后的决定

[既有本机测试](current-architecture.md)用 10,000 条合成原话及 2,000 条情景摘要，经加密 RPC 串行执行 100 次词法查询，p95 为 65.82 ms。另一次[密集修订测试](https://github.com/destinyTaoTao/evernook/issues/329#issuecomment-7655222678)在 2,500 个修订事项上直接调用本机上下文，主线两次 p95 都超过 200 ms。数据形态和调用路径都不同。前者无法保证十万条的延迟，后者也不能代表日常使用。用 `ca07a88` 做的[真实 dsh 固定对照](https://github.com/destinyTaoTao/evernook/issues/329#issuecomment-7653817418)应召回 22/22，答案正确 31/32，仍交付了 1 次 DSML，未过零次门槛。检索、宿主交付和后台更新须分别验证。

| 建议 | 核验与取舍 |
| --- | --- |
| 写入前查旧事实 | [原版本选择](https://github.com/destinyTaoTao/evernook/blob/ca07a88f632984a532373f1feffc15ee8896a322/src/evernook/meditation.py#L299-L331)在各分区按最近决定选至多 12 项，其中争议版本只提供 ID、槽位或其别名、争议状态和空正文。[后续修复](https://github.com/destinyTaoTao/evernook/blob/c1296b40773f1f61ed49da757e10d70e81a3fc2e/src/evernook/consolidation.py#L74-L81)先选生效版本再分区，争议版本须仍可修订才能入选。其他现值可以作为背景，进入修订目标还需通过[写入资格检查](https://github.com/destinyTaoTao/evernook/blob/c1296b40773f1f61ed49da757e10d70e81a3fc2e/src/evernook/meditation.py#L324-L335)。漏掉旧项会让模型无法指向该版本，不能断言必然写出重复事实。优先在原来的 12 项内按用户本轮原话补选，保留近期多数位置。用实际请求、待审提案和批准后的版本链验证。[#332](https://github.com/destinyTaoTao/evernook/issues/332) |
| 扩大自动接纳和观察页审批 | [自动采纳画像](https://github.com/destinyTaoTao/evernook/blob/78aa8fd8736c2c14cd8387e18850d49a87cc3d60/src/evernook/memory.py)仅限少量整句偏好。后台也可自动保存情景、洞见及符合条件的事项和关怀。事实与经验须确认。可信交互端可用独立的 `confirm` 或 `private_confirm` 凭据，通过 [`proposal.decide`](hosts.md#用户确认) 提交绑定提案的用户确认回执。先统计积压、误采纳与撤回成本。保持 [现行确认要求](requirements.md)，观察页及 MCP 继续只读。宽松匹配可以用于发现候选，不能据此判定用户已同意。 |
| 本机向量成为标准配置 | [ANN](https://github.com/destinyTaoTao/evernook/blob/78aa8fd8736c2c14cd8387e18850d49a87cc3d60/src/evernook/vector.py)覆盖四种派生记忆，每分区最多取 12 个标识，不传相似度。画像和原话未纳入。[候选融合](https://github.com/destinyTaoTao/evernook/blob/78aa8fd8736c2c14cd8387e18850d49a87cc3d60/src/evernook/memory.py)会合并词法与向量重合的 ID，并按时效和热度调整排序，尚无相似度门槛或语义去重。保留可选模型，先用固定样本比较同义提问、精确编号、无关查询和隐私过滤后的收益。 |
| 回复关联与冻结前缀 | [dsh 同步](https://github.com/destinyTaoTao/evernook/blob/78aa8fd8736c2c14cd8387e18850d49a87cc3d60/src/evernook/dsh_sync.py)把用户消息和随后完成的助手答复归为一轮。助手追问后的用户短答通常落在下一轮。只靠同轮编号或相邻次序无法区分回复与转题。按需 MCP 返回的资料也未必位于系统前缀。先测实际漏召和缓存读量，再决定是否改捕获契约。 |
| 优先扩展宿主 | 先以 [#329](https://github.com/destinyTaoTao/evernook/issues/329) 的实际回执验证读侧，另测后台更新。大批修订下的成本由 [#331](https://github.com/destinyTaoTao/evernook/issues/331) 单独测量。桌宠展示不代表已授权主动打扰。宿主写入、主动关怀和更宽审批都需要独立的权限与误用评估。 |

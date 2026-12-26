# EverNook · 忆栖

EverNook 为个人助理和 AI 桌宠提供共享的本地记忆。桌宠、终端和 IDE 可以连接同一个账本，延续人设、用户画像、未完成事项、共同经历、时态事实和可追查的原话。宿主管理对话和工具，EverNook 管理记忆及其来源。

**桌面版 0.5.2** 适用于 Windows x64 和本机固定 NTFS 磁盘。安装包自带 Python 内核，Rust 与 Tauri 管理窗口、托盘和服务。写手记、查原话、接入助手都不需要模型账号。[桌面安装与旧版迁移](docs/desktop.md) · [从源码构建](CONTRIBUTING.md#构建桌面安装包)

## 从一条记忆开始

安装后打开 **EverNook Desktop**。在“写手记”选择“普通”，写下“纸样编号是 JM-735”，按 `Ctrl + Enter` 保存。点击“记忆观察台”，搜索 `JM-735` 并核对原话。私密手记只供获授权的本机调用端查看。

在主窗口打开 **确认与更正**，从“用户原话”选择这条手记，提交一条事实，核对原文后确认采纳。再打开“当前事实”，可以更正记错的编号，也可以记录今天开始使用的新编号。[两种操作的历史查询结果不同](docs/desktop.md#确认与更正)。

在“接入助手”选择 Codex、Claude Code、OpenCode、dsh 或通用 MCP，生成默认只读配置。将片段合入选定宿主后才能召回。只有主动选择采集、在宿主接入相应钩子或写入适配器后，完整问答才会进入账本。关闭窗口后服务仍在托盘运行，选择“退出忆栖”才会停止。

**整理与模型** 默认关闭。若需要从对话自动提议事实，可选择可信本机模型，或明确授权远端处理选定任务的普通内容。模型提议的事实仍需本人确认。已配对的助手可通过只读 MCP 召回、追查原话及历史。[配置范围及失败处理](docs/desktop.md#整理与模型)

0.5.1 会检查后台草稿里的字母数字混合编号是否来自所引用户原话，并减少定向召回混入同类物品的编号。查询旧编号时可以定位已确认的现版，过去的值需按历史版本核对。对象名称与编号按词面识别，核对重要事实时请查看来源。[查看真实模型试验与已知限制](docs/trial.md#自动写入能否支持下一轮查询374)

## 旧版和终端入口

**0.5.2 的 [14 天日用核对](docs/trial.md#14-天日用核对)** 随 Windows 终端包提供。窗口分别显示本次后台整理模式、专用 Normal 跟读窗口数、实际入账和整理结果。已在 0.5.1 开始试用时，可以用新版程序打开原试用目录。每次启动 Web 仍需单独选择是否启用云端整理。

使用 [0.3.0rc2 本机试用包](docs/trial.md) 时，双击其安装目录的 **Open-EverNook.cmd**。原账本仍位于该目录内的 `memory`。切换到桌面版前，请先从旧版正常退出。

启动后保持窗口打开，选 `1` 保存第一条手记。回到浏览器，按 `/` 查关键词或编号，点击结果核对原话和引用。选 `2` 配对 Codex、Claude Code、OpenCode、dsh 或通用宿主，选 `3` 检查和补投，选 `0` 退出。默认只读接入。只有主动开启采集、在宿主加载对应配置后，问答才会进入账本。

从源码试用时，在独立虚拟环境中用 PowerShell 7 启动。本机入口不加载模型，Web 观察台只读 Normal。

~~~powershell
python -m pip install -e ".[mcp]"
evernook local (Join-Path $env:LOCALAPPDATA 'EverNookNotebook')
~~~

需要分别运行服务、调用 RPC 时，也可以用下面的命令创建另一个账本。

~~~powershell
python -m pip install -e .
$memoryRoot = Join-Path $env:LOCALAPPDATA 'EverNookMemory'
evernook init $memoryRoot
evernook serve $memoryRoot
~~~

在可信终端为宿主配对。配对输出含令牌，按宿主的本机秘密配置保存。重复配对同一入口会替换其令牌。

~~~powershell
$memoryRoot = Join-Path $env:LOCALAPPDATA 'EverNookMemory'
$env:EVERNOOK_TOKEN = (evernook pair $memoryRoot dsh capture recall | ConvertFrom-Json).token
'{"session":"demo","source":"first","role":"user","text":"下次带蓝色笔记本。"}' | evernook rpc capture
'{"query":"蓝色笔记本"}' | evernook rpc context
evernook export $memoryRoot
~~~

服务自动维护账本目录 views/ 下的 SOUL.md、USER.md、ACTIVE.md 和 MEMORY.md。MEMORY.md 按主题列出当前可见条目数、最近更新和摘录。梦境可将有共同引文依据的重复条目归档，详情保留合并来源。自动刷新会绕开已编辑文件。修改前两份的「用户设定」区后，通过 evernook import 导入，发生版本冲突时保留草稿并重新导出核对。手动 evernook export 会按当前账本重新生成文件。

## 模型与隔离

每日梦境回看旧情景时会定位到当时引用的原文片段。即使方法或约定写在长消息尾部，也可以进入本轮核对。每条历史原话仍只占一个窗口；相距很远、这一轮看不到的引文不会列为该情景的可用依据。

梦境核对引文时只在模型实际看到的窗口内定位。同一句话后来又出现在长消息末尾，仍可以准确引用开头那一次；若同一窗口内出现两次，则需要更完整的引文来消除歧义。

基础保存、按词召回、证据核验和人工维护不需要模型。通过 serve --models <文件> 启用后台会话沉淀和每日冥想。配置文件含 providers 和可选 remote_tasks，按 micro、dream 和 embedding 配置。示例只访问可信本机模型。

~~~json
{
  "providers": {
    "micro": {"local": {"base_url": "http://127.0.0.1:11434/v1", "model": "your-local-chat-model"}},
    "dream": {"local": {"base_url": "http://127.0.0.1:11434/v1", "model": "your-local-chat-model"}},
    "embedding": {"local": {"base_url": "http://127.0.0.1:11434/v1", "model": "your-local-embedding-model"}}
  },
  "remote_tasks": []
}
~~~

远端 Normal 需要对能力单独授权。在相应任务下配 remote，设置 remote=true、HTTPS base_url、model 及保存 API 密钥的 key_env 名。发送前会过滤已知凭证信号与常见联系方式/地址型标识。其他需保密的内容在采集前明确设为 Private 或 Secret。Private 仅允许可信本机模型和专门配对的本机主体。Secret 用单库公钥封存，只能在可信本机终端以主口令按次查看。模型从未收到 Secret 原件。

当前主线默认在本机时间 21:00 检查新证据并安排每日梦境。可信终端可按账本设置时间，运行中的服务在下一轮检查时读取设置。以下命令分别用于查看设置、改为每天凌晨 02:15、暂停自动梦境和手动执行一轮。将模型文件路径换成该账本使用的配置。

~~~powershell
evernook dream-schedule $memoryRoot
evernook dream-schedule $memoryRoot --at 02:15
evernook dream-schedule $memoryRoot --off
evernook run-dream $memoryRoot --models .\models.json
~~~

改时或重新开启从下一次指定时刻生效。休眠、关机或停服跨过一个或多个时刻，服务恢复后按最近一次错过的本地日期补一轮，有新证据才建任务。关闭期间保留待办，已领取的任务可完成，微沉淀继续运行。手动命令可在关闭期间运行，优先处理最早到期且可领取的梦境，返回日期、分区结果和重试时间。相同日期已完成时不会重复调用模型。旧命令 `run-jobs --daily` 仍从通用队列领取一项。

`evernook status` 和 `watch --jobs` 可查看近期处理结果。升级后，发生草案丢弃的新运行会按原因计数，例如 `unsupported_dream_date` 表示日期缺少引文支持。进入 inbox 的提案计入已保存，是否采纳还要看审查结果。提供方支持时可设置 json_mode=true。DeepSeek 等支持 thinking 参数的提供方可以设置 thinking=false，将输出预算留给 JSON 草案。

当前主线的会话沉淀可分段整理新增长原文。升级后如需重新整理旧版已处理的长消息，运行 `evernook backfill-long <账本目录> <证据ID>`。下一次后台处理会从头分段提取，保留已有记录。

在当前主线可通过 `evernook status <账本目录>` 查看近期梦境的分区结果。例如 Normal 已完成且 Private 等待本地模型时，配置本地 dream 模型后，后续重试只补待处理部分。

安装 .[ann] 并配置 embedding 后，服务后台分批更新可重建索引。ann-rebuild --models 也可手工执行。普通召回保持本地。为 embedding 授权远端后，Normal 的查询还需宿主显式传入 remote_embedding=true 才会脱敏出机。没有模型、依赖或索引时使用 SQLite FTS。安装 .[mcp] 后，evernook mcp 以只读 stdio MCP 提供召回。

## 备份和恢复

在可信终端运行 evernook backup <账本目录> <快照文件>，按提示输入独立快照口令。使用 evernook restore <全新账本目录> <快照文件> 恢复并重新配对宿主。恢复点以备份时刻为准，之后的撤回和删除需要重新核对。保险库仍用原保险库口令打开，ANN 文件可在恢复后重建。单个快照上限为 128 MiB。

## 接入其他宿主

安装 `.[mcp]` 后，用 `evernook connect $memoryRoot codex` 生成独立的只读配置。也可选 `claude`、`opencode`、`dsh` 或 `generic`。工具只生成片段，不会改动宿主设置。需要保存问答时，为选定的试用入口加 `--capture normal` 或 `--capture private`。[配置、诊断与断线续传](docs/hosts.md#多宿主接入)

## dsh 试用入口

追问「集合地点改动以前在哪里」时，宿主可先找到集合地点的事实键，再调用 `read_fact(previous=true)` 查询该版本生效前的有效安排，无需用户给出改动日期。错误陈述经更正后按更正后的时间线查询。

`dsh-turn` 的回答提示优先采用本轮明确变更。例如之前只看开场、本轮改看结尾时，按新要求继续。记忆的到期时间用于筛选条目，只有原话支持的日期才可作为用户期限。

源码主线的专用 dsh 入口默认按问题召回。明确要求追溯旧版时，宿主在完整召回得到唯一事实键后调用 `read_fact`，再把旧版资料交给模型作答。要看整个主题，可输入「浏览记忆：打开沟通偏好，列出当前约定」。授权只在本轮有效。详见[专用入口的读取规则](docs/hosts.md#专用-dsh-入口如何限制本轮读取)。

源码主线支持按条目核对原话。在 dsh Web 里可以说「浏览记忆：看看工作项目里的彩排约定，给我当时的原句」。宿主可先用 `read_topic` 读主题，再用同一主题和条目 ID 取回当前仍可见的引文。只读取记录引用的字符范围，保留说话人和原始发生时间。这项读取不调用生成模型。

原话很长时，也可以直接问「青瓷纸样的登记编号是什么」。词法召回优先返回完整原话；放不进本轮预算时，可返回命中查询词的原文节选，标明来源和起止字符位置。普通查询和按主题深查都支持，隐藏原话后其节选同步退出召回。

手里已有完整编号时，可以直接查 `ZX-613`。普通召回会先找独立的完整编号，再考虑 `ZX-6131` 等近似匹配。旧编号可以帮助定位当前已确认的事实。核对旧版要显式查历史。

安装 dsh 后，可以通过 evernook dsh-turn 使用同一账本完成单轮文本问答。它读取共享记忆、保存原问题和答复，再返回结果。使用专用配对身份，并从标准输入传入可交给云模型的文本。回滚对照可以加 --no-recall。具体命令见宿主接入文档。

dsh 专用试用入口会提示模型按当前会话里提过的事项查证。例如同问“我下车了，该往哪儿走？”，前文约了集合就查集合点，前文提到领单就查领取处。目的地不明时应先澄清；实测仍有模型主动翻查并列举其他安排的情况。[合成对照与复测方法](docs/trial.md#原生-dsh-会话的情景追问)

七种前文的合成对照也测了「查记忆之前，先用一个看不到记忆的模型决定是否需要查」。它在有两个候选事项时能先澄清，却也会让已经说清事项的用户重复提供地点。该策略只用于对照实验。复测可在同一脚本上分别使用 `--controls` 和 `--controls --plan-first`。

- [宿主协议与接线样例](docs/hosts.md)
- [用 Maneki 展示 dsh 的新答复](docs/maneki-display.md)
- [dsh Web 交互会话按需召回](docs/hosts.md#在-dsh-web-对话中按需召回)
- [持续采集指定的 dsh 会话](docs/hosts.md#持续采集一个-dsh-web-会话)
- [当前架构与运行边界](docs/current-architecture.md)
- [个人助理共享记忆研究与取舍（2026-12）](docs/agent-memory-research-2026-12.md)
- [真实 dsh 的隐式偏好与清单扩写对照](docs/trial.md#隐式偏好召回与清单扩写的对照)覆盖自然追问、换说法、转题、当轮改口和明确要求扩展，分别记录查库行为与最终答复。
- [每项一个核对点与结尾邀约](docs/trial.md#每项一个核对点与结尾邀约)记录展签校对、观测站交接和明确要求后续邀约的真实 dsh 对照及复测命令。
- [观测站单点核对与隐式排序交付](docs/trial.md#观测站单点核对与隐式排序交付)记录现场核对点、只返回原始标题和按偏好排序的真实 dsh 验证。
- [验证写入中断恢复与本机读写耗时](scripts/check_capture_recovery.py)：在源码环境运行 `python scripts/check_capture_recovery.py`。脚本使用独立临时账本，在一次写入提交后、RPC 回执发出前终止测试服务，重启核对回执、原话和待处理任务。
- [自然对话成对评测与复现命令](docs/trial.md#自然对话怎样使用记忆2026-12-02-源码实验)：分别核对原话是否进入模型输入、回答是否遵守约定。默认可离线检查，真实 dsh 对照需显式指定入口。
- [验收要求](docs/requirements.md)

## 实时查看记忆

运行 `evernook watch $memoryRoot` 打开本机只读观察台。首页从今日采集、待确认记忆和沉淀运行进入对应明细。可按七日趋势选择采集日期，按类别查看当前记忆，或从近期采纳追到记忆详情、引文和完整原话。详情页可逐级返回原列表与概览。

在首页按 `/` 搜原话或全部记忆。正文按连续字串匹配，点开长文可定位到第一次命中。采集入口按最后接收排序，显示最近六个入口和各自可见的会话、原话数。点击入口名就能核对写入记录。表内计数不代表 Agent 在线。事实详情可查看历次版本及其生效时间，已合并的记忆可展开原条目。

“记忆与原话”可按入口、会话、分支和时间筛选，浏览已生效、历史、待确认、已拒绝的记忆。点开一条记忆能核对完整原话和参与生成的依据，也能从原话反查关联记忆。普通观察台读取 Normal 内容，前台约每三秒刷新。运行 `evernook watch $memoryRoot --jobs` 还可查看全库队列、每日梦境的本机调度设置、最近任务结果、逐次运行及当前可见的输入与产出。逐次记录始于升级后的新运行。普通提案可在桌面主窗确认，可信终端仍可用 `evernook inbox`。

其他本机服务可用独立的只读配对身份，通过同一套查询分页、读详情或从游标续读变更。[授权查询、缓存同步与运行记录](docs/hosts.md#账本浏览与同步)

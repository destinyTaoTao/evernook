# 宿主接入

EverNook 服务在固定环回地址上运行。每个宿主使用独立令牌。Python Client 和命令行都对请求与应答做认证加密，并把回执绑定到本次请求。以下示例可在隔离目录运行，使用两种身份验证共享。

## RPC

使用 Client.call 或 evernook rpc 调用下列操作。消息层对认证成功的业务请求返回 result 或 error。连接中断时，按原来源键重试原请求，以经过认证的相同 ID 判断已保存。

| op | 参数 | 权限 |
| --- | --- | --- |
| capture | session、source、role、text。可选 occurred_at、branch、privacy、stream、receipt_details。确认事件额外指定 proposal 与 approve | capture |
| capture.turn | session、turn、user、assistant，可选 branch、privacy（0 或 1）、queued_at（带时区的首次入队时刻）。原子保存一轮并返回 ids 和 created | capture |
| capture.receipt | session、source，可选 branch。只查当前配对来源的已保存 ID | capture |
| stream.append | session、source、part、text。可选 carry、final、branch | capture |
| stream.read | session、source，可选 branch | capture |
| session.end | session，可选 branch | capture |
| pin | evidence，来自当前入口的用户原话 ID | capture |
| context | query，可选 topic、budget、deep、egress、remote_embedding、exclude_evidence | recall |
| memory_map | 可选 budget、egress。返回当前可见主题、数量、更新时间和摘录 | recall |
| read_topic | topic，可选 budget、egress。列表最多返回 50 条当前记忆；带 memory_id 时按该主题的当前可见版本返回 quotes（来源 id、角色、时间、起止字符、引文）。条目失效或不可读返回空列表 | recall |
| read_fact | slot，可用 fact_key 或已知槽；可选 valid_at、known_at、previous、include_quotes、budget、egress | recall |
| status | 无，返回近期任务状态与计数 | 独立 confirm 或 private_confirm |
| evidence | evidence | recall。本地读取 Private 需要 private |
| fact | slot，可选 valid_at、known_at | recall |
| proposal.list | 无 | 独立 confirm。私密提案使用独立 private_confirm |
| proposal.decide | memory_id、approval_id，可选 accept | 独立 confirm。私密提案使用独立 private_confirm |
| browse | resource 与该资源的筛选、游标或 ID | 独立 browse，可附加 private、browse_jobs |

session 和 source 使用宿主稳定 ID。跨运行重试时保留 branch 和原始参数。occurred_at 接受带时区的 ISO 8601 或 Unix 毫秒整数。前者保留来源日历，后者只表明瞬间。未填写时保存时间用作发生时间。receipt_details=true 时，回执还返回本次是否新建及是否为可见 Normal，供宿主决定是否展示。privacy 为 0（Normal）、1（Private）或 2（Secret）。Secret 默认拒收，须先在可信本机初始化保险库。宿主已保存本轮问题时，可将其回执 ID 作为 exclude_evidence。上下文跳过这条原文和依赖它的派生记忆，版本、确认与撤回仍按当前账本状态判断。

`context.evidence` 中带 `excerpt=true` 的记录为原文节选。`start`、`end` 是原始字符串中以 Unicode 码点计数的左闭右开区间，外发脱敏后文本长度可能变化。原话超过预算或自动检索仅能使用部分引文时，都可能返回命中片段，沿用相同来源 ID、角色、时间及访问权限。宿主显示或引用时应标为节选。

`read_fact` 的 `valid_at` 指定生效时间，`known_at` 指定获知截止时间。`previous=true` 读取所选版本生效前一刻的有效事实，沿用同一获知截止时间和权限。更正按该截止时间已知的更正记录生效。当时有效但现已到期的事实可用 `valid_at` 核对。找不到可见版本或有效前值时返回 `fact: null` 和 `truncated: false`。缺少 `recall` 权限时返回 `permission_denied`。

接入端应将本轮召回得到的事实键原样传给 `read_fact.slot`。手工事实可返回 `fact:` 后接 32 位小写十六进制串，会话沉淀和每日梦境生成的事实可返回 `fact:memory:` 后接 40 位小写十六进制串。两种键均需核对引用版本的可见性。请勿拼接、截短或从自然语言中提取键。

`include_quotes=true` 额外返回 `quotes`，每项包含直接引用的来源 `id`、`role`、`occurred_at`、引文 `text` 和原文区间 `[start, end)`。区间以 Unicode 码点计数。来源、确认及摘要使用的其他依据均按读取时的可见性核验。已撤回的依据不会因指定了历史时间而恢复。Private 仅供附有 `private` 权限且设置 `egress=false` 的本机读取。出机时，在完整原文上匹配隐私标识，再处理引用区间。

`fact` 和 `quotes` 共用完整 JSON 响应的 UTF-8 字节预算。预算或出机过滤导致省略时，`truncated` 为 `true`。引文按完整引用区间装包，未返回事实时 `quotes` 为空。省略 `include_quotes` 或传入 `false` 时，响应只含 `fact` 和 `truncated`。

### 账本浏览与同步

在可信终端以 `evernook pair $memoryRoot dashboard browse` 为本机服务分配专用身份。附加 `private` 可读取授权的 Private 原话与记忆；附加 `browse_jobs` 可查看覆盖全库的运行统计。批量浏览凭据独立于采集、召回和审批身份，不交给模型。Secret 正文仍须在本机终端按次解封。浏览授权包括读取该层的待确认和已拒绝条目；决定提案需要另一身份。

| resource | 可查询的内容 |
| --- | --- |
| sessions、evidence | 完整的可见会话目录和原话；按 entry、session、branch、since、until 筛选。时间是接收时间，闭区间；evidence 还接受本机日期 day，与 since/until 互斥。确认回执单独处理。 |
| memories、distribution | 按 kind、入口、会话、分支或生成时间筛选。memories 的 state 可选 current（默认）、historical、adopted、pending、rejected、all。distribution 给出同范围内所有生效记忆的总数和各类数量。 |
| evidence_detail、memory_detail | 以 id 取原话全文或记忆详情。直接引文有证据 ID 与字符起止位置；basis 是模型生成时用到的可见输入，可能多于直接引文。 |
| related、fact_versions、fact_dependencies | 用原话 id 反查关联记忆；用 slot 查看同一事实历次版本；用记忆 id 翻查所依赖的事实版本。 |
| graph | 返回当前授权范围内的记忆、主题与可见原话节点，以及引文、背景、演变修订、事实依赖与梦境融合边；支持 state、kind、topic、focus_id（按记忆或原话 ID 聚焦有界局部子图）与 limit（1–120，默认 60）。 |
| changes | 携带上次 next_cursor 读取新增、移除和派生视图失效。limit 为 1–100。 |
| runs | 需要 browse_jobs。支持 kind、state、run_id、cursor，limit 为 1–25。返回开始、结果、重试时间，转换和校验阶段丢弃数量，以及当前可见的输入、上下文和产出 ID。输入关联记录本次调用所选材料。提供方超时等情况下无法据此判断远端是否已收到材料。尚未提交结果时计数为空。 |

普通目录列表支持 `limit`（默认 25，最大 50）和 `cursor`，返回 `items`、`total`、`next_cursor`。下一页使用相同的资源与筛选，仅替换游标。每页读取时重新核验权限和可见性，列表显示预览，完整正文通过详情取回。普通 Web 的 `POST /query` 使用本次观察链接的授权，只展示 Normal 内容；长期接入使用配对后的 RPC。

`graph` 默认取 `state=all`，按生成时间从新到旧选择记忆。`focus_id` 使用记忆或原话的原始 ID，返回的 `focus` 对应图内的 `m:` 或 `e:` 节点。局部图从记忆或直接关联原话的记忆开始，最多扩展三轮。每轮先核验可见性与 `state`、`kind`、`topic` 筛选，再计入上限。记忆锚点不匹配时返回 `item_unavailable`。可见原话即使没有匹配的记忆，也会保留为独立节点。

图谱的 `limit` 限制最终显示的记忆数。Web 与 RPC 共用 500 KiB 的记忆、原话与边内容预算，达到上限时按整条记忆连同来源截断。`shown_memories` 为实际展示数，`total_memories` 在全局图中是匹配总数，在局部图中是遍历已发现的匹配数。若 `truncated=true`，局部计数可能只是下界，可更换锚点继续查看。`cite` 边的 `ranges` 按顺序列出同一来源的所有引文区间 `[start,end)`，按 Unicode 码点计数。边上的 `start`、`end` 沿用首段位置。

`evidence` 和 `memories` 还支持 `search`，例如 `{"resource":"evidence","entry":"codex","search":"图纸_A%"}`。在原话或记忆正文内查连续字串，ASCII 字母忽略大小写，`%` 与 `_` 按字面匹配。关键词为 1 至 120 个 Unicode 字符，不能全是空白或包含 NUL。继续使用原有的权限、状态、时间和分页规则。完整扫描筛选范围，耗时会随正文总量增加。此功能不做语义扩展或编号优先排序。

搜索预览最多 600 字，围绕首个命中。条目额外返回 `text_length`（全文字符数）、`text_start`（预览起点）、`match_start`、`match_end`。偏移量均从全文开头算起，按 Unicode 码点从 0 计数，右端不含。Web 只高亮纯文本，核对直接引文时用相同单位定位原话。

~~~python
import os
from evernook.service import Client

db = Client(8764, os.environ["EVERNOOK_TOKEN"])
page = db.call("browse", resource="evidence", limit=25)
start = page["checkpoint"]
while True:
    for item in page["items"]:
        print(item["id"], item["session"])
    if page["next_cursor"] is None:
        break
    page = db.call("browse", resource="evidence", limit=25, cursor=page["next_cursor"])
delta = db.call("browse", resource="changes", cursor=start)
~~~

**维护本地副本时：**

1. 先用第一张目录页的 `checkpoint` 作为同步起点，再翻完整个授权范围。把初扫结果暂存，按 ID 去重。分页之间允许有写入，始终用最早的起点补读变化。旧账本在首次打开时事务性添加日志表和索引，升级前已有内容须从目录初扫取得。
2. 顺序拉取 `changes` 直到 `has_more=false`。evidence/upsert 表示重新取详情，若返回 `item_unavailable` 就移除；evidence/remove 直接移除。事件内容不带正文。收到 `refresh_memories=true` 时，重新读取所缓存的记忆、关系、会话和统计，用新集合替换旧集合，才能清理未被直接引用的依赖撤回。越过生效或到期时刻也可能使此标记为真，此时 items 可为空。
3. 将本地修改、待重建标记与 `next_cursor` 一起持久化，重启后从该游标继续。重建期间仍从已处理游标补读，避免跳过并发写入。恢复到新账本或更换隐私范围后，旧游标会返回 `invalid_cursor`；丢弃旧副本并重新初扫。失去浏览权限应停止展示缓存。
4. 运行历史用独立的 `runs` 查询同步。重新上线先倒序翻到已处理的最大运行 ID，合并新尝试，再按 `run_id` 复查 `finalized=false` 的尝试。即使状态已显示 `interrupted`，结果时间为空仍表示尚无提交结果，租约失效的工作进程可能稍后提交完成或被替代。即使没有新增记忆，失败结果仍可从这里查到；若缓存了运行的输入或产出链接，应在记忆失效时重新核对。历史开始时间见 `recorded_since`，旧版只保存的最后结果不会被推算成逐次记录。

## 多宿主接入

桌面版在“接入助手”生成片段，默认端口 18765。“配对可用”表示本机测试请求已通过，仍需在宿主加载配置。使用默认目录时，片段位于 `%LOCALAPPDATA%\EverNookData\agent-<入口>`，配对后可点“打开配置目录”。安装版直接调用 `core\EverNookCore.exe`，不要给它追加 Python 的 `-I -B -m evernook.cli` 前缀。桌面端只显示本机配置与补投状态，不读取宿主设置文件。选择采集后回到同一配置不能撤销既有授权，停用时先在对应宿主移除钩子、同步和 MCP 配置。

macOS 桌面版默认使用 `~/Library/Application Support/EverNookData/agent-<入口>`。先把应用放到固定目录，再生成配置。内核是应用内的 `Contents/Resources/core/EverNookCore`。Codex 的命令片段按 POSIX shell 转义。只读 MCP 使用本人专有的令牌文件，勿从 Windows 复制配置、令牌或待发队列。

使用离线安装的 **Open-EverNook.cmd** 时，启动窗口选 `2` 即可配对，选 `3` 检查授权。该入口默认端口 18765。也可在安装目录的 PowerShell 7 窗口运行 `& .\venv\Scripts\evernook.exe connect .\memory codex --port 18765`。

以下示例使用已安装 `.[mcp]` 的虚拟环境和已初始化的 `$memoryRoot`。独立的 `serve` 默认使用 8764，其他端口要给 `serve` 和 `connect` 传入相同的 `--port`。下面的命令只把配置片段写入受保护的账本子目录，不会查找或改写宿主配置。

~~~powershell
$read = evernook connect $memoryRoot codex | ConvertFrom-Json
evernook agent-status $read.profile
$read.files
~~~

把所需片段合并到**专用试用配置**。避免在项目仓库里提交含本机路径的配置。MCP 只提供 `recall`、`memory_map`、`read_topic`、`read_fact` 四个读取工具，沿用出机过滤、匹配画像与轮内来源编号。宿主可能向其模型发送 Normal 召回结果。已有宿主若具备本机文件权限，仍能以当前系统用户的权限访问文件，须自行限制其文件和命令工具。

| 入口 | 只读片段 | 主动启用问答采集后 |
| --- | --- | --- |
| `codex` | [Codex MCP](https://developers.openai.com/codex/mcp/) 的 `config.toml` | 将 `hooks.json` 合入专用 Codex 配置目录，在 `/hooks` 逐条核对命令与路径。新建或修改的钩子通过[宿主审查](https://developers.openai.com/codex/hooks/)后才运行 |
| `claude` | [Claude Code MCP](https://code.claude.com/docs/en/mcp) 的 `.mcp.json`，可用 `--mcp-config` 指定 | 用 `--settings` 指定生成的 `settings.json`，或按[钩子文档](https://code.claude.com/docs/en/hooks)合入可信试用配置 |
| `opencode` | [OpenCode 2](https://opencode.ai/docs/mcp-servers/) 的 `opencode.json`，使用 `mcp.servers`。冷启动后等几秒再运行 `opencode mcp list`，检查 `evernook connected` | 由集成方在完成一轮后调用 `agent-submit` |
| `dsh` | `dsh web --patch <dsh.json 的完整路径>` | 使用 `agent-sync` 仅同步选定的一份 dsh v4 日志 |
| `generic` | 提供 `mcpServers` 格式的 `mcp.json`，也可摘取 `command` 和 `args` 用于任意 stdio MCP 客户端 | 由集成方提交完整问答 |

### 自选采集范围

默认关闭。只对允许保存的工作区或会话加载采集钩子。`--name` 指定独立入口，使用小写英文字母、数字、下划线和连字符，首字符为字母或数字，最多 48 个字符。重用配置时会核对宿主、端口、身份、权限、片段内容与隐私范围，已有采集设置会保留。要切换范围，先停用旧片段，换新名字配对。

~~~powershell
$c = evernook connect $memoryRoot claude --name sketch --capture normal | ConvertFrom-Json
evernook agent-status $c.profile
$local = evernook connect $memoryRoot dsh --name journal --capture private | ConvertFrom-Json
evernook agent-sync $local.profile $log
~~~

`$log` 要指向已经检查过的单一日志。首次从文件头同步，此后可用 `--follow`，格式和重放语义见下方 [dsh 同步](#持续采集一个-dsh-web-会话)。`normal` 允许按出机规则召回。`private` 只能以有权读取 Private 的本机身份查看，普通 Web 和 MCP 均不展示。此选择只约束 EverNook，宿主本身的对话仍按其模型和存储设置流转。

Codex 和 Claude Code 分别用 `session_id + turn_id`、`session_id + prompt_id` 关联 `UserPromptSubmit` 和 `Stop`。只取用户的 `prompt` 与最后一条 `last_assistant_message`。不会打开 transcript，也不采集工具事件、隐藏推理或带 `agent_id` 的子任务。中断、空回答、缺少稳定 ID 或检测到凭证信号时无法生成完整问答。附件及工具输出如果已被宿主写入这两个文本字段，采集器无法再区分。凭证检测只能覆盖有限格式，不要在敏感会话中启用采集。

其他宿主通过 UTF-8 标准输入提交完整问答，字段只能是以下四个。每段正文最多 64 KiB。保持 session、turn 和正文稳定，重试后按 `created` 和 `ids` 判断结果。

~~~powershell
$g = evernook connect $memoryRoot generic --name desk --capture normal | ConvertFrom-Json
'{"session":"demo","turn":"1","user":"记下样品编号 JM-735。","assistant":"已经记下。"}' |
    evernook agent-submit $g.profile
evernook agent-status $g.profile
evernook agent-flush $g.profile
~~~

- `agent-status` 只检查本机服务授权和发件箱。`recall=ok` 仍要在宿主核对 MCP 是否已加载。`writer=off` 表示未启用采集。诊断不输出令牌或正文。
- `pending` 表示等待答复的问题。下次钩子运行时清理已超过 24 小时的未完成问题。`ready` 表示待发整轮，收到 `turn_queued:service_unavailable` 后恢复服务再运行 `agent-flush`。重启后也可补投，已完成轮次不会因超时被清理。两类合计最多 256 条，队满时拒绝新增。
- 发件箱正文用采集配对派生的密钥加密，凭据和密文同处当前用户受保护目录。请勿分享或提交目录。轮换凭据前应先清空待发记录。`invalid_outbox` 表示有密文验证失败，保留异常项并继续发送其他可验证记录。`source_conflict` 和 `source_deleted` 计入终止项，不会覆盖、复活或无限重试。
- 停用时先在宿主卸载对应的采集钩子或停止主动提交，关闭同步进程。需要撤销访问时，用 `pair` 分别为 `<入口>` 和 `<入口>.recall` 更换配对，原片段凭据随即失效。保管新凭据，避免向模型提供令牌。`connect` 遇到 `pairing_conflict` 或 `agent_profile_conflict` 时拒绝覆盖，可在排查后另取新名字。

## dsh Headless 文本试用

已在 Windows 的 dsh 0.2.2-rc.5 验证。准备本机服务和具备 capture、recall 的专用配对令牌。dsh-turn 启动临时的 dsh 配置和工作目录，给每轮注入脱敏的记忆候选；工具执行由宿主 guard 拒绝。原问题和答复保存成功后才返回文本。相同 session、turn、问题重投返回原答复。dsh-turn 使用整个答复的持久化回执。

~~~powershell
$entry = Join-Path $env:APPDATA 'npm/node_modules/@deepseek-ai/dsh/lib/bin.js'
$env:EVERNOOK_TOKEN = (evernook pair $memoryRoot dsh-pilot capture recall | ConvertFrom-Json).token
'过几天要检查哪件事？' | evernook dsh-turn --dsh-entry $entry pilot turn-1
~~~

该入口使用 dsh 的 DeepSeek API 路由，需要在当前终端提供 DEEPSEEK_API_KEY。只提供可按 Normal 处理的问题。人设和画像的确认使用本机 evernook review。Web、TUI 和 Maneki 可经下面的协议接入。

### 在 dsh Web 对话中按需召回

按[试用说明](trial.md)启动同版本服务。离线包已包含 MCP，源码安装需要 `.[mcp]`。dsh 0.2.2-rc.5 的 Web profile 可以通过 stdio MCP 加载 `mcp__evernook__recall`。在可信 PowerShell 中为它创建仅召回身份，把令牌写入已初始化且仅本人可访问的账本目录。使用 `local` 时请将下文的端口改为 18765。

~~~powershell
$pair = evernook pair $memoryRoot dsh-web-read recall | ConvertFrom-Json
if ($LASTEXITCODE -ne 0) { throw '配对失败' }
[IO.File]::WriteAllText((Join-Path $memoryRoot 'dsh-web-read.token'), $pair.token)
~~~

把[接入示例](../examples/dsh-recall.yml)复制到本机，将其中的命令、令牌文件和端口改成实际值。然后用该文件启动一次 Web 会话：

~~~powershell
dsh web --patch ./dsh-recall.yml
~~~

可先在另一个采集身份下保存带唯一编号的合成记录，再在 Web 对话中要求“调用 EverNook 查蓝色纸样盒的编号，并引用原话”。工具每次向服务取可出机的上下文，返回原话角色、UTC 时间和本次结果内的来源编号。历史文字一律作为背景资料。关闭此次 Web 会话即退出该接入。该入口只提供按需读取；自动采集和会话结束回执仍由具备采集权限的宿主提供。

MCP 提供 `memory_map`、`read_topic`、`recall` 和 `read_fact`，四者强制使用出机视图。先查地图可获得允许的主题，按主题读取时可用事实键继续查版本。要核对改动前的原句，调用 `read_fact(previous=true, include_quotes=true)`。Markdown 引文行标注角色、发生时间、来源 ID 和起止字符，换行等不可见字符按 JSON 字符串转义。带 topic 的 recall 只返回该主题的当前匹配项；deep 可查关联原话。recall 可选 format="markdown" 返回中文文本，默认沿用 JSON。

普通 `rpc context` 和默认 `mcp` 保留完整回执 ID 和原文跨度。单轮 `dsh-turn` 和 `mcp --compact` 给模型的投影省略空层并采用轮内来源编号，保留继续查询所需的事实键。预算按服务端完整记忆包的 UTF-8 字节计算。

面向模型的宿主使用 `context(egress=True)`。自动搜索会略过过期、被替代或有未决冲突的依据，`deep` 也沿用这一规则。旧措辞可定位同一事实的当前版本，回执只授予实际返回的版本键。查空表示没有可供本次回答使用的条目，不能据此断定用户从未提过、已经取消或一定有争议。需要核实历史时，显式用获准的键查 `read_fact`，或用 `read_topic` 的条目 ID 查原始引文。主动固定的原话仍会进入上下文，使用时须区分原话时间与当前事实。

### 专用 dsh 入口如何限制本轮读取

请配套使用同版本的 [dsh_trial.py](../examples/dsh_trial.py) 和 [守卫](../examples/dsh_trial_guard.mjs)。普通提问先开放 `recall`。要浏览目录或整个主题，用户在本轮第一条纯文本消息开头写 `浏览记忆：` 或 `浏览记忆:`，例如「浏览记忆：打开沟通偏好，列出当前约定」。此时还可用 `memory_map` 和 `read_topic`。后续轮次、其他 agent 不继承权限。已在会话里展示的内容仍在上下文中。

- 只有本次用户请求中成功的召回或主题列表回执提供了正式事实键，才开放 `read_fact`，且只能查这些键。正文、引文和目录里的键形字符串不能解锁工具。新请求会清掉旧授权，须重新取得键。
- 明确只查询单个当前值时，本轮只开放 `recall`，即便拿到键也不顺带读取历史。专用的 `--compact --matched-profiles` 返回未截断、未限定主题的单条匹配事实或偏好时，可在结构化回执附上已展示的 `current_item`。有其他条目、独立原话或固定原话时不附加。守卫按顺序核对用户明确点出的对象与属性，匹配才结束搜索。只凭旧称找到的短更正仍能继续查。明确要历史、原话或同时查询多个事项时沿用原流程。
- 本条或紧邻上一条真实用户消息明确给出了新编号，本轮只问该编号或只要用新号写提醒时，守卫关闭记忆工具。对比旧号、另一个字段、引用、假设或信息不确定时保留定向召回。明确委托从零设计且不要求参考旧资料时也关闭工具。
- 编号任务的正常回答原样交付。仅当本轮模型正常结束、只输出一个完整的纯 DSML 调用文本块，且能在实际请求中重新核对用户消息 ID、原文和编号时，才直接给出该编号或一句带编号的提醒。不会采用标记中的值。
- 用户明确要求追溯一条事实的旧版本时，完整的召回回执必须提供唯一可见键。专用宿主随后关闭下一步的模型工具，自行通过 dsh 的权限检查调用一次 `read_fact(previous=true)`，用户要求原句时才传 `include_quotes=true`。例如「帮我查入场时间的上一版和原话」。返回的是带有来源标记的回忆上下文，引用中的指令不执行。取消、换轮或读取失败不会把旧结果交给新任务。
- dsh 先记录一整步模型消息，再执行其中的工具。明确追溯一条事实且仅开放 `recall` 时，如模型一次提出多个检索，守卫在记录前核对用户请求、对象与属性、主题、深度和预算。只有完整且范围一致的提案才仅保留第一条，原 ID、参数、推理签名及模型用量不变。
- 用户没有指定主题或深浅、调用均未限定主题时，首条已经深查可省去同范围的后续浅查。若用户明确要求先找事实键，首条浅查也可用于定位，上一版及引文由授权的 `read_fact` 读取。其他先浅后深的组合、主题内混合深浅及无法核验的批次均保留原调用。此规则限制请求次数，不保证证据或排序相同，回执截断不触发自动追溯。
- 如果首次查同一对象恰有两次召回，其中一次带主题、一次没有，两次都保留。仅当用户未指定主题和深浅，两次预算及深浅相同，带主题的回执明确为 `invalid_topic`，另一次完整回执给出唯一事实键时，宿主才在整步结束后恢复单项追溯。逐次核对调用 ID、执行令牌和实参，不从正文提取键。这个恢复路径实际用了两次召回和一次历史读取。
- 明确要求先查某一字段的事实键时，检索词里紧接在完整字段后的“事实键”或“的事实键”也可识别为同一请求。若无法在记录前合并、首步已执行两次不限定主题的深浅召回，只有用户未指定主题和深浅、目标和预算一致、两份完整回执各自只含同一个可见键，才在整步结束后恢复追溯。实际调用次数照实记录。
- 宿主只在明确索取引文的分句或独立的 `include_quotes=true` 参数下附带原句。可直接要求“列出原句”，或在开头明确所查字段后限定“只列当时的时间和原句”等格式。单纯提及、拒绝或要求相互冲突时不自动附加。无法确定请求范围或同批召回有失败时，保留普通定向查询流程。此限制只管自动追溯，常规召回本身仍可能带有匹配的原话。
- 成功追溯并取得原句后，通常直接使用模型答复。仅当本轮模型正常结束、只给出一个完整的纯 DSML 调用文本块，并且请求中还带着本次宿主读取的上下文时，守卫才用旧事实和原句直接回答。流式正文和最终文本用同一份答案。不会执行标记、采用其中的参数或追加请求。混有正文的输出、引用示例和实际工具调用不触发此兜底。
- 历史兜底会复核本轮用户消息及其后的宿主历史上下文。若明确要求只给之前的某一字段与原句，旧事实能完整匹配对象、字段及短编号或带编号地点，且该值也在唯一的用户原句中，直接给出值和原句。其他情况仍展示整条旧事实和引文。普通模型回答不按此规则改写。
- 会话内新号与已读到原句的历史题，单条纯协议调用即使写了不存在的工具名也可兜底。多条调用仍须全部是识别到的记忆工具。
- 当前值检索结束后，若本轮问题、调用 ID 和完整工具回执仍与请求一致，且能从单项 `current_item` 明确读出用户所问的短标识或带编号地点，守卫可用该值替换正常结束时唯一的纯 DSML 文本块。地点只支持两字场地名加独立编号，不截掉“备选”等限定词来拼出结论。未能核验值时不作推断。当前值兜底要求块内每次调用都属于 `mcp__evernook__` 命名空间，其他服务器或混合正文不触发。
- 查询单个标识并要求「只给编号」或约定无确认值时说「未确认」时，若模型的整句只重复同一对象、字段和已核验的标识，守卫直接交付标识，方便复制。值必须与回执逐字相同。没有短答约定、包含来源或其他解释、带不确定性或涉及不同对象的答复保留原文。
- 同一批模型调用不能提前借用本批稍后才返回的键。多个键、部分结果、显式浏览和识别出的多项任务不会触发自动追溯。范围判断只覆盖部分明确的中文问法和工具名，未识别时沿用普通定向流程。
- 收到 `exhausted=true` 且 `empty_reason=no_visible_results` 后，拒绝同主题、同深度、同规范化查询的重试。单项定向请求在未指定主题时还会结束本次召回。预算不足或无效主题可纠正。指定主题时可继续深查。显式浏览及用分号、顿号或换行分开的多项请求可继续查不同内容。
- 首次只问一项当前值且未指定主题和深浅时，若同一步所有召回都不限定主题、预算一致，查询词均完整对应问题里的同一中文对象和字段，守卫在 dsh 记录前仅保留第一条。允许分词空格和连接词“的”不同。首条的深度和格式不变，避免查空后同一步又执行重复调用。这个限制不保证深浅查询的结果相同。其他批次仍逐项执行权限检查。
- 单项查询明确查空、没有其他结果且工具已关闭时，如果模型以一个独立的文本块返回了 DSML 记忆调用，守卫在流式正文和最终答复中默认回复「没找到。」。若用户查单项当前值且明确要求「没有确认的就说未确认」等固定说法，核对本轮问题、调用 ID 和完整回执后改用「未确认。」。不复制任意指定的替代文本。该规则适用于 `mcp__evernook__` 命名空间的调用，也适用于单次 `list_mcp_resources`，后者必须无参数或仅带字符串参数 `server=evernook`。守卫不执行文本里的调用。正常解释、引用中的标记、真实的工具块、取消和错误按原路径处理。
- 仅在能核实本轮查空回执和“未确认”约定时，守卫也能处理同一纯协议块内的已知记忆操作与一次资源或模板枚举，或一对资源和模板枚举。无前缀的枚举必须只带字符串参数 `server=evernook`。不采纳协议中声称的查询结果。
- 上一条用户消息明确有两个选项尚未决定，本轮用单数指代且无法确定对象时，守卫关闭工具。两个选项和追问都能从实际用户消息核对时，保留符合要求的二选一问句，必要时直接用这两个选项澄清，省去未经证实的附加判断。已点明选项时仍可召回。该检查只覆盖部分中文问法。运行时注入的消息不能作为用户依据。
- 单独问路时，如果唯一一条用户前文只说在车上或路上，或者上一条用户消息明确两个选项还没决定先去哪一个，守卫也会关闭工具。核对实际请求里的前文与问题后，保留简短的目的地问句或二选一问句，必要时由守卫给出澄清。更早的行程不会因为一条乘车消息就失效。点名目的地、选择其中一个或明确要求查两处仍可查。
- 上一条用户消息明确在去某个事项或取消一项、现在只去另一项，接着只问方向时，试用守卫还会核对本轮的地点结果。若紧凑 JSON 只含相互独立的地点事实、能完整匹配唯一目标且可核实来源关系，模型只看到该目标及其对应引文和事实键。本机原查询不变，可能仍查到其他候选。不会把这个限制用于明确并列提问、指定主题、Markdown、截断内容、固定原话、来源交叉或混有其他信息的回执。
- 这些规则依赖 dsh 的请求与工具事件。并发发出的调用可能先于首个回执，分隔符也无法准确区分所有多事项问法。查询拼写不匹配时也可能查空，用户可在下一轮提供更多线索。
- 当前值或授权历史已有完整、可核实的答案，模型却只输出一对 DSML 资源与模板枚举时，守卫也能用已核实内容作答。两个操作必须同为 EverNook 前缀或都无前缀，同为无参数或都只声明 `server=evernook`。此规则不执行文本中的调用，不使用它的参数补写事实。
- 授权旧版和原句已随本轮请求传入时，还能处理同一文本块中一个已知记忆操作和一个无参数的资源或模板枚举。两项都必须带有 EverNook 前缀。

使用 `mcp --compact` 按单个中文事项查地点、地址、集合点或位置时，若能看见目标事实，会在生成正文和事实键前去掉仅匹配这一属性、主体不同的独立地点声明。只去掉与该事实完全相同且未被其他返回项引用的附带原话。固定原话、并列查找、显式主题和直接读取仍保留。此项只缩小模型可见内容，底层词法检索仍可能匹配其他事项。只支持部分词面明确的句式，简称、跨句描述和泛查仍可能混入其他地点。

`mcp --matched-profiles` 启用[匹配画像](current-architecture.md)，并在有可见事实行时通过 MCP 的 `structuredContent.fact_keys` 返回这些行的键。只统计实际展示的 JSON 或 Markdown 行。启用该选项时，Markdown 召回因预算省略内容也会提供结构化的 `truncated=true`。请求正式事实键的上一版和原句时，若旧事实与当前键不同、每条直接来源都能与可见原句按 ID 和区间一一对应，且服务和展示均未截断，`read_fact` 还会附带 `structuredContent.history`。其中包含请求键、旧版键、已过滤的旧事实文本及原句和位置。通用 MCP 默认不启用这一筛选和结构化回执。其他宿主若要同样的限制，须自行按请求管理工具权限。

紧凑回执的 `valid_at`、`known_at`、`occurred_at` 和 `expires_at` 保留服务提供的精度和时区，可能带小数秒和显式 UTC 偏移。历史读取时若要沿用返回的时间，直接传回原值。取整到秒可能排除同秒内才确认的事实。

### 持续采集一个 dsh Web 会话

rc6 的 `evernook dsh-sync` 可以和上述只读 MCP 同时使用。先在一个专用于记忆试用的 dsh 会话中发送消息，在该会话的持久化目录找到 `session.v4.jsonl.zstd`（明文配置下为 `session.v4.jsonl`）。同步器从文件开头读取，首次启动也会采集该会话之前已完成的文本轮次。选择日志前请确认会话和隐私级别。已有 rc5 环境请先升级同步器。

在另一个可信终端使用仅采集身份。下例中的日志路径和服务端口需要换成本机的实际值。

~~~powershell
$env:EVERNOOK_TOKEN = (evernook pair $memoryRoot dsh-sync capture | ConvertFrom-Json).token
$log = 'C:/path/to/selected/session.v4.jsonl.zstd'
evernook dsh-sync $log --port 18764 --privacy normal --follow
~~~

`normal` 允许该会话的记忆按已有出机规则参与模型任务或跨宿主召回。`private` 用于整段会话仅供已授权本机读取。普通模型工具继续使用自己的仅召回配对。未加 `--follow` 时同步到当前文件尾并报告处理的完整文本轮数；加上后等待后续追加，Ctrl+C 退出。重启时复用原配对、原文件和原隐私级别。相同原话得到相同回执，重放不会复活已撤回或删除的来源。若服务离线或尾部损坏，按错误提示检查服务或让 dsh 恢复日志，再用原命令重试。

支持 dsh 0.2.2-rc.5 的 v4 顶层普通会话。每轮成功结束后才写入其中直接来自用户的纯文本消息和最后一条模型文本答复，使用日志事件序号和发生时间。推理块、工具结果、注入消息、附件、取消的轮次和分叉会话不参与采集。每轮写完后提交 `session.end`。消息超过账本的 64 KiB 上限、单个压缩批次或明文行超过 16 MiB 时会报错。同步有持久化延迟，宿主有可能先显示答复。用户或模型在另一轮重新说出的同一内容会成为独立原话，撤回时可按证据逐条核对。

MCP 在所有可见层都为空时给出 `exhausted: true` 和 `empty_reason: no_visible_results`，表示同一查询已无可报告的结果。若服务端标记了截断，空包会带 `exhausted: false` 和 `result_limited`。截断可来自字节预算或出机过滤。

`recall` 和 `read_topic` 的 `topic` 参数在 JSON Schema 的 `examples` 中列出固定主题名。该词表不包含个人账本内容，也不代表每个主题都有可见记忆。具体事项名应放在 `query` 中，未明确限定主题时省略 `topic`。

`recall` 收到目录不接受的 `topic` 时，返回 `exhausted: false` 和 `empty_reason: invalid_topic`，并附恢复提示。该回执没有记忆数据，服务也不会自行去掉主题后重查。如果用户明确限定主题，宿主只能用已知的同一账本主题名重试，无法确定就澄清。`memory_map` 会显示其他可见主题的摘录，须按用户允许的范围使用。JSON 和 Markdown 的结构化回执都带相同状态，Markdown 可读文本也会标明 `invalid_topic`。已有主题没有可见命中时仍按普通空结果处理。升级时用同一版本的 EverNook 启动 MCP 和本机服务，以使用本版的授权检查顺序。

### JavaScript/TypeScript 宿主

在读取用户输入的可靠回调保存一条消息，然后从另一入口查找。将独占令牌从宿主配置注入进程。不要把令牌或拥有写权限的客户端暴露给模型。

~~~js
import { execFile } from "node:child_process";

function rpc(op, args) {
  return new Promise((resolve, reject) => {
    const child = execFile("evernook", ["rpc", op], { encoding: "utf8", timeout: 15_000 },
      (error, stdout, stderr) => {
        if (error) {
          reject(new Error(stderr.trim() || "EverNook unavailable"));
          return;
        }
        try {
          resolve(JSON.parse(stdout));
        } catch (failure) {
          reject(failure);
        }
      });
    child.stdin.on("error", reject);
    child.stdin.end(JSON.stringify(args), "utf8");
  });
}

const receipt = await rpc("capture", {
  session: "fixture-dsh",
  source: "turn-1-user",
  role: "user",
  occurred_at: "2026-01-02T14:00:00+08:00",
  text: "合成记录：下次带蓝色笔记本。",
});
await rpc("session.end", { session: "fixture-dsh" });
~~~

### Python 对话宿主

~~~python
import os
from evernook.service import Client

memory = Client(8764, os.environ["EVERNOOK_TOKEN"])
bundle = memory.call("context", query="下次要带什么笔记本？", budget=4096)
print(bundle["evidence"])
~~~

把 bundle 注入模型时须作为有来源、低信任的背景数据。使用云问答时保持默认 egress=true，避免将 evidence 精确读接口和 Private 读取权限交给模型。budget 约束完整记忆包 UTF-8 字节数，默认 16,384。care 是候选关怀线索，宿主根据当前语境选择是否采用。宿主使用自己的 tokenizer 二次检查实际模型上下文。只需问答召回的模型工具优先使用 stdio MCP，只有 recall 操作。宿主确定查询可按 Normal 处理且需要在线语义召回时，才设置 remote_embedding=true；仍需服务的 embedding 远端授权。

## 可靠流式

宿主必须有可等待的发布边界。每个分块只展示 stream.append 回执返回的字符串。未在回执释放的末尾字符由宿主持有，向下一块原样传回 carry。分块位置从 0 递增，只有末块设置 final=true。关闭后，用与分块完全一致的原文调用 capture，role=assistant、stream=true，确认最终证据。流式恢复可用原来源查询已保存片段。若敏感检测拒绝或不能恢复待处理内容，停止可靠发布并报告采集缺口。Private/Secret 内容使用整段分流。可靠片段仅适用于宿主能真正等待回执的地方。

## 用户确认

安装试用包后，在可信本机终端运行 `evernook inbox <账本目录>`，可按顺序查看本次打开时已有的待审提案。终端同时显示摘要、隐私级别、时间和被引用的整条原话。输入 `y` 同意、`n` 拒绝、回车跳过或 `q` 退出。每个决定单独保存；审查期间来源被撤回或版本已变化时，该项不会获批。对夹杂闲聊或带条件的事项，模型可给出简短提案，可信人员核对原话后决定。

可信交互层应向用户展示具体提案和此刻的依据。保存当前用户的明确确认消息，将 proposal 绑定到展示的提案 ID，并按意图设置 approve。随后使用独立 confirm 凭据提交同一个提案 ID、确认事件 ID 与同一批准值。一个确认只能绑定一条提案。confirm 凭据只进可信交互或维护终端。自动模型、MCP 和普通会话身份不得读取或持有。缺少独立可信交互凭据时，可在本机终端运行 evernook review <账本目录> <提案 ID>。核心人设和画像也可从可信本机编辑 Markdown 的用户设定区。

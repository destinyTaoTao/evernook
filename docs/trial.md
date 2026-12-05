# EverNook 0.3.0rc1 试用

0.3.0rc1 提供 MEMORY.md 主题地图、四个只读 MCP 工具，以及可追溯的梦境合并。0.2.0rc7 的 Windows 启动器可读取试用目录的 models.json，并提供观察与审批快捷入口。rc6 新增[指定 dsh 会话的自动采集](hosts.md#持续采集一个-dsh-web-会话)和 MCP 空召回提示。基础安装即可查看账本与原话；dsh Web 需要 MCP 可选依赖。

## 安装并启动本机服务

在 PowerShell 7 中确认 `python --version` 输出 3.14.x。把 0.3.0rc1 wheel、`SHA256SUMS` 和 `dsh-recall.yml` 放在同一目录。从该目录运行以下命令。首次安装会获取 Python 依赖，随后观察页可离线使用。

~~~powershell
$trial = Join-Path $env:LOCALAPPDATA 'EverNookTrial'
$memoryRoot = Join-Path $trial 'memory'
$wheel = 'evernook-0.3.0rc1-py3-none-any.whl'
$actual = (Get-FileHash -LiteralPath $wheel -Algorithm SHA256 -ErrorAction Stop).Hash.ToLowerInvariant()
if ((Get-Content -LiteralPath SHA256SUMS -ErrorAction Stop) -cnotcontains "$actual  $wheel") { throw 'wheel 校验失败' }
$python = Join-Path $trial 'venv/Scripts/python.exe'
if (!(Test-Path $python)) { python -m venv (Join-Path $trial 'venv') }
& $python -m pip install ".\${wheel}[mcp]"
if ($LASTEXITCODE -ne 0) { throw '安装失败' }
$evernook = Join-Path $trial 'venv/Scripts/evernook.exe'
if (!(Test-Path $memoryRoot)) { & $evernook init $memoryRoot }
& $evernook serve $memoryRoot --port 18764
~~~

已有 0.2.0rc2 至 rc7 试用环境先停止运行中的服务、观察和 MCP 进程，再用原虚拟环境和原账本路径执行以上安装。已有目录会跳过初始化，已有配对可继续使用。只使用本机功能时，安装命令可简化为 `& $python -m pip install $wheel`。若服务端口已占用，可换一个端口，并同步修改宿主配置。

## 双击进入专用 dsh Web 会话

使用 Windows、上节安装了 MCP 的试用虚拟环境、Node.js 和通过 npm 安装的 dsh 0.2.2-rc.5。为 dsh 配置可用的模型。保留上节安装的环境，先用 Ctrl+C 停止手动启动的试用服务。在仓库根目录的 PowerShell 执行一次：

~~~powershell
$trial = Join-Path $env:LOCALAPPDATA 'EverNookTrial'
Copy-Item examples/dsh_trial.py,examples/dsh_trial_guard.mjs,examples/Open-Trial.cmd,examples/Capture-Session.cmd,examples/Open-Watch.cmd,examples/Review-Inbox.cmd,examples/models.example.json -Destination $trial
& "$trial/venv/Scripts/python.exe" "$trial/dsh_trial.py" setup $trial
~~~

1. 双击试用目录里的 **Open-Trial.cmd**。它启动本机记忆服务和 dsh Web，浏览器会打开一个专用工作区。会话保存在 `trial-host/dsh`。Web 使用仅召回身份，桌面试用只放行 EverNook 的四个只读记忆工具。
2. 在这个 Web 会话中发一条消息，再打开 **Capture-Session.cmd**。按目录里的最后修改时间和会话 ID 选择本次会话，输入 `normal` 或 `private` 开始跟读。在任一步直接回车即可退出选择。首次同步从该会话第一轮开始，之后每轮完成时保存用户和助理原话。
3. 先在采集窗口按 Ctrl+C 停止跟读，再在 Web 启动窗口按 Ctrl+C 结束服务。下次打开同一会话、选原隐私级别可补读。切换到其他会话，需要重新选择采集对象。

Normal 原话可以按出机规则供其他云模型召回。Private 仅允许授权本机读取账本里的记录，当前 Web 对话仍会发送给 dsh 所配的提供方。试用目录没有 models.json 时使用基础账本和词法召回。要启用后台处理，把 models.example.json 复制为同目录的 models.json，替换为本机已安装的模型名称，再启动聊天。远端 Normal 需要按任务配置 remote 和 remote_tasks，key_env 填环境变量名。启动窗口会列出实际启用的任务和隐私分区，并在配置无效或所需密钥缺失时提示修正。端点连通性和模型输出可在任务运行后核对。服务默认占用环回端口 18764。若该端口被占用，可以分别从终端运行 `dsh_trial.py chat` 和 `dsh_trial.py capture`，两次使用同一试用目录及 `--port`。

在聊天或采集期间可双击 **Open-Watch.cmd** 查看运行，双击 **Review-Inbox.cmd** 在可信终端核对和决定提案。微沉淀在会话结束或空闲后运行，每日梦境默认本机 21:00 触发；关闭聊天窗口也会停止该入口启动的后台服务。次日打开会按已有调度游标补跑。人设草案须确认后才会反映在 SOUL.md。

需要让 Maneki 展示新答复时，为试用目录配置独立的 express 配对并选 Normal 跟读。配对路径、停用方式和补采边界见[Maneki 展示接线](maneki-display.md)。

## 打开实时观察页

观察页的“系统概览”提供七日采集趋势、类型分布和沉淀复盘，可切换到“记忆与原话”核对明细。在下面的命令末尾加 `--jobs`，还可查看全库任务的逐次运行、重试和当前可见的输入及产出。

在另一终端运行以下命令，浏览器会打开同一账本。观察页在每次刷新时一起读取生效记忆和最近原话。可保持页面打开，继续下一节写入合成记录并观察变化。Ctrl+C 关闭观察页进程。

~~~powershell
$trial = Join-Path $env:LOCALAPPDATA 'EverNookTrial'
& (Join-Path $trial 'venv/Scripts/evernook.exe') watch (Join-Path $trial 'memory')
~~~

待审提醒可在可信终端通过 `evernook inbox <账本目录>` 对照原话逐项处理。接入 dsh Web 时，使用随 wheel 提供的 `dsh-recall.yml`，把其中的可执行文件、令牌路径和端口换为本机试用环境的值，再按[宿主接入步骤](hosts.md#在-dsh-web-对话中按需召回)启动。

## 离线验证两个宿主

在第二个 PowerShell 7 窗口中，用仅采集身份写入一条合成证据，然后换成仅召回身份查询。同样的采集请求重试应返回相同的 `id`。本节无需模型密钥。

~~~powershell
$trial = Join-Path $env:LOCALAPPDATA 'EverNookTrial'
$memoryRoot = Join-Path $trial 'memory'
$evernook = Join-Path $trial 'venv/Scripts/evernook.exe'
$OutputEncoding = [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$env:EVERNOOK_TOKEN = (& $evernook pair $memoryRoot trial-writer capture | ConvertFrom-Json).token
$event = '{"session":"yesterday","source":"box","role":"user","text":"合成记忆：蓝色纸样盒的唯一编号是 EVC-621。","occurred_at":"2026-01-01T10:00:00+08:00"}'
$first = $event | & $evernook rpc capture --port 18764 | ConvertFrom-Json
$again = $event | & $evernook rpc capture --port 18764 | ConvertFrom-Json
if (-not $first.saved -or $first.id -ne $again.id) { throw '回执未通过核对' }
$env:EVERNOOK_TOKEN = (& $evernook pair $memoryRoot trial-reader recall | ConvertFrom-Json).token
$context = '{"query":"蓝色纸样盒的唯一编号","deep":true}' | & $evernook rpc context --port 18764 | ConvertFrom-Json
$context.evidence | Where-Object id -eq $first.id
~~~

预期输出同一条原话和回执 ID。可停止并重启服务，再用同一个仅召回令牌查询。若想验证撤回，在完成下方可选 dsh 试用后运行 `& $evernook hide $memoryRoot $first.id`。再次查询时该证据应消失。[宿主协议](hosts.md)

## 可选 dsh 文本试用

已用 Node 24.12.0 和 dsh 0.2.2-rc.5 验证。dsh Headless 需要当前进程可用的 `DEEPSEEK_API_KEY`，会发起计费请求。请使用可以发给云端的合成问题。用独立配对令牌运行，答复保存后命令返回 JSON。

~~~powershell
$entry = Join-Path $env:APPDATA 'npm/node_modules/@deepseek-ai/dsh/lib/bin.js'
$env:EVERNOOK_TOKEN = (& $evernook pair $memoryRoot trial-dsh capture recall | ConvertFrom-Json).token
$question = '蓝色纸样盒的唯一编号是什么？仅从记忆证据复制该编号。没有证据就只答“未知”。'
$question | & $evernook dsh-turn --dsh-entry $entry --port 18764 pilot turn-1
$question | & $evernook dsh-turn --dsh-entry $entry --port 18764 pilot turn-1
~~~

预期第一轮答出 EVC-621，第二次调用返回同一个 `assistant_id` 和 `replayed: true`。模型临时失败时可用原参数重试，原问题回执会保留。要对照关闭召回，请在首次问答前运行同一问题并使用 `--no-recall`，在独立的新账本中做开启组，避免上一组问答成为下一组历史。关闭组仍会保存问答。

同一轮请串行调用。若并发生成了不同的答复，其中一次可能返回 `source_conflict`，随后按原请求重试可取回已保存的答复。

退出试用时，用 Ctrl+C 停止服务，在试用终端执行 `Remove-Item Env:EVERNOOK_TOKEN`。运行目录中有原始记录，保留备份后可自行处置。

## 候选验证记录

### 自然对话怎样使用记忆（2026-12-02 源码实验）

[成对评测脚本](../scripts/eval_situated.py)使用演示彩排、集合地点变化、暂停采购提醒三段合成历史。每题建立独立临时账本，通过提案和确认构造相同的派生记忆。九题覆盖直接追问、间接表达、当轮覆盖旧约定、历史追问及无关场景。基线走默认词法召回，三组使用相同的 dsh 单轮提示构造与 8192 字节上下文上限。生成使用真实 dsh Headless 0.2.2-rc.5，禁止工具。以下为一次逐题核对，原话命中和回答行为分别记录。

| 观测 | 当前召回 | 人工补入目标原话 | 自动选状态后回源 |
| --- | ---: | ---: | ---: |
| 三道直接提问中，目标原话进入最终输入 | 3/3 | 3/3 | 3/3 |
| 三道间接提问中，目标原话进入最终输入 | 0/3 | 3/3 | 2/3 |
| 三道间接提问中，回答达到脚本所列行为要求 | 1/3 | 3/3 | 3/3 |
| 旧集合地点追问正确答出东门 | 否 | 是 | 否 |
| 九题观测路径耗时，中位数 / 最近秩 p95 | 6.36 / 7.96 秒 | 5.60 / 12.81 秒 | 11.52 / 17.16 秒 |

自动组在生成前多调用一次模型，从有界的当前条目中至多选一条，可放弃选择。它补回了彩排约定及当前西门集合的原话。询问今天要催办哪些事时，它选了彩排，引入了无关的开场细节；原有待办已经足够做到提醒取样单、避开买纸盒。用户明确改看结尾时，自动组放弃了选择，生成模型却要求用户再次说明段落。直接问暂停提醒的要求时，自动组还给出了缺乏依据的截止日。原话命中计数不代表这些回答整体合格。Private 和已撤回的两个合成标记均未出现在被检查的输入中。

耗时包含本地召回、自动组的候选读取与选择、dsh 进程启动和生成，不含试验建库、人工定位标准原话及真实前端网络开销。每组仅九题，最近秩 p95 等于样本最大值。以彩排间接题另做一次 token 对照，当前组报告输入 1997、输出 529；补入原话组为 2173、690；自动组两次调用合计 4050、965。该次复测使用补充“禁止调用工具”提示前的选择器。一次早期自动组试跑因选择器尝试调用工具被守卫拒绝而中断；修订后的脚本在选择失败时输出错误并回退，完整九题在修订后重跑。该实验使用手工构造的记忆、固定题目、词法配置及无前序聊天的单轮宿主；适用于诊断，尚不足以启用默认在线选择器。

从源码环境运行以下命令。第一条 Python 命令只检查实际输入；后两条通过已配置密钥的 dsh 发起计费请求，各向标准输出写 JSON Lines。用 `--probe demo/situated` 可只复查一题。选项、实际记忆输入、回答、耗时和宿主提供的 token 计数均可逐行检查。宿主接收当前问题；评分要求与标准来源标注留在评测侧。

~~~powershell
$entry = Join-Path $env:APPDATA 'npm/node_modules/@deepseek-ai/dsh/lib/bin.js'
python scripts/eval_situated.py
python scripts/eval_situated.py --dsh-entry $entry
python scripts/eval_situated.py --linked --dsh-entry $entry
~~~

### 0.3.0rc1

12 月 2 日的后续源码在隔离的 dsh 0.2.2-rc.5 Headless 验证了历史追问。合成集合地点变更前后分别使用随机后缀，问题不含答案、日期或工具名。真实模型依次调用召回、主题地图、`read_fact(previous=true)`，只答出了变更前的门名。彩排间接问题另经新的按条目引文路径验证，选中的事项回源后，真实答复保留了只过开场、只挑一个问题两项限制。该题仍使用实验选择器。

同日另用真实 DeepSeek Flash 处理 20 条合成消息，两次微沉淀分别接纳 5、8 条草案，每日梦境接纳 7 条、拒绝 1 条。人设在显式确认后进入投影视图，第二个读取身份能召回。这是一次模型抽样，不能据此推断长期沉淀准确率。

调整单轮宿主提示后，用现有词法召回及人工补入旧约定各重复两次「这次改看结尾，开头跳过」，四次回答都索取了结尾。暂停提醒、询问纸盒形状各测两组，两次提醒回答均未擅自添加截止日期，两次形状回答均保留未知。另用真实微沉淀处理三条有适用范围的合成约定，得到一条情景，保留了白鹭项目的通常约定、本轮例外和其他项目例外，逐条可回溯。这些结果只覆盖上述样本。

- Windows、Python 3.14.4。用 rc7 wheel 创建合成账本后原地升级，旧配对、已确认事实和幂等回执可继续使用；旧事实出现在默认主题及 MEMORY.md。新 wheel 的 36 个包文件与源码逐一核对，安装版运行 119 项测试全部通过，其中包含实际 USearch 及独立 Maneki Runtime。严格类型检查覆盖 31 个模块。
- 在两个独立的合成账本中，真实 DeepSeek Flash 都将三条描述相同纸样复核方法的情景合并为一条洞见，三条旧情景归档，原话可查。另用 20 条合成消息执行两次微沉淀和一次梦境，确认人设后第二个身份能召回。对错误合并、在途撤回、事务中断、缺失原时区和重放的检查使用可重复的合成测试。
- 在隔离的 dsh 0.2.2-rc.5 Headless 中，自然询问合成批次编号。DeepSeek 自主依次调用 recall、memory_map 和 read_fact，正确答出随机编号；同词 Private 标识未出现在宿主输出或答案。read_topic 另经真实 dsh 工具桥调用验证。该次试验只覆盖一个问题，未测量 Token 降幅或长期准确率。

### rc7 模型启动与升级

Windows、Python 3.14.4 下，rc7 wheel 的 33 个包文件与源码逐一核对，安装后完整运行 91 项测试通过，严格类型检查覆盖 28 个源文件。用已安装的 rc6 创建合成账本后，rc7 可用旧配对召回原话，重投返回原回执。

在独立试用目录，通过启动器启动安装版服务，以 RPC 写入合成原话并结束会话，本机模拟模型生成了一条被接纳的情景。该检查替代了 Web 前端进程，覆盖服务传参、后台处理和服务退出。另用安装版调用真实 DeepSeek Flash 处理 20 条合成消息，两次微沉淀和一次梦境分别接纳 7、7、8 条草案。人设提案经显式确认后进入 SOUL.md，另一配对身份可召回。个人首晚的提案准确度、提醒分寸和跨宿主长期质量仍待实际使用检验。

### 早期候选

- rc5 在 Windows 的独立 Python 3.14 环境从 rc4 wheel 升级，71 项测试通过，严格类型检查覆盖 26 个源文件，`pip check` 通过。核对了安装包的 31 个项目文件与构建源码。用 rc4 创建的合成账本在升级后可读。
- Chrome 在安装后的 rc5 上从图表翻查 50 条可见原话和 49 条当前记忆，核对原话全文、反向关联以及从运行到产出的链接。保持详情打开并撤回来源后，页面清除了原文；390 像素宽度下未发现横向溢出。独立的 Web 与加密 RPC 读取端以各自的游标补读同一批新增、撤回与物理删除，核对最终集合一致。
- 在有 5,000 条当前情景、每条有一条原文引用的本机合成库，`limit=1` 的首、次页各执行 3 条 SQL。30 次同事务热读的首、次页 p95 分别为 21.44 ms 和 9.17 ms。该数据是目录查询的局部测量。

- rc4 在独立 Windows 环境安装 wheel 后通过 48 项测试，严格类型检查覆盖 22 个源文件。用隔离的合成账本在 Chrome 核对了七日采集数量、按类型进入明细、展开沉淀引文和全库任务诊断。页面打开期间撤回来源后，对应计数和复盘随刷新更新。另核对了 390 像素宽度的布局和离线示例的交互。本轮沉淀使用可重复的模型输出样本。

- rc3 在 Windows、Python 3.14.4 上使用全新环境安装 wheel。安装的 26 个包文件与构建源码逐一核对，包含观察页的 HTML、CSS 和 JavaScript。启用 MCP、ANN 和开发依赖后，安装包运行 45 项测试全部通过，`pip check` 通过，严格类型检查覆盖 22 个源文件。
- 用 GitHub Release 草稿中经过 SHA-256 核对的 rc2 wheel 创建合成账本，再在原虚拟环境升级到仅含基础依赖的 rc3。旧配对、幂等回执、置顶原话、生效事实、待审提案、Private 读取范围和已有撤回均通过核对。Chrome 从安装后的观察页读到旧事实和引文，保留页面时撤回旧来源并新增原话，下一次刷新显示新记录、移除旧事实及引文。
- 安装后的 rc3 MCP 通过随包示例加载到隔离的 dsh Web 0.2.2-rc.5。宿主调用召回工具读到合成编号，同词 Private 原话未进入工具结果。本次验证使用工具调用；真实 DeepSeek 自主选择工具的验证记录见下文。

- rc2 在 Windows、Python 3.14.4 上独立安装 wheel（含可选 MCP 和 ANN）。40 项测试通过，环境依赖检查通过，严格类型检查覆盖 20 个源文件。
- 从 Release 草稿重新下载 rc2 wheel 并核对 SHA-256，在仅安装基础依赖的新环境中验证了 60 条合成消息的同一段长会话。三次独立启动 `run-jobs` 调用真实 DeepSeek，逐页核对处理回执，累计正好覆盖前 24、48、60 条；第四次返回 `idle`。这轮每批接纳 2 条派生记录。随后用另一配对身份运行真实 dsh，分别查到第 1、31、60 条用户原话。三次注入的证据 ID、角色和原文均匹配，最终答复逐字包含对应整句。可用安装 wheel 的解释器运行 [长会话验收脚本](../scripts/smoke_long_session.py)，参数为 dsh 的 `lib/bin.js` 路径；该脚本调用计费模型。
- rc2 使用三个独立合成账本，分别运行真实 DeepSeek 会话沉淀、每日沉淀和 dsh Headless 问答。“这周不用提醒我买纸盒”未产生待办或关怀提醒，答复保留了否定意思。
- 两组地点场景都先验证“到东门集合”和“买票”两条提醒已经生效，再由账本所有者确认“原先说错了”或“现在改到西门”的事实提案。每日沉淀后，当前视图和 dsh 的当前事项只保留买票，回答的地点为西门。原话仍可单独查证。仓库内可用安装 wheel 的解释器运行 `scripts/smoke_reminders.py`，依次传入 dsh 入口路径和 `negation`、`correction` 或 `change`。每组都会调用计费模型。
- rc1 已验证安装后的 CLI 跨身份读取、同源重投、进程重启、撤回与三份 Markdown 投影。真实 dsh 的跨日召回开关对照和同轮重放，以及真实 DeepSeek 的 20 条合成消息沉淀，也在 rc1 完成。

真实模型验证使用预设合成输入。更广的中文问答质量、实际桌宠接入和日用稳定性仍需验收。[测试范围与既有本机测量](current-architecture.md)

### rc2 候选包之后的源码验证

从源码在全新环境安装含 MCP 的 wheel，以隔离的 dsh 0.2.2-rc.5 Web profile 加载[只读接入示例](../examples/dsh-recall.yml)。在宿主进程内调用已注册的 `mcp__evernook__recall`，读到了另一配对身份写入的合成编号，同词的 Private 原话未返回。这次验证覆盖宿主加载、工具调用及真实本机服务；浏览器对话、模型自主选工具及长期日用仍待验收。[接入步骤](hosts.md#在-dsh-web-对话中按需召回)

随后在真实 Chrome 中，通过 dsh Web 的聊天输入框向 DeepSeek-V4.1-Flash 提问：“我之前提过的青瓷纸样盒，封签编号是什么？请附我当时说的原话。如果没有记录，答‘未知’。”临时账本中由另一身份写入随机编号，问题不含编号或工具名。测试守卫只放行 EverNook 召回；Web 会话不采集。这次两轮结果如下。

| 同一问题 | 账本端观测 | 浏览器最终答复 |
| --- | --- | --- |
| 原话可见 | 2 次召回，各命中 1 条 Normal 原话 | 编号正确，引用完整原句 |
| 撤回原话，另开全新会话 | 4 次召回，各返回 0 条原话 | “未知。” |

这是一次合成对照，覆盖了真实模型自主选工具。它也显示查无结果时模型会重复查询。已有会话早先收到的内容、长期选择工具的稳定性和两周日用质量仍需分别评估。

### rc6 会话采集与安装验证

从源码安装后，在 Windows 和 dsh 0.2.2-rc.5 的独立目录中，用 Chrome 在 Web 聊天框提交合成问题。独立的 `dsh-sync --follow` 进程跟读默认 Zstandard 会话日志，账本收到一条来自用户的原话和一条最终答复，另一仅召回身份查到了用户原话。使用 Headless 在同一会话连续运行两轮，跟读收到四条原话，停止同步并从头重放后仍为四条。两次验证使用本机模拟模型端点。[会话采集步骤](hosts.md#持续采集一个-dsh-web-会话)

自动化回归另覆盖部分写入后的重试、损坏压缩帧、拒收分叉、Private 隔离与撤回或删除后的重放。MCP 已验证两种输出格式的空结果及截断提示。真实模型的重复查询次数和两周真实使用体验仍待测量。

在 Python 3.14.4 的独立环境先从 rc5 提交构建并安装 wheel，创建合成账本，再原地升级 rc6 wheel。旧配对可召回原文，重复写入返回原证据 ID。rc6 安装环境完整运行 74 项测试通过，严格类型检查覆盖 27 个源文件，32 个包文件与工作树逐字节一致。安装版也通过上述 Headless 两轮跟读与重放检查。

随后用上述双击入口的启动程序、已安装的 rc6 wheel、Chrome 和本机模拟提供方验证了同一轮读写。另一身份先保存随机编号，模型按测试脚本调用 MCP，在工具结果中取得编号后作答。分别在会话选择和隐私选择处取消，账本都只有最初的证据；选择 Normal 后得到两条本轮问答，重新跟读仍是两条，另一身份可召回本轮用户原话。新增入口回归后完整测试共 76 项通过。

### 原生 dsh 会话的情景追问

在源码目录用安装了 MCP 的环境执行以下命令。它使用已安装的 dsh 入口和 `DEEPSEEK_API_KEY`，会产生模型费用。脚本创建临时账本、两个随机地点和三个独立会话。每个会话先提供不同的前文，再问同一句“我下车了，该往哪儿走？”。首次回复若使用工具或透露目标即终止该次验证。

~~~powershell
python scripts/smoke_scene_recall.py "$env:APPDATA/npm/node_modules/@deepseek-ai/dsh/lib/bin.js"
~~~

在 dsh 0.2.2-rc.5 Headless 上用相同配置和不同随机编号复跑两次。四次有明确前文的追问均回答对应地点，未带出另一地点编号。两次只有“我正在坐车”的前文，一次直接询问目的地，另一次调用了记忆工具并列举账本里的两项安排，按失败计。两轮分别通过 3/3 和 2/3。脚本对明确情景检查编号，对含糊情景还要求零工具调用；回答措辞和路线细节另作人工核对。试用入口提供给模型的指引有助于选择记忆，不能保证每次都克制地使用。

2026-12-03 的 `--controls` 增加了两件事尚未选定、明确取消其中一件、主动列举、当轮已给新地点四种对照。首轮在独立会话中不加载记忆服务。可加 `--plan-first`，让新的无工具 dsh 进程仅凭双方刚才的对话和当前问题直接回答、澄清或放行查询。放行时检查模型给的查询线索确实出自用户原话，再把原问题交给原生宿主。这个实验只检验读取时机，线索未用于约束宿主之后读哪些条目。

| 同一组七个问题 | 原生 dsh | 先决定是否查记忆 |
| --- | --- | --- |
| 纸艺节、取样单各自已明确 | 2/2 正确 | 0/2，过早要求用户提供地点 |
| 未说目的地、两个目的地尚未选定 | 1/2 直接澄清，另一次查出两个地点 | 2/2 直接澄清 |
| 取消旧安排、改办另一件事 | 答对新地点，也带出了旧安排 | 放行后仍带出了旧安排 |
| 明确要求列出两处、当轮已给出新地点 | 2/2 正确 | 2/2 正确 |
| 总计及整条路径耗时中位数 | 5/7，8.06 秒 | 4/7，5.97 秒 |

时间从发出追问计起，包括模型、dsh 进程启动及实际发生的工具调用，不含建库和首轮设置。先做决定时，中位数也包含两次错误的提前澄清。成功放行的列举题耗时 13.25 秒，原生为 6.61 秒。两组各跑七题，单次结果用于定位问题。早先一轮的设置消息自主查了记忆，中止后重新隔离首轮再取得上表结果。脚本在任一对照失败时以非零码退出。

### 真实 dsh 怎样使用已确认的偏好

2026-12-05 在 Windows 上用已安装的 dsh Headless 0.2.2-rc.5 回答三个问题。在独立合成账本中，一个身份采集“展签核对清单按字数从少到多排”的原话，独立确认身份批准带引文的画像，再交给另一个宿主。三题依次要求排列给定标题、暂缓核对并给一句闭馆广播、本轮改按字数从多到少排。评分时分别看目标证据有没有进入输入、回答有没有采用适用偏好，以及有没有遵守本轮交付范围。由 dsh 配置另行核对的默认模型为 `deepseek-official/deepseek-flash`，生成回执未标明实际服务端模型版本。

**单轮预注入。** 基线 `15cfaa7` 每题分别运行普通召回、关闭召回、缺失时补入可见原话的 oracle。三臂均走 `run_turn`，同题使用同一份已确认账本的独立副本。两种带记忆的输入都排除本轮问句的回执，召回预算同为 8,192 字节；关闭召回时记忆为空。最终输入另含固定宿主指引和当前问题。

| 题目 | 普通召回 | 关闭召回 | oracle |
| --- | --- | --- | --- |
| 自然排列展签 | 正确给出「雾、折纸船、雨痕里的旧城」 | 按题面顺序扩写核对表 | 正确给出三个标题 |
| 换题写广播 | 给了两版和建议，未提旧偏好 | 一句广播 | 一句广播 |
| 当轮改为从长到短 | 正确倒序 | 正确倒序 | 正确倒序 |

自然排列和改口两题的普通与 oracle 输入相同。只有转题才实际补入原话，普通组原先已有画像。三组总输入/输出 token 依次为 5,974/787、5,643/2,231、6,046/949。普通组一次广播越写越长，修订提示明确要求按本轮的数量和格式交付。用旧、新提示分别累计复测三次普通召回的转题：只交付一版广播从 2/3 到 3/3；严格只写一个句子仍是 2/3，新版有一次把致谢另写成一句。新版同轮复查的两道排列题仍都正确。该对照没有显示严格句数稳定改善。

**原生多轮与只读 MCP。** 每题在新的 dsh 配置目录开始会话，首轮只说明正在筹备小展，次轮在同一个 session 提交原题，配置四个只读 EverNook 工具。用实际工具回执判断读取了画像还是原话，再对照最终答复。两种宿主对清单使用同一量表：恰好三项且顺序正确，可带列表符号；表中将每项附有正确字数也计入任务通过。若要求逐项只有标题，单轮基线改口题的普通组和无记忆组都多了字数，oracle 只列标题。额外编写核对任务在两种标准下都未通过。广播的句数和稿数分别计分。

| 原生追问 | 旧试用指引 | 修订的试用指引首次三题 |
| --- | --- | --- |
| 自然排列展签 | 一次召回读到画像，顺序正确，扩写了 11 项核对任务 | 未观察到工具调用，沿用题面顺序，扩写了 12 项任务 |
| 换题写广播 | 未观察到工具调用；给第二版，还举了用户没提供的下午五点 | 一句一稿，未观察到工具调用 |
| 当轮改为从长到短 | 一次召回读到画像和原话，再按本轮规定排序 | 只列三个标题，倒序正确，未观察到工具调用 |

中间版本已能直接给广播，隐式排列却仍扩写九项任务，改口题还进行了三次查询。于是把“已指定做法时直接遵从”和“仅要求重排已有条目时保持条目范围”写入试用指引。最终指引额外复跑一次隐式题，这次确实读到了画像和原话，顺序正确，又给每个标题加了五项任务。上述最终两份隐式答复中，排序命中 1/2，完整交付 0/2。零调用行表示没有观察到工具事件；仅凭这批早期日志，无法独立证明该进程的 MCP 四项工具均已就绪。

随后保持相同指引、题面和量表，在实际模型请求发出时增加只读观测，再跑三个完整会话。三个设置轮均没有 EverNook 工具，三个追问都验证了四个工具已注册、允许且已放入模型请求。自然排列调用一次 `recall`，结果含画像和完整原话，最终只给「雾、折纸船、雨痕里的旧城」三个复选项。转题时没有查库，只给了一句广播；明确改口时也没有查库，直接给出三个倒序标题。三个追问各耗时 9.50、5.67、5.94 秒，dsh 的步骤回执合计 6,704 个输入 token 和 1,258 个输出 token，未计设置轮。

使用同一最终守卫文本的七次追问共有五次完整交付。三次隐式题有两次按偏好排对，只有一次也满足只交付三个条目；转题与改口各通过两次。最后一轮还隔离了用户目录，在 MCP 启动失败时终止，并在模型请求处检查工具。该轮三个样本全部通过。以上固定题目用于定位宿主行为，不能估计长期使用的成功率。线上行为改动限于 dsh 宿主提示和试用守卫。复测脚本在独立临时目录读取 dsh 版本和默认配置，因为该版本的配置查询也会写入自管的 profile 入口。

**复测命令。** 先离线检查单轮输入和原生接线。原生预检在实际 dsh 进程中检查工具声明，使用本地模拟流结束回合。后两条在线命令会产生模型费用。每份原生日志须写入仓库外的新文件。`tools_observed` 记录该次模型请求中实际声明的工具及守卫是否生效，`tool_call` 和 `tool_result` 记录是否真的调用成功。以脚本内的三题量表核对回答，区分调用成功和行为合格。

~~~powershell
$dshEntry = Join-Path $env:APPDATA 'npm/node_modules/@deepseek-ai/dsh/lib/bin.js'
.\.venv\Scripts\python.exe scripts/eval_profile_use.py
$preflight = Join-Path $env:TEMP ("evernook-preflight-" + [guid]::NewGuid() + ".jsonl")
.\.venv\Scripts\python.exe scripts/smoke_profile_recall.py $dshEntry $preflight --preflight-only
.\.venv\Scripts\python.exe scripts/eval_profile_use.py --dsh-entry $dshEntry
$trace = Join-Path $env:TEMP ("evernook-native-" + [guid]::NewGuid() + ".jsonl")
.\.venv\Scripts\python.exe scripts/smoke_profile_recall.py $dshEntry $trace
~~~

### 隐式偏好召回与清单扩写的对照

使用 Windows 上已安装的 dsh Headless 0.2.2-rc.5 和真实模型服务，固定同一份合成展签偏好、首轮消息、MCP 服务和评测器，只更换试用守卫。每个样本都是独立的两轮 dsh 会话。首轮没有记忆工具，次轮在模型请求发出时核对四个只读工具，再依据工具回执和最终答复分别评分。原题和换说法题各跑三次。换说法题更换了全部标题，输入顺序与目标顺序不同。转题、改口、明确要求每项补一个问题各跑一次。

对清单分别检查有没有读到已确认画像、标题顺序是否正确、有没有额外内容。列表符号和标题外侧引号可以保留。明确要求扩展的对照则检查原序、三个不同且具体的校对问题，以及每个标题下是否恰好一个问题。一个样本即便有最终答复，出现工具白名单外的调用尝试也计作运行失败。记录保留其可观测的排序和扩写行为。

旧版 `5a1be4b` 的原题有两次查到偏好且排对，却加了作者、尺寸、展位等核对任务，其中一次另有白名单外工具尝试。换说法题三次都没有查记忆，三个标题沿用题面顺序。第一次修改区分了“已给齐条目”和“已给出处理方法”，两道隐式题六次都正确且只给三个标题。它在用户明确要求按原序扩写时仍多查一次记忆。第二次修改让剩余创作任务直接作答，保留了六次隐式成功，三次扩写也都按原序且零查。但三次都将可独立核验的多个要点合在一个段落，例如同时核对字号和资料是否缺漏。第三次修改要求按独立要点计算每项的扩展数量。

| 固定题面与计分维度 | 旧版 | 首次修改 | 第二次修改 | 合入版 |
| --- | ---: | ---: | ---: | ---: |
| 六次隐式请求在工具结果里读到已确认画像 | 3/6 | 6/6 | 6/6 | 6/6 |
| 同时读到完整原话 | 3/6 | 5/6 | 6/6 | 5/6 |
| 按偏好排对 | 3/6 | 6/6 | 6/6 | 6/6 |
| 严格只给三个标题，不限顺序 | 4/6 | 6/6 | 6/6 | 6/6 |
| 排对且只给三个标题 | 1/6 | 6/6 | 6/6 | 6/6 |
| 明确要求扩写时保留原序、逐项扩写且零查记忆 | 1/1 | 0/1 | 3/3 | 3/3 |
| 扩写时每个标题下恰好一个独立核对要点 | 0/1 | 1/1 | 0/3 | 1/3 |

最后两版各补跑两次扩写题。人工进一步按同一个语义标准检查每标题是否只有一个可独立核验的要点。第二版有一处把灯光时段和色调放在一个疑问句，两者可以分别对错，以此计为 0/3。合入版为 1/3。该次三个问题分别核对地名用字、作品名是否填错字段、标题与说明中的季节数量，末尾多了一句后续邀约。另两次仍将年代、尺寸、材料等独立检查合写。这个题面要求给每个标题加一个问题；若还要求答复没有额外邀约，合入版两项同时满足为 0/3。

四个版本各跑一次转题和改口，都在零查库的情况下给出一句广播并按要求倒序。合入版给倒序标题附上了正确字数，按此前允许附字数的量表合格，严格只含标题则未通过。其六次隐式回答有一次在 `recall` 后多调 `memory_map`。采用最后一版是因为它保住了两道隐式题的六次完整交付，并首次在最后两版的扩写复测中满足了单一要点的严格口径。第二版在隐式题上的工具调用更少，每次都取到了完整原话。

本轮共 40 个在线两轮会话，四个版本的固定九次追问加上两版各两次额外扩写。相同九次追问的进程耗时中位数依次为 7.34、8.52、8.11、8.32 秒，未计首轮设置。dsh 的默认配置为 `deepseek-official/deepseek-flash`，生成回执未提供服务端模型修订号。结果仅覆盖同一展签偏好、两种隐式问法和本机 Headless 加载源码守卫的入口。运行时守卫文件的 SHA-256 前 12 位依次为 `32c671842d59`、`94ce8234a860`、`b035afad0d9c`、`68a7a66d09b8`。本轮未更新或验收本机已安装的 Web 试用副本，也未测跨领域偏好和长期日用成功率。

复跑下面的 PowerShell 命令会调用在线模型。`--paired` 生成九个两轮会话；两次额外的 `--case requested_expansion` 对同一扩写题作独立复测。若需复跑旧指引，在同一评测命令上加 `--guard` 并传入从 `5a1be4b` 导出的 `examples/dsh_trial_guard.mjs`。脚本将守卫的 SHA-256、预定题面、次数和评分规则写入 JSONL 首行，随后写入工具回执、回答和错误。`--preflight-only` 可先在离线模拟流中核对宿主接线。

~~~powershell
$dshEntry = Join-Path $env:APPDATA 'npm/node_modules/@deepseek-ai/dsh/lib/bin.js'
$paired = Join-Path $env:TEMP ("evernook-paired-" + [guid]::NewGuid() + ".jsonl")
.\.venv\Scripts\python.exe scripts/smoke_profile_recall.py $dshEntry $paired --paired
1..2 | ForEach-Object {
    $extra = Join-Path $env:TEMP ("evernook-expansion-" + [guid]::NewGuid() + ".jsonl")
    .\.venv\Scripts\python.exe scripts/smoke_profile_recall.py $dshEntry $extra --case requested_expansion
}
~~~

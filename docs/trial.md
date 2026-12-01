# EverNook 0.2.0rc2 试用

本次试用覆盖 Windows 上的本机记忆服务、独立宿主共享记忆和 dsh Headless 单轮文本。使用新的本机 NTFS 目录。Maneki 实装、dsh Web/TUI 和两周日用仍待验收。

## 安装并启动本机服务

在 PowerShell 7 中确认 `python --version` 输出 3.14.x。从 GitHub Releases 下载 `evernook-0.2.0rc2-py3-none-any.whl` 和 `SHA256SUMS`，用 `Get-FileHash` 核对 wheel。进入下载目录运行以下命令。第一段安装需要获取 Python 依赖，服务随后可以离线运行。

~~~powershell
$trial = Join-Path $env:LOCALAPPDATA 'EverNookTrial'
$memoryRoot = Join-Path $trial 'memory'
python -m venv (Join-Path $trial 'venv')
& (Join-Path $trial 'venv/Scripts/python.exe') -m pip install .\evernook-0.2.0rc2-py3-none-any.whl
$evernook = Join-Path $trial 'venv/Scripts/evernook.exe'
& $evernook init $memoryRoot
& $evernook serve $memoryRoot --port 18764
~~~

账本只需初始化一次。重启时直接运行 `serve`。若已经使用该端口，可换一个本机端口，并在下方命令中使用相同端口。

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

- rc2 在 Windows、Python 3.14.4 上独立安装 wheel（含可选 MCP 和 ANN）。40 项测试通过，环境依赖检查通过，严格类型检查覆盖 20 个源文件。
- 从 Release 草稿重新下载 rc2 wheel 并核对 SHA-256，在仅安装基础依赖的新环境中验证了 60 条合成消息的同一段长会话。三次独立启动 `run-jobs` 调用真实 DeepSeek，逐页核对处理回执，累计正好覆盖前 24、48、60 条；第四次返回 `idle`。这轮每批接纳 2 条派生记录。随后用另一配对身份运行真实 dsh，分别查到第 1、31、60 条用户原话。三次注入的证据 ID、角色和原文均匹配，最终答复逐字包含对应整句。可用安装 wheel 的解释器运行 [长会话验收脚本](../scripts/smoke_long_session.py)，参数为 dsh 的 `lib/bin.js` 路径；该脚本调用计费模型。
- rc2 使用三个独立合成账本，分别运行真实 DeepSeek 会话沉淀、每日沉淀和 dsh Headless 问答。“这周不用提醒我买纸盒”未产生待办或关怀提醒，答复保留了否定意思。
- 两组地点场景都先验证“到东门集合”和“买票”两条提醒已经生效，再由账本所有者确认“原先说错了”或“现在改到西门”的事实提案。每日沉淀后，当前视图和 dsh 的当前事项只保留买票，回答的地点为西门。原话仍可单独查证。仓库内可用安装 wheel 的解释器运行 `scripts/smoke_reminders.py`，依次传入 dsh 入口路径和 `negation`、`correction` 或 `change`。每组都会调用计费模型。
- rc1 已验证安装后的 CLI 跨身份读取、同源重投、进程重启、撤回与三份 Markdown 投影。真实 dsh 的跨日召回开关对照和同轮重放，以及真实 DeepSeek 的 20 条合成消息沉淀，也在 rc1 完成。

真实模型验证使用预设合成输入。更广的中文问答质量、实际桌宠接入和日用稳定性仍需验收。[测试范围与既有本机测量](current-architecture.md)

### rc2 发布后的源码验证

从源码在全新环境安装含 MCP 的 wheel，以隔离的 dsh 0.2.2-rc.5 Web profile 加载[只读接入示例](../examples/dsh-recall.yml)。在宿主进程内调用已注册的 `mcp__evernook__recall`，读到了另一配对身份写入的合成编号，同词的 Private 原话未返回。这次验证覆盖宿主加载、工具调用及真实本机服务；浏览器对话、模型自主选工具及长期日用仍待验收。[接入步骤](hosts.md#在-dsh-web-对话中按需召回)

随后在真实 Chrome 中，通过 dsh Web 的聊天输入框向 DeepSeek-V4.1-Flash 提问：“我之前提过的青瓷纸样盒，封签编号是什么？请附我当时说的原话。如果没有记录，答‘未知’。”临时账本中由另一身份写入随机编号，问题不含编号或工具名。测试守卫只放行 EverNook 召回；Web 会话不采集。这次两轮结果如下。

| 同一问题 | 账本端观测 | 浏览器最终答复 |
| --- | --- | --- |
| 原话可见 | 2 次召回，各命中 1 条 Normal 原话 | 编号正确，引用完整原句 |
| 撤回原话，另开全新会话 | 4 次召回，各返回 0 条原话 | “未知。” |

这是一次合成对照，覆盖了真实模型自主选工具。它也显示查无结果时模型会重复查询。已有会话早先收到的内容、长期选择工具的稳定性和两周日用质量仍需分别评估。

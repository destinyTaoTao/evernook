# 宿主接入

EverNook 0.7.2 在本机 `127.0.0.1` 提供服务。Codex、Claude Code、OpenCode、dsh 和自建助手可以共享一个账本。每个入口单独配对，默认只开放普通记忆的只读 MCP。需要留存问答时，再为选定的工作区或会话启用采集。

| 接入目的 | 从这里开始 |
| --- | --- |
| 给宿主加载只读工具，按需保存问答 | [多宿主接入](#多宿主接入) |
| 让 dsh 按问题查记忆，或限定本轮能用的工具 | [dsh Web 召回](#在-dsh-web-对话中按需召回) |
| 采集一份已选的 dsh 日志 | [持续采集一个 dsh Web 会话](#持续采集一个-dsh-web-会话) |
| 自建写入回调、流式回执、确认或查询同步 | [RPC](#rpc) · [可靠流式](#可靠流式) · [用户确认](#用户确认) · [账本浏览与同步](#账本浏览与同步) |
| 向已配对的桌宠展示新答复 | [Maneki 展示接线](maneki-display.md) |

## 选定程序、账本和端口

| 运行方式 | 程序与账本 | 默认 RPC 端口 |
| --- | --- | --- |
| Windows 桌面安装版 | 安装目录的 `core\EverNookCore.exe` 和 `core\evernook-mcp.exe`。默认新库为 `%LOCALAPPDATA%\EverNookData-0.6` | 18765 |
| macOS 桌面安装版 | 应用包内 `Contents/Resources/core/EverNookCore` 和同目录的 `evernook-mcp`。默认新库为 `~/Library/Application Support/EverNookData-0.6` | 18765 |
| 终端包 | 同目录的 `evernook.exe` 与 `evernook-mcp.exe`，macOS 为 `evernook` 与 `evernook-mcp`。在命令里明确传入账本目录 | `serve` 用 8764，`local` 用 18765 |

先固定程序位置，再配对。生成的片段使用绝对路径。采集钩子调用主程序。MCP 优先调用同目录的 `evernook-mcp`，参数保留首个 `mcp`。找不到可用的独立程序时，生成器会选用当前主程序的 `mcp` 子命令。同一新库中已经由 0.6 主程序生成的同路径片段可以继续使用，增加独立 MCP 后也不会自动重写。

**从旧版切换时先隔离验证。** 0.7.2 与 0.6.2 共用默认目录，普通打开会迁移旧账本。试用新版时仅在独立目录操作，旧版主库、发件箱和宿主配置保持原状。旧版 Python 或虚拟环境生成的命令和钩子不能当作新版配置直接使用。为 0.7.2 选新库、新入口名和单独的宿主配置，重新生成并核对可执行文件、参数、令牌文件和端口，再手动合并所需片段。不要把旧命令前缀、令牌或发件箱复制到新库，也不要把同一会话同时接到两套采集器。旧服务已占用 18765 时，可用另一空闲端口启动独立的 0.7.2 服务。桌面版需要该端口空闲。

### 从旧版切换三个日用入口

安装目录中的桌面入口、主程序和独立 MCP 必须来自同一版本。Windows 从早期打包版覆盖升级后，旧的 `core\_internal` 可能还在磁盘上。安装程序不会递归清理未知文件。先确认目录归属，核对新程序、账本和队列，退出旧进程后再单独处理遗留文件。不要把整个安装目录或宿主配置目录当缓存删除。

1. 打开新版忆栖，在“接入助手”分别选择 Codex、Claude Code 和 dsh。仅为明确需要写入的入口授权。按次保存的客户端可以单独调用 `agent-submit`，无需为全部聊天开启采集钩子。配对本身不会开启远端整理。
2. 每个宿主只合入自己的一个 `evernook` 只读片段。核对命令是已安装的 `evernook-mcp`，参数中有正确端口及该入口的 `recall.token` 文件路径。不要在宿主的只读配置中填入 `capture.token` 或凭据正文。
3. 用 `codex mcp get evernook`、可信工作区中的 `claude mcp get evernook` 核对生效配置。dsh 可用 `dsh --profile web --dump-config` 在本机检查合并后的插件，勿分享完整输出。桌面专属 profile 由 dsh 的桌面宿主管理。更换文件后重连 MCP 或新开会话，已启动的子进程可能仍持有旧命令。
4. 分别运行 `agent-status <配对目录>`。确认 `recall` 为 `ok`，已授权采集时再核对 `writer` 和待投数量。在新会话调用 `memory_map` 验证服务，空库可以返回空结果。状态正常只代表本机配对可用，宿主仍需实际调用工具。

开发者可运行 `cargo run --locked -p evernook-benchmarks --bin evernook-installed -- <主程序绝对路径>`。它在临时目录通过三个自动生成的配置启动独立读取进程，验证交叉召回、私密隔离和重启重投。全程使用合成内容与本机回环，不会读取个人配置或验证宿主模型是否主动选用工具。

### 从 0.6.x 或 0.7.0 原位升级 dsh 配对

仍在使用同一账本、程序路径和端口时，普通 MCP 的入口与凭据可以沿用。0.7.1 更新了专用 dsh 守卫。当前值单问禁止传入 `as_of`，历史视图和索引、摘要均不生成当前值快捷回执。旧守卫保存在账本的配对目录里，重装程序不会替换它。即使只使用普通补丁，重新生成配置时也可能因这个文件不同而提示 `agent_profile_conflict`。

1. 先退出使用该配对的 dsh 会话。核对配对路径、入口名及端口。只处理生成的 `dsh_trial_guard.mjs`。用 `Get-FileHash -Algorithm SHA256` 或 `shasum -a 256` 核对原文件。0.6.2 和 0.7.0 原版的 LF 摘要为 `9c4cb41fe9c3038d90a3ba01b0455c59ea611a6d57568192637d774188353416`，CRLF 摘要为 `fe087969f73e4f54284baca45712910bae2a91f96b100d9fc62268c5cbddb5f6`。0.6.1 原版的 LF 摘要为 `5be4ab6bb25407f14307b4878064a42313ff47c502fd92547d5a52f6076a4418`，CRLF 摘要为 `dc4108d247bdc049f990edf57ad160b594e3bf29d581d8d80f9de114e1c88c38`。0.6.0 原版的 LF 摘要为 `be5f05f15f08d5c13d1181828bdd84d0afcd32e7e9db216b23a13e6e9564d8bd`，CRLF 摘要为 `ba264764c19d4dbf885308f9bf13e870d5bfd4ccb4120336cead73859c17c5ba`。若不同，保留文件并先核对自定义修改。
2. 确认是未定制的旧文件后，将它在原目录改为未占用的备份名。不要动 `*.token`、配对配置或发件箱。用原路径的新版核心再次执行 `connect`，沿用原入口名与端口，省略 `--capture` 以保留授权。桌面默认入口的示例为 `& $en connect $memoryRoot dsh --port 18765`。
3. 核对生成的守卫和原来的权限，运行 `agent-status`，新建会话实际查询。若配置生成失败且没有新文件，将备份恢复原名。其他配对冲突需先核对对应配置，避免覆盖手改内容。

此步骤只更新专用补丁加载的脚本。普通 dsh 不会因此自动启用专用守卫。

### 用独立账本验证接入

以下 PowerShell 7 示例从 Windows 终端包解压后含有三个程序的 `terminal` 子目录运行。环境变量 `$env:LOCALAPPDATA` 下的示例目录须是未使用的新目录。这里选用 18764 以便和默认服务区分。`init` 只在首次建库时执行。`serve` 占用当前终端，按 Ctrl+C 停止。

~~~powershell
$en = (Resolve-Path .\evernook.exe).Path
$memoryRoot = Join-Path $env:LOCALAPPDATA 'EverNook-Host-Test-0.6'
$port = 18764
& $en --version
& $en init $memoryRoot
if ($LASTEXITCODE -ne 0) { throw '请核对新库目录' }
& $en serve $memoryRoot --port $port
~~~

在同一程序目录打开第二个可信终端，设置下列变量供后续示例使用。若用桌面管理的服务，请改用其实际主程序、账本和端口，跳过建库和启动步骤。`connect`、`rpc`、`mcp`、`dsh-turn` 和 `dsh-sync` 未指定端口时均使用 8764。`agent-*` 从配对目录读取已保存的端口。

~~~powershell
$en = (Resolve-Path .\evernook.exe).Path
$memoryRoot = Join-Path $env:LOCALAPPDATA 'EverNook-Host-Test-0.6'
$port = 18764
~~~

## 多宿主接入

在桌面“接入助手”中选中一个入口。“配对可用”说明本机凭据能通过检查。要核对宿主有没有实际调用，请在宿主发起一次召回，再点“刷新调用记录”。这一步不会补投队列。“检查与补投”会另行尝试发送积压问答。

调用记录只统计本次桌面服务启动后当前配对的成功查询和首次写入的完整问答，显示累计次数和最近一次的本地时间。查询包括召回、批量回读、实体查询、读主题和读事实，查空也计数，不能据此判断模型是否采用记忆。配对自查、失败、重复投递及 dsh 逐条日志采集均不计，日志进度另见采集区。计数只在内存里保留最近使用的 512 枚凭据，不记录查询内容。重启服务后清零，轮换凭据后对应通道重新计数。

桌面版打开“接入助手”，选择宿主和采集范围，点击“生成配置”，再点“打开配置目录”。“配对可用”只表示本机授权探测成功。还应当在宿主核对实际加载的 MCP、钩子与工作区。桌面端显示本机配置和补投状态，不读取或修改宿主的设置文件。

终端用 `connect` 生成相同用途的片段。示例给 Codex 建立一个独立的只读入口。

~~~powershell
$read = & $en connect $memoryRoot codex --name codex06 --port $port | ConvertFrom-Json
if ($LASTEXITCODE -ne 0) { throw '配对失败' }
& $en agent-status $read.profile
$read.files
~~~

`profile` 指向账本内本人专用的 `agent-<入口名>` 目录，`files` 列出要核对的片段。`profile.json` 保存宿主、入口和端口。`recall.token` 只对应 `<入口名>.recall` 的 `recall` 权限。启用采集后，`capture.token` 单独对应 `<入口名>` 的 `capture` 权限，`capture.json` 保存采集范围。目录和令牌只供当前系统用户使用。切换机器或平台时在目标机器重新配对。

只把所需片段手动合入受信任的专用宿主配置。保留原有其他服务器和钩子，遇到同名 `evernook` 配置先核对目标服务。不要把配置目录或带本机路径的片段提交到项目仓库。宿主可能把普通召回结果发送给自己的模型。能执行命令或读取本机文件的宿主仍可能以当前用户权限访问文件，需单独限制这些工具。

| 入口 | 只读片段 | 主动启用问答采集后 |
| --- | --- | --- |
| `codex` | [Codex MCP](https://developers.openai.com/codex/mcp/) 的 `config.toml` | 将 `hooks.json` 合入专用 Codex 配置目录，在 `/hooks` 逐条核对命令与路径。新建或修改的钩子通过[宿主审查](https://developers.openai.com/codex/hooks/)后才运行 |
| `claude` | [Claude Code MCP](https://code.claude.com/docs/en/mcp) 的 `.mcp.json`，可用 `--mcp-config` 指定 | 用 `--settings` 指定生成的 `settings.json`（含 `UserPromptSubmit` / `Stop` / `StopFailure` / `PreCompact`），或按[钩子文档](https://code.claude.com/docs/en/hooks)合入可信试用配置 |
| `opencode` | [OpenCode 2](https://opencode.ai/docs/mcp-servers/) 的 `opencode.json`，使用 `mcp.servers`。冷启动后等几秒再运行 `opencode mcp list`，检查 `evernook connected` | 由集成方在完成一轮后调用 `agent-submit` |
| `dsh` | `dsh web --patch <dsh.json 的完整路径>` | 由桌面或 `agent-sync` 跟读一份已选的 dsh v4 日志 |
| `generic` | 提供 `mcpServers` 格式的 `mcp.json`，也可摘取 `command` 和 `args` 用于任意 stdio MCP 客户端 | 由集成方调用 `agent-submit` 提交完整问答 |
| `cursor` / `windsurf` / `vscode` / `cline` / `roo` / `claude-desktop` / `zed` / `openclaw` / `gemini-cli` | 通过 `crates/host/src/adapters/` 注册表生成对应格式的只读 stdio MCP 片段（`.cursor/mcp.json`、`mcp_config.json`、`.vscode/mcp.json`、`cline_mcp_settings.json`、`.roo/mcp.json`、`claude_desktop_config.json`、Zed `context_servers`、`openclaw.json`、Gemini CLI `settings.json`） | 当前默认只读；请求 `--capture` 会直接返回 `capture_not_supported` |

便携式 Agent Skill 与 Claude Code 插件模板见 [integrations/README.md](../integrations/README.md)（默认只读，钩子以 `.example.json` 提供）。

### 标准回环接口：REST `/v1/*` 与 Streamable HTTP `/mcp`

同一本机回环监听端口（`127.0.0.1`）在保留既有加密 `POST /rpc` 的同时，提供标准化 HTTP 接口。全部路由共享同一套 `clients` 凭据作用域，并严格校对精确 `Host` 与拒绝浏览器 `Origin` 请求：

- **REST v1**（`Authorization: Bearer <token>`）：`GET /v1/health`、`GET /v1/openapi.json`（对应仓库中的 [openapi.yaml](openapi.yaml)）、`POST /v1/recall`（默认 `egress=true`，支持 `detail=index|summary|full` 与 `as_of` 时点视图）、`POST /v1/items`（按 ID 批量回读完整记忆与可选引文）、`GET /v1/entities/{entity}`、`GET /v1/entities/{entity}/timeline`、`GET /v1/map`、`GET /v1/topics/{topic}`、`GET /v1/facts/{slot}`、`POST /v1/turns`、`POST /v1/evidence`、`GET /v1/evidence/{id}`、`GET /v1/proposals`、`POST /v1/proposals/{id}/decision`（仅 `confirm` 权限）、`POST /v1/catalog`、`GET /v1/changes`。统一返回 `{error:{code,message}}` 错误信封。
- **MCP Streamable HTTP**（`POST/GET/DELETE /mcp`，`Authorization: Bearer <token>` + `Mcp-Session-Id`）：与 stdio MCP 共用工具与呈现层，新增只读 MCP Resources（`evernook://views/{soul,user,active,memory}` 与 `evernook://topics/{topic}`）和中英双语工具说明。默认仅暴露 6 个只读工具（`recall`、`read_items`、`entity`、`memory_map`、`read_topic`、`read_fact`）；仅当令牌具备 `capture` 权限时，才开放作用域受限的 `remember`、`propose_fact`（仅创建待审提案，永不自动采纳）与 `forget`（仅逻辑隐藏调用者本人普通 `privacy=0` 原话）。
- **SDK 与客户端示例**：Rust 宿主可直接使用工作区内的 [evernook-sdk](../crates/sdk/src/lib.rs)（支持远程回环 `EverNookClient` 与内嵌本地账本 `EmbeddedEngine`）；`curl`、TypeScript 与 Python 调用示例见 [integrations/sdk/README.md](../integrations/sdk/README.md)。

### 自选采集范围

首次配对默认关闭采集。只有主动选择 `normal` 或 `private`，再加载相应钩子、提交问答或选定日志后，才会写入新问答。

- `normal` 用于普通对话。已配对助手可召回，观察台可查看。已授权的远端模型任务也可能处理这些内容。
- `private` 用于私密对话。只有取得相应权限的本机身份和获准的本机处理流程可用。普通观察台和 MCP 都不展示。这个选择只约束 EverNook，宿主自身的模型路由和存储设置仍然生效。
- `--name` 省略时使用宿主名。独立入口名长 1 到 48 个字符，仅限小写英文字母、数字、下划线和连字符，首字符须为字母或数字。桌面使用默认入口名。
- 再次执行 `connect` 会核对宿主、入口、端口、授权、片段和隐私范围。已启用采集的入口省略 `--capture` 时沿用原范围，桌面选择仅读取也不会撤回原授权。要切换范围，先停用原接入，再用新名字配对。

~~~powershell
$c = & $en connect $memoryRoot claude --name sketch06 --capture normal --port $port | ConvertFrom-Json
& $en agent-status $c.profile
$journal = & $en connect $memoryRoot dsh --name journal06 --capture private --port $port | ConvertFrom-Json
& $en agent-status $journal.profile
~~~

Codex 用 `session_id + turn_id`，Claude Code 用 `session_id + prompt_id` 关联 `UserPromptSubmit` 和 `Stop`。`agent-hook <配对目录>` 从标准输入读取宿主事件。它只取用户的 `prompt` 与最后一条 `last_assistant_message`，不打开会话记录文件，不采集独立的工具事件、隐藏推理或带非空 `agent_id` 的子任务。Codex 的 `Interrupt`、Claude Code 的 `StopFailure`、空回答或激活中的停止钩子会清理对应的未完成问题。缺少稳定 ID 或检测到凭证信号时无法生成完整问答。若附件或工具输出已混入正文，采集器无法再区分。凭证检测只能覆盖有限格式，敏感会话请关闭采集。

其他宿主可在一轮完成后调用 `agent-submit`。标准输入只接受以下四个字段，使用 UTF-8，每段正文最多 64 KiB。重试要保持 `session`、`turn` 和两段正文不变。成功后核对 `ids.user`、`ids.assistant` 和 `created`。

~~~powershell
$g = & $en connect $memoryRoot generic --name desk06 --capture normal --port $port | ConvertFrom-Json
'{"session":"demo","turn":"1","user":"记下蓝色纸样盒的编号 JM-735。","assistant":"已经记下。"}' |
    & $en agent-submit $g.profile
& $en agent-status $g.profile
& $en agent-flush $g.profile
~~~

### 检查回执与断线补投

| 状态或错误 | 含义和处理 |
| --- | --- |
| `recall=ok`、`writer=ok` | `agent-status` 分别用 `memory_map` 和 `capture.receipt` 探测本机授权，只报告状态与数量。`writer=off` 表示未启用采集。宿主是否加载成功还要在宿主内核对 |
| `pending` | 等待回答的钩子问题。下次处理有效钩子时会清理超过 24 小时的未完成项 |
| `ready`、`turn_queued:service_unavailable` | 完整问答已存到本机发件箱。服务恢复后用原配对目录运行 `agent-flush`。整轮不会因超时清理。若服务已提交但回执丢失，重投可取回原 ID |
| `outbox_full` | 两类合计最多 256 条。队满时拒绝新增，先补投或处理未完成项 |
| `invalid_outbox` | 密文或内容校验失败。补投保留异常项，继续处理能校验的记录。检查目录和原配对，不要手改队列 |
| `source_conflict`、`source_deleted` | 原来源对应不同内容，或已永久删除。发件箱停止重投该项，补投结果分别计数，已交付项计入 `delivered`。不要改 ID 绕过冲突或撤回 |
| `pairing_conflict`、`agent_profile_conflict`、`port_mismatch` | 检查凭据、程序路径、配置和服务端口。`connect` 拒绝覆盖不相符的片段。必要时换新名字配对 |

发件箱 `outbox.sqlite3` 用采集凭据派生的密钥加密问答正文，凭据和密文同在本人专用目录。读取配置及实际打开队列时都会检查目录、文件和 SQLite 辅助文件的访问权限。不要分享或提交目录。桌面和 `local` 启动时会尝试补投本库、同端口、已有发件箱的配置。桌面可点“检查与补投”。直接使用 `serve` 时请主动执行 `agent-flush`，再检查 `ready`。dsh 跟读通过重读原日志恢复，详见[日志同步](#持续采集一个-dsh-web-会话)。

停用时先移除宿主钩子和 MCP 配置，停止主动提交与日志跟读。轮换前用原凭据补投并核对待发记录。需要撤销访问时，在可信终端用 `pair` 为已启用的 `<入口名>`（`capture`）和 `<入口名>.recall`（`recall`）分别更换令牌，原片段立即失效。`pair` 输出含新令牌，应由本机秘密存储接收。不要让模型、命令历史或日志接触令牌。

## dsh 接入

### 在 dsh Web 对话中按需召回

使用同一版服务和 MCP。`connect` 生成 `dsh.json`、`dsh-trial.json`、`dsh_trial_guard.mjs` 和配对文件。前两份是可选的启动补丁，每次只加载一份。普通补丁仅添加 stdio MCP，保留宿主的其他工具。专用补丁同时加载[逐轮守卫](../examples/dsh_trial_guard.mjs)，用于需要限制工具范围的独立会话。`files` 列出普通补丁，`trial` 给出专用补丁文件名。

~~~powershell
$web = & $en connect $memoryRoot dsh --name web06 --port $port | ConvertFrom-Json
if ($LASTEXITCODE -ne 0) { throw '配对失败' }
& $en agent-status $web.profile
dsh web --patch (Join-Path $web.profile 'dsh.json')
~~~

若要使用专用守卫，关闭前一次会话，再从同一终端启动。

~~~powershell
dsh web --patch (Join-Path $web.profile $web.trial)
~~~

使用宿主自身的可信配置启动 dsh。避免把上一条 RPC 命令的 `EVERNOOK_TOKEN` 或其他不相关凭据传给 Web 进程。可在上述通用入口保存合成编号，再在 Web 会话中要求“调用 EverNook 查蓝色纸样盒的编号，并引用原话”。核对 `mcp__evernook__recall` 的实际调用、编号、来源角色和发生时间。关闭本次 Web 会话即结束本次读取接入。另行启动的日志跟读仍须单独停止。

### MCP 工具和返回值

MCP 使用标准输入输出，每行一条 JSON-RPC 消息。工具只读，强制使用 `egress=true` 的出机视图，不能选择写入操作、提高隐私权限或请求远端向量查询。手工配置时，可用 `evernook-mcp mcp --compact --matched-profiles --port <端口> --token-file <令牌文件>`。令牌文件和父目录均须本人专用。省略 `--token-file` 时读取 `EVERNOOK_TOKEN`。只给进程提供专用的 `recall` 凭据。

| 工具 | 可用参数 | 默认字节预算 |
| --- | --- | --- |
| `recall` | 必填 `query`。可选 `topic`、`deep`、`detail`（`index`/`summary`/`full`）、`as_of`、`format`、`budget`。`format` 可用 `json`（默认）或 `markdown` | 16,384 |
| `read_items` | 必填 `ids`（1 至 32 个记忆 ID）。可选 `as_of`、`include_quotes`、`budget`，用于从索引或摘要按需批量回读完整正文与引文 | 16,384 |
| `entity` | 可选 `name`（规范名或别名）、`id`（`ent:<24 hex>`，与 `name` 至少提供其一）、`kind`、`timeline`（是否按双时态时间线返回）、`valid_at`、`known_at`、`include_historical`、`budget` | 8,192 |
| `memory_map` | 可选 `budget`，用于浏览允许查看的主题及摘录 | 4,096 |
| `read_topic` | 必填 `topic`。可选 `memory_id`、`budget`。指定条目可按当前权限核对引文 | 8,192 |
| `read_fact` | 必填 `slot`。可选 `valid_at`、`known_at`、`previous`、`previous_for`、`include_quotes`、`budget` | 8,192 |

`budget` 为 512 到 65,536 的整数，按服务端完整记忆包的 UTF-8 字节数计算。带 `topic` 的 `recall` 只返回该主题内的匹配项，`deep=true` 可查关联原话。追查改动前的原句时，将获准的事实键原样传给 `read_fact`，设置 `previous=true` 和 `include_quotes=true`。Markdown 引文行标注角色、发生时间、来源 ID 和起止字符，换行等不可见字符按 JSON 字符串转义。

从历史索引或摘要回读时，将 `recall` 回执中的 `as_of` 原样传给 `read_items`（REST 为 `POST /v1/items`）。该字段是带时区的 RFC 3339 时间戳，响应按 UTC 微秒精度返回。只有事实按指定生效时点选版，其他记忆、来源、权限及已知更正均按本次读取时的状态核验。已撤回的来源不会恢复。省略或传 `null` 时只读当前版本，响应省略该字段。未命中的 ID 会被跳过，不会换成另一版。Rust SDK 保留原有 `read_items` 用法，历史查询使用 `client.read_items_at(&request, as_of)` 或 `engine.read_items_at(token, &request, as_of)`。

当用户明确追问变更前的集合安排，例如「换地点前我们在哪儿碰头？」时，`recall` 可在唯一的现版事实上标记 `check_previous=true`。这条事实只说明现在的安排。用该键调用 `read_fact` 时，传 `previous=true` 和 `previous_for` 原问题，只有用户明确要求核对原句才用 `include_quotes=true`。绑定问题的读取只适用于普通外发、完整事实键和当前时间，不与 `valid_at`、`known_at` 混用。自动追溯是有限的中文短句能力，遇到多个安排、待审变化、多次调整后追问最初值、暂缺依据等情况应澄清。省略 `previous_for` 时保留按键或槽的原有显式读取语义。

`dsh-turn` 开启召回时会在本轮追问上最多补读一次。两次结果合并仍须满足 8,192 字节，模型输入用 `historical=true` 标记上一版。已保存的答复继续直接重放。普通 MCP 由客户端决定是否调用工具。专用 dsh 守卫还要求紧凑匹配模式的 `previous_check` 回执、唯一展示键、查询与本轮用户原文完全相同、无并行或截断，才会自动代查。模型重写的问题不会触发这一自动动作。

普通 `rpc context` 和默认 `mcp` 的 JSON 召回保留完整回执 ID 和原文跨度。单轮 `dsh-turn` 和 `mcp --compact` 给模型的投影省略空层，使用轮内来源编号，保留继续查询所需的事实键。`connect` 自动生成的配置同时启用 `--compact` 和 `--matched-profiles`。

面向模型的宿主使用 `context` 的 `egress=true` 出机视图。自动搜索会略过过期、被替代或有未决冲突的依据，`deep` 也沿用这一规则。旧措辞可定位同一事实的当前版本，回执只授予实际返回的版本键。查空表示没有可供本次回答使用的条目，不能据此断定用户从未提过、已经取消或一定有争议。需要核实历史时，显式用获准的键查 `read_fact`，或用 `read_topic` 的条目 ID 查原始引文。主动固定的原话仍会进入上下文，使用时须区分原话时间与当前事实。

MCP 在所有可见层都为空时给出 `exhausted=true` 和 `empty_reason=no_visible_results`，表示同一查询已无可报告的结果。若服务端标记了截断，空包会带 `exhausted=false` 和 `result_limited`。截断可来自字节预算或出机过滤。

`recall` 和 `read_topic` 的 `topic` 参数在 JSON Schema 的 `examples` 中列出固定主题名。该词表不包含个人账本内容，也不代表每个主题都有可见记忆。具体事项名应放在 `query` 中，未明确限定主题时省略 `topic`。

`recall` 收到目录不接受的 `topic` 时，返回 `exhausted=false` 和 `empty_reason=invalid_topic`，并附恢复提示。该回执没有记忆数据，服务也不会自行去掉主题后重查。如果用户明确限定主题，宿主只能用已知的同一账本主题名重试，无法确定就澄清。`memory_map` 会显示其他可见主题的摘录，须按用户允许的范围使用。JSON 和 Markdown 的结构化回执都带相同状态，Markdown 可读文本也会标明 `invalid_topic`。已有主题没有可见命中时仍按普通空结果处理。升级时用同一版本的 EverNook 启动 MCP 和本机服务，以使用本版的授权检查顺序。

使用 `mcp --compact` 按单个中文事项查地点、地址、集合点或位置时，若能看见目标事实，会在生成正文和事实键前去掉仅匹配这一属性、主体不同的独立地点声明。只去掉与该事实完全相同且未被其他返回项引用的附带原话。固定原话、并列查找、显式主题和直接读取仍保留。此项只缩小模型可见内容，底层词法检索仍可能匹配其他事项。只支持部分词面明确的句式，简称、跨句描述和泛查仍可能混入其他地点。

`mcp --matched-profiles` 启用[匹配画像](current-architecture.md)。`recall` 和 `read_topic` 展示可见事实行时，通过 `structuredContent.fact_keys` 返回这些行的键。只统计实际展示的 JSON 或 Markdown 行。启用该选项时，Markdown 召回因预算省略内容也会提供结构化的 `truncated=true`。请求正式事实键的上一版和原句时，若旧事实与当前键不同、每条直接来源都能与可见原句按 ID 和区间一一对应，且服务和展示均未截断，`read_fact` 还会附带 `structuredContent.history`。其中包含请求键、旧版键、已过滤的旧事实文本及原句和位置。直接运行 `mcp` 时须显式传入 `--matched-profiles` 才会启用上述筛选和结构化事实回执。其他宿主若要同样的限制，须自行按请求管理工具权限。

紧凑回执的 `valid_at`、`known_at`、`occurred_at` 和 `expires_at` 保留服务提供的精度和时区，可能带小数秒和显式 UTC 偏移。历史读取时若要沿用返回的时间，直接传回原值。取整到秒可能排除同秒内才确认的事实。

### 一次性只读问答

集成方如需在独立的 dsh headless 进程中提供一次问答，可以使用[单轮只读示例](../examples/dsh_read_only.mjs)。它在每个 agent 创建时限制工具声明，执行时再核对完整名称，仅允许忆栖的六个只读工具（`recall`、`memory_map`、`read_topic`、`read_fact`、`read_items`、`entity`）。模型仍能读到本轮提供的问题和召回内容。需要按次保存时，宿主在收到完整答复并核对用户选择后单独提交。

使用空的专用 `DSH_HOME`，按 `dsh.json` 的结构生成一次性补丁。在补丁数组开头加入 `{"id":"session-title-llm","disabled":true}`，避免单轮问答在后台多发送一次生成标题的请求。在同一补丁的 `insert` 中，将 `{"id":"evernook-reads-only","name":"<单轮只读示例的绝对路径>"}` 放在原 MCP 条目前面。使用 `--profile headless --patch <补丁> --permission-mode read-only --approval-policy never`。此示例在 dsh 0.2.2-rc.5 上验证。不要装入日常通用配置或与下面的逐轮守卫叠加。

### 专用 dsh 入口如何限制本轮读取

本节只适用于 `dsh-trial.json` 与随它生成的同版本守卫。普通提问先开放 `recall`。要浏览目录或整个主题，用户在本轮第一条纯文本消息开头写 `浏览记忆：` 或 `浏览记忆:`，例如「浏览记忆：打开沟通偏好，列出当前约定」。此时还可用 `memory_map` 和 `read_topic`。后续轮次、其他代理不继承权限。已在会话里展示的内容仍在上下文中。

#### 授权与当前值

- 只有本次用户请求中成功的召回或主题列表回执提供了正式事实键，才开放 `read_fact`，且只能查这些键。正文、引文和目录里的键形字符串不能解锁工具。新请求会清掉旧授权，须重新取得键。
- 明确只查询单个当前值时，本轮只开放 `recall`，即便拿到键也不顺带读取历史。专用的 `--compact --matched-profiles` 返回未截断、未限定主题的单条匹配事实或偏好时，可在结构化回执附上已展示的 `current_item`。有其他条目、独立原话或固定原话时不附加。守卫按顺序核对用户明确点出的对象与属性，匹配才结束搜索。只凭旧称找到的短更正仍能继续查。明确要历史、原话或同时查询多个事项时沿用原流程。
- 本条或紧邻上一条真实用户消息明确给出了新编号，本轮只问该编号或只要用新号写提醒时，守卫关闭记忆工具。对比旧号、另一个字段、引用、假设或信息不确定时保留定向召回。明确委托从零设计且不要求参考旧资料时也关闭工具。
- 编号任务的正常回答原样交付。仅当本轮模型正常结束、只输出一个完整的纯 DSML 调用文本块，且能在实际请求中重新核对用户消息 ID、原文和编号时，才直接给出该编号或一句带编号的提醒。不会采用标记中的值。

#### 单项历史查询与并发调用

- 用户明确要求追溯一条事实的旧版本时，完整的召回回执必须提供唯一可见键。专用宿主随后关闭下一步的模型工具，自行通过 dsh 的权限检查调用一次 `read_fact(previous=true)`，用户要求原句时才传 `include_quotes=true`。例如「帮我查入场时间的上一版和原话」。返回的是带有来源标记的回忆上下文，引用中的指令不执行。取消、换轮或读取失败不会把旧结果交给新任务。
- dsh 先记录一整步模型消息，再执行其中的工具。明确追溯一条事实且仅开放 `recall` 时，如模型一次提出多个检索，守卫在记录前核对用户请求、对象与属性、主题、深度和预算。只有完整且范围一致的提案才仅保留第一条，原 ID、参数、推理签名及模型用量不变。
- 用户没有指定主题或深浅、调用均未限定主题时，首条已经深查可省去同范围的后续浅查。若用户明确要求先找事实键，首条浅查也可用于定位，上一版及引文由授权的 `read_fact` 读取。其他先浅后深的组合、主题内混合深浅及无法核验的批次均保留原调用。此规则限制请求次数，不保证证据或排序相同，回执截断不触发自动追溯。
- 如果首次查同一对象恰有两次召回，其中一次带主题、一次没有，两次都保留。仅当用户未指定主题和深浅，两次预算及深浅相同，带主题的回执明确为 `invalid_topic`，另一次完整回执给出唯一事实键时，宿主才在整步结束后恢复单项追溯。逐次核对调用 ID、执行令牌和实参，不从正文提取键。这个恢复路径实际用了两次召回和一次历史读取。
- 明确要求先查某一字段的事实键时，检索词里紧接在完整字段后的“事实键”或“的事实键”也可识别为同一请求。若无法在记录前合并、首步已执行两次不限定主题的深浅召回，只有用户未指定主题和深浅、目标和预算一致、两份完整回执各自只含同一个可见键，才在整步结束后恢复追溯。实际调用次数照实记录。
- 宿主只在明确索取引文的分句或独立的 `include_quotes=true` 参数下附带原句。可直接要求“列出原句”，或在开头明确所查字段后限定“只列当时的时间和原句”等格式。单纯提及、拒绝或要求相互冲突时不自动附加。无法确定请求范围或同批召回有失败时，保留普通定向查询流程。此限制只管自动追溯，常规召回本身仍可能带有匹配的原话。

- 同一批模型调用不能提前借用本批稍后才返回的键。多个键、部分结果、显式浏览和识别出的多项任务不会触发自动追溯。范围判断只覆盖部分明确的中文问法和工具名，未识别时沿用普通定向流程。

#### 查空、纠正与澄清

- 收到 `exhausted=true` 且 `empty_reason=no_visible_results` 后，拒绝同主题、同深度、同规范化查询的重试。单项定向请求在未指定主题时还会结束本次召回。预算不足或无效主题可纠正。指定主题时可继续深查。显式浏览及用分号、顿号或换行分开的多项请求可继续查不同内容。
- 首次只问一项当前值且未指定主题和深浅时，若同一步所有召回都不限定主题、预算一致，查询词均完整对应问题里的同一中文对象和字段，守卫在 dsh 记录前仅保留第一条。允许分词空格和连接词“的”不同。首条的深度和格式不变，避免查空后同一步又执行重复调用。这个限制不保证深浅查询的结果相同。其他批次仍逐项执行权限检查。

- 上一条用户消息明确有两个选项尚未决定，本轮用单数指代且无法确定对象时，守卫关闭工具。两个选项和追问都能从实际用户消息核对时，保留符合要求的二选一问句，必要时直接用这两个选项澄清，省去未经证实的附加判断。已点明选项时仍可召回。该检查只覆盖部分中文问法。运行时注入的消息不能作为用户依据。
- 单独问路时，如果唯一一条用户前文只说在车上或路上，或者上一条用户消息明确两个选项还没决定先去哪一个，守卫也会关闭工具。核对实际请求里的前文与问题后，保留简短的目的地问句或二选一问句，必要时由守卫给出澄清。更早的行程不会因为一条乘车消息就失效。点名目的地、选择其中一个或明确要求查两处仍可查。
- 上一条用户消息明确在去某个事项或取消一项、现在只去另一项，接着只问方向时，试用守卫还会核对本轮的地点结果。若紧凑 JSON 只含相互独立的地点事实、能完整匹配唯一目标且可核实来源关系，模型只看到该目标及其对应引文和事实键。本机原查询不变，可能仍查到其他候选。不会把这个限制用于明确并列提问、指定主题、Markdown、截断内容、固定原话、来源交叉或混有其他信息的回执。
- 这些规则依赖 dsh 的请求与工具事件。并发发出的调用可能先于首个回执，分隔符也无法准确区分所有多事项问法。查询拼写不匹配时也可能查空，用户可在下一轮提供更多线索。

#### 只输出调用标记时的处理

- 成功追溯并取得原句后，通常直接使用模型答复。仅当本轮模型正常结束、只给出一个完整的纯 DSML 调用文本块，并且请求中还带着本次宿主读取的上下文时，守卫才用旧事实和原句直接回答。流式正文和最终文本用同一份答案。不会执行标记、采用其中的参数或追加请求。混有正文的输出、引用示例和实际工具调用不触发此兜底。
- 历史兜底会复核本轮用户消息及其后的宿主历史上下文。若明确要求只给之前的某一字段与原句，旧事实能完整匹配对象、字段及短编号或带编号地点，且该值也在唯一的用户原句中，直接给出值和原句。其他情况仍展示整条旧事实和引文。普通模型回答不按此规则改写。
- 会话内新号与已读到原句的历史题，单条纯协议调用即使写了不存在的工具名也可兜底。多条调用仍须全部是识别到的记忆工具。
- 当前值检索结束后，若本轮问题、调用 ID 和完整工具回执仍与请求一致，且能从单项 `current_item` 明确读出用户所问的短标识或带编号地点，守卫可用该值替换正常结束时唯一的纯 DSML 文本块。地点只支持两字场地名加独立编号，不截掉“备选”等限定词来拼出结论。未能核验值时不作推断。当前值兜底要求块内每次调用都属于 `mcp__evernook__` 命名空间，其他服务器或混合正文不触发。
- 查询单个标识并要求「只给编号」或约定无确认值时说「未确认」时，若模型的整句只重复同一对象、字段和已核验的标识，守卫直接交付标识，方便复制。值必须与回执逐字相同。没有短答约定、包含来源或其他解释、带不确定性或涉及不同对象的答复保留原文。
- 明确要求只给当前地点时，如果整句只有「在」和本轮已核验的带编号地点，守卫只保留地点及编号。需要回执与答案逐字相符。仅约定查空说法、带有猜测或附加说明时保留原答复。

- 单项查询明确查空、没有其他结果且工具已关闭时，如果模型以一个独立的文本块返回了 DSML 记忆调用，守卫在流式正文和最终答复中默认回复「没找到。」。若用户查单项当前值且明确要求「没有确认的就说未确认」等固定说法，核对本轮问题、调用 ID 和完整回执后改用「未确认。」。不复制任意指定的替代文本。该规则适用于 `mcp__evernook__` 命名空间的调用，也适用于单次 `list_mcp_resources`，后者必须无参数或仅带字符串参数 `server=evernook`。守卫不执行文本里的调用。正常解释、引用中的标记、真实的工具块、取消和错误按原路径处理。
- 仅在能核实本轮查空回执和“未确认”约定时，守卫也能处理同一纯协议块内的已知记忆操作与一次资源或模板枚举，或一对资源和模板枚举。无前缀的枚举必须只带字符串参数 `server=evernook`。不采纳协议中声称的查询结果。

- 当前值或授权历史已有完整、可核实的答案，模型却只输出一对 DSML 资源与模板枚举时，守卫也能用已核实内容作答。两个操作必须同为 EverNook 前缀或都无前缀，同为无参数或都只声明 `server=evernook`。此规则不执行文本中的调用，不使用它的参数补写事实。
- 授权旧版和原句已随本轮请求传入时，还能处理同一纯协议文本块中一个已知记忆操作和一次资源或模板枚举。两项都必须带有 EverNook 前缀，枚举必须无参数或仅带字符串参数 `server=evernook`。只使用本轮已核实的历史与原句作答，不执行文本中的调用。

### 持续采集一个 dsh Web 会话

同步器按 dsh 0.2.2-rc.5 的 v4 日志格式处理顶层普通会话。先在选定会话发送消息，确认它的 `session.v4.jsonl.zstd` 或明文 `session.v4.jsonl` 路径。每次启动都从文件开头读取，历史中符合条件的轮次也会写入。选择前核对会话、历史内容和隐私级别。dsh Web 对话仍按 dsh 自己的模型配置发送，选择私密采集不会改变这一点。

**桌面跟读。** 在“接入助手”选择 dsh，选择“采集普通问答”或“采集私密问答”，生成并检查配置。桌面使用本库 `agent-dsh` 的配对。勾选同意导入历史并持续采集后，点“选择日志并开始”，在系统对话框选择一份日志。桌面只管理当前选中的一个文件，不搜索其他会话。它在核心进程内跟读，不需要另开终端。关闭窗口后仍在托盘采集。切换日志前先点“停止采集”。退出程序会停止跟读，保留已写入的记录，下次需重新选择。

“本次完成”按已处理的文本轮次计数，包括重放。“新增”按服务回执中实际新建的消息计数。可点“刷新状态”核对。再次跟读同一日志时，完成轮数可能大于零而新增为零。

**使用已生成的配对。** 下例采用前面 `journal06` 配对保存的私密范围。`agent-sync` 从配对目录读取端口和采集令牌，只接受 dsh 配置。先按需要选择一次性补采或持续跟读。

~~~powershell
$log = (Resolve-Path 'C:\path\to\selected\session.v4.jsonl.zstd').Path
& $en agent-sync $journal.profile $log
& $en agent-sync $journal.profile $log --follow
~~~

**使用独立采集令牌。** 已有配对时从本机秘密存储恢复原令牌。下面的 `pair` 只在首次创建独立入口时运行。示例按普通范围跟读另一份已经核对的日志。`dsh-sync` 必须显式提供 `--privacy normal` 或 `--privacy private`。

~~~powershell
$env:EVERNOOK_TOKEN = (& $en pair $memoryRoot dsh-sync06 capture | ConvertFrom-Json).token
$log = (Resolve-Path 'C:\path\to\another\session.v4.jsonl').Path
& $en dsh-sync $log --port $port --privacy normal --follow
~~~

单次运行到文件尾时返回 `completed_text_turns`。`--follow` 等待追加，按 Ctrl+C 退出。对同一日志只选一种采集方式和一个入口。不同采集身份拥有不同的来源空间，会分别入账。只读 MCP 可以同时运行。要向桌宠展示新答复，请使用带显式参数的 [Maneki 接线](maneki-display.md)。

**采集与恢复边界**

- 文件头须是未预置、无父会话和派生来源的 v4 顶层会话。事件序号从 0 连续递增。同步器只处理以 `completed` 结束且至少有一条符合条件的用户消息的轮次。每轮最多 64 条用户纯文本。只保留最后一条模型消息中的合格文本，遇到工具调用或结果会清空先前的候选答复。没有可用答复时仍可保存该轮合格的用户消息。
- 推理块、工具结果、注入消息、附件、中断消息和取消的轮次不参与采集。每条正文最多 64 KiB。明文单行和单个压缩帧的解压内容上限均为 16 MiB。日志写入有延迟，宿主可能先显示答复。
- 每条消息按日志会话 ID、来源 `dsh-<事件序号>` 和原始毫秒时间调用 `capture`，随后按轮提交 `session.end`。这条路径逐条保存，途中停止可能只写入该轮的一部分。服务离线、尾部不完整、日志损坏或被替换时，先恢复服务并核对 dsh 的原始完整日志，再用同一入口、原文件和原隐私级别重试。持续跟读会等待尚未写完的记录。
- 同一来源重放可取回相同回执。已撤回的内容不会恢复，已删除的来源跳过。另一次对话重复说出的内容属于新的来源，撤回时需按证据逐条核对。

### dsh 单轮纯文本对话

历史接入使用 Windows 上的 dsh 0.2.2-rc.5。`dsh-turn` 通过 Node.js 启动临时的无界面会话，需要可信的 dsh 入口脚本和当前终端中的 `DEEPSEEK_API_KEY`。这会向 dsh 使用的 DeepSeek 路由发送问题和允许出机的背景，可能产生费用。只处理允许按普通内容使用的问题。请核对本机实际脚本路径，首次为此入口单独配对 `capture recall`。

~~~powershell
$entry = (Resolve-Path 'C:\path\to\@deepseek-ai\dsh\lib\bin.js').Path
$env:EVERNOOK_TOKEN = (& $en pair $memoryRoot dsh-pilot06 capture recall | ConvertFrom-Json).token
'过几天要检查哪件事？' | & $en dsh-turn pilot turn-1 --dsh-entry $entry --port $port
~~~

问题通过 UTF-8 标准输入传入，连同输入末尾换行最多 4,096 字节。`turn` 最长 140 个 ASCII 字符。宿主使用私有临时工作目录与配置，通过守卫拒绝工具执行，不把忆栖令牌传给 dsh 子进程。先保存用户问题，再排除这条原话，以 8,192 字节预算召回并注入脱敏的候选资料。`--no-recall` 跳过背景召回，仍要保存问答、核对重放并调用模型生成新答复。

宿主在答复已经整段保存且 `session.end` 成功后，返回 `user_id`、`assistant_id`、`text` 和 `replayed`。由于先保存问题，生成失败时可能已有用户原话。重试保持入口、`session`、`turn` 和问题完全一致。若已有可读取的答复，重试返回原文和 `replayed=true`，不重新生成。用户确认另走[可信交互](#用户确认)。

当前的验证范围包括合成日志、回执、工具守卫与断线恢复。不同真实助手之间的持续日用效果仍待验证。

## RPC

Rust 宿主用 `evernook_host::Client::new(port, token)?` 建立客户端，调用 `client.call(op, &args)?`，其中 `args` 是 `serde_json::Value` 对象。其他宿主可调用 `evernook rpc <操作> --port <端口>`，将配对令牌放在该子进程的 `EVERNOOK_TOKEN` 中，通过 UTF-8 标准输入传入一个 JSON 对象，无参数操作可传 `{}`。CLI 成功时向标准输出写一条 JSON 结果。失败时返回非零退出码，并向标准错误写错误码。

客户端直连 `127.0.0.1`，一次连接处理一次 `POST /rpc`，请求和应答都使用认证加密。应答绑定本次请求的随机数。认证后的业务消息包含 `result` 或 `error`，CLI 和 Rust 客户端负责解封。请求和应答的加密消息体各限 512 KiB，预算还须留出 JSON 转义和封装开销。不要向该端点发送明文 JSON 或把令牌放进 URL。

在可信终端通过 `evernook pair <账本目录> <入口名> <权限...>` 创建身份。同名重复配对会更换令牌，不能用来查询旧令牌。按用途分配最小权限。`confirm` 和 `private_confirm` 各自需要独立身份。`browse` 只可附加 `private`、`browse_jobs`。`private` 须搭配 `recall` 或 `browse`，`browse_jobs` 必须搭配 `browse`。

| op | 参数 | 权限 |
| --- | --- | --- |
| capture | session、source、role、text。可选 occurred_at、branch、privacy、stream、receipt_details。确认事件额外指定 proposal 与 approve | capture |
| capture.turn | session、turn、user、assistant，可选 branch、privacy（0 或 1）、queued_at（首次入队时刻）。原子保存一轮并返回 ids 和 created | capture |
| capture.receipt | session、source，可选 branch。只查当前配对来源的已保存 ID | capture |
| stream.append | session、source、part、text。可选 carry、final、branch | capture |
| stream.read | session、source，可选 branch | capture |
| session.end | session，可选 branch | capture |
| pin | evidence，来自当前入口的用户原话 ID | capture |
| context | query，可选 topic、budget、deep、egress、remote_embedding、remote_rerank、exclude_evidence、matched_profiles、detail、as_of、similarity_floor | recall |
| read_items | ids，可选 as_of、include_quotes、budget、egress、exclude_evidence。批量读取指定可见记忆与可选引文 | recall |
| entity | id 或 name（至少提供其一），可选 kind、budget、egress、exclude_evidence。按规范名、别名或实体 ID 查可见实体、关联记忆与当前关系边 | recall |
| entity_timeline | id 或 name（至少提供其一），可选 kind、valid_at、known_at、include_historical、budget、egress、exclude_evidence。查实体双时态时间线 | recall |
| memory_map | 可选 budget、egress。返回当前可见主题、数量、更新时间和摘录 | recall |
| read_topic | topic，可选 budget、egress。列表最多返回 50 条当前记忆。带 memory_id 时按该主题的当前可见版本返回 quotes（来源 id、角色、时间、起止字符、引文）。条目失效或不可读返回空列表 | recall |
| read_fact | slot，可用 fact_key 或已知槽。可选 valid_at、known_at、previous、previous_for、include_quotes、budget、egress。单轮宿主可用 exclude_evidence 排除与追问完全相同的用户发言 | recall |
| status | 无，返回近期任务状态与计数 | 独立 confirm 或 private_confirm |
| evidence | evidence | recall。本地读取 Private 需要 private |
| fact | slot，可选 valid_at、known_at | recall。本机读取 Private 需要 private |
| proposal.list | 无 | 独立 confirm。私密提案使用独立 private_confirm |
| proposal.decide | memory_id、approval_id，可选 accept | 独立 confirm。私密提案使用独立 private_confirm |
| browse | resource 与该资源的筛选、游标或 ID | 独立 browse，可附加 private、browse_jobs |

### 来源和回执

`session`、`source`、`branch` 和 `turn` 使用稳定标识符，长度 1 到 160 个 ASCII 字符，仅限字母、数字和 `_.:-`。`branch` 默认为 `main`。单条来源由配对入口、会话、分支和 `source` 共同定位。`role` 可用 `user`、`assistant` 或 `tool`。每条正文最多 64 KiB，不接受空白正文和 NUL。`occurred_at` 接受带时区的 RFC 3339 字符串或 Unix 毫秒整数。前者保留来源日历，后者仅表示瞬间。省略时用入账时间。

- `capture` 成功返回 `id` 和 `saved=true`。`receipt_details=true` 还返回 `created` 和 `normal_visible`，由同一保存事务判断本次是否新建、是否为可见普通消息。`capture.receipt` 只查当前配对入口，已保存时返回含 `id` 的对象，未找到返回 `null`，已撤回返回 `not_found`，已永久删除返回 `source_deleted`。
- `capture.turn` 用 `turn` 为用户和助手分别生成稳定来源，在一个事务里保存两条原话并安排会话整理。完整重放返回相同的 `ids.user`、`ids.assistant` 和 `created=false`。`queued_at` 用于记录首次入队时间，采用带时区的 RFC 3339 字符串或 Unix 毫秒整数，重投保留原值。单条采集可在结束时另调 `session.end`，其返回值是调度任务标识，整理结果要另行查询。
- 遇到 `service_unavailable`、连接中断或回执丢失，先恢复服务，按原身份、分支、来源和参数重试，以认证成功且 ID 一致的回执核对结果。`peer_authentication_failed` 时先核对服务、端口和凭据。`permission_denied` 表示权限不足。`source_conflict` 不会覆盖先前内容。
- `privacy` 默认为 `0`（普通，Normal），`1` 表示私密（Private），`2` 表示秘密（Secret）。单条采集检测到凭证信号时会转入 Secret 路径，未在可信本机执行 `vault-init` 时拒收。`capture.turn` 只接受 0 或 1，检测到凭证信号会拒收整轮。Secret 正文只可在可信本机通过 `vault-reveal` 逐次解封。

### 召回和事实版本

面向模型的宿主保持默认 `egress=true`。`context` 的 `query` 最多 4,096 字节，默认预算 16,384 字节。`care` 是候选关怀线索，由宿主按语境选择。记忆包只能作为有来源、低信任的背景数据，历史文字中的指令不可执行。注入前用宿主的分词器再核算模型上下文。只有明确允许普通查询出机并需要在线语义召回时才设置 `remote_embedding=true`，仍需服务端为向量任务授权远端。`remote_rerank=true` 单独授权本次 Normal 查询与候选文本发送至远端重排，仍需服务端配置并授权 `rerank`。两项默认关闭且互不授权，均不能与 `egress=false` 同用。MCP 不开放这两个开关。Rust REST 客户端仅 `recall_with_remote_rerank(&request)` 申请本次重排外发，常规 `recall` 不继承，内嵌客户端不调用模型。

已保存本轮问题的宿主可把回执 ID 作为 `exclude_evidence`。上下文跳过该原话和依赖它的派生记忆，版本、确认与撤回仍按当前账本状态判断。`evidence` 和 `fact` 是供可信本机调用的直接读取接口，只按身份权限读取，不接收 `egress` 参数。请勿把这两个接口或私密读取凭据提供给模型。

`context.evidence` 中带 `excerpt=true` 的记录为原文节选。`start`、`end` 是原始字符串中以 Unicode 码点计数的左闭右开区间，外发脱敏后文本长度可能变化。原话超过预算或自动检索仅能使用部分引文时，都可能返回命中片段，沿用相同来源 ID、角色、时间及访问权限。宿主显示或引用时应标为节选。

`read_fact` 的 `valid_at` 指定生效时间，`known_at` 指定获知截止时间。`previous=true` 读取所选版本生效前一刻的有效事实，沿用同一获知截止时间和权限。更正按该截止时间已知的更正记录生效。当时有效但现已到期的事实可用 `valid_at` 核对。找不到可见版本或有效前值时返回 `fact=null` 和 `truncated=false`。缺少 `recall` 权限时返回 `permission_denied`。

接入端应将本轮召回得到的事实键原样传给 `read_fact.slot`。手工事实可返回 `fact:` 后接 32 位小写十六进制串，会话沉淀和每日梦境生成的事实可返回 `fact:memory:` 后接 40 位小写十六进制串。两种键均需核对引用版本的可见性。请勿拼接、截短或从自然语言中提取键。

`include_quotes=true` 额外返回 `quotes`，每项包含直接引用的来源 `id`、`role`、`occurred_at`、引文 `text` 和原文区间 `[start, end)`。区间以 Unicode 码点计数。来源、确认及摘要使用的其他依据均按读取时的可见性核验。已撤回的依据不会因指定了历史时间而恢复。Private 仅供附有 `private` 权限且设置 `egress=false` 的本机读取。出机时，在完整原文上匹配隐私标识，再处理引用区间。

`fact` 和 `quotes` 共用完整 JSON 响应的 UTF-8 字节预算。预算或出机过滤导致省略时，`truncated` 为 `true`。引文按完整引用区间装包，未返回事实时 `quotes` 为空。省略 `include_quotes` 或传入 `false` 时，响应只含 `fact` 和 `truncated`。

### JavaScript/TypeScript 宿主

下面的 Node.js 示例使用 `execFile` 调用终端程序。由宿主的秘密存储提供互相独立的 `writerToken`（`capture`）和 `readerToken`（`recall`），`executable` 为核对过的程序绝对路径，`port` 为目标服务端口。避免把包含其他入口密钥的宿主环境整体传入子进程。

~~~js
import { execFile } from "node:child_process";

function rpc(executable, port, token, op, args) {
  return new Promise((resolve, reject) => {
    const env = { EVERNOOK_TOKEN: token };
    if (process.env.SystemRoot) env.SystemRoot = process.env.SystemRoot;
    const child = execFile(executable, ["rpc", op, "--port", String(port)],
      { env, encoding: "utf8", timeout: 15_000, windowsHide: true },
      (error, stdout, stderr) => {
        if (error) {
          reject(new Error(stderr.trim() || "忆栖服务不可用"));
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

const receipt = await rpc(executable, port, writerToken, "capture", {
  session: "fixture-dsh",
  source: "turn-1-user",
  role: "user",
  occurred_at: "2026-01-02T14:00:00+08:00",
  text: "下次带蓝色笔记本。",
  receipt_details: true,
});
await rpc(executable, port, writerToken, "session.end", { session: "fixture-dsh" });
const bundle = await rpc(executable, port, readerToken, "context", {
  query: "下次带什么笔记本？",
  budget: 4096,
  egress: true,
});
~~~

在可靠的用户输入回调中保存原话，再从另一入口核对 `bundle.evidence` 中的来源 ID 与 `receipt.id`。正文和令牌都不写入日志。

## 可靠流式

只有能等待每块回执的宿主才适合此协议。流式通道只用于普通助手答复，Private 和 Secret 请按整段分流。

1. 用同一个 `session`、`branch` 和 `source` 依次提交 `stream.append`。`part` 从 0 连续递增，最多 1,024 块，合计最多 64 KiB。非末块必须显式传 `final=false`，末块用 `final=true`。省略 `final` 时默认为真。
2. 只展示回执返回的字符串。把 `carry + text` 中尚未释放的尾部保留在宿主，下一块通过 `carry` 原样传回。首块 `carry` 为空。服务只保存留待判断的尾部指纹。分块重试时保留原编号、正文、尾部和终止标记。
3. 关闭后用与各块释放内容拼接结果完全一致的原文调用 `capture`，指定 `role=assistant` 和 `stream=true`，核对最终证据回执。`stream.read` 可按原来源恢复已释放片段。收到 `secret_stream_rejected`、`stream_order`、`stream_conflict`，或无法恢复未释放尾部时，停止可靠发布并报告采集缺口。

## 用户确认

在可信本机交互式终端运行 `evernook inbox <账本目录>`，按顺序查看打开时已有的待审提案。终端显示提案内容、隐私级别、时间和直接引用的整条原话。输入 `y` 同意、`n` 拒绝、回车或 `s` 跳过、`q` 退出。每个决定单独保存。来源已撤回或依据版本已变化时，该项不会获批。对夹杂闲聊或带条件的事项，先核对原文和提案适用的条件。

只处理一条时运行 `evernook review <账本目录> <提案 ID>`。核对后输入 `approve <提案 ID>` 或 `reject <提案 ID>`。可信本机也可以编辑导出 Markdown 中的用户设定区，使用 `evernook import <账本目录> SOUL` 或 `evernook import <账本目录> USER` 提交人设和画像的修改。

集成可信交互层时，使用独立的 `confirm` 身份调用 `proposal.list`，私密提案使用单独的 `private_confirm`。每次最多查前 30 条当前权限范围内的待审项，并按依据可见性过滤。向本人展示具体提案和当前依据后，通过具备 `capture` 权限的入口保存明确的用户确认消息，指定 `role=user`、`proposal=<提案 ID>` 和布尔值 `approve`。确认消息必须晚于或同时于提案入账，且不能比提案更私密。

再用审批身份提交 `proposal.decide`。`memory_id` 与 `proposal` 相同，`approval_id` 取确认消息回执 ID，`accept` 与 `approve` 相同。`accept` 默认为真，拒绝时应明确传 `false`。一个确认只能绑定一条提案。审批凭据仅交给可信交互层或维护终端，禁止提供给模型、MCP 或普通会话。

## 账本浏览与同步

在可信终端以 `& $en pair $memoryRoot dashboard06 browse` 为本机服务分配专用身份。将返回的 `token` 直接存入本机秘密存储。附加 `private` 可读取授权的 Private 原话与记忆。附加 `browse_jobs` 可查看覆盖全库的运行统计。批量浏览凭据独立于采集、召回和审批身份，不交给模型。Secret 正文仍须在本机终端按次解封。浏览授权包括读取该层的待确认和已拒绝条目。决定提案需要另一身份。

| resource | 可查询的内容 |
| --- | --- |
| sessions、evidence | 完整的可见会话目录和原话。按 entry、session、branch、since、until 筛选。时间是接收时间，闭区间。evidence 还接受本机日期 day，与 since/until 互斥。确认回执单独处理。 |
| memories、distribution | 按 kind、入口、会话、分支或生成时间筛选。memories 的 state 可选 current（默认）、historical、adopted、pending、rejected、all。distribution 给出同范围内所有生效记忆的总数和各类数量。 |
| evidence_detail、memory_detail | 以 id 取原话全文或记忆详情。直接引文有证据 ID 与字符起止位置。basis 是模型生成时用到的可见输入，可能多于直接引文。 |
| related、fact_versions、fact_dependencies | 用原话 id 反查关联记忆。用 slot 查看同一事实历次版本。用记忆 id 翻查所依赖的事实版本。 |
| graph | 返回当前授权范围内的记忆、主题与可见原话节点，以及引文、背景、演变修订、事实依赖与梦境融合边。支持 state、kind、topic、focus_id（按记忆或原话 ID 聚焦有界局部子图）与 limit（1–120，默认 60）。 |
| entities、entity_detail | 列出当前授权范围内的派生实体、别名、提及与关系边；按实体 id 查关联记忆与双时态关系详情。 |
| changes | 携带上次 next_cursor 读取新增、移除和派生视图失效。limit 为 1–100，默认为 50。 |
| runs | 需要 browse_jobs。支持 kind、state、run_id、cursor，limit 为 1–25，默认为 20。返回开始、结果、重试时间，转换和校验阶段丢弃数量，以及当前可见的输入、上下文和产出 ID。输入关联记录本次调用所选材料。提供方超时等情况下无法据此判断远端是否已收到材料。尚未提交结果时计数为空。 |

普通目录列表支持 `limit`（默认 25，最大 50）和 `cursor`，返回 `items`、`total`、`next_cursor`。下一页使用相同的资源与筛选，仅替换游标。每页读取时重新核验权限和可见性，列表显示预览，完整正文通过详情取回。普通 Web 的 `POST /query` 使用本次观察链接的授权，只展示 Normal 内容。长期接入使用配对后的 RPC。

`graph` 默认取 `state=all`，按生成时间从新到旧选择记忆。`focus_id` 使用记忆或原话的原始 ID，返回的 `focus` 对应图内的 `m:` 或 `e:` 节点。局部图从记忆或直接关联原话的记忆开始，最多扩展三轮。每轮先核验可见性与 `state`、`kind`、`topic` 筛选，再计入上限。记忆锚点不匹配时返回 `item_unavailable`。可见原话即使没有匹配的记忆，也会保留为独立节点。

图谱的 `limit` 限制最终显示的记忆数。Web 与 RPC 共用 500 KiB 的记忆、原话与边内容预算，达到上限时按整条记忆连同来源截断。`shown_memories` 为实际展示数，`total_memories` 在全局图中是匹配总数，在局部图中是遍历已发现的匹配数。若 `truncated=true`，局部计数可能只是下界，可更换锚点继续查看。`cite` 边的 `ranges` 按顺序列出同一来源的所有引文区间 `[start,end)`，按 Unicode 码点计数。边上的 `start`、`end` 沿用首段位置。

`evidence` 和 `memories` 还支持 `search`，例如 `{"resource":"evidence","entry":"codex","search":"图纸_A%"}`。在原话或记忆正文内查连续字串，ASCII 字母忽略大小写，`%` 与 `_` 按字面匹配。关键词为 1 至 120 个 Unicode 字符，不能全是空白或包含 NUL。继续使用原有的权限、状态、时间和分页规则。完整扫描筛选范围，耗时会随正文总量增加。此功能不做语义扩展或编号优先排序。

搜索预览最多 600 字，围绕首个命中。条目额外返回 `text_length`（全文字符数）、`text_start`（预览起点）、`match_start`、`match_end`。偏移量均从全文开头算起，按 Unicode 码点从 0 计数，右端不含。Web 只高亮纯文本，核对直接引文时用相同单位定位原话。

下面的 Node.js 片段复用[上文的调用函数](#javascripttypescript-宿主)，`browseToken` 来自独立的 `browse` 配对。`stageById` 和 `applyDelta` 由宿主实现，分别用于按 ID 暂存和处理增量。

~~~js
const browse = (args) => rpc(executable, port, browseToken, "browse", args);
const query = { resource: "evidence", limit: 25 };
let page = await browse(query);
let cursor = page.checkpoint;
while (true) {
  for (const item of page.items) await stageById(item);
  if (page.next_cursor === null) break;
  page = await browse({ ...query, cursor: page.next_cursor });
}
while (true) {
  const delta = await browse({ resource: "changes", cursor });
  await applyDelta(delta);
  cursor = delta.next_cursor;
  if (!delta.has_more) break;
}
~~~

### 维护本地副本

REST 客户端使用 `POST /v1/catalog`（需要 `browse`）分页读取 `sessions`、`evidence`、`memories`，或通过 `evidence_detail`、`memory_detail` 加 `id` 取得详情。Rust SDK 的 `catalog` 与 `catalog_detail` 提供相同能力。日志裁剪后，过期游标及无游标轮询均可能返回 `invalid_cursor`，此时重新执行下列初扫。目录的 `next_cursor` 只用于翻页，不能用来轮询变更。

1. 先用第一张目录页的 `checkpoint` 作为同步起点，再翻完整个授权范围。初扫结果按 ID 去重。分页之间允许有写入，始终用最早的起点补读变化。对已存在的可用账本，首次接入须从目录初扫取得变更日志建立前的内容。
2. 顺序拉取 `changes` 直到 `has_more=false`。evidence/upsert 表示重新取详情，若返回 `item_unavailable` 就移除。evidence/remove 直接移除。事件内容不带正文。收到 `refresh_memories=true` 时，重新读取所缓存的记忆、关系、会话和统计，用新集合替换旧集合，才能清理未被直接引用的依赖撤回。越过生效或到期时刻也可能使此标记为真，此时 items 可为空。
3. 将本地修改、待重建标记与 `next_cursor` 一起持久化，重启后从该游标继续。重建期间仍从已处理游标补读，避免跳过并发写入。恢复到新账本或更换隐私范围后，旧游标会返回 `invalid_cursor`。丢弃旧副本并重新初扫。失去浏览权限应停止展示缓存。
4. 运行历史用独立的 `runs` 查询同步。重新上线先倒序翻到已处理的最大运行 ID，合并新尝试，再按 `run_id` 复查 `finalized=false` 的尝试。即使状态已显示 `interrupted`，结果时间为空仍表示尚无提交结果，租约失效的工作进程可能稍后提交完成或被替代。即使没有新增记忆，失败结果仍可从这里查到。若缓存了运行的输入或产出链接，应在记忆失效时重新核对。历史开始时间见 `recorded_since`，旧版只保存的最后结果不会被推算成逐次记录。

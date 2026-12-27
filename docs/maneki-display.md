# 用 Maneki 展示 dsh 的新答复

忆栖 0.6 可以在保存一条新的普通答复后，请本机 Maneki v2 Runtime 展示桌面气泡。默认关闭。只有显式传入 `--maneki-token-file` 的 `dsh-turn` 和普通 `dsh-sync --follow` 可以触发展示。桌面内置的单日志跟读、`agent-sync` 和 MCP 均不调用 Maneki。

## 单独授予展示权限

在可信终端启动目标 Maneki Runtime，用已构建的 Maneki CLI 为这个实例配对一次。选用从未用过的客户端名，只授予 `express`。将下例路径改成本机 CLI 的实际位置。若目标实例使用独立配置目录或端口，给 `pair` 追加 `--config-dir <绝对路径> --port <端口>`。同名客户端可能复用原权限，请核对返回的 `scopes`，只保存 `tokenFile` 所指的路径。

~~~powershell
$cli = (Resolve-Path 'C:\path\to\maneki-pet\packages\cli\dist\main.js').Path
$pair = node $cli pair evernook-display06 --scopes express | ConvertFrom-Json
if ($LASTEXITCODE -ne 0 -or !$pair.tokenFile -or @($pair.scopes).Count -ne 1 -or $pair.scopes[0] -cne 'express') {
    throw '请核对 Maneki 实例与配对权限'
}
$display = (Resolve-Path -LiteralPath $pair.tokenFile).Path
~~~

Maneki 凭据只用于展示。忆栖的 `capture` 和 `recall` 凭据留在本机宿主，各自按[宿主接入](hosts.md#选定程序账本和端口)管理。两种凭据均不交给模型。配对文件放在仓库外，只允许本人访问，避免将内容或路径写入日志、项目配置和共享脚本。

## 选择一种发送方式

以下命令沿用[独立账本示例](hosts.md#用独立账本验证接入)的 PowerShell 7 变量 `$en`、`$memoryRoot` 和 `$port`。终端包使用同目录的 `evernook.exe` 与 `evernook-mcp.exe`，macOS 去掉扩展名。桌面安装版的主程序为 `EverNookCore`，旁边是独立的 `evernook-mcp`。桌面默认新库名为 `EverNookData-0.6`，端口为 18765。先核对当前服务和配对指向同一账本。

每种方式使用独立的忆栖入口。下面的 `pair` 只在首次创建该入口时运行。重新运行会轮换令牌。重启时从本机秘密存储恢复该入口的原令牌，并将 `$display` 设为原 Maneki 配对文件的绝对路径。

### 单轮纯文本对话

按[单轮对话说明](hosts.md#dsh-单轮纯文本对话)核对 Node.js、dsh 入口和模型凭据。这一步会请求 dsh 使用的远端模型，只能输入允许出机的普通问题。`dsh-turn` 需要采集和召回权限。

~~~powershell
$entry = (Resolve-Path 'C:\path\to\@deepseek-ai\dsh\lib\bin.js').Path
$env:EVERNOOK_TOKEN = (& $en pair $memoryRoot display-pilot06 capture recall | ConvertFrom-Json).token
'蓝色纸盒要带什么？' | & $en dsh-turn pilot turn-1 --dsh-entry $entry --port $port --maneki-token-file $display
~~~

同一入口、会话、轮次和问题重投时，已保存的答复返回 `replayed=true`，不会再次请求展示。新问题使用新的稳定轮次 ID。

### 跟读一份 dsh Web 日志

选择允许保存全部历史的独立普通会话，使用仅有 `capture` 权限的入口。跟读从文件开头补采。请先停止同一日志的其他采集器，避免不同入口重复入账。

~~~powershell
$log = (Resolve-Path 'C:\path\to\selected\session.v4.jsonl.zstd').Path
$env:EVERNOOK_TOKEN = (& $en pair $memoryRoot display-sync06 capture | ConvertFrom-Json).token
& $en dsh-sync $log --port $port --privacy normal --follow --maneki-token-file $display
~~~

只考虑跟读启动后才开始、完整追加并成功结束的新轮次。同步器同时核对文件起始长度和日志时间。历史记录、启动前已在途的轮次、跨越起始位置的记录以及重放的旧答复只补采。未加 `--follow` 或选择 `--privacy private` 时不请求展示。文件格式、采集范围和断线恢复见[持续采集一个 dsh Web 会话](hosts.md#持续采集一个-dsh-web-会话)。

按 Ctrl+C 停止跟读。后续仍需采集时，用同一入口、原文件和相同隐私级别重启，省略 `--maneki-token-file` 即可关闭展示。0.6 不读取旧版展示路径文件和展示环境变量。请在新库另取入口名配对，保留旧主库与旧宿主的独立配置。

## 回执和展示边界

1. 宿主请求 `capture` 的 `receipt_details=true`。服务在保存事务内判断 `saved`、`normal_visible` 与 `created`。本轮涉及的消息都须有有效 ID、已保存且为可见普通内容。最终助手答复还须是本次新建。全部写入并成功提交 `session.end` 后才尝试展示。旧服务无法提供完整回执时只采集。
2. 展示端只收到最终助手文本。用户问题、推理块、工具结果、Private 和 Secret 不单独发送。命中凭证信号的内容会被拒绝。程序先过滤可识别的联系方式等标识，合并控制字符和空白，再截到最多 160 个 UTF-16 代码单元，包括必要的省略号。过滤无法识别所有敏感信息，助手复述的问题也可能出现在答复里。请只在适合公开显示的桌面启用。
3. 宿主只接受 `scopes` 恰为 `["express"]` 的 v2 客户端文件，拒绝 `root-token` 和额外权限。文件不得超过 4,096 字节。`baseUrl` 只允许 `http://127.0.0.1:<端口>`，缺省为 `http://127.0.0.1:18100`。先向 `GET /v1/health` 发起随机挑战，核对协议版本、实例和客户端证明。通过后才在同一连接上携带展示凭据向 `POST /v1/expressions/say` 提交文本。
4. `HTTP 202` 且 `accepted=true` 表示 Runtime 已接收。实际显示还受勿扰、频率限制及桌宠连接状态影响。文件无效、实例不符、Runtime 离线或拒绝时，已经完成的采集和原答复保留，展示请求不补发。命令成功只证明原对话或同步流程成功。

## 已验证范围

已通过测试工具在隔离的真实 Maneki v2 Runtime 上调用接口完成仅含 `express` 的配对并验证接收。上面的 CLI 路径、参数和返回字段已按 Maneki 源码核对。重复投递同一答复时，Runtime 只收到一次展示请求。尚未在已连接的桌宠上核对实际气泡，也未验证跨助手长期日用。

# EverNook · 忆栖

EverNook 为个人助理和 AI 桌宠提供共享的本地记忆。桌宠、终端和 IDE 可以连接同一个账本，延续人设、用户画像、未完成事项、共同经历、时态事实和可追查的原话。宿主管理对话和工具，EverNook 管理记忆及其来源。

**当前试用候选为 0.2.0rc4。** 在 Windows 固定 NTFS 上使用 Python 3.14 和 SQLite FTS5。可先用本机观察页查看记忆和来源，再用 dsh Web 按需召回。已有 rc2 试用账本可以继续使用。[安装、升级与试用](docs/trial.md)

## 从一条记忆开始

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

服务自动维护账本目录 views/ 下的 SOUL.md、USER.md 和 ACTIVE.md。自动刷新会绕开已编辑文件。修改前两份的「用户设定」区后，通过 evernook import 导入，发生版本冲突时保留草稿并重新导出核对。手动 evernook export 会按当前账本重新生成文件。

## 模型与隔离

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

服务在本机时间 21:00 后为当天有新证据的账本排每日任务。也可用 evernook run-jobs --daily 手动安排，evernook status 查看近几次处理、草案丢弃和错误码。提供方支持时可设置 json_mode=true。DeepSeek 等支持 thinking 参数的提供方可以设置 thinking=false，将输出预算留给 JSON 草案。

安装 .[ann] 并配置 embedding 后，服务后台分批更新可重建索引。ann-rebuild --models 也可手工执行。普通召回保持本地。为 embedding 授权远端后，Normal 的查询还需宿主显式传入 remote_embedding=true 才会脱敏出机。没有模型、依赖或索引时使用 SQLite FTS。安装 .[mcp] 后，evernook mcp 以只读 stdio MCP 提供召回。

## 备份和恢复

在可信终端运行 evernook backup <账本目录> <快照文件>，按提示输入独立快照口令。使用 evernook restore <全新账本目录> <快照文件> 恢复并重新配对宿主。恢复点以备份时刻为准，之后的撤回和删除需要重新核对。保险库仍用原保险库口令打开，ANN 文件可在恢复后重建。单个快照上限为 128 MiB。

## dsh 试用入口

安装 dsh 后，可以通过 evernook dsh-turn 使用同一账本完成单轮文本问答。它读取共享记忆、保存原问题和答复，再返回结果。使用专用配对身份，并从标准输入传入可交给云模型的文本。回滚对照可以加 --no-recall。具体命令见宿主接入文档。

- [宿主协议与接线样例](docs/hosts.md)
- [dsh Web 交互会话按需召回](docs/hosts.md#在-dsh-web-对话中按需召回)
- [当前架构与运行边界](docs/current-architecture.md)
- [验收要求](docs/requirements.md)

## 实时查看记忆

安装 rc4 后，运行 `evernook watch $memoryRoot`。默认浏览器会打开本机只读页面，也可用终端输出的完整临时链接打开。前台每 3 秒读取一次同一账本，展示 Normal 级别的当前记忆、对应引文和最近 30 条可见原话。可以按类别筛选；原话撤回后，依赖它的记忆和引文会在下次刷新时消失。来源时间按浏览器本地时区显示。

当前源码的观察台在首屏并排呈现引用原话、采纳方式与沉淀结果。用上一条、下一条可切换复盘记录；窄屏会按相同顺序纵向显示。使用上面的 `python -m pip install -e .` 安装当前源码后即可查看新版界面。

链接仅供本机持有者使用；Ctrl+C 停止观察页。页面独立于 dsh，查看现有账本无需启动模型。单条原话预览最多 600 字，每条引文最多 360 字；完整原话仍在账本内。提案确认继续使用 `evernook inbox`。

系统概览显示近七个本地自然日接收的可见 Normal 原话，排除确认回执。类型分布统计当前明细中实际显示的条目；点击类别可查看原文。沉淀复盘从最近 60 条已采纳 Normal 模型产物中，按生成顺序展示最多 10 条依据仍可见的记录，可展开核对生成、生效时间和直接引文。历史采纳的内容可能已经被后来的事实取代。

使用 `evernook watch $memoryRoot --jobs` 可为本次观察链接额外开启全库任务诊断，显示包含私密分区的队列计数、会话沉淀与每日冥想最近一次结果。任务“存入草案”包含等待确认的提案；每个任务只保留最后一次处理的统计。

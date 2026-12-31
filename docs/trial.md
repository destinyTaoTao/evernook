# 忆栖 0.7.2 终端版与日用核对

日常使用建议打开[桌面版](desktop.md)。托盘内可写手记、确认事实、接入助手和跟读一份亲自选择的 dsh 日志，无需保持命令窗口。默认账本为 `EverNookData-0.6`，与 0.6.x 共用。保留旧版时务必使用独立目录，常规打开旧库会迁移。新账本默认关闭模型和采集。

旧版试用和云端整理已停止。以下是从新目录开始的可选操作。14 天核对用于本人记录实际体验，尚未完成新版连续 14 天的日用验收。

## 按主题和时间查询

`evernook recall TP-408 --topic 工作项目 --data-dir $book` 默认返回完整记录。若摘要命中不足两条，还会搜索当前可见的该主题引文。使用 `--deep` 可显式补查，`--detail index` 或 `--detail summary` 可缩短结果。

`--as-of 2025-03-01T00:00:00Z` 只改变事实版本的生效时点。情景和原话仍可能来自更晚的日期，需核对各条时间。通过 MCP 查历史索引后，用同一个 `as_of` 和返回的记忆 ID 调用 `read_items`，可取得该时点的事实全文。

## 重建实体图谱

`evernook graph rebuild <独立账本目录>` 默认用本地规则重建，不调用模型。显式追加 `--models <配置文件>` 才会对当前可见的普通记忆逐条调用回环模型，优先使用本地 `dream`，其次为本地 `micro`。没有可用本地路由会报 `local_model_unavailable`。私密记忆仍只用规则，密封内容不参与。模型调用可能耗时，重试和降级前会复查来源。后续只用规则重建时，模型额外补充的实体和关联会随派生索引一起替换，原始证据不变。

## 启动终端版

Rust 原生终端包内的 `evernook`、`evernook-mcp` 和 `evernook-trial` 应放在同一目录。它们分别用于管理账本、给助手提供只读工具、运行独立核对。无需安装 Python。当前为本机验证包，未公开发布。Windows 包未签名，Apple Silicon 桌面包仅有临时签名，未公证。请核对可信来源和 SHA-256。

下文以 Windows 上的 PowerShell 7 为例，先进入解压后含有三个程序的 `terminal` 子目录再运行。请在本机固定 NTFS 磁盘上选择仅本人可访问的目录，避免共享盘、同步盘和链接。程序、账本和试用目录分开放。下例使用独立终端账本，父目录需已存在。先退出占用本机端口 18765 的桌面应用或旧服务。

~~~powershell
$book = Join-Path $env:LOCALAPPDATA 'EverNook-Terminal-0.6'
.\evernook.exe local $book
~~~

首次启动创建账本，之后用同一路径打开。`local` 关闭模型，自动打开只读观察台。加 `--no-open` 可只显示临时链接。观察台只显示普通内容，请勿分享链接。保留启动窗口，按键后回车。

| 按键 | 操作 |
| --- | --- |
| `1` / `P` | 写普通 / 私密手记。普通内容可供获授权助手召回。私密内容仅供本机授权查看，未加密封存，请勿保存凭据 |
| `2` | 生成[宿主接入片段](hosts.md)，默认只读。核对路径后手动合并到专用配置，不自动修改原宿主。请勿分享令牌或整个目录 |
| `3` | 检查同账本、同端口的配对并补投待发问答。启动时也会尝试续传。保留待发队列，核对宿主已加载新片段和原话已入账 |
| `4` | 重新打开观察台或显示链接 |
| `5` / `6` | 在本人终端查找含私密内容的原话 / 按完整 ID 核对后隐藏。`hide` 仅隐藏指定记录及依赖它的记忆，显示同轮答复时可核对后输入 `hide-turn` 隐藏整轮。外部副本仍可能存在 |
| `0` | 停止本次服务和临时查看链接 |

先按 `1` 写“纸样的批号是 JM-735”，搜索 `JM-735`，核对原话和逐字引用的情景记忆。退出本机菜单后，也可通过 UTF-8 标准输入写入，正文最多 4096 字节。

~~~powershell
'样品的批号是 QX-418。' | .\evernook.exe note $book --id sample-1 --topic 工作项目 --privacy normal
~~~

原样重试同一 `--id` 只入账一次。修改正文、主题或隐私级别会报告冲突。省略 `--id` 时每次新建，默认主题为“共同经历”。写手记不会直接修改人设、画像或确认事实。

### 确认与备份

在可信终端用 `.\evernook.exe inbox $book` 核对提案、来源和引文，再选择通过、拒绝或跳过。拒绝提案后原话仍可能被召回。区分误记与后来变化，详见[确认与更正](desktop.md#确认与更正)。

先检查与补投，停掉宿主、采集和服务，另存加密快照。数据库上限 128 MiB，独立快照口令至少 12 个 UTF-8 字节，仅在本机提示中输入。快照文件和恢复目录均需使用新路径。

~~~powershell
$snapshot = Join-Path $env:LOCALAPPDATA 'EverNook-Terminal-0.6.en'
.\evernook.exe backup $book $snapshot
~~~

需要恢复时保留原账本，另开新目录核对。

~~~powershell
$restored = Join-Path $env:LOCALAPPDATA 'EverNook-Terminal-0.6-restored'
.\evernook.exe restore $restored $snapshot
if ($LASTEXITCODE) { throw '恢复失败' }
.\evernook.exe local $restored
~~~

快照只含已入账数据，隐藏和删除以备份时刻为准。保留待发队列及未导入的视图编辑。恢复后重新配对、手动合并配置，从新游标开始同步。保险库仍需原保险库口令。

## 14 天日用核对

独立工具 `evernook-trial` 只用于专门安排的试用。选程序、仓库和主账本之外的新绝对路径。每个终端都要使用同一个 `$trial`。以下操作仅在本机建立独立账本、读写配对和核对表，Web、跟读及模型保持关闭。

~~~powershell
$trial = Join-Path $env:LOCALAPPDATA 'EverNook-Trial-0.6'
.\evernook-trial.exe setup $trial
.\evernook-trial.exe status $trial
.\evernook-trial.exe days $trial
~~~

### 可选的 dsh Web 与跟读

仅在本人明确选择使用外部 dsh 时继续。需另备可信的 Node、dsh 入口脚本及其模型环境。**dsh 对话和召回的普通记忆可能发往对话模型并产生费用**，即使关闭忆栖整理或选择私密采集也一样。启动器使用独立的 dsh 目录和工作区，会传递当前环境中已有的 `DEEPSEEK_API_KEY` 和 `DEEPSEEK_BASE_URL`，请先核对目的地。不要把密钥写进命令或核对表。

1. 在第一个终端显式启动 Web。输入试用目录外的绝对路径，入口脚本限 `.js`、`.mjs` 或 `.cjs`。本机记忆服务默认使用 18766，dsh 另分配浏览器端口。保留此窗口，开启专用会话。

   ~~~powershell
   $node = Read-Host 'Node 可执行文件绝对路径'
   $entry = Read-Host '可信 dsh 入口脚本绝对路径'
   .\evernook-trial.exe web $trial --node $node --dsh-entry $entry
   ~~~

2. 在第二个终端列出这次试用的日志。按会话与修改时间核实，只选择愿意从头保存的一份 dsh v4 独立会话完整日志。派生或委派会话不支持。确认可以供助手召回才用 `normal`，限本机授权查看时用 `private`。

   ~~~powershell
   $trial = Join-Path $env:LOCALAPPDATA 'EverNook-Trial-0.6'
   .\evernook-trial.exe logs $trial | ConvertFrom-Json | Select-Object -ExpandProperty logs
   $log = Read-Host '所选日志的完整绝对路径'
   $privacy = Read-Host '采集级别 normal 或 private'
   .\evernook-trial.exe capture $trial $log --privacy $privacy --follow
   ~~~

3. `capture` 从头读取已完成的文本问答。省略 `--follow` 只同步一次。切换 Web 会话不会切换跟读目标。跟读中断后，先确认 Web 服务仍在，用原日志和原级别补读，按原标识去重。离开时先在跟读窗口按 `Ctrl+C`，再在 Web 窗口按 `Ctrl+C`。
4. 可在另一个终端运行 `.\evernook-trial.exe status $trial` 查看 `web` 和 `normal_followers`。前者的 `off` 表示服务在线且整理已关闭，`idle` 表示端口空闲。后者只计本入口仍在运行的普通跟读，私密采集和单次同步不计。服务模式不明或端口占用时先核实，避免重复启动。若改用 `--port`，Web、跟读和状态查询都用同一记忆端口。进程在线时仍需核对原话和问答数量。

默认不展示桌宠消息。只有本人在本次试用目录设置了 `maneki-token-path.txt`，普通跟读才会尝试展示后续新增的普通答复。文件只放一行本机令牌文件的绝对路径，勿填令牌本身。

Web 默认 `--processing off`，目录内已有配置也不启用。`normal` 仅用于 `models.normal.json` 内获准的普通会话沉淀和每日梦境远端任务，`configured` 使用 `models.json` 的获准路由。两者每次启动都需在交互终端核对目的地并确认。远端整理可能逐轮计费并处理积压的普通原话及背景，可信本机模型还可能读取私密内容。

### 填写与核实

先运行 `.\evernook-trial.exe days $trial`。第一条可见的试用入口普通用户原话按本机入账日固定起点，连续列出 14 天。尚无起点时列表为空。空白日期保留，未来日期不能填报。

- 核对问答是否成对、补读是否重复，另开会话查已确认事实，再检查更正后的现值、可用的上一版和原句。`.\evernook-trial.exe inbox $trial` 可复核提案。`.\evernook-trial.exe watch $trial` 会显示任务统计，可能涉及其他隐私分区，仅在本人设备查看。
- `activity` 中的 `user` 和 `assistant` 只计本入口仍可见的普通问答。`micro` 和 `dream` 按本机开始日统计关联尝试，重试另计。以会话沉淀为例，`micro_accepted` 含待审提案，`micro_rejected` 指转换或校验拒收，`micro_empty` 指完成且两者均为零。来源混杂、已隐藏或清除造成归属不明时，`micro_unattributed` 标记未计产出的尝试。需对照原话判断提取质量。
- 只填实际核对项，核实确为零才填 `0`。`asked` 与 `correct` 必须成对填写。应查未查、无关召回、误用旧值分别按受影响的问题数计，可重叠。双宿主或桌宠未经核实时留空。完整字段与取值见 `.\evernook-trial.exe --help`。

下例演示首次保存。用 `days` 中实际核对的日期和实测值，传入当天的**完整** UTF-8 JSON 对象。已有记录时先合并原 `values`，并把 `0` 换为当天最新 `revision`。省略的旧字段不会保留。遇到 `review_conflict`，请重新读取并核对再保存。

~~~powershell
$day = Read-Host '核对日期 YYYY-MM-DD'
'{"asked":3,"correct":2,"paired":"通过"}' | .\evernook-trial.exe save $trial $day --revision 0
.\evernook-trial.exe days $trial
~~~

`summary.accuracy` 按总答对数除以总问题数计算，无问题时为 `null`。核对表另存在 `trial-checks/daily.sqlite3`，不进入账本快照。对外反馈只提供汇总数、问题类型和另写的合成例子，勿上传真实对话、截图、账本或凭据。

## 历史验证记录

[旧版试用与实验记录](https://github.com/destinyTaoTao/evernook/blob/78aa8fd8736c2c14cd8387e18850d49a87cc3d60/docs/trial.md#候选验证记录)仅供追溯当时版本、样本和限制。旧命令与验收结果不适用于 0.7.2。

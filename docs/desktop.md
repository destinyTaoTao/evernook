# 忆栖桌面版 0.4.1

## Windows 安装与首次使用

当前用户安装，适用于 Windows x64 和固定 NTFS 磁盘。无需安装 Python、Rust 或配置模型账号。源码仓库提供[构建说明](../CONTRIBUTING.md#构建桌面安装包)，安装包与源码分开交付。

| 文件 | 选择依据 |
| --- | --- |
| `EverNook-0.4.1-Windows-x64-Setup.exe` | 已有 WebView2 时直接安装。缺少时需联网安装微软运行时。 |
| `EverNook-0.4.1-Windows-x64-Offline-Setup.exe` | 同时带有微软 WebView2 安装程序，适合离线环境。 |

1. 使用可信来源的安装包。用 `Get-FileHash -Algorithm SHA256 -LiteralPath <文件>` 对比交付的 `SHA256SUMS`。当前本机构建未使用发布者证书签名，散列只能核对内容。先退出旧版忆栖，按默认位置安装。如果要从 0.3 恢复数据，先按下方步骤操作，再打开主窗口。
2. 双击桌面或开始菜单的 **EverNook Desktop**。首次打开会创建本机账本，默认目录为 `%LOCALAPPDATA%\EverNookData`。程序文件默认在 `%LOCALAPPDATA%\EverNook Desktop`，请保持两个目录分离。
3. 在“写手记”输入“纸样的批号是 JM-735”，选择“普通”，按 `Ctrl + Enter` 保存。打开“记忆观察台”，查找 `JM-735`，可核对原话和引用。已配对的助手可以召回普通手记。私密手记仅允许受信任的本机调用端按授权读取，观察台和默认助手查不到。私密手记没有加密封存，不适合保存口令或密钥。
4. “接入助手”默认只生成只读配置。选择助手和范围，点击“生成配置”，按提示将片段合入专用宿主。不要分享配对令牌或整个目录。检查通过表示本机凭据可用，不能证明宿主已经加载。自动记录问答还需要钩子或写入适配器，详见[宿主接入](hosts.md#多宿主接入)。
5. 关闭窗口后服务继续运行。再次启动、点击托盘图标或选择“打开忆栖”可唤回。通过“本机与数据”或托盘菜单退出会停止服务。有未保存手记时，两处都会提示返回编辑或放弃并退出。草稿仅保留在窗口中，强制结束进程后无法恢复。

若端口 18765 已占用，请先确认旧版是否仍在运行。服务意外停止时，主窗口内的草稿仍在。点“重新启动”并核对回执，原样重试会使用同一来源键。如果已经关闭应用，请先查原话再决定是否重写。

## macOS 本机验证

目标为 macOS 14 及以上的 Apple Silicon Mac，提供[原生构建与检查步骤](../CONTRIBUTING.md#在-apple-silicon-上构建)。本机验证包只使用 ad hoc 签名，未使用 Developer ID 或公证。不要绕过系统安全提示安装未知来源的应用。

在构建机上挂载 `EverNook-0.4.1-macOS-arm64.dmg`，将 **EverNook Desktop.app** 拖到“应用程序”后再打开。配对文件会记录内核路径，请勿从临时挂载位置配对。写手记可按 `⌘ + Enter`。关闭主窗口后可由菜单栏或 Dock 唤回，退出后再替换应用。账本默认位于 `~/Library/Application Support/EverNookData`。移除应用不会删除这个独立目录。

使用保留所有权的本机卷。账本与配对目录应仅本人可访问，目录权限为 `0700`，文件为 `0600`。宽权限、带额外 ACL、链接到其他文件的账本或凭据会被拒绝，应用不会自动调整原文件权限。不要把记忆放进共享目录或同步盘。

## 升级和卸载

升级前先在“接入助手”检查与补投，保存草稿，退出忆栖，并结束使用它的 MCP 会话。请沿用原程序目录。更换安装位置前先卸载旧程序。重新安装到不同位置后，旧助手配置中的程序路径可能已失效，请在专用配置中核对，不要将令牌复制到新文件。

卸载保留独立记忆目录及其中的配对、待发队列和私密内容。要停用助手，请先在宿主中移除对应配置。保留账本不等于备份，重要数据请在升级前另存加密快照。

## 从 0.3.0rc2 导入

桌面版不会扫描或搬动旧版账本。先用旧版入口检查与补投，保存未导入的 Markdown 修改，退出旧服务和配对宿主。以下命令适用于两个版本都按默认位置安装、桌面版尚未创建账本的情形。使用本机可信终端，分别在提示中输入独立快照口令，至少 12 个 UTF-8 字节。快照内容上限 128 MiB。

~~~powershell
$old = Join-Path $env:LOCALAPPDATA 'EverNook-Local\0.3.0rc2'
$core = Join-Path $env:LOCALAPPDATA 'EverNook Desktop\core\EverNookCore.exe'
$root = Join-Path $env:LOCALAPPDATA 'EverNookData'
$snapshot = Join-Path $env:LOCALAPPDATA 'EverNook-rc2.en'
if ((Test-Path $root) -or (Test-Path $snapshot)) { throw '需要未使用的恢复目录和快照路径' }
& (Join-Path $old 'venv\Scripts\evernook.exe') backup (Join-Path $old 'memory') $snapshot
if ($LASTEXITCODE) { throw '旧版备份失败' }
& $core restore $root $snapshot
if ($LASTEXITCODE) { throw '快照恢复失败' }
~~~

恢复后重新配对，各宿主使用新配置。旧版令牌不会继承，隐藏与删除以备份时刻为准，保险库仍需原口令。保留原目录核对，快照不含尚未入账的问答或未导入的视图编辑。

已用过桌面版时，请保留现有目录。将 `$root` 换成新的绝对路径再恢复，完全退出已有桌面实例后用以下命令打开独立账本。该参数仅对本次启动生效，快捷方式仍使用默认目录，不会合并数据。

~~~powershell
& (Join-Path $env:LOCALAPPDATA 'EverNook Desktop\evernook-desktop.exe') --data-dir $root
~~~

## 桌面版备份与维护

沿用上面的 `$core` 和 `$root`，在服务已停止时执行 `& $core backup $root <新的快照路径>`。恢复始终使用新目录。需要在可信终端核对私密原话或隐藏记录时，退出桌面应用后执行 `& $core local $root --no-open`，选 `5` 查找，选 `6` 核实后隐藏，最后选 `0` 退出。

对通过 `capture.turn` 保存的完整问答，选 `6` 会同时显示同一入口、会话、分支和隐私范围的另一条。核对两条后输入 `hide-turn` 可一次隐藏整轮，输入 `hide` 只隐藏指定原话。其他来源的复述仍可能被召回，已经交给外部的副本无法收回。

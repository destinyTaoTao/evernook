# 用 Maneki 展示 dsh 的新答复

dsh 或助理负责读写忆栖，Maneki 可以用桌面气泡展示刚刚保存的一条 Normal 答复。该接线默认关闭。启用时使用一份独立的 Maneki v2 配对文件，权限为 `express`，忆栖的采集或召回令牌仍由 dsh 使用。

在可信终端启动 Maneki Runtime，然后用已构建的 Maneki CLI 配对一次。将第一个路径替换为实际 CLI 位置，保留配对返回的文件路径。

~~~powershell
$cli = (Resolve-Path 'C:/path/to/maneki-pet/packages/cli/dist/main.js').Path
$display = (node $cli pair evernook-display --scopes express | ConvertFrom-Json).tokenFile
~~~

**单轮文本。** 按宿主文档设置 dsh 路径、忆栖服务端口和配对令牌，然后为需要展示的调用传入文件路径。

~~~powershell
'蓝色纸盒要带什么？' | evernook dsh-turn --dsh-entry $entry --maneki-token-file $display pilot turn-1
~~~

**跟读 dsh Web。** 从现有日志开始补采，只有跟读启动之后才开始的新轮次有资格展示。停止跟读或省略配对文件即可关闭气泡。

~~~powershell
evernook dsh-sync $log --port 18764 --privacy normal --follow --maneki-token-file $display
~~~

**双击桌面试用。** 使用包含该功能的忆栖和 `dsh_trial.py`。将配对文件的绝对路径以单行 UTF-8 文本写入试用目录，然后双击该目录的 `Capture-Session.cmd`，选择会话及 `normal`。文件内容只有路径。停用时移走这份路径文件。

~~~powershell
[IO.File]::WriteAllText((Join-Path $trialRoot 'maneki-token-path.txt'), $display)
~~~

将 `$trialRoot` 设为包含 `Capture-Session.cmd` 的试用目录。临时覆盖时，可在启动该命令的终端设置 `$env:EVERNOOK_MANEKI_TOKEN_FILE`。该变量优先于路径文件。路径无效时继续采集；Private 会话跳过这两项设置。

服务在同一采集事务中判定是否新建、是否为可见 Normal。宿主在整轮写入及会话结束成功后，向已验证身份的本机 Runtime 发送最终助手文本。气泡最多 160 个 UTF-16 单元，去除控制字符并对已识别的联系方式等标识脱敏。用户问题、推理块、工具结果、Private、Secret 和带已识别凭证的内容均跳过展示。跟读历史、开始前已在途的轮次和相同答复的重投只补采。旧版服务返回的信息不足时正常采集，跳过展示。

Runtime 按自己的勿扰、频率限制和桌面连接状态处理气泡。展示端离线、拒绝或短暂失败时保留 dsh 原有答复与采集结果，不补发。当前验证覆盖隔离的真实 Runtime 接收事件，实际桌宠气泡需在已连接的桌面上验收。

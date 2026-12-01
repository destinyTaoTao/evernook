# 宿主接入

EverNook 服务在固定环回地址上运行。每个宿主使用独立令牌。Python Client 和命令行都对请求与应答做认证加密，并把回执绑定到本次请求。以下示例可在隔离目录运行，使用两种身份验证共享。

## RPC

使用 Client.call 或 evernook rpc 调用下列操作。消息层对认证成功的业务请求返回 result 或 error。连接中断时，按原来源键重试原请求，以经过认证的相同 ID 判断已保存。

| op | 参数 | 权限 |
| --- | --- | --- |
| capture | session、source、role、text。可选 occurred_at、branch、privacy、stream。确认事件额外指定 proposal 与 approve | capture |
| capture.receipt | session、source，可选 branch。只查当前配对来源的已保存 ID | capture |
| stream.append | session、source、part、text。可选 carry、final、branch | capture |
| stream.read | session、source，可选 branch | capture |
| session.end | session，可选 branch | capture |
| pin | evidence，来自当前入口的用户原话 ID | capture |
| context | query，可选 budget、deep、egress、remote_embedding、exclude_evidence | recall |
| status | 无，返回近期任务状态与计数 | 独立 confirm 或 private_confirm |
| evidence | evidence | recall。本地读取 Private 需要 private |
| fact | slot，可选 valid_at、known_at | recall |
| proposal.list | 无 | 独立 confirm。私密提案使用独立 private_confirm |
| proposal.decide | memory_id、approval_id，可选 accept | 独立 confirm。私密提案使用独立 private_confirm |

session 和 source 使用宿主稳定 ID。跨运行重试时保留 branch 和原始参数。occurred_at 是带时区 ISO 8601。未填写时保存时间用作发生时间。privacy 为 0（Normal）、1（Private）或 2（Secret）。Secret 默认拒收，须先在可信本机初始化保险库。宿主已保存本轮问题时，可将其回执 ID 作为 exclude_evidence。上下文跳过这条原文和依赖它的派生记忆，版本、确认与撤回仍按当前账本状态判断。

### dsh Headless 文本试用

已在 Windows 的 dsh 0.2.2-rc.5 验证。准备本机服务和具备 capture、recall 的专用配对令牌。dsh-turn 启动临时的 dsh 配置和工作目录，给每轮注入脱敏的记忆候选；工具执行由宿主 guard 拒绝。原问题和答复保存成功后才返回文本。相同 session、turn、问题重投返回原答复。dsh-turn 使用整个答复的持久化回执。

~~~powershell
$entry = Join-Path $env:APPDATA 'npm/node_modules/@deepseek-ai/dsh/lib/bin.js'
$env:EVERNOOK_TOKEN = (evernook pair $memoryRoot dsh-pilot capture recall | ConvertFrom-Json).token
'过几天要检查哪件事？' | evernook dsh-turn --dsh-entry $entry pilot turn-1
~~~

该入口使用 dsh 的 DeepSeek API 路由，需要在当前终端提供 DEEPSEEK_API_KEY。只提供可按 Normal 处理的问题。人设和画像的确认使用本机 evernook review。Web、TUI 和 Maneki 可经下面的协议接入。

### 在 dsh Web 对话中按需召回

按[试用说明](trial.md)安装 rc4 wheel 和 MCP 可选依赖，启动 EverNook 服务。dsh 0.2.2-rc.5 的 Web profile 可以通过 stdio MCP 加载 `mcp__evernook__recall`。在可信 PowerShell 中为它创建仅召回身份，把令牌写入已初始化的 owner-only 账本目录：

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

普通 `rpc context` 和默认 `mcp` 保留完整回执 ID 和原文跨度。单轮 `dsh-turn` 和 `mcp --compact` 给模型的投影省略空层、账本 ID 和检索元数据。预算按服务端完整记忆包的 UTF-8 字节计算。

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

### Maneki 或其他 Python 宿主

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

安装 rc4 后，在可信本机终端运行 `evernook inbox <账本目录>`，可按顺序查看本次打开时已有的待审提案。终端同时显示摘要、隐私级别、时间和被引用的整条原话。输入 `y` 同意、`n` 拒绝、回车跳过或 `q` 退出。每个决定单独保存；审查期间来源被撤回或版本已变化时，该项不会获批。对夹杂闲聊或带条件的事项，模型可给出简短提案，可信人员核对原话后决定。

可信交互层应向用户展示具体提案和此刻的依据。保存当前用户的明确确认消息，将 proposal 绑定到展示的提案 ID，并按意图设置 approve。随后使用独立 confirm 凭据提交同一个提案 ID、确认事件 ID 与同一批准值。一个确认只能绑定一条提案。confirm 凭据只进可信交互或维护终端。自动模型、MCP 和普通会话身份不得读取或持有。缺少独立可信交互凭据时，可在本机终端运行 evernook review <账本目录> <提案 ID>。核心人设和画像也可从可信本机编辑 Markdown 的用户设定区。

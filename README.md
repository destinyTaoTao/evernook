# EverNook · 忆栖

EverNook 为个人助理和 AI 桌宠提供共享的本地记忆。桌宠、终端和 IDE 可以连接同一个账本，延续人设、用户画像、未完成事项、共同经历、时态事实和可追查的原话。宿主管理对话和工具，EverNook 管理记忆及其来源。

**当前为开发预览。** 本机 Windows 固定 NTFS、Python 3.14 和 SQLite FTS5。使用新的空目录初始化。已有旧数据库目录会被拒绝。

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

目录内 views/ 下生成 SOUL.md、USER.md 和 ACTIVE.md。修改前两份的「用户设定」区后，通过 evernook import 导入，发生并发更新时重新导出并核对。ACTIVE.md 按生效状态生成。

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

安装 .[ann] 后，可用 ann-rebuild --models 构建由本机嵌入生成的可重建 ANN 索引。没有模型、依赖或索引时使用 SQLite FTS。安装 .[mcp] 后，evernook mcp 以只读 stdio MCP 提供召回。

- [宿主协议与接线样例](docs/hosts.md)
- [当前架构与运行边界](docs/current-architecture.md)
- [验收要求](docs/requirements.md)

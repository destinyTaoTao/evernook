# EverNook 重构实施计划

**目标** 交付一个使用新账本的跨宿主本地记忆引擎，替换旧源码、接口、基准及说明。

**设计** docs/superpowers/specs/2026-11-30-evernook-repositioning.md

**技术栈** Python 3.14、SQLite FTS5、本机认证 HTTP 和可选 stdio MCP、PyNaCl、可选 USearch。

## 约束

Python 单一实现。无旧表读写路径。真实数据不用于测试，远端默认关闭。所有模型输出未经信任。具体源版本、用户确认及隐私边界由存储和服务验证。真实宿主和两周日用为独立上线验收。

## 工作及验收

- [x] 账本和访问。models.py 定义 Event 和 EvidenceRef，ledger.py 提供 Ledger.create、pair、capture、append_stream、hide、pin、read。测试同源重投、跨角色或入口拒绝、重启回放、受保护正文隔离、来源撤回。
- [x] 记忆与投影。memory.py 提供 Memory.propose、decide、fact、context、export_views、import_view。测试双时间，错版拒绝，来源失效，确认隔离及文档回写。
- [x] 模型与生命周期。providers.py 按任务及隐私路由，meditation.py 从有界批次收集提案，模拟服务器检查脱敏、禁用跳转、Private 拒绝远端以及 Secret 排除。测试失败重试、重复运行、撤回后迟到结果、可靠用户确认。
- [x] 召回与宿主。由 SQLite FTS 先查 L2/L3，分配 L0/L1 和 L4 预算。vector.py 提供可选派生 ANN，身份与隐私按空间分离。service.py、cli.py、mcp_server.py 接同一核心。验证两个最小权限客户端跨进程采集与召回、索引重建，以及安装包。
- [x] 对外文档与交付。新 README、领域词汇与架构说明对应实际入口，旧模块和附属实验从本分支清除。审阅并重新运行全部相关回归，披露未完成的真实环境验收。

## 审阅重点

跨入口会话 ID 重合，重复或迟到回执，派生来源中途撤回，模型把引述当作用户同意，Secret 正文进入普通 WAL 或日志，导出的可读文档被当作指令，线上与本地身份混用，以及旧布局被误打开。

# 0.6.2 记忆质量验证

## 情境与版本追问

[固定九题](../benchmarks/src/situated/fixtures.rs)覆盖直接、间接、历史和克制回答。每道题使用单独的合成账本。以下命令默认不调用模型。

```powershell
cargo run --release --locked --bin evernook-eval -- situated --summary
cargo run --release --locked --bin evernook-eval -- situated --host
cargo run --release --locked --bin evernook-eval -- situated --host --probe venue/history
```

第一条保留原来的成对诊断。第二条经[单轮宿主](../benchmarks/src/situated/host.rs)实际采集、加密回环、检索、按需读取和保存答复。第三条只运行追问旧地点的题。给每条命令追加 `--dsh-entry <可信的 dsh 入口脚本>` 会将合成输入交给真实模型并产生费用。`--host` 不与 `--summary` 或 `--linked` 混用。

| 组别 | 模型看到的输入 | 如何解释 |
| --- | --- | --- |
| `current` | 单次常规上下文 | 包括追问历史在内，均不得出现被替代的旧地点 |
| `oracle` | 在常规输入上加入获授权的指定证据 | 衡量给足材料后的回答，不能作为自主检索成绩 |
| `host` | 实际 `run_turn` 交给模型的内容 | 由产品根据用户问题与当前键决定是否补查，评测不传入槽名、目标引文或标准答案 |

`context_reads` 和 `previous_reads` 记录该题生成前的实际调用数。`exact_original` 仅表示指定原句进入模型输入。历史题只问当时的地点，按需读取旧事实且不带旧原话可以答对。单次检索耗时与 `host_before_generation_ms` 不可直接比较，后者还包含采集、回执核对、可能的补查及构造输入。实际答案另按原题判据盲评。

以上三组均与 [#329](https://github.com/destinyTaoTao/evernook/issues/329) 的 64 个独立会话分开验收。

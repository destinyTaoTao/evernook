# 参与 EverNook

0.7.0 使用 Rust 2024 和一个根工作区锁文件。请从仓库根目录执行命令。把测试、运行资料与模型密钥放在仓库外的本机独立目录。默认回归使用合成账本、模拟提供方与本机回环连接，不读取个人聊天，也不需要模型账号。

## 开发环境

- 两端都需要 Git、稳定版 Rust、Cargo、rustfmt、Clippy、平台 C/C++ 工具链和带 npm、npx 的 Node.js。Node 用于宿主和前端测试及 Tauri 打包，桌面产品本身无需安装 Node。
- Windows x64 使用 MSVC、Visual Studio C++ Build Tools、WebView2、固定 NTFS 磁盘。命令示例使用 PowerShell 7。
- Apple Silicon 使用原生 arm64 终端和 Apple 开发工具。应用最低系统为 macOS 14。先确认 `uname -m` 输出 arm64。

## 原生回归

~~~powershell
cargo fmt --all --check
node --test tests/frontend.test.mjs apps/desktop/tests/capture.test.mjs tests/dsh/*.test.mjs tests/current-lookups.test.mjs
cargo build --locked -p evernook --bins
cargo test --workspace --locked --no-fail-fast
cargo clippy --workspace --locked --all-targets --no-deps -- -D warnings
$core = (Resolve-Path .\target\debug\evernook.exe).Path
cargo run --locked --bin evernook-installed -- $core
cargo run --locked --bin evernook-scale -- --core $core --smoke
cargo run --locked --bin evernook-scenarios -- all --offline
cargo run --locked --bin evernook-scenarios -- scenes --controls --plan-first --offline
cargo run --locked --bin evernook-eval -- situated --summary
cargo run --locked --bin evernook-eval -- profile
~~~

若设置了 `CARGO_TARGET_DIR`，请按实际构建目录填写绝对路径。macOS 使用 `"$PWD/target/debug/evernook"`。CI 每次推送至 main 时验证 Windows，手动触发 [Native regression](.github/workflows/native-regression.yml) 同时运行两个原生平台。

原生回归和 [Apple Silicon 打包检查](.github/workflows/check-apple-silicon.yml)默认使用 `macos-15`。遇到 ARM 运行机分配超时，可在手动触发两项工作流时都勾选 `macos_26`（命令行加 `-f macos_26=true`），使用 `macos-26`。两者均要求原生 arm64，部署目标仍是 macOS 14。记录实际使用的运行系统和提交。

| 改动 | 重点核对 |
| --- | --- |
| 原话与回执 | [存储回归](crates/storage/tests)、[提交后回执丢失](crates/host/tests/capture_recovery.rs)与重投，包含隐私等级和已删除来源 |
| 提案、纠正、召回 | [记忆回归](crates/memory/tests)的授权、事实版本、引文、当前与历史、热度、视图和字节预算 |
| 模型与调度 | [模型回归](crates/models/tests)的来源、发送授权、租约、长原话、分区、嵌入及失败恢复 |
| CLI、桌面和宿主 | [CLI 回归](apps/cli/tests)、[宿主回归](crates/host/tests)、[安装后黑盒](benchmarks/src/installed)与真实交互 |
| 试用与打包 | [试用回归](apps/trial/tests)、[打包器](apps/packaging/src)、[映像接收](apps/transfer/tests)和平台工作流 |

离线场景核查合成材料与调用约束。情境和画像评估会报告诊断指标，不能代替真实回答评分。`evernook-quality` 和 `evernook-assess` 的 [#329 验证](docs/quality-0.6.md)要求先冻结对照、再独立运行并盲评。仅在已有授权和费用预算时运行真实模型。不要将模型日志、冻结原始数据、令牌或本机路径写入仓库。

## 构建桌面安装包

打包器仅接受仓库外全新的绝对目录，父目录需已存在。源码从 Git 已追踪文件复制，构建输入有未暂存修改时会拒绝打包。建议从干净提交构建。打包会使用锁定的 Rust 依赖、指定版本的 Tauri CLI 和平台工具，首次下载需要网络。

~~~powershell
$out = Join-Path $env:LOCALAPPDATA 'EverNook-Build-0.7.0'
cargo run --locked --release -p evernook-package -- $out --with-webview2
Get-Content -LiteralPath "$out\packages\SHA256SUMS"
~~~

去掉 `--with-webview2` 只生成常规安装包和终端包。加上它会额外生成含 WebView2 离线运行库的安装包，核查微软签名。打包同时运行 release 桌面测试和实际程序的隔离黑盒。交付文件在 `packages`，可直接验证的目录为 `desktop` 和 `terminal`，无需分发构建缓存、测试程序或源码副本。Windows 安装和卸载另由[隔离工作流](.github/workflows/check-windows-package.yml)验证。不要在仍有配对宿主运行的个人环境做覆盖安装测试。

Windows 打包器对内核、MCP 和试用工具固定使用 `x86_64-pc-windows-msvc` 和静态 CRT。该次构建覆盖外部 Rust 编译标志，宿主工具和 Tauri 分开构建。Windows CI 用 `dumpbin /dependents` 核对安装后的桌面、内核、MCP 与解压后的三个终端程序，拒绝直接依赖 MSVC 可再发行运行库、Python 或 Node DLL 的程序。Windows 系统组件和桌面所需的 WebView2 仍需可用。

### 在 Apple Silicon 上构建

~~~sh
export MACOSX_DEPLOYMENT_TARGET=14.0
out="$HOME/EverNook-Build-0.7.0"
cargo run --locked --release -p evernook-package -- "$out"
(cd "$out/packages" && shasum -a 256 --check SHA256SUMS)
~~~

构建会挂载并检查 DMG、arm64 主程序、核心与 MCP、资源和临时签名，退出时卸载。仅在独立的 [Apple Silicon 工作流](.github/workflows/check-apple-silicon.yml)中还会实际启动并关闭桌面程序。临时签名不包含 Developer ID 或公证。

### 可选取回 Apple Silicon 交付包

接收目录、密封输入和明文输出都使用仓库外的本机绝对路径，父目录须已存在。接收目录和明文输出必须是新路径。

从仓库根目录运行 `cargo run --locked --release -p evernook-transfer -- prepare <全新专用目录>` 生成本次构建的接收密钥，只把标准输出的 64 位十六进制公钥填入工作流的 `recipient`。私钥只能保存在本机。未填写公钥时不上传。填写后默认只取回 DMG，勾选 `include_terminal` 可一并取回终端 ZIP。工作流会实际解压终端包，核对三个程序的架构、执行权限和内容，运行黑盒检查。所选文件分别加上 `.sealed` 后缀，密封归档保留一天。

核对所选仓库、提交、工作流结论及归档摘要。解压后从该构建的可信日志取得每个原始文件的 SHA-256，逐个执行 `cargo run --locked --release -p evernook-transfer -- receive <接收目录> <密封文件> <原始摘要> <新的目标文件>`。再次核对明文摘要。密封只保障传输保密，不能替代发布者签名。

## 性能与交付

~~~powershell
$bin = Join-Path $out 'target\release'
$mcp = Join-Path $out 'desktop\core\evernook-mcp.exe'
$core = Join-Path $out 'desktop\core\EverNookCore.exe'
& "$bin\evernook-bench.exe" --enforce --mcp $mcp $core
& "$bin\evernook-scale.exe" --core $core
~~~

内存基准使用真实常驻服务和五个独立读端，规模基准检查四类查询的原文及引用。两者使用不同的样本和计量口径，详见 [Rust 架构决策](docs/adr/0001-rust-workspace.md)。安装和数据切换见[桌面说明](docs/desktop.md)。

旧版构建记录留在 [0.5.2 的贡献指南](https://github.com/destinyTaoTao/evernook/blob/78aa8fd8736c2c14cd8387e18850d49a87cc3d60/CONTRIBUTING.md)。回查旧实现时使用单独目录和测试账本，禁止新旧服务共写同一库。

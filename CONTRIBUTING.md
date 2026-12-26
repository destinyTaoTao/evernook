# 参与 EverNook

使用 Python 3.14 的隔离虚拟环境。运行资料保存在仓库外，无真实对话、模型密钥或凭据测试样本。

~~~powershell
python -m pip install -e ".[dev,mcp,ann]"
python -m unittest discover -s tests -v
python -m mypy
python -I -B -X utf8 scripts/check_desktop.py --installed
~~~

可选 ANN 用例要求 ann 依赖。模型测试使用本机合成端点或确定性响应，无需真实模型账号。修改授权、账本和更正时，覆盖故障和重试路径并报告对应命令。

## 构建桌面内核

使用目标架构的标准 CPython 3.14、uv 和 Git。在原生 Windows x64 或 macOS arm64 上分别构建。以下命令从源码仓库根目录执行，第二条命令需要测试环境已安装 `.[mcp]`。

~~~powershell
$build = Join-Path $env:LOCALAPPDATA 'EverNook-Build\desktop-core'
python -I -B -X utf8 scripts/freeze_core.py $build
python -I -B -X utf8 scripts/check_desktop.py (Join-Path $build 'dist\EverNookCore\EverNookCore.exe')
~~~

输出必须是仓库外不存在的目录。只分发 `dist/EverNookCore` 整个目录，勿分发构建环境。Windows 使用 `scripts/windows-mcp.txt` 和 `scripts/windows-freeze.txt`，macOS 使用 `scripts/macos-desktop.txt`，依赖均按散列安装。已有全套 wheel 且 uv 已缓存构建后端时，给构建命令添加 `--offline` 和一个或多个 `--wheelhouse <目录>`。冻结后的 MCP 和钩子片段直接调用随包内核，源码版仍使用当前 Python 解释器。

验收在临时目录创建合成账本，通过生成的配置运行 Claude 钩子和只读 MCP。回环模拟模型从采集的原话生成事实提案。测试通过桌面管道确认、更正、记录变化与整轮撤回，通过 MCP 召回拿到事实键后核验当前值和前一有效版本。Windows 子进程的 PATH 仅包含系统目录。该测试未启动真实 Claude 或使用付费模型，也不覆盖安装器和平台签名。

## 验证 Rust 桌面端

Windows 需要 Rust 的 x64 MSVC 工具链、Visual Studio C++ Build Tools 和 WebView2。桌面界面使用本地静态资源，不需要前端开发服务器。以下命令接上一步，`$build` 必须位于仓库外。

~~~powershell
$env:EVERNOOK_TEST_CORE = Join-Path $build 'dist\EverNookCore\EverNookCore.exe'
$env:CARGO_TARGET_DIR = Join-Path $build 'rust'
Push-Location desktop
cargo fmt --check
cargo clippy --release --locked --features custom-protocol --all-targets -- -D warnings
cargo test --release --locked --features custom-protocol -- --include-ignored
Pop-Location
~~~

最后一项会启动真实内核，验证独占端口、写入、重启重试和退出。默认不带 `--include-ignored` 时只验证无内核的测试。图标来自 `desktop/ui/mark.svg`，可用 Tauri CLI 的 `icon` 在临时目录重新生成后更新桌面图标。

## 构建桌面安装包

在仓库根目录使用安装了 `.[mcp]` 的 CPython 3.14 环境，准备上述编译工具、Git、uv、Node.js 和 npx。安装器与开发工具下载需要网络。以下命令会在全新的外部目录内构建、验收冻结内核，逐项执行 Rust 测试，再用指定版本的 Tauri CLI 生成当前用户安装包。

~~~powershell
$out = Join-Path $env:LOCALAPPDATA 'EverNook-Build\desktop-0.5.2'
python -I -B -X utf8 scripts/build_desktop.py $out --with-webview2
~~~

`packages` 下包含小包、带 WebView2 的离线包和 `SHA256SUMS`。省略 `--with-webview2` 只生成小包。脚本会检查离线组件的微软签名。已缓存构建后端且已有全部依赖 wheel 时，可加 `--offline-core --wheelhouse <目录>`，只影响 Python 构建。工作区的已跟踪修改会参与构建，安装包交付建议使用干净检出。不会安装或上传产物。

发布前在无既有安装的 Windows 测试环境核验非空目录保护、空目录安装、桌面与开始菜单入口、合成手记和宿主配置。用 `scripts/check_desktop.py` 检查安装目录中的 `core\EverNookCore.exe`。覆盖安装和卸载分别在应用运行、仅 MCP 运行、均已退出三种状态下测试。静默卸载的启动进程可能先返回，应同时核对注册信息、文件和进程。重装后用原配置召回先前合成手记。用户说明见[桌面安装与旧版迁移](docs/desktop.md)。

### 在 Apple Silicon 上构建

目标系统为 macOS 14 及以上的 arm64 Mac。在原生终端准备 Xcode 命令行工具、稳定版 Rust、Node.js、Git、uv 和 CPython 3.14。请勿使用 Rosetta 环境。使用带 FTS5 的 Python 和本机支持所有权的卷。

~~~sh
set -e
test "$(uname -m)" = arm64
work="$(mktemp -d)"
uv venv --python 3.14 "$work/check"
source "$work/check/bin/activate"
uv pip install --require-hashes --only-binary=:all: -r scripts/macos-desktop.txt
uv pip install --no-deps .
uv pip check
(cd tests && python -m unittest -v test_macos test_desktop test_agents test_backup)
MACOSX_DEPLOYMENT_TARGET=14.0 python -I -B -X utf8 scripts/build_desktop.py "$work/build"
(cd "$work/build/packages" && shasum -a 256 --check SHA256SUMS)
~~~

构建器为本机验证使用 ad hoc 签名，保留内核框架的符号链接。它只读挂载生成的磁盘映像，核对应用标识、最低系统版本、架构与签名完整性，并再次从映像中运行内核验收。仅在隔离的测试机上追加 `python -I -B -X utf8 scripts/check_dmg.py "$work"/build/packages/*.dmg --launch`，检查桌面启动、临时配对与退出。此项需要图形会话和空闲的 18765 端口。

仓库的 [Apple Silicon 手动检查](.github/workflows/check-apple-silicon.yml) 在 GitHub 的 macOS 运行器执行上述流程并检查桌面启动。只处理合成数据，默认不上传产物。正式外部分发还需要 Developer ID 签名、公证及隔离下载后的安装测试。

### 可选取回同一份 DMG

在已安装项目的本机环境生成一次性接收目录，只把输出的公钥填入手动运行的 `recipient` 字段。私钥仅保存在指定目录。运行成功后，下载该次运行的 `apple-silicon-sealed` 并解压到仓库外。上传内容只有加密后的映像，保留一天。以下示例使用 PowerShell。

~~~powershell
$receiver = Join-Path $env:LOCALAPPDATA 'EverNook-Build\receiver-0.5.2'
python -I -B -X utf8 scripts/dmg_transfer.py prepare $receiver
# 从相应提交的构建日志核对原始 DMG 的 SHA-256，再执行接收
python -I -B -X utf8 scripts/dmg_transfer.py receive $receiver <密文绝对路径> <原始DMG的SHA256> <新的DMG绝对路径>
~~~

必须使用全新的接收目录，且父目录已存在。请保管好目录中的 `recipient.key`，不要把私钥填入工作流或提交仓库。接收脚本在解封并比对摘要后才写入新文件。加密仅限制谁能读取，不能证明发布者身份。

## 构建 Windows x64 离线包

以下流程生成需自备 Python 的终端 ZIP，与桌面安装包分开。

在固定 NTFS 磁盘上使用标准 CPython 3.14、Git、uv 和独立虚拟环境，从仓库根目录运行。用全新输出目录，避免混入旧包。下载步骤按 SHA-256 核对清单中的 30 个 MCP 运行时依赖。已有这些 wheel 时可复用本机目录。

~~~powershell
$base = Join-Path $env:LOCALAPPDATA 'EverNook-Build'
$wheels = Join-Path $base 'wheels'
python -m pip download --only-binary=:all: --no-deps --require-hashes -r scripts/windows-mcp.txt -d $wheels
if ($LASTEXITCODE) { throw '依赖未备齐' }
python -I -B -X utf8 scripts/build_local.py (Join-Path $base 'rc2') --wheelhouse $wheels --offline
~~~

`--offline` 要求 uv 已缓存 `setuptools==80.9.0`。首次构建且本机无缓存时去掉该选项。构建器只打包 Git 跟踪的应用源码、声明的静态资源和指定示例，核验安装清单后输出 ZIP 与外部 `SHA256SUMS`。交付前用新目录验证完整安装、命令行、观察台与 stdio MCP。此包包含 MCP，不含 Python、宿主、模型、ANN 或开发依赖。

验证可复现性时，固定 Python、uv、构建后端及依赖 wheel，在两个全新目录分别用 `git clone -c core.autocrlf=true` 和 `git clone -c core.autocrlf=false -c core.eol=lf` 检出同一提交。用 `git ls-files --eol src/evernook/web/index.html` 核对工作树分别为 CRLF 和 LF。用上面的命令分别构建到不同输出目录，比较外层 ZIP 和包内 `SHA256SUMS`。构建时在临时目录将应用源码和静态资源的 CRLF 统一为 LF，逐文件核对 wheel。工作树内容保持原样，已跟踪文件的其他本地修改会进入构建。

# 参与 EverNook

使用 Python 3.14 的隔离虚拟环境。运行资料保存在仓库外，无真实对话、模型密钥或凭据测试样本。

~~~powershell
python -m pip install -e ".[dev,mcp,ann]"
python -m unittest discover -s tests -v
python -m mypy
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

验收在临时目录创建合成账本，通过真实的生成配置运行 Claude 钩子和只读 MCP。Windows 子进程的 PATH 仅包含系统目录。该测试未启动真实 Claude 或使用付费模型，也不覆盖安装器和平台签名。

## 构建 Windows x64 离线包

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

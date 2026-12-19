# 参与 EverNook

使用 Python 3.14 的隔离虚拟环境。运行资料保存在仓库外，无真实对话、模型密钥或凭据测试样本。

~~~powershell
python -m pip install -e ".[dev,mcp,ann]"
python -m unittest discover -s tests -v
python -m mypy
~~~

可选 ANN 用例要求 ann 依赖。模型测试使用本机合成端点或确定性响应，无需真实模型账号。修改授权、账本和更正时，覆盖故障和重试路径并报告对应命令。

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

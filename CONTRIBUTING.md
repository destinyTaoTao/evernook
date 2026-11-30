# 参与 EverNook

使用 Python 3.14 的隔离虚拟环境。运行资料保存在仓库外，无真实对话、模型密钥或凭据测试样本。

~~~powershell
python -m pip install -e ".[dev,mcp,ann]"
python -m unittest discover -s tests -v
python -m mypy
~~~

可选 ANN 用例要求 ann 依赖。模型测试使用本机合成端点或确定性响应，无需真实模型账号。修改授权、账本和更正时，覆盖故障和重试路径并报告对应命令。

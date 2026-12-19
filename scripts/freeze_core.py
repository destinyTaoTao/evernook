"""Build the native desktop sidecar outside the checkout, using only pinned binary wheels."""

import argparse
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tomllib

sys.path.insert(0, str(Path(__file__).resolve().parent))
from build_local import ROOT, application, digest


def freeze(out: Path, wheelhouses: list[Path], offline: bool) -> Path:
    target = sys.platform, platform.machine().lower()
    if sys.version_info[:2] != (3, 14) or sys.maxsize <= 2**32:
        raise ValueError("requires_cpython_314_64bit")
    if target == ("win32", "amd64"):
        locks = ["windows-mcp.txt", "windows-freeze.txt"]
        interpreter = "Scripts/python.exe"
        name = "EverNookCore.exe"
    elif target == ("darwin", "arm64"):
        locks = ["macos-desktop.txt"]
        interpreter = "bin/python"
        name = "EverNookCore"
    else:
        raise ValueError("unsupported_desktop_target")
    out = out.resolve()
    if out.is_relative_to(ROOT):
        raise ValueError("external_new_output_required")
    out.mkdir(parents=True)
    version = tomllib.loads((ROOT / "pyproject.toml").read_text(encoding="utf-8"))["project"]["version"]
    wheel = application(out, offline)
    lock = f"evernook[mcp]=={version} --hash=sha256:{digest(wheel)}\n"
    for file in locks:
        lock += (ROOT / "scripts" / file).read_text(encoding="ascii") + "\n"
    (out / "requirements.txt").write_text(lock, encoding="ascii")
    python = out / "env" / interpreter
    flags = ["--offline", "--no-index"] if offline else ["--default-index", "https://pypi.org/simple"]
    for folder in [out, *wheelhouses]:
        flags.extend(["--find-links", str(folder.resolve(strict=True))])
    subprocess.run(["uv", "--no-config", "venv", "--offline", "--python", sys.executable, out / "env"],
                   cwd=out, check=True)
    subprocess.run(["uv", "--no-config", "pip", "install", "--python", python, "--require-hashes",
                    "--only-binary", ":all:", *flags, "-r", "requirements.txt"], cwd=out, check=True)
    subprocess.run(["uv", "--no-config", "pip", "check", "--offline", "--python", python], cwd=out, check=True)
    entry = out / "main.py"
    entry.write_text("from evernook.cli import main\nraise SystemExit(main())\n", encoding="utf-8")
    subprocess.run([python, "-I", "-B", "-X", "utf8", "-m", "PyInstaller", "--log-level", "WARN",
                    "--onedir", "--console", "--noupx", "--name", "EverNookCore",
                    "--collect-data", "evernook", "--recursive-copy-metadata", "mcp",
                    "--recursive-copy-metadata", "pynacl", "--hidden-import", "anyio._backends._asyncio", entry],
                   check=True, cwd=out, env={**os.environ, "PYINSTALLER_CONFIG_DIR": str(out / "cache")})
    core = out / "dist" / "EverNookCore"
    shutil.copyfile(ROOT / "LICENSE", core / "LICENSE")
    license_file = next((path for path in (Path(sys.base_prefix) / "LICENSE.txt",
                                           Path(os.__file__).parent / "LICENSE.txt") if path.is_file()), None)
    if license_file is None:
        raise ValueError("missing_python_license")
    shutil.copyfile(license_file, core / "LICENSE-Python.txt")
    binary = core / name
    subprocess.run([binary, "--help"], cwd=out, stdout=subprocess.DEVNULL, timeout=20, check=True)
    return binary


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("output", type=Path)
    parser.add_argument("--wheelhouse", type=Path, action="append", default=[])
    parser.add_argument("--offline", action="store_true")
    args = parser.parse_args()
    print(freeze(args.output, args.wheelhouse, args.offline))

"""Install a verified local bundle into a new Windows directory using only stdlib and bundled wheels."""

import argparse
import hashlib
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import sysconfig
import venv


def verify(bundle: Path) -> str:
    expected = set()
    for line in (bundle / "SHA256SUMS").read_text(encoding="ascii").splitlines():
        match = re.fullmatch(r"([0-9a-f]{64})  ([a-zA-Z0-9_+.-]+(?:/[a-zA-Z0-9_+.-]+)*)", line)
        if not match:
            raise ValueError("invalid_manifest")
        digest, name = match.groups()
        if (any(component in (".", "..") or component.endswith(".") for component in name.split("/"))
                or name.lower() in expected or name.lower() == "sha256sums"):
            raise ValueError("invalid_manifest")
        item = bundle / name
        if item.resolve() != item or not item.is_file():
            raise ValueError("missing_or_unsafe_file " + name)
        with item.open("rb") as stream:
            if hashlib.file_digest(stream, "sha256").hexdigest() != digest:
                raise ValueError("checksum_mismatch " + name)
        expected.add(name.lower())
    for item in bundle.rglob("*"):
        if item.is_symlink() or item.is_junction():
            raise ValueError("unsafe_path")
        if item.is_file() and item.relative_to(bundle).as_posix().lower() not in expected | {"sha256sums"}:
            raise ValueError("unexpected_file")
    required = {"install.py", "install.cmd", "templates/open-evernook.cmd", "guide.txt", "requirements.txt",
                "license", "dsh-recall.yml", "docs/hosts.md", "docs/trial.md", "examples/dsh_trial.py",
                "examples/trial_daily.py", "examples/open-daily.cmd",
                "examples/dsh_trial_guard.mjs", "examples/open-trial.cmd", "examples/open-watch.cmd",
                "examples/review-inbox.cmd", "examples/capture-session.cmd", "examples/models.example.json"}
    wheels = [n for n in expected if n.startswith("evernook-") and n.endswith(".whl")]
    if not required <= expected or len(wheels) != 1 or not any(n.startswith("wheels/") for n in expected):
        raise ValueError("incomplete_bundle")
    version = re.fullmatch(r"evernook-([0-9]+\.[0-9]+\.[0-9]+(?:rc[0-9]+)?)-py3-none-any\.whl", wheels[0])
    if not version:
        raise ValueError("invalid_version")
    return version[1]


def install(bundle: Path, target: Path, version: str) -> None:
    if os.path.lexists(target):
        raise ValueError("target_exists  已保留现有目录。可打开已有的 Open-EverNook.cmd 或指定新目录。")
    target = target.resolve()
    if target.is_relative_to(bundle) or any((p / ".git").exists() for p in target.parents):
        raise ValueError("choose_a_separate_directory")
    target.mkdir(parents=True)
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith(("PIP_", "PYTHON"))}
    env["PIP_CONFIG_FILE"] = os.devnull
    runtime = target / "venv"
    venv.EnvBuilder(with_pip=True).create(runtime)
    python = runtime / "Scripts/python.exe"

    def run(*args: str) -> None:
        subprocess.run([python, "-I", "-B", "-X", "utf8", *args], cwd=bundle, env=env, check=True)

    run("-m", "pip", "--isolated", "--disable-pip-version-check", "--no-input", "--no-cache-dir",
        "install", "--no-index", "--only-binary=:all:", "--require-hashes", "--find-links", ".",
        "--find-links", "wheels", "-r", "requirements.txt")
    run("-m", "pip", "--isolated", "--disable-pip-version-check", "check")
    run("-c", "from importlib.metadata import version; import sys, mcp, evernook.cli; "
        "from evernook.platform.paths import external; from pathlib import Path; "
        "external(Path(sys.argv[2])); sys.exit(version('evernook') != sys.argv[1])", version, str(target))
    for name in ("Guide.txt", "LICENSE"):
        shutil.copyfile(bundle / name, target / name)
    shutil.copytree(bundle / "docs", target / "docs")
    shutil.copytree(bundle / "examples", target / "examples")
    shutil.copyfile(bundle / "dsh-recall.yml", target / "dsh-recall.yml")
    shutil.copyfile(bundle / "templates/Open-EverNook.cmd", target / "Open-EverNook.cmd")
    print("已完成离线安装。双击以下文件启动。", target / "Open-EverNook.cmd", sep="\n")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--verify", action="store_true", help="Check every bundle file without installing")
    parser.add_argument("--target", type=Path, help="New installation directory outside any checkout")
    args = parser.parse_args()
    bundle = Path(__file__).resolve().parent
    try:
        if (sys.version_info[:2] != (3, 14) or sysconfig.get_platform() != "win-amd64"
                or sysconfig.get_config_var("Py_GIL_DISABLED")):
            raise ValueError("requires_windows_x64_python_3.14")
        version = verify(bundle)
        print(f"EverNook {version} 文件校验通过。", flush=True)
        if args.verify:
            return 0
        target = args.target or Path(os.environ["LOCALAPPDATA"]) / "EverNook-Local" / version
        install(bundle, target, version)
        return 0
    except (OSError, KeyError, ValueError, subprocess.CalledProcessError) as error:
        print("安装未完成。", error, file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())

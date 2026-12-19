"""Package the desktop shell with the exact frozen runtime it was tested with."""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tomllib

sys.path.insert(0, str(Path(__file__).resolve().parent))
from build_local import ROOT, digest
from freeze_core import freeze

CLI = "@tauri-apps/cli@2.13.1"


def stage_desktop(destination: Path) -> str:
    # Tauri embeds everything under ui/. Keep untracked local files and caches out.
    files = subprocess.check_output(["git", "ls-files", "-z", "--", "desktop"], cwd=ROOT)
    for entry in files.decode("utf-8").split("\0"):
        if not entry:
            continue
        source = ROOT / entry
        if source.resolve() != source or not source.is_file():
            raise ValueError("unexpected_desktop_source")
        target = destination / Path(entry).relative_to("desktop")
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source, target)
    version = tomllib.loads((destination / "Cargo.toml").read_text(encoding="utf-8"))["package"]["version"]
    if version != tomllib.loads((ROOT / "pyproject.toml").read_text(encoding="utf-8"))["project"]["version"]:
        raise ValueError("desktop_version_mismatch")
    return version


def check_webview(target: Path) -> None:
    installer, = (target / ".tauri" / "x64").rglob("MicrosoftEdgeWebView2RuntimeInstallerX64.exe")
    # A PS7 parent may pass an incompatible Microsoft.PowerShell.Security module to Windows PowerShell.
    shell = Path(os.environ["SystemRoot"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
    subprocess.run([shell, "-NoProfile", "-NonInteractive", "-Command",
                    "$ErrorActionPreference='Stop'; $env:PSModulePath=$PSHOME+'\\Modules'; "
                    "$s=Get-AuthenticodeSignature -LiteralPath $env:EN_WEBVIEW2_FILE; "
                    "if ($s.Status -ne 'Valid' -or $s.SignerCertificate.Subject -notmatch '^CN=Microsoft Corporation,') "
                    "{throw 'WebView2 installer is not signed by Microsoft or did not pass verification'}"],
                   env={**os.environ, "EN_WEBVIEW2_FILE": str(installer)}, check=True)


def build(out: Path, wheelhouses: list[Path], offline_core: bool, with_webview2: bool) -> None:
    out = out.resolve()
    if out.is_relative_to(ROOT):
        raise ValueError("external_new_output_required")
    out.mkdir(parents=True)
    source = out / "desktop"
    version = stage_desktop(source)
    core = freeze(out / "frozen", wheelhouses, offline_core)
    subprocess.run([sys.executable, "-I", "-B", "-X", "utf8", ROOT / "scripts/check_desktop.py", core],
                   check=True, cwd=out)

    target = out / "target"
    env = {**os.environ, "CARGO_TARGET_DIR": str(target), "EVERNOOK_TEST_CORE": str(core)}
    cli = shutil.which("npx.cmd" if sys.platform == "win32" else "npx")
    if not cli:
        raise ValueError("node_and_npx_required")
    subprocess.run(["cargo", "test", "--locked", "--release", "--features", "custom-protocol", "--",
                    "--include-ignored"], cwd=source, env=env, check=True)
    release = out / "packages"
    release.mkdir()
    installers = []
    for full in ([False, True] if with_webview2 and sys.platform == "win32" else [False]):
        if sys.platform == "win32":
            bundle = {"resources": {core.parent.as_posix() + "/": "core/"}}
            kind = "nsis"
            suffix = "Windows-x64-" + ("Offline-" if full else "") + "Setup.exe"
            if full:
                bundle["windows"] = {"webviewInstallMode": {"type": "offlineInstaller", "silent": True}}
        else:
            kind = "dmg"
            suffix = "macOS-arm64.dmg"
            # Copy the entire PyInstaller tree so framework symlinks survive packaging.
            bundle = {"macOS": {"files": {"Resources/core": str(core.parent)}, "signingIdentity": "-"}}
        (out / "bundle.json").write_text(json.dumps({"bundle": bundle}), encoding="utf-8")
        subprocess.run([cli, "--yes", "--package", CLI, "tauri", "build", "--ci", "--config",
                        "../bundle.json", "--bundles", kind, "--", "--locked"], check=True, cwd=source, env=env)
        if full:
            check_webview(target)
        artifact, = (target / "release" / "bundle" / kind).glob("*-setup.exe" if kind == "nsis" else "*.dmg")
        if kind == "dmg":
            from check_dmg import check
            check(artifact, launch=os.environ.get("GITHUB_ACTIONS") == "true")
        dest = release / f"EverNook-{version}-{suffix}"
        shutil.copyfile(artifact, dest)
        installers.append(dest)
    (release / "SHA256SUMS").write_text("".join(f"{digest(item)}  {item.name}\n" for item in installers),
                                       encoding="ascii", newline="\n")
    print(release)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("output", type=Path)
    parser.add_argument("--wheelhouse", type=Path, action="append", default=[])
    parser.add_argument("--offline-core", action="store_true", help="Use existing wheels for the Python build only")
    parser.add_argument("--with-webview2", action="store_true", help="Also make a Windows installer with the offline runtime")
    args = parser.parse_args()
    build(args.output, args.wheelhouse, args.offline_core, args.with_webview2)

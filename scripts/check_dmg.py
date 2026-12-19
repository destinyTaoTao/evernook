"""Mount a locally built Apple Silicon disk image and test its actual contents."""

import argparse
import json
import os
from pathlib import Path
import plistlib
from socket import socket
import subprocess
import sys
from tempfile import TemporaryDirectory
import time


def check_window(app: Path, binary: Path, core: Path, work: Path) -> None:
    # Only run this on an isolated Mac with no other EverNook instance.
    with socket() as probe:
        probe.bind(("127.0.0.1", 18765))
    root = work / "桌面 启动"
    subprocess.run([core, "init", root], check=True, stdout=subprocess.DEVNULL, timeout=20)
    subprocess.run([core, "connect", root, "generic", "--port", "18765"], check=True,
                   stdout=subprocess.DEVNULL, timeout=20)
    with subprocess.Popen([binary, "--data-dir", root], cwd=app.parent) as desktop:
        try:
            deadline = time.monotonic() + 45
            while time.monotonic() < deadline:
                if desktop.poll() is not None:
                    raise RuntimeError("desktop_exited_early")
                with socket() as probe:
                    probe.settimeout(0.5)
                    if probe.connect_ex(("127.0.0.1", 18765)) == 0:
                        break
                time.sleep(.25)
            else:
                raise RuntimeError("desktop_service_not_started")
            state = subprocess.check_output([core, "agent-status", root / "agent-generic"], timeout=15)
            if json.loads(state)["recall"] != "ok":
                raise RuntimeError("desktop_pairing_failed")
            # NSRunningApplication targets just the launched process and requests normal termination.
            script = ('ObjC.import("AppKit"); '
                      f'$.NSRunningApplication.runningApplicationWithProcessIdentifier({desktop.pid}).terminate')
            subprocess.run(["/usr/bin/osascript", "-l", "JavaScript", "-e", script], check=True, timeout=8)
            if desktop.wait(timeout=15):
                raise RuntimeError("unclean_desktop_exit")
        finally:
            if desktop.poll() is None:
                desktop.kill()
                desktop.wait()
    with socket() as probe:
        probe.settimeout(1)
        if probe.connect_ex(("127.0.0.1", 18765)) == 0:
            raise RuntimeError("desktop_service_still_running")
    print("PASS: native desktop startup, paired host and shutdown")


def check(dmg: Path, *, launch: bool) -> None:
    if sys.platform != "darwin" or os.uname().machine != "arm64":
        raise RuntimeError("native_apple_silicon_required")
    with TemporaryDirectory(prefix="en-dmg-") as folder:
        work = Path(folder).resolve()
        mount = work / "mounted"
        mount.mkdir()
        subprocess.run(["hdiutil", "attach", "-readonly", "-nobrowse", "-noautoopen", "-mountpoint", mount,
                        dmg.resolve(strict=True)], check=True, timeout=90)
        try:
            app, = mount.glob("*.app")
            with (app / "Contents/Info.plist").open("rb") as stream:
                info = plistlib.load(stream)
            if info["CFBundleIdentifier"] != "com.evernook.desktop" or info["LSMinimumSystemVersion"] != "14.0":
                raise RuntimeError("unexpected_bundle_metadata")
            desktop = app / "Contents/MacOS" / info["CFBundleExecutable"]
            core = app / "Contents/Resources/core/EverNookCore"
            for executable in (desktop, core):
                if not os.access(executable, os.X_OK) or not executable.resolve(strict=True).is_relative_to(app):
                    raise RuntimeError("invalid_bundled_executable")
                subprocess.run(["lipo", executable, "-verify_arch", "arm64"], check=True)
            subprocess.run(["codesign", "--verify", "--deep", "--strict", app], check=True)
            subprocess.run([sys.executable, "-I", "-B", "-X", "utf8", Path(__file__).with_name("check_desktop.py"),
                            core], check=True, timeout=130)
            if launch:
                check_window(app, desktop, core, work)
        finally:
            subprocess.run(["hdiutil", "detach", mount], check=True, timeout=60)
    print("PASS: mounted DMG, architecture, signature integrity and bundled core")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("dmg", type=Path)
    parser.add_argument("--launch", action="store_true", help="Also start the desktop on an isolated Mac")
    args = parser.parse_args()
    check(args.dmg, launch=args.launch)

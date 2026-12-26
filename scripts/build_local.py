"""Build the Windows x64 wheel and a checksummed offline kit outside the checkout."""

import argparse
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
import tomllib
from zipfile import ZipFile, ZipInfo, ZIP_DEFLATED


ROOT = Path(__file__).resolve().parents[1]


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def application(out: Path, offline: bool) -> Path:
    expected: dict[str, bytes] = {}
    with TemporaryDirectory(dir=out) as tmp:
        source = Path(tmp)
        tracked = subprocess.check_output(
            ["git", "ls-files", "-z", "--", "src/evernook", "pyproject.toml", "README.md", "LICENSE"], cwd=ROOT)
        for item in tracked.decode("utf-8").split("\0"):
            if not item:
                continue
            path = ROOT / item
            if path.resolve() != path or path.suffix not in {".py", ".toml", ".md", ".html", ".css", ".js", ".sql", ""}:
                raise ValueError("unexpected_source_file " + item)
            (source / item).parent.mkdir(parents=True, exist_ok=True)
            # A clean Git status can still hide CRLF differences across Windows checkouts.
            content = path.read_bytes().replace(b"\r\n", b"\n")
            (source / item).write_bytes(content)
            if item.startswith("src/evernook/"):
                expected[item.removeprefix("src/")] = content
        flags = ["--offline"] if offline else []
        # Keep build metadata (including uv's .gitignore) out of the kit.
        built = source / "dist"
        subprocess.run(["uv", "build", "--wheel", "--python", sys.executable, "--out-dir", built, *flags],
                       cwd=source, check=True, env={**os.environ, "SOURCE_DATE_EPOCH": "315532800"})
        candidate, = built.glob("evernook-*.whl")
        wheel = out / candidate.name
        shutil.copyfile(candidate, wheel)
    with ZipFile(wheel) as archive:
        required = {"evernook/" + name for name in
                    ("schema.sql", "web/index.html", "web/watch.css", "web/watch.js", "web/explorer.js", "web/graph.js")}
        packaged = [name for name in archive.namelist() if name.startswith("evernook/")]
        if not required <= expected.keys() or sorted(packaged) != sorted(expected):
            raise ValueError("invalid_package_contents")
        for name, content in expected.items():
            if archive.read(name) != content:
                raise ValueError("invalid_resource " + name)
    return wheel


def dependencies(folder: Path, wheels: Path) -> str:
    lock = (ROOT / "scripts/windows-mcp.txt").read_text(encoding="ascii")
    wanted = {line.split("--hash=sha256:")[1] for line in lock.splitlines() if line and not line.startswith("#")}
    wheels.mkdir()
    for candidate in sorted(folder.glob("*.whl")):
        fingerprint = digest(candidate)
        if fingerprint in wanted:
            shutil.copyfile(candidate, wheels / candidate.name)
            wanted.remove(fingerprint)
    if wanted:
        raise ValueError(f"missing_or_changed_wheels {len(wanted)}")
    return lock


def build(out: Path, wheelhouse: Path, offline: bool) -> Path:
    out = out.resolve()
    if out.is_relative_to(ROOT) or not wheelhouse.is_dir():
        raise ValueError("use_external_output_and_valid_wheelhouse")
    out.mkdir()
    version = tomllib.loads((ROOT / "pyproject.toml").read_text(encoding="utf-8"))["project"]["version"]
    bundle = out / f"EverNook-{version}-win-amd64"
    bundle.mkdir()
    lock = dependencies(wheelhouse, bundle / "wheels")
    wheel = application(bundle, offline)
    (bundle / "requirements.txt").write_text(
        f"evernook[mcp]=={version} --hash=sha256:{digest(wheel)}\n" + lock, encoding="ascii", newline="\n")
    files = {
        "Install.cmd": "examples/windows/Install.cmd",
        "templates/Open-EverNook.cmd": "examples/windows/Open-EverNook.cmd",
        "Guide.txt": "examples/windows/Guide.txt",
        "install.py": "examples/windows/install.py",
        "dsh-recall.yml": "examples/dsh-recall.yml",
    }
    for name in ("LICENSE", "docs/hosts.md", "docs/trial.md", "examples/dsh_trial.py",
                 "examples/trial_daily.py", "examples/Open-Daily.cmd",
                 "examples/dsh_trial_guard.mjs", "examples/models.example.json", "examples/Open-Trial.cmd",
                 "examples/Capture-Session.cmd", "examples/Open-Watch.cmd", "examples/Review-Inbox.cmd"):
        files[name] = name
    for name, source in files.items():
        path = ROOT / source
        if path.resolve() != path:
            raise ValueError("unexpected_source_file " + source)
        newline = "\r\n" if path.suffix in {".cmd", ".txt"} else "\n"
        target = bundle / name
        target.parent.mkdir(exist_ok=True)
        target.write_text(path.read_text(encoding="utf-8"), encoding="utf-8", newline=newline)
    contents = sorted(p for p in bundle.rglob("*") if p.is_file())
    manifest = bundle / "SHA256SUMS"
    manifest.write_text("".join(f"{digest(p)}  {p.relative_to(bundle).as_posix()}\n" for p in contents),
                        encoding="ascii", newline="\n")
    subprocess.run([sys.executable, "-I", "-B", "-X", "utf8", bundle / "install.py", "--verify"], check=True)
    target = out / (bundle.name + ".zip")
    with ZipFile(target, "x") as archive:
        for path in [*contents, manifest]:
            archive.writestr(ZipInfo(path.relative_to(out).as_posix()), path.read_bytes(), compress_type=ZIP_DEFLATED)
    checksum = f"{digest(target)}  {target.name}"
    (out / "SHA256SUMS").write_text(checksum + "\n", encoding="ascii")
    print(checksum)
    return target


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path, help="New directory outside the source checkout")
    parser.add_argument("--wheelhouse", type=Path, required=True, help="Wheels pinned by scripts/windows-mcp.txt")
    parser.add_argument("--offline", action="store_true", help="Use uv's local cache for build requirements")
    args = parser.parse_args()
    build(args.output, args.wheelhouse, args.offline)

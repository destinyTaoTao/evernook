"""Process lifetime indicators for the dedicated Windows trial. No permission grants."""
from collections.abc import Iterator
from contextlib import contextmanager
from pathlib import Path
import sys
from tempfile import NamedTemporaryFile

from ..models import MemoryFailure
from .paths import verify_private_directory

# Each mode owns a different byte. NTFS releases the lock even on process death.
# The file itself contains only zeroes. Its existence never implies a live process.
WEB = ("normal", "off", "configured")


def _path(root: Path, port: int) -> Path:
    host = root / "trial-host"
    path = host / f"web-{port}.lock"
    if path.is_symlink() or path.is_junction():
        raise MemoryFailure("unsafe_runtime_path")
    verify_private_directory(host, extra_files=(path,))
    return path


@contextmanager
def web_running(root: Path, port: int, mode: str) -> Iterator[None]:
    if sys.platform != "win32":
        raise MemoryFailure("unsupported_platform")
    import msvcrt

    with _path(root, port).open("a+b", buffering=0) as f:
        if f.tell() == 0:
            f.write(bytes(len(WEB)))
        if f.tell() != len(WEB):
            raise MemoryFailure("invalid_trial_state")
        f.seek(WEB.index(mode))
        msvcrt.locking(f.fileno(), msvcrt.LK_NBLCK, 1)
        yield


def web_mode(root: Path, port: int) -> str | None:
    """Read only the launcher mode, without consulting a mutable model file."""
    path = _path(root, port)
    try:
        with path.open("rb", buffering=0) as f:
            size = f.seek(0, 2)
            if not size:
                return None
            if size != len(WEB):
                raise MemoryFailure("invalid_trial_state")
            locked = []
            for position, mode in enumerate(WEB):
                f.seek(position)
                try:
                    if f.read(1) != b"\x00":
                        raise MemoryFailure("invalid_trial_state")
                except PermissionError:
                    # With the file already open, the conflicting byte is locked.
                    locked.append(mode)
            if len(locked) > 1:
                raise MemoryFailure("invalid_trial_state")
            return locked[0] if locked else None
    except FileNotFoundError:
        return None


@contextmanager
def normal_following(root: Path, port: int) -> Iterator[None]:
    """One anonymous Windows delete-on-close handle per selected Normal follower."""
    if sys.platform != "win32":
        raise MemoryFailure("unsupported_platform")
    host = root / "trial-host"
    verify_private_directory(host)
    with NamedTemporaryFile(dir=host, prefix=f"normal-{port}-", suffix=".lock"):
        yield


def normal_followers(root: Path, port: int) -> int:
    """Count open handles, not receipts. Old, readable files are never live indicators."""
    host = root / "trial-host"
    verify_private_directory(host)
    active = 0
    for path in host.glob(f"normal-{port}-*.lock"):
        if path.is_symlink() or path.is_junction():
            raise MemoryFailure("unsafe_runtime_path")
        try:
            verify_private_directory(host, extra_files=(path,))
        except MemoryFailure:
            # The follower can exit between lstat and the ACL check.
            try:
                path.lstat()
            except FileNotFoundError:
                continue
            raise
        try:
            if path.is_file() and not path.stat().st_size:
                try:
                    with path.open("rb"):
                        pass
                except PermissionError:
                    # A regular open doesn't share the Windows temporary handle's delete access.
                    active += 1
        except FileNotFoundError:
            continue
    return active

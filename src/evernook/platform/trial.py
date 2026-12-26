"""Process lifetime indicators for the dedicated Windows trial. No permission grants."""
from collections.abc import Iterator
from contextlib import contextmanager
from pathlib import Path
import sys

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

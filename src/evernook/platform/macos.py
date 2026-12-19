"""Validate local, owner-only macOS storage. Never chmod an existing path."""

import ctypes
import errno
from functools import cache
import os
from pathlib import Path
import stat
import struct
import sys

from ..models import MemoryFailure

# Darwin sys/attr.h, sys/mount.h and sys/acl.h.
_ATTR_VOL_INFO = 0x80000000
_ATTR_VOL_MOUNTFLAGS = 0x4000
_MNT_LOCAL = 0x1000
_MNT_IGNORE_OWNERSHIP = 0x200000
_ACL_TYPE_EXTENDED = 0x100
_ACL_FIRST_ENTRY = 0


@cache
def _system() -> ctypes.CDLL:
    system = ctypes.CDLL("/usr/lib/libSystem.B.dylib", use_errno=True)
    system.getattrlist.argtypes = (ctypes.c_char_p, ctypes.c_void_p, ctypes.c_void_p,
                                   ctypes.c_size_t, ctypes.c_ulong)
    system.acl_get_link_np.argtypes = (ctypes.c_char_p, ctypes.c_int)
    system.acl_get_link_np.restype = ctypes.c_void_p
    system.acl_get_entry.argtypes = (ctypes.c_void_p, ctypes.c_int, ctypes.POINTER(ctypes.c_void_p))
    system.acl_free.argtypes = (ctypes.c_void_p,)
    return system


def local_volume(path: Path) -> None:
    # getattrlist on any existing directory of the volume returns length + mount flags.
    attrs = struct.pack("=HHIIIII", 5, 0, 0, _ATTR_VOL_INFO | _ATTR_VOL_MOUNTFLAGS, 0, 0, 0)
    result = (ctypes.c_uint32 * 2)()
    directory = path if path.is_dir() else path.parent
    try:
        status = _system().getattrlist(os.fsencode(directory), attrs, result, ctypes.sizeof(result), 0)
    except (OSError, AttributeError):
        raise MemoryFailure("runtime_permissions_unavailable") from None
    length, flags = result
    if (status or length != ctypes.sizeof(result) or not flags & _MNT_LOCAL
            or flags & _MNT_IGNORE_OWNERSHIP):
        raise MemoryFailure("local_volume_required")


def _no_acl(path: Path) -> bool:
    # A macOS extended ACL can grant access even with POSIX mode 0600.
    system = _system()
    acl = system.acl_get_link_np(os.fsencode(path), _ACL_TYPE_EXTENDED)
    if not acl:
        # Darwin filesec_get_property reports ENOENT when no ACL is attached.
        return ctypes.get_errno() == errno.ENOENT
    try:
        entry = ctypes.c_void_p()
        return (system.acl_get_entry(acl, _ACL_FIRST_ENTRY, ctypes.byref(entry)) == -1
                and ctypes.get_errno() == errno.EINVAL)
    finally:
        system.acl_free(acl)


def verify(root: Path, paths: list[Path]) -> None:
    if sys.platform != "darwin":
        raise MemoryFailure("unsupported_platform")
    try:
        for path in paths:
            try:
                info = path.lstat()
            except FileNotFoundError:
                if path == root:
                    raise
                continue
            directory = path == root or path == root / "views"
            if (info.st_uid != os.geteuid()
                    or stat.S_IMODE(info.st_mode) != (0o700 if directory else 0o600)
                    or (directory and not stat.S_ISDIR(info.st_mode))
                    or (not directory and (not stat.S_ISREG(info.st_mode) or info.st_nlink != 1))
                    or not _no_acl(path)):
                raise MemoryFailure("unsafe_runtime_permissions")
        root.lstat()  # Missing leaves must not mask the loss of the directory.
    except (OSError, AttributeError):
        raise MemoryFailure("unsafe_runtime_permissions") from None

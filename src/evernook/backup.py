"""One portable, passphrase-encrypted SQLite snapshot."""

from contextlib import closing
import os
from pathlib import Path
import sqlite3
from tempfile import NamedTemporaryFile

from nacl import pwhash, utils
from nacl.exceptions import CryptoError
from nacl.secret import SecretBox

from .ledger import DATABASE, Ledger
from .models import MemoryFailure, bounded_text
from .platform.paths import external, private_opener, provision_private_directory

MAGIC = b"EverNook snapshot\x00\x01"
MAX_BYTES = 128 * 1024 * 1024


def _box(passphrase: str, salt: bytes) -> SecretBox:
    password = bounded_text(passphrase, 1024).encode()
    if len(password) < 12:
        raise MemoryFailure("passphrase_too_short")
    return SecretBox(pwhash.argon2id.kdf(SecretBox.KEY_SIZE, password, salt))


def backup(ledger: Ledger, destination: Path, passphrase: str) -> None:
    destination = external(destination)
    if destination.exists() or destination.is_symlink():
        raise MemoryFailure("snapshot_exists")
    salt = utils.random(pwhash.argon2id.SALTBYTES)
    cipher = _box(passphrase, salt)
    with NamedTemporaryFile(dir=ledger.root, delete=False) as raw:
        snapshot = Path(raw.name)
    try:
        with closing(sqlite3.connect(ledger.path.as_uri() + "?mode=ro", uri=True)) as source:
            size = source.execute("PRAGMA page_size").fetchone()[0] * source.execute("PRAGMA page_count").fetchone()[0]
            if size > MAX_BYTES:
                raise MemoryFailure("snapshot_too_large")
            with closing(sqlite3.connect(snapshot)) as target:
                source.backup(target)
        with snapshot.open("rb") as data:
            plain = data.read(MAX_BYTES + 1)
        if len(plain) > MAX_BYTES:
            raise MemoryFailure("snapshot_too_large")
    finally:
        snapshot.unlink(missing_ok=True)

    with NamedTemporaryFile(dir=destination.parent, delete=False) as encrypted:
        pending = Path(encrypted.name)
        try:
            encrypted.write(MAGIC + salt + cipher.encrypt(plain))
            encrypted.flush()
            os.fsync(encrypted.fileno())
        except BaseException:
            encrypted.close()
            pending.unlink(missing_ok=True)
            raise
    try:
        os.link(pending, destination)
    except FileExistsError:
        raise MemoryFailure("snapshot_exists") from None
    finally:
        pending.unlink(missing_ok=True)


def restore(snapshot: Path, root: Path, passphrase: str) -> Ledger:
    snapshot, root = external(snapshot), external(root)
    with snapshot.open("rb") as encrypted:
        header = encrypted.read(len(MAGIC))
        salt = encrypted.read(pwhash.argon2id.SALTBYTES)
        content = encrypted.read(MAX_BYTES + SecretBox.NONCE_SIZE + SecretBox.MACBYTES + 1)
    if header != MAGIC or len(salt) != pwhash.argon2id.SALTBYTES:
        raise MemoryFailure("invalid_snapshot")
    if len(content) > MAX_BYTES + SecretBox.NONCE_SIZE + SecretBox.MACBYTES:
        raise MemoryFailure("snapshot_too_large")
    try:
        plain = _box(passphrase, salt).decrypt(content)
    except CryptoError:
        raise MemoryFailure("snapshot_authentication_failed") from None
    provision_private_directory(root)
    scratch = root / ".restore.sqlite3"
    try:
        with open(scratch, "xb", opener=private_opener) as output:
            output.write(plain)
        with closing(sqlite3.connect(scratch)) as db:
            if (db.execute("PRAGMA application_id").fetchone()[0] != 0x45564E4B
                    or db.execute("PRAGMA user_version").fetchone()[0] != 1
                    or db.execute("PRAGMA quick_check").fetchone()[0] != "ok"
                    or db.execute("PRAGMA foreign_key_check").fetchone() is not None):
                raise MemoryFailure("invalid_snapshot")
            db.execute("PRAGMA journal_mode=DELETE")
            db.execute("DELETE FROM clients")
            # A restored snapshot forks the journal, even when its sequence numbers still match.
            if db.execute("SELECT 1 FROM sqlite_master WHERE name='catalog_generation'").fetchone():
                db.execute("UPDATE catalog_generation SET key=randomblob(32)")
            db.commit()
            db.execute("PRAGMA journal_mode=WAL")
        scratch.replace(root / DATABASE)
    except BaseException:
        scratch.unlink(missing_ok=True)
        try:
            root.rmdir()
        except OSError:
            pass
        raise
    return Ledger(root)

"""A single public-key sealed inbox with a passphrase-wrapped private key."""

import sqlite3

from .models import MemoryFailure, bounded_text


def initialize(db: sqlite3.Connection, passphrase: str) -> None:
    from nacl import pwhash, utils
    from nacl.public import PrivateKey
    from nacl.secret import SecretBox

    password = bounded_text(passphrase, 1024).encode()
    if len(password) < 12:
        raise MemoryFailure("passphrase_too_short")
    if db.execute("SELECT 1 FROM vault").fetchone():
        raise MemoryFailure("vault_already_initialized")
    salt = utils.random(pwhash.argon2id.SALTBYTES)
    wrapper = SecretBox(pwhash.argon2id.kdf(SecretBox.KEY_SIZE, password, salt))
    key = PrivateKey.generate()
    db.execute("INSERT INTO vault VALUES (1,?,?,?)", (bytes(key.public_key), salt, bytes(wrapper.encrypt(bytes(key)))))


def seal(db: sqlite3.Connection, evidence: str, text: str) -> None:
    from nacl.public import PublicKey, SealedBox

    vault = db.execute("SELECT public FROM vault WHERE singleton=1").fetchone()
    if not vault:
        raise MemoryFailure("vault_unavailable")
    ciphertext = SealedBox(PublicKey(vault["public"])).encrypt(text.encode())
    db.execute("INSERT INTO secret_evidence VALUES (?,?)", (evidence, ciphertext))


def reveal(db: sqlite3.Connection, evidence: str, passphrase: str) -> str:
    from nacl import pwhash
    from nacl.exceptions import CryptoError
    from nacl.public import PrivateKey, SealedBox
    from nacl.secret import SecretBox

    row = db.execute("SELECT vault.salt,vault.key_box,s.box FROM vault CROSS JOIN secret_evidence s "
                     "JOIN evidence e ON e.id=s.id WHERE s.id=? AND e.hidden=0", (evidence,)).fetchone()
    if row is None:
        raise MemoryFailure("not_found")
    password = bounded_text(passphrase, 1024).encode()
    try:
        wrapper = SecretBox(pwhash.argon2id.kdf(SecretBox.KEY_SIZE, password, row["salt"]))
        return SealedBox(PrivateKey(wrapper.decrypt(row["key_box"]))).decrypt(row["box"]).decode()
    except CryptoError:
        raise MemoryFailure("vault_unlock_failed") from None

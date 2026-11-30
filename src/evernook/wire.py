"""Authenticated encryption for messages between a paired host and the loopback service."""

import hmac
import secrets

from nacl.bindings import crypto_aead_chacha20poly1305_ietf_decrypt, crypto_aead_chacha20poly1305_ietf_encrypt
from nacl.exceptions import CryptoError

from .models import MemoryFailure

NONCE_SIZE = 12
TAG_SIZE = 16
REQUEST = b"evernook/request"
RESPONSE = b"evernook/response"


def shared_key(token: str) -> bytes:
    return hmac.digest(token.encode(), b"evernook transport key", "sha256")


def seal(key: bytes, label: bytes, identity: bytes, body: bytes, *, request_nonce: bytes = b"") -> bytes:
    nonce = secrets.token_bytes(NONCE_SIZE)
    direction = hmac.digest(key, label, "sha256")
    return nonce + crypto_aead_chacha20poly1305_ietf_encrypt(body, label + identity + request_nonce, nonce, direction)


def open_envelope(key: bytes, label: bytes, identity: bytes, envelope: bytes, *, request_nonce: bytes = b"") -> bytes:
    if len(envelope) < NONCE_SIZE + TAG_SIZE:
        raise MemoryFailure("peer_authentication_failed")
    direction = hmac.digest(key, label, "sha256")
    nonce, ciphertext = envelope[:NONCE_SIZE], envelope[NONCE_SIZE:]
    try:
        return crypto_aead_chacha20poly1305_ietf_decrypt(
            ciphertext, label + identity + request_nonce, nonce, direction)
    except CryptoError:
        raise MemoryFailure("peer_authentication_failed") from None

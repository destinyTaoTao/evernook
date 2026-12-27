//! The 0.5.x protocol uses IETF ChaCha20-Poly1305, with independent directions.
//! The associated data for a response also authenticates the request nonce.
use chacha20poly1305::{
    ChaCha20Poly1305, KeyInit, Nonce,
    aead::{Aead, AeadCore, OsRng, Payload},
};
use evernook_storage::{Error, Result};
use hmac::{Hmac, Mac};
use sha2::Sha256;

pub const NONCE: usize = 12;
pub const REQUEST: &[u8] = b"evernook/request";
pub const RESPONSE: &[u8] = b"evernook/response";
const AUTH: &str = "peer_authentication_failed";

fn cipher(key: &[u8; 32], label: &[u8]) -> ChaCha20Poly1305 {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("fixed length HMAC key");
    mac.update(label);
    ChaCha20Poly1305::new(&mac.finalize().into_bytes())
}

pub fn seal(
    key: &[u8; 32],
    label: &[u8],
    id: &[u8; 32],
    request_nonce: &[u8],
    bytes: &[u8],
) -> Result<Vec<u8>> {
    let nonce = ChaCha20Poly1305::generate_nonce(&mut OsRng);
    let aad = [label, id, request_nonce].concat();
    let ciphertext = cipher(key, label)
        .encrypt(
            &nonce,
            Payload {
                msg: bytes,
                aad: &aad,
            },
        )
        .map_err(|_| Error::from(AUTH))?;
    Ok([nonce.as_slice(), &ciphertext].concat())
}

pub fn open(
    key: &[u8; 32],
    label: &[u8],
    id: &[u8; 32],
    request_nonce: &[u8],
    bytes: &[u8],
) -> Result<Vec<u8>> {
    if bytes.len() < NONCE + 16 {
        return Err(AUTH.into());
    }
    let (nonce, msg) = bytes.split_at(NONCE);
    let aad = [label, id, request_nonce].concat();
    cipher(key, label)
        .decrypt(Nonce::from_slice(nonce), Payload { msg, aad: &aad })
        .map_err(|_| AUTH.into())
}

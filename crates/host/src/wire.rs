//! The 0.5.x protocol uses IETF ChaCha20-Poly1305, with independent directions.
//! The associated data for a response also authenticates the request nonce.
use chacha20poly1305::{
    ChaCha20Poly1305, KeyInit, Nonce,
    aead::{Aead, AeadCore, AeadInPlace, OsRng, Payload},
};
use evernook_storage::{Error, Result};
use hmac::{Hmac, Mac};
use sha2::Sha256;

pub const NONCE: usize = 12;
pub const TAG: usize = 16;
pub const REQUEST: &[u8] = b"evernook/request";
pub const RESPONSE: &[u8] = b"evernook/response";
const AUTH: &str = "peer_authentication_failed";
const MAX_AAD: usize = RESPONSE.len() + 32 + NONCE;

fn cipher(key: &[u8; 32], label: &[u8]) -> ChaCha20Poly1305 {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("fixed length HMAC key");
    mac.update(label);
    ChaCha20Poly1305::new(&mac.finalize().into_bytes())
}

fn build_aad(label: &[u8], id: &[u8; 32], request_nonce: &[u8]) -> Result<([u8; MAX_AAD], usize)> {
    let total = label.len() + id.len() + request_nonce.len();
    if total > MAX_AAD {
        return Err(AUTH.into());
    }
    let mut aad = [0u8; MAX_AAD];
    let mut offset = 0;
    aad[offset..offset + label.len()].copy_from_slice(label);
    offset += label.len();
    aad[offset..offset + id.len()].copy_from_slice(id);
    offset += id.len();
    aad[offset..offset + request_nonce.len()].copy_from_slice(request_nonce);
    Ok((aad, total))
}

fn seal_with(
    cipher: &ChaCha20Poly1305,
    label: &[u8],
    id: &[u8; 32],
    request_nonce: &[u8],
    bytes: &[u8],
) -> Result<Vec<u8>> {
    let nonce = ChaCha20Poly1305::generate_nonce(&mut OsRng);
    let (aad, aad_len) = build_aad(label, id, request_nonce)?;
    let mut out = Vec::with_capacity(NONCE + bytes.len() + TAG);
    out.extend_from_slice(nonce.as_slice());
    out.extend_from_slice(bytes);
    let tag = cipher
        .encrypt_in_place_detached(&nonce, &aad[..aad_len], &mut out[NONCE..])
        .map_err(|_| Error::from(AUTH))?;
    out.extend_from_slice(tag.as_slice());
    Ok(out)
}

fn open_with(
    cipher: &ChaCha20Poly1305,
    label: &[u8],
    id: &[u8; 32],
    request_nonce: &[u8],
    bytes: &[u8],
) -> Result<Vec<u8>> {
    if bytes.len() < NONCE + TAG {
        return Err(AUTH.into());
    }
    let (nonce, msg) = bytes.split_at(NONCE);
    let (aad, aad_len) = build_aad(label, id, request_nonce)?;
    cipher
        .decrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg,
                aad: &aad[..aad_len],
            },
        )
        .map_err(|_| AUTH.into())
}

/// Pre-derived directional AEAD ciphers for a single paired client key.
#[derive(Clone)]
pub struct Ciphers {
    req: ChaCha20Poly1305,
    resp: ChaCha20Poly1305,
}

impl Ciphers {
    pub fn new(key: &[u8; 32]) -> Self {
        Self {
            req: cipher(key, REQUEST),
            resp: cipher(key, RESPONSE),
        }
    }

    pub fn seal_request(&self, id: &[u8; 32], bytes: &[u8]) -> Result<Vec<u8>> {
        seal_with(&self.req, REQUEST, id, &[], bytes)
    }

    pub fn open_request(&self, id: &[u8; 32], bytes: &[u8]) -> Result<Vec<u8>> {
        open_with(&self.req, REQUEST, id, &[], bytes)
    }

    pub fn seal_response(
        &self,
        id: &[u8; 32],
        request_nonce: &[u8],
        bytes: &[u8],
    ) -> Result<Vec<u8>> {
        seal_with(&self.resp, RESPONSE, id, request_nonce, bytes)
    }

    pub fn open_response(
        &self,
        id: &[u8; 32],
        request_nonce: &[u8],
        bytes: &[u8],
    ) -> Result<Vec<u8>> {
        open_with(&self.resp, RESPONSE, id, request_nonce, bytes)
    }
}

#[allow(dead_code)]
pub fn seal(
    key: &[u8; 32],
    label: &[u8],
    id: &[u8; 32],
    request_nonce: &[u8],
    bytes: &[u8],
) -> Result<Vec<u8>> {
    seal_with(&cipher(key, label), label, id, request_nonce, bytes)
}

#[allow(dead_code)]
pub fn open(
    key: &[u8; 32],
    label: &[u8],
    id: &[u8; 32],
    request_nonce: &[u8],
    bytes: &[u8],
) -> Result<Vec<u8>> {
    open_with(&cipher(key, label), label, id, request_nonce, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_ciphers_match_one_shot_seal_and_open() {
        let key = [0x42u8; 32];
        let id = [0x11u8; 32];
        let ciphers = Ciphers::new(&key);

        let req_msg = ciphers.seal_request(&id, b"synthetic-request").unwrap();
        assert_eq!(
            open(&key, REQUEST, &id, &[], &req_msg).unwrap(),
            b"synthetic-request"
        );
        assert_eq!(
            ciphers.open_request(&id, &req_msg).unwrap(),
            b"synthetic-request"
        );

        let req_one_shot = seal(&key, REQUEST, &id, &[], b"one-shot").unwrap();
        assert_eq!(
            ciphers.open_request(&id, &req_one_shot).unwrap(),
            b"one-shot"
        );

        let req_nonce = &req_msg[..NONCE];
        let resp_msg = ciphers
            .seal_response(&id, req_nonce, b"synthetic-response")
            .unwrap();
        assert_eq!(
            open(&key, RESPONSE, &id, req_nonce, &resp_msg).unwrap(),
            b"synthetic-response"
        );
        assert_eq!(
            ciphers.open_response(&id, req_nonce, &resp_msg).unwrap(),
            b"synthetic-response"
        );

        // Wrong request nonce must fail AAD verification.
        let bad_nonce = [0x99u8; NONCE];
        assert!(ciphers.open_response(&id, &bad_nonce, &resp_msg).is_err());
        // Cross-direction replay must fail.
        assert!(ciphers.open_response(&id, &[], &req_msg).is_err());
        assert!(ciphers.open_request(&id, &resp_msg).is_err());
    }
}

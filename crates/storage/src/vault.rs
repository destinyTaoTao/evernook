//! The public inbox can seal evidence without access to the owner's passphrase.
use crate::*;
use crypto_box::{PublicKey, aead::OsRng};
use rusqlite::{Connection, OptionalExtension, params};

pub(crate) fn seal(db: &Connection, key: &str, text: &str) -> Result<()> {
    let public: [u8; 32] = db
        .query_row("SELECT public FROM vault WHERE singleton=1", [], |r| {
            r.get(0)
        })
        .optional()?
        .ok_or("vault_unavailable")?;
    let ciphertext = PublicKey::from(public)
        .seal(&mut OsRng, text.as_bytes())
        .map_err(|_| Error::from("vault_unavailable"))?;
    db.execute(
        "INSERT INTO secret_evidence VALUES(?,?)",
        params![key, ciphertext],
    )?;
    Ok(())
}

use argon2::{Algorithm, Argon2, Params, Version};
use crypto_box::SecretKey;
use crypto_secretbox::{
    KeyInit, Nonce, XSalsa20Poly1305,
    aead::{Aead, AeadCore},
};
use zeroize::Zeroizing;

pub(crate) fn salt() -> Result<[u8; 16]> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| Error::from("entropy_unavailable"))?;
    Ok(bytes)
}

pub(crate) fn wrapper(password: &str, salt: &[u8]) -> Result<XSalsa20Poly1305> {
    bounded_text(password, 1024, false)?;
    if password.len() < 12 {
        return Err("passphrase_too_short".into());
    }
    // Legacy v1 vaults and snapshots use PyNaCl's Argon2id sensitive preset.
    let params =
        Params::new(1024 * 1024, 4, 1, Some(32)).map_err(|_| Error::from("vault_unavailable"))?;
    let mut key = Zeroizing::new([0u8; 32]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password.as_bytes(), salt, key.as_mut())
        .map_err(|_| Error::from("vault_unavailable"))?;
    Ok(XSalsa20Poly1305::new((&*key).into()))
}
pub(crate) fn wrap(cipher: &XSalsa20Poly1305, bytes: &[u8]) -> Result<Vec<u8>> {
    let nonce = XSalsa20Poly1305::generate_nonce(&mut OsRng);
    let mut out = nonce.to_vec();
    out.extend(
        cipher
            .encrypt(&nonce, bytes)
            .map_err(|_| Error::from("vault_unavailable"))?,
    );
    Ok(out)
}
pub(crate) fn unwrap_box(
    cipher: &XSalsa20Poly1305,
    bytes: &[u8],
    error: &str,
) -> Result<Zeroizing<Vec<u8>>> {
    if bytes.len() < 40 {
        return Err(error.into());
    }
    let (nonce, ct) = bytes.split_at(24);
    cipher
        .decrypt(Nonce::from_slice(nonce), ct)
        .map(Zeroizing::new)
        .map_err(|_| error.into())
}

impl Ledger {
    pub fn init_vault(&self, password: &str) -> Result<()> {
        if self.read(|db| Ok(db.prepare("SELECT 1 FROM vault")?.exists([])?))? {
            return Err("vault_already_initialized".into());
        }
        let salt = salt()?;
        let wrapper = wrapper(password, &salt)?;
        let key = SecretKey::generate(&mut OsRng);
        let key_box = wrap(&wrapper, &*Zeroizing::new(key.to_bytes()))?;
        self.write(|db| {
            if db.execute(
                "INSERT OR IGNORE INTO vault VALUES(1,?,?,?)",
                params![key.public_key().as_bytes(), salt, key_box],
            )? != 1
            {
                return Err("vault_already_initialized".into());
            }
            Ok(())
        })
    }
    pub fn reveal(&self, evidence: &str, password: &str) -> Result<String> {
        identifier(evidence)?;
        let (salt, key_box, ct) = self.read(|db| {
            Ok(db.query_row(
                "SELECT vault.salt,vault.key_box,s.box FROM vault CROSS JOIN secret_evidence s
                JOIN evidence e ON e.id=s.id WHERE s.id=? AND e.hidden=0",
                [evidence],
                |r| {
                    Ok((
                        r.get::<_, [u8; 16]>(0)?,
                        r.get::<_, Vec<u8>>(1)?,
                        r.get::<_, Vec<u8>>(2)?,
                    ))
                },
            )?)
        })?;
        let cipher = wrapper(password, &salt)?;
        let bytes = unwrap_box(&cipher, &key_box, "vault_unlock_failed")?;
        let key = SecretKey::from_slice(&bytes).map_err(|_| Error::from("vault_unlock_failed"))?;
        let plain = key
            .unseal(&ct)
            .map_err(|_| Error::from("vault_unlock_failed"))?;
        // Unlocking may take seconds. Honor a concurrent withdrawal.
        self.read(|db| {
            if !db
                .prepare("SELECT 1 FROM evidence WHERE id=? AND hidden=0")?
                .exists([evidence])?
            {
                return Err("not_found".into());
            }
            String::from_utf8(plain).map_err(|_| "vault_unlock_failed".into())
        })
    }
}

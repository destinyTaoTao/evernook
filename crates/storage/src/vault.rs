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

use evernook_storage::*;
use serde_json::json;
use std::fs;
use tempfile::TempDir;

#[test]
fn a_sealed_item_stays_sealed_across_authenticated_restore_and_repairing() -> Result<()> {
    let d = TempDir::new()?;
    let book = Ledger::create(d.path().join("source"))?;
    let token = book.pair("writer", &["capture", "recall", "private"])?;
    let password = "synthetic-vault-only";
    assert_eq!(
        book.init_vault("abc").unwrap_err().0,
        "passphrase_too_short"
    );
    book.init_vault(password)?;
    assert_eq!(
        book.init_vault(password).unwrap_err().0,
        "vault_already_initialized"
    );
    let secret = "password=synthetic-0x-keeper";
    let event = json!({"session":"s","source":"seal","role":"user","text":secret});
    let first = book.capture(&token, &event)?;
    assert_eq!(first["normal_visible"], false);
    assert_eq!(first["id"], book.capture(&token, &event)?["id"]);
    let key = first["id"].as_str().unwrap();
    let normal = book.capture(
        &token,
        &json!({"session":"s","source":"one","role":"user","text":"合成样品 AZ-77"}),
    )?;
    assert_eq!(
        book.rpc(&token, "evidence", &json!({"evidence":key}))
            .unwrap_err()
            .0,
        "not_found"
    );
    for entry in fs::read_dir(&book.root)? {
        let bytes = fs::read(entry?.path())?;
        assert!(!bytes.windows(secret.len()).any(|s| s == secret.as_bytes()));
    }
    assert_eq!(
        book.reveal(key, "wrong synthetic phrase").unwrap_err().0,
        "vault_unlock_failed"
    );
    let file = d.path().join("snapshot.enk");
    let phrase = "synthetic-backup-only";
    backup(&book, &file, phrase)?;
    assert_eq!(
        backup(&book, &file, phrase).unwrap_err().0,
        "snapshot_exists"
    );
    let bytes = fs::read(&file)?;
    assert!(!bytes.windows(5).any(|s| s == b"AZ-77"));
    let dest = d.path().join("restored");
    assert_eq!(
        restore(&file, &dest, "wrong synthetic phrase")
            .unwrap_err()
            .0,
        "snapshot_authentication_failed"
    );
    assert!(!dest.exists());
    let restored = restore(&file, &dest, phrase)?;
    let read = json!({"evidence":normal["id"]});
    assert_eq!(
        restored.rpc(&token, "evidence", &read).unwrap_err().0,
        "permission_denied"
    );
    let new = restored.pair("new", &["recall"])?;
    assert_eq!(
        restored.rpc(&new, "evidence", &read)?["text"],
        "合成样品 AZ-77"
    );
    assert_eq!(restored.reveal(key, password)?, secret);
    let generation = |b: &Ledger| {
        b.read(|db| {
            Ok(db.query_row("SELECT key FROM catalog_generation", [], |r| {
                r.get::<_, Vec<u8>>(0)
            })?)
        })
    };
    assert_ne!(generation(&book)?, generation(&restored)?);
    restored.hide(key, false)?;
    assert_eq!(restored.reveal(key, password).unwrap_err().0, "not_found");
    Ok(())
}

#[test]
fn malformed_header_cannot_create_or_replace_a_ledger() -> Result<()> {
    let d = TempDir::new()?;
    let file = d.path().join("invalid.enk");
    let root = d.path().join("dest");
    fs::write(&file, b"invalid")?;
    assert_eq!(
        restore(&file, &root, "synthetic-backup-only")
            .unwrap_err()
            .0,
        "invalid_snapshot"
    );
    assert!(!root.exists());
    Ok(())
}

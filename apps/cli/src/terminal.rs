use evernook_memory::owner;
use evernook_storage::{Error, Ledger, Result, backup_readonly, restore};
use serde_json::{Value, json};
use std::{
    io::{self, IsTerminal, Write},
    path::Path,
};
use zeroize::Zeroizing;

pub fn trusted() -> Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err("trusted_terminal_required".into());
    }
    Ok(())
}

pub fn line(prompt: &str) -> Result<String> {
    print!("{prompt}");
    io::stdout().flush()?;
    let mut s = String::new();
    if io::stdin().read_line(&mut s)? == 0 {
        return Err("end_of_input".into());
    }
    Ok(s.trim_end_matches(['\r', '\n']).to_owned())
}

/// Do not let control, direction overrides or untrusted proposal text act on the terminal.
pub fn quoted(v: &Value) -> String {
    v.to_string()
        .chars()
        .map(|ch| match ch {
            '\u{7f}'..='\u{9f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => {
                format!("\\u{:04x}", ch as u32)
            }
            _ => ch.to_string(),
        })
        .collect()
}

pub fn decide(book: &Ledger, key: &str) -> Result<Value> {
    trusted()?;
    let proposal = owner(book, "proposal", &json!({"id":key}))?;
    println!("{}", quoted(&proposal));
    let answer = line(&format!("输入 approve {key} 或 reject {key} > "))?;
    let accept = if answer.trim() == format!("approve {key}") {
        true
    } else if answer.trim() == format!("reject {key}") {
        false
    } else {
        return Err("confirmation_required".into());
    };
    owner(book, "owner_decide", &json!({"id":key,"accept":accept}))?;
    Ok(json!({"id":key,"status":if accept{"approve"}else{"reject"}}))
}

pub fn inbox(book: &Ledger) -> Result<Value> {
    trusted()?;
    review_queue(book, line, |display| println!("{display}"))
}
fn review_queue(
    book: &Ledger,
    mut ask: impl FnMut(&str) -> Result<String>,
    mut display: impl FnMut(&str),
) -> Result<Value> {
    let mut counts = json!({"approved":0,"rejected":0,"skipped":0,"unavailable":0});
    let changed = |e: &Error| {
        matches!(
            e.0.as_str(),
            "proposal_unavailable" | "proposal_revision_conflict"
        )
    };
    let pending = owner(book, "pending_ids", &json!({}))?;
    for key in pending.as_array().ok_or("invalid_request")? {
        let proposal = match owner(book, "proposal", &json!({"id":key})) {
            Ok(p) => p,
            Err(e) if changed(&e) => {
                display("提案或依据已变化，跳过本条。");
                counts["unavailable"] = json!(counts["unavailable"].as_u64().unwrap() + 1);
                continue;
            }
            Err(e) => return Err(e),
        };
        display(&quoted(&proposal));
        let accept = loop {
            match ask("同意 y / 拒绝 n / 跳过 Enter 或 s / 退出 q > ") {
                Ok(s) => match s.trim().to_ascii_lowercase().as_str() {
                    "y" => break Some(true),
                    "n" => break Some(false),
                    "" | "s" => break None,
                    "q" => return Ok(counts),
                    _ => continue,
                },
                Err(e) if e.0 == "end_of_input" => return Ok(counts),
                Err(e) => return Err(e),
            }
        };
        let name = if let Some(accept) = accept {
            match owner(book, "owner_decide", &json!({"id":key,"accept":accept})) {
                Ok(_) if accept => "approved",
                Ok(_) => "rejected",
                Err(e) if changed(&e) => {
                    display("提案或依据已变化，跳过本条。");
                    "unavailable"
                }
                Err(e) => return Err(e),
            }
        } else {
            "skipped"
        };
        counts[name] = json!(counts[name].as_u64().unwrap() + 1);
    }
    Ok(counts)
}

fn passphrase(confirm: bool) -> Result<Zeroizing<String>> {
    let first = Zeroizing::new(rpassword::prompt_password("请输入口令 > ")?);
    if confirm && first != Zeroizing::new(rpassword::prompt_password("请再次输入口令 > ")?) {
        return Err(Error::from("passphrase_mismatch"));
    }
    Ok(first)
}
pub fn snapshot(op: &str, root: &Path, file: &Path) -> Result<Value> {
    trusted()?;
    snapshot_with(op, root, file, passphrase)
}

fn snapshot_with(
    op: &str,
    root: &Path,
    file: &Path,
    passphrase: impl FnOnce(bool) -> Result<Zeroizing<String>>,
) -> Result<Value> {
    if op == "backup" {
        // Heat is buffered in the service process and flushed there on exit.
        // A standalone backup must never open the source for writes or migration.
        backup_readonly(root, file, &passphrase(true)?)?;
        Ok(json!({"snapshot":file}))
    } else {
        Ok(json!({"root":restore(file,root,&passphrase(false)?)?.root}))
    }
}
pub fn vault(book: &Ledger, key: Option<&str>) -> Result<()> {
    trusted()?;
    if let Some(key) = key {
        let secret = Zeroizing::new(book.reveal(key, &passphrase(false)?)?);
        println!("{}", quoted(&json!(&*secret)));
        Ok(())
    } else {
        book.init_vault(&passphrase(true)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use evernook_memory as memory;

    #[test]
    fn backup_leaves_legacy_layout_intact_even_on_confirmation_failure() -> Result<()> {
        use evernook_storage::{
            CURRENT_SCHEMA_VERSION, DATABASE, create_private_file, provision_private_directory,
        };
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("legacy");
        provision_private_directory(&root)?;
        let path = root.join(DATABASE);
        drop(create_private_file(&path)?);
        {
            let db = rusqlite::Connection::open(&path)?;
            db.execute_batch("PRAGMA journal_mode=WAL;")?;
            db.execute_batch(include_str!("../../../crates/storage/src/schema.sql"))?;
            db.execute_batch(include_str!("../../../crates/storage/src/extensions.sql"))?;
            db.execute_batch(
                "INSERT INTO ledger VALUES ('synthetic-legacy', randomblob(32));
                 INSERT INTO evidence VALUES ('ev1','entry','s','main','note','user',
                    '2026-01-01','2026-01-01',0,'synthetic note ZX-231',randomblob(32),0);",
            )?;
        }
        let before = std::fs::read(&path)?;
        let file = temp.path().join("backup.enk");
        let mismatch = snapshot_with("backup", &root, &file, |confirm| {
            assert!(confirm);
            Err("passphrase_mismatch".into())
        });
        assert_eq!(mismatch.unwrap_err().0, "passphrase_mismatch");
        assert!(!file.exists());
        assert_eq!(Ledger::inspect_readonly(&root)?.schema_version, 1);
        let phrase = |_| Ok(Zeroizing::new("synthetic-passphrase-only".to_owned()));
        snapshot_with("backup", &root, &file, phrase)?;
        assert_eq!(Ledger::inspect_readonly(&root)?.schema_version, 1);
        assert_eq!(
            snapshot_with("backup", &root, &file, phrase).unwrap_err().0,
            "snapshot_exists"
        );
        assert_eq!(Ledger::inspect_readonly(&root)?.schema_version, 1);
        assert!(std::fs::read(&path)? == before);
        let restored = temp.path().join("restored");
        snapshot_with("restore", &restored, &file, phrase)?;
        let summary = Ledger::inspect_readonly(&restored)?;
        assert_eq!(summary.schema_version, CURRENT_SCHEMA_VERSION);
        assert_eq!(summary.evidence, 1);
        let copy = Ledger::open(&restored)?;
        let reader = copy.pair("reader", &["recall"])?;
        assert_eq!(
            copy.rpc(&reader, "evidence", &json!({"evidence":"ev1"}))?["text"],
            "synthetic note ZX-231"
        );
        assert_eq!(Ledger::inspect_readonly(&root)?.schema_version, 1);
        Ok(())
    }

    fn pending(book: &Ledger, token: &str, source: &str, slot: &str) -> String {
        let text = format!("补充上下文。{source}");
        let ev = book
            .capture(
                token,
                &json!({"source":source,"session":"inbox","role":"user","text":text}),
            )
            .unwrap();
        book.write(|db| {
            memory::propose(
                db,
                &json!({"kind":"active","slot":slot,"text":source,
            "refs":[{"id":ev["id"],"start":6,"end":text.chars().count(),"quote":source}]}),
            )
        })
        .unwrap();
        ev["id"].as_str().unwrap().to_owned()
    }

    #[test]
    fn queue_shows_full_evidence_and_counts_decisions_and_explicit_skips() {
        let dir = tempfile::tempdir().unwrap();
        let book = Ledger::create(dir.path().join("book")).unwrap();
        let writer = book.pair("writer", &["capture"]).unwrap();
        for source in ["first", "second", "third", "fourth", "last"] {
            pending(&book, &writer, source, source);
        }
        let mut keys = ["bad", "Y", "n", "", "S", "q"].into_iter();
        let mut screen = String::new();
        let report = review_queue(
            &book,
            |_| Ok(keys.next().unwrap().to_owned()),
            |value| screen.push_str(value),
        )
        .unwrap();
        assert!(screen.contains("补充上下文。first") && screen.contains("补充上下文。second"));
        assert_eq!(
            report,
            json!({"approved":1,"rejected":1,"skipped":2,"unavailable":0})
        );
        assert_eq!(
            owner(&book, "pending_ids", &json!({}))
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            3
        );
    }

    #[test]
    fn stale_and_withdrawn_items_roll_back_consent_and_do_not_abort_the_remaining_queue() {
        let dir = tempfile::tempdir().unwrap();
        let book = Ledger::create(dir.path().join("book")).unwrap();
        let writer = book.pair("writer", &["capture"]).unwrap();
        let source = pending(&book, &writer, "withdrawn", "first");
        pending(&book, &writer, "old", "race");
        pending(&book, &writer, "new", "race");
        pending(&book, &writer, "last", "final");
        let mut first = true;
        let report = review_queue(
            &book,
            |_| {
                if first {
                    book.hide(&source, false)?;
                    first = false;
                }
                Ok("y".to_owned())
            },
            |_| {},
        )
        .unwrap();
        assert_eq!(
            report,
            json!({"approved":2,"rejected":0,"skipped":0,"unavailable":2})
        );
        let count = book
            .read(|db| {
                Ok(
                    db.query_row("SELECT count(*) FROM approval_intents", [], |r| {
                        r.get::<_, i64>(0)
                    })?,
                )
            })
            .unwrap();
        assert_eq!(count, 2);
    }
    #[test]
    fn inbox_skips_vanished_entries_keeps_early_exit_and_propagates_io_errors() {
        let dir = tempfile::tempdir().unwrap();
        let book = Ledger::create(dir.path().join("book")).unwrap();
        let writer = book.pair("writer", &["capture"]).unwrap();
        let first = pending(&book, &writer, "vanished", "first");
        pending(&book, &writer, "available", "second");
        book.hide(&first, false).unwrap();
        let mut shown = String::new();
        let report =
            review_queue(&book, |_| Err("end_of_input".into()), |s| shown.push_str(s)).unwrap();
        assert!(shown.contains("available") && !shown.contains("vanished"));
        assert_eq!(
            report,
            json!({"approved":0,"rejected":0,"skipped":0,"unavailable":1})
        );
        assert_eq!(
            review_queue(&book, |_| Err("local_operation_failed".into()), |_| {})
                .unwrap_err()
                .0,
            "local_operation_failed"
        );
    }
    #[test]
    fn untrusted_proposals_cannot_clear_or_reorient_the_prompt() {
        let safe = quoted(&json!("\x1b[2J\u{202e}确认\u{0085}"));
        assert_eq!(safe, r#""\u001b[2J\u202e确认\u0085""#);
    }
}

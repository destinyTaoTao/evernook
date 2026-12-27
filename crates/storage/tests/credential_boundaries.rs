use evernook_storage::{Ledger, Result, credential_signal, stream_safe_prefix};
use serde_json::{Value, json};
use tempfile::TempDir;

fn samples() -> Vec<String> {
    let mut cases = vec![
        format!("sk-{}", "a".repeat(16)),
        format!("sk-abc_{}", "x".repeat(8)),
        format!("sk-abc_{}-", "x".repeat(7)),
        format!("sk-abc_{}-more", "x".repeat(7)),
        format!("AKIA{}", "X".repeat(16)),
        "Bearer placeholder".into(),
        "api_key：synthetic".into(),
        "口令为合成示例".into(),
        "https://sample:placeholder@example.invalid".into(),
        "-----BEGIN RSA PRIVATE KEY-----".into(),
    ];
    for kind in ['p', 'o', 'u', 's', 'r'] {
        cases.push(format!("gh{kind}_{}", "a".repeat(12)));
    }
    cases
}

#[test]
fn credential_markers_touching_chinese_on_either_side_still_match() {
    for (i, sample) in samples().iter().enumerate() {
        for left in ["", "请暂存"] {
            for right in ["", "再确认"] {
                assert!(
                    credential_signal(&format!("{left}{sample}{right}")),
                    "case {i}"
                );
            }
        }
    }
}

#[test]
fn a_partial_marker_is_never_released_before_the_next_chunk() {
    let intro = "请暂存";
    for (i, sample) in samples().iter().enumerate() {
        for (split, _) in sample.char_indices().skip(1) {
            let first = format!("{intro}{}", &sample[..split]);
            if credential_signal(&first) {
                continue; // The first block is already rejected.
            }
            let released = stream_safe_prefix(&first, false);
            assert!(released <= intro.len(), "case {i}, split {split}");
            let next = format!("{}{}再确认", &first[released..], &sample[split..]);
            assert!(credential_signal(&next), "case {i}, split {split}");
        }
    }
}

#[test]
fn ordinary_identifiers_and_embedded_ascii_suffixes_are_not_credentials() {
    for normal in [
        "纸样编号是JM-735再确认",
        "短号SK-120031",
        "票据TASK-123456789012完成",
        "序号myghp_123456789012已存",
        "批号AKIA12345678901234567已存",
        "类别NonBearer 示例",
    ] {
        assert!(!credential_signal(normal));
        assert_eq!(stream_safe_prefix(normal, true), normal.len());
    }
}

fn setup() -> Result<(TempDir, Ledger, String)> {
    let temp = TempDir::new()?;
    let ledger = Ledger::create(temp.path().join("store"))?;
    let token = ledger.pair("writer", &["capture"])?;
    Ok((temp, ledger, token))
}

#[test]
fn split_credential_is_rejected_without_persisting_its_prefix() -> Result<()> {
    let (_temp, ledger, token) = setup()?;
    let key = json!({"session":"s","source":"stream"});
    let first = json!({"session":"s","source":"stream","part":0,"text":"请暂存ghp_","final":false});
    assert_eq!(ledger.rpc(&token, "stream.append", &first)?, "请暂存");
    let ledger = Ledger::open(&ledger.root)?;
    assert_eq!(ledger.rpc(&token, "stream.append", &first)?, "请暂存");
    let next = json!({"session":"s","source":"stream","part":1,"carry":"ghp_",
        "text":format!("{}再确认", "a".repeat(16))});
    assert_eq!(
        ledger.rpc(&token, "stream.append", &next).unwrap_err().0,
        "secret_stream_rejected"
    );
    assert_eq!(ledger.rpc(&token, "stream.read", &key)?, json!(["请暂存"]));
    assert_eq!(ledger.rpc(&token, "capture.receipt", &key)?, Value::Null);
    Ok(())
}

#[test]
fn rejected_turns_and_single_writes_leave_no_receipts_or_plaintext() -> Result<()> {
    let (_temp, ledger, token) = setup()?;
    let text = format!("请暂存sk-{}再确认", "a".repeat(16));
    let safe = json!({"session":"s","turn":"one","user":"编号JM-735","assistant":"收到"});
    for privacy in [0, 1] {
        for role in ["user", "assistant"] {
            let mut turn = safe.clone();
            turn["privacy"] = json!(privacy);
            turn[role] = json!(text);
            assert_eq!(
                ledger.rpc(&token, "capture.turn", &turn).unwrap_err().0,
                "sensitive_turn"
            );
        }
        let event =
            json!({"session":"s","source":"one","role":"user","text":text,"privacy":privacy});
        assert_eq!(
            ledger.capture(&token, &event).unwrap_err().0,
            "vault_unavailable"
        );
    }
    ledger.read(|db| {
        for table in ["evidence", "original_search", "jobs", "catalog_changes"] {
            assert!(!db.prepare(&format!("SELECT 1 FROM {table}"))?.exists([])?);
        }
        Ok(())
    })?;
    let first = ledger.rpc(&token, "capture.turn", &safe)?;
    let retry = ledger.rpc(&token, "capture.turn", &safe)?;
    assert_eq!(first["created"], true);
    assert_eq!(retry["created"], false);
    assert_eq!(first["ids"], retry["ids"]);
    Ok(())
}

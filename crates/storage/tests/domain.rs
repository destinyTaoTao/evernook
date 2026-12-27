use evernook_storage::*;

#[test]
fn canonical_time_ids_and_inputs_have_stable_error_codes() {
    assert_eq!(
        timestamp("2026-12-27T02:45:13.020+08:00").unwrap(),
        "2026-12-26T18:45:13.020000+00:00"
    );
    assert_eq!(
        timestamp("2026-12-27T02:45:13").unwrap_err().0,
        "invalid_timestamp"
    );
    assert_eq!(identifier("a/b").unwrap_err().0, "invalid_identifier");
    assert!(identifier("capture_turn.agent:01").is_ok());
    assert!(bounded_text("回", 3, false).is_ok());
    assert!(bounded_text("回", 2, false).is_err());
    assert!(bounded_text("", 0, true).is_ok());
    assert!(credential_signal("令牌为演示值"));
    assert!(!credential_signal("纸样编号是 JM-735"));
}

#[test]
fn synthetic_pairing_matches_the_existing_protocol() {
    fn hex(key: [u8; 32]) -> String {
        key.iter().map(|b| format!("{b:02x}")).collect()
    }
    assert_eq!(
        hex(shared_key("training-only")),
        "e49e4703aa9c312aab9b01b17336081cfa5194135f784d8a22fc2aeabc0c6d5d"
    );
    assert_eq!(
        hex(token_hash("training-only")),
        "085d8ec8706ef8ba4474a544fd8d285632242fd719ef32f54d1f89f1e2ab43db"
    );
}

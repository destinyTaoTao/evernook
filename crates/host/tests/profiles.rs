use evernook_host::{DSH_TRIAL_GUARD, connect, dsh_trial_config};
use evernook_storage::{Ledger, authorize};
use serde_json::Value;
use std::{fs, path::Path};

#[test]
fn trial_prefers_a_sibling_mcp_binary_when_installed_and_keeps_the_mcp_prefix() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let core = base.join(format!("EverNookCore{}", std::env::consts::EXE_SUFFIX));
    let sibling = base.join(format!("evernook-mcp{}", std::env::consts::EXE_SUFFIX));
    let config = || {
        let patch = dsh_trial_config(
            &core,
            &base.join("guard.mjs"),
            &base.join("recall.token"),
            8764,
        )
        .unwrap();
        let server = &patch[0]["insert"][1]["config"];
        assert_eq!(server["args"][0], "mcp");
        server["command"].as_str().unwrap().to_owned()
    };
    assert_eq!(config(), core.to_str().unwrap());
    fs::write(&sibling, "fixture").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&sibling, fs::Permissions::from_mode(0o700)).unwrap();
    }
    assert_eq!(config(), sibling.to_str().unwrap());
}

#[test]
fn five_independent_profiles_default_to_read_only_and_a_separate_trial_guard() {
    let tmp = tempfile::tempdir().unwrap();
    let ledger = Ledger::create(tmp.path().join("合成 账本")).unwrap();
    for host in ["codex", "claude", "dsh", "opencode", "generic"] {
        let first = connect(&ledger, host, None, 8764, "off").unwrap();
        assert_eq!(first["host"], host);
        assert_eq!(first["capture"], "off");
        let folder = Path::new(first["profile"].as_str().unwrap());
        let credential = folder.join("recall.token");
        assert!(!folder.join("capture.token").exists());
        let token = fs::read_to_string(&credential).unwrap();
        let reader = ledger.read(|db| authorize(db, &token, "recall")).unwrap();
        assert_eq!(reader.entry, format!("{host}.recall"));
        assert_eq!(reader.scopes.len(), 1);
        assert!(!first.to_string().contains(&token));
        let primary = fs::read_to_string(folder.join(first["files"][0].as_str().unwrap())).unwrap();
        assert!(primary.contains("--compact") && primary.contains("--matched-profiles"));
        assert!(
            !primary.contains("-m evernook")
                && !primary.contains("capture.token")
                && !primary.contains(&token)
        );
        assert_eq!(connect(&ledger, host, None, 8764, "").unwrap(), first);
        assert!(fs::read_to_string(&credential).unwrap() == token);
        if host == "dsh" {
            let trial = fs::read_to_string(folder.join("dsh-trial.json")).unwrap();
            let guard = folder.join("dsh_trial_guard.mjs");
            assert_eq!(fs::read_to_string(&guard).unwrap(), DSH_TRIAL_GUARD);
            let patch: Value = serde_json::from_str(&trial).unwrap();
            assert_eq!(patch[0]["insert"][0]["id"], "trial-text-tools");
            assert!(!primary.contains("trial-text-tools"));
            assert_eq!(
                patch,
                dsh_trial_config(&std::env::current_exe().unwrap(), &guard, &credential, 8764)
                    .unwrap()
            );
        }
    }
    assert_eq!(
        connect(&ledger, "unknown", None, 8764, "off")
            .unwrap_err()
            .0,
        "invalid_host"
    );
    assert_eq!(
        connect(&ledger, "codex", Some("../b"), 8764, "")
            .unwrap_err()
            .0,
        "invalid_identifier"
    );
    assert_eq!(
        connect(&ledger, "codex", None, 8888, "").unwrap_err().0,
        "agent_profile_conflict"
    );
}

#[test]
fn existing_capture_is_never_overwritten_or_silently_downgraded() {
    let tmp = tempfile::tempdir().unwrap();
    let ledger = Ledger::create(tmp.path().join("hooks")).unwrap();
    for (host, file) in [("codex", "hooks.json"), ("claude", "settings.json")] {
        let first = connect(&ledger, host, None, 8764, "private").unwrap();
        let path = Path::new(first["profile"].as_str().unwrap());
        let hook_path = path.join(file);
        let hook_text = fs::read_to_string(&hook_path).unwrap();
        let token = fs::read_to_string(path.join("capture.token")).unwrap();
        assert!(!hook_text.contains(&token));
        assert!(hook_text.contains("agent-hook") && hook_text.contains("UserPromptSubmit"));
        let writer = ledger.read(|db| authorize(db, &token, "capture")).unwrap();
        assert_eq!(writer.entry, host);
        assert_eq!(writer.scopes.len(), 1);
        assert_eq!(connect(&ledger, host, None, 8764, "").unwrap(), first);
        assert_eq!(
            connect(&ledger, host, None, 8764, "off").unwrap_err().0,
            "capture_already_enabled"
        );
        assert_eq!(
            connect(&ledger, host, None, 8764, "normal").unwrap_err().0,
            "agent_profile_conflict"
        );
        fs::write(&hook_path, "{}").unwrap();
        assert_eq!(
            connect(&ledger, host, None, 8764, "private").unwrap_err().0,
            "agent_profile_conflict"
        );
        assert_eq!(fs::read_to_string(&hook_path).unwrap(), "{}");
        fs::write(&hook_path, hook_text).unwrap();
        ledger.pair(host, &["capture"]).unwrap();
        assert_eq!(
            connect(&ledger, host, None, 8764, "").unwrap_err().0,
            "pairing_conflict"
        );
    }
}

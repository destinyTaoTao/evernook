use evernook_storage::Ledger;
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use tempfile::TempDir;

pub fn run(root: &Path, op: &str, args: &[&str]) -> Result<Value, String> {
    let reply = Command::new(env!("CARGO_BIN_EXE_evernook-trial"))
        .arg(op)
        .arg(root)
        .args(args)
        .env_remove("EVERNOOK_MANEKI_TOKEN_FILE")
        .env_remove("EVERNOOK_TOKEN")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    if !reply.status.success() {
        return Err(String::from_utf8(reply.stderr).unwrap().trim().to_owned());
    }
    serde_json::from_slice(&reply.stdout).map_err(|_| "invalid_reply".into())
}

pub fn setup() -> (TempDir, PathBuf, Ledger) {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("trial");
    run(&root, "setup", &[]).unwrap();
    let book = Ledger::open(root.join("memory")).unwrap();
    (tmp, root, book)
}

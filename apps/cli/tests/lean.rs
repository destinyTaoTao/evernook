use serde_json::Value;
use std::{
    fs,
    io::Write,
    process::{Command, Stdio},
};
use tempfile::TempDir;

#[test]
fn installed_reader_only_accepts_stdio_and_discovers_read_only_tools() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("memory");
    let core = env!("CARGO_BIN_EXE_evernook");
    let mcp = env!("CARGO_BIN_EXE_evernook-mcp");
    assert!(
        Command::new(core)
            .arg("init")
            .arg(&path)
            .output()
            .unwrap()
            .status
            .success()
    );
    let create = Command::new(core)
        .arg("connect")
        .arg(&path)
        .arg("dsh")
        .output()
        .unwrap();
    assert!(create.status.success());
    let patch: Value =
        serde_json::from_slice(&fs::read(path.join("agent-dsh/dsh.json")).unwrap()).unwrap();
    let config = &patch[0]["insert"][0]["config"];
    assert_eq!(
        fs::canonicalize(config["command"].as_str().unwrap()).unwrap(),
        fs::canonicalize(mcp).unwrap()
    );
    let mut process = Command::new(mcp)
        .args(
            config["args"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap()),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    process.stdin.take().unwrap().write_all(br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}
{"jsonrpc":"2.0","method":"notifications/initialized"}
{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}
"#).unwrap();
    let out = process.wait_with_output().unwrap();
    assert!(out.status.success());
    let lines = String::from_utf8(out.stdout).unwrap();
    let list: Value = serde_json::from_str(lines.lines().nth(1).unwrap()).unwrap();
    let tools = list["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 4);
    assert!(
        tools
            .iter()
            .all(|t| t["annotations"]["readOnlyHint"] == true)
    );
    assert!(
        !Command::new(mcp)
            .args(["pair", "test", "capture"])
            .output()
            .unwrap()
            .status
            .success()
    );
}

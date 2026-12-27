use evernook_host::Client;
use serde_json::{Value, json};
use std::{
    io::Write,
    net::TcpListener,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use tempfile::TempDir;

fn start(args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_evernook"));
    cmd.args(args)
        .env_remove("EVERNOOK_TOKEN")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

fn run(args: &[&str], input: &str) -> Value {
    let mut p = start(args).spawn().unwrap();
    p.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    let result = p.wait_with_output().unwrap();
    assert!(
        result.status.success(),
        "{} failed: {}",
        args[0],
        String::from_utf8_lossy(&result.stderr)
    );
    serde_json::from_slice(&result.stdout).unwrap()
}
fn rejected(args: &[&str], expected: &str) {
    let result = start(args).output().unwrap();
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
    assert_eq!(String::from_utf8(result.stderr).unwrap().trim(), expected);
}
struct Guard(Child);
impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn owner_commands_validate_consent_and_do_not_accept_pipe_approvals() {
    let d = TempDir::new().unwrap();
    let path = d.path().join("data");
    let root = path.to_str().unwrap();
    run(&["init", root], "");
    let event = run(&["note", root, "--id", "example"], "合成手记 EP-744\n");
    assert!(event["id"].is_string());
    let key = event["id"].as_str().unwrap();
    assert_eq!(
        run(&["note", root, "--id", "example"], "合成手记 EP-744\r\n")["id"],
        key
    );
    rejected(&["review", root, key], "trusted_terminal_required");
    rejected(&["inbox", root], "trusted_terminal_required");
    rejected(&["vault-init", root], "trusted_terminal_required");
    rejected(
        &["purge", root, key, "--confirm", "wrong"],
        "purge_confirmation_required",
    );
    assert_eq!(run(&["hide", root, key], "")["status"], "hide");
    assert_eq!(
        run(&["purge", root, key, "--confirm", key], "")["status"],
        "purge"
    );
    assert_eq!(
        run(&["dream-schedule", root, "--at", "02:19"], "")["at"],
        "02:19"
    );
    assert_eq!(
        run(&["dream-schedule", root, "--off"], "")["enabled"],
        false
    );
    assert!(run(&["status", root], "")["jobs"].is_object());
}

#[test]
fn authenticated_service_restricts_rpc_and_recovers_after_an_interrupted_session() {
    let d = TempDir::new().unwrap();
    let path = d.path().join("data");
    let root = path.to_str().unwrap();
    run(&["init", root], "");
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let pair = |name: &str, rights: &[&str]| {
        let mut args = vec!["pair", root, name];
        args.extend_from_slice(rights);
        let tok = run(&args, "");
        Client::new(port, tok["token"].as_str().unwrap()).unwrap()
    };
    let write = pair("capture", &["capture"]);
    let reader = pair("reader", &["recall"]);
    let jobs = pair("jobs", &["browse", "browse_jobs"]);
    let browse = pair("catalog", &["browse"]);
    let confirm = pair("approval", &["confirm"]);
    let service = || {
        let guard = Guard(
            start(&["serve", root, "--port", &port.to_string()])
                .spawn()
                .unwrap(),
        );
        let start = Instant::now();
        while confirm.call("status", &json!({})).is_err() {
            assert!(start.elapsed() < Duration::from_secs(12));
            std::thread::sleep(Duration::from_millis(50));
        }
        guard
    };
    let first = service();
    let event = json!({"role":"user","session":"s","source":"1","text":"合成编号是 QX-3360","receipt_details":true});
    let saved = write.call("capture", &event).unwrap();
    assert_eq!(saved["created"], true);
    assert_eq!(
        write.call("status", &json!({})).unwrap_err().0,
        "permission_denied"
    );
    assert_eq!(
        browse
            .call("browse", &json!({"resource":"runs"}))
            .unwrap_err()
            .0,
        "permission_denied"
    );
    assert!(jobs.call("browse", &json!({"resource":"runs"})).unwrap()["checkpoint"].is_string());
    for op in [
        "owner_decide",
        "configure",
        "purge",
        "note",
        "organize",
        "init",
        "hide",
        "model_status",
    ] {
        assert_eq!(
            confirm.call(op, &json!({})).unwrap_err().0,
            "unknown_operation"
        );
    }
    drop(first);
    let _second = service();
    assert_eq!(write.call("capture", &event).unwrap()["created"], false);
    let reply = reader
        .call("context", &json!({"query":"合成编号","deep":true}))
        .unwrap();
    assert!(reply.to_string().contains("QX-3360"));
    let _new = pair("reader", &["recall"]);
    assert!(
        reader
            .call("evidence", &json!({"evidence":saved["id"]}))
            .is_err()
    );
}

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
#[test]
fn subcommand_help_does_not_open_a_ledger_or_start_a_service() {
    let d = TempDir::new().unwrap();
    for (command, args) in [
        ("init", vec!["-h"]),
        ("local", vec!["--no-open", "--port", "0", "-h"]),
        ("desktop", vec!["--help"]),
        ("pair", vec!["missing", "--help"]),
        ("note", vec!["missing", "-h"]),
        ("connect", vec!["--help"]),
        ("agent-submit", vec!["-h"]),
        ("rpc", vec!["--help"]),
        ("mcp", vec!["-h"]),
        ("ann-rebuild", vec!["--help"]),
        ("purge", vec!["missing", "sample", "--help"]),
    ] {
        let result = start(&[command])
            .args(args)
            .current_dir(d.path())
            .output()
            .unwrap();
        assert_eq!(
            d.path().read_dir().unwrap().count(),
            0,
            "{command} wrote files"
        );
        assert!(
            result.status.success() && result.stderr.is_empty(),
            "{command}"
        );
        let help = String::from_utf8(result.stdout).unwrap();
        assert!(help.contains(&format!("evernook {command} ")), "{command}");
    }
    let mcp = Command::new(env!("CARGO_BIN_EXE_evernook-mcp"))
        .current_dir(d.path())
        .env_remove("EVERNOOK_TOKEN")
        .arg("--help")
        .output()
        .unwrap();
    assert!(mcp.status.success() && mcp.stderr.is_empty());
    assert!(
        String::from_utf8(mcp.stdout)
            .unwrap()
            .contains("--token-file")
    );
    assert_eq!(d.path().read_dir().unwrap().count(), 0);
}

#[test]
fn invalid_listener_options_do_not_initialize_a_directory() {
    let d = TempDir::new().unwrap();
    for (command, port) in [("local", "65536"), ("desktop", "abc")] {
        let result = start(&[command, "new", "--port", port])
            .current_dir(d.path())
            .output()
            .unwrap();
        assert!(!result.status.success());
        assert_eq!(
            String::from_utf8(result.stderr).unwrap().trim(),
            "invalid_port"
        );
        assert!(!d.path().join("new").exists());
    }
    let bad = start(&["init", "-x"])
        .current_dir(d.path())
        .output()
        .unwrap();
    assert!(!bad.status.success());
    assert!(!d.path().join("-x").exists());
}

#[test]
fn end_of_options_preserves_literal_hyphen_names() {
    let d = TempDir::new().unwrap();
    for args in [
        &["init", "--", "-h"][..],
        &["pair", "--", "-h", "tester", "recall"],
        &["status", "--", "-h"],
    ] {
        let result = start(args).current_dir(d.path()).output().unwrap();
        assert!(result.status.success(), "{}", args[0]);
        assert!(
            serde_json::from_slice::<Value>(&result.stdout)
                .unwrap()
                .is_object()
        );
    }
    assert!(
        d.path()
            .join("-h")
            .join(evernook_storage::DATABASE)
            .is_file()
    );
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

#[test]
fn local_recall_finds_topic_originals_when_no_summary_matches() {
    let d = TempDir::new().unwrap();
    let path = d.path().join("topic-originals");
    let book = evernook_storage::Ledger::create(&path).unwrap();
    let add = |topic: &str, privacy: i64| {
        book.write(|db| {
            let text = "项目 TP-408 已完成验收。";
            let key = evernook_storage::id();
            let (id, _) = evernook_storage::capture_local(db, "@notes", &json!({
                "session":"topic","source":key,"role":"user","text":text,"privacy":privacy
            }))?;
            evernook_memory::propose(db, &json!({
                "kind":"episode","slot":key,"topic":topic,"text":"验收已完成。","privacy":privacy,
                "materialize":true,
                "refs":[{"id":id,"start":0,"end":text.chars().count(),"quote":text}]
            }))?;
            Ok(id)
        }).unwrap()
    };
    let work = add("工作项目", 0);
    let private = add("工作项目", 1);
    add("日常生活", 0);
    let hidden = add("工作项目", 0);
    book.hide(&hidden, false).unwrap();
    let mut args = vec![
        "recall",
        "TP-408",
        "--data-dir",
        path.to_str().unwrap(),
        "--topic",
        "工作项目",
    ];
    let sparse = run(&args, "");
    assert_eq!(sparse["evidence"].as_array().unwrap().len(), 1);
    assert_eq!(sparse["evidence"][0]["id"], work);
    let mut limited = args.clone();
    limited.extend_from_slice(&["--budget", "640"]);
    let tight = run(&limited, "");
    assert_eq!(tight["evidence"][0]["id"], work);
    assert!(serde_json::to_vec(&tight).unwrap().len() <= 640);
    assert_eq!(tight["truncated"], true);
    args.push("--private");
    let local = run(&args, "");
    let hits = local["evidence"].as_array().unwrap();
    assert_eq!(hits.len(), 2);
    assert!(hits.iter().any(|e| e["id"] == private));

    // A non-matching, earlier citation must not take the only available slot.
    let target = book
        .write(|db| {
            let mut refs = Vec::new();
            for (source, text) in [
                ("first", "完成准备工作。"),
                ("second", "验收单 QR-729 已归档。"),
            ] {
                let (id, _) = evernook_storage::capture_local(
                    db,
                    "@notes",
                    &json!({
                        "session":"multiple","source":source,"role":"user","text":text
                    }),
                )?;
                refs.push(json!({"id":id,"start":0,"end":text.chars().count(),"quote":text}));
            }
            evernook_memory::propose(
                db,
                &json!({
                    "kind":"episode","slot":"archive","topic":"工作项目","text":"资料归档。",
                    "materialize":true,"refs":refs
                }),
            )?;
            Ok(refs[1]["id"].clone())
        })
        .unwrap();
    limited[1] = "QR-729";
    assert_eq!(run(&limited, "")["evidence"][0]["id"], target);
}

#[test]
fn local_recall_scopes_sparse_and_deep_originals_to_visible_topic_references() {
    let d = TempDir::new().unwrap();
    let path = d.path().join("topic-ledger");
    let root = path.to_str().unwrap();
    run(&["init", root], "");
    let note = |topic: &str, text: &str, privacy: &str| {
        run(
            &["note", root, "--topic", topic, "--privacy", privacy],
            text,
        )["id"]
            .clone()
    };
    let recall = |options: &[&str]| {
        let mut args = vec!["recall", "TP-408", "--data-dir", root];
        args.extend_from_slice(options);
        run(&args, "")
    };
    let work = note("工作项目", "项目编号 TP-408", "normal");
    let home = note("日常生活", "取件编号 TP-408", "normal");
    let private = note("工作项目", "内部编号 TP-408", "private");
    let expired = evernook_storage::Ledger::open(&path).unwrap().write(|db| {
        let text = "已过期的工单 TP-408";
        let (id, _) = evernook_storage::capture_local(db, "@notes", &json!({
            "session":"topic","source":"expired","role":"user","text":text
        }))?;
        evernook_memory::propose(db, &json!({
            "kind":"episode", "slot":"old", "topic":"工作项目", "text":text, "materialize":true,
            "valid_at":"2021-01-01T00:00:00Z", "expires_at":"2022-01-01T00:00:00Z",
            "refs":[{"id":id, "start":0, "end":text.chars().count(), "quote":text}]
        }))?;
        Ok(id)
    }).unwrap();

    let sparse = recall(&["--topic", "工作项目"]);
    assert_eq!(sparse["memories"].as_array().unwrap().len(), 1);
    assert_eq!(sparse["evidence"].as_array().unwrap().len(), 1);
    assert_eq!(sparse["evidence"][0]["id"], work);
    let missing = recall(&["--topic", "个人兴趣", "--deep"]);
    assert_eq!(missing["memories"], json!([]));
    assert_eq!(missing["evidence"], json!([]));

    let second = note("工作项目", "第二份报告 TP-408", "normal");
    let deep = recall(&["--topic", "工作项目", "--deep", "--private"]);
    let evidence = deep["evidence"].as_array().unwrap();
    assert_eq!(evidence.len(), 3);
    for expected in [work, second, private] {
        assert!(evidence.iter().any(|row| row["id"] == expected));
    }
    assert!(!deep.to_string().contains(&expired));
    let all = recall(&["--deep"]);
    assert!(
        all["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == home)
    );
}

#[test]
fn entity_timeline_uses_decision_times_and_hides_inaccessible_revision_dates() {
    let d = TempDir::new().unwrap();
    let path = d.path().join("entity-ledger");
    let root = path.to_str().unwrap();
    let book = evernook_storage::Ledger::create(&path).unwrap();
    let add = |text: &str, valid: &str, target: Option<&str>| {
        let (evidence, memory) = book.write(|db| {
            let (id, _) = evernook_storage::capture_local(db, "@notes", &json!({
                "session":"timeline","source":evernook_storage::id(),"role":"user","text":text
            }))?;
            let mut draft = json!({
                "kind":"fact","slot":"ticket","text":text,"valid_at":valid,
                "refs":[{"id":id,"start":0,"end":text.chars().count(),"quote":text}]
            });
            if let Some(old) = target {
                draft["action"] = json!("change");
                draft["target"] = json!(old);
            }
            Ok((id, evernook_memory::propose(db, &draft)?))
        }).unwrap();
        evernook_memory::owner(&book, "owner_decide", &json!({"id":memory, "accept":true}))
            .unwrap();
        (evidence, memory)
    };
    let (_, old) = add(
        "星桥展馆的门票编号是 AB-101。",
        "2024-01-01T00:00:00Z",
        None,
    );
    let changed = "2024-05-01T00:00:00Z";
    let (source, new) = add("星桥展馆的门票编号改为 AB-202。", changed, Some(&old));
    let decided: String = book
        .read(|db| {
            Ok(
                db.query_row("SELECT decided FROM memories WHERE id=?", [&old], |r| {
                    r.get(0)
                })?,
            )
        })
        .unwrap();
    let timeline = || {
        run(
            &["entity", "星桥展馆", "--timeline", "--data-dir", root],
            "",
        )
    };
    let both = timeline();
    assert_eq!(both["memories"][0]["id"], new);
    assert_eq!(both["memories"][0]["status"], "current");
    assert_eq!(both["memories"][1]["id"], old);
    assert_eq!(both["memories"][1]["state"], "active");
    assert_eq!(both["memories"][1]["status"], "historical");
    assert_eq!(both["memories"][1]["known_at"], decided);
    assert_eq!(both["edges"][1]["memory_id"], old);
    assert_eq!(both["edges"][1]["known_at"], decided);
    assert_eq!(both["edges"][1]["status"], "historical");
    assert_eq!(
        both["edges"][1]["invalid_at"],
        evernook_storage::timestamp(changed).unwrap()
    );

    let rendered = start(&[
        "entity",
        "星桥展馆",
        "--timeline",
        "--format",
        "text",
        "--data-dir",
        root,
    ])
    .output()
    .unwrap();
    assert!(rendered.status.success());
    let text = String::from_utf8(rendered.stdout).unwrap();
    assert!(text.contains("[历史] [fact] 星桥展馆的门票编号是 AB-101。"));
    assert!(text.contains("[现行] [fact] 星桥展馆的门票编号改为 AB-202。"));
    assert!(text.contains("[历史] 星桥展馆"));

    book.hide(&source, false).unwrap();
    let hidden = timeline();
    assert_eq!(hidden["memories"].as_array().unwrap().len(), 1);
    assert_eq!(hidden["memories"][0]["status"], "historical");
    assert_eq!(hidden["edges"].as_array().unwrap().len(), 1);
    assert_eq!(hidden["edges"][0]["memory_id"], old);
    assert!(hidden["edges"][0]["invalid_at"].is_null());
    assert!(!hidden.to_string().contains("2024-05-01"));
    let visible = run(&["entity", "星桥展馆", "--data-dir", root], "");
    assert_eq!(visible["entities"], json!([]));
}

#[test]
fn modernized_cli_supports_env_data_dir_inline_args_recall_facts_doctor_and_models_test() {
    let d = TempDir::new().unwrap();
    let data = d.path().join("modern-ledger");
    let data_str = data.to_str().unwrap();

    let run_with_env = |args: &[&str], input: &str| -> std::process::Output {
        let mut p = start(args)
            .env("EVERNOOK_DATA_DIR", data_str)
            .spawn()
            .unwrap();
        p.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        p.wait_with_output().unwrap()
    };

    // Help works for all new commands without touching disk.
    for cmd in ["recall", "remember", "facts", "doctor", "models"] {
        let out = start(&[cmd, "--help"])
            .current_dir(d.path())
            .output()
            .unwrap();
        assert!(out.status.success(), "{cmd} --help failed");
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(text.contains(&format!("evernook {cmd} ")), "{cmd}: {text}");
    }

    // `init` with EVERNOOK_DATA_DIR creates the ledger without positional dir.
    let init = run_with_env(&["init"], "");
    assert!(
        init.status.success(),
        "{}",
        String::from_utf8_lossy(&init.stderr)
    );
    assert!(data.join(evernook_storage::DATABASE).is_file());

    // `remember` inline text with `--format text` and JSON default.
    let rem_json = run_with_env(&["remember", "合成工单编号是 MN-808"], "");
    assert!(
        rem_json.status.success(),
        "{}",
        String::from_utf8_lossy(&rem_json.stderr)
    );
    let rem_val: Value = serde_json::from_slice(&rem_json.stdout).unwrap();
    assert_eq!(rem_val["created"], true);

    let rem_text = run_with_env(
        &[
            "remember",
            "合成私密偏好：偏爱深色终端",
            "--privacy",
            "private",
            "--format",
            "text",
        ],
        "",
    );
    assert!(
        rem_text.status.success(),
        "{}",
        String::from_utf8_lossy(&rem_text.stderr)
    );
    let rem_line = String::from_utf8(rem_text.stdout).unwrap();
    assert!(rem_line.contains("saved id=") && rem_line.contains("privacy=private"));

    // Inline `note <dir> <text>` also works without stdin.
    let inline_note = run(&["note", data_str, "合成内联手记 KV-404"], "");
    assert_eq!(inline_note["created"], true);

    // `recall` in json and text formats, verifying privacy gating.
    let rec_json = run_with_env(&["recall", "MN-808"], "");
    assert!(
        rec_json.status.success(),
        "{}",
        String::from_utf8_lossy(&rec_json.stderr)
    );
    let rec_val: Value = serde_json::from_slice(&rec_json.stdout).unwrap();
    assert!(rec_val.to_string().contains("MN-808"));

    let rec_text = run_with_env(&["recall", "MN-808", "--format", "text"], "");
    assert!(rec_text.status.success());
    let rec_md = String::from_utf8(rec_text.stdout).unwrap();
    assert!(rec_md.contains("记忆召回") && rec_md.contains("MN-808"));

    let rec_priv_default = run_with_env(&["recall", "深色终端"], "");
    assert!(rec_priv_default.status.success());
    assert!(
        !String::from_utf8(rec_priv_default.stdout)
            .unwrap()
            .contains("深色终端")
    );

    let rec_priv_explicit = run_with_env(&["recall", "深色终端", "--private"], "");
    assert!(rec_priv_explicit.status.success());
    assert!(
        String::from_utf8(rec_priv_explicit.stdout)
            .unwrap()
            .contains("深色终端")
    );

    // Propose and confirm a fact, then read it via `facts` (all + single slot + text).
    let book = evernook_storage::Ledger::open(&data).unwrap();
    let ev_id = rem_val["id"].as_str().unwrap();
    let fact_text = "合成工单编号是 MN-808";
    let proposal_id = book
        .write(|db| {
            evernook_memory::propose(
                db,
                &json!({
                    "kind": "fact",
                    "slot": "ticket_code",
                    "text": fact_text,
                    "refs": [{"id": ev_id, "start": 0, "end": fact_text.chars().count(), "quote": fact_text}]
                }),
            )
        })
        .unwrap();
    evernook_memory::owner(
        &book,
        "owner_decide",
        &json!({"id": proposal_id, "accept": true}),
    )
    .unwrap();

    let facts_all = run_with_env(&["facts"], "");
    assert!(
        facts_all.status.success(),
        "{}",
        String::from_utf8_lossy(&facts_all.stderr)
    );
    let facts_val: Value = serde_json::from_slice(&facts_all.stdout).unwrap();
    assert_eq!(facts_val["count"], 1);
    assert_eq!(facts_val["items"][0]["slot"], "ticket_code");

    let facts_slot = run_with_env(&["facts", "ticket_code", "--format", "text"], "");
    assert!(facts_slot.status.success());
    let facts_md = String::from_utf8(facts_slot.stdout).unwrap();
    assert!(facts_md.contains("MN-808"));

    // `evernook facts <fact_key>` resolves `fact:<id>` printed by `evernook facts`.
    let fact_key = facts_val["items"][0]["fact_key"].as_str().unwrap();
    let facts_by_key = run_with_env(&["facts", fact_key], "");
    assert!(facts_by_key.status.success());
    let facts_by_key_val: Value = serde_json::from_slice(&facts_by_key.stdout).unwrap();
    assert_eq!(facts_by_key_val["fact"]["text"], fact_text);
    assert_eq!(facts_by_key_val["fact"]["fact_key"], fact_key);

    // `doctor --json` and text output check permissions, schema, service, pairings, models, vector.
    let doc_json = run_with_env(&["doctor", "--json"], "");
    assert!(
        doc_json.status.success(),
        "{}",
        String::from_utf8_lossy(&doc_json.stderr)
    );
    let doc_val: Value = serde_json::from_slice(&doc_json.stdout).unwrap();
    assert_eq!(doc_val["ok"], true);
    let check_names: Vec<&str> = doc_val["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    for required in [
        "ledger_permissions",
        "schema",
        "service",
        "pairings",
        "models_config",
        "vector_index",
    ] {
        assert!(check_names.contains(&required), "missing check {required}");
    }

    let doc_text = run_with_env(&["doctor"], "");
    assert!(doc_text.status.success());
    assert!(
        String::from_utf8(doc_text.stdout)
            .unwrap()
            .contains("EverNook Doctor: OK")
    );

    // `models test` and `models list` work with and without config.
    let mt = run_with_env(&["models", "test"], "");
    assert!(
        mt.status.success(),
        "{}",
        String::from_utf8_lossy(&mt.stderr)
    );
    let mt_val: Value = serde_json::from_slice(&mt.stdout).unwrap();
    assert_eq!(mt_val["ok"], true);

    let ml = run_with_env(&["models", "list"], "");
    assert!(
        ml.status.success(),
        "{}",
        String::from_utf8_lossy(&ml.stderr)
    );
    let ml_val: Value = serde_json::from_slice(&ml.stdout).unwrap();
    assert!(ml_val["routes"].is_object());

    // `graph rebuild` and `entity` work against the v3/v4 entity graph.
    let gr = run_with_env(&["graph", "rebuild"], "");
    assert!(
        gr.status.success(),
        "{}",
        String::from_utf8_lossy(&gr.stderr)
    );
    let gr_val: Value = serde_json::from_slice(&gr.stdout).unwrap();
    assert!(gr_val["entities"].as_u64().unwrap() >= 1);

    let ent = run_with_env(&["entity", "MN-808"], "");
    assert!(
        ent.status.success(),
        "{}",
        String::from_utf8_lossy(&ent.stderr)
    );
    let ent_val: Value = serde_json::from_slice(&ent.stdout).unwrap();
    assert!(!ent_val["entities"].as_array().unwrap().is_empty());

    let ent_text = run_with_env(&["entity", "MN-808", "--timeline", "--format", "text"], "");
    assert!(ent_text.status.success());
    assert!(
        String::from_utf8(ent_text.stdout)
            .unwrap()
            .contains("MN-808")
    );

    // Fullwidth NFKC+casefold query resolves the same entity.
    let ent_nfkc = run_with_env(&["entity", "ｍｎ－８０８"], "");
    assert!(ent_nfkc.status.success());
    let ent_nfkc_val: Value = serde_json::from_slice(&ent_nfkc.stdout).unwrap();
    assert!(!ent_nfkc_val["entities"].as_array().unwrap().is_empty());

    // Hiding the backing evidence hides the entity and its aliases from `evernook entity`.
    let hidden_ev_id: String = book
        .read(|db| {
            Ok(db.query_row(
                "SELECT id FROM evidence WHERE body LIKE '%MN-808%' LIMIT 1",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    book.hide(&hidden_ev_id, false).unwrap();

    let ent_after_hide = run_with_env(&["entity", "MN-808"], "");
    assert!(ent_after_hide.status.success());
    let ent_after_val: Value = serde_json::from_slice(&ent_after_hide.stdout).unwrap();
    assert!(
        ent_after_val["entities"].as_array().unwrap().is_empty(),
        "hidden entity must not be returned by `evernook entity`: {ent_after_val}"
    );

    // `doctor` on a missing directory with `--models` must report fail cleanly, not abort.
    let missing = d.path().join("no-such-ledger");
    let fake_models = d.path().join("models.json");
    std::fs::write(&fake_models, "{}").unwrap();
    let doc_missing = start(&[
        "doctor",
        "--data-dir",
        missing.to_str().unwrap(),
        "--models",
        fake_models.to_str().unwrap(),
        "--json",
    ])
    .output()
    .unwrap();
    assert!(
        doc_missing.status.success(),
        "doctor should render JSON diagnostics rather than abort: {}",
        String::from_utf8_lossy(&doc_missing.stderr)
    );
    let doc_missing_val: Value = serde_json::from_slice(&doc_missing.stdout).unwrap();
    assert_eq!(doc_missing_val["ok"], false);
    assert!(
        doc_missing_val["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["name"] == "models_config" && c["status"] == "fail")
    );

    // `doctor` on an unmigrated v1 ledger must NOT mutate user_version (read-only).
    let v1_root = d.path().join("v1-readonly-doctor");
    let v1_book = evernook_storage::Ledger::create(&v1_root).unwrap();
    v1_book
        .write(|db| {
            db.pragma_update(None, "user_version", 1i64)?;
            Ok(())
        })
        .unwrap();
    drop(v1_book);
    let doc_v1 = start(&["doctor", "--data-dir", v1_root.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(
        doc_v1.status.success(),
        "{}",
        String::from_utf8_lossy(&doc_v1.stderr)
    );
    let doc_v1_val: Value = serde_json::from_slice(&doc_v1.stdout).unwrap();
    let schema_check = doc_v1_val["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "schema")
        .unwrap();
    assert_eq!(schema_check["status"], "warn");
    assert_eq!(schema_check["data"]["user_version"], 1);
    let still_v1 = evernook_storage::Ledger::inspect_readonly(&v1_root).unwrap();
    assert_eq!(
        still_v1.schema_version, 1,
        "doctor must remain read-only and never auto-migrate v1 -> v4"
    );
}

#[test]
fn local_recall_supports_as_of_detail_temporal_intent_and_entity_graph() {
    use chrono::{Duration, SecondsFormat, Utc};

    let d = TempDir::new().unwrap();
    let path = d.path().join("cli-pipeline");
    let root = path.to_str().unwrap();
    let book = evernook_storage::Ledger::create(&path).unwrap();

    // 1. Seed a bi-temporal fact changed in June 2025 (for --as-of & --detail index).
    let old_text = "云岚机房主开关代号是 SW-101。";
    let new_text = "云岚机房主开关代号改成了 SW-202。";
    let old_id = book
        .write(|db| {
            let (e1, _) = evernook_storage::capture_local(
                db,
                "@notes",
                &json!({"session":"cli","source":"s1","role":"user","text":old_text}),
            )?;
            evernook_memory::propose(
                db,
                &json!({
                    "kind":"fact","slot":"switch_code","text":old_text,
                    "valid_at":"2025-01-01T00:00:00Z",
                    "refs":[{"id":e1,"start":0,"end":old_text.chars().count(),"quote":old_text}]
                }),
            )
        })
        .unwrap();
    evernook_memory::owner(&book, "owner_decide", &json!({"id":old_id,"accept":true})).unwrap();
    let new_id = book
        .write(|db| {
            let (e2, _) = evernook_storage::capture_local(
                db,
                "@notes",
                &json!({"session":"cli","source":"s2","role":"user","text":new_text}),
            )?;
            evernook_memory::propose(
                db,
                &json!({
                    "kind":"fact","slot":"switch_code","action":"change","target":old_id,"text":new_text,
                    "valid_at":"2025-06-01T00:00:00Z",
                    "refs":[{"id":e2,"start":0,"end":new_text.chars().count(),"quote":new_text}]
                }),
            )
        })
        .unwrap();
    evernook_memory::owner(&book, "owner_decide", &json!({"id":new_id,"accept":true})).unwrap();

    // 2. Seed an episode from yesterday WITHOUT the word "昨天" in its body (temporal intent).
    let yesterday = (Utc::now() - Duration::days(1)).to_rfc3339_opts(SecondsFormat::Secs, true);
    let yest_text = "校准了恒温箱传感器，读数稳定在二十二度。";
    let yest_id = book
        .write(|db| {
            let (ev, _) = evernook_storage::capture_local(
                db,
                "@notes",
                &json!({"session":"cli","source":"y1","role":"user","text":yest_text,"occurred_at":yesterday}),
            )?;
            evernook_memory::propose(
                db,
                &json!({
                    "kind":"episode","slot":"sensor_cal","text":yest_text,"materialize":true,
                    "valid_at":yesterday,
                    "refs":[{"id":ev,"start":0,"end":yest_text.chars().count(),"quote":yest_text}]
                }),
            )
        })
        .unwrap();

    // 3. Seed two facts linked via a shared entity (for 2-hop entity graph PPR recall).
    let g1_text = "Project Aurora depends on RiverDB.";
    let g2_text = "RiverDB binds to PortConfig JM-808.";
    let (g1_id, g2_id) = book
        .write(|db| {
            let (e1, _) = evernook_storage::capture_local(
                db,
                "@notes",
                &json!({"session":"cli","source":"g1","role":"user","text":g1_text}),
            )?;
            let m1 = evernook_memory::propose(
                db,
                &json!({
                    "kind":"fact","slot":"aurora_db","text":g1_text,
                    "refs":[{"id":e1,"start":0,"end":g1_text.chars().count(),"quote":g1_text}]
                }),
            )?;
            let (e2, _) = evernook_storage::capture_local(
                db,
                "@notes",
                &json!({"session":"cli","source":"g2","role":"user","text":g2_text}),
            )?;
            let m2 = evernook_memory::propose(
                db,
                &json!({
                    "kind":"fact","slot":"river_port","text":g2_text,
                    "refs":[{"id":e2,"start":0,"end":g2_text.chars().count(),"quote":g2_text}]
                }),
            )?;
            Ok((m1, m2))
        })
        .unwrap();
    for id in [&g1_id, &g2_id] {
        evernook_memory::owner(&book, "owner_decide", &json!({"id":id,"accept":true})).unwrap();
    }
    evernook_memory::owner(&book, "rebuild_graph", &json!({})).unwrap();

    // Owner CLI full records retain the original local JSON contract, independently of RPC.
    let (known, decided, topic, occurred): (String, String, String, String) = book
        .read(|db| {
            Ok(db.query_row(
                "SELECT m.known,m.decided,t.topic,e.occurred FROM memories m
             JOIN memory_topics t ON t.memory=m.id JOIN refs r ON r.memory=m.id
             JOIN evidence e ON r.evidence=e.id WHERE m.id=?",
                [&new_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )?)
        })
        .unwrap();
    for extra in [
        &[][..],
        &["--topic", topic.as_str(), "--detail", "full"][..],
    ] {
        let mut args = vec!["recall", "SW-202", "--data-dir", root];
        args.extend_from_slice(extra);
        let packet = run(&args, "");
        let fact = &packet["memories"][0];
        assert_eq!(fact["id"], new_id);
        assert_eq!(fact["topic"], topic);
        assert_eq!(fact["fact_key"], format!("fact:{new_id}"));
        assert_eq!(fact["known_at"], known);
        assert_eq!(fact["sources"][0]["role"], "user");
        assert_eq!(fact["sources"][0]["occurred_at"], occurred);
        args.extend_from_slice(&["--budget", "512"]);
        let tight = run(&args, "");
        assert!(serde_json::to_vec(&tight).unwrap().len() <= 512);
        assert_eq!(tight["truncated"], true);
    }
    let reader = book.pair("local-reader", &["recall"]).unwrap();
    let rpc = evernook_memory::rpc(
        &book,
        &reader,
        "context",
        &json!({"query":"SW-202","egress":false}),
    )
    .unwrap();
    let fact = &rpc["memories"][0];
    assert_eq!(fact["id"], new_id);
    assert_eq!(fact["known_at"], decided);
    assert!(fact.get("topic").is_none());
    assert!(fact.get("fact_key").is_none());
    assert!(fact["sources"][0].get("role").is_none());
    assert!(fact["sources"][0].get("occurred_at").is_none());

    // `--as-of` evaluates fact validity at 2025-03-01 (returns SW-101, not SW-202).
    let hist = run(
        &[
            "recall",
            "主开关代号",
            "--as-of",
            "2025-03-01T00:00:00Z",
            "--data-dir",
            root,
        ],
        "",
    );
    assert_eq!(
        hist["as_of"],
        evernook_storage::timestamp("2025-03-01T00:00:00Z").unwrap()
    );
    assert!(
        hist["memories"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"] == old_id)
    );
    assert!(
        !hist["memories"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"] == new_id)
    );

    // `--detail index` returns L0 abstract cards without full `text`.
    let idx = run(
        &["recall", "SW-202", "--detail", "index", "--data-dir", root],
        "",
    );
    assert_eq!(idx["detail"], "index");
    let card = idx["memories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == new_id)
        .expect("SW-202 index card");
    assert!(card["abstract"].is_string());
    assert!(card.get("text").is_none());

    // Temporal intent routing: `evernook recall "昨天"` retrieves yesterday's episode.
    let temporal = run(&["recall", "昨天", "--data-dir", root], "");
    assert!(
        temporal["memories"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"] == yest_id),
        "expected yesterday's episode in temporal recall: {temporal}"
    );

    // 2-hop entity graph PPR: querying "Project Aurora" surfaces "RiverDB binds to PortConfig JM-808."
    let graph = run(&["recall", "Project Aurora", "--data-dir", root], "");
    assert!(
        graph["memories"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"] == g1_id),
        "expected direct match: {graph}"
    );
    assert!(
        graph["memories"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"] == g2_id),
        "expected 2-hop entity neighbor via PPR: {graph}"
    );

    // A partial source match must not displace a valid old-code alias.
    run(&["note", root, "--topic", &topic], "另一条编号 SW-101Z");
    for budget in ["512", "640"] {
        let old_code = run(
            &[
                "recall",
                "SW-101",
                "--data-dir",
                root,
                "--topic",
                &topic,
                "--deep",
                "--budget",
                budget,
            ],
            "",
        );
        assert!(old_code.to_string().contains("SW-202"), "{old_code}");
        assert!(!old_code.to_string().contains("SW-101Z"));
    }

    // Invalid `--detail` or `--as-of` fails cleanly with non-zero exit code.
    rejected(
        &["recall", "SW-202", "--detail", "bogus", "--data-dir", root],
        "invalid_detail",
    );
    rejected(
        &[
            "recall",
            "SW-202",
            "--as-of",
            "not-a-date",
            "--data-dir",
            root,
        ],
        "invalid_timestamp",
    );
}

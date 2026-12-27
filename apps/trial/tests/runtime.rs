mod common;
use common::{run, setup};
use evernook::service::Service;
use evernook_models::Models;
use serde_json::json;
use std::{fs, sync::Arc};

#[test]
fn only_a_live_marker_and_matching_core_can_report_processing() {
    let (_tmp, root, book) = setup();
    let service = Service::start(&book, 0, Arc::new(Models::new(&book, None).unwrap())).unwrap();
    let port = service.port().to_string();
    let marker = root.join(format!("trial-host/web-{port}-normal.lock"));
    let file = evernook_storage::create_private_file(&marker).unwrap();
    let status = || run(&root, "status", &["--port", &port]).unwrap();
    assert_eq!(status()["web"], "occupied");
    file.lock().unwrap();
    let active = status();
    assert_eq!(active["web"], "normal");
    assert_eq!(active["normal_followers"], 0);
    drop(service);
    assert_eq!(status()["web"], "unknown");
    drop(file);
    assert_eq!(status()["web"], "idle");
    let follow = root.join(format!("trial-host/normal-{port}-synthetic.lock"));
    let lock = evernook_storage::create_private_file(&follow).unwrap();
    lock.lock().unwrap();
    assert_eq!(status()["normal_followers"], 1);
    drop(lock);
    assert_eq!(status()["normal_followers"], 0);
    fs::write(marker, b"untrusted").unwrap();
    assert_eq!(status()["web"], "unknown");
}

#[test]
fn one_selected_log_requires_a_tier_and_private_stays_out_of_daily_counts() {
    let (_tmp, root, book) = setup();
    let service = Service::start(&book, 0, Arc::new(Models::new(&book, None).unwrap())).unwrap();
    let port = service.port().to_string();
    let log = root.join("trial-host/dsh/sessions/shard/test");
    fs::create_dir_all(&log).unwrap();
    let file = log.join("session.v4.jsonl");
    let path = file.to_str().unwrap();
    let data = |session: &str| {
        let mut bytes = String::new();
        for line in [
            json!({"type":"session","id":session,"version":4,"isSeeded":false,"delegationDepth":0}),
            json!({"type":"turn/start","seq":0,"data":{"turn":1}}),
            json!({"type":"user/message","seq":1,"surfaceOp":"append","time":1712345000000i64,
                "data":{"role":"user","source":{"kind":"user"},"content":[{"type":"text","text":"synthetic fixture"}]}}),
            json!({"type":"turn/end","seq":2,"data":{"turn":1,"reason":{"kind":"completed"}}}),
        ] {
            bytes.push_str(&line.to_string());
            bytes.push('\n');
        }
        fs::write(&file, bytes).unwrap();
    };
    data("hidden");
    assert_eq!(
        run(&root, "logs", &[]).unwrap()["logs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(run(&root, "capture", &[path, "--port", &port]).is_err());
    let sync = |tier| {
        run(
            &root,
            "capture",
            &[path, "--port", &port, "--privacy", tier],
        )
        .unwrap()
    };
    assert_eq!(sync("private")["completed_text_turns"], 1);
    assert_eq!(run(&root, "days", &[]).unwrap()["days"], json!([]));
    data("visible");
    assert_eq!(sync("normal")["completed_text_turns"], 1);
    assert_eq!(sync("normal")["completed_text_turns"], 1);
    let rows = run(&root, "days", &[]).unwrap();
    assert_eq!(rows["days"][0]["activity"]["user"], 1);
    assert!(!rows.to_string().contains("synthetic fixture"));
}

#[test]
fn a_real_follower_lock_is_released_on_process_death_and_stale_locks_cannot_grant_access() {
    use std::{
        process::{Command, Stdio},
        time::{Duration, Instant},
    };
    let (_tmp, root, book) = setup();
    let service = Service::start(&book, 0, Arc::new(Models::new(&book, None).unwrap())).unwrap();
    let port = service.port().to_string();
    let session = root.join("trial-host/dsh/sessions/a/sample");
    fs::create_dir_all(&session).unwrap();
    let log = session.join("session.v4.jsonl");
    fs::write(
        &log,
        concat!(
            r#"{"type":"session","id":"demo","version":4,"isSeeded":false,"delegationDepth":0}"#,
            "\n"
        ),
    )
    .unwrap();
    let status = || run(&root, "status", &["--port", &port]).unwrap();
    assert_eq!(status()["normal_state"], "never");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_evernook-trial"));
    cmd.arg("capture")
        .arg(&root)
        .arg(&log)
        .args(["--port", &port, "--privacy", "normal", "--follow"])
        .env("EVERNOOK_MANEKI_TOKEN_FILE", "invalid-global-pointer")
        .env_remove("EVERNOOK_TOKEN")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let mut worker = cmd.spawn().unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    let active = loop {
        let current = status();
        if current["normal_followers"] == 1
            || worker.try_wait().unwrap().is_some()
            || Instant::now() > until
        {
            break current;
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    let _ = worker.kill();
    let output = worker.wait_with_output().unwrap();
    assert_eq!(
        active["normal_state"],
        "following",
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(active["web"], "occupied");
    let stopped = status();
    assert_eq!(stopped["normal_followers"], 0);
    assert_eq!(stopped["normal_state"], "stopped");
    for item in fs::read_dir(root.join("trial-host")).unwrap().flatten() {
        if item.file_name().to_string_lossy().starts_with("normal-") {
            assert!(fs::read(item.path()).unwrap().is_empty());
        }
    }
}

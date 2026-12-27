//! Cross-process equivalent of the lost-reply capture probe. Only a child of
//! this test, serving an ephemeral ledger over authenticated loopback, exits.
use evernook_host::{Client, serve};
use evernook_storage::{Ledger, Result, write_private};
use serde_json::{Value, json};
use std::{
    env, fs,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const MODE: &str = "EVERNOOK_SYNTHETIC_RECOVERY_WORKER";
const LOST: &str = "lost-reply";
const COUNT: usize = 100;

fn worker(mode: &str) -> Result<()> {
    let cwd = env::current_dir()?;
    assert!(matches!(mode, "interrupt" | "resume"));
    assert!(
        cwd.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("evernook-recovery-")
    );
    let book = Ledger::open(cwd.join("ledger"))?;
    let storage = book.clone();
    let interrupt = mode == "interrupt";
    let server = serve(&book, 0, move |token, op, args| {
        let result = match op {
            "capture" | "capture.receipt" | "evidence" => storage.rpc(token, op, args)?,
            "context" => evernook_memory::context(&storage, token, args, &[])?,
            _ => return Err("unknown_operation".into()),
        };
        if interrupt && op == "capture" && args["source"] == LOST {
            // Ledger::rpc has committed. The server has not yet encoded an RPC response.
            std::process::exit(91);
        }
        Ok(result)
    })?;
    write_private(&book.root.join(mode), server.port().to_string().as_bytes())?;
    // EOF on the private control pipe shuts down a healthy worker and also
    // prevents an orphan server if its parent disappears during a test.
    std::io::stdin().read_line(&mut String::new())?;
    Ok(())
}

struct Worker(Child);

impl Worker {
    fn start(book: &Ledger, mode: &str) -> Result<(Self, u16)> {
        let mut cmd = Command::new(env::current_exe()?);
        cmd.args(["--exact", "committed_capture_survives_a_lost_rpc_reply"])
            .env(MODE, mode)
            .current_dir(book.root.parent().unwrap())
            .stdin(Stdio::piped())
            .stdout(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        let mut child = Self(cmd.spawn()?);
        let ready = book.root.join(mode);
        let deadline = Instant::now() + Duration::from_secs(30);
        while !ready.try_exists()? {
            assert!(
                child.0.try_wait()?.is_none(),
                "worker exited before startup"
            );
            assert!(Instant::now() < deadline, "startup timeout");
            thread::sleep(Duration::from_millis(10));
        }
        let port = fs::read_to_string(ready)?.parse().expect("loopback port");
        Ok((child, port))
    }

    fn expect_exit(mut self, code: i32) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = self.0.try_wait()? {
                assert_eq!(status.code(), Some(code));
                return Ok(());
            }
            assert!(Instant::now() < deadline, "worker did not exit");
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

fn timed(samples: &mut Vec<Duration>, client: &Client, op: &str, args: &Value) -> Result<Value> {
    let start = Instant::now();
    let result = client.call(op, args)?;
    samples.push(start.elapsed());
    Ok(result)
}

fn summary(name: &str, mut samples: Vec<Duration>) {
    assert_eq!(samples.len(), COUNT);
    samples.sort_unstable();
    let ms = |p: usize| samples[(COUNT * p).div_ceil(100) - 1].as_secs_f64() * 1000.;
    eprintln!("{name} n={COUNT} p50_ms={:.2} p95_ms={:.2}", ms(50), ms(95));
}

#[test]
fn committed_capture_survives_a_lost_rpc_reply() -> Result<()> {
    if let Ok(mode) = env::var(MODE) {
        return worker(&mode);
    }
    let temp = tempfile::Builder::new()
        .prefix("evernook-recovery-")
        .tempdir()?;
    let book = Ledger::create(temp.path().join("ledger"))?;
    let writer = book.pair("synthetic-writer", &["capture"])?;
    let reader = book.pair("synthetic-reader", &["recall"])?;
    let (child, port) = Worker::start(&book, "interrupt")?;
    let capture = Client::new(port, &writer)?;
    let (mut writes, mut retries, mut reads) = (Vec::new(), Vec::new(), Vec::new());
    let mut events = Vec::new();
    for i in 0..COUNT {
        let event = json!({"session":format!("s{}",i/20),"source":format!("row-{i}"),
            "role":"user","text":format!("合成纸样批次 EV{i:05}。")});
        let receipt = timed(&mut writes, &capture, "capture", &event)?;
        assert!(receipt["id"].is_string());
        events.push((event, receipt["id"].clone()));
    }
    let mut lost = json!({"session":"interrupted","source":LOST,
        "role":"user","text":"合成未送达回执"});
    assert_eq!(
        capture.call("capture", &lost).unwrap_err().0,
        "service_unavailable"
    );
    child.expect_exit(91)?;
    // A subsequent attempt while the process is down must not fabricate a receipt.
    assert_eq!(
        capture.call("capture", &lost).unwrap_err().0,
        "service_unavailable"
    );

    let (mut restarted, port) = Worker::start(&book, "resume")?;
    let capture = Client::new(port, &writer)?;
    let recall = Client::new(port, &reader)?;
    let original = capture.call(
        "capture.receipt",
        &json!({"session":lost["session"],"source":LOST}),
    )?;
    assert!(original["id"].is_string());
    lost["receipt_details"] = json!(true);
    let recovered = capture.call("capture", &lost)?;
    assert_eq!(recovered["created"], false);
    assert_eq!(recovered["id"], original["id"]);
    assert_eq!(
        recall.call("evidence", &json!({"evidence":recovered["id"]}))?["text"],
        lost["text"]
    );
    for (i, (mut event, id)) in events.into_iter().enumerate() {
        event["receipt_details"] = json!(true);
        let receipt = timed(&mut retries, &capture, "capture", &event)?;
        assert_eq!(receipt["created"], false);
        assert_eq!(receipt["id"], id);
        let result = timed(
            &mut reads,
            &recall,
            "context",
            &json!({"query":format!("EV{i:05}"),"deep":true}),
        )?;
        assert!(
            result["evidence"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["id"] == id),
            "missing original at index {i}"
        );
    }
    drop(restarted.0.stdin.take());
    restarted.expect_exit(0)?;
    book.read(|db| {
        let count: i64 = db.query_row("SELECT count(*) FROM evidence", [], |r| r.get(0))?;
        assert_eq!(count, COUNT as i64 + 1);
        let mut pending = db.prepare(
            "SELECT 1 FROM jobs WHERE session='interrupted' AND kind='micro' AND finished IS NULL",
        )?;
        assert!(pending.exists([])?);
        Ok(())
    })?;
    summary("capture", writes);
    summary("replay", retries);
    summary("cross_host_recall", reads);
    Ok(())
}

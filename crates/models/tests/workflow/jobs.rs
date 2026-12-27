use super::fixture::*;
use evernook_models::Models;
use evernook_storage::Result;
use serde_json::{Value, json};
use std::{
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};

#[test]
fn windows_resume_after_reopen_and_quote_offsets_are_characters() -> Result<()> {
    let book = Book::new()?;
    let quotes = ["开始的决定", "中间的决定", "末尾的决定"];
    let original = format!(
        "{}{}{}{}{}",
        quotes[0],
        "🌿".repeat(555),
        quotes[1],
        "乙".repeat(555),
        quotes[2]
    );
    let source = book.capture("long", &original, 0)?;
    let job = book.end()?;
    let server = Server::chat(move |index, request| {
        let row = &request["sources"][0];
        assert!(row["text"].as_str().unwrap().starts_with(quotes[index]));
        assert!(row["text"].as_str().unwrap().chars().count() <= 560);
        json!([{"kind":"episode","slot":"ignored","text":quotes[index],
            "sources":[{"id":row["id"],"quote":quotes[index]}]}])
    });
    for index in 0..3 {
        let models = book.models(json!({"micro":server.local()}))?;
        assert_eq!(
            run(&models)?,
            if index == 2 { "completed" } else { "partial" }
        );
        assert_eq!(
            book.count("SELECT count(*) FROM micro_processed")?,
            i64::from(index == 2)
        );
        assert_eq!(book.count("SELECT max(start) FROM refs")?, index * 560);
    }
    assert_eq!(book.end()?, job);
    let models = book.models(json!({"micro":server.local()}))?;
    assert_eq!(run(&models)?, "idle");
    assert_eq!(
        models.command("backfill-long", &json!({"id":source}))?["status"],
        "already_tracked"
    );
    assert_eq!(server.calls(), 3);
    assert_eq!(book.count("SELECT count(DISTINCT slot) FROM memories")?, 3);
    assert_eq!(book.count("SELECT next_offset FROM micro_progress")?, 1125);
    Ok(())
}

#[test]
fn retry_then_pages_record_separate_inputs_rejections_and_outputs() -> Result<()> {
    let book = Book::new()?;
    let ids = (0..26)
        .map(|i| book.capture(&format!("id{i}"), &format!("合成消息 {i}"), 0))
        .collect::<Result<Vec<_>>>()?;
    book.end()?;
    let server = Server::spawn(|index, _, request| {
        if index == 0 {
            return json!("HTTP/1.1 503 Server Error\r\nContent-Length: 10\r\n\r\nprivate-id");
        }
        let data: Value =
            serde_json::from_str(request["messages"][1]["content"].as_str().unwrap()).unwrap();
        let valid = episode(&data["sources"][0]);
        let mut invalid = valid.clone();
        invalid["kind"] = json!("fact");
        invalid["action"] = json!("invalid");
        reply(json!([valid,{"kind":"unsupported"},invalid]))
    });
    let models = book.models(json!({"micro":server.local()}))?;
    assert_eq!(run(&models).unwrap_err().0, "provider_failed");
    assert_eq!(run(&models)?, "idle");
    assert_eq!(server.calls(), 1);
    book.sql("UPDATE jobs SET retry=NULL")?;
    assert_eq!(run(&models)?, "partial");
    assert_eq!(run(&models)?, "completed");
    let first = book.runs(0, json!({"limit":2}))?;
    let second = book.runs(0, json!({"limit":2,"cursor":first["next_cursor"]}))?;
    let done = &first["items"][0];
    let part = &first["items"][1];
    let retry = &second["items"][0];
    assert_eq!(first["total"], 3);
    assert_eq!(second["total"], 3);
    assert_eq!(second["next_cursor"], Value::Null);
    assert_eq!(first["recorded_since"], retry["started_at"]);
    assert_eq!(done["input_ids"], json!(&ids[24..]));
    assert_eq!(part["input_ids"], json!(&ids[..24]));
    assert_eq!(retry["input_ids"], part["input_ids"]);
    assert_eq!(retry["error"], "provider_failed");
    assert_eq!(retry["state"], "retry");
    assert!(retry["retry_at"].is_string());
    assert_eq!(retry["output_ids"], json!([]));
    for page in [done, part] {
        assert_eq!(page["accepted"], 1);
        assert_eq!(page["rejected"], 2);
        assert_eq!(
            page["rejection_counts"],
            json!({"conversion":1,"validation":1})
        );
        assert_eq!(page["rejection_reasons"], json!({"invalid_draft":2}));
        assert_eq!(
            book.runs(0, json!({"run_id":page["id"]}))?["items"],
            json!([page])
        );
    }
    assert_ne!(done["output_ids"], part["output_ids"]);
    assert_eq!(
        book.runs(0, json!({"kind":"micro","state":"partial"}))?["items"],
        json!([part])
    );
    assert!(!book.runs(0, json!({}))?.to_string().contains("private-id"));
    for invalid in [
        json!({"cursor":"9".repeat(500)}),
        json!({"run_id":"0"}),
        json!({"limit":26}),
        json!({"limit":true}),
        json!({"state":"malformed"}),
        json!({"kind":"bad"}),
    ] {
        assert!(book.runs(0, invalid).is_err());
    }
    Ok(())
}

#[test]
fn interrupted_result_write_rolls_back_receipts_and_recovers_lease() -> Result<()> {
    let book = Book::new()?;
    let id = book.capture("old", "合成记录", 0)?;
    book.end()?;
    let server = Server::chat(|_, request| json!([episode(&request["sources"][0])]));
    let models = book.models(json!({"micro":server.local()}))?;
    book.sql("CREATE TRIGGER result_failure BEFORE INSERT ON run_results BEGIN SELECT RAISE(ABORT,'simulated'); END")?;
    assert!(run(&models).is_err());
    let runs = book.runs(0, json!({}))?;
    assert_eq!(runs["items"][0]["state"], "running");
    assert_eq!(runs["items"][0]["input_ids"], json!([id]));
    assert_eq!(runs["items"][0]["accepted"], Value::Null);
    for table in ["micro_processed", "job_outcomes", "memories"] {
        assert_eq!(book.count(&format!("SELECT count(*) FROM {table}"))?, 0);
    }
    book.sql("DROP TRIGGER result_failure; UPDATE jobs SET lease_until='2001-01-01'")?;
    let runs = book.runs(0, json!({}))?;
    assert_eq!(runs["items"][0]["state"], "interrupted");
    assert_eq!(runs["items"][0]["finalized"], false);
    assert_eq!(run(&models)?, "completed");
    assert_eq!(book.count("SELECT count(*) FROM memories")?, 1);
    assert_eq!(book.count("SELECT count(*) FROM micro_processed")?, 1);
    Ok(())
}

#[test]
fn competing_lease_and_superseding_capture_protect_publication() -> Result<()> {
    let book = Book::new()?;
    let first = book.capture("old", "先到来源", 0)?;
    book.end()?;
    let (start, started) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let server = Server::chat(move |index, request| {
        if index == 0 {
            start.send(()).unwrap();
            wait.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        json!([episode(&request["sources"][0])])
    });
    let models = Arc::new(book.models(json!({"micro":server.local()}))?);
    let worker = models.clone();
    let pending = thread::spawn(move || run(&worker));
    started.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(book.runs(0, json!({}))?["items"][0]["state"], "running");
    assert_eq!(run(&models)?, "idle");
    book.capture("later", "后到来源", 0)?;
    book.end()?;
    release.send(()).unwrap();
    assert_eq!(pending.join().unwrap()?, "stale");
    assert_eq!(models.command("status", &json!({}))?["recent"], json!([]));
    let runs = book.runs(0, json!({}))?;
    assert_eq!(runs["items"][0]["state"], "stale");
    assert_eq!(runs["items"][0]["input_ids"], json!([first]));
    assert_eq!(runs["items"][0]["output_ids"], json!([]));
    assert_eq!(run(&models)?, "completed");
    assert_eq!(book.count("SELECT count(*) FROM micro_processed")?, 2);
    assert_eq!(server.calls(), 2);
    Ok(())
}

#[test]
fn desktop_disable_during_request_stops_next_partition_without_blocking_commands() -> Result<()> {
    let book = Book::new()?;
    book.capture("normal", "普通合成文本", 0)?;
    let private = book.capture("private", "本地合成文本", 1)?;
    book.end()?;
    let (start, started) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let server = Server::chat(move |_, request| {
        assert!(!request.to_string().contains(&private));
        start.send(()).unwrap();
        wait.recv_timeout(Duration::from_secs(5)).unwrap();
        json!([])
    });
    let models = Arc::new(Models::desktop(&book.ledger)?);
    models.command("configure", &server.desktop())?;
    let worker = models.clone();
    let pending = thread::spawn(move || worker.tick());
    started.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(models.command("model_status", &json!({}))?["running"], true);
    let mut off = server.desktop();
    off["mode"] = json!("off");
    models.command("configure", &off)?;
    release.send(()).unwrap();
    let _ = pending.join().unwrap();
    models.tick()?;
    let status = models.command("model_status", &json!({}))?;
    assert_eq!(status["running"], false);
    assert_eq!(status["config"]["mode"], "off");
    assert!(status["error"].is_null());
    assert_eq!(server.calls(), 1);
    Ok(())
}

#[test]
fn status_and_run_links_recheck_source_visibility_without_changing_counts() -> Result<()> {
    let book = Book::new()?;
    let normal = book.capture("a", "普通", 0)?;
    let private = book.capture("b", "仅本地", 1)?;
    book.end()?;
    let server = Server::chat(|_, request| json!([episode(&request["sources"][0])]));
    let models = book.models(json!({"micro":server.local()}))?;
    assert_eq!(run(&models)?, "completed");
    let public = book.runs(0, json!({}))?;
    assert_eq!(public["items"][0]["input_ids"], json!([normal]));
    assert_eq!(public["items"][0]["accepted"], 2);
    assert_eq!(
        public["items"][0]["output_ids"].as_array().unwrap().len(),
        1
    );
    let local = book.runs(1, json!({}))?;
    assert_eq!(local["items"][0]["input_ids"], json!([normal, private]));
    assert_eq!(local["items"][0]["output_ids"].as_array().unwrap().len(), 2);
    assert!(!public.to_string().contains(&private));
    assert!(book.runs(2, json!({})).is_err());
    book.ledger.hide(&normal, false)?;
    book.ledger.hide(&private, true)?;
    for ceiling in 0..=1 {
        let runs = book.runs(ceiling, json!({}))?;
        assert_eq!(runs["items"][0]["input_ids"], json!([]));
        assert_eq!(runs["items"][0]["output_ids"], json!([]));
        assert_eq!(runs["items"][0]["accepted"], 2);
    }
    Ok(())
}

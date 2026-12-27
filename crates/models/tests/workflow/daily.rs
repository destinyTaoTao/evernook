use super::fixture::*;
use evernook_models::Models;
use evernook_storage::Result;
use serde_json::{Value, json};
use std::{
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};

fn dream(models: &Models) -> Result<Value> {
    models.command("run-dream", &json!({}))
}

#[test]
fn manual_runs_while_off_and_wakes_configured_partitions_without_leasing_micro() -> Result<()> {
    let book = Book::new()?;
    let empty = Models::new(&book.ledger, None)?;
    empty.command("dream-schedule", &json!({"off":true}))?;
    assert_eq!(dream(&empty)?["status"], "no_new_evidence");
    book.capture("a", "样例", 0)?;
    book.end()?;
    let first = dream(&empty)?;
    assert_eq!(first["status"], "waiting_model");
    assert_eq!(first["partitions"], json!({"normal":"waiting_model"}));
    assert_eq!(book.runs(1, json!({}))?["items"][0]["input_ids"], json!([]));
    assert_eq!(dream(&empty)?["status"], "waiting_model");
    let server = Server::chat(|_, request| {
        json!([{"kind":"soul","slot":"tone","text":"仅提议",
        "sources":[{"id":request["sources"][0]["id"],"quote":"样例"}]}])
    });
    let model = book.models(json!({"dream":server.local()}))?;
    model.tick()?;
    assert_eq!(server.calls(), 0);
    let result = dream(&model)?;
    assert_eq!(result["partitions"], json!({"normal":"completed"}));
    assert_eq!(result["status"], "completed");
    assert_eq!(dream(&model)?["status"], "already_completed");
    assert_eq!(
        book.count(
            "SELECT count(*) FROM jobs WHERE kind='micro' AND finished IS NULL AND retry IS NULL"
        )?,
        1
    );
    assert_eq!(
        book.count("SELECT count(*) FROM memories WHERE kind='soul' AND state='pending'")?,
        1
    );
    assert_eq!(server.calls(), 1);
    Ok(())
}

#[test]
fn failure_is_per_partition_and_a_withdrawn_retry_never_replays_the_success() -> Result<()> {
    let book = Book::new()?;
    let normal = book.capture("public", "合成普通内容", 0)?;
    let private = book.capture("local", "只在本机处理", 1)?;
    let server = Server::spawn(|idx, _, request| {
        if idx == 0 {
            assert!(!request.to_string().contains("只在本机处理"));
            return json!({"choices":[{"finish_reason":"length"}]});
        }
        assert!(!request.to_string().contains("合成普通内容"));
        reply(json!([]))
    });
    let models = book.models(json!({"dream":server.local()}))?;
    let result = dream(&models)?;
    assert_eq!(result["status"], "partial");
    assert_eq!(
        result["partitions"],
        json!({"normal":"retry","private":"completed"})
    );
    assert!(result["retry_at"].is_string());
    assert_eq!(dream(&models)?["status"], "deferred");
    assert_eq!(
        models.command("status", &json!({}))?["recent"][0]["error"],
        "model_output_truncated"
    );
    assert!(!book.runs(0, json!({}))?.to_string().contains(&private));
    book.ledger.hide(&normal, false)?;
    book.sql("UPDATE jobs SET retry=NULL WHERE kind='dream'")?;
    let resumed = dream(&models)?;
    assert_eq!(resumed["status"], "completed");
    assert_eq!(
        resumed["partitions"],
        json!({"normal":"no_visible_sources","private":"completed"})
    );
    assert_eq!(server.calls(), 2);
    Ok(())
}

#[test]
fn malformed_payloads_and_redirects_leave_a_retry_without_echoing_response_text() -> Result<()> {
    for (body, expected) in [
        (
            "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://127.0.0.1:1/forbidden\r\nContent-Length: 0\r\n\r\n",
            "provider_failed",
        ),
        (
            "HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nsensitive!",
            "invalid_model_response",
        ),
    ] {
        let book = Book::new()?;
        book.capture("source", "sample", 0)?;
        let server = Server::spawn(move |_, _, _| json!(body));
        let models = book.models(json!({"dream":server.local()}))?;
        assert_eq!(dream(&models).unwrap_err().0, expected);
        assert_eq!(dream(&models)?["status"], "deferred");
        let status = models.command("status", &json!({}))?;
        assert_eq!(status["recent"][0]["error"], expected);
        assert_eq!(status["jobs"]["retry"], 1);
        assert!(!status.to_string().contains("sensitive"));
        assert_eq!(server.calls(), 1);
    }
    Ok(())
}

#[test]
fn manual_dream_respects_an_existing_claim_and_finishes_after_disable() -> Result<()> {
    let book = Book::new()?;
    book.capture("source", "sample", 0)?;
    let (start, started) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let server = Server::chat(move |_, _| {
        start.send(()).unwrap();
        wait.recv_timeout(Duration::from_secs(5)).unwrap();
        json!([])
    });
    let models = Arc::new(book.models(json!({"dream":server.local()}))?);
    let worker = models.clone();
    let pending = thread::spawn(move || dream(&worker));
    started.recv_timeout(Duration::from_secs(5)).unwrap();
    models.command("dream-schedule", &json!({"off":true}))?;
    assert_eq!(dream(&models)?["status"], "running");
    release.send(()).unwrap();
    assert_eq!(pending.join().unwrap()?["status"], "completed");
    assert_eq!(dream(&models)?["status"], "already_completed");
    assert_eq!(server.calls(), 1);
    Ok(())
}

#[test]
fn calendar_and_history_anchor_after_a_long_prefix_are_checked_before_archiving() -> Result<()> {
    let book = Book::new()?;
    let mut parents = Vec::new();
    let mut refs = Vec::new();
    let quotes = ["昨天启动样例索引的分段构建。", "样例索引通过分段验证。"];
    for (idx, quote) in quotes.iter().enumerate() {
        let start = if idx == 0 { 860 } else { 0 };
        let text = format!("{}{quote}", "甲".repeat(start));
        let id = book.ledger.capture(
            &book.token,
            &json!({"session":"origin","source":format!("item{idx}"),"role":"user",
            "text":text,"occurred_at":"2026-01-01T00:30:00+14:00"}),
        )?["id"]
            .clone();
        let parent = book.ledger.write(|db| {
            evernook_memory::propose(
                db,
                &json!({"kind":"episode",
            "slot":format!("sample{idx}"),"text":quote,"topic":"工作项目","materialize":true,
            "refs":[{"id":id,"start":start,"end":start+quote.chars().count(),"quote":quote}]}),
            )
        })?;
        parents.push(parent);
        refs.push(json!({"id":id,"quote":quote}));
    }
    let server = Server::chat(move |_, request| {
        assert_eq!(request["background"].as_array().unwrap().len(), 2);
        for r in &refs {
            let item = request["sources"]
                .as_array()
                .unwrap()
                .iter()
                .find(|s| s["id"] == r["id"])
                .unwrap();
            assert!(
                item["text"]
                    .as_str()
                    .unwrap()
                    .contains(r["quote"].as_str().unwrap())
            );
            assert!(item["text"].as_str().unwrap().chars().count() <= 560);
            assert_eq!(item["day"], "2026-01-01");
        }
        json!([
            {"kind":"insight","slot":"false-date","text":"2026-01-01启动样例索引","sources":[refs[0]]},
            {"kind":"insight","slot":"other","text":"样例索引完成验证","merge_subject":"样例索引","merge_of":parents,"sources":[refs[0]]},
            {"kind":"insight","slot":"summary","text":"昨天启动样例索引并完成分段验证","merge_subject":"样例索引","merge_of":parents,"sources":refs}
        ])
    });
    let models = book.models(json!({"dream":server.local()}))?;
    assert_eq!(dream(&models)?["status"], "completed");
    let status = models.command("status", &json!({}))?;
    assert_eq!(status["recent"][0]["accepted"], 1);
    assert_eq!(
        status["recent"][0]["rejection_reasons"],
        json!({"unsupported_dream_date":1,"unsupported_merge_parent":1})
    );
    assert_eq!(book.count("SELECT count(*) FROM dream_merges")?, 2);
    assert_eq!(
        book.count("SELECT count(*) FROM memories WHERE state='archived'")?,
        2
    );
    assert_eq!(
        book.count(
            "SELECT count(*) FROM memories WHERE body LIKE '2025-12-31%' AND kind='insight'"
        )?,
        1
    );
    assert_eq!(book.count("SELECT count(*) FROM refs r JOIN memories m ON m.id=r.memory WHERE kind='insight' AND start=860")?, 1);
    assert_eq!(
        book.runs(0, json!({}))?["items"][0]["context_ids"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    Ok(())
}

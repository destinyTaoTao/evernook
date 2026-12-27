//! Check the actual UTF-8 JSON sent over HTTP, including the second escape
//! pass of the nested user message. Fixtures use no model or live data.
#[allow(dead_code)]
#[path = "workflow/fixture.rs"]
mod fixture;

use evernook_storage::Result;
use fixture::{Book, Server, reply, run};
use serde_json::{Value, json};
use std::sync::mpsc;

fn fixture_model() -> (Server, mpsc::Receiver<(usize, Value)>) {
    let (tx, rx) = mpsc::channel();
    let peer = Server::spawn(move |_, _, request| {
        let input: Value =
            serde_json::from_str(request["messages"][1]["content"].as_str().unwrap()).unwrap();
        tx.send((request.to_string().len(), input)).unwrap();
        reply(json!([]))
    });
    (peer, rx)
}

#[test]
fn escaped_micro_pages_resume_in_order_and_only_advance_dispatched_windows() -> Result<()> {
    let book = Book::new()?;
    let mut queued = Vec::new();
    for i in 0..26 {
        let line = format!(
            "synthetic terminal output {i} {}",
            "\u{1b}".repeat(if i == 0 { 1120 } else { 525 })
        );
        let id = book.capture(&format!("row{i}"), &line, 0)?;
        queued.push((id, line));
    }
    book.end()?;
    let (server, requests) = fixture_model();
    let mut windows = 0;
    while !queued.is_empty() {
        let models = book.models(json!({"micro":server.local()}))?;
        let state = run(&models)?;
        let (bytes, page) = requests.try_recv().unwrap();
        let sent = page["sources"].as_array().unwrap();
        assert!((1..=24).contains(&sent.len()));
        assert!(bytes <= 65_536);
        for (source, (id, remaining)) in sent.iter().zip(queued.iter_mut()) {
            assert_eq!(source["id"], *id);
            let next: String = remaining.chars().take(560).collect();
            assert_eq!(source["text"], next);
            remaining.drain(..next.len());
        }
        let ids: Vec<_> = sent.iter().map(|source| source["id"].clone()).collect();
        let runs = book.runs(0, json!({}))?;
        assert_eq!(runs["items"][0]["input_ids"], json!(ids));
        windows += sent.len();
        queued.retain(|(_, remaining)| !remaining.is_empty());
        assert_eq!(
            book.count("SELECT count(*) FROM micro_processed")?,
            26 - queued.len() as i64
        );
        assert_eq!(
            state,
            if queued.is_empty() {
                "completed"
            } else {
                "partial"
            }
        );
        assert!(server.calls() <= 28);
    }
    assert_eq!(windows, 28);
    assert!(server.calls() >= 3);
    assert_eq!(book.count("SELECT count(*) FROM run_inputs")?, 28);
    assert_eq!(run(&book.models(json!({"micro":server.local()}))?)?, "idle");
    Ok(())
}

#[test]
fn escaped_dream_preserves_cited_old_windows_and_newest_sources_per_tier() -> Result<()> {
    let book = Book::new()?;
    let mut anchors = Vec::new();
    for (i, quote) in ["样例索引开始构建。", "样例索引通过测试。"]
        .iter()
        .enumerate()
    {
        let start = if i == 0 { 860 } else { 0 };
        let text = format!("{}{quote}", "甲".repeat(start));
        let id = book.capture(&format!("anchor{i}"), &text, 0)?;
        let parent = book.ledger.write(|db| {
            evernook_memory::propose(
                db,
                &json!({"kind":"episode","slot":format!("sample{i}"),"text":quote,
            "topic":"工作项目","materialize":true,"refs":[{"id":id,"start":start,
            "end":start+quote.chars().count(),"quote":quote}]}),
            )
        })?;
        anchors.push((id, parent, *quote));
    }
    let mut recent = Vec::new();
    for i in 0..24 {
        recent.push(book.capture(
            &format!("row{i}"),
            &format!("{i} {}", "\u{1b}".repeat(545)),
            0,
        )?);
    }
    let private = book.capture("local", "本地测试材料", 1)?;
    let (server, requests) = fixture_model();
    let models = book.models(json!({"dream":server.local()}))?;
    let dream = || models.command("run-dream", &json!({}));
    assert_eq!(dream()?["status"], "completed");
    let (bytes, page) = requests.try_recv().unwrap();
    assert!(bytes <= 65_536);
    let sources = page["sources"].as_array().unwrap();
    let history = page["background"].as_array().unwrap();
    assert!((3..24).contains(&sources.len()));
    assert_eq!(history.len(), 2);
    for (source, (id, parent, quote)) in sources.iter().zip(&anchors) {
        assert_eq!(&source["id"], id);
        let text = source["text"].as_str().unwrap();
        assert!(text.contains(quote) && text.chars().count() <= 560);
        let row = history.iter().find(|row| row["id"] == *parent).unwrap();
        assert_eq!(row["source_ids"], json!([id]));
    }
    let ids: Vec<_> = sources.iter().map(|s| s["id"].clone()).collect();
    assert_eq!(&ids[2..], &recent[recent.len() - (ids.len() - 2)..]);
    let contexts: Vec<_> = history.iter().map(|r| r["id"].clone()).collect();
    let runs = book.runs(0, json!({}))?;
    assert_eq!(runs["items"][0]["input_ids"], json!(ids));
    assert_eq!(runs["items"][0]["context_ids"], json!(contexts));
    let (_, local) = requests.try_recv().unwrap();
    assert_eq!(local["sources"].as_array().unwrap().len(), 1);
    assert_eq!(local["sources"][0]["id"], private);
    assert_eq!(local["background"], json!([]));
    assert_eq!(dream()?["status"], "already_completed");
    assert_eq!(server.calls(), 2);
    Ok(())
}

// Calibrate with the same serialized prompt instead of baking the length of
// today's system instructions into the fixture. ESC becomes "\\u001b" on wire.
#[test]
fn exact_json_limit_fits_and_one_extra_byte_defers_the_whole_turn() -> Result<()> {
    const N: usize = 17;
    let (server, requests) = fixture_model();
    let send = |body_bytes: usize| -> Result<(Book, String, usize, Value)> {
        let line = |index: usize| {
            let size = body_bytes / N + usize::from(index < body_bytes % N);
            let text = format!("{}{}", "\u{1b}".repeat(size / 7), "x".repeat(size % 7));
            assert!(text.len() <= 560);
            text
        };
        let book = Book::new()?;
        for i in 0..N - 2 {
            book.capture(&format!("row{i}"), &line(i), 0)?;
        }
        book.ledger.capture_turn(
            &book.token,
            &json!({"session":"s","turn":"pair",
            "user":line(N-2),"assistant":line(N-1)}),
        )?;
        book.end()?;
        let state = run(&book.models(json!({"micro":server.local()}))?)?;
        let (bytes, page) = requests.try_recv().unwrap();
        Ok((book, state, bytes, page))
    };
    let (_, _, small, _) = send(N)?;
    let payload = 65_536 - (small - N);
    let (_, state, bytes, page) = send(payload)?;
    assert_eq!(state, "completed");
    assert_eq!(bytes, 65_536);
    assert_eq!(page["sources"].as_array().unwrap().len(), N);

    let (book, state, bytes, page) = send(payload + 1)?;
    assert_eq!(state, "partial");
    assert!(bytes < 65_536);
    assert_eq!(page["sources"].as_array().unwrap().len(), N - 2);
    assert_eq!(
        run(&book.models(json!({"micro":server.local()}))?)?,
        "completed"
    );
    let (_, page) = requests.try_recv().unwrap();
    assert_eq!(page["sources"].as_array().unwrap().len(), 2);
    assert_eq!(page["sources"][0]["role"], "user");
    assert_eq!(page["sources"][1]["role"], "assistant");
    assert_eq!(
        book.count("SELECT count(*) FROM micro_processed")?,
        N as i64
    );
    Ok(())
}

#[test]
fn omitted_context_is_absent_from_run_links_and_draft_dependencies() -> Result<()> {
    use evernook_memory::{owner, propose};
    use std::collections::{BTreeSet, HashMap};

    let book = Book::new()?;
    let mut provenance = HashMap::new();
    for kind in ["episode", "fact"] {
        for i in 0..8 {
            let slot = format!("{kind}{i}");
            let text = format!("{slot} {}", "\u{1b}".repeat(548));
            let source = book.capture(&slot, &text, 0)?;
            let key = book.ledger.write(|db| {
                propose(
                    db,
                    &json!({"kind":kind,"slot":slot,
                "text":text,"topic":"工作项目","materialize":true,
                "refs":[{"id":source,"start":0,"end":text.len(),"quote":text}]}),
                )
            })?;
            if kind == "fact" {
                owner(
                    &book.ledger,
                    "owner_decide",
                    &json!({"id":key,"accept":true}),
                )?;
            }
            provenance.insert(key, source);
        }
    }
    let quote = "这是今天的样例记录。";
    let newest = book.capture("latest", &format!("{quote}{}", "\u{1b}".repeat(535)), 0)?;
    let (tx, rx) = mpsc::channel();
    let server = Server::spawn(move |_, _, request| {
        let input: Value =
            serde_json::from_str(request["messages"][1]["content"].as_str().unwrap()).unwrap();
        let last = input["sources"].as_array().unwrap().last().unwrap();
        let draft = json!({"kind":"insight","slot":"sample","text":quote,
            "sources":[{"id":last["id"],"quote":quote}]});
        tx.send((request.to_string().len(), input)).unwrap();
        reply(json!([draft]))
    });
    let model = book.models(json!({"dream":server.local()}))?;
    assert_eq!(
        model.command("run-dream", &json!({}))?["status"],
        "completed"
    );
    let (bytes, page) = rx.try_recv().unwrap();
    assert!(bytes <= 65_536);
    let facts = page["fact_heads"].as_array().unwrap();
    let history = page["background"].as_array().unwrap();
    assert!((1..8).contains(&facts.len()));
    assert!(!history.is_empty());
    let sent: Vec<_> = page["sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].clone())
        .collect();
    assert_eq!(sent.last().unwrap(), &newest);
    for item in history {
        assert!(
            item["source_ids"]
                .as_array()
                .unwrap()
                .iter()
                .all(|s| sent.contains(s))
        );
    }
    let context: Vec<_> = facts
        .iter()
        .chain(history)
        .map(|r| r["id"].clone())
        .collect();
    let run = &book.runs(0, json!({}))?["items"][0];
    assert_eq!(run["input_ids"], json!(sent));
    assert_eq!(run["context_ids"], json!(context));
    assert_eq!(run["accepted"], 1);
    let mut expected: BTreeSet<_> = sent
        .iter()
        .map(|id| id.as_str().unwrap().to_owned())
        .chain(
            context
                .iter()
                .map(|id| provenance[id.as_str().unwrap()].clone()),
        )
        .collect();
    let basis: BTreeSet<String> = book.ledger.read(|db| {
        // Approval evidence is a local dependency, never a model source.
        for fact in facts {
            let receipt: String = db.query_row(
                "SELECT approval FROM memories WHERE id=?1",
                [fact["id"].as_str().unwrap()],
                |row| row.get(0),
            )?;
            assert!(!sent.contains(&json!(receipt)));
            expected.insert(receipt);
        }
        let mut stmt = db.prepare("SELECT evidence FROM memory_basis WHERE memory=?1")?;
        Ok(stmt
            .query_map([run["output_ids"][0].as_str().unwrap()], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    })?;
    assert_eq!(basis, expected);
    Ok(())
}

//! Cross selection, audit and commit boundaries without sleeping. Only page
//! preparation reads this worker-local clock. All other code, including job
//! claims, ledger transactions and HTTP, runs through the normal public API.
#[path = "fixture.rs"]
#[allow(
    dead_code,
    reason = "shared loopback fixture also serves unrelated integration tests"
)]
mod fixture;

use chrono::{Duration, SecondsFormat, Utc};
use evernook_memory::{owner, propose};
use evernook_storage::{Result, id};
use fixture::{Book, Server, run};
use serde_json::{Value, json};
use std::{cell::RefCell, collections::VecDeque, sync::mpsc};

thread_local! {
    static SAMPLES: RefCell<Option<VecDeque<String>>> = const { RefCell::new(None) };
    static AFTER_READ: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
}

pub(crate) fn now() -> String {
    // The first sample follows the SELECT that establishes the read snapshot.
    if let Some(write) = AFTER_READ.take() {
        write();
    }
    SAMPLES.with_borrow_mut(|clock| match clock {
        Some(samples) => samples
            .pop_front()
            .expect("unexpected extra selection or retry"),
        None => evernook_storage::now(),
    })
}

// Sample at snapshot, after audit, after commit and when revalidating
// immediately before dispatch. Rolled-back pages omit the last two checks.
fn at<T>(samples: &[&str], command: impl FnOnce() -> Result<T>) -> Result<T> {
    SAMPLES.set(Some(samples.iter().map(|s| s.to_string()).collect()));
    let result = command();
    let remaining = SAMPLES.take().unwrap();
    let result = result?;
    assert!(remaining.is_empty(), "missing clock check before dispatch");
    Ok(result)
}

fn edge(minutes: i64) -> String {
    (Utc::now() + Duration::minutes(minutes)).to_rfc3339_opts(SecondsFormat::Micros, false)
}

fn approved(
    book: &Book,
    privacy: i64,
    slot: &str,
    text: &str,
    fields: Value,
) -> Result<(String, String)> {
    let source = book.ledger.capture(
        &book.token,
        &json!({
            "source":id(),"session":"prior","role":"user","text":text,"privacy":privacy
        }),
    )?["id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut draft = json!({"kind":"fact","slot":slot,"text":text,
        "refs":[{"id":source,"start":0,"end":text.chars().count(),"quote":text}]});
    draft
        .as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    let key = book.ledger.write(|db| propose(db, &draft))?;
    owner(
        &book.ledger,
        "owner_decide",
        &json!({"id":key,"accept":true}),
    )?;
    Ok((key, source))
}

fn witness() -> (Server, mpsc::Receiver<Value>) {
    let (tx, rx) = mpsc::channel();
    let server = Server::chat(move |_, payload| {
        tx.send(payload).unwrap();
        json!([])
    });
    (server, rx)
}

fn context_ids(book: &Book) -> Result<Vec<String>> {
    book.ledger.read(|db| {
        Ok(db
            .prepare("SELECT memory FROM run_memories WHERE role='context' ORDER BY rowid")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    })
}

fn refresh_during_audit(commit: bool) -> Result<()> {
    let book = Book::new()?;
    let end = edge(2);
    let (old, _) = approved(
        &book,
        0,
        "ticket",
        "暂用合成号码 UG-718。",
        json!({"expires_at":end}),
    )?;
    let source = book.capture("one", "请核对票据。", 0)?;
    book.end()?;
    let (server, requests) = witness();
    let models = book.models(json!({"micro":server.local()}))?;
    let start = evernook_storage::now();
    let mut ticks = vec![start.as_str()];
    if commit {
        ticks.push(&start);
    }
    ticks.extend([end.as_str(); 5]); // boundary followed by one full retry
    assert_eq!(at(&ticks, || run(&models))?, "completed");
    assert_eq!(server.calls(), 1);
    let payload = requests.try_recv().unwrap();
    assert_eq!(payload["fact_heads"], json!([]));
    assert!(!payload.to_string().contains(&old));
    assert_eq!(payload["sources"][0]["id"], source);
    assert!(context_ids(&book)?.is_empty());
    assert_eq!(book.count("SELECT count(*) FROM run_inputs")?, 1);
    assert_eq!(
        book.runs(0, json!({}))?["items"][0]["input_ids"],
        json!([source])
    );
    Ok(())
}

#[test]
fn expiry_while_recording_inputs_rolls_back_and_refreshes_once() -> Result<()> {
    refresh_during_audit(false)
}

#[test]
fn expiry_during_commit_withdraws_unsent_links_before_refresh() -> Result<()> {
    refresh_during_audit(true)
}

fn expiring_pair(book: &Book, privacy: i64) -> Result<[String; 2]> {
    let ends = [edge(2), edge(4)];
    for (i, end) in ends.iter().enumerate() {
        approved(
            book,
            privacy,
            &format!("note-{i}"),
            &format!("合成资料 {i}。"),
            json!({"expires_at":end}),
        )?;
    }
    Ok(ends)
}

fn cap_first_lease(book: &Book, until: &str) -> Result<()> {
    book.sql(&format!(
        "CREATE TRIGGER lease_edge AFTER INSERT ON run_attempts WHEN NEW.seq=1 BEGIN
         UPDATE jobs SET lease_until='{until}' WHERE id=NEW.job; END"
    ))
}

#[test]
fn lease_ending_at_audit_leaves_no_receipt_or_dispatch() -> Result<()> {
    let book = Book::new()?;
    book.capture("question", "请核对记录。", 0)?;
    book.end()?;
    let lease = edge(1);
    cap_first_lease(&book, &lease)?;
    let (server, _requests) = witness();
    let models = book.models(json!({"micro":server.local()}))?;
    assert_eq!(
        at(&[&evernook_storage::now(), &lease], || run(&models))?,
        "stale"
    );
    assert_eq!(server.calls(), 0);
    let runs = book.runs(0, json!({}))?;
    assert_eq!(runs["items"][0]["state"], "stale");
    assert_eq!(runs["items"][0]["input_ids"], json!([]));
    assert_eq!(book.count("SELECT count(*) FROM run_inputs")?, 0);
    assert_eq!(book.count("SELECT count(*) FROM micro_processed")?, 0);
    Ok(())
}

#[test]
fn consecutive_expiries_requeue_without_inputs_or_drafts() -> Result<()> {
    let book = Book::new()?;
    let [first, second] = expiring_pair(&book, 0)?;
    let source = book.capture("question", "查验合成记录。", 0)?;
    book.end()?;
    let (server, requests) = witness();
    let models = book.models(json!({"micro":server.local()}))?;
    let start = evernook_storage::now();
    assert_eq!(
        at(&[&start, &first, &first, &second], || run(&models))?,
        "partial"
    );
    assert_eq!(server.calls(), 0);
    let runs = book.runs(0, json!({}))?;
    assert_eq!(runs["items"][0]["state"], "partial");
    for table in ["run_inputs", "run_memories", "micro_processed"] {
        assert_eq!(book.count(&format!("SELECT count(*) FROM {table}"))?, 0);
    }
    assert_eq!(at(&[second.as_str(); 4], || run(&models))?, "completed");
    assert_eq!(server.calls(), 1);
    let payload = requests.try_recv().unwrap();
    assert_eq!(payload["sources"][0]["id"], source);
    assert_eq!(payload["fact_heads"], json!([]));
    Ok(())
}

fn second_partition(dream: bool, lease: bool) -> Result<()> {
    let book = Book::new()?;
    let (stable, _) = approved(&book, 0, "box", "普通样品在左侧。", json!({}))?;
    let [first, second] = expiring_pair(&book, 1)?;
    let normal = book.capture("first", "普通合成资料已核对。", 0)?;
    let private = book.capture("next", "本机合成资料已核对。", 1)?;
    let op = if dream {
        "run-dream"
    } else {
        book.end()?;
        "run-jobs"
    };
    let boundary = if lease {
        let until = edge(1); // lease ends before either fact changes
        cap_first_lease(&book, &until)?;
        until
    } else {
        first.clone()
    };
    let ids = [normal.clone(), private.clone()];
    let expected = stable.clone();
    let server = Server::chat(move |i, payload| {
        let rows = payload["sources"].as_array().unwrap();
        assert!(!rows.iter().any(|row| row["id"] == ids[1 - i]));
        let source = rows.iter().find(|row| row["id"] == ids[i]).unwrap();
        if i == 0 {
            assert_eq!(payload["fact_heads"][0]["id"], expected);
        } else {
            assert_eq!(payload["fact_heads"], json!([]));
        }
        let mut draft = fixture::episode(source);
        if dream {
            draft["kind"] = json!("insight");
            draft["slot"] = json!(format!("sample-{i}"));
        }
        json!([draft])
    });
    let models = book.models(json!({"micro":server.local(),"dream":server.local()}))?;
    let command = || models.command(op, &json!({}));
    let start = evernook_storage::now();
    // Normal page sent, then Private crosses the first edge during COMMIT.
    let mut ticks = vec![start.as_str(); 6];
    ticks.push(&boundary);
    if !lease {
        ticks.extend([first.as_str(), &first, &second]);
    }
    let partial = at(&ticks, command)?;
    assert_eq!(partial["status"], "partial");
    assert_eq!(server.calls(), 1);
    assert_eq!(context_ids(&book)?, std::slice::from_ref(&stable));
    let during = book.runs(1, json!({}))?;
    let done = &during["items"][0];
    assert_eq!(done["state"], "partial");
    assert_eq!(done["accepted"], 1);
    assert!(done["output_ids"][0].is_string());
    assert!(!during.to_string().contains(&private));
    if dream {
        assert_eq!(
            partial["partitions"],
            json!({"normal":"completed","private":"retry"})
        );
    } else {
        assert_eq!(done["input_ids"], json!([normal]));
        assert_eq!(book.count("SELECT count(*) FROM micro_processed")?, 1);
    }
    let completed = at(&[second.as_str(); 4], command)?;
    assert_eq!(completed["status"], "completed");
    assert_eq!(server.calls(), 2);
    assert_eq!(context_ids(&book)?, [stable]);
    let finished = book.runs(1, json!({}))?;
    let resumed = &finished["items"][0];
    assert_eq!(resumed["accepted"], 1);
    assert_ne!(done["output_ids"], resumed["output_ids"]);
    assert_eq!(
        book.count("SELECT count(*) FROM memories WHERE kind IN ('episode','insight')")?,
        2
    );
    if dream {
        assert_eq!(
            completed["partitions"],
            json!({"normal":"completed","private":"completed"})
        );
    } else {
        assert_eq!(resumed["input_ids"], json!([private]));
        assert_eq!(book.count("SELECT count(*) FROM micro_processed")?, 2);
    }
    for source in [normal, private] {
        book.ledger.read(|db| {
            let count: i64 = db.query_row(
                "SELECT count(*) FROM run_inputs WHERE evidence=?1",
                [source],
                |r| r.get(0),
            )?;
            assert_eq!(count, 1);
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn micro_keeps_completed_page_when_private_lease_expires() -> Result<()> {
    second_partition(false, true)
}

#[test]
fn dream_keeps_completed_page_when_private_lease_expires() -> Result<()> {
    second_partition(true, true)
}

#[test]
fn micro_keeps_completed_page_when_private_context_expires_twice() -> Result<()> {
    second_partition(false, false)
}

#[test]
fn dream_keeps_completed_page_when_private_context_expires_twice() -> Result<()> {
    second_partition(true, false)
}

fn head_ids(payload: &Value) -> Vec<String> {
    payload["fact_heads"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn private_successor_alone_expires_the_public_snapshot() -> Result<()> {
    let book = Book::new()?;
    let end = edge(2);
    let (prior, _) = approved(&book, 0, "gate", "原入口在西侧。", json!({}))?;
    let (next, _) = approved(
        &book,
        1,
        "gate",
        "仅本机可见的入口。",
        json!({
            "action":"change","target":prior,"valid_at":end
        }),
    )?;
    // Fill the optimistic page to exercise the supplementary lookup. No other
    // fact expires here, so the private transition must invalidate the page.
    let mut stable = vec![];
    for i in 0..11 {
        stable.push(
            approved(
                &book,
                0,
                &format!("box-{i}"),
                &format!("合成箱位 {i}。"),
                json!({}),
            )?
            .0,
        );
    }
    stable.reverse();
    let source = book.capture("check", "核对合成登记 UC-381。", 0)?;
    book.end()?;
    let (server, requests) = witness();
    let models = book.models(json!({"micro":server.local()}))?;
    let start = evernook_storage::now();
    let before = book
        .ledger
        .read(|db| evernook_memory::fact_heads(db, 0, &start))?;
    assert_eq!(before.len(), 12);
    assert_eq!(before[11]["id"], prior);
    assert_eq!(
        at(&[&start, &end, &end, &end, &end, &end], || run(&models))?,
        "completed"
    );
    assert_eq!(server.calls(), 1);
    let payload = requests.try_recv().unwrap();
    assert_eq!(head_ids(&payload), stable);
    assert_eq!(context_ids(&book)?, stable);
    assert_eq!(payload["sources"][0]["id"], source);
    for forbidden in [prior.as_str(), &next, "仅本机可见的入口", "原入口在西侧"] {
        assert!(!payload.to_string().contains(forbidden));
    }
    Ok(())
}

enum Recovery {
    Revision,
    Purge,
    ExpiredTask,
}

fn catch_up(case: Recovery) -> Result<()> {
    let book = Book::new()?;
    let end = edge(2);
    let active = matches!(case, Recovery::ExpiredTask);
    let (next, source) = if active {
        approved(
            &book,
            0,
            "task",
            "提醒我核对记录。",
            json!({"kind":"active","expires_at":end}),
        )?
    } else {
        let (prior, _) = approved(&book, 0, "gate", "合成票据 TT-274。", json!({}))?;
        approved(
            &book,
            0,
            "gate",
            "合成票据 VR-183。",
            json!({"action":"change","target":prior}),
        )?
    };
    // Represent an approval already committed when the system clock moved
    // back. Keep validity unchanged. A purged decision survives as a block.
    let decision = if active { edge(12) } else { end.clone() };
    book.ledger.write(|db| {
        assert_eq!(
            db.execute(
                "UPDATE memories SET decided=?1 WHERE id=?2",
                [&decision, &next]
            )?,
            1
        );
        Ok(())
    })?;
    if matches!(case, Recovery::Purge) {
        book.ledger.hide(&source, true)?;
    }
    book.capture("check", "查验合成票据。", 0)?;
    book.end()?;
    let (server, requests) = witness();
    let models = book.models(json!({"micro":server.local()}))?;
    let start = evernook_storage::now();
    assert_eq!(
        at(&[&start, &end, &end, &end, &end, &end], || run(&models))?,
        "completed"
    );
    assert_eq!(server.calls(), 1);
    let payload = requests.try_recv().unwrap();
    let expected = if matches!(case, Recovery::Revision) {
        vec![next]
    } else {
        vec![]
    };
    assert_eq!(head_ids(&payload), expected);
    assert_eq!(context_ids(&book)?, expected);
    assert_eq!(payload["active_items"], json!([]));
    assert!(!payload.to_string().contains("TT-274"));
    Ok(())
}

#[test]
fn clock_catches_up_with_a_previously_committed_revision() -> Result<()> {
    catch_up(Recovery::Revision)
}

#[test]
fn clock_catches_up_with_the_purge_of_a_newer_version() -> Result<()> {
    catch_up(Recovery::Purge)
}

#[test]
fn task_expiry_applies_even_if_approval_time_is_later() -> Result<()> {
    catch_up(Recovery::ExpiredTask)
}

#[test]
fn same_session_capture_invalidates_the_lease_before_send() -> Result<()> {
    let book = std::rc::Rc::new(Book::new()?);
    let first = book.capture("one", "先到的合成记录。", 0)?;
    book.end()?;
    let (server, requests) = witness();
    let models = book.models(json!({"micro":server.local()}))?;
    let writer = book.clone();
    AFTER_READ.set(Some(Box::new(move || {
        writer.capture("two", "后到的同一会话记录。", 0).unwrap();
    })));
    assert_eq!(run(&models)?, "stale");
    assert_eq!(server.calls(), 0);
    assert_eq!(book.runs(0, json!({}))?["items"][0]["state"], "stale");
    assert_eq!(
        book.count("SELECT count(*) FROM jobs WHERE lease IS NULL AND finished IS NULL")?,
        1
    );
    for table in ["run_inputs", "run_memories", "micro_processed"] {
        assert_eq!(book.count(&format!("SELECT count(*) FROM {table}"))?, 0);
    }
    book.end()?;
    assert_eq!(run(&models)?, "completed");
    assert_eq!(server.calls(), 1);
    let payload = requests.try_recv().unwrap();
    assert_eq!(payload["sources"][0]["id"], first);
    assert_eq!(payload["sources"][1]["text"], "后到的同一会话记录。");
    Ok(())
}

#[test]
fn independent_revision_during_selection_refreshes_the_wal_snapshot() -> Result<()> {
    let book = std::rc::Rc::new(Book::new()?);
    let (prior, _) = approved(&book, 0, "gate", "早先的合成号码 TT-274。", json!({}))?;
    let source = book.capture("ask", "核对合成号码。", 0)?;
    book.end()?;
    let (server, requests) = witness();
    let models = book.models(json!({"micro":server.local()}))?;
    let writer = book.clone();
    let (send, receive) = mpsc::channel();
    AFTER_READ.set(Some(Box::new(move || {
        let (current, _) = approved(
            &writer,
            0,
            "gate",
            "新合成号码 VR-183。",
            json!({"action":"change","target":prior}),
        )
        .unwrap();
        send.send(current).unwrap();
    })));
    assert_eq!(run(&models)?, "completed");
    assert_eq!(server.calls(), 1);
    let payload = requests.try_recv().unwrap();
    let expected = [receive.try_recv().unwrap()];
    assert_eq!(head_ids(&payload), expected);
    assert_eq!(context_ids(&book)?, expected);
    assert_eq!(
        book.runs(0, json!({}))?["items"][0]["input_ids"],
        json!([source])
    );
    assert!(!payload.to_string().contains("TT-274"));
    Ok(())
}

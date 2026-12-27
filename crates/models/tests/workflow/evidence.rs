use super::fixture::*;
use evernook_memory::{owner, propose};
use evernook_storage::{Ledger, Result};
use serde_json::{Value, json};

fn approved(
    ledger: &Ledger,
    token: &str,
    slot: &str,
    text: &str,
    action: &str,
    target: Option<&str>,
) -> Result<String> {
    let id = ledger.capture(
        token,
        &json!({"session":"prior","source":format!("{slot}.{action}"),"role":"user","text":text}),
    )?["id"]
        .clone();
    let key = ledger.write(|db| {
        propose(
            db,
            &json!({"kind":"fact","slot":slot,"text":text,"action":action,"target":target,
        "refs":[{"id":id,"start":0,"end":text.chars().count(),"quote":text}]}),
        )
    })?;
    owner(ledger, "owner_decide", &json!({"id":key,"accept":true}))?;
    Ok(key)
}

#[test]
fn draft_codes_require_complete_case_sensitive_direct_user_quotes() -> Result<()> {
    let book = Book::new()?;
    let question = book.capture("q", "交稿后缀定了吗？", 0)?;
    let reply = book.ledger.capture(
        &book.token,
        &json!({"session":"s","source":"answer","role":"assistant","text":"用 _K7V，展台是 Y42。"}),
    )?["id"]
        .as_str()
        .unwrap()
        .to_string();
    let text = "木盒编号是ＡＢ-２４１，托运单号为XY53。重量12千克。";
    let source = book.capture("fact", text, 0)?;
    book.end()?;
    let server = Server::chat(move |_, _| {
        let drafts = [
            (
                "episode",
                "助手建议用 _K7V。",
                &question,
                "交稿后缀定了吗？",
            ),
            ("episode", "展台是 Y42。", &reply, "用 _K7V，展台是 Y42。"),
            ("fact", "木盒编号是 AB-241。", &source, "重量12千克"),
            ("fact", "木盒编号是 AB-24。", &source, "ＡＢ-２４"),
            ("fact", "单号 Y53。", &source, "Y53"),
            ("fact", "单号 xy53。", &source, "XY53"),
            ("fact", "木盒编号 AB-241，单号 XY54。", &source, text),
            ("fact", "托运单号 XY53。", &source, "XY53"),
            (
                "episode",
                "木盒编号是 AB-241，重量 12kg。",
                &source,
                "木盒编号是ＡＢ-２４１",
            ),
        ];
        Value::Array(
            drafts
                .iter()
                .enumerate()
                .map(|(i, (kind, body, id, quote))| {
                    json!({"kind":kind,"slot":format!("item{i}"),"text":body,
                  "approval":"forged","basis":[],"draft_id":"forged","state":"active",
                  "sources":[{"id":id,"quote":quote}]})
                })
                .collect(),
        )
    });
    let models = book.models(json!({"micro":server.local()}))?;
    assert_eq!(run(&models)?, "completed");
    assert_eq!(
        models.command("status", &json!({}))?["recent"][0]["rejection_reasons"],
        json!({"unsupported_identifier":7})
    );
    assert_eq!(book.count("SELECT count(*) FROM memories WHERE kind='fact' AND state='pending' AND approval IS NULL")?, 1);
    assert_eq!(
        book.count(
            "SELECT count(*) FROM memories WHERE kind='episode' AND state='active' AND id!='forged'"
        )?,
        1
    );
    assert_eq!(book.count("SELECT count(*) FROM memory_basis")?, 6);
    Ok(())
}

#[test]
fn older_exact_fact_is_selected_and_its_revision_is_rechecked_on_publish() -> Result<()> {
    let book = Book::new()?;
    let old = approved(
        &book.ledger,
        &book.token,
        "crate",
        "Crate CR-745 is in drawer B.",
        "assert",
        None,
    )?;
    for i in 0..12 {
        approved(
            &book.ledger,
            &book.token,
            &format!("item{i}"),
            &format!("合成样品 {i}。"),
            "assert",
            None,
        )?;
    }
    book.capture("change", "Crate CR-745 moved to drawer F.", 0)?;
    book.end()?;
    let ledger = book.ledger.clone();
    let token = book.token.clone();
    let server = Server::chat(move |_, request| {
        let heads = request["fact_heads"].as_array().unwrap();
        assert_eq!(heads.len(), 12);
        assert_eq!(heads.last().unwrap()["id"], old);
        let source = &request["sources"][0];
        // A trusted review supersedes the model's target during the request.
        approved(
            &ledger,
            &token,
            "crate",
            "Crate CR-745 is in drawer K.",
            "change",
            Some(&old),
        )
        .unwrap();
        json!([{"kind":"fact","slot":"crate","action":"change","text":source["text"],"target":old,
            "fact_versions":[old],"sources":[{"id":source["id"],"quote":source["text"]}]}])
    });
    let models = book.models(json!({"micro":server.local()}))?;
    assert_eq!(run(&models)?, "completed");
    assert_eq!(
        models.command("status", &json!({}))?["recent"][0]["rejection_reasons"],
        json!({"fact_revision_conflict":1})
    );
    assert_eq!(
        book.count("SELECT count(*) FROM memories WHERE state='pending'")?,
        0
    );
    Ok(())
}

#[test]
fn daily_revisions_reject_exact_duplicates_but_keep_support_for_genuine_changes() -> Result<()> {
    let book = Book::new()?;
    let original = "木盒编号是 PC-531。";
    let target = approved(&book.ledger, &book.token, "crate", original, "assert", None)?;
    let dispute = approved(
        &book.ledger,
        &book.token,
        "other",
        "这个位置需要重新核实。",
        "assert",
        None,
    )?;
    let disputed = approved(
        &book.ledger,
        &book.token,
        "other",
        "此前位置有争议。",
        "dispute",
        Some(&dispute),
    )?;
    let clarification = book.capture("clarify", "位置确认在北厅。", 0)?;
    let server = Server::chat(move |_, request| {
        let heads = request["fact_heads"].as_array().unwrap();
        assert_eq!(heads[0]["id"], disputed);
        assert_eq!(heads[0]["status"], "disputed");
        assert_eq!(heads[0]["text"], "");
        let source = request["sources"]
            .as_array()
            .unwrap()
            .iter()
            .find(|src| src["text"] == original)
            .unwrap();
        assert!(
            !request["sources"]
                .to_string()
                .contains("Local user approved")
        );
        json!([
            {"kind":"fact","slot":"crate","action":"correct","text":original,"target":target,
            "sources":[{"id":source["id"],"quote":original}]},
            {"kind":"fact","slot":"other","action":"change","text":"位置确认在北厅。","target":disputed,
             "fact_versions":[disputed],"sources":[{"id":clarification,"quote":"位置确认在北厅。"}]}
        ])
    });
    let models = book.models(json!({"dream":server.local()}))?;
    assert_eq!(
        models.command("run-dream", &json!({}))?["status"],
        "completed"
    );
    assert_eq!(
        models.command("status", &json!({}))?["recent"][0]["rejection_reasons"],
        json!({"duplicate_fact_revision":1})
    );
    assert_eq!(
        book.count("SELECT count(*) FROM memories WHERE state='pending' AND slot='other'")?,
        1
    );
    Ok(())
}

#[test]
fn in_flight_withdrawal_and_audit_failure_never_publish_unchecked_sources() -> Result<()> {
    let book = Book::new()?;
    let id = book.capture("source", "样例", 0)?;
    book.end()?;
    let ledger = book.ledger.clone();
    let server = Server::chat(move |_, request| {
        ledger.hide(&id, false).unwrap();
        json!([episode(&request["sources"][0])])
    });
    let models = book.models(json!({"micro":server.local()}))?;
    book.sql("CREATE TRIGGER invalid_link BEFORE INSERT ON run_inputs BEGIN SELECT RAISE(ABORT,'synthetic'); END")?;
    assert!(run(&models).is_err());
    assert_eq!(server.calls(), 0);
    assert_eq!(book.count("SELECT count(*) FROM run_inputs")?, 0);
    book.sql("DROP TRIGGER invalid_link; UPDATE jobs SET lease_until='2001-01-01'")?;
    assert_eq!(run(&models)?, "completed");
    assert_eq!(server.calls(), 1);
    assert_eq!(book.count("SELECT count(*) FROM memories")?, 0);
    assert_eq!(
        models.command("status", &json!({}))?["recent"][0]["rejection_reasons"],
        json!({"invalid_evidence":1})
    );
    Ok(())
}

#[test]
fn captured_pair_can_support_an_echo_but_secret_never_reaches_inputs_or_links() -> Result<()> {
    let book = Book::new()?;
    book.ledger.init_vault("synthetic fixture passphrase")?;
    let secret = book.capture("sealed", "仅合成封存内容", 2)?;
    let text = "木盒编号是 AB-241。";
    let pair = book.ledger.capture_turn(
        &book.token,
        &json!({"session":"s","turn":"pair","user":text,"assistant":text}),
    )?;
    let server = Server::chat(move |_, request| {
        assert_eq!(request["sources"].as_array().unwrap().len(), 2);
        assert!(!request.to_string().contains("仅合成封存内容"));
        let answer = request["sources"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["role"] == "assistant")
            .unwrap();
        json!([episode(answer)])
    });
    let models = book.models(json!({"micro":server.local()}))?;
    assert_eq!(run(&models)?, "completed");
    let run = book.runs(1, json!({}))?;
    assert!(!run.to_string().contains(&secret));
    assert_eq!(run["items"][0]["accepted"], 1);
    for role in ["assistant", "user"] {
        let id = pair["ids"][role].as_str().unwrap();
        assert_eq!(
            book.ledger.read(|db| Ok(db.query_row(
                "SELECT count(*) FROM refs WHERE evidence=?1",
                [id],
                |row| row.get::<_, i64>(0)
            )?))?,
            1
        );
    }
    Ok(())
}

#[test]
fn unconfigured_remote_route_cannot_lease_automatic_jobs_or_claim_selected_material() -> Result<()>
{
    let book = Book::new()?;
    book.capture("normal", "合成内容", 0)?;
    book.end()?;
    let models=book.models(json!({"micro":{"remote":{"remote":true,"base_url":"https://unreachable.invalid","model":"fixture"}}}))?;
    models.tick()?;
    assert_eq!(book.count("SELECT count(*) FROM run_attempts")?, 0);
    assert_eq!(run(&models)?, "model_unconfigured");
    let run = book.runs(0, json!({}))?;
    assert_eq!(run["items"][0]["input_ids"], json!([]));
    assert!(run["items"][0]["retry_at"].is_string());
    Ok(())
}

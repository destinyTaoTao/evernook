//! A non-deep request with two matching summaries only supplements a newer
//! user turn. A sparse or deep request also searches originals independently.
mod common;
use common::Fixture;
use evernook_memory::{context, propose};
use evernook_storage::{capture_local, id};
use serde_json::{Value, json};

fn notes(f: &Fixture) {
    // Import the newer source first. Its occurrence sets the cutoff across both slots.
    for (day, text) in [(6, "蓝图整理在东楼。"), (2, "蓝图整理在西苑。")] {
        f.ledger
            .write(|db| {
                let (source, _) = capture_local(
                    db,
                    "@notes",
                    &json!({
                        "role":"user", "session":"import", "source":id(), "text":text,
                        "occurred_at":format!("2025-02-0{day}T00:00:00Z")
                    }),
                )?;
                propose(
                    db,
                    &json!({
                        "kind":"episode","slot":format!("import.{day}"),
                        "text":text,"materialize":true,
                        "refs":[{"id":source,"start":0,"end":text.chars().count(),"quote":text}]
                    }),
                )
            })
            .unwrap();
    }
}

fn turn(f: &Fixture, day: usize, text: &str, role: &str, privacy: u8) -> String {
    let result = f
        .ledger
        .capture(
            &f.writer,
            &json!({
                "session":"host","role":role,"text":text,"source":id(),"privacy":privacy,
                "occurred_at":format!("2025-02-{day:02}T00:00:00Z")
            }),
        )
        .unwrap();
    result["id"].as_str().unwrap().to_owned()
}

fn evidence(f: &Fixture, token: &str, options: Value) -> Value {
    let mut args = json!({"query":"蓝图整理","budget":8192});
    args.as_object_mut()
        .unwrap()
        .extend(options.as_object().unwrap().clone());
    let result = context(&f.ledger, token, &args, &[]).unwrap();
    assert!(
        serde_json::to_vec(&result).unwrap().len() <= args["budget"].as_u64().unwrap() as usize
    );
    if args["budget"] == 8192 {
        assert_eq!(result["memories"].as_array().unwrap().len(), 2);
    }
    result["evidence"].clone()
}

#[test]
fn supplement_checks_scope_and_occurrence_not_import_order() {
    let f = Fixture::create();
    notes(&f);
    let remote = || evidence(&f, &f.reader, json!({}));
    assert_eq!(remote(), json!([]));
    let deep = f
        .recall("context", json!({"query":"蓝图整理","deep":true}))
        .unwrap();
    assert_eq!(deep["evidence"].as_array().unwrap().len(), 2);
    turn(&f, 5, "蓝图整理，补录旧记录。", "user", 0);
    turn(&f, 6, "蓝图整理，与引文同一时刻。", "user", 0);
    turn(&f, 8, "蓝图整理，助手转述。", "assistant", 0);
    let hidden = turn(&f, 9, "蓝图整理，已撤回。", "user", 0);
    f.ledger.hide(&hidden, false).unwrap();
    let private = turn(&f, 10, "蓝图整理，私密更改。", "user", 1);
    let privileged = f.ledger.pair("local", &["recall", "private"]).unwrap();
    assert_eq!(remote(), json!([]));
    assert_eq!(evidence(&f, &privileged, json!({"egress":true})), json!([]));
    assert_eq!(evidence(&f, &f.reader, json!({"egress":false})), json!([]));
    assert_eq!(
        evidence(&f, &privileged, json!({"egress":false}))[0]["id"],
        private
    );
    turn(&f, 7, "工具清单移交。", "user", 0);
    assert_eq!(remote(), json!([]));

    let first = turn(&f, 8, "蓝图整理，先登记。", "user", 0);
    let second = turn(&f, 8, "蓝图整理，再登记。", "user", 0);
    let late = turn(&f, 7, "蓝图整理，延迟投递。", "user", 0);
    assert_eq!(remote()[0]["id"], second);
    let move_receipt = |id: &str| {
        f.ledger
            .write(|db| {
                db.execute(
                    "UPDATE evidence SET recorded='2095-01-01T00:00:00.000000+00:00' WHERE id=?",
                    [id],
                )?;
                Ok(())
            })
            .unwrap()
    };
    move_receipt(&first);
    assert_eq!(remote()[0]["id"], first);
    // An exact tie in both timestamps is broken by the later rowid.
    move_receipt(&second);
    assert_eq!(remote()[0]["id"], second);
    assert_eq!(
        evidence(&f, &f.reader, json!({"exclude_evidence":second}))[0]["id"],
        first
    );
    f.ledger.hide(&first, false).unwrap();
    assert_eq!(
        evidence(&f, &f.reader, json!({"exclude_evidence":second}))[0]["id"],
        late
    );
    assert_eq!(
        evidence(&f, &f.reader, json!({"budget":512}))[0]["id"],
        second
    );
    // A full page of unrelated recent turns must not evict older matches
    // before the lexical predicate is applied.
    for _ in 0..12 {
        turn(&f, 11, "展架搬到后院。", "user", 0);
    }
    assert_eq!(remote()[0]["id"], second);
}

#[test]
fn projected_spans_and_the_twelve_candidate_limit_still_apply() {
    let f = Fixture::create();
    notes(&f);
    let old = "标牌暂存南门。";
    let visible = "蓝图整理在北院。";
    let key = turn(&f, 7, &format!("{old}{visible}"), "user", 0);
    let end = old.chars().count();
    let retired = f
        .ledger
        .write(|db| {
            propose(
                db,
                &json!({
                    "kind":"fact","slot":"signs","text":old,
                    "refs":[{"id":key,"start":0,"end":end,"quote":old}]
                }),
            )
        })
        .unwrap();
    f.owner("owner_decide", json!({"id":retired,"accept":true}))
        .unwrap();
    f.adopt(
        "fact",
        "signs",
        "标牌已移至东楼。",
        json!({"action":"change","target":retired}),
    );
    // Both trigrams match FTS. Their disjoint positions fail the final
    // full-word check, but still take one place each before that check.
    let noise = || turn(&f, 8, "蓝图整，图整理。", "user", 0);
    for _ in 0..11 {
        noise();
    }
    let hits = evidence(&f, &f.reader, json!({}));
    assert_eq!(hits.as_array().unwrap().len(), 1);
    assert_eq!(hits[0]["id"], key);
    assert_eq!(hits[0]["start"], end);
    assert_eq!(hits[0]["end"], end + visible.chars().count());
    assert_eq!(hits[0]["text"], visible);
    noise();
    assert_eq!(evidence(&f, &f.reader, json!({})), json!([]));
}

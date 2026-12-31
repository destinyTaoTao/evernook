mod common;
use common::Fixture;
use evernook_memory::*;
use evernook_storage::{Ledger, now};
use serde_json::json;

#[test]
fn hidden_proposals_do_not_consume_the_review_page() {
    let f = Fixture::create();
    let reviewer = f.ledger.pair("confirm", &["confirm"]).unwrap();
    let list = || rpc(&f.ledger, &reviewer, "proposal.list", &json!({})).unwrap();
    let proposals: Vec<_> = (0..32)
        .map(|i| {
            f.draft(
                "fact",
                &format!("paper{i}"),
                &format!("样纸 {i}"),
                json!({}),
            )
            .unwrap()
        })
        .collect();
    let first = list();
    let entries = first.as_array().unwrap();
    assert_eq!(entries.len(), 30);
    for (row, expected) in entries.iter().zip(&proposals) {
        assert_eq!(row["id"], *expected);
        f.ledger
            .hide(row["sources"][0]["id"].as_str().unwrap(), false)
            .unwrap();
    }
    let after = list();
    assert_eq!(after.as_array().unwrap().len(), 2);
    assert_eq!(after[0]["id"], proposals[30]);
    assert_eq!(after[1]["id"], proposals[31]);
}

#[test]
fn note_retries_recover_the_same_citation_and_never_resurrect_it() {
    let f = Fixture::create();
    let note = json!({"id":"fixture-note","text":"📌A-37 窗口","privacy":"normal"});
    let first = f.owner("note", note.clone()).unwrap();
    let reopened = Ledger::open(&f.ledger.root).unwrap();
    assert_eq!(first["created"], true);
    let mut retried = owner(&reopened, "note", &note).unwrap();
    assert_eq!(retried["created"], false);
    retried["created"] = json!(true);
    assert_eq!(retried, first);
    let key = first["id"].as_str().unwrap();
    let slot = format!("note.{key}");
    let saved = |db: &rusqlite::Connection| current(db, "episode", &slot, &now(), 0);
    assert_eq!(
        reopened.read(saved).unwrap().unwrap()["id"],
        first["memory"]
    );
    let mut different = note.clone();
    different["topic"] = json!("工作项目");
    assert_eq!(f.owner("note", different).unwrap_err().0, "source_conflict");
    reopened.hide(key, false).unwrap();
    assert_eq!(f.owner("note", note.clone()).unwrap()["created"], false);
    assert_eq!(reopened.read(saved).unwrap(), None);
    reopened.hide(key, true).unwrap();
    assert_eq!(f.owner("note", note).unwrap_err().0, "source_deleted");
}

#[test]
fn only_unqualified_literal_normal_requests_and_safe_preferences_auto_publish() {
    let f = Fixture::create();
    let yes = [
        "可以明天提醒我取样吗？",
        "周末记得提醒我取纸盒，好吗？",
        "请问你能在周五提醒我带纸盒吗？",
        "Could you please remind me to check the sample?",
        "明天提醒我检查，核对页码",
    ];
    let no = [
        "明天提醒我取样？",
        "能提醒我朋友取纸盒吗？",
        "可以提醒我取样，算了。",
        "请提醒我取样。这只是个例子。",
        "能提醒我复诊吗？",
        "Could you remind me to send it to test@example.org?",
        "Could you remind me to check the sample if it arrives?",
    ];
    let mut pending = Vec::new();
    for (idx, text) in yes.iter().chain(&no).enumerate() {
        let slot = format!("action{idx}");
        let id = f
            .draft("active", &slot, text, json!({"materialize":true}))
            .unwrap();
        let item = f
            .ledger
            .read(|db| current(db, "active", &slot, &now(), 0))
            .unwrap();
        if idx < yes.len() {
            assert_eq!(item.unwrap()["id"], id);
        } else {
            assert_eq!(item, None);
            pending.push(id);
        }
    }
    for (slot, body) in [
        ("answer_detail", "以后回答时，尽量简短一点。"),
        ("answer_format", "我比较喜欢用表格回答。"),
        ("technology_tool", "我平时用 Python。"),
        ("general_interest", "我对摄影很感兴趣。"),
    ] {
        f.draft("user", slot, body, json!({})).unwrap();
    }
    let public = "answer_detail";
    let list = || {
        f.ledger
            .read(|db| current_kind(db, "user", &now(), 0))
            .unwrap()
    };
    assert_eq!(list().len(), 4);
    let conflict = f
        .draft(
            "user",
            public,
            "我更喜欢详细",
            json!({"expires_at":"2099-01-01T00:00:00Z"}),
        )
        .unwrap();
    pending.push(conflict.clone());
    assert_eq!(list().len(), 3);
    assert_eq!(f.owner("pending_ids", json!({})).unwrap(), json!(pending));
    f.owner("owner_decide", json!({"id":conflict,"accept":false}))
        .unwrap();
    assert_eq!(list().len(), 4);
    let dated = f
        .draft(
            "user",
            public,
            "以后回答时，尽量简短一点。",
            json!({"valid_at":"2099-01-01T00:00:00Z"}),
        )
        .unwrap();
    assert_eq!(
        f.owner("proposal", json!({"id":dated})).unwrap()["originals"][0]["text"],
        "以后回答时，尽量简短一点。"
    );
}

#[test]
fn changing_then_correcting_keeps_two_time_axes_without_expiry_fallback() {
    let f = Fixture::create();
    let old = f.adopt(
        "fact",
        "venue",
        "东门",
        json!({"valid_at":"2020-01-01T00:00:00Z"}),
    );
    let wrong = f.adopt(
        "fact",
        "venue",
        "南门",
        json!({"action":"change","target":old,"valid_at":"2020-03-01T00:00:00Z"}),
    );
    let known = f.recall("fact", json!({"slot":"venue"})).unwrap()["known_at"].clone();
    assert_eq!(
        f.draft(
            "fact",
            "venue",
            "空区间",
            json!({"action":"correct","target":wrong,
        "expires_at":"2020-03-01T00:00:00Z"})
        )
        .unwrap_err()
        .0,
        "invalid_timestamp"
    );
    let fixed = f.adopt(
        "fact",
        "venue",
        "西门",
        json!({"action":"correct","target":wrong,
        "expires_at":"2020-05-01T00:00:00Z"}),
    );
    let historical = |day: &str| {
        f.recall("fact", json!({"slot":"venue","valid_at":day}))
            .unwrap()
    };
    assert_eq!(historical("2020-02-29T23:59:59.999999Z")["id"], old);
    assert_eq!(historical("2020-03-01T00:00:00Z")["id"], fixed);
    assert_eq!(historical("2020-05-01T00:00:00Z"), json!(null));
    assert_eq!(
        f.recall(
            "fact",
            json!({"slot":"venue","known_at":known,"valid_at":"2020-03-01T00:00:00Z"})
        )
        .unwrap()["id"],
        wrong
    );
    let active = f
        .draft(
            "active",
            "copy",
            "提醒我复印门票",
            json!({"fact_versions":[fixed],
        "valid_at":"2020-01-01T00:00:00Z","expires_at":"2099-01-01T00:00:00Z"}),
        )
        .unwrap();
    assert_eq!(
        f.owner("owner_decide", json!({"id":active,"accept":true}))
            .unwrap_err()
            .0,
        "proposal_unavailable"
    );
    assert_eq!(
        f.ledger
            .read(|db| current(db, "active", "copy", &now(), 0))
            .unwrap(),
        None
    );
    assert!(!f.ledger.read(|db| readable(db, 0, &active)).unwrap());
}

#[test]
fn superseded_codes_retire_summaries_without_hiding_independent_clauses() {
    let f = Fixture::create();
    let base = f.adopt("fact", "sample", "样品编号 12-AB9。", json!({}));
    let first = "现为 SH-4560。";
    let obsolete = "前次编号 12-AB9。";
    let independent = "收据编号 TK-62。";
    let raw = f.capture(&format!("{first}{obsolete}{independent}"));
    let reference = |quote: &str, start: usize| json!({"id":raw,"start":start,"end":start+quote.chars().count(),"quote":quote});
    let start = first.chars().count();
    let end = start + obsolete.chars().count();
    f.adopt(
        "fact",
        "sample",
        first,
        json!({"action":"correct","target":base,"refs":[reference(first,0)]}),
    );
    let obsolete_summary = f.adopt(
        "episode",
        "former",
        obsolete,
        json!({"refs":[reference(obsolete,start)]}),
    );
    f.adopt(
        "episode",
        "receipt",
        independent,
        json!({"refs":[reference(independent,end)]}),
    );
    f.ledger
        .read(|db| {
            let at = now();
            assert!(readable(db, 0, &obsolete_summary)?);
            assert!(current(db, "episode", "former", &at, 0)?.is_none());
            assert_eq!(
                current(db, "episode", "receipt", &at, 0)?.unwrap()["body"],
                independent
            );
            assert_eq!(current_kind(db, "episode", &at, 0)?.len(), 1);
            Ok(())
        })
        .unwrap();
}

#[test]
fn a_merge_needs_two_corroborating_sources_and_inherits_all_withdrawals() {
    let f = Fixture::create();
    let a = f
        .owner(
            "note",
            json!({"text":"北岸演习先看潮汐。","topic":"工作项目"}),
        )
        .unwrap();
    let b = f
        .owner(
            "note",
            json!({"text":"北岸演习再核对旗号。","topic":"工作项目"}),
        )
        .unwrap();
    let mut draft = json!({"kind":"insight","slot":"method","text":"北岸演习先核对潮汐和旗号。",
        "topic":"日常生活","privacy":0,"materialize":true,
        "merge":{"parents":[a["memory"],b["memory"]],"subject":"北岸演习"},
        "refs":[{"id":a["id"],"start":0,"end":4,"quote":"北岸演习"},
            {"id":b["id"],"start":0,"end":4,"quote":"北岸演习"}]});
    let publish = |d: &serde_json::Value| f.ledger.write(|db| propose(db, d));
    let count = |kind: &str| {
        f.ledger
            .read(|db| current_kind(db, kind, &now(), 0))
            .unwrap()
            .len()
    };
    assert_eq!(publish(&draft).unwrap_err().0, "incompatible_merge");
    assert_eq!(count("episode"), 2);
    draft["topic"] = json!("工作项目");
    let merged = publish(&draft).unwrap();
    assert_eq!(count("episode"), 0);
    assert_eq!(count("insight"), 1);
    assert_eq!(publish(&draft).unwrap_err().0, "invalid_merge_parent");
    let history = f
        .ledger
        .read(|db| history_candidates(db, 0, &now(), &now()))
        .unwrap();
    assert_eq!(history[0]["id"], merged);
    f.ledger.hide(a["id"].as_str().unwrap(), false).unwrap();
    assert_eq!(count("insight"), 0);
    assert_eq!(count("episode"), 0);
}

#[test]
fn approval_is_bound_to_a_proposal_and_the_same_id_can_be_retried() {
    let f = Fixture::create();
    let approver = f.ledger.pair("reviewer", &["confirm"]).unwrap();
    let left = f.draft("fact", "one", "东门", json!({})).unwrap();
    let right = f.draft("fact", "one", "西门", json!({})).unwrap();
    let approval=f.ledger.capture(&f.writer,&json!({"session":"s","source":"consent","role":"user","text":"确认","proposal":left,"approve":true})).unwrap();
    let decide = |id: &str, accept: bool| {
        rpc(
            &f.ledger,
            &approver,
            "proposal.decide",
            &json!({"memory_id":id,"approval_id":approval["id"],"accept":accept}),
        )
    };
    assert_eq!(decide(&right, true).unwrap_err().0, "invalid_confirmation");
    assert_eq!(decide(&left, false).unwrap_err().0, "invalid_confirmation");
    assert_eq!(
        f.recall("proposal.list", json!({})).unwrap_err().0,
        "permission_denied"
    );
    decide(&left, true).unwrap();
    decide(&left, true).unwrap();
    assert_eq!(
        f.owner("owner_decide", json!({"id":right,"accept":true}))
            .unwrap_err()
            .0,
        "proposal_revision_conflict"
    );
    let heads = f.ledger.read(|db| fact_heads(db, 0, &now())).unwrap();
    assert_eq!(heads[0]["id"], left);
    assert_eq!(heads[0]["revisable"], 1);
    f.ledger
        .hide(approval["id"].as_str().unwrap(), false)
        .unwrap();
    assert!(f.recall("fact", json!({"slot":"one"})).unwrap().is_null());
}

#[test]
fn previous_reads_effective_history_and_exact_quote_ranges_at_a_fixed_cutoff() {
    let f = Fixture::create();
    let first = f.adopt(
        "fact",
        "entry",
        "东门",
        json!({"valid_at":"2020-01-01T00:00:00Z"}),
    );
    let second = f.adopt(
        "fact",
        "entry",
        "南门",
        json!({"action":"change","target":first,"valid_at":"2020-03-01T00:00:00Z"}),
    );
    let old = f.recall("read_fact", json!({"slot":"entry"})).unwrap();
    let raw = f.capture("📌入口改为西门，联系 user@example.org");
    let fixed=f.adopt("fact","entry","西门",json!({"action":"correct","target":second,
        "refs":[{"id":raw,"start":5,"end":7,"quote":"西门"},{"id":raw,"start":11,"end":15,"quote":"user"}]}));
    let key = format!("fact:{fixed}");
    let read = |extras: serde_json::Value| {
        let mut args = json!({"slot":key,"include_quotes":true});
        args.as_object_mut()
            .unwrap()
            .extend(extras.as_object().unwrap().clone());
        f.recall("read_fact", args).unwrap()
    };
    let pack = read(json!({}));
    assert_eq!(pack["fact"]["fact_key"], key);
    assert!(pack["fact"].get("slot").is_none());
    assert_eq!(pack["quotes"][0]["text"], "西门");
    assert_eq!(pack["quotes"][1]["text"], "[redacted]");
    assert_eq!(read(json!({"egress":false}))["quotes"][1]["text"], "user");
    assert_eq!(read(json!({"previous":true}))["fact"]["id"], first);
    assert_eq!(
        read(json!({"known_at":old["fact"]["known_at"]}))["fact"]["id"],
        second
    );
    let budget = serde_json::to_vec(&pack).unwrap().len();
    assert_eq!(read(json!({"budget":budget})), pack);
    let shorter = read(json!({"budget":budget-1}));
    assert_eq!(shorter["quotes"].as_array().unwrap().len(), 1);
    assert_eq!(shorter["truncated"], true);
    f.ledger.hide(raw.as_str().unwrap(), false).unwrap();
    assert_eq!(
        read(json!({"previous":true})),
        json!({"fact":null,"quotes":[],"truncated":false})
    );
}

#[test]
fn cursor_replay_is_scoped_and_does_not_disclose_shadowing_private_records() {
    let f = Fixture::create();
    let browse = f.ledger.pair("browser", &["browse"]).unwrap();
    let public = f.adopt("fact", "receipt", "纸票 A-45", json!({}));
    let stamp = || f.ledger.read(|db| checkpoint(db, 0)).unwrap();
    let start = stamp();
    let private = f
        .owner("note", json!({"privacy":"private","text":"纸票 B-62"}))
        .unwrap();
    assert_eq!(start, stamp());
    let d = json!({"kind":"fact","slot":"receipt","text":"纸票 B-62","action":"correct","target":public,
        "refs":[{"id":private["id"],"quote":"纸票 B-62","start":0,"end":7}]});
    let pending = f.ledger.write(|db| propose(db, &d)).unwrap();
    assert_eq!(start, stamp());
    assert_eq!(
        f.owner("decide", json!({"id":pending,"accept":true}))
            .unwrap_err()
            .0,
        "proposal_unavailable"
    );
    f.owner("owner_decide", json!({"id":pending,"accept":true}))
        .unwrap();
    let poll = |cursor: &str| {
        rpc(
            &f.ledger,
            &browse,
            "browse",
            &json!({"resource":"changes","cursor":cursor}),
        )
    };
    let changes = poll(&start).unwrap();
    assert_eq!(changes, poll(&start).unwrap());
    assert_eq!(
        changes["items"],
        json!([{"resource":"projection","operation":"invalidate","id":null}])
    );
    assert_eq!(changes["refresh_memories"], true);
    assert_eq!(
        poll(changes["next_cursor"].as_str().unwrap()).unwrap()["refresh_memories"],
        false
    );
    assert!(
        f.recall("fact", json!({"slot":"receipt"}))
            .unwrap()
            .is_null()
    );
    let other = f.ledger.read(|db| checkpoint(db, 1)).unwrap();
    assert_eq!(poll(&other).unwrap_err().0, "invalid_cursor");
}

#[test]
fn missing_prune_floor_cannot_hide_missed_removals_from_change_subscribers() {
    let f = Fixture::create();
    let public = f.ledger.pair("browser", &["browse"]).unwrap();
    let private = f.ledger.pair("local", &["browse", "private"]).unwrap();
    let source = f
        .ledger
        .capture(
            &f.writer,
            &json!({"session":"s","source":"p","role":"user","text":"私密样本","privacy":1}),
        )
        .unwrap();
    let stale = f.ledger.read(|db| checkpoint(db, 1)).unwrap();
    f.ledger
        .hide(source["id"].as_str().unwrap(), false)
        .unwrap();
    let boundary = f.ledger.read(|db| checkpoint(db, 1)).unwrap();
    let current = f.capture("普通样本");
    assert_eq!(f.ledger.prune_catalog_changes(1).unwrap(), 2);
    f.ledger
        .write(|db| Ok(db.execute_batch("DROP TABLE catalog_prune_floor")?))
        .unwrap();

    let check = |book: &Ledger| {
        let poll = |token: &str, cursor: Option<&str>| {
            let mut args = json!({"resource":"changes"});
            if let Some(cursor) = cursor {
                args["cursor"] = json!(cursor);
            }
            rpc(book, token, "browse", &args)
        };
        assert_eq!(
            poll(&private, Some(&stale)).unwrap_err().0,
            "invalid_cursor"
        );
        assert_eq!(poll(&private, None).unwrap_err().0, "invalid_cursor");
        let retained = json!([{"resource":"evidence","operation":"upsert","id":current}]);
        assert_eq!(poll(&private, Some(&boundary)).unwrap()["items"], retained);
        assert_eq!(poll(&public, None).unwrap()["items"], retained);
    };
    check(&f.ledger);
    let reopened = Ledger::open(&f.ledger.root).unwrap();
    check(&reopened);
    // Older repairs may already have recreated the table without its rows.
    reopened
        .write(|db| Ok(db.execute_batch("DELETE FROM catalog_prune_floor")?))
        .unwrap();
    check(&reopened);
}

#[test]
fn desktop_revision_binds_the_exact_unicode_span_and_rechecks_the_reviewed_turn() {
    let f = Fixture::create();
    let phrase = "  第一行📚\r\n第二行  ";
    let raw = format!("开场🧭{phrase}末尾");
    let turn = f
        .ledger
        .rpc(
            &f.writer,
            "capture.turn",
            &json!({"session":"s","turn":"one","user":raw,"assistant":"收到。"}),
        )
        .unwrap();
    let user = &turn["ids"]["user"];
    let assistant = &turn["ids"]["assistant"];
    let propose = |quote: &str| {
        f.owner(
            "revise",
            json!({"id":user,"action":"assert","text":"两行资料","quote":quote}),
        )
    };
    let first = propose(&phrase.replace("\r\n", "\n")).unwrap();
    let replay = propose(phrase).unwrap();
    assert_eq!(first["id"], replay["id"]);
    assert_eq!(replay["created"], false);
    assert_eq!(propose("缺失引文").unwrap_err().0, "quote_not_found");
    f.owner("decide", json!({"id":first["id"],"accept":true}))
        .unwrap();
    let item = f
        .recall(
            "read_fact",
            json!({"slot":format!("fact:{}",first["id"].as_str().unwrap()),"include_quotes":true}),
        )
        .unwrap();
    assert_eq!(item["quotes"][0]["text"], phrase);
    assert_eq!(item["quotes"][0]["start"], 3);
    let pending = f
        .owner(
            "revise",
            json!({"id":first["id"],"action":"correct","text":"更正资料"}),
        )
        .unwrap();
    assert_eq!(
        f.owner("withdraw", json!({"id":user,"partner":"mismatch"}))
            .unwrap_err()
            .0,
        "item_unavailable"
    );
    assert_eq!(
        f.owner("withdraw", json!({"id":user,"partner":assistant}))
            .unwrap()["hidden"],
        2
    );
    assert_eq!(
        f.owner("decide", json!({"id":pending["id"],"accept":true}))
            .unwrap_err()
            .0,
        "proposal_revision_conflict"
    );
    assert_eq!(propose(phrase).unwrap_err().0, "item_unavailable");
}

#[test]
fn withdrawing_a_target_blocks_confirmation_at_every_entry_but_allows_rejection() {
    for action in ["correct", "change"] {
        let f = Fixture::create();
        let source = f.capture("纸样放在东柜");
        let fact = f
            .owner(
                "revise",
                json!({"id":source,"action":"assert","text":"纸样放在东柜"}),
            )
            .unwrap();
        f.owner("decide", json!({"id":fact["id"],"accept":true}))
            .unwrap();
        let proposal = f
            .owner(
                "revise",
                json!({"id":fact["id"],"action":action,"text":"纸样在西柜"}),
            )
            .unwrap();
        let id = &proposal["id"];
        let reviewer = f.ledger.pair("reviewer", &["confirm"]).unwrap();
        let approval = f
            .ledger
            .capture(
                &f.writer,
                &json!({
                    "session":"s","source":"consent","role":"user","text":"确认",
                    "proposal":id,"approve":true
                }),
            )
            .unwrap();
        f.owner("withdraw", json!({"id":source,"partner":null}))
            .unwrap();
        let remote = rpc(
            &f.ledger,
            &reviewer,
            "proposal.decide",
            &json!({"memory_id":id,"approval_id":approval["id"]}),
        );
        assert_eq!(remote.unwrap_err().0, "proposal_revision_conflict");
        for op in ["owner_decide", "decide"] {
            assert_eq!(
                f.owner(op, json!({"id":id,"accept":true})).unwrap_err().0,
                "proposal_revision_conflict"
            );
        }
        assert!(
            f.recall(
                "fact",
                json!({"slot":format!("desktop.{}",source.as_str().unwrap())})
            )
            .unwrap()
            .is_null()
        );
        f.owner("owner_decide", json!({"id":id,"accept":false}))
            .unwrap();
        assert_eq!(f.owner("pending_ids", json!({})).unwrap(), json!([]));
    }
}

#[test]
fn hidden_basis_and_review_receipts_cannot_supply_current_evidence() {
    let f = Fixture::create();
    let source = f.capture("样纸");
    let basis = f
        .owner(
            "note",
            json!({"privacy":"private","text":"仅本地可见的依据"}),
        )
        .unwrap()["id"]
        .clone();
    let mut draft = json!({"kind":"fact","slot":"paper","text":"样纸",
        "refs":[{"id":source,"start":0,"end":2,"quote":"样板"}],"basis":[basis]});
    assert_eq!(
        f.ledger.write(|db| propose(db, &draft)).unwrap_err().0,
        "invalid_evidence"
    );
    draft["refs"][0]["quote"] = json!("样纸");
    let pending = f.ledger.write(|db| propose(db, &draft)).unwrap();
    let reviewer = f.ledger.pair("confirm", &["confirm"]).unwrap();
    assert_eq!(
        rpc(&f.ledger, &reviewer, "proposal.list", &json!({})).unwrap(),
        json!([])
    );
    let trusted = f
        .ledger
        .pair("confirm-local", &["private_confirm"])
        .unwrap();
    assert_eq!(
        rpc(&f.ledger, &trusted, "proposal.list", &json!({})).unwrap()[0]["privacy"],
        1
    );
    f.owner("owner_decide", json!({"id":pending,"accept":true}))
        .unwrap();
    let private = f.ledger.pair("local", &["recall", "private"]).unwrap();
    let read = |egress| {
        rpc(
            &f.ledger,
            &private,
            "read_fact",
            &json!({"slot":"paper","egress":egress,"include_quotes":true}),
        )
        .unwrap()
    };
    assert!(read(true)["fact"].is_null());
    assert_eq!(read(false)["quotes"][0]["id"], source);
    f.ledger.hide(basis.as_str().unwrap(), false).unwrap();
    assert!(read(false)["fact"].is_null());
    let receipt=f.ledger.capture(&f.writer,&json!({"session":"s","source":"proof","role":"user","text":"确认","proposal":pending,"approve":true})).unwrap();
    let key = f.adopt(
        "fact",
        "control",
        "确认",
        json!({"refs":[{"id":receipt["id"],"start":0,"end":2,"quote":"确认"}]}),
    );
    assert!(
        f.recall("fact", json!({"slot":"control"}))
            .unwrap()
            .is_null()
    );
    assert!(!f.ledger.read(|db| readable(db, 0, &key)).unwrap());
}

#[test]
fn a_change_retires_only_overlapping_and_explicitly_dependent_actions() {
    let f = Fixture::create();
    let initial = "甲组去东门。";
    let other = "明天提醒我取书。";
    let raw = f.capture(&format!("{initial}{other}"));
    let size = initial.chars().count();
    let overlap = json!([{"id":raw,"quote":initial,"start":0,"end":size}]);
    let disjoint = json!([{"id":raw,"quote":other,"start":size,"end":size+other.chars().count()}]);
    let active = f.adopt("active", "visit", "提醒我去东门", json!({"refs":overlap}));
    let independent = f.adopt("active", "library", other, json!({"refs":disjoint}));
    let fact = f.adopt("fact", "gate", initial, json!({"refs":overlap}));
    f.adopt(
        "care",
        "review",
        "取样检查",
        json!({"fact_versions":[fact]}),
    );
    let list = |kind: &str| {
        f.ledger
            .read(|db| current_kind(db, kind, &now(), 0))
            .unwrap()
    };
    assert_eq!(list("active").len(), 2);
    assert_eq!(list("care").len(), 1);
    f.adopt(
        "fact",
        "gate",
        "甲组改去西门",
        json!({"action":"change","target":fact}),
    );
    assert!(list("care").is_empty());
    let now_active = list("active");
    assert_eq!(now_active.len(), 1);
    assert_eq!(now_active[0]["id"], independent);
    assert!(!f.ledger.read(|db| readable(db, 0, &active)).unwrap());
}

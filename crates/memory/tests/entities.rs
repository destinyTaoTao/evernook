mod common;
use common::Fixture;
use evernook_memory::{
    EntityExtractor, ExtractedEdge, ExtractedEntity, Extraction, entity, entity_timeline, owner,
    propose, rebuild_graph, rebuild_graph_with, rpc,
};
use evernook_storage::{Ledger, Result, capture_local, id};
use serde_json::{Value, json};
use std::time::Instant;

#[test]
fn historical_edges_obey_the_revision_knowledge_cutoff_before_and_after_rebuild() {
    for action in ["correct", "change", "retract"] {
        let f = Fixture::create();
        let original = f.adopt(
            "fact",
            "ticket",
            "星桥展馆的门票编号是 AB-101。",
            json!({"valid_at":"2024-01-01T00:00:00Z", "expires_at":"2024-12-01T00:00:00Z"}),
        );
        let cutoff = evernook_storage::now();
        let revision_valid = if action == "correct" {
            "2024-01-01T00:00:00Z"
        } else {
            "2024-03-01T00:00:00Z"
        };
        f.adopt(
            "fact",
            "ticket",
            "星桥展馆的门票编号改为 AB-202。",
            json!({"action":action,"target":original,"valid_at":revision_valid}),
        );
        for rebuilt in [false, true] {
            if rebuilt {
                rebuild_graph(&f.ledger).unwrap();
            }
            let valid = "2024-04-01T00:00:00Z";
            for historical in [true, false] {
                let tl = f
                    .recall(
                        "entity_timeline",
                        json!({
                            "name":"星桥展馆", "valid_at":valid,
                            "known_at":cutoff, "include_historical":historical
                        }),
                    )
                    .unwrap();
                assert_eq!(tl["events"].as_array().unwrap().len(), 1);
                assert_eq!(tl["events"][0]["id"], original);
                assert_eq!(tl["events"][0]["current"], true);
                assert_eq!(tl["edges"].as_array().unwrap().len(), 1);
                assert_eq!(tl["edges"][0]["current"], true, "{action}: {tl}");
                assert_eq!(
                    tl["edges"][0]["invalid_at"],
                    evernook_storage::timestamp("2024-12-01T00:00:00Z").unwrap()
                );
            }
            let tl = f
                .recall(
                    "entity_timeline",
                    json!({"name":"星桥展馆","valid_at":valid,"known_at":evernook_storage::now()}),
                )
                .unwrap();
            let old = tl["edges"]
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["memory_id"] == original)
                .unwrap();
            assert_eq!(old["current"], false);
            assert_eq!(
                old["invalid_at"],
                evernook_storage::timestamp(revision_valid).unwrap()
            );
        }
    }
}

#[test]
fn timeline_caps_edges_after_current_visibility_and_reports_history_truncation() {
    let f = Fixture::create();
    let mut last = String::new();
    for i in 0..65 {
        let mut extra = json!({
            "valid_at":format!("2024-01-01T{:02}:{:02}:00Z", i/60, i%60)
        });
        if i > 0 {
            extra["action"] = json!("change");
            extra["target"] = json!(last);
        }
        last = f.adopt(
            "fact",
            "ticket",
            &format!("星桥展馆的门票编号是 AB-{i:03}。"),
            extra,
        );
    }

    let current = f
        .recall(
            "entity_timeline",
            json!({"name":"星桥展馆","include_historical":false}),
        )
        .unwrap();
    assert_eq!(current["events"].as_array().unwrap().len(), 1);
    assert_eq!(current["events"][0]["id"], last);
    assert_eq!(current["edges"].as_array().unwrap().len(), 1);
    assert_eq!(current["edges"][0]["memory_id"], last);
    assert_eq!(current["edges"][0]["current"], true);
    assert_eq!(current["truncated"], false);

    let history = f
        .recall("entity_timeline", json!({"name":"星桥展馆","budget":65536}))
        .unwrap();
    assert_eq!(history["events"].as_array().unwrap().len(), 65);
    assert_eq!(history["edges"].as_array().unwrap().len(), 64);
    assert_eq!(history["truncated"], true);
}

#[test]
fn popular_entity_links_match_rebuild_even_when_confirmations_are_out_of_order() {
    let f = Fixture::create();
    let mut pending = Vec::new();
    for i in 0..54 {
        let key = f
            .draft(
                "episode",
                &format!("shared.{i}"),
                &format!("《共用手册》第{i}页。"),
                json!({}),
            )
            .unwrap();
        if [2, 42, 49].contains(&i) {
            pending.push(key);
        } else {
            f.owner("owner_decide", json!({"id":key,"accept":true}))
                .unwrap();
        }
    }
    for key in pending {
        f.owner("owner_decide", json!({"id":key,"accept":true}))
            .unwrap();
    }
    let links = || {
        f.ledger
            .read(|db| {
                let mut stmt = db.prepare(
                    "SELECT src,dst,origin,weight FROM memory_links
                     WHERE relation='shared_entity' ORDER BY src,dst,origin",
                )?;
                Ok(stmt
                    .query_map([], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, f64>(3)?,
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .unwrap()
    };
    let incremental = links();
    rebuild_graph(&f.ledger).unwrap();
    let rebuilt = links();
    assert_eq!(rebuilt.len(), (53 + 52 + 51 + 50) * 2);
    assert!(
        incremental == rebuilt,
        "incremental and rebuilt peer sets must agree"
    );
}

#[test]
fn popular_entity_packs_recent_mentions_and_edges_within_default_budget() {
    let f = Fixture::create();
    let mut last = Value::Null;
    for i in 0..54 {
        last = f
            .owner(
                "note",
                json!({"text":format!("星桥展馆的门票编号是 AB-{i:03}。{}", "记录".repeat(48))}),
            )
            .unwrap();
    }
    let card = f.recall("entity", json!({"name":"星桥展馆"})).unwrap();
    assert!(serde_json::to_vec(&card).unwrap().len() <= 8192);
    assert_eq!(card["truncated"], true);
    assert_eq!(card["entities"][0]["canonical"], "星桥展馆");
    assert_eq!(
        card["entities"][0]["mentions"][0]["memory_id"],
        last["memory"]
    );
    assert_eq!(card["entities"][0]["edges"][0]["memory_id"], last["memory"]);
    let large = f
        .recall("entity", json!({"name":"星桥展馆","budget":65536}))
        .unwrap();
    assert_eq!(
        large["truncated"], true,
        "the 48-result cap must be reported"
    );
}

#[test]
fn extractor_rechecks_visibility_before_each_call_and_again_at_commit() {
    struct Observing<'a> {
        ledger: &'a Ledger,
        now_hidden: String,
        hidden_next: String,
        seen: std::cell::RefCell<Vec<String>>,
    }
    impl EntityExtractor for Observing<'_> {
        fn extract(&self, body: &str, kind: &str, slot: &str) -> Result<Extraction> {
            self.seen.borrow_mut().push(body.to_owned());
            if body.contains("星海计划") {
                self.ledger.hide(&self.now_hidden, false)?;
                self.ledger.hide(&self.hidden_next, false)?;
            }
            StaticExtractor.extract(body, kind, slot)
        }
    }
    let f = Fixture::create();
    let note = |text: &str| {
        f.owner("note", json!({"text":text})).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let now_hidden = note("星海计划由 @captain 主持。");
    let hidden_next = note("HiddenDuringCall");
    f.ledger.hide(&note("AlreadyHidden"), false).unwrap();
    let basis = f.capture("Additional evidence");
    f.adopt("episode", "basis", "HiddenBasis", json!({"basis":[basis]}));
    f.ledger.hide(basis.as_str().unwrap(), false).unwrap();
    let approved = f.adopt("fact", "approval", "HiddenApproval", json!({}));
    let receipt: String = f
        .ledger
        .read(|db| {
            Ok(db.query_row(
                "SELECT approval FROM memories WHERE id=?",
                [approved],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    f.ledger.hide(&receipt, false).unwrap();
    f.adopt(
        "fact",
        "old",
        "ExpiredEntry",
        json!({"valid_at":"2023-01-01T00:00:00Z","expires_at":"2024-01-01T00:00:00Z"}),
    );
    let previous = f.adopt("fact", "closed", "RetractedEntry", json!({}));
    f.adopt(
        "fact",
        "closed",
        "已撤回",
        json!({"action":"retract","target":previous}),
    );
    note("VisibleEntry");
    let ext = Observing {
        ledger: &f.ledger,
        now_hidden,
        hidden_next,
        seen: Default::default(),
    };
    rebuild_graph_with(&f.ledger, &ext).unwrap();
    assert_eq!(
        &*ext.seen.borrow(),
        &["星海计划由 @captain 主持。", "VisibleEntry"]
    );
    let leftover: i64 = f
        .ledger
        .read(|db| {
            Ok(db.query_row(
                "SELECT count(*) FROM entity_aliases WHERE alias='star-sea'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(leftover, 0);
}

struct StaticExtractor;

impl EntityExtractor for StaticExtractor {
    fn extract(&self, body: &str, _kind: &str, _slot: &str) -> Result<Extraction> {
        if body.contains("星海计划") {
            let start = body
                .find("星海计划")
                .map(|b| body[..b].chars().count())
                .unwrap();
            return Ok(Extraction {
                entities: vec![ExtractedEntity {
                    canonical: "星海计划".to_owned(),
                    surface: "星海计划".to_owned(),
                    kind: "project".to_owned(),
                    start,
                    end: start + 4,
                    aliases: vec!["star-sea".to_owned()],
                }],
                edges: vec![ExtractedEdge {
                    src_canonical: "星海计划".to_owned(),
                    src_kind: "project".to_owned(),
                    predicate: "owned_by".to_owned(),
                    dst_canonical: "@captain".to_owned(),
                    dst_kind: "handle".to_owned(),
                }],
            });
        }
        Ok(Extraction::default())
    }
}

#[test]
fn graph_lane_expands_two_hops_and_ppr_into_weighted_rrf_recall() {
    let f = Fixture::create();
    let hop0 = f.adopt(
        "fact",
        "aurora_db",
        "Project Aurora depends on RiverDB.",
        json!({}),
    );
    let hop1 = f.adopt(
        "fact",
        "river_port",
        "RiverDB binds to PortConfig JM-808.",
        json!({}),
    );
    let hop2 = f.adopt(
        "episode",
        "port_calib",
        "PortConfig JM-808 requires quarterly calibration.",
        json!({}),
    );
    let unrelated = f.adopt("episode", "weather", "周日晴朗适合郊游。", json!({}));

    let packet = f
        .recall("context", json!({"query": "Project Aurora"}))
        .unwrap();
    let ids: Vec<&str> = packet["memories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&hop0.as_str()), "missing hop0 in {ids:?}");
    assert!(ids.contains(&hop1.as_str()), "missing hop1 in {ids:?}");
    assert!(ids.contains(&hop2.as_str()), "missing hop2 in {ids:?}");
    assert!(!ids.contains(&unrelated.as_str()));
    assert_eq!(ids[0], hop0);

    // Direct entity lookup by canonical name and alias.
    let res = rpc(
        &f.ledger,
        &f.reader,
        "entity",
        &json!({"name": "Project Aurora"}),
    )
    .unwrap();
    let ents = res["entities"].as_array().unwrap();
    assert_eq!(ents.len(), 1);
    assert_eq!(ents[0]["canonical"], "project aurora");
    assert_eq!(ents[0]["mentions"].as_array().unwrap().len(), 1);
    assert!(
        ents[0]["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["dst_name"] == "riverdb" || e["src_name"] == "riverdb")
    );
}

#[test]
fn privacy_isolation_keeps_private_and_secret_entities_edges_and_topology_hidden_from_normal() {
    let f = Fixture::create();
    let normal = f.adopt(
        "fact",
        "orion_pub",
        "Project Orion uses SqliteCore.",
        json!({}),
    );
    let priv_note_1 = f
        .owner(
            "note",
            json!({"text": "Project Orion connects to PrivateVaultX.", "privacy": "private"}),
        )
        .unwrap();
    let priv_note_2 = f
        .owner(
            "note",
            json!({"text": "PrivateVaultX stores SecretPlanY.", "privacy": "private"}),
        )
        .unwrap();
    let priv_only = f
        .owner(
            "note",
            json!({"text": "PersonalDiaryZ belongs to @privateuser.", "privacy": "private"}),
        )
        .unwrap();

    // Seal a Secret (privacy = 2) record into the vault; Secret must never enter entity tables.
    f.ledger.init_vault("test-passphrase-123").unwrap();
    let secret_writer = f.ledger.pair("secret-writer", &["capture"]).unwrap();
    f.ledger
        .capture(
            &secret_writer,
            &json!({
                "session": "s",
                "source": "sec-1",
                "role": "user",
                "privacy": 2,
                "text": "VaultCode VZ-999 belongs to SecretOnlyCorp."
            }),
        )
        .unwrap();
    let secret_rows: i64 = f
        .ledger
        .read(|db| {
            Ok(db.query_row(
                "SELECT count(*) FROM entities WHERE canonical IN ('vz-999', 'secretonlycorp')",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(secret_rows, 0);

    // Normal recall for "Project Orion" must NEVER traverse or leak PrivateVaultX or SecretPlanY.
    let normal_ctx = f
        .recall("context", json!({"query": "Project Orion"}))
        .unwrap();
    let normal_str = normal_ctx.to_string();
    assert!(normal_str.contains(&normal));
    assert!(!normal_str.contains("PrivateVaultX"));
    assert!(!normal_str.contains("SecretPlanY"));
    assert!(!normal_str.contains(priv_note_1["memory"].as_str().unwrap()));
    assert!(!normal_str.contains(priv_note_2["memory"].as_str().unwrap()));

    // Normal `entity` lookup on private-only entity returns empty (no existence leak).
    for hidden_name in ["PrivateVaultX", "PersonalDiaryZ", "@privateuser"] {
        let r = entity(&f.ledger, &f.reader, &json!({"name": hidden_name})).unwrap();
        assert_eq!(r["entities"], json!([]), "leaked {hidden_name}");
    }

    // Normal `entity` and `entity_timeline` on shared name "Project Orion" show ONLY Normal data.
    let norm_ent = entity(&f.ledger, &f.reader, &json!({"name": "Project Orion"})).unwrap();
    assert_eq!(norm_ent["entities"].as_array().unwrap().len(), 1);
    assert_eq!(norm_ent["entities"][0]["privacy"], 0);
    assert!(!norm_ent.to_string().contains("privatevaultx"));

    let norm_tl = entity_timeline(&f.ledger, &f.reader, &json!({"name": "Project Orion"})).unwrap();
    assert_eq!(norm_tl["events"].as_array().unwrap().len(), 1);
    assert_eq!(norm_tl["events"][0]["id"], normal);
    assert!(!norm_tl.to_string().contains("PrivateVaultX"));

    // Even a token with `private` scope MUST NOT see private entities when egress=true (default).
    let priv_token = f
        .ledger
        .pair("priv-reader", &["recall", "private"])
        .unwrap();
    let egress_priv = entity(&f.ledger, &priv_token, &json!({"name": "PersonalDiaryZ"})).unwrap();
    assert_eq!(egress_priv["entities"], json!([]));

    // Local private reader with egress=false sees both Normal and Private entities and edges.
    let local_ent = entity(
        &f.ledger,
        &priv_token,
        &json!({"name": "PersonalDiaryZ", "egress": false}),
    )
    .unwrap();
    assert_eq!(local_ent["entities"].as_array().unwrap().len(), 1);
    assert_eq!(
        local_ent["entities"][0]["mentions"][0]["memory_id"],
        priv_only["memory"]
    );
    let local_tl = entity_timeline(
        &f.ledger,
        &priv_token,
        &json!({"name": "Project Orion", "egress": false}),
    )
    .unwrap();
    assert_eq!(local_tl["events"].as_array().unwrap().len(), 2);
}

#[test]
fn retraction_change_hide_and_purge_cascade_cleanly_through_entity_graph() {
    let f = Fixture::create();
    // 1. Bi-temporal change updates current `entity` view and keeps full history in `entity_timeline`.
    let v1 = f.adopt(
        "fact",
        "ticket",
        "星桥展馆的门票编号是 AB-101。",
        json!({"valid_at": "2024-01-01T00:00:00Z"}),
    );
    let v2 = f.adopt(
        "fact",
        "ticket",
        "星桥展馆的门票编号改为 AB-202。",
        json!({"action": "change", "target": v1, "valid_at": "2024-06-01T00:00:00Z"}),
    );
    let cur = entity(&f.ledger, &f.reader, &json!({"name": "星桥展馆"})).unwrap();
    let edges = cur["entities"][0]["edges"].as_array().unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0]["dst_name"], "ab-202");
    assert_eq!(edges[0]["memory_id"], v2);

    let tl = entity_timeline(&f.ledger, &f.reader, &json!({"name": "星桥展馆"})).unwrap();
    let events = tl["events"].as_array().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["id"], v1);
    assert_eq!(events[0]["current"], false);
    assert_eq!(events[1]["id"], v2);
    assert_eq!(events[1]["current"], true);
    let tl_edges = tl["edges"].as_array().unwrap();
    assert_eq!(tl_edges.len(), 2);
    assert_eq!(tl_edges[0]["dst_name"], "ab-101");
    assert_eq!(tl_edges[0]["current"], false);
    assert!(tl_edges[0]["invalid_at"].is_string());
    assert_eq!(tl_edges[1]["dst_name"], "ab-202");
    assert_eq!(tl_edges[1]["current"], true);

    // 2. Retracting a bridging fact immediately stops multi-hop traversal across that edge!
    let bridge = f.adopt(
        "fact",
        "bridge",
        "Project Bridge uses GatewayX.",
        json!({"valid_at": "2024-02-01T00:00:00Z"}),
    );
    let target = f.adopt(
        "episode",
        "gw_backup",
        "GatewayX routes to BackupNode.",
        json!({}),
    );
    let before_retract = f
        .recall("context", json!({"query": "Project Bridge"}))
        .unwrap();
    assert!(before_retract.to_string().contains(&target));

    f.adopt(
        "fact",
        "bridge",
        "不再使用 GatewayX。",
        json!({"action": "retract", "target": bridge, "valid_at": "2024-07-01T00:00:00Z"}),
    );
    let after_retract = f
        .recall("context", json!({"query": "Project Bridge"}))
        .unwrap();
    assert!(!after_retract.to_string().contains(&target));
    assert_eq!(
        entity(&f.ledger, &f.reader, &json!({"name": "Project Bridge"})).unwrap()["entities"],
        json!([])
    );

    // 3. Hiding and purging evidence cascade immediately.
    let note = f
        .owner(
            "note",
            json!({"text": "《清风手册》记录了 HarborGate 节点。"}),
        )
        .unwrap();
    let note_ev = note["id"].as_str().unwrap();
    let note_mem = note["memory"].as_str().unwrap();
    assert_eq!(
        entity(&f.ledger, &f.reader, &json!({"name": "清风手册"})).unwrap()["entities"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    f.ledger.hide(note_ev, false).unwrap();
    assert_eq!(
        entity(&f.ledger, &f.reader, &json!({"name": "清风手册"})).unwrap()["entities"],
        json!([])
    );
    assert_eq!(
        entity_timeline(&f.ledger, &f.reader, &json!({"name": "清风手册"})).unwrap()["events"],
        json!([])
    );

    // Purge cascades DELETE to entity_mentions, entity_edges, entity_aliases, memory_links.
    f.ledger.hide(note_ev, true).unwrap();
    let remaining_mentions: i64 = f
        .ledger
        .read(|db| {
            Ok(db.query_row(
                "SELECT count(*) FROM entity_mentions WHERE memory=?",
                [note_mem],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(remaining_mentions, 0);
}

#[test]
fn rebuild_graph_is_idempotent_and_supports_custom_entity_extractor_hook() {
    let f = Fixture::create();
    f.adopt(
        "fact",
        "m1",
        "陶艺教室的预约编号是 JM-735，负责人 @alice。",
        json!({}),
    );
    f.adopt(
        "episode",
        "m2",
        "星海计划由 @captain 主持，参考《星桥手册》。",
        json!({}),
    );

    let snapshot_tables = |ledger: &Ledger| -> Value {
        ledger
            .read(|db| {
                let dump = |sql: &str| -> Result<Vec<String>> {
                    let mut stmt = db.prepare(sql)?;
                    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
                    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
                };
                Ok(json!({
                    "entities": dump("SELECT id||'|'||canonical||'|'||kind||'|'||privacy FROM entities ORDER BY id")?,
                    "mentions": dump("SELECT entity||'|'||memory||'|'||start||'|'||end FROM entity_mentions ORDER BY entity,memory,start,end")?,
                    "edges": dump("SELECT src||'|'||predicate||'|'||dst||'|'||memory FROM entity_edges ORDER BY src,predicate,dst,memory")?,
                    "links": dump("SELECT src||'|'||dst||'|'||relation||'|'||origin FROM memory_links ORDER BY src,dst,relation,origin")?,
                }))
            })
            .unwrap()
    };

    let stats1 = f.owner("rebuild_graph", json!({})).unwrap();
    let snap1 = snapshot_tables(&f.ledger);
    let stats2 = rebuild_graph(&f.ledger).unwrap();
    let snap2 = snapshot_tables(&f.ledger);
    assert_eq!(stats1, stats2);
    assert_eq!(snap1, snap2);
    assert!(stats1["entities"].as_u64().unwrap() >= 4);

    // Custom EntityExtractor hook adds model-extracted entities, aliases, and edges.
    rebuild_graph_with(&f.ledger, &StaticExtractor).unwrap();
    let custom = entity(&f.ledger, &f.reader, &json!({"name": "star-sea"})).unwrap();
    assert_eq!(custom["entities"].as_array().unwrap().len(), 1);
    assert_eq!(custom["entities"][0]["canonical"], "星海计划");
    assert_eq!(custom["entities"][0]["kind"], "project");
    assert!(
        custom["entities"][0]["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["predicate"] == "owned_by" && e["dst_name"] == "@captain")
    );
}

#[test]
fn graph_retriever_and_entity_ops_scale_cleanly_at_ten_thousand_memories() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = Ledger::create(dir.path().join("scale10k")).unwrap();
    let reader = ledger.pair("reader", &["recall"]).unwrap();

    // Seed 10,000 active Normal memories (2-hop target pair + 9,998 background memories).
    let (m_seed, m_hop2) = ledger
        .write(|db| {
            let (ev_a, _) = capture_local(
                db,
                "@notes",
                &json!({"session":"s","source":"target-a","role":"user","text":"Project Zenith uses RelayCore."}),
            )?;
            let (ev_b, _) = capture_local(
                db,
                "@notes",
                &json!({"session":"s","source":"target-b","role":"user","text":"RelayCore exports ArchiveCode ZK-909."}),
            )?;
            let (ev_bg, _) = capture_local(
                db,
                "@notes",
                &json!({"session":"s","source":"bg-base","role":"user","text":"日常巡检记录"}),
            )?;
            let m_a = evernook_memory::propose(
                db,
                &json!({
                    "kind": "episode",
                    "slot": "target.a",
                    "text": "Project Zenith uses RelayCore.",
                    "materialize": true,
                    "refs": [{"id": ev_a, "start": 0, "end": 30, "quote": "Project Zenith uses RelayCore."}]
                }),
            )?;
            let m_b = evernook_memory::propose(
                db,
                &json!({
                    "kind": "episode",
                    "slot": "target.b",
                    "text": "RelayCore exports ArchiveCode ZK-909.",
                    "materialize": true,
                    "refs": [{"id": ev_b, "start": 0, "end": 37, "quote": "RelayCore exports ArchiveCode ZK-909."}]
                }),
            )?;
            let at = "2026-01-01T00:00:00.000000+00:00";
            let mut ins_mem = db.prepare(
                "INSERT INTO memories(id,kind,slot,body,action,privacy,valid,known,state,decided)
                 VALUES (?1,'episode',?2,?3,'assert',0,?4,?4,'active',?4)",
            )?;
            let mut ins_ref =
                db.prepare("INSERT INTO refs(memory,evidence,start,end) VALUES (?1,?2,0,6)")?;
            let mut ins_fts =
                db.prepare("INSERT INTO memory_search(rowid, terms) VALUES (?1,?2)")?;
            let bg_terms = evernook_storage::lexical::index_terms("日常巡检记录");
            for i in 0..9998usize {
                let id = format!("bgmem{:027}", i);
                let slot = format!("bg.{i}");
                let body = format!("日常巡检记录 站点{} 批次 BT-{:04}", i % 50, i % 200);
                ins_mem.execute((&id, &slot, &body, at))?;
                let seq = db.last_insert_rowid();
                ins_ref.execute((&id, &ev_bg))?;
                ins_fts.execute(rusqlite::params![seq, &bg_terms])?;
            }
            Ok((m_a, m_b))
        })
        .unwrap();

    let rebuild_start = Instant::now();
    let stats = rebuild_graph(&ledger).unwrap();
    let rebuild_ms = rebuild_start.elapsed().as_millis();
    assert_eq!(stats["memories"], 10_000);
    // Bounded O(N) memory_links: capped per entity so shared codes never explode quadratically.
    assert!(
        stats["links"].as_u64().unwrap() <= 200_000,
        "unexpected link explosion: {stats}"
    );

    // Measure 10k-scale recall + entity lookup latency.
    let recall_start = Instant::now();
    let packet = rpc(
        &ledger,
        &reader,
        "context",
        &json!({"query": "Project Zenith", "budget": 8192}),
    )
    .unwrap();
    let recall_ms = recall_start.elapsed().as_millis();
    let ids: Vec<&str> = packet["memories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&m_seed.as_str()));
    assert!(ids.contains(&m_hop2.as_str()));

    let entity_start = Instant::now();
    let ent = entity(&ledger, &reader, &json!({"name": "Project Zenith"})).unwrap();
    let entity_ms = entity_start.elapsed().as_millis();
    assert_eq!(ent["entities"].as_array().unwrap().len(), 1);

    eprintln!(
        "10k-memory graph timings: rebuild={rebuild_ms}ms, context={recall_ms}ms, entity={entity_ms}ms, stats={stats}"
    );
    // Also measure incremental per-publish indexing overhead over 100 publishes.
    let inc_start = Instant::now();
    ledger
        .write(|db| {
            for i in 0..100usize {
                let text = format!("星桥展馆分部{i}的联络人 @agent{i} 批次 INC-{i:04}");
                let (ev, _) = capture_local(
                    db,
                    "@notes",
                    &json!({"session": "inc", "source": id(), "role": "user", "text": text}),
                )?;
                propose(
                    db,
                    &json!({
                        "kind": "episode",
                        "slot": format!("inc.{i}"),
                        "text": text,
                        "materialize": true,
                        "refs": [{"id": ev, "start": 0, "end": text.chars().count(), "quote": text}],
                    }),
                )?;
            }
            Ok(())
        })
        .unwrap();
    let inc_ms = inc_start.elapsed().as_millis();
    eprintln!(
        "100 incremental publish+index timings: total={inc_ms}ms ({:.2}ms/mem)",
        inc_ms as f64 / 100.0
    );

    // Generous debug-mode bounds to avoid CI flake while catching O(N^2) regressions.
    assert!(
        recall_ms < 2000,
        "10k context recall too slow: {recall_ms}ms"
    );
    assert!(entity_ms < 500, "10k entity lookup too slow: {entity_ms}ms");
}

#[test]
fn catalog_entities_and_entity_detail_support_observer_pagination_privacy_and_withdrawal() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = Ledger::create(dir.path().join("book")).unwrap();
    let browse_token = ledger.pair("observer", &["browse"]).unwrap();

    let add = |slot: &str, text: &str, privacy: i64| -> (String, String) {
        let (ev, mem) = ledger
            .write(|db| {
                let (ev, _) = capture_local(
                    db,
                    "@notes",
                    &json!({"session": "obs", "source": id(), "role": "user", "text": text, "privacy": privacy}),
                )?;
                let mem = propose(
                    db,
                    &json!({
                        "kind": "fact",
                        "slot": slot,
                        "text": text,
                        "privacy": privacy,
                        "refs": [{"id": ev, "start": 0, "end": text.chars().count(), "quote": text}],
                    }),
                )?;
                Ok((ev, mem))
            })
            .unwrap();
        owner(&ledger, "owner_decide", &json!({"id": mem, "accept": true})).unwrap();
        (ev, mem)
    };

    let (ev_pub, m_pub) = add(
        "museum.code",
        "星桥展馆的门票编号是 AB-303，联系人 @curator。",
        0,
    );
    let (_ev_priv, _m_priv) = add(
        "priv.code",
        "私密金库的密钥编号是 PRV-777，联系人 @secret_ops。",
        1,
    );

    // 1. Observer dashboard("query") returns Normal-only entities with checkpoint and pagination.
    let page1 = evernook_memory::dashboard(
        &ledger,
        "query",
        &json!({"resource": "entities", "limit": 2}),
        false,
    )
    .unwrap();
    assert!(page1["checkpoint"].is_string());
    assert_eq!(page1["total"], 3); // 星桥展馆, ab-303, @curator (Private entities hidden!)
    assert_eq!(page1["items"].as_array().unwrap().len(), 2);
    assert!(page1["next_cursor"].is_string());
    assert!(!page1.to_string().contains("prv-777"));
    assert!(!page1.to_string().contains("@secret_ops"));

    let page2 = evernook_memory::dashboard(
        &ledger,
        "query",
        &json!({"resource": "entities", "limit": 2, "cursor": page1["next_cursor"]}),
        false,
    )
    .unwrap();
    assert_eq!(page2["items"].as_array().unwrap().len(), 1);
    assert!(page2["next_cursor"].is_null());

    // 2. Search + kind filter find 星桥展馆 and entity_detail returns entity, memories, edges, timeline.
    let filtered = rpc(
        &ledger,
        &browse_token,
        "browse",
        &json!({"resource": "entities", "search": "星桥展馆", "kind": "subject"}),
    )
    .unwrap();
    assert_eq!(filtered["total"], 1);
    let eid = filtered["items"][0]["id"].as_str().unwrap().to_owned();
    let detail = evernook_memory::dashboard(
        &ledger,
        "query",
        &json!({"resource": "entity_detail", "id": eid}),
        false,
    )
    .unwrap();
    assert!(detail["checkpoint"].is_string());
    assert_eq!(detail["entity"]["canonical"], "星桥展馆");
    assert_eq!(detail["memories"][0]["id"], m_pub);
    assert_eq!(detail["memories"][0]["current"], true);
    assert!(detail["edges"].as_array().unwrap().iter().any(|e| {
        e["predicate"] == "门票编号" && e["dst_name"] == "ab-303" && e["current"] == true
    }));
    assert_eq!(detail["timeline"][0]["memory_id"], m_pub);

    // 3. Withdrawing/hiding ev_pub removes the Normal entity from both list and detail.
    ledger.hide(&ev_pub, false).unwrap();
    let after =
        evernook_memory::dashboard(&ledger, "query", &json!({"resource": "entities"}), false)
            .unwrap();
    assert_eq!(after["total"], 0);
    let err = evernook_memory::dashboard(
        &ledger,
        "query",
        &json!({"resource": "entity_detail", "id": eid}),
        false,
    )
    .unwrap_err();
    assert_eq!(err.0, "item_unavailable");
}

#[test]
fn hidden_retracted_and_excluded_aliases_cannot_act_as_lookup_oracles() {
    struct AliasOracleExtractor;
    impl EntityExtractor for AliasOracleExtractor {
        fn extract(&self, body: &str, _kind: &str, _slot: &str) -> Result<Extraction> {
            let Some(pos) = body.find("星海计划") else {
                return Ok(Extraction::default());
            };
            let start = body[..pos].chars().count();
            let aliases = if body.contains("绝版代号") {
                vec!["ghost-alias".to_owned()]
            } else {
                Vec::new()
            };
            Ok(Extraction {
                entities: vec![ExtractedEntity {
                    canonical: "星海计划".to_owned(),
                    surface: "星海计划".to_owned(),
                    kind: "project".to_owned(),
                    start,
                    end: start + 4,
                    aliases,
                }],
                edges: Vec::new(),
            })
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let ledger = Ledger::create(dir.path().join("book")).unwrap();
    let reader = ledger.pair("reader", &["recall"]).unwrap();

    let add_fact = |slot: &str, text: &str, extra: Value| -> (String, String) {
        let (ev, mem) = ledger
            .write(|db| {
                let (ev, _) = capture_local(
                    db,
                    "@notes",
                    &json!({"session": "oracle", "source": id(), "role": "user", "text": text}),
                )?;
                let mut draft = json!({
                    "kind": "fact",
                    "slot": slot,
                    "text": text,
                    "refs": [{"id": ev, "start": 0, "end": text.chars().count(), "quote": text}],
                });
                draft
                    .as_object_mut()
                    .unwrap()
                    .extend(extra.as_object().unwrap().clone());
                let mem = propose(db, &draft)?;
                Ok((ev, mem))
            })
            .unwrap();
        owner(&ledger, "owner_decide", &json!({"id": mem, "accept": true})).unwrap();
        (ev, mem)
    };

    let (ev_alias, m_alias) = add_fact("proj.alias", "星海计划曾使用绝版代号记录。", json!({}));
    let (_ev_live, m_live) = add_fact("proj.live", "星海计划目前在主航道推进。", json!({}));
    rebuild_graph_with(&ledger, &AliasOracleExtractor).unwrap();

    // Baseline: while m_alias is active and visible, ghost-alias resolves 星海计划 across all surfaces.
    assert_eq!(
        entity(&ledger, &reader, &json!({"name": "ghost-alias"})).unwrap()["entities"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        evernook_memory::dashboard(
            &ledger,
            "query",
            &json!({"resource": "entities", "search": "ghost-alias"}),
            false
        )
        .unwrap()["total"],
        1
    );
    let ctx_before = rpc(
        &ledger,
        &reader,
        "context",
        &json!({"query": "ghost-alias", "budget": 8192}),
    )
    .unwrap();
    assert!(ctx_before.to_string().contains(&m_live));

    // 1. exclude_evidence = ev_alias must suppress the alias oracle while canonical lookup still works.
    assert_eq!(
        entity(
            &ledger,
            &reader,
            &json!({"name": "ghost-alias", "exclude_evidence": ev_alias})
        )
        .unwrap()["entities"],
        json!([])
    );
    assert_eq!(
        entity_timeline(
            &ledger,
            &reader,
            &json!({"name": "ghost-alias", "exclude_evidence": ev_alias})
        )
        .unwrap()["entities"],
        json!([])
    );
    let ctx_excl = rpc(
        &ledger,
        &reader,
        "context",
        &json!({"query": "ghost-alias", "exclude_evidence": ev_alias, "budget": 8192}),
    )
    .unwrap();
    assert!(!ctx_excl.to_string().contains(&m_live));
    assert_eq!(
        entity(
            &ledger,
            &reader,
            &json!({"name": "星海计划", "exclude_evidence": ev_alias})
        )
        .unwrap()["entities"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // 2. Retracting m_alias closes the alias oracle for current reads & catalog & recall.
    add_fact(
        "proj.alias",
        "撤回该代号记录。",
        json!({"action": "retract", "target": m_alias}),
    );
    assert_eq!(
        entity(&ledger, &reader, &json!({"name": "ghost-alias"})).unwrap()["entities"],
        json!([])
    );
    assert_eq!(
        entity_timeline(
            &ledger,
            &reader,
            &json!({"name": "ghost-alias", "include_historical": false})
        )
        .unwrap()["entities"],
        json!([])
    );
    assert_eq!(
        evernook_memory::dashboard(
            &ledger,
            "query",
            &json!({"resource": "entities", "search": "ghost-alias"}),
            false
        )
        .unwrap()["total"],
        0
    );
    let ctx_retract = rpc(
        &ledger,
        &reader,
        "context",
        &json!({"query": "ghost-alias", "budget": 8192}),
    )
    .unwrap();
    assert!(!ctx_retract.to_string().contains(&m_live));

    // 3. Hiding ev_alias closes the alias oracle even for historical entity_timeline.
    ledger.hide(&ev_alias, false).unwrap();
    assert_eq!(
        entity_timeline(
            &ledger,
            &reader,
            &json!({"name": "ghost-alias", "include_historical": true})
        )
        .unwrap()["entities"],
        json!([])
    );
    // Canonical lookup still finds the visible sibling memory m_live.
    let live_ent = entity(&ledger, &reader, &json!({"name": "星海计划"})).unwrap();
    assert_eq!(live_ent["entities"].as_array().unwrap().len(), 1);
    assert!(live_ent.to_string().contains(&m_live));
}

#[test]
fn private_fact_change_targeting_normal_fact_never_leaks_private_invalid_at_timestamp() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = Ledger::create(dir.path().join("book")).unwrap();
    let normal_reader = ledger.pair("normal", &["recall"]).unwrap();

    let add = |privacy: i64, text: &str, extra: Value| -> String {
        let mem = ledger
            .write(|db| {
                let (ev, _) = capture_local(
                    db,
                    "@notes",
                    &json!({"session": "priv-inv", "source": id(), "role": "user", "text": text, "privacy": privacy}),
                )?;
                let mut draft = json!({
                    "kind": "fact",
                    "slot": "museum.ticket",
                    "text": text,
                    "privacy": privacy,
                    "refs": [{"id": ev, "start": 0, "end": text.chars().count(), "quote": text}],
                });
                draft
                    .as_object_mut()
                    .unwrap()
                    .extend(extra.as_object().unwrap().clone());
                propose(db, &draft)
            })
            .unwrap();
        owner(&ledger, "owner_decide", &json!({"id": mem, "accept": true})).unwrap();
        mem
    };

    let m_normal = add(
        0,
        "星桥展馆的门票编号是 AB-101。",
        json!({"valid_at": "2026-01-01T00:00:00Z"}),
    );
    let priv_ts = "2026-04-07T13:24:56Z";
    let _m_private_change = add(
        1,
        "星桥展馆的门票编号改为 PRIV-999。",
        json!({"action": "change", "target": m_normal, "valid_at": priv_ts}),
    );

    let verify_no_leak = || {
        // Normal `entity` sees empty because the slot was superseded.
        assert_eq!(
            entity(&ledger, &normal_reader, &json!({"name": "星桥展馆"})).unwrap()["entities"],
            json!([])
        );
        // Normal `entity_timeline` sees historical edge with current=false and invalid_at=null.
        let tl = entity_timeline(&ledger, &normal_reader, &json!({"name": "星桥展馆"})).unwrap();
        let tl_str = tl.to_string();
        assert!(
            !tl_str.contains("2026-04-07"),
            "leaked Private valid_at into Normal entity_timeline: {tl}"
        );
        assert!(!tl_str.contains("PRIV-999"));
        let edges = tl["edges"].as_array().unwrap();
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0]["current"], false);
        assert!(edges[0]["invalid_at"].is_null(), "edge: {}", edges[0]);

        // Normal `catalog_entity_detail` also sees current=false and invalid_at=null.
        let eid = tl["entities"][0]["id"].as_str().unwrap();
        let detail = evernook_memory::dashboard(
            &ledger,
            "query",
            &json!({"resource": "entity_detail", "id": eid}),
            false,
        )
        .unwrap();
        let detail_str = detail.to_string();
        assert!(
            !detail_str.contains("2026-04-07"),
            "leaked Private valid_at into Normal entity_detail: {detail}"
        );
        assert_eq!(detail["edges"][0]["current"], false);
        assert!(detail["edges"][0]["invalid_at"].is_null());
        assert!(detail["timeline"][0]["invalid_at"].is_null());
    };

    verify_no_leak();
    rebuild_graph(&ledger).unwrap();
    verify_no_leak();
}

#[test]
fn entity_and_timeline_enforce_fail_closed_egress_redaction_and_omit_unmatched_siblings() {
    struct EgressEdgeExtractor;
    impl EntityExtractor for EgressEdgeExtractor {
        fn extract(&self, body: &str, _kind: &str, _slot: &str) -> Result<Extraction> {
            if body.contains("SafeNode") {
                let start = body.find("SafeNode").unwrap();
                return Ok(Extraction {
                    entities: vec![ExtractedEntity {
                        canonical: "safenode".to_owned(),
                        surface: "SafeNode".to_owned(),
                        kind: "service".to_owned(),
                        start,
                        end: start + 8,
                        aliases: Vec::new(),
                    }],
                    edges: vec![
                        ExtractedEdge {
                            src_canonical: "safenode".to_owned(),
                            src_kind: "service".to_owned(),
                            predicate: "contact alice@example.org".to_owned(),
                            dst_canonical: "peerbox".to_owned(),
                            dst_kind: "service".to_owned(),
                        },
                        ExtractedEdge {
                            src_canonical: "safenode".to_owned(),
                            src_kind: "service".to_owned(),
                            predicate: "token sk-ant-api03-1234567890abcdef1234567890abcdef"
                                .to_owned(),
                            dst_canonical: "peerbox".to_owned(),
                            dst_kind: "service".to_owned(),
                        },
                        ExtractedEdge {
                            src_canonical: "safenode".to_owned(),
                            src_kind: "service".to_owned(),
                            predicate: "links".to_owned(),
                            dst_canonical: "sk-ant-api03-1234567890abcdef1234567890abcdef"
                                .to_owned(),
                            dst_kind: "service".to_owned(),
                        },
                    ],
                });
            }
            if body.contains("DupVisible") {
                let start = body.find("DupVisible").unwrap();
                return Ok(Extraction {
                    entities: vec![ExtractedEntity {
                        canonical: "dupnode".to_owned(),
                        surface: "DupVisible".to_owned(),
                        kind: "kind_a".to_owned(),
                        start,
                        end: start + 10,
                        aliases: Vec::new(),
                    }],
                    edges: Vec::new(),
                });
            }
            if body.contains("DupHidden") {
                let start = body.find("DupHidden").unwrap();
                return Ok(Extraction {
                    entities: vec![ExtractedEntity {
                        canonical: "dupnode".to_owned(),
                        surface: "DupHidden".to_owned(),
                        kind: "kind_b".to_owned(),
                        start,
                        end: start + 9,
                        aliases: Vec::new(),
                    }],
                    edges: Vec::new(),
                });
            }
            if body.contains("CredAnchor") {
                let start = body.find("CredAnchor").unwrap();
                return Ok(Extraction {
                    entities: vec![ExtractedEntity {
                        canonical: "credanchor".to_owned(),
                        surface: "CredAnchor".to_owned(),
                        kind: "service".to_owned(),
                        start,
                        end: start + 10,
                        aliases: vec!["cred-alias".to_owned()],
                    }],
                    edges: vec![ExtractedEdge {
                        src_canonical: "credanchor".to_owned(),
                        src_kind: "service".to_owned(),
                        predicate: "depends_on".to_owned(),
                        dst_canonical: "peerbox".to_owned(),
                        dst_kind: "service".to_owned(),
                    }],
                });
            }
            Ok(Extraction::default())
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let ledger = Ledger::create(dir.path().join("book")).unwrap();
    let reader = ledger.pair("reader", &["recall"]).unwrap();

    let add_ep = |slot: &str, text: &str| -> (String, String) {
        let (ev, mem) = ledger
            .write(|db| {
                let (ev, _) = capture_local(
                    db,
                    "@notes",
                    &json!({"session": "egress-ent", "source": id(), "role": "user", "text": text}),
                )?;
                let mem = propose(
                    db,
                    &json!({
                        "kind": "episode",
                        "slot": slot,
                        "text": text,
                        "materialize": true,
                        "refs": [{"id": ev, "start": 0, "end": text.chars().count(), "quote": text}],
                    }),
                )?;
                Ok((ev, mem))
            })
            .unwrap();
        (ev, mem)
    };

    add_ep("safe.1", "SafeNode routes health traffic.");
    add_ep("dup.vis", "DupVisible stays active.");
    let (ev_dup_hidden, _) = add_ep("dup.hid", "DupHidden will be withdrawn.");
    let (_ev_cred, m_cred) = add_ep("cred.1", "CredAnchor notes placeholder.");

    rebuild_graph_with(&ledger, &EgressEdgeExtractor).unwrap();
    ledger.hide(&ev_dup_hidden, false).unwrap();

    // Inject a credential-bearing memory body directly to verify fail-closed egress drops
    // mentions, edges, aliases, and cards derived from egress-blocked memories.
    ledger
        .write(|db| {
            db.execute(
                "UPDATE memories SET body=?1 WHERE id=?2",
                (
                    "CredAnchor secret sk-ant-api03-1234567890abcdef1234567890abcdef",
                    &m_cred,
                ),
            )?;
            Ok(())
        })
        .unwrap();

    // 1. `entity` & `entity_timeline` redact email predicates and fail-close credential edges.
    let ent = entity(
        &ledger,
        &reader,
        &json!({"name": "safenode", "kind": "service", "egress": true}),
    )
    .unwrap();
    assert_eq!(ent["truncated"], true);
    let edges = ent["entities"][0]["edges"].as_array().unwrap();
    assert_eq!(
        edges.len(),
        1,
        "credential edges must be dropped: {edges:?}"
    );
    assert_eq!(edges[0]["predicate"], "contact [redacted]");
    assert!(!ent.to_string().contains("alice@example.org"));
    assert!(!ent.to_string().contains("sk-ant-api03"));

    let tl = entity_timeline(
        &ledger,
        &reader,
        &json!({"name": "safenode", "kind": "service", "egress": true}),
    )
    .unwrap();
    assert_eq!(tl["truncated"], true);
    let tl_edges = tl["edges"].as_array().unwrap();
    assert_eq!(
        tl_edges.len(),
        1,
        "credential edges must be dropped in timeline: {tl_edges:?}"
    );
    assert_eq!(tl_edges[0]["predicate"], "contact [redacted]");
    assert!(!tl.to_string().contains("alice@example.org"));
    assert!(!tl.to_string().contains("sk-ant-api03"));

    // 2. Egress-blocked memory cannot back surviving entity cards, edges, or aliases.
    let cred_ent = entity(
        &ledger,
        &reader,
        &json!({"name": "credanchor", "egress": true}),
    )
    .unwrap();
    assert_eq!(cred_ent["truncated"], true);
    assert_eq!(cred_ent["entities"], json!([]));

    let cred_tl = entity_timeline(
        &ledger,
        &reader,
        &json!({"name": "credanchor", "egress": true}),
    )
    .unwrap();
    assert_eq!(cred_tl["truncated"], true);
    assert_eq!(cred_tl["entities"], json!([]));
    assert_eq!(cred_tl["events"], json!([]));
    assert_eq!(cred_tl["edges"], json!([]));

    // 3. `entity_timeline` omits hidden/unmatched sibling entities sharing the same canonical name.
    let dup_tl = entity_timeline(&ledger, &reader, &json!({"name": "dupnode"})).unwrap();
    let dup_entities = dup_tl["entities"].as_array().unwrap();
    assert_eq!(dup_entities.len(), 1, "leaked hidden sibling: {dup_tl}");
    assert_eq!(dup_entities[0]["kind"], "kind_a");
}

#[test]
fn rebuild_graph_with_fails_closed_for_private_rows_and_runs_extractor_outside_write_lock() {
    use std::sync::Mutex;

    struct PrivacyObservingExtractor<'a> {
        seen_bodies: Mutex<Vec<String>>,
        ledger: &'a Ledger,
        purge_ev: String,
    }
    impl EntityExtractor for PrivacyObservingExtractor<'_> {
        fn extract(&self, body: &str, _kind: &str, _slot: &str) -> Result<Extraction> {
            self.seen_bodies.lock().unwrap().push(body.to_owned());
            // Concurrent purge inside extractor proves SQLite write lock is NOT held
            // during external extraction, and the purged row must not be resurrected.
            if body.contains("PurgeDuringExtract") {
                self.ledger.hide(&self.purge_ev, true)?;
            }
            Ok(Extraction::default())
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let ledger = Ledger::create(dir.path().join("book")).unwrap();

    let add_ep = |slot: &str, text: &str, privacy: i64| -> (String, String) {
        ledger
            .write(|db| {
                let (ev, _) = capture_local(
                    db,
                    "@notes",
                    &json!({"session": "priv-ext", "source": id(), "role": "user", "text": text, "privacy": privacy}),
                )?;
                let mem = propose(
                    db,
                    &json!({
                        "kind": "episode",
                        "slot": slot,
                        "text": text,
                        "privacy": privacy,
                        "materialize": true,
                        "refs": [{"id": ev, "start": 0, "end": text.chars().count(), "quote": text}],
                    }),
                )?;
                Ok((ev, mem))
            })
            .unwrap()
    };

    add_ep("pub.1", "NormalSafeItem tracked cleanly.", 0);
    let (purge_ev, purge_mem) = add_ep("pub.purge", "PurgeDuringExtract transient item.", 0);
    add_ep(
        "priv.1",
        "PrivateOnlyBody must never hit default extractor.",
        1,
    );

    let ext = PrivacyObservingExtractor {
        seen_bodies: Mutex::new(Vec::new()),
        ledger: &ledger,
        purge_ev,
    };
    rebuild_graph_with(&ledger, &ext).unwrap();

    let seen = ext.seen_bodies.lock().unwrap();
    assert!(seen.iter().any(|b| b.contains("NormalSafeItem")));
    assert!(
        !seen.iter().any(|b| b.contains("PrivateOnlyBody")),
        "default EntityExtractor::extract_with_privacy leaked Private row: {seen:?}"
    );

    // The memory purged during Phase 2 extraction must NOT exist in entity_mentions after commit.
    let leftover: i64 = ledger
        .read(|db| {
            Ok(db.query_row(
                "SELECT count(*) FROM entity_mentions WHERE memory=?1",
                [&purge_mem],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(leftover, 0);
}

#[test]
fn catalog_entity_detail_keeps_current_edges_after_more_than_130_hidden_or_historical_edges() {
    // Part A: >130 hidden/withdrawn edges + 2 current edges must both appear (not truncated).
    {
        let f = Fixture::create();
        let mut hidden_evs = Vec::new();
        for i in 0..132 {
            let text = format!("星桥展馆的旧票编号是 HD-{i:03}。");
            let ev = f.capture(&text);
            let draft = json!({
                "kind": "fact",
                "slot": format!("hidden.{i}"),
                "text": text,
                "valid_at": format!("2024-01-01T{:02}:{:02}:00Z", i / 60, i % 60),
                "refs": [{"id": ev, "start": 0, "end": text.chars().count(), "quote": text}],
            });
            let mem = f.ledger.write(|db| propose(db, &draft)).unwrap();
            f.owner("owner_decide", json!({"id": mem, "accept": true}))
                .unwrap();
            hidden_evs.push(ev.as_str().unwrap().to_owned());
        }
        let cur_a = f.adopt(
            "fact",
            "cur.a",
            "星桥展馆的门票编号是 CUR-101。",
            json!({"valid_at": "2026-01-01T00:00:00Z"}),
        );
        let cur_b = f.adopt(
            "fact",
            "cur.b",
            "星桥展馆的展位编号是 CUR-202。",
            json!({"valid_at": "2026-01-02T00:00:00Z"}),
        );
        for ev in &hidden_evs {
            f.ledger.hide(ev, false).unwrap();
        }

        let listed = evernook_memory::dashboard(
            &f.ledger,
            "query",
            &json!({"resource": "entities", "search": "星桥展馆", "kind": "subject"}),
            false,
        )
        .unwrap();
        assert_eq!(listed["total"], 1);
        let eid = listed["items"][0]["id"].as_str().unwrap();

        let detail = evernook_memory::dashboard(
            &f.ledger,
            "query",
            &json!({"resource": "entity_detail", "id": eid}),
            false,
        )
        .unwrap();
        assert_eq!(detail["truncated"], false);
        let edges = detail["edges"].as_array().unwrap();
        assert_eq!(edges.len(), 2, "expected both current edges: {detail}");
        assert!(edges.iter().any(|e| {
            e["memory_id"] == cur_a && e["dst_name"] == "cur-101" && e["current"] == true
        }));
        assert!(edges.iter().any(|e| {
            e["memory_id"] == cur_b && e["dst_name"] == "cur-202" && e["current"] == true
        }));
        let timeline = detail["timeline"].as_array().unwrap();
        assert_eq!(timeline.len(), 2);
        assert!(
            timeline
                .iter()
                .any(|t| t["memory_id"] == cur_a && t["other_name"] == "cur-101")
        );
        assert!(
            timeline
                .iter()
                .any(|t| t["memory_id"] == cur_b && t["other_name"] == "cur-202")
        );
    }

    // Part B: >130 readable historical edges + 2 current edges must keep both current edges
    // and report `truncated: true`.
    {
        let f = Fixture::create();
        let mut last = String::new();
        for i in 0..132 {
            let mut extra = json!({
                "valid_at": format!("2024-01-01T{:02}:{:02}:00Z", i / 60, i % 60),
            });
            if i > 0 {
                extra["action"] = json!("change");
                extra["target"] = json!(last);
            }
            last = f.adopt(
                "fact",
                "ticket",
                &format!("星桥展馆的门票编号是 HIS-{i:03}。"),
                extra,
            );
        }
        let cur_other = f.adopt(
            "fact",
            "booth",
            "星桥展馆的展位编号是 CUR-999。",
            json!({"valid_at": "2026-02-01T00:00:00Z"}),
        );

        let listed = evernook_memory::dashboard(
            &f.ledger,
            "query",
            &json!({"resource": "entities", "search": "星桥展馆", "kind": "subject"}),
            false,
        )
        .unwrap();
        let eid = listed["items"][0]["id"].as_str().unwrap();

        let detail = evernook_memory::dashboard(
            &f.ledger,
            "query",
            &json!({"resource": "entity_detail", "id": eid}),
            false,
        )
        .unwrap();
        assert_eq!(detail["truncated"], true);
        let edges = detail["edges"].as_array().unwrap();
        assert_eq!(edges.len(), 128);
        assert!(
            edges.iter().any(|e| {
                e["memory_id"] == last && e["dst_name"] == "his-131" && e["current"] == true
            }),
            "missing current ticket edge in {edges:?}"
        );
        assert!(
            edges.iter().any(|e| {
                e["memory_id"] == cur_other && e["dst_name"] == "cur-999" && e["current"] == true
            }),
            "missing current booth edge in {edges:?}"
        );
        // Chronological order preserved even after truncation.
        let valid_froms: Vec<&str> = edges
            .iter()
            .map(|e| e["valid_from"].as_str().unwrap())
            .collect();
        assert!(valid_froms.windows(2).all(|w| w[0] <= w[1]));
        // Timeline annotations stay populated for current entries.
        let timeline = detail["timeline"].as_array().unwrap();
        assert!(
            timeline
                .iter()
                .any(|t| t["memory_id"] == last && t["other_name"] == "his-131")
        );
        assert!(
            timeline
                .iter()
                .any(|t| t["memory_id"] == cur_other && t["other_name"] == "cur-999")
        );
    }
}

#[test]
fn visible_end_exposes_private_revision_timestamp_to_private_readers_only() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = Ledger::create(dir.path().join("book")).unwrap();
    let normal_reader = ledger.pair("normal-reader", &["recall"]).unwrap();
    let private_reader = ledger.pair("priv-reader", &["recall", "private"]).unwrap();
    let private_browser = ledger.pair("priv-browser", &["browse", "private"]).unwrap();

    let add = |privacy: i64, text: &str, extra: Value| -> (String, String) {
        let (ev, mem) = ledger
            .write(|db| {
                let (ev, _) = capture_local(
                    db,
                    "@notes",
                    &json!({"session": "priv-vis-end", "source": id(), "role": "user", "text": text, "privacy": privacy}),
                )?;
                let mut draft = json!({
                    "kind": "fact",
                    "slot": "museum.ticket",
                    "text": text,
                    "privacy": privacy,
                    "refs": [{"id": ev, "start": 0, "end": text.chars().count(), "quote": text}],
                });
                draft
                    .as_object_mut()
                    .unwrap()
                    .extend(extra.as_object().unwrap().clone());
                let mem = propose(db, &draft)?;
                Ok((ev, mem))
            })
            .unwrap();
        owner(&ledger, "owner_decide", &json!({"id": mem, "accept": true})).unwrap();
        (ev, mem)
    };

    let (_ev_norm, m_normal) = add(
        0,
        "星桥展馆的门票编号是 AB-101。",
        json!({"valid_at": "2026-01-01T00:00:00Z"}),
    );
    let priv_ts = "2026-04-07T13:24:56Z";
    let expected_inv = evernook_storage::timestamp(priv_ts).unwrap();
    let (ev_priv, m_private) = add(
        1,
        "星桥展馆的门票编号改为 PRIV-999。",
        json!({"action": "change", "target": m_normal, "valid_at": priv_ts}),
    );

    let check = || {
        // 1. Normal reader (`ceiling=0`) still receives `invalid_at: null` (zero cross-tier leak).
        let norm_tl =
            entity_timeline(&ledger, &normal_reader, &json!({"name": "星桥展馆"})).unwrap();
        let norm_edge = norm_tl["edges"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["memory_id"] == m_normal)
            .unwrap();
        assert_eq!(norm_edge["current"], false);
        assert!(norm_edge["invalid_at"].is_null());
        assert!(!norm_tl.to_string().contains("2026-04-07"));

        // 2. Private token with `egress: true` stays capped at `ceiling=0` -> `invalid_at: null`.
        let priv_egress_tl = entity_timeline(
            &ledger,
            &private_reader,
            &json!({"name": "星桥展馆", "egress": true}),
        )
        .unwrap();
        let priv_egress_edge = priv_egress_tl["edges"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["memory_id"] == m_normal)
            .unwrap();
        assert!(priv_egress_edge["invalid_at"].is_null());

        // 3. Private-authorized local reader (`ceiling=1`, `egress: false`) gets `invalid_at: M2.valid`.
        let priv_tl = entity_timeline(
            &ledger,
            &private_reader,
            &json!({"name": "星桥展馆", "egress": false}),
        )
        .unwrap();
        let priv_edges = priv_tl["edges"].as_array().unwrap();
        let m1_edge = priv_edges
            .iter()
            .find(|e| e["memory_id"] == m_normal)
            .unwrap();
        assert_eq!(m1_edge["current"], false);
        assert_eq!(m1_edge["invalid_at"], expected_inv);
        let m2_edge = priv_edges
            .iter()
            .find(|e| e["memory_id"] == m_private)
            .unwrap();
        assert_eq!(m2_edge["current"], true);
        assert!(m2_edge["invalid_at"].is_null());

        // 4. Private-authorized `browse(resource="entity_detail")` on the Normal entity ID
        // also sees `invalid_at: M2.valid` on `M1`'s edge & timeline row.
        let normal_eid = norm_tl["entities"][0]["id"].as_str().unwrap();
        let priv_detail = rpc(
            &ledger,
            &private_browser,
            "browse",
            &json!({"resource": "entity_detail", "id": normal_eid}),
        )
        .unwrap();
        assert_eq!(priv_detail["edges"][0]["memory_id"], m_normal);
        assert_eq!(priv_detail["edges"][0]["current"], false);
        assert_eq!(priv_detail["edges"][0]["invalid_at"], expected_inv);
        assert_eq!(priv_detail["timeline"][0]["invalid_at"], expected_inv);
    };

    check();
    rebuild_graph(&ledger).unwrap();
    check();

    // Hiding the Private revision's evidence immediately withdraws its `invalid_at` even for Private readers.
    ledger.hide(&ev_priv, false).unwrap();
    let after_hide = entity_timeline(
        &ledger,
        &private_reader,
        &json!({"name": "星桥展馆", "egress": false}),
    )
    .unwrap();
    let m1_edge = after_hide["edges"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["memory_id"] == m_normal)
        .unwrap();
    assert!(m1_edge["invalid_at"].is_null());
}

#[test]
fn clock_rollback_preserves_active_edges_across_entity_catalog_and_graph_lane() {
    struct RollbackExtractor;
    impl EntityExtractor for RollbackExtractor {
        fn extract(&self, body: &str, _kind: &str, _slot: &str) -> Result<Extraction> {
            if body.contains("AlphaNode connects upstream") {
                let start = body.find("AlphaNode").unwrap();
                return Ok(Extraction {
                    entities: vec![ExtractedEntity {
                        canonical: "alphanode".to_owned(),
                        surface: "AlphaNode".to_owned(),
                        kind: "service".to_owned(),
                        start,
                        end: start + 9,
                        aliases: Vec::new(),
                    }],
                    edges: vec![ExtractedEdge {
                        src_canonical: "alphanode".to_owned(),
                        src_kind: "service".to_owned(),
                        predicate: "routes_to".to_owned(),
                        dst_canonical: "betanode".to_owned(),
                        dst_kind: "service".to_owned(),
                    }],
                });
            }
            if body.contains("BetaNode stores PayloadTarget") {
                let start = body.find("BetaNode").unwrap();
                return Ok(Extraction {
                    entities: vec![ExtractedEntity {
                        canonical: "betanode".to_owned(),
                        surface: "BetaNode".to_owned(),
                        kind: "service".to_owned(),
                        start,
                        end: start + 8,
                        aliases: Vec::new(),
                    }],
                    edges: Vec::new(),
                });
            }
            Ok(Extraction::default())
        }
    }

    let f = Fixture::create();
    let m1 = f.adopt(
        "fact",
        "alpha.route",
        "AlphaNode connects upstream.",
        json!({"valid_at": "2024-01-01T00:00:00Z"}),
    );
    let m_target = f.adopt(
        "episode",
        "beta.payload",
        "BetaNode stores PayloadTarget.",
        json!({}),
    );
    // Extract custom edge (alphanode -> betanode) while `m1` is current, then
    // adopt revision `m2` which stamps `m1`'s stored `entity_edges.invalid_at = 2024-06-01`.
    rebuild_graph_with(&f.ledger, &RollbackExtractor).unwrap();
    let m2 = f.adopt(
        "fact",
        "alpha.route",
        "AlphaNode disconnects.",
        json!({"action": "change", "target": m1, "valid_at": "2024-06-01T00:00:00Z"}),
    );

    // Simulate clock rollback: `m2.decided` lies in the future relative to `now()`,
    // while `m1`'s stored `entity_edges.invalid_at` remains `2024-06-01` (<= `now()`).
    let future = "2099-01-01T00:00:00.000000+00:00";
    f.ledger
        .write(|db| {
            db.execute(
                "UPDATE memories SET decided=?1, known=?1 WHERE id=?2",
                (future, &m2),
            )?;
            db.execute(
                "UPDATE entity_edges SET known_at=?1 WHERE memory=?2",
                (future, &m2),
            )?;
            Ok(())
        })
        .unwrap();

    let verify_rollback = || {
        // Sanity check: stored `entity_edges.invalid_at` on `m1` is indeed in the past.
        let stored_inv: Option<String> = f
            .ledger
            .read(|db| {
                Ok(db.query_row(
                    "SELECT invalid_at FROM entity_edges WHERE memory=?1 LIMIT 1",
                    [&m1],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(
            stored_inv.as_deref(),
            Some("2024-06-01T00:00:00.000000+00:00")
        );

        // 1. `entity` keeps `m1`'s active edge alongside its mention, with `invalid_at: null`.
        let ent = entity(
            &f.ledger,
            &f.reader,
            &json!({"name": "alphanode", "kind": "service"}),
        )
        .unwrap();
        let card = &ent["entities"][0];
        assert_eq!(card["mentions"][0]["memory_id"], m1);
        let edges = card["edges"].as_array().unwrap();
        assert_eq!(edges.len(), 1, "clock rollback hid active edge: {ent}");
        assert_eq!(edges[0]["memory_id"], m1);
        assert_eq!(edges[0]["dst_name"], "betanode");
        assert!(edges[0]["invalid_at"].is_null());

        // 2. `catalog_entities` counts `m1`'s active edge.
        let cat = evernook_memory::dashboard(
            &f.ledger,
            "query",
            &json!({"resource": "entities", "search": "alphanode", "kind": "service"}),
            false,
        )
        .unwrap();
        assert_eq!(cat["total"], 1);
        assert_eq!(cat["items"][0]["mentions"], 1);
        assert_eq!(cat["items"][0]["edges"], 1);

        // 3. `GraphRetriever` (`graph_lane.rs`) traverses `m1`'s edge to reach `m_target`.
        let ctx = f
            .recall("context", json!({"query": "AlphaNode", "budget": 8192}))
            .unwrap();
        let mem_ids: Vec<&str> = ctx["memories"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap())
            .collect();
        assert!(mem_ids.contains(&m1.as_str()), "missing m1 in {mem_ids:?}");
        assert!(
            mem_ids.contains(&m_target.as_str()),
            "graph lane dropped clock-rolled-back edge to m_target: {mem_ids:?}"
        );
    };

    verify_rollback();
    rebuild_graph_with(&f.ledger, &RollbackExtractor).unwrap();
    verify_rollback();
}

#[test]
fn catalog_entities_paginates_exact_total_and_handles_filters_and_empty_cursor() {
    let f = Fixture::create();
    // Create 60 distinct entities (one mentioned 3 times with 3 edges for highest weight) plus 5 hidden.
    for i in 0..3 {
        f.adopt(
            "episode",
            &format!("hot.{i}"),
            &format!("热点展馆的门票编号是 HOT-{i:03}。"),
            json!({}),
        );
    }
    for i in 0..59 {
        f.adopt(
            "episode",
            &format!("item.{i}"),
            &format!("《手册{i:03}》记录说明。"),
            json!({}),
        );
    }
    for i in 0..5 {
        let text = format!("《隐藏手册{i:03}》即将撤回。");
        let ev = f.capture(&text);
        let draft = json!({
            "kind": "episode",
            "slot": format!("hid.{i}"),
            "text": text,
            "materialize": true,
            "refs": [{"id": ev, "start": 0, "end": text.chars().count(), "quote": text}],
        });
        f.ledger.write(|db| propose(db, &draft)).unwrap();
        f.ledger.hide(ev.as_str().unwrap(), false).unwrap();
    }

    // Paginate all entities in batches of 20 and check exact total + monotonic ordering.
    let mut seen_ids = std::collections::HashSet::new();
    let mut prev_key: Option<(i64, String)> = None;
    let mut cursor: Value = Value::Null;
    let mut expected_total: Option<i64> = None;
    let mut pages = 0usize;
    loop {
        let mut req = json!({"resource": "entities", "limit": 20});
        if !cursor.is_null() {
            req["cursor"] = cursor.clone();
        }
        let page = evernook_memory::dashboard(&f.ledger, "query", &req, false).unwrap();
        pages += 1;
        let total = page["total"].as_i64().unwrap();
        assert_eq!(*expected_total.get_or_insert(total), total);
        assert!(!page.to_string().contains("隐藏手册"));
        for item in page["items"].as_array().unwrap() {
            let id = item["id"].as_str().unwrap().to_owned();
            let weight = item["mentions"].as_i64().unwrap() + item["edges"].as_i64().unwrap();
            assert!(seen_ids.insert(id.clone()), "duplicate entity {id}");
            if let Some((pw, pid)) = &prev_key {
                assert!(
                    weight < *pw || (weight == *pw && id > *pid),
                    "non-monotonic cursor order: prev=({pw},{pid}) cur=({weight},{id})"
                );
            }
            prev_key = Some((weight, id));
        }
        cursor = page["next_cursor"].clone();
        if cursor.is_null() {
            break;
        }
    }
    assert!(pages >= 3);
    assert_eq!(seen_ids.len() as i64, expected_total.unwrap());

    // First entity must be the highest-activity one (`热点展馆`).
    let first = evernook_memory::dashboard(
        &f.ledger,
        "query",
        &json!({"resource": "entities", "limit": 1}),
        false,
    )
    .unwrap();
    assert_eq!(first["items"][0]["canonical"], "热点展馆");
    assert_eq!(first["items"][0]["mentions"], 3);

    // Search + kind filter return exact subset total.
    let quoted_only = evernook_memory::dashboard(
        &f.ledger,
        "query",
        &json!({"resource": "entities", "kind": "quoted", "search": "手册01"}),
        false,
    )
    .unwrap();
    assert_eq!(quoted_only["total"], 10); // 手册010..手册019
}

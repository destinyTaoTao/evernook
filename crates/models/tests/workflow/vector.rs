use super::fixture::*;
use evernook_memory::{context, propose};
use evernook_storage::Result;
use serde_json::{Value, json};
use std::fs;

fn record(book: &Book, slot: &str, text: &str, privacy: i64) -> Result<(String, String)> {
    let id = book.capture(slot, text, privacy)?;
    let memory = book.ledger.write(|db| {
        propose(
            db,
            &json!({
                "kind":"episode","slot":slot,"text":text,"materialize":true,
                "refs":[{"id":id,"start":0,"end":text.chars().count(),"quote":text}]
            }),
        )
    })?;
    Ok((id, memory))
}

fn vectors(line: &str, request: Value) -> Value {
    assert!(line.starts_with("POST /v1/embeddings "));
    assert_eq!(request["model"], "fixture");
    let inputs = request["input"].as_array().unwrap();
    assert!((1..=16).contains(&inputs.len()));
    json!({"data":inputs.iter().enumerate().rev().map(|(i,item)|{
        let text=item.as_str().unwrap();
        let vector=if text.contains("notebook")||text.contains("笔记本"){[1,0,0]}else{[0,1,0]};
        json!({"index":i,"embedding":vector})
    }).collect::<Vec<_>>()})
}

fn indexes(book: &Book) -> Vec<std::path::PathBuf> {
    fs::read_dir(&book.ledger.root)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "usearch"))
        .collect()
}

#[test]
fn rebuilt_ann_reuses_embeddings_and_filters_hidden_sources_at_read_time() -> Result<()> {
    let book = Book::new()?;
    let (id, first) = record(&book, "notes", "合成笔记本", 0)?;
    let (other, second) = record(&book, "different", "展览主题", 0)?;
    let server = Server::spawn(|_, line, request| vectors(line, request));
    let providers = json!({"embedding":server.local()});
    let models = book.models(providers.clone())?;
    let query = json!({"query":"notebook"});
    assert!(models.vector_ids(&book.token, &query)?.is_empty());
    assert_eq!(server.calls(), 0);
    assert_eq!(
        models.command("ann-rebuild", &json!({}))?,
        json!({"indexed":2})
    );
    assert_eq!(indexes(&book).len(), 1);
    let models = book.models(providers)?;
    let ids = models.vector_ids(&book.token, &query)?;
    assert_eq!(ids, vec![first.clone(), second.clone()]);
    let packet = context(&book.ledger, &book.token, &query, &ids)?;
    assert_eq!(packet["retrieval"], "hybrid");
    assert_eq!(packet["memories"][0]["id"], first);
    assert_eq!(
        models.command("ann-rebuild", &json!({}))?,
        json!({"indexed":2})
    );
    assert_eq!(server.calls(), 2);
    book.ledger.hide(&id, false)?;
    assert_eq!(models.vector_ids(&book.token, &query)?, vec![second]);
    assert_eq!(
        models.command("ann-rebuild", &json!({}))?,
        json!({"indexed":1})
    );
    assert_eq!(server.calls(), 3);
    book.ledger.hide(&other, true)?;
    assert!(indexes(&book).is_empty());
    assert!(models.vector_ids(&book.token, &query)?.is_empty());
    assert_eq!(server.calls(), 3);
    Ok(())
}

#[test]
fn changed_embedding_dimension_keeps_old_index_and_can_resume_after_provider_recovers() -> Result<()>
{
    let book = Book::new()?;
    let (_, first) = record(&book, "notes", "合成笔记本", 0)?;
    let server = Server::spawn(|i, line, request| {
        if i == 1 {
            json!({"data":[{"index":0,"embedding":[1,2]}]})
        } else {
            vectors(line, request)
        }
    });
    let models = book.models(json!({"embedding":server.local()}))?;
    assert_eq!(models.command("ann-rebuild", &json!({}))?["indexed"], 1);
    record(&book, "more", "展览中心", 0)?;
    assert_eq!(
        models.command("ann-rebuild", &json!({})).unwrap_err().0,
        "embedding_space_changed"
    );
    assert_eq!(book.count("SELECT count(*) FROM ann_embeddings")?, 1);
    assert_eq!(
        models.vector_ids(&book.token, &json!({"query":"notebook"}))?,
        vec![first]
    );
    assert_eq!(models.command("ann-rebuild", &json!({}))?["indexed"], 2);
    Ok(())
}

#[test]
fn private_requires_both_grant_and_an_explicit_local_query() -> Result<()> {
    let book = Book::new()?;
    let (public_source, public) = record(&book, "public", "合成公开记录", 0)?;
    let (_, private) = record(&book, "private", "合成私密记录", 1)?;
    let server = Server::spawn(|i, line, request| {
        if i < 2 {
            assert_eq!(
                request["input"],
                if i == 0 {
                    json!(["合成公开记录"])
                } else {
                    json!(["合成私密记录"])
                }
            );
        }
        vectors(line, request)
    });
    let token = book.ledger.pair("private-reader", &["recall", "private"])?;
    let models = book.models(json!({"embedding":server.local()}))?;
    for privacy in [false, true] {
        assert_eq!(
            models.command("ann-rebuild", &json!({"private":privacy}))?["indexed"],
            1
        );
    }
    assert_eq!(indexes(&book).len(), 2);
    assert_eq!(
        book.count("SELECT count(DISTINCT space) FROM ann_embeddings")?,
        2
    );
    assert!(
        models
            .vector_ids("not-a-token", &json!({"query":"notebook"}))
            .is_err()
    );
    assert!(
        models
            .vector_ids(
                &token,
                &json!({"query":"notebook","remote_embedding":true,"egress":false})
            )
            .is_err()
    );
    assert!(
        models
            .vector_ids(&token, &json!({"query":"notebook","budget":-1}))
            .is_err()
    );
    assert!(
        models
            .vector_ids(&token, &json!({"query":"password: example"}))
            .is_err()
    );
    assert!(
        models
            .vector_ids(&token, &json!({"query":"password: example","egress":false}))?
            .is_empty()
    );
    assert!(models.vector_ids(&token, &json!({"query":" "}))?.is_empty());
    assert_eq!(server.calls(), 2);
    let local = json!({"query":"notebook","egress":false});
    assert_eq!(
        models.vector_ids(&token, &json!({"query":"notebook"}))?,
        vec![public.clone()]
    );
    assert_eq!(
        models.vector_ids(&book.token, &local)?,
        vec![public.clone()]
    );
    assert_eq!(models.vector_ids(&token, &local)?, vec![public, private]);
    assert!(
        models
            .vector_ids(
                &token,
                &json!({"query":"notebook","exclude_evidence":public_source})
            )?
            .is_empty()
    );
    assert_eq!(server.calls(), 7);
    Ok(())
}

#[test]
fn revoked_reader_is_rechecked_after_the_model_call() -> Result<()> {
    let book = Book::new()?;
    record(&book, "notes", "合成笔记本", 0)?;
    let ledger = book.ledger.clone();
    let server = Server::spawn(move |i, line, request| {
        if i == 1 {
            ledger.pair("fixture", &["capture"]).unwrap();
        }
        vectors(line, request)
    });
    let models = book.models(json!({"embedding":server.local()}))?;
    models.command("ann-rebuild", &json!({}))?;
    let query = json!({"query":"notebook"});
    assert_eq!(
        models.vector_ids(&book.token, &query).unwrap_err().0,
        "permission_denied"
    );
    assert!(models.vector_ids(&book.token, &query).is_err());
    assert_eq!(server.calls(), 2);
    Ok(())
}

#[test]
fn concurrent_purge_interrupts_rebuild_and_cannot_restore_deleted_data() -> Result<()> {
    let book = Book::new()?;
    let (source, _) = record(&book, "notes", "合成笔记本", 0)?;
    let ledger = book.ledger.clone();
    let server = Server::spawn(move |_, line, request| {
        ledger.hide(&source, true).unwrap();
        vectors(line, request)
    });
    let models = book.models(json!({"embedding":server.local()}))?;
    assert_eq!(
        models.command("ann-rebuild", &json!({})).unwrap_err().0,
        "ann_rebuild_interrupted_by_purge"
    );
    assert_eq!(book.count("SELECT count(*) FROM ann_embeddings")?, 0);
    assert!(indexes(&book).is_empty());
    assert_eq!(models.command("ann-rebuild", &json!({}))?["indexed"], 0);
    assert_eq!(server.calls(), 1);
    Ok(())
}

#[test]
fn background_batches_are_bounded_and_manual_rebuild_finishes_remaining_rows() -> Result<()> {
    let book = Book::new()?;
    for i in 0..35 {
        record(&book, &format!("sample{i}"), &format!("第{i}个合成样本"), 0)?;
    }
    let server = Server::spawn(|i, line, request| {
        assert_eq!(request["input"].as_array().unwrap().len(), [16, 16, 3][i]);
        vectors(line, request)
    });
    let models = book.models(json!({"embedding":server.local()}))?;
    models.tick()?;
    models.tick()?;
    assert_eq!(server.calls(), 2);
    assert_eq!(book.count("SELECT count(*) FROM ann_embeddings")?, 32);
    assert_eq!(models.command("ann-rebuild", &json!({}))?["indexed"], 35);
    assert_eq!(server.calls(), 3);
    Ok(())
}

#[test]
fn unreadable_index_or_slow_or_malformed_query_falls_back_to_lexical() -> Result<()> {
    let book = Book::new()?;
    record(&book, "notes", "合成笔记本", 0)?;
    let server = Server::spawn(|i, line, request| {
        if i == 1 {
            return json!({"data":[{"index":0,"embedding":[42]}]});
        }
        if i == 2 {
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        vectors(line, request)
    });
    let mut providers = json!({"embedding":server.local()});
    providers["embedding"]["local"]["query_timeout"] = json!(0.25);
    let models = book.models(providers.clone())?;
    let query = json!({"query":"笔记本"});
    models.command("ann-rebuild", &json!({}))?;
    for _ in 0..2 {
        let ids = models.vector_ids(&book.token, &query)?;
        assert!(ids.is_empty());
        let packet = context(&book.ledger, &book.token, &query, &ids)?;
        assert_eq!(packet["retrieval"], "lexical");
        assert_eq!(packet["memories"].as_array().unwrap().len(), 1);
    }
    let path = indexes(&book).pop().unwrap();
    fs::write(&path, b"incomplete")?;
    assert!(models.vector_ids(&book.token, &query)?.is_empty());
    let models = book.models(providers)?;
    assert!(models.vector_ids(&book.token, &query)?.is_empty());
    assert_eq!(models.command("ann-rebuild", &json!({}))?["indexed"], 1);
    assert_eq!(server.calls(), 3);
    Ok(())
}

#[test]
fn legacy_float32_cache_rebuilds_without_resending_any_memory() -> Result<()> {
    use sha2::{Digest, Sha256};
    let book = Book::new()?;
    let (_, id) = record(&book, "legacy", "升级保留的合成笔记本", 0)?;
    let server = Server::spawn(|_, line, request| {
        assert_eq!(request["input"], json!(["notebook"]));
        vectors(line, request)
    });
    let identity = format!(
        r#"["{}","fixture",false,"{}",0]"#,
        server.url(),
        book.ledger.identity
    );
    let key = format!("ann-{:x}", Sha256::digest(identity.as_bytes()));
    book.ledger.write(|db|{
        db.execute_batch("CREATE TABLE ann_embeddings(
            space TEXT NOT NULL, seq INTEGER NOT NULL REFERENCES memories(seq) ON DELETE CASCADE,
            vector BLOB NOT NULL, PRIMARY KEY(space,seq));")?;
        db.execute("INSERT INTO ann_embeddings SELECT ?,seq,X'0000803F0000000000000000' FROM memories WHERE id=?",
                   [&key,&id])?;
        Ok(())
    })?;
    let path = book.ledger.root.join(format!("{key}.usearch"));
    evernook_storage::write_private(&path, b"unverified old index")?;
    let models = book.models(json!({"embedding":server.local()}))?;
    let query = json!({"query":"notebook"});
    assert!(models.vector_ids(&book.token, &query)?.is_empty());
    models.tick()?;
    assert_eq!(server.calls(), 0);
    assert_eq!(indexes(&book), vec![path]);
    assert_eq!(models.vector_ids(&book.token, &query)?, vec![id]);
    assert_eq!(server.calls(), 1);
    Ok(())
}

#[test]
fn warm_index_does_not_outlive_its_published_snapshot() -> Result<()> {
    let book = Book::new()?;
    let (_, id) = record(&book, "notes", "合成笔记本", 0)?;
    let server = Server::spawn(|_, line, request| vectors(line, request));
    let models = book.models(json!({"embedding":server.local()}))?;
    let query = json!({"query":"notebook"});
    models.command("ann-rebuild", &json!({}))?;
    book.sql("UPDATE ann_snapshots SET digest=zeroblob(32)")?;
    assert!(models.vector_ids(&book.token, &query)?.is_empty());
    assert_eq!(server.calls(), 1);
    models.command("ann-rebuild", &json!({}))?;
    assert_eq!(models.vector_ids(&book.token, &query)?, vec![id]);
    assert_eq!(server.calls(), 2);
    Ok(())
}

#[test]
fn lexical_only_context_checks_access_and_filters_the_same_way_as_combined_recall() -> Result<()> {
    let book = Book::new()?;
    record(&book, "ordinary", "合成小桥编号 BR-641", 0)?;
    record(&book, "private", "合成小桥编号 PR-817", 1)?;
    let token = book.ledger.pair("lexical-only", &["recall"])?;
    let providers = evernook_models::Models::new(&book.ledger, None)?;
    let query = json!({"query":"合成小桥编号","deep":true});
    let packet = providers.context(&token, &query)?;
    assert!(packet.to_string().contains("BR-641"));
    assert!(!packet.to_string().contains("PR-817"));
    assert_eq!(
        providers
            .context(&token, &json!({"query":"password=sample"}))
            .unwrap_err()
            .0,
        "unsafe_query"
    );
    book.ledger.pair("lexical-only", &["recall"])?;
    assert_eq!(
        providers.context(&token, &query).unwrap_err().0,
        "permission_denied"
    );
    Ok(())
}

#[test]
fn valid_topic_keeps_vector_only_matches_while_invalid_topics_never_dispatch() -> Result<()> {
    let book = Book::new()?;
    let publish = |slot: &str, text: &str, topic: &str| -> Result<String> {
        let source = book.capture(slot, text, 0)?;
        book.ledger.write(|db| {
            propose(
                db,
                &json!({
                    "kind":"episode","slot":slot,"text":text,"topic":topic,"materialize":true,
                    "refs":[{"id":source,"start":0,"end":text.chars().count(),"quote":text}]
                }),
            )
        })
    };
    let first = publish("first", "Check the map", "工作项目")?;
    let newer = publish("newer", "Check the notebook", "工作项目")?;
    let other = publish("outside", "Check the plan", "日常生活")?;
    let server = Server::spawn(|_, line, request| vectors(line, request));
    let models = book.models(json!({"embedding":server.local()}))?;
    models.command("ann-rebuild", &json!({}))?;
    let bad = json!({"query":"？","topic":"无效主题"});
    assert_eq!(
        models.context(&book.token, &bad).unwrap_err().0,
        "invalid_topic"
    );
    assert_eq!(server.calls(), 1);
    let request = json!({"query":"？","topic":"工作项目"});
    let packet = models.context(&book.token, &request)?;
    assert_eq!(packet["retrieval"], "hybrid");
    assert_eq!(packet["memories"].as_array().unwrap().len(), 2);
    assert_eq!(packet["memories"][0]["id"], first);
    assert_eq!(packet["memories"][1]["id"], newer);
    assert!(!packet.to_string().contains(&other));
    assert_eq!(server.calls(), 2);
    Ok(())
}

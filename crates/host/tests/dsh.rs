use evernook_host::{Client, run_turn, serve, turn_prompt};
use evernook_storage::Ledger;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};

#[test]
fn current_only_excludes_superseded_plans_without_removing_their_history() {
    let bundle = json!({"memories":[{"kind":"fact","action":"change","text":"改在西门","sources":[]},
        {"kind":"episode","text":"原定东门","sources":[]}],
        "evidence":[{"role":"user","id":"verbatim","text":"东门集合"}]});
    let prompt = turn_prompt("请只列当前集合地点", &bundle);
    assert!(prompt.contains(
        "only the deliverable, omit introductions, alternatives, and additional suggestions"
    ));
    let current: Value = serde_json::from_str(prompt.split_once('\n').unwrap().1).unwrap();
    assert_eq!(current["memory"]["memories"][0]["text"], "改在西门");
    assert!(!prompt.contains("东门"));
    let history = turn_prompt("请只列当前集合地点的历史原文", &bundle);
    assert!(history.contains("东门集合") && !history.contains("verbatim"));
}

#[test]
fn previous_meeting_uses_the_question_once_and_replays_only_the_committed_answer() {
    use std::sync::{Arc, atomic::AtomicUsize};
    for (question, quotes, withdraw) in [
        ("原来的集合地点是哪里？", false, false),
        ("换地方前我们在哪儿见面？请引用原句。", true, false),
        ("原来的集合地点是哪里？", false, true),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let ledger = Ledger::create(tmp.path().join("book")).unwrap();
        let token = ledger.pair("buffered", &["capture", "recall"]).unwrap();
        let mut last = None;
        for (id, summary, text) in [
            ("old", "见面地点在风车广场。", "见面地点原定在风车广场。"),
            ("new", "见面地点改到书画馆。", "见面地点现在改到书画馆。"),
        ] {
            let receipt = ledger
                .capture(
                    &token,
                    &json!({"session":"setup","role":"user","text":text,"source":id}),
                )
                .unwrap();
            let mut args = json!({"kind":"fact","slot":"outing","text":summary,"review_required":true,
               "refs":[{"id":receipt["id"],"quote":text,"start":0,"end":text.chars().count()}]});
            if last.is_some() {
                args["target"] = json!(last);
                args["action"] = json!("change");
            }
            let key = ledger
                .write(|db| evernook_memory::propose(db, &args))
                .unwrap();
            evernook_memory::owner(&ledger, "owner_decide", &json!({"id":key,"accept":true}))
                .unwrap();
            last = Some(key);
        }
        let service = ledger.clone();
        let count = Arc::new(AtomicUsize::new(0));
        let calls = count.clone();
        let server = serve(&ledger, 0, move |token, op, args| match op {
            "session.end" => Ok(Value::Null),
            "context" | "read_fact" => {
                if op == "read_fact" {
                    assert_eq!(args["previous_for"], question);
                    assert_eq!(args["previous"], true);
                    assert_eq!(args["include_quotes"], quotes);
                    assert!(args["exclude_evidence"].is_string());
                    calls.fetch_add(1, Ordering::SeqCst);
                    if withdraw {
                        let source = service.rpc(
                            token,
                            "capture.receipt",
                            &json!({"session":"setup","source":"new"}),
                        )?;
                        service.hide(source["id"].as_str().unwrap(), false)?;
                    }
                }
                evernook_memory::rpc(&service, token, op, args)
            }
            _ => service.rpc(token, op, args),
        })
        .unwrap();
        let client = Client::new(server.port(), &token).unwrap();
        run_turn(
            &client,
            "q",
            "1",
            question,
            |prompt| {
                assert_eq!(prompt.matches(question).count(), 1);
                let data: Value = serde_json::from_str(prompt.split_once('\n').unwrap().1).unwrap();
                if withdraw {
                    assert!(!prompt.contains("书画馆") && !prompt.contains("风车广场"));
                    return Ok("需要核对。".into());
                }
                let rows = data["memory"]["memories"].as_array().unwrap();
                assert!(
                    rows.iter()
                        .any(|v| v["text"] == "见面地点在风车广场。" && v["historical"] == true)
                );
                assert!(
                    rows.iter()
                        .any(|v| v["text"] == "见面地点改到书画馆。" && v["historical"] != true)
                );
                assert_eq!(prompt.contains("见面地点原定在风车广场。"), quotes);
                Ok("当时是风车广场。".into())
            },
            true,
            None,
        )
        .unwrap();
        let replay = run_turn(&client, "q", "1", question, |_| panic!(), true, None).unwrap();
        assert_eq!(replay["replayed"], true);
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn question_is_excluded_on_retry_and_answer_is_never_repeated_after_commit() {
    let tmp = tempfile::tempdir().unwrap();
    let ledger = Ledger::create(tmp.path().join("root")).unwrap();
    let token = ledger.pair("dsh", &["capture", "recall"]).unwrap();
    let service = ledger.clone();
    let fail = AtomicBool::new(true);
    let server=serve(&ledger,0,move|token,op,args|{
        match op {
            "session.end" if fail.swap(false,Ordering::SeqCst)=>Err("service_unavailable".into()),
            "session.end"=>Ok(Value::Null),
            "context"=>{
                let user=service.rpc(token,"capture.receipt",&json!({"session":"current","source":"1:user"}))?;
                if args!=&json!({"query":"合成问题","budget":8192,"egress":true,"exclude_evidence":user["id"]}){
                    return Err("unexpected_context".into());
                }
                Ok(json!({"evidence":[{"role":"user","id":"earlier","text":"合成线索"}]}))
            }
            _=>service.rpc(token,op,args),
        }
    }).unwrap();
    let client = Client::new(server.port(), &token).unwrap();
    let question = "合成问题";
    let first = run_turn(
        &client,
        "current",
        "1",
        question,
        |_| Err("dsh_turn_failed".into()),
        true,
        None,
    );
    assert_eq!(first.unwrap_err().0, "dsh_turn_failed");
    let second = run_turn(
        &client,
        "current",
        "1",
        question,
        |prompt| {
            assert!(prompt.contains("合成线索") && !prompt.contains("earlier"));
            assert_eq!(prompt.matches(question).count(), 1);
            Ok("合成答复".into())
        },
        true,
        None,
    );
    assert_eq!(second.unwrap_err().0, "service_unavailable");
    let replay = |question: &str| {
        run_turn(
            &client,
            "current",
            "1",
            question,
            |_| panic!("unexpected generation"),
            true,
            None,
        )
    };
    let saved = replay(question).unwrap();
    assert_eq!(saved["replayed"], true);
    assert_eq!(saved["text"], "合成答复");
    assert_eq!(replay("合成改写").unwrap_err().0, "source_conflict");
    assert_eq!(
        replay("api key: synthetic").unwrap_err().0,
        "unsafe_model_input"
    );
    ledger
        .hide(saved["assistant_id"].as_str().unwrap(), false)
        .unwrap();
    assert_eq!(replay(question).unwrap_err().0, "not_found");
    let answer = run_turn(
        &client,
        "current",
        "2",
        question,
        |_| Ok("api key: synthetic".into()),
        false,
        None,
    );
    assert_eq!(answer.unwrap_err().0, "unsafe_model_input");
    assert!(
        client
            .call(
                "capture.receipt",
                &json!({"session":"current","source":"2:assistant"})
            )
            .unwrap()
            .is_null()
    );
}

#[test]
fn missing_headless_entry_fails_before_model_configuration_is_consulted() {
    let tmp = tempfile::tempdir().unwrap();
    let result = evernook_host::run_headless(
        &tmp.path().join("absent.mjs"),
        "synthetic",
        std::time::Duration::from_secs(1),
    );
    assert_eq!(result.err().unwrap().0, "dsh_entry_unavailable");
}

#[test]
fn clean_headless_environment_exposes_no_pairing_or_model_credentials() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("isolated");
    evernook_storage::provision_private_directory(&root).unwrap();
    let entry = std::env::current_exe().unwrap();
    let command = evernook_host::dsh_command(&entry, &root).unwrap();
    let vars: std::collections::HashMap<_, _> = command
        .get_envs()
        .map(|(name, value)| (name.to_string_lossy().to_ascii_uppercase(), value.unwrap()))
        .collect();
    assert!(!vars.contains_key("DEEPSEEK_API_KEY"));
    assert!(!vars.contains_key("EVERNOOK_TOKEN"));
    assert!(!vars.contains_key("NODE_OPTIONS"));
    for name in [
        "HOME",
        "APPDATA",
        "USERPROFILE",
        "LOCALAPPDATA",
        "TMP",
        "TEMP",
        "TMPDIR",
    ] {
        assert_eq!(vars[name], root.as_os_str());
    }
    assert_eq!(vars["DSH_HOME"], root.join("dsh-home").as_os_str());
    assert_eq!(command.get_current_dir(), Some(root.as_path()));
}

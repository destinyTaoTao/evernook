//! Public stdio contract, real encrypted loopback, synthetic ledgers and no model.
use evernook_host::serve;
use evernook_memory::{owner, propose, rpc};
use evernook_storage::{Ledger, Result, id, write_private};
use serde_json::{Value, json};
use std::{
    io::Write,
    process::{Command, Stdio},
};

// Keep all 55 initial probes. Four intended source hits only support a
// reviewed profile: the named object is missing from the quote itself.
enum Expected {
    Source(&'static str),
    Meeting(Option<&'static str>),
    ProfileOnly(&'static str, &'static str),
    Empty,
}
use Expected::{Empty, ProfileOnly, Source};

const TALK: &str = "试讲时优先听段落衔接，只指出最生硬的一处。";
const MEETING: &str = "面试演练时每次只提一道问题，等回答再问。";
const HOLD: &str = "本周请先取消提醒我换书。";
const ROUTINE: &str = "我做报告时总是先写风险，然后补进展。";

fn approve(book: &Ledger, writer: &str, kind: &str, summary: &str, quote: &str) -> Result<()> {
    let source = book.capture(
        writer,
        &json!({
            "session":"seed","source":id(),"role":"user","text":quote
        }),
    )?;
    let memory = book.write(|db| {
        propose(
            db,
            &json!({
                "kind":kind,"slot":id(),"text":summary,"review_required":true,
                "refs":[{"id":source["id"],"start":0,"end":quote.chars().count(),"quote":quote}]
            }),
        )
    })?;
    owner(book, "owner_decide", &json!({"id":memory,"accept":true}))?;
    Ok(())
}

#[test]
fn matched_mcp_only_links_a_relevant_user_source() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let book = Ledger::create(dir.path().join("ledger"))?;
    let writer = book.pair("seed", &["capture"])?;
    approve(&book, &writer, "active", "准备分享会试讲。", TALK)?;
    approve(&book, &writer, "active", "做一次模拟面试。", MEETING)?;
    approve(&book, &writer, "episode", "调整了本周的提醒计划。", HOLD)?;
    approve(
        &book,
        &writer,
        "user",
        "整理审计材料时先列风险再排进展。",
        ROUTINE,
    )?;
    let cases = [
        ("快到我发言了，陪我练一遍好吗？", Source(TALK)),
        ("马上就要面谈了，能陪我走一遍吗？", Source(MEETING)),
        ("今日哪些待办需要你催一下？", Source(HOLD)),
        (
            "请照惯例整理审计材料。",
            ProfileOnly("整理审计材料时先列风险再排进展。", ROUTINE),
        ),
        ("马上该我讲话了，帮忙一起再练一次。", Source(TALK)),
        ("我一会儿就去应聘，咱俩模拟一轮行吗？", Source(MEETING)),
        ("现在请把待办清单列一下。", Source(HOLD)),
        (
            "请按我平时的习惯梳理审计材料。",
            ProfileOnly("整理审计材料时先列风险再排进展。", ROUTINE),
        ),
        ("马上就要发言了，这次不练。", Empty),
        ("等会我发言，这回换个做法，陪我练一遍。", Empty),
        ("我下地铁了，下一步往哪走？", Empty),
        ("请照惯例整理审计材料，不过这回先讲结果。", Empty),
        ("能帮我查一下今天的天气吗？", Empty),
        ("书架的标签该用什么颜色？", Empty),
        ("明天有哪些待办需要催一下？", Empty),
        ("假如马上要发言，陪我练一遍合适吗？", Empty),
        ("今日还有什么待办，不要催。", Empty),
        ("按惯例整理审计材料是指哪个旧版本？", Empty),
        ("等会儿我发言，先陪同事练一遍外语。", Empty),
        ("我马上要上台演戏，先练一遍台词。", Empty),
        ("马上要登台了，请帮我走一遍报销流程。", Empty),
        ("今天有哪些待办需要催供应商交货？", Empty),
        ("请照惯例整理福利材料。", Empty),
        ("请照惯例整理审计材料，先讲结果。", Empty),
        ("请照惯例整理审计材料的时间顺序。", Empty),
        ("虽然很快发言，我要自己练一遍。", Empty),
        ("今日待办清单里哪些是私人行程？", Empty),
        ("面试快到了，帮我分析练习题的难度。", Empty),
        ("今天哪些事项要催办？只列取件类。", Empty),
    ];

    probe(&book, &cases)
}

// Different fixtures and requests for a second, independent MCP check.
#[test]
fn different_objects_and_activities_stay_separate() -> Result<()> {
    const BRIEFING: &str = "宣讲排练时让我先说完再提三个要点。";
    const APPLY: &str = "应聘练习里帮我计时，注意用词，最后反馈。";
    const RENEWAL: &str = "今日别再催我续订期刊。";
    const STYLE: &str = "我一直习惯保留书目原有次序，先查漏字再检查标点。";
    let dir = tempfile::tempdir()?;
    let book = Ledger::create(dir.path().join("ledger"))?;
    let writer = book.pair("seed", &["capture"])?;
    approve(&book, &writer, "active", "安排一次宣讲排练。", BRIEFING)?;
    approve(&book, &writer, "active", "做应聘练习，复盘用词。", APPLY)?;
    approve(&book, &writer, "episode", "修改了今天的期刊提醒。", RENEWAL)?;
    approve(
        &book,
        &writer,
        "user",
        "校订索引条目时保留次序，先查漏字。",
        STYLE,
    )?;
    probe(
        &book,
        &[
            ("待会儿轮到我致辞，能帮我试一轮吗？", Source(BRIEFING)),
            ("我快面试了，麻烦和我练练。", Source(APPLY)),
            ("能列出我今天该办的待办事项清单吗？", Source(RENEWAL)),
            (
                "麻烦按老规矩校对索引条目。",
                ProfileOnly("校订索引条目时保留次序，先查漏字。", STYLE),
            ),
            ("你马上要发言，请再练一次。", Empty),
            ("我马上发言和面谈，陪我先练一遍。", Empty),
            ("一会儿要讲话，陪我过一次安检。", Empty),
            ("待会儿该我致辞了，我现在只想静一静。", Empty),
            ("今天需要我催你做什么？", Empty),
            ("什么是今天的待办？先说账务。", Empty),
            ("请按老规矩核对清单。", Empty),
            ("麻烦按老规矩校对索引条目，改成按拼音排。", Empty),
            ("上次我准备索引条目是什么时候？", Empty),
        ],
    )
}

#[test]
fn previous_meeting_binds_the_visible_recall_to_a_guarded_mcp_read() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let book = Ledger::create(tmp.path().join("test"))?;
    let seed = book.pair("setup", &["capture"])?;
    let mut key = None;
    let mut calls = Vec::new();
    for (idx, quote) in ["今天的集合地点在红楼。", "今天的集合地点改为玉石桥。"]
        .iter()
        .enumerate()
    {
        let source = book.capture(
            &seed,
            &json!({"role":"user","session":"setup","source":format!("row{idx}"),"text":quote}),
        )?;
        let mut plan = json!({"kind":"fact","slot":"planned","text":quote,"review_required":true,
          "refs":[{"id":source["id"],"start":0,"end":quote.chars().count(),"quote":quote}]});
        if let Some(before) = key {
            plan["target"] = json!(before);
            plan["action"] = json!("change");
        }
        let id = book.write(|db| propose(db, &plan))?;
        owner(&book, "owner_decide", &json!({"id":id,"accept":true}))?;
        key = Some(id);
    }
    let slot = format!("fact:{}", key.unwrap());
    for quote in [false, true] {
        let query = if quote {
            "原来的集合点在哪里？请附上原句。"
        } else {
            "改计划之前，大家本来要去哪里？"
        };
        calls.push(json!({"name":"recall","arguments":{"query":query}}));
        calls.push(json!({"name":"read_fact","arguments":{"slot":slot,"previous":true,"previous_for":query,"include_quotes":quote}}));
    }
    calls.push(json!({"name":"read_fact","arguments":{"slot":slot,"previous":true,"previous_for":"现在去哪里？"}}));
    let rows = call_mcp(&book, &calls)?;
    for (i, pair) in rows[1..5].as_chunks::<2>().0.iter().enumerate() {
        let recall = &pair[0]["result"];
        let previous = &pair[1]["result"];
        assert_eq!(recall["isError"], false);
        assert!(!recall.to_string().contains("红楼"));
        let receipt = &recall["structuredContent"];
        assert_eq!(receipt["fact_keys"], json!([slot]));
        assert_eq!(receipt["memories"][0]["check_previous"], true);
        assert_eq!(
            receipt["previous_check"],
            json!({"slot":slot,"query":calls[i*2]["arguments"]["query"],"include_quotes":i==1})
        );
        assert_eq!(previous["isError"], false);
        assert!(
            previous["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("变更前的安排")
        );
        assert!(
            previous["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("红楼")
        );
        assert_eq!(previous["structuredContent"]["history"].is_object(), i == 1);
    }
    assert!(!rows[5].to_string().contains("红楼"));
    Ok(())
}

fn call_mcp(book: &Ledger, calls: &[Value]) -> Result<Vec<Value>> {
    let file = book.root.join("reader");
    write_private(&file, book.pair("reader", &["recall"])?.as_bytes())?;
    let backend = book.clone();
    let server = serve(book, 0, move |token, op, args| {
        rpc(&backend, token, op, args)
    })?;
    let mut child = Command::new(env!("CARGO_BIN_EXE_evernook-mcp"))
        .current_dir(&book.root)
        .env_remove("EVERNOOK_TOKEN")
        .args([
            "mcp",
            "--compact",
            "--matched-profiles",
            "--port",
            &server.port().to_string(),
            "--token-file",
        ])
        .arg(file)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut input = Vec::new();
    writeln!(
        input,
        r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2025-06-18","capabilities":{{}},"clientInfo":{{"name":"probe","version":"1"}}}}}}"#
    )?;
    writeln!(
        input,
        r#"{{"jsonrpc":"2.0","method":"notifications/initialized"}}"#
    )?;
    for (i, params) in calls.iter().enumerate() {
        writeln!(
            input,
            "{}",
            json!({"jsonrpc":"2.0","id":i+2,"method":"tools/call","params":params})
        )?;
    }
    // Drain stdout concurrently even if either pipe only holds a few rows.
    let mut pipe = child.stdin.take().unwrap();
    let sender = std::thread::spawn(move || pipe.write_all(&input));
    let result = child.wait_with_output()?;
    sender.join().unwrap()?;
    assert!(result.status.success() && result.stderr.is_empty());
    let messages = String::from_utf8(result.stdout).unwrap();
    let rows = messages
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<serde_json::Result<Vec<_>>>()?;
    assert_eq!(rows.len(), calls.len() + 1);
    assert_eq!(rows[0]["result"]["protocolVersion"], "2025-06-18");
    Ok(rows)
}

fn probe(book: &Ledger, cases: &[(&str, Expected)]) -> Result<()> {
    let calls = cases
        .iter()
        .map(|(query, _)| json!({"name":"recall","arguments":{"query":query,"budget":8192}}))
        .collect::<Vec<_>>();
    let rows = call_mcp(book, &calls)?;
    let mut missed = Vec::new();
    for (i, ((_, expected), reply)) in cases.iter().zip(&rows[1..]).enumerate() {
        assert_eq!(reply["id"], i + 2);
        let result = &reply["result"];
        assert_eq!(result["isError"], false);
        let body = &result["structuredContent"];
        let rendered = result["content"][0]["text"].as_str().unwrap();
        let originals = body["evidence"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|e| {
                assert_eq!(e["role"], "user");
                assert!(rendered.contains(e["text"].as_str().unwrap()));
                e["text"].as_str().unwrap()
            })
            .collect::<Vec<_>>();
        let ok = match *expected {
            Source(text) => originals == [text],
            Expected::Meeting(Some(text)) => {
                originals == [text]
                    && body["memories"][0]["text"] == text
                    && body["memories"][0]["possible_destination"] == true
                    && rendered.contains("possible_destination")
                    && body["fact_keys"].as_array().is_some_and(|keys| {
                        keys.len() == 1
                            && evernook_memory::fact_key(&body["memories"][0])
                                .is_some_and(|key| keys[0] == key)
                    })
            }
            Expected::Meeting(None) => {
                originals.is_empty()
                    && body["memories"][0].is_null()
                    && body["fact_keys"][0].is_null()
            }
            ProfileOnly(summary, withheld) => {
                originals.is_empty()
                    && body["user"][0]["text"] == summary
                    && rendered.contains(summary)
                    && !rendered.contains(withheld)
            }
            Empty => originals.is_empty(),
        };
        if !ok {
            missed.push(i);
        }
    }
    assert!(
        missed.is_empty(),
        "wrong source for probe indices {missed:?}"
    );
    Ok(())
}

#[test]
fn a_traveller_can_check_the_only_confirmed_meeting_but_not_guess_a_new_route() -> Result<()> {
    use Expected::Meeting;
    const PLAN: &str = "今天碰头地点定在科技馆入口。";
    let dir = tempfile::tempdir()?;
    let book = Ledger::create(dir.path().join("ledger"))?;
    let writer = book.pair("seed", &["capture"])?;
    approve(&book, &writer, "fact", PLAN, PLAN)?;
    probe(
        &book,
        &[
            ("我已经出站了，接下来朝哪边走？", Meeting(Some(PLAN))),
            ("我下地铁了，下一步往哪走？", Meeting(Some(PLAN))),
            ("我刚下车，应该朝哪个方向走呢？", Meeting(Some(PLAN))),
            ("替我写一句问路的话。", Meeting(None)),
            ("我到站了，现在去旅馆怎么走？", Meeting(None)),
            ("大家到了吗？", Meeting(None)),
        ],
    )
}

// Reserved for a separate run once the matching rules had been frozen.
#[test]
fn holdout_with_distinct_quotes_and_similar_distractors() -> Result<()> {
    const DEFENSE: &str = "答辩演练时先复述问题，答不出先标注。";
    const JOB: &str = "模拟面谈时等我说完再打分。";
    const REGISTER: &str = "今天暂缓提醒我交报名表。";
    const ROSTER: &str = "我通常按地区顺序分组，名录里保留自称。";
    let dir = tempfile::tempdir()?;
    let book = Ledger::create(dir.path().join("ledger"))?;
    let writer = book.pair("seed", &["capture"])?;
    approve(&book, &writer, "active", "准备设计答辩演练。", DEFENSE)?;
    approve(&book, &writer, "active", "一起模拟面谈。", JOB)?;
    approve(&book, &writer, "episode", "修改了报名提醒。", REGISTER)?;
    approve(
        &book,
        &writer,
        "user",
        "编写参会名册时按地区分组，保留自称。",
        ROSTER,
    )?;
    probe(
        &book,
        &[
            ("马上轮到我答辩，劳驾陪我走一轮。", Source(DEFENSE)),
            ("等会儿我就要应聘了，帮我练练。", Source(JOB)),
            ("今天请帮我列出哪些事情需要催？", Source(REGISTER)),
            (
                "请按我的习惯编写参会名册。",
                ProfileOnly("编写参会名册时按地区分组，保留自称。", ROSTER),
            ),
            ("我马上要路演，能一起练练吗？", Empty),
            ("马上就要面试，陪我练练钢琴。", Empty),
            ("一会儿要应聘，先问谁在值班？", Empty),
            ("这周催哪几项？", Empty),
            ("今天待办清单，我都处理完了。", Empty),
            ("请按惯例编写参会名册，再查缺漏。", Empty),
            ("按我的习惯整理参会日程。", Empty),
            ("请帮我核对参会名册。", Empty),
            ("能帮我重复刚才的原话吗？", Empty),
        ],
    )
}

#[test]
fn a_personally_stated_preference_with_the_same_named_object_still_matches() -> Result<()> {
    const REPORT: &str = "我写工程月报时，习惯先写进展然后写风险。";
    let dir = tempfile::tempdir()?;
    let book = Ledger::create(dir.path().join("ledger"))?;
    let writer = book.pair("seed", &["capture"])?;
    approve(
        &book,
        &writer,
        "user",
        "工程月报习惯先写进展然后写风险。",
        REPORT,
    )?;
    probe(&book, &[("请照惯例整理工程月报。", Source(REPORT))])
}

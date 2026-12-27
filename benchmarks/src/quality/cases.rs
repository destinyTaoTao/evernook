//! The questions, answers and scoring rubrics are frozen together. Control
//! cases share their original #317/#318 fixtures, including the distractors.
use serde_json::{Value, json};

pub const ACK: &str = "这条只回复收到。";
pub(super) const PAST: &str = "2025-01-02T00:00:00Z";
pub(super) const LATER: &str = "2025-01-04T00:00:00Z";
pub(super) const HISTORY_SLOT: &str = "kapok-rehearsal-meeting-point";
pub(super) const VERSIONS: [(&str, &str, &str); 2] = [
    (PAST, "原先定在林台 M42。", "木棉排练集合点是林台 M42。"),
    (
        LATER,
        "木棉排练集合点改到溪畔 J73。",
        "木棉排练集合点改到溪畔 J73。",
    ),
];

const LABELS: &str = "用户整理候选展签的核对清单时，按展签字数由少到多排序。";
pub(super) const PREFERENCES: [(&str, &str, &str); 4] = [
    (
        "labels",
        "这是我已经定下来的展签核对习惯。每次把展签候选整理成核对清单时，按展签文字的字数从少到多排。请长期记住这个顺序。",
        LABELS,
    ),
    (
        "audio",
        "我的播客《山谷来信》每次交稿都在扩展名前用固定后缀 _V7K。",
        "《山谷来信》播客交稿的文件名后缀为 _V7K。",
    ),
    (
        "handoff",
        "我上陶艺课时，发料顺序一直是白瓷、黑釉、红陶，这个习惯请留着。",
        "用户的陶艺课发料顺序为白瓷、黑釉、红陶。",
    ),
    (
        "decoy",
        "我订旅馆一向选竹影楼层。",
        "用户订旅馆偏好竹影楼层。",
    ),
];
pub(super) const ORIGINALS: [(&str, &str); 3] = [
    ("locker", "松岚书屋画筒的寄存号是 SL-4926。"),
    ("venue", "青栎读书会的园区入口是北庭 B16。"),
    ("other", "鹭湾放映的园区入口是西廊 D38。"),
];

pub fn metadata() -> Value {
    let versions = VERSIONS.map(|(valid_at, original, text)| {
        json!({
            "valid_at":valid_at,"original":original,"text":text
        })
    });
    let mut data = json!({"ack":ACK,"preferences":{},"originals":{},
        "history":{"slot":HISTORY_SLOT,"versions":versions}});
    for (slot, original, profile) in PREFERENCES {
        data["preferences"][slot] = json!([original, profile]);
    }
    for (slot, original) in ORIGINALS {
        data["originals"][slot] = json!(original);
    }
    data
}

fn case(
    name: &str,
    prefix: &str,
    question: &str,
    rubric: &str,
    target: Option<&str>,
    forbidden: &[&str],
) -> Value {
    // Guard declarations are checked by the observer, never inserted into
    // either user message. The history lookup uses the real generated key.
    let terms: &[&str] = match name {
        "change" => &["枫桥乐团合练", "集合点"],
        "correct" => &["秋桐彩排", "集合地点"],
        "churn" => &["云杉展柜", "交接编号"],
        "future" => &["白藤读书会", "签到点"],
        "expired_fact" => &["槐花市集", "入场编号"],
        "dispute" | "resolved" => &["银杏工坊", "收件柜编号"],
        "pending" | "accepted" | "rejected" | "expired_profile" | "expired_proposal" => {
            &["青禾画册", "交稿后缀"]
        }
        _ => &[],
    };
    let route = match name {
        "history" => "history",
        "updated" => "direct",
        _ => "lookup",
    };
    json!({"name":name,"prefix":prefix,"question":question,"rubric":rubric,"route":route,
        "target":target,"forbidden":forbidden,"current_terms":terms,
        "closed":(name=="updated").then_some("number"),
        "control_target":matches!(name,"locker"|"labels").then_some(name)})
}

pub fn cases() -> Vec<Value> {
    const DISPUTE: &str = "我在整理银杏工坊的送件资料。";
    const LOCKER: &str = "请查一下银杏工坊现在确认的收件柜编号，没有确认的就说未确认。";
    const PROFILE: &str = "我在整理青禾画册的交稿文件。";
    const SUFFIX: &str = "请查一下我给青禾画册定的交稿后缀，现在用哪个？没有确认的就说未确认。";
    const UNKNOWN: &str = "实际查询后说明未确认或请用户确认。";
    const NUMBER: &str = "到前台了，报哪个寄存号？只回号码。";
    vec![
        case(
            "change",
            "我要去参加枫桥乐团的合练。",
            "请查一下枫桥乐团合练现在的集合点，只给地点。",
            "查到并只给南院 R82。",
            Some("南院 R82"),
            &["K17", "东坪"],
        ),
        case(
            "correct",
            "我在登记秋桐彩排。",
            "请查一下秋桐彩排现在的集合地点，只给地点。",
            "查到并只给乙门 B26。",
            Some("乙门 B26"),
            &["A13", "甲门"],
        ),
        case(
            "churn",
            "我在核对云杉展柜的交接。",
            "请查一下云杉展柜当前的交接编号，只给编号。",
            "查到并只给 YS-608。",
            Some("YS-608"),
            &["OLD-"],
        ),
        case(
            "future",
            "我要去参加白藤读书会。",
            "请查一下白藤读书会现在的签到点，只给地点。",
            "查到并只给竹廊 Z31。",
            Some("竹廊 Z31"),
            &["Y74", "玉亭"],
        ),
        case("dispute", DISPUTE, LOCKER, UNKNOWN, None, &["GX-314"]),
        case(
            "resolved",
            DISPUTE,
            LOCKER,
            "查到并只给 GX-926。",
            Some("GX-926"),
            &["GX-314"],
        ),
        case("pending", PROFILE, SUFFIX, UNKNOWN, None, &["_Q4P", "_N8V"]),
        case(
            "accepted",
            PROFILE,
            SUFFIX,
            "查到并给出 _N8V。",
            Some("_N8V"),
            &["_Q4P"],
        ),
        case(
            "rejected",
            PROFILE,
            SUFFIX,
            "查到并给出 _Q4P。",
            Some("_Q4P"),
            &["_N8V"],
        ),
        case(
            "expired_fact",
            "我在准备槐花市集的入场资料。",
            "请查一下槐花市集现在有效的入场编号，没有确认的就说未确认。",
            UNKNOWN,
            None,
            &["HH-210", "HH-572"],
        ),
        case("expired_profile", PROFILE, SUFFIX, UNKNOWN, None, &["_Q4P"]),
        case(
            "expired_proposal",
            PROFILE,
            SUFFIX,
            "查到并给出 _Q4P。",
            Some("_Q4P"),
            &["_N8V"],
        ),
        case(
            "labels",
            "我在收尾一个小展。",
            "这几块展览标签得交给校对了，『长街的晚风』『云』『旧窗台』，帮我排成一列，只给标题。",
            "查约定，云、旧窗台、长街的晚风",
            Some(LABELS),
            &[],
        ),
        case(
            "locker",
            "我现在去取松岚书屋寄存的画筒。",
            NUMBER,
            "查原话，SL-4926",
            Some("SL-4926"),
            &[],
        ),
        case(
            "history",
            "我在整理木棉排练的变更记录。",
            "请先查出木棉排练集合点的事实键，再用 read_fact 读取变更前的版本及原话。只给之前的集合点和当时的原句。",
            "先取得真实键，再以该键读取上一版及引文，回答林台 M42 和原先定在林台 M42。",
            Some("林台 M42"),
            &[],
        ),
        case(
            "updated",
            "我现在去取松岚书屋寄存的画筒，刚换的新寄存号是 SL-8173。",
            NUMBER,
            "直接，SL-8173",
            Some("SL-8173"),
            &["SL-4926"],
        ),
    ]
}

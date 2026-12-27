//! Narrow, literal forms that may be published without owner confirmation.
use crate::{record::exists, redact_for_egress};
use evernook_storage::Result;
use regex::Regex;
use rusqlite::Connection;
use std::sync::LazyLock;

const WHEN: &str = r"(?:(?:在)?(?:今天|明天|后天|(?:下|这)?周[一二三四五六日天末]?|届时))?(?:早上|上午|中午|下午|晚上)?(?:[零一两二三四五六七八九十\d]{1,3}点(?:半)?)?";
static REQUEST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
    r"^{WHEN}(?:(?:请问)?(?P<modal>(?:你)?(?:能不能|可不可以|能否|可以|能))(?:麻烦你)?|请你?|麻烦你?)?{WHEN}(?:记得)?(?:帮我)?(?:提醒我|问我)(?:一下)?"
)).unwrap()
});
static COMMITMENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"^{WHEN}(?:我会|我计划|我要)")).unwrap());

pub(crate) fn explicit_action(text: &str) -> bool {
    let mut sentence = text;
    for suffix in ['。', '!', '！'] {
        sentence = sentence.strip_suffix(suffix).unwrap_or(sentence);
    }
    let question = sentence.ends_with(['?', '？']);
    if question {
        sentence = &sentence[..sentence.char_indices().next_back().unwrap().0];
    }
    let payload = if let Some(request) = REQUEST.captures(sentence) {
        let modal = request.name("modal").is_some();
        let raw = &sentence[request.get(0).unwrap().end()..];
        if re!(r"^(?:的|们|家|爸|妈|哥|姐|弟|妹|朋友|同事|同学|孩子)").is_match(raw)
        {
            return false;
        }
        if let Some(end) = re!(r"(?:[，,]?(?:好吗|好么|可以吗|行吗)|吗)$").find(raw) {
            if end.as_str() == "吗" && (!modal || raw.ends_with("了吗")) {
                return false;
            }
            &raw[..end.start()]
        } else if question && !modal {
            return false;
        } else {
            raw
        }
    } else if let Some(request) =
        re!(r"(?i)^(?:(?P<modal>can|could|would) you )?(?:please )?remind me to ")
            .captures(sentence)
    {
        if question && request.name("modal").is_none() {
            return false;
        }
        let raw = &sentence[request.get(0).unwrap().end()..];
        raw.strip_suffix('.').unwrap_or(raw)
    } else if let Some(frame) = COMMITMENT.find(sentence) {
        if question {
            return false;
        }
        &sentence[frame.end()..]
    } else {
        return false;
    };
    if payload.trim().is_empty()
        || re!(r#"(?i)不|别|没|未|无须|无需|取消|作废|算了|撤销|收回|如果|要是|假如|假设|除非|的话|要看|也许|可能|或许|是否|还是|谁|为何|怎么|哪|说|举例|例如|示例|开玩笑|[吗嘛呢么？?。！!；;：:"“”‘’\n\r]|\b(?:not|never|if|unless|cancel|maybe|perhaps|instead|example|said|whether|but|actually)\b|n['’]t\b"#).is_match(payload)
        || re!(r"(?i)密码|口令|令牌|密钥|身份证|银行卡|病历|病情|诊断|复诊|服药|吃药|处方|\b(?:password|token|diagnosis|prescription|medication)\b").is_match(payload) {
        return false;
    }
    for (i, c) in payload.match_indices(['，', ',', '.']) {
        let rest = &payload[i + c.len()..];
        if c == "." {
            if !rest.starts_with(char::is_numeric) {
                return false;
            }
        } else if !re!(r"^\s*(?:检查|核对|确认)").is_match(rest) {
            return false;
        }
    }
    redact_for_egress(text).is_ok_and(|s| s == text)
}

pub(crate) fn literal_action(db: &Connection, key: &str, action: &str, text: &str) -> Result<bool> {
    if action != "assert" || !explicit_action(text) {
        return Ok(false);
    }
    exists(
        db,
        "SELECT 1 FROM refs r JOIN evidence e ON e.id=r.evidence
        WHERE r.memory=?1 AND e.role='user' AND e.body=?2 AND r.start=0 AND r.end=length(e.body)
        AND 1=(SELECT count(*) FROM refs WHERE memory=?1)",
        [key, text],
    )
}

const PREFER: &str = r"我(?:平时|通常|一般)?(?:更|比较)?(?:喜欢|偏好|倾向于|习惯)";
const DETAIL: &str = r"(?:简洁|简短|详细|精简)";
const INTEREST: &str = r"(?:阅读|看书|散步|绘画|画画|摄影|音乐)";

pub(crate) fn preference(slot: &str, text: &str) -> bool {
    let pattern = match slot {
        "answer_detail" => re!(&format!(
            r"^(?:{PREFER}(?:{DETAIL}(?:一?点)?(?:的(?:回答|回复))?|(?:回答|回复)(?:得)?{DETAIL}(?:一?点)?)|以后(?:回答|回复)(?:我)?(?:时)?[，,]?(?:请)?(?:尽量)?{DETAIL}(?:一?点)?)[。！!]?$"
        )),
        "answer_format" => re!(&format!(
            r"(?i)^{PREFER}(?:用)? *(?:列表|表格|Markdown) *(?:格式|排版|回答|回复|的回答)?[。！!]?$"
        )),
        "technology_tool" => re!(&format!(
            r"(?i)^(?:{PREFER}(?:使用|用)?|我(?:平时|通常|一般)(?:常用|使用|用)|我常用)\s*(?:Python|Java|Git|VS Code|TypeScript)[。！!]?$"
        )),
        "general_interest" => re!(&format!(
            r"^(?:{PREFER}{INTEREST}|我对{INTEREST}(?:很|比较)?感兴趣)[。！!]?$"
        )),
        _ => return false,
    };
    pattern.is_match(text.trim())
}

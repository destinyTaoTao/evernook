use super::*;
use crate::quality::cases;

fn example() -> (Vec<Value>, Value, Vec<Value>) {
    let mut rows = vec![];
    let mut judge = json!({});
    for attempt in [1, 2] {
        for arm in ARMS {
            for c in cases() {
                let ticket = format!("J{:02}", rows.len() + 1);
                judge[&ticket] = json!(true);
                let kind = if c["name"] == "updated" {
                    "direct"
                } else if c["target"].is_null() {
                    "empty"
                } else {
                    "positive"
                };
                rows.push(json!({"arm":arm,"case":c["name"],"ticket":ticket,"expect":kind,"attempt":attempt,
                    "hit":(kind=="positive").then_some(true),"route":true,"issues":[],"stale_tool":[],"stale_answer":[],"markers":false}));
            }
        }
    }
    (rows,judge,ARMS.iter().map(|s|json!({"source":s,"case":"fixture","attempt":1,"number":1,"query":{"query":"test"},"actual":[true,[]],"replay":[true,[]]})).collect())
}

#[test]
fn no_merging_or_substitution_can_cover_a_missing_grade_or_receipt() {
    let (mut rows, mut judge, replay) = example();
    let check = |rows: &[Value], v: &Value, calls: &[Value]| {
        gate::evaluate(rows, [v, v], None, calls, &replay).unwrap()
    };
    let initial = check(&rows, &judge, &replay);
    assert!(
        initial["checks"]
            .as_object()
            .unwrap()
            .values()
            .all(|v| v == true),
        "{initial}"
    );
    assert_eq!(check(&rows, &judge, &[])["checks"]["verified"], false);
    rows[16]["issues"] = json!(["missing tool result"]);
    rows[16]["hit"] = json!(false);
    rows[16]["markers"] = json!(true);
    rows[16]["stale_answer"] = json!(["X"]);
    let failed = check(&rows, &judge, &replay);
    for gate in ["complete", "hits", "protocol", "stale"] {
        assert_eq!(failed["checks"][gate], false);
    }
    judge.as_object_mut().unwrap().remove("J01");
    assert!(gate::evaluate(&rows, [&judge, &judge], None, &replay, &replay).is_err());
}

#[test]
fn same_batch_floor_and_conflict_only_adjudication_are_enforced() {
    let (rows, judge, replay) = example();
    let mut second = judge.clone();
    second["J17"] = json!(false);
    let resolve =
        |input: Option<&Value>| gate::evaluate(&rows, [&judge, &second], input, &replay, &replay);
    assert_eq!(resolve(None).unwrap_err().0, "blind_adjudication_required");
    assert!(resolve(Some(&json!({"J17":true,"J03":false}))).is_err());
    let report = resolve(Some(&json!({"J17":false}))).unwrap();
    assert_eq!(report["quality"]["candidate"]["correct"], 31);
    assert_eq!(report["checks"]["quality"], false);
    assert_eq!(
        resolve(Some(&json!({"J17":true}))).unwrap()["checks"]["quality"],
        true
    );
}

#[test]
fn sheet_is_blind_and_stable_for_a_frozen_order() {
    let logs: Vec<_> = ARMS
        .iter()
        .flat_map(|arm| {
            [1, 2].map(|n| {
                ((*arm).to_owned(),n,cases().into_iter().map(|c|
        json!({"type":"sample","case":c["name"],"question":c["question"],"error":"no_session"})
        ).collect::<Vec<_>>())
            })
        })
        .collect();
    let (scores, sheet) = blind(&logs, "seed").unwrap();
    assert_eq!(sheet, blind(&logs, "seed").unwrap().1);
    assert_eq!(scores.len(), 64);
    for row in sheet.as_array().unwrap() {
        assert_eq!(row.as_object().unwrap().len(), 6);
        for key in [
            "answer",
            "criterion",
            "context",
            "id",
            "question",
            "forbidden",
        ] {
            assert!(row.get(key).is_some());
        }
    }
    assert_ne!(sheet, blind(&logs, "other").unwrap().1);
}

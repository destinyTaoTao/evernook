//! Batch form of the visibility rules. Bind ?1 to the privacy ceiling,
//! ?2 to the read instant and ?3 to the optional excluded evidence ID.
//! Classify before counting, searching, ranking or taking a page.
use crate::{
    admission::explicit_action,
    arguments::ceiling,
    citations::{CONTROLS, LITERAL, catalog_supports, prior_join},
    record::rows,
    visibility::{CONFLICT, EFFECTIVE, LATEST, SOURCE_VISIBLE},
};
use chrono::{DateTime, Duration, SecondsFormat};
use evernook_storage::{Result, turn_partner_source};
use rusqlite::{Connection, functions::FunctionFlags};
use serde_json::Value;
use std::sync::LazyLock;

const ACTION_VISIBLE:&str="(m.kind NOT IN ('active','care') OR (
    (m.state<>'active' OR m.approval IS NOT NULL OR
      (m.action='assert' AND catalog_explicit_action(m.body)
       AND 1=(SELECT count(*) FROM refs r WHERE r.memory=m.id)
       AND EXISTS (SELECT 1 FROM refs r JOIN evidence e ON e.id=r.evidence WHERE r.memory=m.id
                   AND e.role='user' AND e.body=m.body AND r.start=0 AND r.end=length(e.body))))
    AND NOT EXISTS (SELECT 1 FROM action_facts d WHERE d.item=m.id AND d.fact NOT IN (SELECT id FROM usable))))";

const INCLUDE:&str="(?3 IS NULL OR (m.approval IS NOT ?3 AND NOT EXISTS (
    SELECT 1 FROM refs WHERE memory=m.id AND evidence=?3
    UNION ALL SELECT 1 FROM memory_basis WHERE memory=m.id AND evidence=?3
    UNION ALL SELECT 1 FROM action_facts d JOIN refs r ON r.memory=d.fact WHERE d.item=m.id AND r.evidence=?3
    UNION ALL SELECT 1 FROM action_facts d JOIN memory_basis b ON b.memory=d.fact WHERE d.item=m.id AND b.evidence=?3
    UNION ALL SELECT 1 FROM action_facts d JOIN memories f ON f.id=d.fact WHERE d.item=m.id AND f.approval=?3)))";

fn build_projection() -> String {
    // Select across all privacy levels before filtering. A later private or
    // hidden version can displace a public version without exposing its ID.
    let version=format!("CASE WHEN m.state='archived' THEN 'historical' WHEN m.state!='active' THEN m.state
        WHEN m.body='' OR m.action IN ('close','retract','dispute') OR m.valid>?2 OR m.expires<=?2 THEN 'historical'
        WHEN m.kind='fact' THEN CASE WHEN m.id IN (SELECT id FROM effective) THEN 'current' ELSE 'historical' END
        WHEN NOT ({LATEST}) OR (m.kind='user' AND EXISTS ({CONFLICT})) THEN 'historical' ELSE 'current' END");
    let allowed = format!("({SOURCE_VISIBLE}) AND {ACTION_VISIBLE} AND {INCLUDE}");
    let live = format!("({version})='current' AND {allowed}");
    // Group only sources capable of retiring a visible summary. The scalar
    // callback receives every controlling span together and never issues SQL.
    format!("{EFFECTIVE},
      usable AS (
        SELECT m.id FROM memories m JOIN effective f ON f.id=m.id
        WHERE m.action NOT IN ('retract','dispute') AND (m.expires IS NULL OR m.expires>?2)
        AND ({SOURCE_VISIBLE})),
      restricted AS (
        SELECT DISTINCT r.evidence FROM memories m CROSS JOIN refs r ON r.memory=m.id
        WHERE m.privacy<=?1 AND {CONTROLS}
          AND (EXISTS (SELECT 1 FROM refs linked JOIN memories s ON s.id=linked.memory
            WHERE linked.evidence=r.evidence AND s.kind IN ('episode','experience','insight')
              AND s.state='active' AND s.privacy<=?1)
          OR EXISTS (SELECT 1 FROM evidence u WHERE u.id=r.evidence AND u.role='user'
                     AND u.privacy<=?1 AND u.source GLOB 'turn.*.user'))
          AND (({live}) IS NOT TRUE OR (m.kind IN ('fact','user') AND m.base IS NOT NULL
            AND NOT EXISTS (SELECT 1 FROM evidence e WHERE e.id=r.evidence
                AND r.start=0 AND r.end=length(m.body) AND m.body=e.body)))),
      controls AS (
        SELECT r.evidence,json_group_array(json_array(r.start,r.end,
            CASE WHEN {live} THEN 1 ELSE 0 END,
            CASE WHEN m.kind IN ('fact','user') AND m.base IS NOT NULL THEN m.body END,prior.body,
            CASE WHEN m.kind IN ('episode','experience','insight') THEN m.body END,m.id)) AS spans
        FROM restricted CROSS JOIN refs r ON r.evidence=restricted.evidence
        CROSS JOIN memories m ON m.id=r.memory {}
        WHERE m.privacy<=?1 AND (({CONTROLS}) OR ({LITERAL}))
        GROUP BY r.evidence),
      unsupported AS MATERIALIZED (
        SELECT r.memory FROM controls c CROSS JOIN evidence e ON e.id=c.evidence
        LEFT JOIN evidence a ON e.role='user' AND a.role='assistant' AND a.hidden=0 AND a.privacy=e.privacy
          AND a.entry=e.entry AND a.session=e.session AND a.branch=e.branch
          AND a.source=catalog_turn_partner(e.source,e.role)
          AND NOT EXISTS (SELECT 1 FROM approval_intents WHERE evidence IN (e.id,a.id))
        CROSS JOIN refs r ON r.evidence IN (c.evidence,a.id)
        CROSS JOIN memories s ON s.id=r.memory
        WHERE s.kind IN ('episode','experience','insight') AND s.state='active'
          AND s.privacy<=?1 AND e.privacy<=?1 AND CASE
            WHEN e.hidden THEN r.evidence=a.id
            WHEN r.evidence=a.id THEN NOT catalog_supports(e.body,c.spans,NULL,NULL)
            ELSE NOT catalog_supports(e.body,c.spans,r.start,r.end) END),
      classified AS NOT MATERIALIZED (
        SELECT m.*,t.topic,CASE WHEN m.state='active' AND m.kind IN ('episode','experience','insight')
            AND m.id IN (SELECT memory FROM unsupported) THEN 'historical' ELSE ({version}) END AS status
        FROM memories m JOIN memory_topics t ON t.memory=m.id WHERE {allowed}),
      visible AS NOT MATERIALIZED (
        SELECT * FROM classified WHERE state='active' AND status='current') ",prior_join())
}

/// SQL prefix for trusted local queries. After binding the privacy ceiling
/// (?1), UTC instant (?2) and optional excluded evidence (?3), append a SELECT
/// over "visible" for eligible current rows or "classified" for history.
/// Call before opening cursors because this installs SQLite scalar functions.
pub fn projection(db: &Connection) -> Result<&'static str> {
    static SQL: LazyLock<String> = LazyLock::new(build_projection);
    let flags = FunctionFlags::SQLITE_UTF8
        | FunctionFlags::SQLITE_DETERMINISTIC
        | FunctionFlags::SQLITE_DIRECTONLY;
    db.create_scalar_function("catalog_explicit_action", 1, flags, |ctx| {
        Ok(explicit_action(&ctx.get::<String>(0)?))
    })?;
    db.create_scalar_function("catalog_turn_partner", 2, flags, |ctx| {
        Ok(turn_partner_source(
            &ctx.get::<String>(0)?,
            &ctx.get::<String>(1)?,
        ))
    })?;
    db.create_scalar_function("catalog_supports", 4, flags, |ctx| {
        let span = ctx
            .get::<Option<u32>>(2)?
            .zip(ctx.get::<Option<u32>>(3)?)
            .map(|(start, end)| (start as usize, end as usize));
        Ok(catalog_supports(
            &ctx.get::<String>(0)?,
            &ctx.get::<String>(1)?,
            span,
        ))
    })?;
    Ok(&SQL)
}

pub fn current_kind(db: &Connection, kind: &str, at: &str, tier: i64) -> Result<Vec<Value>> {
    ceiling(tier)?;
    rows(
        db,
        &format!(
            "{} SELECT * FROM visible WHERE kind=?4 ORDER BY seq DESC",
            projection(db)?
        ),
        (tier, at, None::<&str>, kind),
    )
}

pub fn history_candidates(
    db: &Connection,
    privacy: i64,
    cutoff: &str,
    at: &str,
) -> Result<Vec<Value>> {
    ceiling(privacy)?;
    let week = DateTime::parse_from_rfc3339(cutoff)
        .ok()
        .and_then(|date| date.checked_sub_signed(Duration::days(7)))
        .ok_or("invalid_timestamp")?
        .to_utc()
        .to_rfc3339_opts(SecondsFormat::Micros, false);
    rows(db,&format!("{},
        eligible AS (SELECT id,seq,decided,topic FROM visible
            WHERE kind IN ('episode','experience','insight') AND privacy=?1 AND decided<=?2),
        older AS MATERIALIZED (SELECT e.*,coalesce((
            SELECT max(run) FROM run_memories WHERE role='context' AND memory=e.id),0) AS seen
            FROM eligible e WHERE e.decided<?4),
        backlog AS (SELECT id,seq FROM older WHERE topic=(SELECT topic FROM older ORDER BY seen,seq LIMIT 1)
            ORDER BY seen,seq LIMIT 4),
        recent AS (SELECT id,seq FROM eligible WHERE decided>=?4
            ORDER BY decided DESC,seq DESC LIMIT (8-(SELECT count(*) FROM backlog))),
        chosen AS (SELECT id,0 AS priority FROM backlog UNION ALL SELECT id,1 FROM recent)
        SELECT m.*,t.topic FROM chosen c JOIN memories m ON m.id=c.id JOIN memory_topics t ON t.memory=m.id
        ORDER BY c.priority,m.decided DESC,m.seq DESC",projection(db)?),(privacy,at,None::<&str>,week))
}

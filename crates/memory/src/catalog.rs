//! Catalog readers share one SQLite snapshot, reader ceiling and effective
//! instant. Cursor boundaries follow the visible sort keys, never row offsets.
use crate::{
    arguments as args, changes, checkpoint,
    record::{ACTIONS, KINDS, Record, ids, json_row, rows},
    text::part,
    visibility::Scope,
};
use base64::{
    Engine,
    engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD},
};
use chrono::{Duration, Local, NaiveDate, SecondsFormat, TimeZone};
use evernook_storage::{
    Result, authorize, bounded_text, lexical::query_expression, now, timestamp,
};
use rusqlite::{Connection, OptionalExtension, params_from_iter, types::Value as Param};
use serde_json::{Value, json};

pub(crate) const DIALOGUE: &str = "e.hidden=0 AND e.privacy<=?1 AND NOT EXISTS
    (SELECT 1 FROM approval_intents a WHERE a.evidence=e.id)";
pub(crate) const EV_FIELDS: &str = "e.id,e.entry,e.session,e.branch,e.source,e.role,
    e.occurred AS occurred_at,e.recorded AS recorded_at,e.privacy";
const SCOPE: &[&str] = &["entry", "session", "branch", "since", "until"];
const PAGE: &[&str] = &["cursor", "limit"];

fn validate(data: &Value) -> Result<()> {
    let resource = args::string(data, "resource")?;
    let mut fields = Vec::new();
    if matches!(
        resource,
        "sessions" | "evidence" | "memories" | "distribution"
    ) {
        fields.extend(SCOPE);
    }
    if matches!(
        resource,
        "sessions"
            | "evidence"
            | "memories"
            | "related"
            | "fact_versions"
            | "fact_dependencies"
            | "entities"
    ) {
        fields.extend(PAGE);
    }
    let mut required = vec!["resource"];
    match resource {
        "sessions" => (),
        "evidence" => fields.push("search"),
        "memories" => fields.extend(["state", "kind", "search"]),
        "entities" => fields.extend(["search", "kind"]),
        "related" | "memory_detail" | "evidence_detail" | "fact_dependencies" | "entity_detail" => {
            required.push("id")
        }
        "fact_versions" => required.push("slot"),
        "distribution" => fields.push("kind"),
        "graph" => fields.extend(["state", "kind", "topic", "limit", "focus_id"]),
        _ => return Err("invalid_arguments".into()),
    }
    args::fields(data, &required, &fields)?;
    if let Some(search) = data.get("search") {
        let search = search.as_str().ok_or("invalid_text")?;
        bounded_text(search, 480, false)?;
        if search.chars().count() > 120 {
            return Err("invalid_text".into());
        }
    }
    if let Some(topic) = data.get("topic") {
        args::topic(topic.as_str().ok_or("invalid_topic")?)?;
    }
    // Catalog provenance may include trusted internal entries such as @notes.
    for key in ["entry", "session", "branch", "id", "slot", "focus_id"] {
        if let Some(value) = data.get(key)
            && !value
                .as_str()
                .is_some_and(|s| s.is_ascii() && (1..=160).contains(&s.len()))
        {
            return Err("invalid_identifier".into());
        }
    }
    let states = &[
        "all",
        "current",
        "historical",
        "adopted",
        "pending",
        "rejected",
    ];
    if let Some(value) = data.get("state")
        && !value.as_str().is_some_and(|s| states.contains(&s))
    {
        return Err("invalid_arguments".into());
    }
    if let Some(value) = data.get("kind") {
        if resource == "entities" {
            if !value
                .as_str()
                .is_some_and(|s| evernook_storage::identifier(s).is_ok())
            {
                return Err("invalid_arguments".into());
            }
        } else if !value.as_str().is_some_and(|s| KINDS.contains(&s)) {
            return Err("invalid_arguments".into());
        }
    }
    Ok(())
}

pub(crate) fn midnight(date: NaiveDate) -> Result<chrono::DateTime<chrono::Utc>> {
    let start = date.and_hms_opt(0, 0, 0).ok_or("invalid_timestamp")?;
    Local
        .from_local_datetime(&start)
        .earliest()
        .map(|t| t.to_utc())
        .ok_or_else(|| "invalid_timestamp".into())
}

fn expand_day(data: &Value) -> Result<Value> {
    let mut request = data.clone();
    if let Some(raw) = data.get("day") {
        if data["resource"] != "evidence"
            || data.get("since").is_some()
            || data.get("until").is_some()
        {
            return Err("invalid_arguments".into());
        }
        let date = NaiveDate::parse_from_str(raw.as_str().ok_or("invalid_timestamp")?, "%Y-%m-%d")
            .map_err(|_| "invalid_timestamp")?;
        let next = date.succ_opt().ok_or("invalid_timestamp")?;
        let start = midnight(date)?;
        let end = midnight(next)? - Duration::microseconds(1);
        request.as_object_mut().unwrap().remove("day");
        request["since"] = json!(start.to_rfc3339_opts(SecondsFormat::Micros, false));
        request["until"] = json!(end.to_rfc3339_opts(SecondsFormat::Micros, false));
    }
    Ok(request)
}

pub(crate) fn browse(db: &Connection, tier: i64, data: &Value, jobs: bool) -> Result<Value> {
    if data["resource"] == "changes" {
        return changes::query(db, tier, data);
    }
    if data["resource"] == "runs" && !jobs {
        return Err("permission_denied".into());
    }
    let request = expand_day(data)?;
    let stamp = checkpoint(db, tier)?;
    let at = now();
    let scope = Scope::new(db, &at, tier, None);
    let mut result = query(&scope, &request)?;
    result["checkpoint"] = json!(stamp);
    Ok(result)
}

pub(crate) fn remote(db: &Connection, token: &str, data: &Value) -> Result<Value> {
    let principal = authorize(db, token, "browse")?;
    browse(
        db,
        i64::from(principal.scopes.contains("private")),
        data,
        principal.scopes.contains("browse_jobs"),
    )
}

pub(crate) fn local(db: &Connection, op: &str, data: &Value) -> Result<Value> {
    let request = if op == "originals" {
        args::fields(data, &["search"], &[])?;
        json!({"resource":"evidence","limit":10,"search":data["search"]})
    } else {
        args::fields(data, &["id"], &[])?;
        json!({"resource":"evidence_detail","id":data["id"]})
    };
    query(&Scope::new(db, &now(), 1, None), &request)
}

pub(crate) struct Page {
    pub limit: usize,
    pub cursor: Option<Vec<String>>,
}

impl Page {
    pub fn read(data: &Value, width: usize) -> Result<Self> {
        let limit = data
            .get("limit")
            .map_or(Some(25), Value::as_u64)
            .filter(|n| (1..=50).contains(n))
            .ok_or("invalid_limit")? as usize;
        let cursor = if data["cursor"].is_null() {
            None
        } else {
            let raw = data["cursor"]
                .as_str()
                .filter(|s| (1..=1024).contains(&s.len()))
                .ok_or("invalid_cursor")?;
            let bytes = URL_SAFE_NO_PAD
                .decode(raw)
                .or_else(|_| URL_SAFE.decode(raw))
                .map_err(|_| "invalid_cursor")?;
            let key: Vec<String> = serde_json::from_slice(&bytes).map_err(|_| "invalid_cursor")?;
            if key.len() != width
                || key
                    .iter()
                    .any(|s| !s.is_ascii() || !(1..=160).contains(&s.len()))
            {
                return Err("invalid_cursor".into());
            }
            Some(key)
        };
        Ok(Self { limit, cursor })
    }

    pub fn finish(&self, mut items: Vec<Value>, total: i64, keys: &[&str]) -> Result<Value> {
        let mut next = Value::Null;
        if items.len() > self.limit {
            items.truncate(self.limit);
            let item = items.last().unwrap();
            let key = keys.iter().map(|name| &item[*name]).collect::<Vec<_>>();
            next = json!(URL_SAFE_NO_PAD.encode(serde_json::to_vec(&key)?));
        }
        Ok(json!({"items":items,"total":total,"next_cursor":next}))
    }
}

#[derive(Clone)]
pub(crate) struct Filter {
    pub predicates: Vec<String>,
    pub params: Vec<Param>,
}

impl Filter {
    fn dialogue(tier: i64) -> Self {
        Self {
            predicates: vec![DIALOGUE.to_string()],
            params: vec![Param::Integer(tier)],
        }
    }

    pub fn bind(&mut self, value: &str) -> String {
        self.params.push(Param::Text(value.to_owned()));
        format!("?{}", self.params.len())
    }

    pub fn condition(&self) -> String {
        self.predicates.join(" AND ")
    }

    fn bounds(&mut self, data: &Value, field: &str) -> Result<()> {
        let mut since = None;
        for (name, op) in [("since", ">="), ("until", "<=")] {
            if let Some(value) = data.get(name) {
                let stamp = timestamp(value.as_str().ok_or("invalid_timestamp")?)?;
                if since.as_ref().is_some_and(|lower| lower > &stamp) {
                    return Err("invalid_time_range".into());
                }
                let param = self.bind(&stamp);
                self.predicates.push(format!("{field}{op}{param}"));
                since = Some(stamp);
            }
        }
        Ok(())
    }

    fn origin(&mut self, data: &Value) -> Vec<String> {
        let mut filters = Vec::new();
        for name in ["entry", "session", "branch"] {
            if let Some(value) = data[name].as_str() {
                let param = self.bind(value);
                filters.push(format!("e.{name}={param}"));
            }
        }
        filters
    }
}

fn hit(item: &mut Value, body: &str, position: usize, search: &str) {
    // SQLite instr counts Unicode scalars from one. Offsets in public packets
    // are zero-based and always refer to the complete original text.
    let start = position - 1;
    let length = body.chars().count();
    let size = search.chars().count();
    let left = start
        .saturating_sub((600 - size) / 2)
        .min(length.saturating_sub(600));
    item["text"] = json!(part(body, left, left + 600));
    item["clipped"] = json!(length > 600);
    item["text_start"] = json!(left);
    item["text_length"] = json!(length);
    item["match_start"] = json!(start);
    item["match_end"] = json!(start + size);
}

pub(crate) fn evidence(scope: &Scope<'_>, data: &Value, user_only: bool) -> Result<Value> {
    let db = scope.db;
    let sessions = data["resource"] == "sessions";
    let mut filter = Filter::dialogue(scope.ceiling);
    let origin = filter.origin(data);
    filter.predicates.extend(origin);
    filter.bounds(data, "e.recorded")?;
    if data["resource"] == "evidence_detail" {
        let key = filter.bind(args::string(data, "id")?);
        let sql = format!(
            "SELECT {EV_FIELDS},e.body AS text,0 AS clipped FROM evidence e WHERE {} AND e.id={key}",
            filter.condition()
        );
        return db
            .query_row(&sql, params_from_iter(&filter.params), json_row)
            .optional()?
            .ok_or_else(|| "item_unavailable".into());
    }
    let page = Page::read(data, if sessions { 3 } else { 2 })?;
    let search = data["search"].as_str();
    if user_only {
        filter.predicates.push("e.role='user'".to_owned());
    }
    let fields = if user_only {
        "e.id,e.entry,e.role,e.occurred AS occurred_at,e.recorded,e.privacy"
    } else {
        EV_FIELDS
    };
    if !sessions && let Some(pattern) = search {
        return evidence_search(db, filter, fields, &page, pattern, user_only);
    }
    let projection = if sessions {
        format!("SELECT e.entry,e.session,e.branch,count(*) AS count,min(e.recorded) AS first_at,
            max(e.recorded) AS last_at FROM evidence e WHERE {} GROUP BY e.entry,e.session,e.branch",filter.condition())
    } else {
        format!(
            "SELECT {fields},substr(e.body,1,600) AS text,length(e.body)>600 AS clipped
            FROM evidence e WHERE {}",
            filter.condition()
        )
    };
    let total = db.query_row(
        &format!("SELECT count(*) FROM ({projection})"),
        params_from_iter(&filter.params),
        |r| r.get(0),
    )?;
    let (keys, order, boundary): (&[&str], _, _) = if sessions {
        (
            &["entry", "session", "branch"],
            "entry,session,branch",
            "(entry,session,branch)>(?,?,?)",
        )
    } else if user_only {
        (
            &["recorded", "id"],
            "recorded DESC,id DESC",
            "(recorded,id)<(?,?)",
        )
    } else {
        (
            &["recorded_at", "id"],
            "recorded_at DESC,id DESC",
            "(recorded_at,id)<(?,?)",
        )
    };
    let mut sql = format!("SELECT * FROM ({projection})");
    if let Some(key) = &page.cursor {
        sql.push_str(&format!(" WHERE {boundary}"));
        filter.params.extend(key.iter().cloned().map(Param::Text));
    }
    sql.push_str(&format!(" ORDER BY {order} LIMIT ?"));
    filter.params.push(Param::Integer(page.limit as i64 + 1));
    let mut items = rows(db, &sql, params_from_iter(&filter.params))?;
    if user_only {
        for item in &mut items {
            item["kind"] = json!("evidence");
            item["state"] = json!("evidence");
            item["action"] = json!("assert");
            item["clipped"] = json!(item["clipped"] == true || item["clipped"] == 1);
        }
    }
    page.finish(items, total, keys)
}

fn evidence_search(
    db: &Connection,
    mut filter: Filter,
    fields: &str,
    page: &Page,
    pattern: &str,
    user_only: bool,
) -> Result<Value> {
    let fts = query_expression(pattern, true);
    let from = if fts.is_empty() {
        "evidence e"
    } else {
        let expr = filter.bind(&fts);
        filter
            .predicates
            .insert(0, format!("original_search MATCH {expr}"));
        "original_search s CROSS JOIN evidence e ON e.rowid=s.rowid"
    };
    let param = filter.bind(pattern);
    let pos = format!("instr(lower(e.body),lower({param}))");
    let boundary = if let Some(key) = &page.cursor {
        let when = filter.bind(&key[0]);
        let id = filter.bind(&key[1]);
        format!("WHERE (recorded,id)<({when},{id})")
    } else {
        String::new()
    };
    let limit_index = filter.params.len() + 1;
    let sql = format!(
        "WITH matched AS MATERIALIZED (
            SELECT e.rowid AS rid,e.recorded,e.id,{pos} AS position
            FROM {from} WHERE {} AND {pos}>0),
        page AS (SELECT rid,recorded,id,position FROM matched {boundary}
            ORDER BY recorded DESC,id DESC LIMIT ?{limit_index})
        SELECT {fields},e.body AS text,p.position,n.total
        FROM (SELECT count(*) AS total FROM matched) n
        LEFT JOIN page p ON 1
        LEFT JOIN evidence e ON e.rowid=p.rid
        ORDER BY p.recorded DESC,p.id DESC",
        filter.condition()
    );
    filter.params.push(Param::Integer(page.limit as i64 + 1));
    let mut total = 0;
    let mut items = Vec::new();
    for mut item in rows(db, &sql, params_from_iter(&filter.params))? {
        total = item
            .as_object_mut()
            .unwrap()
            .remove("total")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        if item["id"].is_null() {
            continue;
        }
        let body = item["text"].take();
        let pos = item
            .as_object_mut()
            .unwrap()
            .remove("position")
            .unwrap()
            .as_u64()
            .unwrap();
        hit(&mut item, body.as_str().unwrap(), pos as usize, pattern);
        if user_only {
            item["kind"] = json!("evidence");
            item["state"] = json!("evidence");
            item["action"] = json!("assert");
            item["clipped"] = json!(item["clipped"] == true || item["clipped"] == 1);
        }
        items.push(item);
    }
    let keys: &[&str] = if user_only {
        &["recorded", "id"]
    } else {
        &["recorded_at", "id"]
    };
    page.finish(items, total, keys)
}

fn memory_item(row: &Record, status: &str, full: bool) -> Value {
    let text = if full {
        &row.body
    } else {
        part(&row.body, 0, 600)
    };
    json!({"id":row.id,"kind":row.kind,"slot":row.slot,"text":text,"clipped":text.len()<row.body.len(),
        "action":row.action,"state":status,"current":status=="current","valid_at":row.valid,
        "created_at":row.known,"decided_at":row.decided,"expires_at":row.expires,
        "privacy":row.privacy,"confirmed":row.approval.is_some()})
}

fn dependencies(scope: &Scope<'_>, row: &Record) -> Result<Vec<Record>> {
    let mut facts = Vec::new();
    if ACTIONS.contains(&row.kind.as_str()) {
        for id in ids(
            scope.db,
            "SELECT fact FROM action_facts WHERE item=? ORDER BY fact",
            [&row.id],
        )? {
            if let Some(fact) = scope.readable(&id)? {
                facts.push(fact);
            }
        }
    }
    Ok(facts)
}

pub(crate) fn detail(scope: &Scope<'_>, key: &str) -> Result<Value> {
    let db = scope.db;
    let row = scope.readable(key)?.ok_or("item_unavailable")?;
    let mut item = memory_item(&row, scope.classify(&row)?, true);
    item["archived"] = json!(row.state == "archived");
    let mut parents = Vec::new();
    for parent in ids(
        db,
        "SELECT parent FROM dream_merges WHERE derived=? ORDER BY parent",
        [key],
    )? {
        if scope.readable(&parent)?.is_some() {
            parents.push(parent);
        }
    }
    item["merge_of"] = json!(parents);
    let meta = "e.id,e.entry,e.session,e.branch,e.role,e.occurred AS occurred_at";
    item["sources"]=json!(rows(db,&format!("SELECT {meta},r.start,r.end,
        substr(e.body,r.start+1,min(360,r.end-r.start)) AS quote,(r.end-r.start)>360 AS clipped
        FROM refs r JOIN evidence e ON e.id=r.evidence WHERE r.memory=? ORDER BY e.occurred,e.id,r.start,r.end"),[key])?);
    item["basis"] = json!(rows(
        db,
        &format!(
            "SELECT {meta} FROM memory_basis b JOIN evidence e ON e.id=b.evidence
        WHERE b.memory=? AND NOT EXISTS (SELECT 1 FROM approval_intents a WHERE a.evidence=e.id)
        ORDER BY e.occurred,e.id"
        ),
        [key]
    )?);
    let facts = dependencies(scope, &row)?;
    item["fact_versions"] = json!(facts.iter().take(96).map(|r| &r.id).collect::<Vec<_>>());
    item["fact_versions_clipped"] = json!(facts.len() > 96);
    item["approval_id"] = json!(row.approval);
    item["target"] = if let Some(target) = &row.target
        && scope.readable(target)?.is_some()
    {
        json!(target)
    } else {
        Value::Null
    };
    Ok(item)
}

pub(crate) fn query(scope: &Scope<'_>, data: &Value) -> Result<Value> {
    validate(data)?;
    match args::string(data, "resource")? {
        "sessions" | "evidence" | "evidence_detail" => evidence(scope, data, false),
        "memory_detail" => detail(scope, args::string(data, "id")?),
        "graph" => crate::graph::query(scope, data),
        "fact_dependencies" => dependency_page(scope, data),
        "entities" => crate::entities::query::catalog_entities(scope, data),
        "entity_detail" => {
            crate::entities::query::catalog_entity_detail(scope, args::string(data, "id")?)
        }
        "memories" | "related" | "distribution" | "fact_versions" => memories(scope, data),
        _ => Err("invalid_arguments".into()),
    }
}

fn dependency_page(scope: &Scope<'_>, data: &Value) -> Result<Value> {
    let row = scope
        .readable(args::string(data, "id")?)?
        .ok_or("item_unavailable")?;
    let page = Page::read(data, 1)?;
    let facts = dependencies(scope, &row)?;
    let mut items = Vec::new();
    for fact in &facts {
        if page.cursor.as_ref().is_some_and(|key| fact.id <= key[0]) {
            continue;
        }
        items.push(memory_item(fact, scope.classify(fact)?, false));
        if items.len() > page.limit {
            break;
        }
    }
    page.finish(items, facts.len() as i64, &["id"])
}

impl Filter {
    pub fn memories(scope: &Scope<'_>, data: &Value, default_state: &str) -> Result<Self> {
        let mut filter = Self {
            predicates: vec!["1".to_owned()],
            params: vec![
                Param::Integer(scope.ceiling),
                Param::Text(scope.at.to_owned()),
                Param::Null,
            ],
        };
        let state = data["state"].as_str().unwrap_or(default_state);
        match state {
            "all" => (),
            "adopted" => filter
                .predicates
                .push("m.state IN ('active','archived')".into()),
            "current" | "historical" => {
                let p = filter.bind(state);
                filter
                    .predicates
                    .push(format!("m.state IN ('active','archived') AND m.status={p}"));
            }
            _ => {
                let p = filter.bind(state);
                filter.predicates.push(format!("m.state={p}"));
            }
        }
        for column in ["kind", "topic"] {
            if let Some(value) = data[column].as_str() {
                let p = filter.bind(value);
                filter.predicates.push(format!("m.{column}={p}"));
            }
        }
        let origin = filter.origin(data);
        if !origin.is_empty() {
            filter.predicates.push(format!(
                "EXISTS (SELECT 1 FROM evidence e WHERE {}
              AND NOT EXISTS (SELECT 1 FROM approval_intents a WHERE a.evidence=e.id)
              AND e.id IN (SELECT evidence FROM refs WHERE memory=m.id
                  UNION ALL SELECT evidence FROM memory_basis WHERE memory=m.id))",
                origin.join(" AND ")
            ));
        }
        filter.bounds(data, "m.known")?;
        Ok(filter)
    }

    pub fn related(&mut self, id: &str) {
        let p = self.bind(id);
        self.predicates.push(format!(
            "m.id IN (SELECT memory FROM refs WHERE evidence={p}
            UNION ALL SELECT memory FROM memory_basis WHERE evidence={p})"
        ));
    }
}

pub(crate) struct Selected {
    pub row: Record,
    pub status: String,
    position: Option<usize>,
    relation: Option<String>,
}

/// Materialize only matching keys and status. A one-row count drives a left
/// join so an empty continuation still reports the full visible total.
pub(crate) fn select(
    scope: &Scope<'_>,
    mut filter: Filter,
    limit: usize,
    cursor: Option<&[String]>,
    search: Option<&str>,
    related: Option<&str>,
) -> Result<(i64, Vec<Selected>)> {
    let position = if let Some(term) = search {
        let param = filter.bind(term);
        let expr = format!("instr(lower(m.body),lower({param}))");
        filter.predicates.push(format!("{expr}>0"));
        expr
    } else {
        "NULL".to_owned()
    };
    let relation = if let Some(evidence) = related {
        let p = filter.bind(evidence);
        format!(
            "CASE WHEN EXISTS (SELECT 1 FROM refs r WHERE r.memory=m.id AND r.evidence={p})
            THEN 'citation' ELSE 'basis' END"
        )
    } else {
        "NULL".to_owned()
    };
    let boundary = if let Some(key) = cursor {
        let when = filter.bind(&key[0]);
        let id = filter.bind(&key[1]);
        format!("WHERE (known,id)<({when},{id})")
    } else {
        String::new()
    };
    let limit_index = filter.params.len() + 1;
    let sql = format!(
        "{}, matched AS MATERIALIZED (
            SELECT m.id,m.known,m.status FROM classified m WHERE {}),
        page AS (SELECT * FROM matched {boundary} ORDER BY known DESC,id DESC LIMIT ?{limit_index})
        SELECT m.*,t.topic,p.status,{relation} AS relation,{position} AS position,n.total
        FROM (SELECT count(*) AS total FROM matched) n LEFT JOIN page p ON 1
        LEFT JOIN memories m ON m.id=p.id LEFT JOIN memory_topics t ON t.memory=m.id
        ORDER BY p.known DESC,p.id DESC",
        crate::projection(scope.db)?,
        filter.condition()
    );
    filter.params.push(Param::Integer(limit as i64));
    let mut stmt = scope.db.prepare_cached(&sql)?;
    let mut cursor = stmt.query(params_from_iter(&filter.params))?;
    let mut total = 0;
    let mut result = Vec::new();
    while let Some(row) = cursor.next()? {
        total = row.get("total")?;
        if row.get::<_, Option<String>>("id")?.is_none() {
            continue;
        }
        result.push(Selected {
            row: Record::from_row(row)?,
            status: row.get("status")?,
            position: row
                .get::<_, Option<u32>>("position")?
                .map(|pos| pos as usize),
            relation: row.get("relation")?,
        });
    }
    Ok((total, result))
}

fn memories(scope: &Scope<'_>, data: &Value) -> Result<Value> {
    let resource = args::string(data, "resource")?;
    let page = Page::read(data, 2)?;
    let state = if matches!(resource, "related" | "fact_versions") {
        "all"
    } else {
        "current"
    };
    let mut filter = Filter::memories(scope, data, state)?;
    if resource == "distribution" {
        let mut counts = json!({});
        for kind in KINDS {
            counts[*kind] = json!(0);
        }
        let sql = format!(
            "{} SELECT m.kind,count(*) FROM classified m WHERE {} GROUP BY m.kind",
            crate::projection(scope.db)?,
            filter.condition()
        );
        let mut total = 0i64;
        let mut stmt = scope.db.prepare_cached(&sql)?;
        let mut cursor = stmt.query(params_from_iter(&filter.params))?;
        while let Some(r) = cursor.next()? {
            let n = r.get::<_, i64>(1)?;
            total += n;
            counts[r.get::<_, String>(0)?] = json!(n);
        }
        return Ok(json!({"counts":counts,"total":total}));
    }
    let mut related = None;
    if resource == "related" {
        let id = args::string(data, "id")?;
        if !crate::record::exists(
            scope.db,
            &format!("SELECT 1 FROM evidence e WHERE {DIALOGUE} AND e.id=?2"),
            (scope.ceiling, id),
        )? {
            return Err("item_unavailable".into());
        }
        filter.related(id);
        related = Some(id);
    } else if resource == "fact_versions" {
        let p = filter.bind(args::string(data, "slot")?);
        filter
            .predicates
            .push(format!("m.kind='fact' AND m.slot={p}"));
    }
    let search = data["search"].as_str();
    let (total, selected) = select(
        scope,
        filter,
        page.limit + 1,
        page.cursor.as_deref(),
        search,
        related,
    )?;
    let items = selected
        .into_iter()
        .map(|selection| {
            let mut item = memory_item(&selection.row, &selection.status, false);
            if let (Some(position), Some(pattern)) = (selection.position, search) {
                hit(&mut item, &selection.row.body, position, pattern);
            }
            if let Some(relation) = selection.relation {
                item["relation"] = json!(relation);
            }
            item
        })
        .collect();
    page.finish(items, total, &["created_at", "id"])
}

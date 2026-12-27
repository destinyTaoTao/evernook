//! Bounded knowledge graph. An edge is charged to the later endpoint so
//! every prefix remains closed under links, including at the byte boundary.
use crate::{
    catalog::{DIALOGUE, EV_FIELDS, Filter, Selected, select},
    packet::size,
    record::{json_row, rows},
    text::part,
    visibility::Scope,
};
use evernook_storage::Result;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

const GRAPH_BYTES: usize = 500 * 1024;

fn label(body: &str) -> String {
    let compact = body.split_whitespace().collect::<Vec<_>>().join(" ");
    let text = part(&compact, 0, 34);
    if text.len() < compact.len() {
        format!("{text}…")
    } else {
        compact
    }
}

fn evidence(row: &Value) -> Value {
    let raw = row["id"].as_str().unwrap();
    let body = row["text"].as_str().unwrap();
    let text = part(body, 0, 280);
    json!({"id":format!("e:{raw}"),"raw_id":raw,"type":"evidence","entry":row["entry"],
        "session":row["session"],"branch":row["branch"],"role":row["role"],
        "occurred_at":row["occurred_at"],"recorded_at":row["recorded_at"],
        "label":label(body),"text":text,"clipped":text.len()<body.len()})
}

fn memory(selection: &Selected) -> Value {
    let row = &selection.row;
    let text = part(&row.body, 0, 280);
    json!({"id":format!("m:{}",row.id),"raw_id":row.id,"type":"memory","kind":row.kind,
        "state":selection.status,"current":selection.status=="current","action":row.action,
        "slot":row.slot,"topic":row.topic,"label":label(&row.body),"text":text,
        "clipped":text.len()<row.body.len(),"created_at":row.known,"valid_at":row.valid,
        "decided_at":row.decided,"expires_at":row.expires,"confirmed":row.approval.is_some(),
        "archived":row.state=="archived"})
}

fn ids(selected: &[Selected]) -> Result<String> {
    Ok(serde_json::to_string(
        &selected.iter().map(|item| &item.row.id).collect::<Vec<_>>(),
    )?)
}

fn neighbors(
    filter: &mut Filter,
    selected: &[Selected],
    start: usize,
    siblings: bool,
) -> Result<()> {
    let frontier = filter.bind(&ids(&selected[start..])?);
    let seen = filter.bind(&ids(selected)?);
    let shared = if siblings {
        "UNION ALL SELECT r2.memory FROM refs r1 JOIN refs r2 ON r2.evidence=r1.evidence
            WHERE r1.memory IN frontier"
    } else {
        ""
    };
    filter.predicates.push(format!(
        "m.id IN (WITH frontier AS (SELECT value FROM json_each({frontier}))
        SELECT target FROM memories WHERE id IN frontier
        UNION ALL SELECT base FROM memories WHERE id IN frontier
        UNION ALL SELECT id FROM memories WHERE target IN frontier OR base IN frontier
        UNION ALL SELECT item FROM action_facts WHERE fact IN frontier
        UNION ALL SELECT fact FROM action_facts WHERE item IN frontier
        UNION ALL SELECT parent FROM dream_merges WHERE derived IN frontier
        UNION ALL SELECT derived FROM dream_merges WHERE parent IN frontier
        {shared}) AND m.id NOT IN (SELECT value FROM json_each({seen}))"
    ));
    Ok(())
}

fn links(db: &Connection, selected: &[Selected], keys: &str) -> Result<Vec<Vec<Value>>> {
    let mut links = vec![Vec::new(); selected.len()];
    let order: HashMap<_, _> = selected
        .iter()
        .enumerate()
        .map(|(i, item)| (item.row.id.as_str(), i))
        .collect();
    let mut add = |from: &str, to: &str, relation: &str, action: Option<&str>| {
        if from == to {
            return;
        }
        let later = order[from].max(order[to]);
        let mut link =
            json!({"source":format!("m:{from}"),"target":format!("m:{to}"),"relation":relation});
        if let Some(action) = action {
            link["action"] = json!(action);
        }
        links[later].push(link);
    };
    for item in selected {
        let row = &item.row;
        let prior = row
            .target
            .as_deref()
            .filter(|id| order.contains_key(id))
            .or(row.base.as_deref());
        if let Some(id) = prior
            && order.contains_key(id)
        {
            add(id, &row.id, "revise", Some(&row.action));
        }
    }
    let relations=rows(db,"WITH chosen AS (SELECT value FROM json_each(?1))
        SELECT parent AS src,derived AS dst,'merge' AS relation FROM dream_merges
        WHERE parent IN chosen AND derived IN chosen
        UNION ALL SELECT fact,item,'depend' FROM action_facts WHERE fact IN chosen AND item IN chosen
        ORDER BY relation DESC,src,dst",[keys])?;
    for record in relations {
        add(
            record["src"].as_str().unwrap(),
            record["dst"].as_str().unwrap(),
            record["relation"].as_str().unwrap(),
            None,
        );
    }
    Ok(links)
}

struct Graph {
    nodes: Vec<Value>,
    edges: Vec<Value>,
    originals: Vec<Value>,
    seen: HashSet<String>,
    topics: HashMap<String, usize>,
    remaining: usize,
    focus: Option<String>,
}

impl Graph {
    fn new() -> Self {
        Self {
            nodes: Vec::new(),
            edges: Vec::new(),
            originals: Vec::new(),
            seen: HashSet::new(),
            topics: HashMap::new(),
            remaining: GRAPH_BYTES,
            focus: None,
        }
    }

    fn anchor(&mut self, scope: &Scope<'_>, id: &str) -> Result<()> {
        let sql = format!(
            "SELECT {EV_FIELDS},substr(e.body,1,281) AS text FROM evidence e
            WHERE {DIALOGUE} AND e.id=?2"
        );
        let row = scope
            .db
            .query_row(&sql, (scope.ceiling, id), json_row)
            .optional()?
            .ok_or("item_unavailable")?;
        self.focus = Some(format!("e:{id}"));
        self.seen.insert(id.to_owned());
        self.originals.push(evidence(&row));
        Ok(())
    }

    fn append(&mut self, item: &Selected, sources: Vec<Value>, mut edges: Vec<Value>) -> bool {
        let row = &item.row;
        let node = memory(item);
        let target = format!("m:{}", row.id);
        edges.push(json!({"source":format!("t:{}",row.topic),"target":target,"relation":"topic"}));
        let mut originals = Vec::new();
        // Sources are sorted by (occurrence, ID, start, end). Basis and
        // citation rows for one original collapse into one multi-range edge.
        let mut groups: Vec<(String, Vec<Value>)> = Vec::new();
        for source in sources {
            let id = source["id"].as_str().unwrap();
            if groups.last().is_none_or(|(prev, _)| prev != id) {
                if !self.seen.contains(id) {
                    originals.push(evidence(&source));
                }
                groups.push((id.to_owned(), Vec::new()));
            }
            if !source["start"].is_null() {
                groups
                    .last_mut()
                    .unwrap()
                    .1
                    .push(json!([source["start"], source["end"]]));
            }
        }
        for (id, ranges) in groups {
            let mut edge = json!({"source":format!("e:{id}"),"target":target,"relation":"basis"});
            if let Some(first) = ranges.first() {
                edge["relation"] = json!("cite");
                edge["start"] = first[0].clone();
                edge["end"] = first[1].clone();
                edge["ranges"] = Value::Array(ranges);
            }
            edges.push(edge);
        }
        let cost = size(&node)
            + 2
            + originals
                .iter()
                .chain(&edges)
                .map(|item| size(item) + 1)
                .sum::<usize>();
        if cost > self.remaining {
            return false;
        }
        self.remaining -= cost;
        for source in &originals {
            self.seen
                .insert(source["raw_id"].as_str().unwrap().to_owned());
        }
        self.nodes.push(node);
        self.edges.extend(edges);
        self.originals.extend(originals);
        *self.topics.entry(row.topic.clone()).or_default() += 1;
        true
    }

    fn finish(mut self, scope: &Scope<'_>, selected: &[Selected], total: usize) -> Result<Value> {
        let keys = ids(selected)?;
        let links = links(scope.db, selected, &keys)?;
        self.remaining -= size(&json!(self.originals));
        // Preserve the input order and transfer only the visible previews.
        let sql=format!("SELECT l.pos,l.start,l.end,{EV_FIELDS},substr(e.body,1,281) AS text FROM (
            SELECT i.key AS pos,r.evidence,r.start,r.end FROM json_each(?2) i JOIN refs r ON r.memory=i.value
            UNION ALL SELECT i.key,b.evidence,NULL,NULL FROM json_each(?2) i JOIN memory_basis b ON b.memory=i.value
            ) l JOIN evidence e ON e.id=l.evidence WHERE {DIALOGUE}
            ORDER BY l.pos,e.occurred,e.id,l.start,l.end");
        let mut stmt = scope.db.prepare(&sql)?;
        let mut cursor = stmt.query_map((scope.ceiling, keys), json_row)?;
        let mut next = cursor.next().transpose()?;
        for (i, (row, edges)) in selected.iter().zip(links).enumerate() {
            let mut group = Vec::new();
            while next.as_ref().is_some_and(|source| source["pos"] == i) {
                group.push(next.take().unwrap());
                next = cursor.next().transpose()?;
            }
            if !self.append(row, group, edges) {
                break;
            }
        }
        let shown = self.nodes.len();
        let mut topics = self.topics.into_iter().collect::<Vec<_>>();
        topics.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        for (name, count) in topics {
            self.nodes.push(json!({"id":format!("t:{name}"),"raw_id":name,"label":name,"type":"topic","count":count}));
        }
        self.nodes.extend(self.originals);
        let mut result = json!({"nodes":self.nodes,"edges":self.edges,"total_memories":total,
            "shown_memories":shown,"truncated":total>shown});
        if let Some(focus) = self.focus {
            result["focus"] = json!(focus);
        }
        Ok(result)
    }
}

pub(crate) fn query(scope: &Scope<'_>, data: &Value) -> Result<Value> {
    let limit = data
        .get("limit")
        .map_or(Some(60), Value::as_u64)
        .filter(|n| (1..=120).contains(n))
        .ok_or("invalid_limit")? as usize;
    let filter = Filter::memories(scope, data, "all")?;
    let mut graph = Graph::new();
    let Some(focus) = data["focus_id"].as_str() else {
        let (total, selected) = select(scope, filter, limit, None, None, None)?;
        return graph.finish(scope, &selected, total as usize);
    };
    let mut anchor = filter.clone();
    let p = anchor.bind(focus);
    anchor.predicates.push(format!("m.id={p}"));
    let (_, mut selected) = select(scope, anchor, 1, None, None, None)?;
    if selected.is_empty() {
        graph.anchor(scope, focus)?;
        let mut linked = filter.clone();
        linked.related(focus);
        (_, selected) = select(scope, linked, limit + 1, None, None, None)?;
    } else {
        graph.focus = Some(format!("m:{focus}"));
    }
    let mut total = selected.len();
    selected.truncate(limit);
    let mut start = 0;
    for hop in 0..3 {
        if start == selected.len() || total > limit {
            break;
        }
        let mut frontier = filter.clone();
        neighbors(&mut frontier, &selected, start, hop == 0)?;
        start = selected.len();
        // One extra authorized row detects truncation even when the anchor
        // filled the final slot. Inaccessible neighbors never count.
        let (_, extra) = select(scope, frontier, limit - start + 1, None, None, None)?;
        total += extra.len();
        selected.extend(extra.into_iter().take(limit - start));
    }
    graph.finish(scope, &selected, total)
}

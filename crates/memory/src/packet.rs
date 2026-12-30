//! Budget and outbound filtering apply to the complete serialized JSON response.
use crate::{
    arguments as args, is_fact_key,
    record::Record,
    redact_for_egress, source_span,
    visibility::{Scope, fact},
};
use chrono::{DateTime, Duration, SecondsFormat};
use evernook_storage::{Result, authorize, now, timestamp};
use rusqlite::Connection;
use serde::Serialize;
use serde_json::{Value, json};
use std::io;

struct CountingWriter(usize);

impl io::Write for CountingWriter {
    #[inline]
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0 += buf.len();
        Ok(buf.len())
    }

    #[inline]
    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        self.0 += buf.len();
        Ok(())
    }

    #[inline]
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(crate) fn size<T: Serialize + ?Sized>(value: &T) -> usize {
    // JSON values contain finite numbers and string keys only.
    let mut counter = CountingWriter(0);
    serde_json::to_writer(&mut counter, value).expect("serialize JSON value");
    counter.0
}

/// Compact-JSON packet with exact running UTF-8 byte totals per layer and overall.
pub(crate) struct Packet {
    value: Value,
    bytes: usize,
    layers: Vec<(&'static str, usize)>,
}

impl Packet {
    pub fn new(value: Value, layers: &[&'static str]) -> Self {
        let bytes = size(&value);
        let tracked = layers
            .iter()
            .map(|&layer| (layer, size(&value[layer])))
            .collect();
        let packet = Self {
            value,
            bytes,
            layers: tracked,
        };
        packet.assert_exact();
        packet
    }

    #[inline]
    fn assert_exact(&self) {
        #[cfg(debug_assertions)]
        {
            debug_assert_eq!(
                self.bytes,
                size(&self.value),
                "packet total byte count drift"
            );
            for &(layer, tracked) in &self.layers {
                debug_assert_eq!(
                    tracked,
                    size(&self.value[layer]),
                    "packet layer `{layer}` byte count drift"
                );
            }
        }
    }

    #[inline]
    fn layer_slot(&self, layer: &'static str) -> usize {
        self.layers
            .iter()
            .position(|&(name, _)| name == layer)
            .expect("tracked packet layer")
    }

    #[inline]
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    #[inline]
    pub fn layer_bytes(&self, layer: &'static str) -> usize {
        self.layers[self.layer_slot(layer)].1
    }

    #[inline]
    pub fn value(&self) -> &Value {
        &self.value
    }

    #[inline]
    pub fn into_value(self) -> Value {
        self.assert_exact();
        self.value
    }

    #[inline]
    pub fn layer(&self, layer: &'static str) -> &[Value] {
        self.value[layer].as_array().expect("array layer")
    }

    pub fn set_truncated(&mut self, truncated: bool) {
        let prev = self.value["truncated"].as_bool();
        if prev == Some(truncated) {
            return;
        }
        self.value["truncated"] = Value::Bool(truncated);
        match (prev, truncated) {
            (Some(false), true) => self.bytes -= 1,
            (Some(true), false) => self.bytes += 1,
            _ => self.bytes = size(&self.value),
        }
        self.assert_exact();
    }

    pub fn insert_layer(&mut self, layer: &'static str) {
        let map = self.value.as_object_mut().expect("object packet");
        let non_empty = !map.is_empty();
        if map
            .insert(layer.to_owned(), Value::Array(Vec::new()))
            .is_none()
        {
            // Compact JSON field: [,] "<layer>":[]
            self.bytes += usize::from(non_empty) + size(layer) + 1 + 2;
            self.layers.push((layer, 2));
        } else {
            self.bytes = size(&self.value);
            if let Some(slot) = self.layers.iter().position(|&(name, _)| name == layer) {
                self.layers[slot].1 = 2;
            } else {
                self.layers.push((layer, 2));
            }
        }
        self.assert_exact();
    }

    pub fn remove_empty_layer(&mut self, layer: &'static str) {
        let map = self.value.as_object_mut().expect("object packet");
        if let Some(removed) = map.remove(layer) {
            debug_assert_eq!(removed, Value::Array(Vec::new()));
            let non_empty = !map.is_empty();
            self.bytes -= usize::from(non_empty) + size(layer) + 1 + 2;
            self.layers.retain(|&(name, _)| name != layer);
        }
        self.assert_exact();
    }

    pub fn add(
        &mut self,
        layer: &'static str,
        mut item: Value,
        total: usize,
        limit: usize,
        egress: bool,
        reserve: usize,
    ) -> bool {
        if egress && egress_item(layer, &mut item).is_err() {
            self.set_truncated(true);
            return false;
        }
        let item_bytes = size(&item);
        let slot = self.layer_slot(layer);
        let arr = self.value[layer].as_array_mut().expect("array layer");
        let delta = item_bytes + usize::from(!arr.is_empty());
        if self.layers[slot].1 + delta > limit || self.bytes + delta > total.saturating_sub(reserve)
        {
            self.set_truncated(true);
            return false;
        }
        arr.push(item);
        self.layers[slot].1 += delta;
        self.bytes += delta;
        self.assert_exact();
        true
    }

    pub fn try_push_raw(&mut self, layer: &'static str, item: Value, budget: usize) -> bool {
        let item_bytes = size(&item);
        let slot = self.layer_slot(layer);
        let arr = self.value[layer].as_array_mut().expect("array layer");
        let delta = item_bytes + usize::from(!arr.is_empty());
        if self.bytes + delta > budget {
            return false;
        }
        arr.push(item);
        self.layers[slot].1 += delta;
        self.bytes += delta;
        self.assert_exact();
        true
    }

    pub fn pop(&mut self, layer: &'static str) -> Option<Value> {
        let slot = self.layer_slot(layer);
        let arr = self.value[layer].as_array_mut().expect("array layer");
        let removed = arr.pop()?;
        let delta = size(&removed) + usize::from(!arr.is_empty());
        self.layers[slot].1 -= delta;
        self.bytes -= delta;
        self.assert_exact();
        Some(removed)
    }

    pub fn retain(&mut self, layer: &'static str, keep: impl FnMut(&Value) -> bool) {
        let slot = self.layer_slot(layer);
        let arr = self.value[layer].as_array_mut().expect("array layer");
        let before = arr.len();
        arr.retain(keep);
        if arr.len() != before {
            let new_layer = size(&*arr);
            let old_layer = self.layers[slot].1;
            self.layers[slot].1 = new_layer;
            self.bytes = self.bytes - old_layer + new_layer;
            self.assert_exact();
        }
    }

    pub fn try_set_bool_field(
        &mut self,
        layer: &'static str,
        index: usize,
        field: &str,
        flag: bool,
        budget: usize,
    ) -> bool {
        let slot = self.layer_slot(layer);
        let arr = self.value[layer].as_array_mut().expect("array layer");
        let obj = arr[index].as_object_mut().expect("object item");
        let delta = match obj.get(field) {
            None => usize::from(!obj.is_empty()) + size(field) + 1 + if flag { 4 } else { 5 },
            Some(Value::Bool(prev)) if *prev == flag => return true,
            Some(Value::Bool(false)) => {
                obj.insert(field.to_owned(), Value::Bool(true));
                self.layers[slot].1 -= 1;
                self.bytes -= 1;
                self.assert_exact();
                return true;
            }
            Some(Value::Bool(true)) => 1,
            _ => {
                let prev = obj.insert(field.to_owned(), Value::Bool(flag));
                let new_layer = size(&*arr);
                let old_layer = self.layers[slot].1;
                if self.bytes - old_layer + new_layer > budget {
                    let obj = arr[index].as_object_mut().expect("object item");
                    if let Some(old) = prev {
                        obj.insert(field.to_owned(), old);
                    }
                    return false;
                }
                self.layers[slot].1 = new_layer;
                self.bytes = self.bytes - old_layer + new_layer;
                self.assert_exact();
                return true;
            }
        };
        if self.bytes + delta > budget {
            return false;
        }
        obj.insert(field.to_owned(), Value::Bool(flag));
        self.layers[slot].1 += delta;
        self.bytes += delta;
        self.assert_exact();
        true
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Access {
    pub tier: i64,
    pub budget: usize,
    pub egress: bool,
}

impl Access {
    pub fn read(db: &Connection, token: &str, data: &Value, default: usize) -> Result<Self> {
        let principal = authorize(db, token, "recall")?;
        let egress = args::boolean(data, "egress", true)?;
        let budget = data
            .get("budget")
            .map_or(Some(default as u64), Value::as_u64)
            .filter(|n| (512..=65536).contains(n))
            .ok_or("invalid_arguments")? as usize;
        Ok(Self {
            tier: i64::from(!egress && principal.scopes.contains("private")),
            budget,
            egress,
        })
    }
}

fn safe_slot(layer: &str, slot: &str) -> bool {
    match layer {
        "soul" => matches!(
            slot,
            "owner"
                | "tone"
                | "voice"
                | "identity"
                | "boundary"
                | "boundaries"
                | "address"
                | "greeting"
                | "order"
        ),
        "user" => matches!(
            slot,
            "owner" | "answer_detail" | "answer_format" | "technology_tool" | "general_interest"
        ),
        _ => false,
    }
}

pub(crate) fn egress_item(layer: &str, item: &mut Value) -> Result<()> {
    item["text"] = json!(redact_for_egress(args::string(item, "text")?)?);
    let keep = item["slot"]
        .as_str()
        .is_some_and(|slot| safe_slot(layer, slot));
    let map = item.as_object_mut().ok_or("invalid_arguments")?;
    for key in ["entry", "session", "branch"] {
        map.remove(key);
    }
    if !keep {
        map.remove("slot");
    }
    if item["kind"] == "fact" {
        item["fact_key"] = json!(format!("fact:{}", args::string(item, "id")?));
    }
    Ok(())
}

pub(crate) fn add_quotes(
    db: &Connection,
    packet: &mut Packet,
    id: &str,
    access: Access,
    reserve: usize,
) -> Result<bool> {
    let mut stmt = db.prepare_cached(
        "SELECT e.id,e.role,e.occurred,e.body,r.start,r.end FROM refs r
        JOIN evidence e ON e.id=r.evidence WHERE r.memory=? AND e.hidden=0 AND e.privacy<=?
        ORDER BY e.occurred,e.id,r.start,r.end",
    )?;
    let mut refs = stmt.query((id, access.tier))?;
    let mut fit = true;
    while let Some(r) = refs.next()? {
        let start = r.get::<_, u32>(4)? as usize;
        let end = r.get::<_, u32>(5)? as usize;
        let body = r.get::<_, String>(3)?;
        let Ok(quote) = source_span(&body, start, end, access.egress) else {
            packet.set_truncated(true);
            fit = false;
            continue;
        };
        let item = json!({"id":r.get::<_,String>(0)?,"role":r.get::<_,String>(1)?,
            "occurred_at":r.get::<_,String>(2)?,"start":start,"end":end,"text":quote});
        fit &= packet.add(
            "quotes",
            item,
            access.budget,
            access.budget,
            access.egress,
            reserve,
        );
    }
    Ok(fit)
}

fn with_quotes(db: &Connection, result: &mut Value, row: &Record, access: Access) -> Result<()> {
    // "true" is one byte shorter than "false". Allow the exact last byte
    // for partial packets and only mark the final result whole if it fits.
    result["truncated"] = json!(true);
    let mut item = row.item(db)?;
    if access.egress && egress_item("items", &mut item).is_err() {
        return Ok(());
    }
    result["fact"] = item;
    if size(result) > access.budget {
        result["fact"] = Value::Null;
        return Ok(());
    }
    let mut packet = Packet::new(result.take(), &["quotes"]);
    if add_quotes(db, &mut packet, &row.id, access, 0)? {
        packet.set_truncated(false);
        if packet.bytes() > access.budget {
            packet.set_truncated(true);
            let popped = packet.pop("quotes");
            *result = packet.into_value();
            if popped.is_none() {
                result["fact"] = Value::Null;
            }
            return Ok(());
        }
    }
    *result = packet.into_value();
    Ok(())
}

pub(crate) fn before(instant: &str) -> Option<String> {
    let instant = DateTime::parse_from_rfc3339(instant)
        .ok()?
        .checked_sub_signed(Duration::microseconds(1))?;
    timestamp(&instant.to_rfc3339_opts(SecondsFormat::Micros, false)).ok()
}

fn times(data: &Value) -> Result<(String, String)> {
    let instant = |key| {
        args::optional(data, key)?
            .map(timestamp)
            .transpose()
            .map(|s| s.unwrap_or_else(now))
    };
    Ok((instant("valid_at")?, instant("known_at")?))
}

pub(crate) fn local_fact(db: &Connection, token: &str, data: &Value) -> Result<Value> {
    args::fields(data, &["slot"], &["valid_at", "known_at"])?;
    let principal = authorize(db, token, "recall")?;
    let slot = args::key(data, "slot")?;
    let (valid, known) = times(data)?;
    let tier = i64::from(principal.scopes.contains("private"));
    match fact(db, slot, &valid, &known, tier, false)? {
        Some(row) => row.item(db),
        None => Ok(Value::Null),
    }
}

pub(crate) fn read_fact(db: &Connection, token: &str, data: &Value) -> Result<Value> {
    args::fields(
        data,
        &["slot"],
        &[
            "valid_at",
            "known_at",
            "previous",
            "previous_for",
            "exclude_evidence",
            "include_quotes",
            "budget",
            "egress",
        ],
    )?;
    let access = Access::read(db, token, data, 8192)?;
    let mut slot = args::key(data, "slot")?.to_owned();
    let previous = args::boolean(data, "previous", false)?;
    let query = args::optional(data, "previous_for")?;
    let exclude = args::optional(data, "exclude_evidence")?;
    if query.is_some()
        && (!access.egress
            || !previous
            || !is_fact_key(&slot)
            || !data["known_at"].is_null()
            || !data["valid_at"].is_null())
        || exclude.is_some() && query.is_none()
    {
        return Err("invalid_arguments".into());
    }
    let quotes = args::boolean(data, "include_quotes", false)?;
    let mut result = json!({"fact":null,"truncated":false});
    if quotes {
        result["quotes"] = json!([]);
    }
    let (valid, known) = times(data)?;
    let scope = Scope::new(db, &valid, access.tier, exclude);
    if let Some(id) = exclude
        && !crate::record::exists(
            db,
            "SELECT 1 FROM evidence WHERE id=?1 AND role='user' AND body=?2 AND hidden=0 AND privacy<=?3",
            (id, query, access.tier),
        )?
    {
        return Ok(result);
    }
    if is_fact_key(&slot) {
        let Some(anchor) = scope
            .readable(&slot[5..])?
            .filter(|m| m.kind == "fact" && m.state == "active")
        else {
            return Ok(result);
        };
        slot = anchor.slot;
    }
    let Some(mut row) = fact(db, &slot, &valid, &known, access.tier, false)? else {
        return Ok(result);
    };
    if previous {
        // A correction changes what was true then. Following target directly
        // would expose a retracted statement from the same effective instant.
        let Some(instant) = before(&row.valid) else {
            return Ok(result);
        };
        let Some(prior) = fact(db, &slot, &instant, &known, access.tier, false)? else {
            return Ok(result);
        };
        if matches!(prior.action.as_str(), "dispute" | "retract") {
            return Ok(result);
        }
        if let Some(query) = query
            && !crate::originals::history::allows(
                &scope,
                query,
                args::string(data, "slot")?,
                &row,
                &prior,
                quotes,
            )?
        {
            return Ok(result);
        }
        row = prior;
    }
    if quotes {
        with_quotes(db, &mut result, &row, access)?;
    } else {
        let mut frame = Packet::new(json!({"items":[],"truncated":false}), &["items"]);
        frame.add(
            "items",
            row.item(db)?,
            access.budget,
            access.budget,
            access.egress,
            1,
        );
        let mut frame = frame.into_value();
        result["fact"] = frame["items"][0].clone();
        result["truncated"] = frame["truncated"].take();
    }
    if query.is_some() {
        if result["fact"].is_object() {
            result["fact"]["historical"] = Value::Bool(true);
        }
        // A marked value and any requested quote are one answer. Avoid
        // presenting a partial answer as a completed history check.
        if result["truncated"] == true || size(&result) > access.budget {
            result["truncated"] = Value::Bool(true);
            result["fact"] = Value::Null;
            if quotes {
                result["quotes"] = json!([]);
            }
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vec_len(value: &Value) -> usize {
        serde_json::to_vec(value).unwrap().len()
    }

    #[test]
    fn counting_writer_matches_serde_json_to_vec_len() {
        let samples = [
            json!(null),
            json!(true),
            json!(false),
            json!(0),
            json!(-1234567890i64),
            json!("plain ascii"),
            json!("中文、emoji🧭、quotes\"and\\slash\n\t\r"),
            json!({"a":[1,2,{"nested":"值","flag":false}],"empty":[]}),
        ];
        for value in samples {
            assert_eq!(size(&value), vec_len(&value));
        }
    }

    #[test]
    fn packet_running_byte_counts_stay_exact_across_tight_budgets_and_truncation() {
        let template = json!({
            "budget_unit": "utf8_bytes",
            "soul": [],
            "user": [],
            "active": [],
            "care": [],
            "memories": [],
            "evidence": [],
            "truncated": false,
            "retrieval": "lexical"
        });
        let item_a = json!({"id":"m1","kind":"fact","slot":"gate","text":"东门集合","sources":[]});
        let item_b = json!({"id":"m2","kind":"fact","slot":"code","text":"编号 \"JM-735\"\n核对","sources":[]});
        let base_len = vec_len(&template);

        // Sweep every exact byte boundary around adding 0, 1, and 2 items + topic_index.
        for budget in base_len.saturating_sub(2)..=(base_len + 420) {
            let mut packet = Packet::new(
                template.clone(),
                &["soul", "user", "active", "care", "memories", "evidence"],
            );
            assert_eq!(packet.bytes(), vec_len(packet.value()));

            let added_a = packet.add("memories", item_a.clone(), budget, budget, false, 1);
            assert_eq!(packet.bytes(), vec_len(packet.value()));
            assert_eq!(
                packet.layer_bytes("memories"),
                vec_len(&packet.value()["memories"])
            );
            if added_a {
                assert!(packet.bytes() <= budget.saturating_sub(1));
                assert!(
                    packet.try_set_bool_field("memories", 0, "check_previous", true, budget)
                        == (packet.value()["memories"][0].get("check_previous")
                            == Some(&json!(true)))
                );
                assert_eq!(packet.bytes(), vec_len(packet.value()));
            }

            let added_b = packet.add("memories", item_b.clone(), budget, budget, false, 1);
            assert_eq!(packet.bytes(), vec_len(packet.value()));
            if added_b {
                assert!(packet.bytes() <= budget.saturating_sub(1));
            }
            if !added_a || !added_b {
                assert_eq!(packet.value()["truncated"], json!(true));
            }

            // Test retain and pop byte tracking.
            if packet.layer("memories").len() == 2 {
                packet.retain("memories", |v| v["id"] == "m1");
                assert_eq!(packet.bytes(), vec_len(packet.value()));
                assert_eq!(
                    packet.layer_bytes("memories"),
                    vec_len(&packet.value()["memories"])
                );
            }

            // Test topic_index insertion/removal and raw push parity.
            packet.insert_layer("topic_index");
            assert_eq!(packet.bytes(), vec_len(packet.value()));
            if packet.bytes() >= budget {
                packet.remove_empty_layer("topic_index");
                assert_eq!(packet.bytes(), vec_len(packet.value()));
            } else {
                let row =
                    json!({"topic":"工作项目","count":2,"updated_at":"2026-01-01T00:00:00+00:00"});
                let _ = packet.try_push_raw("topic_index", row, budget);
                assert_eq!(packet.bytes(), vec_len(packet.value()));
                assert!(packet.bytes() <= budget);
            }

            // Verify "false" (5 bytes) vs "true" (4 bytes) exact 1-byte transition.
            let was_truncated = packet.value()["truncated"].as_bool().unwrap();
            packet.set_truncated(!was_truncated);
            assert_eq!(packet.bytes(), vec_len(packet.value()));
            packet.set_truncated(was_truncated);
            assert_eq!(packet.bytes(), vec_len(packet.value()));

            let final_val = packet.into_value();
            if added_a || added_b {
                assert!(vec_len(&final_val) <= budget);
            }
        }
    }
}

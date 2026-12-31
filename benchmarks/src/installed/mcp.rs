use super::{PRIVATE, Process, Result, ensure, text};
use serde_json::{Value, json};
use std::{collections::HashSet, path::Path};

pub(super) struct Reader {
    process: Process,
    next: u64,
}

impl Reader {
    pub(super) fn start(home: &Path, mcp: &Path, config: &Value) -> Result<Self> {
        let args = config["args"]
            .as_array()
            .ok_or("missing_mcp_arguments")?
            .iter()
            .map(text)
            .collect::<Result<Vec<_>>>()?;
        let mut client = Self {
            process: Process::start(home, mcp, &args)?,
            next: 0,
        };
        let init = client.rpc(
            "initialize",
            json!({"protocolVersion":"2025-06-18","capabilities":{},
            "clientInfo":{"name":"installed-smoke","version":"1"}}),
        )?;
        ensure(
            init["protocolVersion"] == "2025-06-18"
                && init["serverInfo"]["version"] == env!("CARGO_PKG_VERSION"),
            "mcp_version",
        )?;
        client
            .process
            .send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))?;
        let list = client.rpc("tools/list", json!({}))?;
        let tools = list["tools"].as_array().ok_or("missing_tools")?;
        let names = tools
            .iter()
            .map(|v| text(&v["name"]))
            .collect::<Result<HashSet<_>>>()?;
        ensure(
            tools.len() == 6
                && names
                    == HashSet::from([
                        "recall",
                        "read_fact",
                        "read_topic",
                        "memory_map",
                        "read_items",
                        "entity",
                    ])
                && tools
                    .iter()
                    .all(|t| t["annotations"]["readOnlyHint"] == true),
            "mcp_tools",
        )?;
        Ok(client)
    }

    fn rpc(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next += 1;
        let mut response = self
            .process
            .request(json!({"jsonrpc":"2.0","id":self.next,"method":method,"params":params}))?;
        ensure(
            response["id"] == self.next
                && response["jsonrpc"] == "2.0"
                && !response.to_string().contains(PRIVATE),
            "invalid_or_private_mcp_reply",
        )?;
        Ok(response["result"].take())
    }

    fn tool(&mut self, name: &str, arguments: Value) -> Result<Value> {
        let reply = self.rpc("tools/call", json!({"name":name,"arguments":arguments}))?;
        ensure(
            reply["isError"] == false && reply["content"][0]["type"] == "text",
            "mcp_read_failed",
        )?;
        text(&reply["content"][0]["text"])?;
        Ok(reply)
    }

    pub(super) fn recall(&mut self, query: &str, deep: bool) -> Result<String> {
        let reply = self.tool("recall", json!({"query":query,"deep":deep}))?;
        Ok(text(&reply["content"][0]["text"])?.to_string())
    }

    pub(super) fn absent(&mut self, key: &str, deep: bool) -> Result<bool> {
        // Check structured receipts too. A hidden value must not appear in
        // a secondary part even when the displayed text looks correct.
        let result = self.tool("recall", json!({"query":key,"deep":deep}))?;
        Ok(!result.to_string().contains(key))
    }

    fn fact(&mut self, current: &str, previous: bool) -> Result<String> {
        let recall = self.tool("recall", json!({"query":"合成样张编号"}))?;
        let key = format!("fact:{current}");
        ensure(
            recall["structuredContent"]["fact_keys"] == json!([key]),
            "fact_key_mismatch",
        )?;
        let fact = self.tool(
            "read_fact",
            json!({"slot":key,"previous":previous,"include_quotes":true}),
        )?;
        Ok(text(&fact["content"][0]["text"])?.to_string())
    }

    pub(super) fn verify(
        &mut self,
        desktop: &Process,
        mut current: String,
        source: &str,
    ) -> Result<()> {
        ensure(
            self.fact(&current, false)?.contains("VP-993"),
            "missing_original_fact",
        )?;
        for (action, number) in [("correct", "VP-994"), ("change", "VP-995")] {
            let revise = json!({"op":"revise","id":current,"action":action,"text":format!("合成样张编号 {number}")});
            let pending = desktop.request(revise.clone())?;
            let item = text(&pending["id"])?;
            let replay = desktop.request(revise)?;
            ensure(
                pending["state"] == "pending" && replay["id"] == item && replay["created"] == false,
                "revision_not_idempotent",
            )?;
            let detail = desktop.request(json!({"op":"inspect","id":item}))?;
            ensure(
                detail["target"]["id"] == current && detail["action"] == action,
                "wrong_revision_target",
            )?;
            ensure(
                !self.fact(&current, false)?.contains(number),
                "revision_visible_without_approval",
            )?;
            current = item.into();
            ensure(
                desktop.request(json!({"op":"decide","id":current,"accept":true}))?["accepted"]
                    == true,
                "revision_approval_failed",
            )?;
            ensure(
                self.fact(&current, false)?.contains(number),
                "missing_current_revision",
            )?;
            let history = self.fact(&current, true)?;
            ensure(
                !history.contains("VP-993") && history.contains("VP-994") == (action == "change"),
                "incorrect_fact_history",
            )?;
            for deep in [false, true] {
                let hits = self.recall("合成样张编号", deep)?;
                ensure(
                    hits.contains(number)
                        && !hits.contains("VP-993")
                        && (action != "change" || !hits.contains("VP-994")),
                    "superseded_result",
                )?;
            }
        }
        let original = desktop.request(json!({"op":"inspect","id":source}))?;
        let other = &original["partner"];
        ensure(
            other["role"] == "assistant" && text(&other["text"])?.contains("VP-993"),
            "unpaired_source",
        )?;
        let withdrawal =
            desktop.request(json!({"op":"withdraw","id":source,"partner":other["id"]}))?;
        ensure(
            withdrawal["hidden"] == 2
                && desktop.request(json!({"op":"review","state":"evidence","search":"VP-993"}))?["items"]
                    == json!([])
                && self.absent("VP-993", true)?,
            "pair_withdrawal_failed",
        )
    }

    pub(super) fn close(self) -> Result<()> {
        self.process.close(None)
    }
}

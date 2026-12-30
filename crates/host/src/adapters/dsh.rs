//! dsh loads a JSON patch. The optional trial patch adds the per-turn guard;
//! the ordinary patch leaves the host's other tools alone.
use std::path::Path;

use evernook_storage::Result;
use serde_json::{Value, json};

use super::{CaptureMode, HostAdapter, McpLaunch, Snippet, path_text, pretty};

pub const DSH_TRIAL_GUARD: &str = include_str!("../../../../examples/dsh_trial_guard.mjs");
const TRIAL_FILE: &str = "dsh-trial.json";
const GUARD_FILE: &str = "dsh_trial_guard.mjs";

fn server(mcp: &McpLaunch) -> Value {
    json!({"id":"evernook-recall","name":"@deepseek-ai/dsh-mcp-client",
        "config":{"serverName":"evernook","transport":"stdio","failOnStartupError":true,
            "command":mcp.command,"args":mcp.args}})
}

pub(crate) fn trial(
    executable: &Path,
    guard: &Path,
    token_file: &Path,
    port: u16,
) -> Result<Value> {
    if [executable, guard, token_file]
        .iter()
        .any(|p| !p.is_absolute())
    {
        return Err("absolute_runtime_path_required".into());
    }
    let mcp = McpLaunch::new(executable, token_file, port)?;
    Ok(
        json!([{"insert":[{"id":"trial-text-tools","name":path_text(guard)?.replace('\\',"/")},
        server(&mcp)]}]),
    )
}

pub(super) struct Dsh;
pub(super) static DSH: Dsh = Dsh;

impl HostAdapter for Dsh {
    fn id(&self) -> &'static str {
        "dsh"
    }
    fn display_name(&self) -> &'static str {
        "dsh"
    }
    fn config_file(&self) -> &'static str {
        "dsh.json"
    }
    fn config_target(&self) -> &'static str {
        "dsh web --patch <dsh.json 的完整路径>"
    }
    fn render_config(&self, mcp: &McpLaunch) -> Result<String> {
        pretty(&json!([{"insert":[server(mcp)]}]))
    }
    fn capture_modes(&self) -> &'static [CaptureMode] {
        &[CaptureMode::LogSync, CaptureMode::Submit]
    }
    fn companions(&self, executable: &Path, folder: &Path, port: u16) -> Result<Vec<Snippet>> {
        let patch = trial(
            executable,
            &folder.join(GUARD_FILE),
            &folder.join("recall.token"),
            port,
        )?;
        Ok(vec![
            (TRIAL_FILE, pretty(&patch)?),
            (GUARD_FILE, DSH_TRIAL_GUARD.to_owned()),
        ])
    }
    fn profile_fields(&self) -> &'static [(&'static str, &'static str)] {
        &[("trial", TRIAL_FILE)]
    }
    fn verify_hint(&self) -> &'static str {
        "dsh --profile web --dump-config 在本机核对合并后的插件；在下方单独选择一份完整日志，才会开始采集。"
    }
    fn docs(&self) -> &'static [&'static str] {
        &[]
    }
}

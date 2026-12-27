//! Synthetic acceptance only. No discovery of desktop settings, configured
//! hosts, external datasets or existing ledger directories.

mod dialogue;
mod fixture;
mod scenes;

use evernook_storage::Result;
use serde_json::{Value, json};
use std::{collections::HashSet, path::PathBuf, time::Duration};

const TIMEOUT: Duration = Duration::from_secs(120);
const USAGE: &str =
    "evernook-scenarios [all|long|persona|reminders|negation|correction|change|scenes]
    [--controls] [--plan-first] [--offline | --live [--dsh-entry ABS] [--mcp ABS]]
Defaults to all checks offline with synthetic ledgers and loopback models.
scenes runs three same-question cases. --controls adds four variants (included in all).
--plan-first checks an independent text-only decision before allowing recall.
--live is billable, requires DEEPSEEK_API_KEY and an absolute dsh bin.js path
(except persona). The scenes group also needs a path to evernook-mcp.";

#[derive(Default)]
struct Options {
    suite: String,
    live: bool,
    entry: Option<PathBuf>,
    mcp: Option<PathBuf>,
    controls: bool,
    plan: bool,
}

impl Options {
    fn parse(mut args: impl Iterator<Item = String>) -> Result<Self> {
        let mut opt = Self::default();
        let mut seen = HashSet::new();
        while let Some(item) = args.next() {
            if !seen.insert(item.clone()) {
                return Err("duplicate_argument".into());
            }
            match item.as_str() {
                "--offline" if !opt.live => (),
                "--live" if !seen.contains("--offline") => opt.live = true,
                "--plan-first" => opt.plan = true,
                "--controls" => opt.controls = true,
                "--dsh-entry" => opt.entry = Some(args.next().ok_or("missing_entry")?.into()),
                "--mcp" => opt.mcp = Some(args.next().ok_or("missing_mcp")?.into()),
                "all" | "long" | "persona" | "reminders" | "negation" | "correction" | "change"
                | "scenes"
                    if opt.suite.is_empty() =>
                {
                    opt.suite = item
                }
                _ => return Err("invalid_argument".into()),
            }
        }
        if opt.suite.is_empty() {
            opt.suite = "all".into()
        }
        let scenes = matches!(opt.suite.as_str(), "all" | "scenes");
        if !scenes && (opt.controls || opt.plan) {
            return Err("scene_flag_outside_scene_suite".into());
        }
        opt.controls |= opt.suite == "all";
        if opt.entry.is_some() != (opt.live && opt.suite != "persona")
            || opt.mcp.is_some() != (opt.live && scenes)
        {
            return Err("live_mode_and_host_paths_must_match_suite".into());
        }
        if [&opt.entry, &opt.mcp]
            .into_iter()
            .flatten()
            .any(|p| !p.is_absolute() || !p.is_file())
        {
            return Err("absolute_host_files_required".into());
        }
        Ok(opt)
    }
}

fn check(ok: bool, why: &str) -> Result<()> {
    if !ok {
        return Err(why.into());
    }
    Ok(())
}

fn rows<'a>(bundle: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    bundle[key].as_array().into_iter().flatten()
}

fn text(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| "missing_text".into())
}

pub fn run(args: impl Iterator<Item = String>) -> Result<()> {
    let args: Vec<_> = args.collect();
    if args == ["--help"] || args == ["-h"] {
        println!("{USAGE}");
        return Ok(());
    }
    let opt = Options::parse(args.into_iter())?;
    if opt.live && std::env::var_os("DEEPSEEK_API_KEY").is_none_or(|v| v.is_empty()) {
        return Err("live_mode_requires_deepseek_key".into());
    }
    let mode = if opt.live { "live" } else { "offline" };
    let mut passed = 0;
    for name in [
        "long",
        "negation",
        "correction",
        "change",
        "persona",
        "scenes",
    ] {
        if opt.suite != "all"
            && opt.suite != name
            && !(opt.suite == "reminders" && matches!(name, "negation" | "correction" | "change"))
        {
            continue;
        }
        println!("{}", json!({"mode":mode,"suite":name,"status":"started"}));
        if name == "scenes" {
            scenes::run(&opt)?
        } else {
            dialogue::run(name, &opt)?
        }
        passed += 1;
        println!("{}", json!({"mode":mode,"suite":name,"status":"passed"}));
    }
    println!("{}", json!({"mode":mode,"passed":passed}));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opt_in_is_explicit_and_limits_external_capabilities() {
        for args in [
            &["--dsh-entry", "entry.js"][..],
            &["--mcp", "evernook-mcp"],
            &["--live", "scenes"],
            &["--live", "long", "--dsh-entry", "relative.js"],
            &["--live", "--offline"],
            &["--offline", "--live"],
            &["--ledger", "anything"],
            &["long", "--controls"],
            &["reminders", "--plan-first"],
            &["long", "--live", "--live"],
        ] {
            assert!(Options::parse(args.iter().map(|s| s.to_string())).is_err());
        }
    }

    #[test]
    fn offline_synthetic_jobs_and_turns() -> Result<()> {
        run(std::iter::empty())
    }

    #[test]
    fn planned_follow_ups_and_controls() -> Result<()> {
        run(["scenes", "--controls", "--plan-first"]
            .into_iter()
            .map(String::from))
    }
}

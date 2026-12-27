//! Review only the routes the core will be allowed to use for this session.
use crate::{
    trial::{Trial, read_file},
    web::Artifact,
};
use evernook_models::Models;
use evernook_storage::Result;
use serde_json::Value;
use std::{
    collections::BTreeSet,
    env,
    io::{self, IsTerminal, Write},
};

const INVALID: &str = "invalid_provider_config";

fn destinations(
    config: &Value,
    mode: &str,
    key_valid: impl Fn(&str) -> bool,
) -> Result<BTreeSet<String>> {
    let providers = config["providers"].as_object().ok_or(INVALID)?;
    let remote = config["remote_tasks"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    if mode == "normal"
        && (providers.len() != 2
            || remote.len() != 2
            || !["micro", "dream"].iter().all(|task| {
                remote.iter().any(|name| name == task)
                    && providers
                        .get(*task)
                        .and_then(Value::as_object)
                        .is_some_and(|v| v.len() == 1 && v.contains_key("remote"))
            }))
    {
        return Err("normal_routes_required".into());
    }
    let mut selected = BTreeSet::new();
    for (task, routes) in providers {
        for tier in ["Normal", "Private"] {
            let cloud = tier == "Normal"
                && remote.iter().any(|name| name == task)
                && routes.get("remote").is_some();
            let Some(provider) = routes.get(if cloud { "remote" } else { "local" }) else {
                continue;
            };
            if let Some(key) = provider["key_env"].as_str()
                && !key_valid(key)
            {
                return Err("provider_key_unavailable".into());
            }
            // Models::new already validated the actual transport URI and
            // rejected user info, credentials, redirects and insecure routes.
            let host = provider["base_url"]
                .as_str()
                .and_then(|url| url.split_once("://"))
                .and_then(|(_, rest)| rest.split('/').next())
                .ok_or(INVALID)?;
            let target = if cloud { "远端" } else { "本机" };
            selected.insert(format!("{task}/{tier}  {target} {host}"));
        }
    }
    if selected.is_empty() {
        return Err("no_enabled_routes".into());
    }
    Ok(selected)
}

fn prepare(
    trial: &Trial,
    mode: &str,
    key_valid: impl Fn(&str) -> bool,
    confirm: impl FnOnce(&BTreeSet<String>) -> Result<()>,
) -> Result<Models> {
    let file = match mode {
        "off" => return Models::new(&trial.book, None),
        "normal" => "models.normal.json",
        "configured" => "models.json",
        _ => return Err("invalid_processing".into()),
    };
    let raw = read_file(&trial.root.join(file), 32768)?;
    let config: Value = serde_json::from_slice(raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw))
        .map_err(|_| INVALID)?;
    // Load one private snapshot, then discard it before asking. Mutating the
    // user's config while the prompt is open cannot change the selected router.
    let snapshot = Artifact::new(trial, "routes.json", &serde_json::to_vec(&config)?)?;
    let models = Models::new(&trial.book, Some(&snapshot.path))?;
    drop(snapshot);
    let routes = destinations(&config, mode, key_valid)?;
    confirm(&routes)?;
    Ok(models)
}

pub fn reviewed(trial: &Trial, mode: &str) -> Result<Models> {
    if mode != "off" && !(io::stdin().is_terminal() && io::stderr().is_terminal()) {
        return Err("trusted_terminal_required".into());
    }
    prepare(
        trial,
        mode,
        |name| {
            env::var(name).is_ok_and(|key| {
                !key.is_empty() && key.len() <= 4096 && key.bytes().all(|c| c.is_ascii_graphic())
            })
        },
        |routes| {
            eprintln!(
                "本次试用将处理待办任务和新增内容，普通原话及相关背景可能发送至以下远端服务并产生费用。"
            );
            for route in routes {
                eprintln!("{route}");
            }
            eprint!("仅本次启用请输入 {mode}，其他输入取消 > ");
            io::stderr().flush()?;
            let mut answer = String::new();
            io::stdin().read_line(&mut answer)?;
            if answer.trim() != mode {
                return Err("confirmation_required".into());
            }
            Ok(())
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use evernook_storage::write_private;
    use serde_json::json;
    #[test]
    fn daily_approval_is_per_invocation_and_can_only_select_remote_normal_routes() {
        let home = tempfile::tempdir().unwrap();
        let trial = Trial::setup(&home.path().join("standalone")).unwrap();
        let file = trial.root.join("models.normal.json");
        write_private(&file, b"{").unwrap();
        write_private(&trial.root.join("models.json"), b"{").unwrap();
        prepare(&trial, "off", |_| panic!(), |_| panic!()).unwrap();
        let provider = json!({"base_url":"https://example.invalid/v1","model":"fixture","key_env":"SYNTHETIC_KEY","remote":true});
        let config = json!({"providers":{"micro":{"remote":provider},"dream":{"remote":provider}},"remote_tasks":["dream","micro"]});
        let write = |doc: &Value| write_private(&file, doc.to_string().as_bytes()).unwrap();
        write(&config);
        assert!(prepare(&trial, "normal", |_| false, |_| panic!()).is_err());
        assert!(
            prepare(
                &trial,
                "normal",
                |_| true,
                |_| Err("confirmation_required".into())
            )
            .is_err()
        );
        let model = prepare(
            &trial,
            "normal",
            |k| k == "SYNTHETIC_KEY",
            |dest| {
                assert_eq!(dest.len(), 2);
                assert!(
                    dest.iter()
                        .all(|s| s.ends_with("/Normal  远端 example.invalid"))
                );
                write(&json!({}));
                Ok(())
            },
        )
        .unwrap();
        drop(model);
        assert!(prepare(&trial, "normal", |_| true, |_| panic!()).is_err());
        let mut extra = config.clone();
        extra["providers"]["micro"]["local"] =
            json!({"base_url":"http://127.0.0.1:1","model":"fixture"});
        write(&extra);
        assert!(prepare(&trial, "normal", |_| true, |_| panic!()).is_err());
        extra["remote_tasks"] = json!(["micro"]);
        write(&extra);
        assert!(prepare(&trial, "normal", |_| true, |_| panic!()).is_err());
        extra["remote_tasks"] = json!([]);
        write_private(
            &trial.root.join("models.json"),
            extra.to_string().as_bytes(),
        )
        .unwrap();
        prepare(
            &trial,
            "configured",
            |_| panic!(),
            |routes| {
                assert_eq!(routes.len(), 2);
                assert!(routes.iter().all(|s| s.ends_with("127.0.0.1:1")));
                Ok(())
            },
        )
        .unwrap();
    }
}

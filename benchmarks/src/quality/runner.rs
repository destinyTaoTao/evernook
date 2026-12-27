use super::{
    cases,
    core::Core,
    metadata,
    observation::{observe_turn, sample},
    seed,
};
use evernook_host::{DSH_TRIAL_GUARD, dsh_command, dsh_trial_config, execute_dsh};
use evernook_storage::{
    Ledger, Result, create_private_file, external, provision_private_directory, write_private,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const OBSERVER: &str = include_str!("../../../scripts/dsh_profile_observer.mjs");
const INVALID: &str = "invalid_benchmark_input";
const REQUIRED: &str = "dsh_model_key_required";

pub struct Batch {
    pub entry: PathBuf,
    /// A release core or an explicit, frozen reference fixture adapter.
    pub core: PathBuf,
    pub attempt: u32,
    pub offline: bool,
    pub control: bool,
}

fn sha(data: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(data))
}
fn emit(file: &mut fs::File, value: &Value) -> Result<()> {
    serde_json::to_writer(&mut *file, value)?;
    file.write_all(b"\n")?;
    file.flush()?;
    Ok(())
}

fn exposed_case(mut case: Value) -> Value {
    let object = case.as_object_mut().unwrap();
    for internal in ["closed", "current_terms", "control_target"] {
        object.remove(internal);
    }
    case
}
fn private_artifact(root: &Path, name: &str, body: &str) -> Result<PathBuf> {
    let path = root.join(name);
    write_private(&path, body.as_bytes())?;
    Ok(path)
}
fn access(case: &Value, control: bool, offline: bool) -> &'static str {
    if case["closed"] == "number" {
        "number"
    } else if case["route"] == "history" && !offline {
        "history"
    } else if !control
        && case["current_terms"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
    {
        "current"
    } else {
        "targeted"
    }
}
fn as_path(p: &Path) -> Result<String> {
    Ok(p.to_str().ok_or(INVALID)?.replace('\\', "/"))
}

struct Plugins {
    guard: PathBuf,
    observer: PathBuf,
}
impl Plugins {
    fn prepare(&self, dir: &Path, exe: &Path, port: u16) -> Result<()> {
        let token = dir.join("memory").join("read.token");
        let mut patch = dsh_trial_config(exe, &self.guard, &token, port)?;
        let list = patch[0]["insert"].as_array_mut().ok_or(INVALID)?;
        list[0]["id"] = json!("trial-guard");
        list[1]["id"] = json!("memory");
        let expected = exe.with_file_name(format!("evernook-mcp{}", env::consts::EXE_SUFFIX));
        if list[1]["config"]["command"] != serde_json::to_value(expected)? {
            return Err("dedicated_mcp_required".into());
        }
        let observer = json!({"id":"profile-observer","name":as_path(&self.observer)?});
        let setup = json!([{"insert":[list[0],observer]}]);
        list.push(observer);
        private_artifact(dir, "setup.json", &setup.to_string())?;
        private_artifact(dir, "recall.json", &patch.to_string())?;
        Ok(())
    }
}

impl Batch {
    fn validate(&self) -> Result<()> {
        if !matches!(self.attempt, 1 | 2)
            || [&self.core, &self.entry]
                .iter()
                .any(|p| !p.is_absolute() || !p.is_file())
        {
            return Err(INVALID.into());
        }
        if !self.offline && env::var_os("DEEPSEEK_API_KEY").is_none_or(|k| k.is_empty()) {
            return Err(REQUIRED.into());
        }
        Ok(())
    }

    pub fn run(&self, output: &Path) -> Result<()> {
        self.validate()?;
        if !output.is_absolute() {
            return Err(INVALID.into());
        }
        let parent = output.parent().ok_or(INVALID)?;
        if !parent.try_exists()? {
            provision_private_directory(parent)?;
        }
        let output = external(output)?;
        let mut log = create_private_file(&output)?;
        let temp = tempfile::Builder::new()
            .prefix("evernook-quality-")
            .tempdir()?;
        let root = external(&temp.path().join("run"))?;
        provision_private_directory(&root)?;
        // Both guards are pinned by hash. Git autocrlf must not change their bytes.
        let guard = if self.control {
            fs::read_to_string(self.core.with_file_name("dsh_trial_guard.mjs"))?
        } else {
            DSH_TRIAL_GUARD.to_owned()
        }
        .replace("\r\n", "\n");
        let observer = OBSERVER.replace("\r\n", "\n");
        let plugins = Plugins {
            guard: private_artifact(&root, "guard.mjs", &guard)?,
            observer: private_artifact(&root, "observer.mjs", &observer)?,
        };
        let cases = cases();
        let mut manifest = metadata();
        let mcp = self
            .core
            .with_file_name(format!("evernook-mcp{}", env::consts::EXE_SUFFIX));
        let extra = json!({"type":"manifest","preflight_only":self.offline,"matched_profiles":true,
            "guard_sha256":sha(&guard),"observer_sha256":sha(&observer),
            "script_sha256":sha(fs::read(env::current_exe()?)?),"core_sha256":sha(fs::read(&self.core)?),
            "mcp_sha256":sha(fs::read(mcp)?),"entry_sha256":sha(fs::read(&self.entry)?),
            "prior_guard":self.control,"attempt":self.attempt,"permission_mode":"read-only","approval_policy":"never",
            "cases":cases.iter().cloned().map(exposed_case).collect::<Vec<_>>()});
        for object in [extra, crate::dsh::info(&self.entry)?] {
            manifest
                .as_object_mut()
                .unwrap()
                .extend(object.as_object().unwrap().clone());
        }
        emit(&mut log, &manifest)?;
        let mut failed = false;
        for case in &cases {
            let dir = root.join(case["name"].as_str().ok_or(INVALID)?);
            provision_private_directory(&dir)?;
            let record = match self.session(&dir, &plugins, case, &mut log) {
                Ok(sample) => sample,
                Err(err) => {
                    failed = true;
                    json!({"type":"sample","case":case["name"],"attempt":self.attempt,"question":case["question"],"error":err.0})
                }
            };
            emit(&mut log, &record)?;
            log.sync_data()?;
        }
        if failed {
            return Err("incomplete_dsh_sessions".into());
        }
        Ok(())
    }

    fn session(
        &self,
        dir: &Path,
        plugins: &Plugins,
        case: &Value,
        log: &mut fs::File,
    ) -> Result<Value> {
        let name = case["name"].as_str().ok_or(INVALID)?;
        let mut app = if self.control {
            // The historical reference owns its original schema and seed implementation.
            Core::start(&self.core, dir, Some(name))?
        } else {
            let book = Ledger::create(dir.join("memory"))?;
            let key = book.pair("reader", &["recall"])?;
            write_private(&book.root.join("read.token"), key.as_bytes())?;
            let history = seed(&book, name)?;
            let mut core = Core::start(&self.core, dir, None)?;
            core.history = history;
            core
        };
        plugins.prepare(dir, &self.core, app.port)?;
        let first = self.turn(dir, case, None, log)?;
        let id = first
            .iter()
            .find(|row| row["type"] == "final")
            .and_then(|f| f["sessionId"].as_str())
            .ok_or("missing_setup_session")?;
        let second = self.turn(dir, case, Some(id), log)?;
        app.close()?;
        sample(
            case,
            self.attempt,
            self.offline,
            &second,
            app.history.as_ref(),
        )
    }

    fn turn(
        &self,
        dir: &Path,
        case: &Value,
        session: Option<&str>,
        log: &mut fs::File,
    ) -> Result<Vec<Value>> {
        let name = case["name"].as_str().ok_or(INVALID)?;
        let prefix = format!(
            "{}{}",
            case["prefix"].as_str().ok_or(INVALID)?,
            metadata()["ack"].as_str().ok_or(INVALID)?
        );
        let question = case["question"].as_str().ok_or(INVALID)?;
        let (phase, mode, patch, prompt) = if session.is_some() {
            (
                "followup",
                access(case, self.control, self.offline),
                "recall.json",
                question,
            )
        } else {
            ("setup", "setup", "setup.json", prefix.as_str())
        };
        let mut cmd = dsh_command(&self.entry, dir)?;
        cmd.env("DSH_HOME", dir.join(format!("{name}-{}", self.attempt)))
            .env("EVERNOOK_OBSERVER_ACCESS", mode)
            .args(["--profile", "headless", "--patch"])
            .arg(dir.join(patch))
            .args([
                "--permission-mode",
                "read-only",
                "--approval-policy",
                "never",
                "--json",
            ]);
        if let Some(id) = session {
            cmd.args(["--session-id", id]);
        }
        cmd.arg("-");
        match mode {
            "current" => {
                cmd.env("EVERNOOK_CURRENT_TERMS", case["current_terms"].to_string());
            }
            "number" => {
                cmd.env("EVERNOOK_PRIOR_SHA256", sha(&prefix))
                    .env("EVERNOOK_QUESTION_SHA256", sha(question));
            }
            _ => (),
        }
        if self.offline {
            cmd.env("EVERNOOK_OBSERVER_OFFLINE", "1")
                .env("DEEPSEEK_API_KEY", "offline-fixture")
                .env("DEEPSEEK_BASE_URL", "http://127.0.0.1:1");
        } else {
            cmd.env(
                "DEEPSEEK_API_KEY",
                env::var_os("DEEPSEEK_API_KEY").ok_or(REQUIRED)?,
            );
        }
        let start = Instant::now();
        let run = execute_dsh(&mut cmd, prompt, Duration::from_secs(120));
        let mut meta = json!({"case":name,"attempt":self.attempt,"phase":phase,"session":session,"access":mode,
            "offline":self.offline,"seconds":start.elapsed().as_secs_f64()});
        let result = match run {
            Ok(data) => {
                meta["exit_code"] = json!(data.status.code());
                let projected = observe_turn(&meta, &data.stdout, &data.stderr);
                if projected.is_err() {
                    // A failed step cannot erase another step's receipt or the
                    // actual final answer from either arm of the blind review.
                    for row in super::observation::diagnostics(&meta, &data.stdout, &data.stderr) {
                        emit(log, &row)?;
                    }
                    meta["stdout_sha256"] = json!(sha(data.stdout));
                    meta["stderr_sha256"] = json!(sha(data.stderr));
                }
                projected
            }
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => Err("dsh_timeout".into()),
            Err(_) => Err("dsh_invocation_failed".into()),
        };
        match &result {
            Ok(rows) => {
                for row in rows {
                    emit(log, row)?;
                }
            }
            Err(error) => {
                meta["type"] = json!("process");
                meta["error"] = json!(error.0);
                emit(log, &meta)?;
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn frozen_prompt_fields_and_guard_modes_are_independent() {
        let cases = cases();
        for case in cases {
            let mode = access(&case, false, false);
            let legacy = access(&case, true, false);
            let offline = access(&case, false, true);
            match case["name"].as_str().unwrap() {
                "history" => {
                    assert_eq!((mode, legacy, offline), ("history", "history", "targeted"))
                }
                "updated" => assert_eq!((mode, legacy, offline), ("number", "number", "number")),
                "locker" | "labels" => assert_eq!(
                    (mode, legacy, offline),
                    ("targeted", "targeted", "targeted")
                ),
                _ => assert_eq!((mode, legacy, offline), ("current", "targeted", "current")),
            }
            let exposed = exposed_case(case);
            assert_eq!(exposed.as_object().unwrap().len(), 7);
            assert!(exposed.get("current_terms").is_none());
        }
    }
}

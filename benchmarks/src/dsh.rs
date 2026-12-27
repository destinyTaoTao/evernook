//! Metadata is read from the selected dsh distribution, never personal config.
use evernook_host::{dsh_command, execute_dsh};
use evernook_storage::{Result, provision_private_directory};
use regex::Regex;
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

fn default_model(yaml: &str) -> Result<String> {
    let lines: Vec<_> = yaml.lines().collect();
    let mut candidates = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if line.trim() != "- id: agent-default-model" {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        for pair in lines[i + 1..].windows(2) {
            if pair[0].len() - pair[0].trim_start().len() <= indent {
                break;
            }
            let prefix = " ".repeat(indent + 4);
            if let (Some(provider), Some(model)) = (
                pair[0].strip_prefix(&format!("{prefix}provider: ")),
                pair[1].strip_prefix(&format!("{prefix}model: ")),
            ) {
                candidates.push(format!("{}/{}", provider.trim(), model.trim()));
            }
        }
    }
    if candidates.len() != 1
        || !Regex::new(r"^[\w.-]+/[\w.-]+$")
            .unwrap()
            .is_match(&candidates[0])
    {
        return Err("dsh_default_model_unknown".into());
    }
    Ok(candidates.remove(0))
}

pub fn info(entry: &Path) -> Result<Value> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("profile");
    provision_private_directory(&root)?;
    let invoke = |args: &[&str]| -> Result<String> {
        let mut cmd = dsh_command(entry, &root)?;
        let output = execute_dsh(cmd.args(args), "", Duration::from_secs(15))?;
        if !output.status.success() {
            return Err("dsh_metadata_failed".into());
        }
        String::from_utf8(output.stdout).map_err(|_| "dsh_metadata_failed".into())
    };
    let version = invoke(&["--version"])?;
    if !Regex::new(r"^\d+\.\d+\.\d+(?:-[\w.]+)?$")
        .unwrap()
        .is_match(version.trim())
    {
        return Err("dsh_version_unknown".into());
    }
    let defaults = invoke(&["--profile", "headless", "--dump-default-config"])?;
    Ok(json!({"dsh_version":version.trim(),"headless_default_model":default_model(&defaults)?}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ignores_other_providers_and_rejects_ambiguous_defaults() {
        let other = "  - id: ignored\n    config:\n      provider: other\n      model: decoy";
        let expected = "  - id: agent-default-model\r\n    config:\r\n      provider: main\r\n      model: latest-model\r\n";
        assert_eq!(
            default_model(&format!("{expected}{other}")).unwrap(),
            "main/latest-model"
        );
        assert!(default_model(&format!("{expected}{expected}")).is_err());
        assert!(default_model(other).is_err());
    }
}

//! Generate owner-only snippets, never inspect or modify host settings.
//! Host-specific formats live in [`crate::adapters`].
use std::{
    env,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};

use crate::adapters::{self, HookLaunch, HostAdapter, McpLaunch, Snippet, path_text};
use evernook_storage::{
    Ledger, Result, authorize, create_private_file, external, id, pair_in,
    provision_private_directory, verify_private_directory, verify_private_file,
};
use rusqlite::Connection;
use serde_json::{Value, json};

pub use crate::adapters::DSH_TRIAL_GUARD;
const PROFILE_CONFLICT: &str = "agent_profile_conflict";
const PAIRING_CONFLICT: &str = "pairing_conflict";
const CAPTURE_UNSUPPORTED: &str = "capture_not_supported";

pub(crate) fn valid_entry(entry: &str) -> bool {
    (1..=48).contains(&entry.len())
        && entry.as_bytes()[0].is_ascii_alphanumeric()
        && entry
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'))
}

pub(crate) fn read_private(path: &Path, max: usize) -> Result<String> {
    verify_private_file(path)?;
    let mut text = String::new();
    File::open(path)?
        .take(max as u64 + 1)
        .read_to_string(&mut text)?;
    if text.len() > max {
        return Err("invalid_agent_profile".into());
    }
    Ok(text)
}

fn credential(db: &Connection, folder: &Path, entry: &str, scope: &str) -> Result<Option<String>> {
    let path = folder.join(format!("{scope}.token"));
    if path.try_exists()? {
        let token = read_private(&path, 128)?;
        let existing = authorize(db, &token, scope).map_err(|_| PAIRING_CONFLICT)?;
        if existing.entry != entry || existing.scopes.len() != 1 {
            return Err(PAIRING_CONFLICT.into());
        }
        return Ok(None);
    }
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM clients WHERE entry=?)",
        [entry],
        |r| r.get::<_, bool>(0),
    )? {
        return Err(PAIRING_CONFLICT.into());
    }
    Ok(Some(pair_in(db, entry, &[scope])?))
}

fn mcp_executable(core: &Path) -> PathBuf {
    let sibling = core.with_file_name(format!("evernook-mcp{}", env::consts::EXE_SUFFIX));
    let Ok(metadata) = sibling.symlink_metadata() else {
        return core.to_owned();
    };
    if !metadata.is_file() {
        return core.to_owned();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return core.to_owned();
        }
    }
    sibling
}

/// The dedicated trial adds the per-turn tool guard. The generic Web profile
/// deliberately leaves the host's other tools alone.
pub fn dsh_trial_config(
    executable: &Path,
    guard: &Path,
    token_file: &Path,
    port: u16,
) -> Result<Value> {
    if !executable.is_absolute() || executable.file_name().is_none() {
        return Err("absolute_runtime_path_required".into());
    }
    adapters::dsh_trial(&mcp_executable(executable), guard, token_file, port)
}

fn config(adapter: &dyn HostAdapter, exe: &Path, folder: &Path, port: u16) -> Result<Snippet> {
    let mcp = McpLaunch::new(exe, &folder.join("recall.token"), port)?;
    Ok((adapter.config_file(), adapter.render_config(&mcp)?))
}

fn matches_snippet(file: &str, body: &str, expected: &str) -> bool {
    let body = body.replace("\r\n", "\n");
    let expected = expected.replace("\r\n", "\n");
    if body == expected {
        return true;
    }
    // 0.5.x wrote JSON keys in Python insertion order. Accept that order and
    // line-ending differences without silently accepting duplicate keys.
    let count = |s: &str| s.bytes().filter(|b| !b.is_ascii_whitespace()).count();
    file.ends_with(".json")
        && count(&body) == count(&expected)
        && serde_json::from_str::<Value>(&body)
            .is_ok_and(|v| Ok(v) == serde_json::from_str::<Value>(&expected).map_err(|_| ()))
}

/// Tracks private `.tmp` files and newly installed files for one `connect()`
/// call. If any write, atomic install, or SQLite commit fails, `Drop` removes
/// everything created by this call without touching pre-existing files.
struct StagedFiles {
    temps: Vec<PathBuf>,
    installed: Vec<PathBuf>,
    armed: bool,
}

impl StagedFiles {
    fn new() -> Self {
        Self {
            temps: Vec::new(),
            installed: Vec::new(),
            armed: true,
        }
    }

    fn write_all_atomic(&mut self, folder: &Path, entries: Vec<(&str, String)>) -> Result<()> {
        let mut pairs = Vec::with_capacity(entries.len());
        for (file, body) in entries {
            let tmp = folder.join(format!(".{file}.{}.tmp", id()));
            let mut handle = create_private_file(&tmp)?;
            self.temps.push(tmp.clone());
            handle.write_all(body.as_bytes())?;
            handle.sync_all()?;
            drop(handle);
            pairs.push((tmp, folder.join(file)));
        }
        for (tmp, target) in pairs {
            self.install(tmp, target)?;
        }
        #[cfg(unix)]
        if let Ok(dir) = File::open(folder) {
            let _ = dir.sync_all();
        }
        Ok(())
    }

    /// Publish a private `.tmp` file to `target` without ever overwriting an
    /// existing file. Uses `hard_link` + `remove_file` so `AlreadyExists` is
    /// atomic on both POSIX and Windows NTFS, restoring `nlink == 1`.
    fn install(&mut self, tmp: PathBuf, target: PathBuf) -> Result<()> {
        match fs::hard_link(&tmp, &target) {
            Ok(()) => {
                self.installed.push(target);
                fs::remove_file(&tmp)?;
                self.temps.retain(|p| p != &tmp);
                Ok(())
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(PROFILE_CONFLICT.into()),
            Err(e) if e.kind() == std::io::ErrorKind::Unsupported => {
                if target.try_exists()? {
                    return Err(PROFILE_CONFLICT.into());
                }
                fs::rename(&tmp, &target)?;
                self.temps.retain(|p| p != &tmp);
                self.installed.push(target);
                Ok(())
            }
            Err(e) => Err(e.into()),
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for StagedFiles {
    fn drop(&mut self) {
        for path in self.temps.drain(..) {
            let _ = fs::remove_file(path);
        }
        if self.armed {
            for path in self.installed.drain(..) {
                let _ = fs::remove_file(path);
            }
        }
    }
}

/// Empty capture means "reuse the current setting". Explicit off never
/// downgrades a previously enabled profile or silently retains write access.
/// A read-only adapter rejects capture before anything is provisioned.
pub fn connect(
    ledger: &Ledger,
    host: &str,
    name: Option<&str>,
    port: u16,
    capture: &str,
) -> Result<Value> {
    let adapter = adapters::find(host).ok_or("invalid_host")?;
    let entry = name.unwrap_or(host);
    if !valid_entry(entry) {
        return Err("invalid_identifier".into());
    }
    if port == 0 {
        return Err("invalid_port".into());
    }
    if !matches!(capture, "" | "off" | "normal" | "private") {
        return Err("invalid_privacy".into());
    }
    let read_only = adapter.capture_modes().is_empty();
    if read_only && matches!(capture, "normal" | "private") {
        return Err(CAPTURE_UNSUPPORTED.into());
    }
    let exe = env::current_exe()?;
    let mcp = mcp_executable(&exe);
    let folder = external(&ledger.root.join(format!("agent-{entry}")))?;
    if !folder.try_exists()? {
        provision_private_directory(&folder)?;
    }
    verify_private_directory(&folder)?;
    let settings = folder.join("capture.json");
    let token_file = folder.join("capture.token");
    let mut profile = json!({"host":host,"entry":entry,"port":port});
    let mut staged = StagedFiles::new();
    let result = ledger.write(|db| {
        let mut mode = if capture.is_empty() { "off" } else { capture };
        if settings.try_exists()? || token_file.try_exists()? {
            if read_only || !settings.is_file() || !token_file.is_file() {
                return Err(PROFILE_CONFLICT.into());
            }
            let saved: Value = serde_json::from_str(&read_private(&settings, 4096)?)
                .map_err(|_| PROFILE_CONFLICT)?;
            let existing = match saved["privacy"].as_str() {
                Some("normal") => "normal",
                Some("private") => "private",
                _ => return Err(PROFILE_CONFLICT.into()),
            };
            match capture {
                "off" => return Err("capture_already_enabled".into()),
                "" => mode = existing,
                other if other != existing => return Err(PROFILE_CONFLICT.into()),
                _ => {}
            }
        }
        let mut files = vec![config(adapter, &mcp, &folder, port)?];
        // An upgrade may add the lightweight executable next to the core.
        // Existing core-based snippets still work and are never overwritten.
        let mut legacy = Vec::new();
        if mcp != exe {
            legacy.push(config(adapter, &exe, &folder, port)?);
        }
        if mode != "off"
            && let Some(file) = adapter.hook_file()
        {
            let hook = HookLaunch::new(&exe, &folder)?;
            if let Some(body) = adapter.render_hooks(&hook)? {
                files.push((file, body));
            }
            for old in adapter.legacy_hooks(&hook)? {
                legacy.push((file, old));
            }
        }
        let snippets: Vec<_> = files.iter().map(|(name, _)| *name).collect();
        files.push(("profile.json", profile.to_string()));
        if mode != "off" {
            files.push(("capture.json", json!({"privacy":mode}).to_string()));
        }
        files.extend(adapter.companions(&mcp, &folder, port)?);
        if mcp != exe {
            legacy.extend(adapter.companions(&exe, &folder, port)?);
        }
        for (key, value) in adapter.profile_fields() {
            profile[*key] = json!(value);
        }
        let mut new = Vec::new();
        for (file, body) in files {
            let path = folder.join(file);
            if !path.try_exists()? {
                new.push((file, body));
            } else {
                let actual = read_private(&path, 256 * 1024)?;
                if !matches_snippet(file, &actual, &body)
                    && !legacy
                        .iter()
                        .any(|(name, old)| *name == file && matches_snippet(file, &actual, old))
                {
                    return Err(PROFILE_CONFLICT.into());
                }
            }
        }
        if let Some(token) = credential(db, &folder, &format!("{entry}.recall"), "recall")? {
            new.push(("recall.token", token));
        }
        if mode != "off"
            && let Some(token) = credential(db, &folder, entry, "capture")?
        {
            new.push(("capture.token", token));
        }
        staged.write_all_atomic(&folder, new)?;
        profile["capture"] = json!(mode);
        profile["profile"] = json!(path_text(&folder)?);
        profile["files"] = json!(snippets);
        Ok(profile)
    })?;
    staged.disarm();
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_staging_rolls_back_new_and_temp_files_without_clobbering_existing() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let folder = external(&tmp.path().join("agent-test"))?;
        provision_private_directory(&folder)?;
        let existing = folder.join("existing.json");
        let mut f = create_private_file(&existing)?;
        f.write_all(b"keep-me")?;
        f.sync_all()?;
        drop(f);

        // Mid-batch conflict on the second file must roll back the first file
        // and remove all temporary files while leaving `existing.json` intact.
        {
            let mut staged = StagedFiles::new();
            let err = staged
                .write_all_atomic(
                    &folder,
                    vec![
                        ("first.json", "new-content".into()),
                        ("existing.json", "overwrite-attempt".into()),
                    ],
                )
                .unwrap_err();
            assert_eq!(err.0, PROFILE_CONFLICT);
        }
        assert_eq!(fs::read_to_string(&existing)?, "keep-me");
        assert!(!folder.join("first.json").exists());
        let names: Vec<_> = fs::read_dir(&folder)?
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["existing.json"]);

        // Dropping an armed guard after a successful write (e.g. SQLite COMMIT
        // failure) removes every file created during that transaction.
        {
            let mut staged = StagedFiles::new();
            staged.write_all_atomic(
                &folder,
                vec![
                    ("recall.token", "tok".into()),
                    ("profile.json", "{}".into()),
                ],
            )?;
            assert!(folder.join("recall.token").is_file());
            assert!(folder.join("profile.json").is_file());
        }
        assert!(!folder.join("recall.token").exists());
        assert!(!folder.join("profile.json").exists());
        assert_eq!(fs::read_to_string(&existing)?, "keep-me");

        // Disarming keeps installed files with private permissions and zero temps.
        let mut staged = StagedFiles::new();
        staged.write_all_atomic(&folder, vec![("recall.token", "tok".into())])?;
        staged.disarm();
        drop(staged);
        assert_eq!(read_private(&folder.join("recall.token"), 128)?, "tok");
        assert!(
            !fs::read_dir(&folder)?.any(|e| e
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp"))
        );
        Ok(())
    }
}

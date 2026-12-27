//! Only the native owner window can select a single dsh log. The path travels
//! directly to the trusted core. No file permission is exposed to the webview.
use crate::core::Failure;
use serde_json::Value;
#[cfg(any(windows, target_os = "macos", test))]
use serde_json::json;
#[cfg(any(windows, target_os = "macos", test))]
use std::path::{Component, PathBuf};

#[cfg(any(windows, target_os = "macos"))]
pub fn choose(window: &tauri::WebviewWindow) -> Result<Option<Value>, Failure> {
    let file = rfd::FileDialog::new()
        .set_parent(window)
        .set_title("选择从头采集的 dsh v4 完整会话日志")
        .add_filter("dsh 会话日志 (.jsonl / .jsonl.zstd)", &["jsonl", "zstd"])
        .pick_file();
    selected(file)
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn choose(_: &tauri::WebviewWindow) -> Result<Option<Value>, Failure> {
    Err("picker_unavailable")
}

#[cfg(any(windows, target_os = "macos", test))]
fn selected(file: Option<PathBuf>) -> Result<Option<Value>, Failure> {
    let Some(path) = file else { return Ok(None) };
    let invalid = "invalid_dsh_path";
    let name = path.file_name().and_then(|s| s.to_str()).ok_or(invalid)?;
    let stem = name
        .strip_suffix(".jsonl.zstd")
        .or_else(|| name.strip_suffix(".jsonl"));
    if stem.is_none_or(str::is_empty)
        || !path.is_absolute()
        || path.to_str().is_none()
        || path.components().any(|c| matches!(c, Component::ParentDir))
    {
        return Err(invalid);
    }
    #[cfg(windows)]
    {
        use std::path::Prefix;
        if !matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
            || path
                .components()
                .any(|c| matches!(c, Component::Normal(s) if s.to_string_lossy().contains(':')))
        {
            return Err(invalid);
        }
    }
    // The core rechecks the volume, canonical parent and leaf when opening,
    // and stops the follower if the opened file is replaced.
    let metadata = path.symlink_metadata().map_err(|_| invalid)?;
    if !metadata.is_file() {
        return Err(invalid);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return Err(invalid);
        }
    }
    Ok(Some(json!({"op":"capture_start","path":path})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_sends_nothing_and_only_local_jsonl_files_are_forwarded() {
        assert_eq!(selected(None).unwrap(), None);
        let home = tempfile::tempdir().unwrap();
        for name in ["session.v4.jsonl", "合成 会话.jsonl.zstd"] {
            let path = home.path().join(name);
            std::fs::write(&path, []).unwrap();
            assert_eq!(
                selected(Some(path.clone())).unwrap(),
                Some(json!({"op":"capture_start","path":path}))
            );
        }
        std::fs::create_dir(home.path().join("folder.jsonl")).unwrap();
        std::fs::write(home.path().join("other.zstd"), []).unwrap();
        for path in [
            PathBuf::from("relative.jsonl"),
            home.path().join("missing.jsonl"),
            home.path().join("folder.jsonl"),
            home.path().join("folder.jsonl/../session.v4.jsonl"),
            home.path().join("other.zstd"),
        ] {
            assert_eq!(selected(Some(path)), Err("invalid_dsh_path"));
        }
        #[cfg(unix)]
        {
            let link = home.path().join("link.jsonl");
            std::os::unix::fs::symlink(home.path().join("session.v4.jsonl"), &link).unwrap();
            assert_eq!(selected(Some(link)), Err("invalid_dsh_path"));
        }
    }
}

//! Only files tracked by git may enter the WebView or a staged build.
use crate::{Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io,
    path::{Component, Path, PathBuf},
    process::Command,
};

const INPUTS: &[&str] = &[
    "Cargo.toml",
    "Cargo.lock",
    "apps",
    "crates",
    "benchmarks",
    "docs/openapi.yaml",
    "examples/dsh_trial_guard.mjs",
    "scripts/dsh_profile_observer.mjs",
];

pub fn digest(file: &Path) -> Result<String> {
    let mut hash = Sha256::new();
    io::copy(&mut File::open(file)?, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

fn copy_one(source: &Path, target: &Path, name: &str) -> Result<()> {
    let relative = Path::new(name);
    ensure(
        !name.is_empty()
            && !name.contains('\\')
            && relative
                .components()
                .all(|c| matches!(c, Component::Normal(_))),
        "unexpected source path",
    )?;
    let path = source.join(relative);
    ensure(
        path.symlink_metadata()?.is_file() && path.canonicalize()? == path,
        "package input is not a regular tracked file",
    )?;
    let dest = target.join(relative);
    fs::create_dir_all(dest.parent().ok_or("invalid source path")?)?;
    fs::copy(path, dest)?;
    Ok(())
}

pub fn source(root: &Path, dest: &Path) -> Result<()> {
    let root = root.canonicalize()?;
    ensure(
        !dest
            .parent()
            .ok_or("missing parent")?
            .canonicalize()?
            .starts_with(&root),
        "output must be outside the repo",
    )?;
    // Include the complete workspace so the original Cargo.lock is used.
    // Fail on unstaged edits, including cases where files disappeared.
    let clean = Command::new("git")
        .current_dir(&root)
        .args(["diff", "--quiet", "--"])
        .args(INPUTS)
        .status()?;
    ensure(clean.success(), "unstaged changes to packaging inputs")?;
    let files = Command::new("git")
        .current_dir(&root)
        .args(["ls-files", "-z", "--"])
        .args(INPUTS)
        .output()?;
    ensure(files.status.success(), "tracked file list unavailable")?;
    fs::create_dir(dest)?;
    for name in std::str::from_utf8(&files.stdout)?.split_terminator('\0') {
        copy_one(&root, dest, name)?;
    }
    ensure(
        dest.join("apps/desktop/ui/index.html").is_file()
            && dest.join("apps/cli/web/index.html").is_file()
            && dest.join("docs/openapi.yaml").is_file()
            && dest.join("Cargo.lock").is_file(),
        "incomplete source tree",
    )?;
    Ok(())
}

pub fn artifact(folder: &Path, suffix: &str) -> Result<PathBuf> {
    let mut found = None;
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        if entry.file_type()?.is_file() && entry.file_name().to_string_lossy().ends_with(suffix) {
            ensure(found.is_none(), "multiple package artifacts")?;
            found = Some(entry.path());
        }
    }
    found.ok_or_else(|| "missing package artifact".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staging_requires_the_tracked_openapi_spec() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let repo = dir.path().join("repo");
        fs::create_dir(&repo)?;
        let git = |args: &[&str]| Command::new("git").current_dir(&repo).args(args).status();
        assert!(git(&["init", "--quiet"])?.success());
        for name in [
            "Cargo.lock",
            "apps/desktop/ui/index.html",
            "apps/cli/web/index.html",
            "docs/unrelated.md",
        ] {
            let path = repo.join(name);
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(path, "")?;
        }
        assert!(git(&["add", "Cargo.lock", "apps", "docs"])?.success());
        let spec = "docs/openapi.yaml";
        fs::write(repo.join(spec), "openapi: 3.1.0")?;
        assert_eq!(
            source(&repo, &dir.path().join("incomplete"))
                .unwrap_err()
                .to_string(),
            "incomplete source tree"
        );

        assert!(git(&["add", spec])?.success());
        let staged = dir.path().join("source");
        source(&repo, &staged)?;
        assert_eq!(fs::read_to_string(staged.join(spec))?, "openapi: 3.1.0");
        assert!(!staged.join("docs/unrelated.md").exists());

        fs::write(repo.join(spec), "modified")?;
        assert_eq!(
            source(&repo, &dir.path().join("dirty"))
                .unwrap_err()
                .to_string(),
            "unstaged changes to packaging inputs"
        );
        Ok(())
    }

    #[test]
    fn only_regular_local_sources_can_enter_the_bundle() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let out = root.join("out");
        fs::create_dir(&out)?;
        for bad in [
            "../secrets",
            "/absolute",
            "dir/../../file",
            "a\\b",
            "out",
            "",
        ] {
            assert!(copy_one(&root, &out, bad).is_err());
        }
        fs::write(root.join("ok"), "abc")?;
        copy_one(&root, &out, "ok")?;
        assert_eq!(
            digest(&out.join("ok"))?,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("ok"), root.join("link"))?;
            assert!(copy_one(&root, &out, "link").is_err());
        }
        Ok(())
    }
    #[test]
    fn stale_or_duplicate_packages_cannot_be_selected() -> Result<()> {
        let d = tempfile::tempdir()?;
        assert!(artifact(d.path(), ".dmg").is_err());
        fs::write(d.path().join("app.dmg"), "first")?;
        assert_eq!(artifact(d.path(), ".dmg")?, d.path().join("app.dmg"));
        fs::write(d.path().join("other.dmg"), "second")?;
        assert!(artifact(d.path(), ".dmg").is_err());
        Ok(())
    }
}

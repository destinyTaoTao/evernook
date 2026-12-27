//! Read-only inspection of a locally built Apple Silicon disk image.
mod process;
mod window;

use evernook_storage::Result;
use process::{run, tool};
use serde_json::Value;
use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};

const HDI: &str = "/usr/bin/hdiutil";
const VERSION: &str = env!("CARGO_PKG_VERSION");

fn ensure(ok: bool, reason: &str) -> Result<()> {
    if ok { Ok(()) } else { Err(reason.into()) }
}

fn device(path: &Path) -> Result<u64> {
    let meta = path.symlink_metadata()?;
    ensure(meta.is_dir(), "invalid_mountpoint")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(meta.dev())
    }
    #[cfg(not(unix))]
    Ok(0)
}

// A dedicated mount directory must never be traversed by TempDir cleanup,
// including if attachment partially succeeds or hdiutil cannot detach.
struct Mount<'a> {
    work: &'a Path,
    path: PathBuf,
    original: u64,
    closed: bool,
}

impl<'a> Mount<'a> {
    fn prepare(work: &'a Path) -> Result<Self> {
        let dir = tempfile::Builder::new().prefix("en-mount-").tempdir()?;
        let path = dir.path().canonicalize()?;
        let original = device(&path)?;
        let _ = dir.keep();
        Ok(Self {
            work,
            path,
            original,
            closed: false,
        })
    }

    fn attach(&self, image: &Path) -> Result<()> {
        run(
            tool(self.work, HDI)
                .args([
                    "attach",
                    "-readonly",
                    "-nobrowse",
                    "-noautoopen",
                    "-mountpoint",
                ])
                .arg(&self.path)
                .arg(image),
            90,
            "mount_failed",
        )?;
        ensure(device(&self.path)? != self.original, "mount_missing")
    }

    fn close(&mut self) -> Result<()> {
        if !self.closed && self.path.try_exists()? {
            if device(&self.path)? != self.original {
                run(
                    tool(self.work, HDI).arg("detach").arg(&self.path),
                    60,
                    "detach_failed",
                )?;
            }
            if self.path.try_exists()? {
                ensure(device(&self.path)? == self.original, "still_mounted")?;
                fs::remove_dir(&self.path)?;
            }
        }
        self.closed = true;
        Ok(())
    }
}

impl Drop for Mount<'_> {
    fn drop(&mut self) {
        if self.close().is_err() {
            eprintln!("mount_cleanup_failed")
        }
    }
}

fn application(mount: &Path) -> Result<PathBuf> {
    let mut app = None;
    for entry in fs::read_dir(mount)? {
        let entry = entry?;
        let candidate = entry.path();
        if candidate.extension().is_some_and(|ext| ext == "app") {
            ensure(
                app.is_none() && entry.file_type()?.is_dir(),
                "ambiguous_app",
            )?;
            app = Some(candidate.canonicalize()?);
        }
    }
    app.ok_or_else(|| "missing_app".into())
}

fn metadata(info: &Value) -> Result<&str> {
    ensure(
        info["CFBundleIdentifier"] == "com.evernook.desktop"
            && info["LSMinimumSystemVersion"] == "14.0"
            && info["CFBundleShortVersionString"] == VERSION
            && info["CFBundleVersion"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty()),
        "unexpected_bundle_metadata",
    )?;
    let name = info["CFBundleExecutable"]
        .as_str()
        .ok_or("invalid_executable_name")?;
    ensure(
        !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', '\0']),
        "invalid_executable_name",
    )?;
    Ok(name)
}

fn contained(app: &Path, path: &Path) -> Result<PathBuf> {
    let child = path.canonicalize()?;
    ensure(
        child.is_file() && child.starts_with(app.canonicalize()?) && !path.is_symlink(),
        "invalid_bundle_path",
    )?;
    Ok(child)
}

fn executable(path: &Path) -> Result<()> {
    ensure(path.is_file(), "executable_missing")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure(
            path.metadata()?.permissions().mode() & 0o111 != 0,
            "not_executable",
        )?;
    }
    Ok(())
}

fn executables(app: &Path, info: &Value) -> Result<[PathBuf; 3]> {
    let bin = app.join("Contents/MacOS").join(metadata(info)?);
    let core = app.join("Contents/Resources/core");
    let files = [
        contained(app, &bin)?,
        contained(app, &core.join("EverNookCore"))?,
        contained(app, &core.join("evernook-mcp"))?,
    ];
    for (i, path) in files.iter().enumerate() {
        executable(path)?;
        ensure(!files[..i].contains(path), "duplicate_executable")?;
    }
    Ok(files)
}

fn inspect(work: &Path, mount: &Path, installed: &Path, launch: bool) -> Result<()> {
    let app = application(mount)?;
    let info = contained(&app, &app.join("Contents/Info.plist"))?;
    let props = run(
        tool(work, "/usr/bin/plutil")
            .args(["-convert", "json", "-o", "-"])
            .arg(info),
        15,
        "invalid_plist",
    )?;
    let files = executables(&app, &serde_json::from_slice(&props)?)?;
    for file in &files {
        run(
            tool(work, "/usr/bin/lipo")
                .arg(file)
                .args(["-verify_arch", "arm64"]),
            20,
            "arm64_slice_missing",
        )?;
    }
    run(
        tool(work, "/usr/bin/codesign")
            .args(["--verify", "--deep", "--strict"])
            .arg(&app),
        60,
        "codesign_failed",
    )?;
    let [desktop, core, _] = files;
    let version = run(
        tool(work, &core).arg("--version"),
        15,
        "core_version_failed",
    )?;
    ensure(
        std::str::from_utf8(&version)
            .is_ok_and(|s| s.trim() == concat!("EverNook ", env!("CARGO_PKG_VERSION"))),
        "core_version_mismatch",
    )?;
    run(
        tool(work, installed).arg(&core),
        150,
        "installed_smoke_failed",
    )?;
    if launch {
        window::launch(work, &app, &desktop, &core)?
    }
    Ok(())
}

pub fn check(args: &[OsString]) -> Result<()> {
    let (image, launch) = match args {
        [image] => (image, false),
        [image, flag] if flag == "--launch" => (image, true),
        _ => return Err("expected_dmg_and_optional_launch".into()),
    };
    let image = Path::new(image);
    ensure(image.is_absolute(), "absolute_dmg_required")?;
    ensure(
        cfg!(all(target_os = "macos", target_arch = "aarch64")),
        "native_apple_silicon_required",
    )?;
    let image = image.canonicalize()?;
    ensure(image.is_file(), "missing_dmg")?;
    let here = std::env::current_exe()?;
    let installed = contained(
        here.parent().ok_or("missing_install_checker")?,
        &here.with_file_name("evernook-installed"),
    )?;
    executable(&installed)?;
    let temp = tempfile::Builder::new().prefix("en-dmg-").tempdir()?;
    let work = temp.path().canonicalize()?;
    run(
        tool(&work, HDI).arg("verify").arg(&image),
        120,
        "dmg_verification_failed",
    )?;
    let mut mount = Mount::prepare(&work)?;
    let result = mount
        .attach(&image)
        .and_then(|_| inspect(&work, &mount.path, &installed, launch));
    mount.close()?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn info() -> Value {
        json!({"CFBundleExecutable":"EverNook Desktop","CFBundleIdentifier":"com.evernook.desktop",
            "LSMinimumSystemVersion":"14.0","CFBundleShortVersionString":env!("CARGO_PKG_VERSION"),
            "CFBundleVersion":env!("CARGO_PKG_VERSION")})
    }

    #[test]
    fn mountpoint_has_separate_non_recursive_cleanup() -> Result<()> {
        let work = tempfile::tempdir()?;
        let mut mount = Mount::prepare(work.path())?;
        assert!(!mount.path.starts_with(work.path().canonicalize()?));
        let data = mount.path.join("synthetic");
        fs::write(&data, b"kept")?;
        assert!(mount.close().is_err());
        assert_eq!(fs::read(&data)?, b"kept");
        fs::remove_file(data)?;
        mount.close()?;
        assert!(!mount.path.exists());
        let also_closed = Mount::prepare(work.path())?.path.clone();
        assert!(!also_closed.exists());
        Ok(())
    }

    #[test]
    fn wrong_platform_cannot_invoke_tools_or_launch_a_window() {
        assert_eq!(
            check(&["relative.dmg".into()]).unwrap_err().0,
            "absolute_dmg_required"
        );
        assert_eq!(
            check(&["relative.dmg".into(), "--attach".into()])
                .unwrap_err()
                .0,
            "expected_dmg_and_optional_launch"
        );
        if !cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            let path = std::env::current_exe().unwrap().into_os_string();
            assert_eq!(
                check(&[path, "--launch".into()]).unwrap_err().0,
                "native_apple_silicon_required"
            );
        }
    }

    #[test]
    fn reject_untrusted_metadata_and_escaping_executable_names() {
        for (key, wrong) in [
            ("CFBundleIdentifier", "other"),
            ("LSMinimumSystemVersion", "13.0"),
            ("CFBundleShortVersionString", "0.5.2"),
            ("CFBundleExecutable", "../malicious"),
            ("CFBundleExecutable", "/usr/bin/true"),
            ("CFBundleExecutable", "."),
            ("CFBundleExecutable", ""),
        ] {
            let mut data = info();
            data[key] = json!(wrong);
            assert!(metadata(&data).is_err());
        }
        assert_eq!(metadata(&info()).unwrap(), "EverNook Desktop");
    }

    #[test]
    fn require_exactly_one_app_and_three_distinct_executables() -> Result<()> {
        let root = tempfile::tempdir()?;
        let app = root.path().join("合成 Desktop.app");
        let folder = app.join("Contents/Resources/core");
        fs::create_dir_all(&folder)?;
        fs::create_dir_all(app.join("Contents/MacOS"))?;
        fs::write(app.join("Contents/Info.plist"), [])?;
        assert_eq!(application(root.path())?, app.canonicalize()?);
        let desktop = app.join("Contents/MacOS/EverNook Desktop");
        let core = folder.join("EverNookCore");
        let mcp = folder.join("evernook-mcp");
        for exe in [&desktop, &core, &mcp] {
            assert!(executables(&app, &info()).is_err());
            fs::write(exe, [])?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(exe, fs::Permissions::from_mode(0o700))?;
            }
        }
        assert_eq!(
            executables(&app, &info())?,
            [
                desktop.canonicalize()?,
                core.canonicalize()?,
                mcp.canonicalize()?
            ]
        );
        fs::create_dir(root.path().join("extra.app"))?;
        assert!(application(root.path()).is_err());
        Ok(())
    }
}

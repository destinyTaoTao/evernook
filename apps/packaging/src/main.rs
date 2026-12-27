//! Build and verify the same binaries that go into the desktop resources.
mod stage;

use evernook_storage::{external, provision_private_directory};
use serde_json::{Value, json};
use std::{
    env,
    error::Error,
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::{Command, ExitCode},
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const VERSION: &str = env!("CARGO_PKG_VERSION");
const CLI: &str = "@tauri-apps/cli@2.13.1";
const USAGE: &str = "evernook-package <new absolute output outside the checkout> [--with-webview2]";
const WINDOWS: bool = cfg!(all(windows, target_arch = "x86_64"));
const WINDOWS_TARGET: &str = "x86_64-pc-windows-msvc";
const MAC: bool = cfg!(all(target_os = "macos", target_arch = "aarch64"));

fn ensure(value: bool, reason: &'static str) -> Result<()> {
    if value { Ok(()) } else { Err(reason.into()) }
}
fn exe(name: &str) -> String {
    format!("{name}{}", env::consts::EXE_SUFFIX)
}

fn run(cmd: &mut Command) -> Result<()> {
    for name in [
        "EVERNOOK_TOKEN",
        "DEEPSEEK_API_KEY",
        "OPENAI_API_KEY",
        "TAURI_SIGNING_PRIVATE_KEY",
        "TAURI_SIGNING_PRIVATE_KEY_PASSWORD",
        "APPLE_ID",
        "APPLE_PASSWORD",
        "APPLE_CERTIFICATE",
        "APPLE_CERTIFICATE_PASSWORD",
    ] {
        cmd.env_remove(name);
    }
    let result = cmd.status()?;
    if !result.success() {
        return Err(format!("{} failed ({result})", cmd.get_program().to_string_lossy()).into());
    }
    Ok(())
}

fn config(core: &Path, windows: bool, full: bool) -> Result<Value> {
    let path = core.to_str().ok_or("non UTF-8 path")?.replace('\\', "/");
    let mut bundle = if windows {
        json!({"resources":{(format!("{path}/")):"core/"}})
    } else {
        json!({"macOS":{"files":{"Resources/core":path},"signingIdentity":"-"}})
    };
    if full {
        ensure(windows, "WebView2 only applies to Windows")?;
        bundle["windows"] = json!({"webviewInstallMode":{"type":"offlineInstaller","silent":true}});
    }
    Ok(json!({"version":VERSION,"bundle":bundle}))
}

fn verify_webview(target: &Path) -> Result<()> {
    let system = PathBuf::from(env::var_os("SystemRoot").ok_or("missing SystemRoot")?);
    let shell = system.join("System32/WindowsPowerShell/v1.0/powershell.exe");
    run(Command::new(shell).env("EN_TOOLS",target.join(".tauri/x64"))
        .args(["-NoProfile","-NonInteractive","-Command",r#"
            $ErrorActionPreference='Stop'
            $env:PSModulePath=$PSHOME+'\Modules'
            $all=@(Get-ChildItem -LiteralPath $env:EN_TOOLS -File -Recurse -Filter 'MicrosoftEdgeWebView2RuntimeInstallerX64.exe')
            if ($all.Count -ne 1){throw 'expected one offline runtime'}
            $s=Get-AuthenticodeSignature -LiteralPath $all[0].FullName
            if ($s.Status -ne 'Valid' -or $s.SignerCertificate.Subject -notmatch '^CN=Microsoft Corporation,'){
                throw 'invalid Microsoft signature for WebView2 runtime'
            }
        "#]))
}

struct Build {
    source: PathBuf,
    target: PathBuf,
    out: PathBuf,
}
impl Build {
    fn command(&self, name: impl AsRef<OsStr>) -> Command {
        let mut cmd = Command::new(name);
        cmd.current_dir(&self.source)
            .env("CARGO_TARGET_DIR", &self.target)
            .env("CARGO_INCREMENTAL", "0");
        if MAC {
            cmd.env("MACOSX_DEPLOYMENT_TARGET", "14.0");
        }
        cmd
    }
    fn release(&self, name: &str) -> PathBuf {
        self.target.join("release").join(exe(name))
    }
    fn product(&self, name: &str) -> PathBuf {
        if WINDOWS {
            self.target
                .join(WINDOWS_TARGET)
                .join("release")
                .join(exe(name))
        } else {
            self.release(name)
        }
    }
    fn smoke(&self, core: &Path) -> Result<()> {
        run(self.command(self.release("evernook-installed")).arg(core))
    }
    fn binaries(&self) -> Result<PathBuf> {
        let mut products = self.command("cargo");
        products.args([
            "build",
            "--locked",
            "--release",
            "-p",
            "evernook",
            "-p",
            "evernook-trial",
            "--bins",
        ]);
        if WINDOWS {
            // Apply the same CRT choice to Rust and native dependencies, but not
            // to host tools or proc macros. Tauri sets its own linking flags.
            products
                .args(["--target", WINDOWS_TARGET])
                .env_remove("CARGO_ENCODED_RUSTFLAGS")
                .env("RUSTFLAGS", "-Ctarget-feature=+crt-static");
        }
        run(&mut products)?;
        let mut checks = self.command("cargo");
        checks.args([
            "build",
            "--locked",
            "--release",
            "-p",
            "evernook-benchmarks",
            "--bin",
            "evernook-installed",
            "--bin",
            "evernook-bench",
            "--bin",
            "evernook-scale",
        ]);
        if MAC {
            checks.args(["--bin", "evernook-check-dmg"]);
        }
        run(&mut checks)?;
        let core_dir = self.out.join("desktop/core");
        fs::create_dir_all(&core_dir)?;
        let core = core_dir.join(exe("EverNookCore"));
        fs::copy(self.product("evernook"), &core)?;
        let mcp = core_dir.join(exe("evernook-mcp"));
        fs::copy(self.product("evernook-mcp"), &mcp)?;
        if MAC {
            for file in [&core, &mcp] {
                run(Command::new("/usr/bin/codesign")
                    .args(["--force", "--sign", "-"])
                    .arg(file))?;
            }
        }
        self.smoke(&core)?;
        run(self
            .command("cargo")
            .args([
                "test",
                "--release",
                "--locked",
                "-p",
                "evernook-desktop",
                "--features",
                "custom-protocol",
            ])
            .env("EVERNOOK_TEST_CORE", &core))?;
        Ok(core_dir)
    }
    fn desktop(&self, core_dir: &Path, full: bool) -> Result<PathBuf> {
        let (kind, ext, suffix) = if WINDOWS {
            (
                "nsis",
                "-setup.exe",
                if full {
                    "Windows-x64-Offline-Setup.exe"
                } else {
                    "Windows-x64-Setup.exe"
                },
            )
        } else {
            ("dmg", ".dmg", "macOS-arm64.dmg")
        };
        fs::write(
            self.out.join("bundle.json"),
            serde_json::to_vec(&config(core_dir, WINDOWS, full)?)?,
        )?;
        run(self
            .command(if WINDOWS { "npx.cmd" } else { "npx" })
            .current_dir(self.source.join("apps/desktop"))
            .args([
                "--yes",
                "--package",
                CLI,
                "tauri",
                "build",
                "--ci",
                "--config",
                "../../../bundle.json",
                "--bundles",
                kind,
                "--",
                "--locked",
            ]))?;
        if full {
            verify_webview(&self.target)?;
        }
        let dest = self
            .out
            .join("packages")
            .join(format!("EverNook-{VERSION}-{suffix}"));
        let artifact = stage::artifact(&self.target.join("release/bundle").join(kind), ext)?;
        if MAC {
            let mut check = self.command(self.release("evernook-check-dmg"));
            check.arg(&artifact);
            // The CI VM is isolated. Do not interfere with a local tray instance.
            if env::var("GITHUB_ACTIONS").as_deref() == Ok("true") {
                check.arg("--launch");
            }
            run(&mut check)?;
        } else {
            fs::copy(
                self.release("evernook-desktop"),
                self.out.join("desktop/evernook-desktop.exe"),
            )?;
        }
        fs::copy(&artifact, &dest)?;
        ensure(
            stage::digest(&artifact)? == stage::digest(&dest)?,
            "package copy changed",
        )?;
        Ok(dest)
    }
    fn terminal(&self) -> Result<PathBuf> {
        let folder = self.out.join("terminal");
        fs::create_dir(&folder)?;
        for name in ["evernook", "evernook-mcp", "evernook-trial"] {
            fs::copy(self.product(name), folder.join(exe(name)))?;
        }
        self.smoke(&folder.join(exe("evernook")))?;
        let target = if WINDOWS {
            "Windows-x64"
        } else {
            "macOS-arm64"
        };
        let dest = self
            .out
            .join("packages")
            .join(format!("EverNook-{VERSION}-{target}-Terminal.zip"));
        if WINDOWS {
            let system = PathBuf::from(env::var_os("SystemRoot").ok_or("missing SystemRoot")?);
            run(Command::new(system.join("System32/tar.exe"))
                .current_dir(&self.out)
                .args(["-a", "-cf"])
                .arg(&dest)
                .arg("terminal"))?;
        } else {
            run(Command::new("/usr/bin/ditto")
                .args(["-c", "-k", "--keepParent"])
                .arg(&folder)
                .arg(&dest))?;
        }
        Ok(dest)
    }
}

fn build(out: &Path, full: bool) -> Result<()> {
    ensure(
        WINDOWS || MAC,
        "native Windows x64 or Apple Silicon required",
    )?;
    ensure(!full || WINDOWS, "--with-webview2 is Windows only")?;
    let checkout = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .ok_or("missing checkout")?;
    let out = external(out)?;
    provision_private_directory(&out)?;
    let build = Build {
        source: out.join("source"),
        target: out.join("target"),
        out: out.clone(),
    };
    stage::source(checkout, &build.source)?;
    fs::create_dir(out.join("packages"))?;
    let core = build.binaries()?;
    let mut artifacts = vec![build.terminal()?, build.desktop(&core, false)?];
    if full {
        artifacts.push(build.desktop(&core, true)?);
    }
    let mut sums = String::new();
    for file in artifacts {
        let name = file
            .file_name()
            .ok_or("missing filename")?
            .to_str()
            .ok_or("invalid name")?;
        sums.push_str(&format!("{}  {name}\n", stage::digest(&file)?));
    }
    fs::write(out.join("packages/SHA256SUMS"), &sums)?;
    print!("{sums}");
    Ok(())
}
fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let result = match args.as_slice() {
        [flag] if flag == "--help" || flag == "-h" => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        [out] => build(Path::new(out), false),
        [out, flag] if flag == "--with-webview2" => build(Path::new(out), true),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("package: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resources_are_the_native_core_directory_only() -> Result<()> {
        let path = Path::new("temporary area/core");
        let win = config(path, true, false)?;
        assert_eq!(win["version"], VERSION);
        assert_eq!(
            win["bundle"],
            json!({"resources":{"temporary area/core/":"core/"}})
        );
        assert_eq!(
            config(path, true, true)?["bundle"]["windows"]["webviewInstallMode"]["type"],
            "offlineInstaller"
        );
        let mac = config(path, false, false)?;
        assert_eq!(
            mac["bundle"]["macOS"]["files"],
            json!({"Resources/core":"temporary area/core"})
        );
        assert!(config(path, false, true).is_err());
        Ok(())
    }
}

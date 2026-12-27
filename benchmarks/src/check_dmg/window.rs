use super::{
    Result, ensure,
    process::{Owned, run, tool},
};
use serde_json::Value;
use std::{
    net::{SocketAddr, TcpListener, TcpStream},
    path::Path,
    thread,
    time::{Duration, Instant},
};

const PORT: u16 = 18765;

pub(super) fn launch(work: &Path, app: &Path, desktop: &Path, core: &Path) -> Result<()> {
    let address = SocketAddr::from(([127, 0, 0, 1], PORT));
    let root = work.join("桌面 启动");
    run(
        tool(work, core).arg("init").arg(&root),
        20,
        "window_ledger_init",
    )?;
    run(
        tool(work, core)
            .arg("connect")
            .arg(&root)
            .args(["generic", "--port", &PORT.to_string()]),
        20,
        "window_pairing",
    )?;

    // Avoid activating an existing single-instance window, even if it has
    // not finished starting its own service yet.
    let script = |code: &str| {
        run(
            tool(work, "/usr/bin/osascript").args(["-l", "JavaScript", "-e", code]),
            8,
            "window_appkit",
        )
    };
    let count = script(
        r#"ObjC.import("AppKit"); $.NSRunningApplication.runningApplicationsWithBundleIdentifier("com.evernook.desktop").count"#,
    )?;
    ensure(
        std::str::from_utf8(&count).is_ok_and(|s| s.trim() == "0"),
        "existing_desktop",
    )?;
    drop(TcpListener::bind(address).map_err(|_| "desktop_port_busy")?);
    let mut process = Owned::spawn(
        tool(work, desktop)
            .current_dir(app.parent().ok_or("invalid_app")?)
            .arg("--data-dir")
            .arg(&root),
        "desktop_launch",
    )?;
    let deadline = Instant::now() + Duration::from_secs(45);
    let reachable = || TcpStream::connect_timeout(&address, Duration::from_millis(500)).is_ok();
    loop {
        ensure(process.running()?, "desktop_exited_early")?;
        if reachable() {
            break;
        }
        ensure(Instant::now() < deadline, "desktop_service_not_started")?;
        thread::sleep(Duration::from_millis(250));
    }
    let status: Value = serde_json::from_slice(&run(
        tool(work, core)
            .arg("agent-status")
            .arg(root.join("agent-generic")),
        15,
        "desktop_pairing_failed",
    )?)?;
    ensure(
        status["recall"] == "ok" && status["port"] == PORT && status["capture"] == "off",
        "desktop_pairing_failed",
    )?;
    ensure(process.running()?, "desktop_exited_early")?;
    // The un-reaped child pins the PID for this request. Verify the bundle
    // identifier too. Never use a broad application quit or kill-by-name.
    script(&format!(
        r#"ObjC.import("AppKit"); const app=$.NSRunningApplication.runningApplicationWithProcessIdentifier({});
if (ObjC.unwrap(app.bundleIdentifier) !== "com.evernook.desktop") throw Error("bundle");
app.terminate"#,
        process.id()
    ))?;
    process.finish(15, "unclean_desktop_exit")?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while reachable() {
        ensure(Instant::now() < deadline, "desktop_service_still_running")?;
        thread::sleep(Duration::from_millis(100));
    }
    println!("PASS native desktop startup, paired reader and shutdown");
    Ok(())
}

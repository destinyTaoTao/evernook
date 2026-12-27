//! The optional process test uses Node to run a temporary assertion script only.
mod common;
use common::{run, setup};
use serde_json::json;
use std::{
    env, fs,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[test]
fn absent_commands_and_trial_local_executables_never_start_a_host() {
    let (_temp, root, _) = setup();
    let executable = root.join(format!("node{}", env::consts::EXE_SUFFIX));
    let script = root.join("untrusted.mjs");
    fs::write(&executable, []).unwrap();
    fs::write(&script, b"throw new Error('not a trusted executable')").unwrap();
    assert!(run(&root, "web", &[]).is_err());
    assert!(
        run(
            &root,
            "web",
            &[
                "--node",
                "relative",
                "--dsh-entry",
                script.to_str().unwrap()
            ]
        )
        .is_err()
    );
    assert!(
        run(
            &root,
            "web",
            &[
                "--node",
                executable.to_str().unwrap(),
                "--dsh-entry",
                script.to_str().unwrap()
            ]
        )
        .is_err()
    );
    assert!(!root.join("trial-host/recall.json").exists());
}

#[test]
fn stub_web_gets_only_the_recall_profile_and_uses_one_authenticated_service() {
    let node = env::split_paths(&env::var_os("PATH").expect("PATH required to locate Node.js"))
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(format!("node{}", env::consts::EXE_SUFFIX)))
        .find(|path| path.is_file())
        .expect("use a Node.js installation on PATH for the local dsh stub");
    #[cfg(unix)]
    let node = node.canonicalize().unwrap();
    let (home, root, _) = setup();
    let bin = home
        .path()
        .join(format!("evernook-trial{}", env::consts::EXE_SUFFIX));
    fs::copy(env!("CARGO_BIN_EXE_evernook-trial"), &bin).unwrap();
    let mcp = home
        .path()
        .join(format!("evernook-mcp{}", env::consts::EXE_SUFFIX));
    // Never invoke the synthetic stand-in. The stub validates only the patch.
    fs::copy(&bin, mcp).unwrap();
    let script = home.path().join("synthetic host.mjs");
    fs::write(&script,r#"
import fs from 'node:fs';
import path from 'node:path';
import assert from 'node:assert/strict';
const args=process.argv.slice(2);
const value=flag=>args[args.indexOf(flag)+1];
const host=path.dirname(process.cwd());
assert.equal(value('--profile'),'web');
assert.equal(value('--host'),'127.0.0.1');
assert.equal(value('--port'),'0');
assert.ok(args.includes('--no-open'));
assert.equal(process.env.DSH_HOME,path.join(host,'dsh'));
for (const key of ['EVERNOOK_TOKEN','EVERNOOK_MANEKI_TOKEN_FILE','NODE_OPTIONS','SYNTHETIC_CREDENTIAL','DEEPSEEK_API_KEY'])
  assert.equal(process.env[key],undefined);
const [guard,mcp]=JSON.parse(fs.readFileSync(value('--patch'),'utf8'))[0].insert;
assert.equal(guard.id,'trial-text-tools');
assert.ok(fs.readFileSync(guard.name,'utf8').includes('guard'));
assert.equal(mcp.config.transport,'stdio');
assert.match(mcp.config.command,/evernook-mcp(\.exe)?$/);
assert.ok(mcp.config.args.includes('--compact'));
assert.ok(mcp.config.args.includes('--matched-profiles'));
assert.ok(mcp.config.args.at(-1).endsWith('trial-web-recall.token'));
assert.ok(!JSON.stringify(mcp).includes('capture'));
fs.writeFileSync(path.join(host,'port.txt'),mcp.config.args[mcp.config.args.indexOf('--port')+1]);
for(let i=0;i<150&&!fs.existsSync(path.join(host,'stop'));i++)await new Promise(r=>setTimeout(r,50));
"#).unwrap();
    fs::write(root.join("models.normal.json"), "malformed").unwrap();
    fs::write(root.join("models.json"), "malformed").unwrap();
    let mut child = Command::new(bin)
        .arg("web")
        .arg(&root)
        .arg("--node")
        .arg(node)
        .arg("--dsh-entry")
        .arg(script)
        .args(["--port", "0", "--no-open"])
        .env_remove("DEEPSEEK_BASE_URL")
        .env_remove("DEEPSEEK_API_KEY")
        .env("EVERNOOK_TOKEN", "sample")
        .env("EVERNOOK_MANEKI_TOKEN_FILE", "sample")
        .env("NODE_OPTIONS", "--invalid-flag")
        .env("SYNTHETIC_CREDENTIAL", "example")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let host = root.join("trial-host");
    let deadline = Instant::now() + Duration::from_secs(6);
    while !host.join("port.txt").exists() {
        if child.try_wait().unwrap().is_some() {
            let output = child.wait_with_output().unwrap();
            panic!("stub failed: {}", String::from_utf8_lossy(&output.stderr));
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(30));
    }
    let port = fs::read_to_string(host.join("port.txt")).unwrap();
    let status = run(&root, "status", &["--port", &port]);
    fs::write(host.join("stop"), []).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(status.unwrap()["web"], json!("off"));
    assert_eq!(
        run(&root, "status", &["--port", &port]).unwrap()["web"],
        "idle"
    );
    assert_eq!(run(&root, "days", &[]).unwrap()["days"], json!([]));
}

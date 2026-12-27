//! Black-box measurements of direct child executables. Never pass a launcher
//! (the reported counters must belong to the process actually serving requests).
use serde_json::{Value, json};
use std::{
    env,
    ffi::OsString,
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    process::{Child, Command, Stdio},
    sync::mpsc::{Receiver, channel},
    thread::{self, sleep},
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const QUERY: &str = "蓝鹊样品";
const LABEL: &str = "QX-7403";
const SECONDS: u64 = 30;
struct Program(Vec<OsString>);

impl Program {
    fn start(&self, args: &[&str], token: &str) -> Result<Process> {
        let mut cmd = Command::new(&self.0[0]);
        cmd.args(&self.0[1..])
            .args(args)
            .env("EVERNOOK_TOKEN", token)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        let mut child = cmd.spawn()?;
        let stdout = child.stdout.take().unwrap();
        let (tx, lines) = channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout)
                .lines()
                .map_while(std::result::Result::ok)
            {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Ok(Process { child, lines })
    }
    fn once(&self, args: &[&str], token: &str, body: Option<&Value>) -> Result<Value> {
        let mut process = self.start(args, token)?;
        if let Some(body) = body {
            process.send(body)?;
        }
        drop(process.child.stdin.take());
        let reply = process.receive()?;
        process.finish()?;
        Ok(reply)
    }
    fn mcp(&self, port: &str, token: &str) -> Result<Process> {
        let mut p = self.start(&["mcp", "--port", port], token)?;
        let init=p.request(1,"initialize",json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"evernook-bench","version":"1"}}))?;
        if !init["protocolVersion"].is_string() {
            return Err("initialize response".into());
        }
        p.send(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))?;
        let list = p.request(2, "tools/list", json!({}))?;
        if !list["tools"]
            .as_array()
            .is_some_and(|xs| xs.iter().any(|x| x["name"] == "recall"))
        {
            return Err("missing recall".into());
        }
        p.recall(3)?;
        Ok(p)
    }
}

struct Process {
    child: Child,
    lines: Receiver<String>,
}
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Process {
    fn send(&mut self, body: &Value) -> Result<()> {
        let stdin = self.child.stdin.as_mut().ok_or("closed input")?;
        writeln!(stdin, "{body}")?;
        stdin.flush()?;
        Ok(())
    }
    fn receive(&self) -> Result<Value> {
        let line = self.lines.recv_timeout(Duration::from_secs(SECONDS))?;
        Ok(serde_json::from_str(&line)?)
    }
    fn request(&mut self, id: u32, method: &str, params: Value) -> Result<Value> {
        self.send(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))?;
        let mut reply = self.receive()?;
        if reply["id"] != id || !reply["result"].is_object() {
            return Err("invalid response".into());
        }
        Ok(reply["result"].take())
    }
    fn recall(&mut self, id: u32) -> Result<()> {
        let result = self.request(
            id,
            "tools/call",
            json!({"name":"recall","arguments":{"query":QUERY,"deep":true}}),
        )?;
        if result["isError"] == true || !result["content"].to_string().contains(LABEL) {
            return Err("missing synthetic evidence".into());
        }
        Ok(())
    }
    fn finish(&mut self) -> Result<()> {
        drop(self.child.stdin.take());
        let start = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait()? {
                return if status.success() {
                    Ok(())
                } else {
                    Err("program exited unsuccessfully".into())
                };
            }
            if start.elapsed().as_secs() >= SECONDS {
                return Err("unresponsive child".into());
            }
            sleep(Duration::from_millis(10));
        }
    }
    fn memory(&mut self) -> Result<[usize; 2]> {
        if self.child.try_wait()?.is_some() {
            return Err("probe child terminated".into());
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::System::ProcessStatus::*;
            let mut info = PROCESS_MEMORY_COUNTERS_EX::default();
            let size = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
            // SAFETY: the live child handle is owned by this object. The explicit
            // buffer size asks the API for the extended private-commit counter.
            if unsafe {
                K32GetProcessMemoryInfo(self.child.as_raw_handle(), (&raw mut info).cast(), size)
            } == 0
            {
                return Err(std::io::Error::last_os_error().into());
            }
            Ok([info.WorkingSetSize, info.PrivateUsage])
        }
        #[cfg(unix)]
        {
            let out = Command::new("/bin/ps")
                .args(["-o", "rss=", "-p", &self.child.id().to_string()])
                .output()?;
            Ok([
                String::from_utf8(out.stdout)?.trim().parse::<usize>()? * 1024,
                0,
            ])
        }
    }
}

fn mib(value: usize) -> f64 {
    (value as f64 / 1048576.0 * 100.0).round() / 100.0
}
fn sample(service: &mut Process, readers: &mut [Process]) -> Result<Value> {
    let counters = std::iter::once(service)
        .chain(readers)
        .map(Process::memory)
        .collect::<Result<Vec<_>>>()?;
    let column = |i: usize| json!({"service":mib(counters[0][i]),"mcp":counters[1..].iter().map(|c|mib(c[i])).collect::<Vec<_>>(),"sum":mib(counters.iter().map(|c|c[i]).sum())});
    let in_budget = counters[0][0] <= 20 * 1048576
        && counters[1..].iter().all(|c| c[0] <= 8 * 1048576)
        && counters.iter().map(|c| c[0]).sum::<usize>() <= 60 * 1048576;
    let mut value = json!({"working_set_mib":column(0),"in_budget":in_budget});
    if cfg!(windows) {
        value["private_commit_mib"] = column(1);
    }
    Ok(value)
}
fn main() -> Result<()> {
    let mut args = env::args_os().skip(1).peekable();
    let enforce = args.next_if(|arg| arg == "--enforce").is_some();
    let mcp = if args.next_if(|arg| arg == "--mcp").is_some() {
        Some(Program(vec![args.next().ok_or("missing mcp program")?]))
    } else {
        None
    };
    let program = Program(args.collect());
    let client = mcp.as_ref().unwrap_or(&program);
    if program.0.is_empty() {
        return Err("usage: evernook-bench [--enforce] [--mcp <direct MCP executable>] <direct executable> [argument prefix...]".into());
    }
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("ledger");
    let path = root.to_str().ok_or("invalid temp dir")?;
    program.once(&["init", path], "", None)?;
    let pair = |name: &str, scope: &str| -> Result<String> {
        Ok(
            program.once(&["pair", path, name, scope], "", None)?["token"]
                .as_str()
                .ok_or("no token")?
                .to_owned(),
        )
    };
    let write = pair("bench.writer", "capture")?;
    let read = pair("bench.reader", "recall")?;
    let addr = TcpListener::bind(("127.0.0.1", 0))?.local_addr()?;
    let port = addr.port().to_string();
    let start = Instant::now();
    let mut service = program.start(&["serve", path, "--port", &port], "")?;
    while TcpStream::connect_timeout(&addr, Duration::from_millis(100)).is_err() {
        if service.child.try_wait()?.is_some() || start.elapsed().as_secs() >= SECONDS {
            return Err("service not ready".into());
        }
        sleep(Duration::from_millis(10));
    }
    let listen_ms = start.elapsed().as_millis();
    let body = json!({"session":"benchmark","source":"one","role":"user","text":format!("{QUERY}的校验编号是 {LABEL}。"),"receipt_details":true});
    let capture = || program.once(&["rpc", "capture", "--port", &port], &write, Some(&body));
    let inserted = capture()?;
    let repeated = capture()?;
    if inserted["created"] != true
        || inserted["normal_visible"] != true
        || repeated["created"] != false
        || !inserted["id"].is_string()
        || inserted["id"] != repeated["id"]
    {
        return Err("capture contract".into());
    }
    let mut readers = Vec::new();
    let mut spawn_ms = Vec::new();
    for _ in 0..5 {
        let start = Instant::now();
        readers.push(client.mcp(&port, &read)?);
        spawn_ms.push(start.elapsed().as_millis());
    }
    let mut us = Vec::new();
    for i in 0..50 {
        let start = Instant::now();
        readers[i % 5].recall(i as u32 + 4)?;
        us.push(start.elapsed().as_micros());
    }
    us.sort_unstable();
    let mut samples = Vec::new();
    for _ in 0..3 {
        sleep(Duration::from_secs(2));
        samples.push(sample(&mut service, &mut readers)?);
    }
    for p in &mut readers {
        p.finish()?;
    }
    drop(service);
    dir.close()?;
    println!(
        "{}",
        json!({"os":env::consts::OS,"arch":env::consts::ARCH,"listen_ms":listen_ms,"mcp_through_recall_ms":spawn_ms,"recall_count":us.len(),"recall_p50_us":us[24],"recall_p95_us":us[47],"samples":samples})
    );
    if enforce && samples.iter().any(|s| s["in_budget"] != true) {
        return Err("working set budget exceeded".into());
    }
    Ok(())
}

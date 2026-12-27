//! Exercise the provider's normal request/response path without a network
//! service. Replies only cite sources and versions present in each request.
use super::{check, rows, text};
use evernook_storage::{Result, write_private};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

pub(super) struct Fixture {
    address: SocketAddr,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<Result<()>>>,
}

impl Fixture {
    pub(super) fn configure(path: &Path, live: bool, micro_only: bool) -> Result<Option<Self>> {
        let server = if live { None } else { Some(Self::start()?) };
        let tasks: &[&str] = if micro_only {
            &["micro"]
        } else {
            &["micro", "dream"]
        };
        let mut config = json!({"providers":{}});
        for &task in tasks {
            config["providers"][task] = if let Some(local) = &server {
                json!({"local":{"base_url":format!("http://{}/v1",local.address),"model":task,
                    "thinking":false,"json_mode":true}})
            } else {
                json!({"remote":{"base_url":"https://api.deepseek.com","model":"deepseek-flash","remote":true,
                    "key_env":"DEEPSEEK_API_KEY","thinking":false,"json_mode":true,"timeout":45}})
            };
        }
        if live {
            config["remote_tasks"] = json!(tasks)
        }
        write_private(path, &serde_json::to_vec(&config)?)?;
        Ok(server)
    }

    fn start() -> Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let address = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let done = stop.clone();
        let worker = thread::spawn(move || {
            for incoming in listener.incoming() {
                if done.load(Ordering::Acquire) {
                    break;
                }
                respond(incoming?)?;
            }
            Ok(())
        });
        Ok(Self {
            address,
            stop,
            worker: Some(worker),
        })
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect_timeout(&self.address, Duration::from_secs(1));
        if let Some(handle) = self.worker.take()
            && !matches!(handle.join(), Ok(Ok(())))
        {
            eprintln!("loopback_fixture_failed");
        }
    }
}

fn respond(mut socket: TcpStream) -> Result<()> {
    socket.set_read_timeout(Some(Duration::from_secs(5)))?;
    socket.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut reader = BufReader::new(&socket).take(256 * 1024);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    check(
        line.starts_with("POST /v1/chat/completions "),
        "unexpected_model_request",
    )?;
    let mut size = 0usize;
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" {
            break;
        }
        if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            size = n.trim().parse().map_err(|_| "invalid_content_length")?;
        }
    }
    check((1..=256 * 1024).contains(&size), "invalid_content_length")?;
    let mut data = vec![0; size];
    reader.read_exact(&mut data)?;
    let call: Value = serde_json::from_slice(&data)?;
    let input = serde_json::from_str(text(&call["messages"][1]["content"])?)?;
    let dream = match text(&call["model"])? {
        "micro" => false,
        "dream" => true,
        _ => return Err("unexpected_task".into()),
    };
    let content = json!({"drafts":drafts(&input,dream)?}).to_string();
    let body = json!({"choices":[{"message":{"content":content}}]}).to_string();
    write!(
        socket,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    Ok(())
}

fn drafts(input: &Value, dream: bool) -> Result<Vec<Value>> {
    let mut out = vec![];
    for source in rows(input, "sources").filter(|s| s["role"] == "user") {
        let quote = text(&source["text"])?;
        let (kind, slot) = match quote {
            q if dream && q.contains("始终用温和") => ("soul", "tone"),
            q if dream && q.contains("不用提醒") => ("care", "shopping"),
            _ if dream => continue,
            q if q.contains("周末活动") => ("fact", "meeting"),
            q if q.contains("提醒我") && q.contains("东门") => ("active", "meeting"),
            q if q.contains("提醒我") => ("active", "shopping"),
            q if q.contains('-') || q.contains("蓝色笔记本") => ("episode", "session"),
            _ => continue,
        };
        let mut draft = json!({"kind":kind,"slot":slot,"text":quote,
            "sources":[{"id":source["id"],"quote":quote}]});
        let head = &input["fact_heads"][0];
        if kind == "fact" && quote.contains("西门") {
            draft["action"] = json!(if quote.contains("说错") {
                "correct"
            } else {
                "change"
            });
            draft["slot"] = head["slot"].clone();
            draft["target"] = head["id"].clone();
        } else if matches!(kind, "active" | "care") {
            // Deliberately try to promote the negated reminder at both stages.
            draft["fact_versions"] = if slot == "meeting" {
                json!([head["id"]])
            } else {
                json!([])
            };
        }
        out.push(draft);
    }
    Ok(out)
}

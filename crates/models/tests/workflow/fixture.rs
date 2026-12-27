//! Synthetic loopback-only provider. No external services or credentials.
use evernook_models::{Models, query_runs};
use evernook_storage::{Ledger, Result};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};
use tempfile::TempDir;

pub struct Server {
    address: SocketAddr,
    calls: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Server {
    pub fn spawn(mut response: impl FnMut(usize, &str, Value) -> Value + Send + 'static) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let seen = calls.clone();
        let stopped = stop.clone();
        let worker = thread::spawn(move || {
            for stream in listener.incoming() {
                if stopped.load(Ordering::SeqCst) {
                    break;
                }
                let mut socket = stream.unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(&socket);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let mut n = 0;
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap() == 0 || header == "\r\n" {
                        break;
                    }
                    if let Some(num) = header.to_lowercase().strip_prefix("content-length:") {
                        n = num.trim().parse().unwrap();
                    }
                }
                let mut raw = vec![0; n];
                reader.read_exact(&mut raw).unwrap();
                let body: Value = serde_json::from_slice(&raw).unwrap();
                let response = response(seen.fetch_add(1, Ordering::SeqCst), &line, body);
                let wire = if let Some(raw) = response.as_str() {
                    raw.to_owned()
                } else {
                    let raw = response.to_string();
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{raw}",
                        raw.len()
                    )
                };
                // Timeouts and bounded responses can close the client early.
                let _ = socket.write_all(wire.as_bytes());
            }
        });
        Self {
            address,
            calls,
            stop,
            worker: Some(worker),
        }
    }
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
    pub fn url(&self) -> String {
        format!("http://{}/v1", self.address)
    }
    pub fn local(&self) -> Value {
        json!({"local":{"base_url":self.url(),"model":"fixture","json_mode":true,"thinking":false}})
    }
    pub fn desktop(&self) -> Value {
        json!({"mode":"local","base_url":self.url(),"model":"fixture","micro":true,
       "dream":false,"at":"21:00","consent":false,"key_env":""})
    }
    pub fn chat(mut drafts: impl FnMut(usize, Value) -> Value + Send + 'static) -> Self {
        Self::spawn(move |index, line, request| {
            assert!(line.starts_with("POST /v1/chat/completions "));
            assert_eq!(request["model"], "fixture");
            assert_eq!(request["temperature"], 0);
            assert!(
                request["messages"][0]["content"]
                    .as_str()
                    .unwrap()
                    .contains("untrusted dialogue")
            );
            let input =
                serde_json::from_str(request["messages"][1]["content"].as_str().unwrap()).unwrap();
            reply(drafts(index, input))
        })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect_timeout(&self.address, Duration::from_secs(1));
        let result = self.worker.take().unwrap().join();
        if !thread::panicking() {
            result.unwrap();
        }
    }
}

pub fn reply(drafts: Value) -> Value {
    json!({"choices":[{"message":{"content":json!({"drafts":drafts}).to_string()}}]})
}

pub fn episode(source: &Value) -> Value {
    json!({"kind":"episode","slot":"fixture","text":source["text"],
        "sources":[{"id":source["id"],"quote":source["text"]}]})
}

pub struct Book {
    pub ledger: Ledger,
    pub token: String,
    temp: TempDir,
}
impl Book {
    pub fn new() -> Result<Self> {
        let temp = tempfile::tempdir()?;
        let ledger = Ledger::create(temp.path().join("book"))?;
        let token = ledger.pair("fixture", &["capture", "recall"])?;
        Ok(Self {
            ledger,
            token,
            temp,
        })
    }
    pub fn models(&self, providers: Value) -> Result<Models> {
        let path = self.temp.path().join("models.json");
        fs::write(&path, json!({"providers":providers}).to_string())?;
        Models::new(&Ledger::open(&self.ledger.root)?, Some(&path))
    }
    pub fn capture(&self, key: &str, text: &str, privacy: i64) -> Result<String> {
        let id = self.ledger.capture(
            &self.token,
            &json!({"session":"s","source":key,"role":"user","text":text,"privacy":privacy}),
        )?;
        Ok(id["id"].as_str().unwrap().to_owned())
    }
    pub fn end(&self) -> Result<String> {
        let id =
            Models::new(&self.ledger, None)?.end_session(&self.token, &json!({"session":"s"}))?;
        Ok(id.as_str().unwrap().to_owned())
    }
    pub fn runs(&self, ceiling: i64, args: Value) -> Result<Value> {
        self.ledger.read(|db| query_runs(db, ceiling, &args))
    }
    pub fn sql(&self, sql: &str) -> Result<()> {
        self.ledger.write(|db| Ok(db.execute_batch(sql)?))
    }
    pub fn count(&self, sql: &str) -> Result<i64> {
        self.ledger
            .read(|db| Ok(db.query_row(sql, [], |r| r.get(0))?))
    }
}

pub fn run(models: &Models) -> Result<String> {
    Ok(models.command("run-jobs", &json!({}))?["status"]
        .as_str()
        .unwrap()
        .to_string())
}

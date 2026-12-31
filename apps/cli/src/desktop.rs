//! Trusted desktop pipe. The renderer has a narrower command surface than the CLI.
use crate::{service::Service, viewer::Viewer};
use evernook_host::{
    DshFollower,
    adapters::{self, CaptureMode},
    connect, follow_dsh, profiles,
};
use evernook_memory::owner;
use evernook_models::Models;
use evernook_storage::{Error, Ledger, Result, identifier};
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, Read, Write},
    path::Path,
    sync::Arc,
};

const MAX_FRAME: usize = 32768;
fn reply(value: &Value) -> Result<()> {
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, value)?;
    out.write_all(b"\n")?;
    out.flush()?;
    Ok(())
}
struct Owner<'a> {
    book: &'a Ledger,
    models: Arc<Models>,
    service: &'a Service,
    follower: Option<DshFollower>,
}
impl Drop for Owner<'_> {
    fn drop(&mut self) {
        // Pipe closure revokes dispatch before waiting on the log or viewer.
        self.models.revoke();
    }
}
impl Owner<'_> {
    fn command(&mut self, mut msg: Value) -> Result<Value> {
        let args = msg.as_object_mut().ok_or("invalid_request")?;
        let op = args.remove("op").ok_or("invalid_request")?;
        let op = op.as_str().ok_or("invalid_request")?;
        let empty = args.is_empty();
        let count = args.len();
        let field = |k: &str| {
            msg[k]
                .as_str()
                .ok_or_else(|| Error::from("invalid_request"))
        };
        match op {
            "ping" if empty => Ok(json!({"ok":true})),
            "model_status" | "configure" | "organize" => self.models.command(op, &msg),
            "model_routes" if empty => Ok(json!({"routes": self.models.routes()?})),
            "model_probe" => {
                if empty {
                    Ok(json!({"routes": self.models.probe_all()?}))
                } else {
                    let remote = msg.get("remote").and_then(Value::as_bool).unwrap_or(false);
                    let consent = msg
                        .as_object_mut()
                        .and_then(|m| m.remove("consent"))
                        .and_then(|v| v.as_bool());
                    if remote && consent != Some(true) {
                        return Err("remote_consent_required".into());
                    }
                    Models::probe(&msg)
                }
            }
            "review" | "inspect" | "decide" | "revise" => owner(self.book, op, &msg),
            "withdraw" => {
                let res = owner(self.book, op, &msg)?;
                evernook_memory::invalidate_read_cache(&self.book.identity);
                Ok(res)
            }
            "profiles" | "flush" if empty => {
                Ok(json!({"profiles":self.service.profiles(op=="flush")?}))
            }
            "hosts" if empty => Ok(json!({"hosts": adapters::catalog()})),
            "connect" if count == 2 => {
                let host = field("host")?;
                let capture = field("capture")?;
                let Some(adapter) = adapters::find(host) else {
                    return Err("invalid_request".into());
                };
                if !matches!(capture, "off" | "normal" | "private") {
                    return Err("invalid_request".into());
                }
                if adapter.supports(CaptureMode::LogSync)
                    && self
                        .follower
                        .as_ref()
                        .is_some_and(|job| job.status()["running"] == true)
                {
                    return Err("capture_running".into());
                }
                connect(self.book, host, None, self.service.port(), capture)
            }
            "note" if count == 3 && matches!(field("privacy")?, "normal" | "private") => {
                identifier(field("id")?)?;
                field("text")?;
                owner(self.book, "note", &msg)
            }
            "capture_start" if count == 1 => {
                if self
                    .follower
                    .as_ref()
                    .is_some_and(|job| job.status()["running"] == true)
                {
                    return Err("capture_running".into());
                }
                // The native file picker supplies a single selected log. No discovery.
                let path = Path::new(field("path")?);
                if !path.is_absolute() {
                    return Err("absolute_runtime_path_required".into());
                }
                let job = follow_dsh(&self.book.root.join("agent-dsh"), path, self.service.port())?;
                let status = job.status();
                self.follower = Some(job);
                Ok(status)
            }
            "capture_status" | "capture_stop" if empty => {
                if let Some(job) = &mut self.follower {
                    if op == "capture_stop" {
                        job.stop()
                    }
                    Ok(job.status())
                } else {
                    Ok(
                        json!({"running":false,"captured_messages":0,"completed_text_turns":0,"error":null}),
                    )
                }
            }
            _ => Err("invalid_request".into()),
        }
    }
}

fn next_frame(input: &mut impl BufRead) -> Result<Option<Value>> {
    let mut bytes = Vec::new();
    if input
        .take((MAX_FRAME + 1) as u64)
        .read_until(b'\n', &mut bytes)?
        == 0
    {
        return Ok(None);
    }
    if bytes.len() > MAX_FRAME || !bytes.ends_with(b"\n") {
        // Consume the entire rejected command. Its tail must never execute.
        if !bytes.ends_with(b"\n") {
            input.skip_until(b'\n')?;
        }
        return Ok(Some(Value::Null));
    }
    Ok(Some(serde_json::from_slice(&bytes).unwrap_or(Value::Null)))
}

pub fn run(book: Ledger, port: u16) -> Result<()> {
    let models = Arc::new(Models::desktop(&book)?);
    let service = Service::desktop(&book, port, models.clone())?;
    let viewer = Viewer::start(&book, true, true, false)?;
    let port = service.port();
    let mut owner = Owner {
        book: &book,
        models,
        service: &service,
        follower: None,
    };
    reply(&json!({"root":book.root,"port":port,"viewer":viewer.url}))?;
    if profiles(&book, port, true, true).is_err() {
        eprintln!("outbox_recovery_failed");
    }
    let mut input = io::stdin().lock();
    while let Some(msg) = next_frame(&mut input)? {
        let response = owner.command(msg).unwrap_or_else(|e| json!({"error":e.0}));
        reply(&response)?;
    }
    // Declaration order stops the capture thread before the listener.
    Ok(())
}

//! One ledger service. Only explicitly listed operations cross the paired boundary.
use evernook_host::{Server, serve};
use evernook_memory::{self as memory, checkpoint};
use evernook_models::{Models, job_status, query_runs};
use evernook_storage::{Ledger, Result, authorize};
use serde_json::Value;
use std::{
    sync::{
        Arc,
        mpsc::{self, Sender},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

fn dispatch(book: &Ledger, models: &Models, token: &str, op: &str, args: &Value) -> Result<Value> {
    if !args.is_object() {
        return Err("invalid_arguments".into());
    }
    match op {
        "capture" | "capture.turn" | "capture.receipt" | "stream.append" | "stream.read"
        | "pin" | "evidence" => book.rpc(token, op, args),
        "session.end" => models.end_session(token, args),
        "status" => book.read(|db| {
            authorize(db, token, "confirm")?;
            if args.as_object().is_none_or(|o| !o.is_empty()) {
                return Err("invalid_arguments".into());
            }
            job_status(db)
        }),
        "browse" if args["resource"] == "runs" => book.read(|db| {
            let actor = authorize(db, token, "browse_jobs")?;
            let ceiling = i64::from(actor.scopes.contains("private"));
            let mut page = query_runs(db, ceiling, args)?;
            page["checkpoint"] = Value::String(checkpoint(db, ceiling)?);
            Ok(page)
        }),
        "context" => models.context(token, args),
        "fact" | "read_fact" | "read_topic" | "memory_map" | "browse" | "proposal.list"
        | "proposal.decide" => memory::rpc(book, token, op, args),
        _ => Err("unknown_operation".into()),
    }
}

fn refresh_local_views(book: &Ledger) {
    if memory::flush_heat(book).is_err() {
        eprintln!("heat_save_failed");
    }
    if memory::owner(book, "export", &serde_json::json!({"automatic":true})).is_err() {
        eprintln!("view_refresh_failed");
    }
}

pub struct Service {
    book: Ledger,
    models: Arc<Models>,
    listener: Option<Server>,
    stop: Sender<()>,
    worker: Option<JoinHandle<()>>,
}
impl Service {
    pub fn start(book: &Ledger, port: u16, models: Arc<Models>) -> Result<Self> {
        let ledger = book.clone();
        let rpc = models.clone();
        let listener = serve(book, port, move |token, op, args| {
            dispatch(&ledger, &rpc, token, op, args)
        })?;
        let ledger = book.clone();
        let (stop, stopped) = mpsc::channel();
        let scheduler = Arc::clone(&models);
        let worker = thread::Builder::new()
            .name("organize".into())
            .spawn(move || {
                let mut tick = 0;
                loop {
                    // Jobs persist retry state. Never send error payloads or evidence to logs.
                    if scheduler.tick().is_err() {
                        eprintln!("maintenance_failed");
                    }
                    if tick == 0 {
                        refresh_local_views(&ledger);
                    }
                    tick = (tick + 1) % 3;
                    match stopped.recv_timeout(Duration::from_secs(5)) {
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        _ => break,
                    }
                }
            })?;
        Ok(Self {
            book: book.clone(),
            models,
            listener: Some(listener),
            stop,
            worker: Some(worker),
        })
    }
    pub fn port(&self) -> u16 {
        self.listener.as_ref().expect("running listener").port()
    }
}
impl Drop for Service {
    fn drop(&mut self) {
        self.models.revoke();
        let _ = self.stop.send(());
        drop(self.listener.take());
        if let Some(thread) = self.worker.take() {
            let _ = thread.join();
        }
        refresh_local_views(&self.book);
    }
}

pub fn wait_for_stop() -> Result<()> {
    let (stop, receiver) = mpsc::sync_channel(1);
    ctrlc::set_handler(move || {
        let _ = stop.try_send(());
    })
    .map_err(|_| "signal_unavailable")?;
    receiver.recv().map_err(|_| "signal_unavailable".into())
}

//! One ledger service. Only explicitly listed operations cross the paired boundary.
use evernook_host::{Server, profiles, serve};
use evernook_memory::{self as memory, checkpoint};
use evernook_models::{Models, job_status, query_runs};
use evernook_storage::{DEFAULT_POOL_READERS, Ledger, Result, authorize, now, token_hash};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        mpsc::{self, Sender},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

type Digest = [u8; 32];

#[derive(Default)]
struct Counter {
    count: u64,
    last: Option<String>,
}

#[derive(Default)]
struct Counts {
    reads: Counter,
    writes: Counter,
}

// Desktop only. Keep the most recently active pairings, never request data.
#[derive(Default)]
struct Activity(Mutex<VecDeque<(Digest, Counts)>>);

impl Activity {
    fn record(&self, token: &str, op: &str, reply: &Value) {
        // Pairing probes (memory_map, capture.receipt) and replays stay invisible.
        let read = match op {
            "context" | "read_topic" | "read_fact" | "read_items" | "entity"
            | "entity_timeline" => true,
            "capture.turn" if reply["created"] == true => false,
            _ => return,
        };
        let id = token_hash(token);
        let mut rows = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let mut counts = rows
            .iter()
            .position(|(key, _)| *key == id)
            .and_then(|index| rows.remove(index))
            .map(|(_, counts)| counts)
            .unwrap_or_default();
        let counter = if read {
            &mut counts.reads
        } else {
            &mut counts.writes
        };
        counter.count = counter.count.saturating_add(1);
        counter.last = Some(now());
        if rows.len() == 512 {
            rows.pop_back();
        }
        rows.push_front((id, counts));
    }

    fn summary(&self, reader: Option<Digest>, writer: Option<Digest>) -> Value {
        let rows = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let empty = Counts::default();
        let lookup = |id| {
            rows.iter()
                .find(|(key, _)| Some(*key) == id)
                .map_or(&empty, |(_, counts)| counts)
        };
        let read = &lookup(reader).reads;
        let write = &lookup(writer).writes;
        json!({"reads":read.count,"last_read":read.last,"writes":write.count,"last_write":write.last})
    }
}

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
        "fact" | "read_fact" | "read_topic" | "read_items" | "entity" | "entity_timeline"
        | "memory_map" | "browse" | "proposal.list" | "proposal.decide" => {
            memory::rpc(book, token, op, args)
        }
        _ => Err("unknown_operation".into()),
    }
}

const CATALOG_CHANGES_KEEP_LAST: i64 = 10_000;
const PRUNE_INTERVAL_TICKS: u32 = 360; // ~30 min at 5s tick interval

fn refresh_local_views(book: &Ledger) {
    if memory::flush_heat(book).is_err() {
        eprintln!("heat_save_failed");
    }
    if memory::export_if_changed(book).is_err() {
        eprintln!("view_refresh_failed");
    }
}

fn maintain_catalog_changes(book: &Ledger) {
    if book
        .prune_catalog_changes(CATALOG_CHANGES_KEEP_LAST)
        .is_err()
    {
        eprintln!("catalog_prune_failed");
    }
}

pub struct Service {
    book: Ledger,
    owned_pool: bool,
    models: Arc<Models>,
    activity: Option<Arc<Activity>>,
    listener: Option<Server>,
    stop: Sender<()>,
    worker: Option<JoinHandle<()>>,
}
impl Service {
    pub fn start(book: &Ledger, port: u16, models: Arc<Models>) -> Result<Self> {
        Self::launch(book, port, models, None)
    }
    pub fn desktop(book: &Ledger, port: u16, models: Arc<Models>) -> Result<Self> {
        Self::launch(book, port, models, Some(Arc::default()))
    }
    fn launch(
        book: &Ledger,
        port: u16,
        models: Arc<Models>,
        activity: Option<Arc<Activity>>,
    ) -> Result<Self> {
        let owned_pool = !book.is_pooled();
        if owned_pool {
            book.enable_pool(DEFAULT_POOL_READERS)?;
        }
        let ledger = book.clone();
        let rpc = models.clone();
        let observer = activity.clone();
        let listener = match serve(book, port, move |token, op, args| {
            let reply = dispatch(&ledger, &rpc, token, op, args)?;
            if let Some(observer) = &observer {
                observer.record(token, op, &reply);
            }
            Ok(reply)
        }) {
            Ok(listener) => listener,
            Err(err) => {
                if owned_pool {
                    book.close_pool();
                }
                return Err(err);
            }
        };
        let ledger = book.clone();
        let (stop, stopped) = mpsc::channel();
        let scheduler = Arc::clone(&models);
        let worker = match thread::Builder::new()
            .name("organize".into())
            .spawn(move || {
                let mut tick: u32 = 0;
                let mut prune_tick: u32 = 0;
                loop {
                    // Jobs persist retry state. Never send error payloads or evidence to logs.
                    if scheduler.tick().is_err() {
                        eprintln!("maintenance_failed");
                    }
                    if tick == 0 {
                        refresh_local_views(&ledger);
                    }
                    tick = (tick + 1) % 3;
                    prune_tick += 1;
                    if prune_tick >= PRUNE_INTERVAL_TICKS {
                        prune_tick = 0;
                        maintain_catalog_changes(&ledger);
                    }
                    match stopped.recv_timeout(Duration::from_secs(5)) {
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        _ => break,
                    }
                }
            }) {
            Ok(worker) => worker,
            Err(err) => {
                drop(listener);
                if owned_pool {
                    book.close_pool();
                }
                return Err(err.into());
            }
        };
        Ok(Self {
            book: book.clone(),
            owned_pool,
            models,
            activity,
            listener: Some(listener),
            stop,
            worker: Some(worker),
        })
    }
    pub fn port(&self) -> u16 {
        self.listener.as_ref().expect("running listener").port()
    }
    pub fn profiles(&self, flush: bool) -> Result<Value> {
        let mut rows = profiles(&self.book, self.port(), flush, false)?;
        if let Some(activity) = &self.activity {
            self.book.read(|db| {
                // Resolve current reader and writer on the owner's refresh only.
                // Rotating either pairing detaches its old counts independently.
                let mut keys = db.prepare(
                    "SELECT
                    (SELECT token_hash FROM clients WHERE entry = ?1 || '.recall'),
                    (SELECT token_hash FROM clients WHERE entry = ?1)",
                )?;
                for row in rows.as_array_mut().ok_or("invalid_agent_profile")? {
                    let entry = row["entry"].as_str().ok_or("invalid_agent_profile")?;
                    let (reader, writer) =
                        keys.query_row([entry], |r| Ok((r.get(0)?, r.get(1)?)))?;
                    row["activity"] = activity.summary(reader, writer);
                }
                Ok(())
            })?;
        }
        Ok(rows)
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
        if self.owned_pool {
            self.book.close_pool();
        }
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

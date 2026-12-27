//! Explicitly selected dsh v4 session only. Source ids and instants survive retries.
mod conversation;
mod log;

use crate::{
    Agent, Client,
    maneki::{capture_for_display, normal_receipt, say},
};
use chrono::{DateTime, SecondsFormat, Utc};
use conversation::{Conversation, Turn};
use evernook_storage::Result;
use log::Log;
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
};

#[derive(Default)]
struct Progress {
    stop: Arc<AtomicBool>,
    turns: AtomicU64,
    messages: AtomicU64,
    error: Mutex<Option<String>>,
}

pub struct DshFollower {
    progress: Arc<Progress>,
    worker: Option<JoinHandle<()>>,
}

impl DshFollower {
    pub fn status(&self) -> Value {
        let running = self.worker.as_ref().is_some_and(|w| !w.is_finished());
        let progress = &self.progress;
        json!({"running":running,
            "completed_text_turns":progress.turns.load(Ordering::Acquire),
            "captured_messages":progress.messages.load(Ordering::Acquire),
            "error":*progress.error.lock().unwrap_or_else(|e|e.into_inner())})
    }

    pub fn stop(&mut self) {
        if let Some(worker) = self.worker.take() {
            self.progress.stop.store(true, Ordering::Release);
            worker.thread().unpark();
            if worker.join().is_err() {
                *self
                    .progress
                    .error
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some("dsh_sync_failed".into());
            }
        }
    }
}

impl Drop for DshFollower {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Open and validate the selected profile and log before launching the desktop worker.
/// Desktop following never invokes a generator or a presentation endpoint.
pub fn follow_dsh(profile: &Path, path: &Path, port: u16) -> Result<DshFollower> {
    let (client, private) = Agent::open(profile)?.into_dsh_writer(Some(port))?;
    let progress = Arc::new(Progress::default());
    let log = Log::open(path, true, progress.stop.clone())?;
    let state = progress.clone();
    let worker = thread::Builder::new()
        .name("dsh-follow".into())
        .spawn(move || {
            if let Err(error) = ingest(&client, log, private, None, &state, true) {
                *state.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(error.0);
            }
        })?;
    Ok(DshFollower {
        progress,
        worker: Some(worker),
    })
}

pub fn sync_session(
    client: &Client,
    path: &Path,
    private: bool,
    follow: bool,
    maneki_token_file: Option<&Path>,
) -> Result<Value> {
    let progress = Progress::default();
    let display = maneki_token_file
        .filter(|_| follow && !private)
        .map(|token| (token, Utc::now().timestamp_millis()));
    let log = Log::open(path, follow, progress.stop.clone())?;
    ingest(client, log, private, display, &progress, false)?;
    Ok(json!({"completed_text_turns":progress.turns.load(Ordering::Acquire)}))
}

fn ingest(
    client: &Client,
    mut log: Log,
    private: bool,
    display: Option<(&Path, i64)>,
    progress: &Progress,
    track_creations: bool,
) -> Result<()> {
    let mut conversation = Conversation::default();
    let mut batch = Vec::new();
    while let Some(tail) = log.next(&mut batch)? {
        let live = display.filter(|_| tail).map(|(_, at)| at);
        for line in batch.split(|b| *b == b'\n') {
            if progress.stop.load(Ordering::Acquire) {
                return Ok(());
            }
            if let Some(turn) = conversation.record(line, private, live)? {
                capture_turn(
                    client,
                    turn,
                    display.map(|(token, _)| token),
                    progress,
                    track_creations,
                )?;
            }
        }
    }
    if !conversation.started() && !progress.stop.load(Ordering::Acquire) {
        return Err("dsh_header_required".into());
    }
    Ok(())
}

fn capture_turn(
    client: &Client,
    turn: Turn,
    token: Option<&Path>,
    progress: &Progress,
    track_creations: bool,
) -> Result<()> {
    let mut present = turn.live;
    for event in &turn.events {
        if progress.stop.load(Ordering::Acquire) {
            return Ok(());
        }
        match capture_event(client, event, track_creations || present) {
            Ok(receipt) => {
                if receipt["created"] == true && receipt["saved"] == true {
                    progress.messages.fetch_add(1, Ordering::Release);
                }
                present &= normal_receipt(&receipt, event["role"] == "assistant");
            }
            Err(e) if e.0 == "source_deleted" => present = false,
            Err(e) => return Err(e),
        }
    }
    if let Err(e) = client.call("session.end", &json!({"session":turn.events[0]["session"]})) {
        if e.0 != "session_empty" {
            return Err(e);
        }
        present = false;
    }
    if present
        && let Some(token) = token
        && let Some(answer) = turn.events.last().filter(|v| v["role"] == "assistant")
        && let Some(text) = answer["text"].as_str()
    {
        say(token, text);
    }
    progress.turns.fetch_add(1, Ordering::Release);
    Ok(())
}

fn capture_event(client: &Client, event: &Value, details: bool) -> Result<Value> {
    match capture_for_display(client, details, event) {
        Err(e) if e.0 == "invalid_timestamp" => {
            // rc7 only accepts ISO instants. Legacy receipts cannot authorize presentation.
            let at = event["occurred_at"]
                .as_i64()
                .and_then(DateTime::<Utc>::from_timestamp_millis)
                .ok_or("invalid_timestamp")?;
            let mut legacy = event.clone();
            legacy["occurred_at"] = json!(at.to_rfc3339_opts(SecondsFormat::Micros, false));
            client.call("capture", &legacy)
        }
        result => result,
    }
}

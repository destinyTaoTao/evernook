//! Minimal example demonstrating the embedded engine and loopback REST client.
//! Uses synthetic data in an ephemeral temporary directory.
use evernook_sdk::{
    DetailLevel, EmbeddedEngine, EvidenceRequest, RecallRequest, Result, TurnRequest,
};

fn main() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("evernook-sdk-example-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let engine = EmbeddedEngine::create(&dir)?;
    let writer = engine.pair("demo-writer", &["capture"])?;
    let reader = engine.pair("demo-reader", &["recall"])?;

    let turn = engine.capture_turn(
        &writer,
        &TurnRequest::new(
            "demo",
            "t1",
            "Remember project code PRJ-402.",
            "Noted PRJ-402.",
        ),
    )?;
    let ev = engine.capture_evidence(
        &writer,
        &EvidenceRequest::user("demo", "note-1", "Deployment window is Friday 18:00."),
    )?;
    let index = engine.recall(
        &reader,
        &RecallRequest::new("PRJ-402").detail(DetailLevel::Index),
    )?;
    println!(
        "turn_created={} evidence_id={} index_evidence_hits={}",
        turn.created,
        ev.id,
        index.evidence.len()
    );
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

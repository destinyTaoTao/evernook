//! Exercise independent desktop sessions with synthetic loopback requests only.
#[allow(dead_code)]
#[path = "workflow/fixture.rs"]
mod fixture;
use evernook_models::Models;
use evernook_storage::Result;
use fixture::{Book, Server};
use serde_json::json;
use std::{
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};

#[test]
fn shutdown_cancels_unsent_partitions_without_erasing_owner_settings() -> Result<()> {
    let book = Book::new()?;
    book.capture("normal", "first batch", 0)?;
    book.capture("private", "local batch", 1)?;
    book.end()?;
    let (signal, started) = mpsc::channel();
    let (resume, wait) = mpsc::channel();
    let server = Server::chat(move |index, _| {
        if index == 0 {
            signal.send(()).unwrap();
            wait.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        json!([])
    });
    let models = Arc::new(Models::desktop(&book.ledger)?);
    models.command("configure", &server.desktop())?;
    let worker = models.clone();
    let pending = thread::spawn(move || worker.tick());
    started.recv_timeout(Duration::from_secs(5)).unwrap();
    models.revoke();
    resume.send(()).unwrap();
    let _ = pending.join().unwrap();
    models.tick()?;
    assert_eq!(server.calls(), 1);
    assert!(models.command("organize", &json!({})).is_err());
    let reopened = Models::desktop(&book.ledger)?;
    assert_eq!(
        reopened.command("model_status", &json!({}))?["config"]["mode"],
        "local"
    );
    Ok(())
}

#[test]
fn disabling_desktop_tasks_in_another_controller_revokes_cached_access() -> Result<()> {
    let book = Book::new()?;
    let server = Server::chat(|_, _| json!([]));
    let owner = Models::desktop(&book.ledger)?;
    owner.command("configure", &server.desktop())?;
    let other = Models::desktop(&book.ledger)?;
    let mut off = server.desktop();
    off["mode"] = json!("off");
    owner.command("configure", &off)?;
    book.capture("first", "synthetic after disable", 0)?;
    book.end()?;
    other.tick()?;
    assert_eq!(server.calls(), 0);
    assert_eq!(
        other.command("model_status", &json!({}))?["config"]["mode"],
        "off"
    );
    assert!(other.command("organize", &json!({})).is_err());
    assert_eq!(book.count("SELECT count(*) FROM run_attempts")?, 0);
    Ok(())
}

#[test]
fn failed_commit_never_authorizes_the_new_file_after_reopening() -> Result<()> {
    let book = Book::new()?;
    let server = Server::chat(|_, _| json!([]));
    let owner = Models::desktop(&book.ledger)?;
    let mut enabled = server.desktop();
    enabled["dream"] = json!(true);
    enabled["at"] = json!("10:22");
    // The write itself succeeds, then the deferred constraint fails at COMMIT.
    book.sql("CREATE TABLE simulation(missing TEXT REFERENCES ledger(identity) DEFERRABLE INITIALLY DEFERRED);
        CREATE TRIGGER commit_error AFTER INSERT ON dream_schedule BEGIN INSERT INTO simulation VALUES('none'); END;")?;
    assert!(owner.command("configure", &enabled).is_err());
    drop(owner);
    book.sql("DROP TRIGGER commit_error; DROP TABLE simulation;")?;
    let reopened = Models::desktop(&book.ledger)?;
    let status = reopened.command("model_status", &json!({}))?;
    assert_eq!(status["config"]["mode"], "off");
    assert_eq!(
        reopened.command("dream-schedule", &json!({}))?["at"],
        "21:00"
    );
    book.capture("after", "synthetic after failed commit", 0)?;
    book.end()?;
    reopened.tick()?;
    assert_eq!(server.calls(), 0);
    reopened.command("configure", &enabled)?;
    let recovered = Models::desktop(&book.ledger)?;
    let settings = recovered.command("model_status", &json!({}))?;
    assert_eq!(settings["config"]["mode"], "local");
    assert_eq!(settings["config"]["at"], "10:22");
    Ok(())
}

#[test]
fn changing_another_controller_during_dispatch_stops_the_next_partition() -> Result<()> {
    let book = Book::new()?;
    book.capture("first", "synthetic public", 0)?;
    book.capture("second", "synthetic private", 1)?;
    book.end()?;
    let (signal, started) = mpsc::channel();
    let (resume, wait) = mpsc::channel();
    let server = Server::chat(move |index, _| {
        if index == 0 {
            signal.send(()).unwrap();
            wait.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        json!([])
    });
    let owner = Models::desktop(&book.ledger)?;
    owner.command("configure", &server.desktop())?;
    let other = Models::desktop(&book.ledger)?;
    let task = thread::spawn(move || other.tick());
    started.recv_timeout(Duration::from_secs(5)).unwrap();
    let mut off = server.desktop();
    off["mode"] = json!("off");
    owner.command("configure", &off)?;
    // Switching back to the same settings must not revive an old request.
    owner.command("configure", &server.desktop())?;
    resume.send(()).unwrap();
    let _ = task.join().unwrap();
    assert_eq!(server.calls(), 1);
    Ok(())
}

#[test]
fn legacy_file_is_adopted_once_and_an_uncommitted_replacement_is_inert() -> Result<()> {
    let book = Book::new()?;
    let server = Server::chat(|_, _| json!([]));
    let path = book.ledger.root.join("desktop-models.json");
    let raw = serde_json::to_vec_pretty(&server.desktop())?;
    evernook_storage::write_private(&path, &raw)?;
    let owner = Models::desktop(&book.ledger)?;
    assert_eq!(
        owner.command("model_status", &json!({}))?["config"]["mode"],
        "local"
    );
    assert_eq!(std::fs::read(&path)?, raw);
    book.capture("before", "synthetic expected", 0)?;
    book.end()?;
    owner.tick()?;
    assert_eq!(server.calls(), 1);
    let mut changed = server.desktop();
    changed["model"] = json!("uncommitted");
    evernook_storage::write_private(&path, &serde_json::to_vec(&changed)?)?;
    book.capture("after", "synthetic omitted", 0)?;
    book.end()?;
    owner.tick()?;
    let restarted = Models::desktop(&book.ledger)?;
    restarted.tick()?;
    assert_eq!(
        restarted.command("model_status", &json!({}))?["config"]["mode"],
        "off"
    );
    assert_eq!(server.calls(), 1);
    Ok(())
}

#[test]
fn an_oversized_legacy_file_can_be_replaced_by_an_explicit_owner_configuration() -> Result<()> {
    let book = Book::new()?;
    let server = Server::chat(|_, _| json!([]));
    let path = book.ledger.root.join("desktop-models.json");
    evernook_storage::write_private(&path, &vec![b' '; 8193])?;
    let owner = Models::desktop(&book.ledger)?;
    assert_eq!(
        owner.command("model_status", &json!({}))?["config"]["mode"],
        "off"
    );
    owner.command("configure", &server.desktop())?;
    assert_eq!(
        Models::desktop(&book.ledger)?.command("model_status", &json!({}))?["config"]["mode"],
        "local"
    );
    Ok(())
}

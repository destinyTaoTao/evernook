use evernook_models::Models;
use evernook_storage::{Ledger, Result, write_private};
use serde_json::{Value, json};
use std::fs;

fn local() -> Value {
    json!({"mode":"local", "base_url":"http://127.0.0.1:19111/v1", "model":"synthetic",
        "key_env":"FIXTURE_KEY", "micro":true, "dream":true, "at":"06:15", "consent":false})
}

fn change(mut base: Value, patch: Value) -> Value {
    for (key, value) in patch.as_object().unwrap() {
        base[key] = value.clone();
    }
    base
}

#[test]
fn desktop_only_loads_valid_owner_settings_and_never_leaks_consent_or_credentials() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let ledger = Ledger::create(temp.path().join("trial"))?;
    let models = Models::desktop(&ledger)?;
    let path = ledger.root.join("desktop-models.json");
    let before = models.command("model_status", &json!({}))?;
    assert_eq!(before["config"]["mode"], "off");
    assert_eq!(before["running"], false);
    assert!(models.command("organize", &json!({})).is_err());
    assert!(
        models
            .command("model_status", &json!({"token":"not-needed"}))
            .is_err()
    );
    for invalid in [
        json!({"mode":"remote","base_url":"https://synthetic.invalid/v1"}),
        json!({"mode":"remote","consent":true}),
        json!({"consent":1}),
        json!({"mode":"other"}),
        json!({"model":"sk-syntheticfixture123"}),
        json!({"key_env":"Not a name"}),
        json!({"key":"fixture"}),
        json!({"micro":false,"dream":false}),
        json!({"micro":1}),
        json!({"at":"24:00"}),
        json!({"at":"8:01"}),
        json!({"base_url":"http://user:test@127.0.0.1"}),
        json!({"base_url":"http://127.0.0.1?key=synthetic"}),
        json!({"base_url":"http://127.0.0.1#secret"}),
        json!({"base_url":"http://example.org"}),
        json!({"base_url":"http://localhost:1111"}),
        json!({"base_url":"http://127.1:1111"}),
        json!({"base_url":"http://127.0.0.1:99999"}),
    ] {
        assert!(
            models
                .command("configure", &change(local(), invalid.clone()))
                .is_err(),
            "{invalid}"
        );
    }
    assert!(!path.exists());
    assert_eq!(models.command("model_status", &json!({}))?, before);
    let saved = models.command("configure", &local())?;
    assert!(saved["config"].get("consent").is_none());
    assert_eq!(saved["config"]["key_env"], "FIXTURE_KEY");
    let persisted: Value = serde_json::from_slice(&fs::read(&path)?)?;
    assert_eq!(persisted, local());
    assert_eq!(
        Models::desktop(&ledger)?.command("model_status", &json!({}))?,
        saved
    );
    assert_eq!(
        Models::new(&ledger, None)?.command("model_status", &json!({}))?["config"]["mode"],
        "off"
    );
    assert_eq!(models.command("organize", &json!({}))?["running"], true);
    assert_eq!(
        models.command("configure", &change(local(), json!({"mode":"off"})))?["running"],
        false
    );
    write_private(&path, br#"{"secret":"fixture-sensitive"}"#)?;
    let bad = Models::desktop(&ledger)?.command("model_status", &json!({}))?;
    assert_eq!(bad["config"]["mode"], "off");
    assert_eq!(bad["error"], "invalid_provider_config");
    assert!(!bad.to_string().contains("fixture-sensitive"));
    Ok(())
}

#[test]
fn linked_owner_file_cannot_grant_access_or_be_replaced() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let ledger = Ledger::create(temp.path().join("trial"))?;
    let other = ledger.root.join("linked");
    let path = ledger.root.join("desktop-models.json");
    let raw = serde_json::to_vec(&local())?;
    write_private(&other, &raw)?;
    fs::hard_link(&other, &path)?;
    let models = Models::desktop(&ledger)?;
    assert_eq!(
        models.command("model_status", &json!({}))?["config"]["mode"],
        "off"
    );
    assert!(models.command("configure", &local()).is_err());
    assert_eq!(fs::read(path)?, raw);
    Ok(())
}

#[test]
fn model_file_rejects_unknown_routes_tasks_and_auth_overrides() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let ledger = Ledger::create(temp.path().join("trial"))?;
    let file = temp.path().join("models.json");
    let provider = json!({"base_url":"http://127.0.0.1:9000/v1","model":"test"});
    for invalid in [
        json!({"other":true}),
        json!({"remote_tasks":["bad"]}),
        json!({"remote_tasks":"micro"}),
        json!({"providers":{"bad":{"local":provider}}}),
        json!({"providers":{"micro":{"remote":provider}}}),
        json!({"providers":{"micro":{"local":change(provider.clone(),json!({"remote":true}))}}}),
        json!({"providers":{"dream":{"local":change(provider.clone(),json!({"query_timeout":4}))}}}),
        json!({"providers":{"dream":{"local":change(provider.clone(),json!({"timeout":0.1}))}}}),
        json!({"providers":{"dream":{"local":change(provider.clone(),json!({"thinking":"false"}))}}}),
        json!({"providers":{"micro":{"local":change(provider.clone(),json!({"api_key":"SENSITIVE"}))}}}),
    ] {
        fs::write(&file, serde_json::to_vec(&invalid)?)?;
        assert!(Models::new(&ledger, Some(&file)).is_err(), "{invalid}");
    }
    fs::write(
        &file,
        format!(
            "\u{feff}{}",
            json!({"providers":{"micro":{"local":provider}}})
        ),
    )?;
    Models::new(&ledger, Some(&file))?;
    fs::write(&file, format!("{}{}", "{}", " ".repeat(32768)))?;
    assert!(Models::new(&ledger, Some(&file)).is_err());
    Ok(())
}

#[test]
fn schedule_is_persistent_and_authoritative_over_settings() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let ledger = Ledger::create(temp.path().join("trial"))?;
    let desktop = Models::desktop(&ledger)?;
    let cli = Models::new(&ledger, None)?;
    let initial = cli.command("dream-schedule", &json!({}))?;
    assert_eq!(
        initial,
        json!({"at":"21:00","enabled":true,"last_slot_day":null,"timezone":"local"})
    );
    desktop.command("configure", &local())?;
    assert_eq!(cli.command("dream-schedule", &json!({}))?["at"], "06:15");
    let set = cli.command("dream-schedule", &json!({"at":"02:15"}))?;
    for invalid in [
        json!({"off":true,"at":"01:00"}),
        json!({"at":"24:15"}),
        json!({"at":"2:03"}),
        json!({"at":"08:60"}),
    ] {
        assert!(cli.command("dream-schedule", &invalid).is_err());
    }
    assert_eq!(
        desktop.command("model_status", &json!({}))?["config"]["at"],
        "02:15"
    );
    assert_eq!(
        Models::new(&ledger, None)?.command("dream-schedule", &json!({}))?,
        set
    );
    assert_eq!(
        cli.command("dream-schedule", &json!({"off":true}))?["enabled"],
        false
    );
    Ok(())
}

#[test]
fn end_is_idempotent_and_replaying_long_sources_requires_an_explicit_request() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let ledger = Ledger::create(temp.path().join("trial"))?;
    let capture = ledger.pair("host", &["capture"])?;
    let other = ledger.pair("second", &["capture"])?;
    let read = ledger.pair("reader", &["recall"])?;
    let models = Models::new(&ledger, None)?;
    let session = json!({"session":"s"});
    assert!(models.end_session(&capture, &session).is_err());
    let id = "legacy";
    // Seed a pre-pagination record without a modern capture receipt.
    ledger.write(|db| {
        db.execute(
            "INSERT INTO evidence(id,entry,session,branch,source,role,occurred,recorded,privacy,body,fingerprint)
             VALUES (?1,'host','s','main','first','user',?2,?2,0,?3,x'00')",
            rusqlite::params![id, evernook_storage::now(), "木".repeat(600)],
        )?;
        Ok(())
    })?;
    assert!(models.end_session(&other, &session).is_err());
    assert!(models.end_session(&read, &session).is_err());
    let job = models.end_session(&capture, &session)?;
    assert_eq!(models.end_session(&capture, &session)?, job);
    let args = json!({"id":id});
    assert_eq!(
        models.command("backfill-long", &args)?["status"],
        "not_completed_by_legacy_worker"
    );
    ledger.write(|db| {
        db.execute(
            "UPDATE jobs SET finished='old' WHERE id=?1",
            [job.as_str().unwrap()],
        )?;
        db.execute("INSERT INTO micro_processed VALUES(?1)", [id])?;
        Ok(())
    })?;
    assert_eq!(models.end_session(&capture, &session)?, job);
    assert_eq!(
        models.command("status", &json!({}))?["jobs"],
        json!({"finished":1})
    );
    assert_eq!(models.command("backfill-long", &args)?["status"], "queued");
    assert_eq!(
        models.command("backfill-long", &args)?["status"],
        "already_tracked"
    );
    assert_eq!(
        models.command("status", &json!({}))?["jobs"],
        json!({"queued":1})
    );
    assert!(
        models.command("status", &json!({}))?["recent"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    ledger.write(|db| {
        db.execute("UPDATE evidence SET hidden=1 WHERE id=?1", [id])?;
        Ok(())
    })?;
    assert!(models.command("backfill-long", &args).is_err());
    Ok(())
}

//! Local wall-clock scheduling. The date cursor and enqueue share a transaction.
use chrono::{DateTime, Duration, FixedOffset, Local, NaiveDate, NaiveTime, SecondsFormat};
use evernook_storage::{Ledger, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

pub const DEFAULT_AT: &str = "21:00";
type LocalTime = DateTime<FixedOffset>;

pub fn local_time() -> LocalTime {
    Local::now().fixed_offset()
}

pub fn read(db: &Connection) -> Result<(Option<String>, Option<String>)> {
    Ok(db
        .query_row(
            "SELECT at,last_day FROM dream_schedule WHERE singleton=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .unwrap_or_else(|| (Some(DEFAULT_AT.into()), None)))
}

pub fn validate(at: &str) -> Result<()> {
    if at.len() != 5
        || !at.as_bytes().iter().enumerate().all(|(i, &c)| {
            if i == 2 {
                c == b':'
            } else {
                c.is_ascii_digit()
            }
        })
        || NaiveTime::parse_from_str(at, "%H:%M").is_err()
    {
        return Err("invalid_dream_time".into());
    }
    Ok(())
}

pub fn set(db: &Connection, at: Option<&str>, local: LocalTime) -> Result<()> {
    if let Some(at) = at {
        validate(at)?;
    }
    let (old, last) = read(db)?;
    if old.as_deref() == at && last.is_some() {
        return Ok(());
    }
    let mut day = local.date_naive();
    if at.is_some_and(|time| local.format("%H:%M").to_string().as_str() <= time) {
        day -= Duration::days(1);
    }
    db.execute(
        "INSERT OR REPLACE INTO dream_schedule VALUES(1,?1,?2)",
        params![at, day.to_string()],
    )?;
    Ok(())
}

pub fn command(ledger: &Ledger, args: &Value) -> Result<Value> {
    let off = match args.get("off") {
        None => false,
        Some(v) => v.as_bool().ok_or("invalid_request")?,
    };
    let at = match &args["at"] {
        Value::Null => None,
        Value::String(s) if !off => Some(s.as_str()),
        _ => return Err("invalid_dream_time".into()),
    };
    if off || at.is_some() {
        ledger.write(|db| set(db, at, local_time()))?;
    }
    let (at, last) = ledger.read(read)?;
    Ok(json!({"enabled":at.is_some(),"at":at,"timezone":"local","last_slot_day":last}))
}

fn next_slot(db: &Connection, local: LocalTime) -> Result<Option<(NaiveDate, Option<NaiveDate>)>> {
    let (at, last) = read(db)?;
    let Some(at) = at else { return Ok(None) };
    validate(&at)?;
    let mut day = local.date_naive();
    if local.format("%H:%M").to_string() < at {
        day -= Duration::days(1);
    }
    let last = last
        .map(|s| s.parse::<NaiveDate>().map_err(|_| "invalid_dream_time"))
        .transpose()?;
    Ok(last
        .is_none_or(|previous| previous < day)
        .then_some((day, last)))
}

/// Find a single catch-up date, even after several missed days. A newly
/// initialized cursor before today's time only arms tonight's slot.
pub fn queue_daily(ledger: &Ledger, scheduled: bool, local: LocalTime) -> Result<Option<String>> {
    if scheduled && ledger.read(|db| next_slot(db, local))?.is_none() {
        return Ok(None);
    }
    ledger.write(|db| {
        let mut days = 7;
        let mut day = local.date_naive();
        if scheduled {
            let Some((slot, last)) = next_slot(db, local)? else { return Ok(None) };
            db.execute("INSERT OR REPLACE INTO dream_schedule VALUES (1,?1,?2)", params![read(db)?.0, slot.to_string()])?;
            if let Some(last) = last {
                days = days.max((day - last).num_days() + 1);
            } else if slot < day {
                return Ok(None);
            }
            day = slot;
        }
        let key = format!("dream:{day}");
        let due = local.to_utc().to_rfc3339_opts(SecondsFormat::Micros, false);
        let earliest = (local - Duration::days(days)).to_utc().to_rfc3339_opts(SecondsFormat::Micros, false);
        let parts: Option<bool> = db.query_row("SELECT max(state IN('retry','waiting_model')) FROM dream_partitions WHERE job=?1", [&key], |r| r.get(0))?;
        if let Some(pending) = parts {
            return Ok(pending.then_some(key));
        }
        let cutoff: Option<String> = db.query_row(
            "SELECT max(recorded) FROM evidence WHERE hidden=0 AND privacy<2
            AND recorded BETWEEN ?1 AND ?2 AND NOT EXISTS(SELECT 1 FROM approval_intents a WHERE a.evidence=evidence.id)",
            params![earliest, due],
            |r| r.get(0),
        )?;
        let previous: Option<String> = db.query_row("SELECT max(cutoff) FROM jobs WHERE kind='dream' AND id<>?1", [&key], |r| r.get(0))?;
        if cutoff <= previous {
            return Ok(None);
        }
        db.execute(
            "INSERT INTO jobs(id,kind,due,cutoff) VALUES(?1,'dream',?2,?3)
            ON CONFLICT(id) DO UPDATE SET cutoff=excluded.cutoff,due=excluded.due,retry=NULL
            WHERE jobs.finished IS NULL AND jobs.lease IS NULL AND jobs.cutoff<excluded.cutoff
            AND NOT EXISTS(SELECT 1 FROM dream_partitions p WHERE p.job=jobs.id)",
            params![key, due, cutoff],
        )?;
        Ok(Some(key))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use evernook_storage::timestamp;
    fn time(day: usize, hm: &str) -> LocalTime {
        DateTime::parse_from_rfc3339(&format!("2025-05-{day:02}T{hm}:00+08:00")).unwrap()
    }
    fn record(ledger: &Ledger, day: usize, hm: &str) -> Result<()> {
        ledger.write(|db| {
            db.execute(
                "INSERT INTO evidence(id,entry,session,branch,source,role,occurred,recorded,privacy,body,fingerprint)
                 VALUES (?2,'fixture','s','main',?2,'user',?1,?1,0,'fixture',x'00')",
                params![timestamp(&time(day, hm).to_rfc3339())?, format!("day{day}")],
            )?;
            Ok(())
        })
    }

    #[test]
    fn wake_catches_up_once_and_includes_sources_before_a_long_sleep() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let db = Ledger::create(temp.path().join("trial"))?;
        assert_eq!(queue_daily(&db, true, time(1, "20:59"))?, None);
        record(&db, 1, "20:59")?;
        assert_eq!(
            queue_daily(&db, true, time(2, "06:00"))?.as_deref(),
            Some("dream:2025-05-01")
        );
        assert_eq!(queue_daily(&db, true, time(2, "06:00"))?, None);
        record(&db, 2, "12:00")?;
        let other = Ledger::open(&db.root)?;
        let worker = std::thread::spawn(move || queue_daily(&other, true, time(20, "22:00")));
        let mut slots = [
            queue_daily(&db, true, time(20, "22:00"))?,
            worker.join().unwrap()?,
        ];
        slots.sort();
        assert_eq!(slots, [None, Some("dream:2025-05-20".into())]);
        assert_eq!(queue_daily(&db, true, time(20, "19:00"))?, None);
        assert_eq!(queue_daily(&db, true, time(21, "21:00"))?, None);
        Ok(())
    }
    #[test]
    fn cursor_is_consumed_when_empty_and_rolled_back_when_enqueue_fails() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let db = Ledger::create(temp.path().join("trial"))?;
        db.write(|c| set(c, Some("07:35"), time(1, "07:00")))?;
        assert_eq!(queue_daily(&db, true, time(1, "07:35"))?, None);
        record(&db, 1, "08:00")?;
        assert_eq!(queue_daily(&db, true, time(1, "08:00"))?, None);
        db.write(|c| {
            Ok(c.execute_batch(
                "CREATE TRIGGER fail_dream BEFORE INSERT ON jobs WHEN NEW.kind='dream'
                    BEGIN SELECT RAISE(ABORT,'synthetic'); END",
            )?)
        })?;
        assert!(queue_daily(&db, true, time(2, "07:35")).is_err());
        assert_eq!(db.read(read)?.1.as_deref(), Some("2025-05-01"));
        db.write(|c| Ok(c.execute_batch("DROP TRIGGER fail_dream")?))?;
        assert_eq!(
            queue_daily(&db, true, time(2, "07:36"))?.as_deref(),
            Some("dream:2025-05-02")
        );
        db.write(|c| set(c, None, time(2, "07:36")))?;
        record(&db, 3, "08:00")?;
        assert_eq!(queue_daily(&db, true, time(3, "09:00"))?, None);
        db.write(|c| set(c, Some("06:30"), time(3, "09:00")))?;
        assert_eq!(queue_daily(&db, true, time(4, "06:29"))?, None);
        assert_eq!(
            queue_daily(&db, true, time(4, "06:30"))?.as_deref(),
            Some("dream:2025-05-04")
        );
        Ok(())
    }
}

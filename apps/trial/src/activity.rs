//! Count receipt days and whole attempts without selecting dialogue or model text.
use crate::trial::CAPTURE;
use chrono::NaiveDate;
use evernook_storage::{Ledger, Result, now};
use rusqlite::params;
use std::collections::{BTreeMap, HashMap};

pub type Counts = HashMap<String, i64>;
type Activity = BTreeMap<NaiveDate, Counts>;

fn date(value: String) -> Result<NaiveDate> {
    value.parse().map_err(|_| "invalid_trial_date".into())
}

fn increment(day: &mut Counts, key: &str, delta: i64) {
    *day.entry(key.to_owned()).or_default() += delta;
}

pub fn activity(book: &Ledger) -> Result<Activity> {
    book.read(|db|{
        let mut days=Activity::new();
        let mut receipts=db.prepare(
            "SELECT date(recorded,'localtime'),role,count(*) FROM evidence
             WHERE entry=? AND privacy=0 AND hidden=0 AND role IN ('user','assistant')
             GROUP BY 1,2")?;
        let mut rows=receipts.query([CAPTURE])?;
        while let Some(row)=rows.next()?{
            days.entry(date(row.get(0)?)?).or_default().insert(row.get(1)?,row.get(2)?);
        }
        // A result covers all partitions. Deduplicate attempts before counting
        // outputs. Purging can cascade-delete links, making older totals unsafe.
        let mut runs=db.prepare(
            "WITH inputs AS (
                 SELECT i.run, e.entry=?1 AND e.hidden=0 AND e.privacy=0 AS visible
                 FROM run_inputs i JOIN evidence e ON e.id=i.evidence)
             SELECT date(a.started,'localtime'),j.kind,coalesce(r.state,
                 CASE WHEN j.lease=a.lease AND j.lease_until>?2 THEN 'running' ELSE 'interrupted' END),
                 min(i.visible) AND a.started>coalesce((SELECT max(recorded) FROM controls WHERE kind='purge'),''),
                 r.accepted,r.conversion_rejected+r.validation_rejected
             FROM run_attempts a JOIN inputs i ON i.run=a.seq JOIN jobs j ON j.id=a.job
             LEFT JOIN run_results r ON r.run=a.seq
             WHERE j.kind IN ('micro','dream')
             GROUP BY a.seq HAVING max(i.visible)")?;
        let mut attempts=runs.query(params![CAPTURE,now()])?;
        while let Some(row)=attempts.next()?{
            let day=days.entry(date(row.get(0)?)?).or_default();
            let kind:String=row.get(1)?;
            let state:String=row.get(2)?;
            let suffix=match state.as_str(){
                "completed"=>"done",
                "partial"|"retry"|"running"|"interrupted"|"stale"|"model_unconfigured"|"no_evidence"=>&state,
                _=>"other",
            };
            increment(day,&kind,1);
            increment(day,&format!("{kind}_{suffix}"),1);
            let Some(accepted)=row.get::<_,Option<i64>>(4)? else {continue};
            let rejected:i64=row.get(5)?;
            if !row.get::<_,bool>(3)? {
                increment(day,&format!("{kind}_unattributed"),1);
            }else if matches!(suffix,"done"|"partial") || accepted>0 || rejected>0{
                increment(day,&format!("{kind}_reported"),1);
                increment(day,&format!("{kind}_accepted"),accepted);
                increment(day,&format!("{kind}_rejected"),rejected);
                if suffix=="done" && accepted==0 && rejected==0{
                    increment(day,&format!("{kind}_empty"),1);
                }
            }
        }
        Ok(days)
    })
}

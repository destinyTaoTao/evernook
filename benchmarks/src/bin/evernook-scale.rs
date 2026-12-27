//! End-to-end lexical recall using only a newly created synthetic ledger.
#[path = "../quality/core.rs"]
mod core;
#[path = "../scale/mod.rs"]
mod scale;

use evernook_host::Client;
use evernook_storage::{Error, Ledger, Result};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    path::Path,
    process::ExitCode,
    time::{Duration, Instant},
};

const TARGET_MS: u64 = 200;

#[derive(Default)]
struct Samples {
    times: Vec<Duration>,
    largest: usize,
    truncated: usize,
}

impl Samples {
    fn record(&mut self, elapsed: Duration, bytes: usize, truncated: bool) {
        self.times.push(elapsed);
        self.largest = self.largest.max(bytes);
        self.truncated += usize::from(truncated);
    }
}

// Nearest rank over all calls, retaining outliers. No latency samples from
// startup, fixture creation, warm-up, validation or serialization for output.
fn latency(times: &[Duration]) -> Value {
    let mut sorted = times.to_vec();
    sorted.sort_unstable();
    let at = |percent: usize| {
        sorted[(sorted.len() * percent).div_ceil(100) - 1].as_nanos() as f64 / 1_000_000.0
    };
    json!({"p50":at(50),"p95":at(95),"max":at(100)})
}

fn run(exe: &Path, smoke: bool) -> Result<Value> {
    let exe = exe.canonicalize()?;
    if !exe.is_file() {
        return Err("invalid_core".into());
    }
    let digest = format!("{:x}", Sha256::digest(fs::read(&exe)?));
    let (count, warmup, measured) = if smoke {
        (100, 4, 8)
    } else {
        (10_000, 20, 100)
    };
    let tmp = tempfile::tempdir()?;
    let ledger = Ledger::create(tmp.path().join("memory"))?;
    let data = scale::seed(&ledger, count)?;
    let token = ledger.pair("scale-reader", &["recall"])?;
    let mut child = core::Core::start(&exe, tmp.path(), None)?;
    let client = Client::new(child.port, &token)?;
    let args = scale::CASES.map(scale::Case::args);
    let mut groups = scale::CASES.map(|_| Samples::default());
    let mut all = Samples::default();
    for call in 0..warmup + measured {
        let index = call % scale::CASES.len();
        let case = scale::CASES[index];
        let start = Instant::now();
        let result = client.call("context", &args[index]);
        let elapsed = start.elapsed();
        let packet = result.map_err(|_| "context_rpc_failed")?;
        let bytes = data
            .check(case, &packet)
            .map_err(|e| Error(format!("{}:{}", case.name(), e.0)))?;
        if call >= warmup {
            let truncated = packet["truncated"] == true;
            all.record(elapsed, bytes, truncated);
            groups[index].record(elapsed, bytes, truncated);
        }
    }
    child.close()?;
    let result = latency(&all.times);
    let meets = !smoke && result["p95"].as_f64().ok_or("missing_latency")? <= TARGET_MS as f64;
    let cases = scale::CASES.iter().zip(groups).map(|(case,group)| {
        json!({"case":case.name(),"verified":group.times.len(),"latency_ms":latency(&group.times),
            "truncated":group.truncated,"max_response_bytes":group.largest})
    }).collect::<Vec<_>>();
    Ok(json!({
        "fixture":"scale-v1","mode":if smoke {"smoke"} else {"full"},
        "os":env::consts::OS,"arch":env::consts::ARCH,"core_sha256":digest,
        "originals":count,"episodes":count/5,"transport":"encrypted_loopback_rpc",
        "retrieval":"lexical","budget_bytes":scale::BUDGET,"warmup_verified":warmup,
        "measured":measured,"verified":all.times.len(),"max_response_bytes":all.largest,
        "truncated":all.truncated,"percentile":"nearest_rank","latency_ms":result,"queries":cases,
        "target_p95_ms":TARGET_MS,"target_met":(!smoke).then_some(meets)
    }))
}

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let result = match args.as_slice() {
        [arg, exe] if arg == "--core" => run(Path::new(exe), false),
        [arg, exe, flag] if arg == "--core" && flag == "--smoke" => run(Path::new(exe), true),
        _ => Err("usage: evernook-scale --core EXE [--smoke]".into()),
    };
    match result {
        Ok(report) => {
            println!("{report}");
            if report["target_met"] == false {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            }
        }
        Err(e) => {
            eprintln!("{}", json!({"error":e.0}));
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_rank_keeps_the_slowest_calls() {
        let times = (1..=100)
            .rev()
            .map(Duration::from_millis)
            .collect::<Vec<_>>();
        let result = latency(&times);
        assert_eq!(result["p50"], 50.0);
        assert_eq!(result["p95"], 95.0);
        assert_eq!(result["max"], 100.0);
    }

    #[test]
    fn all_four_queries_require_real_sources_and_allow_rank_changes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let ledger = Ledger::create(dir.path().join("memory"))?;
        let data = scale::seed(&ledger, 100)?;
        let token = ledger.pair("reader", &["recall"])?;
        for case in scale::CASES {
            let mut packet = evernook_memory::rpc(&ledger, &token, "context", &case.args())?;
            data.check(case, &packet)?;
            packet["memories"].as_array_mut().unwrap().reverse();
            packet["evidence"].as_array_mut().unwrap().reverse();
            data.check(case, &packet)?;
            let mut empty = packet.clone();
            empty["memories"] = serde_json::json!([]);
            empty["evidence"] = serde_json::json!([]);
            assert!(data.check(case, &empty).is_err());
            let mut oversized = packet.clone();
            oversized["extra"] = json!("字".repeat(scale::BUDGET / 3 + 1));
            assert_eq!(
                data.check(case, &oversized).unwrap_err().0,
                "invalid_byte_budget"
            );
            if packet["memories"][0].is_object() {
                packet["memories"][0]["sources"][0]["end"] = serde_json::json!(99999);
            } else {
                packet["evidence"][0]["id"] = serde_json::json!("wrong-source");
            }
            assert!(data.check(case, &packet).is_err());
        }
        Ok(())
    }
}

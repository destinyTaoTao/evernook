//! A single 16-session arm. Refuse to guess whether a billable run is intended.
use evernook_benchmarks::quality::Batch;
use evernook_storage::Result;
use std::{env, path::Path, process::ExitCode};

fn run(args: &[String]) -> Result<()> {
    let [mode, entry, engine, core, attempt, output] = args else {
        return Err("usage: evernook-quality --preflight-only|--live ENTRY --core|--control-adapter EXE 1|2 OUTPUT.jsonl".into());
    };
    let offline = match mode.as_str() {
        "--preflight-only" => true,
        "--live" => false,
        _ => return Err("invalid_mode".into()),
    };
    let control = match engine.as_str() {
        "--core" => false,
        "--control-adapter" => true,
        _ => return Err("invalid_engine".into()),
    };
    let attempt = attempt.parse().map_err(|_| "invalid_attempt")?;
    Batch {
        entry: entry.into(),
        core: core.into(),
        attempt,
        control,
        offline,
    }
    .run(Path::new(output))
}

fn main() -> ExitCode {
    match run(&env::args().skip(1).collect::<Vec<_>>()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

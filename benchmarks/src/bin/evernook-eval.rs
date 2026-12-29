//! Synthetic diagnostics. By default no provider or user data is accessed.
#[path = "../situated/mod.rs"]
mod situated;
use evernook_benchmarks::dsh;
use evernook_host::Options;
use evernook_storage::Result;
use serde_json::{Value, json};
use std::{
    env,
    io::{self, Write},
    path::Path,
    process::ExitCode,
};

fn run(args: &[String]) -> Result<()> {
    let (mode, words) = args.split_first().ok_or("expected_situated_or_profile")?;
    let opts = match mode.as_str() {
        "situated" => Options::parse(
            words,
            0,
            &["--probe", "--dsh-entry"],
            &["--linked", "--summary", "--host"],
        )?,
        "profile" => Options::parse(
            words,
            0,
            &["--probe", "--dsh-entry", "--arm", "--repeats"],
            &[],
        )?,
        _ => return Err("expected_situated_or_profile".into()),
    };
    let entry = opts.get("--dsh-entry").map(Path::new);
    let probe = opts.get("--probe");
    let rows = if mode == "profile" {
        let repeats = opts
            .get("--repeats")
            .unwrap_or("1")
            .parse()
            .map_err(|_| "invalid_repeat_count")?;
        let meta = entry.map(dsh::info).transpose()?;
        let mut rows = situated::profile_use(probe, opts.get("--arm"), repeats, entry)?;
        if let Some(Value::Object(fields)) = meta {
            rows[0]
                .as_object_mut()
                .ok_or("missing_manifest")?
                .extend(fields);
        }
        rows
    } else if opts.get("--host").is_some() {
        if opts.get("--linked").is_some() || opts.get("--summary").is_some() {
            return Err("invalid_host_options".into());
        }
        situated::host_turns(probe, entry)?
    } else {
        let mut rows = situated::run(probe, entry, opts.get("--linked").is_some())?;
        if opts.get("--summary").is_some() {
            let diagnostics = situated::summary(&rows)?;
            rows.push(json!({"type":"summary","metrics":diagnostics}));
        }
        rows
    };
    let failed = rows
        .iter()
        .any(|r| r.get("error").is_some() || r.get("answer_error").is_some());
    let mut output = io::stdout().lock();
    for row in rows {
        serde_json::to_writer(&mut output, &row)?;
        output.write_all(b"\n")?;
    }
    output.flush()?;
    if failed {
        return Err("evaluation_incomplete".into());
    }
    Ok(())
}
fn main() -> ExitCode {
    match run(&env::args().skip(1).collect::<Vec<_>>()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(code) => {
            eprintln!("{code}");
            ExitCode::FAILURE
        }
    }
}

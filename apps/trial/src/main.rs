mod activity;
mod capture;
mod daily;
mod processing;
mod runtime;
mod trial;
mod web;

use chrono::Local;
use evernook_host::Options;
use evernook_storage::Result;
use serde_json::{Value, json};
use std::{
    env,
    io::{self, Read, Write},
    path::Path,
    process::ExitCode,
};
use trial::Trial;

fn command(args: &[String]) -> Result<Value> {
    let (operation, words) = args.split_first().ok_or("command_required")?;
    let op = operation.as_str();
    let opts = match op {
        "setup" | "days" | "logs" => Options::parse(words, 1, &[], &[])?,
        "web" => Options::parse(
            words,
            1,
            &["--port", "--node", "--dsh-entry", "--processing"],
            &["--no-open"],
        )?,
        "watch" => Options::parse(words, 1, &[], &["--no-open"])?,
        "inbox" => Options::parse(words, 1, &[], &[])?,
        "status" => Options::parse(words, 1, &["--port"], &[])?,
        "capture" => Options::parse(words, 2, &["--port", "--privacy"], &["--follow"])?,
        "save" => Options::parse(words, 2, &["--revision"], &[])?,
        _ => return Err("invalid_arguments".into()),
    };
    let root = Path::new(opts.positional[0]);
    if op == "setup" {
        let trial = Trial::setup(root)?;
        return Ok(json!({"root":trial.root,"ready":true}));
    }
    let trial = Trial::open(root)?;
    let today = Local::now().date_naive();
    match op {
        "days" => daily::days(&trial, today),
        "logs" => capture::logs(&trial),
        "web" => web::launch(&trial, &opts),
        "watch" | "inbox" => web::delegate(&trial, op, opts.get("--no-open").is_some()),
        "status" => runtime::status(&trial, opts.port_or(runtime::PORT, false)?),
        "capture" => capture::capture(
            &trial,
            opts.port_or(runtime::PORT, false)?,
            Path::new(opts.positional[1]),
            opts.get("--privacy"),
            opts.get("--follow").is_some(),
        ),
        "save" => {
            let day = daily::parse_day(opts.positional[1])?;
            let revision = opts
                .get("--revision")
                .and_then(|s| s.parse().ok())
                .filter(|n| *n >= 0)
                .ok_or("invalid_revision")?;
            let mut bytes = Vec::new();
            io::stdin().lock().take(4097).read_to_end(&mut bytes)?;
            if bytes.len() > 4096 {
                return Err("invalid_daily_review".into());
            }
            let values =
                serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes))?;
            daily::save(&trial, day, revision, values, today)
        }
        _ => Err("invalid_arguments".into()),
    }
}

fn run() -> Result<()> {
    let args = env::args_os()
        .skip(1)
        .map(|s| s.into_string().map_err(|_| "invalid_arguments"))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if let [flag] = args.as_slice() {
        match flag.as_str() {
            "--help" | "-h" => {
                println!("{}", include_str!("help.txt"));
                return Ok(());
            }
            "--version" | "-V" => {
                println!("evernook-trial {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            _ => {}
        }
    }
    let result = command(&args)?;
    if result.is_null() {
        return Ok(());
    }
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, &result)?;
    out.write_all(b"\n")?;
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

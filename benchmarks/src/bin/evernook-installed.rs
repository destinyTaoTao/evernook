#[path = "../installed/mod.rs"]
mod installed;

use std::{env, path::Path, process::ExitCode};

fn main() -> ExitCode {
    let args = env::args_os().skip(1).collect::<Vec<_>>();
    if args.len() != 1 || args[0] == "--help" || args[0] == "-h" {
        eprintln!("evernook-installed <absolute path to EverNookCore or EverNookCore.exe>");
        return if args.len() == 1 {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    match installed::check_bundle(Path::new(&args[0])) {
        Ok(()) => {
            println!(
                "PASS desktop, viewer, notes, hooks, loopback model, review, MCP, correction, history, privacy, withdrawal, offline recovery"
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("installed_check_failed {error}");
            ExitCode::FAILURE
        }
    }
}

#[path = "../maneki_check/mod.rs"]
mod maneki_check;

use std::{env, process::ExitCode};

fn main() -> ExitCode {
    let args = env::args_os().skip(1).collect::<Vec<_>>();
    if args.len() == 1 && (args[0] == "--help" || args[0] == "-h") {
        println!(
            "evernook-maneki-check <trusted absolute Maneki v2 runtime module> [--node <absolute node executable>]\nRuns a temporary, isolated runtime and a synthetic turn. Does not start a desktop pet."
        );
        return ExitCode::SUCCESS;
    }
    match maneki_check::check(&args) {
        Ok(()) => {
            println!(
                "PASS isolated Maneki v2 pairing, express-only scope, sanitization, truncation and single display on replay"
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("maneki_check_failed {error}");
            ExitCode::FAILURE
        }
    }
}

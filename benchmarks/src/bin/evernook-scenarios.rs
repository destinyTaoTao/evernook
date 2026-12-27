#[path = "../scenarios/mod.rs"]
mod scenarios;

use std::{env, process::ExitCode};

fn main() -> ExitCode {
    match scenarios::run(env::args().skip(1)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{}", serde_json::json!({"error":error.0}));
            ExitCode::FAILURE
        }
    }
}

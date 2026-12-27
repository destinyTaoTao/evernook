#[path = "../check_dmg/mod.rs"]
mod check_dmg;

use std::{env, process::ExitCode};

fn main() -> ExitCode {
    let args = env::args_os().skip(1).collect::<Vec<_>>();
    if args.len() == 1 && (args[0] == "--help" || args[0] == "-h") {
        println!(
            "evernook-check-dmg <absolute path to DMG> [--launch]\nApple Silicon macOS only. --launch opens a real window on an isolated Mac."
        );
        return ExitCode::SUCCESS;
    }
    match check_dmg::check(&args) {
        Ok(()) => {
            println!(
                "PASS verified DMG, arm64 desktop/core/MCP, bundle metadata, code signature and installed smoke"
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("dmg_check_failed {error}");
            ExitCode::FAILURE
        }
    }
}

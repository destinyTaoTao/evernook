//! Read-only standard I/O entry. Keep scheduling, SQLite ownership, HTTP
//! providers and the desktop runtime out of the client process.
use std::{env, process::ExitCode};
fn main() -> ExitCode {
    let args = env::args_os()
        .skip(1)
        .map(|s| s.into_string())
        .collect::<Result<Vec<_>, _>>();
    let Ok(words) = args else {
        eprintln!("invalid_arguments");
        return ExitCode::FAILURE;
    };
    let args = if words.first().is_some_and(|s| s == "mcp") {
        &words[1..]
    } else {
        &words[..]
    };
    match evernook_host::run_mcp(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(code) => {
            eprintln!("{code}");
            ExitCode::FAILURE
        }
    }
}

use evernook_benchmarks::assessment::{collect, decide};
use evernook_storage::Result;
use std::{env, path::Path, process::ExitCode};

fn run(args: &[String]) -> Result<()> {
    let [action, input, output] = args else {
        return Err(
            "usage: evernook-assess collect|decide INPUT_DIRECTORY BLIND_REVIEW_DIRECTORY".into(),
        );
    };
    let input = Path::new(input);
    let output = Path::new(output);
    match action.as_str() {
        "collect" => collect(input, output),
        "decide" => {
            let report = decide(input, output)?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            if report["checks"]
                .as_object()
                .is_some_and(|m| m.values().all(|v| v == true))
            {
                Ok(())
            } else {
                Err("quality_threshold_not_met".into())
            }
        }
        _ => Err("unknown_assessment_mode".into()),
    }
}
fn main() -> ExitCode {
    match run(&env::args().skip(1).collect::<Vec<_>>()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

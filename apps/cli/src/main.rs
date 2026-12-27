mod desktop;
mod local;
mod terminal;
mod viewer;

use evernook::service;
use evernook_host::{Options, run_cli};
use evernook_memory::owner;
use evernook_models::Models;
use evernook_storage::{Error, Ledger, Result};
use serde_json::{Value, json};
use std::{
    env,
    io::{self, Read, Write},
    path::absolute,
    process::ExitCode,
    sync::Arc,
};

fn note(book: &Ledger, options: &Options<'_>) -> Result<Value> {
    let mut bytes = Vec::new();
    io::stdin().lock().take(4099).read_to_end(&mut bytes)?;
    let text = std::str::from_utf8(&bytes).map_err(|_| "invalid_text")?;
    let text = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(text);
    let privacy = options.get("--privacy").unwrap_or("normal");
    if !matches!(privacy, "normal" | "private") {
        return Err("invalid_privacy".into());
    }
    let mut data =
        json!({"text":text,"topic":options.get("--topic").unwrap_or("共同经历"),"privacy":privacy});
    if let Some(source) = options.get("--id") {
        data["id"] = json!(source)
    }
    owner(book, "note", &data)
}

fn run(args: &[String]) -> Result<Option<Value>> {
    let Some((name, words)) = args.split_first() else {
        return Err("command_required".into());
    };
    let op = name.as_str();
    let options = match op {
        "--version" | "-V" if words.is_empty() => {
            println!("EverNook {}", env!("CARGO_PKG_VERSION"));
            return Ok(None);
        }
        "--help" | "-h" if words.is_empty() => {
            println!(
                "忆栖 EverNook {}\n{}",
                env!("CARGO_PKG_VERSION"),
                include_str!("help.txt")
            );
            return Ok(None);
        }
        "rpc" | "mcp" | "connect" | "agent-hook" | "agent-submit" | "agent-status"
        | "agent-flush" | "agent-sync" | "dsh-turn" | "dsh-sync" => {
            run_cli(args)?;
            return Ok(None);
        }
        "init" | "inbox" | "status" | "vault-init" | "export" => {
            Options::parse(words, 1, &[], &[])?
        }
        "desktop" => Options::parse(words, 1, &["--port"], &[])?,
        "local" => Options::parse(words, 1, &["--port"], &["--no-open"])?,
        "watch" => Options::parse(words, 1, &[], &["--jobs", "--no-open"])?,
        "pair" if words.len() >= 3 => Options::parse(words, words.len(), &[], &[])?,
        "review" | "vault-reveal" | "hide" | "import" | "backfill-long" | "backup" | "restore" => {
            Options::parse(words, 2, &[], &[])?
        }
        "purge" => Options::parse(words, 2, &["--confirm"], &[])?,
        "note" => Options::parse(words, 1, &["--id", "--topic", "--privacy"], &[])?,
        "serve" => Options::parse(words, 1, &["--port", "--models"], &[])?,
        "run-jobs" => Options::parse(words, 1, &["--models"], &["--daily"])?,
        "run-dream" => Options::parse(words, 1, &["--models"], &[])?,
        "dream-schedule" => Options::parse(words, 1, &["--at"], &["--off"])?,
        "ann-rebuild" => Options::parse(words, 1, &["--models"], &["--private"])?,
        _ => return Err("invalid_arguments".into()),
    };
    let p = &options.positional;
    let root = absolute(p[0])?;
    if op == "init" {
        return Ok(Some(json!({"root":Ledger::create(root)?.root})));
    }
    if matches!(op, "backup" | "restore") {
        return terminal::snapshot(op, &root, &absolute(p[1])?).map(Some);
    }
    let book = if matches!(op, "local" | "desktop") && !root.try_exists()? {
        Ledger::create(&root)?
    } else {
        Ledger::open(&root)?
    };
    let value = match op {
        "pair" => json!({"entry":p[1],"token":book.pair(p[1],&p[2..])?}),
        "note" => note(&book, &options)?,
        "export" => owner(&book, op, &json!({"automatic":false}))?,
        "import" if matches!(p[1], "SOUL" | "USER") => owner(&book, op, &json!({"view":p[1]}))?,
        "import" => return Err("invalid_arguments".into()),
        "desktop" => return desktop::run(book, options.port_or(18765, true)?).map(|()| None),
        "local" => {
            return local::launch(
                book,
                options.port_or(18765, true)?,
                options.get("--no-open").is_none(),
            )
            .map(|()| None);
        }
        "watch" => {
            return local::watch(
                book,
                options.get("--jobs").is_some(),
                options.get("--no-open").is_some(),
            )
            .map(|()| None);
        }
        "inbox" => terminal::inbox(&book)?,
        "review" => terminal::decide(&book, p[1])?,
        "vault-init" | "vault-reveal" => {
            terminal::vault(&book, p.get(1).copied())?;
            return Ok(None);
        }
        "hide" | "purge" => {
            if op == "purge" && options.get("--confirm") != Some(p[1]) {
                return Err("purge_confirmation_required".into());
            }
            book.hide(p[1], op == "purge")?;
            json!({"id":p[1],"status":op})
        }
        _ => {
            let config = options.get("--models").map(absolute).transpose()?;
            if op == "ann-rebuild" && config.is_none() {
                return Err("invalid_arguments".into());
            }
            let models = Models::new(&book, config.as_deref())?;
            let data = match op {
                "serve" => {
                    let running =
                        service::Service::start(&book, options.port()?, Arc::new(models))?;
                    debug_assert_ne!(running.port(), 0);
                    service::wait_for_stop()?;
                    return Ok(None);
                }
                "backfill-long" => json!({"id":p[1]}),
                "dream-schedule" => {
                    json!({"at":options.get("--at"),"off":options.get("--off").is_some()})
                }
                "run-jobs" => json!({"daily":options.get("--daily").is_some()}),
                "ann-rebuild" => json!({"private":options.get("--private").is_some()}),
                _ => json!({}),
            };
            models.command(op, &data)?
        }
    };
    Ok(Some(value))
}

fn start() -> Result<()> {
    let args = env::args_os()
        .skip(1)
        .map(|a| {
            a.into_string()
                .map_err(|_| Error::from("invalid_arguments"))
        })
        .collect::<Result<Vec<_>>>()?;
    if let Some(result) = run(&args)? {
        let mut out = io::stdout().lock();
        serde_json::to_writer(&mut out, &result)?;
        out.write_all(b"\n")?;
        out.flush()?;
    }
    Ok(())
}

fn main() -> ExitCode {
    match start() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

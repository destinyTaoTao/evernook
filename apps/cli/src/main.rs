mod desktop;
mod local;
mod terminal;
mod viewer;

use evernook::service;
use evernook_host::{Options, run_cli};
use evernook_memory::owner;
use evernook_models::Models;
use evernook_storage::{DEFAULT_POOL_READERS, Error, Ledger, Result};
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
    const HELP: &str = include_str!("help.txt");
    if Options::help_requested(words) {
        let usage = HELP
            .lines()
            .filter_map(|line| line.strip_prefix("  "))
            .find(|line| line.split_whitespace().next() == Some(op))
            .ok_or("invalid_arguments")?;
        println!("用法  evernook {usage}");
        return Ok(None);
    }
    let options = match op {
        "--version" | "-V" if words.is_empty() => {
            println!("EverNook {}", env!("CARGO_PKG_VERSION"));
            return Ok(None);
        }
        "--help" | "-h" if words.is_empty() => {
            println!("忆栖 EverNook {}\n{HELP}", env!("CARGO_PKG_VERSION"));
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
        "pair" => {
            let count = words.len() - usize::from(words.iter().any(|word| word == "--"));
            if count < 3 {
                return Err("invalid_arguments".into());
            }
            Options::parse(words, count, &[], &[])?
        }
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
    // Validate the listener before creating a directory or upgrading a ledger.
    let initialize = matches!(op, "local" | "desktop");
    let port = if initialize {
        options.port_or(18765, true)?
    } else {
        options.port()?
    };
    let pooled_service = matches!(op, "serve" | "local" | "desktop" | "watch");
    let book = if initialize && !root.try_exists()? {
        let created = Ledger::create(&root)?;
        if pooled_service {
            created.enable_pool(DEFAULT_POOL_READERS)?;
        }
        created
    } else if pooled_service {
        Ledger::open_pooled(&root, DEFAULT_POOL_READERS)?
    } else {
        Ledger::open(&root)?
    };
    let value = match op {
        "pair" => json!({"entry":p[1],"token":book.pair(p[1],&p[2..])?}),
        "note" => note(&book, &options)?,
        "export" => owner(&book, op, &json!({"automatic":false}))?,
        "import" if matches!(p[1], "SOUL" | "USER") => owner(&book, op, &json!({"view":p[1]}))?,
        "import" => return Err("invalid_arguments".into()),
        "desktop" => return desktop::run(book, port).map(|()| None),
        "local" => {
            return local::launch(book, port, options.get("--no-open").is_none()).map(|()| None);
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
                    let running = service::Service::start(&book, port, Arc::new(models))?;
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

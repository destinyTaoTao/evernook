mod desktop;
mod ergonomic;
mod local;
mod terminal;
mod viewer;

use ergonomic::OutputFormat;
use evernook::service;
use evernook_host::{Options, run_cli};
use evernook_memory::owner;
use evernook_models::Models;
use evernook_storage::{DEFAULT_POOL_READERS, Error, Ledger, Result};
use serde_json::{Value, json};
use std::{
    env,
    io::{self, Read, Write},
    path::{PathBuf, absolute},
    process::ExitCode,
    sync::Arc,
};

fn read_stdin_text() -> Result<String> {
    let mut bytes = Vec::new();
    io::stdin().lock().take(4099).read_to_end(&mut bytes)?;
    let text = std::str::from_utf8(&bytes).map_err(|_| "invalid_text")?;
    let text = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(text);
    Ok(text.to_owned())
}

fn note(book: &Ledger, options: &Options<'_>, inline_text: Option<&str>) -> Result<Value> {
    let text = match inline_text.or_else(|| options.get("--text")) {
        Some(t) => t.to_owned(),
        None => read_stdin_text()?,
    };
    let privacy = options.get("--privacy").unwrap_or("normal");
    let topic = options.get("--topic").unwrap_or("共同经历");
    ergonomic::remember(book, &text, privacy, topic, options.get("--id"))
}

fn parse_range<'a>(
    words: &'a [String],
    min: usize,
    max: usize,
    values: &[&str],
    flags: &[&str],
) -> Result<Options<'a>> {
    let mut last_err = Error::from("invalid_arguments");
    for count in min..=max {
        match Options::parse(words, count, values, flags) {
            Ok(opts) => return Ok(opts),
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

fn resolve_dir_with_flag(explicit: Option<&str>, flag: Option<&str>) -> Result<PathBuf> {
    if explicit.is_some() && flag.is_some() {
        return Err("invalid_arguments".into());
    }
    ergonomic::resolve_ledger_dir(explicit.or(flag))
}

fn run(args: &[String]) -> Result<Option<(String, OutputFormat)>> {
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
    match op {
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
        "recall" => {
            let options = Options::parse(
                words,
                1,
                &[
                    "--data-dir",
                    "--budget",
                    "--topic",
                    "--format",
                    "--as-of",
                    "--detail",
                ],
                &["--deep", "--private"],
            )?;
            let root = ergonomic::resolve_ledger_dir(options.get("--data-dir"))?;
            let format = OutputFormat::parse(options.get("--format"), OutputFormat::Json)?;
            let budget = options
                .get("--budget")
                .map(|s| {
                    s.parse::<usize>()
                        .map_err(|_| Error::from("invalid_budget"))
                })
                .transpose()?
                .unwrap_or(16384);
            let book = Ledger::open(&root)?;
            let value = ergonomic::recall_local(
                &book,
                options.positional[0],
                budget,
                options.get("--deep").is_some(),
                options.get("--private").is_some(),
                options.get("--topic"),
                options.get("--as-of"),
                options.get("--detail"),
            )?;
            return Ok(Some((
                ergonomic::render_recall_output(&value, format, budget)?,
                format,
            )));
        }
        "remember" => {
            let options = parse_range(
                words,
                0,
                1,
                &["--data-dir", "--id", "--topic", "--privacy", "--format"],
                &[],
            )?;
            let root = ergonomic::resolve_ledger_dir(options.get("--data-dir"))?;
            let format = OutputFormat::parse(options.get("--format"), OutputFormat::Json)?;
            let text = match options.positional.first().copied() {
                Some(t) => t.to_owned(),
                None => read_stdin_text()?,
            };
            let privacy = options.get("--privacy").unwrap_or("normal");
            let topic = options.get("--topic").unwrap_or("共同经历");
            let book = Ledger::open(&root)?;
            let value = ergonomic::remember(&book, &text, privacy, topic, options.get("--id"))?;
            return Ok(Some((
                ergonomic::render_output("remember", &value, format)?,
                format,
            )));
        }
        "facts" => {
            let options = parse_range(words, 0, 1, &["--data-dir", "--format"], &["--private"])?;
            let root = ergonomic::resolve_ledger_dir(options.get("--data-dir"))?;
            let format = OutputFormat::parse(options.get("--format"), OutputFormat::Json)?;
            let book = Ledger::open(&root)?;
            let value = ergonomic::facts_local(
                &book,
                options.positional.first().copied(),
                options.get("--private").is_some(),
            )?;
            return Ok(Some((
                ergonomic::render_output("facts", &value, format)?,
                format,
            )));
        }
        "entity" => {
            let options = Options::parse(
                words,
                1,
                &["--data-dir", "--kind", "--format"],
                &["--private", "--timeline"],
            )?;
            let root = ergonomic::resolve_ledger_dir(options.get("--data-dir"))?;
            let format = OutputFormat::parse(options.get("--format"), OutputFormat::Json)?;
            let book = Ledger::open(&root)?;
            let value = ergonomic::entity_local(
                &book,
                options.positional[0],
                options.get("--kind"),
                options.get("--private").is_some(),
                options.get("--timeline").is_some(),
            )?;
            return Ok(Some((
                ergonomic::render_output("entity", &value, format)?,
                format,
            )));
        }
        "graph" => {
            let Some((sub, rest)) = words.split_first() else {
                return Err("invalid_arguments".into());
            };
            if sub != "rebuild" {
                return Err("invalid_arguments".into());
            }
            let options = parse_range(rest, 0, 1, &["--data-dir", "--format", "--models"], &[])?;
            let root = resolve_dir_with_flag(
                options.positional.first().copied(),
                options.get("--data-dir"),
            )?;
            let format = OutputFormat::parse(options.get("--format"), OutputFormat::Json)?;
            let book = Ledger::open(&root)?;
            let value = if let Some(path) = options.get("--models") {
                Models::new(&book, Some(&absolute(path)?))?.rebuild_graph_local()?
            } else {
                ergonomic::graph_rebuild(&book)?
            };
            return Ok(Some((
                ergonomic::render_output("graph", &value, format)?,
                format,
            )));
        }
        "doctor" => {
            let options = parse_range(
                words,
                0,
                1,
                &["--data-dir", "--port", "--models", "--format"],
                &["--json"],
            )?;
            let root = resolve_dir_with_flag(
                options.positional.first().copied(),
                options.get("--data-dir"),
            )?;
            let default_fmt = if options.get("--json").is_some() {
                OutputFormat::Json
            } else {
                OutputFormat::Text
            };
            let format = OutputFormat::parse(options.get("--format"), default_fmt)?;
            let port = if options.get("--port").is_some() {
                Some(options.port()?)
            } else {
                None
            };
            let models_cfg = options.get("--models").map(absolute).transpose()?;
            let value = ergonomic::doctor(&root, port, models_cfg.as_deref())?;
            return Ok(Some((
                ergonomic::render_output("doctor", &value, format)?,
                format,
            )));
        }
        "models" => {
            let Some((sub, rest)) = words.split_first() else {
                return Err("invalid_arguments".into());
            };
            if !matches!(sub.as_str(), "test" | "list") {
                return Err("invalid_arguments".into());
            }
            let options = parse_range(rest, 0, 1, &["--data-dir", "--models", "--format"], &[])?;
            let root = resolve_dir_with_flag(
                options.positional.first().copied(),
                options.get("--data-dir"),
            )?;
            let format = OutputFormat::parse(options.get("--format"), OutputFormat::Json)?;
            let cfg = options.get("--models").map(absolute).transpose()?;
            let book = Ledger::open(&root)?;
            let value = if sub == "list" {
                ergonomic::models_list(&book, cfg.as_deref())?
            } else {
                ergonomic::models_test(&book, cfg.as_deref())?
            };
            return Ok(Some((
                ergonomic::render_output("models", &value, format)?,
                format,
            )));
        }
        _ => {}
    }

    let options = match op {
        "init" | "inbox" | "vault-init" | "export" => {
            parse_range(words, 0, 1, &["--data-dir"], &[])?
        }
        "status" => parse_range(words, 0, 1, &["--data-dir", "--format"], &[])?,
        "desktop" => Options::parse(words, 1, &["--port"], &[])?,
        "local" => parse_range(words, 0, 1, &["--data-dir", "--port"], &["--no-open"])?,
        "watch" => parse_range(words, 0, 1, &["--data-dir"], &["--jobs", "--no-open"])?,
        "pair" => {
            let count = words.len() - usize::from(words.iter().any(|word| word == "--"));
            if count < 3 {
                return Err("invalid_arguments".into());
            }
            Options::parse(words, count, &[], &[])?
        }
        "import" => parse_range(words, 1, 2, &["--data-dir"], &[])?,
        "review" | "vault-reveal" | "hide" | "backfill-long" | "backup" | "restore" => {
            Options::parse(words, 2, &[], &[])?
        }
        "purge" => Options::parse(words, 2, &["--confirm"], &[])?,
        "note" => parse_range(
            words,
            1,
            2,
            &["--text", "--id", "--topic", "--privacy", "--format"],
            &[],
        )?,
        "serve" => parse_range(words, 0, 1, &["--data-dir", "--port", "--models"], &[])?,
        "run-jobs" => parse_range(words, 0, 1, &["--data-dir", "--models"], &["--daily"])?,
        "run-dream" => parse_range(words, 0, 1, &["--data-dir", "--models"], &[])?,
        "dream-schedule" => parse_range(words, 0, 1, &["--data-dir", "--at"], &["--off"])?,
        "ann-rebuild" => parse_range(words, 0, 1, &["--data-dir", "--models"], &["--private"])?,
        _ => return Err("invalid_arguments".into()),
    };
    let p = &options.positional;
    let format = OutputFormat::parse(options.get("--format"), OutputFormat::Json)?;

    let (root, import_view) = if op == "import" && p.len() == 1 {
        (
            ergonomic::resolve_ledger_dir(options.get("--data-dir"))?,
            Some(p[0]),
        )
    } else if op == "import" {
        (
            resolve_dir_with_flag(Some(p[0]), options.get("--data-dir"))?,
            Some(p[1]),
        )
    } else {
        let explicit = p.first().copied();
        (
            resolve_dir_with_flag(explicit, options.get("--data-dir"))?,
            None,
        )
    };

    if op == "init" {
        let value = json!({"root":Ledger::create(root)?.root});
        return Ok(Some((
            ergonomic::render_output(op, &value, format)?,
            format,
        )));
    }
    if matches!(op, "backup" | "restore") {
        let value = terminal::snapshot(op, &root, &absolute(p[1])?)?;
        return Ok(Some((
            ergonomic::render_output(op, &value, format)?,
            format,
        )));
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
        "note" => note(&book, &options, p.get(1).copied())?,
        "export" => owner(&book, op, &json!({"automatic":false}))?,
        "import" if matches!(import_view, Some("SOUL" | "USER")) => {
            owner(&book, op, &json!({"view":import_view.unwrap()}))?
        }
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
    Ok(Some((
        ergonomic::render_output(op, &value, format)?,
        format,
    )))
}

fn start() -> Result<()> {
    let args = env::args_os()
        .skip(1)
        .map(|a| {
            a.into_string()
                .map_err(|_| Error::from("invalid_arguments"))
        })
        .collect::<Result<Vec<_>>>()?;
    if let Some((rendered, _)) = run(&args)? {
        let mut out = io::stdout().lock();
        out.write_all(rendered.as_bytes())?;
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

//! CLI host commands. Secrets and user-provided payloads never become arguments.
use crate::{
    Agent, Client, connect, connections::read_private, rpc::MAX_REQUEST, run_headless, run_turn,
    serve_stdio, sync_session,
};
use evernook_storage::{Ledger, Result, verify_private_directory};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    env,
    io::{self, Read, Write},
    path::{Path, absolute},
    time::Duration,
};

pub struct Options<'a> {
    pub positional: Vec<&'a str>,
    values: HashMap<&'a str, &'a str>,
}

impl<'a> Options<'a> {
    /// A delimiter lets callers pass a literal path such as `-h`.
    pub fn help_requested(args: &[String]) -> bool {
        args.iter()
            .take_while(|word| word.as_str() != "--")
            .any(|word| matches!(word.as_str(), "-h" | "--help"))
    }

    pub fn parse(
        args: &'a [String],
        count: usize,
        values: &[&str],
        flags: &[&str],
    ) -> Result<Self> {
        let mut words = args.iter().map(String::as_str);
        let mut positional = Vec::new();
        let mut options = HashMap::new();
        while let Some(word) = words.next() {
            if word == "--" {
                positional.extend(words);
                break;
            }
            if !word.starts_with("--") {
                if word.starts_with('-') && word != "-" {
                    return Err("invalid_arguments".into());
                }
                positional.push(word);
                continue;
            }
            let (name, inline) = word
                .split_once('=')
                .map_or((word, None), |(k, v)| (k, Some(v)));
            let value = if values.contains(&name) {
                inline
                    .or_else(|| words.next().filter(|v| !v.starts_with("--")))
                    .ok_or("invalid_arguments")?
            } else if flags.contains(&name) && inline.is_none() {
                ""
            } else {
                return Err("invalid_arguments".into());
            };
            if options.insert(name, value).is_some() {
                return Err("invalid_arguments".into());
            }
        }
        if positional.len() != count {
            return Err("invalid_arguments".into());
        }
        Ok(Self {
            positional,
            values: options,
        })
    }

    pub fn get(&self, name: &str) -> Option<&'a str> {
        self.values.get(name).copied()
    }

    pub fn port(&self) -> Result<u16> {
        self.port_or(8764, false)
    }

    pub fn port_or(&self, default: u16, allow_zero: bool) -> Result<u16> {
        let port = self
            .get("--port")
            .map(str::parse::<u16>)
            .transpose()
            .map_err(|_| "invalid_port")?
            .unwrap_or(default);
        if port == 0 && !allow_zero {
            return Err("invalid_port".into());
        }
        Ok(port)
    }

    fn client(&self) -> Result<Client> {
        let port = self.port()?;
        let token = if let Some(value) = self.get("--token-file") {
            let path = absolute(value)?;
            verify_private_directory(path.parent().ok_or("invalid_arguments")?)?;
            read_private(&path, 1024)?
                .trim_start_matches('\u{feff}')
                .trim()
                .to_owned()
        } else {
            env::var("EVERNOOK_TOKEN").map_err(|_| "token_required")?
        };
        if token.is_empty() {
            return Err("token_required".into());
        }
        Client::new(port, &token)
    }
}

fn body(empty_ok: bool) -> Result<Value> {
    let mut data = Vec::new();
    io::stdin()
        .lock()
        .take(MAX_REQUEST as u64 + 1)
        .read_to_end(&mut data)?;
    if data.len() > MAX_REQUEST {
        return Err("invalid_request".into());
    }
    if empty_ok && data.is_empty() {
        return Ok(json!({}));
    }
    let value: Value = serde_json::from_slice(&data)?;
    if !value.is_object() {
        return Err("invalid_request".into());
    }
    Ok(value)
}

/// Shared by the CLI and the lightweight stdio executable. The caller consumes
/// the "mcp" command, so this entry point never dispatches write operations.
pub fn run_mcp(words: &[String]) -> Result<()> {
    let options = Options::parse(
        words,
        0,
        &["--port", "--token-file"],
        &["--compact", "--matched-profiles"],
    )?;
    serve_stdio(
        &options.client()?,
        options.get("--compact").is_some(),
        options.get("--matched-profiles").is_some(),
        io::stdin().lock(),
        io::stdout().lock(),
    )
}

pub fn run_cli(args: &[String]) -> Result<()> {
    let (name, words) = args.split_first().ok_or("invalid_arguments")?;
    let result = match name.as_str() {
        "rpc" => {
            let options = Options::parse(words, 1, &["--port"], &[])?;
            options
                .client()?
                .call(options.positional[0], &body(true)?)?
        }
        "mcp" => return run_mcp(words),
        "connect" => {
            let options = Options::parse(words, 2, &["--port", "--name", "--capture"], &[])?;
            let capture = match options.get("--capture") {
                None => "",
                Some(value @ ("normal" | "private")) => value,
                _ => return Err("invalid_privacy".into()),
            };
            let port = options.port()?;
            let ledger = Ledger::open(absolute(options.positional[0])?)?;
            connect(
                &ledger,
                options.positional[1],
                options.get("--name"),
                port,
                capture,
            )?
        }
        "agent-sync" => {
            let options = Options::parse(words, 2, &[], &["--follow"])?;
            let (client, private) =
                Agent::open(Path::new(options.positional[0]))?.into_dsh_writer(None)?;
            sync_session(
                &client,
                Path::new(options.positional[1]),
                private,
                options.get("--follow").is_some(),
                None,
            )?
        }
        "dsh-sync" => {
            let options = Options::parse(
                words,
                1,
                &["--port", "--privacy", "--maneki-token-file"],
                &["--follow"],
            )?;
            let private = match options.get("--privacy") {
                Some("normal") => false,
                Some("private") => true,
                _ => return Err("invalid_privacy".into()),
            };
            sync_session(
                &options.client()?,
                Path::new(options.positional[0]),
                private,
                options.get("--follow").is_some(),
                options.get("--maneki-token-file").map(Path::new),
            )?
        }
        "dsh-turn" => {
            let options = Options::parse(
                words,
                2,
                &["--port", "--dsh-entry", "--maneki-token-file"],
                &["--no-recall"],
            )?;
            let entry = absolute(options.get("--dsh-entry").ok_or("invalid_arguments")?)?;
            let client = options.client()?;
            let mut question = Vec::new();
            io::stdin().lock().take(4097).read_to_end(&mut question)?;
            run_turn(
                &client,
                options.positional[0],
                options.positional[1],
                std::str::from_utf8(&question).map_err(|_| "invalid_text")?,
                |prompt| {
                    run_headless(&entry, prompt, Duration::from_secs(90)).map(|reply| reply.text)
                },
                options.get("--no-recall").is_none(),
                options.get("--maneki-token-file").map(Path::new),
            )?
        }
        "agent-hook" | "agent-submit" | "agent-status" | "agent-flush" => {
            let options = Options::parse(words, 1, &[], &[])?;
            let agent = Agent::open(Path::new(options.positional[0]))?;
            match name.as_str() {
                "agent-hook" => agent.hook(&body(false)?)?,
                "agent-submit" => agent.submit(&body(false)?)?,
                "agent-status" => agent.status()?,
                _ => agent.flush()?,
            }
        }
        _ => return Err("unknown_operation".into()),
    };
    let mut output = io::stdout().lock();
    serde_json::to_writer(&mut output, &result)?;
    output.write_all(b"\n")?;
    output.flush()?;
    Ok(())
}

//! CLI host commands. Secrets and user-provided payloads never become arguments.
use crate::{Agent, Client, connect, connections::read_private, rpc::MAX_REQUEST, serve_stdio};
use evernook_storage::{Ledger, Result, verify_private_directory};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    env,
    io::{self, Read, Write},
    path::{Path, absolute},
};

struct Options<'a> {
    positional: Vec<&'a str>,
    values: HashMap<&'a str, &'a str>,
}

impl<'a> Options<'a> {
    fn parse(args: &'a [String], count: usize, values: &[&str], flags: &[&str]) -> Result<Self> {
        let mut words = args.iter().map(String::as_str);
        let mut positional = Vec::new();
        let mut options = HashMap::new();
        while let Some(word) = words.next() {
            if word == "--" {
                positional.extend(words);
                break;
            }
            if !word.starts_with("--") {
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

    fn get(&self, name: &str) -> Option<&'a str> {
        self.values.get(name).copied()
    }

    fn port(&self) -> Result<u16> {
        self.get("--port")
            .unwrap_or("8764")
            .parse::<u16>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(|| "invalid_port".into())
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

pub fn run_cli(args: &[String]) -> Result<()> {
    let (name, words) = args.split_first().ok_or("invalid_arguments")?;
    let result = match name.as_str() {
        "rpc" => {
            let options = Options::parse(words, 1, &["--port"], &[])?;
            options
                .client()?
                .call(options.positional[0], &body(true)?)?
        }
        "mcp" => {
            let options = Options::parse(
                words,
                0,
                &["--port", "--token-file"],
                &["--compact", "--matched-profiles"],
            )?;
            return serve_stdio(
                &options.client()?,
                options.get("--compact").is_some(),
                options.get("--matched-profiles").is_some(),
                io::stdin().lock(),
                io::stdout().lock(),
            );
        }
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

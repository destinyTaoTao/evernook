//! Optional Maneki v2 presentation. Never reconnect between proof and display.
use crate::{Client, rpc::local_json};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chacha20poly1305::aead::{OsRng, rand_core::RngCore};
use evernook_memory::redact_for_egress;
use evernook_storage::{Result, external};
use hmac::{Hmac, Mac};
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    path::Path,
    sync::LazyLock,
    time::Duration,
};

const INVALID: &str = "invalid_maneki_response";
const MAX: usize = 4096;
const TIMEOUT: Duration = Duration::from_secs(1);

pub(crate) fn capture_for_display(client: &Client, details: bool, event: &Value) -> Result<Value> {
    if details {
        let mut request = event.clone();
        request["receipt_details"] = json!(true);
        match client.call("capture", &request) {
            Err(e) if e.0 == "invalid_arguments" => {} // Legacy capture still works, without permission to display.
            other => return other,
        }
    }
    client.call("capture", event)
}

fn lower_hex(s: &str) -> bool {
    s.bytes()
        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub(crate) fn normal_receipt(value: &Value, fresh: bool) -> bool {
    value["id"]
        .as_str()
        .is_some_and(|s| s.len() == 32 && lower_hex(s))
        && value["saved"] == true
        && value["normal_visible"] == true
        && value["created"]
            .as_bool()
            .is_some_and(|created| !fresh || created)
}

fn display_text(answer: &str) -> Result<String> {
    static NON_PRINTING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\p{C}\p{Z}]+").unwrap());
    let safe = redact_for_egress(answer)?;
    let cleaned = NON_PRINTING.replace_all(&safe, " ");
    let text = cleaned.trim();
    if text.is_empty() {
        return Err(INVALID.into());
    }
    if text.encode_utf16().count() <= 160 {
        return Ok(text.to_owned());
    }
    let mut units = 0;
    let short = text
        .chars()
        .take_while(|c| {
            units += c.len_utf16();
            units <= 159
        })
        .collect::<String>();
    Ok(format!("{}…", short.trim_end()))
}

fn urlsafe(s: &str) -> bool {
    s.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Return Runtime acceptance. No display failure changes a committed turn.
pub fn say(token_file: &Path, answer: &str) -> bool {
    send(token_file, answer).unwrap_or(false)
}

fn send(token_file: &Path, answer: &str) -> Result<bool> {
    let text = display_text(answer)?;
    let path = external(&std::path::absolute(token_file)?)?;
    if !path.is_file()
        || path
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("root-token"))
    {
        return Ok(false);
    }
    let mut data = Vec::new();
    File::open(path)?
        .take(MAX as u64 + 1)
        .read_to_end(&mut data)?;
    if data.len() > MAX {
        return Ok(false);
    }
    let cred: Value = serde_json::from_slice(&data)?;
    let instance = cred["instanceId"].as_str().ok_or(INVALID)?;
    let client = cred["clientId"].as_str().ok_or(INVALID)?;
    let token = cred["token"].as_str().ok_or(INVALID)?;
    if cred["scopes"] != json!(["express"])
        || !instance
            .strip_prefix("rt-")
            .is_some_and(|s| s.len() == 12 && urlsafe(s))
        || !client
            .strip_prefix("client-")
            .is_some_and(|s| s.len() == 12 && lower_hex(s))
        || token.len() < 32
        || !urlsafe(token)
    {
        return Ok(false);
    }
    let endpoint = cred
        .get("baseUrl")
        .map_or(Some("http://127.0.0.1:18100"), Value::as_str)
        .ok_or(INVALID)?;
    let digits = endpoint
        .strip_suffix('/')
        .unwrap_or(endpoint)
        .strip_prefix("http://127.0.0.1:")
        .ok_or(INVALID)?;
    let port = digits
        .parse::<u16>()
        .ok()
        .filter(|p| *p > 0 && p.to_string() == digits)
        .ok_or(INVALID)?;
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut stream = TcpStream::connect_timeout(&addr, TIMEOUT)?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    let mut nonce = [0u8; 32];
    OsRng.try_fill_bytes(&mut nonce).map_err(|_| INVALID)?;
    let challenge = URL_SAFE_NO_PAD.encode(nonce);
    let request = format!(
        "GET /v1/health HTTP/1.1\r\nHost: {addr}\r\nx-maneki-client-id: {client}\r\nx-maneki-challenge: {challenge}\r\n\r\n"
    );
    stream.write_all(request.as_bytes())?;
    let health = local_json(&stream, TIMEOUT, 200, MAX)?;
    let proof = health["clientProof"]
        .as_str()
        .filter(|p| p.len() == 64 && lower_hex(p))
        .ok_or(INVALID)?;
    let mut mac =
        Hmac::<Sha256>::new_from_slice(&Sha256::digest(token.as_bytes())).map_err(|_| INVALID)?;
    mac.update(&serde_json::to_vec(&json!([
        "maneki-client-proof-v2",
        client,
        challenge,
        instance,
        port
    ]))?);
    if health["status"] != "ok"
        || health["protocolVersion"] != 2
        || health["instanceId"] != instance
        || mac
            .verify_slice(&hex::decode(proof).map_err(|_| INVALID)?)
            .is_err()
    {
        return Ok(false);
    }
    let body = json!({"text":text}).to_string();
    let request = format!(
        "POST /v1/expressions/say HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes())?;
    Ok(local_json(&stream, TIMEOUT, 202, MAX)?["accepted"] == true)
}

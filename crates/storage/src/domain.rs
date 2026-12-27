use chrono::{DateTime, Datelike, SecondsFormat, Utc};
use hmac::{Hmac, Mac};
use regex::Regex;
use sha2::{Digest, Sha256};
use std::{fmt, sync::LazyLock};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);
pub type Result<T> = std::result::Result<T, Error>;
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Error {}
impl From<&str> for Error {
    fn from(s: &str) -> Self {
        Self(s.to_owned())
    }
}
impl From<String> for Error {
    fn from(s: String) -> Self {
        Self(s)
    }
}
impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        match e {
            rusqlite::Error::QueryReturnedNoRows => "not_found".into(),
            _ => "storage_unavailable".into(),
        }
    }
}
impl From<serde_json::Error> for Error {
    fn from(_: serde_json::Error) -> Self {
        "invalid_request".into()
    }
}
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        match e.kind() {
            std::io::ErrorKind::AlreadyExists => "already_exists".into(),
            std::io::ErrorKind::NotFound => "not_found".into(),
            _ => "local_operation_failed".into(),
        }
    }
}
pub fn id() -> String {
    Uuid::new_v4().simple().to_string()
}
pub fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false)
}
pub fn timestamp(s: &str) -> Result<String> {
    let t = DateTime::parse_from_rfc3339(s)
        .map_err(|_| Error::from("invalid_timestamp"))?
        .to_utc();
    if !(1..=9999).contains(&t.year()) || t.timestamp_subsec_nanos() >= 1_000_000_000 {
        return Err("invalid_timestamp".into());
    }
    Ok(t.to_rfc3339_opts(SecondsFormat::Micros, false))
}
pub fn identifier(s: &str) -> Result<()> {
    if (1..=160).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
    {
        Ok(())
    } else {
        Err("invalid_identifier".into())
    }
}
pub fn bounded_text(s: &str, max: usize, empty: bool) -> Result<()> {
    if s.len() > max || s.contains('\0') || (!empty && s.trim().is_empty()) {
        Err("invalid_text".into())
    } else {
        Ok(())
    }
}
pub fn credential_signal(text: &str) -> bool {
    static SIGNAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
        r#"(?i)(?:password|passwd|pwd|api[_ -]?key|access[_ -]?token|secret|private[_ -]?key|authorization|密码|口令|密钥|令牌)[\s"']*(?:[:=：]|是|为)"#,
        r"|\bbearer\s+\S+|-----BEGIN (?:[A-Z]+ )?PRIVATE KEY-----",
        r"|\b(?:sk-[A-Za-z0-9_-]{12,}|gh[pousr]_[A-Za-z0-9]{12,}|AKIA[A-Z0-9]{16})\b",
        r"|[a-z][a-z0-9+.-]{0,31}://[^\s/@:]+:[^\s/@]+@"
    )).unwrap()
    });
    SIGNAL.is_match(text)
}
pub fn token_hash(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}
pub(crate) fn mac(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut m = Hmac::<Sha256>::new_from_slice(key).expect("arbitrary HMAC key");
    m.update(msg);
    m.finalize().into_bytes().into()
}
pub fn shared_key(token: &str) -> [u8; 32] {
    mac(token.as_bytes(), b"evernook transport key")
}

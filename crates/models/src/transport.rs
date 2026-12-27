//! Bounded JSON POST. Provider response text and credentials never enter errors.
use crate::providers::{Provider, Router};
use evernook_storage::{Error, Result};
use serde_json::Value;
use std::time::Duration;
use ureq::{
    Agent,
    tls::{RootCerts, TlsConfig, TlsProvider},
};

pub const SUMMARY_BYTES: usize = 65_536;

fn transport_failure(e: ureq::Error) -> Error {
    match e {
        ureq::Error::Timeout(_) => "provider_timeout",
        ureq::Error::BodyExceedsLimit(_) => "model_response_too_large",
        ureq::Error::Protocol(_) | ureq::Error::LargeResponseHeader(_, _) => {
            "invalid_model_response"
        }
        _ => "provider_failed",
    }
    .into()
}

impl Router {
    pub fn request(
        &self,
        provider: &Provider,
        payload: &Value,
        embedding: bool,
        query: bool,
    ) -> Result<Value> {
        let (method, input_limit, output_limit) = if embedding {
            ("/embeddings", 131072, 4 * 1024 * 1024)
        } else {
            ("/chat/completions", SUMMARY_BYTES, 262144)
        };
        let bytes = serde_json::to_vec(payload)?;
        if bytes.len() > input_limit {
            return Err("model_input_too_large".into());
        }
        let timeout = if query {
            provider.timeout.min(provider.query_timeout)
        } else {
            provider.timeout
        };
        let agent: Agent = Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs_f64(timeout)))
            .tls_config(
                TlsConfig::builder()
                    .provider(TlsProvider::NativeTls)
                    .root_certs(RootCerts::PlatformVerifier)
                    .build(),
            )
            .build()
            .into();
        let mut req = agent
            .post(format!(
                "{}{method}",
                provider.base_url.trim_end_matches('/')
            ))
            .header("Content-Type", "application/json")
            .header("Accept", "application/json");
        if let Some(name) = &provider.key_env {
            let key = std::env::var(name).map_err(|_| "provider_key_unavailable")?;
            if key.is_empty() || key.len() > 4096 || !key.bytes().all(|b| b.is_ascii_graphic()) {
                return Err("provider_key_unavailable".into());
            }
            req = req.header("Authorization", format!("Bearer {key}"));
        }
        // Last check after serialization: changing desktop settings while a
        // page is being assembled revokes it without aborting in-flight calls.
        if self.revoked() {
            return Err("provider_unconfigured".into());
        }
        let mut response = req.send(&bytes[..]).map_err(transport_failure)?;
        if !response.status().is_success() {
            return Err("provider_failed".into());
        }
        let body = response
            .body_mut()
            .with_config()
            .limit(output_limit)
            .read_to_vec()
            .map_err(transport_failure)?;
        let value: Value = serde_json::from_slice(&body).map_err(|_| "invalid_model_response")?;
        if !value.is_object() {
            return Err("invalid_model_response".into());
        }
        Ok(value)
    }
}

//! Bounded JSON POST. Provider response text and credentials never enter errors.
use crate::providers::{Provider, Router};
use evernook_storage::{Error, Result};
use serde_json::Value;
use std::{sync::LazyLock, time::Duration};
use ureq::{
    Agent,
    tls::{RootCerts, TlsConfig, TlsProvider},
};

pub const SUMMARY_BYTES: usize = 65_536;

// Reuse TLS context, OS certificate verifier, and HTTP/1.1 connection pool
// across calls while keeping proxy/redirect guards and per-request timeouts.
static SHARED_AGENT: LazyLock<Agent> = LazyLock::new(|| {
    Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        .build()
        .into()
});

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
        let mut req = SHARED_AGENT
            .post(format!(
                "{}{method}",
                provider.base_url.trim_end_matches('/')
            ))
            .config()
            .timeout_global(Some(Duration::from_secs_f64(timeout)))
            .https_only(provider.remote)
            .build()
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        thread,
    };

    fn local_provider(base_url: String, timeout: f64, query_timeout: f64) -> Provider {
        Provider {
            base_url,
            model: "fixture".into(),
            remote: false,
            key_env: None,
            timeout,
            json_mode: false,
            thinking: None,
            query_timeout,
        }
    }

    #[test]
    fn shared_agent_reuses_keep_alive_connection_and_applies_per_request_timeout() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let accepts = Arc::new(AtomicUsize::new(0));
        let seen_accepts = Arc::clone(&accepts);

        let server = thread::spawn(move || {
            // Serve multiple keep-alive requests on a single TCP connection, then handle one slow query.
            let (mut stream, _) = listener.accept().unwrap();
            seen_accepts.fetch_add(1, Ordering::SeqCst);
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            for i in 0..4usize {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                let mut len = 0usize;
                loop {
                    let mut hdr = String::new();
                    if reader.read_line(&mut hdr).unwrap() == 0 || hdr == "\r\n" {
                        break;
                    }
                    if let Some(v) = hdr.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0u8; len];
                reader.read_exact(&mut body).unwrap();
                if i == 3 {
                    // Exceed query_timeout (0.25s) while still well under normal timeout (2.0s).
                    thread::sleep(Duration::from_millis(450));
                }
                let reply = json!({"call": i}).to_string();
                let wire = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{reply}",
                    reply.len()
                );
                let _ = stream.write_all(wire.as_bytes());
            }
        });

        let router = Router::default();
        let provider = local_provider(format!("http://{addr}/v1"), 2.0, 0.25);

        for i in 0..3usize {
            let reply = router
                .request(&provider, &json!({"n": i}), true, false)
                .unwrap();
            assert_eq!(reply, json!({"call": i}));
        }
        assert_eq!(accepts.load(Ordering::SeqCst), 1);

        // Per-request query_timeout override must fire on the 4th request.
        assert_eq!(
            router
                .request(&provider, &json!({"n": 3}), true, true)
                .unwrap_err()
                .0,
            "provider_timeout"
        );

        // Revoked router must abort before making any network call.
        router.revoke();
        assert_eq!(
            router
                .request(&provider, &json!({"n": 4}), true, false)
                .unwrap_err()
                .0,
            "provider_unconfigured"
        );

        server.join().unwrap();
    }
}

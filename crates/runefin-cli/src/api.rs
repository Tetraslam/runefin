use std::time::Duration;

use anyhow::{Context, Result};
use reqwest::{Client, RequestBuilder, Response, StatusCode};
use serde_json::{Value, json};

pub(super) struct Api {
    pub(super) base: String,
    http: Client,
}

impl Api {
    pub(super) fn new(base: String) -> Result<Self> {
        let http = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(60))
            .build()?;
        Ok(Self {
            base: base.trim_end_matches('/').to_owned(),
            http,
        })
    }

    pub(super) async fn get(&self, path: &str) -> Result<Value> {
        request(self.http.get(format!("{}{path}", self.base)), "GET", path).await
    }

    pub(super) async fn post(&self, path: &str, body: Value) -> Result<Value> {
        request(
            self.http.post(format!("{}{path}", self.base)).json(&body),
            "POST",
            path,
        )
        .await
    }

    pub(super) async fn delete(&self, path: &str) -> Result<Value> {
        request(
            self.http.delete(format!("{}{path}", self.base)),
            "DELETE",
            path,
        )
        .await
    }
}

// URLs can contain revocation tokens. Never include request paths, reqwest's source
// chain or response bodies in a CLI diagnostic, except for `bad_request_reason`.
async fn request(builder: RequestBuilder, method: &str, path: &str) -> Result<Value> {
    let handles_failure =
        method == "POST" && (path == "/playback/command" || path.starts_with("/downloads/season/"));
    let mut response = builder.send().await.map_err(|err| {
        if err.is_timeout() && method != "GET" {
            anyhow::anyhow!("runefind {method} timed out; outcome unknown")
        } else {
            anyhow::anyhow!("could not reach runefind ({method}); check the runefind user service")
        }
    })?;
    let status = response.status();
    if !status.is_success() {
        let mut message = format!("runefind {method} failed ({status})");
        // Admin requests carry passwords and keys, which a reply could echo.
        if status == StatusCode::BAD_REQUEST
            && !path.starts_with("/admin/")
            && let Some(reason) = bad_request_reason(&mut response).await
        {
            message = format!("{message}: {reason}");
        }
        return Err(anyhow::Error::msg(status).context(message));
    }
    if status == StatusCode::NO_CONTENT && method == "DELETE" {
        return Ok(json!({"ok":true}));
    }
    let value: Value = response
        .json()
        .await
        .context("invalid JSON from runefind")?;
    anyhow::ensure!(!value.is_null(), "empty reply from runefind");
    anyhow::ensure!(
        handles_failure || value.get("ok") != Some(&Value::Bool(false)),
        "runefind rejected {method}"
    );
    Ok(value)
}

/// The daemon's own `{"error": "..."}` text, made safe to print on one terminal line.
/// Any other body shape is ignored.
async fn bad_request_reason(response: &mut Response) -> Option<String> {
    const MAX_BODY: usize = 64 * 1024;
    const MAX_CHARS: usize = 500;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if body.len() + chunk.len() > MAX_BODY {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    let value: Value = serde_json::from_slice(&body).ok()?;
    // Redact before truncating, so a cut cannot hide a secret's name from the redactor.
    let text = runefin_core::sanitize_url_secrets(value["error"].as_str()?)
        .replace(|c: char| c.is_control(), " ");
    let text = text.trim();
    let mut reason: String = text.chars().take(MAX_CHARS).collect();
    if reason.len() < text.len() {
        reason.push_str("...");
    }
    (!reason.is_empty()).then_some(reason)
}

use std::time::Duration;

use anyhow::{Context, Result};
use reqwest::{Client, RequestBuilder, StatusCode};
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
        request(self.http.get(format!("{}{path}", self.base)), "GET", false).await
    }

    pub(super) async fn post(&self, path: &str, body: Value) -> Result<Value> {
        request(
            self.http.post(format!("{}{path}", self.base)).json(&body),
            "POST",
            path == "/playback/command" || path.starts_with("/downloads/season/"),
        )
        .await
    }

    pub(super) async fn delete(&self, path: &str) -> Result<Value> {
        request(
            self.http.delete(format!("{}{path}", self.base)),
            "DELETE",
            false,
        )
        .await
    }
}

// URLs can contain revocation tokens. Never include request paths, response bodies
// or reqwest's source chain in a CLI diagnostic.
async fn request(builder: RequestBuilder, method: &str, handles_failure: bool) -> Result<Value> {
    let response = builder.send().await.map_err(|err| {
        if err.is_timeout() && method != "GET" {
            anyhow::anyhow!("runefind {method} timed out; outcome unknown")
        } else {
            anyhow::anyhow!("could not reach runefind ({method}); check the runefind user service")
        }
    })?;
    let status = response.status();
    if !status.is_success() {
        return Err(
            anyhow::Error::msg(status).context(format!("runefind {method} failed ({status})"))
        );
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

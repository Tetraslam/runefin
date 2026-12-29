use super::R;
use crate::{
    Config, JellyfinClient, SeerrAuthSource, SeerrStatus, config::EcosystemConfig,
    sanitize_url_secrets,
};
use reqwest::{Method, header::HeaderValue};
use serde_json::Value;
use std::{collections::HashSet, fmt, process::Stdio, sync::Arc, time::Duration};
use tokio::{io::AsyncReadExt, process::Command, sync::OnceCell, time::timeout};
use url::{Host, Url};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeerrError {
    NotConfigured,
    InvalidInput,
    Unauthorized,
    Forbidden,
    Unlinked,
    NotFound,
    Conflict,
    Timeout,
    Transport,
    InvalidResponse,
    Upstream(u16),
}

impl fmt::Display for SeerrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::NotConfigured => "Seerr is not configured",
            Self::InvalidInput => "Invalid Seerr input",
            Self::Unauthorized => "Seerr authentication failed",
            Self::Forbidden => "Seerr permission denied",
            Self::Unlinked => "No Seerr account linked to this Jellyfin user",
            Self::NotFound => "Seerr resource not found",
            Self::Conflict => "Seerr request conflicts with current state",
            Self::Timeout => "Seerr request timed out",
            Self::Transport => "Could not reach Seerr",
            Self::InvalidResponse => "Invalid Seerr response",
            Self::Upstream(code) => return write!(f, "Seerr returned HTTP {code}"),
        };
        f.write_str(&sanitize_url_secrets(message))
    }
}

impl std::error::Error for SeerrError {}

impl SeerrStatus {
    pub fn unavailable(error: &SeerrError) -> Self {
        Self {
            error: Some(error.to_string()),
            ..Self::default()
        }
    }
}

pub(crate) struct SeerrResolvedAuth {
    pub(super) base_url: String,
    pub(super) api_key: String,
    pub(super) source: SeerrAuthSource,
}

impl fmt::Debug for SeerrResolvedAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SeerrResolvedAuth")
            .field("source", &self.source)
            .field("api_key", &"REDACTED")
            .finish_non_exhaustive()
    }
}

#[derive(Clone)]
pub struct SeerrClient {
    http: reqwest::Client,
    base: String,
    source: SeerrAuthSource,
    account: String,
    linked: Arc<OnceCell<Option<i64>>>,
    pub(super) metadata_slots: Arc<tokio::sync::Semaphore>,
}

fn base_url(raw: &str) -> R<String> {
    let raw = raw.trim();
    let authority = raw
        .split_once("://")
        .and_then(|(_, tail)| tail.split('/').next())
        .filter(|s| !s.is_empty() && !s.contains('@'))
        .ok_or(SeerrError::InvalidInput)?;
    if authority.chars().any(char::is_whitespace) {
        return Err(SeerrError::InvalidInput);
    }
    let url = Url::parse(raw).map_err(|_| SeerrError::InvalidInput)?;
    let local = match url.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        Some(Host::Domain(host)) => host == "localhost",
        None => return Err(SeerrError::InvalidInput),
    };
    if !(url.scheme() == "https" || (local && url.scheme() == "http"))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || raw.contains(['\\', '\r', '\n', '\t'])
    {
        return Err(SeerrError::InvalidInput);
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

fn configured_url(cfg: &EcosystemConfig) -> R<String> {
    base_url(cfg.seerr_url.as_deref().ok_or(SeerrError::NotConfigured)?)
}

fn plugin_url(cfg: &Config, mappings: &str) -> R<String> {
    let origin = base_url(&cfg.jellyfin_url)?;
    let mut found = None;
    for (from, to) in mappings.lines().filter_map(|line| line.split_once('|')) {
        if base_url(from).as_ref() != Ok(&origin) {
            continue;
        }
        if found.is_some() || to.contains('|') {
            return Err(SeerrError::InvalidInput);
        }
        found = Some(base_url(to)?);
    }
    found.map_or_else(|| configured_url(&cfg.ecosystem), Ok)
}

fn key(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| {
            !s.is_empty()
                && !s.starts_with("••")
                && !s.starts_with("***")
                && !s.eq_ignore_ascii_case("REDACTED")
        })
        .map(str::to_owned)
}

async fn opa_key() -> Option<String> {
    let mut child = Command::new("opa")
        .args(["read", "op://Agents/SEERR_API_KEY/credential"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let mut pipe = child.stdout.take()?.take(8193);
    let mut out = String::new();
    let result = timeout(Duration::from_secs(3), async {
        pipe.read_to_string(&mut out).await.ok()?;
        (out.len() <= 8192 && child.wait().await.ok()?.success()).then_some(out)
    })
    .await;
    if let Ok(Some(value)) = result {
        return Some(value);
    }
    let _ = child.kill().await;
    None
}

async fn credentials(
    cfg: &EcosystemConfig,
    env: Option<String>,
    opa: impl Future<Output = Option<String>>,
) -> R<Option<SeerrResolvedAuth>> {
    let (api_key, source) = if let Some(k) = key(cfg.seerr_api_key.as_deref()) {
        (k, SeerrAuthSource::Config)
    } else if let Some(k) = key(env.as_deref()) {
        (k, SeerrAuthSource::Env)
    } else if let Some(k) = key(opa.await.as_deref()) {
        (k, SeerrAuthSource::Opa)
    } else {
        return Ok(None);
    };
    Ok(Some(SeerrResolvedAuth {
        base_url: configured_url(cfg)?,
        api_key,
        source,
    }))
}

fn transport(e: reqwest::Error) -> SeerrError {
    if e.is_timeout() {
        SeerrError::Timeout
    } else {
        SeerrError::Transport
    }
}

impl SeerrClient {
    pub async fn resolve(cfg: &Config, jf: &JellyfinClient, jellyfin_user_id: &str) -> R<Self> {
        Self::resolve_with(
            cfg,
            jf,
            jellyfin_user_id,
            std::env::var("SEERR_API_KEY").ok(),
            opa_key(),
        )
        .await
    }

    pub(super) async fn resolve_with(
        cfg: &Config,
        jf: &JellyfinClient,
        jellyfin_user_id: &str,
        env: Option<String>,
        opa: impl Future<Output = Option<String>>,
    ) -> R<Self> {
        let auth = match credentials(&cfg.ecosystem, env, opa).await? {
            Some(auth) => auth,
            None => {
                let plugin = timeout(
                    Duration::from_secs(10),
                    jf.fetch_plugin_config_by_name("Jellyfin Enhanced"),
                )
                .await
                .map_err(|_| SeerrError::Timeout)?
                .map_err(|_| SeerrError::Transport)?
                .filter(|p| p["JellyseerrEnabled"] == true)
                .ok_or(SeerrError::NotConfigured)?;
                SeerrResolvedAuth {
                    api_key: key(plugin["JellyseerrApiKey"].as_str())
                        .ok_or(SeerrError::NotConfigured)?,
                    base_url: plugin_url(
                        cfg,
                        plugin["JellyseerrUrlMappings"].as_str().unwrap_or_default(),
                    )?,
                    source: SeerrAuthSource::JellyfinEnhanced,
                }
            }
        };
        Self::new(auth, jellyfin_user_id)
    }

    pub(crate) async fn legacy(cfg: &EcosystemConfig) -> R<Self> {
        let auth = credentials(cfg, std::env::var("SEERR_API_KEY").ok(), opa_key())
            .await?
            .ok_or(SeerrError::NotConfigured)?;
        Self::new(auth, "")
    }

    fn new(auth: SeerrResolvedAuth, account: &str) -> R<Self> {
        let mut header =
            HeaderValue::from_str(&auth.api_key).map_err(|_| SeerrError::InvalidInput)?;
        header.set_sensitive(true);
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("x-api-key", header);
        let http = reqwest::Client::builder()
            .default_headers(headers)
            .no_proxy()
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()
            .map_err(transport)?;
        Ok(Self {
            http,
            base: format!("{}/api/v1", auth.base_url),
            source: auth.source,
            account: account.to_owned(),
            linked: Arc::default(),
            metadata_slots: Arc::new(tokio::sync::Semaphore::new(6)),
        })
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
    ) -> R<Value> {
        // Seerr rejects form-encoded spaces (+) in multiword searches.
        let mut url = format!("{}{path}", self.base);
        for (index, (key, value)) in query.iter().enumerate() {
            url.push(if index == 0 { '?' } else { '&' });
            url.push_str(&urlencoding::encode(key));
            url.push('=');
            url.push_str(&urlencoding::encode(value));
        }
        let mut req = self.http.request(method.clone(), url);
        if let Some(body) = body {
            req = req.json(body);
        }
        let mut response = req.send().await.map_err(transport)?;
        match response.status().as_u16() {
            401 => return Err(SeerrError::Unauthorized),
            403 => return Err(SeerrError::Forbidden),
            404 => return Err(SeerrError::NotFound),
            409 => return Err(SeerrError::Conflict),
            200 | 204 if method == Method::DELETE => return Ok(Value::Null),
            200..=299 if method == Method::DELETE => return Err(SeerrError::InvalidResponse),
            202 if method == Method::POST => return Err(SeerrError::Conflict),
            200..=299 => (),
            code => return Err(SeerrError::Upstream(code)),
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(transport)? {
            if bytes.len() + chunk.len() > 8 * 1024 * 1024 {
                return Err(SeerrError::InvalidResponse);
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| SeerrError::InvalidResponse)
    }

    pub(super) async fn get(&self, path: &str, query: &[(&str, &str)]) -> R<Value> {
        self.send(Method::GET, path, query, None).await
    }
    pub(super) async fn post(&self, path: &str, body: &Value) -> R<Value> {
        self.send(Method::POST, path, &[], Some(body)).await
    }
    pub(super) async fn delete(&self, path: &str) -> R<()> {
        self.send(Method::DELETE, path, &[], None).await.map(drop)
    }

    pub async fn status(&self) -> SeerrStatus {
        let (status, linked) = tokio::join!(self.get("/status", &[]), self.linked_id());
        let version = status.and_then(|v| {
            v["version"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(sanitize_url_secrets)
                .ok_or(SeerrError::InvalidResponse)
        });
        let active = version.is_ok() && linked.is_ok();
        let error = linked
            .err()
            .or_else(|| version.as_ref().err().copied())
            .or_else(|| (linked == Ok(None)).then_some(SeerrError::Unlinked));
        SeerrStatus {
            configured: true,
            active,
            source: Some(self.source),
            version: version.ok(),
            seerr_user_id: linked.ok().flatten().filter(|_| active),
            error: error.map(|e| e.to_string()),
        }
    }

    pub(super) async fn linked_id(&self) -> R<Option<i64>> {
        self.linked
            .get_or_try_init(|| self.resolve_user_id_by_jellyfin_id(&self.account))
            .await
            .copied()
    }

    pub async fn resolve_user_id_by_jellyfin_id(&self, jellyfin_id: &str) -> R<Option<i64>> {
        let target = Uuid::parse_str(jellyfin_id).map_err(|_| SeerrError::InvalidInput)?;
        if target.is_nil() {
            return Err(SeerrError::InvalidInput);
        }
        timeout(Duration::from_secs(12), self.lookup(target))
            .await
            .map_err(|_| SeerrError::Timeout)?
    }

    async fn lookup(&self, target: Uuid) -> R<Option<i64>> {
        let mut seen = HashSet::new();
        let mut matched = None;
        let mut total = None;
        for page in 1..=100 {
            let data = self
                .get(
                    "/user",
                    &[("take", "50"), ("skip", &seen.len().to_string())],
                )
                .await?;
            let rows = data["results"]
                .as_array()
                .ok_or(SeerrError::InvalidResponse)?;
            let info = &data["pageInfo"];
            if rows.len() > 50 || info["page"].as_u64().is_some_and(|n| n != page) {
                return Err(SeerrError::InvalidResponse);
            }
            let count = info["results"]
                .as_u64()
                .or_else(|| info["totalResults"].as_u64());
            if total.is_some() && total != count {
                return Err(SeerrError::InvalidResponse);
            }
            total = count;
            for row in rows {
                let id = row["id"]
                    .as_i64()
                    .filter(|&id| id > 0 && seen.insert(id))
                    .ok_or(SeerrError::InvalidResponse)?;
                if row["jellyfinUserId"]
                    .as_str()
                    .and_then(|s| Uuid::parse_str(s).ok())
                    == Some(target)
                    && matched.replace(id).is_some()
                {
                    return Err(SeerrError::InvalidResponse);
                }
            }
            let pages = info["pages"]
                .as_u64()
                .or_else(|| info["totalPages"].as_u64());
            let done = pages.map_or_else(
                || count.map_or(rows.len() < 50, |n| seen.len() as u64 >= n),
                |n| page >= n,
            );
            if done {
                if count.is_some_and(|n| n != seen.len() as u64) {
                    return Err(SeerrError::InvalidResponse);
                }
                return Ok(matched);
            }
            if rows.is_empty() {
                break;
            }
        }
        Err(SeerrError::InvalidResponse)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_mapping_is_path_sensitive_and_unique() {
        let cfg = Config {
            jellyfin_url: "https://example.org/Jellyfin/".into(),
            ..Config::default()
        };
        let exact = "https://EXAMPLE.org:443/Jellyfin|https://seerr.test/Seerr/";
        let other = "https://example.org/jellyfin|https://wrong.test/";
        assert_eq!(
            plugin_url(&cfg, &format!("{other}\n{exact}")).unwrap(),
            "https://seerr.test/Seerr"
        );
        assert_eq!(plugin_url(&cfg, other), configured_url(&cfg.ecosystem));
        assert!(plugin_url(&cfg, &format!("{exact}\n{exact}")).is_err());
        for bad in [
            "http://other.test",
            "https://@host",
            "https://user:pass@host",
            "https://host?q",
            "https://host#x",
            "https:///path",
            "/path",
        ] {
            assert!(plugin_url(&cfg, &format!("https://example.org/Jellyfin|{bad}")).is_err());
        }
    }
}

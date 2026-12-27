use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::header::{ACCEPT, CONTENT_TYPE, COOKIE};
use reqwest::{Client, RequestBuilder, Response, StatusCode};
use serde_json::{json, Value};
use tokio::sync::Mutex;

use crate::auth::{Auth, Session};
use crate::app_config::Config;
use crate::error::ApiError;
use crate::models::{self, UpstreamModel};
use crate::util::log;

pub struct Upstream {
    cfg: Config,
    client: Client,
    auth: Arc<Auth>,
    cache: Mutex<Option<(Instant, Vec<UpstreamModel>)>>,
}

impl Upstream {
    pub fn new(cfg: Config) -> Result<Self, ApiError> {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(25))
            .timeout(Duration::from_secs(cfg.timeout_secs))
            .user_agent("lumen-openai/0.1")
            .build()
            .map_err(|e| ApiError::internal(format!("could not build HTTP client: {e}")))?;
        let auth = Arc::new(Auth::new(cfg.clone(), client.clone()));
        Ok(Self {
            cfg,
            client,
            auth,
            cache: Mutex::new(None),
        })
    }

    pub fn auth(&self) -> &Arc<Auth> {
        &self.auth
    }

    /// Best-effort session warm-up; a missing session is not fatal because the
    /// server can still serve `/health` and retry on the first chat request.
    pub async fn warmup(&self) {
        match self.auth.session().await {
            Ok(_) => log("upstream session ready"),
            Err(e) => log(format!("warning: upstream session not ready: {e}")),
        }
        if self.auth.cookie_file().exists() {
            log(format!(
                "cookie cache: {}",
                self.auth.cookie_file().display()
            ));
        }
    }

    pub async fn models(&self, force: bool) -> Result<Vec<UpstreamModel>, ApiError> {
        let mut guard = self.cache.lock().await;
        if !force {
            if let Some((at, list)) = guard.as_ref() {
                if at.elapsed() < Duration::from_secs(self.cfg.model_cache_secs) {
                    return Ok(list.clone());
                }
            }
        }
        let value = self.get_json("/api/model/list", "model list").await?;
        let list = models::parse_model_list(&value);
        if list.is_empty() {
            return Err(ApiError::upstream("upstream returned an empty model list"));
        }
        *guard = Some((Instant::now(), list.clone()));
        Ok(list)
    }

    pub async fn resolve_model(&self, requested: Option<&str>) -> Result<UpstreamModel, ApiError> {
        let list = self.models(false).await?;
        let wanted = requested
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(self.cfg.default_model.as_deref());
        match models::resolve(&list, wanted) {
            Some(model) => Ok(model.clone()),
            None => {
                let available = list.iter().map(|m| m.slug()).collect::<Vec<_>>().join(", ");
                Err(ApiError::bad_request(format!(
                    "unknown model {:?}; available: {available}",
                    wanted.unwrap_or_default()
                )))
            }
        }
    }

    pub async fn new_session(&self, mode: &str) -> Result<String, ApiError> {
        let body = json!({"title": "openai-gateway", "mode": mode});
        let url = format!("{}/api/sessions", self.cfg.upstream_base);
        let value = self
            .send_json(
                |session| {
                    self.client
                        .post(&url)
                        .header(COOKIE, session.cookie_header_for(&url))
                        .header(CONTENT_TYPE, "application/json")
                        .json(&body)
                },
                "create session",
            )
            .await?;
        value
            .get("data")
            .and_then(|d| d.get("id"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| ApiError::upstream("upstream did not return a session id"))
    }

    /// Open the upstream SSE response for a chat turn.
    pub async fn chat_stream(&self, body: &Value) -> Result<Response, ApiError> {
        let mut attempt = 0;
        loop {
            let session = self.auth.session().await?;
            let url = format!("{}/api/chat/stream", self.cfg.upstream_base);
            let resp = self
                .client
                .post(&url)
                .header(COOKIE, session.cookie_header_for(&url))
                .header(CONTENT_TYPE, "application/json")
                .header(ACCEPT, "text/event-stream")
                .header("Accept-Language", "zh-CN")
                .json(body)
                .send()
                .await
                .map_err(|e| ApiError::upstream(format!("chat request failed: {e}")))?;
            let status = resp.status();
            if status == StatusCode::UNAUTHORIZED && attempt == 0 {
                attempt += 1;
                log("upstream returned 401; refreshing session");
                self.auth.refresh().await?;
                continue;
            }
            if !status.is_success() {
                let text = resp.text().await.unwrap_or_default();
                return Err(ApiError::upstream(format!(
                    "chat HTTP {status}: {}",
                    truncate(&text, 300)
                )));
            }
            return Ok(resp);
        }
    }

    async fn get_json(&self, path: &str, what: &str) -> Result<Value, ApiError> {
        let url = format!("{}{}", self.cfg.upstream_base, path);
        self.send_json(
            |session| {
                self.client
                    .get(&url)
                    .header(COOKIE, session.cookie_header_for(&url))
            },
            what,
        )
        .await
    }

    async fn send_json<F>(&self, make: F, what: &str) -> Result<Value, ApiError>
    where
        F: Fn(&Session) -> RequestBuilder,
    {
        let mut attempt = 0;
        loop {
            let session = self.auth.session().await?;
            let resp = make(&session)
                .send()
                .await
                .map_err(|e| ApiError::upstream(format!("{what} request failed: {e}")))?;
            let status = resp.status();
            if status == StatusCode::UNAUTHORIZED && attempt == 0 {
                attempt += 1;
                log(format!(
                    "upstream returned 401 during {what}; refreshing session"
                ));
                self.auth.refresh().await?;
                continue;
            }
            if !status.is_success() {
                let text = resp.text().await.unwrap_or_default();
                return Err(ApiError::upstream(format!(
                    "{what} HTTP {status}: {}",
                    truncate(&text, 300)
                )));
            }
            return resp
                .json::<Value>()
                .await
                .map_err(|e| ApiError::upstream(format!("{what} returned non-JSON: {e}")));
        }
    }
}

fn truncate(text: &str, max: usize) -> String {
    let mut out: String = text.chars().take(max).collect();
    if text.chars().count() > max {
        out.push('…');
    }
    out
}

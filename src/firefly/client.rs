use std::io::Read;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use reqwest::StatusCode;
use reqwest::blocking::{Client, Response};
use reqwest::header::{ACCEPT, CONTENT_TYPE, COOKIE};
use serde_json::{Value, json};

use super::auth::Auth;
use super::config::Config;
use super::sse::{ChatEvent, SseDecoder, parse_chat_event};
use crate::gateway::upstreamclient::UpstreamError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Model {
    pub id: String,
    pub name: String,
}

impl Model {
    pub fn slug(&self) -> String {
        slugify(&self.name)
    }
}

pub fn slugify(name: &str) -> String {
    let mut out = String::new();
    let mut last_dash = true;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "model".to_string()
    } else {
        out
    }
}

pub struct FireflyClient {
    cfg: Config,
    http: Client,
    auth: Auth,
    models: Mutex<Option<(Instant, Vec<Model>)>>,
}

impl FireflyClient {
    pub fn new(cfg: Config) -> Result<Self, UpstreamError> {
        let http = Client::builder()
            .connect_timeout(Duration::from_secs(25))
            .timeout(Duration::from_secs(cfg.timeout_secs.max(10)))
            .user_agent("lumen-openai/0.1")
            .build()
            .map_err(|e| UpstreamError::Transport(format!("build client: {e}")))?;
        let auth = Auth::new(cfg.clone(), http.clone());
        Ok(Self {
            cfg,
            http,
            auth,
            models: Mutex::new(None),
        })
    }

    pub fn auth_configured(&self) -> bool {
        self.auth.configured()
    }

    pub fn warmup(&self) {
        if let Err(e) = self.models(false) {
            eprintln!("[lumen-rs] firefly model list unavailable at startup: {e}");
        }
    }

    pub fn models(&self, force: bool) -> Result<Vec<Model>, UpstreamError> {
        let mut guard = self
            .models
            .lock()
            .map_err(|_| UpstreamError::Named("Error".into(), "model lock poisoned".into()))?;
        if !force
            && let Some((at, list)) = guard.as_ref()
            && at.elapsed() < Duration::from_secs(self.cfg.model_cache_secs)
        {
            return Ok(list.clone());
        }
        let value = self.get_json("/api/model/list", "model list")?;
        let list = parse_models(&value);
        if list.is_empty() {
            return Err(UpstreamError::Attribute(
                "upstream returned an empty model list".into(),
            ));
        }
        *guard = Some((Instant::now(), list.clone()));
        Ok(list)
    }

    pub fn resolve_model(&self, requested: Option<&str>) -> Result<Model, UpstreamError> {
        let list = self.models(false)?;
        let wanted = requested
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(self.cfg.default_model.as_deref());
        let Some(wanted) = wanted else {
            return Ok(list[0].clone());
        };
        let needle = wanted.to_ascii_lowercase();
        list.iter()
            .find(|m| m.id == wanted || m.name.eq_ignore_ascii_case(wanted))
            .or_else(|| list.iter().find(|m| m.slug() == needle))
            .cloned()
            .ok_or_else(|| {
                let available = list.iter().map(|m| m.slug()).collect::<Vec<_>>().join(", ");
                UpstreamError::Named(
                    "InvalidRequestError".into(),
                    format!("unknown model {wanted:?}; available: {available}"),
                )
            })
    }

    pub fn new_session(&self, mode: &str) -> Result<String, UpstreamError> {
        let url = format!("{}/api/sessions", self.cfg.upstream_base);
        let body = json!({"title": "openai-gateway", "mode": mode});
        let value = self.send_json("/api/sessions", &body, "create session")?;
        value
            .get("data")
            .and_then(|d| d.get("id"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| UpstreamError::Attribute(format!("{url}: no session id in response")))
    }

    pub fn delete_session(&self, session_id: &str) {
        let url = format!(
            "{}/api/sessions/chat/{}",
            self.cfg.upstream_base,
            urlencode(session_id)
        );
        if let Ok(session) = self.auth.session() {
            let _ = self
                .http
                .delete(&url)
                .header(COOKIE, session.cookie_header_for(&url))
                .send();
        }
    }

    /// Send one turn and collect the full answer.
    pub fn chat(
        &self,
        prompt: &str,
        model: &str,
        thinking: bool,
        mode: &str,
        skills: &[String],
    ) -> Result<(String, String), UpstreamError> {
        let mut text = String::new();
        let mut reasoning = String::new();
        let mut error: Option<String> = None;
        self.run_chat(prompt, model, thinking, mode, skills, &mut |event| {
            match event {
                ChatEvent::Delta(part) => text.push_str(&part),
                ChatEvent::Reasoning(part) => reasoning.push_str(&part),
                ChatEvent::Done {
                    content,
                    reasoning: done_reason,
                } => {
                    if text.is_empty()
                        && let Some(c) = content
                    {
                        text = c;
                    }
                    if reasoning.is_empty()
                        && let Some(r) = done_reason
                    {
                        reasoning = r;
                    }
                }
                ChatEvent::Error(message) => error = Some(message),
                ChatEvent::Ignored => {}
            }
            error.is_none()
        })?;
        if let Some(message) = error {
            return Err(UpstreamError::Named("UpstreamError".into(), message));
        }
        Ok((text, reasoning))
    }

    /// Send one turn and forward text/reasoning chunks as they arrive.
    pub fn chat_stream(
        &self,
        prompt: &str,
        model: &str,
        thinking: bool,
        mode: &str,
        skills: &[String],
        on_event: &mut dyn FnMut(&str, &str) -> bool,
    ) -> Result<(), UpstreamError> {
        let mut saw_text = false;
        let mut done_content: Option<String> = None;
        let mut error: Option<String> = None;
        let mut forward = |event: ChatEvent| -> bool {
            match event {
                ChatEvent::Delta(part) => {
                    if part.is_empty() {
                        return true;
                    }
                    saw_text = true;
                    on_event("delta", &part)
                }
                ChatEvent::Reasoning(part) => {
                    if part.is_empty() {
                        return true;
                    }
                    on_event("reasoning", &part)
                }
                ChatEvent::Done { content, reasoning } => {
                    done_content = content;
                    if let Some(r) = reasoning
                        && !r.is_empty()
                    {
                        let _ = on_event("reasoning", &r);
                    }
                    false
                }
                ChatEvent::Error(message) => {
                    error = Some(message);
                    false
                }
                ChatEvent::Ignored => true,
            }
        };
        self.run_chat(prompt, model, thinking, mode, skills, &mut forward)?;
        if let Some(message) = error {
            return Err(UpstreamError::Named("UpstreamError".into(), message));
        }
        if !saw_text
            && let Some(content) = done_content
            && !content.is_empty()
        {
            on_event("delta", &content);
        }
        Ok(())
    }

    fn run_chat(
        &self,
        prompt: &str,
        model: &str,
        thinking: bool,
        mode: &str,
        skills: &[String],
        on_event: &mut dyn FnMut(ChatEvent) -> bool,
    ) -> Result<(), UpstreamError> {
        let mode = if mode == "task" || !skills.is_empty() {
            "task"
        } else {
            "chat"
        };
        let session_id = self.new_session(mode)?;
        let body = json!({
            "sessionId": session_id,
            "content": prompt,
            "mode": mode,
            "thinking": thinking,
            "model": model,
            "files": [],
            "skillIds": skills,
            "knowledgeBaseIds": [],
            "knowledgeBaseNames": [],
        });
        let mut resp = match self.open_chat(&body) {
            Ok(resp) => resp,
            Err(e) => {
                self.delete_session(&session_id);
                return Err(e);
            }
        };
        let mut decoder = SseDecoder::new();
        let mut buf = [0u8; 8192];
        let mut stop = false;
        while !stop {
            let n = resp
                .read(&mut buf)
                .map_err(|e| UpstreamError::Transport(format!("stream read failed: {e}")))?;
            if n == 0 {
                break;
            }
            crate::gateway::updiag::push(&buf[..n]);
            for payload in decoder.push(&buf[..n]) {
                crate::gateway::updiag::event();
                let event = parse_chat_event(&payload);
                let is_terminal = matches!(event, ChatEvent::Done { .. } | ChatEvent::Error(_));
                if !on_event(event) {
                    stop = true;
                    break;
                }
                if is_terminal {
                    stop = true;
                    break;
                }
            }
        }
        self.delete_session(&session_id);
        Ok(())
    }

    fn open_chat(&self, body: &Value) -> Result<Response, UpstreamError> {
        let url = format!("{}/api/chat/stream", self.cfg.upstream_base);
        let mut attempt = 0;
        loop {
            let session = self.auth.session()?;
            let resp = self
                .http
                .post(&url)
                .header(COOKIE, session.cookie_header_for(&url))
                .header(CONTENT_TYPE, "application/json")
                .header(ACCEPT, "text/event-stream")
                .header("Accept-Language", "zh-CN")
                .json(body)
                .send()
                .map_err(|e| UpstreamError::Transport(format!("chat request failed: {e}")))?;
            let status = resp.status();
            if status == StatusCode::UNAUTHORIZED && attempt == 0 {
                attempt += 1;
                self.auth.refresh()?;
                continue;
            }
            if !status.is_success() {
                let text = resp.text().unwrap_or_default();
                return Err(UpstreamError::HttpStatus(
                    status.as_u16() as i64,
                    format!("chat HTTP {status}: {}", truncate(&text, 300)),
                ));
            }
            crate::gateway::updiag::begin(
                status.as_u16() as i64,
                &[(
                    "content-type".to_owned(),
                    resp.headers()
                        .get(CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_owned(),
                )],
            );
            return Ok(resp);
        }
    }

    fn get_json(&self, path: &str, what: &str) -> Result<Value, UpstreamError> {
        let url = format!("{}{}", self.cfg.upstream_base, path);
        let mut attempt = 0;
        loop {
            let session = self.auth.session()?;
            let resp = self
                .http
                .get(&url)
                .header(COOKIE, session.cookie_header_for(&url))
                .send()
                .map_err(|e| UpstreamError::Transport(format!("{what} request failed: {e}")))?;
            let status = resp.status();
            if status == StatusCode::UNAUTHORIZED && attempt == 0 {
                attempt += 1;
                self.auth.refresh()?;
                continue;
            }
            if !status.is_success() {
                let text = resp.text().unwrap_or_default();
                return Err(UpstreamError::HttpStatus(
                    status.as_u16() as i64,
                    format!("{what} HTTP {status}: {}", truncate(&text, 300)),
                ));
            }
            return resp
                .json::<Value>()
                .map_err(|e| UpstreamError::Attribute(format!("{what} returned non-JSON: {e}")));
        }
    }

    fn send_json(&self, path: &str, body: &Value, what: &str) -> Result<Value, UpstreamError> {
        let url = format!("{}{}", self.cfg.upstream_base, path);
        let mut attempt = 0;
        loop {
            let session = self.auth.session()?;
            let resp = self
                .http
                .post(&url)
                .header(COOKIE, session.cookie_header_for(&url))
                .header(CONTENT_TYPE, "application/json")
                .json(body)
                .send()
                .map_err(|e| UpstreamError::Transport(format!("{what} request failed: {e}")))?;
            let status = resp.status();
            if status == StatusCode::UNAUTHORIZED && attempt == 0 {
                attempt += 1;
                self.auth.refresh()?;
                continue;
            }
            if !status.is_success() {
                let text = resp.text().unwrap_or_default();
                return Err(UpstreamError::HttpStatus(
                    status.as_u16() as i64,
                    format!("{what} HTTP {status}: {}", truncate(&text, 300)),
                ));
            }
            return resp
                .json::<Value>()
                .map_err(|e| UpstreamError::Attribute(format!("{what} returned non-JSON: {e}")));
        }
    }
}

pub fn parse_models(value: &Value) -> Vec<Model> {
    let rows = value
        .get("data")
        .and_then(Value::as_array)
        .or_else(|| value.as_array());
    let Some(rows) = rows else {
        return Vec::new();
    };
    rows.iter()
        .filter_map(|row| {
            let id = row.get("id").and_then(Value::as_str)?.to_string();
            let name = row
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(&id)
                .to_string();
            Some(Model { id, name })
        })
        .collect()
}

fn urlencode(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

fn truncate(text: &str, max: usize) -> String {
    let mut out: String = text.chars().take(max).collect();
    if text.chars().count() > max {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_is_stable() {
        assert_eq!(slugify("Vendor Model 4.1-Flash"), "vendor-model-4-1-flash");
        assert_eq!(slugify("A / B"), "a-b");
    }

    #[test]
    fn parses_wrapped_and_bare_model_lists() {
        assert_eq!(
            parse_models(&json!({"data": [{"id": "x", "name": "X"}]}))[0].name,
            "X"
        );
        assert_eq!(parse_models(&json!([{"id": "y"}]))[0].id, "y");
    }
}

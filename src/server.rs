use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::StreamExt;
use serde_json::{json, Value};
use tokio::sync::mpsc;

use crate::config::Config;
use crate::error::ApiError;
use crate::models;
use crate::openai::{build_prompt, resolve_mode, wants_thinking, ChatRequest};
use crate::sessions::{self, SessionCache};
use crate::sse::{parse_chat_event, ChatEvent, SseDecoder};
use crate::upstream::Upstream;
use crate::util::{log, short_id, unix_now};

pub struct AppState {
    pub cfg: Config,
    pub up: Upstream,
    sessions: tokio::sync::Mutex<SessionCache>,
}

impl AppState {
    pub fn new(cfg: Config) -> Result<Self, ApiError> {
        let up = Upstream::new(cfg.clone())?;
        let sessions = SessionCache::new(cfg.session_ttl_secs, cfg.session_cache_max);
        Ok(Self {
            cfg,
            up,
            sessions: tokio::sync::Mutex::new(sessions),
        })
    }
}

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/health", get(health))
        .route("/v1/models", get(list_models))
        .route("/v1/models/{id}", get(get_model))
        .route("/v1/chat/completions", post(chat_completions))
        .fallback(not_found)
        .layer(DefaultBodyLimit::max(16 * 1024 * 1024))
        .with_state(state)
}

async fn index() -> &'static str {
    "lumen-openai\n\nOpenAI-compatible endpoints:\n  GET  /v1/models\n  POST /v1/chat/completions\n  GET  /health\n"
}

async fn health(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({
        "status": "ok",
        "service": "lumen-openai",
        "version": env!("CARGO_PKG_VERSION"),
        "auth_configured": state.up.auth().configured(),
    }))
}

fn authorize(state: &AppState, headers: &HeaderMap) -> Result<(), ApiError> {
    let Some(expected) = state.cfg.api_key.as_ref() else {
        return Ok(());
    };
    let supplied = headers
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim);
    if supplied == Some(expected.as_str()) {
        Ok(())
    } else {
        Err(ApiError::unauthorized("missing or invalid API key"))
    }
}

async fn list_models(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    authorize(&state, &headers)?;
    let list = state.up.models(false).await?;
    let data: Vec<Value> = list
        .iter()
        .map(|m| {
            json!({
                "id": m.slug(),
                "object": "model",
                "created": 0,
                "owned_by": "lumen",
                "upstream_id": m.id,
                "upstream_name": m.name,
            })
        })
        .collect();
    Ok(Json(json!({"object": "list", "data": data})).into_response())
}

async fn get_model(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    authorize(&state, &headers)?;
    let list = state.up.models(false).await?;
    let Some(m) = models::resolve(&list, Some(&id)) else {
        return Err(ApiError::not_found(format!("model {id:?} not found")));
    };
    Ok(Json(json!({
        "id": m.slug(),
        "object": "model",
        "created": 0,
        "owned_by": "lumen",
        "upstream_id": m.id,
        "upstream_name": m.name,
    }))
    .into_response())
}

async fn chat_completions(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    payload: Result<Json<ChatRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    authorize(&state, &headers)?;
    let Json(req) = payload.map_err(|e| ApiError::bad_request(e.body_text()))?;
    handle_chat(state, headers, req).await
}

async fn handle_chat(
    state: Arc<AppState>,
    headers: HeaderMap,
    req: ChatRequest,
) -> Result<Response, ApiError> {
    let header_session = headers
        .get("x-lumen-session")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let session_id = req
        .extra
        .session_id
        .clone()
        .or(header_session)
        .filter(|s| !s.is_empty());
    let mode = resolve_mode(&req);
    let thinking = wants_thinking(&req);

    let model = state.up.resolve_model(req.model.as_deref()).await?;
    let display_model = req
        .model
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| model.slug());

    // Reuse the upstream session for a continuing client conversation. An
    // explicit session id always wins; otherwise the fingerprint of the
    // system prompt plus first user turn identifies the conversation.
    let cache_key = if session_id.is_none() {
        sessions::fingerprint(&model.id, &req.messages)?
    } else {
        None
    };
    let cached = match cache_key.as_ref() {
        Some(key) => state.sessions.lock().await.get(key),
        None => None,
    };
    let resumed = session_id.or(cached);
    let built = build_prompt(&req.messages, resumed.is_some())?;
    let (session_id, created) = match resumed {
        Some(id) => (id, false),
        None => (state.up.new_session(&mode).await?, true),
    };
    if created {
        if let Some(key) = cache_key {
            state.sessions.lock().await.put(key, session_id.clone());
        }
    }

    let body = json!({
        "sessionId": session_id,
        "content": built.prompt,
        "mode": mode,
        "thinking": thinking,
        "model": model.id,
        "files": [],
        "skillIds": req.extra.skill_ids.clone().unwrap_or_default(),
        "knowledgeBaseIds": [],
        "knowledgeBaseNames": [],
    });

    let started = std::time::Instant::now();
    let resp = state.up.chat_stream(&body).await?;
    if req.stream {
        let include_usage = req
            .stream_options
            .as_ref()
            .map(|o| o.include_usage)
            .unwrap_or(false);
        Ok(stream_response(
            resp,
            display_model,
            built.prompt.chars().count() as u64,
            include_usage,
        ))
    } else {
        let collected = collect(resp).await?;
        log(format!(
            "chat model={} chars={} history={} {:.2}s",
            model.slug(),
            collected.text.chars().count(),
            built.with_history,
            started.elapsed().as_secs_f64()
        ));
        Ok(completion_response(
            &display_model,
            &collected,
            built.prompt.chars().count() as u64,
        ))
    }
}

#[derive(Default)]
struct Collected {
    text: String,
    reasoning: String,
    done: Option<(Option<String>, Option<String>)>,
    error: Option<String>,
}

impl Collected {
    fn finish(mut self) -> Result<Self, ApiError> {
        if let Some(error) = self.error.take() {
            return Err(ApiError::upstream(error));
        }
        if self.text.is_empty() {
            if let Some((content, reasoning)) = self.done.as_ref() {
                if let Some(c) = content {
                    self.text = c.clone();
                }
                if self.reasoning.is_empty() {
                    if let Some(r) = reasoning {
                        self.reasoning = r.clone();
                    }
                }
            }
        }
        Ok(self)
    }
}

async fn collect(resp: reqwest::Response) -> Result<Collected, ApiError> {
    let mut stream = resp.bytes_stream();
    let mut decoder = SseDecoder::new();
    let mut out = Collected::default();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| ApiError::upstream(format!("stream read failed: {e}")))?;
        for payload in decoder.push(&chunk) {
            match parse_chat_event(&payload) {
                ChatEvent::Delta(text) => out.text.push_str(&text),
                ChatEvent::Reasoning(text) => out.reasoning.push_str(&text),
                ChatEvent::Done { content, reasoning } => {
                    out.done = Some((content, reasoning));
                }
                ChatEvent::Error(message) => {
                    out.error = Some(message);
                }
                ChatEvent::Ignored => {}
            }
        }
        if out.error.is_some() {
            break;
        }
    }
    out.finish()
}

fn stream_response(
    resp: reqwest::Response,
    model: String,
    prompt_chars: u64,
    include_usage: bool,
) -> Response {
    let id = format!("chatcmpl-{}", short_id());
    let created = unix_now();
    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(64);
    let task_id = id.clone();
    let task_model = model.clone();

    tokio::spawn(async move {
        if !send_data(
            &tx,
            &json!({
                "id": task_id,
                "object": "chat.completion.chunk",
                "created": created,
                "model": task_model,
                "choices": [{"index": 0, "delta": {"role": "assistant"}, "finish_reason": null}],
            }),
        )
        .await
        {
            return;
        }

        let mut stream = resp.bytes_stream();
        let mut decoder = SseDecoder::new();
        let mut text = String::new();
        let mut reasoning = String::new();
        let mut saw_text = false;
        let mut done: Option<(Option<String>, Option<String>)> = None;
        let mut error: Option<String> = None;

        'outer: while let Some(chunk) = stream.next().await {
            let chunk = match chunk {
                Ok(chunk) => chunk,
                Err(e) => {
                    error = Some(format!("stream read failed: {e}"));
                    break;
                }
            };
            for payload in decoder.push(&chunk) {
                match parse_chat_event(&payload) {
                    ChatEvent::Delta(text_chunk) => {
                        if text_chunk.is_empty() {
                            continue;
                        }
                        saw_text = true;
                        text.push_str(&text_chunk);
                        if !send_data(
                            &tx,
                            &chunk_payload(&task_id, created, &task_model, "content", &text_chunk),
                        )
                        .await
                        {
                            return;
                        }
                    }
                    ChatEvent::Reasoning(part) => {
                        if part.is_empty() {
                            continue;
                        }
                        reasoning.push_str(&part);
                        if !send_data(
                            &tx,
                            &chunk_payload(
                                &task_id,
                                created,
                                &task_model,
                                "reasoning_content",
                                &part,
                            ),
                        )
                        .await
                        {
                            return;
                        }
                    }
                    ChatEvent::Done {
                        content,
                        reasoning: r,
                    } => {
                        done = Some((content, r));
                        break 'outer;
                    }
                    ChatEvent::Error(message) => {
                        error = Some(message);
                        break 'outer;
                    }
                    ChatEvent::Ignored => {}
                }
            }
        }

        if let Some(message) = error {
            let _ = send_data(
                &tx,
                &json!({"error": {"message": message, "type": "upstream_error", "code": "upstream_error"}}),
            )
            .await;
            let _ = send_data_raw(&tx, "[DONE]").await;
            return;
        }

        if !saw_text {
            if let Some((Some(content), _)) = done.as_ref() {
                text.push_str(content);
                if !send_data(
                    &tx,
                    &chunk_payload(&task_id, created, &task_model, "content", content),
                )
                .await
                {
                    return;
                }
            }
        }

        let _ = send_data(
            &tx,
            &json!({
                "id": task_id,
                "object": "chat.completion.chunk",
                "created": created,
                "model": task_model,
                "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
            }),
        )
        .await;
        if include_usage {
            let _ = send_data(
                &tx,
                &json!({
                    "id": task_id,
                    "object": "chat.completion.chunk",
                    "created": created,
                    "model": task_model,
                    "choices": [],
                    "usage": usage_json(prompt_chars, &text),
                }),
            )
            .await;
        }
        let _ = send_data_raw(&tx, "[DONE]").await;
    });

    // Keep the connection from being closed by buffering middle boxes.
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "text/event-stream; charset=utf-8")
        .header(CACHE_CONTROL, "no-cache")
        .header("X-Accel-Buffering", "no")
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn chunk_payload(id: &str, created: u64, model: &str, field: &str, value: &str) -> Value {
    json!({
        "id": id,
        "object": "chat.completion.chunk",
        "created": created,
        "model": model,
        "choices": [{"index": 0, "delta": {field: value}, "finish_reason": null}],
    })
}

fn completion_response(model: &str, collected: &Collected, prompt_chars: u64) -> Response {
    let mut message = json!({"role": "assistant", "content": collected.text});
    if !collected.reasoning.is_empty() {
        message["reasoning_content"] = Value::String(collected.reasoning.clone());
    }
    Json(json!({
        "id": format!("chatcmpl-{}", short_id()),
        "object": "chat.completion",
        "created": unix_now(),
        "model": model,
        "choices": [{
            "index": 0,
            "message": message,
            "finish_reason": "stop",
        }],
        "usage": usage_json(prompt_chars, &collected.text),
        "lumen_usage_estimated": true,
    }))
    .into_response()
}

/// The upstream does not report token usage, so this is a character-based
/// estimate for client-side accounting only.
fn usage_json(prompt_chars: u64, completion: &str) -> Value {
    let completion_tokens = estimate_tokens(completion.chars().count() as u64);
    let prompt_tokens = estimate_tokens(prompt_chars);
    json!({
        "prompt_tokens": prompt_tokens,
        "completion_tokens": completion_tokens,
        "total_tokens": prompt_tokens + completion_tokens,
        "estimated": true,
    })
}

fn estimate_tokens(chars: u64) -> u64 {
    if chars == 0 {
        0
    } else {
        ((chars as f64) / 1.5).ceil() as u64
    }
}

async fn send_data(tx: &mpsc::Sender<Result<Bytes, std::io::Error>>, value: &Value) -> bool {
    send_data_raw(tx, &value.to_string()).await
}

async fn send_data_raw(tx: &mpsc::Sender<Result<Bytes, std::io::Error>>, payload: &str) -> bool {
    let frame = format!("data: {payload}\n\n");
    tx.send(Ok(Bytes::from(frame))).await.is_ok()
}

async fn not_found() -> Response {
    let err = ApiError::not_found("unknown endpoint");
    (err.status, Json(err.body())).into_response()
}

/// Keepalive helper used by tests and future long-idle support.
#[allow(dead_code)]
pub fn keepalive_interval() -> Duration {
    Duration::from_secs(15)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_estimate_is_monotonic() {
        assert_eq!(estimate_tokens(0), 0);
        assert!(estimate_tokens(30) >= 20);
        assert!(estimate_tokens(300) > estimate_tokens(30));
    }
}

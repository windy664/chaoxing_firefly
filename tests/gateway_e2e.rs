use std::sync::Arc;

use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use tokio::sync::Mutex;

use lumen::app_config::Config;
use lumen::server::{router, AppState};

#[derive(Clone)]
struct MockState {
    chats: Arc<Mutex<Vec<Value>>>,
    sessions: Arc<Mutex<Vec<Value>>>,
    logins: Arc<Mutex<u32>>,
}

async fn mock_login(State(state): State<MockState>, body: String) -> impl IntoResponse {
    *state.logins.lock().await += 1;
    assert!(body.contains("uname="), "login form missing uname");
    assert!(body.contains("password="), "login form missing password");
    (
        [(header::SET_COOKIE, "sid=test-session; Path=/; HttpOnly")],
        Json(json!({"status": true})),
    )
}

async fn mock_me(headers: HeaderMap) -> impl IntoResponse {
    let ok = headers
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.contains("sid=test-session"))
        .unwrap_or(false);
    if ok {
        (
            StatusCode::OK,
            Json(json!({"data": {"id": "u1", "name": "tester"}})),
        )
    } else {
        (
            StatusCode::UNAUTHORIZED,
            Json(json!({"code": 401, "msg": "not logged in"})),
        )
    }
}

async fn mock_models() -> impl IntoResponse {
    Json(json!({"data": [
        {"id": "up-a", "name": "Alpha Test 1"},
        {"id": "up-b", "name": "Beta Test 2"}
    ]}))
}

async fn mock_sessions(
    State(state): State<MockState>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    state.sessions.lock().await.push(body);
    Json(json!({"data": {"id": "sess-1"}}))
}

async fn mock_chat(State(state): State<MockState>, Json(body): Json<Value>) -> impl IntoResponse {
    let content = body
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    state.chats.lock().await.push(body);

    let mut out = String::new();
    out.push_str("data: {\"type\":\"title\",\"title\":\"t\"}\n\n");
    out.push_str("data: {\"type\":\"turn_start\"}\n\n");
    if content.contains("trigger-error") {
        out.push_str("data: {\"type\":\"error\",\"message\":\"simulated failure\"}\n\n");
    } else {
        out.push_str("data: {\"type\":\"delta\",\"content\":\"你\"}\n\n");
        out.push_str("data: {\"type\":\"delta\",\"content\":\"好\"}\n\n");
        out.push_str("data: {\"type\":\"done\",\"content\":\"你好\",\"chatId\":\"c1\"}\n\n");
    }
    (
        [(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")],
        out,
    )
}

async fn start_mock() -> (String, MockState) {
    let state = MockState {
        chats: Arc::new(Mutex::new(Vec::new())),
        sessions: Arc::new(Mutex::new(Vec::new())),
        logins: Arc::new(Mutex::new(0)),
    };
    let app = Router::new()
        .route("/fanyalogin", post(mock_login))
        .route("/api/auth/me", get(mock_me))
        .route("/api/model/list", get(mock_models))
        .route("/api/sessions", post(mock_sessions))
        .route("/api/chat/stream", post(mock_chat))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), state)
}

struct Gateway {
    base: String,
    cookie_file: std::path::PathBuf,
}

async fn start_gateway(mock: &str, api_key: Option<&str>) -> Gateway {
    let dir = std::env::temp_dir().join(format!(
        "lumen-test-{}-{}",
        std::process::id(),
        lumen::util::short_id()
    ));
    let cookie_file = dir.join("cookies.json");
    let cfg = Config {
        addr: "127.0.0.1:0".into(),
        upstream_base: mock.into(),
        passport_base: mock.into(),
        phone: Some("test-account".into()),
        password: Some("test-password".into()),
        cookie_file: cookie_file.clone(),
        default_model: None,
        api_key: api_key.map(str::to_string),
        timeout_secs: 30,
        model_cache_secs: 60,
        session_ttl_secs: 3600,
        session_cache_max: 512,
    };
    let state = Arc::new(AppState::new(cfg).unwrap());
    let app = router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Gateway {
        base: format!("http://{addr}"),
        cookie_file,
    }
}

fn client() -> reqwest::Client {
    reqwest::Client::new()
}

#[tokio::test]
async fn lists_models_and_returns_non_stream_completion() {
    let (mock, state) = start_mock().await;
    let gw = start_gateway(&mock, None).await;
    let http = client();

    let models: Value = http
        .get(format!("{}/v1/models", gw.base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ids: Vec<&str> = models["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec!["alpha-test-1", "beta-test-2"]);

    let resp: Value = http
        .post(format!("{}/v1/chat/completions", gw.base))
        .json(&json!({
            "model": "beta-test-2",
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(resp["choices"][0]["message"]["content"], "你好");
    assert_eq!(resp["choices"][0]["finish_reason"], "stop");
    assert_eq!(resp["model"], "beta-test-2");
    assert_eq!(resp["usage"]["estimated"], true);

    let chats = state.chats.lock().await;
    assert_eq!(chats.len(), 1);
    assert_eq!(chats[0]["model"], "up-b");
    assert_eq!(chats[0]["content"], "hi");
    assert_eq!(chats[0]["sessionId"], "sess-1");
    assert_eq!(chats[0]["thinking"], false);
    assert_eq!(chats[0]["mode"], "chat");
    drop(chats);

    assert_eq!(*state.logins.lock().await, 1);
    let saved = std::fs::read_to_string(&gw.cookie_file).unwrap();
    assert!(saved.contains("test-session"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&gw.cookie_file)
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[tokio::test]
async fn streams_openai_chunks_until_done() {
    let (mock, _state) = start_mock().await;
    let gw = start_gateway(&mock, None).await;

    let body = client()
        .post(format!("{}/v1/chat/completions", gw.base))
        .json(&json!({
            "model": "alpha-test-1",
            "stream": true,
            "stream_options": {"include_usage": true},
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    assert!(body.contains("\"role\":\"assistant\""), "{body}");
    assert!(body.contains("\"content\":\"你\""), "{body}");
    assert!(body.contains("\"content\":\"好\""), "{body}");
    assert!(body.contains("\"finish_reason\":\"stop\""), "{body}");
    assert!(body.contains("\"estimated\":true"), "{body}");
    assert!(body.trim_end().ends_with("[DONE]"), "{body}");
}

#[tokio::test]
async fn enforces_api_key_when_configured() {
    let (mock, _state) = start_mock().await;
    let gw = start_gateway(&mock, Some("secret-key")).await;

    let denied = client()
        .get(format!("{}/v1/models", gw.base))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);

    let allowed = client()
        .get(format!("{}/v1/models", gw.base))
        .bearer_auth("secret-key")
        .send()
        .await
        .unwrap();
    assert_eq!(allowed.status(), StatusCode::OK);
}

#[tokio::test]
async fn surfaces_upstream_error_events() {
    let (mock, _state) = start_mock().await;
    let gw = start_gateway(&mock, None).await;

    let resp = client()
        .post(format!("{}/v1/chat/completions", gw.base))
        .json(&json!({
            "messages": [{"role": "user", "content": "trigger-error"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["type"], "upstream_error");
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("simulated failure"));
}

#[tokio::test]
async fn reuses_upstream_session_for_a_continuing_conversation() {
    let (mock, state) = start_mock().await;
    let gw = start_gateway(&mock, None).await;

    for messages in [
        json!([{"role": "user", "content": "hello there"}]),
        json!([
            {"role": "user", "content": "hello there"},
            {"role": "assistant", "content": "hi"},
            {"role": "user", "content": "second question"}
        ]),
    ] {
        let resp = client()
            .post(format!("{}/v1/chat/completions", gw.base))
            .json(&json!({"model": "alpha-test-1", "messages": messages}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    assert_eq!(state.sessions.lock().await.len(), 1);
    let chats = state.chats.lock().await;
    assert_eq!(chats.len(), 2);
    assert_eq!(chats[0]["content"], "hello there");
    assert_eq!(chats[1]["content"], "second question");
    assert_eq!(chats[0]["sessionId"], chats[1]["sessionId"]);
}

#[tokio::test]
async fn thinking_flag_and_task_mode_are_forwarded() {
    let (mock, state) = start_mock().await;
    let gw = start_gateway(&mock, None).await;

    let _: Value = client()
        .post(format!("{}/v1/chat/completions", gw.base))
        .json(&json!({
            "messages": [{"role": "user", "content": "hi"}],
            "thinking": true,
            "mode": "task",
            "skill_ids": ["skill-1"]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let sessions = state.sessions.lock().await;
    assert_eq!(sessions[0]["mode"], "task");
    drop(sessions);
    let chats = state.chats.lock().await;
    assert_eq!(chats[0]["thinking"], true);
    assert_eq!(chats[0]["skillIds"][0], "skill-1");
}

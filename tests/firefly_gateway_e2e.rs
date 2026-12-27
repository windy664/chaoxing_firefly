use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::{Value, json};

type HttpRequest = (String, String, BTreeMap<String, String>, Vec<u8>);

fn read_request(stream: &mut TcpStream) -> Option<HttpRequest> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break p;
        }
        let n = stream.read(&mut tmp).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut req_line = lines.next()?.split_whitespace();
    let method = req_line.next()?.to_string();
    let path = req_line.next()?.to_string();
    let mut headers = BTreeMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }
    let clen: usize = headers
        .get("content-length")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let mut body = buf[header_end + 4..].to_vec();
    while body.len() < clen {
        let n = stream.read(&mut tmp).ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(clen);
    Some((method, path, headers, body))
}

fn respond(stream: &mut TcpStream, status: &str, headers: &[(&str, &str)], body: &str) {
    let mut out = format!("HTTP/1.1 {status}\r\n");
    for (k, v) in headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    ));
    out.push_str(body);
    let _ = stream.write_all(out.as_bytes());
    let _ = stream.flush();
}

fn sse(events: &[Value]) -> String {
    events.iter().map(|e| format!("data: {e}\n\n")).collect()
}

fn start_mock() -> (String, Arc<Mutex<Vec<Value>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let chats = Arc::new(Mutex::new(Vec::new()));
    let chats2 = chats.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let Some((method, path, headers, body)) = read_request(&mut stream) else {
                continue;
            };
            if method == "POST" && path == "/fanyalogin" {
                respond(
                    &mut stream,
                    "200 OK",
                    &[
                        ("Content-Type", "application/json"),
                        ("Set-Cookie", "sid=test-session; Path=/; HttpOnly"),
                    ],
                    r#"{"status":true}"#,
                );
                continue;
            }
            let logged_in = headers
                .get("cookie")
                .map(|v| v.contains("sid=test-session"))
                .unwrap_or(false);
            if path.starts_with("/api/") && !logged_in {
                respond(
                    &mut stream,
                    "401 Unauthorized",
                    &[("Content-Type", "application/json")],
                    r#"{"code":401}"#,
                );
                continue;
            }
            if method == "GET" && path == "/api/auth/me" {
                respond(
                    &mut stream,
                    "200 OK",
                    &[("Content-Type", "application/json")],
                    r#"{"data":{"id":"u1","name":"tester"}}"#,
                );
            } else if method == "GET" && path == "/api/model/list" {
                respond(
                    &mut stream,
                    "200 OK",
                    &[("Content-Type", "application/json")],
                    r#"{"data":[
                        {"id":"up-a","name":"Alpha Test 1"},
                        {"id":"up-b","name":"Beta Test 2"}
                    ]}"#,
                );
            } else if method == "POST" && path == "/api/sessions" {
                respond(
                    &mut stream,
                    "200 OK",
                    &[("Content-Type", "application/json")],
                    r#"{"data":{"id":"sess-1"}}"#,
                );
            } else if method == "POST" && path == "/api/chat/stream" {
                let value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                let content = value
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                chats2.lock().unwrap().push(value);
                let events = if content.contains("TOOLCASE") {
                    vec![
                        json!({"type":"delta","content":"<tool name=\"shell\">\ndate\n</tool>"}),
                        json!({"type":"done","content":"<tool name=\"shell\">\ndate\n</tool>"}),
                    ]
                } else {
                    vec![
                        json!({"type":"delta","content":"你"}),
                        json!({"type":"delta","content":"好"}),
                        json!({"type":"done","content":"你好"}),
                    ]
                };
                respond(
                    &mut stream,
                    "200 OK",
                    &[("Content-Type", "text/event-stream; charset=utf-8")],
                    &sse(&events),
                );
            } else if method == "DELETE" && path.starts_with("/api/sessions/chat/") {
                respond(
                    &mut stream,
                    "200 OK",
                    &[("Content-Type", "application/json")],
                    r#"{"code":0}"#,
                );
            } else {
                respond(
                    &mut stream,
                    "404 Not Found",
                    &[("Content-Type", "application/json")],
                    r#"{"code":404}"#,
                );
            }
        }
    });
    (base, chats)
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

struct Gateway {
    base: String,
    _handle: lumen::serve::ServerHandle,
    chats: Arc<Mutex<Vec<Value>>>,
}

fn start_gateway() -> Gateway {
    let (upstream, chats) = start_mock();
    let port = free_port();
    let mut env = BTreeMap::new();
    let home = std::env::temp_dir().join(format!("lumen-home-{}-{port}", std::process::id()));
    let _ = std::fs::create_dir_all(&home);
    env.insert("HOME".into(), home.to_string_lossy().into_owned());
    env.insert("LUMEN_UPSTREAM_BASE".into(), upstream.clone());
    env.insert("LUMEN_PASSPORT_BASE".into(), upstream);
    env.insert("LUMEN_PHONE".into(), "test-account".into());
    env.insert("LUMEN_PASSWORD".into(), "test-password".into());
    env.insert(
        "LUMEN_COOKIE_FILE".into(),
        std::env::temp_dir()
            .join(format!("lumen-cookie-{}-{port}.json", std::process::id()))
            .to_string_lossy()
            .into_owned(),
    );
    env.insert("LUMEN_ADDR".into(), format!("127.0.0.1:{port}"));
    let handle = lumen::serve::start(env).expect("gateway starts");
    Gateway {
        base: format!("http://127.0.0.1:{port}"),
        _handle: handle,
        chats,
    }
}

#[test]
fn models_and_non_stream_chat() {
    let gw = start_gateway();
    let http = reqwest::blocking::Client::new();

    let models: Value = http
        .get(format!("{}/v1/models", gw.base))
        .send()
        .unwrap()
        .json()
        .unwrap();
    let ids: Vec<&str> = models["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert_eq!(ids, vec!["alpha-test-1", "beta-test-2"]);

    let resp: Value = http
        .post(format!("{}/v1/chat/completions", gw.base))
        .json(&json!({
            "model": "beta-test-2",
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(resp["choices"][0]["message"]["content"], "你好");
    assert_eq!(resp["choices"][0]["finish_reason"], "stop");

    // Omitting `model` resolves to the first upstream model, and the response
    // echoes that slug instead of the synthetic default constant.
    let omitted: Value = http
        .post(format!("{}/v1/chat/completions", gw.base))
        .json(&json!({"messages": [{"role": "user", "content": "hi"}]}))
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(omitted["model"], "alpha-test-1");

    let chats = gw.chats.lock().unwrap();
    assert_eq!(chats[0]["model"], "up-b");
    assert_eq!(chats[1]["model"], "up-a");
    assert!(chats[0]["content"].as_str().unwrap().contains("hi"));
}

#[test]
fn stream_and_turn_options() {
    let gw = start_gateway();
    let http = reqwest::blocking::Client::new();

    let body = http
        .post(format!("{}/v1/chat/completions", gw.base))
        .json(&json!({
            "model": "alpha-test-1",
            "stream": true,
            "thinking": true,
            "mode": "task",
            "skill_ids": ["skill-1"],
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .unwrap()
        .text()
        .unwrap();
    assert!(body.contains("你好"), "{body}");
    assert!(body.contains("\"model\": \"alpha-test-1\""), "{body}");
    assert!(body.trim_end().ends_with("[DONE]"), "{body}");

    let chats = gw.chats.lock().unwrap();
    assert_eq!(chats[0]["thinking"], true);
    assert_eq!(chats[0]["mode"], "task");
    assert_eq!(chats[0]["skillIds"][0], "skill-1");
}

#[test]
fn tool_protocol_round_trip() {
    let gw = start_gateway();
    let http = reqwest::blocking::Client::new();

    let resp: Value = http
        .post(format!("{}/v1/chat/completions", gw.base))
        .json(&json!({
            "model": "alpha-test-1",
            "messages": [{"role": "user", "content": "TOOLCASE please run date"}],
            "tools": [{
                "type": "function",
                "function": {
                    "name": "shell",
                    "description": "run a shell command",
                    "parameters": {
                        "type": "object",
                        "properties": {"command": {"type": "string"}},
                        "required": ["command"]
                    }
                }
            }]
        }))
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(resp["choices"][0]["finish_reason"], "tool_calls", "{resp}");
    assert_eq!(
        resp["choices"][0]["message"]["tool_calls"][0]["function"]["name"],
        "shell"
    );
}

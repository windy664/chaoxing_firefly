use serde::Deserialize;
use serde_json::Value;

use crate::error::ApiError;

#[derive(Debug, Clone, Deserialize)]
pub struct ChatMessage {
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub content: Option<Value>,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Extra {
    /// Upstream-specific: force the thinking tier on or off.
    #[serde(default)]
    pub thinking: Option<bool>,
    /// `chat` (default) or `task` (skill / tool pipeline).
    #[serde(default)]
    pub mode: Option<String>,
    /// Upstream skill ids, only meaningful with `mode: "task"`.
    #[serde(default)]
    pub skill_ids: Option<Vec<String>>,
    /// Reuse a previously created upstream session id.
    #[serde(default)]
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct StreamOptions {
    #[serde(default)]
    pub include_usage: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ChatRequest {
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub messages: Vec<ChatMessage>,
    #[serde(default)]
    pub stream: bool,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub stream_options: Option<StreamOptions>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CompletionRequest {
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub prompt: Option<Value>,
    #[serde(default)]
    pub stream: bool,
    #[serde(flatten)]
    pub extra: Extra,
}

impl CompletionRequest {
    pub fn as_chat(&self) -> ChatRequest {
        let text = self
            .prompt
            .as_ref()
            .map(text_of)
            .transpose()
            .unwrap_or_default()
            .unwrap_or_default();
        ChatRequest {
            model: self.model.clone(),
            messages: vec![ChatMessage {
                role: "user".into(),
                content: Some(Value::String(text)),
                name: None,
            }],
            stream: self.stream,
            reasoning_effort: None,
            stream_options: None,
            extra: self.extra.clone(),
        }
    }
}

/// Extract plain text from an OpenAI message content value.
pub fn text_of(value: &Value) -> Result<String, ApiError> {
    match value {
        Value::Null => Ok(String::new()),
        Value::String(s) => Ok(s.clone()),
        Value::Array(parts) => {
            let mut out = String::new();
            for part in parts {
                match part {
                    Value::String(s) => out.push_str(s),
                    Value::Object(map) => {
                        let kind = map.get("type").and_then(Value::as_str).unwrap_or("");
                        if kind == "image_url" || kind == "input_image" || kind == "image" {
                            return Err(ApiError::bad_request(
                                "image inputs are not supported by this gateway",
                            ));
                        }
                        if let Some(text) = map.get("text").and_then(Value::as_str) {
                            out.push_str(text);
                        }
                    }
                    _ => {}
                }
            }
            Ok(out)
        }
        Value::Object(map) => Ok(map
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()),
        _ => Err(ApiError::bad_request("unsupported message content")),
    }
}

pub struct BuiltPrompt {
    pub prompt: String,
    /// True when earlier turns were flattened into the prompt.
    pub with_history: bool,
}

/// Convert the client's message list into the single `content` string the
/// upstream endpoint accepts. Stateless clients resend the full history, so it
/// is flattened; when an upstream session id is reused only the last user turn
/// is sent and the server-side history does the work.
pub fn build_prompt(
    messages: &[ChatMessage],
    reuse_session: bool,
) -> Result<BuiltPrompt, ApiError> {
    if messages.is_empty() {
        return Err(ApiError::bad_request("messages must not be empty"));
    }
    let last_user = messages
        .iter()
        .rposition(|m| m.role == "user")
        .or_else(|| {
            messages
                .iter()
                .rposition(|m| m.content.is_some() && m.role != "assistant")
        })
        .ok_or_else(|| ApiError::bad_request("messages must contain a user turn"))?;

    let final_text = messages[last_user]
        .content
        .as_ref()
        .map(text_of)
        .transpose()?
        .unwrap_or_default();
    if final_text.trim().is_empty() {
        return Err(ApiError::bad_request("the last user message is empty"));
    }

    let system_text = messages
        .iter()
        .take(last_user)
        .filter(|m| m.role == "system" || m.role == "developer")
        .filter_map(|m| m.content.as_ref())
        .map(text_of)
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .filter(|s| !s.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");

    if reuse_session {
        // The upstream session already holds the earlier turns (including any
        // system instruction), so resending them would duplicate context.
        return Ok(BuiltPrompt {
            prompt: final_text,
            with_history: false,
        });
    }

    let mut history = Vec::new();
    for message in &messages[..last_user] {
        if message.role == "system" || message.role == "developer" {
            continue;
        }
        let Some(content) = message.content.as_ref() else {
            continue;
        };
        let text = text_of(content)?;
        if text.trim().is_empty() {
            continue;
        }
        let label = match message.role.as_str() {
            "assistant" => "assistant",
            "tool" => "tool",
            _ => "user",
        };
        history.push(format!("### {label}\n{text}"));
    }

    if history.is_empty() {
        let prompt = if system_text.is_empty() {
            final_text
        } else {
            format!("{system_text}\n\n{final_text}")
        };
        return Ok(BuiltPrompt {
            prompt,
            with_history: false,
        });
    }

    let mut prompt = String::new();
    if !system_text.is_empty() {
        prompt.push_str(&system_text);
        prompt.push_str("\n\n");
    }
    prompt.push_str("以下是此前的对话，请结合上下文回答最后一条用户消息。\n\n");
    prompt.push_str(&history.join("\n\n"));
    prompt.push_str("\n\n### user\n");
    prompt.push_str(&final_text);
    Ok(BuiltPrompt {
        prompt,
        with_history: true,
    })
}

pub fn wants_thinking(req: &ChatRequest) -> bool {
    if let Some(v) = req.extra.thinking {
        return v;
    }
    match req.reasoning_effort.as_deref() {
        Some("none") | Some("minimal") | Some("") | None => false,
        Some(_) => true,
    }
}

pub fn resolve_mode(req: &ChatRequest) -> String {
    let mode = req.extra.mode.as_deref().unwrap_or("chat");
    if mode == "task" || req.extra.skill_ids.as_ref().is_some_and(|v| !v.is_empty()) {
        "task".to_string()
    } else {
        "chat".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn msg(role: &str, text: &str) -> ChatMessage {
        ChatMessage {
            role: role.into(),
            content: Some(json!(text)),
            name: None,
        }
    }

    #[test]
    fn extracts_text_parts_and_rejects_images() {
        let value = json!([
            {"type": "text", "text": "hello "},
            {"type": "text", "text": "world"}
        ]);
        assert_eq!(text_of(&value).unwrap(), "hello world");
        let image = json!([{"type": "image_url", "image_url": {"url": "x"}}]);
        assert!(text_of(&image).is_err());
    }

    #[test]
    fn single_turn_stays_plain() {
        let built = build_prompt(&[msg("user", "hi")], false).unwrap();
        assert_eq!(built.prompt, "hi");
        assert!(!built.with_history);
    }

    #[test]
    fn history_is_flattened_for_stateless_clients() {
        let built = build_prompt(
            &[
                msg("system", "be brief"),
                msg("user", "what is 42?"),
                msg("assistant", "the answer"),
                msg("user", "repeat it"),
            ],
            false,
        )
        .unwrap();
        assert!(built.with_history);
        assert!(built.prompt.contains("be brief"));
        assert!(built.prompt.contains("### assistant\nthe answer"));
        assert!(built.prompt.ends_with("### user\nrepeat it"));
    }

    #[test]
    fn reused_session_sends_only_last_turn() {
        let built = build_prompt(
            &[
                msg("user", "first"),
                msg("assistant", "ok"),
                msg("user", "second"),
            ],
            true,
        )
        .unwrap();
        assert_eq!(built.prompt, "second");
        assert!(!built.with_history);
    }

    #[test]
    fn thinking_tier_follows_effort_or_explicit_flag() {
        let mut req: ChatRequest =
            serde_json::from_value(json!({"messages": [], "reasoning_effort": "high"})).unwrap();
        assert!(wants_thinking(&req));
        req.reasoning_effort = Some("none".into());
        assert!(!wants_thinking(&req));
        req.extra.thinking = Some(true);
        assert!(wants_thinking(&req));
    }
}

use serde_json::Value;

/// Incremental decoder for `text/event-stream` payloads.
#[derive(Default)]
pub struct SseDecoder {
    buf: Vec<u8>,
    data_lines: Vec<String>,
}

impl SseDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some(pos) = self.buf.iter().position(|b| *b == b'\n') {
            let line_bytes: Vec<u8> = self.buf.drain(..=pos).collect();
            let mut line = String::from_utf8_lossy(&line_bytes).into_owned();
            while line.ends_with('\n') || line.ends_with('\r') {
                line.pop();
            }
            if line.is_empty() {
                if !self.data_lines.is_empty() {
                    out.push(self.data_lines.join("\n"));
                    self.data_lines.clear();
                }
                continue;
            }
            if line.starts_with(':') {
                continue;
            }
            if let Some(rest) = line.strip_prefix("data:") {
                self.data_lines
                    .push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
            }
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatEvent {
    Delta(String),
    Reasoning(String),
    Done {
        content: Option<String>,
        reasoning: Option<String>,
    },
    Error(String),
    Ignored,
}

pub fn parse_chat_event(payload: &str) -> ChatEvent {
    let Ok(value) = serde_json::from_str::<Value>(payload) else {
        return ChatEvent::Ignored;
    };
    let kind = value
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match kind {
        "delta" => {
            let content = value
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if content.is_empty() {
                let reasoning = value
                    .get("reasoning_content")
                    .or_else(|| value.get("reasoning"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if !reasoning.is_empty() {
                    return ChatEvent::Reasoning(reasoning.to_string());
                }
            }
            ChatEvent::Delta(content.to_string())
        }
        "reasoning" | "reasoning_delta" | "think" => {
            let text = value
                .get("content")
                .or_else(|| value.get("reasoning_content"))
                .or_else(|| value.get("reasoning"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            ChatEvent::Reasoning(text.to_string())
        }
        "done" => ChatEvent::Done {
            content: value
                .get("content")
                .and_then(Value::as_str)
                .map(str::to_string)
                .filter(|s| !s.is_empty()),
            reasoning: value
                .get("reasoning")
                .and_then(Value::as_str)
                .map(str::to_string)
                .filter(|s| !s.is_empty()),
        },
        "error" | "failed" => {
            let msg = value
                .get("message")
                .and_then(Value::as_str)
                .or_else(|| value.get("msg").and_then(Value::as_str))
                .unwrap_or("upstream reported an error");
            ChatEvent::Error(msg.to_string())
        }
        _ => ChatEvent::Ignored,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoder_handles_split_chunks_and_crlf() {
        let mut d = SseDecoder::new();
        assert!(d.push(b"data: {\"type\":\"del").is_empty());
        let events = d.push(b"ta\",\"content\":\"hi\"}\r\n\r\n");
        assert_eq!(events, vec![r#"{"type":"delta","content":"hi"}"#]);
    }

    #[test]
    fn parses_delta_done_and_error() {
        assert_eq!(
            parse_chat_event(r#"{"type":"delta","content":"x"}"#),
            ChatEvent::Delta("x".into())
        );
        assert_eq!(
            parse_chat_event(r#"{"type":"done","content":"xy"}"#),
            ChatEvent::Done {
                content: Some("xy".into()),
                reasoning: None
            }
        );
        assert_eq!(
            parse_chat_event(r#"{"type":"error","message":"bad"}"#),
            ChatEvent::Error("bad".into())
        );
    }
}

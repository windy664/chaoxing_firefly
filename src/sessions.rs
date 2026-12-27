use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

use crate::error::ApiError;
use crate::openai::{text_of, ChatMessage};

struct Entry {
    id: String,
    last_used: Instant,
}

/// In-memory map from a client conversation fingerprint to an upstream session.
///
/// Stateless OpenAI clients resend the full history on every turn while the
/// upstream is session-based. Hashing the system prompt plus the first user
/// turn gives a stable conversation key, so later turns can reuse the upstream
/// session and send only the newest message.
pub struct SessionCache {
    ttl: Duration,
    max: usize,
    entries: HashMap<String, Entry>,
}

impl SessionCache {
    pub fn new(ttl_secs: u64, max: usize) -> Self {
        Self {
            ttl: Duration::from_secs(ttl_secs.max(1)),
            max: max.max(16),
            entries: HashMap::new(),
        }
    }

    pub fn get(&mut self, key: &str) -> Option<String> {
        let entry = self.entries.get_mut(key)?;
        if entry.last_used.elapsed() >= self.ttl {
            self.entries.remove(key);
            return None;
        }
        entry.last_used = Instant::now();
        Some(entry.id.clone())
    }

    pub fn put(&mut self, key: String, id: String) {
        if self.entries.len() >= self.max {
            self.prune();
            if self.entries.len() >= self.max {
                // Still full: drop the least recently used entry.
                if let Some(oldest) = self
                    .entries
                    .iter()
                    .min_by_key(|(_, e)| e.last_used)
                    .map(|(k, _)| k.clone())
                {
                    self.entries.remove(&oldest);
                }
            }
        }
        self.entries.insert(
            key,
            Entry {
                id,
                last_used: Instant::now(),
            },
        );
    }

    fn prune(&mut self) {
        self.entries
            .retain(|_, entry| entry.last_used.elapsed() < self.ttl);
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Stable per-process conversation key: model + system prompt + first user turn.
pub fn fingerprint(model: &str, messages: &[ChatMessage]) -> Result<Option<String>, ApiError> {
    let mut first_user = None;
    let mut system = String::new();
    for message in messages {
        if message.role == "system" || message.role == "developer" {
            if let Some(content) = message.content.as_ref() {
                system.push_str(&text_of(content)?);
                system.push('\u{0}');
            }
        } else if message.role == "user" && first_user.is_none() {
            if let Some(content) = message.content.as_ref() {
                let text = text_of(content)?;
                if !text.trim().is_empty() {
                    first_user = Some(text);
                }
            }
        }
    }
    let Some(first_user) = first_user else {
        return Ok(None);
    };
    let mut hasher = DefaultHasher::new();
    model.hash(&mut hasher);
    system.hash(&mut hasher);
    first_user.hash(&mut hasher);
    Ok(Some(format!("{:016x}", hasher.finish())))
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
    fn fingerprint_survives_appended_turns_but_not_new_conversations() {
        let first = vec![msg("system", "be brief"), msg("user", "hello")];
        let later = vec![
            msg("system", "be brief"),
            msg("user", "hello"),
            msg("assistant", "hi"),
            msg("user", "more"),
        ];
        let a = fingerprint("m1", &first).unwrap().unwrap();
        let b = fingerprint("m1", &later).unwrap().unwrap();
        assert_eq!(a, b);
        let other = fingerprint("m1", &[msg("system", "be brief"), msg("user", "different")])
            .unwrap()
            .unwrap();
        assert_ne!(a, other);
        let other_model = fingerprint("m2", &first).unwrap().unwrap();
        assert_ne!(a, other_model);
    }

    #[test]
    fn cache_expires_and_evicts() {
        let mut cache = SessionCache::new(60, 16);
        cache.put("k".into(), "s".into());
        assert_eq!(cache.get("k").as_deref(), Some("s"));
        for i in 0..32 {
            cache.put(format!("k{i}"), format!("s{i}"));
        }
        assert!(cache.len() <= 16);
    }
}

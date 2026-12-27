//! The subset of the upstream error type used by the OpenAI compatibility
//! layer. The firefly adapter reports transport and protocol failures through
//! this enum so the copied server code can render them consistently.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpstreamError {
    Timeout(String),
    AuthExpired(String),
    NotImplemented(String),
    Attribute(String),
    Transport(String),
    Named(String, String),
    HttpStatus(i64, String),
}

impl UpstreamError {
    pub fn py_name(&self) -> &str {
        match self {
            Self::Timeout(_) => "TimeoutError",
            Self::AuthExpired(_) => "RuntimeError",
            Self::NotImplemented(_) => "NotImplementedError",
            Self::Attribute(_) => "AttributeError",
            Self::Transport(_) => "Error",
            Self::HttpStatus(_, _) => "Error",
            Self::Named(name, _) => name,
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::Timeout(m)
            | Self::AuthExpired(m)
            | Self::NotImplemented(m)
            | Self::Attribute(m)
            | Self::Transport(m) => m,
            Self::HttpStatus(_, m) => m,
            Self::Named(_, m) => m,
        }
    }

    pub fn timeout_default() -> Self {
        Self::Timeout("upstream read timeout".to_owned())
    }

    pub fn auth_expired(msg: &str) -> Self {
        Self::AuthExpired(format!("upstream credentials expired (401): {msg}"))
    }

    pub fn not_implemented(what: &str) -> Self {
        Self::NotImplemented(format!("not implemented: {what}"))
    }
}

impl std::fmt::Display for UpstreamError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.py_name(), self.message())
    }
}

impl std::error::Error for UpstreamError {}

use std::path::PathBuf;

/// Runtime configuration. All deployment-specific values come from the
/// environment; nothing identifying is compiled into the binary.
#[derive(Clone, Debug)]
pub struct Config {
    /// Address to listen on, e.g. `127.0.0.1:8404`.
    pub addr: String,
    /// Base URL of the upstream chat service, e.g. `https://host`.
    pub upstream_base: String,
    /// Base URL of the upstream login service (defaults to `upstream_base`).
    pub passport_base: String,
    /// Login account, only needed when no valid cookie cache exists.
    pub phone: Option<String>,
    pub password: Option<String>,
    /// Cookie cache file, written with 0600 permissions.
    pub cookie_file: PathBuf,
    /// Force a specific upstream model instead of the first listed one.
    pub default_model: Option<String>,
    /// If set, clients must send `Authorization: Bearer <key>`.
    pub api_key: Option<String>,
    /// Whole-request timeout for non-streaming upstream calls.
    pub timeout_secs: u64,
    /// How long the upstream model list may be reused.
    pub model_cache_secs: u64,
    /// Idle lifetime of a cached upstream conversation.
    pub session_ttl_secs: u64,
    /// Maximum number of cached upstream conversations.
    pub session_cache_max: usize,
}

impl Config {
    pub fn from_env() -> Result<Self, String> {
        let upstream_base = env_required("LUMEN_UPSTREAM_BASE")?;
        let upstream_base = trim_base(&upstream_base);
        if !(upstream_base.starts_with("http://") || upstream_base.starts_with("https://")) {
            return Err("LUMEN_UPSTREAM_BASE must start with http:// or https://".into());
        }
        let passport_base = std::env::var("LUMEN_PASSPORT_BASE")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(|v| trim_base(&v))
            .unwrap_or_else(|| upstream_base.clone());

        let cookie_file = std::env::var("LUMEN_COOKIE_FILE")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(default_cookie_path);

        Ok(Self {
            addr: env_or("LUMEN_ADDR", "127.0.0.1:8404"),
            upstream_base,
            passport_base,
            phone: env_opt("LUMEN_PHONE"),
            password: env_opt("LUMEN_PASSWORD"),
            cookie_file,
            default_model: env_opt("LUMEN_DEFAULT_MODEL"),
            api_key: env_opt("LUMEN_API_KEY"),
            timeout_secs: env_parse("LUMEN_TIMEOUT_SECS", 180)?,
            model_cache_secs: env_parse("LUMEN_MODEL_CACHE_SECS", 60)?,
            session_ttl_secs: env_parse("LUMEN_SESSION_TTL_SECS", 3600)?,
            session_cache_max: env_parse("LUMEN_SESSION_CACHE_MAX", 512)?,
        })
    }

    pub fn has_credentials(&self) -> bool {
        self.phone.is_some() && self.password.is_some()
    }
}

pub fn trim_base(base: &str) -> String {
    base.trim().trim_end_matches('/').to_string()
}

fn env_opt(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn env_or(name: &str, default: &str) -> String {
    env_opt(name).unwrap_or_else(|| default.to_string())
}

fn env_required(name: &str) -> Result<String, String> {
    env_opt(name).ok_or_else(|| format!("{name} is required"))
}

fn env_parse<T: std::str::FromStr>(name: &str, default: T) -> Result<T, String> {
    match env_opt(name) {
        None => Ok(default),
        Some(v) => v
            .parse()
            .map_err(|_| format!("{name} has an invalid value")),
    }
}

pub fn default_cookie_path() -> PathBuf {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".cache")
        .join("lumen-openai")
        .join("cookies.json")
}

use std::collections::BTreeMap;
use std::path::PathBuf;

/// Configuration for the firefly upstream adapter. All deployment-specific
/// values come from the environment.
#[derive(Clone, Debug)]
pub struct Config {
    pub addr: String,
    pub upstream_base: String,
    pub passport_base: String,
    pub phone: Option<String>,
    pub password: Option<String>,
    pub cookie_file: PathBuf,
    pub api_key: Option<String>,
    pub default_model: Option<String>,
    pub timeout_secs: u64,
    pub model_cache_secs: u64,
    pub workers: usize,
}

impl Config {
    pub fn from_map(env: &BTreeMap<String, String>) -> Result<Self, String> {
        let get = |name: &str| {
            env.get(name)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let upstream_base = get("LUMEN_UPSTREAM_BASE")
            .ok_or_else(|| "LUMEN_UPSTREAM_BASE is required".to_string())?;
        if !(upstream_base.starts_with("http://") || upstream_base.starts_with("https://")) {
            return Err("LUMEN_UPSTREAM_BASE must start with http:// or https://".into());
        }
        let upstream_base = trim_base(&upstream_base);
        let passport_base = get("LUMEN_PASSPORT_BASE")
            .map(|v| trim_base(&v))
            .unwrap_or_else(|| upstream_base.clone());
        let cookie_file = get("LUMEN_COOKIE_FILE")
            .map(PathBuf::from)
            .unwrap_or_else(default_cookie_path);
        let parse = |name: &str, default: u64| -> Result<u64, String> {
            match get(name) {
                None => Ok(default),
                Some(v) => v
                    .parse()
                    .map_err(|_| format!("{name} has an invalid value")),
            }
        };
        Ok(Self {
            addr: get("LUMEN_ADDR").unwrap_or_else(|| "127.0.0.1:8404".to_string()),
            upstream_base,
            passport_base,
            phone: get("LUMEN_PHONE"),
            password: get("LUMEN_PASSWORD"),
            cookie_file,
            api_key: get("LUMEN_API_KEY"),
            default_model: get("LUMEN_DEFAULT_MODEL"),
            timeout_secs: parse("LUMEN_TIMEOUT_SECS", 180)?,
            model_cache_secs: parse("LUMEN_MODEL_CACHE_SECS", 60)?,
            workers: parse("LUMEN_WORKERS", 1)? as usize,
        })
    }

    pub fn has_credentials(&self) -> bool {
        self.phone.is_some() && self.password.is_some()
    }
}

pub fn trim_base(base: &str) -> String {
    base.trim().trim_end_matches('/').to_string()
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

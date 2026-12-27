use std::path::Path;
use std::sync::Mutex;

use aes::Aes128;
use aes::cipher::block_padding::Pkcs7;
use aes::cipher::{BlockEncryptMut, KeyIvInit};
use base64::Engine;
use reqwest::blocking::{Client, Response};
use reqwest::header::{CONTENT_TYPE, COOKIE, SET_COOKIE};
use serde_json::Value;
use url::form_urlencoded;

use super::config::Config;
use crate::gateway::upstreamclient::UpstreamError;
use crate::sys::restrict_file;

type Aes128CbcEnc = cbc::Encryptor<Aes128>;

/// Public client-side key used by the web login form. This is not a secret.
const LOGIN_KEY: &[u8; 16] = b"u2oh6Vu^HWe4_AES";

#[derive(Clone, Debug)]
pub struct Cookie {
    pub name: String,
    pub value: String,
    /// Optional `Domain` attribute, stored without the leading dot.
    pub domain: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Session {
    pub cookies: Vec<Cookie>,
}

impl Session {
    pub fn cookie_header_for(&self, url: &str) -> String {
        let host = url::Url::parse(url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string));
        self.cookies
            .iter()
            .filter(|cookie| match (&cookie.domain, &host) {
                (Some(domain), Some(host)) => {
                    host == domain || host.ends_with(&format!(".{domain}"))
                }
                _ => true,
            })
            .map(|cookie| format!("{}={}", cookie.name, cookie.value))
            .collect::<Vec<_>>()
            .join("; ")
    }
}

pub struct Auth {
    cfg: Config,
    client: Client,
    state: Mutex<Option<Session>>,
}

impl Auth {
    pub fn new(cfg: Config, client: Client) -> Self {
        Self {
            cfg,
            client,
            state: Mutex::new(None),
        }
    }

    pub fn configured(&self) -> bool {
        self.cfg.has_credentials() || self.cfg.cookie_file.exists()
    }

    pub fn cookie_file(&self) -> &Path {
        &self.cfg.cookie_file
    }

    pub fn session(&self) -> Result<Session, UpstreamError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| UpstreamError::Named("Error".into(), "auth lock poisoned".into()))?;
        if let Some(session) = guard.as_ref() {
            return Ok(session.clone());
        }
        let session = self.acquire()?;
        *guard = Some(session.clone());
        Ok(session)
    }

    pub fn refresh(&self) -> Result<Session, UpstreamError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| UpstreamError::Named("Error".into(), "auth lock poisoned".into()))?;
        let session = self.login()?;
        *guard = Some(session.clone());
        Ok(session)
    }

    fn acquire(&self) -> Result<Session, UpstreamError> {
        if let Some(cookies) = self.load_cookies() {
            let candidate = Session { cookies };
            if self.me_ok(&candidate) {
                return Ok(candidate);
            }
        }
        self.login()
    }

    fn login(&self) -> Result<Session, UpstreamError> {
        let (Some(phone), Some(password)) = (self.cfg.phone.as_ref(), self.cfg.password.as_ref())
        else {
            return Err(UpstreamError::AuthExpired(
                "no valid cookie cache and LUMEN_PHONE / LUMEN_PASSWORD are not set".into(),
            ));
        };
        let uname =
            encrypt_form_value(phone).map_err(|e| UpstreamError::Named("Error".into(), e))?;
        let password =
            encrypt_form_value(password).map_err(|e| UpstreamError::Named("Error".into(), e))?;
        let refer =
            form_urlencoded::byte_serialize(self.cfg.upstream_base.as_bytes()).collect::<String>();

        let body = form_urlencoded::Serializer::new(String::new())
            .append_pair("fid", "-1")
            .append_pair("uname", &uname)
            .append_pair("password", &password)
            .append_pair("refer", &refer)
            .append_pair("t", "true")
            .append_pair("forbidotherlogin", "0")
            .append_pair("validate", "")
            .append_pair("doubleFactorLogin", "0")
            .append_pair("independentId", "0")
            .finish();

        let url = format!("{}/fanyalogin", self.cfg.passport_base);
        let resp = self
            .client
            .post(&url)
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .map_err(|e| UpstreamError::Transport(format!("login request failed: {e}")))?;

        let status = resp.status();
        let cookies = collect_cookies(&resp);
        let text = resp.text().unwrap_or_default();
        if !status.is_success() {
            return Err(UpstreamError::HttpStatus(
                status.as_u16() as i64,
                format!("login HTTP {status}: {}", truncate(&text, 200)),
            ));
        }
        let value: Value = serde_json::from_str(&text).map_err(|_| {
            UpstreamError::Attribute(format!("login returned non-JSON (HTTP {status})"))
        })?;
        if value.get("status").and_then(Value::as_bool) != Some(true) {
            let msg = value
                .get("msg2")
                .or_else(|| value.get("msg"))
                .and_then(Value::as_str)
                .unwrap_or("unknown error");
            return Err(UpstreamError::Named(
                "AuthError".into(),
                format!("login rejected: {msg}"),
            ));
        }
        if cookies.is_empty() {
            return Err(UpstreamError::Attribute(
                "login succeeded but no cookies were set".into(),
            ));
        }

        let session = Session { cookies };
        self.save_cookies(&session);
        if !self.me_ok(&session) {
            return Err(UpstreamError::Attribute(
                "login succeeded but the session could not be verified".into(),
            ));
        }
        Ok(session)
    }

    fn me_ok(&self, session: &Session) -> bool {
        let url = format!("{}/api/auth/me", self.cfg.upstream_base);
        let resp = match self
            .client
            .get(&url)
            .header(COOKIE, session.cookie_header_for(&url))
            .send()
        {
            Ok(r) => r,
            Err(_) => return false,
        };
        if !resp.status().is_success() {
            return false;
        }
        resp.json::<Value>()
            .ok()
            .and_then(|v| v.get("data").cloned())
            .map(|d| !d.is_null())
            .unwrap_or(false)
    }

    fn load_cookies(&self) -> Option<Vec<Cookie>> {
        let text = std::fs::read_to_string(&self.cfg.cookie_file).ok()?;
        let rows: Value = serde_json::from_str(&text).ok()?;
        let mut cookies = Vec::new();
        for row in rows.as_array()? {
            let name = row.get("name")?.as_str()?.to_string();
            let value = row.get("value")?.as_str()?.to_string();
            let domain = row
                .get("domain")
                .and_then(Value::as_str)
                .map(|d| d.trim().trim_start_matches('.').to_string())
                .filter(|d| !d.is_empty());
            if !name.is_empty() {
                cookies.push(Cookie {
                    name,
                    value,
                    domain,
                });
            }
        }
        if cookies.is_empty() {
            None
        } else {
            Some(cookies)
        }
    }

    fn save_cookies(&self, session: &Session) {
        let rows: Vec<Value> = session
            .cookies
            .iter()
            .map(|c| {
                let mut row = serde_json::json!({ "name": c.name, "value": c.value });
                if let Some(domain) = c.domain.as_ref() {
                    row["domain"] = Value::String(domain.clone());
                }
                row
            })
            .collect();
        let data = serde_json::to_string(&rows).unwrap_or_else(|_| "[]".into());
        if let Some(parent) = self.cfg.cookie_file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if std::fs::write(&self.cfg.cookie_file, data.as_bytes()).is_ok() {
            restrict_file(&self.cfg.cookie_file.to_string_lossy());
        }
    }
}

pub fn collect_cookies(resp: &Response) -> Vec<Cookie> {
    let mut out: Vec<Cookie> = Vec::new();
    for value in resp.headers().get_all(SET_COOKIE) {
        let Ok(text) = value.to_str() else { continue };
        let mut parts = text.split(';');
        let Some((name, val)) = parts.next().and_then(|pair| pair.split_once('=')) else {
            continue;
        };
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        let domain = parts.find_map(|attr| {
            let (key, value) = attr.split_once('=')?;
            if key.trim().eq_ignore_ascii_case("domain") {
                Some(value.trim().trim_start_matches('.').to_string())
            } else {
                None
            }
        });
        let cookie = Cookie {
            name: name.to_string(),
            value: val.trim().to_string(),
            domain,
        };
        if let Some(slot) = out
            .iter_mut()
            .find(|c| c.name == cookie.name && c.domain == cookie.domain)
        {
            *slot = cookie;
        } else {
            out.push(cookie);
        }
    }
    out
}

pub fn encrypt_form_value(value: &str) -> Result<String, String> {
    let cipher = Aes128CbcEnc::new_from_slices(LOGIN_KEY, LOGIN_KEY)
        .map_err(|_| "invalid login cipher parameters".to_string())?;
    let encrypted = cipher.encrypt_padded_vec_mut::<Pkcs7>(value.as_bytes());
    Ok(base64::engine::general_purpose::STANDARD.encode(encrypted))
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
    fn login_encryption_matches_web_client() {
        assert_eq!(
            encrypt_form_value("unit-test-value").unwrap(),
            "8198rB/t2OO69P6hLsAz9w=="
        );
        assert_eq!(
            encrypt_form_value("hello world").unwrap(),
            "NyWYVYaDA4efb1dVM3E3wg=="
        );
    }

    #[test]
    fn cookies_are_filtered_by_domain() {
        let session = Session {
            cookies: vec![
                Cookie {
                    name: "a".into(),
                    value: "1".into(),
                    domain: Some("example.test".into()),
                },
                Cookie {
                    name: "b".into(),
                    value: "2".into(),
                    domain: None,
                },
            ],
        };
        assert_eq!(
            session.cookie_header_for("https://api.example.test/v1"),
            "a=1; b=2"
        );
        assert_eq!(session.cookie_header_for("https://other.test/"), "b=2");
    }
}

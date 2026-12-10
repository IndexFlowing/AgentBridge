// src/oauth/storage.rs
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Serialize, Deserialize)]
pub struct RegisteredClient {
    pub client_id: String,
    pub client_secret: Option<String>,
    pub client_name: String,
    pub redirect_uris: Vec<String>,
    pub token_endpoint_auth_method: String,
}

impl RegisteredClient {
    pub fn redirect_allowed(&self, uri: &str) -> bool {
        if self.redirect_uris.is_empty() {
            return is_allowed_redirect(uri);
        }
        self.redirect_uris.iter().any(|u| {
            u == uri
                || u.trim_end_matches('/') == uri.trim_end_matches('/')
                || wildcard_redirect_matches(u, uri)
                || loopback_redirect_matches(u, uri)
        })
    }
}

fn wildcard_redirect_matches(registered: &str, requested: &str) -> bool {
    if let Some(prefix) = registered.strip_suffix('*') {
        is_allowed_redirect(requested) && requested.starts_with(prefix)
    } else {
        false
    }
}

/// RFC 8252 §7.3: 本机回环回调允许动态端口（如 Gemini CLI 每次使用随机 localhost 端口）
fn loopback_redirect_matches(registered: &str, requested: &str) -> bool {
    fn split_loopback(uri: &str) -> Option<(&str, &str)> {
        let rest = uri.strip_prefix("http://")?;
        let (authority, path) = match rest.find(['/', '?', '#']) {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, ""),
        };
        let host = if authority.starts_with('[') {
            let end = authority.find(']')?;
            &authority[..=end]
        } else {
            authority.split(':').next()?
        };
        if matches!(host, "localhost" | "127.0.0.1" | "[::1]") {
            Some((host, path.trim_end_matches('/')))
        } else {
            None
        }
    }

    match (split_loopback(registered), split_loopback(requested)) {
        (Some((h1, p1)), Some((h2, p2))) => h1 == h2 && p1 == p2,
        _ => false,
    }
}

#[derive(Clone)]
pub struct PendingAuth {
    pub client_id: String,
    pub redirect_uri: String,
    pub state: Option<String>,
    pub code_challenge: String,
    pub scope: String,
    pub resource: Option<String>,
    pub expires_at: u64, // UNIX timestamp in seconds
}

#[derive(Clone)]
pub struct AuthCode {
    pub client_id: String,
    pub redirect_uri: String,
    pub code_challenge: String,
    pub scope: String,
    pub resource: Option<String>,
    pub expires_at: u64, // UNIX timestamp in seconds
}

#[derive(Clone, Serialize, Deserialize)]
pub struct IssuedToken {
    pub client_id: String,
    pub scope: String,
    pub expires_at: u64, // UNIX timestamp in seconds
}

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn is_allowed_redirect(uri: &str) -> bool {
    if uri.contains(['<', '>', ' ', '\n', '\r', '\\']) {
        return false;
    }
    if let Some(rest) = uri.strip_prefix("https://") {
        return !rest.is_empty();
    }
    if let Some(rest) = uri.strip_prefix("http://") {
        let host = rest.split(['/', '?', '#']).next().unwrap_or("");
        let host = host.rsplit('@').next().unwrap_or(host);
        if let Some(inner) = host.strip_prefix('[') {
            return inner.split(']').next().unwrap_or("") == "::1";
        }
        let hostname = host.split(':').next().unwrap_or(host);
        return matches!(hostname, "127.0.0.1" | "localhost");
    }
    false
}
//! 정적 admin 토큰 Bearer 인증(SHA-256 상수 시간 비교 + 파일 핫 리로드).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use arc_swap::ArcSwap;
use axum::{
    extract::{Request, State},
    middleware::Next,
    response::Response,
};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use sha2::{Digest, Sha256};

use crate::error::AdminError;

pub fn hash_secret(secret: &str) -> String {
    Sha256::digest(secret.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn parse_digest(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("token_sha256 must be a 64-character hex SHA-256 digest".into());
    }
    Ok(trimmed)
}

pub struct TokenVerifier {
    digest: ArcSwap<String>,
}

impl TokenVerifier {
    pub fn from_digest(sha256_hex: &str) -> Result<Self, String> {
        Ok(Self {
            digest: ArcSwap::from_pointee(parse_digest(sha256_hex)?),
        })
    }

    pub fn from_file(path: &Path) -> Result<Self, String> {
        let s = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::from_digest(&s)
    }

    pub fn reload_from(&self, path: &Path) -> Result<(), String> {
        let s = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let d = parse_digest(&s)?;
        self.digest.store(Arc::new(d));
        Ok(())
    }

    pub fn verify(&self, bearer_token: &str) -> bool {
        if bearer_token.is_empty() {
            return false;
        }
        let expected = self.digest.load();
        ct_eq(&hash_secret(bearer_token), expected.as_str())
    }
}

pub fn watch_token_file(path: &Path, verifier: Arc<TokenVerifier>) -> notify::Result<RecommendedWatcher> {
    let dir: PathBuf = path
        .parent()
        .map(Path::to_path_buf)
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(".".into());
    let file_path = path.to_path_buf();
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if res.is_ok() {
            let _ = tx.send(());
        }
    })?;
    watcher.watch(&dir, RecursiveMode::NonRecursive)?;
    std::thread::spawn(move || {
        while rx.recv().is_ok() {
            while rx.recv_timeout(Duration::from_millis(50)).is_ok() {}
            if let Err(e) = verifier.reload_from(&file_path) {
                tracing::warn!(error = %e, "admin token reload rejected; keeping previous digest");
            }
        }
    });
    Ok(watcher)
}

pub async fn require_bearer(
    State(verifier): State<Arc<TokenVerifier>>,
    req: Request,
    next: Next,
) -> Result<Response, AdminError> {
    let token = req
        .headers()
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| {
            let (scheme, rest) = s.split_once(' ')?;
            scheme.eq_ignore_ascii_case("bearer").then_some(rest.trim())
        })
        .ok_or_else(|| AdminError::Unauthorized("missing Bearer token".into()))?;
    if !verifier.verify(token) {
        return Err(AdminError::Unauthorized("invalid Bearer token".into()));
    }
    Ok(next.run(req).await)
}

//! 콘솔 정적 파일 서빙 및 SPA `index.html` 폴백.

use std::path::{Component, Path, PathBuf};

use axum::{
    extract::{Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};

fn mime_for(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        _ => "application/octet-stream",
    }
}

fn safe_join(root: &Path, req_path: &str) -> Option<PathBuf> {
    let rel = req_path.trim_start_matches('/');
    let mut out = root.to_path_buf();
    for comp in Path::new(rel).components() {
        match comp {
            Component::Normal(p) => out.push(p),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(out)
}

pub async fn serve_spa(State(static_dir): State<Option<PathBuf>>, req: Request) -> Response {
    let uri_path = req.uri().path();
    if uri_path.starts_with("/api/") {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(root) = static_dir else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let candidate = if uri_path == "/" || uri_path.is_empty() {
        Some(root.join("index.html"))
    } else {
        safe_join(&root, uri_path)
    };
    let Some(target) = candidate else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if let Ok(bytes) = tokio::fs::read(&target).await
        && target.is_file()
    {
        return ([(header::CONTENT_TYPE, mime_for(&target))], bytes).into_response();
    }
    // 확장자가 없는 경로는 SPA 라우트로 보고 index.html을 돌려준다.
    if Path::new(uri_path).extension().is_none()
        && let Ok(index) = tokio::fs::read(root.join("index.html")).await
    {
        return ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], index).into_response();
    }
    StatusCode::NOT_FOUND.into_response()
}

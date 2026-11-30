//! The Leptos admin UI, embedded from `crates/vexil-ui/dist` and served with an SPA fallback.

use axum::body::Body;
use axum::http::{HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "../vexil-ui/dist"]
// Trunk deletes `dist` while it rebuilds; never fail the server build on that.
#[allow_missing = true]
struct Assets;

const PLACEHOLDER: &str = "<!doctype html><html><head><meta charset=\"utf-8\"><title>Vexil</title></head>\
<body style=\"font-family:system-ui;background:#0e0e0d;color:#f2f1ec;padding:48px\">\
<h1>Vexil</h1><p>The admin UI was not built into this binary. Build it with \
<code>trunk build --release</code> in <code>crates/vexil-ui</code> and rebuild, or use the API at \
<a style=\"color:#ff5a1f\" href=\"/admin/docs\">/admin/docs</a>.</p></body></html>";

fn asset(path: &str) -> Option<Response> {
    let file = Assets::get(path)?;
    let mime = file.metadata.mimetype();
    let mut res = Response::new(Body::from(file.data.into_owned()));
    let h = res.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(mime).unwrap_or(HeaderValue::from_static("application/octet-stream")),
    );
    // Trunk hashes asset names; index.html must always be revalidated.
    let cache = if path == "index.html" {
        "no-cache"
    } else {
        "public, max-age=31536000, immutable"
    };
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    Some(res)
}

fn index() -> Response {
    let mut res = asset("index.html").unwrap_or_else(|| {
        let mut r = Response::new(Body::from(PLACEHOLDER));
        r.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        );
        r
    });
    let h = res.headers_mut();
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    res
}

/// Fallback handler of the admin listener: static assets, else `index.html` for client-side
/// routes. Unknown `/admin/...` paths stay API 404s.
pub async fn serve(uri: Uri) -> Response {
    let path = uri.path();
    if path.starts_with("/admin/") || path == "/admin" {
        let mut r = (
            StatusCode::NOT_FOUND,
            axum::Json(serde_json::json!({
                "type": "https://vexil.dev/problems/not-found",
                "title": "Not found",
                "status": 404,
            })),
        )
            .into_response();
        r.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/problem+json"),
        );
        return r;
    }
    let rel = path.trim_start_matches('/');
    if !rel.is_empty()
        && let Some(r) = asset(rel)
    {
        return r;
    }
    // Missing files with an extension are real 404s (avoid serving HTML as JS/CSS).
    if rel
        .rsplit('/')
        .next()
        .is_some_and(|last| last.contains('.'))
    {
        return (StatusCode::NOT_FOUND, "Not found").into_response();
    }
    index()
}

/// A UI-disabled fallback.
pub async fn disabled(uri: Uri) -> Response {
    let _ = uri;
    (StatusCode::NOT_FOUND, "Not found").into_response()
}

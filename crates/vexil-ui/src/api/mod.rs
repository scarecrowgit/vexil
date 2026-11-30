//! Admin API client. Every request goes to `/admin/api/v1` on the same origin, with the session
//! cookie, `X-Vexil-CSRF` on unsafe methods, and `If-Match` when the caller passes a version.
//! Problems (`application/problem+json`, RFC 9457) are mapped to [`ApiError`].
//!
//! With the `mock` feature the same calls are answered in-browser by [`mock`], so every screen
//! can be developed and screenshotted without a backend.

#[cfg(feature = "mock")]
pub mod mock;
pub mod types;

use serde::de::DeserializeOwned;
use serde_json::Value;

#[cfg_attr(feature = "mock", allow(dead_code))]
pub const BASE: &str = "/admin/api/v1";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Put,
    Patch,
    Delete,
}

impl Method {
    #[allow(dead_code)]
    pub fn as_str(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Put => "PUT",
            Method::Patch => "PATCH",
            Method::Delete => "DELETE",
        }
    }
}

/// A successful response.
#[derive(Clone, Debug)]
#[allow(dead_code)] // status and etag are part of the client surface; pages use body and audit_group today
pub struct Resp {
    pub status: u16,
    pub body: Value,
    /// Value of `ETag` with quotes removed (the object version).
    pub etag: Option<String>,
    /// `Vexil-Audit-Group`: the transaction id of the write, used by Undo.
    pub audit_group: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ApiError {
    Unauthenticated,
    TotpRequired,
    Forbidden {
        permission: Option<String>,
        detail: String,
    },
    NotFound,
    VersionMismatch {
        current: Option<Value>,
        detail: String,
    },
    ApprovalRequired {
        detail: String,
    },
    Conflict {
        detail: String,
    },
    CommentRequired,
    Invalid {
        detail: String,
        errors: Vec<(String, String)>,
    },
    RateLimited {
        detail: String,
    },
    Server {
        status: u16,
        detail: String,
    },
    Network(String),
}

impl ApiError {
    /// One line for a toast.
    pub fn message(&self) -> String {
        match self {
            ApiError::Unauthenticated => "Your session has ended. Sign in again.".into(),
            ApiError::TotpRequired => "Enter the code from your authenticator app.".into(),
            ApiError::Forbidden { permission, detail } => match permission {
                Some(p) => format!("Not allowed: needs {p}."),
                None => non_empty(detail, "Not allowed."),
            },
            ApiError::NotFound => "Not found.".into(),
            ApiError::VersionMismatch { detail, .. } => non_empty(
                detail,
                "Someone changed this in the meantime. Your change was not applied.",
            ),
            ApiError::ApprovalRequired { detail } => non_empty(
                detail,
                "This environment needs approval: open a change request.",
            ),
            ApiError::Conflict { detail } => non_empty(detail, "Conflict."),
            ApiError::CommentRequired => "A comment is required in protected environments.".into(),
            ApiError::Invalid { detail, errors } => {
                if let Some((path, msg)) = errors.first() {
                    if path.is_empty() {
                        msg.clone()
                    } else {
                        format!("{path}: {msg}")
                    }
                } else {
                    non_empty(detail, "Invalid input.")
                }
            }
            ApiError::RateLimited { detail } => {
                non_empty(detail, "Too many requests. Try again shortly.")
            }
            ApiError::Server { status, detail } => format!("Server error {status}. {detail}"),
            ApiError::Network(e) => format!("Network error: {e}"),
        }
    }
}

fn non_empty(s: &str, fallback: &str) -> String {
    if s.is_empty() {
        fallback.to_string()
    } else {
        s.to_string()
    }
}

/// Map a problem body to an error.
pub fn problem_to_error(status: u16, body: &Value) -> ApiError {
    let ty = body.get("type").and_then(Value::as_str).unwrap_or_default();
    let slug = ty.rsplit('/').next().unwrap_or_default();
    let detail = body
        .get("detail")
        .or_else(|| body.get("title"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    match status {
        401 if slug == "totp-required" => ApiError::TotpRequired,
        401 => ApiError::Unauthenticated,
        403 => ApiError::Forbidden {
            permission: body
                .get("permission")
                .and_then(Value::as_str)
                .map(str::to_string),
            detail,
        },
        404 => ApiError::NotFound,
        409 if slug.contains("approval") => ApiError::ApprovalRequired { detail },
        409 => ApiError::Conflict { detail },
        412 => ApiError::VersionMismatch {
            current: body.get("current").cloned(),
            detail,
        },
        422 if slug == "comment-required" => ApiError::CommentRequired,
        400 | 413 | 422 | 428 => ApiError::Invalid {
            detail,
            errors: body
                .get("errors")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .map(|e| {
                            (
                                e.get("path")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_string(),
                                e.get("message")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_string(),
                            )
                        })
                        .collect()
                })
                .unwrap_or_default(),
        },
        429 => ApiError::RateLimited { detail },
        _ => ApiError::Server { status, detail },
    }
}

/// Low-level call. `path` is relative to [`BASE`] and may carry a query string.
pub async fn call(
    method: Method,
    path: &str,
    body: Option<Value>,
    if_match: Option<i64>,
) -> Result<Resp, ApiError> {
    #[cfg(feature = "mock")]
    {
        mock::handle(method, path, body, if_match).await
    }
    #[cfg(not(feature = "mock"))]
    {
        http(method, path, body, if_match).await
    }
}

#[cfg(not(feature = "mock"))]
async fn http(
    method: Method,
    path: &str,
    body: Option<Value>,
    if_match: Option<i64>,
) -> Result<Resp, ApiError> {
    use gloo_net::http::{Request, RequestBuilder};
    let url = format!("{BASE}{path}");
    let mut rb: RequestBuilder = match method {
        Method::Get => Request::get(&url),
        Method::Post => Request::post(&url),
        Method::Put => Request::put(&url),
        Method::Patch => Request::patch(&url),
        Method::Delete => Request::delete(&url),
    };
    rb = rb.header("Accept", "application/json, application/problem+json");
    if method != Method::Get
        && let Some(csrf) = crate::util::cookie("vexil_csrf")
    {
        rb = rb.header("X-Vexil-CSRF", &csrf);
    }
    if let Some(v) = if_match {
        rb = rb.header("If-Match", &format!("\"{v}\""));
    }
    let req = match body {
        Some(b) => rb.json(&b).map_err(|e| ApiError::Network(e.to_string()))?,
        None => rb.build().map_err(|e| ApiError::Network(e.to_string()))?,
    };
    let res = req
        .send()
        .await
        .map_err(|e| ApiError::Network(e.to_string()))?;
    let status = res.status();
    let etag = res.headers().get("etag").map(|s| {
        s.trim_matches(|c| c == '"' || c == 'W' || c == '/')
            .to_string()
    });
    let audit_group = res.headers().get("vexil-audit-group");
    let text = res.text().await.unwrap_or_default();
    let body: Value = if text.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&text).unwrap_or(Value::String(text))
    };
    if (200..300).contains(&status) || status == 304 {
        Ok(Resp {
            status,
            body,
            etag,
            audit_group,
        })
    } else {
        Err(problem_to_error(status, &body))
    }
}

fn decode<T: DeserializeOwned>(r: Resp) -> Result<T, ApiError> {
    serde_json::from_value(r.body)
        .map_err(|e| ApiError::Network(format!("unexpected response: {e}")))
}

pub async fn get<T: DeserializeOwned>(path: &str) -> Result<T, ApiError> {
    decode(call(Method::Get, path, None, None).await?)
}

pub async fn send<T: DeserializeOwned>(
    method: Method,
    path: &str,
    body: Value,
    if_match: Option<i64>,
) -> Result<(T, Resp), ApiError> {
    let r = call(method, path, Some(body), if_match).await?;
    let t = serde_json::from_value(r.body.clone())
        .map_err(|e| ApiError::Network(format!("unexpected response: {e}")))?;
    Ok((t, r))
}

/// A write whose response body the caller does not need.
pub async fn write(
    method: Method,
    path: &str,
    body: Option<Value>,
    if_match: Option<i64>,
) -> Result<Resp, ApiError> {
    call(method, path, body, if_match).await
}

/// Percent-encode one path segment or query value.
pub fn enc(s: &str) -> String {
    js_sys::encode_uri_component(s)
        .as_string()
        .unwrap_or_default()
}

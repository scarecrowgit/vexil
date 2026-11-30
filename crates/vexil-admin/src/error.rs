//! RFC 9457 `application/problem+json` errors (05 §2).

use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};

pub const PROBLEM_BASE: &str = "https://vexil.dev/problems/";

/// One API error (boxed, so `Result<T, ApiError>` stays small). Fields via `Deref` to [`Problem`].
#[derive(Debug, Clone)]
pub struct ApiError(Box<Problem>);

/// The problem fields. `kind` is the stable problem `type` slug.
#[derive(Debug, Clone)]
pub struct Problem {
    pub status: StatusCode,
    pub kind: &'static str,
    pub title: &'static str,
    pub detail: String,
    pub extra: Map<String, Value>,
    pub retry_after: Option<u64>,
}

pub type ApiResult<T> = Result<T, ApiError>;

impl std::ops::Deref for ApiError {
    type Target = Problem;
    fn deref(&self) -> &Problem {
        &self.0
    }
}

impl ApiError {
    pub fn new(
        status: StatusCode,
        kind: &'static str,
        title: &'static str,
        detail: impl Into<String>,
    ) -> Self {
        Self(Box::new(Problem {
            status,
            kind,
            title,
            detail: detail.into(),
            extra: Map::new(),
            retry_after: None,
        }))
    }

    pub fn with(mut self, key: &str, value: impl Into<Value>) -> Self {
        self.0.extra.insert(key.to_owned(), value.into());
        self
    }

    pub fn unauthenticated(detail: impl Into<String>) -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "unauthenticated",
            "Unauthenticated",
            detail,
        )
    }
    pub fn totp_required(challenge: &str) -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "totp-required",
            "Second factor required",
            "enter a TOTP or recovery code",
        )
        .with("challenge", challenge)
    }
    pub fn forbidden(permission: &str, scope: impl Into<String>) -> Self {
        let scope = scope.into();
        Self::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Forbidden",
            format!("missing permission {permission} on {scope}"),
        )
        .with("permission", permission)
        .with("scope", scope)
    }
    pub fn forbidden_msg(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, "forbidden", "Forbidden", detail)
    }
    pub fn not_found(what: impl Into<String>) -> Self {
        Self::new(
            StatusCode::NOT_FOUND,
            "not-found",
            "Not found",
            format!("{} not found", what.into()),
        )
    }
    pub fn already_exists(detail: impl Into<String>) -> Self {
        Self::new(
            StatusCode::CONFLICT,
            "already-exists",
            "Already exists",
            detail,
        )
    }
    pub fn approval_required(env: &str) -> Self {
        Self::new(
            StatusCode::CONFLICT,
            "approval-required",
            "Approval required",
            format!("environment {env} requires a change request (POST /change-requests)"),
        )
    }
    pub fn invalid_state(detail: impl Into<String>) -> Self {
        Self::new(
            StatusCode::CONFLICT,
            "invalid-state",
            "Invalid state",
            detail,
        )
    }
    pub fn version_mismatch(detail: impl Into<String>, current: Value) -> Self {
        Self::new(
            StatusCode::PRECONDITION_FAILED,
            "version-mismatch",
            "Version mismatch",
            detail,
        )
        .with("current", current)
    }
    pub fn validation(detail: impl Into<String>) -> Self {
        Self::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation-failed",
            "Validation failed",
            detail,
        )
    }
    pub fn validation_at(path: &str, message: impl Into<String>) -> Self {
        let message = message.into();
        Self::validation(format!("{path}: {message}"))
            .with("errors", json!([{ "path": path, "message": message }]))
    }
    pub fn invalid_name(detail: impl Into<String>) -> Self {
        Self::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid-name",
            "Invalid name",
            detail,
        )
    }
    pub fn value_invalid(detail: impl Into<String>) -> Self {
        Self::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "value-invalid",
            "Invalid value",
            detail,
        )
    }
    pub fn comment_required(env: &str) -> Self {
        Self::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "comment-required",
            "Comment required",
            format!("environment {env} is protected: a comment is required"),
        )
    }
    pub fn precondition_required() -> Self {
        Self::new(
            StatusCode::PRECONDITION_REQUIRED,
            "precondition-required",
            "Precondition required",
            "send If-Match: \"<version>\" (read the object first)",
        )
    }
    pub fn rate_limited(retry_after: u64) -> Self {
        let mut e = Self::new(
            StatusCode::TOO_MANY_REQUESTS,
            "rate-limited",
            "Too many requests",
            "slow down",
        );
        e.0.retry_after = Some(retry_after);
        e
    }
    pub fn unavailable(detail: impl Into<String>) -> Self {
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "Service unavailable",
            detail,
        )
    }
    pub fn internal(detail: impl std::fmt::Display) -> Self {
        tracing::error!(error = %detail, "internal error");
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "Internal error",
            "internal error",
        )
    }

    /// Prefix the failing op index (POST /changes).
    pub fn at_op(self, index: usize) -> Self {
        self.with("op_index", index as u64)
    }

    pub fn body(&self) -> Value {
        let mut m = Map::new();
        m.insert(
            "type".into(),
            Value::String(format!("{PROBLEM_BASE}{}", self.kind)),
        );
        m.insert("title".into(), Value::String(self.title.into()));
        m.insert("status".into(), Value::from(self.status.as_u16()));
        m.insert("detail".into(), Value::String(self.detail.clone()));
        for (k, v) in &self.extra {
            m.insert(k.clone(), v.clone());
        }
        Value::Object(m)
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}: {}", self.status.as_u16(), self.kind, self.detail)
    }
}

impl std::error::Error for ApiError {}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = serde_json::to_vec(&self.body()).unwrap_or_default();
        let mut resp = (self.status, body).into_response();
        resp.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/problem+json"),
        );
        if let Some(s) = self.retry_after {
            resp.headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(s));
        }
        resp
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(e: sqlx::Error) -> Self {
        if let sqlx::Error::Database(db) = &e {
            match db.code().as_deref() {
                Some("23505") => return Self::already_exists(db.message().to_owned()),
                Some("23514") => return Self::validation(db.message().to_owned()),
                Some("23503") => return Self::invalid_state(db.message().to_owned()),
                Some("23P01") => return Self::invalid_state(db.message().to_owned()),
                Some("40001") | Some("40P01") => {
                    return Self::new(
                        StatusCode::CONFLICT,
                        "retry",
                        "Concurrent change",
                        "concurrent change, retry",
                    );
                }
                _ => {}
            }
        }
        if matches!(e, sqlx::Error::PoolTimedOut | sqlx::Error::Io(_)) {
            return Self::unavailable("database unavailable");
        }
        Self::internal(e)
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        match e.downcast::<ApiError>() {
            Ok(api) => api,
            Err(e) => match e.downcast::<sqlx::Error>() {
                Ok(db) => db.into(),
                Err(e) => Self::internal(e),
            },
        }
    }
}

impl From<serde_json::Error> for ApiError {
    fn from(e: serde_json::Error) -> Self {
        Self::validation(e.to_string())
    }
}

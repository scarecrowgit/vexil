//! OIDC sign-in (Google or any OpenID provider) and GitHub OAuth2 (06 §8.4).
//! Sign-in links to an existing member by verified e-mail or consumes a pending invite;
//! there is no just-in-time account creation.

use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum_extra::extract::cookie::{Cookie, CookieJar, SameSite};
use chrono::Utc;
use openidconnect::core::{CoreAuthenticationFlow, CoreClient, CoreProviderMetadata};
use openidconnect::{
    AuthorizationCode, ClientId, ClientSecret, CsrfToken, IssuerUrl, Nonce, PkceCodeChallenge,
    PkceCodeVerifier, RedirectUrl, Scope, TokenResponse,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;

use super::login::{apply_grants, audit_auth};
use super::{create_session, load_user};
use crate::crypto;
use crate::error::{ApiError, ApiResult};
use crate::http::RequestMeta;
use crate::state::{AdminConfig, AppState, OidcKind, OidcProvider};

const STATE_COOKIE: &str = "vexil_oidc";

#[derive(Serialize, Deserialize, Debug, PartialEq)]
pub struct FlowState {
    pub provider: String,
    pub state: String,
    pub nonce: String,
    pub verifier: String,
    pub next: String,
    pub exp: i64,
}

/// `b64url(json) "." b64url(hmac)`: tamper-proof, stateless.
pub fn seal(cfg: &AdminConfig, s: &FlowState) -> String {
    let body = crypto::b64url(serde_json::to_vec(s).unwrap_or_default().as_slice());
    let mac = crypto::b64url(&crypto::hmac_sha256(
        &cfg.secret_key,
        format!("oidc:{body}").as_bytes(),
    ));
    format!("{body}.{mac}")
}

pub fn unseal(cfg: &AdminConfig, v: &str) -> Option<FlowState> {
    let (body, mac) = v.split_once('.')?;
    let expected = crypto::b64url(&crypto::hmac_sha256(
        &cfg.secret_key,
        format!("oidc:{body}").as_bytes(),
    ));
    if !crypto::ct_eq(mac.as_bytes(), expected.as_bytes()) {
        return None;
    }
    let s: FlowState = serde_json::from_slice(&crypto::b64url_decode(body)?).ok()?;
    (s.exp > Utc::now().timestamp()).then_some(s)
}

fn provider<'a>(cfg: &'a AdminConfig, name: &str) -> ApiResult<&'a OidcProvider> {
    cfg.oidc
        .iter()
        .find(|p| p.name == name)
        .ok_or_else(|| ApiError::not_found(format!("sign-in provider {name}")))
}

fn redirect_uri(cfg: &AdminConfig, provider: &str) -> String {
    format!(
        "{}/admin/api/v1/auth/oidc/{provider}/callback",
        cfg.public_url.trim_end_matches('/')
    )
}

/// Only same-site relative paths are accepted as `next` (no open redirects).
pub fn safe_next(next: Option<&str>) -> String {
    match next {
        Some(n) if n.starts_with('/') && !n.starts_with("//") && !n.contains('\\') => n.to_owned(),
        _ => "/".to_owned(),
    }
}

async fn http_call(
    client: reqwest::Client,
    req: openidconnect::HttpRequest,
) -> Result<openidconnect::HttpResponse, reqwest::Error> {
    let (parts, body) = req.into_parts();
    let mut rb = client
        .request(parts.method, parts.uri.to_string())
        .body(body);
    for (k, v) in &parts.headers {
        rb = rb.header(k, v);
    }
    let resp = rb.send().await?;
    let mut builder = http::Response::builder().status(resp.status());
    for (k, v) in resp.headers() {
        builder = builder.header(k, v);
    }
    let bytes = resp.bytes().await?;
    Ok(builder.body(bytes.to_vec()).expect("valid response parts"))
}

fn no_redirect_client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap_or_default()
}

#[derive(Deserialize)]
pub struct StartQuery {
    pub next: Option<String>,
}

pub async fn start(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Query(q): Query<StartQuery>,
) -> ApiResult<Response> {
    let cfg = &state.cfg;
    let p = provider(cfg, &name)?;
    let next = safe_next(q.next.as_deref());
    let (url, flow) = match p.kind {
        OidcKind::Github => {
            let st = crypto::b64url(&crypto::random_bytes::<24>());
            let url = github_authorize_url(p, &redirect_uri(cfg, &name), &st);
            (
                url,
                FlowState {
                    provider: name.clone(),
                    state: st,
                    nonce: String::new(),
                    verifier: String::new(),
                    next,
                    exp: 0,
                },
            )
        }
        OidcKind::Oidc => {
            let issuer = p
                .issuer_url
                .clone()
                .ok_or_else(|| ApiError::unavailable("provider has no issuer URL"))?;
            let http = no_redirect_client();
            let call = move |req: openidconnect::HttpRequest| http_call(http.clone(), req);
            let meta = CoreProviderMetadata::discover_async(
                IssuerUrl::new(issuer)
                    .map_err(|e| ApiError::unavailable(format!("issuer: {e}")))?,
                &call,
            )
            .await
            .map_err(|e| ApiError::unavailable(format!("OIDC discovery failed: {e}")))?;
            let client = CoreClient::from_provider_metadata(
                meta,
                ClientId::new(p.client_id.clone()),
                Some(ClientSecret::new(p.client_secret.clone())),
            )
            .set_redirect_uri(
                RedirectUrl::new(redirect_uri(cfg, &name)).map_err(ApiError::internal)?,
            );
            let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
            let (url, csrf, nonce) = client
                .authorize_url(
                    CoreAuthenticationFlow::AuthorizationCode,
                    CsrfToken::new_random,
                    Nonce::new_random,
                )
                .add_scope(Scope::new("email".into()))
                .add_scope(Scope::new("profile".into()))
                .set_pkce_challenge(challenge)
                .url();
            (
                url.to_string(),
                FlowState {
                    provider: name.clone(),
                    state: csrf.secret().clone(),
                    nonce: nonce.secret().clone(),
                    verifier: verifier.secret().clone(),
                    next,
                    exp: 0,
                },
            )
        }
    };
    let flow = FlowState {
        exp: Utc::now().timestamp() + 600,
        ..flow
    };
    let cookie = Cookie::build((STATE_COOKIE, seal(cfg, &flow)))
        .http_only(true)
        .secure(cfg.cookie_secure)
        // Lax: the IdP redirects back with a top-level cross-site navigation.
        .same_site(SameSite::Lax)
        .path("/admin/api/v1/auth/oidc")
        .build();
    Ok((
        CookieJar::new().add(cookie),
        (StatusCode::FOUND, [(header::LOCATION, url)]),
    )
        .into_response())
}

pub fn github_authorize_url(p: &OidcProvider, redirect: &str, state: &str) -> String {
    let enc = |s: &str| {
        percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
    };
    format!(
        "https://github.com/login/oauth/authorize?client_id={}&redirect_uri={}&scope={}&state={}",
        enc(&p.client_id),
        enc(redirect),
        enc("read:user user:email"),
        enc(state)
    )
}

#[derive(Deserialize)]
pub struct CallbackQuery {
    pub code: Option<String>,
    pub state: Option<String>,
    pub error: Option<String>,
}

fn form(pairs: &[(&str, &str)]) -> String {
    let enc = |s: &str| {
        percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
    };
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", enc(k), enc(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// (provider subject, verified e-mail)
async fn github_identity(
    p: &OidcProvider,
    redirect: &str,
    code: &str,
) -> ApiResult<(String, String)> {
    let http = no_redirect_client();
    let tok: Value = http
        .post("https://github.com/login/oauth/access_token")
        .header(header::ACCEPT, "application/json")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(form(&[
            ("client_id", p.client_id.as_str()),
            ("client_secret", p.client_secret.as_str()),
            ("code", code),
            ("redirect_uri", redirect),
        ]))
        .send()
        .await
        .map_err(|e| ApiError::unavailable(format!("github: {e}")))?
        .json()
        .await
        .map_err(|e| ApiError::unavailable(format!("github: {e}")))?;
    let access = tok
        .get("access_token")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::unauthenticated("GitHub refused the code"))?;
    let get = |url: &'static str| {
        http.get(url)
            .bearer_auth(access)
            .header(header::USER_AGENT, "vexil")
            .header(header::ACCEPT, "application/vnd.github+json")
            .send()
    };
    let user: Value = get("https://api.github.com/user")
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| ApiError::unavailable(format!("github: {e}")))?
        .json()
        .await
        .map_err(|e| ApiError::unavailable(format!("github: {e}")))?;
    let emails: Vec<Value> = get("https://api.github.com/user/emails")
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| ApiError::unavailable(format!("github: {e}")))?
        .json()
        .await
        .map_err(|e| ApiError::unavailable(format!("github: {e}")))?;
    let email = emails
        .iter()
        .find(|e| e["primary"] == true && e["verified"] == true)
        .and_then(|e| e["email"].as_str())
        .ok_or_else(|| {
            ApiError::forbidden_msg("no verified primary e-mail on the GitHub account")
        })?;
    let sub = user
        .get("id")
        .map(Value::to_string)
        .ok_or_else(|| ApiError::unavailable("github: no user id"))?;
    Ok((sub, email.to_lowercase()))
}

async fn oidc_identity(
    p: &OidcProvider,
    redirect: &str,
    code: &str,
    flow: &FlowState,
) -> ApiResult<(String, String)> {
    let issuer = p
        .issuer_url
        .clone()
        .ok_or_else(|| ApiError::unavailable("provider has no issuer URL"))?;
    let http = no_redirect_client();
    let call = move |req: openidconnect::HttpRequest| http_call(http.clone(), req);
    let meta = CoreProviderMetadata::discover_async(
        IssuerUrl::new(issuer).map_err(|e| ApiError::unavailable(e.to_string()))?,
        &call,
    )
    .await
    .map_err(|e| ApiError::unavailable(format!("OIDC discovery failed: {e}")))?;
    let client = CoreClient::from_provider_metadata(
        meta,
        ClientId::new(p.client_id.clone()),
        Some(ClientSecret::new(p.client_secret.clone())),
    )
    .set_redirect_uri(RedirectUrl::new(redirect.to_owned()).map_err(ApiError::internal)?);
    let token = client
        .exchange_code(AuthorizationCode::new(code.to_owned()))
        .map_err(|e| ApiError::unavailable(format!("OIDC: {e}")))?
        .set_pkce_verifier(PkceCodeVerifier::new(flow.verifier.clone()))
        .request_async(&call)
        .await
        .map_err(|e| ApiError::unauthenticated(format!("OIDC code exchange failed: {e}")))?;
    let id_token = token
        .id_token()
        .ok_or_else(|| ApiError::unauthenticated("no id_token in the response"))?;
    let claims = id_token
        .claims(&client.id_token_verifier(), &Nonce::new(flow.nonce.clone()))
        .map_err(|e| ApiError::unauthenticated(format!("invalid id_token: {e}")))?;
    if claims.email_verified() != Some(true) {
        return Err(ApiError::forbidden_msg(
            "the identity provider did not verify the e-mail",
        ));
    }
    let email = claims
        .email()
        .map(|e| e.as_str().to_lowercase())
        .ok_or_else(|| ApiError::forbidden_msg("no e-mail claim"))?;
    Ok((claims.subject().as_str().to_owned(), email))
}

pub async fn callback(
    State(state): State<AppState>,
    meta: RequestMeta,
    Path(name): Path<String>,
    jar: CookieJar,
    Query(q): Query<CallbackQuery>,
) -> ApiResult<Response> {
    let cfg = &state.cfg;
    let p = provider(cfg, &name)?;
    if let Some(e) = q.error {
        return Err(ApiError::unauthenticated(format!("sign-in cancelled: {e}")));
    }
    let flow = jar
        .get(STATE_COOKIE)
        .and_then(|c| unseal(cfg, c.value()))
        .filter(|f| f.provider == name && Some(&f.state) == q.state.as_ref())
        .ok_or_else(|| {
            ApiError::unauthenticated("sign-in state expired or does not match; start again")
        })?;
    let code = q
        .code
        .ok_or_else(|| ApiError::unauthenticated("missing code"))?;
    let redirect = redirect_uri(cfg, &name);
    let (subject, email) = match p.kind {
        OidcKind::Github => github_identity(p, &redirect, &code).await?,
        OidcKind::Oidc => oidc_identity(p, &redirect, &code, &flow).await?,
    };
    let user_id = link_user(&state, &name, &subject, &email).await?;
    let u = load_user(&state.pool, user_id)
        .await?
        .ok_or_else(|| ApiError::unauthenticated("user missing"))?;
    if u.disabled {
        return Err(ApiError::unauthenticated("account disabled"));
    }
    let (session, _) = create_session(&state, u.id, &meta).await?;
    let mut conn = state.pool.acquire().await?;
    audit_auth(
        &mut conn,
        &u,
        &meta,
        "auth.login",
        Some(json!({ "method": name })),
    )
    .await?;
    let mut clear = Cookie::from(STATE_COOKIE);
    clear.set_path("/admin/api/v1/auth/oidc");
    clear.make_removal();
    Ok((
        session.add(clear),
        (StatusCode::FOUND, [(header::LOCATION, flow.next)]),
    )
        .into_response())
}

/// Finds the member for a verified external identity, or consumes a pending invite for the e-mail.
async fn link_user(state: &AppState, provider: &str, subject: &str, email: &str) -> ApiResult<i64> {
    let mut tx = state.pool.begin().await?;
    if let Some(id) = sqlx::query_scalar::<_, i64>(
        "SELECT user_id FROM user_identity WHERE provider = $1 AND subject = $2",
    )
    .bind(provider)
    .bind(subject)
    .fetch_optional(&mut *tx)
    .await?
    {
        sqlx::query(
            "UPDATE user_identity SET last_login_at = now() WHERE provider = $1 AND subject = $2",
        )
        .bind(provider)
        .bind(subject)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        return Ok(id);
    }
    let domains: Vec<String> = sqlx::query_scalar("SELECT oidc_allowed_domains FROM organisation")
        .fetch_one(&mut *tx)
        .await?;
    let domain = email.rsplit('@').next().unwrap_or("");
    if !domains.is_empty() && !domains.iter().any(|d| d.eq_ignore_ascii_case(domain)) {
        return Err(ApiError::forbidden_msg(
            "this e-mail domain may not sign in",
        ));
    }
    let existing: Option<i64> =
        sqlx::query_scalar("SELECT id FROM app_user WHERE email = $1 AND kind = 'human'")
            .bind(email)
            .fetch_optional(&mut *tx)
            .await?;
    let user_id = match existing {
        // e.g. a user pre-created by the Flagsmith importer: link it and consume its pending invite.
        Some(id) => {
            sqlx::query("UPDATE invite SET accepted_at = now(), accepted_by = $2 WHERE email = $1 AND accepted_at IS NULL AND revoked_at IS NULL")
                .bind(email)
                .bind(id)
                .execute(&mut *tx)
                .await?;
            id
        }
        None => {
            let inv = sqlx::query(
                "SELECT id, org_role, grants, created_by FROM invite
                  WHERE email = $1 AND accepted_at IS NULL AND revoked_at IS NULL AND expires_at > now()
                  ORDER BY created_at DESC LIMIT 1 FOR UPDATE",
            )
            .bind(email)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| ApiError::forbidden_msg("no member or pending invite for this e-mail"))?;
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO app_user (kind, email, name, org_role, created_by) VALUES ('human', $1, $2, $3, $4) RETURNING id",
            )
            .bind(email)
            .bind(email.split('@').next().unwrap_or(email))
            .bind(inv.get::<String, _>("org_role"))
            .bind(inv.get::<Option<i64>, _>("created_by"))
            .fetch_one(&mut *tx)
            .await?;
            apply_grants(&mut tx, id, &inv.get("grants"), inv.get("created_by")).await?;
            sqlx::query("UPDATE invite SET accepted_at = now(), accepted_by = $2 WHERE id = $1")
                .bind(inv.get::<i64, _>("id"))
                .bind(id)
                .execute(&mut *tx)
                .await?;
            id
        }
    };
    sqlx::query("INSERT INTO user_identity (provider, subject, user_id, email_at_link, last_login_at) VALUES ($1, $2, $3, $4, now())")
        .bind(provider)
        .bind(subject)
        .bind(user_id)
        .bind(email)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(user_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_cookie_roundtrip_and_tamper() {
        let cfg = AdminConfig::default();
        let s = FlowState {
            provider: "google".into(),
            state: "abc".into(),
            nonce: "n".into(),
            verifier: "v".into(),
            next: "/projects/site".into(),
            exp: Utc::now().timestamp() + 60,
        };
        let sealed = seal(&cfg, &s);
        assert_eq!(unseal(&cfg, &sealed), Some(s));
        let mut bad = sealed.clone();
        bad.insert(3, 'x');
        assert!(unseal(&cfg, &bad).is_none());
        assert!(
            unseal(&AdminConfig::default(), &sealed).is_none(),
            "another key must not verify"
        );
    }

    #[test]
    fn next_is_relative_only() {
        assert_eq!(safe_next(Some("/projects/site")), "/projects/site");
        assert_eq!(safe_next(Some("//evil.example")), "/");
        assert_eq!(safe_next(Some("https://evil.example")), "/");
        assert_eq!(safe_next(None), "/");
    }

    #[test]
    fn github_url() {
        let p = OidcProvider {
            name: "github".into(),
            kind: OidcKind::Github,
            issuer_url: None,
            client_id: "cid".into(),
            client_secret: "s".into(),
        };
        let u = github_authorize_url(&p, "https://a.example/cb", "st");
        assert!(u.starts_with("https://github.com/login/oauth/authorize?client_id=cid&redirect_uri=https%3A%2F%2Fa%2Eexample%2Fcb"));
        assert!(u.ends_with("&state=st"));
    }
}

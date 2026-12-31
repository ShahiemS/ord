use super::{AppState, Login, Register, User, new_token, token_hash};
use crate::mail::{MailService, Message, Sendmail, Transport};
use axum::{
    Form, Json, Router,
    extract::{Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::Next,
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use serde::Deserialize;
use sqlx::Row;
use std::collections::HashMap;

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/ord-manage", get(dashboard))
        .route("/ord-manage/", get(dashboard))
        .route("/ord-manage/dashboard", get(dashboard))
        .route("/ord-manage/account", get(account_page))
        .route("/ord-manage/login", get(login_page))
        .route("/ord-manage/register", get(register_page))
        .route("/ord-manage/forgot-password", get(forgot_page))
        .route("/ord-manage/reset-password", get(reset_page))
        .route("/ord-manage/logout", post(logout))
        .merge(super::assets::routes())
}

#[derive(Clone)]
pub(super) struct AnalyticsNonce(pub(super) String);

#[derive(Clone)]
pub(super) struct Recaptcha;

#[derive(Clone)]
pub(super) struct MapsPhotoPreview;

fn content_policy(
    analytics: Option<&AnalyticsNonce>,
    recaptcha: bool,
    photos: bool,
) -> HeaderValue {
    // Only the server-generated loader and the gtag script it creates receive
    // this response's nonce. No script host or inline-script blanket exception.
    let (script, images, connections) = match analytics {
        Some(AnalyticsNonce(nonce)) => (
            format!(" 'nonce-{nonce}'"),
            " https://www.googletagmanager.com https://*.google-analytics.com",
            " https://www.googletagmanager.com https://*.google-analytics.com https://analytics.google.com https://*.analytics.google.com https://www.google.com",
        ),
        None => (String::new(), "", ""),
    };
    let (api, verify, frames) = if recaptcha {
        (
            " https://www.google.com/recaptcha/ https://www.gstatic.com/recaptcha/",
            " https://www.google.com/recaptcha/",
            " frame-src 'self' https://www.google.com/recaptcha/ https://recaptcha.google.com/recaptcha/;",
        )
    } else {
        ("", "", "")
    };
    let media = if photos {
        " https://lh3.googleusercontent.com https://lh4.googleusercontent.com https://lh5.googleusercontent.com https://lh6.googleusercontent.com"
    } else {
        ""
    };
    HeaderValue::from_str(&format!(
        "default-src 'self'; script-src 'self'{script}{api}; style-src 'self'; img-src 'self' blob:{images}{media}; connect-src 'self'{connections}{verify};{frames} form-action 'self'; frame-ancestors 'none'; base-uri 'none'; object-src 'none'"
    )).expect("ORD generates the nonce as hexadecimal")
}

pub(super) async fn security_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let policy = content_policy(
        response.extensions().get::<AnalyticsNonce>(),
        response.extensions().get::<Recaptcha>().is_some(),
        response.extensions().get::<MapsPhotoPreview>().is_some(),
    );
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_SECURITY_POLICY, policy);
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    response
}

pub(super) fn is_htmx(headers: &HeaderMap) -> bool {
    headers
        .get("hx-request")
        .is_some_and(|value| value == "true")
}

/// Compact error for htmx fragment swaps — a full document inside a small
/// swap target would render the whole admin chrome inside a card.
pub(super) fn error_fragment(status: StatusCode, message: &str) -> Response {
    (
        status,
        Html(format!(
            r#"<p class="message error" role="alert">{}</p>"#,
            escape(message)
        )),
    )
        .into_response()
}

pub(super) fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn page(title: &str, content: &str) -> String {
    document(
        title,
        "workspace-page",
        &format!(
            r#"<header class="site-header"><a class="brand" href="/ord-manage/"><img src="/assets/ord-logo.webp" width="114" height="38" alt="ORD"><span> / CMS</span></a><span class="header-note">Your content workspace</span></header><main>{content}</main><footer>ORD CMS <span>Simple by design.</span></footer>"#
        ),
    )
}

pub(super) fn document(title: &str, body_class: &str, content: &str) -> String {
    format!(
        r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="theme-color" content="#141827">
<meta name="robots" content="noindex, nofollow">
<meta name="htmx-config" content='{{"allowEval":false,"allowScriptTags":false,"includeIndicatorStyles":false,"historyCacheSize":0,"responseHandling":[{{"code":"204","swap":false}},{{"code":"[23]..","swap":true}},{{"code":"[45]..","swap":true,"error":true}}]}}'>
<title>{title} · ORD CMS</title>
<link rel="icon" type="image/png" sizes="96x96" href="/assets/favicon.png">
<link rel="preload" href="/assets/fonts/400.woff" as="font" type="font/woff" crossorigin>
<link rel="preload" href="/assets/fonts/600.woff" as="font" type="font/woff" crossorigin>
<link rel="preload" href="/assets/fonts/700.woff" as="font" type="font/woff" crossorigin>
<link rel="stylesheet" href="/assets/site.css">
<script src="/assets/htmx-2.0.4.min.js" integrity="sha384-HGfztofotfshcF7+8n44JQL2oJmowVChPTg48S+jvZoztPfvwD79OC/LTtG6dMp+" defer></script>
<script src="/assets/site.js" defer></script>
</head>
<body class="{body_class}">
{content}
</body>
</html>"##
    )
}

fn cookie_token<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|cookie| cookie.trim().split_once('='))
        .find_map(|(key, value)| {
            (key == name && value.len() == 64 && value.bytes().all(|c| c.is_ascii_hexdigit()))
                .then_some(value)
        })
}

fn csrf_name(secure: bool) -> &'static str {
    if secure {
        "__Host-ord_csrf"
    } else {
        "ord_csrf"
    }
}

pub(super) fn csrf_cookie(token: &str, secure: bool) -> String {
    format!(
        "{}={token}; Path=/; HttpOnly; SameSite=Strict{}",
        csrf_name(secure),
        if secure { "; Secure" } else { "" }
    )
}

pub(super) fn csrf_token(headers: &HeaderMap, secure: bool) -> String {
    cookie_token(headers, csrf_name(secure))
        .map(str::to_owned)
        .unwrap_or_else(new_token)
}

pub(super) fn valid_csrf(headers: &HeaderMap, token: &str, secure: bool) -> bool {
    cookie_token(headers, csrf_name(secure)).is_some_and(|expected| expected == token)
}

#[derive(Clone, Copy)]
enum Kind {
    Login,
    Register,
}

impl Kind {
    fn path(self) -> &'static str {
        match self {
            Self::Login => "/ord-manage/login",
            Self::Register => "/ord-manage/register",
        }
    }
    fn title(self) -> &'static str {
        match self {
            Self::Login => "Welcome back",
            Self::Register => "Create your account",
        }
    }
}

fn auth_page(kind: Kind, panel: &str) -> String {
    let (login_current, register_current) = match kind {
        Kind::Login => (" aria-current=\"page\"", ""),
        Kind::Register => ("", " aria-current=\"page\""),
    };
    auth_layout(kind.title(), login_current, register_current, panel)
}

fn auth_page_titled(title: &str, panel: &str) -> String {
    auth_layout(title, "", "", panel)
}

fn auth_layout(title: &str, login_current: &str, register_current: &str, panel: &str) -> String {
    let content = format!(
        r#"<div class="auth-layout">
<aside class="auth-story" aria-label="ORD">
<a class="auth-brand" href="/ord-manage/login" aria-label="ORD home"><img src="/assets/ord-logo.webp" width="126" height="42" alt="ORD"><span>Content workspace</span></a>
<div class="product-credit relative mt-auto hidden justify-end pt-8 min-[851px]:flex">
<span class="text-white/70 text-xs flex flex-row items-center justify-end gap-1 whitespace-nowrap">
<span>a product by</span>
<a href="https://www.thecodeoptimist.com" target="_blank" rel="noopener noreferrer" data-ga-event="codeoptimist_click" data-ga-category="footer" title="Bezoek Codeoptimist - Webontwikkeling en digitale oplossingen" class="text-white/70 hover:text-white transition-colors underline decoration-1 underline-offset-2 flex items-center gap-1.5">Codeoptimist<img src="/assets/codeoptimist.webp" alt="" width="16" height="20" loading="lazy" decoding="async"></a>
</span>
</div>
</aside>
<div class="auth-main">
<main class="auth-form-wrap"><div class="auth-form-content w-full max-w-[520px]"><nav class="auth-switch" aria-label="Account access"><a class="px-4 py-2.5 text-[16px] font-semibold" href="/ord-manage/login"{login_current}>Sign in</a><a class="px-4 py-2.5 text-[16px] font-semibold" href="/ord-manage/register"{register_current}>Create account</a></nav>{panel}</div></main>
<footer class="auth-footer"><span>© ORD CMS</span><span>Organize. Refine. Deliver</span></footer></div>
</div>"#
    );
    document(title, "auth-page", &content)
}

fn form_panel(
    kind: Kind,
    token: &str,
    error: Option<&str>,
    notice: Option<&str>,
    email: &str,
    username: &str,
) -> String {
    let title = kind.title();
    let path = kind.path();
    let (description, action, password_autocomplete, password_min, extra, alternate) = match kind {
        Kind::Login => (
            "Your workspace is waiting. Sign in to continue.",
            "Sign in",
            "current-password",
            "",
            String::new(),
            r#"New here? <a href="/ord-manage/register">Create an account</a>"#,
        ),
        Kind::Register => (
            "Start with the essentials. Make this space yours.",
            "Create account",
            "new-password",
            "minlength=\"12\"",
            format!(
                r#"<label class="mt-5 mb-2 block text-[16px] font-semibold" for="username">Username</label><input class="h-14 w-full rounded-lg px-4 py-3 text-[18px]" id="username" name="username" autocomplete="username" value="{}" minlength="3" maxlength="32" pattern="[A-Za-z0-9_]+" aria-describedby="username-help" required><p class="field-hint mt-2 text-[14px] leading-relaxed" id="username-help">3–32 letters, numbers, or underscores.</p>"#,
                escape(username)
            ),
            r#"Already have an account? <a href="/ord-manage/login">Sign in</a>"#,
        ),
    };
    let error = error
        .map(|message| {
            format!(
                r#"<p class="message error" role="alert">{}</p>"#,
                escape(message)
            )
        })
        .unwrap_or_default();
    let notice = notice
        .map(|message| {
            format!(
                r#"<p class="message success" role="status">{}</p>"#,
                escape(message)
            )
        })
        .unwrap_or_default();
    let (identity_id, identity_label, identity_type, identity_autocomplete) = match kind {
        Kind::Login => ("identifier", "Email or username", "text", "username"),
        Kind::Register => ("email", "Email address", "email", "email"),
    };
    let password_help = if matches!(kind, Kind::Register) {
        r#"<p class="field-hint" id="password-help">At least 8 characters.</p>"#
    } else {
        r#"<p class="field-hint"><a href="/ord-manage/forgot-password">Forgot your password?</a></p>"#
    };
    format!(
        r##"<section class="card auth-card mx-auto w-full max-w-[520px] p-6 sm:p-9" id="auth-panel" aria-labelledby="form-title">
<h1 class="mb-3 text-[32px] leading-tight font-bold tracking-tight sm:text-[36px]" id="form-title">{title}</h1><p class="intro mb-7 text-[18px] leading-relaxed">{description}</p>
{error}{notice}
<form method="post" action="{path}" hx-post="{path}" hx-target="#auth-panel" hx-swap="outerHTML" hx-disabled-elt="find button[type='submit']" hx-indicator="find .request-status" hx-history="false">
<input type="hidden" name="csrf" value="{token}">
{extra}
<label class="mt-5 mb-2 block text-[16px] font-semibold" for="{identity_id}">{identity_label}</label><input class="h-14 w-full rounded-lg px-4 py-3 text-[18px]" id="{identity_id}" name="{identity_id}" type="{identity_type}" autocomplete="{identity_autocomplete}" autocapitalize="none" spellcheck="false" value="{}" maxlength="254" required>
<label class="mt-5 mb-2 block text-[16px] font-semibold" for="password">Password</label>
<div class="password-field">
<input class="h-14 w-full rounded-lg py-3 pr-14 pl-4 text-[18px]" id="password" name="password" type="password" autocomplete="{password_autocomplete}" {password_min} maxlength="128" required>
<button class="password-toggle" type="button" data-password-toggle aria-controls="password" aria-label="Show password" aria-pressed="false" title="Show password" hidden>
<svg viewBox="0 0 24 24" width="20" height="20" aria-hidden="true" focusable="false"><path d="M2 12s3.5-7 10-7 10 7 10 7-3.5 7-10 7S2 12 2 12Z"/><circle cx="12" cy="12" r="3"/><path class="eye-slash" d="m3 3 18 18"/></svg>
</button>
</div>
{password_help}
<button class="primary mt-7 flex min-h-14 w-full items-center justify-center gap-3 rounded-lg bg-brand px-5 py-3 text-[18px] font-semibold text-white hover:bg-brand-dark disabled:opacity-60" type="submit">{action}<svg viewBox="0 0 24 24" aria-hidden="true"><path d="M5 12h14m-6-6 6 6-6 6"/></svg></button>
<p class="request-status" role="status">Working on it…</p>
</form>
<p class="alternate">{alternate}</p>
</section>"##,
        escape(email)
    )
}

fn form_response(
    state: &AppState,
    headers: &HeaderMap,
    kind: Kind,
    status: StatusCode,
    error: Option<&str>,
    notice: Option<&str>,
    values: (&str, &str),
) -> Response {
    let token = csrf_token(headers, state.secure_cookies);
    let panel = form_panel(kind, &token, error, notice, values.0, values.1);
    let body = if is_htmx(headers) {
        panel
    } else {
        auth_page(kind, &panel)
    };
    (
        status,
        [(
            header::SET_COOKIE,
            csrf_cookie(&token, state.secure_cookies),
        )],
        Html(body),
    )
        .into_response()
}

async fn login_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let notice = query
        .get("registered")
        .filter(|value| value.as_str() == "1")
        .map(|_| "Account created. You can sign in now.")
        .or_else(|| {
            query
                .get("reset")
                .filter(|value| value.as_str() == "1")
                .map(|_| "Password updated. Sign in with your new password.")
        });
    form_response(
        &state,
        &headers,
        Kind::Login,
        StatusCode::OK,
        None,
        notice,
        ("", ""),
    )
}

async fn register_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    form_response(
        &state,
        &headers,
        Kind::Register,
        StatusCode::OK,
        None,
        None,
        ("", ""),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LoginForm {
    #[serde(alias = "email", alias = "username")]
    identifier: String,
    password: String,
    csrf: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RegisterForm {
    email: String,
    username: String,
    password: String,
    csrf: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LogoutForm {
    csrf: String,
}

pub(super) fn redirect(headers: &HeaderMap, destination: &str) -> Response {
    if is_htmx(headers) {
        ([("hx-redirect", destination)], "").into_response()
    } else {
        Redirect::to(destination).into_response()
    }
}

pub(super) async fn login(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(input): Form<LoginForm>,
) -> Response {
    if !valid_csrf(&headers, &input.csrf, state.secure_cookies) {
        return form_response(
            &state,
            &headers,
            Kind::Login,
            StatusCode::FORBIDDEN,
            Some("This form expired. Please try again."),
            None,
            (&input.identifier, ""),
        );
    }
    let identifier = input.identifier.clone();
    match super::login(
        State(state.clone()),
        Json(Login {
            identifier: input.identifier,
            password: input.password,
        }),
    )
    .await
    {
        Ok(result) => {
            let result = result.into_response();
            let mut response = redirect(&headers, "/ord-manage/");
            for value in result.headers().get_all(header::SET_COOKIE) {
                response
                    .headers_mut()
                    .append(header::SET_COOKIE, value.clone());
            }
            response
        }
        Err(error) => form_response(
            &state,
            &headers,
            Kind::Login,
            error.0,
            Some(error.1),
            None,
            (&identifier, ""),
        ),
    }
}

pub(super) async fn register(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(input): Form<RegisterForm>,
) -> Response {
    if !valid_csrf(&headers, &input.csrf, state.secure_cookies) {
        return form_response(
            &state,
            &headers,
            Kind::Register,
            StatusCode::FORBIDDEN,
            Some("This form expired. Please try again."),
            None,
            (&input.email, &input.username),
        );
    }
    let email = input.email.clone();
    let username = input.username.clone();
    match super::register(
        State(state.clone()),
        Json(Register {
            email: input.email,
            username: input.username,
            password: input.password,
        }),
    )
    .await
    {
        Ok(_) => redirect(&headers, "/ord-manage/login?registered=1"),
        Err(error) => form_response(
            &state,
            &headers,
            Kind::Register,
            error.0,
            Some(error.1),
            None,
            (&email, &username),
        ),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ForgotForm {
    #[serde(alias = "email", alias = "username")]
    identifier: String,
    csrf: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ResetForm {
    token: String,
    password: String,
    confirm_password: String,
    csrf: String,
}

const RESET_NOTICE: &str = "If an account matches, we've emailed a reset link. It arrives within a few minutes and stays valid for one hour.";

fn messages(error: Option<&str>, notice: Option<&str>) -> String {
    let mut html = String::new();
    if let Some(message) = error {
        html.push_str(&format!(
            r#"<p class="message error" role="alert">{}</p>"#,
            escape(message)
        ));
    }
    if let Some(message) = notice {
        html.push_str(&format!(
            r#"<p class="message success" role="status">{}</p>"#,
            escape(message)
        ));
    }
    html
}

fn forgot_panel(
    token: &str,
    error: Option<&str>,
    notice: Option<&str>,
    identifier: &str,
) -> String {
    let messages = messages(error, notice);
    let identifier = escape(identifier);
    format!(
        r##"<section class="card auth-card mx-auto w-full max-w-[520px] p-6 sm:p-9" id="auth-panel" aria-labelledby="form-title">
<h1 class="mb-3 text-[32px] leading-tight font-bold tracking-tight sm:text-[36px]" id="form-title">Reset your password</h1><p class="intro mb-7 text-[18px] leading-relaxed">Enter your account's email address or username. If it exists, we'll send a reset link.</p>
{messages}
<form method="post" action="/ord-manage/forgot-password" hx-post="/ord-manage/forgot-password" hx-target="#auth-panel" hx-swap="outerHTML" hx-disabled-elt="find button[type='submit']" hx-indicator="find .request-status" hx-history="false">
<input type="hidden" name="csrf" value="{token}">
<label class="mt-5 mb-2 block text-[16px] font-semibold" for="identifier">Email or username</label><input class="h-14 w-full rounded-lg px-4 py-3 text-[18px]" id="identifier" name="identifier" type="text" autocomplete="username" autocapitalize="none" spellcheck="false" value="{identifier}" maxlength="254" required>
<button class="primary mt-7 flex min-h-14 w-full items-center justify-center gap-3 rounded-lg bg-brand px-5 py-3 text-[18px] font-semibold text-white hover:bg-brand-dark disabled:opacity-60" type="submit">Send reset link<svg viewBox="0 0 24 24" aria-hidden="true"><path d="M5 12h14m-6-6 6 6-6 6"/></svg></button>
<p class="request-status" role="status">Working on it…</p>
</form>
<p class="alternate">Remembered it? <a href="/ord-manage/login">Back to sign in</a></p>
</section>"##
    )
}

fn reset_panel(token: &str, reset_token: &str, error: Option<&str>) -> String {
    let messages = messages(error, None);
    let mut passwords = String::new();
    for (id, label) in [
        ("password", "New password"),
        ("confirm_password", "Confirm new password"),
    ] {
        passwords.push_str(&format!(r#"<label class="mt-5 mb-2 block text-[16px] font-semibold" for="{id}">{label}</label><div class="password-field"><input class="h-14 w-full rounded-lg py-3 pr-14 pl-4 text-[18px]" id="{id}" name="{id}" type="password" autocomplete="new-password" minlength="8" maxlength="128" required><button class="password-toggle" type="button" data-password-toggle aria-controls="{id}" aria-label="Show password" aria-pressed="false" title="Show password" hidden><svg viewBox="0 0 24 24" width="20" height="20" aria-hidden="true" focusable="false"><path d="M2 12s3.5-7 10-7 10 7 10 7-3.5 7-10 7S2 12 2 12Z"/><circle cx="12" cy="12" r="3"/><path class="eye-slash" d="m3 3 18 18"/></svg></button></div>"#));
    }
    format!(
        r##"<section class="card auth-card mx-auto w-full max-w-[520px] p-6 sm:p-9" id="auth-panel" aria-labelledby="form-title">
<h1 class="mb-3 text-[32px] leading-tight font-bold tracking-tight sm:text-[36px]" id="form-title">Choose a new password</h1><p class="intro mb-7 text-[18px] leading-relaxed">Pick a strong password you don't use anywhere else.</p>
{messages}
<form method="post" action="/ord-manage/reset-password" hx-post="/ord-manage/reset-password" hx-target="#auth-panel" hx-swap="outerHTML" hx-disabled-elt="find button[type='submit']" hx-indicator="find .request-status" hx-history="false">
<input type="hidden" name="csrf" value="{token}">
<input type="hidden" name="token" value="{reset_token}">
{passwords}
<p class="field-hint" id="password-help">At least 8 characters. Saving signs out every other session.</p>
<button class="primary mt-7 flex min-h-14 w-full items-center justify-center gap-3 rounded-lg bg-brand px-5 py-3 text-[18px] font-semibold text-white hover:bg-brand-dark disabled:opacity-60" type="submit">Save password<svg viewBox="0 0 24 24" aria-hidden="true"><path d="M5 12h14m-6-6 6 6-6 6"/></svg></button>
<p class="request-status" role="status">Working on it…</p>
</form>
<p class="alternate"><a href="/ord-manage/login">Back to sign in</a></p>
</section>"##
    )
}

fn message_panel(title: &str, text: &str) -> String {
    format!(
        r##"<section class="card auth-card mx-auto w-full max-w-[520px] p-6 sm:p-9" id="auth-panel" aria-labelledby="form-title"><h1 class="mb-3 text-[32px] leading-tight font-bold tracking-tight sm:text-[36px]" id="form-title">{title}</h1><p class="intro mb-7 text-[18px] leading-relaxed">{text}</p><p class="alternate"><a href="/ord-manage/forgot-password">Request a new reset link</a> · <a href="/ord-manage/login">Sign in</a></p></section>"##
    )
}

fn forgot_response(
    state: &AppState,
    headers: &HeaderMap,
    status: StatusCode,
    error: Option<&str>,
    notice: Option<&str>,
    identifier: &str,
) -> Response {
    let token = csrf_token(headers, state.secure_cookies);
    let panel = forgot_panel(&token, error, notice, identifier);
    let body = if is_htmx(headers) {
        panel
    } else {
        auth_page_titled("Reset your password", &panel)
    };
    (
        status,
        [(
            header::SET_COOKIE,
            csrf_cookie(&token, state.secure_cookies),
        )],
        Html(body),
    )
        .into_response()
}

fn reset_response(
    state: &AppState,
    headers: &HeaderMap,
    status: StatusCode,
    reset_token: &str,
    error: Option<&str>,
) -> Response {
    let token = csrf_token(headers, state.secure_cookies);
    let panel = reset_panel(&token, reset_token, error);
    let body = if is_htmx(headers) {
        panel
    } else {
        auth_page_titled("Choose a new password", &panel)
    };
    (
        status,
        [(
            header::SET_COOKIE,
            csrf_cookie(&token, state.secure_cookies),
        )],
        Html(body),
    )
        .into_response()
}

fn reset_message_response(
    state: &AppState,
    headers: &HeaderMap,
    status: StatusCode,
    title: &str,
    text: &str,
) -> Response {
    let token = csrf_token(headers, state.secure_cookies);
    let panel = message_panel(title, text);
    let body = if is_htmx(headers) {
        panel
    } else {
        auth_page_titled(title, &panel)
    };
    (
        status,
        [(
            header::SET_COOKIE,
            csrf_cookie(&token, state.secure_cookies),
        )],
        Html(body),
    )
        .into_response()
}

fn reset_invalid_response(state: &AppState, headers: &HeaderMap, status: StatusCode) -> Response {
    reset_message_response(
        state,
        headers,
        status,
        "This reset link isn't valid",
        "It may have expired or already been used. Request a fresh link to continue.",
    )
}

fn reset_error_response(state: &AppState, headers: &HeaderMap) -> Response {
    reset_message_response(
        state,
        headers,
        StatusCode::INTERNAL_SERVER_ERROR,
        "We couldn't verify that link",
        "Something went wrong on our side. Please try again shortly.",
    )
}

async fn forgot_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    forgot_response(&state, &headers, StatusCode::OK, None, None, "")
}

fn valid_reset_token(token: &str) -> bool {
    token.len() == 64 && token.bytes().all(|c| c.is_ascii_hexdigit())
}

async fn reset_token_user(pool: &sqlx::MySqlPool, token: &str) -> Result<Option<u64>, sqlx::Error> {
    sqlx::query_scalar(&crate::db::sql(
        "SELECT user_id FROM password_resets WHERE token_hash = ? AND expires_at > UTC_TIMESTAMP()",
    ))
    .bind(token_hash(token))
    .fetch_optional(pool)
    .await
}

/// Look up the account, store a one-hour single-use token, and email the reset
/// link. Detached from the request so responses and timing stay uniform
/// whether or not the account exists.
async fn send_reset_link(state: &AppState, base: &str, identifier: &str) {
    let Ok(row) = sqlx::query(&crate::db::sql(
        "SELECT u.id, u.email, w.id AS workspace_id FROM users u LEFT JOIN workspaces w ON w.id = u.current_workspace_id AND w.owner_id = u.id WHERE u.email = ? OR u.username = ?",
    ))
    .bind(identifier)
    .bind(identifier)
    .fetch_optional(&state.pool)
    .await
    else {
        return;
    };
    let Some(row) = row else { return };
    let user_id: u64 = row.get("id");
    let email: String = row.get("email");
    let workspace: Option<u64> = row.get("workspace_id");
    let service = match workspace {
        Some(id) => super::plugins::mail::transport(&state.pool, id).await,
        None => Sendmail::configured().map(Transport::Sendmail),
    };
    let Some(service) = service else { return };
    let token = new_token();
    let saved: Result<(), sqlx::Error> = async {
        let mut tx = state.pool.begin().await?;
        sqlx::query(&crate::db::sql(
            "DELETE FROM password_resets WHERE expires_at <= UTC_TIMESTAMP() OR user_id = ?",
        ))
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(&crate::db::sql("INSERT INTO password_resets (token_hash, user_id, expires_at) VALUES (?, ?, DATE_ADD(UTC_TIMESTAMP(), INTERVAL 1 HOUR))"))
        .bind(token_hash(&token))
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await
    }
    .await;
    if saved.is_err() {
        return;
    }
    let link = format!("{base}/ord-manage/reset-password?token={token}");
    let _ = service
        .send(&Message {
            recipient: email,
            sender_name: "ORD CMS".to_owned(),
            reply_to: None,
            subject: "Reset your ORD CMS password".to_owned(),
            body: format!(
                "Someone requested a password reset for your ORD CMS account.\n\nOpen this link within the next hour to choose a new password:\n{link}\n\nIf this wasn't you, you can ignore this email — your password stays the same."
            ),
        })
        .await;
}

pub(super) async fn forgot_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(input): Form<ForgotForm>,
) -> Response {
    if !valid_csrf(&headers, &input.csrf, state.secure_cookies) {
        return forgot_response(
            &state,
            &headers,
            StatusCode::FORBIDDEN,
            Some("This form expired. Please try again."),
            None,
            &input.identifier,
        );
    }
    let identifier = match super::normalize_identifier(&input.identifier) {
        Ok(identifier) => identifier,
        Err(_) => {
            return forgot_response(
                &state,
                &headers,
                StatusCode::BAD_REQUEST,
                Some("Enter a valid email address or username."),
                None,
                &input.identifier,
            );
        }
    };
    let base = super::permalinks::base_url(&state, &headers);
    if !base.is_empty() {
        let task = state.clone();
        tokio::spawn(async move {
            send_reset_link(&task, &base, &identifier).await;
        });
    }
    forgot_response(
        &state,
        &headers,
        StatusCode::OK,
        None,
        Some(RESET_NOTICE),
        "",
    )
}

async fn reset_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let token = query.get("token").map_or("", String::as_str);
    if valid_reset_token(token) {
        match reset_token_user(&state.pool, token).await {
            Ok(Some(_)) => {
                return reset_response(&state, &headers, StatusCode::OK, token, None);
            }
            Err(_) => return reset_error_response(&state, &headers),
            Ok(None) => {}
        }
    }
    reset_invalid_response(&state, &headers, StatusCode::OK)
}

pub(super) async fn reset_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(input): Form<ResetForm>,
) -> Response {
    if !valid_reset_token(&input.token) {
        return reset_invalid_response(&state, &headers, StatusCode::BAD_REQUEST);
    }
    let user = match reset_token_user(&state.pool, &input.token).await {
        Ok(user) => user,
        Err(_) => return reset_error_response(&state, &headers),
    };
    let Some(user_id) = user else {
        return reset_invalid_response(&state, &headers, StatusCode::BAD_REQUEST);
    };
    if !valid_csrf(&headers, &input.csrf, state.secure_cookies) {
        return reset_response(
            &state,
            &headers,
            StatusCode::FORBIDDEN,
            &input.token,
            Some("This form expired. Please try again."),
        );
    }
    if input.password != input.confirm_password {
        return reset_response(
            &state,
            &headers,
            StatusCode::BAD_REQUEST,
            &input.token,
            Some("The new passwords do not match."),
        );
    }
    if input.password.chars().count() < 8 || input.password.len() > 128 {
        return reset_response(
            &state,
            &headers,
            StatusCode::BAD_REQUEST,
            &input.token,
            Some("Password must be at least 8 characters."),
        );
    }
    let permit = match state.hashing.clone().try_acquire_owned() {
        Ok(permit) => permit,
        Err(_) => {
            return reset_response(
                &state,
                &headers,
                StatusCode::TOO_MANY_REQUESTS,
                &input.token,
                Some("Too many attempts. Please wait a minute and try again."),
            );
        }
    };
    let password = input.password.clone();
    let hash = match tokio::task::spawn_blocking(move || {
        let _permit = permit;
        super::hash_password(&password)
    })
    .await
    {
        Ok(Ok(hash)) => hash,
        _ => return reset_error_response(&state, &headers),
    };
    let result: Result<bool, sqlx::Error> = async {
        let mut tx = state.pool.begin().await?;
        let locked: Option<u64> = sqlx::query_scalar(&crate::db::sql(
            "SELECT user_id FROM password_resets WHERE token_hash = ? AND expires_at > UTC_TIMESTAMP() FOR UPDATE",
        ))
        .bind(token_hash(&input.token))
        .fetch_optional(&mut *tx)
        .await?;
        let Some(user_id) = locked.filter(|id| *id == user_id) else {
            return Ok(false);
        };
        sqlx::query(&crate::db::sql("UPDATE users SET password_hash = ? WHERE id = ?"))
            .bind(hash)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(&crate::db::sql("DELETE FROM sessions WHERE user_id = ?"))
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(&crate::db::sql("DELETE FROM password_resets WHERE user_id = ?"))
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(true)
    }
    .await;
    match result {
        Ok(true) => redirect(&headers, "/ord-manage/login?reset=1"),
        Ok(false) => reset_invalid_response(&state, &headers, StatusCode::BAD_REQUEST),
        Err(_) => reset_error_response(&state, &headers),
    }
}

fn sidebar_icon(path: &str) -> String {
    format!(r#"<svg viewBox="0 0 24 24" aria-hidden="true"><path d="{path}"/></svg>"#)
}

/// Which sidebar entries are marked active: a collection and/or a plugin page.
struct SidebarSelection<'a> {
    collection: Option<u64>,
    plugin: Option<&'a str>,
}

fn dashboard_sidebar(
    user: &User,
    token: &str,
    section: &str,
    site: Option<&super::workspaces::WorkspaceSummary>,
    collections: &[(u64, String, String)],
    selection: SidebarSelection<'_>,
    plugin_items: &[super::plugins::PluginNav],
) -> String {
    let dashboard_active = if section == "Dashboard" {
        " active"
    } else {
        ""
    };
    let sites = matches!(
        section,
        "Workspaces" | "Add workspace" | "Edit workspace" | "Workspace settings"
    );
    let sites_active = if sites { " active" } else { "" };
    let sites_current = if sites { " aria-current=\"page\"" } else { "" };
    let dashboard_current = if section == "Dashboard" {
        " aria-current=\"page\""
    } else {
        ""
    };
    let username = escape(&user.username);
    let email = escape(&user.email);
    let initial = escape(
        &user
            .username
            .chars()
            .next()
            .unwrap_or('U')
            .to_uppercase()
            .to_string(),
    );
    let (site_name, site_subtext) = site
        .map_or(("No workspace selected", "Choose a workspace"), |site| {
            (site.title.as_str(), "Open workspaces")
        });
    let site_name = escape(site_name);
    let dashboard_icon = sidebar_icon("M3 3h7v7H3zM14 3h7v7h-7zM3 14h7v7H3zM14 14h7v7h-7z");
    let cog_path = "M12.22 2h-.44a2 2 0 0 0-2 2v.18a2 2 0 0 1-1 1.73l-.43.25a2 2 0 0 1-2 0l-.15-.08a2 2 0 0 0-2.73.73l-.22.38a2 2 0 0 0 .73 2.73l.15.1a2 2 0 0 1 1 1.72v.51a2 2 0 0 1-1 1.74l-.15.09a2 2 0 0 0-.73 2.73l.22.38a2 2 0 0 0 2.73.73l.15-.08a2 2 0 0 1 2 0l.43.25a2 2 0 0 1 1 1.73V20a2 2 0 0 0 2 2h.44a2 2 0 0 0 2-2v-.18a2 2 0 0 1 1-1.73l.43-.25a2 2 0 0 1 2 0l.15.08a2 2 0 0 0 2.73-.73l.22-.39a2 2 0 0 0-.73-2.73l-.15-.08a2 2 0 0 1-1-1.74v-.5a2 2 0 0 1 1-1.74l.15-.09a2 2 0 0 0 .73-2.73l-.22-.38a2 2 0 0 0-2.73-.73l-.15.08a2 2 0 0 1-2 0l-.43-.25a2 2 0 0 1-1-1.73V4a2 2 0 0 0-2-2zM15 12a3 3 0 1 1-6 0 3 3 0 0 1 6 0z";
    let settings_icon = sidebar_icon(cog_path);
    let mut upcoming = String::new();
    for (label, path) in [
        (
            "Users",
            "M16 21v-2a4 4 0 0 0-4-4H6a4 4 0 0 0-4 4v2M13 7a4 4 0 1 1-8 0 4 4 0 0 1 8 0M17 3a4 4 0 0 1 0 8M22 21v-2a4 4 0 0 0-3-4",
        ),
        ("Settings", cog_path),
    ] {
        upcoming.push_str(&format!(r#"<button class="workspace-nav-item" type="button" disabled title="Coming soon">{}<span>{label}</span><span class="nav-soon">Soon</span></button>"#, sidebar_icon(path)));
    }
    let types_active = if section == "Content types" {
        " active"
    } else {
        ""
    };
    let types_current = if section == "Content types" {
        " aria-current=\"page\""
    } else {
        ""
    };
    let content_icon = sidebar_icon("M5 3h10l4 4v14H5zM14 3v5h5M8 12h8M8 16h6");
    let media_icon = sidebar_icon("M3 3h18v18H3zM3 17l6-6 5 5 3-3 4 4M15 7h2");
    let media_active = if section == "Media" { " active" } else { "" };
    let media_current = if section == "Media" {
        " aria-current=\"page\""
    } else {
        ""
    };
    let themes_icon = sidebar_icon(
        "m14.622 17.897-10.68-2.913M18.376 2.622a1 1 0 1 1 3.002 3.002L17.36 9.643a.5.5 0 0 0 0 .707l.944.944a2.41 2.41 0 0 1 0 3.408l-.944.944a.5.5 0 0 1-.707 0L8.354 7.348a.5.5 0 0 1 0-.707l.944-.944a2.41 2.41 0 0 1 3.408 0l.944.944a.5.5 0 0 0 .707 0zM9 8c-1.804 2.71-3.97 3.46-6.583 3.948a.507.507 0 0 0-.302.819l7.32 8.883a1 1 0 0 0 1.185.204C12.735 20.405 16 16.792 16 15",
    );
    let themes_active = if section == "Themes" { " active" } else { "" };
    let themes_current = if section == "Themes" {
        " aria-current=\"page\""
    } else {
        ""
    };
    let customizer_icon =
        sidebar_icon("M4 21v-7M4 10V3M12 21v-9M12 8V3M20 21v-5M20 12V3M1 14h6M9 8h6M17 16h6");
    let customizer_active = if section == "Customizer" {
        " active"
    } else {
        ""
    };
    let customizer_current = if section == "Customizer" {
        " aria-current=\"page\""
    } else {
        ""
    };
    let menus_icon = sidebar_icon("M4 5h16M4 12h16M4 19h16");
    let menus_active = if section == "Menus" { " active" } else { "" };
    let menus_current = if section == "Menus" {
        " aria-current=\"page\""
    } else {
        ""
    };
    let plugins_icon = sidebar_icon("M12 22v-5M9 8V2M15 8V2M18 8v5a6 6 0 0 1-6 6 6 6 0 0 1-6-6V8Z");
    let plugins_active = if section == "Plugins" { " active" } else { "" };
    let plugins_current = if section == "Plugins" {
        " aria-current=\"page\""
    } else {
        ""
    };
    let mut plugin_links = String::new();
    for item in plugin_items {
        let item_active = selection.plugin == Some(item.id.as_str());
        let item_active_class = if item_active { " active" } else { "" };
        let item_current = if item_active {
            " aria-current=\"page\""
        } else {
            ""
        };
        plugin_links.push_str(&format!(
            r#"<div class="nav-plugin-group"><a class="workspace-nav-item nav-plugin{item_active_class}" href="{}"{item_current}>{plugins_icon}<span class="collection-nav-name">{}</span></a>"#,
            escape(&item.url),
            escape(&item.label)
        ));
        if section == "Plugins" || item_active {
            for (label, url) in &item.children {
                plugin_links.push_str(&format!(
                    r#"<a class="workspace-nav-item nav-plugin-child" href="{}"><span class="collection-nav-name">{}</span></a>"#,
                    escape(url),
                    escape(label)
                ));
            }
        }
        plugin_links.push_str("</div>");
    }
    let plugins_nav = if plugin_links.is_empty() {
        format!(
            r#"<a class="workspace-nav-item{plugins_active}" href="/ord-manage/plugins"{plugins_current}>{plugins_icon}<span>Plugins</span></a>"#
        )
    } else {
        format!(
            r#"<div class="nav-plugin-row"><a class="workspace-nav-item{plugins_active}" href="/ord-manage/plugins"{plugins_current}>{plugins_icon}<span>Plugins</span></a><button class="nav-plugin-toggle" type="button" data-plugin-toggle aria-expanded="true" aria-controls="nav-plugin-items" aria-label="Toggle plugins navigation">{}</button></div><div class="nav-plugin-items" id="nav-plugin-items">{plugin_links}</div>"#,
            sidebar_icon("M6 9l6 6 6-6")
        )
    };
    let mut collection_links = String::new();
    for (id, name, icon) in collections {
        let name = escape(name);
        let icon = super::icons::svg(icon);
        let active = if selection.collection == Some(*id) {
            " active"
        } else {
            ""
        };
        let current = if selection.collection == Some(*id) {
            " aria-current=\"page\""
        } else {
            ""
        };
        collection_links.push_str(&format!(r#"<a class="workspace-nav-item{active}" href="/ord-manage/content-types/{id}/entries"{current}>{icon}<span class="collection-nav-name">{name}</span></a>"#));
    }
    if !collection_links.is_empty() {
        collection_links =
            format!(r#"<p class="workspace-nav-label mt-7">Collections</p>{collection_links}"#);
    }
    let updates_active = if section == "Updates" { " active" } else { "" };
    let updates_current = if section == "Updates" {
        " aria-current=\"page\""
    } else {
        ""
    };
    let updates_link = format!(
        r#"<p class="workspace-nav-label mt-7">System</p><a class="workspace-nav-item{updates_active}" href="/ord-manage/updates"{updates_current}>{settings_icon}<span>Updates</span></a>"#
    );
    let site_avatar = site.map_or_else(
        || String::from("<span class=\"workspace-avatar\">O</span>"),
        |site| {
            if site.has_icon {
                format!(
                    "<img src=\"/ord-manage/workspaces/{}/favicon\" width=\"36\" height=\"36\" alt=\"\">",
                    site.id
                )
            } else {
                format!(
                    "<span class=\"workspace-avatar\">{}</span>",
                    escape(
                        &site
                            .title
                            .chars()
                            .next()
                            .unwrap_or('S')
                            .to_uppercase()
                            .to_string()
                    )
                )
            }
        },
    );
    format!(
        r##"<aside id="dashboard-sidebar" class="workspace-sidebar" aria-label="Workspace sidebar">
<div class="workspace-brand"><a href="/ord-manage/" aria-label="ORD dashboard"><img src="/assets/ord-logo.webp" width="124" height="42" alt="ORD"></a><button class="sidebar-close" type="button" data-sidebar-close aria-label="Close navigation">{}</button></div>
<a class="workspace-switcher" href="/ord-manage/workspaces" title="Switch workspace">{site_avatar}<div><strong class="block text-white">{site_name}</strong><span>{site_subtext}</span></div></a>
<nav aria-label="Main navigation"><p class="workspace-nav-label">Workspace</p><a class="workspace-nav-item{dashboard_active}" href="/ord-manage/"{dashboard_current}>{dashboard_icon}<span>Dashboard</span></a><a class="workspace-nav-item{sites_active}" href="/ord-manage/workspaces"{sites_current}>{dashboard_icon}<span>Workspaces</span></a><a class="workspace-nav-item{types_active}" href="/ord-manage/content-types"{types_current}>{content_icon}<span>Content types</span></a>{collection_links}<p class="workspace-nav-label mt-7">Manage website</p><a class="workspace-nav-item{media_active}" href="/ord-manage/media"{media_current}>{media_icon}<span>Media</span></a><a class="workspace-nav-item{themes_active}" href="/ord-manage/themes"{themes_current}>{themes_icon}<span>Themes</span></a><a class="workspace-nav-item{customizer_active}" href="/ord-manage/customizer"{customizer_current}>{customizer_icon}<span>Customizer</span></a><a class="workspace-nav-item{menus_active}" href="/ord-manage/menus"{menus_current}>{menus_icon}<span>Menus</span></a>{plugins_nav}{upcoming}{updates_link}</nav>
<div class="workspace-sidebar-bottom"><a class="workspace-user" href="/ord-manage/account" title="Account settings"><span class="workspace-avatar">{initial}</span><span><strong>{username}</strong><small>{email}</small></span>{settings_icon}</a>
<form method="post" action="/ord-manage/logout" hx-post="/ord-manage/logout" hx-target="#logout-message" hx-disabled-elt="find button"><input type="hidden" name="csrf" value="{token}"><button class="workspace-nav-item sidebar-signout" type="submit">{}<span>Sign out</span></button><div id="logout-message" role="status"></div></form>
</div>
</aside>"##,
        sidebar_icon("M6 6l12 12M18 6 6 18"),
        sidebar_icon("M9 21H3V3h6M10 12h11M17 8l4 4-4 4")
    )
}

pub(super) async fn workspace_content(
    state: &AppState,
    user: &User,
    token: &str,
    title: &str,
    body: &str,
) -> String {
    workspace_content_inner(
        state,
        user,
        token,
        title,
        title,
        body,
        SidebarSelection {
            collection: None,
            plugin: None,
        },
    )
    .await
}

pub(super) async fn workspace_content_for_collection(
    state: &AppState,
    user: &User,
    token: &str,
    title: &str,
    crumb: &str,
    body: &str,
    selected_collection: Option<u64>,
) -> String {
    workspace_content_inner(
        state,
        user,
        token,
        title,
        crumb,
        body,
        SidebarSelection {
            collection: selected_collection,
            plugin: None,
        },
    )
    .await
}

pub(super) async fn workspace_content_for_plugin(
    state: &AppState,
    user: &User,
    token: &str,
    title: &str,
    body: &str,
    current_plugin: Option<&str>,
) -> String {
    workspace_content_inner(
        state,
        user,
        token,
        title,
        title,
        body,
        SidebarSelection {
            collection: None,
            plugin: current_plugin,
        },
    )
    .await
}

async fn workspace_content_inner(
    state: &AppState,
    user: &User,
    token: &str,
    title: &str,
    crumb: &str,
    body: &str,
    selection: SidebarSelection<'_>,
) -> String {
    let site = super::workspaces::current_workspace(state, user.id).await;
    let collections = if let Some(site) = &site {
        super::content::sidebar_navigation(&state.pool, site.id)
            .await
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let plugin_items = if let Some(site) = &site {
        super::plugins::navigation_items(&state.pool, site.id).await
    } else {
        Vec::new()
    };
    let sidebar = dashboard_sidebar(
        user,
        token,
        title,
        site.as_ref(),
        &collections,
        selection,
        &plugin_items,
    );
    let crumb = escape(crumb);
    let menu_icon = sidebar_icon("M4 6h16M4 12h16M4 18h16");
    let open_site = site.map_or(String::new(), |site| {
        let url = if site.domain.is_empty() {
            format!("/sites/{}", site.id)
        } else {
            format!("https://{}/", site.domain)
        };
        format!(r#"<a class="workspace-top-user" href="{url}" target="_blank" rel="noopener noreferrer"><svg viewBox="0 0 24 24" aria-hidden="true"><path d="M7 17 17 7"/><path d="M8 7h9v9"/></svg>Open website</a>"#)
    });
    format!(
        r#"<div class="workspace-shell" hx-history="false">{sidebar}<button class="sidebar-backdrop" type="button" data-sidebar-close aria-label="Close navigation" hidden></button><div class="workspace-content"><header class="workspace-topbar"><button class="sidebar-toggle" type="button" data-sidebar-toggle aria-controls="dashboard-sidebar" aria-expanded="false" aria-label="Open navigation" hidden>{menu_icon}</button><span>Workspace <span class="breadcrumb-divider">/</span> <strong>{crumb}</strong></span>{open_site}</header><main class="workspace-main">{body}<footer class="workspace-footer"><span>ORD CMS</span><div class="flex flex-wrap items-center justify-end gap-x-6 gap-y-2"><span>Organize. Refine. Deliver</span><a class="workspace-credit" href="https://www.thecodeoptimist.com" target="_blank" rel="noopener noreferrer">a product by <span>Codeoptimist</span><img src="/assets/codeoptimist.webp" width="14" height="17" alt=""></a></div></footer></main></div></div>"#
    )
}

async fn dashboard_content(state: &AppState, user: &User, token: &str) -> String {
    let username = escape(&user.username);
    let email = escape(&user.email);
    let initial = user
        .username
        .chars()
        .next()
        .map(|c| c.to_ascii_uppercase())
        .unwrap_or('U');
    let format_date = |raw: Option<&str>, with_time: bool| {
        raw.and_then(|raw| chrono::DateTime::parse_from_rfc3339(raw).ok())
            .map(|date| {
                date.format(if with_time {
                    "%d %b %Y, %H:%M UTC"
                } else {
                    "%d %b %Y"
                })
                .to_string()
            })
            .unwrap_or_else(|| escape(raw.unwrap_or("Not yet")))
    };
    let registered = format_date(Some(&user.registered_at), false);
    let login = format_date(user.last_login_at.as_deref(), true);
    let site = super::workspaces::current_workspace(state, user.id).await;
    let widgets = match &site {
        Some(site) => super::plugins::dashboard_widgets(&state.pool, site.id).await,
        None => String::new(),
    };
    let site_card = site.map_or(
        format!(r##"<section class="card dash-card"><div class="dash-card-head"><span class="dash-tile">{}</span><div><p class="eyebrow">A fresh start</p><h2>No workspace selected</h2></div></div><p class="dash-card-text">Create your first site or choose one from the workspace list.</p><a class="site-action" href="/ord-manage/workspaces">Choose a workspace</a></section>"##, sidebar_icon("M12 5v14M5 12h14")),
        |site| format!(r##"<section class="card dash-card"><div class="dash-card-head"><span class="dash-tile">{}</span><div><p class="eyebrow">Active workspace</p><h2>{}</h2></div></div><p class="dash-card-text">Manage collections and entries from the sidebar.</p><a class="site-action" href="/ord-manage/workspaces/{}">Workspace settings</a></section>"##, sidebar_icon("M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18M3 12h18M12 3c2.5 2.5 3.8 5.6 3.8 9s-1.3 6.5-3.8 9c-2.5-2.5-3.8-5.6-3.8-9S9.5 5.5 12 3z"), escape(&site.title), site.id),
    );
    let body = format!(
        r##"<section class="dashboard">
<div class="dashboard-heading"><div><p class="eyebrow">YOUR WORKSPACE</p><h1>Welcome, {username}.</h1><p class="intro">A clean slate for your next great idea.</p></div>
</div>
<div class="dashboard-grid"><section class="card dash-profile" aria-labelledby="profile-title"><div class="dash-card-head"><span class="dash-avatar">{initial}</span><div><h2 id="profile-title">Your account</h2><p>{email}</p></div></div><dl class="dash-meta"><div><dt>Username</dt><dd class="dash-username">{username}</dd></div><div><dt>Member since</dt><dd><time>{registered}</time></dd></div><div><dt>Last sign in</dt><dd><time>{login}</time></dd></div></dl></section>
{site_card}{widgets}</div>
</section>"##
    );
    workspace_content(state, user, token, "Dashboard", &body).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AccountForm {
    csrf: String,
    username: String,
    email: String,
    current_password: String,
    #[serde(default)]
    new_password: String,
    #[serde(default)]
    confirm_password: String,
}

fn account_panel(user: &User, token: &str, message: Option<(&str, bool)>) -> String {
    let username = escape(&user.username);
    let email = escape(&user.email);
    let message = message
        .map(|(text, success)| {
            format!(
                r#"<p class="message {}" role="{}">{}</p>"#,
                if success { "success" } else { "error" },
                if success { "status" } else { "alert" },
                escape(text)
            )
        })
        .unwrap_or_default();
    let mut passwords = String::new();
    for (id, label, autocomplete, required) in [
        (
            "current_password",
            "Current password",
            "current-password",
            "required",
        ),
        (
            "new_password",
            "New password",
            "new-password",
            "minlength=\"12\"",
        ),
        (
            "confirm_password",
            "Confirm new password",
            "new-password",
            "minlength=\"12\"",
        ),
    ] {
        passwords.push_str(&format!(r#"<label class="text-[16px]" for="{id}">{label}</label><div class="password-field"><input class="h-14 text-[18px]" type="password" id="{id}" name="{id}" autocomplete="{autocomplete}" maxlength="128" {required}><button class="password-toggle" type="button" data-password-toggle aria-controls="{id}" aria-label="Show password" aria-pressed="false" title="Show password" hidden><svg viewBox="0 0 24 24" width="20" height="20" aria-hidden="true"><path d="M2 12s3.5-7 10-7 10 7 10 7-3.5 7-10 7S2 12 2 12Z"/><circle cx="12" cy="12" r="3"/><path class="eye-slash" d="m3 3 18 18"/></svg></button></div>"#));
    }
    format!(
        r##"<section class="card w-full" id="account-panel" aria-labelledby="account-title"><h1 id="account-title" class="text-[32px]">My account</h1><p class="intro">Update your details. Enter your current password to save changes.</p>{message}<form method="post" action="/ord-manage/account" hx-post="/ord-manage/account" hx-target="#account-panel" hx-swap="outerHTML" hx-disabled-elt="find button[type='submit']" hx-history="false"><input type="hidden" name="csrf" value="{token}"><label class="text-[16px]" for="account-username">Username</label><input class="h-14 text-[18px]" id="account-username" name="username" value="{username}" autocomplete="username" minlength="3" maxlength="32" pattern="[A-Za-z0-9_]+" required><label class="text-[16px]" for="account-email">Email address</label><input class="h-14 text-[18px]" id="account-email" type="email" name="email" value="{email}" autocomplete="email" maxlength="254" required><p class="field-hint mt-6">Leave both new-password fields empty to keep your password. A new password must be at least 8 characters.</p>{passwords}<p class="field-hint mt-4">Saving signs out other sessions and refreshes this session.</p><button class="primary text-[18px]" type="submit">Save changes</button></form></section>"##
    )
}

async fn account_response(
    state: &AppState,
    headers: &HeaderMap,
    user: &User,
    status: StatusCode,
    message: Option<(&str, bool)>,
) -> Response {
    let token = csrf_token(headers, state.secure_cookies);
    let panel = account_panel(user, &token, message);
    let body = if is_htmx(headers) {
        panel
    } else {
        document(
            "My account",
            "workspace-page",
            &workspace_content(state, user, &token, "My account", &panel).await,
        )
    };
    (
        status,
        [(
            header::SET_COOKIE,
            csrf_cookie(&token, state.secure_cookies),
        )],
        Html(body),
    )
        .into_response()
}

async fn account_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    match super::me(State(state.clone()), headers.clone()).await {
        Ok(Json(user)) => {
            account_response(
                &state,
                &headers,
                &user,
                StatusCode::OK,
                query.contains_key("saved").then_some((
                    "Your account was updated. Other sessions have been signed out.",
                    true,
                )),
            )
            .await
        }
        Err(error) if error.0 == StatusCode::UNAUTHORIZED => {
            redirect(&headers, "/ord-manage/login")
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

pub(super) async fn update_account(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(input): Form<AccountForm>,
) -> Response {
    let user = match super::me(State(state.clone()), headers.clone()).await {
        Ok(Json(user)) => user,
        Err(error) if error.0 == StatusCode::UNAUTHORIZED => {
            return redirect(&headers, "/ord-manage/login");
        }
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    if !valid_csrf(&headers, &input.csrf, state.secure_cookies) {
        return account_response(
            &state,
            &headers,
            &user,
            StatusCode::FORBIDDEN,
            Some(("This form expired. Refresh and try again.", false)),
        )
        .await;
    }
    if input.new_password != input.confirm_password {
        return account_response(
            &state,
            &headers,
            &user,
            StatusCode::BAD_REQUEST,
            Some(("The new passwords do not match.", false)),
        )
        .await;
    }
    let update = super::AccountUpdate {
        username: input.username.trim().to_owned(),
        email: input.email,
        current_password: input.current_password,
        new_password: input.new_password,
    };
    match super::update_account(&state, &headers, update).await {
        Ok(cookie) => {
            let mut response = redirect(&headers, "/ord-manage/account?saved=1");
            response
                .headers_mut()
                .append(header::SET_COOKIE, cookie.parse().unwrap());
            response
        }
        Err(error) if error.0 == StatusCode::UNAUTHORIZED => {
            redirect(&headers, "/ord-manage/login")
        }
        Err(error) => {
            account_response(&state, &headers, &user, error.0, Some((error.1, false))).await
        }
    }
}

async fn dashboard(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match super::me(State(state.clone()), headers.clone()).await {
        Ok(Json(user)) => {
            let token = csrf_token(&headers, state.secure_cookies);
            ([(header::SET_COOKIE, csrf_cookie(&token, state.secure_cookies))], Html(document("Dashboard", "workspace-page", &dashboard_content(&state, &user, &token).await))).into_response()
        }
        Err(error) if error.0 == StatusCode::UNAUTHORIZED => redirect(&headers, "/ord-manage/login"),
        Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, Html(page("Temporarily unavailable", r#"<section class="card auth-card"><h1>We couldn't load your workspace.</h1><p>Please try again shortly.</p><a href="/ord-manage/">Try again</a></section>"#))).into_response(),
    }
}

async fn logout(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(input): Form<LogoutForm>,
) -> Response {
    if !valid_csrf(&headers, &input.csrf, state.secure_cookies) {
        return logout_error(
            &headers,
            StatusCode::FORBIDDEN,
            "This form expired. Refresh the page and try again.",
        );
    }
    match super::logout(State(state), headers.clone(), Json(serde::de::IgnoredAny)).await {
        Ok(result) => {
            let mut response = redirect(&headers, "/ord-manage/login");
            for value in result.into_response().headers().get_all(header::SET_COOKIE) {
                response
                    .headers_mut()
                    .append(header::SET_COOKIE, value.clone());
            }
            response
        }
        Err(_) => logout_error(
            &headers,
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not sign out. Please try again.",
        ),
    }
}

fn logout_error(headers: &HeaderMap, status: StatusCode, message: &str) -> Response {
    let body = format!(
        r#"<p class="message error" role="alert">{}</p><a href="/ord-manage/">Back to dashboard</a>"#,
        escape(message)
    );
    (
        status,
        Html(if is_htmx(headers) {
            body
        } else {
            page("Sign out", &body)
        }),
    )
        .into_response()
}

pub(super) async fn form_errors(request: Request, next: Next) -> Response {
    let (title, path) = match request.uri().path() {
        "/ord-manage/login" => (Kind::Login.title(), Kind::Login.path()),
        "/ord-manage/register" => (Kind::Register.title(), Kind::Register.path()),
        "/ord-manage/forgot-password" => ("Reset your password", "/ord-manage/forgot-password"),
        "/ord-manage/reset-password" => ("Choose a new password", "/ord-manage/reset-password"),
        _ => return next.run(request).await,
    };
    let headers = request.headers().clone();
    let response = next.run(request).await;
    if response.status().is_client_error()
        && !response
            .headers()
            .get(header::CONTENT_TYPE)
            .is_some_and(|value| value.as_bytes().starts_with(b"text/html"))
    {
        let message = match response.status() {
            StatusCode::TOO_MANY_REQUESTS => {
                "Too many attempts. Please wait a minute and try again."
            }
            StatusCode::PAYLOAD_TOO_LARGE => "The form is too large. Please check your input.",
            _ => "Please complete all fields and submit the form again.",
        };
        let body = format!(
            r#"<section id="auth-panel" class="card auth-card"><h1>{title}</h1><p class="message error" role="alert">{message}</p><a href="{path}">Back to form</a></section>"#
        );
        return (
            response.status(),
            Html(if is_htmx(&headers) {
                body
            } else {
                auth_page_titled(title, &body)
            }),
        )
            .into_response();
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{Body, to_bytes};
    use sqlx::mysql::MySqlPoolOptions;
    use tower::ServiceExt;

    async fn request(
        app: &Router,
        method: &str,
        path: &str,
        body: &str,
        cookie: Option<&str>,
        htmx: bool,
    ) -> (StatusCode, HeaderMap, String) {
        let mut request = axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        if let Some(cookie) = cookie {
            request = request.header(header::COOKIE, cookie);
        }
        if htmx {
            request = request.header("hx-request", "true");
        }
        let response = app
            .clone()
            .oneshot(request.body(Body::from(body.to_owned())).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let body = String::from_utf8(
            to_bytes(response.into_body(), 131072)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        (status, headers, body)
    }

    fn test_state() -> super::super::AppState {
        super::super::AppState {
            pool: MySqlPoolOptions::new()
                .acquire_timeout(std::time::Duration::from_millis(50))
                .connect_lazy("mysql://unused:unused@127.0.0.1:1/unused")
                .unwrap(),
            secure_cookies: true,
            dummy_hash: String::new(),
            hashing: std::sync::Arc::new(tokio::sync::Semaphore::new(4)),
            attempts: std::sync::Arc::new(std::sync::Mutex::new(HashMap::new())),
        }
    }

    async fn app() -> Router {
        super::super::router(test_state().pool, true).await.unwrap()
    }

    fn cookie(headers: &HeaderMap, name: &str) -> String {
        headers
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .find(|value| value.starts_with(&format!("{name}=")))
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned()
    }

    #[test]
    fn analytics_policy_requires_a_response_nonce() {
        assert!(
            content_policy(None, false, true)
                .to_str()
                .unwrap()
                .contains("https://lh3.googleusercontent.com")
        );
        let standard = content_policy(None, false, false);
        assert!(!standard.to_str().unwrap().contains("googleusercontent"));
        let standard = standard.to_str().unwrap();
        assert!(standard.contains("script-src 'self';"));
        assert!(!standard.contains("google"));
        let policy = content_policy(Some(&AnalyticsNonce("abcd".to_owned())), false, false);
        let policy = policy.to_str().unwrap();
        assert!(policy.contains("script-src 'self' 'nonce-abcd';"));
        assert!(policy.contains(
            "connect-src 'self' https://www.googletagmanager.com https://*.google-analytics.com"
        ));
        assert!(!policy.contains("unsafe-inline"));
        assert!(!policy.contains("unsafe-eval"));
        assert!(policy.contains("style-src 'self';"));
    }

    #[test]
    fn recaptcha_policy_is_scoped_and_compatible_with_analytics() {
        for analytics in [None, Some(AnalyticsNonce("abcd".to_owned()))] {
            let policy = content_policy(analytics.as_ref(), true, false);
            let policy = policy.to_str().unwrap();
            assert!(policy.contains("https://www.gstatic.com/recaptcha/"));
            assert!(policy.contains("frame-src 'self' https://www.google.com/recaptcha/ https://recaptcha.google.com/recaptcha/;"));
            assert_eq!(policy.contains("'nonce-abcd'"), analytics.is_some());
            assert!(!policy.contains("unsafe-inline") && !policy.contains("unsafe-eval"));
            assert!(
                !content_policy(analytics.as_ref(), false, false)
                    .to_str()
                    .unwrap()
                    .contains("/recaptcha/")
            );
        }
    }

    #[tokio::test]
    async fn authenticated_dashboard_has_sidebar() {
        let user = User {
            id: 1,
            username: "alice".into(),
            email: "alice@example.com".into(),
            registered_at: "2026-12-25T00:00:00Z".into(),
            last_login_at: None,
        };
        let html = dashboard_content(&test_state(), &user, "test-csrf").await;
        assert!(html.contains("id=\"dashboard-sidebar\""));
        assert!(html.contains("aria-label=\"Main navigation\""));
        assert!(html.contains("data-sidebar-toggle"));
        assert!(html.contains("aria-expanded=\"false\""));
        assert!(html.contains("aria-current=\"page\""));
        assert!(html.contains("href=\"/ord-manage/account\""));
        assert!(html.contains("href=\"/ord-manage/media\""));
        assert!(html.contains("disabled title=\"Coming soon\""));
        assert!(html.contains("action=\"/ord-manage/logout\""));
        assert_eq!(html.matches("id=\"logout-message\"").count(), 1);
        assert!(html.contains("value=\"test-csrf\""));
        for item in [
            "Content",
            "Media",
            "Menus",
            "Users",
            "Content types",
            "Settings",
        ] {
            assert!(html.contains(item));
        }
        assert!(!html.contains("Tools &amp; integrations"));
        assert!(!html.contains("Tools & integrations"));
    }

    #[test]
    fn updates_navigation_is_available_to_every_user() {
        for id in [1, 42, u64::MAX] {
            let user = User {
                id,
                username: "member".into(),
                email: "member@example.com".into(),
                registered_at: String::new(),
                last_login_at: None,
            };
            let html = dashboard_sidebar(
                &user,
                "test-csrf",
                "Updates",
                None,
                &[],
                SidebarSelection {
                    collection: None,
                    plugin: None,
                },
                &[],
            );
            assert!(html.contains("class=\"workspace-nav-item active\" href=\"/ord-manage/updates\" aria-current=\"page\""));
        }
    }

    #[test]
    fn sidebar_marks_active_plugin_and_groups_items() {
        let user = User {
            id: 1,
            username: "member".into(),
            email: "member@example.com".into(),
            registered_at: String::new(),
            last_login_at: None,
        };
        let items = vec![
            crate::auth::plugins::PluginNav {
                id: "ord-mail".into(),
                label: "Mail".into(),
                url: "/ord-manage/plugins/ord-mail/settings".into(),
                children: vec![],
            },
            crate::auth::plugins::PluginNav {
                id: "ord-forms".into(),
                label: "Forms".into(),
                url: "/ord-manage/forms".into(),
                children: vec![("Submissions".into(), "/ord-manage/forms/submissions".into())],
            },
        ];
        let html = dashboard_sidebar(
            &user,
            "test-csrf",
            "Ord Mail",
            None,
            &[],
            SidebarSelection {
                collection: None,
                plugin: Some("ord-mail"),
            },
            &items,
        );
        assert!(html.contains("class=\"workspace-nav-item nav-plugin active\" href=\"/ord-manage/plugins/ord-mail/settings\" aria-current=\"page\""));
        assert_eq!(html.matches("nav-plugin-group").count(), 2);
        // Inactive plugins keep their children collapsed.
        assert!(!html.contains("/ord-manage/forms/submissions"));

        let html = dashboard_sidebar(
            &user,
            "test-csrf",
            "Plugins",
            None,
            &[],
            SidebarSelection {
                collection: None,
                plugin: None,
            },
            &items,
        );
        assert!(html.contains("/ord-manage/forms/submissions"));
        assert!(!html.contains("nav-plugin active"));
    }

    #[test]
    fn admin_blocks_use_full_width() {
        let user = User {
            id: 1,
            username: "alice".into(),
            email: "alice@example.com".into(),
            registered_at: String::new(),
            last_login_at: None,
        };
        assert!(!account_panel(&user, "test-csrf", None).contains("max-w-"));
        let styles = include_str!("../assets/css/styles.css");
        assert!(styles.contains(".dashboard { width: 100%; margin: 0; }"));
        assert!(
            styles.contains(
                ".dashboard-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(320px, 1fr));"
            )
        );
    }

    #[tokio::test]
    async fn pages_assets_and_dashboard_protection() {
        let app = app().await;
        for path in ["/ord-manage/login", "/ord-manage/register"] {
            let (status, headers, body) = request(&app, "GET", path, "", None, false).await;
            assert_eq!(status, StatusCode::OK);
            assert!(body.starts_with("<!doctype html>"));
            assert!(body.contains("class=\"auth-layout\""));
            assert!(body.contains("class=\"auth-story\""));
            assert!(!body.contains("story-content"));
            assert!(!body.contains("workspace-preview"));
            assert!(!body.contains("Your vision."));
            assert!(!body.contains("story-title"));
            assert!(!body.contains("YOUR ORD WORKSPACE"));
            assert!(!body.contains("Your ideas deserve a good home."));
            assert!(!body.contains("Built for your next chapter."));
            assert!(!body.contains("Your workspace starts here"));
            assert!(!body.contains("form-icon"));
            assert!(!body.contains("Simple. Focused. Yours."));
            assert!(body.contains("Organize. Refine. Deliver"));
            assert!(body.contains("a product by"));
            assert!(body.contains("href=\"https://www.thecodeoptimist.com\""));
            assert!(body.contains("src=\"/assets/codeoptimist.webp\""));
            assert!(body.contains("data-ga-event=\"codeoptimist_click\""));
            assert!(body.contains("items-center justify-end gap-1 whitespace-nowrap"));
            assert!(body.contains("Codeoptimist"));
            assert!(body.contains("text-[18px]"));
            assert!(body.contains("/assets/ord-logo.webp"));
            assert!(body.contains("href=\"/assets/favicon.png\""));
            assert!(body.contains("aria-label=\"Account access\""));
            assert!(body.contains(&format!("hx-post=\"{path}\"")));
            assert!(body.contains("name=\"csrf\""));
            if path == "/ord-manage/login" {
                assert!(body.contains("Email or username"));
                assert!(body.contains("name=\"identifier\" type=\"text\""));
                assert!(body.contains("href=\"/ord-manage/forgot-password\""));
            } else {
                assert!(body.contains("name=\"email\" type=\"email\""));
            }
            assert!(body.contains("src=\"/assets/htmx-2.0.4.min.js\""));
            assert!(body.contains("src=\"/assets/site.js\""));
            assert!(!body.contains("src=\"https://"));
            assert!(!body.contains("https://cdn."));
            assert!(body.contains("data-password-toggle"));
            assert!(body.contains("aria-label=\"Show password\""));
            assert!(body.contains("aria-controls=\"password\""));
            assert!(body.contains("aria-pressed=\"false\""));
            assert!(body.contains("hx-disabled-elt=\"find button[type='submit']\""));
            assert_eq!(headers[header::CACHE_CONTROL], "no-store");
            assert!(headers.contains_key(header::CONTENT_SECURITY_POLICY));
            let cookie = headers[header::SET_COOKIE].to_str().unwrap();
            assert!(cookie.starts_with("__Host-ord_csrf="));
            assert!(cookie.contains("HttpOnly; SameSite=Strict; Secure"));
        }
        let (status, headers, _) = request(&app, "GET", "/ord-manage/", "", None, false).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(headers[header::LOCATION], "/ord-manage/login");
        let (status, headers, _) =
            request(&app, "GET", "/ord-manage/dashboard", "", None, true).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["hx-redirect"], "/ord-manage/login");
        let (status, headers, body) =
            request(&app, "GET", "/assets/site.css", "", None, false).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CONTENT_TYPE], "text/css; charset=utf-8");
        assert!(body.contains("@media"));
        for path in ["/assets/htmx-2.0.4.min.js", "/assets/site.js"] {
            let (status, headers, body) = request(&app, "GET", path, "", None, false).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(
                headers[header::CONTENT_TYPE],
                "text/javascript; charset=utf-8"
            );
            assert!(
                headers[header::CONTENT_SECURITY_POLICY]
                    .to_str()
                    .unwrap()
                    .contains("script-src 'self';")
            );
            assert!(!body.is_empty());
            if path.contains("htmx") {
                assert!(body.contains("2.0.4"));
            }
        }
    }

    #[tokio::test]
    async fn design_assets_are_served_locally() {
        let app = app().await;
        for (path, content_type, signature) in [
            (
                "/assets/ord-logo.png",
                "image/png",
                b"\x89PNG\r\n\x1a\n".as_slice(),
            ),
            (
                "/assets/codeoptimist.png",
                "image/png",
                b"\x89PNG\r\n\x1a\n".as_slice(),
            ),
            ("/assets/ord-logo.webp", "image/webp", b"RIFF".as_slice()),
            (
                "/assets/codeoptimist.webp",
                "image/webp",
                b"RIFF".as_slice(),
            ),
            (
                "/assets/favicon.png",
                "image/png",
                b"\x89PNG\r\n\x1a\n".as_slice(),
            ),
            ("/favicon.ico", "image/png", b"\x89PNG\r\n\x1a\n".as_slice()),
            ("/assets/fonts/400.woff", "font/woff", b"wOFF".as_slice()),
            ("/assets/fonts/600.woff", "font/woff", b"wOFF".as_slice()),
            ("/assets/fonts/700.woff", "font/woff", b"wOFF".as_slice()),
        ] {
            let response = app
                .clone()
                .oneshot(
                    axum::http::Request::builder()
                        .uri(path)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers()[header::CONTENT_TYPE], content_type);
            let bytes = to_bytes(response.into_body(), 131072).await.unwrap();
            assert!(bytes.starts_with(signature));
        }
        assert_eq!(
            request(&app, "GET", "/assets/fonts/unknown", "", None, false)
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        let (_, _, license) = request(
            &app,
            "GET",
            "/assets/design-assets-LICENSE.txt",
            "",
            None,
            false,
        )
        .await;
        assert!(license.contains("Open Sans"));
        assert!(license.contains("Apache License"));
    }

    #[tokio::test]
    async fn forgot_and_reset_password_pages() {
        let app = app().await;
        let (status, headers, body) =
            request(&app, "GET", "/ord-manage/forgot-password", "", None, false).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.starts_with("<!doctype html>"));
        assert!(body.contains("id=\"auth-panel\""));
        assert!(body.contains("Send reset link"));
        assert!(body.contains("name=\"identifier\""));
        assert!(body.contains("hx-post=\"/ord-manage/forgot-password\""));
        assert!(body.contains("href=\"/ord-manage/login\""));
        let cookie = cookie(&headers, "__Host-ord_csrf");
        let token = cookie.split_once('=').unwrap().1;
        let (status, _, body) = request(
            &app,
            "POST",
            "/ord-manage/forgot-password",
            "identifier=alice&csrf=bad",
            None,
            true,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(body.contains("This form expired"));
        let (status, _, body) = request(
            &app,
            "POST",
            "/ord-manage/forgot-password",
            &format!("identifier=not%20valid&csrf={token}"),
            Some(&cookie),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body.contains("Enter a valid email address or username"));
        // A valid identifier returns the same notice whether or not the
        // account exists (here the database is unreachable anyway).
        let (status, _, body) = request(
            &app,
            "POST",
            "/ord-manage/forgot-password",
            &format!("identifier=alice%40example.com&csrf={token}"),
            Some(&cookie),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("If an account matches"));
        assert!(!body.contains("<!doctype"));

        let (status, _, body) =
            request(&app, "GET", "/ord-manage/reset-password", "", None, false).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("This reset link isn't valid"));
        assert!(body.contains("/ord-manage/forgot-password"));
        let (status, _, body) = request(
            &app,
            "GET",
            "/ord-manage/reset-password?token=abc",
            "",
            None,
            false,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("This reset link isn't valid"));
        // A well-formed token reaches the (unreachable) database.
        let token64 = "a".repeat(64);
        let (status, _, _) = request(
            &app,
            "GET",
            &format!("/ord-manage/reset-password?token={token64}"),
            "",
            None,
            false,
        )
        .await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        let (status, _, body) = request(
            &app,
            "POST",
            "/ord-manage/reset-password",
            "token=abc&password=long-enough-password&confirm_password=long-enough-password&csrf=x",
            None,
            true,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body.contains("This reset link isn't valid"));
        let (status, _, _) = request(
            &app,
            "POST",
            "/ord-manage/reset-password",
            &format!("token={token64}&password=long-enough-password&confirm_password=long-enough-password&csrf=x"),
            None,
            true,
        )
        .await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[tokio::test]
    async fn csrf_validation_and_html_errors() {
        let app = app().await;
        let (_, headers, _) = request(&app, "GET", "/ord-manage/login", "", None, false).await;
        let cookie = cookie(&headers, "__Host-ord_csrf");
        let token = cookie.split_once('=').unwrap().1;
        let input = format!("email=bad%20email&password=not-a-real-password&csrf={token}");
        let (status, _, body) =
            request(&app, "POST", "/ord-manage/login", &input, None, true).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(!body.contains("<!doctype"));
        assert!(body.contains("This form expired"));
        assert!(!body.contains("not-a-real-password"));
        let (status, _, body) = request(
            &app,
            "POST",
            "/ord-manage/login",
            &input,
            Some(&cookie),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(body.contains("Invalid email/username or password"));
        let (status, _, body) = request(
            &app,
            "POST",
            "/ord-manage/login",
            &input,
            Some(&cookie),
            false,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(body.starts_with("<!doctype html>"));
        let (status, _, body) = request(
            &app,
            "POST",
            "/ord-manage/register",
            &format!("{input}&username=alice"),
            Some(&cookie),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body.contains("Provide a valid email address"));
        let (status, _, _) = request(
            &app,
            "POST",
            "/ord-manage/logout",
            "csrf=wrong",
            Some(&cookie),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _, body) = request(
            &app,
            "POST",
            "/ord-manage/register",
            "email=bad",
            Some(&cookie),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(body.contains("Back to form"));
        let (status, _, body) = request(
            &app,
            "POST",
            "/ord-manage/login",
            &"x".repeat(5000),
            Some(&cookie),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        assert!(body.contains("The form is too large"));
    }

    #[tokio::test]
    async fn form_rate_limit_returns_html() {
        let app = app().await;
        for _ in 0..20 {
            request(&app, "POST", "/ord-manage/login", "", None, true).await;
        }
        let (status, headers, body) =
            request(&app, "POST", "/ord-manage/register", "", None, true).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert!(
            headers[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .starts_with("text/html")
        );
        assert!(body.contains("Too many attempts"));
    }

    #[tokio::test]
    async fn escapes_user_content_and_validates_csrf_cookies() {
        let malicious = "\"><script>alert('x')</script>&";
        let panel = form_panel(
            Kind::Register,
            "safe-token",
            Some(malicious),
            None,
            malicious,
            malicious,
        );
        assert!(!panel.contains("<script>"));
        assert!(panel.contains("&lt;script&gt;"));
        let user = User {
            id: 1,
            email: malicious.into(),
            username: malicious.into(),
            registered_at: malicious.into(),
            last_login_at: None,
        };
        assert!(
            !dashboard_content(&test_state(), &user, "safe-token")
                .await
                .contains("<script>")
        );
        assert!(!account_panel(&user, "safe-token", Some((malicious, false))).contains("<script>"));
        let mut headers = HeaderMap::new();
        let token = new_token();
        headers.insert(
            header::COOKIE,
            format!("__Host-ord_csrf={token}").parse().unwrap(),
        );
        assert!(valid_csrf(&headers, &token, true));
        assert!(!valid_csrf(&headers, &new_token(), true));
        assert!(!valid_csrf(&headers, &token, false));
        assert_eq!(csrf_token(&headers, true), token);
    }

    #[tokio::test]
    #[ignore = "requires a dedicated MySQL database in TEST_DATABASE_URL"]
    async fn mysql_account_updates() {
        let pool = MySqlPoolOptions::new()
            .connect(&std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL required"))
            .await
            .unwrap();
        super::super::initialize(&pool).await.unwrap();
        let app = super::super::router(pool.clone(), true).await.unwrap();
        assert_eq!(
            request(&app, "GET", "/ord-manage/account", "", None, false)
                .await
                .0,
            StatusCode::SEE_OTHER
        );
        let username = format!("acct_{}", &new_token()[..16]);
        let other = format!("other_{}", &new_token()[..16]);
        let (_, headers, _) = request(&app, "GET", "/ord-manage/register", "", None, false).await;
        let csrf = cookie(&headers, "__Host-ord_csrf");
        let token = csrf.split_once('=').unwrap().1;
        for name in [&username, &other] {
            let input = format!(
                "username={name}&email={name}%40example.com&password=long-test-password&csrf={token}"
            );
            assert_eq!(
                request(
                    &app,
                    "POST",
                    "/ord-manage/register",
                    &input,
                    Some(&csrf),
                    true
                )
                .await
                .0,
                StatusCode::OK
            );
        }
        let login = format!("identifier={username}&password=long-test-password&csrf={token}");
        let (_, headers, _) =
            request(&app, "POST", "/ord-manage/login", &login, Some(&csrf), true).await;
        let session = cookie(&headers, "ord_session");
        let cookies = format!("{session}; {csrf}");
        let (_, second_headers, _) =
            request(&app, "POST", "/ord-manage/login", &login, Some(&csrf), true).await;
        let second_session = cookie(&second_headers, "ord_session");
        let (status, _, body) = request(
            &app,
            "GET",
            "/ord-manage/account",
            "",
            Some(&cookies),
            false,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("name=\"current_password\""));
        assert!(body.contains("name=\"new_password\""));
        assert!(body.contains("class=\"workspace-user\" href=\"/ord-manage/account\""));
        assert!(!body.contains("class=\"workspace-nav-item active\" href=\"/ord-manage/account\""));
        assert!(
            !dashboard_sidebar(
                &User {
                    id: 1,
                    email: "x@example.com".into(),
                    username: "test".into(),
                    registered_at: "".into(),
                    last_login_at: None
                },
                token,
                "My account",
                None,
                &[],
                SidebarSelection {
                    collection: None,
                    plugin: None
                },
                &[]
            )
            .contains("workspace-credit")
        );
        let base = format!(
            "username={username}&email={username}%40example.com&current_password=long-test-password&csrf={token}"
        );
        for (input, expected) in [
            (
                base.replace(&format!("csrf={token}"), "csrf=wrong"),
                StatusCode::FORBIDDEN,
            ),
            (
                base.replace(
                    "current_password=long-test-password",
                    "current_password=wrong",
                ),
                StatusCode::FORBIDDEN,
            ),
            (
                format!("{base}&new_password=new-long-password&confirm_password=mismatch"),
                StatusCode::BAD_REQUEST,
            ),
            (
                format!("{base}&new_password=short&confirm_password=short"),
                StatusCode::BAD_REQUEST,
            ),
            (
                base.replace(&format!("email={username}%40example.com"), "email=bad"),
                StatusCode::BAD_REQUEST,
            ),
            (
                base.replace(&format!("username={username}"), "username=bad!"),
                StatusCode::BAD_REQUEST,
            ),
            (
                base.replace(
                    &format!("username={username}"),
                    &format!("username={other}"),
                ),
                StatusCode::CONFLICT,
            ),
            (
                base.replace(
                    &format!("email={username}%40example.com"),
                    &format!("email={other}%40example.com"),
                ),
                StatusCode::CONFLICT,
            ),
        ] {
            let (status, _, body) = request(
                &app,
                "POST",
                "/ord-manage/account",
                &input,
                Some(&cookies),
                true,
            )
            .await;
            assert_eq!(status, expected, "{body}");
            assert!(!body.contains("value=\"long-test-password\""));
            assert!(!body.contains("value=\"new-long-password\""));
        }
        let new_name = format!("new_{username}");
        let update = format!(
            "username={new_name}&email={new_name}%40example.com&current_password=long-test-password&new_password=new-long-password&confirm_password=new-long-password&csrf={token}"
        );
        let (status, headers, _) = request(
            &app,
            "POST",
            "/ord-manage/account",
            &update,
            Some(&cookies),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["hx-redirect"], "/ord-manage/account?saved=1");
        let new_session = cookie(&headers, "ord_session");
        assert_ne!(session, new_session);
        for old in [&session, &second_session] {
            assert_eq!(
                request(&app, "GET", "/ord-manage/auth/me", "", Some(old), false)
                    .await
                    .0,
                StatusCode::UNAUTHORIZED
            );
        }
        let new_cookies = format!("{new_session}; {csrf}");
        let (status, _, body) = request(
            &app,
            "GET",
            "/ord-manage/auth/me",
            "",
            Some(&new_cookies),
            false,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains(&new_name));
        let unchanged_password = format!(
            "username={new_name}&email={new_name}%40example.com&current_password=new-long-password&csrf={token}"
        );
        let (status, _, _) = request(
            &app,
            "POST",
            "/ord-manage/account",
            &unchanged_password,
            Some(&new_cookies),
            false,
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        let wrong = format!("identifier={new_name}&password=long-test-password&csrf={token}");
        assert_eq!(
            request(&app, "POST", "/ord-manage/login", &wrong, Some(&csrf), true)
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
        let correct = format!("identifier={new_name}&password=new-long-password&csrf={token}");
        assert_eq!(
            request(
                &app,
                "POST",
                "/ord-manage/login",
                &correct,
                Some(&csrf),
                true
            )
            .await
            .0,
            StatusCode::OK
        );
        let hash: String = sqlx::query_scalar(&crate::db::sql(
            "SELECT password_hash FROM users WHERE username = ?",
        ))
        .bind(&new_name)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(hash.starts_with("$argon2id$"));
        assert_ne!(hash, "new-long-password");
        for name in [&new_name, &other] {
            sqlx::query(&crate::db::sql("DELETE FROM users WHERE username = ?"))
                .bind(name)
                .execute(&pool)
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    #[ignore = "requires a dedicated MySQL database in TEST_DATABASE_URL"]
    async fn mysql_browser_authentication_lifecycle() {
        let pool = MySqlPoolOptions::new()
            .connect(&std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL required"))
            .await
            .unwrap();
        super::super::initialize(&pool).await.unwrap();
        let app = super::super::router(pool.clone(), true).await.unwrap();
        let username = format!("web_{}", &new_token()[..16]);
        let (_, headers, _) = request(&app, "GET", "/ord-manage/register", "", None, false).await;
        let csrf_cookie = cookie(&headers, "__Host-ord_csrf");
        let token = csrf_cookie.split_once('=').unwrap().1;
        let input =
            format!("email={username}%40example.com&password=long-test-password&csrf={token}");
        let registration = format!("{input}&username={username}");
        let (status, headers, _) = request(
            &app,
            "POST",
            "/ord-manage/register",
            &registration,
            Some(&csrf_cookie),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["hx-redirect"], "/ord-manage/login?registered=1");
        let (status, _, body) = request(
            &app,
            "POST",
            "/ord-manage/register",
            &registration,
            Some(&csrf_cookie),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(body.contains("already registered"));
        let username_input = format!(
            "identifier=%20{}%20&password=long-test-password&csrf={token}",
            username.to_uppercase()
        );
        let (status, headers, _) = request(
            &app,
            "POST",
            "/ord-manage/login",
            &username_input,
            Some(&csrf_cookie),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["hx-redirect"], "/ord-manage/");
        let session = cookie(&headers, "ord_session");
        let cookies = format!("{session}; {csrf_cookie}");
        let (status, _, body) =
            request(&app, "GET", "/ord-manage/", "", Some(&cookies), false).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains(&format!("Welcome, {username}.")));
        assert!(body.contains("hx-post=\"/ord-manage/logout\""));
        let (status, _, _) = request(
            &app,
            "POST",
            "/ord-manage/logout",
            "csrf=wrong",
            Some(&cookies),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            request(&app, "GET", "/ord-manage/", "", Some(&cookies), false)
                .await
                .0,
            StatusCode::OK
        );
        let (status, headers, _) = request(
            &app,
            "POST",
            "/ord-manage/logout",
            &format!("csrf={token}"),
            Some(&cookies),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["hx-redirect"], "/ord-manage/login");
        assert!(
            headers[header::SET_COOKIE]
                .to_str()
                .unwrap()
                .contains("Max-Age=0")
        );
        assert_eq!(
            request(&app, "GET", "/ord-manage/", "", Some(&cookies), false)
                .await
                .0,
            StatusCode::SEE_OTHER
        );
        let (status, headers, _) = request(
            &app,
            "POST",
            "/ord-manage/login",
            &input,
            Some(&csrf_cookie),
            false,
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(headers[header::LOCATION], "/ord-manage/");
        let session = cookie(&headers, "ord_session");
        let cookies = format!("{session}; {csrf_cookie}");
        let (status, headers, _) = request(
            &app,
            "POST",
            "/ord-manage/logout",
            &format!("csrf={token}"),
            Some(&cookies),
            false,
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(headers[header::LOCATION], "/ord-manage/login");
        sqlx::query(&crate::db::sql("DELETE FROM users WHERE username = ?"))
            .bind(username)
            .execute(&pool)
            .await
            .unwrap();
    }
}

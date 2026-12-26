use axum::{
    Form, Router,
    extract::State,
    http::{StatusCode, header},
    response::{Html, IntoResponse, Redirect, Response},
    routing::get,
};
use serde::Deserialize;
use sqlx::{MySqlPool, mysql::MySqlPoolOptions};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::oneshot;

const ENV_PATH: &str = ".env";

struct InstallState {
    token: String,
    pending: Mutex<Option<(String, String, MySqlPool)>>,
    done: Mutex<Option<oneshot::Sender<()>>>,
}

fn new_token() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn url_encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn page(title: &str, step: u8, content: &str) -> String {
    let steps = ["Database", "Your site", "Done"]
        .iter()
        .enumerate()
        .map(|(i, label)| {
            let state = if i + 1 == step as usize {
                "install-step active"
            } else if (i + 1) < step as usize {
                "install-step done"
            } else {
                "install-step"
            };
            format!(r#"<span class="{state}">{label}</span>"#)
        })
        .collect::<Vec<_>>()
        .join(r#"<span class="install-step-arrow">→</span>"#);
    format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="robots" content="noindex, nofollow">
<title>{title} · ORD CMS</title>
<link rel="icon" type="image/png" sizes="96x96" href="/assets/favicon.png">
<link rel="stylesheet" href="/assets/site.css">
<link rel="stylesheet" href="/assets/install.css">
</head>
<body class="workspace-page">
<header class="site-header"><a class="brand" href="/install"><img src="/assets/ord-logo.webp" width="114" height="38" alt="ORD"><span> / CMS</span></a><span class="header-note">Installer</span></header>
<main><div class="install-steps">{steps}</div>{content}</main>
<footer>ORD CMS <span>Simple by design.</span></footer>
</body>
</html>"#
    )
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn message(error: Option<&str>) -> String {
    error.map_or(String::new(), |error| {
        format!(r#"<p class="message error" role="alert">{error}</p>"#)
    })
}

fn database_form(token: &str, error: Option<&str>, input: &InstallForm) -> String {
    format!(
        r#"<section class="card auth-card"><p class="eyebrow">STEP 1 OF 2</p><h1>Let's get you online</h1><p class="intro">Point us at your MySQL database — we'll test the connection, create all the tables, and write an <code>.env</code> file so you never have to think about this again.</p>{}<form method="post" action="/install"><input type="hidden" name="token" value="{token}"><label for="db-host">Database host</label><input id="db-host" name="db_host" value="{}" maxlength="253" placeholder="localhost" required><label for="db-port">Port</label><input id="db-port" name="db_port" value="{}" maxlength="5" inputmode="numeric" placeholder="3306"><label for="db-name">Database name</label><input id="db-name" name="db_name" value="{}" maxlength="64" required><label for="db-user">Username</label><input id="db-user" name="db_user" value="{}" maxlength="32" autocomplete="off" required><label for="db-pass">Password</label><input id="db-pass" name="db_pass" type="password" maxlength="128" autocomplete="off"><details class="install-advanced"><summary>Advanced options</summary><label for="table-prefix">Table prefix</label><input id="table-prefix" name="table_prefix" value="{}" maxlength="24" autocapitalize="none" spellcheck="false" placeholder="ord_"><p class="field-hint">All tables get this prefix — handy when one database hosts several apps (like wp_). Leave it empty for none.</p></details><button class="primary" type="submit">Test connection &amp; continue</button></form></section>"#,
        message(error),
        escape(&input.db_host),
        escape(&input.db_port),
        escape(&input.db_name),
        escape(&input.db_user),
        escape(&input.table_prefix),
    )
}

fn site_form(token: &str, error: Option<&str>, input: &SiteForm) -> String {
    let checked = if input.noindex.is_some() {
        " checked"
    } else {
        ""
    };
    format!(
        r#"<section class="card auth-card"><p class="eyebrow">STEP 2 OF 2</p><h1>Almost there</h1><p class="intro">The database said hi back. Now name your site and create your admin account.</p>{}<form method="post" action="/install/finish"><input type="hidden" name="token" value="{token}">
<h2>Site</h2>
<label for="site-title">Site title</label><input id="site-title" name="site_title" value="{}" maxlength="120" placeholder="My website" required>
<label for="site-domain">Domain</label><input id="site-domain" name="domain" value="{}" maxlength="253" autocomplete="off" autocapitalize="none" spellcheck="false" placeholder="example.com"><p class="field-hint">The domain visitors will use, without https://. You can set or change it later in workspace settings.</p>
<h2 class="mt-7">Admin account</h2>
<label for="admin-username">Username</label><input id="admin-username" name="username" value="{}" maxlength="32" autocomplete="username" required><p class="field-hint">3–32 letters, numbers, or underscores.</p>
<label for="admin-email">Email</label><input id="admin-email" name="email" type="email" value="{}" maxlength="254" autocomplete="email" required>
<label for="admin-pass">Password</label><input id="admin-pass" name="password" type="password" maxlength="128" autocomplete="new-password" required><p class="field-hint">At least 8 characters.</p>
<label for="admin-pass2">Confirm password</label><input id="admin-pass2" name="confirm_password" type="password" maxlength="128" autocomplete="new-password" required>
<div class="content-checkbox mt-6"><input type="checkbox" id="site-noindex" name="noindex" value="1"{checked}><label class="m-0" for="site-noindex">Hide this site from search engines</label></div><p class="field-hint">Adds a noindex tag to public pages so search engines won’t list them.</p>
<button class="primary" type="submit">Install ORD CMS</button></form></section>"#,
        message(error),
        escape(&input.site_title),
        escape(&input.domain),
        escape(&input.username),
        escape(&input.email),
    )
}

fn installed_page() -> String {
    page(
        "Installed",
        3,
        r#"<meta http-equiv="refresh" content="4;url=/ord-manage/login"><style>
        .install-done-card{text-align:center}
        .install-done-card h1{font-size:26px;margin:0 0 10px}
        .install-done-card p{color:var(--muted,#60697a);line-height:1.6;margin:0 0 22px}
        .install-done-card a{display:inline-block;background:var(--accent,#5955da);color:#fff;font-weight:600;text-decoration:none;padding:12px 28px;border-radius:8px}
        .install-done-card a:hover{background:var(--accent-dark,#4b46c8)}
    </style><section class="card auth-card install-done-card"><h1>You're in!</h1><p class="intro">Your site and account are ready. Time to make something great — you'll be redirected to sign in.</p><a href="/ord-manage/login">Sign in</a></section>"#,
    )
}

async fn wizard(State(state): State<Arc<InstallState>>) -> Html<String> {
    Html(page(
        "Install",
        1,
        &database_form(&state.token, None, &InstallForm::default()),
    ))
}

#[derive(Deserialize, Default)]
struct InstallForm {
    token: String,
    db_host: String,
    db_port: String,
    db_name: String,
    db_user: String,
    db_pass: String,
    #[serde(default)]
    table_prefix: String,
}

#[derive(Deserialize, Default)]
struct SiteForm {
    token: String,
    site_title: String,
    domain: String,
    username: String,
    email: String,
    password: String,
    confirm_password: String,
    noindex: Option<String>,
}

fn validate_database(input: &InstallForm) -> Result<String, &'static str> {
    let host = input.db_host.trim();
    let valid_host = !host.is_empty()
        && host.len() <= 253
        && host
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'[' | b']' | b':'));
    if !valid_host {
        return Err("Enter a valid database host, such as localhost.");
    }
    let port = if input.db_port.trim().is_empty() {
        3306
    } else {
        match input.db_port.trim().parse::<u16>() {
            Ok(port) if port > 0 => port,
            _ => return Err("Enter a valid port number."),
        }
    };
    let name = input.db_name.trim();
    if name.is_empty() || name.len() > 64 || name.bytes().any(|c| c.is_ascii_control() || c == b' ')
    {
        return Err("Enter a valid database name.");
    }
    let user = input.db_user.trim();
    if user.is_empty() || user.len() > 32 || user.bytes().any(|c| c.is_ascii_control() || c == b' ')
    {
        return Err("Enter a valid database username.");
    }
    if input.db_pass.len() > 128 {
        return Err("Password is too long.");
    }
    Ok(format!(
        "mysql://{}:{}@{host}:{port}/{}",
        url_encode(user),
        url_encode(&input.db_pass),
        url_encode(name)
    ))
}

fn valid_table_prefix(prefix: &str) -> bool {
    prefix.len() <= 24
        && prefix
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_')
        && !prefix.bytes().next().is_some_and(|c| c.is_ascii_digit())
}

fn valid_domain(domain: &str) -> bool {
    domain.len() <= 253
        && domain.contains('.')
        && domain.parse::<std::net::IpAddr>().is_err()
        && domain.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
}

fn forbidden() -> Response {
    (
        StatusCode::FORBIDDEN,
        Html(page(
            "Install",
            1,
            r#"<section class="card auth-card"><h1>Session expired</h1><p class="intro">Reload the installer and try again.</p><a class="site-action" href="/install">Reload</a></section>"#,
        )),
    )
        .into_response()
}

async fn run(State(state): State<Arc<InstallState>>, Form(input): Form<InstallForm>) -> Response {
    if input.token != state.token {
        return forbidden();
    }
    let url = match validate_database(&input) {
        Ok(url) => url,
        Err(error) => {
            return (
                StatusCode::BAD_REQUEST,
                Html(page(
                    "Install",
                    1,
                    &database_form(&state.token, Some(error), &input),
                )),
            )
                .into_response();
        }
    };
    let mut table_prefix = input.table_prefix.trim().to_ascii_lowercase();
    if !valid_table_prefix(&table_prefix) {
        return (
            StatusCode::BAD_REQUEST,
            Html(page(
                "Install",
                1,
                &database_form(
                    &state.token,
                    Some(
                        "Table prefix may only contain letters, numbers, and underscores, and may not start with a number.",
                    ),
                    &input,
                ),
            )),
        )
            .into_response();
    }
    if !table_prefix.is_empty() && !table_prefix.ends_with('_') {
        table_prefix.push('_');
    }
    match MySqlPoolOptions::new()
        .max_connections(5)
        .acquire_timeout(Duration::from_secs(10))
        .connect(&url)
        .await
    {
        Ok(pool) => {
            if let Ok(mut pending) = state.pending.lock() {
                *pending = Some((url, table_prefix, pool));
            }
            Html(page(
                "Install",
                2,
                &site_form(&state.token, None, &SiteForm::default()),
            ))
            .into_response()
        }
        Err(_) => (
            StatusCode::BAD_REQUEST,
            Html(page(
                "Install",
                1,
                &database_form(
                    &state.token,
                    Some(
                        "Could not connect to MySQL. Check the host, port, database, username, and password.",
                    ),
                    &input,
                ),
            )),
        )
            .into_response(),
    }
}

async fn finish(State(state): State<Arc<InstallState>>, Form(input): Form<SiteForm>) -> Response {
    if input.token != state.token {
        return forbidden();
    }
    let site_error = |error: &'static str, input: &SiteForm| -> Response {
        (
            StatusCode::BAD_REQUEST,
            Html(page(
                "Install",
                2,
                &site_form(&state.token, Some(error), input),
            )),
        )
            .into_response()
    };
    let Some((url, table_prefix, pool)) = state
        .pending
        .lock()
        .ok()
        .and_then(|pending| pending.as_ref().cloned())
    else {
        return Redirect::to("/install").into_response();
    };
    let site_title = input.site_title.trim();
    if site_title.is_empty()
        || site_title.chars().count() > 120
        || site_title.chars().any(char::is_control)
    {
        return site_error(
            "Site title must contain 1–120 characters without control characters.",
            &input,
        );
    }
    let domain = input
        .domain
        .trim()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if !domain.is_empty() && !valid_domain(&domain) {
        return site_error(
            "Enter a domain such as example.com, without https://, a port, or a path.",
            &input,
        );
    }
    if input.password != input.confirm_password {
        return site_error("The passwords do not match.", &input);
    }
    crate::db::set_prefix(table_prefix.clone());
    if let Err(error) = crate::auth::initialize(&pool).await {
        let message = if error.as_database_error().is_some() {
            "The database user cannot create tables. Grant it full rights on this database."
        } else {
            "Could not set up the database. Try again."
        };
        return site_error(message, &input);
    }
    let user_id =
        match crate::auth::create_account(&pool, &input.email, &input.username, &input.password)
            .await
        {
            Ok(id) => id,
            Err(error) => return site_error(error, &input),
        };
    let result = sqlx::query(&crate::db::sql("INSERT INTO workspaces (owner_id, domain, site_title, timezone, site_language, noindex, created_at) VALUES (?, ?, ?, 'UTC', 'en', ?, UTC_TIMESTAMP())"))
        .bind(user_id).bind(&domain).bind(site_title).bind(input.noindex.is_some()).execute(&pool).await;
    match result {
        Ok(result) => {
            let _ = sqlx::query(&crate::db::sql(
                "UPDATE users SET current_workspace_id = ? WHERE id = ?",
            ))
            .bind(result.last_insert_id())
            .bind(user_id)
            .execute(&pool)
            .await;
        }
        Err(_) => {
            return site_error(
                "Your account was created but the site could not be saved. Sign in and add it from the workspace list.",
                &input,
            );
        }
    }
    if std::fs::write(
        env_path(),
        format!("DATABASE_URL={url}\nTABLE_PREFIX={table_prefix}\nCOOKIE_SECURE=true\n"),
    )
    .is_err()
    {
        return site_error(
            "Everything is set up, but the .env file could not be written. Check the app directory permissions.",
            &input,
        );
    }
    let _ = state.pending.lock().map(|mut pending| pending.take());
    if let Some(done) = state.done.lock().ok().and_then(|mut lock| lock.take()) {
        let _ = done.send(());
    }
    Html(installed_page()).into_response()
}

fn env_path() -> PathBuf {
    PathBuf::from(ENV_PATH)
}

async fn asset_site_css() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        include_str!("assets/css/site.css"),
    )
}

async fn asset_install_css() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        include_str!("assets/css/install.css"),
    )
}

async fn asset_logo() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "image/webp")],
        include_bytes!("assets/images/ord-logo.webp").as_slice(),
    )
}

async fn asset_favicon() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "image/png")],
        include_bytes!("assets/images/favicon.png").as_slice(),
    )
}

async fn go_install() -> Redirect {
    Redirect::to("/install")
}

pub fn router() -> (Router, impl Future<Output = ()> + Send + 'static) {
    let (sender, receiver) = oneshot::channel::<()>();
    let state = Arc::new(InstallState {
        token: new_token(),
        pending: Mutex::new(None),
        done: Mutex::new(Some(sender)),
    });
    let app = Router::new()
        .route("/install", get(wizard).post(run))
        .route("/install/finish", axum::routing::post(finish))
        .route("/", get(go_install))
        .route("/health", get(|| async { "OK" }))
        .route("/assets/site.css", get(asset_site_css))
        .route("/assets/install.css", get(asset_install_css))
        .route("/assets/ord-logo.webp", get(asset_logo))
        .route("/assets/favicon.png", get(asset_favicon))
        .route("/favicon.ico", get(asset_favicon))
        .fallback(get(go_install))
        .with_state(state);
    (app, async move {
        let _ = receiver.await;
    })
}

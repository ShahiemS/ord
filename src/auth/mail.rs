//! Workspace-activated native Mail bridge: SMTP and Resend transports on top of
//! the shared mail module. Credentials live in a prefixed table and are never
//! rendered into HTML or exposed to WASM plugins.
use super::*;
use crate::mail::{MailService, Resend, SMTP_PORTS, Sendmail, Smtp, SmtpSecurity, Transport};
use serde_json::{Value, json};

const ID: &str = "ord-mail";
const ROOT: &str = "/ord-manage/plugins/ord-mail";

pub(super) async fn initialize(pool: &MySqlPool) -> Result<(), sqlx::Error> {
    sqlx::query(&crate::db::sql(
        "CREATE TABLE IF NOT EXISTS workspace_mail_credentials (
            workspace_id BIGINT UNSIGNED NOT NULL PRIMARY KEY,
            smtp_password VARCHAR(512) CHARACTER SET ascii NOT NULL DEFAULT '',
            resend_key VARCHAR(512) CHARACTER SET ascii NOT NULL DEFAULT ''
        ) ENGINE=InnoDB",
    ))
    .execute(pool)
    .await?;
    Ok(())
}

#[derive(Default)]
struct Credentials {
    smtp_password: String,
    resend_key: String,
}

async fn credentials(pool: &MySqlPool, workspace_id: u64) -> Result<Credentials, sqlx::Error> {
    Ok(sqlx::query(&crate::db::sql(
        "SELECT smtp_password, resend_key FROM workspace_mail_credentials WHERE workspace_id = ?",
    ))
    .bind(workspace_id)
    .fetch_optional(pool)
    .await?
    .map(|row| Credentials {
        smtp_password: row.get("smtp_password"),
        resend_key: row.get("resend_key"),
    })
    .unwrap_or_default())
}

fn valid_secret(value: &str) -> bool {
    value.len() <= 512 && value.bytes().all(|b| b.is_ascii_graphic())
}

fn build(settings: &Value, credentials: &Credentials) -> Option<Transport> {
    let get = |key: &str| {
        settings
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned()
    };
    match get("transport").as_str() {
        "smtp" => {
            let port = get("smtp_port").parse::<u16>().ok()?;
            let security = match get("smtp_security").as_str() {
                "tls" => SmtpSecurity::Tls,
                "starttls" => SmtpSecurity::StartTls,
                "none" => SmtpSecurity::Plain,
                _ => return None,
            };
            let username = get("smtp_username");
            let username = if username.is_empty() && !credentials.smtp_password.is_empty() {
                get("from_email")
            } else {
                username
            };
            Smtp::new(
                &get("smtp_host"),
                port,
                security,
                &username,
                &credentials.smtp_password,
                &get("from_email"),
            )
            .map(Transport::Smtp)
        }
        "resend" => Resend::new(&credentials.resend_key, &get("from_email")).map(Transport::Resend),
        _ => None,
    }
}

/// Transport saved in the Mail plugin. `require_active` applies the workspace
/// activation flag; the test-mail flow uses `false` so saved settings can be
/// verified before activation.
async fn plugin_transport(
    pool: &MySqlPool,
    workspace_id: u64,
    require_active: bool,
) -> Option<Transport> {
    let plugin_states = states(pool, workspace_id).await.ok()?;
    let (active, settings) = plugin_states.get(ID)?;
    if require_active && !active {
        return None;
    }
    build(settings, &credentials(pool, workspace_id).await.ok()?)
}

/// Resolved transport for this workspace: the active Mail plugin configuration,
/// otherwise the server's local sendmail transport when configured.
pub(super) async fn transport(pool: &MySqlPool, workspace_id: u64) -> Option<Transport> {
    plugin_transport(pool, workspace_id, true)
        .await
        .or_else(|| Sendmail::configured().map(Transport::Sendmail))
}

fn input(name: &str, label: &str, value: &str, kind: &str, max: usize, hint: &str) -> String {
    let hint = if hint.is_empty() {
        String::new()
    } else {
        format!(r#"<p class="field-hint">{hint}</p>"#)
    };
    format!(
        r#"<div><label for="mail-{name}">{label}</label><input id="mail-{name}" name="{name}" type="{kind}" value="{}" maxlength="{max}">{hint}</div>"#,
        web::escape(value)
    )
}

fn select(name: &str, label: &str, options: &[(&str, &str)], current: &str, hint: &str) -> String {
    let options = options
        .iter()
        .map(|(value, text)| {
            format!(
                r#"<option value="{value}"{}>{}</option>"#,
                if *value == current { " selected" } else { "" },
                web::escape(text)
            )
        })
        .collect::<String>();
    let hint = if hint.is_empty() {
        String::new()
    } else {
        format!(r#"<p class="field-hint">{hint}</p>"#)
    };
    format!(
        r#"<div><label for="mail-{name}">{label}</label><select class="site-select" id="mail-{name}" name="{name}">{options}</select>{hint}</div>"#
    )
}

async fn mail_page(
    state: &AppState,
    ctx: &Context,
    query: &Values,
    notice: Option<&str>,
) -> PageResult {
    let plugin_states = states(&state.pool, ctx.workspace_id).await.map_err(|_| {
        failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not load mail settings.",
        )
    })?;
    let (active, settings) = plugin_states
        .get(ID)
        .cloned()
        .unwrap_or((false, Value::Null));
    let credentials = credentials(&state.pool, ctx.workspace_id)
        .await
        .map_err(|_| {
            failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not load mail settings.",
            )
        })?;
    let get = |key: &str| {
        settings
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    let transport = get("transport");
    let service = plugin_transport(&state.pool, ctx.workspace_id, false)
        .await
        .or_else(|| Sendmail::configured().map(Transport::Sendmail));
    let status = service.map_or_else(
        || "Not configured".to_owned(),
        |service| format!("Configured ({})", service.describe()),
    );
    let activation = if active {
        "Mail is active; workspace features use the saved transport."
    } else {
        "Mail is inactive; activate it in Plugins to use the saved transport."
    };
    let notice = notice.map_or_else(
        || {
            if query.contains_key("test") {
                let via = query.get("via").map_or("", String::as_str);
                format!(
                    r#"<p class="message success" role="status">Test mail sent via {}. Check the recipient inbox and spam folder.</p>"#,
                    web::escape(via)
                )
            } else if query.contains_key("saved") {
                r#"<p class="message success" role="status">Mail settings saved.</p>"#.to_owned()
            } else {
                String::new()
            }
        },
        |message| format!(r#"<p class="message error" role="alert">{}</p>"#, web::escape(message)),
    );
    let secret = |saved: bool| {
        if saved {
            " A secret is saved — leave blank to keep it, or tick the box to remove it."
        } else {
            ""
        }
    };
    let transport_field = select(
        "transport",
        "Delivery method",
        &[
            ("smtp", "SMTP — your provider's mail server"),
            ("resend", "Resend — HTTPS email API"),
        ],
        if transport.is_empty() {
            "smtp"
        } else {
            transport.as_str()
        },
        "Choose how outgoing mail is delivered.",
    );
    let sender = input(
        "from_email",
        "Sender address",
        &get("from_email"),
        "email",
        254,
        "The From address. SMTP providers usually require a verified sender.",
    ) + &input(
        "from_name",
        "Sender name (optional)",
        &get("from_name"),
        "text",
        120,
        "Shown to recipients as the sender display name.",
    );
    let host = input(
        "smtp_host",
        "SMTP host",
        &get("smtp_host"),
        "text",
        253,
        "For example smtp.example.com. Must resolve to public addresses.",
    );
    let smtp_port = get("smtp_port");
    let port = select(
        "smtp_port",
        "SMTP port",
        &[
            ("587", "587 — submission"),
            ("465", "465 — implicit TLS"),
            ("25", "25 — relay"),
            ("2525", "2525 — alternate"),
        ],
        if smtp_port.is_empty() {
            "587"
        } else {
            smtp_port.as_str()
        },
        "Standard mail ports only.",
    );
    let smtp_security = get("smtp_security");
    let security = select(
        "smtp_security",
        "SMTP security",
        &[
            ("starttls", "STARTTLS — upgrade after connecting"),
            ("tls", "TLS — encrypted from the start"),
            ("none", "None — plaintext, no password allowed"),
        ],
        if smtp_security.is_empty() {
            "starttls"
        } else {
            smtp_security.as_str()
        },
        "Password authentication requires TLS or STARTTLS.",
    );
    let username = input(
        "smtp_username",
        "SMTP username (optional)",
        &get("smtp_username"),
        "text",
        320,
        "Leave empty to use the sender address as the username.",
    );
    let password = input(
        "smtp_password",
        "SMTP password (optional)",
        "",
        "password",
        512,
        &format!(
            "Leave blank to keep the saved password.{}",
            secret(!credentials.smtp_password.is_empty())
        ),
    ) + &if credentials.smtp_password.is_empty() {
        String::new()
    } else {
        r#"<label class="ai-checkbox"><input type="checkbox" name="remove_smtp_password" value="1"> Remove the saved SMTP password</label>"#.to_owned()
    };
    let resend = "<h3>Resend</h3>".to_owned()
        + &input(
            "resend_key",
            "Resend API key",
            "",
            "password",
            512,
            &format!(
                "From resend.com/api-keys. The sender domain must be verified in Resend.{}",
                secret(!credentials.resend_key.is_empty())
            ),
        )
        + &if credentials.resend_key.is_empty() {
            String::new()
        } else {
            r#"<label class="ai-checkbox"><input type="checkbox" name="remove_resend_key" value="1"> Remove the saved Resend API key</label>"#.to_owned()
        };
    let body = format!(
        r#"<section class="dashboard"><div class="dashboard-heading"><div><p class="eyebrow">ORD MAIL / SETTINGS</p><h1>Outgoing mail</h1><p class="intro">Deliver workspace email through SMTP or Resend.</p></div></div>{notice}<section class="card"><h2>{status}</h2><p class="field-hint">{activation}</p><form method="post" action="{ROOT}/settings" class="ai-form"><input type="hidden" name="csrf" value="{csrf}"><input type="hidden" name="workspace_id" value="{ws}">{transport_field}{sender}<h3>SMTP server</h3>{host}{port}{security}{username}{password}{resend}<div class="ai-form-footer"><p class="field-hint">Changes apply to this workspace. SMTP is limited to public servers on ports 25, 465, 587 and 2525.</p><button class="site-action" type="submit">Save settings</button></div></form></section><section class="card"><h2>Send a test mail</h2><p class="field-hint">Uses the saved settings above, even before the plugin is activated.</p><form method="post" action="{ROOT}/test" class="ai-form"><input type="hidden" name="csrf" value="{csrf}"><input type="hidden" name="workspace_id" value="{ws}"><div><label for="mail-test-recipient">Recipient</label><input id="mail-test-recipient" name="recipient" type="email" maxlength="254" required></div><div class="ai-form-footer"><button class="site-action" type="submit">Send test mail</button></div></form></section></section>"#,
        csrf = ctx.csrf,
        ws = ctx.workspace_id,
    );
    Ok(page(state, ctx, Some(ID), "Ord Mail", &body).await)
}

pub(super) async fn settings_page(state: &AppState, ctx: &Context, query: &Values) -> PageResult {
    mail_page(state, ctx, query, None).await
}

pub(super) async fn save_settings(
    state: &AppState,
    headers: &HeaderMap,
    ctx: &Context,
    values: &Values,
) -> PageResult {
    if values
        .get("workspace_id")
        .and_then(|id| id.parse::<u64>().ok())
        != Some(ctx.workspace_id)
    {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Your workspace changed. Reopen mail settings.",
        ));
    }
    let get = |key: &str| values.get(key).map_or("", String::as_str).trim();
    let transport = get("transport");
    if !matches!(transport, "smtp" | "resend") {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Choose a delivery method.",
        ));
    }
    let from_email = get("from_email");
    let from_name = get("from_name");
    if !crate::mail::valid_address(from_email)
        || from_name.chars().count() > 120
        || !crate::mail::valid_header(from_name)
    {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Enter a valid sender address and sender name.",
        ));
    }
    let smtp_host = get("smtp_host");
    let smtp_port = get("smtp_port").parse::<u16>().unwrap_or(0);
    let smtp_security = get("smtp_security");
    let smtp_username = get("smtp_username");
    let smtp_password = get("smtp_password");
    if transport == "smtp" {
        if !crate::mail::valid_host(smtp_host) {
            return Err(failure(StatusCode::BAD_REQUEST, "Enter a valid SMTP host."));
        }
        if !SMTP_PORTS.contains(&smtp_port) {
            return Err(failure(
                StatusCode::BAD_REQUEST,
                "Choose a supported SMTP port: 25, 465, 587, or 2525.",
            ));
        }
        if !matches!(smtp_security, "tls" | "starttls" | "none") {
            return Err(failure(
                StatusCode::BAD_REQUEST,
                "Choose a valid SMTP security mode.",
            ));
        }
        if smtp_username.len() > 320
            || !smtp_username
                .chars()
                .all(|c| c.is_ascii_graphic() || c == ' ')
            || !valid_secret(smtp_password)
        {
            return Err(failure(
                StatusCode::BAD_REQUEST,
                "Enter a valid SMTP username and password.",
            ));
        }
    }
    let resend_key = get("resend_key");
    if !valid_secret(resend_key) {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Enter a valid Resend API key.",
        ));
    }
    let saved = credentials(&state.pool, ctx.workspace_id)
        .await
        .unwrap_or_default();
    if transport == "resend"
        && resend_key.is_empty()
        && (saved.resend_key.is_empty() || values.contains_key("remove_resend_key"))
    {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Resend requires an API key.",
        ));
    }
    let password_remains = !smtp_password.is_empty()
        || (!saved.smtp_password.is_empty() && !values.contains_key("remove_smtp_password"));
    if transport == "smtp" && smtp_security == "none" && password_remains {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "SMTP authentication requires TLS or STARTTLS.",
        ));
    }
    let settings = json!({
        "transport": transport,
        "from_email": from_email,
        "from_name": from_name,
        "smtp_host": smtp_host,
        "smtp_port": smtp_port.to_string(),
        "smtp_security": smtp_security,
        "smtp_username": smtp_username,
    });
    let result: Result<(), sqlx::Error> = async {
        let mut tx = state.pool.begin().await?;
        let cred_sql = |column: &str| {
            crate::db::sql(&format!(
                "INSERT INTO workspace_mail_credentials (workspace_id, {column}) VALUES (?, ?) ON DUPLICATE KEY UPDATE {column} = VALUES({column})"
            ))
        };
        if values.contains_key("remove_smtp_password") {
            sqlx::query(&cred_sql("smtp_password"))
                .bind(ctx.workspace_id).bind("").execute(&mut *tx).await?;
        } else if !smtp_password.is_empty() {
            sqlx::query(&cred_sql("smtp_password"))
                .bind(ctx.workspace_id).bind(smtp_password).execute(&mut *tx).await?;
        }
        if values.contains_key("remove_resend_key") {
            sqlx::query(&cred_sql("resend_key"))
                .bind(ctx.workspace_id).bind("").execute(&mut *tx).await?;
        } else if !resend_key.is_empty() {
            sqlx::query(&cred_sql("resend_key"))
                .bind(ctx.workspace_id).bind(resend_key).execute(&mut *tx).await?;
        }
        sqlx::query(&crate::db::sql("INSERT INTO workspace_plugins (workspace_id, plugin_id, active, settings) VALUES (?, 'ord-mail', 0, ?) ON DUPLICATE KEY UPDATE settings = VALUES(settings)"))
            .bind(ctx.workspace_id).bind(settings.to_string()).execute(&mut *tx).await?;
        tx.commit().await
    }.await;
    result.map_err(|_| {
        failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not save mail settings.",
        )
    })?;
    Ok(web::redirect(
        headers,
        "/ord-manage/plugins/ord-mail/settings?saved=1",
    ))
}

async fn test(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(values): Form<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    verify(&state, &headers, &ctx, &values)?;
    if values
        .get("workspace_id")
        .and_then(|id| id.parse::<u64>().ok())
        != Some(ctx.workspace_id)
    {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Your workspace changed. Reopen mail settings.",
        ));
    }
    let recipient = values.get("recipient").map_or("", String::as_str).trim();
    if !crate::mail::valid_address(recipient) {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Enter a valid test recipient address.",
        ));
    }
    let Some(service) = plugin_transport(&state.pool, ctx.workspace_id, false)
        .await
        .or_else(|| Sendmail::configured().map(Transport::Sendmail))
    else {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Save SMTP or Resend settings, or configure the server's sendmail transport, before sending a test mail.",
        ));
    };
    let transport = service.describe();
    service
        .send(&crate::mail::Message {
            recipient: recipient.to_owned(),
            sender_name: "Ord Mail".to_owned(),
            reply_to: None,
            subject: "Ord Mail test".to_owned(),
            body: format!(
                "This is a test message sent via {transport}.\n\nIf it arrived, outgoing mail is working."
            ),
        })
        .await
        .map_err(|error| {
            failure(
                StatusCode::BAD_GATEWAY,
                &format!("Test mail via {transport} failed: {error}"),
            )
        })?;
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("test", "sent")
        .append_pair("via", &transport)
        .finish();
    Ok(web::redirect(
        &headers,
        &format!("/ord-manage/plugins/ord-mail/settings?{query}"),
    ))
}

pub(super) fn routes() -> Router<AppState> {
    Router::new().route("/ord-manage/plugins/ord-mail/test", post(test))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_transports_from_saved_settings() {
        let credentials = Credentials {
            smtp_password: "secret".into(),
            resend_key: "re_abc".into(),
        };
        let smtp = build(
            &json!({
                "transport": "smtp",
                "from_email": "forms@example.com",
                "smtp_host": "smtp.example.com",
                "smtp_port": "587",
                "smtp_security": "starttls",
                "smtp_username": "mailer",
            }),
            &credentials,
        );
        assert!(matches!(smtp, Some(Transport::Smtp(_))));
        // An empty username falls back to the sender address.
        let smtp = build(
            &json!({
                "transport": "smtp",
                "from_email": "forms@example.com",
                "smtp_host": "smtp.example.com",
                "smtp_port": "465",
                "smtp_security": "tls",
            }),
            &credentials,
        );
        assert!(matches!(smtp, Some(Transport::Smtp(_))));
        assert!(matches!(
            build(
                &json!({"transport": "resend", "from_email": "forms@example.com"}),
                &credentials
            ),
            Some(Transport::Resend(_))
        ));
        assert!(
            build(
                &json!({"transport": "smtp", "from_email": "forms@example.com", "smtp_port": "22"}),
                &credentials
            )
            .is_none()
        );
        assert!(build(&json!({"transport": "smtp"}), &credentials).is_none());
        assert!(build(&json!({}), &credentials).is_none());
    }
}

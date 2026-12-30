use super::*;
use axum::http::Uri;

const COOKIE: &str = "ord_forms_csrf";

fn cookie(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|h| h.to_str().ok())
        .flat_map(|h| h.split(';'))
        .filter_map(|part| part.trim().split_once('='))
        .find_map(|(name, value)| (name == COOKIE && valid_token(value)).then(|| value.to_owned()))
}

fn valid_token(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|c| c.is_ascii_hexdigit())
}

fn cookie_header(value: &str, secure: bool) -> String {
    format!(
        "{COOKIE}={value}; Path=/; HttpOnly; SameSite=Lax{}",
        if secure { "; Secure" } else { "" }
    )
}

fn same_origin(headers: &HeaderMap, uri: &Uri, secure: bool) -> bool {
    if headers
        .get("sec-fetch-site")
        .is_some_and(|v| v == "cross-site")
    {
        return false;
    }
    if super::super::super::permalinks::host(headers, uri).is_none() {
        return false;
    }
    let Some(authority) = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<axum::http::uri::Authority>().ok())
    else {
        return false;
    };
    let source = headers
        .get(header::ORIGIN)
        .or_else(|| headers.get(header::REFERER))
        .and_then(|v| v.to_str().ok())
        .and_then(|v| url::Url::parse(v).ok());
    let Some(url) = source.filter(|u| {
        matches!(u.scheme(), "http" | "https") && u.username().is_empty() && u.password().is_none()
    }) else {
        return false;
    };
    let scheme = if secure { "https" } else { "http" };
    let port = authority
        .port_u16()
        .unwrap_or(if secure { 443 } else { 80 });
    url.scheme() == scheme
        && url.port_or_known_default() == Some(port)
        && url
            .host_str()
            .is_some_and(|host| host.eq_ignore_ascii_case(authority.host()))
}

async fn limit(
    pool: &MySqlPool,
    workspace: u64,
    peer: SocketAddr,
    kind: &str,
    maximum: u32,
) -> Result<(), Response> {
    // Do not trust spoofable X-Forwarded-For. See deployment notes for proxies.
    let key = super::super::super::token_hash(&format!("forms:{workspace}:{}:{kind}", peer.ip()));
    database(sqlx::query(&crate::db::sql(
        "INSERT INTO form_rate_limits (key_hash, attempts, expires_at) VALUES (?, 1, TIMESTAMPADD(MINUTE, 10, UTC_TIMESTAMP()))
         ON DUPLICATE KEY UPDATE attempts = IF(expires_at <= UTC_TIMESTAMP(), 1, attempts + 1),
         expires_at = IF(expires_at <= UTC_TIMESTAMP(), TIMESTAMPADD(MINUTE, 10, UTC_TIMESTAMP()), expires_at)",
    )).bind(key.as_slice()).execute(pool).await)?;
    let attempts: u32 = database(
        sqlx::query_scalar(&crate::db::sql(
            "SELECT attempts FROM form_rate_limits WHERE key_hash = ?",
        ))
        .bind(key.as_slice())
        .fetch_one(pool)
        .await,
    )?;
    if attempts > maximum {
        return Err((
            StatusCode::TOO_MANY_REQUESTS,
            [(header::RETRY_AFTER, "600")],
            "Too many form requests. Try again later.",
        )
            .into_response());
    }
    Ok(())
}

async fn issue(pool: &MySqlPool, form: &FormDefinition, session: &str) -> Result<String, Response> {
    let token = super::super::super::new_token();
    database(sqlx::query(&crate::db::sql(
        "INSERT INTO form_tokens (token_hash, cookie_hash, form_id, revision, created_at, expires_at)
         VALUES (?, ?, ?, ?, UTC_TIMESTAMP(), TIMESTAMPADD(HOUR, 1, UTC_TIMESTAMP()))",
    )).bind(super::super::super::token_hash(&token).as_slice())
        .bind(super::super::super::token_hash(session).as_slice())
        .bind(form.id).bind(form.revision).execute(pool).await)?;
    Ok(token)
}

pub(super) fn render(
    form: &FormDefinition,
    workspace: u64,
    session: &str,
    token: &str,
    posted: Option<&Posted>,
    errors: &Errors,
) -> String {
    let e = web::escape;
    let instance = &token[..16];
    let protection = if form.settings.recaptcha {
        let Some(key) = &form.site_key else {
            return r#"<p class="ord-form-unavailable" role="status">This form is temporarily unavailable.</p>"#.into();
        };
        format!(
            r#" data-recaptcha-key="{}" data-recaptcha-action="{}""#,
            e(key),
            recaptcha::action(workspace, form.id)
        )
    } else {
        String::new()
    };
    let mut html = format!(
        r#"<form class="ord-form" method="post" action="/ord-forms/{workspace}/{}" data-ord-form aria-label="{}"{protection}>
<input type="hidden" name="_csrf" value="{}"><input type="hidden" name="_token" value="{}">
<div class="ord-form-status" role="status" aria-live="polite">{}</div><div class="ord-form-fields">"#,
        form.id,
        e(&form.name),
        e(session),
        e(token),
        if errors.is_empty() {
            String::new()
        } else {
            e(&form.settings.error_message)
        }
    );
    for field in &form.fields {
        let id = format!("ordf-{instance}-{}", field.id);
        let name = field.input_name();
        let defaults: Vec<String> = if field.kind == "checkboxes" {
            field.default_value.lines().map(str::to_owned).collect()
        } else if field.kind == "consent" {
            Vec::new()
        } else {
            vec![field.default_value.clone()]
        };
        let values = posted
            .map(|p| p.get(&name).cloned().unwrap_or_default())
            .unwrap_or(defaults);
        let value = e(values.first().map_or("", String::as_str));
        let label = e(&field.label);
        if field.kind == "hidden" {
            html.push_str(&format!(
                r#"<input type="hidden" name="{name}" value="{}">"#,
                e(&field.default_value)
            ));
            continue;
        }
        let error = errors.get(&field.id).map_or("", String::as_str);
        let mut description = Vec::new();
        if !field.help.is_empty() {
            description.push(format!("{id}-help"));
        }
        if !error.is_empty() {
            description.push(format!("{id}-error"));
        }
        let described = if description.is_empty() {
            String::new()
        } else {
            format!(r#" aria-describedby="{}""#, description.join(" "))
        };
        let invalid = if error.is_empty() {
            ""
        } else {
            " aria-invalid=\"true\""
        };
        let required = if field.required { " required" } else { "" };
        let marker = if field.required {
            r#" <span class="ord-form-required" aria-hidden="true">*</span>"#
        } else {
            ""
        };
        let group = matches!(field.kind.as_str(), "radio" | "checkboxes");
        html.push_str(&format!(
            r#"<{} class="ord-form-field ord-form-field--{} ord-form-width-{}"{}>"#,
            if group { "fieldset" } else { "div" },
            field.kind,
            field.width,
            if group { described.as_str() } else { "" }
        ));
        if group {
            html.push_str(&format!("<legend>{label}{marker}</legend>"));
        } else if !field.decorative() && field.kind != "consent" {
            html.push_str(&format!(r#"<label for="{id}">{label}{marker}</label>"#));
        }
        let attrs = format!(r#"id="{id}" name="{name}"{described}{invalid}{required}"#);
        let length = if matches!(field.kind.as_str(), "text" | "email" | "phone" | "textarea") {
            format!(
                r#" minlength="{}" maxlength="{}""#,
                field.min_length, field.max_length
            )
        } else {
            String::new()
        };
        let pattern = match field.rule.as_str() {
            "letters" => r#" pattern="[\p{L} ]+""#,
            "alphanumeric" => r#" pattern="[\p{L}\p{N} ]+""#,
            "digits" => r#" pattern="[0-9]+""#,
            _ => "",
        };
        match field.kind.as_str() {
            "heading" => html.push_str(&format!("<h3>{label}</h3>")),
            "paragraph" => html.push_str(&format!("<p>{}</p>", e(&field.default_value))),
            "textarea" => html.push_str(&format!(r#"<textarea {attrs}{length} rows="5" placeholder="{}">{value}</textarea>"#, e(&field.placeholder))),
            "select" => {
                html.push_str(&format!(r#"<select {attrs}><option value="">{}</option>"#, e(if field.placeholder.is_empty() { "Choose an option" } else { &field.placeholder })));
                for option in &field.options {
                    html.push_str(&format!(r#"<option value="{}"{}>{}</option>"#,
                        e(&option.value), if values.contains(&option.value) { " selected" } else { "" }, e(&option.label)));
                }
                html.push_str("</select>");
            }
            "radio" | "checkboxes" => {
                for (i, option) in field.options.iter().enumerate() {
                    let checked = if values.contains(&option.value) { " checked" } else { "" };
                    // Checkbox groups use shared JS validity; the server enforces required regardless.
                    let required = if field.kind == "radio" { required } else { "" };
                    html.push_str(&format!(r#"<label class="ord-form-choice" for="{id}-{i}"><input id="{id}-{i}" name="{name}" type="{}" value="{}"{checked}{required}{described}{invalid}{}> {}</label>"#,
                        if field.kind == "radio" { "radio" } else { "checkbox" }, e(&option.value),
                        if field.required && field.kind == "checkboxes" { r#" data-required-group="true""# } else { "" }, e(&option.label)));
                }
            }
            "consent" => html.push_str(&format!(r#"<label class="ord-form-choice" for="{id}"><input type="checkbox" {attrs} value="1"{}> {label}{marker}</label>"#,
                if values.iter().any(|v| v == "1") { " checked" } else { "" })),
            kind => {
                let kind = match kind { "phone" => "tel", other => other };
                let mut range = String::new();
                if kind == "number" {
                    range.push_str(r#" step="any""#);
                    if let Some(min) = field.min { range.push_str(&format!(r#" min="{min}""#)); }
                    if let Some(max) = field.max { range.push_str(&format!(r#" max="{max}""#)); }
                } else if kind == "date" {
                    if !field.min_date.is_empty() { range.push_str(&format!(r#" min="{}""#, e(&field.min_date))); }
                    if !field.max_date.is_empty() { range.push_str(&format!(r#" max="{}""#, e(&field.max_date))); }
                }
                html.push_str(&format!(r#"<input type="{kind}" {attrs} value="{value}" placeholder="{}"{length}{range}{pattern}>"#, e(&field.placeholder)));
            }
        }
        if !field.help.is_empty() {
            html.push_str(&format!(
                r#"<p class="ord-form-help" id="{id}-help">{}</p>"#,
                e(&field.help)
            ));
        }
        if !error.is_empty() {
            html.push_str(&format!(
                r#"<p class="ord-form-error" role="alert" id="{id}-error">{}</p>"#,
                e(error)
            ));
        }
        html.push_str(if group { "</fieldset>" } else { "</div>" });
    }
    html.push_str(&format!(
        r#"</div><div class="ord-form-honeypot" aria-hidden="true" hidden><label>Leave this field empty<input name="_website" tabindex="-1" autocomplete="off"></label></div><button class="ord-form-submit" type="submit">{}</button></form>"#,
        e(&form.settings.submit_text)
    ));
    if form.settings.recaptcha {
        html.push_str(r#"<p class="ord-form-help">Protected by reCAPTCHA. Google’s <a href="https://policies.google.com/privacy" rel="noopener noreferrer" target="_blank">Privacy Policy</a> and <a href="https://policies.google.com/terms" rel="noopener noreferrer" target="_blank">Terms of Service</a> apply.</p><noscript>Enable JavaScript to verify and submit this form.</noscript>"#);
    }
    html
}

fn form_response(mut response: Response, protected: bool) -> Response {
    if protected {
        response.extensions_mut().insert(web::Recaptcha);
    }
    response
}

pub(super) async fn embed(
    pool: &MySqlPool,
    workspace: u64,
    headers: &HeaderMap,
    secure: bool,
    page: String,
    peer: Option<SocketAddr>,
) -> Response {
    const MARKER: &str = "<!--ord-form:";
    if !page.contains(MARKER) {
        return Html(page).into_response();
    }
    let active = enabled(pool, workspace).await;
    if active {
        let Some(peer) = peer else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        if let Err(response) = limit(pool, workspace, peer, "view", 60).await {
            return response;
        }
    }
    let session = cookie(headers).unwrap_or_else(super::super::super::new_token);
    let mut output = String::new();
    let mut rest = page.as_str();
    let mut count = 0;
    let mut rendered = false;
    let mut protected = false;
    while let Some(start) = rest.find(MARKER) {
        output.push_str(&rest[..start]);
        let after = &rest[start + MARKER.len()..];
        let Some(end) = after.find("-->") else {
            break;
        };
        if active
            && count < 20
            && let Ok(id) = after[..end].parse::<u64>()
            && let Ok(form) = load(pool, workspace, id).await
            && form.status == "published"
        {
            match issue(pool, &form, &session).await {
                Ok(token) => {
                    output.push_str(&render(&form, workspace, &session, &token, None, &Errors::new()));
                    protected |= form.settings.recaptcha;
                    rendered = true;
                }
                Err(_) => output.push_str(r#"<p class="ord-form-unavailable" role="status">This form is temporarily unavailable.</p>"#),
            }
        }
        count += 1;
        rest = &after[end + 3..];
    }
    output.push_str(rest);
    if rendered {
        let assets = r#"<link rel="stylesheet" href="/assets/forms.css"><script src="/assets/forms.js" defer></script>"#;
        if let Some(index) = output.find("</head>") {
            output.insert_str(index, assets);
        } else {
            output.push_str(assets);
        }
    }
    if rendered {
        form_response(
            (
                [(header::SET_COOKIE, cookie_header(&session, secure))],
                Html(output),
            )
                .into_response(),
            protected,
        )
    } else {
        Html(output).into_response()
    }
}

async fn document(pool: &MySqlPool, workspace: u64, title: &str, content: &str) -> String {
    let theme = super::super::super::themes::resolved_theme(pool, workspace, None).await;
    let stylesheet = theme
        .map(|theme| {
            format!(
                r#"<link rel="stylesheet" href="/themes/{}/style.css">"#,
                web::escape(&theme.slug)
            )
        })
        .unwrap_or_default();
    format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta name="robots" content="noindex"><title>{}</title>{stylesheet}<link rel="stylesheet" href="/assets/forms.css"><script src="/assets/forms.js" defer></script></head><body class="ord-form-page"><main><h1>{}</h1>{content}</main></body></html>"#,
        web::escape(title),
        web::escape(title)
    )
}

pub(super) async fn view(
    State(state): State<AppState>,
    Path((workspace, id)): Path<(u64, u64)>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> PageResult {
    if !enabled(&state.pool, workspace).await {
        return Err(StatusCode::NOT_FOUND.into_response());
    }
    limit(&state.pool, workspace, peer, "view", 60).await?;
    let form = load(&state.pool, workspace, id).await?;
    if form.status != "published" {
        return Err(StatusCode::NOT_FOUND.into_response());
    }
    let session = cookie(&headers).unwrap_or_else(super::super::super::new_token);
    let token = issue(&state.pool, &form, &session).await?;
    let html = render(&form, workspace, &session, &token, None, &Errors::new());
    Ok(form_response(
        (
            [(
                header::SET_COOKIE,
                cookie_header(&session, state.secure_cookies),
            )],
            Html(document(&state.pool, workspace, &form.name, &html).await),
        )
            .into_response(),
        form.settings.recaptcha,
    ))
}

fn parse(bytes: &[u8]) -> Result<Posted, Response> {
    if bytes.len() > MAX_BODY {
        return Err(StatusCode::PAYLOAD_TOO_LARGE.into_response());
    }
    let mut posted = Posted::new();
    let mut count = 0;
    for (key, value) in url::form_urlencoded::parse(bytes) {
        count += 1;
        if count > 6500 || key.len() > 80 || value.len() > 40_000 {
            return Err(StatusCode::PAYLOAD_TOO_LARGE.into_response());
        }
        posted
            .entry(key.into_owned())
            .or_default()
            .push(value.into_owned());
    }
    Ok(posted)
}

fn one<'a>(posted: &'a Posted, name: &str) -> Option<&'a str> {
    posted
        .get(name)
        .filter(|v| v.len() == 1)
        .and_then(|v| v.first())
        .map(String::as_str)
}

async fn validation_response(
    pool: &MySqlPool,
    form: &FormDefinition,
    workspace: u64,
    session: &str,
    posted: &Posted,
    errors: &Errors,
    headers: &HeaderMap,
) -> PageResult {
    let status = StatusCode::UNPROCESSABLE_ENTITY;
    let token = issue(pool, form, session).await?;
    let html = render(form, workspace, session, &token, Some(posted), errors);
    if wants_json(headers) {
        Ok((
            status,
            axum::Json(json!({"ok":false,"html":html,"message":form.settings.error_message})),
        )
            .into_response())
    } else {
        Ok(form_response(
            (
                status,
                Html(document(pool, workspace, &form.name, &html).await),
            )
                .into_response(),
            form.settings.recaptcha,
        ))
    }
}

fn wants_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("application/json"))
}

pub(super) async fn submit(
    State(state): State<AppState>,
    Path((workspace, id)): Path<(u64, u64)>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    uri: Uri,
    RawForm(bytes): RawForm,
) -> PageResult {
    if !same_origin(&headers, &uri, state.secure_cookies) {
        return Err(StatusCode::FORBIDDEN.into_response());
    }
    let posted = parse(&bytes)?;
    let session = cookie(&headers).ok_or_else(|| StatusCode::FORBIDDEN.into_response())?;
    if one(&posted, "_csrf") != Some(session.as_str()) {
        return Err(StatusCode::FORBIDDEN.into_response());
    }
    let token = one(&posted, "_token")
        .filter(|v| valid_token(v))
        .ok_or_else(|| StatusCode::FORBIDDEN.into_response())?;
    if !enabled(&state.pool, workspace).await {
        return Err(StatusCode::NOT_FOUND.into_response());
    }
    limit(&state.pool, workspace, peer, "submit", 10).await?;
    let form = load(&state.pool, workspace, id).await?;
    if form.status != "published" {
        return Err(StatusCode::NOT_FOUND.into_response());
    }
    if posted.keys().any(|key| {
        !(form.settings.recaptcha && key == "_recaptcha")
            && !["_csrf", "_token", "_website"].contains(&key.as_str())
            && !form
                .fields
                .iter()
                .any(|f| !f.decorative() && f.input_name() == *key)
    }) {
        return Err(StatusCode::BAD_REQUEST.into_response());
    }
    if form.settings.spam && one(&posted, "_website").is_none_or(|v| !v.is_empty()) {
        return Err((StatusCode::UNPROCESSABLE_ENTITY, "Submission rejected.").into_response());
    }
    let answers = match validate_answers(&form, &posted) {
        Ok(answers) => answers,
        Err(errors) => {
            return validation_response(
                &state.pool,
                &form,
                workspace,
                &session,
                &posted,
                &errors,
                &headers,
            )
            .await;
        }
    };
    if form.settings.recaptcha {
        // Never hold a transaction open while waiting for Google.
        let host = super::super::super::permalinks::host(&headers, &uri).unwrap_or_default();
        let response = one(&posted, "_recaptcha").unwrap_or_default();
        if !recaptcha::verify(&state.pool, workspace, id, &host, response).await {
            let message = "reCAPTCHA verification failed. Please try again.";
            let status = StatusCode::UNPROCESSABLE_ENTITY;
            return Err(if wants_json(&headers) {
                (status, axum::Json(json!({"ok":false,"message":message}))).into_response()
            } else {
                (status, message).into_response()
            });
        }
    }
    let submission_id = super::super::super::new_token();
    let mut tx = database(state.pool.begin().await)?;
    // Serialize saves, unpublishing, and submissions so validation never uses a stale schema.
    let revision: Option<u64> = database(sqlx::query_scalar(&crate::db::sql(
        "SELECT revision FROM forms WHERE id = ? AND workspace_id = ? AND status = 'published' FOR UPDATE",
    )).bind(id).bind(workspace).fetch_optional(&mut *tx).await)?;
    if revision != Some(form.revision) {
        return Err((
            StatusCode::CONFLICT,
            "This form changed. Reload it before submitting.",
        )
            .into_response());
    }
    let claimed = database(sqlx::query(&crate::db::sql(
        "DELETE FROM form_tokens WHERE token_hash = ? AND cookie_hash = ? AND form_id = ? AND revision = ?
         AND expires_at > UTC_TIMESTAMP() AND (? = 0 OR created_at <= TIMESTAMPADD(SECOND, -2, UTC_TIMESTAMP()))",
    )).bind(super::super::super::token_hash(token).as_slice())
        .bind(super::super::super::token_hash(&session).as_slice()).bind(id).bind(form.revision)
        .bind(form.settings.spam).execute(&mut *tx).await)?.rows_affected();
    if claimed != 1 {
        return Err((StatusCode::CONFLICT, "This form expired, was already submitted, or was sent too quickly. Reload and try again.").into_response());
    }
    if form.settings.store {
        let search = answers
            .iter()
            .flat_map(|a| &a.display)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");
        database(sqlx::query(&crate::db::sql(
            "INSERT INTO form_submissions (id, workspace_id, form_id, form_name, snapshot, search_text, mail_status, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, UTC_TIMESTAMP())",
        )).bind(&submission_id).bind(workspace).bind(id).bind(&form.name)
            .bind(serde_json::to_string(&answers).unwrap_or_default()).bind(search)
            .bind(if form.settings.notify || form.settings.confirmation { "pending" } else { "disabled" })
            .execute(&mut *tx).await)?;
    }
    database(tx.commit().await)?;
    let (delivered, status) = notify(&state, workspace, &form, &submission_id, &answers).await;
    if form.settings.store {
        if sqlx::query(&crate::db::sql(
            "UPDATE form_submissions SET mail_status = ? WHERE id = ? AND workspace_id = ?",
        ))
        .bind(status)
        .bind(&submission_id)
        .bind(workspace)
        .execute(&state.pool)
        .await
        .is_err()
        {
            // The submission is already committed; do not encourage duplicate resubmission.
            eprintln!("Forms could not record mail status for a committed submission.");
        }
    } else if !delivered {
        return Err((
            StatusCode::BAD_GATEWAY,
            "Email delivery failed; this form does not store submissions. Please try again later.",
        )
            .into_response());
    }
    if wants_json(&headers) {
        Ok(axum::Json(json!({"ok":true,"message":form.settings.success_message,"redirect":form.settings.redirect})).into_response())
    } else if !form.settings.redirect.is_empty() {
        Ok(axum::response::Redirect::to(&form.settings.redirect).into_response())
    } else {
        Ok(Html(
            document(
                &state.pool,
                workspace,
                &form.name,
                &format!(
                    r#"<p class="ord-form-success" role="status">{}</p>"#,
                    web::escape(&form.settings.success_message)
                ),
            )
            .await,
        )
        .into_response())
    }
}

async fn notify(
    state: &AppState,
    workspace: u64,
    form: &FormDefinition,
    id: &str,
    answers: &[Answer],
) -> (bool, &'static str) {
    let s = &form.settings;
    if !s.notify && !s.confirmation {
        return (true, "disabled");
    }
    let Some(service) = super::super::mail::transport(&state.pool, workspace).await else {
        return (false, "failed");
    };
    let Ok(_permit) = MAIL_SLOTS.try_acquire() else {
        return (false, "failed");
    };
    let expand = |template: &str| interpolate(template, &form.name, id, answers);
    let mut delivered = !s.notify;
    let mut confirmation = !s.confirmation;
    if s.notify {
        let reply = expand(&s.reply_to);
        delivered = service
            .send(&crate::mail::Message {
                recipient: s.recipient.clone(),
                sender_name: s.sender_name.clone(),
                reply_to: (!reply.is_empty()).then_some(reply),
                subject: expand(&s.subject),
                body: expand(&s.email_body),
            })
            .await
            .is_ok();
    }
    if s.confirmation
        && let Some(recipient) = answers
            .iter()
            .find(|a| a.name == s.confirmation_field)
            .and_then(|a| a.value.first())
    {
        confirmation = service
            .send(&crate::mail::Message {
                recipient: recipient.clone(),
                sender_name: s.sender_name.clone(),
                reply_to: None,
                subject: expand(&s.confirmation_subject),
                body: expand(&s.confirmation_body),
            })
            .await
            .is_ok();
    }
    let successes =
        usize::from(s.notify && delivered) + usize::from(s.confirmation && confirmation);
    let requested = usize::from(s.notify) + usize::from(s.confirmation);
    (
        delivered,
        if successes == requested {
            "sent"
        } else if successes == 0 {
            "failed"
        } else {
            "partial"
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csrf_rejects_cross_site_and_duplicate_parameters_are_preserved() {
        let uri = "/ord-forms/1/2".parse().unwrap();
        let mut h = HeaderMap::new();
        h.insert(header::HOST, "example.com".parse().unwrap());
        assert!(!same_origin(&h, &uri, true));
        h.insert(header::ORIGIN, "https://evil.test".parse().unwrap());
        assert!(!same_origin(&h, &uri, true));
        h.insert(header::ORIGIN, "https://example.com".parse().unwrap());
        assert!(same_origin(&h, &uri, true));
        h.insert(header::ORIGIN, "https://example.com:444".parse().unwrap());
        assert!(!same_origin(&h, &uri, true));
        h.insert(header::ORIGIN, "http://example.com".parse().unwrap());
        assert!(!same_origin(&h, &uri, true));
        h.insert(header::ORIGIN, "https://example.com".parse().unwrap());
        h.insert("sec-fetch-site", "cross-site".parse().unwrap());
        assert!(!same_origin(&h, &uri, true));
        let p = parse(b"_csrf=a&_csrf=b&field_1=x&field_1=y").unwrap();
        assert!(one(&p, "_csrf").is_none());
        assert_eq!(p["field_1"].len(), 2);
    }

    #[test]
    fn output_escapes_labels_values_and_errors_and_consent_starts_unchecked() {
        let form = FormDefinition {
            id: 1,
            name: "<script>bad</script>".into(),
            fields: vec![Field {
                id: "a".repeat(32),
                label: "<script>bad</script>".into(),
                name: "consent".into(),
                kind: "consent".into(),
                required: true,
                ..Field::default()
            }],
            ..FormDefinition::default()
        };
        let html = render(
            &form,
            2,
            &"b".repeat(64),
            &"c".repeat(64),
            None,
            &Errors::new(),
        );
        assert!(!html.contains("<script>"));
        assert!(!html.contains(" checked"));
        assert!(html.contains(" required"));
        assert!(html.contains("&lt;script&gt;"));
        assert!(html.contains("action=\"/ord-forms/2/1\""));
    }
}

use super::*;

fn e(value: &str) -> String {
    web::escape(value)
}

fn hidden(ctx: &Context) -> String {
    format!(
        r#"<input type="hidden" name="csrf" value="{}"><input type="hidden" name="workspace_id" value="{}">"#,
        ctx.csrf, ctx.workspace_id
    )
}

fn nav(active: &str) -> String {
    let mut html = String::from(r#"<nav class="forms-nav" aria-label="Forms">"#);
    for (label, url) in [
        ("All Forms", ROOT),
        ("Add Form", "/ord-manage/forms/new"),
        ("Submissions", "/ord-manage/forms/submissions"),
        ("Settings", "/ord-manage/plugins/ord-forms/settings"),
    ] {
        html.push_str(&format!(
            r#"<a href="{url}"{}>{label}</a>"#,
            if label == active {
                r#" aria-current="page""#
            } else {
                ""
            }
        ));
    }
    html.push_str("</nav>");
    html
}

async fn screen(
    state: &AppState,
    ctx: &Context,
    title: &str,
    active: &str,
    body: &str,
) -> Response {
    page(state, ctx, Some(ID), "Plugins", &format!(
        r#"<section class="dashboard forms-admin"><p class="eyebrow">ORD FORMS</p><div class="dashboard-heading"><div><h1>{}</h1><p class="intro">Build a conversation. Keep every response in one place.</p></div></div>{}{body}</section>"#, e(title), nav(active)
    )).await
}

fn checked(on: bool) -> &'static str {
    if on { " checked" } else { "" }
}

fn input(name: &str, label: &str, value: &str, kind: &str, max: usize) -> String {
    format!(
        r#"<label for="forms-{name}">{label}</label><input id="forms-{name}" name="{name}" type="{kind}" value="{}" maxlength="{max}">"#,
        e(value)
    )
}

fn textarea(name: &str, label: &str, value: &str, max: usize) -> String {
    format!(
        r#"<label for="forms-{name}">{label}</label><textarea class="content-textarea" id="forms-{name}" name="{name}" rows="4" maxlength="{max}">{}</textarea>"#,
        e(value)
    )
}

fn toggle(name: &str, label: &str, value: bool) -> String {
    format!(
        r#"<label class="content-checkbox"><input type="checkbox" name="{name}" value="1"{}> {label}</label>"#,
        checked(value)
    )
}

pub(super) async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<Values>,
) -> PageResult {
    let ctx = require(&state, &headers).await?;
    let number = page_number(&query)?;
    let rows = database(sqlx::query(&crate::db::sql(
        "SELECT f.id, f.name, f.status, (SELECT COUNT(*) FROM form_submissions s WHERE s.form_id = f.id) AS total
         FROM forms f WHERE f.workspace_id = ? ORDER BY f.id DESC LIMIT 51 OFFSET ?",
    )).bind(ctx.workspace_id).bind((number - 1) * 50).fetch_all(&state.pool).await)?;
    let mut cards = String::new();
    for row in rows.iter().take(50) {
        let id: u64 = row.get("id");
        let status: &str = row.get("status");
        cards.push_str(&format!(
            r#"<tr><td><a href="{ROOT}/{id}/edit"><strong>{}</strong></a><small>Form #{id} · <code>{{{{form:{id}}}}}</code></small></td><td>{}</td><td><a href="{ROOT}/submissions?form={id}">{}</a></td><td><form class="forms-inline" method="post" action="{ROOT}/{id}/action">{}<button class="secondary" name="action" value="duplicate">Duplicate</button><button class="secondary" name="action" value="{}">{}</button></form></td></tr>"#,
            e(row.get("name")), badge(status), row.get::<i64, _>("total"), hidden(&ctx),
            if status == "published" { "unpublish" } else { "publish" },
            if status == "published" { "Unpublish" } else { "Publish" }
        ));
    }
    let content = if cards.is_empty() {
        r#"<div class="forms-empty"><h2>Your first form starts here.</h2><p>Create a contact form, signup, or enquiry without writing code.</p><a class="site-action" href="/ord-manage/forms/new">Add form</a></div>"#.to_owned()
    } else {
        format!(
            r#"<div class="forms-table-wrap"><table class="forms-table"><thead><tr><th>Form</th><th>Status</th><th>Submissions</th><th>Actions</th></tr></thead><tbody>{cards}</tbody></table></div>"#
        )
    };
    let pager = pager(ROOT, number, rows.len() > 50, "");
    Ok(screen(&state, &ctx, "All Forms", "All Forms", &format!(
        r#"<section class="card"><div class="forms-toolbar"><h2>Your forms</h2><a class="site-action" href="{ROOT}/new">Add form</a></div>{content}{pager}</section>"#
    )).await)
}

fn parse_definition(values: &Values, id: u64) -> Result<FormDefinition, String> {
    let get = |key: &str| values.get(key).map_or("", String::as_str).trim().to_owned();
    let yes = |key: &str| values.get(key).is_some_and(|v| v == "1");
    let fields = serde_json::from_str::<Vec<Field>>(&get("fields"))
        .map_err(|_| "Invalid form fields. Reopen the builder.")?;
    let definition = FormDefinition {
        id,
        revision: get("revision").parse().unwrap_or(0),
        name: get("name"),
        status: get("status"),
        fields,
        site_key: None,
        settings: FormSettings {
            submit_text: get("submit_text"),
            success_message: get("success_message"),
            error_message: get("error_message"),
            redirect: get("redirect"),
            store: yes("store"),
            spam: yes("spam"),
            recaptcha: yes("recaptcha"),
            notify: yes("notify"),
            recipient: get("recipient"),
            subject: get("subject"),
            sender_name: get("sender_name"),
            reply_to: get("reply_to"),
            email_body: get("email_body"),
            confirmation: yes("confirmation"),
            confirmation_field: get("confirmation_field"),
            confirmation_subject: get("confirmation_subject"),
            confirmation_body: get("confirmation_body"),
        },
    };
    Ok(definition)
}

async fn builder(
    state: &AppState,
    ctx: &Context,
    definition: &FormDefinition,
    error: Option<&str>,
) -> Response {
    let s = &definition.settings;
    let mut settings = input("name", "Form name", &definition.name, "text", 120);
    settings.push_str(&input(
        "submit_text",
        "Submit button text",
        &s.submit_text,
        "text",
        120,
    ));
    settings.push_str(&textarea(
        "success_message",
        "Success message",
        &s.success_message,
        2000,
    ));
    settings.push_str(&textarea(
        "error_message",
        "Validation error message",
        &s.error_message,
        2000,
    ));
    settings.push_str(&input(
        "redirect",
        "Success redirect (local path, optional)",
        &s.redirect,
        "text",
        2048,
    ));
    settings.push_str(&toggle(
        "store",
        "Store submissions privately in Ord",
        s.store,
    ));
    settings.push_str(&toggle(
        "spam",
        "Enable honeypot and minimum fill-time spam checks",
        s.spam,
    ));
    settings.push_str("<p class=\"field-hint\">CSRF protection, single-use tokens, and rate limiting always remain enabled. With storage disabled, only configured email recipients receive the data.</p>");
    settings.push_str(&toggle(
        "recaptcha",
        "Protect this form with Google reCAPTCHA v3",
        s.recaptcha,
    ));
    settings.push_str(r#"<p class="field-hint">Requires JavaScript and a matching key pair in <a href="/ord-manage/plugins/ord-forms/settings#recaptcha" target="_blank" rel="noopener">Forms settings</a>. Google verifies each submission on your workspace domain.</p>"#);
    let mut email = toggle("notify", "Email an administrator", s.notify);
    email.push_str(&input(
        "recipient",
        "Recipient email",
        &s.recipient,
        "email",
        254,
    ));
    email.push_str(&input("subject", "Subject", &s.subject, "text", 500));
    email.push_str(&input(
        "sender_name",
        "Sender name",
        &s.sender_name,
        "text",
        120,
    ));
    email.push_str(&input(
        "reply_to",
        "Reply-to email or {{fields.email}}",
        &s.reply_to,
        "text",
        500,
    ));
    email.push_str(&textarea(
        "email_body",
        "Email body (plain text)",
        &s.email_body,
        20_000,
    ));
    email.push_str(&toggle(
        "confirmation",
        "Send a confirmation to the submitter",
        s.confirmation,
    ));
    email.push_str(&input(
        "confirmation_field",
        "Required email field name for confirmations",
        &s.confirmation_field,
        "text",
        60,
    ));
    email.push_str(&input(
        "confirmation_subject",
        "Confirmation subject",
        &s.confirmation_subject,
        "text",
        500,
    ));
    email.push_str(&textarea(
        "confirmation_body",
        "Confirmation body (plain text)",
        &s.confirmation_body,
        20_000,
    ));
    email.push_str(r#"<p class="field-hint">Variables: <code>{{form.name}}</code>, <code>{{fields.email}}</code>, <code>{{fields.first_name}}</code>, <code>{{submission.id}}</code>, <code>{{all_fields}}</code>. Use field names from the builder. From-address is configured on the server, never supplied by visitors.</p>"#);
    if super::super::mail::transport(&state.pool, ctx.workspace_id)
        .await
        .is_none()
    {
        email.insert_str(0, r#"<p class="message" role="status">Email is not configured. Configure the Mail plugin or set ORD_SENDMAIL_PATH and ORD_MAIL_FROM on the server before enabling notifications.</p>"#);
    }
    let heading = if definition.id == 0 {
        "Add Form"
    } else {
        "Edit Form"
    };
    let action = if definition.id == 0 {
        format!("{ROOT}/new")
    } else {
        format!("{ROOT}/{}/edit", definition.id)
    };
    let mut kinds = String::new();
    for kind in KINDS {
        kinds.push_str(&format!(
            r#"<button class="secondary" type="button" data-form-add="{kind}">{}</button>"#,
            match *kind {
                "textarea" => "Textarea",
                "radio" => "Radio buttons",
                "checkboxes" => "Checkboxes",
                "consent" => "Consent checkbox",
                "hidden" => "Hidden field",
                "text" => "Text",
                "email" => "Email",
                "phone" => "Phone",
                "number" => "Number",
                "select" => "Select",
                "date" => "Date",
                "heading" => "Heading",
                _ => "Paragraph",
            }
        ));
    }
    let error = error
        .map(|message| {
            format!(
                r#"<p class="message error" role="alert">{}</p>"#,
                e(message)
            )
        })
        .unwrap_or_default();
    let embed = if definition.id > 0 {
        format!(
            r#"<p class="field-hint">Theme helper: <code>{{{{form:{}}}}}</code>. Or add a <strong>Form</strong> content block and choose this form.</p>"#,
            definition.id
        )
    } else {
        String::new()
    };
    let delete = if definition.id > 0 {
        format!(
            r#"<details class="card forms-danger"><summary>Delete form</summary><p>This permanently removes this form and all its stored submissions.</p><form method="post" action="{ROOT}/{}/action">{}<label class="content-checkbox"><input type="checkbox" name="confirm" value="delete" required> Delete this form and its submissions</label><button class="secondary" name="action" value="delete">Permanently delete</button></form></details>"#,
            definition.id,
            hidden(ctx)
        )
    } else {
        String::new()
    };
    let fields = e(&serde_json::to_string(&definition.fields).unwrap_or_default());
    let body = format!(
        r#"{error}<form class="forms-builder-layout" method="post" action="{action}" data-form-builder novalidate>{hidden}
<input type="hidden" name="revision" value="{revision}"><input type="hidden" name="fields" value="{fields}" data-form-fields>
<div class="forms-builder-main"><section class="card"><div class="forms-toolbar"><div><h2>Form builder</h2><p class="field-hint">Add fields. Drag by the handle or use the move buttons.</p></div><span class="forms-count" data-form-count>0 / 64</span></div>
<div class="forms-palette">{kinds}</div><div class="forms-canvas" data-form-canvas></div><p class="field-hint" data-form-builder-status role="status" aria-live="polite"></p><noscript><p class="message error">The visual builder requires JavaScript. Enable it before editing or saving this form.</p></noscript></section>
<details class="card" open><summary>Form settings</summary>{settings}</details><details class="card"><summary>Email notifications</summary>{email}</details></div>
<aside class="card forms-publish"><h2>Publishing</h2><label for="forms-status">Status</label><select class="site-select" id="forms-status" name="status"><option value="draft"{draft}>Draft</option><option value="published"{published}>Published</option></select><p class="field-hint">Only published forms accept submissions.</p><button class="primary" type="submit" data-form-save disabled>Save form</button>{embed}<p class="field-hint">Changes are revision-checked to prevent overwriting another editor.</p></aside></form>{delete}<script src="/assets/forms-builder.js" defer></script>"#,
        hidden = hidden(ctx),
        revision = definition.revision,
        draft = if definition.status == "draft" {
            " selected"
        } else {
            ""
        },
        published = if definition.status == "published" {
            " selected"
        } else {
            ""
        },
    );
    let mut response = screen(
        state,
        ctx,
        heading,
        if definition.id == 0 {
            "Add Form"
        } else {
            "All Forms"
        },
        &body,
    )
    .await;
    if !error.is_empty() {
        *response.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
    }
    response
}

pub(super) async fn new(State(state): State<AppState>, headers: HeaderMap) -> PageResult {
    let ctx = require(&state, &headers).await?;
    Ok(builder(
        &state,
        &ctx,
        &FormDefinition {
            status: "draft".into(),
            ..FormDefinition::default()
        },
        None,
    )
    .await)
}

pub(super) async fn edit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> PageResult {
    let ctx = require(&state, &headers).await?;
    let form = load(&state.pool, ctx.workspace_id, id).await?;
    Ok(builder(&state, &ctx, &form, None).await)
}

pub(super) async fn persist(
    pool: &MySqlPool,
    workspace: u64,
    form: &FormDefinition,
) -> Result<u64, Response> {
    let mut tx = database(pool.begin().await)?;
    if form.settings.recaptcha && form.status == "published" {
        let configured = database(
            sqlx::query(&crate::db::sql(
                "SELECT workspace_id FROM form_recaptcha WHERE workspace_id = ? LOCK IN SHARE MODE",
            ))
            .bind(workspace)
            .fetch_optional(&mut *tx)
            .await,
        )?;
        if configured.is_none() {
            return Err(failure(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Save your reCAPTCHA v3 keys in Forms settings before publishing this form.",
            ));
        }
    }
    let settings = serde_json::to_string(&form.settings).unwrap_or_default();
    let id = if form.id == 0 {
        database(sqlx::query(&crate::db::sql(
            "INSERT INTO forms (workspace_id, name, status, settings, created_at, updated_at) VALUES (?, ?, ?, ?, UTC_TIMESTAMP(), UTC_TIMESTAMP())",
        )).bind(workspace).bind(&form.name).bind(&form.status).bind(settings).execute(&mut *tx).await)?.last_insert_id()
    } else {
        let revision: Option<u64> = database(
            sqlx::query_scalar(&crate::db::sql(
                "SELECT revision FROM forms WHERE id = ? AND workspace_id = ? FOR UPDATE",
            ))
            .bind(form.id)
            .bind(workspace)
            .fetch_optional(&mut *tx)
            .await,
        )?;
        if revision != Some(form.revision) {
            return Err(failure(
                StatusCode::CONFLICT,
                "This form changed or was deleted. Reopen it before saving.",
            ));
        }
        database(sqlx::query(&crate::db::sql(
            "UPDATE forms SET name = ?, status = ?, settings = ?, revision = revision + 1, updated_at = UTC_TIMESTAMP() WHERE id = ? AND workspace_id = ?",
        )).bind(&form.name).bind(&form.status).bind(settings).bind(form.id).bind(workspace).execute(&mut *tx).await)?;
        database(
            sqlx::query(&crate::db::sql("DELETE FROM form_fields WHERE form_id = ?"))
                .bind(form.id)
                .execute(&mut *tx)
                .await,
        )?;
        form.id
    };
    for (position, field) in form.fields.iter().enumerate() {
        database(
            sqlx::query(&crate::db::sql(
                "INSERT INTO form_fields (form_id, id, position, definition) VALUES (?, ?, ?, ?)",
            ))
            .bind(id)
            .bind(&field.id)
            .bind(position as u32)
            .bind(serde_json::to_string(field).unwrap_or_default())
            .execute(&mut *tx)
            .await,
        )?;
    }
    database(tx.commit().await)?;
    Ok(id)
}

async fn save(state: AppState, headers: HeaderMap, id: u64, values: Values) -> PageResult {
    let ctx = require(&state, &headers).await?;
    verify_admin(&state, &headers, &ctx, &values)?;
    let form = parse_definition(&values, id).map_err(|m| failure(StatusCode::BAD_REQUEST, &m))?;
    let mail_ready = super::super::mail::transport(&state.pool, ctx.workspace_id)
        .await
        .is_some();
    if let Err(message) = form.validate(mail_ready) {
        return Ok(builder(&state, &ctx, &form, Some(&message)).await);
    }
    if form.settings.recaptcha
        && form.status == "published"
        && recaptcha::settings(&state.pool, ctx.workspace_id)
            .await?
            .is_none()
    {
        return Ok(builder(
            &state,
            &ctx,
            &form,
            Some("Save your reCAPTCHA v3 keys in Forms settings before publishing this form."),
        )
        .await);
    }
    let id = persist(&state.pool, ctx.workspace_id, &form).await?;
    Ok(web::redirect(
        &headers,
        &format!("{ROOT}/{id}/edit?saved=1"),
    ))
}

pub(super) async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(values): Form<Values>,
) -> PageResult {
    save(state, headers, 0, values).await
}

pub(super) async fn update(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Form(values): Form<Values>,
) -> PageResult {
    save(state, headers, id, values).await
}

pub(super) async fn action(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Form(values): Form<Values>,
) -> PageResult {
    let ctx = require(&state, &headers).await?;
    verify_admin(&state, &headers, &ctx, &values)?;
    let mut form = load(&state.pool, ctx.workspace_id, id).await?;
    match values.get("action").map(String::as_str) {
        Some("duplicate") => {
            form.id = 0;
            form.revision = 0;
            form.status = "draft".into();
            form.name = format!("{} (copy)", form.name.chars().take(110).collect::<String>());
            for field in &mut form.fields {
                field.id = super::super::super::new_token()[..32].to_owned();
            }
            let id = persist(&state.pool, ctx.workspace_id, &form).await?;
            return Ok(web::redirect(&headers, &format!("{ROOT}/{id}/edit")));
        }
        Some("publish" | "unpublish") => {
            form.status = if values.get("action").is_some_and(|v| v == "publish") {
                "published"
            } else {
                "draft"
            }
            .into();
            form.validate(
                super::super::mail::transport(&state.pool, ctx.workspace_id)
                    .await
                    .is_some(),
            )
            .map_err(|m| failure(StatusCode::UNPROCESSABLE_ENTITY, &m))?;
            persist(&state.pool, ctx.workspace_id, &form).await?;
        }
        Some("delete") if values.get("confirm").is_some_and(|v| v == "delete") => {
            database(
                sqlx::query(&crate::db::sql(
                    "DELETE FROM forms WHERE workspace_id = ? AND id = ?",
                ))
                .bind(ctx.workspace_id)
                .bind(id)
                .execute(&state.pool)
                .await,
            )?;
        }
        _ => {
            return Err(failure(
                StatusCode::BAD_REQUEST,
                "Choose an action and explicitly confirm deletion when required.",
            ));
        }
    }
    Ok(web::redirect(&headers, ROOT))
}

pub(in crate::auth::plugins) async fn settings_page(state: &AppState, ctx: &Context) -> PageResult {
    if !enabled(&state.pool, ctx.workspace_id).await {
        return Err(StatusCode::FORBIDDEN.into_response());
    }
    let days: Option<u32> = database(
        sqlx::query_scalar(&crate::db::sql(
            "SELECT retention_days FROM form_settings WHERE workspace_id = ?",
        ))
        .bind(ctx.workspace_id)
        .fetch_optional(&state.pool)
        .await,
    )?;
    let mail = match super::super::mail::transport(&state.pool, ctx.workspace_id).await {
        Some(service) => format!("Configured ({})", service.describe()),
        None => "Not configured".to_owned(),
    };
    let body = format!(
        r#"<section class="card"><h2>Data retention</h2><p>Submission data is private to this workspace owner. Ord does not store visitor IP addresses or browser headers with responses.</p><form method="post" action="/ord-manage/plugins/ord-forms/settings">{}<label for="forms-retention">Keep submissions for (days)</label><input id="forms-retention" name="retention_days" type="number" min="1" max="3650" value="{}" required><p class="field-hint">Default: 90 days. Expired submissions are hidden immediately and permanently removed by an hourly cleanup, even when Forms is deactivated. Backups may retain copies; manage backup retention separately.</p><label class="content-checkbox"><input type="checkbox" name="confirm_retention" value="1" required> I understand expired submissions are permanently removed.</label><button class="primary" type="submit">Save settings</button></form></section><section class="card"><h2>Email service</h2><p>Status: {mail}</p><p class="field-hint">Activate the Mail plugin to send via SMTP or Resend, or set <code>ORD_SENDMAIL_PATH=/usr/sbin/sendmail</code> and <code>ORD_MAIL_FROM=forms@example.com</code> on the server for the local MTA. Credentials and transport paths cannot be configured by form visitors.</p><h2>Abuse controls</h2><p class="field-hint">All forms enforce server validation, same-origin CSRF protection, one-time expiring tokens, and 10 submission attempts per 10 minutes per workspace and network peer. A reverse proxy may share that peer address: apply per-client throttling at the proxy as well. Forwarded IP headers are deliberately not trusted.</p></section>"#,
        hidden(ctx),
        days.unwrap_or(90)
    );
    let (site, minimum) = recaptcha::settings(&state.pool, ctx.workspace_id)
        .await?
        .unwrap_or((String::new(), 5));
    let choices = (1..=10)
        .map(|score| {
            let selected = if score == minimum { " selected" } else { "" };
            format!(
                r#"<option value="{score}"{selected}>{:.1}</option>"#,
                f64::from(score) / 10.0
            )
        })
        .collect::<String>();
    let (key_status, remove) = if site.is_empty() {
        ("Enter both keys to set up verification.", String::new())
    } else {
        (
            "Secret key saved. Leave it blank to keep it, or enter a replacement.",
            toggle("remove_keys", "Remove both saved keys", false),
        )
    };
    let section = format!(
        r#"<section class="card" id="recaptcha"><h2>Google reCAPTCHA v3</h2>
<p>Register your workspace domain with <a href="https://www.google.com/recaptcha/admin/create" target="_blank" rel="noopener noreferrer">Google reCAPTCHA</a>. Use a v3 site key and its matching secret for siteverify. Then turn protection on in each form’s settings.</p>
<form method="post" action="/ord-manage/plugins/ord-forms/settings">
{}<input type="hidden" name="section" value="recaptcha">
{}<label for="forms-secret-key">Secret key</label><input id="forms-secret-key" name="secret_key" type="password" maxlength="128" autocomplete="new-password" spellcheck="false">
<p class="field-hint">{key_status}</p>
<label for="forms-minimum-score">Minimum score</label><select class="site-select" id="forms-minimum-score" name="minimum_score">{choices}</select>
<p class="field-hint">Start with 0.5. Higher scores are stricter and may block genuine visitors. Protected forms reject submissions if Google cannot verify them.</p>
<p class="field-hint">Protected forms load Google’s script on submission. Review your privacy notice before enabling it. Keep database backups private because they contain the secret key.</p>
{remove}<button class="primary" type="submit">Save reCAPTCHA settings</button></form></section>"#,
        hidden(ctx),
        input("site_key", "Site key", &site, "text", 128)
    );
    Ok(screen(
        state,
        ctx,
        "Settings",
        "Settings",
        &format!("{section}{body}"),
    )
    .await)
}

pub(in crate::auth::plugins) async fn save_settings(
    state: &AppState,
    headers: &HeaderMap,
    ctx: &Context,
    values: &Values,
) -> PageResult {
    if !enabled(&state.pool, ctx.workspace_id).await {
        return Err(StatusCode::FORBIDDEN.into_response());
    }
    verify_admin(state, headers, ctx, values)?;
    if values.get("section").map(String::as_str) == Some("recaptcha") {
        recaptcha::save(&state.pool, ctx.workspace_id, values).await?;
        return Ok(web::redirect(
            headers,
            "/ord-manage/plugins/ord-forms/settings?saved=1#recaptcha",
        ));
    }
    let days = values
        .get("retention_days")
        .and_then(|v| v.parse::<u32>().ok())
        .filter(|n| (1..=3650).contains(n))
        .ok_or_else(|| failure(StatusCode::BAD_REQUEST, "Choose 1-3650 retention days."))?;
    if values.get("confirm_retention").map(String::as_str) != Some("1") {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Confirm the retention policy before saving.",
        ));
    }
    database(sqlx::query(&crate::db::sql(
        "INSERT INTO form_settings (workspace_id, retention_days) VALUES (?, ?) ON DUPLICATE KEY UPDATE retention_days = VALUES(retention_days)",
    )).bind(ctx.workspace_id).bind(days).execute(&state.pool).await)?;
    Ok(web::redirect(
        headers,
        "/ord-manage/plugins/ord-forms/settings?saved=1",
    ))
}

#[derive(Default)]
struct Filters {
    form: u64,
    after: String,
    before: String,
    search: String,
}

fn filters(query: &Values) -> Result<Filters, Response> {
    let form = query
        .get("form")
        .map(|v| v.parse::<u64>())
        .transpose()
        .map_err(|_| failure(StatusCode::BAD_REQUEST, "Invalid form filter."))?
        .unwrap_or(0);
    let after = query.get("after").cloned().unwrap_or_default();
    let before = query.get("before").cloned().unwrap_or_default();
    let search = query.get("search").cloned().unwrap_or_default();
    if (!after.is_empty() && !valid_date(&after))
        || (!before.is_empty() && !valid_date(&before))
        || (!after.is_empty() && !before.is_empty() && after > before)
        || search.chars().count() > 200
    {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Check date and search filters.",
        ));
    }
    Ok(Filters {
        form,
        after,
        before,
        search,
    })
}

const WHERE: &str = "workspace_id = ? AND (? = 0 OR form_id = ?) AND (? = '' OR created_at >= ?)
    AND (? = '' OR created_at < TIMESTAMPADD(DAY, 1, CAST(? AS DATE)))
    AND (? = '' OR LOCATE(?, CONCAT(form_name, '\\n', search_text)) > 0)
    AND created_at >= TIMESTAMPADD(DAY, -COALESCE((SELECT retention_days FROM form_settings WHERE workspace_id = ?), 90), UTC_TIMESTAMP())";

fn bind_filter<'a>(
    query: sqlx::query::Query<'a, sqlx::MySql, sqlx::mysql::MySqlArguments>,
    workspace: u64,
    filter: &Filters,
) -> sqlx::query::Query<'a, sqlx::MySql, sqlx::mysql::MySqlArguments> {
    query
        .bind(workspace)
        .bind(filter.form)
        .bind(filter.form)
        .bind(filter.after.clone())
        .bind(filter.after.clone())
        .bind(filter.before.clone())
        .bind(filter.before.clone())
        .bind(filter.search.clone())
        .bind(filter.search.clone())
        .bind(workspace)
}

fn query_string(filter: &Filters) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .append_pair("form", &filter.form.to_string())
        .append_pair("after", &filter.after)
        .append_pair("before", &filter.before)
        .append_pair("search", &filter.search)
        .finish()
}

fn page_number(query: &Values) -> Result<u64, Response> {
    query
        .get("page")
        .map(|v| v.parse::<u64>())
        .transpose()
        .ok()
        .flatten()
        .or_else(|| (!query.contains_key("page")).then_some(1))
        .filter(|n| (1..=1_000_000).contains(n))
        .ok_or_else(|| failure(StatusCode::BAD_REQUEST, "Invalid page number."))
}

fn pager(path: &str, number: u64, more: bool, query: &str) -> String {
    let mut html = String::from(r#"<nav class="forms-pagination" aria-label="Pagination">"#);
    let suffix = if query.is_empty() {
        String::new()
    } else {
        format!("&amp;{}", e(query))
    };
    if number > 1 {
        html.push_str(&format!(
            r#"<a href="{path}?page={}{suffix}">Previous</a>"#,
            number - 1
        ));
    }
    html.push_str(&format!("<span>Page {number}</span>"));
    if more {
        html.push_str(&format!(
            r#"<a href="{path}?page={}{suffix}">Next</a>"#,
            number + 1
        ));
    }
    html.push_str("</nav>");
    html
}

pub(super) async fn submissions(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<Values>,
) -> PageResult {
    let ctx = require(&state, &headers).await?;
    let filter = filters(&query)?;
    let number = page_number(&query)?;
    let sql = crate::db::sql(&format!(
        "SELECT id, form_id, form_name, is_read, mail_status, DATE_FORMAT(created_at, '%Y-%m-%d %H:%i:%s') AS created FROM form_submissions WHERE {WHERE} ORDER BY created_at DESC, id DESC LIMIT 51 OFFSET ?"
    ));
    let rows = database(
        bind_filter(sqlx::query(&sql), ctx.workspace_id, &filter)
            .bind((number - 1) * 50)
            .fetch_all(&state.pool)
            .await,
    )?;
    let forms = database(
        sqlx::query(&crate::db::sql(
            "SELECT id, name FROM forms WHERE workspace_id = ? ORDER BY name LIMIT 500",
        ))
        .bind(ctx.workspace_id)
        .fetch_all(&state.pool)
        .await,
    )?;
    let mut options = String::from("<option value=\"0\">All forms</option>");
    for form in forms {
        let id: u64 = form.get("id");
        options.push_str(&format!(
            r#"<option value="{id}"{}>{}</option>"#,
            if id == filter.form { " selected" } else { "" },
            e(form.get("name"))
        ));
    }
    let mut table = String::new();
    for row in rows.iter().take(50) {
        let id: &str = row.get("id");
        table.push_str(&format!(
            r#"<tr><td><a href="{ROOT}/submissions/{id}"><strong>{}</strong></a><small>{}</small></td><td>{}</td><td>{}</td><td>{}</td></tr>"#,
            e(row.get("form_name")), &id[..12], e(row.get("created")),
            if row.get::<i8, _>("is_read") == 0 { "Unread" } else { "Read" }, e(row.get("mail_status"))
        ));
    }
    if table.is_empty() {
        table = "<tr><td colspan=\"4\">No submissions match these filters.</td></tr>".into();
    }
    let qs = query_string(&filter);
    let body = format!(
        r#"<section class="card"><form class="forms-filters" method="get" action="{ROOT}/submissions"><label>Form<select class="site-select" name="form">{options}</select></label><label>From (UTC)<input type="date" name="after" value="{}"></label><label>Through (UTC)<input type="date" name="before" value="{}"></label><label>Search<input name="search" value="{}" maxlength="200"></label><button class="secondary">Filter</button></form><p class="field-hint">Personal data stays inside this workspace. Email status reports local transport acceptance, not delivery to the recipient's inbox.</p><a class="site-action" href="{ROOT}/submissions/export?{}">Export filtered CSV</a><div class="forms-table-wrap"><table class="forms-table"><thead><tr><th>Form / submission</th><th>Submitted (UTC)</th><th>Status</th><th>Email</th></tr></thead><tbody>{table}</tbody></table></div>{}</section>"#,
        e(&filter.after),
        e(&filter.before),
        e(&filter.search),
        e(&qs),
        pager(&format!("{ROOT}/submissions"), number, rows.len() > 50, &qs)
    );
    Ok(screen(&state, &ctx, "Submissions", "Submissions", &body).await)
}

fn validate_submission_id(id: &str) -> Result<(), Response> {
    if id.len() == 64 && id.bytes().all(|c| c.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(StatusCode::NOT_FOUND.into_response())
    }
}

pub(super) async fn submission(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> PageResult {
    let ctx = require(&state, &headers).await?;
    validate_submission_id(&id)?;
    let row = database(sqlx::query(&crate::db::sql(
        "SELECT form_name, CAST(snapshot AS CHAR) AS snapshot, is_read, mail_status, DATE_FORMAT(created_at, '%Y-%m-%d %H:%i:%s') AS created
         FROM form_submissions WHERE id = ? AND workspace_id = ?
         AND created_at >= TIMESTAMPADD(DAY, -COALESCE((SELECT retention_days FROM form_settings WHERE workspace_id = ?), 90), UTC_TIMESTAMP())",
    )).bind(&id).bind(ctx.workspace_id).bind(ctx.workspace_id).fetch_optional(&state.pool).await)?
        .ok_or_else(|| StatusCode::NOT_FOUND.into_response())?;
    let answers: Vec<Answer> = serde_json::from_str(row.get("snapshot"))
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?;
    let mut details = String::new();
    for answer in answers {
        details.push_str(&format!(r#"<div><dt>{}</dt><dd class="forms-answer">{}</dd><dd><small>{} · {}</small></dd></div>"#,
            e(&answer.label), e(&answer.display.join(", ")), e(&answer.name), e(&answer.id)));
    }
    let read = row.get::<i8, _>("is_read") != 0;
    let body = format!(
        r#"<section class="card"><h2>{}</h2><p class="field-hint">{} UTC · Email: {} · Submission {id}</p><dl class="forms-details">{details}</dl><form class="forms-inline" method="post" action="{ROOT}/submissions/{id}">{}<button class="secondary" name="action" value="{}">Mark {}</button></form><details class="forms-danger"><summary>Delete submission</summary><form method="post" action="{ROOT}/submissions/{id}">{}<label class="content-checkbox"><input type="checkbox" name="confirm" value="delete" required> Permanently delete this submission</label><button class="secondary" name="action" value="delete">Delete submission</button></form></details></section>"#,
        e(row.get("form_name")),
        e(row.get("created")),
        e(row.get("mail_status")),
        hidden(&ctx),
        if read { "unread" } else { "read" },
        if read { "unread" } else { "read" },
        hidden(&ctx)
    );
    Ok(screen(&state, &ctx, "Submission", "Submissions", &body).await)
}

pub(super) async fn submission_action(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Form(values): Form<Values>,
) -> PageResult {
    let ctx = require(&state, &headers).await?;
    verify_admin(&state, &headers, &ctx, &values)?;
    validate_submission_id(&id)?;
    match values.get("action").map(String::as_str) {
        Some("read" | "unread") => {
            database(
                sqlx::query(&crate::db::sql(
                    "UPDATE form_submissions SET is_read = ? WHERE workspace_id = ? AND id = ?",
                ))
                .bind(values.get("action").is_some_and(|v| v == "read"))
                .bind(ctx.workspace_id)
                .bind(&id)
                .execute(&state.pool)
                .await,
            )?;
            Ok(web::redirect(&headers, &format!("{ROOT}/submissions/{id}")))
        }
        Some("delete") if values.get("confirm").is_some_and(|v| v == "delete") => {
            database(
                sqlx::query(&crate::db::sql(
                    "DELETE FROM form_submissions WHERE workspace_id = ? AND id = ?",
                ))
                .bind(ctx.workspace_id)
                .bind(&id)
                .execute(&state.pool)
                .await,
            )?;
            Ok(web::redirect(&headers, &format!("{ROOT}/submissions")))
        }
        _ => Err(failure(
            StatusCode::BAD_REQUEST,
            "Choose an action and confirm deletion when required.",
        )),
    }
}

pub(super) async fn export(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<Values>,
) -> PageResult {
    let ctx = require(&state, &headers).await?;
    let filter = filters(&query)?;
    let sql = crate::db::sql(&format!(
        "SELECT COUNT(*) AS total FROM form_submissions WHERE {WHERE}"
    ));
    let count = database(
        bind_filter(sqlx::query(&sql), ctx.workspace_id, &filter)
            .fetch_one(&state.pool)
            .await,
    )?
    .get::<i64, _>("total");
    if count > 10_000 {
        return Err(failure(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Narrow the filters to at most 10,000 submissions per export.",
        ));
    }
    // Long-format CSV preserves historical label changes and fields across forms.
    let mut csv = String::from(
        "\u{feff}submission_id,form_name,submitted_utc,field_id,field_name,field_label,value\r\n",
    );
    let sql = crate::db::sql(&format!(
        "SELECT id, form_name, CAST(snapshot AS CHAR) AS snapshot, DATE_FORMAT(created_at, '%Y-%m-%d %H:%i:%s') AS created FROM form_submissions WHERE {WHERE} ORDER BY created_at DESC, id DESC LIMIT 100 OFFSET ?"
    ));
    for offset in (0..count as u64).step_by(100) {
        let rows = database(
            bind_filter(sqlx::query(&sql), ctx.workspace_id, &filter)
                .bind(offset)
                .fetch_all(&state.pool)
                .await,
        )?;
        for row in rows {
            let answers: Vec<Answer> = serde_json::from_str(row.get("snapshot"))
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?;
            for answer in answers {
                let line = [
                    row.get::<&str, _>("id"),
                    row.get("form_name"),
                    row.get("created"),
                    &answer.id,
                    &answer.name,
                    &answer.label,
                    &answer.display.join(", "),
                ]
                .into_iter()
                .map(csv_cell)
                .collect::<Vec<_>>()
                .join(",");
                csv.push_str(&line);
                csv.push_str("\r\n");
                if csv.len() > 16 * 1024 * 1024 {
                    return Err(failure(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "Export exceeds 16 MB. Narrow the filters.",
                    ));
                }
            }
        }
    }
    Ok((
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"form-submissions.csv\"",
            ),
            (header::CACHE_CONTROL, "private, no-store"),
        ],
        csv,
    )
        .into_response())
}

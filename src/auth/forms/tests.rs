use super::*;
use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use tower::ServiceExt;

fn state(pool: MySqlPool) -> AppState {
    AppState {
        pool,
        secure_cookies: false,
        dummy_hash: String::new(),
        hashing: Arc::new(tokio::sync::Semaphore::new(1)),
        attempts: Arc::new(std::sync::Mutex::new(HashMap::new())),
    }
}

#[tokio::test]
async fn admin_routes_require_authentication_and_public_posts_require_csrf_before_database() {
    let state = state(
        sqlx::mysql::MySqlPoolOptions::new()
            .connect_lazy("mysql://unused:unused@127.0.0.1:1/unused")
            .unwrap(),
    );
    let app = routes().with_state(state);
    for (method, path) in [
        ("GET", ROOT),
        ("GET", "/ord-manage/forms/new"),
        ("POST", "/ord-manage/forms/new"),
        ("GET", "/ord-manage/forms/1/edit"),
        ("POST", "/ord-manage/forms/1/edit"),
        ("POST", "/ord-manage/forms/1/action"),
        ("GET", "/ord-manage/forms/submissions"),
        ("GET", "/ord-manage/forms/submissions/export"),
        ("GET", "/ord-manage/forms/submissions/abc"),
        ("POST", "/ord-manage/forms/submissions/abc"),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER, "{method} {path}");
        assert_eq!(response.headers()[header::LOCATION], "/ord-manage/login");
    }
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/ord-forms/1/1")
                .extension(ConnectInfo("127.0.0.1:9000".parse::<SocketAddr>().unwrap()))
                .header(header::HOST, "example.com")
                .header(header::ORIGIN, "http://evil.test")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[test]
fn native_forms_plugin_is_explicitly_scoped_and_themes_use_safe_markers() {
    let plugin = load_plugin(std::path::Path::new("plugins/ord-forms")).unwrap();
    assert!(plugin.compatible && plugin.ready() && plugin.native_forms);
    assert!(plugin.wasm.is_none() && !plugin.native_ai && !plugin.native_importer);
    assert_eq!(plugin.nav[0].children.len(), 4);
    assert_eq!(placeholder("42"), "<!--ord-form:42-->");
    assert_eq!(placeholder("0"), "");
    assert_eq!(placeholder("\"><script>"), "");
}

fn encoded(values: &[(&str, &str)]) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(values.iter().copied())
        .finish()
}

async fn body(response: Response) -> String {
    String::from_utf8(
        to_bytes(response.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap()
}

fn value(html: &str, name: &str) -> String {
    let marker = format!("name=\"{name}\" value=\"");
    html.split_once(&marker)
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap()
        .to_owned()
}

struct Fixture {
    workspace: u64,
    cookie: String,
    csrf: String,
    user: u64,
}

async fn owner(pool: &MySqlPool) -> Fixture {
    let unique = super::super::super::new_token();
    let user = sqlx::query(&crate::db::sql(
        "INSERT INTO users (username,email,password_hash,registered_at) VALUES (?,?,'unused',UTC_TIMESTAMP())",
    )).bind(&unique[..24]).bind(format!("{}@example.test", &unique[..24])).execute(pool).await.unwrap().last_insert_id();
    let workspace = sqlx::query(&crate::db::sql(
        "INSERT INTO workspaces (owner_id,domain,site_title,timezone,site_language,created_at) VALUES (?,?,'Forms test','UTC','en',UTC_TIMESTAMP())",
    )).bind(user).bind(format!("{}.test", &unique[..24])).execute(pool).await.unwrap().last_insert_id();
    sqlx::query(&crate::db::sql(
        "UPDATE users SET current_workspace_id = ? WHERE id = ?",
    ))
    .bind(workspace)
    .bind(user)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(&crate::db::sql(
        "INSERT INTO workspace_plugins (workspace_id,plugin_id,active) VALUES (?,?,1)",
    ))
    .bind(workspace)
    .bind(ID)
    .execute(pool)
    .await
    .unwrap();
    let session = super::super::super::new_token();
    sqlx::query(&crate::db::sql(
        "INSERT INTO sessions (token_hash,user_id,expires_at) VALUES (?,?,TIMESTAMPADD(HOUR,1,UTC_TIMESTAMP()))",
    )).bind(super::super::super::token_hash(&session)).bind(user).execute(pool).await.unwrap();
    let csrf = super::super::super::new_token();
    Fixture {
        workspace,
        cookie: format!("ord_session={session}; ord_csrf={csrf}"),
        csrf,
        user,
    }
}

fn definition() -> FormDefinition {
    FormDefinition {
        name: "Contact".into(),
        status: "published".into(),
        settings: FormSettings {
            spam: false,
            ..FormSettings::default()
        },
        fields: vec![
            Field {
                id: "a".repeat(32),
                name: "email".into(),
                label: "Email address".into(),
                kind: "email".into(),
                required: true,
                ..Field::default()
            },
            Field {
                id: "b".repeat(32),
                name: "topics".into(),
                label: "Topics".into(),
                kind: "checkboxes".into(),
                required: true,
                options: vec![
                    Choice {
                        value: "news".into(),
                        label: "News".into(),
                    },
                    Choice {
                        value: "events".into(),
                        label: "Events".into(),
                    },
                ],
                ..Field::default()
            },
            Field {
                id: "c".repeat(32),
                name: "consent".into(),
                label: "I agree".into(),
                kind: "consent".into(),
                required: true,
                ..Field::default()
            },
        ],
        ..FormDefinition::default()
    }
}

async fn public_get(app: &Router, workspace: u64, form: u64) -> (String, String) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/ord-forms/{workspace}/{form}"))
                .extension(ConnectInfo("127.0.0.1:9000".parse::<SocketAddr>().unwrap()))
                .header(header::HOST, "example.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let cookie = response.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    (body(response).await, cookie)
}

async fn send(app: &Router, path: &str, cookie: &str, values: &[(&str, &str)]) -> Response {
    app.clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(path)
                .extension(ConnectInfo("127.0.0.1:9000".parse::<SocketAddr>().unwrap()))
                .header(header::HOST, "example.test")
                .header(header::ORIGIN, "http://example.test")
                .header(header::COOKIE, cookie)
                .header(header::ACCEPT, "application/json")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(encoded(values)))
                .unwrap(),
        )
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires a dedicated disposable TEST_DATABASE_URL ending in _test; never production"]
async fn mysql_forms_persistence_isolation_replay_retention_and_export() {
    let url = std::env::var("TEST_DATABASE_URL").expect("dedicated TEST_DATABASE_URL");
    let parsed = url::Url::parse(&url).unwrap();
    assert!(
        parsed.path().ends_with("_test"),
        "Use a disposable database whose name ends with _test."
    );
    crate::db::set_prefix("ord_forms_test_".into());
    let pool = sqlx::mysql::MySqlPoolOptions::new()
        .max_connections(5)
        .connect(&url)
        .await
        .unwrap();
    super::super::super::initialize(&pool).await.unwrap();
    initialize(&pool).await.unwrap(); // Schema initialization is idempotent.
    let a = owner(&pool).await;
    let b = owner(&pool).await;
    let app = super::super::routes().with_state(state(pool.clone()));
    let mut form = definition();
    form.id = admin::persist(&pool, a.workspace, &form).await.unwrap();
    let path = format!("/ord-forms/{}/{}", a.workspace, form.id);
    let embedded = embed(
        &pool,
        a.workspace,
        &HeaderMap::new(),
        false,
        format!(
            "<html><head></head><body><!--ord-form:{0}--><!--ord-form:{0}--></body></html>",
            form.id
        ),
        Some("127.0.0.1:9000".parse().unwrap()),
    )
    .await;
    assert!(
        embedded.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .contains("HttpOnly")
    );
    let embedded = body(embedded).await;
    assert_eq!(embedded.matches("data-ord-form aria-label").count(), 2);
    assert!(embedded.contains("/assets/forms.js") && embedded.contains("/assets/forms.css"));
    let first = value(&embedded, "_token");
    let tail = embedded.split_once(&first).unwrap().1;
    assert!(!tail.contains(&format!("name=\"_token\" value=\"{first}\"")));
    let other_workspace = embed(
        &pool,
        b.workspace,
        &HeaderMap::new(),
        false,
        format!("<main><!--ord-form:{}--></main>", form.id),
        Some("127.0.0.1:9000".parse().unwrap()),
    )
    .await;
    assert!(!other_workspace.headers().contains_key(header::SET_COOKIE));
    assert_eq!(body(other_workspace).await, "<main></main>");

    // Ownership is checked independently from the active workspace in posted input.
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("{ROOT}/{}/edit", form.id))
                .header(header::COOKIE, &b.cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let response = send(
        &app,
        &format!("{ROOT}/{}/action", form.id),
        &a.cookie,
        &[
            ("csrf", &a.csrf),
            ("workspace_id", &b.workspace.to_string()),
            ("action", "unpublish"),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);

    let (html, cookie) = public_get(&app, a.workspace, form.id).await;
    let csrf = value(&html, "_csrf");
    let token = value(&html, "_token");
    let email = form.fields[0].input_name();
    let topics = form.fields[1].input_name();
    let consent = form.fields[2].input_name();
    let values = vec![
        ("_csrf", csrf.as_str()),
        ("_token", token.as_str()),
        ("_website", ""),
        (&email, "visitor@example.test"),
        (&topics, "news"),
        (&topics, "events"),
        (&consent, "1"),
    ];
    let mut invalid = values.clone();
    invalid[3].1 = "not-an-email";
    let response = send(&app, &path, &cookie, &invalid).await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body(response).await.contains("valid email address"));
    let response = send(&app, &path, &cookie, &values).await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body(response).await
    );
    let response = send(&app, &path, &cookie, &values).await;
    assert_eq!(
        response.status(),
        StatusCode::CONFLICT,
        "one-time token prevents replay"
    );
    let rows = sqlx::query(&crate::db::sql("SELECT id, CAST(snapshot AS CHAR) AS snapshot FROM form_submissions WHERE workspace_id = ?"))
        .bind(a.workspace).fetch_all(&pool).await.unwrap();
    assert_eq!(rows.len(), 1);
    let submission: String = rows[0].get("id");
    let snapshot: Vec<Answer> = serde_json::from_str(rows[0].get("snapshot")).unwrap();
    assert_eq!(snapshot[1].display, vec!["News", "Events"]);

    // Stable field ID survives a rename; old labels/values remain in the snapshot.
    form = load(&pool, a.workspace, form.id).await.unwrap();
    form.fields[0].label = "Renamed email".into();
    let revision = form.revision;
    admin::persist(&pool, a.workspace, &form).await.unwrap();
    assert!(
        admin::persist(&pool, a.workspace, &form).await.is_err(),
        "stale revisions conflict"
    );
    let loaded = load(&pool, a.workspace, form.id).await.unwrap();
    assert_eq!(loaded.fields[0].id, snapshot[0].id);
    assert_eq!(loaded.revision, revision + 1);
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("{ROOT}/submissions/{submission}"))
                .header(header::COOKIE, &a.cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let html = body(response).await;
    assert!(html.contains("Email address"));
    assert!(!html.contains("Renamed email"));
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("{ROOT}/submissions/{submission}"))
                .header(header::COOKIE, &b.cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("{ROOT}/submissions/export?search=visitor"))
                .header(header::COOKIE, &a.cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let csv = body(response).await;
    assert!(
        csv.contains("Email address")
            && csv.contains("visitor@example.test")
            && csv.contains("News, Events")
    );

    // Read/unread and duplication use the same CSRF/workspace checks.
    let response = send(
        &app,
        &format!("{ROOT}/submissions/{submission}"),
        &a.cookie,
        &[
            ("csrf", &a.csrf),
            ("workspace_id", &a.workspace.to_string()),
            ("action", "read"),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let read: i8 = sqlx::query_scalar(&crate::db::sql(
        "SELECT is_read FROM form_submissions WHERE id = ?",
    ))
    .bind(&submission)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(read, 1);
    let response = send(
        &app,
        &format!("{ROOT}/{}/action", form.id),
        &a.cookie,
        &[
            ("csrf", &a.csrf),
            ("workspace_id", &a.workspace.to_string()),
            ("action", "duplicate"),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let duplicate: u64 = sqlx::query_scalar(&crate::db::sql(
        "SELECT MAX(id) FROM forms WHERE workspace_id = ?",
    ))
    .bind(a.workspace)
    .fetch_one(&pool)
    .await
    .unwrap();
    let copy = load(&pool, a.workspace, duplicate).await.unwrap();
    assert_eq!(copy.status, "draft");
    assert_ne!(copy.fields[0].id, form.fields[0].id);
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/ord-forms/{}/{duplicate}", a.workspace))
                .extension(ConnectInfo("127.0.0.1:9000".parse::<SocketAddr>().unwrap()))
                .header(header::HOST, "example.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    // Public cross-workspace IDs, deactivation, and rate-limit enforcement.
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/ord-forms/{}/{}", b.workspace, form.id))
                .extension(ConnectInfo("127.0.0.1:9000".parse::<SocketAddr>().unwrap()))
                .header(header::HOST, "example.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let response = send(&app, &path, &cookie, &values).await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    for _ in 0..7 {
        let _ = send(&app, &path, &cookie, &values).await;
    }
    let response = send(&app, &path, &cookie, &values).await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    sqlx::query(&crate::db::sql(
        "UPDATE workspace_plugins SET active = 0 WHERE workspace_id = ? AND plugin_id = ?",
    ))
    .bind(a.workspace)
    .bind(ID)
    .execute(&pool)
    .await
    .unwrap();
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(ROOT)
                .header(header::COOKIE, &a.cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    // Retention still runs after deactivation.
    sqlx::query(&crate::db::sql("UPDATE form_submissions SET created_at = TIMESTAMPADD(DAY,-91,UTC_TIMESTAMP()) WHERE id = ?"))
        .bind(&submission).execute(&pool).await.unwrap();
    cleanup(&pool).await.unwrap();
    let remaining: i64 = sqlx::query_scalar(&crate::db::sql(
        "SELECT COUNT(*) FROM form_submissions WHERE id = ?",
    ))
    .bind(&submission)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(remaining, 0);
    for owner in [a, b] {
        sqlx::query(&crate::db::sql("DELETE FROM users WHERE id = ?"))
            .bind(owner.user)
            .execute(&pool)
            .await
            .unwrap();
    }
    pool.close().await;
}

#[test]
fn older_form_settings_default_to_no_captcha() {
    let settings = serde_json::from_str::<FormSettings>(r#"{"spam":true}"#).unwrap();
    assert!(settings.spam && !settings.recaptcha);
}

#[tokio::test]
#[ignore = "requires a dedicated disposable TEST_DATABASE_URL ending in _test"]
async fn mysql_forms_recaptcha() {
    let url = std::env::var("TEST_DATABASE_URL").unwrap();
    assert!(url::Url::parse(&url).unwrap().path().ends_with("_test"));
    crate::db::set_prefix("ord_captcha_test_".into());
    let pool = MySqlPool::connect(&url).await.unwrap();
    super::super::super::initialize(&pool).await.unwrap();
    let a = owner(&pool).await;
    let b = owner(&pool).await;
    let app = super::super::super::router(pool.clone(), false)
        .await
        .unwrap();
    let settings = "/ord-manage/plugins/ord-forms/settings";
    let site = "example_public_site_key_12345";
    let secret = "example_private_secret_key_12345";
    let workspace = a.workspace.to_string();
    let mut form = definition();
    form.settings.recaptcha = true;
    assert!(admin::persist(&pool, a.workspace, &form).await.is_err());
    let mut config = vec![
        ("section", "recaptcha"),
        ("workspace_id", &workspace),
        ("csrf", &a.csrf),
        ("site_key", site),
        ("secret_key", secret),
        ("minimum_score", "5"),
    ];
    let response = send(&app, settings, &a.cookie, &config).await;
    assert_eq!(
        response.status(),
        StatusCode::SEE_OTHER,
        "{}",
        body(response).await
    );
    assert!(
        recaptcha::settings(&pool, b.workspace)
            .await
            .unwrap()
            .is_none()
    );
    config[4].1 = "";
    config[5].1 = "7";
    assert_eq!(
        send(&app, settings, &a.cookie, &config).await.status(),
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        recaptcha::settings(&pool, a.workspace).await.unwrap(),
        Some((site.into(), 7))
    );
    config[3].1 = "replacement_site_key_12345";
    assert_eq!(
        send(&app, settings, &a.cookie, &config).await.status(),
        StatusCode::BAD_REQUEST
    );
    config[3].1 = site;
    let saved: String = sqlx::query_scalar(&crate::db::sql(
        "SELECT secret_key FROM form_recaptcha WHERE workspace_id = ?",
    ))
    .bind(a.workspace)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(saved, secret);
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(settings)
                .header(header::COOKIE, &a.cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let page = body(response).await;
    assert!(page.contains(site) && !page.contains(secret));
    form.id = admin::persist(&pool, a.workspace, &form).await.unwrap();
    let edit = format!("{ROOT}/{}/edit", form.id);
    let page = body(
        app.clone()
            .oneshot(
                Request::builder()
                    .uri(edit)
                    .header(header::COOKIE, &a.cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert!(page.contains(r#"name="recaptcha" value="1" checked"#) && !page.contains(secret));
    let path = format!("/ord-forms/{}/{}", a.workspace, form.id);
    let (html, cookie) = public_get(&app, a.workspace, form.id).await;
    assert!(html.contains(&format!(r#"data-recaptcha-key="{site}""#)));
    assert!(html.contains(&format!(
        r#"data-recaptcha-action="ord_form_{}_{}""#,
        a.workspace, form.id
    )));
    assert!(!html.contains(secret));
    let embedded = embed(
        &pool,
        a.workspace,
        &HeaderMap::new(),
        false,
        format!("<!--ord-form:{}-->", form.id),
        Some("127.0.0.1:9000".parse().unwrap()),
    )
    .await;
    assert!(embedded.extensions().get::<web::Recaptcha>().is_some());
    assert!(body(embedded).await.contains(site));
    let csrf = value(&html, "_csrf");
    let token = value(&html, "_token");
    let email = form.fields[0].input_name();
    let topics = form.fields[1].input_name();
    let consent = form.fields[2].input_name();
    let mut fields = vec![
        ("_csrf", csrf.as_str()),
        ("_token", token.as_str()),
        ("_website", ""),
        (&email, "test@example.test"),
        (&topics, "news"),
        (&consent, "1"),
    ];
    let response = send(&app, &path, &cookie, &fields).await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        body(response)
            .await
            .contains("reCAPTCHA verification failed")
    );
    fields.push(("_recaptcha", "token1"));
    fields.push(("_recaptcha", "token2"));
    assert_eq!(
        send(&app, &path, &cookie, &fields).await.status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let count: i64 = sqlx::query_scalar(&crate::db::sql(
        "SELECT COUNT(*) FROM form_submissions WHERE form_id = ?",
    ))
    .bind(form.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(count, 0);
    config.push(("remove_keys", "1"));
    assert_eq!(
        send(&app, settings, &a.cookie, &config).await.status(),
        StatusCode::CONFLICT
    );
    let mut current = load(&pool, a.workspace, form.id).await.unwrap();
    current.settings.recaptcha = false;
    admin::persist(&pool, a.workspace, &current).await.unwrap();
    assert_eq!(
        send(&app, settings, &a.cookie, &config).await.status(),
        StatusCode::SEE_OTHER
    );
    assert!(
        recaptcha::settings(&pool, a.workspace)
            .await
            .unwrap()
            .is_none()
    );
    let (html, _) = public_get(&app, a.workspace, form.id).await;
    assert!(!html.contains("recaptcha"));
}

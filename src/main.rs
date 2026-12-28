mod auth;
mod db;
mod install;
mod mail;
mod updates;
mod wasm;

use axum::{Router, routing::get};
use sqlx::mysql::MySqlPoolOptions;
use std::{env, net::SocketAddr, path::PathBuf, time::Duration};

fn load_environment() {
    if let Some(path) = env::var_os("ORD_ENV_FILE") {
        dotenvy::from_path(PathBuf::from(path)).ok();
    }
    dotenvy::dotenv().ok();
    if env::var_os("DATABASE_URL").is_none() {
        let home = env::var_os("HOME").map(PathBuf::from);
        for candidate in [
            Some(PathBuf::from("../ord-private/.env")),
            home.map(|h| h.join("ord-private/.env")),
        ]
        .into_iter()
        .flatten()
        {
            if dotenvy::from_path(&candidate).is_ok() {
                break;
            }
        }
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let argument = env::args().nth(1);
    if argument.as_deref() == Some("--ord-release-info") {
        println!(
            "{}",
            serde_json::json!({"version": updates::VERSION, "target": updates::TARGET, "protocol": 1})
        );
        return Ok(());
    }
    load_environment();
    if argument.as_deref() == Some("--ord-update-recover") {
        return updates::recover().map_err(|error| std::io::Error::other(error.to_string()).into());
    }
    if argument.as_deref() == Some("--ord-updater") {
        return updates::worker().map_err(|error| std::io::Error::other(error.to_string()).into());
    }
    let _runtime_lock =
        updates::startup_lock().map_err(|error| std::io::Error::other(error.to_string()))?;
    let address = env::var("BIND_ADDRESS").unwrap_or_else(|_| match env::var("PORT") {
        Ok(port) => format!("0.0.0.0:{port}"),
        Err(_) => "127.0.0.1:18765".into(),
    });
    if env::var("DATABASE_URL").is_err() {
        if env::var("ORD_REQUIRE_CONFIG").as_deref() == Ok("true") {
            return Err("Production configuration missing. Refusing to open the installer.".into());
        }
        let listener = tokio::net::TcpListener::bind(&address).await?;
        let (app, installed) = install::router();
        println!("ORD installer is running on {address} — open http://{address}/install");
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(installed)
        .await?;
        load_environment();
    }
    db::set_prefix(env::var("TABLE_PREFIX").unwrap_or_default());
    let database_url = env::var("DATABASE_URL")
        .map_err(|_| "DATABASE_URL must be set to a MySQL connection URL")?;
    let pool = MySqlPoolOptions::new()
        .max_connections(5)
        .acquire_timeout(Duration::from_secs(10))
        .connect(&database_url)
        .await
        .map_err(|_| "Could not connect to MySQL; check DATABASE_URL and database availability")?;
    auth::initialize(&pool).await?;
    let secure_cookies = match env::var("COOKIE_SECURE").as_deref() {
        Ok("false") => false,
        Ok("true") | Err(env::VarError::NotPresent) => true,
        _ => return Err("COOKIE_SECURE must be true or false".into()),
    };
    let health_pool = pool.clone();
    let app = Router::new()
        .route(
            "/health",
            get(move |headers: axum::http::HeaderMap| {
                let pool = health_pool.clone();
                async move {
                    use axum::response::IntoResponse;
                    if sqlx::query("SELECT 1").execute(&pool).await.is_err() {
                        return (
                            axum::http::StatusCode::SERVICE_UNAVAILABLE,
                            "Database unavailable",
                        )
                            .into_response();
                    }
                    if updates::health_probe(&headers) {
                        return (
                            [("cache-control", "no-store")],
                            format!(
                                "{}:{}",
                                updates::VERSION,
                                updates::probe_token().unwrap_or_default()
                            ),
                        )
                            .into_response();
                    }
                    if updates::maintenance() {
                        return (axum::http::StatusCode::SERVICE_UNAVAILABLE, "Maintenance")
                            .into_response();
                    }
                    "OK".into_response()
                }
            }),
        )
        .merge(auth::router(pool, secure_cookies).await?)
        .layer(axum::middleware::from_fn(maintenance));
    // A single-domain reverse proxy may replace Host with the loopback address.
    let app = if let Ok(host) = env::var("ORD_PUBLIC_HOST") {
        let authority = host.parse::<axum::http::uri::Authority>()?;
        let host = axum::http::HeaderValue::from_str(authority.as_str())?;
        app.layer(axum::middleware::from_fn(
            move |mut req: axum::extract::Request, next: axum::middleware::Next| {
                req.headers_mut()
                    .insert(axum::http::header::HOST, host.clone());
                next.run(req)
            },
        ))
    } else {
        app
    };
    let listener = tokio::net::TcpListener::bind(&address).await?;
    if let Some(path) = env::var_os("ORD_PID_FILE") {
        std::fs::write(path, format!("{}\n", std::process::id()))?;
    }
    println!("ORD is running on {address}");
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async {
        updates::SHUTDOWN
            .get_or_init(tokio::sync::Notify::new)
            .notified()
            .await;
    })
    .await?;
    Ok(())
}

async fn maintenance(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let path = request.uri().path();
    if updates::maintenance()
        && path != "/health"
        && !path.starts_with("/assets/")
        && !matches!(
            path,
            "/ord-manage/updates"
                | "/ord-manage/updates/status"
                | "/ord-manage/updates/check"
                | "/ord-manage/updates/install"
        )
    {
        return (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            [("retry-after", "120"), ("cache-control", "no-store")],
            "Ord is temporarily unavailable for a core update. Please try again shortly.",
        )
            .into_response();
    }
    next.run(request).await
}

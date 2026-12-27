mod auth;
mod db;
mod install;
mod wasm;

use axum::{Router, routing::get};
use sqlx::mysql::MySqlPoolOptions;
use std::{env, net::SocketAddr, time::Duration};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    dotenvy::dotenv().ok();
    let address = env::var("BIND_ADDRESS").unwrap_or_else(|_| match env::var("PORT") {
        Ok(port) => format!("0.0.0.0:{port}"),
        Err(_) => "127.0.0.1:18765".into(),
    });
    if env::var("DATABASE_URL").is_err() {
        let listener = tokio::net::TcpListener::bind(&address).await?;
        let (app, installed) = install::router();
        println!("ORD installer is running on {address} — open http://{address}/install");
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(installed)
        .await?;
        dotenvy::dotenv().ok();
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
    let app = Router::new()
        .route("/health", get(|| async { "OK" }))
        .merge(auth::router(pool, secure_cookies).await?);
    let listener = tokio::net::TcpListener::bind(&address).await?;
    println!("ORD is running on {address}");
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;
    Ok(())
}

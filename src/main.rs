mod auth;

use axum::{Router, routing::get};
use sqlx::mysql::MySqlPoolOptions;
use std::{env, net::SocketAddr, time::Duration};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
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
    let address = env::var("BIND_ADDRESS").unwrap_or_else(|_| "127.0.0.1:18765".into());
    let listener = tokio::net::TcpListener::bind(&address).await?;
    println!("ORD is running on {address}");
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;
    Ok(())
}

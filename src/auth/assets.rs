use super::AppState;
use axum::{
    Router,
    extract::Path,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/assets/site.css", get(stylesheet))
        .route("/assets/admin-bar.css", get(admin_bar_stylesheet))
        .route("/assets/htmx-2.0.4.min.js", get(htmx_script))
        .route("/assets/site.js", get(site_script))
        .route("/assets/menus.js", get(menus_script))
        .route("/assets/media.js", get(media_script))
        .route("/assets/content.js", get(content_script))
        .route("/assets/icons.js", get(super::icons::script))
        .route("/assets/hugeicons.json", get(super::icons::catalog))
        .route("/assets/hugeicons-LICENSE.md", get(super::icons::license))
        .route("/assets/ord-logo.png", get(logo))
        .route("/assets/ord-logo.webp", get(logo_webp))
        .route("/assets/codeoptimist.png", get(codeoptimist_logo))
        .route("/assets/codeoptimist.webp", get(codeoptimist_logo_webp))
        .route("/assets/favicon.png", get(favicon))
        .route("/favicon.ico", get(favicon))
        .route("/assets/fonts/{weight}", get(font))
        .route("/assets/design-assets-LICENSE.txt", get(design_license))
        .route_layer(axum::middleware::map_response(cache_bundled_asset))
}

async fn cache_bundled_asset(mut response: Response) -> Response {
    if response.status() == StatusCode::OK {
        // Embedded files have stable URLs, so keep the update window short.
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("public, max-age=300"),
        );
    }
    response
}

async fn codeoptimist_logo() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "image/png")],
        include_bytes!("../assets/images/codeoptimist.png").as_slice(),
    )
}

async fn codeoptimist_logo_webp() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "image/webp")],
        include_bytes!("../assets/images/codeoptimist.webp").as_slice(),
    )
}

async fn favicon() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "image/png")],
        include_bytes!("../assets/images/favicon.png").as_slice(),
    )
}

async fn logo() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "image/png")],
        include_bytes!("../assets/images/ord-logo.png").as_slice(),
    )
}

async fn logo_webp() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "image/webp")],
        include_bytes!("../assets/images/ord-logo.webp").as_slice(),
    )
}

async fn font(Path(weight): Path<String>) -> Response {
    let bytes: &'static [u8] = match weight.as_str() {
        "400.woff" => include_bytes!("../assets/fonts/open-sans-400.woff"),
        "600.woff" => include_bytes!("../assets/fonts/open-sans-600.woff"),
        "700.woff" => include_bytes!("../assets/fonts/open-sans-700.woff"),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    ([(header::CONTENT_TYPE, "font/woff")], bytes).into_response()
}

async fn design_license() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        include_str!("../assets/design-assets-LICENSE.txt"),
    )
}

async fn htmx_script() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        include_str!("../assets/js/htmx-2.0.4.min.js"),
    )
}

async fn site_script() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        include_str!("../assets/js/site.js"),
    )
}

async fn menus_script() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        include_str!("../assets/js/menus.js"),
    )
}

async fn media_script() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        include_str!("../assets/js/media.js"),
    )
}

async fn content_script() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        include_str!("../assets/js/content.js"),
    )
}

async fn stylesheet() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        include_str!("../assets/css/site.css"),
    )
}

async fn admin_bar_stylesheet() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        include_str!("../assets/css/admin-bar.css"),
    )
}

#[cfg(test)]
mod tests {
    use axum::{
        body::Body,
        http::{Request, StatusCode, header},
    };
    use sqlx::mysql::MySqlPoolOptions;
    use tower::ServiceExt;

    #[tokio::test]
    async fn only_successful_static_assets_are_publicly_cacheable() {
        let pool = MySqlPoolOptions::new()
            .connect_lazy("mysql://unused@127.0.0.1:1/unused")
            .unwrap();
        let app = super::super::router(pool, true).await.unwrap();
        for (path, status, policy) in [
            ("/assets/site.css", StatusCode::OK, "public, max-age=300"),
            (
                "/assets/fonts/400.woff",
                StatusCode::OK,
                "public, max-age=300",
            ),
            ("/assets/media.js", StatusCode::OK, "public, max-age=300"),
            (
                "/themes/almeredirect/style.css",
                StatusCode::OK,
                "public, max-age=60",
            ),
            (
                "/themes/almeredirect/assets/logo.svg",
                StatusCode::OK,
                "public, max-age=60",
            ),
            (
                "/plugins/ord-consent/assets/consent.js",
                StatusCode::OK,
                "public, max-age=60",
            ),
            ("/assets/fonts/missing", StatusCode::NOT_FOUND, "no-store"),
            ("/ord-manage/login", StatusCode::OK, "no-store"),
            ("/ord-manage/media", StatusCode::SEE_OTHER, "no-store"),
        ] {
            let req = Request::builder().uri(path).body(Body::empty()).unwrap();
            let response = app.clone().oneshot(req).await.unwrap();
            assert_eq!(response.status(), status, "{path}");
            assert_eq!(response.headers()[header::CACHE_CONTROL], policy, "{path}");
            assert!(
                response
                    .headers()
                    .contains_key(header::CONTENT_SECURITY_POLICY)
            );
            if policy == "no-store" {
                assert!(
                    response.headers()["server-timing"]
                        .to_str()
                        .unwrap()
                        .starts_with("app;dur=")
                );
            }
        }
    }
}

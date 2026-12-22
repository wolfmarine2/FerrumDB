use axum::{http::header, response::Html, routing::get};
use std::{env, net::Ipv4Addr, path::PathBuf};

const CSP: &str = concat!(
    "default-src 'self'; style-src 'self' 'unsafe-inline'; ",
    "frame-ancestors 'none'; base-uri 'none'; object-src 'none'; form-action 'self'"
);

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let port = env::var("FERRUMDB_PORT")
        .unwrap_or_else(|_| "8978".into())
        .parse::<u16>()?;
    let dir = env::var_os("FERRUMDB_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("data"));
    let initial = env::var_os("FERRUMDB_ADMIN_PASSWORD")
        .map(|v| v.into_string().map_err(|_| "管理员密码必须为 UTF-8"))
        .transpose()?;
    let app = ferrumdb::app_with_admin(dir, initial.as_deref())?
        .route(
            "/",
            get(async || {
                (
                    [(header::CONTENT_SECURITY_POLICY, CSP)],
                    Html(include_str!("../web/index.html")),
                )
            }),
        )
        .route(
            "/app.js",
            get(async || {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    include_str!("../web/dist/app.js"),
                )
            }),
        )
        .route(
            "/style.css",
            get(async || {
                (
                    [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
                    include_str!("../web/style.css"),
                )
            }),
        )
        .route(
            "/admin.css",
            get(async || {
                (
                    [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
                    include_str!("../web/admin.css"),
                )
            }),
        )
        .route(
            "/logo.svg",
            get(async || {
                (
                    [(header::CONTENT_TYPE, "image/svg+xml")],
                    include_str!("../web/logo.svg"),
                )
            }),
        );
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
    println!("FerrumDB listening on http://{}", listener.local_addr()?);
    axum::serve(listener, app).await?;
    Ok(())
}

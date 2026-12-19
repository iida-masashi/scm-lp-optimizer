use std::env;
use std::net::SocketAddr;

use axum::{
    extract::DefaultBodyLimit,
    http::{header, StatusCode},
    response::{Html, IntoResponse},
    routing::{get, post},
    Json, Router,
};
use serde_json::json;

use scm_lp_optimizer::qa::answer_question;
use scm_lp_optimizer::run_optimization;
use scm_lp_optimizer::schema::{
    AskRequestPayload, AskResponsePayload, OptimizeRequestPayload, OptimizeResponsePayload,
};

const UI_HTML: &str = include_str!("../ui.html");

/// Sample scenarios served at `/examples` for the web console.
const EXAMPLES_JSON: &str = include_str!("examples.json");

async fn index_handler() -> Html<&'static str> {
    Html(UI_HTML)
}

async fn health_handler() -> impl IntoResponse {
    (
        StatusCode::OK,
        Json(json!({
            "status": "ok",
            "service": "scm-lp-optimizer",
            "engine": "clarabel-pure-rust"
        })),
    )
}

async fn examples_handler() -> impl IntoResponse {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
        EXAMPLES_JSON,
    )
}

async fn optimize_handler(
    Json(req): Json<Box<OptimizeRequestPayload>>,
) -> Result<(StatusCode, Json<OptimizeResponsePayload>), (StatusCode, Json<serde_json::Value>)> {
    // Run CPU-bound LP optimization on blocking thread pool
    let res = tokio::task::spawn_blocking(move || run_optimization(&req))
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({
                    "status": "error",
                    "error_msg": format!("Task join error: {}", e)
                })),
            )
        })?;

    match res {
        Ok(payload) => Ok((StatusCode::OK, Json(payload))),
        Err(err) => Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "status": "error",
                "objective_value": null,
                "bottlenecks": [],
                "warnings": [],
                "error_msg": err.to_string(),
                "facts": [],
                "edits": [],
                "line_utilizations": [],
                "transport_flows": [],
                "sku_psi_details": [],
                "root_causes": []
            })),
        )),
    }
}

async fn ask_handler(
    Json(req): Json<Box<AskRequestPayload>>,
) -> Result<(StatusCode, Json<AskResponsePayload>), (StatusCode, Json<serde_json::Value>)> {
    let res = tokio::task::spawn_blocking(move || answer_question(&req))
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({
                    "status": "error",
                    "error_msg": format!("Task join error: {}", e)
                })),
            )
        })?;

    match res {
        Ok(payload) => Ok((StatusCode::OK, Json(payload))),
        Err(err) => Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "status": "error",
                "error_msg": err.to_string()
            })),
        )),
    }
}

fn main() {
    let builder = std::thread::Builder::new()
        .name("scm-server-main".into())
        .stack_size(16 * 1024 * 1024);

    let handle = builder
        .spawn(|| {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .thread_stack_size(16 * 1024 * 1024)
                .build()
                .expect("Failed to build Tokio runtime");

            rt.block_on(async {
                let port: u16 = env::var("PORT")
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(8080);

                let app = Router::new()
                    .route("/", get(index_handler))
                    .route("/health", get(health_handler))
                    .route("/examples", get(examples_handler))
                    .route("/optimize", post(optimize_handler))
                    .route("/ask", post(ask_handler))
                    // Allow up to 64 MB payloads for large multi-year supply chain plans
                    .layer(DefaultBodyLimit::max(64 * 1024 * 1024));

                let addr = SocketAddr::from(([0, 0, 0, 0], port));
                println!("scm-lp-server listening on http://{}", addr);

                let listener = tokio::net::TcpListener::bind(addr)
                    .await
                    .expect("Failed to bind TCP listener");
                axum::serve(listener, app)
                    .await
                    .expect("Server execution error");
            });
        })
        .expect("Failed to spawn server main thread");

    handle.join().expect("Server main thread panicked");
}

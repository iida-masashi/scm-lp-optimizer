use std::collections::BTreeMap;
use std::env;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use axum::{
    extract::{ConnectInfo, DefaultBodyLimit, Path, State},
    http::{header, HeaderMap, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::{delete, get, post},
    Json, Router,
};
use serde_json::json;

use scm_lp_optimizer::qa::answer_question_with;
use scm_lp_optimizer::run::{new_run_id, utc, LogLevel, RunControl, RunLog};
use scm_lp_optimizer::schema::{AskRequestPayload, OptimizeRequestPayload, OptimizerError};
use scm_lp_optimizer::{available_solvers, run_optimization_with, ui, VERSION};

/// Sample scenarios served at `/examples` for the web console.
const EXAMPLES_JSON: &str = include_str!("examples.json");

async fn index_handler() -> Html<&'static str> {
    Html(ui::page())
}

async fn health_handler() -> impl IntoResponse {
    (
        StatusCode::OK,
        Json(json!({
            "status": "ok",
            "service": "scm-lp-optimizer",
            "engine": "clarabel-pure-rust",
            "version": VERSION,
            "solvers": available_solvers()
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

/// Header with the id of a run: chosen by the client, or by the server and returned.
const RUN_ID: &str = "x-run-id";

/// A computation in progress.
struct Running {
    control: Arc<RunControl>,
    started: Instant,
    started_at: String,
    client: IpAddr,
    solver: String,
    /// Rows of the facts table.
    facts: usize,
}

struct App {
    running: Mutex<BTreeMap<String, Running>>,
    log: RunLog,
    /// `SCM_LP_ADMIN_TOKEN`: needed to list the runs. Without it only this machine may.
    admin_token: Option<String>,
}

impl App {
    fn running(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Running>> {
        self.running.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn may_list(&self, headers: &HeaderMap, client: IpAddr) -> bool {
        let Some(token) = &self.admin_token else { return client.is_loopback() };
        let given = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "));
        given.is_some_and(|g| {
            // Compares every byte, so that the time tells nothing.
            g.len() == token.len() && g.bytes().zip(token.bytes()).fold(0, |d, (a, b)| d | (a ^ b)) == 0
        })
    }
}

/// Entry in the list of runs; gone when dropped.
struct Registered {
    app: Arc<App>,
    control: Arc<RunControl>,
}

impl Drop for Registered {
    fn drop(&mut self) {
        self.app.running().remove(self.control.id());
    }
}

fn error_response(status: StatusCode, message: String) -> Response {
    let body = json!({
        "status": if status == StatusCode::CONFLICT { "cancelled" } else { "error" },
        "objective_value": null,
        "bottlenecks": [],
        "warnings": [],
        "error_msg": message,
        "facts": [],
        "edits": [],
        "line_utilizations": [],
        "transport_flows": [],
        "sku_psi_details": [],
        "root_causes": []
    });
    (status, Json(body)).into_response()
}

fn register(app: &Arc<App>, headers: &HeaderMap, client: IpAddr, req: &OptimizeRequestPayload) -> Result<Registered, Box<Response>> {
    let id = match headers.get(RUN_ID) {
        None => new_run_id(),
        Some(v) => v
            .to_str()
            .ok()
            .filter(|v| (16..=64).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
            .ok_or_else(|| Box::new(error_response(StatusCode::BAD_REQUEST, "X-Run-Id は 16〜64 文字の英数字とハイフンで指定してください。".into())))?
            .to_string(),
    };
    let control = Arc::new(RunControl::new(id.clone()));
    let entry = Running {
        control: control.clone(),
        started: Instant::now(),
        started_at: utc(SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default()),
        client,
        solver: req.config.solver.clone(),
        facts: req.facts.len(),
    };
    let mut running = app.running();
    if running.contains_key(&id) {
        return Err(Box::new(error_response(StatusCode::BAD_REQUEST, "この X-Run-Id の計算は実行中です。".into())));
    }
    running.insert(id, entry);
    drop(running);
    Ok(Registered { app: app.clone(), control })
}

/// Run `work` on the blocking pool while it is in the list of runs. The entry stays until the work is
/// done, also when the client is gone.
async fn run_registered<T: serde::Serialize + Send + 'static>(
    registered: Registered,
    work: impl FnOnce(&RunControl) -> Result<T, OptimizerError> + Send + 'static,
) -> Response {
    let id = registered.control.id().to_string();
    let result = tokio::task::spawn_blocking(move || work(&registered.control)).await;
    let mut response = match result {
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, format!("Task join error: {e}")),
        Ok(Ok(payload)) => (StatusCode::OK, Json(payload)).into_response(),
        Ok(Err(e @ OptimizerError::Cancelled)) => error_response(StatusCode::CONFLICT, e.to_string()),
        Ok(Err(e)) => error_response(StatusCode::BAD_REQUEST, e.to_string()),
    };
    if let Ok(v) = id.parse() {
        response.headers_mut().insert(RUN_ID, v);
    }
    response
}

async fn optimize_handler(
    State(app): State<Arc<App>>,
    ConnectInfo(client): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<Box<OptimizeRequestPayload>>,
) -> Response {
    let registered = match register(&app, &headers, client.ip(), &req) {
        Ok(r) => r,
        Err(response) => return *response,
    };
    run_registered(registered, move |control| {
        app.log.started(control, &req);
        let result = run_optimization_with(&req, control);
        app.log.finished(control, &req, &result);
        result
    })
    .await
}

async fn ask_handler(
    State(app): State<Arc<App>>,
    ConnectInfo(client): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<Box<AskRequestPayload>>,
) -> Response {
    let registered = match register(&app, &headers, client.ip(), &req.request) {
        Ok(r) => r,
        Err(response) => return *response,
    };
    run_registered(registered, move |control| answer_question_with(&req, control)).await
}

/// Runs in progress, for the administrator: from this machine, or with the token.
async fn list_runs_handler(
    State(app): State<Arc<App>>,
    ConnectInfo(client): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if !app.may_list(&headers, client.ip()) {
        return error_response(StatusCode::FORBIDDEN, "実行中の計算の一覧は、サーバと同じ端末から、または SCM_LP_ADMIN_TOKEN のトークンで取得できます。".into());
    }
    let runs: Vec<_> = app
        .running()
        .iter()
        .map(|(id, r)| {
            json!({
                "run_id": id,
                "started_at": r.started_at,
                "elapsed_ms": r.started.elapsed().as_millis() as u64,
                "phase": r.control.phase().name(),
                "cancelling": r.control.is_cancelled(),
                "solver": r.solver,
                "facts": r.facts,
                "client": r.client.to_string()
            })
        })
        .collect();
    Json(json!({ "runs": runs })).into_response()
}

/// Cancel a run. Its random id is known to whoever started it and to those who may list the runs.
async fn cancel_run_handler(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    match app.running().get(&id) {
        Some(r) => {
            r.control.cancel();
            (StatusCode::ACCEPTED, Json(json!({ "status": "cancelling", "run_id": id }))).into_response()
        }
        None => error_response(StatusCode::NOT_FOUND, "この ID の計算は実行されていません。".into()),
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

                let state = Arc::new(App {
                    running: Mutex::new(BTreeMap::new()),
                    log: RunLog::from_env("server", LogLevel::Info),
                    admin_token: env::var("SCM_LP_ADMIN_TOKEN").ok().filter(|t| !t.is_empty()),
                });
                let app = Router::new()
                    .route("/", get(index_handler))
                    .route("/health", get(health_handler))
                    .route("/examples", get(examples_handler))
                    .route("/optimize", post(optimize_handler))
                    .route("/ask", post(ask_handler))
                    .route("/runs", get(list_runs_handler))
                    .route("/runs/:id", delete(cancel_run_handler))
                    // Allow up to 64 MB payloads for large multi-year supply chain plans
                    .layer(DefaultBodyLimit::max(64 * 1024 * 1024))
                    .with_state(state);

                let addr = SocketAddr::from(([0, 0, 0, 0], port));
                println!("scm-lp-server listening on http://{}", addr);

                let listener = tokio::net::TcpListener::bind(addr)
                    .await
                    .expect("Failed to bind TCP listener");
                axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
                    .await
                    .expect("Server execution error");
            });
        })
        .expect("Failed to spawn server main thread");

    handle.join().expect("Server main thread panicked");
}

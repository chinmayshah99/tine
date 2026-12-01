//! Minimal local web UI: JSON API + one embedded page. Binds 127.0.0.1 only.
//! Every handler calls the same `tine-fork` functions as the CLI (inside `spawn_blocking`).

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, Method, Request, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use std::net::TcpListener;
use std::sync::Arc;
use tine_fork::{BaseOpts, NewOpts, Tine};

const INDEX: &str = include_str!("../static/index.html");
const APP_JS: &str = include_str!("../static/app.js");
const APP_CSS: &str = include_str!("../static/app.css");

#[derive(Clone)]
struct AppState {
    tine: Tine,
    token: Arc<String>,
    port: u16,
}

pub fn bind(port: u16) -> anyhow::Result<TcpListener> {
    let l = TcpListener::bind(("127.0.0.1", port))?;
    l.set_nonblocking(true)?;
    Ok(l)
}

/// Read or create the per-home UI token (0600).
pub fn token(tine: &Tine) -> anyhow::Result<String> {
    let p = tine.home.ui_token();
    if let Ok(t) = std::fs::read_to_string(&p) {
        if t.trim().len() >= 32 {
            return Ok(t.trim().to_string());
        }
    }
    let t = hex::encode(rand::random::<[u8; 24]>());
    std::fs::write(&p, &t)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(t)
}

pub fn router(tine: Tine, port: u16) -> anyhow::Result<Router> {
    let token = Arc::new(token(&tine)?);
    let st = AppState { tine, token, port };
    Ok(Router::new()
        .route("/", get(index))
        .route(
            "/app.js",
            get(|| async { ([(header::CONTENT_TYPE, "text/javascript")], APP_JS) }),
        )
        .route(
            "/app.css",
            get(|| async { ([(header::CONTENT_TYPE, "text/css")], APP_CSS) }),
        )
        .route("/api/v1/repos", get(repos))
        .route("/api/v1/forks", get(forks).post(fork_new))
        .route("/api/v1/forks/:repo/:name", delete(fork_rm))
        .route("/api/v1/forks/:repo/:name/repair", post(fork_repair))
        .route("/api/v1/bases", get(bases))
        .route("/api/v1/bases/refresh", post(base_refresh))
        .route("/api/v1/detect", get(detect))
        .route("/api/v1/ops", get(ops))
        .route("/api/v1/ops/:id/log", get(op_log))
        .route("/api/v1/events", get(events))
        .route("/api/v1/gc", post(gc))
        .layer(middleware::from_fn_with_state(st.clone(), guard))
        .with_state(st))
}

pub fn serve(tine: Tine, listener: TcpListener) -> anyhow::Result<()> {
    let port = listener.local_addr()?.port();
    let app = router(tine, port)?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(async move {
        let l = tokio::net::TcpListener::from_std(listener)?;
        axum::serve(l, app)
            .with_graceful_shutdown(async {
                let _ = tokio::signal::ctrl_c().await;
            })
            .await?;
        Ok::<_, anyhow::Error>(())
    })
}

/// DNS-rebinding + CSRF protection.
async fn guard(State(st): State<AppState>, req: Request<Body>, next: Next) -> Response {
    let h = req.headers();
    let host = h
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let ok_hosts = [
        format!("127.0.0.1:{}", st.port),
        format!("localhost:{}", st.port),
    ];
    if !ok_hosts.iter().any(|o| o == host) {
        return (StatusCode::FORBIDDEN, "bad host").into_response();
    }
    if req.method() != Method::GET {
        let origin_ok = h
            .get(header::ORIGIN)
            .and_then(|v| v.to_str().ok())
            .map(|o| ok_hosts.iter().any(|x| o == format!("http://{x}")))
            .unwrap_or(false);
        let token_ok =
            h.get("x-tine-token").and_then(|v| v.to_str().ok()) == Some(st.token.as_str());
        let ct_ok = req.method() == Method::DELETE
            || h.get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .map(|c| c.starts_with("application/json"))
                .unwrap_or(false);
        if !(origin_ok && token_ok && ct_ok) {
            return (
                StatusCode::FORBIDDEN,
                "missing or bad origin/token/content-type",
            )
                .into_response();
        }
    }
    let mut res = next.run(req).await;
    let hd = res.headers_mut();
    hd.insert("content-security-policy", "default-src 'self'; script-src 'self'; style-src 'self'; connect-src 'self'; frame-ancestors 'none'".parse().unwrap());
    hd.insert("x-content-type-options", "nosniff".parse().unwrap());
    res
}

async fn index(State(st): State<AppState>) -> impl IntoResponse {
    Html(INDEX.replace("__TINE_TOKEN__", &st.token))
}

type ApiResult = Result<Json<Value>, (StatusCode, Json<Value>)>;

fn err(e: impl std::fmt::Display) -> (StatusCode, Json<Value>) {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"ok": false, "error": e.to_string()})),
    )
}

async fn blocking<T: serde::Serialize + Send + 'static>(
    f: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> ApiResult {
    match tokio::task::spawn_blocking(f).await {
        Ok(Ok(v)) => Ok(Json(json!({"ok": true, "data": v}))),
        Ok(Err(e)) => Err(err(format!("{e:#}"))),
        Err(e) => Err(err(e)),
    }
}

#[derive(Deserialize)]
struct RepoQ {
    repo: Option<String>,
}

fn repo_opt(t: &Tine, q: &Option<String>) -> anyhow::Result<Option<tine_state::RepoRow>> {
    Ok(match q {
        Some(k) if !k.is_empty() => Some(t.repo_by_key(k)?),
        _ => None,
    })
}

async fn repos(State(st): State<AppState>) -> ApiResult {
    blocking(move || Ok(st.tine.db()?.list_repos()?)).await
}

async fn forks(State(st): State<AppState>, Query(q): Query<RepoQ>) -> ApiResult {
    blocking(move || {
        let r = repo_opt(&st.tine, &q.repo)?;
        Ok(st.tine.fork_list(r.as_ref(), false)?)
    })
    .await
}

async fn bases(State(st): State<AppState>, Query(q): Query<RepoQ>) -> ApiResult {
    blocking(move || {
        let r = repo_opt(&st.tine, &q.repo)?;
        let db = st.tine.db()?;
        let v: Vec<Value> = db
            .list_bases(r.as_ref().map(|r| r.id.as_str()))?
            .into_iter()
            .map(|b| {
                let n = db.fork_count(&b.id).unwrap_or(0);
                let mut v = serde_json::to_value(&b).unwrap_or_default();
                v["forks"] = json!(n);
                v
            })
            .collect();
        Ok(v)
    })
    .await
}

async fn detect(State(st): State<AppState>, Query(q): Query<RepoQ>) -> ApiResult {
    blocking(move || {
        let r = repo_opt(&st.tine, &q.repo)?.ok_or_else(|| anyhow::anyhow!("repo required"))?;
        Ok(tine_adapters::resolve(std::path::Path::new(&r.path))?)
    })
    .await
}

async fn ops(State(st): State<AppState>) -> ApiResult {
    blocking(move || Ok(st.tine.db()?.recent_ops(20)?)).await
}

#[derive(Deserialize)]
struct LogQ {
    offset: Option<u64>,
}

async fn op_log(
    State(st): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<LogQ>,
) -> ApiResult {
    blocking(move || {
        let op = st.tine.db()?.get_op(&id)?;
        let bytes = std::fs::read(&op.log_path).unwrap_or_default();
        let off = (q.offset.unwrap_or(0) as usize).min(bytes.len());
        Ok(json!({"text": String::from_utf8_lossy(&bytes[off..]), "next": bytes.len(), "state": op.state}))
    })
    .await
}

#[derive(Deserialize)]
struct SinceQ {
    since: Option<i64>,
}

async fn events(State(st): State<AppState>, Query(q): Query<SinceQ>) -> ApiResult {
    blocking(move || {
        let db = st.tine.db()?;
        Ok(json!({"events": db.events_since(q.since.unwrap_or(0), 200)?, "last": db.last_event_seq()?}))
    })
    .await
}

#[derive(Deserialize)]
struct NewBody {
    repo: String,
    name: String,
    #[serde(default)]
    no_hooks: bool,
}

/// Long operation: accepted immediately, progress via /events and /ops.
async fn fork_new(State(st): State<AppState>, Json(b): Json<NewBody>) -> Response {
    let t = st.tine.clone();
    let check = {
        let (t, repo, name) = (t.clone(), b.repo.clone(), b.name.clone());
        tokio::task::spawn_blocking(move || -> anyhow::Result<tine_state::RepoRow> {
            tine_core::ForkName::parse(&name)?;
            Ok(t.repo_by_key(&repo)?)
        })
        .await
    };
    let repo = match check {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => return err(format!("{e:#}")).into_response(),
        Err(e) => return err(e).into_response(),
    };
    let op_id = tine_core::new_id();
    let opts = NewOpts {
        no_hooks: b.no_hooks,
        op_id: Some(op_id.clone()),
        ..Default::default()
    };
    tokio::task::spawn_blocking(move || {
        let _ = t.fork_new(&repo, &b.name, &opts);
    });
    (
        StatusCode::ACCEPTED,
        Json(json!({"ok": true, "data": {"op_id": op_id}})),
    )
        .into_response()
}

async fn fork_rm(
    State(st): State<AppState>,
    Path((repo, name)): Path<(String, String)>,
) -> ApiResult {
    blocking(move || {
        let r = st.tine.repo_by_key(&repo)?;
        let id = st.tine.fork_rm(&r, &name)?;
        let t = st.tine.clone();
        std::thread::spawn(move || {
            let _ = t.reap(&id);
        });
        Ok(name)
    })
    .await
}

async fn fork_repair(
    State(st): State<AppState>,
    Path((repo, name)): Path<(String, String)>,
) -> ApiResult {
    blocking(move || {
        let r = st.tine.repo_by_key(&repo)?;
        Ok(st.tine.fork_repair(&r, &name)?)
    })
    .await
}

#[derive(Deserialize)]
struct RepoBody {
    repo: String,
}

async fn base_refresh(State(st): State<AppState>, Json(b): Json<RepoBody>) -> Response {
    let t = st.tine.clone();
    let r = match tokio::task::spawn_blocking({
        let t = t.clone();
        move || t.repo_by_key(&b.repo)
    })
    .await
    {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => return err(e).into_response(),
        Err(e) => return err(e).into_response(),
    };
    let op_id = tine_core::new_id();
    let opts = BaseOpts {
        op_id: Some(op_id.clone()),
        ..Default::default()
    };
    tokio::task::spawn_blocking(move || {
        let _ = t.base_refresh(&r, &opts);
    });
    (
        StatusCode::ACCEPTED,
        Json(json!({"ok": true, "data": {"op_id": op_id}})),
    )
        .into_response()
}

async fn gc(State(st): State<AppState>, _h: HeaderMap) -> ApiResult {
    blocking(move || Ok(st.tine.gc(false)?)).await
}

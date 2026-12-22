use crate::{
    auth::{Change, Principal},
    catalog::{Catalog, Connect, Database},
    drivers::{Edit, PROFILES},
    transactions::TxError,
};
use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Query, Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc, time::Instant};
use tokio::sync::Semaphore;
use uuid::Uuid;

#[derive(Clone)]
struct App {
    catalog: Catalog,
    workers: Arc<Semaphore>,
}

type Failure = (StatusCode, Json<Value>);
type Reply = Result<Json<Value>, Failure>;

fn forbidden() -> Failure {
    (
        StatusCode::FORBIDDEN,
        Json(json!({"error":"无权使用该连接或执行此操作"})),
    )
}

fn token(headers: &HeaderMap) -> Option<Uuid> {
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")?
        .parse()
        .ok()
}

async fn authenticate(State(app): State<App>, mut req: Request, next: Next) -> Response {
    let Some(user) = token(req.headers()).and_then(|t| app.catalog.auth.identity(t)) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error":"请先登录或重新登录"})),
        )
            .into_response();
    };
    req.extensions_mut().insert(user);
    next.run(req).await
}

async fn admin_only(Extension(user): Extension<Principal>, req: Request, next: Next) -> Response {
    if !user.admin {
        return forbidden().into_response();
    }
    next.run(req).await
}

fn database(catalog: &Catalog, user: &Principal, name: &str) -> Result<Database, Failure> {
    // Resolve once. A concurrent disconnect cannot substitute another server
    // between checking the grant and using the driver.
    let db = catalog
        .resolve(name)
        .map_err(|e| if user.admin { error(e) } else { forbidden() })?;
    if !catalog.auth.allowed(user.token, &db.key) {
        return Err(forbidden());
    }
    Ok(db)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Setup {
    password: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Login {
    username: String,
    password: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Password {
    current: String,
    password: String,
}

async fn session(State(app): State<App>, headers: HeaderMap) -> Json<Value> {
    Json(app.catalog.auth.status(token(&headers)))
}
async fn setup(State(app): State<App>, Json(body): Json<Setup>) -> Reply {
    app.work(move |c| c.auth.setup(&body.password)).await
}
async fn login(State(app): State<App>, Json(body): Json<Login>) -> Reply {
    app.request(move |c| {
        c.auth
            .login(&body.username, &body.password)
            .map_err(|message| (StatusCode::UNAUTHORIZED, Json(json!({"error":message}))))
    })
    .await
}
async fn logout(State(app): State<App>, Extension(user): Extension<Principal>) -> Reply {
    app.work(move |c| {
        c.auth.logout(user.token);
        Ok(())
    })
    .await
}
async fn password(
    State(app): State<App>,
    Extension(user): Extension<Principal>,
    Json(body): Json<Password>,
) -> Reply {
    app.work(move |c| {
        c.auth
            .change_password(user.token, &body.current, &body.password)
    })
    .await
}
async fn directory(State(app): State<App>) -> Reply {
    app.work(|c| Ok(c.auth.snapshot(&c.list()?))).await
}
async fn manage(
    State(app): State<App>,
    Extension(user): Extension<Principal>,
    Json(change): Json<Change>,
) -> Reply {
    app.work(move |c| c.auth.manage(user.token, change, &c.list()?))
        .await
}
async fn connections(State(app): State<App>, Extension(user): Extension<Principal>) -> Reply {
    app.work(move |c| Ok(c.auth.visible(user.token, c.list()?)))
        .await
}

fn error(message: String) -> (StatusCode, Json<Value>) {
    (StatusCode::BAD_REQUEST, Json(json!({"error":message})))
}

impl App {
    async fn work<T: Serialize + Send + 'static>(
        self,
        task: impl FnOnce(Catalog) -> Result<T, String> + Send + 'static,
    ) -> Reply {
        self.request(move |catalog| task(catalog).map_err(error))
            .await
    }

    async fn request<T: Serialize + Send + 'static>(
        self,
        task: impl FnOnce(Catalog) -> Result<T, (StatusCode, Json<Value>)> + Send + 'static,
    ) -> Reply {
        let slot = self.workers.try_acquire_owned().map_err(|_| {
            (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({"error":"查询繁忙，请稍后再试"})),
            )
        })?;
        tokio::task::spawn_blocking(move || {
            let _slot = slot;
            task(self.catalog).map(|result| Json(json!(result)))
        })
        .await
        .map_err(|_| error("数据库工作线程异常".into()))?
    }
}

#[derive(Deserialize)]
struct Target {
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Statement {
    name: String,
    sql: String,
    limit: usize,
    // Only an omitted field selects autocommit. A malformed handle must fail
    // before a write can be sent on a fresh connection.
    #[serde(default, deserialize_with = "transaction_id")]
    transaction: Option<String>,
}

fn transaction_id<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

fn tx_error(e: TxError) -> (StatusCode, Json<Value>) {
    match e {
        TxError::Closed(message) => (
            StatusCode::CONFLICT,
            Json(json!({"error":message,"transaction_closed":true})),
        ),
        TxError::Busy => error("此事务正在执行其他请求".into()),
        TxError::WrongOwner => forbidden(),
        TxError::WrongConnection => error("事务与当前连接不匹配".into()),
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase")]
enum Operation {
    Begin { name: String },
    Commit { name: String, id: String },
    Rollback { name: String, id: String },
}

async fn transaction(
    State(app): State<App>,
    Extension(user): Extension<Principal>,
    Json(op): Json<Operation>,
) -> Reply {
    app.request(move |catalog| {
        let name = match &op {
            Operation::Begin { name }
            | Operation::Commit { name, .. }
            | Operation::Rollback { name, .. } => name,
        };
        let db = database(&catalog, &user, name)?;
        match op {
            Operation::Begin { name } => {
                return Ok(json!({"id":catalog.begin(user.token,&name,&db).map_err(error)?}));
            }
            Operation::Commit { name, id } => {
                catalog.transactions.finish(user.token, &name, &id, true)
            }
            Operation::Rollback { name, id } => {
                catalog.transactions.finish(user.token, &name, &id, false)
            }
        }
        .map_err(tx_error)?;
        Ok(json!({"transaction_closed":true}))
    })
    .await
}

async fn query(
    State(app): State<App>,
    Extension(user): Extension<Principal>,
    Json(stmt): Json<Statement>,
) -> Reply {
    app.request(move |catalog| {
        if stmt.sql.trim().is_empty()
            || stmt.sql.contains('\0')
            || !(1..=5000).contains(&stmt.limit)
        {
            return Err(error("请输入有效的查询并将返回行数设为 1 至 5000".into()));
        }

        let db = database(&catalog, &user, &stmt.name)?;
        let start = Instant::now();
        let response = if let Some(id) = stmt.transaction {
            catalog
                .transactions
                .execute(user.token, &stmt.name, &id, &stmt.sql, stmt.limit)
                .map_err(tx_error)?
        } else {
            db.driver.execute(&stmt.sql, stmt.limit).map_err(error)?
        };
        let mut result = json!(response);
        result["elapsed_ms"] = json!(start.elapsed().as_secs_f64() * 1000.0);
        Ok(result)
    })
    .await
}

async fn schema(
    State(app): State<App>,
    Extension(user): Extension<Principal>,
    Json(target): Json<Target>,
) -> Reply {
    app.request(move |catalog| {
        database(&catalog, &user, &target.name)?
            .driver
            .schema()
            .map_err(error)
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CellRequest {
    name: String,
    edit: Edit,
}

async fn edit_cell(
    State(app): State<App>,
    Extension(user): Extension<Principal>,
    Json(request): Json<CellRequest>,
) -> Reply {
    app.request(move |catalog| {
        let db = database(&catalog, &user, &request.name)?;
        if !db.engine.profile().edit {
            return Err(error("此连接不支持单元格编辑".into()));
        }
        db.driver.update_cell(request.edit).map_err(error)
    })
    .await
}

async fn connect(State(app): State<App>, Json(input): Json<Connect>) -> Reply {
    app.work(move |catalog| catalog.connect(input)).await
}

async fn disconnect(State(app): State<App>, Json(target): Json<Target>) -> Reply {
    app.work(move |catalog| catalog.disconnect(&target.name))
        .await
}

async fn import(State(app): State<App>, Query(target): Query<Target>, data: Bytes) -> Reply {
    app.work(move |catalog| catalog.create(&target.name, Some(&data)))
        .await
}

// No CORS. A custom request header excludes simple cross-site form requests;
// validate Host too, so DNS rebinding cannot turn another site into this origin.
async fn guard(req: Request, next: Next) -> Response {
    let headers = req.headers();
    let host = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("");
    let local = matches!(host.split(':').next(), Some("localhost" | "127.0.0.1"));
    let foreign = headers
        .get(header::ORIGIN)
        .is_some_and(|o| o != format!("http://{host}").as_str());
    if !local || foreign || headers.get("x-ferrumdb").is_none_or(|h| h != "1") {
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut response = next.run(req).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    response
}

pub fn app(dir: PathBuf) -> Result<Router, String> {
    app_with_admin(dir, None)
}

pub fn app_with_admin(dir: PathBuf, initial_password: Option<&str>) -> Result<Router, String> {
    let state = App {
        catalog: Catalog::new(dir, initial_password)?,
        workers: Arc::new(Semaphore::new(6)),
    };
    let admin = Router::new()
        .route("/api/admin", get(directory).post(manage))
        .route("/api/connect", post(connect))
        .route("/api/disconnect", post(disconnect))
        .route(
            "/api/import",
            post(import).layer(DefaultBodyLimit::max(32 * 1024 * 1024)),
        )
        .route_layer(middleware::from_fn(admin_only));
    let protected = admin
        .route("/api/connections", get(connections))
        .route("/api/drivers", get(async || Json(PROFILES)))
        .route("/api/transaction", post(transaction))
        .route("/api/schema", post(schema))
        .route("/api/query", post(query))
        .route("/api/cell", post(edit_cell))
        .route("/api/logout", post(logout))
        .route("/api/password", post(password))
        .route_layer(middleware::from_fn_with_state(state.clone(), authenticate));
    Ok(protected
        .route("/api/session", get(session))
        .route("/api/setup", post(setup))
        .route("/api/login", post(login))
        .layer(middleware::from_fn(guard))
        .with_state(state))
}

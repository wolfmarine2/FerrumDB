use crate::{
    catalog::{Catalog, Connect},
    drivers::{Edit, PROFILES},
    transactions::TxError,
};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Query, Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc, time::Instant};
use tokio::sync::Semaphore;

#[derive(Clone)]
struct App {
    catalog: Catalog,
    workers: Arc<Semaphore>,
}

type Reply = Result<Json<Value>, (StatusCode, Json<Value>)>;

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

async fn transaction(State(app): State<App>, Json(op): Json<Operation>) -> Reply {
    app.request(move |catalog| {
        match op {
            Operation::Begin { name } => {
                return Ok(json!({"id":catalog.begin(&name).map_err(error)?}));
            }
            Operation::Commit { name, id } => catalog.transactions.finish(&name, &id, true),
            Operation::Rollback { name, id } => catalog.transactions.finish(&name, &id, false),
        }
        .map_err(tx_error)?;
        Ok(json!({"transaction_closed":true}))
    })
    .await
}

async fn query(State(app): State<App>, Json(stmt): Json<Statement>) -> Reply {
    app.request(move |catalog| {
        if stmt.sql.trim().is_empty()
            || stmt.sql.contains('\0')
            || !(1..=5000).contains(&stmt.limit)
        {
            return Err(error("请输入有效的查询并将返回行数设为 1 至 5000".into()));
        }

        let start = Instant::now();
        let response = if let Some(id) = stmt.transaction {
            catalog
                .transactions
                .execute(&stmt.name, &id, &stmt.sql, stmt.limit)
                .map_err(tx_error)?
        } else {
            let db = catalog.resolve(&stmt.name).map_err(error)?;
            db.driver.execute(&stmt.sql, stmt.limit).map_err(error)?
        };
        let mut result = json!(response);
        result["elapsed_ms"] = json!(start.elapsed().as_secs_f64() * 1000.0);
        Ok(result)
    })
    .await
}

async fn schema(State(app): State<App>, Json(target): Json<Target>) -> Reply {
    app.work(move |catalog| catalog.resolve(&target.name)?.driver.schema())
        .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CellRequest {
    name: String,
    edit: Edit,
}

async fn edit_cell(State(app): State<App>, Json(request): Json<CellRequest>) -> Reply {
    app.work(move |catalog| {
        let db = catalog.resolve(&request.name)?;
        if !db.engine.profile().edit {
            return Err("此连接不支持单元格编辑".into());
        }
        db.driver.update_cell(request.edit)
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
    let state = App {
        catalog: Catalog::new(dir)?,
        workers: Arc::new(Semaphore::new(6)),
    };
    Ok(Router::new()
        .route(
            "/api/connections",
            get(|State(app): State<App>| app.work(|c| c.list())),
        )
        .route("/api/drivers", get(async || Json(PROFILES)))
        .route("/api/transaction", post(transaction))
        .route("/api/schema", post(schema))
        .route("/api/connect", post(connect))
        .route("/api/disconnect", post(disconnect))
        .route("/api/query", post(query))
        .route("/api/cell", post(edit_cell))
        .route(
            "/api/import",
            post(import).layer(DefaultBodyLimit::max(32 * 1024 * 1024)),
        )
        .layer(middleware::from_fn(guard))
        .with_state(state))
}

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
    response::Response,
};
use serde_json::{Value, json};
use tower::ServiceExt;

fn request(uri: &str, body: impl Into<Body>) -> Request<Body> {
    let method = if matches!(uri, "/api/connections" | "/api/drivers") {
        "GET"
    } else {
        "POST"
    };
    Request::builder()
        .method(method)
        .uri(uri)
        .header("Host", "localhost:8978")
        .header("X-FerrumDB", "1")
        .header("Content-Type", "application/json")
        .body(body.into())
        .unwrap()
}

async fn send(app: &Router, req: Request<Body>) -> Response {
    app.clone().oneshot(req).await.unwrap()
}

async fn api(app: &Router, uri: &str, body: impl Into<Body>) -> Value {
    let response = send(app, request(uri, body)).await;
    let status = response.status();
    let data = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    assert!(status.is_success(), "{uri}: {status} {data:?}");
    serde_json::from_slice(&data).unwrap()
}

async fn query(app: &Router, name: &str, sql: &str) -> Value {
    let body = json!({"name": name, "sql": sql, "limit": 2});
    api(app, "/api/query", body.to_string()).await
}

#[tokio::test]
async fn demo_schema_and_limited_query() {
    let dir = tempfile::tempdir().unwrap();
    let app = ferrumdb::app(dir.path().into()).unwrap();
    let name = "store_demo.db";
    let list = api(&app, "/api/connections", Body::empty()).await;
    assert_eq!(list[0]["name"], name);
    assert_eq!(list[0]["driver"], "SQLite");
    let schema = api(&app, "/api/schema", json!({"name": name}).to_string()).await;
    let orders = schema
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["name"] == "orders")
        .unwrap();
    assert_eq!(orders["kind"], "table");
    assert_eq!(orders["columns"][0]["pk"], true);
    let data = query(&app, name, "SELECT id FROM orders ORDER BY id DESC").await;
    assert_eq!(data["columns"], json!(["id"]));
    assert_eq!(data["rows"], json!([[10482], [10481]]));
    assert_eq!(data["truncated"], true);
    assert!(data["elapsed_ms"].is_number());
}

#[tokio::test]
async fn created_database_survives_restart_and_import_cannot_overwrite_it() {
    let dir = tempfile::tempdir().unwrap();
    let app = ferrumdb::app(dir.path().into()).unwrap();
    let name = "test.db";
    let body = json!({"name": name, "driver": "SQLite"});
    api(&app, "/api/connect", body.to_string()).await;
    query(&app, name, "CREATE TABLE notes(label TEXT)").await;
    let write = query(&app, name, "INSERT INTO notes VALUES ('测试')").await;
    assert_eq!(write["affected"], 1);

    let copy = std::fs::read(dir.path().join(name)).unwrap();
    api(&app, "/api/import?name=copy.db", copy).await;
    let demo = std::fs::read(dir.path().join("store_demo.db")).unwrap();
    let overwrite = request("/api/import?name=test.db", demo);
    assert!(send(&app, overwrite).await.status().is_client_error());
    drop(app);

    let restarted = ferrumdb::app(dir.path().into()).unwrap();
    for name in ["test.db", "copy.db"] {
        let result = query(&restarted, name, "SELECT * FROM notes").await;
        assert_eq!(result["rows"], json!([["测试"]]));
    }
}

#[tokio::test]
async fn invalid_requests_do_not_create_files() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let app = ferrumdb::app(data.clone()).unwrap();
    for name in ["../outside.db", "wrong.txt", ""] {
        let body = json!({"name": name, "driver": "SQLite"}).to_string();
        let response = send(&app, request("/api/connect", body)).await;
        assert!(response.status().is_client_error(), "accepted {name:?}");
    }
    let bad_file = request("/api/import?name=bad.db", "not a database");
    assert!(send(&app, bad_file).await.status().is_client_error());
    let missing = json!({"name": "missing.db", "sql": "SELECT 1", "limit": 5});
    let response = send(&app, request("/api/query", missing.to_string())).await;
    assert!(response.status().is_client_error());
    assert!(!dir.path().join("outside.db").exists());
    assert_eq!(std::fs::read_dir(data).unwrap().count(), 1);
}

#[tokio::test]
async fn api_checks_host_origin_and_custom_header() {
    let dir = tempfile::tempdir().unwrap();
    let app = ferrumdb::app(dir.path().into()).unwrap();
    let mut remote = request("/api/connections", Body::empty());
    remote
        .headers_mut()
        .insert("Host", "example.org".parse().unwrap());
    let mut foreign = request("/api/connections", Body::empty());
    foreign
        .headers_mut()
        .insert("Origin", "http://example.org".parse().unwrap());
    let mut missing = request("/api/connections", Body::empty());
    missing.headers_mut().remove("X-FerrumDB");
    for req in [remote, foreign, missing] {
        assert_eq!(send(&app, req).await.status(), StatusCode::FORBIDDEN);
    }
    let mut local = request("/api/connections", Body::empty());
    local
        .headers_mut()
        .insert("Origin", "http://localhost:8978".parse().unwrap());
    assert_eq!(send(&app, local).await.status(), StatusCode::OK);
}

#[tokio::test]
async fn driver_registry_exposes_capabilities_and_rejects_insecure_profiles() {
    let dir = tempfile::tempdir().unwrap();
    let app = ferrumdb::app(dir.path().into()).unwrap();
    let profiles = api(&app, "/api/drivers", Body::empty()).await;
    let profiles = profiles.as_array().unwrap();
    for driver in [
        "SQLite",
        "PostgreSQL",
        "MySQL",
        "MariaDB",
        "SQL Server",
        "Oracle",
        "Redis",
        "MongoDB",
        "ClickHouse",
        "TiDB",
        "OceanBase",
        "openGauss",
        "KingbaseES",
        "Dameng",
    ] {
        let mut entries = profiles.iter().filter(|p| p["driver"] == driver);
        let p = entries.next().unwrap();
        assert!(entries.next().is_none());
        assert_eq!(
            p["transactions"],
            !matches!(driver, "Redis" | "MongoDB" | "ClickHouse" | "Dameng")
        );
        assert_eq!(
            p["edit"],
            matches!(driver, "SQLite" | "PostgreSQL" | "MySQL" | "MariaDB")
        );
        assert!(p.get("password").is_none());
        if driver == "SQLite" {
            continue;
        }
        let body = json!({"name":"remote","driver":driver,"user":"user","password":"example-secret",
            "host":"db.invalid","port":p["port"],"database":"test","tls":false});
        let response = send(&app, request("/api/connect", body.to_string())).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let text = String::from_utf8(to_bytes(response.into_body(), 4096).await.unwrap().to_vec())
            .unwrap();
        assert!(text.contains("TLS") && !text.contains("example-secret"));
    }
    assert_eq!(
        api(&app, "/api/connections", Body::empty())
            .await
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn malformed_transaction_fields_never_run_as_autocommit() {
    let dir = tempfile::tempdir().unwrap();
    let app = ferrumdb::app(dir.path().into()).unwrap();
    let name = "store_demo.db";
    query(
        &app,
        name,
        "CREATE TABLE items(id INTEGER PRIMARY KEY, label TEXT)",
    )
    .await;
    query(&app, name, "INSERT INTO items VALUES(1, 'first')").await;
    let sql = "DELETE FROM items";
    for (route, body) in [
        (
            "/api/query",
            json!({"name":name,"sql":sql,"limit":10,"transaction":null}),
        ),
        (
            "/api/query",
            json!({"name":name,"sql":sql,"limit":10,"transaction_id":"unrecognized"}),
        ),
        (
            "/api/cell",
            json!({"name":name,"transaction":"not-allowed","edit":{
                "table":"items","column":"label","key":{"id":1},"original":"first","value":"changed"
            }}),
        ),
    ] {
        let response = send(&app, request(route, body.to_string())).await;
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }
    assert_eq!(
        query(&app, name, "SELECT label FROM items").await["rows"],
        json!([["first"]])
    );
}

#[tokio::test]
async fn transaction_handles_are_bound_to_one_database_and_closed_on_failure() {
    let dir = tempfile::tempdir().unwrap();
    let app = ferrumdb::app(dir.path().into()).unwrap();
    let name = "store_demo.db";
    let count = "SELECT count(*) FROM items";
    query(&app, name, "CREATE TABLE items(id INTEGER PRIMARY KEY)").await;
    for (action, amount) in [("rollback", 0), ("commit", 1)] {
        let tx = api(
            &app,
            "/api/transaction",
            json!({"name":name,"action":"begin"}).to_string(),
        )
        .await;
        let id = &tx["id"];
        let statement =
            |sql: &str| json!({"name":name,"sql":sql,"limit":10,"transaction":id}).to_string();
        let wrong = json!({"name":"other.db","sql":"SELECT 1","limit":10,"transaction":id});
        assert!(
            send(&app, request("/api/query", wrong.to_string()))
                .await
                .status()
                .is_client_error()
        );
        api(&app, "/api/query", statement("INSERT INTO items VALUES(1)")).await;
        assert_eq!(
            api(&app, "/api/query", statement(count)).await["rows"],
            json!([[1]])
        );
        assert_eq!(query(&app, name, count).await["rows"], json!([[0]]));
        api(
            &app,
            "/api/transaction",
            json!({"name":name,"action":action,"id":id}).to_string(),
        )
        .await;
        let stale = send(&app, request("/api/query", statement("DELETE FROM items"))).await;
        assert_eq!(stale.status(), StatusCode::CONFLICT);
        assert_eq!(query(&app, name, count).await["rows"], json!([[amount]]));
    }
    for bad in [
        "INSERT INTO items VALUES(2); COMMIT",
        "CREATE TABLE bad(id int)",
        "INSERT INTO items VALUES(2)",
    ] {
        let tx = api(
            &app,
            "/api/transaction",
            json!({"name":name,"action":"begin"}).to_string(),
        )
        .await;
        let statement =
            |sql: &str| json!({"name":name,"sql":sql,"limit":5,"transaction":tx["id"]}).to_string();
        api(&app, "/api/query", statement("INSERT INTO items VALUES(2)")).await;
        let rejected = send(&app, request("/api/query", statement(bad))).await;
        assert_eq!(rejected.status(), StatusCode::CONFLICT);
        let body: Value =
            serde_json::from_slice(&to_bytes(rejected.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(body["transaction_closed"], true);
        assert_eq!(query(&app, name, count).await["rows"], json!([[1]]));
    }
}

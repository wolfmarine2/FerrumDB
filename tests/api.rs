use axum::{
    Router,
    body::{Body, HttpBody, to_bytes},
    http::{Request, StatusCode},
    response::Response,
};
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::Path};
use tower::ServiceExt;

const ADMIN_PASSWORD: &str = "test-only-password";

struct Client {
    router: Router,
    token: Option<String>,
}

impl Client {
    fn guest(dir: &Path) -> Self {
        Self {
            router: ferrumdb::app(dir.into()).unwrap(),
            token: None,
        }
    }

    async fn admin(dir: &Path) -> Self {
        Self::guest(dir)
            .authenticate("/api/setup", json!({"password":ADMIN_PASSWORD}))
            .await
    }

    async fn authenticate(&self, uri: &str, credentials: Value) -> Self {
        let session = api(self, uri, credentials.to_string()).await;
        Self {
            router: self.router.clone(),
            token: Some(session["token"].as_str().unwrap().to_owned()),
        }
    }

    async fn login(&self, username: &str, password: &str) -> Self {
        self.authenticate(
            "/api/login",
            json!({"username":username,"password":password}),
        )
        .await
    }

    async fn status(&self, uri: &str, body: impl Into<Body>) -> StatusCode {
        send(self, request(uri, body)).await.status()
    }

    async fn manage(&self, payload: Value) -> Value {
        api(self, "/api/admin", payload.to_string()).await
    }
}

fn request(uri: &str, body: impl Into<Body>) -> Request<Body> {
    let body = body.into();
    let method = if body.is_end_stream() { "GET" } else { "POST" };
    Request::builder()
        .method(method)
        .uri(uri)
        .header("Host", "localhost:8978")
        .header("X-FerrumDB", "1")
        .header("Content-Type", "application/json")
        .body(body)
        .unwrap()
}

async fn send(app: &Client, mut req: Request<Body>) -> Response {
    if let Some(token) = &app.token {
        req.headers_mut()
            .insert("Authorization", format!("Bearer {token}").parse().unwrap());
    }
    app.router.clone().oneshot(req).await.unwrap()
}

async fn api(app: &Client, uri: &str, body: impl Into<Body>) -> Value {
    let response = send(app, request(uri, body)).await;
    let status = response.status();
    let data = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    assert!(status.is_success(), "{uri}: {status} {data:?}");
    serde_json::from_slice(&data).unwrap()
}

async fn query(app: &Client, name: &str, sql: &str) -> Value {
    let body = json!({"name": name, "sql": sql, "limit": 2});
    api(app, "/api/query", body.to_string()).await
}

#[tokio::test]
async fn demo_schema_and_limited_query() {
    let dir = tempfile::tempdir().unwrap();
    let app = Client::admin(dir.path()).await;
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
    let app = Client::admin(dir.path()).await;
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

    let restarted = Client::guest(dir.path())
        .login("admin", ADMIN_PASSWORD)
        .await;
    for name in ["test.db", "copy.db"] {
        let result = query(&restarted, name, "SELECT * FROM notes").await;
        assert_eq!(result["rows"], json!([["测试"]]));
    }
}

#[tokio::test]
async fn invalid_requests_do_not_create_files() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let app = Client::admin(&data).await;
    let files = || {
        std::fs::read_dir(&data)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<BTreeSet<_>>()
    };
    let initial = files();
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
    assert_eq!(files(), initial);
}

#[tokio::test]
async fn api_checks_host_origin_and_custom_header() {
    let dir = tempfile::tempdir().unwrap();
    let app = Client::admin(dir.path()).await;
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
    let app = Client::admin(dir.path()).await;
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
    let app = Client::admin(dir.path()).await;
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
    let app = Client::admin(dir.path()).await;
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

#[tokio::test]
async fn bootstrap_is_one_time_and_admin_cannot_be_removed() {
    let dir = tempfile::tempdir().unwrap();
    let guest = Client::guest(dir.path());
    let session = api(&guest, "/api/session", Body::empty()).await;
    assert_eq!(session["setup"], true);
    assert!(session["user"].is_null());
    for route in ["/api/admin", "/api/connections", "/api/drivers"] {
        assert_eq!(
            guest.status(route, Body::empty()).await,
            StatusCode::UNAUTHORIZED
        );
    }

    let setup = json!({"password":ADMIN_PASSWORD});
    let admin = guest.authenticate("/api/setup", setup.clone()).await;
    let duplicate = guest.status("/api/setup", setup.to_string()).await;
    assert!(duplicate.is_client_error());
    let session = api(&admin, "/api/session", Body::empty()).await;
    assert_eq!(session["user"]["username"], "admin");
    assert_eq!(session["user"]["admin"], true);
    let id = &session["user"]["id"];
    for payload in [
        json!({"action":"delete_user","id":id}),
        json!({"action":"update_user","id":id,"groups":[],"connections":[]}),
        json!({"action":"create_user","username":"admin","password":"another-password","groups":[],"connections":[]}),
    ] {
        let status = admin.status("/api/admin", payload.to_string()).await;
        assert!(status.is_client_error());
    }

    let password = "test-only-updated";
    let change = |current: &str| json!({"current":current,"password":password}).to_string();
    assert_eq!(
        admin.status("/api/password", change("incorrect")).await,
        StatusCode::BAD_REQUEST
    );
    api(&admin, "/api/password", change(ADMIN_PASSWORD)).await;
    assert_eq!(
        admin.status("/api/admin", Body::empty()).await,
        StatusCode::UNAUTHORIZED
    );
    let old = json!({"username":"admin","password":ADMIN_PASSWORD}).to_string();
    assert_eq!(
        guest.status("/api/login", old).await,
        StatusCode::UNAUTHORIZED
    );
    let renewed = guest.login("admin", password).await;
    let snapshot = api(&renewed, "/api/admin", Body::empty()).await;
    assert!(!snapshot.to_string().contains(password));
    assert!(!snapshot.to_string().contains("argon2"));
    let stored = std::fs::read_to_string(dir.path().join(".ferrumdb-auth.json")).unwrap();
    assert!(!stored.contains(password));
}

#[tokio::test]
async fn grants_survive_restart_and_revocation_releases_only_affected_transactions() {
    let dir = tempfile::tempdir().unwrap();
    let demo = "store_demo.db";
    let shared = "shared.db";
    let password = "test-only-member";
    let group_id = {
        let admin = Client::admin(dir.path()).await;
        let connection = json!({"name":shared,"driver":"SQLite"});
        api(&admin, "/api/connect", connection.to_string()).await;
        query(
            &admin,
            shared,
            "CREATE TABLE t(id INTEGER PRIMARY KEY, label TEXT)",
        )
        .await;
        let created = admin
            .manage(json!({"action":"create_group","name":"开发","connections":[demo,shared]}))
            .await;
        let group = created["groups"][0]["id"].as_i64().unwrap();
        let account = json!({
            "action":"create_user", "username":"alice", "password":password,
            "groups":[group], "connections":[demo]
        });
        admin.manage(account).await;
        group
    };

    let guest = Client::guest(dir.path());
    assert_eq!(
        api(&guest, "/api/session", Body::empty()).await["setup"],
        false
    );
    let admin = guest.login("admin", ADMIN_PASSWORD).await;
    let member = guest.login("alice", password).await;
    let list = api(&member, "/api/connections", Body::empty()).await;
    assert_eq!(list.as_array().unwrap().len(), 2);
    let user_id = &api(&member, "/api/session", Body::empty()).await["user"]["id"];
    let update = |groups: &[i64], names: &[&str]| json!({"action":"update_user","id":user_id,"groups":groups,"connections":names});
    admin.manage(update(&[], &[])).await;
    assert_eq!(
        api(&member, "/api/connections", Body::empty()).await,
        json!([])
    );
    admin.manage(update(&[group_id], &[demo])).await;
    assert_eq!(
        member.status("/api/admin", Body::empty()).await,
        StatusCode::FORBIDDEN
    );
    for (route, body) in [
        ("/api/admin", json!({"action":"delete_group","id":group_id})),
        ("/api/connect", json!({"name":"extra.db","driver":"SQLite"})),
        ("/api/disconnect", json!({"name":shared})),
    ] {
        assert_eq!(
            member.status(route, body.to_string()).await,
            StatusCode::FORBIDDEN
        );
    }
    let copy = std::fs::read(dir.path().join(shared)).unwrap();
    assert_eq!(
        member.status("/api/import?name=copy.db", copy).await,
        StatusCode::FORBIDDEN
    );

    let tx = "/api/transaction";
    let begin = json!({"name":shared,"action":"begin"}).to_string();
    let id = &api(&member, tx, begin.clone()).await["id"];
    let statement =
        |sql: &str| json!({"name":shared,"transaction":id,"limit":10,"sql":sql}).to_string();
    api(
        &member,
        "/api/query",
        statement("INSERT INTO t VALUES(1,'pending')"),
    )
    .await;
    let commit = json!({"name":shared,"action":"commit","id":id}).to_string();
    let read = statement("SELECT * FROM t");
    // Even admin cannot execute against, or commit, another session's transaction.
    let foreign = admin.status("/api/query", read.clone()).await;
    assert!(foreign.is_client_error());
    assert!(admin.status(tx, commit.clone()).await.is_client_error());
    assert_eq!(
        api(&member, "/api/query", read).await["rows"],
        json!([[1, "pending"]])
    );

    let direct = json!({"name":demo,"action":"begin"}).to_string();
    let direct_id = &api(&member, tx, direct).await["id"];
    admin
        .manage(json!({"action":"update_group","id":group_id,"name":"开发","connections":[]}))
        .await;
    assert_eq!(
        api(&member, "/api/connections", Body::empty()).await,
        json!([{"name":demo,"driver":"SQLite"}])
    );
    let edit = json!({"name":shared,"edit":{
        "table":"t", "column":"label", "key":{"id":1}, "original":"pending", "value":"changed"
    }});
    for (route, body) in [
        (
            "/api/query",
            json!({"name":shared,"sql":"SELECT * FROM t","limit":10}).to_string(),
        ),
        ("/api/schema", json!({"name":shared}).to_string()),
        ("/api/cell", edit.to_string()),
        (tx, begin),
        (tx, commit),
    ] {
        assert_eq!(member.status(route, body).await, StatusCode::FORBIDDEN);
    }
    // An immediate write from a second connection proves that the revoked writer
    // released the lock and discarded its insert.
    query(&admin, shared, "INSERT INTO t VALUES(1,'visible')").await;
    let write = json!({
        "name":demo,"transaction":direct_id,"sql":"INSERT INTO categories VALUES(99,'pending')","limit":1
    });
    api(&member, "/api/query", write.to_string()).await;
    api(&member, "/api/logout", "{}").await;
    assert_eq!(
        member.status("/api/connections", Body::empty()).await,
        StatusCode::UNAUTHORIZED
    );
    query(&admin, demo, "INSERT INTO categories VALUES(99,'visible')").await;
}

#[tokio::test]
async fn provision_once_and_invalidate_logins_on_reset_or_deletion() {
    let dir = tempfile::tempdir().unwrap();
    let open = |password| Client {
        router: ferrumdb::app_with_admin(dir.path().into(), Some(password)).unwrap(),
        token: None,
    };
    let first = open(ADMIN_PASSWORD);
    assert_eq!(
        api(&first, "/api/session", Body::empty()).await["setup"],
        false
    );
    assert!(ferrumdb::app(dir.path().into()).is_err());
    drop(first);
    let guest = open("another-initial-password");
    let admin = guest.login("admin", ADMIN_PASSWORD).await;
    let change =
        |name: &str| json!({"action":"create_group","name":name,"connections":["store_demo.db"]});
    admin.manage(change("ops")).await;
    let groups = admin.manage(change("support")).await;
    let a = &groups["groups"][0]["id"];
    let b = &groups["groups"][1]["id"];
    let directory = admin
        .manage(json!({"action":"create_user","username":"bob",
        "password":"initial-test-password","groups":[a,b]}))
        .await;
    let id = &directory["users"][1]["id"];
    let user = guest.login("bob", "initial-test-password").await;
    assert_eq!(directory["users"][1]["effective"], json!(["store_demo.db"]));
    let remove = |id: &Value| json!({"action":"delete_group","id":id});
    admin.manage(remove(a)).await;
    assert_eq!(
        api(&user, "/api/connections", Body::empty()).await[0]["name"],
        "store_demo.db"
    );
    let after = admin.manage(remove(b)).await;
    assert_eq!(after["users"][1]["groups"], json!([]));
    assert_eq!(
        api(&user, "/api/connections", Body::empty()).await,
        json!([])
    );

    for bad in [
        json!({"action":"update_user","id":id,"groups":[a],"connections":[]}),
        json!({"action":"update_user","id":id,"groups":[],"connections":["missing.db"]}),
        json!({"action":"update_user","id":id,"admin":true,"groups":[],"connections":[]}),
    ] {
        assert!(
            admin
                .status("/api/admin", bad.to_string())
                .await
                .is_client_error()
        );
    }
    admin
        .manage(
            json!({"action":"update_user","id":id,"password":"reset-test-password",
        "groups":[],"connections":[]}),
        )
        .await;
    assert_eq!(
        user.status("/api/connections", Body::empty()).await,
        StatusCode::UNAUTHORIZED
    );
    let renewed = guest.login("bob", "reset-test-password").await;
    admin.manage(json!({"action":"delete_user","id":id})).await;
    assert_eq!(
        renewed.status("/api/connections", Body::empty()).await,
        StatusCode::UNAUTHORIZED
    );
}

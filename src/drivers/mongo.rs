//! MongoDB database commands use ordered Extended JSON. Cursor-producing
//! commands use the driver's cursor so getMore and cleanup stay on one session.
use super::{DatabaseDriver, RESULT_BUDGET, Remote};
use crate::{DbObject, QueryResult};
use futures_util::TryStreamExt;
use mongodb::{
    Client, Database,
    bson::{Bson, Document},
    error::{Error, ErrorKind},
    options::{ClientOptions, Credential, ServerAddress, Tls},
};
use serde_json::{Value, json};
use std::time::Duration;

pub struct Mongo(pub Remote);

fn options(remote: &Remote) -> Result<ClientOptions, String> {
    if remote.user.is_empty() && !remote.password.is_empty() {
        return Err("MongoDB 设置密码时必须指定用户".into());
    }
    let mut options = ClientOptions::default();
    options.hosts = vec![ServerAddress::Tcp {
        host: remote.host.clone(),
        port: Some(remote.port),
    }];
    options.direct_connection = Some(true);
    options.tls = Some(if remote.tls {
        Tls::Enabled(Default::default())
    } else {
        Tls::Disabled
    });
    options.connect_timeout = Some(Duration::from_secs(5));
    options.server_selection_timeout = Some(Duration::from_secs(5));
    options.retry_writes = Some(false);
    if !remote.user.is_empty() {
        let mut credential = Credential::default();
        credential.username = Some(remote.user.clone());
        credential.password = Some(remote.password.clone());
        credential.source = remote.auth_source.clone().filter(|s| !s.is_empty());
        options.credential = Some(credential);
    }
    Ok(options)
}

fn error(err: Error) -> String {
    // Command messages and bulk write details may contain the input document.
    match *err.kind {
        ErrorKind::Command(e) => format!("MongoDB 命令失败（错误码 {}）", e.code),
        ErrorKind::Authentication { .. } => "MongoDB 认证失败，请检查用户、密码和认证库".into(),
        ErrorKind::ServerSelection { .. } => "无法连接 MongoDB，请检查主机、端口和 TLS 配置".into(),
        _ => "MongoDB 请求失败，请核实执行结果后再重试".into(),
    }
}

impl Mongo {
    fn with_database<T, F: Future<Output = Result<T, String>>>(
        &self,
        run: impl FnOnce(Database) -> F,
    ) -> Result<T, String> {
        let options = options(&self.0)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| "MongoDB 客户端初始化失败")?;
        let result = runtime.block_on(async {
            let client = Client::with_options(options).map_err(error)?;
            let db = client.database(&self.0.database);
            let result = tokio::time::timeout(Duration::from_secs(20), run(db)).await;
            let _ = tokio::time::timeout(Duration::from_secs(1), client.shutdown()).await;
            result.map_err(|_| "MongoDB 操作超时，请核实执行结果后再重试")?
        });
        runtime.shutdown_background();
        result
    }
}

fn number(value: &Bson) -> Option<i64> {
    match value {
        Bson::Int32(n) => Some((*n).into()),
        Bson::Int64(n) => Some(*n),
        _ => None,
    }
}

fn command(input: &str) -> Result<(Document, bool), String> {
    let object: serde_json::Map<String, Value> = serde_json::from_str(input)
        .map_err(|_| r#"请输入 JSON 命令，例如 {"find":"users","filter":{},"limit":100}"#)?;
    let mut doc = Document::try_from(object).map_err(|_| "无效的 MongoDB 扩展 JSON")?;
    let cursor = match doc.keys().next().map(String::as_str) {
        Some("find" | "aggregate" | "listCollections" | "listIndexes") => true,
        Some(
            "ping" | "count" | "distinct" | "explain" | "collStats" | "dbStats" | "insert"
            | "update" | "delete" | "findAndModify" | "create" | "drop" | "createIndexes"
            | "dropIndexes",
        ) => false,
        _ => return Err("请将支持的 MongoDB 命令名作为首个字段".into()),
    };
    // One command per independent session. Never override its database,
    // authentication context or session, or allow unacknowledged writes.
    for key in [
        "$db",
        "lsid",
        "txnNumber",
        "autocommit",
        "startTransaction",
        "writeConcern",
    ] {
        if doc.contains_key(key) {
            return Err(format!("不支持自行指定 {key}"));
        }
    }
    if doc.contains_key("aggregate") && !doc.contains_key("cursor") {
        doc.insert("cursor", Document::new());
    }
    let ms = doc
        .get("maxTimeMS")
        .and_then(number)
        .filter(|v| (1..=10_000).contains(v))
        .unwrap_or(10_000);
    doc.insert("maxTimeMS", ms);
    Ok((doc, cursor))
}

fn cell(value: Bson) -> Value {
    let value = match value {
        Bson::Int64(n) if n.unsigned_abs() >= 1 << 53 => value.into_canonical_extjson(),
        other => other.into_relaxed_extjson(),
    };
    match value {
        Value::Array(_) | Value::Object(_) => Value::String(value.to_string()),
        _ => value,
    }
}

// Documents in the same collection need not have the same fields. Charge
// missing cells from earlier rows to the same budget before widening the grid.
fn append(out: &mut QueryResult, mut doc: Document, limit: usize, budget: &mut usize) -> bool {
    let new: Vec<_> = doc
        .keys()
        .filter(|k| !out.columns.contains(k))
        .take(129)
        .cloned()
        .collect();
    let cost = out.rows.len() * new.len() * size_of::<Value>()
        + new.iter().map(String::len).sum::<usize>();
    if cost > *budget || new.len() + out.columns.len() > 128 || out.rows.len() == limit {
        out.truncated = true;
        return false;
    }
    if !new.is_empty() {
        *budget -= cost;
        out.columns.extend(new);
        for row in &mut out.rows {
            row.resize(out.columns.len(), Value::Null);
        }
    }
    let row = out
        .columns
        .iter()
        .map(|key| doc.remove(key).map_or(Value::Null, cell))
        .collect();
    out.push(row, limit, budget)
}

fn single_reply(mut reply: Document, limit: usize, write: bool) -> Result<QueryResult, String> {
    if reply.get_array("writeErrors").is_ok_and(|v| !v.is_empty())
        || reply.contains_key("writeConcernError")
    {
        return Err("MongoDB 写入失败，可能仅部分写入，请先核实数据库内容".into());
    }
    for key in ["$clusterTime", "operationTime"] {
        reply.remove(key);
    }
    let mut out = QueryResult::new(vec![]);
    if write {
        out.affected = reply
            .get("nModified")
            .or_else(|| reply.get("n"))
            .and_then(number)
            .and_then(|n| u64::try_from(n).ok())
            .unwrap_or_default();
    }
    let mut budget = RESULT_BUDGET;
    append(&mut out, reply, limit, &mut budget);
    Ok(out)
}

impl DatabaseDriver for Mongo {
    fn connect(&self) -> Result<(), String> {
        // A bare ping also succeeds on a server requiring authentication.
        // Request only the first authorized collection name in this database.
        self.with_database(|db| async move {
            let probe = mongodb::bson::doc! {
                "listCollections": 1, "nameOnly": true, "authorizedCollections": true,
                "cursor": { "batchSize": 1 }, "maxTimeMS": 5000,
            };
            db.run_cursor_command(probe).await.map(drop).map_err(error)
        })
    }

    fn schema(&self) -> Result<Vec<DbObject>, String> {
        self.with_database(|db| async move {
            let mut cursor = db.list_collections().batch_size(100).await.map_err(error)?;
            let mut objects = Vec::new();
            while objects.len() < 500 {
                let Some(spec) = cursor.try_next().await.map_err(error)? else {
                    break;
                };
                let name = spec.name;
                objects.push(DbObject {
                    ddl: json!({"find":name,"filter":{},"limit":100}).to_string(),
                    name,
                    kind: "collection".into(),
                    columns: vec![],
                });
            }
            objects.sort_by(|a, b| a.name.cmp(&b.name));
            Ok(objects)
        })
    }

    fn execute(&self, sql: &str, limit: usize) -> Result<QueryResult, String> {
        let (doc, cursor) = command(sql)?;
        self.with_database(|db| async move {
            if !cursor {
                let write = matches!(
                    doc.keys().next().map(String::as_str),
                    Some("insert" | "update" | "delete")
                );
                return single_reply(db.run_command(doc).await.map_err(error)?, limit, write);
            }
            let mut cursor = db.run_cursor_command(doc).await.map_err(error)?;
            let mut out = QueryResult::new(vec![]);
            let mut budget = RESULT_BUDGET;
            while let Some(row) = cursor.try_next().await.map_err(error)? {
                if !append(&mut out, row, limit, &mut budget) {
                    break;
                }
            }
            // A cursor has no static schema. Preserve an empty result set
            // (or a result of empty projections) as a grid, not a write.
            if out.columns.is_empty() {
                out.columns.push("document".into());
                for row in &mut out.rows {
                    row.push(json!("{}"));
                }
            }
            Ok(out)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mongodb::bson::doc;

    #[test]
    fn parses_ordered_extended_json_and_limits_commands() {
        let (query,cursor)=command(
            r#"{"find":"orders","filter":{"_id":{"$oid":"123456781234567812345678"}},"maxTimeMS":0}"#
        ).unwrap();
        assert!(cursor);
        assert_eq!(query.keys().next().unwrap(), "find");
        assert!(
            query
                .get_document("filter")
                .unwrap()
                .get_object_id("_id")
                .is_ok()
        );
        assert_eq!(query.get_i64("maxTimeMS").unwrap(), 10_000);
        assert!(
            command(r#"{"aggregate":"a","pipeline":[]}"#)
                .unwrap()
                .0
                .contains_key("cursor")
        );
        for bad in [
            r#"{"find":"db","$db":"other"}"#,
            r#"{"shutdown":1}"#,
            r#"{"insert":"x","writeConcern":{"w":0}}"#,
            "[]",
            "{}",
        ] {
            assert!(command(bad).is_err());
        }
    }

    #[test]
    fn sparse_documents_and_write_errors() {
        let mut result = QueryResult::new(vec![]);
        let mut budget = RESULT_BUDGET;
        assert!(append(&mut result, doc! {"k":i64::MAX}, 2, &mut budget));
        assert!(append(&mut result, doc! {"v":{"x":1}}, 2, &mut budget));
        assert!(!append(&mut result, doc! {"x":true}, 2, &mut budget));
        assert!(result.truncated);
        assert_eq!(result.columns, ["k", "v"]);
        assert_eq!(
            json!(result.rows),
            json!([
                [r#"{"$numberLong":"9223372036854775807"}"#, null],
                [null, r#"{"x":1}"#]
            ])
        );
        assert!(
            !single_reply(doc! {"ok":1,"writeErrors":[{"errmsg":"secret"}]}, 1, true)
                .unwrap_err()
                .contains("secret")
        );
    }

    #[test]
    #[ignore = "requires TEST_MONGO_PORT on a disposable local unauthenticated server"]
    fn mongo_roundtrip() {
        let driver = Mongo(Remote {
            engine: super::super::Engine::MongoDB,
            host: "127.0.0.1".into(),
            port: std::env::var("TEST_MONGO_PORT").unwrap().parse().unwrap(),
            database: "test".into(),
            user: String::new(),
            password: String::new(),
            tls: false,
            auth_source: None,
        });
        let coll = format!("ferrum_{}", uuid::Uuid::new_v4().simple());
        let run = |doc: Value| driver.execute(&doc.to_string(), 10).unwrap();
        assert_eq!(run(json!({"ping":1})).rows[0][0], 1.0);
        let insert = run(json!({"insert":coll,"documents":[{"_id":1,"n":3},{"_id":2,"n":5}]}));
        assert_eq!(insert.affected, 2);
        let preview = driver
            .schema()
            .unwrap()
            .into_iter()
            .find(|o| o.name == coll)
            .unwrap();
        assert!(driver.execute(&preview.ddl, 1).unwrap().truncated);
        let rows = run(json!({"find":coll,"sort":{"n":1},"batchSize":1}));
        assert_eq!(rows.rows.len(), 2);
        let update = run(json!({"update":coll,"updates":[{"q":{"_id":2},"u":{"$inc":{"n":2}}}]}));
        assert_eq!(update.affected, 1);
        let aggregate =
            run(json!({"aggregate":coll,"pipeline":[{"$group":{"_id":null,"sum":{"$sum":"$n"}}}]}));
        assert_eq!(aggregate.rows[0][1], 10);
        assert_eq!(
            run(json!({"delete":coll,"deletes":[{"q":{"_id":2},"limit":1}]})).affected,
            1
        );
        assert!(
            driver
                .execute(
                    &json!({"insert":coll,"documents":[{"_id":1}]}).to_string(),
                    1
                )
                .is_err()
        );
        run(json!({"drop":coll}));
    }
}

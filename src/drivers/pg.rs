//! PostgreSQL wire protocol. Managed transactions keep their own client and
//! runtime across blocking worker tasks. Credentials never enter API errors.
use std::time::Duration;

use futures_util::TryStreamExt;
use postgres_native_tls::MakeTlsConnector;
use serde_json::Value;
use tokio::runtime::Runtime;
use tokio_postgres::{
    Client, Config, SimpleQueryMessage,
    config::SslMode,
    types::{ToSql, Type},
};

use crate::{
    DbObject, QueryResult,
    drivers::{DatabaseDriver, Edit, Engine, Remote, Transaction, metadata},
};

pub struct Pg(pub Remote);

impl Pg {
    fn settings(&self) -> Config {
        let mut config = Config::new();
        config
            .host(&self.0.host)
            .port(self.0.port)
            .user(&self.0.user)
            .password(&self.0.password)
            .dbname(&self.0.database)
            .ssl_mode(if self.0.tls {
                SslMode::Require
            } else {
                SslMode::Disable
            });
        config
    }
}

impl DatabaseDriver for Pg {
    fn connect(&self) -> Result<(), String> {
        Session::open(&self.settings()).map(drop)
    }

    fn schema(&self) -> Result<Vec<DbObject>, String> {
        if matches!(self.0.engine, Engine::OpenGauss | Engine::KingbaseES) {
            return metadata::objects(self.execute(COMPAT_SCHEMA, 20_000)?);
        }
        schema(&self.settings())
    }

    fn execute(&self, sql: &str, limit: usize) -> Result<QueryResult, String> {
        run(&self.settings(), sql, limit)
    }

    fn begin(&self) -> Result<Box<dyn Transaction>, String> {
        Ok(Box::new(PgTransaction::begin(&self.settings())?))
    }

    fn update_cell(&self, edit: Edit) -> Result<(), String> {
        update_cell(&self.settings(), edit)
    }
}

fn db_error(error: tokio_postgres::Error) -> String {
    match error.as_db_error() {
        Some(e) => format!("{} ({})", e.message(), e.code().code()),
        None => "PostgreSQL 查询失败，请检查连接和 SQL 语句".into(),
    }
}

#[cfg(test)]
pub fn config(url: &str) -> Result<Config, String> {
    url.parse().map_err(|_| "PostgreSQL 连接配置无效".into())
}

async fn connect(settings: &Config) -> Result<Client, String> {
    let mut config = settings.clone();
    config.connect_timeout(Duration::from_secs(5));
    // Never silently downgrade to cleartext when a server refuses TLS.
    if config.get_ssl_mode() != SslMode::Disable {
        config.ssl_mode(SslMode::Require);
    }
    let tls = native_tls::TlsConnector::new().map_err(|_| "TLS 初始化失败")?;
    let (client, connection) = config
        .connect(MakeTlsConnector::new(tls))
        .await
        .map_err(|_| "无法连接 PostgreSQL，请检查地址、凭据和 TLS 配置")?;
    tokio::spawn(connection);
    client
        .batch_execute("SET statement_timeout = '10s'")
        .await
        .map_err(db_error)?;
    Ok(client)
}

// Session shutdown must also work when an abandoned transaction is evicted
// from an async task. Closing the socket rolls back any pending transaction.
struct Session {
    client: Client,
    runtime: Option<Runtime>,
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(rt) = self.runtime.take() {
            rt.shutdown_background();
        }
    }
}

fn wait<T>(rt: &Runtime, operation: impl Future<Output = Result<T, String>>) -> Result<T, String> {
    rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(20), operation)
            .await
            .map_err(|_| "PostgreSQL 请求超时，请核实执行结果后再重试")?
    })
}

impl Session {
    fn open(settings: &Config) -> Result<Self, String> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| "PostgreSQL 客户端初始化失败")?;
        match wait(&rt, connect(settings)) {
            Ok(client) => Ok(Self {
                client,
                runtime: Some(rt),
            }),
            Err(err) => {
                rt.shutdown_background();
                Err(err)
            }
        }
    }

    fn wait<T>(&self, operation: impl Future<Output = Result<T, String>>) -> Result<T, String> {
        wait(self.runtime.as_ref().unwrap(), operation)
    }

    fn command(&self, sql: &str) -> Result<(), String> {
        self.wait(async { self.client.batch_execute(sql).await.map_err(db_error) })
    }
}

struct PgTransaction(Option<Session>);

impl PgTransaction {
    fn begin(settings: &Config) -> Result<Self, String> {
        let session = Session::open(settings)?;
        session.command("BEGIN")?;
        Ok(Self(Some(session)))
    }
}

impl Transaction for PgTransaction {
    fn execute(&mut self, sql: &str, limit: usize) -> Result<QueryResult, String> {
        let session = self.0.as_ref().ok_or("此事务已失效，请回滚并重新开始")?;
        let result = session.wait(execute(&session.client, sql, limit));
        // A timeout leaves the server-side transaction state unknown. Close
        // on every failed statement so it can never be committed later.
        if result.is_err() {
            self.0.take();
        }
        result
    }

    fn finish(self: Box<Self>, commit: bool) -> Result<(), String> {
        match self.0 {
            Some(session) => session.command(if commit { "COMMIT" } else { "ROLLBACK" }),
            None if commit => Err("此事务已失效，不能提交".into()),
            None => Ok(()),
        }
    }
}

// Preserve exact decimal, bigint and custom type representations when a
// JavaScript number would lose information.
fn cell(text: Option<&str>, ty: Option<&Type>) -> Value {
    let Some(text) = text else { return Value::Null };
    match ty {
        Some(&Type::BOOL) => Value::Bool(text == "t"),
        Some(&Type::INT2 | &Type::INT4 | &Type::INT8) => text
            .parse::<i64>()
            .ok()
            .filter(|n| n.unsigned_abs() < 1 << 53)
            .map_or_else(|| Value::from(text), Value::from),
        Some(&Type::FLOAT4 | &Type::FLOAT8) => text
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite())
            .map_or_else(|| Value::from(text), Value::from),
        _ => Value::from(text),
    }
}

fn run(settings: &Config, sql: &str, limit: usize) -> Result<QueryResult, String> {
    let session = Session::open(settings)?;
    session.wait(execute(&session.client, sql, limit))
}

async fn execute(client: &Client, sql: &str, limit: usize) -> Result<QueryResult, String> {
    // Parse via the extended protocol first. PostgreSQL rejects multiple
    // statements before executing anything, even with quoted semicolons.
    let statement = client.prepare(sql).await.map_err(db_error)?;
    if !statement.params().is_empty() {
        return Err("请输入完整的 SQL，暂不支持参数绑定".into());
    }
    // Request text-format results so dates, UUIDs, arrays and extension
    // types use PostgreSQL's own formatting. Always consume the stream
    // through completion, including late errors from writes with RETURNING.
    let stream = client.simple_query_raw(sql).await.map_err(db_error)?;
    tokio::pin!(stream);
    let mut result = QueryResult {
        columns: vec![],
        rows: vec![],
        affected: 0,
        truncated: false,
    };
    let mut budget = 8 * 1024 * 1024;
    while let Some(msg) = stream.try_next().await.map_err(db_error)? {
        match msg {
            SimpleQueryMessage::RowDescription(columns) => {
                result.columns = columns.iter().map(|c| c.name().to_owned()).collect();
            }
            SimpleQueryMessage::Row(row) => {
                if result.truncated || result.rows.len() >= limit {
                    result.truncated = true;
                    continue;
                }
                let mut values = Vec::with_capacity(row.len());
                for i in 0..row.len() {
                    let text = row.try_get(i).map_err(db_error)?;
                    let cost = size_of::<Value>() + text.map_or(0, str::len);
                    if cost > budget {
                        result.truncated = true;
                        break;
                    }
                    budget -= cost;
                    values.push(cell(text, statement.columns().get(i).map(|c| c.type_())));
                }
                if !result.truncated {
                    result.rows.push(values);
                }
            }
            SimpleQueryMessage::CommandComplete(count) => result.affected = count,
            _ => {}
        }
    }
    Ok(result)
}

// Keep metadata in one catalog snapshot. PostgreSQL has no pg_get_tabledef;
// label the generated column summary explicitly to avoid implying dump fidelity.
// Use portable metadata for compatible servers without PostgreSQL's
// json_build_object, pg_get_triggerdef or FILTER aggregates.
const COMPAT_SCHEMA: &str = r#"
SELECT CASE WHEN t.table_type='VIEW' THEN 'view' ELSE 'table' END,
       c.table_name::text, c.column_name::text, c.data_type::text,
       CASE WHEN k.column_name IS NOT NULL THEN 1 ELSE 0 END,
       CASE WHEN c.is_nullable='YES' THEN 1 ELSE 0 END, NULL::text
FROM information_schema.columns c
JOIN information_schema.tables t ON t.table_schema=c.table_schema AND t.table_name=c.table_name
LEFT JOIN (
    SELECT k.table_schema,k.table_name,k.column_name
    FROM information_schema.key_column_usage k
    JOIN information_schema.table_constraints p ON p.constraint_schema=k.constraint_schema
        AND p.constraint_name=k.constraint_name AND p.table_name=k.table_name
    WHERE p.constraint_type='PRIMARY KEY'
) k ON k.table_schema=c.table_schema AND k.table_name=c.table_name AND k.column_name=c.column_name
WHERE c.table_schema=current_schema()
ORDER BY c.table_name,c.ordinal_position
"#;

const SCHEMA: &str = r#"
WITH relations AS (
    SELECT c.oid, c.relname, c.relkind
    FROM pg_catalog.pg_class c
    JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
    WHERE n.nspname = current_schema() AND c.relkind IN ('r','p','v','m','f')
), attrs AS (
    SELECT a.attrelid, a.attname, a.attnum, a.attnotnull,
           format_type(a.atttypid, a.atttypmod) AS data_type,
           coalesce(a.attnum = ANY(i.conkey), false) AS pk
    FROM pg_catalog.pg_attribute a
    JOIN relations r ON r.oid = a.attrelid
    LEFT JOIN pg_catalog.pg_constraint i ON i.conrelid = r.oid AND i.contype = 'p'
    WHERE a.attnum > 0 AND NOT a.attisdropped
)
SELECT r.relname::text AS name,
       CASE WHEN r.relkind IN ('v','m') THEN 'view' ELSE 'table' END AS kind,
       CASE WHEN r.relkind IN ('v','m') THEN
           format('CREATE %sVIEW %I AS %s',
                  CASE WHEN r.relkind = 'm' THEN 'MATERIALIZED ' ELSE '' END,
                  r.relname, pg_get_viewdef(r.oid, true))
       ELSE format(E'-- 仅列定义摘要，不含约束、默认值等\nCREATE TABLE %I (\n  %s\n);',
                   r.relname, string_agg(format('%I %s%s', a.attname, a.data_type,
                       CASE WHEN a.attnotnull THEN ' NOT NULL' ELSE '' END),
                       E',\n  ' ORDER BY a.attnum) FILTER (WHERE a.attnum IS NOT NULL))
       END AS ddl,
       coalesce(json_agg(json_build_object(
           'name', a.attname, 'data_type', a.data_type, 'pk', a.pk, 'nullable', NOT a.attnotnull
       ) ORDER BY a.attnum) FILTER (WHERE a.attnum IS NOT NULL), '[]')::text AS columns
FROM relations r LEFT JOIN attrs a ON a.attrelid = r.oid
GROUP BY r.oid, r.relname, r.relkind
UNION ALL
SELECT c.relname::text, 'index', pg_get_indexdef(c.oid), '[]'
FROM relations r JOIN pg_catalog.pg_index i ON i.indrelid = r.oid
JOIN pg_catalog.pg_class c ON c.oid = i.indexrelid
UNION ALL
SELECT r.relname || '.' || t.tgname, 'trigger', pg_get_triggerdef(t.oid, true), '[]'
FROM relations r JOIN pg_catalog.pg_trigger t ON t.tgrelid = r.oid
WHERE NOT t.tgisinternal
ORDER BY kind, name
"#;

fn schema(settings: &Config) -> Result<Vec<DbObject>, String> {
    let session = Session::open(settings)?;
    session.wait(async {
        session
            .client
            .query(SCHEMA, &[])
            .await
            .map_err(db_error)?
            .into_iter()
            .map(|row| {
                Ok(DbObject {
                    name: row.try_get("name").map_err(db_error)?,
                    kind: row.try_get("kind").map_err(db_error)?,
                    columns: serde_json::from_str(row.try_get("columns").map_err(db_error)?)
                        .map_err(|_| "无法解析 PostgreSQL 列信息")?,
                    ddl: row.try_get("ddl").map_err(db_error)?,
                })
            })
            .collect()
    })
}

fn identifier(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn original_text(value: &Value) -> Result<Option<String>, String> {
    match value {
        Value::Null => Ok(None),
        Value::String(text) => Ok(Some(text.clone())),
        Value::Number(_) | Value::Bool(_) => Ok(Some(value.to_string())),
        _ => Err("请用 SQL 编辑此类型".into()),
    }
}

// Only use built-in scalar types known to round-trip through PostgreSQL's
// text format. The cast names come from this allowlist, never from the UI.
const EDIT_COLUMNS: &str = r#"
SELECT a.attname::text, t.typname::text, coalesce(a.attnum = ANY(p.conkey), false)
FROM pg_catalog.pg_class c
JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid
JOIN pg_catalog.pg_type t ON t.oid = a.atttypid
LEFT JOIN pg_catalog.pg_constraint p ON p.conrelid = c.oid AND p.contype = 'p'
WHERE n.nspname = current_schema() AND c.relname::text = $1
  AND c.relkind = 'r' AND a.attnum > 0 AND NOT a.attisdropped
  AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_inherits h WHERE h.inhparent = c.oid)
"#;

fn update_cell(settings: &Config, edit: Edit) -> Result<(), String> {
    let mut session = Session::open(settings)?;
    let client = &mut session.client;
    wait(session.runtime.as_ref().unwrap(), async {
        let tx = client.transaction().await.map_err(db_error)?;
        let schema: String = tx
            .query_one("SELECT current_schema()::text", &[])
            .await
            .map_err(db_error)?
            .try_get(0)
            .map_err(db_error)?;
        let table = format!("{}.{}", identifier(&schema), identifier(&edit.table));
        // Hold the relation stable between validating the primary key and the write.
        tx.batch_execute(&format!("LOCK TABLE ONLY {table} IN ROW EXCLUSIVE MODE"))
            .await
            .map_err(db_error)?;
        let mut fields = std::collections::BTreeMap::new();
        let mut keys = std::collections::BTreeSet::new();
        for row in tx
            .query(EDIT_COLUMNS, &[&edit.table])
            .await
            .map_err(db_error)?
        {
            let name: String = row.try_get(0).map_err(db_error)?;
            let ty: String = row.try_get(1).map_err(db_error)?;
            if row.try_get::<_, bool>(2).map_err(db_error)? {
                keys.insert(name.clone());
            }
            if matches!(
                ty.as_str(),
                "text"
                    | "varchar"
                    | "int2"
                    | "int4"
                    | "int8"
                    | "numeric"
                    | "bool"
                    | "uuid"
                    | "date"
                    | "timestamp"
                    | "timestamptz"
                    | "time"
            ) {
                fields.insert(name, ty);
            }
        }
        if keys.is_empty() || keys.contains(&edit.column) || !keys.iter().eq(edit.key.keys()) {
            return Err("需要完整的主键，且不允许修改主键".into());
        }
        let unsupported = "请用 SQL 编辑此类型";
        let column_type = fields.get(&edit.column).ok_or(unsupported)?;
        let column = identifier(&edit.column);
        let value = match edit.value {
            Value::Null => None,
            Value::String(text) => Some(text),
            _ => return Err("新值必须为文本或 NULL".into()),
        };
        let mut params = vec![value, original_text(&edit.original)?];
        let mut sql = format!(
            r#"UPDATE ONLY {table} SET {column} = $1::text::pg_catalog.{column_type}
               WHERE {column}::text COLLATE "C" IS NOT DISTINCT FROM $2::text"#
        );
        for (key, original) in edit.key {
            let ty = fields.get(&key).ok_or(unsupported)?;
            params.push(original_text(&original)?);
            let key = identifier(&key);
            let n = params.len();
            sql.push_str(&format!(
                r#" AND {key} = ${n}::text::pg_catalog.{ty} AND {key}::text COLLATE "C" = ${n}::text"#
            ));
        }
        sql.push_str(&format!(" RETURNING {column}::text"));
        let bindings: Vec<_> = params.iter().map(|v| v as &(dyn ToSql + Sync)).collect();
        let row = tx
            .query_opt(&sql, &bindings)
            .await
            .map_err(db_error)?
            .ok_or("数据已变化，请刷新后重试")?;
        if row.try_get::<_, Option<String>>(0).map_err(db_error)? != params[0] {
            return Err("新值无法按原格式精确保存，请使用 SQL 编辑".into());
        }
        tx.commit().await.map_err(db_error)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_values() {
        assert_eq!(cell(None, Some(&Type::INT8)), Value::Null);
        assert_eq!(cell(Some("42"), Some(&Type::INT8)), 42);
        assert_eq!(
            cell(Some("9223372036854775807"), Some(&Type::INT8)),
            "9223372036854775807"
        );
        assert_eq!(cell(Some("0.100"), Some(&Type::NUMERIC)), "0.100");
        assert_eq!(cell(Some("NaN"), Some(&Type::FLOAT8)), "NaN");
    }

    #[test]
    #[ignore = "requires TEST_POSTGRES_URL pointing to a disposable database"]
    fn postgres_roundtrip() {
        let settings = config(&std::env::var("TEST_POSTGRES_URL").unwrap()).unwrap();
        let table = format!("ferrumdb_test_{}", std::process::id());
        let query = |sql: &str| run(&settings, sql, 1).unwrap();
        query(&format!(
            "CREATE TABLE {table} (id bigint PRIMARY KEY, note text)"
        ));
        let insert = format!("INSERT INTO {table} VALUES (1, 'a;b'), (2, NULL)");
        assert!(run(&settings, &format!("{insert}; SELECT 1"), 1).is_err());
        assert_eq!(query(&format!("{insert} RETURNING id")).affected, 2);
        let view = format!("{table}_view");
        query(&format!(
            "CREATE VIEW {view} AS SELECT note FROM {table} WHERE id = 2"
        ));
        assert_eq!(
            query(&format!("SELECT note FROM {view}")).rows,
            [vec![Value::Null]]
        );
        let result = query(&format!("SELECT * FROM {table} ORDER BY id"));
        assert_eq!(result.columns, ["id", "note"]);
        assert!(result.truncated);
        assert_eq!(result.rows, [vec![Value::from(1), Value::from("a;b")]]);
        let summary = metadata::objects(run(&settings, COMPAT_SCHEMA, 20_000).unwrap()).unwrap();
        assert!(summary.iter().find(|o| o.name == table).unwrap().columns[0].pk);
        let objects = schema(&settings).unwrap();
        let object = objects.iter().find(|o| o.name == table).unwrap();
        assert!(object.columns[0].pk);
        assert!(object.columns[1].nullable);
        assert!(object.ddl.contains("bigint"));
        assert!(
            objects
                .iter()
                .any(|o| o.name == view && o.kind == "view" && o.ddl.contains("CREATE VIEW"))
        );
        assert!(
            objects
                .iter()
                .any(|o| o.kind == "index" && o.ddl.contains(&table))
        );
        query(&format!("DROP VIEW {view}"));
        query(&format!("DROP TABLE {table}"));
    }

    #[test]
    #[ignore = "requires TEST_POSTGRES_URL pointing to a disposable database"]
    fn managed_transactions_and_edits() {
        let settings = config(&std::env::var("TEST_POSTGRES_URL").unwrap()).unwrap();
        let table = format!("ferrumdb_tx_{}", std::process::id());
        let query = |sql: &str| run(&settings, sql, 10).unwrap();
        let begin =
            || -> Box<dyn Transaction> { Box::new(PgTransaction::begin(&settings).unwrap()) };
        query(&format!(
            r#"CREATE TABLE {table} (id bigint, name text, "q""ty" numeric(5, 2), PRIMARY KEY(id, name))"#
        ));
        let count = format!("SELECT count(*) FROM {table}");
        let insert = format!("INSERT INTO {table} VALUES (1,'abc', NULL)");
        let mut tx = begin();
        tx.execute(&insert, 1).unwrap();
        assert_eq!(tx.execute(&count, 1).unwrap().rows[0][0], 1);
        assert_eq!(query(&count).rows[0][0], 0);
        tx.finish(false).unwrap();
        assert_eq!(query(&count).rows[0][0], 0);
        let mut tx = begin();
        tx.execute(&insert, 1).unwrap();
        drop(tx);
        let mut tx = begin();
        tx.execute(&insert, 1).unwrap();
        assert!(tx.execute(&insert, 1).is_err());
        assert!(tx.finish(true).is_err());
        let mut tx = begin();
        tx.execute(&insert, 1).unwrap();
        tx.finish(true).unwrap();
        assert_eq!(query(&count).rows[0][0], 1);

        let edit = |value: &str| Edit {
            table: table.clone(),
            column: "q\"ty".into(),
            key: [
                ("id".into(), Value::from(1)),
                ("name".into(), Value::from("abc")),
            ]
            .into(),
            original: Value::Null,
            value: Value::from(value),
        };
        let mut partial = edit("1.00");
        partial.key.remove("name");
        assert!(update_cell(&settings, partial).is_err());
        assert!(update_cell(&settings, edit("1.125")).is_err());
        // Inherited rows may shadow the same key in the parent preview.
        query(&format!("CREATE TABLE {table}_child () INHERITS ({table})"));
        assert!(update_cell(&settings, edit("7.50")).is_err());
        query(&format!("DROP TABLE {table}_child"));
        update_cell(&settings, edit("7.50")).unwrap();
        assert!(update_cell(&settings, edit("1.00")).is_err());
        assert_eq!(query(&format!("SELECT * FROM {table}")).rows[0][2], "7.50");
        query(&format!("DROP TABLE {table}"));
    }
}

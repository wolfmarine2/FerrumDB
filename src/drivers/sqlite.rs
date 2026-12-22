//! Ordinary operations own a short-lived connection. An interactive transaction
//! retains its connection until an explicit commit, rollback or session drop.
use std::{
    fmt::Write,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use rusqlite::{
    Batch, Connection, Error, ErrorCode, OpenFlags, Result,
    config::DbConfig,
    fallible_iterator::FallibleIterator,
    hooks::{AuthAction, AuthContext, Authorization},
    limits::Limit,
    params_from_iter,
    types::{Value as SqlValue, ValueRef},
};
use serde_json::Value;

use crate::{
    Column, DbObject, QueryResult,
    drivers::{DatabaseDriver, Edit, Transaction},
};

const RESULT_BUDGET: usize = 8 * 1024 * 1024;

pub struct Sqlite(pub PathBuf);

impl DatabaseDriver for Sqlite {
    fn schema(&self) -> Result<Vec<DbObject>, String> {
        schema(&self.0)
    }

    fn execute(&self, sql: &str, limit: usize) -> Result<QueryResult, String> {
        run(&self.0, sql, limit)
    }

    fn begin(&self) -> Result<Box<dyn Transaction>, String> {
        let db = writable(&self.0)?;
        db.execute_batch("BEGIN DEFERRED")
            .map_err(|e| e.to_string())?;
        Ok(Box::new(SqliteTransaction(db)))
    }

    fn update_cell(&self, edit: Edit) -> Result<(), String> {
        update_cell(&self.0, edit)
    }
}

struct SqliteTransaction(Connection);

impl Transaction for SqliteTransaction {
    fn execute(&mut self, sql: &str, limit: usize) -> Result<QueryResult, String> {
        // An interrupt or ON CONFLICT ROLLBACK may have ended the outer
        // transaction. Never silently run the next statement in autocommit.
        if self.0.is_autocommit() {
            return Err("SQLite 已自动回滚，请重新开始事务".into());
        }
        run_statement(&mut self.0, sql, limit)
    }

    fn finish(self: Box<Self>, commit: bool) -> Result<(), String> {
        if self.0.is_autocommit() {
            return if commit {
                Err("SQLite 已自动回滚，无法提交".into())
            } else {
                Ok(())
            };
        }
        reset_deadline(&self.0);
        self.0
            .execute_batch(if commit { "COMMIT" } else { "ROLLBACK" })
            .map_err(|e| e.to_string())
    }
}

impl Drop for SqliteTransaction {
    fn drop(&mut self) {
        if !self.0.is_autocommit() {
            let _ = self.0.execute_batch("ROLLBACK");
        }
    }
}

fn writable(path: &Path) -> Result<Connection, String> {
    open(path, OpenFlags::SQLITE_OPEN_READ_WRITE).map_err(|e| e.to_string())
}

fn open(path: &Path, mode: OpenFlags) -> Result<Connection> {
    if !path.is_file() {
        return Err(Error::InvalidPath(path.to_owned()));
    }
    let db = Connection::open_with_flags(path, mode | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
    db.busy_timeout(Duration::from_secs(2))?;
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_FKEY, true)?;
    db.set_limit(Limit::SQLITE_LIMIT_ATTACHED, 0)?;
    db.set_limit(Limit::SQLITE_LIMIT_LENGTH, 2 * 1024 * 1024)?;
    db.set_limit(Limit::SQLITE_LIMIT_SQL_LENGTH, 1024 * 1024)?;
    db.set_limit(Limit::SQLITE_LIMIT_VDBE_OP, 250_000)?;
    Ok(db)
}

fn reset_deadline(db: &Connection) {
    let deadline = Instant::now() + Duration::from_secs(5);
    db.progress_handler(1_000, Some(move || Instant::now() >= deadline));
}

fn authorize(ctx: AuthContext<'_>) -> Authorization {
    use AuthAction::*;
    let denied = match ctx.action {
        Unknown { .. }
        | Attach { .. }
        | Detach { .. }
        | Transaction { .. }
        | Savepoint { .. }
        | CreateTempTable { .. }
        | CreateTempView { .. }
        | CreateTempIndex { .. }
        | CreateTempTrigger { .. } => true,
        Function { function_name } => function_name.eq_ignore_ascii_case("load_extension"),
        Pragma {
            pragma_name,
            pragma_value,
        } => match pragma_name.to_ascii_lowercase().as_str() {
            "table_info" | "table_xinfo" | "table_list" | "index_info" | "index_xinfo"
            | "index_list" | "foreign_key_list" | "foreign_key_check" | "integrity_check"
            | "quick_check" => false,
            "compile_options" | "encoding" | "foreign_keys" | "journal_mode" | "page_count"
            | "page_size" | "schema_version" | "user_version" => pragma_value.is_some(),
            _ => true,
        },
        _ => false,
    };
    if denied {
        Authorization::Deny
    } else {
        Authorization::Allow
    }
}

fn atomic<T>(
    db: &mut Connection,
    work: impl FnOnce(&Connection) -> Result<T, String>,
) -> Result<T, String> {
    // A savepoint outside BEGIN commits on release. In an interactive
    // transaction it rolls back partial writes (e.g. INSERT OR FAIL) without
    // losing successful earlier statements.
    reset_deadline(db);
    let tx = db.savepoint().map_err(|e| e.to_string())?;
    tx.authorizer(Some(authorize));
    let result = work(&tx);
    tx.authorizer(None::<fn(AuthContext<'_>) -> Authorization>);
    let result = result?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(result)
}

fn run(path: &Path, sql: &str, limit: usize) -> Result<QueryResult, String> {
    run_statement(&mut writable(path)?, sql, limit)
}

fn run_statement(db: &mut Connection, sql: &str, limit: usize) -> Result<QueryResult, String> {
    atomic(db, |db| {
        execute(db, sql, limit).map_err(|e| match e {
            Error::MultipleStatement => "每次只能执行一条 SQL 语句".into(),
            Error::InvalidQuery => "请输入 SQL 语句".into(),
            _ if e.sqlite_error_code() == Some(ErrorCode::OperationInterrupted) => {
                "查询超过 5 秒，已中止".into()
            }
            _ if e.sqlite_error_code() == Some(ErrorCode::AuthorizationForStatementDenied) => {
                "此操作受限，请检查是否涉及外部文件、临时对象、事务控制或 PRAGMA 设置".into()
            }
            _ => e.to_string(),
        })
    })
}

fn identifier(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

// The grid represents blobs, large integers and non-finite reals as text.
// Never use an ambiguous display value to identify the row to overwrite.
fn comparison(value: &Value) -> Result<SqlValue, String> {
    match value {
        Value::Null => Ok(SqlValue::Null),
        // SQLite compares INTEGER and REAL numerically. Only bind numbers
        // inside the browser's exactly representable integer range.
        Value::Number(n) => n
            .as_f64()
            .filter(|x| x.abs() < (1u64 << 53) as f64)
            .map(SqlValue::Real)
            .ok_or_else(|| "数值超出安全比较范围，请使用 SQL 编辑".into()),
        Value::String(s) => {
            let ambiguous = s.contains('\u{fffd}')
                || matches!(s.as_str(), "inf" | "-inf")
                || s.starts_with("X'") && s.ends_with('\'')
                || s.parse::<i64>().is_ok_and(|n| n.unsigned_abs() >= 1 << 53);
            if ambiguous {
                return Err("无法安全比较此值，请使用 SQL 编辑".into());
            }
            Ok(SqlValue::Text(s.clone()))
        }
        _ => Err("原值和主键必须为数字、文本或 NULL".into()),
    }
}

fn validate_edit(db: &Connection, edit: &Edit) -> Result<(), String> {
    let mut fields = db
        .prepare(
            "SELECT name, pk > 0, upper(type) LIKE '%BLOB%' FROM pragma_table_xinfo(?1, 'main')
         WHERE hidden = 0 AND EXISTS (
             SELECT 1 FROM pragma_table_list(?1) WHERE schema = 'main' AND type = 'table'
             AND name = ?1 AND name NOT GLOB 'sqlite_*'
         )",
        )
        .map_err(|e| e.to_string())?;
    let columns = fields
        .query_map([&edit.table], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, bool>(1)?,
                row.get::<_, bool>(2)?,
            ))
        })
        .map_err(|e| e.to_string())?;
    let mut pk_count = 0;
    let mut editable = false;
    for column in columns {
        let (name, pk, blob) = column.map_err(|e| e.to_string())?;
        if pk {
            pk_count += 1;
            if edit.key.get(&name).is_none_or(Value::is_null) {
                return Err("请提供完整且非空的主键".into());
            }
        } else if name == edit.column && !blob {
            editable = true;
        }
    }
    if !editable || pk_count == 0 || pk_count != edit.key.len() {
        return Err("只能编辑有完整主键的普通表中的非主键、非二进制列".into());
    }
    Ok(())
}

// SQLite may convert text to a number. Accept e.g. 25.00 -> 25, but
// reject loss of significant digits, leading zeroes, or trigger rewrites.
fn stored_as_requested(actual: SqlValue, requested: &Value) -> bool {
    let Some(input) = requested.as_str() else {
        return requested.is_null() && actual == SqlValue::Null;
    };
    let number = if input.contains('.') {
        input.trim_end_matches('0').trim_end_matches('.')
    } else {
        input
    };
    match actual {
        SqlValue::Text(s) => s == input,
        SqlValue::Integer(n) => n.to_string() == number,
        SqlValue::Real(f) => f.is_finite() && f.to_string() == number,
        _ => false,
    }
}

fn update_cell(path: &Path, edit: Edit) -> Result<(), String> {
    atomic(&mut writable(path)?, |db| {
        validate_edit(db, &edit)?;
        let value = match &edit.value {
            Value::Null => SqlValue::Null,
            Value::String(s) => SqlValue::Text(s.clone()),
            _ => return Err("新值必须为文本或 NULL".into()),
        };
        let table = identifier(&edit.table);
        let col = identifier(&edit.column);
        // Keep the indexed PK predicate, then check the exact stored value.
        // Unary + removes affinity and BINARY overrides NOCASE collation.
        let keys = edit
            .key
            .keys()
            .enumerate()
            .map(|(i, key)| {
                let name = identifier(key);
                let n = i + 1;
                format!("{name} IS ?{n} AND +{name} COLLATE BINARY IS ?{n}")
            })
            .collect::<Vec<_>>()
            .join(" AND ");
        let params = edit
            .key
            .values()
            .map(comparison)
            .collect::<Result<Vec<_>, _>>()?;
        let original = comparison(&edit.original)?;
        let sql = format!(
            "UPDATE OR ABORT main.{table} SET {col} = ?{}
             WHERE +{col} COLLATE BINARY IS ?{} AND {keys}",
            params.len() + 1,
            params.len() + 2,
        );
        let changed = db
            .execute(
                &sql,
                params_from_iter(params.iter().chain([&value, &original])),
            )
            .map_err(|e| e.to_string())?;
        if changed != 1 {
            return Err("记录不存在或原值已变化，请刷新后再试".into());
        }
        let stored = db
            .query_one(
                &format!("SELECT {col} FROM main.{table} WHERE {keys}"),
                params_from_iter(&params),
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
        if !stored_as_requested(stored, &edit.value) {
            return Err("数据库转换了输入值，修改已回滚。请使用 SQL 明确指定新值".into());
        }
        Ok(())
    })
}

fn execute(db: &Connection, sql: &str, limit: usize) -> Result<QueryResult> {
    // changes() alone would report the previous write for SELECT and DDL
    // on a connection shared across multiple requests.
    let before = db.total_changes();
    // Use SQLite's own parser: semicolons in strings and triggers are valid.
    let mut batch = Batch::new(db, sql);
    let mut stmt = batch.next()?.ok_or(Error::InvalidQuery)?;
    if !matches!(batch.next(), Ok(None)) {
        return Err(Error::MultipleStatement);
    }
    let readonly = stmt.readonly();
    let mut rows = Vec::new();
    let mut budget = RESULT_BUDGET;
    let mut truncated = false;
    let mut cursor = stmt.query([])?;
    while let Some(row) = cursor.next()? {
        if rows.len() >= limit || truncated {
            truncated = true;
        } else {
            let mut cells = Vec::new();
            for index in 0..row.as_ref().column_count() {
                let cell = display_value(row.get_ref(index)?);
                let cost = size_of::<Value>() + cell.as_str().map_or(0, str::len);
                if cost > budget {
                    truncated = true;
                    break;
                }
                budget -= cost;
                cells.push(cell);
            }
            if !truncated {
                rows.push(cells);
            }
        }
        // Step writes with RETURNING to completion, including deferred errors.
        if truncated && readonly {
            break;
        }
    }
    drop(cursor);
    let columns = stmt.column_names().into_iter().map(str::to_owned).collect();
    Ok(QueryResult {
        columns,
        rows,
        affected: if db.total_changes() == before {
            0
        } else {
            db.changes()
        },
        truncated,
    })
}

fn display_value(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        // JavaScript cannot represent all SQLite integers exactly.
        ValueRef::Integer(n) if n.unsigned_abs() >= 1 << 53 => Value::String(n.to_string()),
        ValueRef::Integer(n) => n.into(),
        ValueRef::Real(f) if !f.is_finite() => Value::String(f.to_string()),
        ValueRef::Real(f) => f.into(),
        ValueRef::Text(bytes) => Value::String(String::from_utf8_lossy(bytes).into_owned()),
        ValueRef::Blob(bytes) => {
            let mut hex = String::with_capacity(2 * bytes.len() + 3);
            hex.push_str("X'");
            for byte in bytes {
                write!(hex, "{byte:02X}").unwrap();
            }
            hex.push('\'');
            Value::String(hex)
        }
    }
}

pub fn schema(path: &Path) -> Result<Vec<DbObject>, String> {
    open(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .and_then(read_objects)
        .map_err(|e| e.to_string())
}

fn read_objects(db: Connection) -> Result<Vec<DbObject>> {
    reset_deadline(&db);
    db.authorizer(Some(authorize));
    let mut objects = db.prepare(
        "SELECT name, type, sql FROM main.sqlite_schema
         WHERE name NOT GLOB 'sqlite_*' AND sql IS NOT NULL
         ORDER BY type, name COLLATE NOCASE",
    )?;
    // SQLite permits NULL in ordinary primary keys unless NOT NULL was
    // specified. INTEGER PRIMARY KEY aliases the rowid and has no PK index.
    let mut fields = db.prepare(
        "SELECT name, type, pk > 0,
                NOT [notnull] AND (pk = 0 OR EXISTS (
                    SELECT 1 FROM pragma_index_list(?1, 'main') WHERE origin = 'pk'
                ))
         FROM pragma_table_xinfo(?1, 'main')
         WHERE hidden != 1 ORDER BY cid",
    )?;
    objects
        .query_map([], |row| {
            let name: String = row.get(0)?;
            let kind: String = row.get(1)?;
            let mut columns = Vec::new();
            if kind == "table" || kind == "view" {
                let result = fields
                    .query_map([&name], |field| {
                        Ok(Column {
                            name: field.get(0)?,
                            data_type: field.get(1)?,
                            pk: field.get(2)?,
                            nullable: field.get(3)?,
                        })
                    })?
                    .collect::<Result<Vec<_>>>();
                // SQLite allows views whose source table no longer exists.
                match result {
                    Err(Error::SqliteFailure(err, _))
                        if kind == "view" && err.code == ErrorCode::Unknown => {}
                    other => columns = other?,
                }
            }
            Ok(DbObject {
                name,
                kind,
                columns,
                ddl: row.get(2)?,
            })
        })?
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn transaction_reads_its_writes_and_commits_only_successful_statements() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let db = Sqlite(file.path().to_owned());
        db.execute("CREATE TABLE t(n INTEGER UNIQUE)", 1).unwrap();
        let mut tx = db.begin().unwrap();
        let insert = tx.execute("INSERT INTO t VALUES(1)", 1).unwrap();
        assert_eq!(insert.affected, 1);
        let query = tx.execute("SELECT n FROM t", 1).unwrap();
        assert_eq!(query.rows[0][0], 1);
        assert_eq!(query.affected, 0);
        assert!(db.execute("SELECT n FROM t", 1).unwrap().rows.is_empty());
        assert!(
            tx.execute("INSERT OR FAIL INTO t VALUES(2),(1)", 2)
                .is_err()
        );
        for sql in [
            "COMMIT",
            "ROLLBACK",
            "ATTACH ':memory:' AS other",
            "SELECT 1; SELECT 2",
        ] {
            assert!(tx.execute(sql, 1).is_err());
        }
        tx.finish(true).unwrap();
        let committed = db.execute("SELECT n FROM t", 2).unwrap();
        assert_eq!(json!(committed.rows), json!([[1]]));
    }

    #[test]
    fn transaction_rolls_back_on_cancel_drop_and_commit_failure() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let db = Sqlite(file.path().to_owned());
        db.execute("CREATE TABLE t(id INTEGER PRIMARY KEY, parent INTEGER REFERENCES t(id) DEFERRABLE INITIALLY DEFERRED)", 1).unwrap();
        let mut tx = db.begin().unwrap();
        tx.execute("INSERT INTO t VALUES(1,NULL)", 1).unwrap();
        tx.finish(false).unwrap();
        let mut tx = db.begin().unwrap();
        tx.execute("INSERT INTO t VALUES(1,NULL)", 1).unwrap();
        drop(tx);
        let mut tx = db.begin().unwrap();
        tx.execute("INSERT INTO t VALUES(1,2)", 1).unwrap();
        assert!(tx.finish(true).is_err());
        assert!(db.execute("SELECT * FROM t", 1).unwrap().rows.is_empty());
    }

    #[test]
    fn automatic_rollback_never_switches_session_to_autocommit() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let db = Sqlite(file.path().to_owned());
        db.execute("CREATE TABLE t(n UNIQUE)", 1).unwrap();
        let mut tx = db.begin().unwrap();
        tx.execute("INSERT INTO t VALUES(1)", 1).unwrap();
        assert!(
            tx.execute("INSERT OR ROLLBACK INTO t VALUES(1)", 1)
                .is_err()
        );
        assert!(tx.execute("INSERT INTO t VALUES(2)", 1).is_err());
        assert!(tx.finish(true).is_err());
        assert!(db.execute("SELECT * FROM t", 1).unwrap().rows.is_empty());
    }

    #[test]
    fn transaction_resets_the_execution_deadline_after_idle_time() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let db = writable(file.path()).unwrap();
        db.execute_batch("BEGIN").unwrap();
        let mut tx = SqliteTransaction(db);
        // Simulate an expired deadline from an earlier request without sleeping.
        tx.0.progress_handler(1, Some(|| true));
        let result = tx.execute("WITH RECURSIVE t(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM t WHERE i<1000) SELECT count(*) FROM t", 1).unwrap();
        assert_eq!(result.rows[0][0], 1000);
    }

    #[test]
    fn edits_quote_identifiers_and_compare_all_keys_and_original() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let db = file.path();
        run(db, r#"CREATE TABLE "t""x" ("a""b", id, "msg's" TEXT COLLATE NOCASE, PRIMARY KEY ("a""b", id))"#, 1).unwrap();
        run(
            db,
            r#"INSERT INTO "t""x" VALUES ('a', 1, NULL), ('b', 1, NULL)"#,
            1,
        )
        .unwrap();
        let edit = |original: Value, value: Value| Edit {
            table: "t\"x".into(),
            column: "msg's".into(),
            key: [("a\"b".into(), json!("a")), ("id".into(), json!(1))].into(),
            original,
            value,
        };
        let text = json!("Value'; DELETE FROM t; --");
        update_cell(db, edit(Value::Null, text.clone())).unwrap();
        assert!(update_cell(db, edit(Value::Null, Value::Null)).is_err());
        assert!(update_cell(db, edit(json!("value'; DELETE FROM t; --"), Value::Null)).is_err());
        let mut partial = edit(text.clone(), Value::Null);
        partial.key.remove("a\"b");
        assert!(update_cell(db, partial).is_err());
        let mut key_change = edit(json!(1), json!("2"));
        key_change.column = "id".into();
        assert!(update_cell(db, key_change).is_err());
        let rows = run(db, r#"SELECT "msg's" FROM "t""x" ORDER BY "a""b""#, 2)
            .unwrap()
            .rows;
        assert_eq!(json!(rows), json!([[text], [null]]));
        update_cell(db, edit(text, Value::Null)).unwrap();
    }

    #[test]
    fn edits_require_clear_values_and_roll_back_lossy_conversions() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let db = file.path();
        run(
            db,
            "CREATE TABLE t(id INTEGER PRIMARY KEY, n NUMERIC, payload)",
            1,
        )
        .unwrap();
        run(db, "INSERT INTO t VALUES(1, 5, X'0102')", 1).unwrap();
        let edit = |column: &str, original: Value, value: &str| Edit {
            table: "t".into(),
            column: column.into(),
            key: [("id".into(), json!(1))].into(),
            original,
            value: json!(value),
        };
        assert!(update_cell(db, edit("payload", json!("X'0102'"), "abc")).is_err());
        assert!(update_cell(db, edit("n", json!(5), "001")).is_err());
        update_cell(db, edit("n", json!(5), "7.50")).unwrap();
        assert_eq!(run(db, "SELECT n FROM t", 1).unwrap().rows[0][0], 7.5);
    }

    #[test]
    fn round_trips_values_and_finishes_truncated_writes() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let db = file.path();
        run(
            db,
            "CREATE TABLE t(id INTEGER PRIMARY KEY, txt TEXT UNIQUE)",
            10,
        )
        .unwrap();
        let added = run(
            db,
            "INSERT INTO t(txt) VALUES ('a;b'),('c') RETURNING id;",
            1,
        )
        .unwrap();
        assert_eq!(added.affected, 2);
        assert_eq!(added.rows.len(), 1);
        assert!(added.truncated);
        let result = run(
            db,
            "SELECT txt, 1.5, NULL, X'01fe', -9223372036854775808 FROM t ORDER BY id",
            2,
        )
        .unwrap();
        assert_eq!(result.columns[0], "txt");
        assert!(!result.truncated);
        assert_eq!(
            json!(result.rows[0]),
            json!(["a;b", 1.5, null, "X'01FE'", "-9223372036854775808"])
        );
        assert_eq!(result.rows[1][0], "c");
        assert!(run(db, "SELECT txt FROM t", 1).unwrap().truncated);
    }

    #[test]
    fn errors_and_multiple_statements_never_commit_partial_writes() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let db = file.path();
        run(db, "CREATE TABLE t(n UNIQUE)", 10).unwrap();
        assert!(run(db, "INSERT OR FAIL INTO t VALUES(1),(1)", 10).is_err());
        assert!(run(db, "INSERT INTO t VALUES(2); SELECT 2", 10).is_err());
        assert!(run(db, " -- comments only", 10).is_err());
        assert!(run(db, "SELECT * FROM missing", 10).is_err());
        assert_eq!(run(db, "SELECT count(*) FROM t", 10).unwrap().rows[0][0], 0);
    }

    #[test]
    fn lists_metadata_for_quoted_objects_and_handles_broken_views() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let db = file.path();
        for sql in [
            "CREATE TABLE \"t'x\" (id INTEGER PRIMARY KEY, name TEXT NOT NULL)",
            "ALTER TABLE \"t'x\" ADD COLUMN price REAL",
            "CREATE INDEX idx ON \"t'x\" (name)",
            "CREATE VIEW v AS SELECT name FROM \"t'x\"",
            "CREATE VIEW broken AS SELECT * FROM missing",
            "CREATE TRIGGER log AFTER UPDATE ON \"t'x\" BEGIN SELECT 1; SELECT 2; END;",
            "PRAGMA table_info(\"t'x\")",
        ] {
            run(db, sql, 10).unwrap();
        }
        let objects = schema(db).unwrap();
        assert_eq!(objects.len(), 5);
        let table = objects.iter().find(|o| o.kind == "table").unwrap();
        assert_eq!(table.name, "t'x");
        assert!(table.ddl.starts_with("CREATE TABLE"));
        assert!(table.columns[0].pk);
        assert!(!table.columns[0].nullable);
        assert_eq!(table.columns[1].name, "name");
        assert!(!table.columns[1].nullable);
        assert_eq!(table.columns[2].data_type, "REAL");
        assert!(table.columns[2].nullable);
        assert_eq!(
            objects
                .iter()
                .find(|o| o.name == "v")
                .unwrap()
                .columns
                .len(),
            1
        );
    }

    #[test]
    fn refuses_file_access_and_dangerous_connection_settings() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("example.db");
        let extra = dir.path().join("export.db");
        assert!(run(&db, "SELECT 1", 1).is_err());
        assert!(!db.exists());
        Connection::open(&db).unwrap();
        assert!(run(&db, &format!("ATTACH '{}' AS other", extra.display()), 1).is_err());
        assert!(run(&db, &format!("VACUUM INTO '{}'", extra.display()), 1).is_err());
        assert!(!extra.exists());
        for sql in [
            "PRAGMA writable_schema=1",
            "PRAGMA temp_store_directory='.'",
            "SELECT load_extension('extension')",
            "SELECT zeroblob(3000000)",
            "BEGIN TRANSACTION",
        ] {
            assert!(run(&db, sql, 1).is_err(), "allowed {sql}");
        }
    }
}

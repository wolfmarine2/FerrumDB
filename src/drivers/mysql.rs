//! MySQL-family servers, using the native prepared-statement protocol.
use super::{DatabaseDriver, Edit, Remote, Transaction};
use crate::{Column, DbObject, QueryResult};
use mysql::{
    Conn, LocalInfileHandler, OptsBuilder, SslOpts, Value as Sql, consts::ColumnType,
    prelude::Queryable,
};
use serde_json::Value;
use std::{fmt::Write, time::Duration};

pub struct Mysql(pub Remote);

const BUDGET: usize = 8 * 1024 * 1024;

impl Mysql {
    fn open(&self) -> Result<Conn, String> {
        let remote = &self.0;
        let opts = OptsBuilder::new()
            .ip_or_hostname(Some(&remote.host))
            .tcp_port(remote.port)
            .prefer_socket(false)
            .user(Some(&remote.user))
            .pass(Some(&remote.password))
            .db_name(Some(&remote.database))
            .ssl_opts(remote.tls.then(SslOpts::default))
            .tcp_connect_timeout(Some(Duration::from_secs(5)))
            .read_timeout(Some(Duration::from_secs(15)))
            .write_timeout(Some(Duration::from_secs(15)))
            .max_allowed_packet(Some(2 * BUDGET))
            .local_infile_handler(Some(LocalInfileHandler::new(|_, _| {
                Err(std::io::Error::other("LOCAL INFILE 禁用"))
            })));
        // Never format Opts or errors supplied by an unauthenticated peer.
        Conn::new(opts).map_err(|_| "无法连接 MySQL，请检查地址、数据库、凭据和 TLS 配置".into())
    }
}

fn error(err: mysql::Error) -> String {
    match err {
        mysql::Error::MySqlError(e) => format!("MySQL {}: {}", e.code, e.message),
        _ => "MySQL 请求失败或超时，请核实执行结果后再重试".into(),
    }
}

fn binary(col: &mysql::Column) -> bool {
    // Collation 63 is binary even for DECIMAL and JSON, which are UTF-8 text
    // on the wire. Only render byte-oriented column types as hexadecimal.
    col.character_set() == 63
        && !col.column_type().is_numeric_type()
        && col.column_type() != ColumnType::MYSQL_TYPE_JSON
}

fn cell(value: Sql, col: &mysql::Column) -> Value {
    match value {
        Sql::NULL => Value::Null,
        Sql::Int(n) if n.unsigned_abs() < 1 << 53 => n.into(),
        Sql::UInt(n) if n < 1 << 53 => n.into(),
        Sql::Float(n) if n.is_finite() => n.into(),
        Sql::Double(n) if n.is_finite() => n.into(),
        Sql::Bytes(bytes) if binary(col) => {
            let mut out = String::from("0x");
            for b in bytes {
                write!(out, "{b:02X}").unwrap();
            }
            out.into()
        }
        Sql::Bytes(bytes) => String::from_utf8_lossy(&bytes).into_owned().into(),
        Sql::Date(y, m, d, 0, 0, 0, 0) if col.column_type() != ColumnType::MYSQL_TYPE_DATE => {
            format!("{y:04}-{m:02}-{d:02} 00:00:00").into()
        }
        _ => value.as_sql(false).trim_matches('\'').into(),
    }
}

fn execute(conn: &mut Conn, sql: &str, limit: usize) -> Result<QueryResult, String> {
    // COM_STMT_PREPARE rejects multiple statements before any write occurs.
    let stmt = conn.prep(sql).map_err(error)?;
    if stmt.num_params() != 0 {
        return Err("请输入完整的 SQL，暂不支持参数绑定".into());
    }
    let mut cursor = conn.exec_iter(stmt, ()).map_err(error)?;
    let mut result = QueryResult {
        columns: cursor
            .columns()
            .as_ref()
            .iter()
            .map(|c| c.name_str().into_owned())
            .collect(),
        rows: Vec::new(),
        affected: cursor.affected_rows(),
        truncated: false,
    };
    let mut budget = BUDGET;
    // A procedure can emit multiple result sets. Display only the first,
    // draining subsequent results to surface any late server error.
    let mut first = true;
    while let Some(set) = cursor.iter() {
        for row in set {
            let row = row.map_err(error)?;
            if !first || result.truncated || result.rows.len() >= limit {
                result.truncated = true;
                continue;
            }
            let columns = row.columns();
            let mut cells = Vec::with_capacity(columns.len());
            for (value, col) in row.unwrap().into_iter().zip(columns.iter()) {
                if matches!(&value, Sql::Bytes(b) if b.len() > budget) {
                    result.truncated = true;
                    break;
                }
                let v = cell(value, col);
                let cost = size_of::<Value>() + v.as_str().map_or(0, str::len);
                if cost > budget {
                    result.truncated = true;
                    break;
                }
                budget -= cost;
                cells.push(v);
            }
            if !result.truncated {
                result.rows.push(cells);
            }
        }
        first = false;
    }
    Ok(result)
}

fn ident(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

const SCHEMA: &str = "
SELECT c.table_name, t.table_type, c.column_name, c.column_type, c.column_key, c.is_nullable
FROM information_schema.columns c
JOIN information_schema.tables t
ON c.table_schema=t.table_schema AND c.table_name=t.table_name
WHERE c.table_schema=DATABASE()
ORDER BY BINARY c.table_name, c.ordinal_position LIMIT 20001";

fn schema(conn: &mut Conn) -> Result<Vec<DbObject>, String> {
    let mut objects = Vec::<DbObject>::new();
    let mut budget = BUDGET;
    for (i, row) in conn.query_iter(SCHEMA).map_err(error)?.enumerate() {
        let (name, kind, column, data_type, key, nullable): (
            String,
            String,
            String,
            String,
            String,
            String,
        ) = mysql::from_row_opt(row.map_err(error)?).map_err(|_| "无法解析 MySQL 列信息")?;
        let cost = name.len() + column.len() + data_type.len() + size_of::<Column>();
        if i >= 20_000 || cost > budget {
            return Err("数据库列信息过多，请使用 SQL 查询 information_schema".into());
        }
        budget -= cost;
        if objects.last().is_none_or(|o| o.name != name) {
            let kind = if kind.contains("VIEW") {
                "view"
            } else {
                "table"
            };
            objects.push(DbObject {
                name,
                kind: kind.into(),
                columns: Vec::new(),
                ddl: String::new(),
            });
        }
        objects.last_mut().unwrap().columns.push(Column {
            name: column,
            data_type,
            pk: key == "PRI",
            nullable: nullable == "YES",
        });
    }
    // Avoid a round trip per object or requiring SHOW VIEW permissions.
    for object in &mut objects {
        let name = ident(&object.name);
        let columns = object
            .columns
            .iter()
            .map(|c| {
                format!(
                    "--   {} {}{}",
                    ident(&c.name),
                    c.data_type,
                    if c.nullable { "" } else { " NOT NULL" }
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        object.ddl = format!("-- 列定义摘要\n{columns}\nSHOW CREATE TABLE {name};");
    }
    Ok(objects)
}

impl DatabaseDriver for Mysql {
    fn connect(&self) -> Result<(), String> {
        // The handshake includes both authentication and selection of db_name.
        self.open().map(drop)
    }

    fn schema(&self) -> Result<Vec<DbObject>, String> {
        schema(&mut self.open()?)
    }

    fn execute(&self, sql: &str, limit: usize) -> Result<QueryResult, String> {
        execute(&mut self.open()?, sql, limit)
    }

    fn begin(&self) -> Result<Box<dyn Transaction>, String> {
        let mut conn = self.open()?;
        conn.query_drop("START TRANSACTION").map_err(error)?;
        Ok(Box::new(Session(conn)))
    }

    fn update_cell(&self, edit: Edit) -> Result<(), String> {
        let mut conn = self.open()?;
        let mut tx = conn.start_transaction(Default::default()).map_err(error)?;
        update(&mut tx, edit)?;
        tx.commit().map_err(error)
    }
}

// The transaction owns its dedicated connection. Conn::drop sends COM_QUIT,
// which rolls back outstanding transactional work if finish was never called.
struct Session(Conn);

impl Transaction for Session {
    fn execute(&mut self, sql: &str, limit: usize) -> Result<QueryResult, String> {
        execute(&mut self.0, sql, limit)
    }

    fn finish(mut self: Box<Self>, commit: bool) -> Result<(), String> {
        self.0
            .query_drop(if commit { "COMMIT" } else { "ROLLBACK" })
            .map_err(error)
    }
}

fn bind(value: &Value) -> Result<Sql, String> {
    match value {
        Value::Null => Ok(Sql::NULL),
        Value::String(s) => Ok(Sql::from(s.as_str())),
        Value::Number(n) => Ok(Sql::from(n.to_string())),
        _ => Err("仅支持数字、文本或 NULL".into()),
    }
}

fn update(tx: &mut mysql::Transaction<'_>, edit: Edit) -> Result<(), String> {
    let table = ident(&edit.table);
    let col = ident(&edit.column);
    // Take a metadata lock before checking the storage engine and primary key.
    tx.query_drop(format!("SELECT 1 FROM {table} LIMIT 0"))
        .map_err(error)?;
    let meta: Vec<(String, String, String)> = tx
        .exec(
            "SELECT c.column_name, c.column_key, c.data_type
         FROM information_schema.columns c JOIN information_schema.tables t
            ON c.table_schema=t.table_schema AND BINARY c.table_name=BINARY t.table_name
         WHERE c.table_schema=DATABASE() AND BINARY c.table_name=BINARY ?
            AND t.table_type='BASE TABLE' AND t.engine='InnoDB'",
            (&edit.table,),
        )
        .map_err(error)?;
    let keys = meta
        .iter()
        .filter(|(_, k, _)| k == "PRI")
        .map(|(name, _, _)| name)
        .collect::<Vec<_>>();
    if keys.is_empty()
        || keys.len() != edit.key.len()
        || keys.iter().any(|n| !edit.key.contains_key(*n))
        || edit.key.contains_key(&edit.column)
        || !meta.iter().any(|(name, _, _)| *name == edit.column)
    {
        return Err("需要 InnoDB 表、完整主键和非主键列".into());
    }
    for (name, kind, ty) in &meta {
        if (kind == "PRI" || name == &edit.column)
            && !matches!(
                ty.as_str(),
                "tinyint"
                    | "smallint"
                    | "mediumint"
                    | "int"
                    | "bigint"
                    | "decimal"
                    | "varchar"
                    | "char"
                    | "text"
                    | "tinytext"
                    | "mediumtext"
                    | "longtext"
            )
        {
            return Err("请使用 SQL 编辑此数据类型".into());
        }
    }
    // Preserve the indexed key predicate and guard against MySQL's implicit
    // numeric coercion and case-insensitive string comparison.
    let mut params = vec![bind(&edit.value)?, bind(&edit.original)?];
    let mut predicates = Vec::new();
    for (name, value) in &edit.key {
        let key = ident(name);
        predicates.push(format!("{key} = ? AND BINARY {key} = BINARY ?"));
        params.extend([bind(value)?, bind(value)?]);
    }
    let keys = predicates.join(" AND ");
    tx.exec_drop(
        format!("UPDATE {table} SET {col} = ? WHERE BINARY {col} <=> BINARY ? AND {keys}"),
        params.clone(),
    )
    .map_err(error)?;
    if tx.affected_rows() != 1 || tx.warnings() != 0 {
        return Err("没有更新一行，原值可能已变化，或新值无效".into());
    }
    params.remove(1);
    let exact: Option<u8> = tx
        .exec_first(
            format!("SELECT BINARY {col} <=> BINARY ? FROM {table} WHERE {keys}"),
            params,
        )
        .map_err(error)?;
    if exact != Some(1) {
        return Err("数据库转换了输入值，已回滚，请使用 SQL 编辑".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use mysql::Column;

    #[test]
    fn distinguishes_decimal_text_from_binary_and_preserves_large_values() {
        let col = |ty| Column::new(ty).with_character_set(63);
        let decimal = col(ColumnType::MYSQL_TYPE_NEWDECIMAL);
        assert_eq!(
            cell(Sql::from("12345678901234567890.10"), &decimal),
            "12345678901234567890.10"
        );
        let binary = col(ColumnType::MYSQL_TYPE_BLOB);
        assert_eq!(cell(Sql::Bytes(vec![0, 0xfe]), &binary), "0x00FE");
        let bigint = col(ColumnType::MYSQL_TYPE_LONGLONG);
        assert_eq!(cell(Sql::Int(i64::MIN), &bigint), i64::MIN.to_string());
        assert_eq!(cell(Sql::UInt(u64::MAX), &bigint), u64::MAX.to_string());
        assert_eq!(cell(Sql::Int(123), &bigint), 123);
    }

    #[test]
    fn edit_identifiers_and_values_remain_separate() {
        assert_eq!(ident("odd`name"), "`odd``name`");
        assert_eq!(bind(&Value::Null).unwrap(), Sql::NULL);
        assert_eq!(bind(&Value::from("a'b")).unwrap(), Sql::from("a'b"));
        assert!(bind(&serde_json::json!([1, 2])).is_err());
    }
}

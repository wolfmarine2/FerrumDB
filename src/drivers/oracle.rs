//! Oracle via ODPI-C. Oracle Client is loaded at first connection.
use super::{DatabaseDriver, RESULT_BUDGET, Remote, Transaction, metadata};
use crate::{DbObject, QueryResult};
use oracle::{
    Connection, Error, SqlValue,
    sql_type::{Blob, Clob, Lob, Nclob, OracleType},
};
use serde_json::Value;
use std::time::{Duration, Instant};

pub struct Oracle(pub Remote);

fn descriptor(host: &str, port: u16, service: &str, tls: bool) -> Result<String, String> {
    // Neither OCIServerAttach nor the listener supports parameterized descriptors.
    let valid = |s: &str| {
        !s.is_empty()
            && s.len() <= 255
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
    };
    if !(valid(host) || host.parse::<std::net::Ipv6Addr>().is_ok()) || !valid(service) || port == 0
    {
        return Err("Oracle 主机或服务名无效".into());
    }
    let protocol = if tls { "TCPS" } else { "TCP" };
    let security = if tls {
        "(SECURITY=(SSL_SERVER_DN_MATCH=YES))"
    } else {
        ""
    };
    Ok(format!(
        "(DESCRIPTION=(CONNECT_TIMEOUT=8)(TRANSPORT_CONNECT_TIMEOUT=5)(RETRY_COUNT=0)\
        (ADDRESS=(PROTOCOL={protocol})(HOST={host})(PORT={port}))\
        (CONNECT_DATA=(SERVICE_NAME={service})){security})"
    ))
}

fn db_error(error: Error) -> String {
    match error.dpi_code() {
        Some(1047 | 1072) => "未找到兼容的 Oracle Instant Client，请安装 19 或更高版本".into(),
        Some(1067) => "Oracle 请求超时，请核实执行结果".into(),
        _ => error.db_error().map_or_else(
            || "Oracle 操作或数据转换失败".into(),
            |e| {
                e.message()
                    .lines()
                    .next()
                    .unwrap_or("Oracle 操作失败")
                    .to_owned()
            },
        ),
    }
}

impl Oracle {
    fn open(&self) -> Result<Connection, String> {
        let r = &self.0;
        let address = descriptor(&r.host, r.port, &r.database, r.tls)?;
        let db = Connection::connect(&r.user, &r.password, address).map_err(|e| {
            if matches!(e.dpi_code(), Some(1047 | 1072)) {
                db_error(e)
            } else {
                let code = e
                    .oci_code()
                    .map_or_else(String::new, |n| format!(" (ORA-{n:05})"));
                format!("无法连接 Oracle，请检查服务名、凭据和 TCPS 配置{code}")
            }
        })?;
        db.set_call_timeout(Some(Duration::from_secs(10)))
            .map_err(db_error)?;
        Ok(db)
    }
}

fn number(text: String) -> Value {
    // Preserve exact NUMBER precision for decimal values and large integers.
    text.parse::<i64>()
        .ok()
        .filter(|n| n.unsigned_abs() < 1 << 53)
        .map_or_else(|| text.into(), Value::from)
}

fn cell(value: &SqlValue<'_>) -> oracle::Result<Value> {
    if value.is_null()? {
        return Ok(Value::Null);
    }
    Ok(match value.oracle_type()? {
        OracleType::Number(..) | OracleType::Float(_) | OracleType::Int64 | OracleType::UInt64 => {
            number(value.get()?)
        }
        OracleType::Boolean => value.get::<bool>()?.into(),
        OracleType::BinaryDouble | OracleType::BinaryFloat => {
            let n = value.get::<f64>()?;
            if n.is_finite() {
                n.into()
            } else {
                n.to_string().into()
            }
        }
        // Inspect locators before fetching potentially multi-gigabyte values.
        OracleType::BLOB if value.get::<Blob>()?.size()? > 1_048_576 => "[BLOB > 1 MiB]".into(),
        OracleType::CLOB if value.get::<Clob>()?.size()? > 524_288 => "[CLOB > 512 Ki 字符]".into(),
        OracleType::NCLOB if value.get::<Nclob>()?.size()? > 524_288 => {
            "[NCLOB > 512 Ki 字符]".into()
        }
        OracleType::BFILE => "[BFILE]".into(),
        _ => value.get::<String>()?.into(),
    })
}

fn run(db: &Connection, sql: &str, limit: usize, managed: bool) -> Result<QueryResult, String> {
    let deadline = Instant::now() + Duration::from_secs(20);
    let sql = sql.trim();
    let mut stmt = db
        .statement(sql.strip_suffix(';').unwrap_or(sql))
        .fetch_array_size(20)
        .lob_locator()
        .build()
        .map_err(db_error)?;
    if !stmt.is_query() {
        // Oracle implicitly commits pending changes before executing DDL.
        if managed && !stmt.is_dml() {
            return Err("Oracle 手动事务仅支持查询和数据修改".into());
        }
        stmt.execute(&[]).map_err(db_error)?;
        let mut result = QueryResult::new(vec![]);
        result.affected = stmt.row_count().map_err(db_error)?;
        return Ok(result);
    }
    let rows = stmt.query(&[]).map_err(db_error)?;
    let mut result = QueryResult::new(
        rows.column_info()
            .iter()
            .map(|c| c.name().to_owned())
            .collect(),
    );
    let mut budget = RESULT_BUDGET;
    for row in rows {
        let row = row.map_err(db_error)?;
        if Instant::now() >= deadline {
            return Err("Oracle 查询超时".into());
        }
        if result.rows.len() == limit {
            result.truncated = true;
            break;
        }
        let values = row
            .sql_values()
            .iter()
            .map(cell)
            .collect::<oracle::Result<_>>()
            .map_err(db_error)?;
        if !result.push(values, limit, &mut budget) {
            break;
        }
    }
    Ok(result)
}

// Oracle starts a transaction with the first DML and rolls back on connection close.
struct Session(Connection);

impl Transaction for Session {
    fn execute(&mut self, sql: &str, limit: usize) -> Result<QueryResult, String> {
        run(&self.0, sql, limit, true)
    }

    fn finish(self: Box<Self>, commit: bool) -> Result<(), String> {
        if commit {
            self.0.commit()
        } else {
            self.0.rollback()
        }
        .map_err(db_error)
    }
}

impl DatabaseDriver for Oracle {
    fn connect(&self) -> Result<(), String> {
        self.open().map(drop)
    }

    fn begin(&self) -> Result<Box<dyn Transaction>, String> {
        Ok(Box::new(Session(self.open()?)))
    }

    fn execute(&self, sql: &str, limit: usize) -> Result<QueryResult, String> {
        let db = self.open()?;
        let result = run(&db, sql, limit, false)?;
        db.commit().map_err(db_error)?;
        Ok(result)
    }

    fn schema(&self) -> Result<Vec<DbObject>, String> {
        metadata::objects(self.execute(SCHEMA, 50_000)?)
    }
}

const SCHEMA: &str = "
WITH pks AS (
    SELECT cc.table_name, cc.column_name
    FROM user_constraints k
    JOIN user_cons_columns cc ON cc.constraint_name = k.constraint_name
    WHERE k.constraint_type = 'P'
)
SELECT lower(o.object_type), o.object_name, c.column_name, c.data_type,
       CASE WHEN pk.column_name IS NULL THEN 0 ELSE 1 END,
       CASE WHEN c.nullable = 'Y' THEN 1 ELSE 0 END,
       coalesce(i.table_name, t.table_name)
FROM user_objects o
LEFT JOIN user_tab_columns c ON c.table_name = o.object_name AND o.object_type IN ('TABLE','VIEW')
LEFT JOIN pks pk ON pk.table_name = c.table_name AND pk.column_name = c.column_name
LEFT JOIN user_indexes i ON o.object_type = 'INDEX' AND i.index_name = o.object_name
LEFT JOIN user_triggers t ON o.object_type = 'TRIGGER' AND t.trigger_name = o.object_name
WHERE o.object_type IN ('TABLE','VIEW','INDEX','TRIGGER') AND o.subobject_name IS NULL
ORDER BY o.object_type, o.object_name, c.column_id";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptor_checks_identity_and_rejects_embedded_parameters() {
        let address = descriptor("db.example.org", 2484, "sales.example.org", true).unwrap();
        assert!(address.contains("(PROTOCOL=TCPS)"));
        assert!(address.contains("(SSL_SERVER_DN_MATCH=YES)"));
        assert!(descriptor("localhost)(PORT=1234", 1521, "sales", true).is_err());
        assert!(descriptor("localhost", 1521, "db)(SECURITY=(X=Y)", true).is_err());
    }

    #[test]
    fn oracle_number_preserves_fractional_and_large_values() {
        assert_eq!(number("17".into()), 17);
        assert_eq!(
            number("0.1234567890123456789".into()),
            "0.1234567890123456789"
        );
        assert_eq!(number("9007199254740992".into()), "9007199254740992");
    }
}

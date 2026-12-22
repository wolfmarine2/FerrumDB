//! SQL Server (TDS 7.3+). Each manual transaction retains one unpooled
//! connection. Closing its socket abandons any outstanding server transaction.
use super::{DatabaseDriver, RESULT_BUDGET, Remote, Transaction, metadata};
use crate::{DbObject, QueryResult};
use futures_util::TryStreamExt;
use serde_json::Value;
use sqlparser::{ast::Statement, dialect::MsSqlDialect, parser::Parser};
use std::{fmt::Write, time::Duration};
use tiberius::{
    AuthMethod, Client, ColumnData, Config, EncryptionLevel, FromSqlOwned, QueryItem,
    error::Error,
    time::chrono::{FixedOffset, NaiveDate, NaiveDateTime, NaiveTime},
};
use tokio::{net::TcpStream, runtime::Runtime, time::timeout};
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

pub struct Mssql(pub Remote);
type Tds = Client<Compat<TcpStream>>;

async fn connect(remote: &Remote) -> Result<Tds, String> {
    let mut config = Config::new();
    config.host(&remote.host);
    config.port(remote.port);
    config.database(&remote.database);
    config.application_name("FerrumDB");
    config.authentication(AuthMethod::sql_server(&remote.user, &remote.password));
    config.encryption(if remote.tls {
        EncryptionLevel::Required
    } else {
        // Remote::open only permits this for a local server.
        EncryptionLevel::NotSupported
    });
    let tcp = TcpStream::connect((remote.host.as_str(), remote.port))
        .await
        .map_err(|_| "无法连接 SQL Server，请检查主机与端口")?;
    Client::connect(config, tcp.compat_write())
        .await
        .map_err(|_| "SQL Server 登录失败，请检查数据库、凭据与 TLS 证书".into())
}

fn db_error(err: Error) -> String {
    match err {
        Error::Server(e) => format!(
            "SQL Server {} (第 {} 行) {}",
            e.code(),
            e.line(),
            e.message()
        ),
        _ => "SQL Server 通信或数据转换失败，请核实执行结果".into(),
    }
}

fn validate(sql: &str) -> Result<(), String> {
    let statements =
        Parser::parse_sql(&MsSqlDialect {}, sql).map_err(|e| format!("无法解析 T-SQL：{e}"))?;
    match statements.as_slice() {
        [
            Statement::StartTransaction { .. }
            | Statement::Commit { .. }
            | Statement::Rollback { .. }
            | Statement::Savepoint { .. }
            | Statement::ReleaseSavepoint { .. },
        ] => Err("请使用工作台事务按钮控制事务".into()),
        [_] => Ok(()),
        _ => Err("每次只能执行一条 T-SQL 语句".into()),
    }
}

fn temporal<T: FromSqlOwned + ToString>(data: ColumnData<'static>) -> tiberius::Result<Value> {
    Ok(T::from_sql_owned(data)?.map_or(Value::Null, |v| v.to_string().into()))
}

fn value(data: ColumnData<'static>) -> tiberius::Result<Value> {
    use ColumnData::*;
    Ok(match data {
        U8(n) => n.into(),
        I16(n) => n.into(),
        I32(n) => n.into(),
        I64(Some(n)) if n.unsigned_abs() >= 1 << 53 => n.to_string().into(),
        I64(n) => n.into(),
        F32(f) => f.into(),
        F64(f) => f.into(),
        Bit(b) => b.into(),
        String(s) => s.map(|v| v.into_owned()).into(),
        Guid(id) => id.map(|v| v.to_string()).into(),
        Xml(xml) => xml.map(|v| v.into_owned().into_string()).into(),
        Binary(bytes) => bytes
            .map(|bytes| {
                let mut out = std::string::String::with_capacity(2 + bytes.len() * 2);
                out.push_str("0x");
                for byte in bytes.iter() {
                    write!(out, "{byte:02X}").unwrap();
                }
                out
            })
            .into(),
        // Tiberius formats the sign of a negative fractional part separately.
        // Place the point ourselves, preserving scale and all 38 digits.
        Numeric(n) => n
            .map(|n| {
                let scale = usize::from(n.scale());
                let mut digits = format!("{:0width$}", n.value().unsigned_abs(), width = scale + 1);
                if scale != 0 {
                    digits.insert(digits.len() - scale, '.');
                }
                if n.value() < 0 {
                    digits.insert(0, '-');
                }
                digits
            })
            .into(),
        Date(_) => return temporal::<NaiveDate>(data),
        Time(_) => return temporal::<NaiveTime>(data),
        DateTime(_) | DateTime2(_) | SmallDateTime(_) => return temporal::<NaiveDateTime>(data),
        DateTimeOffset(_) => {
            return temporal::<tiberius::time::chrono::DateTime<FixedOffset>>(data);
        }
    })
}

async fn run(
    client: &mut Tds,
    sql: &str,
    limit: usize,
    managed: bool,
) -> Result<QueryResult, String> {
    let mut stream = client.simple_query(sql).await.map_err(db_error)?;
    let mut result = QueryResult::new(vec![]);
    let mut budget = RESULT_BUDGET;
    while let Some(item) = stream.try_next().await.map_err(db_error)? {
        match item {
            QueryItem::Metadata(meta) if meta.result_index() == 0 => {
                result.columns = meta.columns().iter().map(|c| c.name().to_owned()).collect();
            }
            QueryItem::Metadata(_) => result.truncated = true,
            QueryItem::Row(row) if !result.truncated => {
                if result.rows.len() >= limit {
                    result.truncated = true;
                    continue;
                }
                let cells = row
                    .into_iter()
                    .map(value)
                    .collect::<tiberius::Result<_>>()
                    .map_err(db_error)?;
                result.push(cells, limit, &mut budget);
            }
            // Drain any remaining results to catch late errors.
            QueryItem::Row(_) => {}
        }
    }
    drop(stream);

    // QueryStream omits TDS DONE counts. Read the previous statement's
    // ROWCOUNT_BIG on the same connection. Use a separate batch so a CREATE
    // VIEW or PROCEDURE can't accidentally include the status query.
    if managed || result.columns.is_empty() {
        let status = client
            .simple_query("SELECT ROWCOUNT_BIG(), @@TRANCOUNT, CAST(XACT_STATE() AS int)")
            .await
            .map_err(db_error)?
            .into_row()
            .await
            .map_err(db_error)?
            .ok_or("SQL Server 未返回执行状态，请核实执行结果")?;
        if managed
            && (status.try_get::<i32, _>(1).map_err(db_error)? != Some(1)
                || status.try_get::<i32, _>(2).map_err(db_error)? != Some(1))
        {
            return Err("SQL Server 事务已结束或无法提交".into());
        }
        if result.columns.is_empty() {
            let count = status.try_get::<i64, _>(0).map_err(db_error)?.unwrap_or(0);
            result.affected = count.max(0) as u64;
        }
    }
    Ok(result)
}

struct Session {
    client: Tds,
    runtime: Option<Runtime>,
}

impl Drop for Session {
    fn drop(&mut self) {
        // Dropping a transaction during service shutdown can occur in async code.
        if let Some(rt) = self.runtime.take() {
            rt.shutdown_background();
        }
    }
}

impl Session {
    fn open(remote: &Remote) -> Result<Self, String> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| "SQL Server 客户端初始化失败")?;
        let client = rt
            .block_on(async { timeout(Duration::from_secs(8), connect(remote)).await })
            .map_err(|_| "SQL Server 连接超时")??;
        Ok(Self {
            client,
            runtime: Some(rt),
        })
    }

    fn control(&mut self, sql: &'static str) -> Result<(), String> {
        self.runtime.as_ref().unwrap().block_on(async {
            timeout(Duration::from_secs(10), async {
                self.client.simple_query(sql).await?.into_results().await?;
                tiberius::Result::Ok(())
            })
            .await
            .map_err(|_| "SQL Server 事务控制超时，请核实执行结果")?
            .map_err(db_error)
        })
    }

    fn query(&mut self, sql: &str, limit: usize, managed: bool) -> Result<QueryResult, String> {
        self.runtime.as_ref().unwrap().block_on(async {
            timeout(
                Duration::from_secs(20),
                run(&mut self.client, sql, limit, managed),
            )
            .await
            .map_err(|_| "SQL Server 请求超时，请核实执行结果后再重试")?
        })
    }
}

impl Transaction for Session {
    fn execute(&mut self, sql: &str, limit: usize) -> Result<QueryResult, String> {
        validate(sql)?;
        self.query(sql, limit, true)
    }

    fn finish(mut self: Box<Self>, commit: bool) -> Result<(), String> {
        self.control(if commit {
            "COMMIT TRANSACTION"
        } else {
            "IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION"
        })
    }
}

impl DatabaseDriver for Mssql {
    fn connect(&self) -> Result<(), String> {
        Session::open(&self.0).map(drop)
    }

    fn schema(&self) -> Result<Vec<DbObject>, String> {
        metadata::objects(Session::open(&self.0)?.query(SCHEMA, 50_000, false)?)
    }

    fn execute(&self, sql: &str, limit: usize) -> Result<QueryResult, String> {
        validate(sql)?;
        Session::open(&self.0)?.query(sql, limit, false)
    }

    fn begin(&self) -> Result<Box<dyn Transaction>, String> {
        let mut session = Session::open(&self.0)?;
        session.control("SET XACT_ABORT ON; SET LOCK_TIMEOUT 10000; BEGIN TRANSACTION")?;
        Ok(Box::new(session))
    }
}

// Index names are unique only within a table. Scope all objects to the
// default schema, matching unqualified identifiers used by the navigator.
const SCHEMA: &str = "
WITH objects AS (
    SELECT object_id, name, type FROM sys.objects
    WHERE schema_id = SCHEMA_ID() AND type IN ('U','V') AND is_ms_shipped=0
), items AS (
    SELECT CASE o.type WHEN 'U' THEN 'table' ELSE 'view' END AS kind,
           o.name AS obj, c.name AS col, TYPE_NAME(c.user_type_id) AS datatype,
           CASE WHEN EXISTS (
               SELECT 1 FROM sys.indexes i JOIN sys.index_columns k
                 ON k.object_id=i.object_id AND k.index_id=i.index_id
               WHERE i.object_id=o.object_id AND i.is_primary_key=1 AND k.column_id=c.column_id
           ) THEN 1 ELSE 0 END AS pk,
           CAST(c.is_nullable AS int) AS nullable, CAST(NULL AS nvarchar(128)) AS parent,
           c.column_id AS position
    FROM objects o JOIN sys.columns c ON c.object_id=o.object_id
    UNION ALL
    SELECT 'index', o.name + N'.' + i.name, NULL, NULL, 0, 0, o.name, 0
    FROM objects o JOIN sys.indexes i ON i.object_id=o.object_id
    WHERE i.name IS NOT NULL AND i.is_hypothetical = 0
    UNION ALL
    SELECT 'trigger', t.name, NULL, NULL, 0, 0, o.name, 0
    FROM objects o JOIN sys.triggers t ON t.parent_id=o.object_id
)
SELECT kind, obj, col, datatype, pk, nullable, parent FROM items ORDER BY kind, obj, position";

#[cfg(test)]
mod tests {
    use super::*;
    use tiberius::numeric::Numeric;

    #[test]
    fn single_statement_including_quoted_delimiters() {
        assert!(validate("SELECT TOP (500) * FROM [a;b]]c];").is_ok());
        assert!(validate("SELECT N';' AS [;] -- ;").is_ok());
        assert!(validate("UPDATE x SET n=1; DELETE FROM x").is_err());
        assert!(validate("COMMIT").is_err());
    }

    #[test]
    fn numeric_and_binary_values_remain_exact() {
        assert_eq!(
            value(ColumnData::Numeric(Some(Numeric::new_with_scale(-1, 3)))).unwrap(),
            "-0.001"
        );
        assert_eq!(
            value(ColumnData::Numeric(Some(Numeric::new_with_scale(-120, 2)))).unwrap(),
            "-1.20"
        );
        assert_eq!(
            value(ColumnData::Numeric(Some(Numeric::new_with_scale(17, 0)))).unwrap(),
            "17"
        );
        assert_eq!(
            value(ColumnData::I64(Some(i64::MAX))).unwrap(),
            i64::MAX.to_string()
        );
        assert_eq!(value(ColumnData::I32(Some(17))).unwrap(), 17);
        assert_eq!(
            value(ColumnData::Binary(Some(vec![0, 255].into()))).unwrap(),
            "0x00FF"
        );
        assert_eq!(
            value(ColumnData::Date(Some(tiberius::time::Date::new(0)))).unwrap(),
            "0001-01-01"
        );
        assert!(value(ColumnData::DateTime(None)).unwrap().is_null());
    }

    #[test]
    #[ignore = "requires TEST_MSSQL_HOST, TEST_MSSQL_USER, TEST_MSSQL_PASSWORD and TEST_MSSQL_DATABASE"]
    fn mssql_roundtrip() {
        use crate::drivers::Engine;
        use std::env::var;
        let remote = Remote {
            engine: Engine::SqlServer,
            host: var("TEST_MSSQL_HOST").unwrap(),
            user: var("TEST_MSSQL_USER").unwrap(),
            password: var("TEST_MSSQL_PASSWORD").unwrap(),
            database: var("TEST_MSSQL_DATABASE").unwrap(),
            port: var("TEST_MSSQL_PORT").map_or(1433, |v| v.parse().unwrap()),
            tls: var("TEST_MSSQL_TLS").as_deref() != Ok("false"),
            auth_source: None,
        };
        assert!(remote.tls || matches!(remote.host.as_str(), "localhost" | "127.0.0.1" | "::1"));
        let db = Mssql(remote);
        db.schema().unwrap();
        let mut tx = db.begin().unwrap();
        let result = tx
            .execute("SELECT CAST(-0.01 AS decimal(8,2)) AS amount", 1)
            .unwrap();
        assert_eq!(result.rows[0][0], "-0.01");
        tx.finish(true).unwrap();

        // Keep write checks scoped to a connection-local temporary table.
        let mut session = Box::new(Session::open(&db.0).unwrap());
        session
            .control("CREATE TABLE [#ferrum_tmp] (id int PRIMARY KEY); BEGIN TRANSACTION")
            .unwrap();
        let inserted = session
            .execute("INSERT INTO [#ferrum_tmp] VALUES (1), (2)", 1)
            .unwrap();
        assert_eq!(inserted.affected, 2);
        let read = session
            .execute("SELECT id FROM [#ferrum_tmp] ORDER BY id", 1)
            .unwrap();
        assert_eq!(read.rows[0][0], 1);
        assert!(read.truncated);
        session.finish(false).unwrap();
    }
}

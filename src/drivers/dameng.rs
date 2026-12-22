//! Experimental DM8 wire adapter. Each statement opens a new session and
//! explicitly selects the requested schema. dameng 0.1 does not apply the
//! ConnectOptions schema field, and its parameter API substitutes SQL text.
use super::{DatabaseDriver, RESULT_BUDGET, Remote, metadata};
use crate::{DbObject, QueryResult};
use dameng::{Client, ConnectOptions, ResultSet};
use dameng_types::DmValue;
use serde_json::Value;
use sqlparser::{ast::Statement, dialect::GenericDialect, parser::Parser};
use std::fmt::Write;

pub struct Dameng(pub Remote);

fn schema_name(name: &str) -> Result<&str, String> {
    if name.is_empty()
        || name.len() > 128
        || !name
            .chars()
            .all(|c| c.is_alphanumeric() || "_$#".contains(c))
    {
        return Err("达梦模式名仅支持文字、数字、下划线、$ 和 #，请按实际大小写填写".into());
    }
    Ok(name)
}

impl Dameng {
    fn open(&self) -> Result<Client, String> {
        let r = &self.0;
        let schema = schema_name(&r.database)?;
        let opts = ConnectOptions::new(&r.host, r.port, &r.user, &r.password).ssl(r.tls);
        let mut client = Client::connect_with(&opts)
            .map_err(|_| "达梦连接失败，请检查 DM8 版本、地址、凭据和 TLS 设置")?;
        client
            .execute(&format!(r#"SET SCHEMA "{schema}""#))
            .map_err(|_| "无法切换达梦模式，请检查模式名和访问权限")?;
        Ok(client)
    }
}

fn scalar(value: DmValue) -> Value {
    match value {
        DmValue::Null => Value::Null,
        DmValue::Boolean(b) => b.into(),
        DmValue::TinyInt(n) => n.into(),
        DmValue::SmallInt(n) => n.into(),
        DmValue::Int(n) => n.into(),
        DmValue::BigInt(n) if n.unsigned_abs() < 1 << 53 => n.into(),
        DmValue::BigInt(n) => n.to_string().into(),
        DmValue::Float(f) if f.is_finite() => f.into(),
        DmValue::Float(f) => f.to_string().into(),
        DmValue::Double(f) if f.is_finite() => f.into(),
        DmValue::Double(f) => f.to_string().into(),
        DmValue::Decimal(n) => n.to_string().into(),
        DmValue::Text(s) => s.into(),
        DmValue::Bytea(bytes) => {
            let mut text = String::from("0x");
            for b in bytes {
                write!(text, "{b:02X}").unwrap();
            }
            text.into()
        }
        DmValue::LobLocator(_) => "[外部 LOB，请使用 SQL 截取内容]".into(),
    }
}

fn read(mut rs: ResultSet, client: &mut Client, limit: usize) -> Result<QueryResult, String> {
    let mut out = QueryResult::new(rs.columns.iter().map(|c| c.name.clone()).collect());
    let mut budget = RESULT_BUDGET;
    loop {
        let offset = out.rows.len();
        for row in &rs.rows {
            if out.rows.len() >= limit {
                out.truncated = true;
                return Ok(out);
            }
            if row.len() != rs.columns.len() {
                return Err("达梦结果列数不一致".into());
            }
            let mut cells = Vec::with_capacity(rs.columns.len());
            for (i, col) in rs.columns.iter().enumerate() {
                let cell = match &row.values[i] {
                    None => Value::Null,
                    Some(bytes) if bytes.len() > budget => {
                        out.truncated = true;
                        return Ok(out);
                    }
                    Some(bytes) if col.type_code == 3 && bytes.is_empty() => Value::from(""),
                    Some(_) => row.get(i, &rs.columns).map(scalar).ok_or_else(|| {
                        format!("无法解析达梦列 {}，请使用 CAST 转换为 VARCHAR", col.name)
                    })?,
                };
                cells.push(cell);
            }
            if !out.push(cells, limit, &mut budget) {
                return Ok(out);
            }
        }
        let fetched = out.rows.len();
        if fetched >= rs.total_row_count as usize {
            break;
        }
        if fetched == offset || fetched == limit {
            out.truncated = true;
            break;
        }
        // fetch_more appends to rs.rows. Retain only the next page there.
        rs.rows.clear();
        client
            .fetch_more(&mut rs, fetched, 65536)
            .map_err(|_| "读取达梦后续结果失败")?;
    }
    Ok(out)
}

fn is_query(sql: &str) -> Result<bool, String> {
    let parsed = Parser::parse_sql(&GenericDialect {}, sql).map_err(|_| "无法解析此达梦语句")?;
    match parsed.as_slice() {
        [Statement::Query(_)] => Ok(true),
        [
            Statement::Insert(_)
            | Statement::Update { .. }
            | Statement::Delete(_)
            | Statement::CreateTable(_)
            | Statement::CreateView { .. }
            | Statement::CreateIndex(_)
            | Statement::AlterTable { .. }
            | Statement::Drop { .. },
        ] => Ok(false),
        _ => Err("达梦仅支持单条查询、增删改及基本建表、修改表和删除对象语句".into()),
    }
}

impl DatabaseDriver for Dameng {
    fn connect(&self) -> Result<(), String> {
        self.open().map(drop)
    }

    fn execute(&self, sql: &str, limit: usize) -> Result<QueryResult, String> {
        let sql = sql.trim();
        let query = is_query(sql)?;
        let sql = sql.strip_suffix(';').unwrap_or(sql);
        let mut client = self.open()?;
        if query {
            let rs = client
                .query(sql)
                .map_err(|_| "达梦查询失败，请检查语法和对象权限")?;
            read(rs, &mut client, limit)
        } else {
            let mut result = QueryResult::new(vec![]);
            result.affected = client
                .execute(sql)
                .map_err(|_| "达梦执行失败，请核实写入结果后再试")?;
            Ok(result)
        }
    }

    fn schema(&self) -> Result<Vec<DbObject>, String> {
        let owner = schema_name(&self.0.database)?;
        // Use ALL_* with an explicit owner because SET SCHEMA does not change
        // the login user. Cast flags to INT for a consistent metadata shape.
        let sql = format!(
            "SELECT LOWER(o.object_type), o.object_name, c.column_name, c.data_type,
            CAST(CASE WHEN pk.column_name IS NULL THEN 0 ELSE 1 END AS INT),
            CAST(CASE WHEN c.nullable = 'Y' THEN 1 ELSE 0 END AS INT),
            CAST(NULL AS VARCHAR(128))
            FROM all_objects o
            LEFT JOIN all_tab_columns c ON o.owner=c.owner AND o.object_name=c.table_name
            LEFT JOIN (
                SELECT cc.owner,cc.table_name,cc.column_name FROM all_cons_columns cc
                JOIN all_constraints k ON k.owner=cc.owner AND k.constraint_name=cc.constraint_name
                WHERE k.constraint_type='P' AND k.owner='{owner}'
            ) pk ON pk.owner=c.owner AND pk.table_name=c.table_name AND pk.column_name=c.column_name
            WHERE o.owner='{owner}' AND o.object_type IN ('TABLE','VIEW')
            ORDER BY o.object_type,o.object_name,c.column_id"
        );
        let mut client = self.open()?;
        let rs = client
            .query(&sql)
            .map_err(|_| "读取达梦模式失败，请检查系统目录权限")?;
        metadata::objects(read(rs, &mut client, 20_000)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_schema_and_limits_commands() {
        assert!(schema_name("销售_2026").is_ok());
        for name in ["a'b", "a\"b", "a.b", ";", ""] {
            assert!(schema_name(name).is_err());
        }
        assert!(is_query("SELECT * FROM \"orders\" WHERE ROWNUM <= 500").unwrap());
        assert!(!is_query("INSERT INTO t VALUES ('x;y');").unwrap());
        assert!(is_query("UPDATE t SET id=2; COMMIT").is_err());
        assert!(is_query("BEGIN").is_err());
    }
    #[test]
    fn preserves_large_integer_binary_and_null() {
        assert_eq!(scalar(DmValue::BigInt(i64::MAX)), i64::MAX.to_string());
        assert_eq!(scalar(DmValue::BigInt(7)), 7);
        assert_eq!(scalar(DmValue::Bytea(vec![0, 255])), "0x00FF");
        assert_eq!(scalar(DmValue::Null), Value::Null);
    }
}

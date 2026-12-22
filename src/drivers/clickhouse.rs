//! ClickHouse HTTP protocol. JSONCompact retains column order, duplicate
//! names and the server's exact string encoding of 64-bit integers.
use super::{DatabaseDriver, RESULT_BUDGET, Remote};
use crate::{Column, DbObject, QueryResult};
use reqwest::{blocking::Client, redirect::Policy};
use serde::Deserialize;
use serde_json::Value;
use std::{io::Read, time::Duration};

pub struct ClickHouse(pub Remote);

#[derive(Deserialize)]
struct Output {
    meta: Vec<Field>,
    data: Vec<Vec<Value>>,
}
#[derive(Deserialize)]
struct Field {
    name: String,
}

fn parse(body: &[u8], limit: usize, affected: u64) -> Result<QueryResult, String> {
    if body.iter().all(u8::is_ascii_whitespace) {
        let mut r = QueryResult::new(vec![]);
        r.affected = affected;
        return Ok(r);
    }
    let output: Output = serde_json::from_slice(body)
        .map_err(|_| "ClickHouse 响应无法解析，请勿指定 FORMAT 子句，写入请先核实结果")?;
    let mut result = QueryResult::new(output.meta.into_iter().map(|f| f.name).collect());
    let mut budget = RESULT_BUDGET;
    for mut row in output.data {
        if row.len() != result.columns.len() {
            return Err("ClickHouse 返回列数不符".into());
        }
        for v in &mut row {
            if v.is_object() || v.is_array() {
                *v = Value::String(v.to_string())
            }
        }
        if !result.push(row, limit, &mut budget) {
            break;
        }
    }
    Ok(result)
}

impl DatabaseDriver for ClickHouse {
    fn connect(&self) -> Result<(), String> {
        let probe = self.execute("SELECT currentDatabase()", 1)?;
        if probe
            .rows
            .first()
            .and_then(|row| row.first())
            .and_then(Value::as_str)
            != Some(self.0.database.as_str())
        {
            return Err("ClickHouse 未能确认目标数据库，请检查地址和数据库名称".into());
        }
        Ok(())
    }

    fn execute(&self, sql: &str, limit: usize) -> Result<QueryResult, String> {
        let config = &self.0;
        let host = if config.host.contains(':') {
            format!("[{}]", config.host)
        } else {
            config.host.clone()
        };
        let scheme = if config.tls { "https" } else { "http" };
        let url = format!("{scheme}://{host}:{}/", config.port);
        let client = Client::builder()
            .redirect(Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|_| "无法初始化 ClickHouse HTTP 客户端")?;
        let user = if config.user.is_empty() {
            "default"
        } else {
            &config.user
        };
        let response = client
            .post(url)
            .basic_auth(user, Some(&config.password))
            .query(&[
                ("database", config.database.as_str()),
                ("default_format", "JSONCompact"),
                ("wait_end_of_query", "1"),
                ("max_result_rows", &(limit + 1).to_string()),
                ("result_overflow_mode", "break"),
                ("max_execution_time", "15"),
            ])
            .body(sql.to_owned())
            .send()
            .map_err(|_| "ClickHouse 请求失败，请检查 HTTP(S) 地址和 TLS，重试前请核实写入结果")?;
        let status = response.status();
        let affected = response
            .headers()
            .get("X-ClickHouse-Summary")
            .and_then(|v| serde_json::from_slice::<Value>(v.as_bytes()).ok())
            .and_then(|v| v["written_rows"].as_str()?.parse::<u64>().ok())
            .unwrap_or_default();
        let max = RESULT_BUDGET * 2;
        let mut buf = Vec::new();
        response
            .take((max + 1) as u64)
            .read_to_end(&mut buf)
            .map_err(|_| "ClickHouse 读取结果失败，请核实执行结果")?;
        if !status.is_success() {
            if matches!(status.as_u16(), 401 | 403) {
                return Err("ClickHouse 身份验证失败或权限不足".into());
            }
            let reason = String::from_utf8_lossy(&buf);
            let message = reason
                .lines()
                .next()
                .unwrap_or_default()
                .chars()
                .take(500)
                .collect::<String>();
            return Err(format!("ClickHouse {status} {message}"));
        }
        if buf.len() > max {
            return Err("ClickHouse 响应过大，请缩小查询范围".into());
        }
        parse(&buf, limit, affected)
    }

    fn schema(&self) -> Result<Vec<DbObject>, String> {
        let result = self.execute(
            "SELECT c.table, t.engine, c.name, c.type, c.is_in_primary_key,
                if(c.position=1, t.create_table_query, '')
            FROM system.columns AS c INNER JOIN system.tables AS t ON t.database=c.database AND t.name=c.table
            WHERE c.database=currentDatabase() ORDER BY c.table, c.position",
            20_000,
        )?;
        if result.truncated {
            return Err("ClickHouse 对象过多，请直接查询 system.columns".into());
        }
        let mut objects = Vec::<DbObject>::new();
        for row in result.rows {
            let (name, engine, column, data_type, pk, ddl): (
                String,
                String,
                String,
                String,
                u8,
                String,
            ) = serde_json::from_value(Value::Array(row))
                .map_err(|_| "无法解析 ClickHouse 列信息")?;
            if objects.last().is_none_or(|o| o.name != name) {
                objects.push(DbObject {
                    name,
                    kind: if engine.ends_with("View") {
                        "view"
                    } else {
                        "table"
                    }
                    .into(),
                    columns: vec![],
                    ddl,
                })
            }
            objects.last_mut().unwrap().columns.push(Column {
                name: column,
                nullable: data_type.contains("Nullable("),
                data_type,
                pk: pk != 0,
            });
        }
        Ok(objects)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compact_handles_duplicate_headers_and_large_integers() {
        let r=parse(br#"{"meta":[{"name":"a"},{"name":"a"}],"data":[["9223372036854775807",[1,2]],["2",null]]}"#,1,0).unwrap();
        assert_eq!(r.columns, ["a", "a"]);
        assert_eq!(r.rows[0][0], "9223372036854775807");
        assert_eq!(r.rows[0][1], "[1,2]");
        assert!(r.truncated);
        assert_eq!(parse(b"", 2, 7).unwrap().affected, 7);
        assert!(parse(b"unexpected", 2, 0).is_err())
    }
}

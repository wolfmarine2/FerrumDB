//! One RESP2 command per connection. Use JSON arrays to preserve spaces and empty arguments.
use super::{DatabaseDriver, Remote};
use crate::{DbObject, QueryResult};
use ::redis::{
    Client, Connection, ConnectionAddr, ConnectionInfo, RedisConnectionInfo, RedisError,
    Value as Resp, cmd, pipe,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

pub struct Redis(pub Remote);
const TIMEOUT: Duration = Duration::from_secs(5);

fn error(e: RedisError) -> String {
    if e.is_timeout() {
        "Redis 请求超时，请核实执行结果后再重试".into()
    } else {
        format!("Redis 命令失败（{}）", e.code().unwrap_or(e.category()))
    }
}

fn connect(remote: &Remote) -> Result<Connection, String> {
    let db = remote
        .database
        .parse::<u32>()
        .map_err(|_| "Redis 数据库必须为非负整数")?;
    let addr = if remote.tls {
        ConnectionAddr::TcpTls {
            host: remote.host.clone(),
            port: remote.port,
            insecure: false,
            tls_params: None,
        }
    } else {
        ConnectionAddr::Tcp(remote.host.clone(), remote.port)
    };
    let info = ConnectionInfo {
        addr,
        redis: RedisConnectionInfo {
            db: db.into(),
            username: (!remote.user.is_empty()).then(|| remote.user.clone()),
            password: (!remote.password.is_empty() || !remote.user.is_empty())
                .then(|| remote.password.clone()),
            ..Default::default()
        },
    };
    let conn = Client::open(info)
        .and_then(|client| client.get_connection_with_timeout(TIMEOUT))
        .map_err(|_| "无法连接 Redis，请检查地址、数据库编号、凭据及 TLS 设置")?;
    conn.set_read_timeout(Some(TIMEOUT)).map_err(error)?;
    conn.set_write_timeout(Some(TIMEOUT)).map_err(error)?;
    Ok(conn)
}

fn preview(kind: &str, name: &str) -> String {
    match kind {
        "string" => json!(["GETRANGE", name, "0", "4095"]),
        "hash" => json!(["HSCAN", name, "0", "COUNT", "100"]),
        "set" => json!(["SSCAN", name, "0", "COUNT", "100"]),
        "list" => json!(["LRANGE", name, "0", "99"]),
        "zset" => json!(["ZRANGE", name, "0", "99", "WITHSCORES"]),
        "stream" => json!(["XRANGE", name, "-", "+", "COUNT", "100"]),
        _ => json!(["TYPE", name]),
    }
    .to_string()
}

fn command(input: &str) -> Result<Vec<String>, String> {
    let mut args: Vec<String> = if input.trim_start().starts_with('[') {
        serde_json::from_str(input).map_err(|_| r#"请输入字符串数组，例如 ["GET","my key"]"#)?
    } else {
        input.split_whitespace().map(str::to_owned).collect()
    };
    let name = args.first_mut().ok_or("请输入 Redis 命令")?;
    name.make_ascii_uppercase();
    // Exclude blocking, administrative, scripting and subscription commands.
    match name.as_str() {
        "SCAN" | "HSCAN" | "SSCAN" | "ZSCAN" => {
            let start = if name == "SCAN" { 2 } else { 3 };
            for pair in args.iter().skip(start).collect::<Vec<_>>().chunks(2) {
                if pair[0].eq_ignore_ascii_case("COUNT")
                    && !pair
                        .get(1)
                        .and_then(|s| s.parse::<u32>().ok())
                        .is_some_and(|n| (1..=5000).contains(&n))
                {
                    return Err("SCAN 的 COUNT 须在 1 至 5000 之间".into());
                }
            }
        }
        "PING" | "DBSIZE" | "TYPE" | "EXISTS" | "TTL" | "PTTL" | "GET" | "GETRANGE" | "MGET"
        | "STRLEN" | "HGET" | "HGETALL" | "HMGET" | "HLEN" | "HEXISTS" | "LRANGE" | "LLEN"
        | "LINDEX" | "SCARD" | "SISMEMBER" | "SMEMBERS" | "ZRANGE" | "ZREVRANGE" | "ZCARD"
        | "ZSCORE" | "XRANGE" | "XLEN" | "SET" | "SETEX" | "SETNX" | "MSET" | "INCR" | "DECR"
        | "INCRBY" | "DECRBY" | "DEL" | "UNLINK" | "EXPIRE" | "PERSIST" | "HSET" | "HDEL"
        | "LPUSH" | "RPUSH" | "LPOP" | "RPOP" | "LSET" | "SADD" | "SREM" | "ZADD" | "ZREM"
        | "XADD" | "XDEL" => {}
        _ => return Err("不支持此 Redis 命令，请使用常规读写命令或 SCAN".into()),
    }
    Ok(args)
}

fn cell(value: Resp) -> Value {
    match value {
        Resp::Nil => Value::Null,
        Resp::Okay => json!("OK"),
        Resp::Int(n) if n.unsigned_abs() >= 1 << 53 => json!(n.to_string()),
        Resp::Int(n) => json!(n),
        Resp::SimpleString(s) => Value::String(s),
        Resp::BulkString(bytes) => match String::from_utf8(bytes) {
            Ok(s) => Value::String(s),
            Err(e) => Value::String(format!(
                "0x{}",
                e.as_bytes()
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>()
            )),
        },
        Resp::Array(values) => Value::Array(values.into_iter().map(cell).collect()),
        other => Value::String(format!("{other:?}")),
    }
}

fn result(args: &[String], reply: Resp, limit: usize) -> QueryResult {
    let name = args[0].as_str();
    let mut out = QueryResult {
        columns: vec!["value".into()],
        rows: Vec::new(),
        truncated: false,
        affected: 0,
    };
    let mut values = match reply {
        Resp::Array(values) => values,
        value => vec![value],
    };
    let mut cursor = None;
    if matches!(name, "SCAN" | "HSCAN" | "SSCAN" | "ZSCAN")
        && let Some(Resp::Array(entries)) = values.pop()
    {
        cursor = values.pop().map(cell);
        values = entries;
        out.columns.insert(0, "cursor".into());
    }
    let pair = match name {
        "HSCAN" | "HGETALL" => Some(["field", "value"]),
        "ZSCAN" => Some(["member", "score"]),
        "ZRANGE" | "ZREVRANGE"
            if args
                .iter()
                .skip(4)
                .any(|arg| arg.eq_ignore_ascii_case("WITHSCORES")) =>
        {
            Some(["member", "score"])
        }
        _ => None,
    };
    if let Some([first, second]) = pair {
        out.columns.pop();
        out.columns.extend([first.into(), second.into()]);
    }
    // Preserve the next cursor even on a scan page without matching keys.
    if values.is_empty() && cursor.is_some() {
        values.push(Resp::Nil);
    }
    let mut values = values.into_iter();
    let mut budget = 8 * 1024 * 1024;
    while let Some(value) = values.next() {
        if out.rows.len() == limit {
            out.truncated = true;
            break;
        }
        let mut row = Vec::with_capacity(out.columns.len());
        row.extend(cursor.clone());
        row.push(cell(value));
        if pair.is_some() {
            row.push(cell(values.next().unwrap_or(Resp::Nil)));
        }
        for value in &mut row {
            if value.is_array() {
                *value = Value::String(value.to_string());
            }
        }
        let size: usize = row
            .iter()
            .map(|c| size_of::<Value>() + c.as_str().map_or(0, str::len))
            .sum();
        if size > budget {
            out.truncated = true;
            break;
        }
        budget -= size;
        out.rows.push(row);
    }
    out
}

impl DatabaseDriver for Redis {
    fn connect(&self) -> Result<(), String> {
        self.execute("PING", 1).map(drop)
    }

    fn schema(&self) -> Result<Vec<DbObject>, String> {
        let mut conn = connect(&self.0)?;
        let mut keys = BTreeSet::new();
        let mut cursor = 0_u64;
        let start = Instant::now();
        // SCAN COUNT is a hint. Limit both visited pages and retained UTF-8 key names.
        for _ in 0..10 {
            let (next, page): (u64, Vec<Vec<u8>>) = cmd("SCAN")
                .arg(cursor)
                .arg("COUNT")
                .arg(100)
                .query(&mut conn)
                .map_err(error)?;
            keys.extend(
                page.into_iter()
                    .filter(|b| b.len() <= 4096)
                    .filter_map(|b| String::from_utf8(b).ok())
                    .take(500 - keys.len()),
            );
            cursor = next;
            if cursor == 0 || keys.len() == 500 || start.elapsed() > TIMEOUT {
                break;
            }
        }
        if keys.is_empty() {
            return Ok(vec![]);
        }
        let mut types = pipe();
        for key in &keys {
            types.cmd("TYPE").arg(key);
        }
        let kinds: Vec<String> = types.query(&mut conn).map_err(error)?;
        Ok(keys
            .into_iter()
            .zip(kinds)
            .filter(|(_, kind)| kind != "none")
            .map(|(name, kind)| DbObject {
                ddl: preview(&kind, &name),
                name,
                kind: "key".into(),
                columns: vec![],
            })
            .collect())
    }

    fn execute(&self, sql: &str, limit: usize) -> Result<QueryResult, String> {
        let args = command(sql)?;
        let reply = cmd(&args[0])
            .arg(&args[1..])
            .query(&mut connect(&self.0)?)
            .map_err(error)?;
        Ok(result(&args, reply, limit))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_supported_command() {
        assert_eq!(
            command(r#"["set","my key",""]"#).unwrap(),
            ["SET", "my key", ""]
        );
        assert_eq!(command("get key").unwrap(), ["GET", "key"]);
        for cmd in [
            "[]",
            "KEYS *",
            "BLPOP x 0",
            "MONITOR",
            "CONFIG GET *",
            "SCAN 0 COUNT 90000",
        ] {
            assert!(command(cmd).is_err());
        }
    }

    #[test]
    fn cursor_pairs_and_safe_values() {
        let key = "x\" y";
        let args = command(&preview("hash", key)).unwrap();
        assert_eq!(args[1], key);
        let reply = Resp::Array(vec![
            Resp::Int(7),
            Resp::Array(vec![
                Resp::SimpleString("abc".into()),
                Resp::BulkString(vec![0xff]),
                Resp::Nil,
                Resp::Nil,
            ]),
        ]);
        let out = result(&args, reply, 1);
        assert_eq!(out.columns, ["cursor", "field", "value"]);
        assert_eq!(json!(out.rows), json!([[7, "abc", "0xff"]]));
        assert!(out.truncated);
        assert_eq!(cell(Resp::Int(i64::MAX)), json!(i64::MAX.to_string()));
    }
}

//! The catalog owns immutable connection profiles. A transaction exclusively
//! owns a live connection; it must never fall back to a new autocommit session.
mod clickhouse;
mod dameng;
mod metadata;
mod mongo;
mod mssql;
mod mysql;
mod oracle;
mod pg;
mod redis;
pub(crate) mod sqlite;

use crate::{DbObject, QueryResult};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, sync::Arc};

pub trait DatabaseDriver: Send + Sync {
    /// Establish a verified connection before publishing a profile.
    fn connect(&self) -> Result<(), String> {
        self.schema().map(drop)
    }
    fn schema(&self) -> Result<Vec<DbObject>, String>;
    fn execute(&self, statement: &str, limit: usize) -> Result<QueryResult, String>;
    fn begin(&self) -> Result<Box<dyn Transaction>, String> {
        Err("此驱动不支持工作台手动事务".into())
    }
    fn update_cell(&self, _edit: Edit) -> Result<(), String> {
        Err("此驱动不支持直接编辑单元格，请使用查询编辑器".into())
    }
}

pub trait Transaction: Send {
    fn execute(&mut self, statement: &str, limit: usize) -> Result<QueryResult, String>;
    fn finish(self: Box<Self>, commit: bool) -> Result<(), String>;
}

#[derive(Deserialize)]
pub struct Edit {
    pub table: String,
    pub column: String,
    pub key: BTreeMap<String, Value>,
    pub original: Value,
    pub value: Value,
}

#[derive(Clone)]
pub struct Remote {
    pub engine: Engine,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub database: String,
    pub auth_source: Option<String>,
    pub tls: bool,
}

impl Remote {
    pub fn open(self) -> Result<Arc<dyn DatabaseDriver>, String> {
        let host = &self.host;
        let valid_host = host.parse::<std::net::IpAddr>().is_ok()
            || (!host.is_empty()
                && host.len() <= 253
                && host.split('.').all(|label| {
                    !label.is_empty()
                        && label.len() <= 63
                        && label
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
                }));
        if !valid_host
            || self.port == 0
            || self.database.trim().is_empty()
            || [
                self.user.as_str(),
                self.database.as_str(),
                self.password.as_str(),
                self.auth_source.as_deref().unwrap_or_default(),
            ]
            .iter()
            .any(|s| s.contains('\0') || s.len() > 4096)
            || (self.user.is_empty()
                && !matches!(
                    self.engine,
                    Engine::Redis | Engine::MongoDB | Engine::ClickHouse
                ))
        {
            return Err("无效的主机、端口、数据库或用户信息".into());
        }
        if !self.tls && !matches!(host.as_str(), "localhost" | "127.0.0.1" | "::1") {
            return Err("仅本机连接允许关闭 TLS".into());
        }
        let driver: Arc<dyn DatabaseDriver> = match self.engine {
            Engine::SQLite => return Err("SQLite 使用本地文件".into()),
            Engine::PostgreSQL | Engine::OpenGauss | Engine::KingbaseES => Arc::new(pg::Pg(self)),
            Engine::MySQL | Engine::MariaDB | Engine::TiDB | Engine::OceanBase => {
                Arc::new(mysql::Mysql(self))
            }
            Engine::SqlServer => Arc::new(mssql::Mssql(self)),
            Engine::Oracle => Arc::new(oracle::Oracle(self)),
            Engine::Dameng => Arc::new(dameng::Dameng(self)),
            Engine::Redis => Arc::new(redis::Redis(self)),
            Engine::MongoDB => Arc::new(mongo::Mongo(self)),
            Engine::ClickHouse => Arc::new(clickhouse::ClickHouse(self)),
        };
        driver.connect()?;
        Ok(driver)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Engine {
    SQLite,
    PostgreSQL,
    MySQL,
    MariaDB,
    #[serde(rename = "SQL Server")]
    SqlServer,
    Oracle,
    Redis,
    MongoDB,
    ClickHouse,
    TiDB,
    OceanBase,
    #[serde(rename = "openGauss")]
    OpenGauss,
    KingbaseES,
    Dameng,
}

#[derive(Serialize)]
pub struct Profile {
    pub driver: Engine,
    pub dialect: &'static str,
    pub port: u16,
    pub database: &'static str,
    pub transactions: bool,
    pub edit: bool,
    pub note: &'static str,
}

const fn profile(
    driver: Engine,
    dialect: &'static str,
    port: u16,
    database: &'static str,
    transactions: bool,
    edit: bool,
    note: &'static str,
) -> Profile {
    Profile {
        driver,
        dialect,
        port,
        database,
        transactions,
        edit,
        note,
    }
}

pub const PROFILES: &[Profile] = &[
    profile(Engine::SQLite, "sqlite", 0, "", true, true, "本地文件"),
    profile(
        Engine::PostgreSQL,
        "postgresql",
        5432,
        "postgres",
        true,
        true,
        "当前模式",
    ),
    profile(
        Engine::MySQL,
        "mysql",
        3306,
        "",
        true,
        true,
        "建议使用 InnoDB，非事务表的写入无法回滚",
    ),
    profile(
        Engine::MariaDB,
        "mysql",
        3306,
        "",
        true,
        true,
        "建议使用 InnoDB，非事务表的写入无法回滚",
    ),
    profile(
        Engine::SqlServer,
        "tsql",
        1433,
        "master",
        true,
        false,
        "SQL Server 身份验证，默认架构",
    ),
    profile(
        Engine::Oracle,
        "oracle",
        1521,
        "FREEPDB1",
        true,
        false,
        "数据库填服务名，服务端需安装 Oracle Instant Client 19+",
    ),
    profile(
        Engine::Redis,
        "redis",
        6379,
        "0",
        false,
        false,
        "数据库填序号，使用 JSON 数组执行命令",
    ),
    profile(
        Engine::MongoDB,
        "mongodb",
        27017,
        "test",
        false,
        false,
        "使用 MongoDB JSON 命令",
    ),
    profile(
        Engine::ClickHouse,
        "clickhouse",
        8443,
        "default",
        false,
        false,
        "HTTPS 端口通常为 8443，本机 HTTP 通常为 8123",
    ),
    profile(
        Engine::TiDB,
        "mysql",
        4000,
        "test",
        true,
        false,
        "MySQL 协议兼容模式",
    ),
    profile(
        Engine::OceanBase,
        "mysql",
        2881,
        "",
        true,
        false,
        "限 MySQL 模式租户，用户通常为 用户名@租户名",
    ),
    profile(
        Engine::OpenGauss,
        "postgresql",
        5432,
        "postgres",
        true,
        false,
        "PostgreSQL 兼容模式，需兼容的鉴权与系统目录",
    ),
    profile(
        Engine::KingbaseES,
        "postgresql",
        54321,
        "test",
        true,
        false,
        "PostgreSQL 兼容模式，需兼容的鉴权与系统目录",
    ),
    profile(
        Engine::Dameng,
        "oracle",
        5236,
        "",
        false,
        false,
        "达梦 DM8 实验支持，填写模式名",
    ),
];

impl Engine {
    pub fn profile(self) -> &'static Profile {
        PROFILES
            .iter()
            .find(|p| p.driver == self)
            .expect("registered database engine")
    }
}

pub const RESULT_BUDGET: usize = 8 * 1024 * 1024;
impl QueryResult {
    pub fn new(columns: Vec<String>) -> Self {
        Self {
            columns,
            rows: vec![],
            affected: 0,
            truncated: false,
        }
    }

    pub fn push(&mut self, row: Vec<Value>, limit: usize, budget: &mut usize) -> bool {
        let cost = row
            .iter()
            .map(|v| {
                size_of::<Value>()
                    + match v {
                        Value::String(s) => s.len(),
                        Value::Array(_) | Value::Object(_) => v.to_string().len(),
                        _ => 0,
                    }
            })
            .sum::<usize>();
        if self.truncated || self.rows.len() >= limit || cost > *budget {
            self.truncated = true;
            return false;
        }
        *budget -= cost;
        self.rows.push(row);
        true
    }
}

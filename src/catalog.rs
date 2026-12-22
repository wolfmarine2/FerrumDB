use crate::{
    auth::Auth,
    drivers::{DatabaseDriver, Engine, Remote, sqlite},
    transactions::Transactions,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::PathBuf,
    sync::{Arc, RwLock},
};
use uuid::Uuid;

pub const DEMO: &str = "store_demo.db";

#[derive(Clone)]
pub struct Catalog {
    dir: PathBuf,
    // Remote credentials are scoped to this server process.
    remote: Arc<RwLock<BTreeMap<String, Database>>>,
    pub transactions: Transactions,
    pub auth: Auth,
}

#[derive(Serialize)]
pub struct Connection {
    pub name: String,
    #[serde(skip)]
    pub key: String,
    driver: Engine,
}

#[derive(Deserialize)]
pub struct Connect {
    name: String,
    driver: Engine,
    #[serde(default)]
    host: String,
    #[serde(default)]
    port: u16,
    #[serde(default)]
    database: String,
    #[serde(default)]
    user: String,
    #[serde(default)]
    password: String,
    auth_source: Option<String>,
    tls: Option<bool>,
}

#[derive(Clone)]
pub struct Database {
    pub key: String,
    pub engine: Engine,
    pub driver: Arc<dyn DatabaseDriver>,
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || "_.-".contains(c))
}

fn sqlite_name(name: &str) -> bool {
    valid_name(name)
        && name.rsplit_once('.').is_some_and(|(_, ext)| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "db" | "sqlite" | "sqlite3"
            )
        })
}

impl Catalog {
    pub fn new(dir: PathBuf, initial_password: Option<&str>) -> Result<Self, String> {
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let transactions = Transactions::default();
        let auth = Auth::open(&dir, initial_password, transactions.clone())?;
        let catalog = Self {
            auth,
            dir,
            remote: Default::default(),
            transactions,
        };
        if !catalog
            .dir
            .join(DEMO)
            .try_exists()
            .map_err(|e| e.to_string())?
        {
            catalog.create(DEMO, None)?;
        }
        Ok(catalog)
    }

    pub fn list(&self) -> Result<Vec<Connection>, String> {
        let mut result = vec![];
        for entry in fs::read_dir(&self.dir).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if sqlite_name(&name) && entry.file_type().is_ok_and(|t| t.is_file()) {
                result.push(Connection {
                    key: name.clone(),
                    name,
                    driver: Engine::SQLite,
                });
            }
        }
        result.sort_by(|a, b| (a.name != DEMO, &a.name).cmp(&(b.name != DEMO, &b.name)));
        for (name, db) in self.remote.read().unwrap().iter() {
            result.push(Connection {
                key: db.key.clone(),
                name: name.clone(),
                driver: db.engine,
            });
        }
        Ok(result)
    }

    pub fn resolve(&self, name: &str) -> Result<Database, String> {
        if sqlite_name(name) {
            let path = self.dir.join(name);
            if path.symlink_metadata().is_ok_and(|m| m.is_file()) {
                return Ok(Database {
                    key: name.to_owned(),
                    engine: Engine::SQLite,
                    driver: Arc::new(sqlite::Sqlite(path)),
                });
            }
        } else if let Some(config) = self.remote.read().unwrap().get(name) {
            return Ok(config.clone());
        }
        Err("找不到该连接，请刷新数据库导航".into())
    }

    pub fn connect(&self, input: Connect) -> Result<Connection, String> {
        let Connect {
            name,
            driver,
            host,
            port,
            database,
            user,
            password,
            auth_source,
            tls,
        } = input;
        if driver == Engine::SQLite {
            return self.create(&name, None);
        }
        if !valid_name(&name) || sqlite_name(&name) {
            return Err(
                "连接名仅支持文字、数字、点、下划线和短横线，不能使用 SQLite 文件扩展名".into(),
            );
        }
        if self.remote.read().unwrap().contains_key(&name) {
            return Err("该连接名已存在".into());
        }
        let remote = Remote {
            engine: driver,
            host,
            port,
            database,
            user,
            password,
            auth_source,
            tls: tls.unwrap_or(true),
        };
        // A reused display name must not inherit the previous server's grants.
        let key = format!("remote:{}", Uuid::new_v4());
        let db = Database {
            key: key.clone(),
            engine: driver,
            driver: remote.open()?,
        };
        let mut profiles = self.remote.write().unwrap();
        if profiles.contains_key(&name) {
            return Err("该连接名已存在".into());
        }
        profiles.insert(name.clone(), db);
        Ok(Connection { name, driver, key })
    }

    pub fn begin(&self, owner: Uuid, name: &str, db: &Database) -> Result<String, String> {
        let session = db.driver.begin()?;
        // A concurrent disconnect/reconnect must not rebind an old session.
        let profiles = self.remote.read().unwrap();
        if db.engine != Engine::SQLite
            && !profiles
                .get(name)
                .is_some_and(|p| Arc::ptr_eq(&p.driver, &db.driver))
        {
            return Err("连接已变化，请重新开始事务".into());
        }
        self.auth.register_transaction(owner, name, db, session)
    }

    pub fn disconnect(&self, name: &str) -> Result<(), String> {
        let mut profiles = self.remote.write().unwrap();
        if self.transactions.active(name) {
            return Err("此连接仍有活动事务，请先提交或回滚".into());
        }
        profiles.remove(name).ok_or("未找到远程连接")?;
        Ok(())
    }

    // Build in the same directory, then publish atomically without replacing any user file.
    pub fn create(&self, name: &str, bytes: Option<&[u8]>) -> Result<Connection, String> {
        if !sqlite_name(name) {
            return Err("请使用有效的 .db、.sqlite 或 .sqlite3 文件名，不含空格或路径".into());
        }
        let mut tmp = tempfile::NamedTempFile::new_in(&self.dir).map_err(|e| e.to_string())?;
        if let Some(data) = bytes {
            if !data.starts_with(b"SQLite format 3\0") {
                return Err("请选择有效的 SQLite 数据库文件".into());
            }
            tmp.write_all(data).map_err(|e| e.to_string())?;
            sqlite::schema(tmp.path())?;
        } else {
            let mut db = rusqlite::Connection::open(tmp.path()).map_err(|e| e.to_string())?;
            let tx = db.transaction().map_err(|e| e.to_string())?;
            tx.execute_batch(if name == DEMO {
                include_str!("../examples/store.sql")
            } else {
                "PRAGMA user_version=0;"
            })
            .map_err(|e| e.to_string())?;
            tx.commit().map_err(|e| e.to_string())?;
        }
        tmp.persist_noclobber(self.dir.join(name))
            .map_err(|e| match e.error.kind() {
                std::io::ErrorKind::AlreadyExists => "同名数据库已存在".to_owned(),
                _ => e.error.to_string(),
            })?;
        Ok(Connection {
            key: name.to_owned(),
            name: name.to_owned(),
            driver: Engine::SQLite,
        })
    }
}

//! Opaque handles are scoped to one login session and connection. No registry lock is
//! held while running queries, waiting for a server, or dropping a session.
use crate::{
    QueryResult,
    drivers::{Engine, Transaction},
};
use sqlparser::{
    ast::Statement,
    dialect::{
        Dialect, GenericDialect, MsSqlDialect, MySqlDialect, PostgreSqlDialect, SQLiteDialect,
    },
    parser::Parser,
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::Instant;
use uuid::Uuid;

const IDLE: Duration = Duration::from_secs(120);
const MAX_SESSIONS: usize = 16;

pub enum TxError {
    Closed(String),
    Busy,
    WrongConnection,
    WrongOwner,
}

struct Session {
    owner: Uuid,
    key: String,
    name: String,
    engine: Engine,
    touched: Instant,
    // None indicates that a worker exclusively owns the session.
    tx: Option<Box<dyn Transaction>>,
}

#[derive(Clone, Default)]
pub struct Transactions(Arc<Mutex<HashMap<String, Session>>>);

// Unless a successful statement returns the connection, remove its busy
// entry even if the worker unwinds while executing a third-party driver.
struct Reservation<'a> {
    owner: &'a Transactions,
    id: &'a str,
    engine: Engine,
    returned: bool,
}

impl Reservation<'_> {
    fn restore(mut self, tx: Box<dyn Transaction>) -> Result<(), TxError> {
        let mut map = self.owner.0.lock().unwrap();
        let session = map
            .get_mut(self.id)
            .ok_or_else(|| TxError::Closed("事务权限已收回，已关闭该事务".into()))?;
        session.touched = Instant::now();
        session.tx = Some(tx);
        self.returned = true;
        Ok(())
    }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        if !self.returned {
            self.owner.0.lock().unwrap().remove(self.id);
        }
    }
}

impl Transactions {
    // In-flight statements own their connection. Removing their slot prevents
    // restore (and therefore commit) when the worker returns.
    pub fn revoke(&self, allowed: impl Fn(Uuid, &str) -> bool) -> Vec<Box<dyn Transaction>> {
        self.0
            .lock()
            .unwrap()
            .extract_if(|_, session| !allowed(session.owner, &session.key))
            .filter_map(|(_, session)| session.tx)
            .collect()
    }

    pub fn register(
        &self,
        owner: Uuid,
        key: &str,
        name: &str,
        engine: Engine,
        tx: Box<dyn Transaction>,
    ) -> Result<String, String> {
        let mut sessions = self.0.lock().unwrap();
        if sessions.len() >= MAX_SESSIONS {
            return Err("活动事务已达到上限，请先提交或回滚".into());
        }
        let id = Uuid::new_v4().to_string();
        sessions.insert(
            id.clone(),
            Session {
                owner,
                key: key.into(),
                name: name.into(),
                engine,
                touched: Instant::now(),
                tx: Some(tx),
            },
        );
        let weak = Arc::downgrade(&self.0);
        let handle = id.clone();
        tokio::spawn(async move {
            let mut delay = IDLE;
            loop {
                tokio::time::sleep(delay).await;
                let Some(registry) = weak.upgrade() else {
                    break;
                };
                let expired = {
                    let mut map = registry.lock().unwrap();
                    let Some(s) = map.get(&handle) else { break };
                    delay = if s.tx.is_none() {
                        Duration::from_secs(2)
                    } else {
                        IDLE.saturating_sub(s.touched.elapsed())
                    };
                    if delay.is_zero() {
                        map.remove(&handle)
                    } else {
                        None
                    }
                };
                if let Some(session) = expired {
                    tokio::task::spawn_blocking(move || drop(session));
                    break;
                }
            }
        });
        Ok(id)
    }

    pub fn active(&self, name: &str) -> bool {
        self.0.lock().unwrap().values().any(|s| s.name == name)
    }

    fn take<'a>(
        &'a self,
        owner: Uuid,
        name: &str,
        id: &'a str,
    ) -> Result<(Reservation<'a>, Box<dyn Transaction>), TxError> {
        let mut map = self.0.lock().unwrap();
        let expired = || TxError::Closed("事务不存在、已关闭或已超时，请核对结果".into());
        let session = map.get_mut(id).ok_or_else(expired)?;
        if session.owner != owner {
            return Err(TxError::WrongOwner);
        }
        if session.name != name {
            return Err(TxError::WrongConnection);
        }
        let tx = session.tx.take().ok_or(TxError::Busy)?;
        if session.touched.elapsed() >= IDLE {
            map.remove(id);
            drop(map);
            drop(tx);
            return Err(expired());
        }
        Ok((
            Reservation {
                owner: self,
                id,
                engine: session.engine,
                returned: false,
            },
            tx,
        ))
    }

    pub fn execute(
        &self,
        owner: Uuid,
        name: &str,
        id: &str,
        sql: &str,
        limit: usize,
    ) -> Result<QueryResult, TxError> {
        let (slot, mut tx) = self.take(owner, name, id)?;
        match check_dml(slot.engine, sql).and_then(|()| tx.execute(sql, limit)) {
            Ok(result) => {
                slot.restore(tx)?;
                Ok(result)
            }
            Err(message) => {
                let rollback = tx.finish(false);
                let status = if rollback.is_err() {
                    "事务已关闭，请核实回滚结果"
                } else if matches!(slot.engine, Engine::MySQL | Engine::MariaDB) {
                    "事务已回滚，非事务表的写入无法回滚"
                } else {
                    "事务已回滚"
                };
                Err(TxError::Closed(format!("{status}。{message}")))
            }
        }
    }

    pub fn finish(&self, owner: Uuid, name: &str, id: &str, commit: bool) -> Result<(), TxError> {
        let (_slot, tx) = self.take(owner, name, id)?;
        let result = tx.finish(commit);
        result.map_err(|e| TxError::Closed(format!("事务已关闭，请核实执行结果。{e}")))
    }
}

// Keep transaction boundaries under the session owner's control. In particular,
// DDL may implicitly commit pending changes in Oracle and MySQL.
fn check_dml(engine: Engine, sql: &str) -> Result<(), String> {
    let dialect: &dyn Dialect = match engine.profile().dialect {
        "mysql" => &MySqlDialect {},
        "postgresql" => &PostgreSqlDialect {},
        "sqlite" => &SQLiteDialect {},
        "tsql" => &MsSqlDialect {},
        _ => &GenericDialect {},
    };
    let allowed = Parser::parse_sql(dialect, sql).is_ok_and(|stmts| {
        matches!(
            stmts.as_slice(),
            [Statement::Query(_)
                | Statement::Insert(_)
                | Statement::Delete(_)
                | Statement::Update { .. }]
        )
    });
    if !allowed || sql.contains("/*!") || sql.contains("/*M!") {
        return Err("手动事务限单条 SELECT、INSERT、UPDATE 或 DELETE，请用工具栏提交或回滚".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drivers::{DatabaseDriver, sqlite::Sqlite};

    #[tokio::test]
    async fn revoked_worker_cannot_restore_its_transaction() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("test.db");
        let check = rusqlite::Connection::open(&file).unwrap();
        check.execute_batch("CREATE TABLE t(i INT)").unwrap();
        let sessions = Transactions::default();
        let owner = Uuid::new_v4();
        let id = sessions
            .register(
                owner,
                "test.db",
                "test.db",
                Engine::SQLite,
                Sqlite(file).begin().unwrap(),
            )
            .unwrap();
        let (slot, mut tx) = sessions.take(owner, "test.db", &id).ok().unwrap();
        tx.execute("INSERT INTO t VALUES (1)", 10).unwrap();
        drop(sessions.revoke(|token, _| token != owner));
        assert!(matches!(slot.restore(tx), Err(TxError::Closed(_))));
        assert!(!sessions.active("test.db"));
        let count: u32 = check
            .query_row("SELECT count(*) FROM t", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 0);
    }

    #[tokio::test(start_paused = true)]
    async fn idle_expiry_rolls_back_and_never_evicts_a_busy_worker() {
        let dir = tempfile::tempdir().unwrap();
        let db = Sqlite(dir.path().join("test.db"));
        rusqlite::Connection::open(&db.0)
            .unwrap()
            .execute_batch("CREATE TABLE items(i INT)")
            .unwrap();
        let sessions = Transactions::default();
        let owner = Uuid::new_v4();
        let id = sessions
            .register(owner, "db", "db", Engine::SQLite, db.begin().unwrap())
            .unwrap();
        let (slot, mut tx) = sessions.take(owner, "db", &id).ok().unwrap();
        tx.execute("INSERT INTO items VALUES (1)", 10).unwrap();
        assert!(matches!(
            sessions.finish(owner, "db", &id, true),
            Err(TxError::Busy)
        ));
        tokio::task::yield_now().await;
        tokio::time::advance(IDLE + Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
        assert!(sessions.active("db"));
        assert!(slot.restore(tx).is_ok());
        tokio::time::advance(IDLE + Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
        assert!(!sessions.active("db"));
        assert!(matches!(
            sessions.finish(owner, "db", &id, true),
            Err(TxError::Closed(_))
        ));
        db.execute("INSERT INTO items VALUES (2)", 10).unwrap();
        assert_eq!(
            db.execute("SELECT i FROM items", 10).unwrap().rows,
            vec![vec![serde_json::json!(2)]]
        );
    }
}

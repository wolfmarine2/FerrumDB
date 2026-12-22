//! Local account directory. Only salted password hashes and grants are persisted.
//! Login tokens, remote credentials and remote connection IDs are process-local.
use crate::{
    catalog::{Connection, Database},
    drivers::Transaction,
    transactions::Transactions,
};
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use rand_core::OsRng;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    fs::{self, File},
    path::{Path, PathBuf},
    sync::{Arc, RwLock, RwLockWriteGuard},
    time::{Duration, Instant},
};
use uuid::Uuid;

const ADMIN: u64 = 1;
const SESSION_TTL: Duration = Duration::from_secs(12 * 3600);
const BAD_LOGIN: &str = "账号或密码错误";

#[derive(Clone, Serialize)]
pub struct Principal {
    #[serde(skip)]
    pub token: Uuid,
    pub id: u64,
    pub username: String,
    pub admin: bool,
}

type Grants = BTreeSet<String>;
type Membership = BTreeSet<u64>;

// A remote connection is removed on disconnect/restart. Never restore its grants
// by display name when a different server is registered with that same name.
fn persistent<S: Serializer>(keys: &Grants, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(keys.iter().filter(|key| !key.starts_with("remote:")))
}

#[derive(Clone, Serialize, Deserialize)]
struct Account {
    id: u64,
    username: String,
    hash: String,
    groups: Membership,
    #[serde(serialize_with = "persistent")]
    connections: Grants,
}

#[derive(Clone, Serialize, Deserialize)]
struct Group {
    id: u64,
    name: String,
    #[serde(serialize_with = "persistent")]
    connections: Grants,
}

#[derive(Clone, Serialize, Deserialize, Default)]
struct Directory {
    last_id: u64,
    users: Vec<Account>,
    groups: Vec<Group>,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Change {
    CreateUser {
        username: String,
        password: String,
        #[serde(default)]
        groups: Membership,
        #[serde(default)]
        connections: Grants,
    },
    UpdateUser {
        id: u64,
        password: Option<String>,
        groups: Membership,
        connections: Grants,
    },
    DeleteUser {
        id: u64,
    },
    CreateGroup {
        name: String,
        #[serde(default)]
        connections: Grants,
    },
    UpdateGroup {
        id: u64,
        name: String,
        connections: Grants,
    },
    DeleteGroup {
        id: u64,
    },
}

fn hash(password: &str) -> Result<String, String> {
    if password.len() > 1024 || password.chars().count() < 8 || password.trim().is_empty() {
        return Err("密码至少 8 个字符，不能全为空白且不得超过 1024 字节".into());
    }
    Argon2::default()
        .hash_password(password.as_bytes(), &SaltString::generate(&mut OsRng))
        .map(|hash| hash.to_string())
        .map_err(|_| "密码处理失败".into())
}

fn matches_password(hash: &str, password: &str) -> bool {
    password.len() <= 1024
        && PasswordHash::new(hash).is_ok_and(|parsed| {
            Argon2::default()
                .verify_password(password.as_bytes(), &parsed)
                .is_ok()
        })
}

impl Directory {
    fn account(&self, id: u64) -> Option<&Account> {
        self.users.iter().find(|u| u.id == id)
    }

    fn allows(&self, account: &Account, key: &str) -> bool {
        account.id == ADMIN
            || account.connections.contains(key)
            || self
                .groups
                .iter()
                .any(|g| account.groups.contains(&g.id) && g.connections.contains(key))
    }

    fn snapshot(&self, connections: &[Connection]) -> Value {
        let names = |keys: &Grants| {
            connections
                .iter()
                .filter(|c| keys.contains(&c.key))
                .map(|c| &c.name)
                .collect::<Vec<_>>()
        };
        let users: Vec<_> = self
            .users
            .iter()
            .map(|u| {
                let effective: Vec<_> = connections
                    .iter()
                    .filter(|c| self.allows(u, &c.key))
                    .map(|c| &c.name)
                    .collect();
                json!({"id":u.id, "username":u.username, "admin":u.id==ADMIN,
                "groups":u.groups, "connections":names(&u.connections), "effective":effective})
            })
            .collect();
        let groups: Vec<_> = self
            .groups
            .iter()
            .map(|g| json!({"id":g.id,"name":g.name,"connections":names(&g.connections)}))
            .collect();
        json!({"users":users,"groups":groups,"connections":connections})
    }

    fn check_groups(&self, ids: &Membership) -> Result<(), String> {
        if ids
            .iter()
            .any(|id| !self.groups.iter().any(|g| g.id == *id))
        {
            return Err("分组不存在，请刷新后重试".into());
        }
        Ok(())
    }

    fn check_group_name(&self, name: &str, id: Option<u64>) -> Result<(), String> {
        if name.trim().is_empty()
            || name.trim() != name
            || name.chars().count() > 64
            || name.chars().any(char::is_control)
        {
            return Err("请输入 1 至 64 个字符的分组名，首尾不能有空白".into());
        }
        if self
            .groups
            .iter()
            .any(|g| Some(g.id) != id && g.name.eq_ignore_ascii_case(name))
        {
            return Err("分组名已存在".into());
        }
        Ok(())
    }

    // Return the account whose login sessions need to be invalidated, if any.
    fn apply(
        &mut self,
        change: Change,
        connections: &[Connection],
        new_hash: Option<String>,
    ) -> Result<Option<u64>, String> {
        let keys = |names: Grants| -> Result<Grants, String> {
            names
                .into_iter()
                .map(|name| {
                    connections
                        .iter()
                        .find(|c| c.name == name)
                        .map(|c| c.key.clone())
                        .ok_or_else(|| "连接不存在，请刷新后重试".into())
                })
                .collect()
        };
        match change {
            Change::CreateUser {
                username,
                groups,
                connections,
                ..
            } => {
                if username.is_empty()
                    || username.chars().count() > 64
                    || !username
                        .chars()
                        .all(|c| c.is_alphanumeric() || "._-".contains(c))
                {
                    return Err("账号限 1 至 64 个字符，可用文字、数字、点、下划线和短横线".into());
                }
                if self
                    .users
                    .iter()
                    .any(|u| u.username.eq_ignore_ascii_case(&username))
                {
                    return Err("账号已存在".into());
                }
                self.check_groups(&groups)?;
                self.last_id += 1;
                self.users.push(Account {
                    id: self.last_id,
                    username,
                    hash: new_hash.ok_or("缺少密码")?,
                    groups,
                    connections: keys(connections)?,
                });
            }
            Change::UpdateUser { id: ADMIN, .. } | Change::DeleteUser { id: ADMIN } => {
                return Err("不能修改或删除超级管理员，请使用个人修改密码功能".into());
            }
            Change::UpdateUser {
                id,
                groups,
                connections,
                ..
            } => {
                self.check_groups(&groups)?;
                let u = self
                    .users
                    .iter_mut()
                    .find(|u| u.id == id)
                    .ok_or("账号不存在")?;
                u.groups = groups;
                u.connections = keys(connections)?;
                if let Some(hash) = new_hash {
                    u.hash = hash;
                    return Ok(Some(id));
                }
            }
            Change::DeleteUser { id } => {
                let index = self
                    .users
                    .iter()
                    .position(|u| u.id == id)
                    .ok_or("账号不存在")?;
                self.users.remove(index);
                return Ok(Some(id));
            }
            Change::CreateGroup { name, connections } => {
                self.check_group_name(&name, None)?;
                self.last_id += 1;
                self.groups.push(Group {
                    id: self.last_id,
                    name,
                    connections: keys(connections)?,
                });
            }
            Change::UpdateGroup {
                id,
                name,
                connections,
            } => {
                self.check_group_name(&name, Some(id))?;
                let g = self
                    .groups
                    .iter_mut()
                    .find(|g| g.id == id)
                    .ok_or("分组不存在")?;
                g.name = name;
                g.connections = keys(connections)?;
            }
            Change::DeleteGroup { id } => {
                let index = self
                    .groups
                    .iter()
                    .position(|g| g.id == id)
                    .ok_or("分组不存在")?;
                self.groups.remove(index);
                for u in &mut self.users {
                    u.groups.remove(&id);
                }
            }
        }
        Ok(None)
    }
}

struct State {
    directory: Directory,
    sessions: HashMap<Uuid, (u64, Instant)>,
    failures: HashMap<u64, (Instant, u8)>,
    path: PathBuf,
    // Separate lock file stays stable across atomic replacements.
    _lock: File,
}

impl State {
    fn account(&self, token: Uuid) -> Option<&Account> {
        let &(id, expires) = self.sessions.get(&token)?;
        if Instant::now() >= expires {
            return None;
        }
        self.directory.account(id)
    }

    fn allowed(&self, token: Uuid, key: &str) -> bool {
        self.account(token)
            .is_some_and(|u| self.directory.allows(u, key))
    }

    fn identity(&self, token: Uuid) -> Option<Principal> {
        self.account(token).map(|u| Principal {
            token,
            id: u.id,
            username: u.username.clone(),
            admin: u.id == ADMIN,
        })
    }

    fn issue(&mut self, id: u64) -> Result<Value, String> {
        let now = Instant::now();
        self.sessions.retain(|_, (_, expires)| *expires > now);
        if self.sessions.len() >= 1024 {
            return Err("登录会话已满，请稍后再试".into());
        }
        let token = Uuid::new_v4();
        self.sessions.insert(token, (id, now + SESSION_TTL));
        Ok(json!({"token":token.to_string(),"user":self.identity(token)}))
    }

    fn save(&mut self, next: Directory, invalidate: Option<u64>) -> Result<(), String> {
        let write = || -> std::io::Result<()> {
            let mut tmp = tempfile::NamedTempFile::new_in(self.path.parent().unwrap())?;
            serde_json::to_writer(&mut tmp, &next)?;
            tmp.as_file().sync_all()?;
            tmp.persist(&self.path)?;
            Ok(())
        };
        write().map_err(|_| "保存账号和授权失败，请检查数据目录权限及可用空间".to_owned())?;
        self.directory = next;
        if let Some(id) = invalidate {
            self.sessions.retain(|_, (uid, _)| *uid != id);
            self.failures.remove(&id);
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct Auth {
    state: Arc<RwLock<State>>,
    transactions: Transactions,
}

impl Auth {
    pub fn open(
        dir: &Path,
        initial_password: Option<&str>,
        transactions: Transactions,
    ) -> Result<Self, String> {
        let lock = File::options()
            .create(true)
            .write(true)
            .truncate(false)
            .open(dir.join(".ferrumdb-auth.lock"))
            .map_err(|_| "无法创建账号目录锁")?;
        lock.try_lock()
            .map_err(|_| "数据目录已由另一 FerrumDB 服务使用或无法锁定")?;
        let path = dir.join(".ferrumdb-auth.json");
        let directory = match fs::read(&path) {
            Ok(bytes) => {
                let data: Directory =
                    serde_json::from_slice(&bytes).map_err(|_| "账号文件损坏，拒绝重置")?;
                if !data
                    .account(ADMIN)
                    .is_some_and(|u| u.username == "admin" && PasswordHash::new(&u.hash).is_ok())
                    || data.users.iter().any(|u| u.id > data.last_id)
                {
                    return Err("账号数据无效，拒绝重置".into());
                }
                data
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Directory::default(),
            Err(_) => return Err("无法读取账号文件".into()),
        };
        let auth = Self {
            state: Arc::new(RwLock::new(State {
                directory,
                sessions: HashMap::new(),
                failures: HashMap::new(),
                path,
                _lock: lock,
            })),
            transactions,
        };
        if let Some(password) = initial_password
            && auth.needs_setup()
        {
            auth.initialize(password)?;
        }
        Ok(auth)
    }

    fn needs_setup(&self) -> bool {
        self.state.read().unwrap().directory.users.is_empty()
    }

    fn initialize(&self, password: &str) -> Result<(), String> {
        let hash = hash(password)?;
        let mut state = self.state.write().unwrap();
        if !state.directory.users.is_empty() {
            return Err("管理员已初始化，请登录".into());
        }
        let admin = Account {
            id: ADMIN,
            username: "admin".into(),
            hash,
            groups: Membership::new(),
            connections: Grants::new(),
        };
        state.save(
            Directory {
                last_id: ADMIN,
                users: vec![admin],
                groups: vec![],
            },
            None,
        )
    }

    pub fn setup(&self, password: &str) -> Result<Value, String> {
        if !self.needs_setup() {
            return Err("管理员已初始化，请登录".into());
        }
        self.initialize(password)?;
        self.state.write().unwrap().issue(ADMIN)
    }

    pub fn identity(&self, token: Uuid) -> Option<Principal> {
        self.state.read().unwrap().identity(token)
    }

    pub fn status(&self, token: Option<Uuid>) -> Value {
        let state = self.state.read().unwrap();
        json!({"setup":state.directory.users.is_empty(),"user":token.and_then(|t|state.identity(t))})
    }

    // Reserve an attempt before expensive password verification. Don't hold the
    // directory lock while hashing, then ensure the hash hasn't changed.
    pub fn login(&self, username: &str, password: &str) -> Result<Value, String> {
        let (id, stored) = {
            let mut state = self.state.write().unwrap();
            let user = state
                .directory
                .users
                .iter()
                .find(|u| u.username == username);
            let id = user.map_or(0, |u| u.id);
            let stored = user
                .or_else(|| state.directory.account(ADMIN))
                .ok_or(BAD_LOGIN)?
                .hash
                .clone();
            let attempts = state.failures.entry(id).or_insert((Instant::now(), 0));
            if attempts.0.elapsed() >= Duration::from_secs(60) {
                *attempts = (Instant::now(), 0);
            }
            if attempts.1 >= 8 {
                return Err("登录尝试过多，请稍后再试".into());
            }
            attempts.1 += 1;
            (id, stored)
        };
        if !matches_password(&stored, password) {
            return Err(BAD_LOGIN.into());
        }
        let mut state = self.state.write().unwrap();
        if state.directory.account(id).is_none_or(|u| u.hash != stored) {
            return Err(BAD_LOGIN.into());
        }
        state.failures.remove(&id);
        state.issue(id)
    }

    fn revoke(&self, state: RwLockWriteGuard<'_, State>) {
        let pending = self
            .transactions
            .revoke(|token, key| state.allowed(token, key));
        // Driver shutdown can block. Release both locks before rolling back.
        drop(state);
        drop(pending);
    }

    pub fn logout(&self, token: Uuid) {
        let mut state = self.state.write().unwrap();
        state.sessions.remove(&token);
        self.revoke(state);
    }

    pub fn change_password(
        &self,
        token: Uuid,
        current: &str,
        password: &str,
    ) -> Result<(), String> {
        let stored = self
            .state
            .read()
            .unwrap()
            .account(token)
            .ok_or("请重新登录")?
            .hash
            .clone();
        if !matches_password(&stored, current) {
            return Err("当前密码错误".into());
        }
        let new_hash = hash(password)?;
        let mut state = self.state.write().unwrap();
        let id = state.account(token).ok_or("请重新登录")?.id;
        let mut next = state.directory.clone();
        let u = next
            .users
            .iter_mut()
            .find(|u| u.id == id)
            .ok_or("账号不存在")?;
        u.hash = new_hash;
        state.save(next, Some(id))?;
        self.revoke(state);
        Ok(())
    }

    pub fn visible(&self, token: Uuid, mut connections: Vec<Connection>) -> Vec<Connection> {
        let state = self.state.read().unwrap();
        connections.retain(|c| state.allowed(token, &c.key));
        connections
    }

    pub fn allowed(&self, token: Uuid, key: &str) -> bool {
        self.state.read().unwrap().allowed(token, key)
    }

    pub fn register_transaction(
        &self,
        owner: Uuid,
        name: &str,
        db: &Database,
        tx: Box<dyn Transaction>,
    ) -> Result<String, String> {
        // Serialize registration with revocation even if opening the DB was slow.
        let state = self.state.read().unwrap();
        if !state.allowed(owner, &db.key) {
            return Err("连接权限已失效".into());
        }
        self.transactions
            .register(owner, &db.key, name, db.engine, tx)
    }

    pub fn snapshot(&self, connections: &[Connection]) -> Value {
        self.state.read().unwrap().directory.snapshot(connections)
    }

    pub fn manage(
        &self,
        token: Uuid,
        change: Change,
        connections: &[Connection],
    ) -> Result<Value, String> {
        let new_hash = match &change {
            Change::CreateUser { password, .. }
            | Change::UpdateUser {
                password: Some(password),
                ..
            } => Some(hash(password)?),
            _ => None,
        };
        let mut state = self.state.write().unwrap();
        if state.account(token).map(|u| u.id) != Some(ADMIN) {
            return Err("请重新登录".into());
        }
        let mut next = state.directory.clone();
        let invalidate = next.apply(change, connections, new_hash)?;
        state.save(next, invalidate)?;
        let snapshot = state.directory.snapshot(connections);
        self.revoke(state);
        Ok(snapshot)
    }
}

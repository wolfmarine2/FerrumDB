//! Database drivers and the loopback-only FerrumDB HTTP API.
use serde::{Deserialize, Serialize};

mod api;
mod auth;
mod catalog;
pub mod drivers;
mod transactions;
pub use api::{app, app_with_admin};

#[derive(Debug, Serialize)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<serde_json::Value>>,
    pub affected: u64,
    pub truncated: bool,
}

#[derive(Debug, Serialize)]
pub struct DbObject {
    pub name: String,
    pub kind: String,
    pub columns: Vec<Column>,
    pub ddl: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Column {
    pub name: String,
    pub data_type: String,
    pub pk: bool,
    pub nullable: bool,
}

//! Shared projection of relational catalogs. A column summary
//! intentionally does not pretend to reproduce a table's original DDL.
use crate::{Column, DbObject, QueryResult};
use serde_json::Value;
use std::collections::BTreeMap;

type CatalogRow = (
    String,
    String,
    Option<String>,
    Option<String>,
    u8,
    u8,
    Option<String>,
);

pub(super) fn objects(catalog: QueryResult) -> Result<Vec<DbObject>, String> {
    if catalog.truncated {
        return Err("数据库对象过多，请使用较小的架构".into());
    }
    let mut objects = BTreeMap::new();
    for row in catalog.rows {
        let (kind, name, column, ty, pk, nullable, parent): CatalogRow =
            serde_json::from_value(Value::Array(row)).map_err(|_| "无法解析数据库元数据")?;
        let object = objects
            .entry((kind.clone(), name.clone()))
            .or_insert_with(|| {
                let target = parent.map_or_else(String::new, |p| format!(" ON {p}"));
                let ddl = format!("-- 对象摘要 · {kind} {name}{target}");
                DbObject {
                    name,
                    kind,
                    columns: vec![],
                    ddl,
                }
            });
        if let (Some(name), Some(data_type)) = (column, ty) {
            let constraint = if pk == 1 {
                " PRIMARY KEY"
            } else if nullable == 0 {
                " NOT NULL"
            } else {
                ""
            };
            object
                .ddl
                .push_str(&format!("\n-- {name} {data_type}{constraint}"));
            object.columns.push(Column {
                name,
                data_type,
                pk: pk == 1,
                nullable: nullable == 1,
            });
        }
    }
    Ok(objects.into_values().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn groups_columns_in_catalog_order_and_distinguishes_object_kinds() {
        let mut result = QueryResult::new(vec![]);
        result.rows = serde_json::from_value(json!([
            ["table", "items", "z", "INT", 1, 0, null],
            ["table", "items", "a", "TEXT", 0, 1, null],
            ["index", "items", null, null, 0, 0, "items"]
        ]))
        .unwrap();
        let objects = objects(result).unwrap();
        assert_eq!(objects.len(), 2);
        let columns = &objects[1].columns;
        assert_eq!(columns[0].name, "z");
        assert!(columns[0].pk && columns[1].nullable);
    }
}

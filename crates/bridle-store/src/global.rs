use std::path::Path;

use libsql::{Builder, Connection, Database, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::Result;

const GLOBAL_MIGRATIONS: &str = r#"
CREATE TABLE IF NOT EXISTS projects (
    id TEXT PRIMARY KEY,
    path TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL,
    last_mounted_at INTEGER NOT NULL DEFAULT (unixepoch())
);

CREATE TABLE IF NOT EXISTS preferences (
    key TEXT PRIMARY KEY,
    value_json TEXT NOT NULL,
    updated_at INTEGER NOT NULL DEFAULT (unixepoch())
);

CREATE TABLE IF NOT EXISTS trusted_plugins (
    id TEXT PRIMARY KEY,
    source_hash TEXT NOT NULL,
    granted_caps_json TEXT NOT NULL,
    updated_at INTEGER NOT NULL DEFAULT (unixepoch())
);
"#;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProjectRecord {
    pub id: String,
    pub path: String,
    pub name: String,
    pub last_mounted_at: i64,
}

/// Global user-level `libSQL` store (`~/.local/share/bridle/global.db`).
pub struct GlobalStore {
    _db: Database,
    conn: Connection,
}

impl GlobalStore {
    pub async fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let db = Builder::new_local(path).build().await?;
        let conn = db.connect()?;
        conn.execute_batch(GLOBAL_MIGRATIONS).await?;
        Ok(Self { _db: db, conn })
    }

    pub async fn open_in_memory() -> Result<Self> {
        let db = Builder::new_local(":memory:").build().await?;
        let conn = db.connect()?;
        conn.execute_batch(GLOBAL_MIGRATIONS).await?;
        Ok(Self { _db: db, conn })
    }

    pub async fn upsert_project(&self, id: &str, path: &str, name: &str) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO projects (id, path, name, last_mounted_at)
                 VALUES (?1, ?2, ?3, unixepoch())
                 ON CONFLICT(id) DO UPDATE SET
                   path = excluded.path,
                   name = excluded.name,
                   last_mounted_at = unixepoch()",
                params![id, path, name],
            )
            .await?;
        Ok(())
    }

    pub async fn list_projects(&self) -> Result<Vec<ProjectRecord>> {
        let mut rows = self
            .conn
            .query(
                "SELECT id, path, name, last_mounted_at FROM projects ORDER BY last_mounted_at DESC",
                (),
            )
            .await?;

        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            out.push(ProjectRecord {
                id: row.get(0)?,
                path: row.get(1)?,
                name: row.get(2)?,
                last_mounted_at: row.get(3)?,
            });
        }
        Ok(out)
    }

    pub async fn set_preference(&self, key: &str, value: &Value) -> Result<()> {
        let json = serde_json::to_string(value)?;
        self.conn
            .execute(
                "INSERT INTO preferences (key, value_json, updated_at)
                 VALUES (?1, ?2, unixepoch())
                 ON CONFLICT(key) DO UPDATE SET
                   value_json = excluded.value_json,
                   updated_at = unixepoch()",
                params![key, json],
            )
            .await?;
        Ok(())
    }

    pub async fn get_preference(&self, key: &str) -> Result<Option<Value>> {
        let mut rows = self
            .conn
            .query("SELECT value_json FROM preferences WHERE key = ?1", params![key])
            .await?;

        if let Some(row) = rows.next().await? {
            let raw: String = row.get(0)?;
            Ok(Some(serde_json::from_str(&raw)?))
        } else {
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn global_store_projects_and_preferences() {
        let store = GlobalStore::open_in_memory().await.unwrap();
        store
            .upsert_project("songs", "/home/user/songs", "My Songs")
            .await
            .unwrap();
        let projects = store.list_projects().await.unwrap();
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].name, "My Songs");

        store
            .set_preference("default_surface", &json!("tui"))
            .await
            .unwrap();
        assert_eq!(
            store.get_preference("default_surface").await.unwrap(),
            Some(json!("tui"))
        );
    }
}

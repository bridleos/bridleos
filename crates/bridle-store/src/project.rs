use std::collections::BTreeMap;
use std::path::Path;

use bridle_core::{Capability, CapabilitySet};
use libsql::{Builder, Connection, Database, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{Result, StoreError};
use crate::memory::{self, MEMORY_MIGRATIONS, MemoryHit, TurnRecord};
use crate::traces::{self, AdapterRecord, CommandHabit, TRACE_MIGRATIONS, ToolTrace};

const PROJECT_MIGRATIONS: &str = r#"
CREATE TABLE IF NOT EXISTS plugin_grants (
    plugin_id TEXT NOT NULL,
    capability TEXT NOT NULL,
    granted_at INTEGER NOT NULL DEFAULT (unixepoch()),
    granted_by TEXT NOT NULL,
    PRIMARY KEY (plugin_id, capability)
);

CREATE TABLE IF NOT EXISTS plugin_snapshots (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    plugin_id TEXT NOT NULL,
    version TEXT NOT NULL,
    manifest_toml TEXT NOT NULL,
    files_json TEXT NOT NULL,
    artifact_hash TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (unixepoch())
);
CREATE INDEX IF NOT EXISTS idx_snapshots_plugin ON plugin_snapshots (plugin_id, id DESC);

CREATE TABLE IF NOT EXISTS plugin_kv (
    plugin_id TEXT NOT NULL,
    key TEXT NOT NULL,
    value_json TEXT NOT NULL,
    updated_at INTEGER NOT NULL DEFAULT (unixepoch()),
    PRIMARY KEY (plugin_id, key)
);

CREATE TABLE IF NOT EXISTS audit_log (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ts INTEGER NOT NULL DEFAULT (unixepoch()),
    actor TEXT NOT NULL,
    action TEXT NOT NULL,
    plugin_id TEXT,
    detail_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS turns (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ts INTEGER NOT NULL DEFAULT (unixepoch()),
    input_text TEXT NOT NULL,
    classification_json TEXT,
    command_run TEXT,
    outcome TEXT,
    synopsis TEXT
);

CREATE TABLE IF NOT EXISTS agent_runs (
    run_id TEXT PRIMARY KEY,
    idempotency_key TEXT UNIQUE,
    objective TEXT NOT NULL,
    base_revision TEXT NOT NULL DEFAULT '',
    workspace_dir TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL,
    summary TEXT NOT NULL DEFAULT '',
    changed_files_json TEXT NOT NULL DEFAULT '[]',
    diff_text TEXT NOT NULL DEFAULT '',
    verification_json TEXT NOT NULL DEFAULT '[]',
    usage_json TEXT NOT NULL DEFAULT '"unknown"',
    error TEXT,
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    updated_at INTEGER NOT NULL DEFAULT (unixepoch())
);

CREATE TABLE IF NOT EXISTS agent_run_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    kind TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    ts INTEGER NOT NULL DEFAULT (unixepoch())
);
CREATE INDEX IF NOT EXISTS idx_agent_run_events ON agent_run_events (run_id, seq);
"#;

/// Durable record of a daemon-owned agent run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentRunRecord {
    pub run_id: String,
    pub idempotency_key: Option<String>,
    pub objective: String,
    pub base_revision: String,
    pub workspace_dir: String,
    pub status: String,
    pub summary: String,
    pub changed_files: Vec<String>,
    pub diff: String,
    pub verification: Value,
    pub usage: Value,
    pub error: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Durable ordered event emitted during an agent run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentRunEvent {
    pub run_id: String,
    pub seq: i64,
    pub kind: String,
    pub payload: Value,
    pub ts: i64,
}

/// A persisted snapshot of a plugin's manifest and source files for instant rollback.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PluginSnapshot {
    pub id: i64,
    pub plugin_id: String,
    pub version: String,
    pub manifest_toml: String,
    pub files: BTreeMap<String, String>,
    pub artifact_hash: String,
    pub created_at: i64,
}

/// Per-project `libSQL` store (`<project>/.bridle/state.db`).
pub struct ProjectStore {
    _db: Database,
    pub(crate) conn: Connection,
}

impl ProjectStore {
    pub async fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let db = Builder::new_local(path).build().await?;
        let conn = db.connect()?;
        conn.execute_batch(PROJECT_MIGRATIONS).await?;
        conn.execute_batch(MEMORY_MIGRATIONS).await?;
        conn.execute_batch(TRACE_MIGRATIONS).await?;
        Ok(Self { _db: db, conn })
    }

    pub async fn open_in_memory() -> Result<Self> {
        let db = Builder::new_local(":memory:").build().await?;
        let conn = db.connect()?;
        conn.execute_batch(PROJECT_MIGRATIONS).await?;
        conn.execute_batch(MEMORY_MIGRATIONS).await?;
        conn.execute_batch(TRACE_MIGRATIONS).await?;
        Ok(Self { _db: db, conn })
    }

    // --- Capability Grants ---

    pub async fn grant_capability(
        &self,
        plugin_id: &str,
        cap: &Capability,
        granted_by: &str,
    ) -> Result<()> {
        let cap_str = cap.to_string();
        self.conn
            .execute(
                "INSERT INTO plugin_grants (plugin_id, capability, granted_at, granted_by)
                 VALUES (?1, ?2, unixepoch(), ?3)
                 ON CONFLICT(plugin_id, capability) DO UPDATE SET
                   granted_at = unixepoch(),
                   granted_by = excluded.granted_by",
                params![plugin_id, cap_str, granted_by],
            )
            .await?;
        Ok(())
    }

    pub async fn list_grants(&self, plugin_id: &str) -> Result<CapabilitySet> {
        let mut rows = self
            .conn
            .query(
                "SELECT capability FROM plugin_grants WHERE plugin_id = ?1",
                params![plugin_id],
            )
            .await?;

        let mut set = CapabilitySet::new();
        while let Some(row) = rows.next().await? {
            let raw: String = row.get(0)?;
            let cap: Capability = serde_json::from_str(&format!("\"{raw}\""))
                .map_err(|_| StoreError::InvalidCapability(raw))?;
            set.insert(cap);
        }
        Ok(set)
    }

    pub async fn revoke_capability(&self, plugin_id: &str, cap: &Capability) -> Result<()> {
        let cap_str = cap.to_string();
        self.conn
            .execute(
                "DELETE FROM plugin_grants WHERE plugin_id = ?1 AND capability = ?2",
                params![plugin_id, cap_str],
            )
            .await?;
        Ok(())
    }

    // --- Plugin Snapshots (Rollback) ---

    pub async fn save_snapshot(
        &self,
        plugin_id: &str,
        version: &str,
        manifest_toml: &str,
        files: &BTreeMap<String, String>,
        artifact_hash: &str,
    ) -> Result<i64> {
        let files_json = serde_json::to_string(files)?;
        self.conn
            .execute(
                "INSERT INTO plugin_snapshots (plugin_id, version, manifest_toml, files_json, artifact_hash)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![plugin_id, version, manifest_toml, files_json, artifact_hash],
            )
            .await?;

        let mut rows = self.conn.query("SELECT last_insert_rowid()", ()).await?;
        let id: i64 = rows
            .next()
            .await?
            .ok_or_else(|| StoreError::NotFound("last_insert_rowid".into()))?
            .get(0)?;
        Ok(id)
    }

    pub async fn latest_snapshot(&self, plugin_id: &str) -> Result<Option<PluginSnapshot>> {
        self.nth_snapshot(plugin_id, 0).await
    }

    /// Returns the snapshot immediately preceding the latest one (for rollback).
    pub async fn previous_snapshot(&self, plugin_id: &str) -> Result<Option<PluginSnapshot>> {
        self.nth_snapshot(plugin_id, 1).await
    }

    async fn nth_snapshot(&self, plugin_id: &str, offset: i64) -> Result<Option<PluginSnapshot>> {
        let mut rows = self
            .conn
            .query(
                "SELECT id, plugin_id, version, manifest_toml, files_json, artifact_hash, created_at
                 FROM plugin_snapshots
                 WHERE plugin_id = ?1
                 ORDER BY id DESC
                 LIMIT 1 OFFSET ?2",
                params![plugin_id, offset],
            )
            .await?;

        if let Some(row) = rows.next().await? {
            let files_json: String = row.get(4)?;
            Ok(Some(PluginSnapshot {
                id: row.get(0)?,
                plugin_id: row.get(1)?,
                version: row.get(2)?,
                manifest_toml: row.get(3)?,
                files: serde_json::from_str(&files_json)?,
                artifact_hash: row.get(5)?,
                created_at: row.get(6)?,
            }))
        } else {
            Ok(None)
        }
    }

    // --- Plugin-Scoped KV (Survives Hot-Reloads) ---

    pub async fn kv_set(&self, plugin_id: &str, key: &str, value: &Value) -> Result<()> {
        let json = serde_json::to_string(value)?;
        self.conn
            .execute(
                "INSERT INTO plugin_kv (plugin_id, key, value_json, updated_at)
                 VALUES (?1, ?2, ?3, unixepoch())
                 ON CONFLICT(plugin_id, key) DO UPDATE SET
                   value_json = excluded.value_json,
                   updated_at = unixepoch()",
                params![plugin_id, key, json],
            )
            .await?;
        Ok(())
    }

    pub async fn kv_get(&self, plugin_id: &str, key: &str) -> Result<Option<Value>> {
        let mut rows = self
            .conn
            .query(
                "SELECT value_json FROM plugin_kv WHERE plugin_id = ?1 AND key = ?2",
                params![plugin_id, key],
            )
            .await?;

        if let Some(row) = rows.next().await? {
            let raw: String = row.get(0)?;
            Ok(Some(serde_json::from_str(&raw)?))
        } else {
            Ok(None)
        }
    }

    pub async fn kv_delete(&self, plugin_id: &str, key: &str) -> Result<()> {
        self.conn
            .execute(
                "DELETE FROM plugin_kv WHERE plugin_id = ?1 AND key = ?2",
                params![plugin_id, key],
            )
            .await?;
        Ok(())
    }

    // --- Audit Log & Turns ---

    pub async fn record_audit(
        &self,
        actor: &str,
        action: &str,
        plugin_id: Option<&str>,
        detail: &Value,
    ) -> Result<()> {
        let json = serde_json::to_string(detail)?;
        self.conn
            .execute(
                "INSERT INTO audit_log (actor, action, plugin_id, detail_json)
                 VALUES (?1, ?2, ?3, ?4)",
                params![actor, action, plugin_id, json],
            )
            .await?;
        Ok(())
    }

    pub async fn record_turn(
        &self,
        input_text: &str,
        classification: Option<&Value>,
        command_run: Option<&str>,
        outcome: Option<&str>,
        synopsis: Option<&str>,
    ) -> Result<()> {
        let class_json = classification.map(serde_json::to_string).transpose()?;
        self.conn
            .execute(
                "INSERT INTO turns (input_text, classification_json, command_run, outcome, synopsis)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![input_text, class_json, command_run, outcome, synopsis],
            )
            .await?;
        Ok(())
    }

    // --- Semantic Memory (F32_BLOB Vectors + FTS5) ---

    pub async fn save_synopsis(
        &self,
        title: &str,
        synopsis: &str,
        tags: &[String],
        embedding: &[f32],
    ) -> Result<i64> {
        memory::save_synopsis(&self.conn, title, synopsis, tags, embedding).await
    }

    pub async fn search_synopses_vector(
        &self,
        query_embedding: &[f32],
        limit: i64,
    ) -> Result<Vec<MemoryHit>> {
        memory::search_synopses_vector(&self.conn, query_embedding, limit).await
    }

    pub async fn search_synopses_fts(&self, query: &str, limit: i64) -> Result<Vec<MemoryHit>> {
        memory::search_synopses_fts(&self.conn, query, limit).await
    }

    pub async fn list_recent_turns(&self, limit: i64) -> Result<Vec<TurnRecord>> {
        memory::list_recent_turns(&self.conn, limit).await
    }

    // --- Interaction Traces, Habits & LoRA Adapters (Phase 4) ---

    pub async fn record_trace(
        &self,
        input_text: &str,
        predicted_cmd: Option<&str>,
        actual_cmd: &str,
        args: &Value,
        confidence: f64,
        feedback: &str,
    ) -> Result<i64> {
        traces::record_trace(
            &self.conn,
            input_text,
            predicted_cmd,
            actual_cmd,
            args,
            confidence,
            feedback,
        )
        .await
    }

    pub async fn set_trace_feedback(&self, trace_id: i64, feedback: &str) -> Result<()> {
        traces::set_trace_feedback(&self.conn, trace_id, feedback).await
    }

    pub async fn list_curated_traces(&self, limit: i64) -> Result<Vec<ToolTrace>> {
        traces::list_curated_traces(&self.conn, limit).await
    }

    pub async fn command_habits(&self, limit: i64) -> Result<Vec<CommandHabit>> {
        traces::command_habits(&self.conn, limit).await
    }

    pub async fn register_adapter(
        &self,
        name: &str,
        version: &str,
        artifact_path: &str,
        trace_count: i64,
        accuracy: f64,
    ) -> Result<i64> {
        traces::register_adapter(&self.conn, name, version, artifact_path, trace_count, accuracy)
            .await
    }

    pub async fn activate_adapter(&self, adapter_id: i64) -> Result<()> {
        traces::activate_adapter(&self.conn, adapter_id).await
    }

    pub async fn list_adapters(&self) -> Result<Vec<AdapterRecord>> {
        traces::list_adapters(&self.conn).await
    }

    // --- Daemon-Owned Agent Runs & Ordered Events ---

    pub async fn find_run_by_idempotency(&self, key: &str) -> Result<Option<AgentRunRecord>> {
        let mut rows = self
            .conn
            .query(
                "SELECT run_id, idempotency_key, objective, base_revision, workspace_dir, status,
                        summary, changed_files_json, diff_text, verification_json, usage_json,
                        error, created_at, updated_at
                 FROM agent_runs WHERE idempotency_key = ?1",
                params![key],
            )
            .await?;
        if let Some(row) = rows.next().await? {
            Ok(Some(row_to_agent_run(&row)?))
        } else {
            Ok(None)
        }
    }

    pub async fn create_agent_run(
        &self,
        run_id: &str,
        idempotency_key: Option<&str>,
        objective: &str,
        base_revision: &str,
        workspace_dir: &str,
        status: &str,
    ) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO agent_runs
                   (run_id, idempotency_key, objective, base_revision, workspace_dir, status)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![run_id, idempotency_key, objective, base_revision, workspace_dir, status],
            )
            .await?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn update_agent_run(
        &self,
        run_id: &str,
        status: &str,
        summary: &str,
        changed_files: &[String],
        diff: &str,
        verification: &Value,
        usage: &Value,
        error: Option<&str>,
    ) -> Result<()> {
        let files_json = serde_json::to_string(changed_files)?;
        let ver_json = serde_json::to_string(verification)?;
        let usage_json = serde_json::to_string(usage)?;
        self.conn
            .execute(
                "UPDATE agent_runs
                 SET status = ?2, summary = ?3, changed_files_json = ?4, diff_text = ?5,
                     verification_json = ?6, usage_json = ?7, error = ?8, updated_at = unixepoch()
                 WHERE run_id = ?1",
                params![run_id, status, summary, files_json, diff, ver_json, usage_json, error],
            )
            .await?;
        Ok(())
    }

    pub async fn get_agent_run(&self, run_id: &str) -> Result<Option<AgentRunRecord>> {
        let mut rows = self
            .conn
            .query(
                "SELECT run_id, idempotency_key, objective, base_revision, workspace_dir, status,
                        summary, changed_files_json, diff_text, verification_json, usage_json,
                        error, created_at, updated_at
                 FROM agent_runs WHERE run_id = ?1",
                params![run_id],
            )
            .await?;
        if let Some(row) = rows.next().await? {
            Ok(Some(row_to_agent_run(&row)?))
        } else {
            Ok(None)
        }
    }

    /// Atomically transition a run's status only if it currently matches `expected_status` (CAS).
    /// Returns `true` if the transition succeeded, `false` if another caller already moved it.
    pub async fn transition_agent_run_status(
        &self,
        run_id: &str,
        expected_status: &str,
        new_status: &str,
    ) -> Result<bool> {
        let affected = self
            .conn
            .execute(
                "UPDATE agent_runs
                 SET status = ?3, updated_at = unixepoch()
                 WHERE run_id = ?1 AND status = ?2",
                params![run_id, expected_status, new_status],
            )
            .await?;
        Ok(affected == 1)
    }

    /// List recent agent runs for this project (newest first), used by webapps to populate
    /// run history and the `blocked` approval queue across reloads or restarts.
    pub async fn list_agent_runs(&self, limit: i64) -> Result<Vec<AgentRunRecord>> {
        let mut rows = self
            .conn
            .query(
                "SELECT run_id, idempotency_key, objective, base_revision, workspace_dir, status,
                        summary, changed_files_json, diff_text, verification_json, usage_json,
                        error, created_at, updated_at
                 FROM agent_runs
                 ORDER BY created_at DESC, rowid DESC
                 LIMIT ?1",
                params![limit],
            )
            .await?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            out.push(row_to_agent_run(&row)?);
        }
        Ok(out)
    }

    pub async fn append_run_event(
        &self,
        run_id: &str,
        kind: &str,
        payload: &Value,
    ) -> Result<i64> {
        let mut seq_rows = self
            .conn
            .query(
                "SELECT COALESCE(MAX(seq), 0) + 1 FROM agent_run_events WHERE run_id = ?1",
                params![run_id],
            )
            .await?;
        let next_seq: i64 = seq_rows
            .next()
            .await?
            .map(|r| r.get(0))
            .transpose()?
            .unwrap_or(1);
        let payload_json = serde_json::to_string(payload)?;
        self.conn
            .execute(
                "INSERT INTO agent_run_events (run_id, seq, kind, payload_json)
                 VALUES (?1, ?2, ?3, ?4)",
                params![run_id, next_seq, kind, payload_json],
            )
            .await?;
        Ok(next_seq)
    }

    pub async fn list_run_events(
        &self,
        run_id: &str,
        after_seq: i64,
        limit: i64,
    ) -> Result<Vec<AgentRunEvent>> {
        let mut rows = self
            .conn
            .query(
                "SELECT run_id, seq, kind, payload_json, ts
                 FROM agent_run_events
                 WHERE run_id = ?1 AND seq > ?2
                 ORDER BY seq ASC
                 LIMIT ?3",
                params![run_id, after_seq, limit],
            )
            .await?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            let payload_raw: String = row.get(3)?;
            out.push(AgentRunEvent {
                run_id: row.get(0)?,
                seq: row.get(1)?,
                kind: row.get(2)?,
                payload: serde_json::from_str(&payload_raw).unwrap_or(Value::Null),
                ts: row.get(4)?,
            });
        }
        Ok(out)
    }
}

fn row_to_agent_run(row: &libsql::Row) -> Result<AgentRunRecord> {
    let files_raw: String = row.get(7)?;
    let ver_raw: String = row.get(9)?;
    let usage_raw: String = row.get(10)?;
    Ok(AgentRunRecord {
        run_id: row.get(0)?,
        idempotency_key: row.get(1)?,
        objective: row.get(2)?,
        base_revision: row.get(3)?,
        workspace_dir: row.get(4)?,
        status: row.get(5)?,
        summary: row.get(6)?,
        changed_files: serde_json::from_str(&files_raw).unwrap_or_default(),
        diff: row.get(8)?,
        verification: serde_json::from_str(&ver_raw).unwrap_or(Value::Null),
        usage: serde_json::from_str(&usage_raw).unwrap_or(Value::String("unknown".into())),
        error: row.get(11)?,
        created_at: row.get(12)?,
        updated_at: row.get(13)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn grants_snapshots_and_kv_roundtrip() {
        let store = ProjectStore::open_in_memory().await.unwrap();

        // Grants
        store
            .grant_capability("song-to-html", &Capability::FsWrite, "user")
            .await
            .unwrap();
        let grants = store.list_grants("song-to-html").await.unwrap();
        assert!(grants.contains(&Capability::FsWrite));

        // Snapshots (v1 -> v2, verify previous_snapshot returns v1)
        let mut files_v1 = BTreeMap::new();
        files_v1.insert("main.py".into(), "print('v1')".into());
        store
            .save_snapshot("song-to-html", "0.1.0", "[plugin]\nid='song-to-html'", &files_v1, "hash1")
            .await
            .unwrap();

        let mut files_v2 = BTreeMap::new();
        files_v2.insert("main.py".into(), "print('v2')".into());
        store
            .save_snapshot("song-to-html", "0.2.0", "[plugin]\nid='song-to-html'", &files_v2, "hash2")
            .await
            .unwrap();

        assert_eq!(
            store.latest_snapshot("song-to-html").await.unwrap().unwrap().version,
            "0.2.0"
        );
        assert_eq!(
            store.previous_snapshot("song-to-html").await.unwrap().unwrap().version,
            "0.1.0"
        );

        // Plugin KV
        store
            .kv_set("song-to-html", "theme", &json!("dark"))
            .await
            .unwrap();
        assert_eq!(
            store.kv_get("song-to-html", "theme").await.unwrap(),
            Some(json!("dark"))
        );

        // Audit & Turn
        store
            .record_audit("kernel", "plugin.reload", Some("song-to-html"), &json!({"ok": true}))
            .await
            .unwrap();
        store
            .record_turn("render my song", None, Some("song.render"), Some("ok"), None)
            .await
            .unwrap();
    }
}

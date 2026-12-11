use libsql::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{Result, StoreError};

pub const TRACE_MIGRATIONS: &str = r#"
CREATE TABLE IF NOT EXISTS tool_traces (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ts INTEGER NOT NULL DEFAULT (unixepoch()),
    input_text TEXT NOT NULL,
    predicted_cmd TEXT,
    actual_cmd TEXT NOT NULL,
    args_json TEXT NOT NULL DEFAULT '{}',
    confidence REAL NOT NULL DEFAULT 0.0,
    feedback TEXT NOT NULL DEFAULT 'pending'
);

CREATE TABLE IF NOT EXISTS lora_adapters (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL,
    version TEXT NOT NULL,
    artifact_path TEXT NOT NULL,
    trace_count INTEGER NOT NULL DEFAULT 0,
    accuracy REAL NOT NULL DEFAULT 0.0,
    active INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL DEFAULT (unixepoch())
);
"#;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolTrace {
    pub id: i64,
    pub ts: i64,
    pub input_text: String,
    pub predicted_cmd: Option<String>,
    pub actual_cmd: String,
    pub args: Value,
    pub confidence: f64,
    pub feedback: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AdapterRecord {
    pub id: i64,
    pub name: String,
    pub version: String,
    pub artifact_path: String,
    pub trace_count: i64,
    pub accuracy: f64,
    pub active: bool,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CommandHabit {
    pub command: String,
    pub count: i64,
}

pub async fn record_trace(
    conn: &Connection,
    input_text: &str,
    predicted_cmd: Option<&str>,
    actual_cmd: &str,
    args: &Value,
    confidence: f64,
    feedback: &str,
) -> Result<i64> {
    let args_json = serde_json::to_string(args)?;
    conn.execute(
        "INSERT INTO tool_traces (input_text, predicted_cmd, actual_cmd, args_json, confidence, feedback)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![input_text, predicted_cmd, actual_cmd, args_json, confidence, feedback],
    )
    .await?;

    let mut rows = conn.query("SELECT last_insert_rowid()", ()).await?;
    let id: i64 = rows
        .next()
        .await?
        .ok_or_else(|| StoreError::NotFound("last_insert_rowid".into()))?
        .get(0)?;
    Ok(id)
}

pub async fn set_trace_feedback(conn: &Connection, trace_id: i64, feedback: &str) -> Result<()> {
    conn.execute(
        "UPDATE tool_traces SET feedback = ?1 WHERE id = ?2",
        params![feedback, trace_id],
    )
    .await?;
    Ok(())
}

/// Return high-signal traces (`accepted` or `corrected`) suitable for Cactus Needle fine-tuning.
pub async fn list_curated_traces(conn: &Connection, limit: i64) -> Result<Vec<ToolTrace>> {
    let mut rows = conn
        .query(
            "SELECT id, ts, input_text, predicted_cmd, actual_cmd, args_json, confidence, feedback
             FROM tool_traces
             WHERE feedback IN ('accepted', 'corrected')
             ORDER BY id DESC
             LIMIT ?1",
            params![limit],
        )
        .await?;

    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        let args_raw: String = row.get(5)?;
        out.push(ToolTrace {
            id: row.get(0)?,
            ts: row.get(1)?,
            input_text: row.get(2)?,
            predicted_cmd: row.get(3)?,
            actual_cmd: row.get(4)?,
            args: serde_json::from_str(&args_raw).unwrap_or(Value::Null),
            confidence: row.get(6)?,
            feedback: row.get(7)?,
        });
    }
    Ok(out)
}

/// Aggregate user command frequency to model per-project rhythm/habits.
pub async fn command_habits(conn: &Connection, limit: i64) -> Result<Vec<CommandHabit>> {
    let mut rows = conn
        .query(
            "SELECT actual_cmd, COUNT(*) AS cnt
             FROM tool_traces
             WHERE feedback != 'undone'
             GROUP BY actual_cmd
             ORDER BY cnt DESC
             LIMIT ?1",
            params![limit],
        )
        .await?;

    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push(CommandHabit {
            command: row.get(0)?,
            count: row.get(1)?,
        });
    }
    Ok(out)
}

pub async fn register_adapter(
    conn: &Connection,
    name: &str,
    version: &str,
    artifact_path: &str,
    trace_count: i64,
    accuracy: f64,
) -> Result<i64> {
    conn.execute(
        "INSERT INTO lora_adapters (name, version, artifact_path, trace_count, accuracy, active)
         VALUES (?1, ?2, ?3, ?4, ?5, 0)",
        params![name, version, artifact_path, trace_count, accuracy],
    )
    .await?;

    let mut rows = conn.query("SELECT last_insert_rowid()", ()).await?;
    let id: i64 = rows
        .next()
        .await?
        .ok_or_else(|| StoreError::NotFound("last_insert_rowid".into()))?
        .get(0)?;
    Ok(id)
}

pub async fn activate_adapter(conn: &Connection, adapter_id: i64) -> Result<()> {
    conn.execute("UPDATE lora_adapters SET active = 0", ())
        .await?;
    conn.execute(
        "UPDATE lora_adapters SET active = 1 WHERE id = ?1",
        params![adapter_id],
    )
    .await?;
    Ok(())
}

pub async fn list_adapters(conn: &Connection) -> Result<Vec<AdapterRecord>> {
    let mut rows = conn
        .query(
            "SELECT id, name, version, artifact_path, trace_count, accuracy, active, created_at
             FROM lora_adapters
             ORDER BY id DESC",
            (),
        )
        .await?;

    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        let active_int: i64 = row.get(6)?;
        out.push(AdapterRecord {
            id: row.get(0)?,
            name: row.get(1)?,
            version: row.get(2)?,
            artifact_path: row.get(3)?,
            trace_count: row.get(4)?,
            accuracy: row.get(5)?,
            active: active_int != 0,
            created_at: row.get(7)?,
        });
    }
    Ok(out)
}

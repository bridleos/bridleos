use libsql::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{Result, StoreError};

pub const TRACE_MIGRATIONS: &str = r#"
CREATE TABLE IF NOT EXISTS learning_config (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    enabled INTEGER NOT NULL DEFAULT 1,
    epoch INTEGER NOT NULL DEFAULT 0,
    purge INTEGER NOT NULL DEFAULT 0
);
INSERT OR IGNORE INTO learning_config(singleton) VALUES(1);
CREATE TABLE IF NOT EXISTS evidence (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ts INTEGER NOT NULL DEFAULT (unixepoch()),
    session TEXT NOT NULL, origin TEXT NOT NULL, intent TEXT NOT NULL,
    action TEXT NOT NULL, variant TEXT, outcome TEXT NOT NULL,
    prediction TEXT, predicted_variant TEXT, matched INTEGER, trace_id INTEGER UNIQUE,
    subject INTEGER, feedback TEXT NOT NULL CHECK(feedback IN ('accepted','pending','rejected','corrected','undone'))
);
CREATE INDEX IF NOT EXISTS evidence_subject ON evidence(origin,subject) WHERE subject IS NOT NULL;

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

-- Keep the old command APIs atomic with evidence without copying payloads.
CREATE TRIGGER IF NOT EXISTS command_evidence AFTER INSERT ON evidence
WHEN NEW.origin='command' BEGIN
    INSERT INTO tool_traces(input_text,predicted_cmd,actual_cmd,feedback)
        VALUES(NEW.intent, NEW.prediction, NEW.action,NEW.feedback);
    UPDATE evidence SET trace_id=last_insert_rowid() WHERE id=NEW.id;
    INSERT INTO turns(input_text,command_run,outcome) VALUES(NEW.intent,NEW.action,NEW.outcome);
END;


CREATE TRIGGER IF NOT EXISTS sync_feedback AFTER UPDATE OF feedback ON evidence WHEN NEW.trace_id IS NOT NULL BEGIN
    UPDATE tool_traces SET feedback=NEW.feedback WHERE id=NEW.trace_id AND feedback!=NEW.feedback;
END;
CREATE TRIGGER IF NOT EXISTS sync_trace_feedback AFTER UPDATE OF feedback ON tool_traces BEGIN
    UPDATE evidence SET feedback=NEW.feedback WHERE trace_id=NEW.id AND feedback!=NEW.feedback;
END;
CREATE TRIGGER IF NOT EXISTS purge_learning AFTER UPDATE OF purge ON learning_config BEGIN
    DELETE FROM evidence;
    DELETE FROM tool_traces;
    DELETE FROM turns;
    DELETE FROM memory_synopses;
END;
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
    let mut rows = conn.query(
        "INSERT INTO tool_traces (input_text, predicted_cmd, actual_cmd, args_json, confidence, feedback)
         SELECT ?1, ?2, ?3, ?4, ?5, ?6 FROM learning_config WHERE enabled=1 RETURNING id",
        params![input_text, predicted_cmd, actual_cmd, args_json, confidence, feedback],
    )
    .await?;

    let id: i64 = rows
        .next()
        .await?
        .ok_or_else(|| StoreError::NotFound("learning disabled".into()))?
        .get(0)?;
    Ok(id)
}

pub async fn set_trace_feedback(conn: &Connection, trace_id: i64, feedback: &str) -> Result<()> {
    let updated = conn.execute(
        "UPDATE tool_traces SET feedback = ?1 WHERE id = ?2 AND (SELECT enabled FROM learning_config)",
        params![feedback, trace_id],
    )
    .await?;
    if updated == 0 {
        return Err(StoreError::NotFound("trace unavailable".into()));
    }
    Ok(())
}

/// Return accepted traces. A correction does not endorse the original action.
pub async fn list_curated_traces(conn: &Connection, limit: i64) -> Result<Vec<ToolTrace>> {
    let mut rows = conn
        .query(
            "SELECT id, ts, input_text, predicted_cmd, actual_cmd, args_json, confidence, feedback
             FROM tool_traces
             WHERE feedback = 'accepted' AND (SELECT enabled FROM learning_config)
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
             WHERE feedback IN ('pending','accepted') AND (SELECT enabled FROM learning_config)
             AND NOT EXISTS (SELECT 1 FROM evidence WHERE trace_id=tool_traces.id AND outcome!='ok')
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

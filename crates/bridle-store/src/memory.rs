use libsql::{Connection, params};
use serde::{Deserialize, Serialize};

use crate::error::{Result, StoreError};

/// Dimensionality of local offline embeddings stored in `F32_BLOB(64)`.
pub const EMBEDDING_DIM: usize = 64;

pub const MEMORY_MIGRATIONS: &str = r#"
CREATE TABLE IF NOT EXISTS memory_synopses (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    title TEXT NOT NULL,
    synopsis TEXT NOT NULL,
    tags_json TEXT NOT NULL DEFAULT '[]',
    embedding F32_BLOB(64) NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (unixepoch())
);

CREATE VIRTUAL TABLE IF NOT EXISTS memory_synopses_fts USING fts5(
    title,
    synopsis,
    content='memory_synopses',
    content_rowid='id'
);

CREATE TRIGGER IF NOT EXISTS memory_synopses_ai AFTER INSERT ON memory_synopses BEGIN
    INSERT INTO memory_synopses_fts(rowid, title, synopsis)
    VALUES (new.id, new.title, new.synopsis);
END;

CREATE TRIGGER IF NOT EXISTS memory_synopses_ad AFTER DELETE ON memory_synopses BEGIN
    INSERT INTO memory_synopses_fts(memory_synopses_fts, rowid, title, synopsis)
    VALUES ('delete', old.id, old.title, old.synopsis);
END;
"#;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnRecord {
    pub id: i64,
    pub ts: i64,
    pub input_text: String,
    pub command_run: Option<String>,
    pub outcome: Option<String>,
    pub synopsis: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryHit {
    pub id: i64,
    pub title: String,
    pub synopsis: String,
    pub tags: Vec<String>,
    /// Cosine distance (lower is closer; 0.0 is identical).
    pub distance: f64,
    pub created_at: i64,
}

fn format_vector_json(vec: &[f32]) -> Result<String> {
    if vec.len() != EMBEDDING_DIM {
        return Err(StoreError::NotFound(format!(
            "embedding dimension mismatch: expected {EMBEDDING_DIM}, got {}",
            vec.len()
        )));
    }
    Ok(serde_json::to_string(vec)?)
}

pub async fn save_synopsis(
    conn: &Connection,
    title: &str,
    synopsis: &str,
    tags: &[String],
    embedding: &[f32],
) -> Result<i64> {
    let tags_json = serde_json::to_string(tags)?;
    let vec_json = format_vector_json(embedding)?;
    conn.execute(
        "INSERT INTO memory_synopses (title, synopsis, tags_json, embedding)
         VALUES (?1, ?2, ?3, vector32(?4))",
        params![title, synopsis, tags_json, vec_json],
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

pub async fn search_synopses_vector(
    conn: &Connection,
    query_embedding: &[f32],
    limit: i64,
) -> Result<Vec<MemoryHit>> {
    let vec_json = format_vector_json(query_embedding)?;
    let mut rows = conn
        .query(
            "SELECT id, title, synopsis, tags_json,
                    vector_distance_cos(embedding, vector32(?1)) AS dist,
                    created_at
             FROM memory_synopses
             ORDER BY dist ASC
             LIMIT ?2",
            params![vec_json, limit],
        )
        .await?;

    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        let tags_raw: String = row.get(3)?;
        out.push(MemoryHit {
            id: row.get(0)?,
            title: row.get(1)?,
            synopsis: row.get(2)?,
            tags: serde_json::from_str(&tags_raw).unwrap_or_default(),
            distance: row.get(4)?,
            created_at: row.get(5)?,
        });
    }
    Ok(out)
}

pub async fn search_synopses_fts(
    conn: &Connection,
    query: &str,
    limit: i64,
) -> Result<Vec<MemoryHit>> {
    let mut rows = conn
        .query(
            "SELECT m.id, m.title, m.synopsis, m.tags_json, m.created_at
             FROM memory_synopses_fts f
             JOIN memory_synopses m ON m.id = f.rowid
             WHERE memory_synopses_fts MATCH ?1
             ORDER BY bm25(memory_synopses_fts)
             LIMIT ?2",
            params![query, limit],
        )
        .await?;

    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        let tags_raw: String = row.get(3)?;
        out.push(MemoryHit {
            id: row.get(0)?,
            title: row.get(1)?,
            synopsis: row.get(2)?,
            tags: serde_json::from_str(&tags_raw).unwrap_or_default(),
            distance: 0.0,
            created_at: row.get(4)?,
        });
    }
    Ok(out)
}

pub async fn list_recent_turns(conn: &Connection, limit: i64) -> Result<Vec<TurnRecord>> {
    let mut rows = conn
        .query(
            "SELECT id, ts, input_text, command_run, outcome, synopsis
             FROM turns
             ORDER BY id DESC
             LIMIT ?1",
            params![limit],
        )
        .await?;

    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push(TurnRecord {
            id: row.get(0)?,
            ts: row.get(1)?,
            input_text: row.get(2)?,
            command_run: row.get(3)?,
            outcome: row.get(4)?,
            synopsis: row.get(5)?,
        });
    }
    Ok(out)
}

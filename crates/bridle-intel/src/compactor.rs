use bridle_store::ProjectStore;
use serde::{Deserialize, Serialize};

use crate::embed::Embedder;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompactionSummary {
    pub synopsis_id: i64,
    pub turns_compacted: usize,
    pub title: String,
    pub synopsis: String,
}

/// Compact the most recent `limit` turns in `store` into a single embedded synopsis
/// stored in `memory_synopses` (searchable via both vector cosine distance and FTS5).
pub async fn compact_recent_turns(
    store: &ProjectStore,
    embedder: &dyn Embedder,
    limit: i64,
) -> bridle_store::Result<Option<CompactionSummary>> {
    let turns = store.list_recent_turns(limit).await?;
    if turns.is_empty() {
        return Ok(None);
    }

    let mut commands = Vec::new();
    let mut lines = Vec::new();
    for t in turns.iter().rev() {
        if let Some(cmd) = &t.command_run
            && !commands.contains(cmd)
        {
            commands.push(cmd.clone());
        }
        let outcome = t.outcome.as_deref().unwrap_or("unknown");
        lines.push(format!("- [{}] {}", outcome, t.input_text));
    }

    let title = if commands.is_empty() {
        format!("Session ({} turns)", turns.len())
    } else {
        format!("Session: {} ({} turns)", commands.join(", "), turns.len())
    };
    let synopsis = lines.join("\n");
    let embedding = embedder.embed(&format!("{title}\n{synopsis}")).await;

    let synopsis_id = store
        .save_synopsis(&title, &synopsis, &commands, &embedding)
        .await?;

    Ok(Some(CompactionSummary {
        synopsis_id,
        turns_compacted: turns.len(),
        title,
        synopsis,
    }))
}

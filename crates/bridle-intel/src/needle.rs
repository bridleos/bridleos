use std::path::Path;

use bridle_store::ProjectStore;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::embed::LocalHashEmbedder;

/// Result of a shadow-mode or active local tool prediction (Cactus Needle / local baseline).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NeedlePrediction {
    pub command: String,
    pub confidence: f32,
    pub gate_passed: bool,
    pub backend: String,
}

/// Offline-first local tool predictor that learns directly from curated `tool_traces`
/// in `.bridle/state.db` and exports `cactus finetune`-compatible JSONL datasets.
#[derive(Debug, Clone)]
pub struct NeedlePredictor {
    pub confidence_threshold: f32,
}

impl Default for NeedlePredictor {
    fn default() -> Self {
        Self {
            confidence_threshold: 0.65,
        }
    }
}

impl NeedlePredictor {
    /// Predict the most likely tool command in shadow mode by scoring `input_text`
    /// against curated (`accepted`/`corrected`) historical traces in `store`.
    pub async fn predict_shadow(
        &self,
        store: &ProjectStore,
        input_text: &str,
    ) -> bridle_store::Result<Option<NeedlePrediction>> {
        let traces = store.list_curated_traces(200).await?;
        if traces.is_empty() {
            return Ok(None);
        }

        let query_vec = LocalHashEmbedder::embed_sync(input_text);
        let mut best_cmd: Option<String> = None;
        let mut best_sim: f32 = -1.0;

        for t in &traces {
            let v = LocalHashEmbedder::embed_sync(&t.input_text);
            let sim: f32 = query_vec.iter().zip(v.iter()).map(|(a, b)| a * b).sum();
            if sim > best_sim {
                best_sim = sim;
                best_cmd = Some(t.actual_cmd.clone());
            }
        }

        let Some(command) = best_cmd else {
            return Ok(None);
        };
        let confidence = best_sim.clamp(0.0, 1.0);
        Ok(Some(NeedlePrediction {
            command,
            confidence,
            gate_passed: confidence >= self.confidence_threshold,
            backend: "local-trace-nn (cactus-needle baseline)".into(),
        }))
    }

    /// Export curated (`accepted` and `corrected`) traces to a JSONL file ready for
    /// `cactus finetune data.jsonl --out adapter.safetensors`.
    pub async fn export_finetune_jsonl(
        store: &ProjectStore,
        out_path: impl AsRef<Path>,
        limit: i64,
    ) -> bridle_store::Result<usize> {
        let traces = store.list_curated_traces(limit).await?;
        let mut lines = Vec::with_capacity(traces.len());
        for t in &traces {
            let row = json!({
                "input": t.input_text,
                "tool_call": {
                    "name": t.actual_cmd,
                    "arguments": t.args,
                },
                "feedback": t.feedback,
            });
            lines.push(serde_json::to_string(&row)?);
        }

        let out = out_path.as_ref();
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(out, lines.join("\n") + if lines.is_empty() { "" } else { "\n" })?;
        Ok(lines.len())
    }

    /// Returns the exact local Cactus CLI commands to fine-tune and compile a `.cact` adapter.
    pub fn finetune_commands(jsonl_path: &Path, adapter_out: &Path, cact_out: &Path) -> Vec<String> {
        vec![
            format!(
                "cactus finetune {} --epochs 10 --out {}",
                jsonl_path.display(),
                adapter_out.display()
            ),
            format!(
                "cactus build --lora {} --out {}",
                adapter_out.display(),
                cact_out.display()
            ),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;

    #[tokio::test]
    async fn shadow_predicts_from_curated_traces_and_exports_jsonl() {
        let store = ProjectStore::open_in_memory().await.unwrap();
        let predictor = NeedlePredictor::default();

        // Accepted trace for song.render
        store
            .record_trace(
                "render sunrise chords to dark html",
                None,
                "song.render",
                &json!({"theme": "dark"}),
                1.0,
                "accepted",
            )
            .await
            .unwrap();

        // Undone mistake should NOT pollute predictions or JSONL export!
        store
            .record_trace(
                "render sunrise chords to dark html",
                None,
                "wrong.command",
                &json!({}),
                0.2,
                "undone",
            )
            .await
            .unwrap();

        let pred = predictor
            .predict_shadow(&store, "render chords to dark html")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(pred.command, "song.render");
        assert!(pred.gate_passed);

        let tmp = tempdir().unwrap();
        let jsonl = tmp.path().join("needle-train.jsonl");
        let count = NeedlePredictor::export_finetune_jsonl(&store, &jsonl, 100)
            .await
            .unwrap();
        assert_eq!(count, 1);
        let content = std::fs::read_to_string(&jsonl).unwrap();
        assert!(content.contains("song.render"));
        assert!(!content.contains("wrong.command"));
    }
}

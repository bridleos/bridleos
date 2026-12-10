use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::error::Result;

/// Output of a `Classifier::choice` call (mirrors TypeSafe's Jev `Choice` primitive).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChoiceResult {
    pub selected: String,
    pub confidence: f32,
    pub distribution: Vec<(String, f32)>,
}

/// Output of a `Classifier::score` call (mirrors TypeSafe's Jev `Score` primitive).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScoreResult {
    pub score: f32,
    pub confidence: f32,
}

/// System 1 fast, typed classification interface.
///
/// Offline baseline: deterministic rules or local Cactus Needle adapter.
/// Online upgrade: TypeSafe AI's Jev model (calibrated `Choice`, `Score`, `Noul`).
#[async_trait]
pub trait Classifier: Send + Sync {
    async fn choice(&self, state: &str, question: &str, options: &[&str]) -> Result<ChoiceResult>;
    async fn score(&self, state: &str, question: &str, scale: u8) -> Result<ScoreResult>;
    async fn noul(&self, state: &str, statement: &str) -> Result<f32>;
}

/// Zero-dependency offline fallback classifier for Phase 1.
/// Performs simple case-insensitive substring matching before local/cloud models are wired in.
#[derive(Debug, Default, Clone)]
pub struct DeterministicClassifier;

#[async_trait]
impl Classifier for DeterministicClassifier {
    async fn choice(&self, state: &str, _question: &str, options: &[&str]) -> Result<ChoiceResult> {
        let lower = state.to_lowercase();
        let selected = options
            .iter()
            .find(|opt| lower.contains(&opt.to_lowercase()))
            .or_else(|| options.first())
            .copied()
            .unwrap_or_default()
            .to_string();

        let distribution = options
            .iter()
            .map(|&opt| {
                let p = if opt == selected { 1.0 } else { 0.0 };
                (opt.to_string(), p)
            })
            .collect();

        Ok(ChoiceResult {
            selected,
            confidence: if options.is_empty() { 0.0 } else { 1.0 },
            distribution,
        })
    }

    async fn score(&self, _state: &str, _question: &str, scale: u8) -> Result<ScoreResult> {
        Ok(ScoreResult {
            score: f32::from(scale) / 2.0,
            confidence: 0.0,
        })
    }

    async fn noul(&self, state: &str, statement: &str) -> Result<f32> {
        if state.to_lowercase().contains(&statement.to_lowercase()) {
            Ok(1.0)
        } else {
            Ok(0.0)
        }
    }
}

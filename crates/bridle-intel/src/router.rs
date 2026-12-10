use std::collections::HashMap;
use std::sync::Arc;

use bridle_core::{Classifier, Result};
use serde::{Deserialize, Serialize};

/// Result of routing a user input to a task category and target model/backend.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RouteDecision {
    pub task_type: String,
    pub model: String,
    pub confidence: f32,
    pub reason: String,
}

/// Routes incoming tasks to the best model based on System 1 classification
/// and user-configured per-task preferences (offline-first, cloud as upgrade).
pub struct ModelRouter {
    classifier: Arc<dyn Classifier>,
    /// Mapping from task category (e.g., "code", "music", "ops", "creative") -> preferred model.
    preferences: HashMap<String, String>,
    /// Minimum confidence required to trust the specialist route before falling back.
    confidence_threshold: f32,
    default_model: String,
}

impl ModelRouter {
    pub fn new(classifier: Arc<dyn Classifier>) -> Self {
        let mut preferences = HashMap::new();
        preferences.insert("code".into(), "local:qwen-coder".into());
        preferences.insert("music".into(), "local:cactus-needle".into());
        preferences.insert("ops".into(), "local:cactus-needle".into());
        preferences.insert("creative".into(), "local:llama-3".into());
        preferences.insert("general".into(), "local:default".into());

        Self {
            classifier,
            preferences,
            confidence_threshold: 0.6,
            default_model: "local:default".into(),
        }
    }

    pub fn set_preference(&mut self, task_type: impl Into<String>, model: impl Into<String>) {
        self.preferences.insert(task_type.into(), model.into());
    }

    pub fn set_confidence_threshold(&mut self, threshold: f32) {
        self.confidence_threshold = threshold;
    }

    pub async fn route(&self, input: &str) -> Result<RouteDecision> {
        let categories = ["code", "music", "ops", "creative", "general"];
        let res = self
            .classifier
            .choice(
                input,
                "Which task category best matches this user request?",
                &categories,
            )
            .await?;

        if res.confidence >= self.confidence_threshold {
            let model = self
                .preferences
                .get(&res.selected)
                .cloned()
                .unwrap_or_else(|| self.default_model.clone());
            Ok(RouteDecision {
                task_type: res.selected,
                model,
                confidence: res.confidence,
                reason: "classified above confidence threshold".into(),
            })
        } else {
            Ok(RouteDecision {
                task_type: res.selected,
                model: self.default_model.clone(),
                confidence: res.confidence,
                reason: "below confidence threshold; routed to default baseline".into(),
            })
        }
    }
}

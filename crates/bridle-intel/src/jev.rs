use std::sync::Arc;

use async_trait::async_trait;
use bridle_core::{ChoiceResult, Classifier, DeterministicClassifier, KernelError, Result, ScoreResult};
use serde_json::{Value, json};
use tokio::process::Command;
use tracing::warn;

/// Configuration for TypeSafe AI's Jev System 1 classifier (optional online upgrade).
#[derive(Debug, Clone)]
pub struct JevConfig {
    pub endpoint: String,
    pub api_key: String,
    pub model: String,
}

impl JevConfig {
    /// Load Jev configuration from `TYPESAFE_API_KEY` (and optional `TYPESAFE_JEV_URL`).
    pub fn from_env() -> Option<Self> {
        let api_key = std::env::var("TYPESAFE_API_KEY").ok()?;
        if api_key.trim().is_empty() {
            return None;
        }
        let endpoint = std::env::var("TYPESAFE_JEV_URL")
            .unwrap_or_else(|_| "https://api.typesafe.ai/v1/jev/evaluate".into());
        let model = std::env::var("TYPESAFE_JEV_MODEL").unwrap_or_else(|_| "jev-1".into());
        Some(Self {
            endpoint,
            api_key,
            model,
        })
    }
}

/// Pluggable HTTP transport for Jev (allows clean offline mocking in tests).
#[async_trait]
pub trait JevTransport: Send + Sync {
    async fn post_json(&self, url: &str, api_key: &str, body: Value) -> Result<Value>;
}

/// Zero-dependency HTTP transport using system `curl` when online upgrades are enabled.
#[derive(Debug, Default, Clone)]
pub struct CurlJevTransport;

#[async_trait]
impl JevTransport for CurlJevTransport {
    async fn post_json(&self, url: &str, api_key: &str, body: Value) -> Result<Value> {
        let payload =
            serde_json::to_string(&body).map_err(|e| KernelError::Classification(e.to_string()))?;
        let output = Command::new("curl")
            .args([
                "-sS",
                "--max-time",
                "3",
                "-H",
                "Content-Type: application/json",
                "-H",
                &format!("Authorization: Bearer {api_key}"),
                "-d",
                &payload,
                url,
            ])
            .output()
            .await
            .map_err(|e| KernelError::Classification(format!("curl failed: {e}")))?;

        if !output.status.success() {
            return Err(KernelError::Classification(
                String::from_utf8_lossy(&output.stderr).into_owned(),
            ));
        }

        serde_json::from_slice(&output.stdout)
            .map_err(|e| KernelError::Classification(format!("invalid Jev JSON: {e}")))
    }
}

/// TypeSafe AI Jev `Classifier` implementation (`Choice`, `Score`, `Noul`).
pub struct JevClassifier {
    config: JevConfig,
    transport: Arc<dyn JevTransport>,
}

impl JevClassifier {
    pub fn new(config: JevConfig) -> Self {
        Self::with_transport(config, Arc::new(CurlJevTransport))
    }

    pub fn with_transport(config: JevConfig, transport: Arc<dyn JevTransport>) -> Self {
        Self { config, transport }
    }
}

#[async_trait]
impl Classifier for JevClassifier {
    async fn choice(&self, state: &str, question: &str, options: &[&str]) -> Result<ChoiceResult> {
        let body = json!({
            "model": self.config.model,
            "state": state,
            "questions": [{
                "type": "choice",
                "prompt": question,
                "options": options,
            }]
        });
        let resp = self
            .transport
            .post_json(&self.config.endpoint, &self.config.api_key, body)
            .await?;

        let ans = resp
            .pointer("/answers/0")
            .ok_or_else(|| KernelError::Classification("missing answers[0] in Jev response".into()))?;
        let selected = ans
            .get("value")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let confidence = ans
            .get("confidence")
            .and_then(Value::as_f64)
            .unwrap_or(0.0) as f32;
        let distribution = ans
            .get("distribution")
            .and_then(Value::as_object)
            .map(|obj| {
                obj.iter()
                    .map(|(k, v)| (k.clone(), v.as_f64().unwrap_or(0.0) as f32))
                    .collect()
            })
            .unwrap_or_default();

        Ok(ChoiceResult {
            selected,
            confidence,
            distribution,
        })
    }

    async fn score(&self, state: &str, question: &str, scale: u8) -> Result<ScoreResult> {
        let body = json!({
            "model": self.config.model,
            "state": state,
            "questions": [{
                "type": "score",
                "prompt": question,
                "scale": scale,
            }]
        });
        let resp = self
            .transport
            .post_json(&self.config.endpoint, &self.config.api_key, body)
            .await?;
        let ans = resp
            .pointer("/answers/0")
            .ok_or_else(|| KernelError::Classification("missing answers[0] in Jev response".into()))?;
        Ok(ScoreResult {
            score: ans.get("value").and_then(Value::as_f64).unwrap_or(0.0) as f32,
            confidence: ans.get("confidence").and_then(Value::as_f64).unwrap_or(0.0) as f32,
        })
    }

    async fn noul(&self, state: &str, statement: &str) -> Result<f32> {
        let body = json!({
            "model": self.config.model,
            "state": state,
            "questions": [{
                "type": "noul",
                "prompt": statement,
            }]
        });
        let resp = self
            .transport
            .post_json(&self.config.endpoint, &self.config.api_key, body)
            .await?;
        let prob = resp
            .pointer("/answers/0/value")
            .and_then(Value::as_f64)
            .ok_or_else(|| KernelError::Classification("missing noul probability".into()))?;
        Ok(prob as f32)
    }
}

/// Offline-first wrapper: tries the optional online upgrade (e.g. Jev) when configured,
/// transparently falling back to the local baseline if offline or on error.
pub struct HybridClassifier {
    local: Arc<dyn Classifier>,
    cloud: Option<Arc<dyn Classifier>>,
}

impl HybridClassifier {
    pub fn offline_only() -> Self {
        Self {
            local: Arc::new(DeterministicClassifier),
            cloud: None,
        }
    }

    pub fn with_upgrade(local: Arc<dyn Classifier>, cloud: Option<Arc<dyn Classifier>>) -> Self {
        Self { local, cloud }
    }

    /// Build from environment: uses Jev if `TYPESAFE_API_KEY` is set, otherwise offline-only.
    pub fn from_env() -> Self {
        let cloud = JevConfig::from_env().map(|cfg| Arc::new(JevClassifier::new(cfg)) as Arc<dyn Classifier>);
        Self::with_upgrade(Arc::new(DeterministicClassifier), cloud)
    }
}

#[async_trait]
impl Classifier for HybridClassifier {
    async fn choice(&self, state: &str, question: &str, options: &[&str]) -> Result<ChoiceResult> {
        if let Some(cloud) = &self.cloud {
            match cloud.choice(state, question, options).await {
                Ok(res) => return Ok(res),
                Err(err) => warn!(error = %err, "cloud classifier failed; falling back to local"),
            }
        }
        self.local.choice(state, question, options).await
    }

    async fn score(&self, state: &str, question: &str, scale: u8) -> Result<ScoreResult> {
        if let Some(cloud) = &self.cloud {
            match cloud.score(state, question, scale).await {
                Ok(res) => return Ok(res),
                Err(err) => warn!(error = %err, "cloud classifier failed; falling back to local"),
            }
        }
        self.local.score(state, question, scale).await
    }

    async fn noul(&self, state: &str, statement: &str) -> Result<f32> {
        if let Some(cloud) = &self.cloud {
            match cloud.noul(state, statement).await {
                Ok(res) => return Ok(res),
                Err(err) => warn!(error = %err, "cloud classifier failed; falling back to local"),
            }
        }
        self.local.noul(state, statement).await
    }
}

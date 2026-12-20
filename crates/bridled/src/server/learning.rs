//! Host-only observations from actual dispatch sites, never from event traffic.
use super::*;
use bridle_store::learning::{Observation, Prediction};
#[path = "../../../../plugins/learning-local/policy.rs"]
pub(super) mod policy;

pub(super) fn theme(value: &Value) -> Option<&'static str> {
    match value.as_str()? {
        "dark" => Some("dark"),
        "light" => Some("light"),
        _ => None,
    }
}

pub(super) fn feedback(params: &Value) -> Result<&str, (i64, String)> {
    let value = require_str(params, "feedback")?;
    match value {
        "accepted" | "rejected" | "corrected" | "undone" | "pending" => Ok(value),
        _ => Err((-32602, "invalid feedback".into())),
    }
}

pub(super) struct Attempt {
    store: Arc<ProjectStore>,
    session: String,
    origin: &'static str,
    forecast: Option<(i64, Option<Prediction>)>,
    subject: Option<i64>,
}

impl Attempt {
    pub(super) async fn begin(
        store: &Arc<ProjectStore>,
        session: &str,
        origin: &'static str,
    ) -> Self {
        let forecast = async {
            let epoch = store.learning_epoch().await.ok()??;
            let history = store.evidence(i64::MAX, 100).await.ok()?;
            Some((epoch, policy::predict(&history, origin)))
        }
        .await;
        Self {
            store: store.clone(),
            session: session.into(),
            origin,
            forecast,
            subject: None,
        }
    }

    pub(super) fn revision(mut self, revision: u64) -> Self {
        self.subject = i64::try_from(revision).ok();
        self
    }

    pub(super) async fn finish(
        self,
        intent: &'static str,
        action: &str,
        variant: Option<&'static str>,
        ok: bool,
        feedback: &'static str,
    ) {
        if let Some((epoch, prediction)) = self.forecast
            && self
                .store
                .observe(
                    epoch,
                    Observation {
                        session: &self.session,
                        origin: self.origin,
                        intent,
                        action,
                        variant,
                        outcome: if ok { "ok" } else { "error" },
                        prediction,
                        subject: self.subject,
                        feedback,
                    },
                )
                .await
                .is_err()
        {
            warn!("learning observation unavailable");
        }
    }
}

impl Daemon {
    pub(super) async fn learning(
        &self,
        method: &str,
        params: Value,
    ) -> Result<Value, (i64, String)> {
        let path = canonical_project_path(&params)?;
        let projects = self.projects.read().await;
        let project = projects
            .get(&path)
            .ok_or_else(|| (-32004, "project not mounted".to_string()))?;
        let _guard = project.learning_admin.lock().await;
        let store = &project.store;
        let failure = |_: bridle_store::StoreError| (-32000, "learning unavailable".to_string());
        match method {
            "learning.feedback" => {
                let id = params["id"]
                    .as_i64()
                    .ok_or_else(|| (-32602, "expected evidence id".to_string()))?;
                if !store
                    .learning_feedback(id, feedback(&params)?)
                    .await
                    .map_err(failure)?
                {
                    return Err((-32004, "evidence unavailable".into()));
                }
                Ok(json!(true))
            }
            "learning.configure" => {
                let enabled = params["enabled"]
                    .as_bool()
                    .ok_or_else(|| (-32602, "expected enabled boolean".to_string()))?;
                store.configure_learning(enabled).await.map_err(failure)?;
                Ok(json!({"enabled":enabled}))
            }
            "learning.delete" => {
                store.delete_learning().await.map_err(failure)?;
                Ok(json!(true))
            }
            "learning.inspect" => {
                let before = params["before"].as_i64().unwrap_or(i64::MAX);
                let enabled = store.learning_epoch().await.map_err(failure)?.is_some();
                let evidence = store.evidence(before, 100).await.map_err(failure)?;
                Ok(json!({"enabled":enabled,"evidence":evidence}))
            }
            _ => Err((-32601, "unknown learning method".into())),
        }
    }
}

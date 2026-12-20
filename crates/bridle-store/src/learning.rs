//! Project-local observations. An epoch invalidates work spanning a privacy change.
use crate::{ProjectStore, Result, StoreError};
use libsql::params;
use serde::Serialize;

#[derive(Serialize)]
pub struct Evidence {
    pub id: i64,
    pub ts: i64,
    pub session: String,
    pub origin: String,
    pub intent: String,
    pub action: String,
    pub variant: Option<String>,
    pub outcome: String,
    pub prediction: Option<String>,
    pub predicted_variant: Option<String>,
    pub matched: Option<bool>,
    pub feedback: String,
    pub trace_id: Option<i64>,
    pub subject: Option<i64>,
}

pub struct Prediction {
    pub action: String,
    pub variant: Option<String>,
}

/// Labels only. Never pass command arguments, paths, prompts or outputs.
pub struct Observation<'a> {
    pub session: &'a str,
    pub origin: &'static str,
    pub intent: &'static str,
    pub action: &'a str,
    pub variant: Option<&'static str>,
    pub outcome: &'static str,
    pub prediction: Option<Prediction>,
    pub feedback: &'static str,
    pub subject: Option<i64>,
}

impl ProjectStore {
    /// Retract only an existing approval, even if new observations are paused.
    /// A purge leaves nothing to update; this must never recreate evidence.
    pub async fn retract_approval(&self, origin: &str, revision: u64) -> Result<()> {
        if let Ok(subject) = i64::try_from(revision) {
            self.conn
                .execute(
                    "UPDATE evidence SET feedback='undone' WHERE origin=?1 AND subject=?2
                 AND outcome='ok' AND feedback='accepted'",
                    params![origin, subject],
                )
                .await?;
        }
        Ok(())
    }

    pub async fn learning_feedback(&self, id: i64, feedback: &str) -> Result<bool> {
        let count=self.conn.execute(
            "UPDATE evidence SET feedback=?1 WHERE id=?2 AND (SELECT enabled FROM learning_config)",
            params![feedback,id],
        ).await?;
        Ok(count == 1)
    }

    pub async fn configure_learning(&self, enabled: bool) -> Result<()> {
        self.conn
            .execute(
                "UPDATE learning_config SET enabled=?1, epoch=epoch+1 WHERE enabled!=?1",
                params![i64::from(enabled)],
            )
            .await?;
        Ok(())
    }

    /// Logical deletion of all project turns, synopses, traces and observations.
    /// Leave grants, run audit, adapters, exports and editor recovery alone.
    pub async fn delete_learning(&self) -> Result<()> {
        self.conn
            .execute(
                "UPDATE learning_config SET purge=purge+1, epoch=epoch+1",
                (),
            )
            .await?;
        Ok(())
    }

    pub async fn learning_epoch(&self) -> Result<Option<i64>> {
        let mut rows = self
            .conn
            .query("SELECT epoch FROM learning_config WHERE enabled=1", ())
            .await?;
        Ok(rows.next().await?.map(|r| r.get(0)).transpose()?)
    }

    pub async fn observe(&self, epoch: i64, o: Observation<'_>) -> Result<bool> {
        let prediction = o.prediction.as_ref().map(|p| p.action.as_str());
        let variant = o.prediction.as_ref().and_then(|p| p.variant.as_deref());
        for label in [Some(o.session), Some(o.action), prediction, variant]
            .into_iter()
            .flatten()
        {
            if label.is_empty()
                || label.len() > 128
                || !label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-:".contains(&b))
            {
                return Err(StoreError::NotFound("invalid observation label".into()));
            }
        }
        let count=self.conn.execute(
            "INSERT INTO evidence(session,origin,intent,action,variant,outcome,prediction,predicted_variant,matched,feedback,subject)
             SELECT ?1,?2,?3,?4,?5,?6,?7,?8,CASE WHEN ?7 IS NOT NULL THEN ?7=?4 AND ?8 IS ?5 END,?9,?10
             FROM learning_config WHERE enabled=1 AND epoch=?11",
            params![o.session,o.origin,o.intent,o.action,o.variant,o.outcome,prediction,variant,o.feedback,o.subject,epoch],
        ).await?;
        Ok(count == 1)
    }

    /// Newest first; start at i64::MAX and pass the last id back as `before`.
    pub async fn evidence(&self, before: i64, limit: i64) -> Result<Vec<Evidence>> {
        let mut rows=self.conn.query(
            "SELECT id,ts,session,origin,intent,action,variant,outcome,prediction,predicted_variant,matched,feedback,trace_id,subject
             FROM evidence WHERE id<?1 ORDER BY id DESC LIMIT ?2",
            params![before,limit.clamp(0,100)],
        ).await?;
        let mut out = Vec::new();
        while let Some(r) = rows.next().await? {
            out.push(Evidence {
                id: r.get(0)?,
                ts: r.get(1)?,
                session: r.get(2)?,
                origin: r.get(3)?,
                intent: r.get(4)?,
                action: r.get(5)?,
                variant: r.get(6)?,
                outcome: r.get(7)?,
                prediction: r.get(8)?,
                predicted_variant: r.get(9)?,
                matched: r.get::<Option<i64>>(10)?.map(|v| v == 1),
                feedback: r.get(11)?,
                trace_id: r.get(12)?,
                subject: r.get(13)?,
            });
        }
        Ok(out)
    }
}

#[cfg(test)]
#[tokio::test]
async fn privacy_epoch_and_command_feedback_are_atomic() {
    let store = ProjectStore::open_in_memory().await.unwrap();
    let write = |epoch| {
        store.observe(
            epoch,
            Observation {
                session: "first",
                origin: "command",
                intent: "invoke",
                action: "test.run",
                variant: None,
                outcome: "ok",
                prediction: None,
                feedback: "rejected",
                subject: None,
            },
        )
    };
    let epoch = store.learning_epoch().await.unwrap().unwrap();
    assert!(write(epoch).await.unwrap());
    let row = store.evidence(i64::MAX, 1).await.unwrap().pop().unwrap();
    assert_eq!(row.feedback, "rejected");
    store
        .set_trace_feedback(row.trace_id.unwrap(), "accepted")
        .await
        .unwrap();
    assert_eq!(
        store.evidence(i64::MAX, 1).await.unwrap()[0].feedback,
        "accepted"
    );
    assert!(store.learning_feedback(row.id, "corrected").await.unwrap());
    assert!(store.list_curated_traces(10).await.unwrap().is_empty());
    store.delete_learning().await.unwrap();
    assert!(!write(epoch).await.unwrap());
    let next = store.learning_epoch().await.unwrap().unwrap();
    store.configure_learning(false).await.unwrap();
    store.configure_learning(true).await.unwrap();
    assert!(!write(next).await.unwrap());
    assert!(store.evidence(i64::MAX, 1).await.unwrap().is_empty());
    assert!(store.command_habits(10).await.unwrap().is_empty());
}

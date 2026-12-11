//! `bridle-intel`: Offline-first embeddings, smart routing, turn compaction,
//! and TypeSafe Jev `Classifier` upgrade for Bridle.

pub mod compactor;
pub mod embed;
pub mod jev;
pub mod needle;
pub mod router;

pub use compactor::{CompactionSummary, compact_recent_turns};
pub use embed::{Embedder, LocalHashEmbedder};
pub use jev::{CurlJevTransport, HybridClassifier, JevClassifier, JevConfig, JevTransport};
pub use needle::{NeedlePrediction, NeedlePredictor};
pub use router::{ModelRouter, RouteDecision};

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use async_trait::async_trait;
    use bridle_core::{Classifier, KernelError, Result};
    use bridle_store::ProjectStore;
    use serde_json::{Value, json};

    use super::*;

    struct MockJev {
        fail: bool,
    }

    #[async_trait]
    impl JevTransport for MockJev {
        async fn post_json(&self, _url: &str, _api_key: &str, _body: Value) -> Result<Value> {
            if self.fail {
                return Err(KernelError::Classification("offline".into()));
            }
            Ok(json!({
                "answers": [{
                    "value": "music",
                    "confidence": 0.96,
                    "distribution": { "music": 0.96, "code": 0.04 }
                }]
            }))
        }
    }

    #[tokio::test]
    async fn hybrid_classifier_uses_jev_and_falls_back_offline() {
        let cfg = JevConfig {
            endpoint: "http://mock".into(),
            api_key: "test".into(),
            model: "jev-1".into(),
        };

        // Online Jev upgrade
        let jev = Arc::new(JevClassifier::with_transport(
            cfg.clone(),
            Arc::new(MockJev { fail: false }),
        ));
        let hybrid = HybridClassifier::with_upgrade(
            Arc::new(bridle_core::DeterministicClassifier),
            Some(jev),
        );
        let mut router = ModelRouter::new(Arc::new(hybrid));
        router.set_preference("music", "cloud:claude-sonnet");

        let dec = router.route("transpose these guitar chords").await.unwrap();
        assert_eq!(dec.task_type, "music");
        assert_eq!(dec.model, "cloud:claude-sonnet");
        assert!(dec.confidence > 0.9);

        // Simulated offline failure -> transparently falls back to local DeterministicClassifier
        let failing_jev = Arc::new(JevClassifier::with_transport(
            cfg,
            Arc::new(MockJev { fail: true }),
        ));
        let offline_hybrid = HybridClassifier::with_upgrade(
            Arc::new(bridle_core::DeterministicClassifier),
            Some(failing_jev),
        );
        let res = offline_hybrid
            .choice("fix this code bug", "category?", &["code", "music"])
            .await
            .unwrap();
        assert_eq!(res.selected, "code");
    }

    #[tokio::test]
    async fn compact_turns_and_search_libsql_vectors_and_fts() {
        let store = ProjectStore::open_in_memory().await.unwrap();
        let embedder = LocalHashEmbedder;

        store
            .record_turn(
                "render sunrise guitar chords to dark html",
                None,
                Some("song.render"),
                Some("ok"),
                None,
            )
            .await
            .unwrap();
        store
            .record_turn(
                "add chorus styling to song preview",
                None,
                Some("song.render"),
                Some("ok"),
                None,
            )
            .await
            .unwrap();

        let summary = compact_recent_turns(&store, &embedder, 10)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(summary.turns_compacted, 2);

        // Add an unrelated synopsis so vector ranking is meaningfully tested.
        let godot_vec = embedder.embed("godot physics shader compile").await;
        store
            .save_synopsis("Godot build", "Compiled 3D physics shader", &[], &godot_vec)
            .await
            .unwrap();

        let q_vec = embedder.embed("guitar song chords html").await;
        let vec_hits = store.search_synopses_vector(&q_vec, 2).await.unwrap();
        assert_eq!(vec_hits.len(), 2);
        assert_eq!(vec_hits[0].id, summary.synopsis_id);

        let fts_hits = store.search_synopses_fts("chords", 5).await.unwrap();
        assert_eq!(fts_hits.len(), 1);
        assert_eq!(fts_hits[0].id, summary.synopsis_id);
    }
}

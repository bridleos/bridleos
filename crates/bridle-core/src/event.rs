use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::mpsc;

/// A structured kernel or plugin event.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub topic: String,
    pub payload: Value,
    pub source: String,
}

impl Event {
    pub fn new(topic: impl Into<String>, source: impl Into<String>, payload: Value) -> Self {
        Self {
            topic: topic.into(),
            payload,
            source: source.into(),
        }
    }
}

type SubscriberId = u64;

struct Subscriber {
    topic_prefix: String,
    tx: mpsc::UnboundedSender<Event>,
}

/// Lightweight, topic-prefix pub/sub bus with deterministic unsubscribe handles.
#[derive(Clone, Default)]
pub struct EventBus {
    next_id: Arc<AtomicU64>,
    subscribers: Arc<RwLock<HashMap<SubscriberId, Subscriber>>>,
}

impl EventBus {
    pub fn new() -> Self {
        Self::default()
    }

    /// Subscribe to all events whose topic starts with `topic_prefix`.
    /// Passing `""` subscribes to all events.
    pub fn subscribe(&self, topic_prefix: impl Into<String>) -> Subscription {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::unbounded_channel();
        let sub = Subscriber {
            topic_prefix: topic_prefix.into(),
            tx,
        };
        self.subscribers
            .write()
            .expect("event bus lock poisoned")
            .insert(id, sub);

        Subscription {
            id,
            bus: self.clone(),
            rx,
        }
    }

    /// Emit an event to all matching subscribers. Closed channels are pruned lazily.
    pub fn emit(&self, event: Event) {
        let mut stale = Vec::new();
        {
            let subs = self.subscribers.read().expect("event bus lock poisoned");
            for (&id, sub) in subs.iter() {
                if event.topic.starts_with(&sub.topic_prefix) && sub.tx.send(event.clone()).is_err()
                {
                    stale.push(id);
                }
            }
        }
        if !stale.is_empty() {
            let mut subs = self.subscribers.write().expect("event bus lock poisoned");
            for id in stale {
                subs.remove(&id);
            }
        }
    }

    fn unsubscribe(&self, id: SubscriberId) {
        self.subscribers
            .write()
            .expect("event bus lock poisoned")
            .remove(&id);
    }

    /// Returns the current number of active subscriptions (useful for leak testing).
    pub fn subscriber_count(&self) -> usize {
        self.subscribers
            .read()
            .expect("event bus lock poisoned")
            .len()
    }
}

/// Active subscription handle. Dropping it automatically unsubscribes from the bus.
pub struct Subscription {
    id: SubscriberId,
    bus: EventBus,
    rx: mpsc::UnboundedReceiver<Event>,
}

impl Subscription {
    pub async fn recv(&mut self) -> Option<Event> {
        self.rx.recv().await
    }

    pub fn try_recv(&mut self) -> std::result::Result<Event, mpsc::error::TryRecvError> {
        self.rx.try_recv()
    }

    /// Explicitly unsubscribe and close the receiver.
    pub fn unsubscribe(self) {
        drop(self);
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.bus.unsubscribe(self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn prefix_matching_and_drop_cleanup() {
        let bus = EventBus::new();
        let mut song_sub = bus.subscribe("song.");
        let mut all_sub = bus.subscribe("");
        assert_eq!(bus.subscriber_count(), 2);

        bus.emit(Event::new("song.rendered", "song-to-html", json!({"ok": true})));
        bus.emit(Event::new("daemon.ping", "bridled", json!({})));

        assert_eq!(song_sub.try_recv().unwrap().topic, "song.rendered");
        assert!(song_sub.try_recv().is_err());

        assert_eq!(all_sub.try_recv().unwrap().topic, "song.rendered");
        assert_eq!(all_sub.try_recv().unwrap().topic, "daemon.ping");

        drop(song_sub);
        assert_eq!(bus.subscriber_count(), 1);
    }
}

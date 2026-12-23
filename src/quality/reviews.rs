//! Reuse only exact, definitive judgments. Keep no raw prompt or reply in the cache.
use ring::digest::{SHA256, digest};
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::OnceCell;

const TTL: Duration = Duration::from_secs(60);
const LIMIT: usize = 1024;
type Slot = Arc<OnceCell<bool>>;

#[derive(Default)]
pub(crate) struct Reviews(Mutex<HashMap<[u8; 32], (Instant, Slot)>>);

impl Reviews {
    pub fn slot(&self, scope: (&str, i64, &str, &str, &str), payload: &Value) -> Slot {
        let bytes = serde_json::to_vec(&(scope, payload)).expect("JSON review");
        let key: [u8; 32] = digest(&SHA256, &bytes).as_ref().try_into().unwrap();
        let mut entries = self.0.lock().unwrap();
        let now = Instant::now();
        if let Some((at, slot)) = entries.get(&key)
            && now.duration_since(*at) < TTL
        {
            return slot.clone();
        }
        if entries.len() >= LIMIT {
            entries.retain(|_, (at, _)| now.duration_since(*at) < TTL);
            if entries.len() >= LIMIT {
                // A full cache must not prevent a fresh review.
                return Slot::default();
            }
        }
        let slot = Slot::default();
        entries.insert(key, (now, slot.clone()));
        slot
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[tokio::test]
    async fn concurrent_checks_share_one_decision_and_failures_do_not_stick() {
        let reviews = Reviews::default();
        let slot = || reviews.slot(("a", 1, "chat", "first", "judge"), &json!({}));
        assert!(slot().get_or_try_init(|| async { Err(()) }).await.is_err());
        let runs = std::sync::atomic::AtomicUsize::new(0);
        let check = || async {
            *slot()
                .get_or_init(|| async {
                    runs.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    tokio::task::yield_now().await;
                    false
                })
                .await
        };
        assert_eq!(tokio::join!(check(), check()), (false, false));
        assert_eq!(runs.into_inner(), 1);
    }

    #[test]
    fn isolated_by_customer_snapshot_alias_models_and_candidate_with_absolute_expiry() {
        let cache = Reviews::default();
        let data = json!({"question":"q","answer":"a"});
        let key = ("a", 5, "chat", "first", "judge");
        let original = cache.slot(key, &data);
        assert!(Arc::ptr_eq(&original, &cache.slot(key, &data)));
        for other in [
            ("b", 5, "chat", "first", "judge"),
            ("a", 6, "chat", "first", "judge"),
            ("a", 5, "work", "first", "judge"),
            ("a", 5, "chat", "other", "judge"),
            ("a", 5, "chat", "first", "other"),
        ] {
            assert!(!Arc::ptr_eq(&original, &cache.slot(other, &data)));
        }
        assert!(!Arc::ptr_eq(
            &original,
            &cache.slot(key, &json!({"question":"q","answer":"b"}))
        ));
        for (at, _) in cache.0.lock().unwrap().values_mut() {
            *at -= TTL;
        }
        assert!(!Arc::ptr_eq(&original, &cache.slot(key, &data)));
    }
}

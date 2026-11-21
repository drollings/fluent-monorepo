//! LLM response-cache goldens.
//!
//! Canonical home for every `ResponseCache` golden: the TTL hit/miss,
//! unknown-key miss, per-model isolation, and lazy-eviction assertions
//! moved from `src/common-core/tests/cache.rs`, plus the must-MISS control
//! group (expired entry, cross-model same-text, backend-returns-`None`)
//! and the TTL-boundary lock (`age >= ttl` misses, `age == ttl - 1` hits).
//! Behavior is byte-identical to the removed `common_core::cache` shims
//! (M11 deleted them with the `parity_new_eq_old` dual-path test).
//!
//! Calibration (roadmap §1, M10): cache identity is task-value
//! freshness/identity, not endorsement — a hit is never a correctness
//! vote, and a different model or an expired TTL must miss even on
//! identical text.

use fluent_llm::cache::*;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

type Store = Arc<Mutex<HashMap<String, CachedResponse>>>;

struct MapBackend {
    store: Store,
}

impl fluent_llm::cache::CacheBackend for MapBackend {
    fn fetch(&self, key: &str) -> Option<CachedResponse> {
        self.store.lock().unwrap().get(key).cloned()
    }
    fn persist(&self, key: &str, entry: &CachedResponse) {
        self.store
            .lock()
            .unwrap()
            .insert(key.to_string(), entry.clone());
    }
    fn evict_key(&self, key: &str) {
        self.store.lock().unwrap().remove(key);
    }
    fn evict_all(&self) {
        self.store.lock().unwrap().clear();
    }
}

fn make_cache(store: &Store) -> ResponseCache {
    ResponseCache::over_backend(
        Arc::new(MapBackend {
            store: Arc::clone(store),
        }),
        None,
    )
}

// ── Moved from common-core/tests/cache.rs ─────────────────────────────────

#[test]
fn response_cache_identical_request_hits() {
    let store: Store = Arc::new(Mutex::new(HashMap::new()));
    let cache = make_cache(&store);
    let request_json = r#"{"model":"test","messages":[{"role":"user","content":"hi"}]}"#;
    // Cache miss on first call
    assert!(cache.get("gpt-4", request_json).is_none());
    // Set a response
    cache.set(
        "gpt-4",
        request_json,
        serde_json::json!({"choices": [{"message": {"content": "hello"}}]}),
    );
    // Cache hit on second call
    let hit = cache.get("gpt-4", request_json);
    assert!(hit.is_some(), "expected cache hit");
    assert_eq!(
        hit.unwrap().response_json["choices"][0]["message"]["content"],
        "hello"
    );
}

#[test]
fn response_cache_different_temperature_misses() {
    let store: Store = Arc::new(Mutex::new(HashMap::new()));
    let cache = make_cache(&store);
    let req1 = r#"{"model":"test","messages":[],"temperature":0.5}"#;
    let req2 = r#"{"model":"test","messages":[],"temperature":1.0}"#;
    cache.set("gpt-4", req1, serde_json::json!({"result": "a"}));
    // Different temperature → different cache key → miss
    assert!(cache.get("gpt-4", req2).is_none());
}

#[test]
fn response_cache_ttl_expiry_misses() {
    let store: Store = Arc::new(Mutex::new(HashMap::new()));
    let s_check = Arc::clone(&store);
    let s_store = Arc::clone(&store);
    // Use a 0-second TTL so entries are immediately expired
    let cache = ResponseCache::over_backend(
        Arc::new(MapBackend {
            store: s_check.clone(),
        }),
        Some(std::time::Duration::from_hours(0)),
    );
    let _ = &s_store;
    let request_json = r#"{"model":"test"}"#;
    cache.set(
        "gpt-4",
        request_json,
        serde_json::json!({"result": "stale"}),
    );
    // Should be expired because TTL is 0
    assert!(cache.get("gpt-4", request_json).is_none());
}

#[test]
fn response_cache_corrupted_entry_miss() {
    // The in-memory store wouldn't have "corrupted" entries,
    // but this tests that a None return from the backend is treated as a miss.
    let store: Store = Arc::new(Mutex::new(HashMap::new()));
    let cache = make_cache(&store);
    // No entry stored → should be None
    assert!(cache.get("gpt-4", "anything").is_none());
}

#[test]
fn response_cache_invalidate_key() {
    let store: Store = Arc::new(Mutex::new(HashMap::new()));
    let cache = make_cache(&store);
    let req = r#"{"x":1}"#;
    cache.set("gpt-4", req, serde_json::json!({"result": "data"}));
    assert!(cache.get("gpt-4", req).is_some());
    cache.invalidate_key("gpt-4", req);
    assert!(cache.get("gpt-4", req).is_none());
}

#[test]
fn response_cache_invalidate_all() {
    let store: Store = Arc::new(Mutex::new(HashMap::new()));
    let cache = make_cache(&store);
    cache.set("gpt-4", r#"{"a":1}"#, serde_json::json!({"result": "a"}));
    cache.set("gpt-4", r#"{"b":2}"#, serde_json::json!({"result": "b"}));
    cache.invalidate_all();
    assert!(cache.get("gpt-4", r#"{"a":1}"#).is_none());
    assert!(cache.get("gpt-4", r#"{"b":2}"#).is_none());
}

#[test]
fn response_cache_different_model_different_key() {
    let store: Store = Arc::new(Mutex::new(HashMap::new()));
    let cache = make_cache(&store);
    let req = r#"{"model":"test"}"#;
    cache.set("gpt-4", req, serde_json::json!({"result": "gpt4"}));
    // Same request JSON but different model → different key → miss
    assert!(cache.get("claude-3", req).is_none());
}

// ── Controls: must MISS (freshness/identity, never endorsement) ───────────

#[test]
fn control_expired_cross_model_and_unknown_must_miss() {
    let store: Store = Arc::new(Mutex::new(HashMap::new()));
    // Backdated entry under a real TTL: already expired at write time.
    let now = common_core::time::now_secs();
    let ttl = std::time::Duration::from_mins(1);
    let req = r#"{"model":"test"}"#;
    let stale_key = format!("gpt-4:{}", common_core::hash::sha256_hex(req.as_bytes()));
    store.lock().unwrap().insert(
        stale_key.clone(),
        CachedResponse {
            stored_at_secs: now - 61,
            response_json: serde_json::json!({"result": "stale"}),
        },
    );
    let cache = ResponseCache::over_backend(
        Arc::new(MapBackend {
            store: Arc::clone(&store),
        }),
        Some(ttl),
    );
    // Expired entry must miss …
    assert!(cache.get("gpt-4", req).is_none());
    // … and TTL expiry evicts-on-read: the stale row is deleted via
    // `evict_key` on its first expired read, so it cannot linger.
    assert!(!store.lock().unwrap().contains_key(&stale_key));
    // Cross-model same-text must miss even when fresh.
    cache.set("gpt-4", req, serde_json::json!({"result": "fresh"}));
    assert!(cache.get("claude-3", req).is_none());
    // Unknown key must miss.
    assert!(cache.get("gpt-4", r#"{"never":"stored"}"#).is_none());
}

#[test]
fn control_ttl_boundary_is_locked() {
    // `age >= ttl` misses; well under TTL hits. Locks the `>=` comparison:
    // the edge entry (age == ttl exactly) must miss like any expired entry.
    // (The hit side uses a 10s margin so a wall-clock second rollover
    // between insert and `get` cannot flip it — the miss side is
    // rollover-safe in both directions.)
    let store: Store = Arc::new(Mutex::new(HashMap::new()));
    let now = common_core::time::now_secs();
    let ttl_secs = 60u64;
    for (req, age) in [("edge-req", ttl_secs), ("inside-req", ttl_secs - 10)] {
        let key = format!("m:{}", common_core::hash::sha256_hex(req.as_bytes()));
        store.lock().unwrap().insert(
            key,
            CachedResponse {
                stored_at_secs: now - age,
                response_json: serde_json::json!({"req": req}),
            },
        );
    }
    let cache = ResponseCache::over_backend(
        Arc::new(MapBackend {
            store: Arc::clone(&store),
        }),
        Some(std::time::Duration::from_secs(ttl_secs)),
    );
    assert!(
        cache.get("m", "edge-req").is_none(),
        "age == ttl must miss (>= comparison)"
    );
    assert!(
        cache.get("m", "inside-req").is_some(),
        "age == ttl - 10 must hit"
    );
}

#[test]
fn control_key_format_is_model_colon_sha256() {
    // The one `"{model}:…"` key format: `model:sha256_hex(request bytes)`.
    let store: Store = Arc::new(Mutex::new(HashMap::new()));
    let cache = make_cache(&store);
    let req = r#"{"model":"test","messages":[]}"#;
    cache.set("gpt-4", req, serde_json::json!({"result": "a"}));
    let want = format!("gpt-4:{}", common_core::hash::sha256_hex(req.as_bytes()));
    let keys: Vec<String> = store.lock().unwrap().keys().cloned().collect();
    assert_eq!(keys, vec![want]);
}

#[test]
fn memory_backend_invalidate_all_really_clears() {
    // The bundled memory backend must honor `invalidate_all` exactly —
    // a prior no-op here silently kept stale completions servable.
    let cache = ResponseCache::in_memory(16, None).expect("capacity");
    cache.set("gpt-4", r#"{"a":1}"#, serde_json::json!({"result": "a"}));
    cache.set("gpt-4", r#"{"b":2}"#, serde_json::json!({"result": "b"}));
    assert!(cache.get("gpt-4", r#"{"a":1}"#).is_some());
    cache.invalidate_all();
    assert!(cache.get("gpt-4", r#"{"a":1}"#).is_none());
    assert!(cache.get("gpt-4", r#"{"b":2}"#).is_none());
    // Cleared cache stays writable.
    cache.set("gpt-4", r#"{"c":3}"#, serde_json::json!({"result": "c"}));
    assert!(cache.get("gpt-4", r#"{"c":3}"#).is_some());
}

#[test]
fn memory_backend_clear_survives_lru_pressure() {
    // Fill past capacity so LRU eviction fires, then clear: every key
    // must miss (no side-set leak keeps phantom entries), and the cache
    // stays writable. Guards the old side-set design, where pressure-
    // evicted keys lingered in tracking state.
    let cache = ResponseCache::in_memory(4, None).expect("capacity");
    for i in 0..10 {
        let req = format!(r#"{{"n":{i}}}"#);
        cache.set("gpt-4", &req, serde_json::json!({"n": i}));
    }
    cache.invalidate_all();
    for i in 0..10 {
        let req = format!(r#"{{"n":{i}}}"#);
        assert!(
            cache.get("gpt-4", &req).is_none(),
            "key {i} must miss after clear"
        );
    }
    cache.set("gpt-4", r#"{"fresh":1}"#, serde_json::json!({"ok": true}));
    assert!(cache.get("gpt-4", r#"{"fresh":1}"#).is_some());
}

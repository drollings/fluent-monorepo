#![allow(unused_imports)]
use fluent_wvr::prelude::*;
#[allow(unused_imports)]
use fluent_wvr::store::*;
use fluent_wvr::{FieldError, WvrComponent, WvrDescribable, WvrFieldAccess, WvrWorkUnit};

use std::sync::mpsc;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

#[test]
fn store_roundtrips_typed_values_without_serde() {
    let store = OutputStore::default();
    store.set("count", 42_i64);
    store.set("label", "hello".to_string());
    store.set("flag", true);

    assert_eq!(store.get::<i64>("count").as_deref(), Some(&42));
    assert_eq!(
        store.get::<String>("label").as_deref(),
        Some(&"hello".to_string())
    );
    assert_eq!(store.get::<bool>("flag").as_deref(), Some(&true));
    assert_eq!(store.len(), 3);
}

#[test]
fn store_type_mismatch_and_missing_key_yield_none() {
    let store = OutputStore::default();
    store.set("count", 42_i64);

    assert_eq!(store.get::<i64>("count").as_deref(), Some(&42));
    assert_eq!(store.get::<u32>("count"), None, "wrong T must be None");
    assert_eq!(store.get::<i64>("missing"), None);
    assert!(store.contains_key("count"));
    assert!(!store.contains_key("missing"));
}

#[test]
fn store_overwrite_and_remove() {
    let store = OutputStore::default();
    store.set("x", 1_i32);
    store.set("x", 2_i32);
    assert_eq!(store.get::<i32>("x").as_deref(), Some(&2));

    assert!(store.remove("x"));
    assert!(!store.contains_key("x"));
    assert!(!store.remove("x"));
    assert!(store.is_empty(), "fresh store holds nothing");
}

#[test]
fn store_clone_shares_the_map() {
    // Shared-handoff semantics: a unit's write through its context clone
    // is visible to the registrant's clone (no snapshot isolation).
    let store = OutputStore::default();
    store.set("count", 42_i64);
    let cloned = store.clone();
    assert_eq!(cloned.get::<i64>("count").as_deref(), Some(&42));
    cloned.set("count", 43_i64);
    assert_eq!(
        store.get::<i64>("count").as_deref(),
        Some(&43),
        "writes through a clone are visible to the original"
    );
    cloned.remove("count");
    assert_eq!(store.get::<i64>("count"), None);
}

#[test]
fn store_debug_lists_keys() {
    let store = OutputStore::default();
    store.set("k", 1_u8);
    let debug = format!("{store:?}");
    assert!(debug.contains("k"), "debug should list keys, got: {debug}");
}

#[test]
fn store_clear_empties_through_shared_refs() {
    let store = OutputStore::default();
    store.set("k", 1_u8);
    let cloned = store.clone();
    store.clear();
    assert!(store.is_empty(), "fresh store holds nothing");
    assert!(cloned.is_empty(), "clear is visible through clones");
}

#[test]
fn stored_arc_handle_reads_back_double_wrapped() {
    use std::sync::{Arc, Mutex};
    // Discipline pin: the store wraps every value in an `Arc`, so a stored
    // shared handle (`Arc<Mutex<_>>`) reads back double-wrapped. Consumers
    // of shared handles must `get` the `Arc` type and unwrap one layer —
    // asking for the inner type silently yields `None` (a dependency miss,
    // never a partial read).
    let store = OutputStore::default();
    store.set("state", Arc::new(Mutex::new(7_i32)));
    assert!(store.get::<Mutex<i32>>("state").is_none());
    let both = store
        .get::<Arc<Mutex<i32>>>("state")
        .expect("double-wrapped");
    let inner: Arc<Mutex<i32>> = (*both).clone();
    assert_eq!(*inner.lock().unwrap(), 7);
}

/// A last-reference payload whose destructor reenters the store through a
/// clone: it records that it ran, reports what the key holds *now*, and
/// writes its own note. Dropping the displaced value while the write lock
/// is held deadlocks this reentry; dropping outside the lock lets the
/// destructor observe the new store state.
struct Reentrant {
    store: OutputStore,
    key: &'static str,
    dropped: Arc<AtomicUsize>,
    observed: mpsc::SyncSender<Option<Arc<i32>>>,
}

impl Drop for Reentrant {
    fn drop(&mut self) {
        self.dropped.fetch_add(1, Ordering::SeqCst);
        // Bounded witness: the channel is buffered, so this send never
        // blocks even if the test already gave up waiting.
        let seen = self.store.get::<i32>(self.key);
        let _ = self.observed.try_send(seen);
        self.store.set("drop-note", 7_i32);
    }
}

/// Run `op` on a worker and bound the wait: pre-fix the destructor's
/// reentry deadlocks under the write lock, so an unbounded join would hang
/// the suite instead of reporting the hazard.
fn run_bounded(store: &OutputStore, op: impl FnOnce(OutputStore) + Send + 'static) {
    let (done_tx, done_rx) = mpsc::sync_channel::<()>(1);
    let worker_store = store.clone();
    std::thread::spawn(move || {
        op(worker_store);
        let _ = done_tx.try_send(());
    });
    done_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("store op must complete: destructor reentry deadlocked under the write lock");
}

#[test]
fn store_replace_drops_displaced_value_outside_lock() {
    let store = OutputStore::default();
    let dropped = Arc::new(AtomicUsize::new(0));
    let (tx, rx) = mpsc::sync_channel(1);
    store.set(
        "x",
        Reentrant {
            store: store.clone(),
            key: "x",
            dropped: Arc::clone(&dropped),
            observed: tx,
        },
    );
    run_bounded(&store, |s| s.set("x", 99_i32));
    assert_eq!(dropped.load(Ordering::SeqCst), 1, "old value dropped once");
    // The destructor ran after the replacement landed, through a clone.
    let seen = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("destructor observation");
    assert_eq!(
        seen.as_deref(),
        Some(&99),
        "destructor observes the new store state"
    );
    assert_eq!(
        store.get::<i32>("drop-note").as_deref(),
        Some(&7),
        "destructor's own write lands"
    );
}

#[test]
fn store_remove_drops_last_reference_outside_lock() {
    let store = OutputStore::default();
    let dropped = Arc::new(AtomicUsize::new(0));
    let (tx, rx) = mpsc::sync_channel(1);
    store.set(
        "x",
        Reentrant {
            store: store.clone(),
            key: "x",
            dropped: Arc::clone(&dropped),
            observed: tx,
        },
    );
    run_bounded(&store, |s| {
        assert!(s.remove("x"));
    });
    assert_eq!(
        dropped.load(Ordering::SeqCst),
        1,
        "removed value dropped once"
    );
    let seen = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("destructor observation");
    assert!(
        seen.is_none(),
        "destructor observes the removal, got {seen:?}"
    );
    assert_eq!(
        store.get::<i32>("drop-note").as_deref(),
        Some(&7),
        "destructor's own write lands"
    );
}

#[test]
fn store_clear_drops_values_outside_lock() {
    let store = OutputStore::default();
    let dropped = Arc::new(AtomicUsize::new(0));
    let (tx, rx) = mpsc::sync_channel(2);
    for key in ["a", "b"] {
        store.set(
            key,
            Reentrant {
                store: store.clone(),
                key,
                dropped: Arc::clone(&dropped),
                observed: tx.clone(),
            },
        );
    }
    run_bounded(&store, |s| s.clear());
    assert_eq!(
        dropped.load(Ordering::SeqCst),
        2,
        "both values dropped once"
    );
    for _ in 0..2 {
        let seen = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("destructor observation");
        assert!(
            seen.is_none(),
            "destructor observes the clear, got {seen:?}"
        );
    }
    assert!(store.get::<i32>("a").is_none(), "clear removed the entries");
    assert!(store.get::<i32>("b").is_none(), "clear removed the entries");
    assert_eq!(
        store.get::<i32>("drop-note").as_deref(),
        Some(&7),
        "destructor writes land after the clear"
    );
}

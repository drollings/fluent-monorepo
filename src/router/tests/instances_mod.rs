use super::stub::{StubHandler, StubServer};
use super::*;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use crate::config::InstanceProfile;

use serde_json::Value;

fn profile(name: &str, group: &str) -> InstanceProfile {
    InstanceProfile {
        embedding: None,
        name: Some(name.into()),
        group: Some(group.into()),
        count: 1,
        num_ctx: 16384,
        parallel: None,
        pinned: false,
        no_sleep: false,
        sleep_idle_seconds: None,
        default: false,
        resume: false,
        params: None,
        max_ctx: None,
        session: false,
    }
}

fn assert_round_trip(profiles: &[InstanceProfile]) {
    let s = instance_grammar_string(profiles);
    let reparsed: Vec<InstanceProfile> = s
        .split(',')
        .filter(|p| !p.is_empty())
        .map(|p| parse_one(p).into_instance_profile())
        .collect();
    assert_eq!(reparsed.len(), profiles.len());
    for (a, b) in profiles.iter().zip(reparsed.iter()) {
        assert_eq!(a.name.as_deref(), b.name.as_deref());
        assert_eq!(a.group.as_deref(), b.group.as_deref());
        assert_eq!(a.num_ctx, b.num_ctx);
        assert_eq!(a.parallel, b.parallel);
        assert_eq!(a.pinned, b.pinned);
        assert_eq!(a.no_sleep, b.no_sleep);
        assert_eq!(a.default, b.default);
    }
}

// A minimal fork-parser equivalent used only to validate round-trip shape.
#[derive(Default)]
struct Raw {
    name: String,
    group: Option<String>,
    ctx: u64,
    parallel: u32,
    pinned: bool,
    no_sleep: bool,
    sleep: Option<i32>,
    default: bool,
}

impl Raw {
    fn into_instance_profile(self) -> InstanceProfile {
        let group = self.group.clone().unwrap_or_else(|| self.name.clone());
        InstanceProfile {
            embedding: None,
            name: Some(self.name),
            group: Some(group),
            count: 1,
            num_ctx: self.ctx,
            parallel: if self.parallel > 0 {
                Some(self.parallel)
            } else {
                None
            },
            pinned: self.pinned,
            no_sleep: self.no_sleep,
            sleep_idle_seconds: self.sleep,
            default: self.default,
            resume: false,
            params: None,
            max_ctx: None,
            session: false,
        }
    }
}

fn parse_one(spec: &str) -> Raw {
    let mut comps = spec.split(':');
    let mut raw = Raw {
        name: comps.next().unwrap_or_default().to_string(),
        ..Default::default()
    };
    for comp in comps {
        if comp == "pinned" {
            raw.pinned = true;
        } else if comp == "default" {
            raw.default = true;
        } else if let Some(v) = comp.strip_prefix("group=") {
            raw.group = Some(v.to_string());
        } else if let Some(v) = comp.strip_prefix("ctx=") {
            raw.ctx = v.parse().unwrap();
        } else if let Some(v) = comp.strip_prefix("parallel=") {
            raw.parallel = v.parse().unwrap();
        } else if let Some(v) = comp.strip_prefix("sleep=") {
            raw.sleep = Some(v.parse().unwrap());
        }
    }
    raw
}

#[test]
fn grammar_matches_reference_deployment() {
    let swarm = InstanceProfile {
        embedding: None,
        name: Some("swarm".into()),
        group: Some("swarm".into()),
        count: 3,
        num_ctx: 16384,
        parallel: None,
        pinned: true,
        no_sleep: true,
        sleep_idle_seconds: None,
        default: false,
        resume: false,
        params: None,
        max_ctx: None,
        session: false,
    };
    // Expand the count as instance_profiles() would.
    let profiles: Vec<InstanceProfile> = (0..3)
        .map(|i| InstanceProfile {
            name: Some(format!("swarm-{i}")),
            group: Some("swarm".into()),
            ..swarm.clone()
        })
        .collect();
    assert_eq!(
        instance_grammar_string(&profiles),
        "swarm-0:group=swarm:ctx=16384:pinned,swarm-1:group=swarm:ctx=16384:pinned,swarm-2:group=swarm:ctx=16384:pinned"
    );
}

#[test]
fn grammar_matches_reference_ledger_scratch() {
    let ledger = InstanceProfile {
        name: Some("ledger".into()),
        group: None,
        num_ctx: 131072,
        pinned: true,
        default: true,
        resume: false,
        ..profile("x", "x")
    };
    let scratch = InstanceProfile {
        name: Some("scratch".into()),
        group: None,
        num_ctx: 131072,
        sleep_idle_seconds: Some(30),
        ..profile("x", "x")
    };
    assert_eq!(
        instance_grammar_string(&[ledger, scratch]),
        // `sleep` is a sidecar eviction hint only - never emitted (the
        // branch has no auto-sleep).
        "ledger:ctx=131072:pinned:default,scratch:ctx=131072"
    );
}

#[test]
fn round_trip_preserves_shape() {
    let profiles = vec![
        profile("swarm0", "swarm"),
        profile("ledger", "ledger"),
        profile("scratch", "scratch"),
    ];
    assert_round_trip(&profiles);
}

#[test]
fn pinned_emits_only_pinned_flag() {
    // A pinned profile with a positive declared sleep emits only `:pinned`
    // (sleep is never forwarded - it is a sidecar eviction hint).
    let pinned = InstanceProfile {
        name: Some("p".into()),
        group: Some("p".into()),
        num_ctx: 0,
        pinned: true,
        sleep_idle_seconds: Some(30),
        ..profile("x", "x")
    };
    assert_eq!(instance_grammar_string(&[pinned]), "p:pinned");
}

#[test]
fn sleep_is_never_emitted() {
    // `sleep`/`no_sleep` are config eviction hints only; the grammar has no
    // sleep component (the minimal branch has no auto-sleep).
    let with_sleep = InstanceProfile {
        name: Some("a".into()),
        group: Some("a".into()),
        num_ctx: 0,
        sleep_idle_seconds: Some(5),
        ..profile("x", "x")
    };
    assert_eq!(instance_grammar_string(&[with_sleep]), "a");
    let warm = InstanceProfile {
        name: Some("b".into()),
        group: Some("b".into()),
        num_ctx: 0,
        no_sleep: true,
        ..profile("x", "x")
    };
    assert_eq!(instance_grammar_string(&[warm]), "b");
    let absent = InstanceProfile {
        name: Some("c".into()),
        group: Some("c".into()),
        num_ctx: 0,
        ..profile("x", "x")
    };
    assert_eq!(instance_grammar_string(&[absent]), "c");
}

#[test]
fn validates_duplicate_names() {
    let a = profile("dup", "g1");
    let b = profile("dup", "g2");
    assert!(validate_instances(&[a, b]).is_err());
}

#[test]
fn validates_group_name_collision() {
    let a = profile("foo", "bar");
    let b = profile("bar", "baz");
    assert!(validate_instances(&[a, b]).is_err());
}

#[test]
fn allows_group_equals_own_name() {
    let a = profile("foo", "foo");
    let b = profile("bar", "bar");
    assert!(validate_instances(&[a, b]).is_ok());
}

fn sidecar_policy() -> crate::config::SidecarConfig {
    crate::config::SidecarConfig {
        poll_interval_s: 5,
        vram_low_watermark_bytes: 1024,
        evict_batch: 2,
        vram_total_bytes: Some(10000),
        minimum_remaining_vram: Some(2000),
        slot_save_path: Some("/srv/slots".into()),
        resume_ttl_s: None,
        snapshot_ttl_s: None,
        snapshot_budget_bytes: None,
        api_key_env: None,
        liveness_poll_interval_s: 30,
        liveness_failures_before_restart: 3,
        max_restarts: 5,
        onnx_working_set_budget_bytes: None,
        server_state_path: None,
    }
}

fn instance_info(id: &str, group: &str, pinned: bool, last_used: i64) -> InstanceInfo {
    InstanceInfo {
        id: id.into(),
        aliases: vec![],
        group: group.into(),
        n_ctx: 16384,
        parallel: 1,
        pinned,
        is_default: false,
        resume: false,
        state: "loaded".into(),
        model_bytes: 0,
        context_bytes: 262144,
        compute_bytes: 1048576,
        total_bytes: 1310720,
        vram_bytes: 1000,
        last_used,
    }
}

fn management_base(endpoint: &str) -> String {
    super::management_base_url(endpoint)
}

#[test]
fn management_base_url_strips_chat_completions_suffix() {
    assert_eq!(
        management_base("http://localhost:8080/v1/chat/completions"),
        "http://localhost:8080"
    );
    assert_eq!(
        management_base("http://localhost:8080/chat/completions"),
        "http://localhost:8080"
    );
    assert_eq!(
        management_base("http://localhost:8080/v1"),
        "http://localhost:8080/v1"
    );
}

#[tokio::test]
async fn client_list_parses_envelope_and_bare_array() {
    let handler: StubHandler = Arc::new(|method, path, _body| {
        if method == "GET" && path == "/instances" {
            (
                    200,
                    serde_json::json!({
                        "instances": [
                            instance_info("swarm0", "swarm", false, 5),
                            instance_info("ledger", "ledger", true, 1),
                        ],
                        "snapshots": [],
                        "total": { "model": 115343360, "context": 524288, "compute": 2097152, "total": 118226080 },
                    })
                    .to_string(),
                )
        } else {
            (404, r#"{"error":{"message":"not found"}}"#.into())
        }
    });
    let stub = StubServer::start(handler);
    let client = InstanceClient::new(reqwest::Client::new(), stub.base_url(), None);

    let list = client.list().await.expect("list");
    assert_eq!(list.instances.len(), 2);
    assert_eq!(list.instances[0].id, "swarm0");
    assert_eq!(list.instances[0].group, "swarm");
    assert!(list.instances[1].pinned);
    assert_eq!(list.total.total, 118226080);
    assert_eq!(list.total.model, 115343360);
}

#[tokio::test]
async fn client_mutating_calls_hit_expected_paths() {
    let requests_c = Arc::new(std::sync::Mutex::new(Vec::<(String, String)>::new()));
    let handler: StubHandler = Arc::new(move |method, path, _body| {
        requests_c
            .lock()
            .unwrap()
            .push((method.into(), path.into()));
        if path.ends_with("/snapshots") {
            (200, "[]".into())
        } else {
            (200, "{}".into())
        }
    });
    let stub = StubServer::start(handler);
    let client = InstanceClient::new(reqwest::Client::new(), stub.base_url(), None);

    client
        .create("work", "swarm", 32768, Some(2), true, true, None)
        .await
        .expect("create");
    client.destroy("work", false).await.expect("destroy");
    client.destroy("work", true).await.expect("destroy force");
    client.pin("work").await.expect("pin");
    client.unpin("work").await.expect("unpin");
    client.resize("work", 49152).await.expect("resize");
    client
        .save_snapshot("work", "readfiles")
        .await
        .expect("save");
    client
        .delete_snapshot("work", "readfiles")
        .await
        .expect("delete");
    client.list_snapshots("work").await.expect("list snapshots");

    let recorded = stub.recorded();
    assert_eq!(recorded.len(), 9);
    let paths: Vec<&str> = recorded.iter().map(|(_, p, _)| p.as_str()).collect();
    assert!(paths.contains(&"/instances"));
    assert!(paths.contains(&"/instances/work"));
    assert!(paths.contains(&"/instances/work?force=true"));
    assert!(paths.contains(&"/instances/work/pin"));
    assert!(paths.contains(&"/instances/work/unpin"));
    assert!(paths.contains(&"/instances/work/resize"));
    assert!(paths.contains(&"/instances/work/snapshot"));
    assert!(paths.contains(&"/instances/work/snapshot/readfiles"));
    assert!(paths.contains(&"/instances/work/snapshots"));
    // create body carries the declared fields.
    let create_req = recorded
        .iter()
        .find(|(m, p, _)| m == "POST" && p == "/instances")
        .unwrap();
    let body: serde_json::Value = serde_json::from_str(&create_req.2).unwrap();
    assert_eq!(body["name"], "work");
    assert_eq!(body["group"], "swarm");
    assert_eq!(body["ctx_size"], 32768);
    assert_eq!(body["parallel"], 2);
    assert_eq!(body["pinned"], true);
}

#[tokio::test]
async fn client_snapshot_wire_is_per_instance() {
    let handler: StubHandler = Arc::new(|method, path, _body| {
        if method == "GET" && path == "/instances/work/snapshots" {
            (
                    200,
                    serde_json::json!({
                        "snapshots": [
                            { "name": "snap1", "size": 32, "mtime": 7, "n_ctx_seq": 2048, "instance": "work" },
                            { "name": "legacy", "size": 32, "mtime": 7, "n_ctx_seq": 2048, "instance": null },
                            { "name": "bare", "size": 32 },
                        ],
                    })
                    .to_string(),
                )
        } else if method == "POST" && path == "/instances/work/snapshot" {
            (201, r#"{"success":true}"#.into())
        } else {
            (404, r#"{"error":{"message":"not found"}}"#.into())
        }
    });
    let stub = StubServer::start(handler);
    let client = InstanceClient::new(reqwest::Client::new(), stub.base_url(), None);

    // Instance-tagged, legacy-null, and bare entries all parse.
    let listed = client.list_snapshots("work").await.expect("list");
    assert_eq!(listed.len(), 3);
    assert_eq!(listed[0].name, "snap1");
    assert_eq!(listed[0].instance.as_deref(), Some("work"));
    assert_eq!(listed[0].n_ctx_seq, 2048);
    assert_eq!(listed[1].name, "legacy");
    assert!(listed[1].instance.is_none());
    assert_eq!(listed[2].name, "bare");
    assert!(listed[2].instance.is_none());

    // Explicit slot and default-slot saves carry id_slot on the wire.
    client
        .save_snapshot_slot("work", "snap1", 2)
        .await
        .expect("save slot");
    client
        .save_snapshot("work", "snap1")
        .await
        .expect("save default");
    let saves: Vec<serde_json::Value> = stub
        .recorded()
        .into_iter()
        .filter(|(m, p, _)| m == "POST" && p == "/instances/work/snapshot")
        .map(|(_, _, b)| serde_json::from_str(&b).unwrap())
        .collect();
    assert_eq!(saves.len(), 2);
    assert_eq!(saves[0]["name"], "snap1");
    assert_eq!(saves[0]["id_slot"], 2);
    assert_eq!(saves[1]["id_slot"], 0);
}

#[tokio::test]
async fn client_classifies_409_duplicate_and_5xx_transient() {
    let handler: StubHandler = Arc::new(|method, path, _body| {
        if path == "/instances" && method == "POST" {
            (409, r#"{"error":{"message":"duplicate"}}"#.into())
        } else if path == "/instances/boom" {
            (507, r#"{"error":{"message":"oom"}}"#.into())
        } else {
            (404, r#"{"error":{"message":"not found"}}"#.into())
        }
    });
    let stub = StubServer::start(handler);
    let client = InstanceClient::new(reqwest::Client::new(), stub.base_url(), None);

    let dup = client
        .create("dup", "g", 16384, None, false, false, None)
        .await;
    assert!(dup.unwrap_err().is_duplicate());

    let transient = client.destroy("boom", false).await.unwrap_err();
    assert!(transient.is_retryable());
    assert!(transient.is_evict_trigger());

    let rejected = client.destroy("missing", false).await.unwrap_err();
    assert!(matches!(rejected, InstanceError::Rejected { .. }));
}

#[tokio::test]
async fn client_abort_posts_slot_id_and_defaults_to_zero() {
    let seen: Arc<std::sync::Mutex<Vec<(String, String, String)>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen2 = seen.clone();
    let handler: StubHandler = Arc::new(move |method, path, body| {
        seen2
            .lock()
            .unwrap()
            .push((method.into(), path.into(), body.into()));
        (200, "{}".into())
    });
    let stub = StubServer::start(handler);
    let client = InstanceClient::new(reqwest::Client::new(), stub.base_url(), None);

    client.abort(Some(3)).await.expect("abort slot 3");
    client.abort(None).await.expect("abort default slot");

    let recorded = stub.recorded();
    let aborts: Vec<&(String, String, String)> = recorded
        .iter()
        .filter(|(m, p, _)| m == "POST" && p == "/abort")
        .collect();
    assert_eq!(aborts.len(), 2, "one /abort POST per call");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&aborts[0].2).unwrap()["id_slot"],
        3,
        "explicit id_slot forwarded"
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&aborts[1].2).unwrap()["id_slot"],
        0,
        "absent id_slot defaults to 0"
    );
}

#[tokio::test]
async fn client_talks_directly_to_its_server() {
    // The client targets one spawned server directly: no `model` in the
    // create body and no `?model=` on per-instance ops (the llama.cpp
    // router mode is never used - Coral Router owns the processes).
    let seen: Arc<std::sync::Mutex<Vec<(String, String, String)>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen2 = seen.clone();
    let handler: StubHandler = Arc::new(move |method, path, body| {
        seen2
            .lock()
            .unwrap()
            .push((method.into(), path.into(), body.into()));
        (200, "{}".into())
    });
    let stub = StubServer::start(handler);
    let client = InstanceClient::new(reqwest::Client::new(), stub.base_url(), None);

    client
        .create("swarm-0", "swarm", 16384, Some(1), false, false, None)
        .await
        .unwrap();
    client.destroy("swarm-0", false).await.unwrap();
    client.resize("swarm-0", 32768).await.unwrap();

    let rec = seen.lock().unwrap();
    let create = rec
        .iter()
        .find(|(m, p, _)| m == "POST" && p == "/instances")
        .expect("create recorded");
    let body: Value = serde_json::from_str(&create.2).unwrap();
    assert!(
        body.get("model").is_none(),
        "no router-routing model in the create body"
    );
    assert!(
        rec.iter().all(|(_, p, _)| !p.contains("model=")),
        "no ?model= routing query on per-instance ops"
    );
}

#[tokio::test]
async fn reconcile_creates_missing_pinned_and_resizes_n_ctx_drift() {
    // Server already has ledger (correct) and swarm0 (wrong n_ctx); swarm1
    // is missing entirely.
    let existing = [
        instance_info("ledger", "ledger", true, 1),
        instance_info("swarm0", "swarm", true, 5),
    ];
    let handler: StubHandler = Arc::new(move |method, path, _body| {
        if method == "GET" && path == "/instances" {
            (200, serde_json::to_string(&existing).unwrap())
        } else {
            (200, "{}".into())
        }
    });
    let stub = StubServer::start(handler);
    let client = InstanceClient::new(reqwest::Client::new(), stub.base_url(), None);

    // Profiles: ledger (pinned, n_ctx 131072), swarm0 + swarm1 (group swarm,
    // n_ctx 16384). swarm1 is unpinned -> deferred to on-demand creation.
    let profiles = vec![
        InstanceProfile {
            embedding: None,
            name: Some("ledger".into()),
            group: Some("ledger".into()),
            count: 1,
            num_ctx: 131072,
            parallel: None,
            pinned: true,
            no_sleep: false,
            sleep_idle_seconds: None,
            default: true,
            resume: false,
            params: None,
            max_ctx: None,
            session: false,
        },
        InstanceProfile {
            embedding: None,
            name: Some("swarm0".into()),
            group: Some("swarm".into()),
            count: 1,
            num_ctx: 16384,
            parallel: None,
            pinned: true,
            no_sleep: true,
            sleep_idle_seconds: None,
            default: false,
            resume: false,
            params: None,
            max_ctx: None,
            session: false,
        },
        InstanceProfile {
            embedding: None,
            name: Some("swarm1".into()),
            group: Some("swarm".into()),
            count: 1,
            num_ctx: 16384,
            parallel: None,
            pinned: false,
            no_sleep: true,
            sleep_idle_seconds: None,
            default: false,
            resume: false,
            params: None,
            max_ctx: None,
            session: false,
        },
    ];
    let manager = InstanceManager::new("base", client, profiles, sidecar_policy());
    manager.reconcile().await.expect("reconcile");

    let recorded = stub.recorded();
    // One resize (swarm0 ctx drift). No POST: swarm1 is unpinned and
    // deferred, and every pinned profile already exists.
    let creates = recorded
        .iter()
        .filter(|(m, p, _)| m == "POST" && p == "/instances")
        .count();
    let resizes = recorded
        .iter()
        .filter(|(_, p, _)| p.ends_with("/resize"))
        .count();
    assert_eq!(creates, 0, "unpinned swarm1 deferred to on-demand creation");
    assert_eq!(resizes, 1, "n_ctx drift triggers exactly one resize");
    assert_eq!(
        recorded
            .iter()
            .filter(|(_, p, _)| p.ends_with("/resize"))
            .map(|(_, p, _)| p.as_str())
            .next(),
        Some("/instances/ledger/resize"),
        "ledger's n_ctx drift (131072 profile vs 16384 present) is resized"
    );
}

#[tokio::test]
async fn ensure_instance_creates_missing_unpinned_on_demand() {
    // Server is empty; `scratch` is configured but unpinned -> absent at
    // boot, created on demand by ensure_instance.
    let handler: StubHandler = Arc::new(move |method, path, _body| {
        if method == "GET" && path == "/instances" {
            (
                200,
                r#"{"instances":[],"snapshots":[],"total":{"total":0}}"#.into(),
            )
        } else {
            (201, "{}".into())
        }
    });
    let stub = StubServer::start(handler);
    let client = InstanceClient::new(reqwest::Client::new(), stub.base_url(), None);
    let profiles = vec![InstanceProfile {
        embedding: None,
        name: Some("scratch".into()),
        group: Some("scratch".into()),
        count: 1,
        num_ctx: 131072,
        parallel: None,
        pinned: false,
        no_sleep: false,
        sleep_idle_seconds: Some(1),
        default: false,
        resume: false,
        params: None,
        max_ctx: None,
        session: false,
    }];
    let manager = InstanceManager::new("base", client, profiles, sidecar_policy());
    manager
        .ensure_instance("scratch")
        .await
        .expect("ensure_instance");

    let recorded = stub.recorded();
    let creates: Vec<&(String, String, String)> = recorded
        .iter()
        .filter(|(m, p, _)| m == "POST" && p == "/instances")
        .collect();
    assert_eq!(creates.len(), 1, "scratch created on demand");
    let body: serde_json::Value = serde_json::from_str(&creates[0].2).unwrap();
    assert_eq!(body["name"], "scratch");
    assert_eq!(body["group"], "scratch");
}

#[tokio::test]
async fn ensure_instance_restores_from_resume_snapshot() {
    // The ledger was pressure-evicted (pinned, snapshotted as
    // `ledger-resume`, server reloaded): recreating it must pass
    // `snapshot=ledger-resume` so the context resumes where it left off —
    // no session/resume flags required, the fork-side snapshot is the signal.
    // Without one, creation is a fresh window (no `snapshot` key at all).
    let handler: StubHandler = Arc::new(move |method, path, _body| {
        if method == "GET" && path == "/instances" {
            (
                200,
                r#"{"instances":[],"snapshots":[],"total":{"total":0}}"#.into(),
            )
        } else if method == "GET" && path == "/instances/ledger/snapshots" {
            (
                200,
                r#"{"snapshots":[{"name":"ledger-resume","instance":"ledger","size":100,"mtime":1}]}"#.into(),
            )
        } else if method == "GET" {
            (200, r#"{"snapshots":[]}"#.into())
        } else {
            (201, "{}".into())
        }
    });
    let stub = StubServer::start(handler);
    let client = InstanceClient::new(reqwest::Client::new(), stub.base_url(), None);
    let profiles = vec![InstanceProfile {
        embedding: None,
        name: Some("ledger".into()),
        group: Some("ledger".into()),
        count: 1,
        num_ctx: 262144,
        parallel: None,
        pinned: true,
        no_sleep: false,
        sleep_idle_seconds: None,
        default: false,
        resume: false,
        params: None,
        max_ctx: None,
        session: false,
    }];
    let manager = InstanceManager::new("base", client, profiles, sidecar_policy());
    manager
        .ensure_instance("ledger")
        .await
        .expect("ensure_instance");

    let recorded = stub.recorded();
    let creates: Vec<&(String, String, String)> = recorded
        .iter()
        .filter(|(m, p, _)| m == "POST" && p == "/instances")
        .collect();
    assert_eq!(creates.len(), 1, "ledger recreated");
    let body: serde_json::Value = serde_json::from_str(&creates[0].2).unwrap();
    assert_eq!(
        body["snapshot"], "ledger-resume",
        "recreation restores the resume snapshot: {body}"
    );

    // No resume snapshot fork-side -> fresh window, no `snapshot` key.
    assert!(
        manager.resume_snapshot_for("missing").await.is_none(),
        "absent snapshots resolve to no restore point"
    );
}

#[tokio::test]
async fn ensure_instance_skips_when_already_present_or_unknown() {
    let handler: StubHandler = Arc::new(move |method, path, _body| {
        if method == "GET" && path == "/instances" {
            (
                200,
                serde_json::to_string(&[instance_info("scratch", "scratch", false, 7)]).unwrap(),
            )
        } else {
            (200, "{}".into())
        }
    });
    let stub = StubServer::start(handler);
    let client = InstanceClient::new(reqwest::Client::new(), stub.base_url(), None);
    let profiles = vec![InstanceProfile {
        embedding: None,
        name: Some("scratch".into()),
        group: Some("scratch".into()),
        count: 1,
        num_ctx: 131072,
        parallel: None,
        pinned: false,
        no_sleep: false,
        sleep_idle_seconds: None,
        default: false,
        resume: false,
        params: None,
        max_ctx: None,
        session: false,
    }];
    let manager = InstanceManager::new("base", client, profiles, sidecar_policy());
    // Already present -> no create.
    manager.ensure_instance("scratch").await.expect("present");
    // Unknown name -> nothing to create, no error.
    manager
        .ensure_instance("nope")
        .await
        .expect("unknown is a no-op");
    let recorded = stub.recorded();
    assert!(
        recorded.iter().all(|(m, _, _)| m != "POST"),
        "no create when already present or unknown: {recorded:?}"
    );
}

#[tokio::test]
async fn list_accepts_wrapped_instances_object() {
    // The fork returns GET /instances as {"instances":[...]}; list() must
    // unwrap it (it also tolerates a bare array).
    let existing = [
        instance_info("ledger", "ledger", true, 1),
        instance_info("swarm0", "swarm", false, 5),
    ];
    let payload = serde_json::json!({ "instances": existing });
    let payload_str = payload.to_string();
    let handler: StubHandler = Arc::new(move |method, path, _body| {
        if method == "GET" && path == "/instances" {
            (200, payload_str.clone())
        } else {
            (404, "{}".into())
        }
    });
    let stub = StubServer::start(handler);
    let client = InstanceClient::new(reqwest::Client::new(), stub.base_url(), None);
    let list = client.list().await.expect("list parses wrapped shape");
    assert_eq!(list.instances.len(), 2);
    assert_eq!(list.instances[0].id, "ledger");
}

#[tokio::test]
async fn reconcile_tolerates_duplicate_create() {
    let handler: StubHandler = Arc::new(|method, path, _body| {
        if method == "GET" && path == "/instances" {
            (200, "[]".into())
        } else if method == "POST" && path == "/instances" {
            // A concurrent reconciler created it first.
            (409, "{}".into())
        } else {
            (200, "{}".into())
        }
    });
    let stub = StubServer::start(handler);
    let client = InstanceClient::new(reqwest::Client::new(), stub.base_url(), None);
    let profiles = vec![InstanceProfile {
        embedding: None,
        name: Some("swarm0".into()),
        group: Some("swarm".into()),
        count: 1,
        num_ctx: 16384,
        parallel: None,
        pinned: false,
        no_sleep: true,
        sleep_idle_seconds: None,
        default: false,
        resume: false,
        params: None,
        max_ctx: None,
        session: false,
    }];
    let manager = InstanceManager::new("base", client, profiles, sidecar_policy());
    // A 409 during reconcile is tolerated - reconcile completes Ok.
    manager.reconcile().await.expect("reconcile tolerates 409");
}

#[tokio::test]
async fn residency_evicts_lru_unpinned_and_never_pinned() {
    // Device budget = 10000 - 2000 = 8000. The rows carry the shared
    // weights footprint (7000, counted once) + 4x1000 VRAM = 11000 used,
    // so the batch of 2 evicts the two oldest unpinned (lru1, lru2).
    let mut pinned = instance_info("pinned", "g", true, 0); // exempt
    pinned.model_bytes = 7000;
    let mut lru1 = instance_info("lru1", "g", false, 100); // oldest unpinned
    lru1.model_bytes = 7000;
    let mut lru2 = instance_info("lru2", "g", false, 200);
    lru2.model_bytes = 7000;
    let mut recent = instance_info("recent", "g", false, 9000);
    recent.model_bytes = 7000;
    let envelope = serde_json::json!({
        "instances": [ pinned, lru1, lru2, recent ],
        "snapshots": [],
        "total": { "model": 5000, "context": 2500, "compute": 2500, "total": 10000 }
    });
    let stub = residency_stub(&envelope);
    let policy = sidecar_policy();
    let manager = Arc::new(InstanceManager::new(
        "base",
        InstanceClient::new(reqwest::Client::new(), stub.base_url(), None),
        Vec::new(),
        policy.clone(),
    ));
    let mut managers = HashMap::new();
    managers.insert("base".into(), manager);
    let pool = InstancePool::from_managers(managers, None);
    engine_cycle(&pool, &policy, &["base"]).await;

    // evict_batch = 2 and two 1000-byte evictions are needed to reach the
    // budget (10000 -> 8000): the two oldest unpinned (lru1, lru2) are
    // deleted; pinned is never touched.
    let recorded = stub.recorded();
    let deletes: Vec<&str> = recorded
        .iter()
        .filter(|(m, _, _)| m == "DELETE")
        .map(|(_, p, _)| p.as_str())
        .collect();
    assert_eq!(deletes.len(), 2);
    assert!(deletes.contains(&"/instances/lru1"));
    assert!(deletes.contains(&"/instances/lru2"));
    assert!(!deletes.iter().any(|p| p.contains("pinned")));
}

#[tokio::test]
async fn residency_eviction_frees_largest_lru_context_first() {
    // Two candidates with the same last_used: the one with more VRAM is
    // evicted first (freeing the most VRAM from the coldest context). A
    // pinned instance keeps the model's weights resident (no whole-model
    // candidate), isolating the context-level ordering.
    let mut big = instance_info("big", "g", false, 100);
    big.vram_bytes = 5000;
    big.model_bytes = 5000;
    let mut small = instance_info("small", "g", false, 100);
    small.vram_bytes = 1000;
    small.model_bytes = 5000;
    let mut keep = instance_info("keep", "g", true, 0);
    keep.model_bytes = 5000;
    let envelope = serde_json::json!({
        "instances": [ small, big, keep ],
        "snapshots": [],
        "total": { "model": 5000, "context": 2000, "compute": 2000, "total": 9000 }
    });
    let stub = residency_stub(&envelope);
    let mut policy = sidecar_policy();
    policy.evict_batch = 1;
    let manager = Arc::new(InstanceManager::new(
        "swarm",
        InstanceClient::new(reqwest::Client::new(), stub.base_url(), None),
        Vec::new(),
        policy.clone(),
    ));
    let mut managers = HashMap::new();
    managers.insert("swarm".into(), manager);
    let pool = InstancePool::from_managers(managers, None);
    engine_cycle(&pool, &policy, &["swarm"]).await;

    let deletes: Vec<String> = stub
        .recorded()
        .iter()
        .filter(|(m, _, _)| m == "DELETE")
        .map(|(_, p, _)| p.clone())
        .collect();
    assert_eq!(
        deletes,
        vec!["/instances/big"],
        "largest LRU context evicted first"
    );
}

#[tokio::test]
async fn llama_context_evict_snapshots_resume_marked_context_before_destroy() {
    // The save-before-evict order through the real adapter: a resume-marked
    // *session* context's KV snapshot must reach the fork before the destroy.
    // The engine drives eviction through `LlmContext::evict`, so this order
    // is the snapshot-before-destroy regression net.
    use fluent_llm::runtime::LlmContext as _LlmContext;

    let stub = residency_stub(&serde_json::json!({
        "instances": [],
        "snapshots": [],
        "total": { "model": 0, "context": 0, "compute": 0, "total": 0 }
    }));
    let manager = Arc::new(InstanceManager::new(
        "base",
        InstanceClient::new(reqwest::Client::new(), stub.base_url(), None),
        vec![session_profile("work", "g", true)],
        sidecar_policy(),
    ));
    manager.set_resume("work", true);
    let info = instance_info("work", "g", false, 100);
    let ctx = LlamaContext::from_info(Arc::clone(&manager), manager.client().clone(), &info, None);
    ctx.evict().await.expect("evict");

    let order: Vec<String> = stub
        .recorded()
        .iter()
        .filter(|(m, p, _)| {
            (*m == "POST" && p.as_str() == "/instances/work/snapshot")
                || (*m == "DELETE" && p.as_str() == "/instances/work")
        })
        .map(|(m, p, _)| format!("{m} {p}"))
        .collect();
    assert_eq!(
        order,
        vec![
            "POST /instances/work/snapshot".to_string(),
            "DELETE /instances/work".to_string(),
        ],
        "snapshot saved before the context is destroyed"
    );
}

#[tokio::test]
async fn residency_no_eviction_when_free_vram_within_budget() {
    let envelope = serde_json::json!({
        "instances": [],
        "snapshots": [],
        "total": { "model": 1000, "context": 200, "compute": 200, "total": 1400 }
    });
    // Empty rows -> nothing resident -> no eviction.
    let stub = residency_stub(&envelope);
    let policy = sidecar_policy();
    let manager = Arc::new(InstanceManager::new(
        "base",
        InstanceClient::new(reqwest::Client::new(), stub.base_url(), None),
        Vec::new(),
        policy.clone(),
    ));
    let mut managers = HashMap::new();
    managers.insert("base".into(), manager);
    let pool = InstancePool::from_managers(managers, None);
    engine_cycle(&pool, &policy, &["base"]).await;
    assert!(
        stub.recorded().iter().all(|(m, _, _)| m != "DELETE"),
        "no eviction within budget"
    );
}

#[tokio::test]
async fn residency_without_budget_never_evicts() {
    // No vram_total_bytes and no minimum_remaining_vram -> no budget; the
    // pass completes without evicting. The engine is lazy (budgets are
    // injected, never probed), so unlike the old pool loop it issues no
    // fork polls when there is nothing to decide.
    let envelope = serde_json::json!({
        "instances": [],
        "snapshots": [],
        "total": { "model": 5000, "context": 2000, "compute": 2000, "total": 9000 }
    });
    let stub = residency_stub(&envelope);
    let mut policy = sidecar_policy();
    policy.vram_total_bytes = None;
    policy.minimum_remaining_vram = None;
    let manager = Arc::new(InstanceManager::new(
        "base",
        InstanceClient::new(reqwest::Client::new(), stub.base_url(), None),
        Vec::new(),
        policy.clone(),
    ));
    let mut managers = HashMap::new();
    managers.insert("base".into(), manager);
    let pool = InstancePool::from_managers(managers, None);
    engine_cycle(&pool, &policy, &["base"]).await;
    assert!(
        stub.recorded().iter().all(|(m, _, _)| m != "DELETE"),
        "no eviction without a budget"
    );
}

#[tokio::test]
async fn ensure_group_allocates_fresh_instance_from_profile() {
    let handler: StubHandler = Arc::new(|method, path, _body| {
        if method == "POST" && path == "/instances" {
            (201, "{}".into())
        } else {
            (200, "{}".into())
        }
    });
    let stub = StubServer::start(handler);
    let client = InstanceClient::new(reqwest::Client::new(), stub.base_url(), None);
    let profiles = vec![InstanceProfile {
        embedding: None,
        name: Some("swarm0".into()),
        group: Some("swarm".into()),
        count: 1,
        num_ctx: 16384,
        parallel: None,
        pinned: false,
        no_sleep: true,
        sleep_idle_seconds: None,
        default: false,
        resume: false,
        params: None,
        max_ctx: None,
        session: false,
    }];
    let manager = InstanceManager::new("base", client, profiles, sidecar_policy());
    manager.ensure_group("swarm").await.expect("ensure_group");

    let recorded = stub.recorded();
    let creates = recorded
        .iter()
        .filter(|(m, p, _)| m == "POST" && p == "/instances")
        .collect::<Vec<_>>();
    assert_eq!(creates.len(), 1);
    let body: serde_json::Value = serde_json::from_str(&creates[0].2).unwrap();
    assert_eq!(body["group"], "swarm");
    assert_eq!(body["ctx_size"], 16384);
    let name = body["name"].as_str().unwrap();
    assert!(name.starts_with("swarm-"), "unique name generated: {name}");
}

#[tokio::test]
async fn ensure_group_ready_is_noop_when_member_present() {
    // A resident member -> no management write, idempotent.
    let handler: StubHandler = Arc::new(|method, path, _body| {
        if method == "GET" && path == "/instances" {
            (
                200,
                serde_json::json!({
                    "instances": [ instance_info("swarm-0", "swarm", true, 1) ],
                    "snapshots": [],
                    "total": { "model": 1000, "context": 200, "compute": 200, "total": 1400 }
                })
                .to_string(),
            )
        } else {
            (200, "{}".into())
        }
    });
    let stub = StubServer::start(handler);
    let client = InstanceClient::new(reqwest::Client::new(), stub.base_url(), None);
    let profiles = vec![InstanceProfile {
        embedding: None,
        name: Some("swarm".into()),
        group: Some("swarm".into()),
        count: 2,
        num_ctx: 16384,
        parallel: None,
        pinned: true,
        no_sleep: true,
        sleep_idle_seconds: None,
        default: false,
        resume: false,
        params: None,
        max_ctx: None,
        session: false,
    }];
    let manager = InstanceManager::new("base", client, profiles, sidecar_policy());
    manager
        .ensure_group_ready("swarm")
        .await
        .expect("group already resident");
    let writes = stub
        .recorded()
        .into_iter()
        .filter(|(m, _, _)| m == "POST")
        .collect::<Vec<_>>();
    assert!(writes.is_empty(), "no allocation when a member exists");
}

#[tokio::test]
async fn ensure_group_ready_reconciles_pinned_group_when_absent() {
    // The pinned `swarm` group has no resident member while the default
    // `ledger` instance is resident -> reconcile creates only the missing
    // pinned member and never re-creates a resident one.
    let handler: StubHandler = Arc::new(|method, path, _body| {
        if method == "GET" && path == "/instances" {
            (
                200,
                serde_json::json!({
                    "instances": [ instance_info("ledger", "ledger", true, 0) ],
                    "snapshots": [],
                    "total": { "model": 1000, "context": 200, "compute": 200, "total": 1400 }
                })
                .to_string(),
            )
        } else if method == "POST" && path == "/instances" {
            (201, "{}".into())
        } else {
            (404, "{}".into())
        }
    });
    let stub = StubServer::start(handler);
    let client = InstanceClient::new(reqwest::Client::new(), stub.base_url(), None);
    let profiles = vec![
        InstanceProfile {
            embedding: None,
            name: Some("ledger".into()),
            group: Some("ledger".into()),
            count: 1,
            num_ctx: 131072,
            parallel: None,
            pinned: true,
            no_sleep: true,
            sleep_idle_seconds: None,
            default: true,
            resume: false,
            params: None,
            max_ctx: None,
            session: false,
        },
        InstanceProfile {
            embedding: None,
            name: Some("swarm".into()),
            group: Some("swarm".into()),
            count: 2,
            num_ctx: 16384,
            parallel: None,
            pinned: true,
            no_sleep: true,
            sleep_idle_seconds: None,
            default: false,
            resume: false,
            params: None,
            max_ctx: None,
            session: false,
        },
    ];
    let manager = InstanceManager::new("base", client, profiles, sidecar_policy());
    manager
        .ensure_group_ready("swarm")
        .await
        .expect("reconcile creates the missing pinned member");
    let creates = stub
        .recorded()
        .into_iter()
        .filter(|(m, p, _)| m == "POST" && p == "/instances")
        .map(|(_, _, b)| serde_json::from_str::<serde_json::Value>(&b).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        creates.len(),
        1,
        "reconcile creates only the missing pinned member"
    );
    assert!(
        creates
            .iter()
            .any(|b| b["name"] == "swarm" && b["group"] == "swarm"),
        "pinned swarm member created"
    );
    assert!(
        creates.iter().all(|b| b["name"] != "ledger"),
        "resident ledger member is not needlessly re-created"
    );
}

#[tokio::test]
async fn ensure_group_ready_allocates_unpinned_group_when_absent() {
    // Unpinned group with no resident member -> a fresh member is allocated
    // on demand (the "even unpinned, load on demand" guarantee).
    let handler: StubHandler = Arc::new(|method, path, _body| {
        if method == "GET" && path == "/instances" {
            (
                200,
                serde_json::json!({
                    "instances": [],
                    "snapshots": [],
                    "total": { "model": 1000, "context": 200, "compute": 200, "total": 1400 }
                })
                .to_string(),
            )
        } else if method == "POST" && path == "/instances" {
            (201, "{}".into())
        } else {
            (404, "{}".into())
        }
    });
    let stub = StubServer::start(handler);
    let client = InstanceClient::new(reqwest::Client::new(), stub.base_url(), None);
    let profiles = vec![InstanceProfile {
        embedding: None,
        name: Some("scratch".into()),
        group: Some("scratch".into()),
        count: 1,
        num_ctx: 131072,
        parallel: None,
        pinned: false,
        no_sleep: true,
        sleep_idle_seconds: None,
        default: false,
        resume: false,
        params: None,
        max_ctx: None,
        session: false,
    }];
    let manager = InstanceManager::new("base", client, profiles, sidecar_policy());
    manager
        .ensure_group_ready("scratch")
        .await
        .expect("unpinned group allocated on demand");
    let creates = stub
        .recorded()
        .into_iter()
        .filter(|(m, p, _)| m == "POST" && p == "/instances")
        .collect::<Vec<_>>();
    assert_eq!(creates.len(), 1, "one fresh member allocated");
}

#[tokio::test]
async fn pool_aggregates_models_with_rewritten_ids() {
    use crate::instances::stub::StubServer;

    // Two managed models, each served by its own stub: `swarm` (ledger
    // default + scratch) and `qwen` (work). Envelopes use the server's own
    // (bare) instance ids and byte totals.
    let handler_a: StubHandler = Arc::new(move |method, path, _body| {
        if method == "GET" && path == "/instances" {
            let ledger = InstanceInfo {
                is_default: true,
                ..instance_info("ledger", "ledger", true, 1)
            };
            (
                    200,
                    serde_json::json!({
                        "instances": [
                            ledger,
                            instance_info("scratch", "scratch", false, 9),
                        ],
                        "snapshots": [ { "name": "readfiles", "size": 4194304 } ],
                        "total": { "model": 2428416000u64, "context": 2148925440u64, "compute": 2220361792u64, "total": 6797703232u64 },
                    })
                    .to_string(),
                )
        } else {
            (404, "{}".into())
        }
    });
    let handler_b: StubHandler = Arc::new(|method, path, _body| {
        if method == "GET" && path == "/instances" {
            (
                    200,
                    serde_json::json!({
                        "instances": [ instance_info("work", "work", false, 3) ],
                        "snapshots": [],
                        "total": { "model": 5000000000u64, "context": 1000, "compute": 1000, "total": 5000002000u64 },
                    })
                    .to_string(),
                )
        } else {
            (404, "{}".into())
        }
    });
    let stub_a = StubServer::start(handler_a);
    let stub_b = StubServer::start(handler_b);
    let mut managers = HashMap::new();
    managers.insert(
        "swarm".into(),
        Arc::new(InstanceManager::new(
            "swarm",
            InstanceClient::new(reqwest::Client::new(), stub_a.base_url(), None),
            Vec::new(),
            sidecar_policy(),
        )),
    );
    managers.insert(
        "qwen".into(),
        Arc::new(InstanceManager::new(
            "qwen",
            InstanceClient::new(reqwest::Client::new(), stub_b.base_url(), None),
            Vec::new(),
            sidecar_policy(),
        )),
    );
    let pool = InstancePool::from_managers(managers, None);

    let agg = pool.aggregate(None).await.expect("aggregate");
    let instances = agg["instances"].as_array().unwrap();
    assert_eq!(instances.len(), 3);
    let ids: Vec<&str> = instances.iter().filter_map(|i| i["id"].as_str()).collect();
    assert!(ids.contains(&"swarm:ledger"), "ids: {ids:?}");
    assert!(ids.contains(&"swarm:scratch"));
    assert!(ids.contains(&"qwen:work"));
    // The default instance's aliases carry the bare model id + latest.
    let ledger = instances
        .iter()
        .find(|i| i["id"] == "swarm:ledger")
        .unwrap();
    let aliases: Vec<&str> = ledger["aliases"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a.as_str())
        .collect();
    assert!(aliases.contains(&"swarm"));
    assert!(aliases.contains(&"swarm:latest"));
    assert!(aliases.contains(&"swarm:ledger"));
    // Snapshots tagged with the owning model; totals summed with 64-bit
    // arithmetic (each model's weights counted once).
    let snaps = agg["snapshots"].as_array().unwrap();
    assert_eq!(snaps.len(), 1);
    assert_eq!(snaps[0]["model"], "swarm");
    let total = &agg["total"];
    assert_eq!(total["model"], 2428416000u64 + 5000000000u64);
    assert_eq!(total["total"], 6797703232u64 + 5000002000u64);
}

#[tokio::test]
async fn pool_scopes_aggregate_to_one_model() {
    use crate::instances::stub::StubServer;

    let handler: StubHandler = Arc::new(|method, path, _body| {
        if method == "GET" && path == "/instances" {
            (
                200,
                serde_json::json!({
                    "instances": [ instance_info("ledger", "ledger", true, 1) ],
                    "snapshots": [],
                    "total": { "model": 1, "context": 1, "compute": 1, "total": 3 },
                })
                .to_string(),
            )
        } else {
            (404, "{}".into())
        }
    });
    let stub = StubServer::start(handler);
    let mut managers = HashMap::new();
    managers.insert(
        "swarm".into(),
        Arc::new(InstanceManager::new(
            "swarm",
            InstanceClient::new(reqwest::Client::new(), stub.base_url(), None),
            Vec::new(),
            sidecar_policy(),
        )),
    );
    let pool = InstancePool::from_managers(managers, None);
    let agg = pool
        .aggregate(Some("swarm"))
        .await
        .expect("scoped aggregate");
    assert_eq!(agg["instances"].as_array().unwrap().len(), 1);
    let unknown = pool.aggregate(Some("nope")).await.expect("unknown scope");
    assert_eq!(unknown["instances"].as_array().unwrap().len(), 0);
    assert!(pool.resolve_instance_id("swarm:ledger").is_some());
    assert!(pool.resolve_instance_id("swarm:ledger:x").is_none());
    assert!(pool.resolve_instance_id("nope:x").is_none());
}

/// Build a stub server that serves a fixed `/instances` envelope and
/// records destroys; DELETE answers 200.
fn residency_stub(envelope: &serde_json::Value) -> StubServer {
    let envelope = envelope.to_string();
    let handler: StubHandler = Arc::new(move |method, path, _body| {
        if method == "GET" && path == "/instances" {
            (200, envelope.clone())
        } else {
            (200, "{}".into())
        }
    });
    StubServer::start(handler)
}

fn manager_for_stub(stub: &StubServer) -> Arc<InstanceManager> {
    Arc::new(InstanceManager::new(
        "swarm",
        InstanceClient::new(reqwest::Client::new(), stub.base_url(), None),
        Vec::new(),
        sidecar_policy(),
    ))
}

#[tokio::test]
async fn pool_residency_evicts_lru_largest_unpinned_across_managers() {
    // Device budget = 10000 (vram_total) - 2000 (minimum_remaining) = 8000.
    // Both managers together report used 10000 -> over budget. The coldest
    // largest unpinned context (old) is evicted first; pinned never is.
    // Rows carry the shared weights footprint (8000, counted once) + 3x1000
    // VRAM = 11000 used; the engine accounts from rows, never envelope totals.
    let mut pinned = instance_info("pinned", "g", true, 0); // exempt
    pinned.model_bytes = 8000;
    let mut old = instance_info("old", "g", false, 100); // LRU, vram 1000
    old.model_bytes = 8000;
    let mut big = instance_info("big", "g", false, 200); // larger vram 1000
    big.model_bytes = 8000;
    let env_a = serde_json::json!({
        "instances": [ pinned, old, big ],
        "snapshots": [],
        "total": { "model": 5000, "context": 2500, "compute": 2500, "total": 10000 }
    });
    let env_b = serde_json::json!({
        "instances": [],
        "snapshots": [],
        "total": { "model": 0, "context": 0, "compute": 0, "total": 0 }
    });
    let stub_a = residency_stub(&env_a);
    let stub_b = residency_stub(&env_b);
    let policy = sidecar_policy();
    let mut managers = HashMap::new();
    managers.insert("swarm".into(), manager_for_stub(&stub_a));
    managers.insert("other".into(), manager_for_stub(&stub_b));
    let pool = InstancePool::from_managers(managers, None);

    engine_cycle(&pool, &policy, &["swarm"]).await;

    let deletes_a = stub_a
        .recorded()
        .iter()
        .filter(|(m, _, _)| m == "DELETE")
        .map(|(_, p, _)| p.clone())
        .collect::<Vec<_>>();
    // evict_batch = 2 (sidecar_policy) -> both unpinned candidates go,
    // ordered LRU (old) before big; pinned never is.
    assert_eq!(deletes_a.len(), 2, "evict_batch = 2 per pass");
    assert!(
        deletes_a[0].ends_with("/old"),
        "LRU evicted first: {deletes_a:?}"
    );
    assert!(
        !deletes_a.iter().any(|p| p.contains("pinned")),
        "pinned instance never evicted"
    );
    assert!(
        stub_b.recorded().iter().all(|(m, _, _)| m != "DELETE"),
        "other manager has no unpinned candidates"
    );
}

#[tokio::test]
async fn pool_residency_no_eviction_within_budget() {
    // used 5000 <= budget 8000 -> no eviction.
    let env = serde_json::json!({
        "instances": [ instance_info("warm", "g", false, 1) ],
        "snapshots": [],
        "total": { "model": 4000, "context": 500, "compute": 500, "total": 5000 }
    });
    let stub = residency_stub(&env);
    let policy = sidecar_policy();
    let mut managers = HashMap::new();
    managers.insert("swarm".into(), manager_for_stub(&stub));
    let pool = InstancePool::from_managers(managers, None);
    engine_cycle(&pool, &policy, &["swarm"]).await;
    assert!(
        stub.recorded().iter().all(|(m, _, _)| m != "DELETE"),
        "no eviction within budget"
    );
}

/// Resize-to-demand: a dispatch that declares a `num_ctx` need
/// above the targeted instance's allocated window (but within `max_ctx`)
/// resizes the instance via the fork's `/resize`; a need beyond `max_ctx`
/// is a loud rejection, and no need / no profile is a no-op.
#[tokio::test]
async fn resize_to_demand_grows_within_max_ctx_and_refuses_beyond() {
    let handler: StubHandler = Arc::new(|method, path, _body| {
        if method == "POST" && path.ends_with("/resize") {
            (200, r#"{"success": true}"#.into())
        } else {
            (200, "{}".into())
        }
    });
    let stub = StubServer::start(handler);
    let profile = crate::config::InstanceProfile {
        embedding: None,
        name: Some("scratch".into()),
        group: Some("scratch".into()),
        count: 1,
        num_ctx: 16384,
        parallel: None,
        pinned: false,
        no_sleep: false,
        sleep_idle_seconds: None,
        default: false,
        resume: false,
        params: None,
        max_ctx: Some(32768),
        session: false,
    };
    let manager = Arc::new(InstanceManager::new(
        "swarm",
        InstanceClient::new(reqwest::Client::new(), stub.base_url(), None),
        vec![profile],
        sidecar_policy(),
    ));
    let mut managers = HashMap::new();
    managers.insert("swarm".into(), manager);
    let pool = InstancePool::from_managers(managers, None);
    let endpoint = format!("{}/v1/chat/completions", stub.base_url());

    // A need above the allocated 16384 but within max_ctx (32768) resizes.
    pool.resize_to_demand(&endpoint, Some("scratch"), Some(24576))
        .await
        .expect("resize-to-demand");
    let resizes = stub
        .recorded()
        .iter()
        .filter(|(m, p, _)| m == "POST" && p.ends_with("/resize"))
        .count();
    assert_eq!(resizes, 1, "one resize call recorded");

    // A need beyond max_ctx is a loud rejection.
    let err = pool
        .resize_to_demand(&endpoint, Some("scratch"), Some(65536))
        .await
        .expect_err("beyond max_ctx fails");
    assert!(
        format!("{err}").contains("max_ctx"),
        "loud rejection names the cap"
    );

    // No need / an absent instance / no profile are no-ops.
    pool.resize_to_demand(&endpoint, Some("scratch"), None)
        .await
        .expect("no need is a no-op");
    pool.resize_to_demand(&endpoint, None, Some(24576))
        .await
        .expect("no instance is a no-op");
    pool.resize_to_demand(&endpoint, Some("ghost"), Some(24576))
        .await
        .expect("unknown instance is a no-op");
    let resizes = stub
        .recorded()
        .iter()
        .filter(|(m, p, _)| m == "POST" && p.ends_with("/resize"))
        .count();
    assert_eq!(resizes, 1, "no extra resizes from the no-op paths");
}

#[tokio::test]
async fn pool_residency_without_budget_never_evicts() {
    let mut policy = sidecar_policy();
    policy.minimum_remaining_vram = None;
    policy.vram_total_bytes = None;
    let env = serde_json::json!({
        "instances": [ instance_info("warm", "g", false, 1) ],
        "snapshots": [],
        "total": { "model": 4000, "context": 500, "compute": 500, "total": 5000 }
    });
    let stub = residency_stub(&env);
    let manager = Arc::new(InstanceManager::new(
        "swarm",
        InstanceClient::new(reqwest::Client::new(), stub.base_url(), None),
        Vec::new(),
        policy.clone(),
    ));
    let mut managers = HashMap::new();
    managers.insert("swarm".into(), manager);
    let pool = InstancePool::from_managers(managers, None);
    // Budgets are injected (never probed), so no capability scope is needed.
    engine_cycle(&pool, &policy, &["swarm"]).await;
    assert!(
        stub.recorded().iter().all(|(m, _, _)| m != "DELETE"),
        "no budget -> no eviction"
    );
}

#[test]
fn residency_backoff_progresses_and_caps() {
    // The residency/bootstrap poll backoff is `common_core::retry::
    // capped_backoff_ms` (base * min(failures+1, cap)). Healthy -> base
    // interval; first failure -> 2x; second -> 3x; ... capped at 12x.
    use common_core::retry::capped_backoff_ms;
    let base_ms = Duration::from_secs(5).as_millis() as u64;
    assert_eq!(capped_backoff_ms(base_ms, 0, 12), 5_000);
    assert_eq!(capped_backoff_ms(base_ms, 1, 12), 10_000);
    assert_eq!(capped_backoff_ms(base_ms, 2, 12), 15_000);
    assert_eq!(
        capped_backoff_ms(base_ms, 11, 12),
        60_000,
        "cap at 12x base"
    );
    assert_eq!(
        capped_backoff_ms(base_ms, 100, 12),
        60_000,
        "capped regardless of further failures"
    );
}

#[test]
fn build_instance_managers_ok_on_valid_config() {
    let config: crate::config::RouterConfig = serde_json::from_value(serde_json::json!({
        "roles": {
            "work": {"models": ["a"]}
        },
        "models": {
            "a": {
                "endpoint": "http://x/v1/chat/completions",
                "intelligence": 1,
                "cost_input": 0.0, "cost_output": 0.0, "cost_cached_read": 0.0, "tok_s": 1,
                "weights": "/models/a.gguf"
            }
        }
    }))
    .unwrap();
    let pool = build_instance_managers(&config, None).expect("valid config builds managers");
    assert_eq!(pool.managers_iter().len(), 1);
    // Keyed by the Coral Router model id.
    assert!(pool.manager("a").is_some());
}

#[test]
fn build_instance_managers_is_empty_without_instances() {
    let config: crate::config::RouterConfig = serde_json::from_value(serde_json::json!({
        "models": {
            "a": {
                "endpoint": "http://x/v1/chat/completions",
                "intelligence": 1,
                "cost_input": 0.0, "cost_output": 0.0, "cost_cached_read": 0.0, "tok_s": 1,
            }
        }
    }))
    .unwrap();
    let pool = build_instance_managers(&config, None).expect("no managers");
    assert!(pool.is_empty(), "expected empty");
}

// -- plain (no-instance-grammar) model footprint --------------------------

/// A stub that 404s `/instances` (the fork's behavior for a server started
/// without `--instance` grammar) and answers `/props`.
fn plain_stub(props: &serde_json::Value) -> StubServer {
    let props = props.to_string();
    let handler: StubHandler = Arc::new(move |method, path, _body| {
        if method == "GET" && path == "/props" {
            (200, props.clone())
        } else {
            (404, r#"{"error":{"message":"File Not Found"}}"#.into())
        }
    });
    StubServer::start(handler)
}

fn plain_manager(stub: &StubServer, weights: u64) -> Arc<InstanceManager> {
    Arc::new(
        InstanceManager::new(
            "qwen",
            InstanceClient::new(reqwest::Client::new(), stub.base_url(), None),
            Vec::new(),
            sidecar_policy(),
        )
        .with_weights_bytes(weights),
    )
}

#[tokio::test]
async fn plain_model_footprint_reports_unknown_weights_when_awake() {
    let props = serde_json::json!({
        "is_sleeping": false,
        "default_generation_settings": { "n_ctx": 16384 }
    });
    let stub = plain_stub(&props);
    let manager = plain_manager(&stub, 10_000_000_000);
    let (envelope, plain) = manager.list_with_fallback().await.expect("fallback");
    assert!(plain, "a 404 on /instances is synthesized");
    assert_eq!(envelope.instances.len(), 1);
    let inst = &envelope.instances[0];
    assert_eq!(inst.id, "qwen:default");
    assert_eq!(inst.state, "loaded");
    // The fork reports no byte counts for grammar-less servers: every byte
    // field is unknown (0). The on-disk weights size (10 GB here) must never
    // substitute — disk footprint is not VRAM footprint.
    assert_eq!(inst.model_bytes, 0);
    assert_eq!(inst.n_ctx, 16384);
    assert_eq!(envelope.total.model, 0);
    assert_eq!(envelope.total.total, 0);
}

#[tokio::test]
async fn plain_model_footprint_zeroes_weights_when_sleeping() {
    let props = serde_json::json!({
        "is_sleeping": true,
        "default_generation_settings": { "n_ctx": 16384 }
    });
    let stub = plain_stub(&props);
    let manager = plain_manager(&stub, 10_000_000_000);
    let (envelope, plain) = manager.list_with_fallback().await.expect("fallback");
    assert!(plain);
    let inst = &envelope.instances[0];
    assert_eq!(inst.state, "sleeping");
    assert_eq!(
        inst.model_bytes, 0,
        "sleeping plain model freed its weights"
    );
    assert_eq!(envelope.total.total, 0);
}

#[tokio::test]
async fn plain_model_footprint_none_when_server_down() {
    // A down (never-loaded) plain server: /props is unreachable -> None.
    let handler: StubHandler = Arc::new(|_m, _p, _b| (404, "{}".into()));
    let stub = StubServer::start(handler);
    let manager = plain_manager(&stub, 1_000);
    assert!(manager.list_with_fallback().await.is_none());
}

#[tokio::test]
async fn aggregate_includes_plain_model_footprint() {
    let props = serde_json::json!({
        "is_sleeping": false,
        "default_generation_settings": { "n_ctx": 8192 }
    });
    let stub = plain_stub(&props);
    let mut managers = HashMap::new();
    managers.insert("qwen".into(), plain_manager(&stub, 5_000_000_000));
    let pool = InstancePool::from_managers(managers, None);

    let agg = pool.aggregate(None).await.expect("aggregate");
    let instances = agg["instances"].as_array().unwrap();
    assert_eq!(instances.len(), 1);
    let entry = &instances[0];
    assert_eq!(entry["id"], "qwen:default");
    assert_eq!(
        entry["model_bytes"], 0u64,
        "synthesized footprints carry no byte counts (never disk size)"
    );
    let aliases: Vec<&str> = entry["aliases"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a.as_str())
        .collect();
    assert!(aliases.contains(&"qwen"), "aliases: {aliases:?}");
    assert_eq!(agg["total"]["model"], 0u64);
    assert_eq!(agg["total"]["total"], 0u64);

    let scoped = pool.aggregate(Some("qwen")).await.expect("scoped");
    assert_eq!(scoped["instances"].as_array().unwrap().len(), 1);
    let unknown = pool.aggregate(Some("nope")).await.expect("unknown scope");
    assert_eq!(unknown["instances"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn list_models_includes_plain_model_entry() {
    let props = serde_json::json!({
        "is_sleeping": false,
        "default_generation_settings": { "n_ctx": 8192 }
    });
    let stub = plain_stub(&props);
    let mut managers = HashMap::new();
    managers.insert("qwen".into(), plain_manager(&stub, 5_000_000_000));
    let pool = InstancePool::from_managers(managers, None);

    let models = pool.list_models().await;
    assert_eq!(models.len(), 1);
    assert_eq!(models[0]["id"], "qwen:default");
    assert_eq!(models[0]["state"], "loaded");
}

#[tokio::test]
async fn list_models_synthesizes_unloaded_rows_when_server_down() {
    // A lazy (never-loaded) server: `/instances` is unreachable, so the
    // manager reports nothing live — `list_models` still emits one
    // `unloaded` row per configured profile (zero bytes, same id/alias
    // vocabulary) so `ps` and clients see the fleet before first use.
    use crate::config::InstanceProfile;
    let client = crate::instances::InstanceClient::new(
        reqwest::Client::new(),
        "http://127.0.0.1:1".to_string(),
        None,
    );
    let profiles = vec![
        InstanceProfile {
            name: Some("quick-0".into()),
            group: Some("quick".into()),
            count: 1,
            num_ctx: 8192,
            parallel: None,
            pinned: true,
            no_sleep: false,
            sleep_idle_seconds: None,
            default: false,
            resume: false,
            params: None,
            embedding: None,
            max_ctx: None,
            session: false,
        },
        InstanceProfile {
            name: Some("ledger".into()),
            group: Some("ledger".into()),
            count: 1,
            num_ctx: 65536,
            parallel: None,
            pinned: true,
            no_sleep: false,
            sleep_idle_seconds: None,
            default: false,
            resume: false,
            params: None,
            embedding: None,
            max_ctx: None,
            session: false,
        },
    ];
    let manager = Arc::new(crate::instances::InstanceManager::new(
        "lfm",
        client,
        profiles,
        sidecar_policy(),
    ));
    let mut managers = HashMap::new();
    managers.insert("lfm".into(), manager);
    let pool = InstancePool::from_managers(managers, None);

    let models = pool.list_models().await;
    assert_eq!(models.len(), 2, "one row per configured profile");
    let quick = models
        .iter()
        .find(|m| m["id"] == "lfm:quick-0")
        .expect("quick-0 row");
    assert_eq!(quick["state"], "unloaded");
    assert_eq!(quick["n_ctx"], 8192);
    assert_eq!(quick["pinned"], true);
    let aliases: Vec<&str> = quick["aliases"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a.as_str())
        .collect();
    assert!(aliases.contains(&"lfm:quick"), "aliases: {aliases:?}");
    let ledger = models
        .iter()
        .find(|m| m["id"] == "lfm:ledger")
        .expect("ledger row");
    assert_eq!(ledger["state"], "unloaded");
    assert_eq!(ledger["n_ctx"], 65536);
}

#[tokio::test]
async fn list_models_bare_row_for_empty_pool() {
    // No materialized pool (serves only through on-demand role windows):
    // a down server synthesizes one bare row for the model key itself —
    // visible and addressable, with no phantom window beside it.
    let client = crate::instances::InstanceClient::new(
        reqwest::Client::new(),
        "http://127.0.0.1:1".to_string(),
        None,
    );
    let manager = Arc::new(crate::instances::InstanceManager::new(
        "qwen3.8-27b",
        client,
        Vec::new(),
        sidecar_policy(),
    ));
    let mut managers = HashMap::new();
    managers.insert("qwen3.8-27b".into(), manager);
    let pool = InstancePool::from_managers(managers, None);

    let models = pool.list_models().await;
    assert_eq!(models.len(), 1, "one bare row, no phantom: {models:?}");
    assert_eq!(models[0]["id"], "qwen3.8-27b");
    assert_eq!(models[0]["state"], "unloaded");
}

fn scratch_template() -> (String, crate::config::InstanceProfile) {
    (
        "scratch".to_string(),
        crate::config::InstanceProfile {
            name: None,
            group: Some("scratch".into()),
            count: 1,
            num_ctx: 65536,
            parallel: None,
            pinned: false,
            no_sleep: false,
            sleep_idle_seconds: None,
            default: false,
            resume: false,
            params: None,
            embedding: None,
            max_ctx: None,
            session: false,
        },
    )
}

#[tokio::test]
async fn ensure_window_opens_role_window_from_template() {
    // Empty configured pool + role template: dispatch through `scratch`
    // opens `<model>:scratch` from the role's window (role group, role
    // window, never pinned) — and destroys the spawn placeholder first so
    // no transient window holds VRAM beside it.
    let envelope = serde_json::json!({
        "instances": [instance_info("x:_bootstrap", "_bootstrap", false, 0)],
        "snapshots": [],
        "total": {"model": 0, "context": 0, "compute": 0, "total": 0}
    });
    let handler: StubHandler = Arc::new(move |method, path, _body| {
        if method == "GET" && path == "/instances" {
            (200, envelope.to_string())
        } else if method == "GET" {
            (200, r#"{"snapshots":[]}"#.into())
        } else {
            (200, "{}".into())
        }
    });
    let stub = StubServer::start(handler);
    let manager = Arc::new(
        InstanceManager::new(
            "swarm",
            InstanceClient::new(reqwest::Client::new(), stub.base_url(), None),
            Vec::new(),
            sidecar_policy(),
        )
        .with_role_templates(HashMap::from([scratch_template()])),
    );
    let roomed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let roomed_clone = Arc::clone(&roomed);
    manager
        .ensure_window("scratch", 0, move |_| {
            roomed_clone.store(true, std::sync::atomic::Ordering::SeqCst);
            async {}
        })
        .await
        .expect("window opens");
    assert!(
        roomed.load(std::sync::atomic::Ordering::SeqCst),
        "uncovered window KV runs admission first"
    );

    let recorded = stub.recorded();
    let delete_idx = recorded
        .iter()
        .position(|(m, p, _)| m == "DELETE" && p == "/instances/_bootstrap");
    let create_idx = recorded
        .iter()
        .position(|(m, p, _)| m == "POST" && p == "/instances");
    assert!(delete_idx.is_some(), "placeholder destroyed: {recorded:?}");
    assert!(create_idx.is_some(), "window created: {recorded:?}");
    assert!(
        delete_idx < create_idx,
        "placeholder freed before the window lands: {recorded:?}"
    );
    let body: serde_json::Value = serde_json::from_str(&recorded[create_idx.unwrap()].2).unwrap();
    assert_eq!(body["name"], "scratch");
    assert_eq!(body["group"], "scratch");
    assert_eq!(
        body["ctx_size"], 65536,
        "role window, not a default: {body}"
    );
    assert_eq!(body["pinned"], false, "on-demand windows never pin: {body}");
}

#[tokio::test]
async fn ensure_window_skips_room_when_covered() {
    // Admission the caller already made (cold-load pass sizes weights plus
    // the window) covers the window KV: no second eviction pass.
    let envelope = serde_json::json!({
        "instances": [], "snapshots": [],
        "total": {"model": 0, "context": 0, "compute": 0, "total": 0}
    });
    let stub = residency_stub(&envelope);
    let manager = Arc::new(
        InstanceManager::new(
            "swarm",
            InstanceClient::new(reqwest::Client::new(), stub.base_url(), None),
            Vec::new(),
            sidecar_policy(),
        )
        .with_role_templates(HashMap::from([scratch_template()])),
    );
    let roomed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let roomed_clone = Arc::clone(&roomed);
    manager
        .ensure_window("scratch", u64::MAX, move |_| {
            roomed_clone.store(true, std::sync::atomic::Ordering::SeqCst);
            async {}
        })
        .await
        .expect("window opens");
    assert!(
        !roomed.load(std::sync::atomic::Ordering::SeqCst),
        "covered admission skips the second pass"
    );
    assert!(
        stub.recorded()
            .iter()
            .any(|(m, p, _)| m == "POST" && p == "/instances"),
        "window still created: {:?}",
        stub.recorded()
    );
}

#[tokio::test]
async fn window_spec_prefers_profile_over_template() {
    // A materialized profile wins over the role template of the same name
    // (pinned ledger stays pinned when dispatch re-opens it).
    let manager = InstanceManager::new(
        "swarm",
        InstanceClient::new(reqwest::Client::new(), "http://x", None),
        vec![profile("ledger", "ledger")],
        sidecar_policy(),
    )
    .with_role_templates(HashMap::from([(
        "ledger".to_string(),
        scratch_template().1,
    )]));
    let spec = manager.window_spec_for("ledger").expect("spec resolves");
    assert_eq!(spec.name.as_deref(), Some("ledger"));
    assert_eq!(spec.num_ctx, 16384, "profile window, not the template");
    // Unknown names resolve to nothing (fail-open: no window to create).
    assert!(manager.window_spec_for("nope").is_none());
}

#[tokio::test]
async fn load_bytes_for_sizes_template_window() {
    // Cold admission for a role-qualified load prices weights plus the
    // template window KV — one pass sizes the whole load.
    let manager = InstanceManager::new(
        "swarm",
        InstanceClient::new(reqwest::Client::new(), "http://x", None),
        Vec::new(),
        sidecar_policy(),
    )
    .with_role_templates(HashMap::from([scratch_template()]))
    .with_weights_bytes(1_000_000);
    assert_eq!(
        manager.load_bytes_for(Some("scratch")),
        1_000_000 + 65536 * 131_072,
        "weights plus the role window KV"
    );
    assert_eq!(
        manager.window_bytes_for("scratch"),
        65536 * 131_072,
        "resident admission prices the window alone"
    );
}

#[tokio::test]
async fn touch_advances_plain_model_last_used() {
    let props = serde_json::json!({
        "is_sleeping": false,
        "default_generation_settings": { "n_ctx": 8192 }
    });
    let stub = plain_stub(&props);
    let manager = plain_manager(&stub, 1_000);
    let before = manager
        .plain_footprint()
        .await
        .expect("footprint")
        .last_used;
    manager.touch();
    let after = manager
        .plain_footprint()
        .await
        .expect("footprint")
        .last_used;
    assert!(after >= before, "touch must advance last_used");
}

#[tokio::test]
async fn residency_polls_plain_models_and_unloads_over_budget() {
    // A plain model awake at 10_000 bytes, budget 2000: over budget. The
    // pass must still complete Ok, poll the plain server's /props (the
    // synthesized footprint row), and unload the weights to free VRAM.
    let props = serde_json::json!({
        "is_sleeping": false,
        "default_generation_settings": { "n_ctx": 8192 }
    });
    let stub = plain_stub(&props);
    let mut policy = sidecar_policy();
    policy.vram_total_bytes = Some(4000);
    policy.minimum_remaining_vram = Some(2000);
    let manager = Arc::new(
        InstanceManager::new(
            "qwen",
            InstanceClient::new(reqwest::Client::new(), stub.base_url(), None),
            Vec::new(),
            policy.clone(),
        )
        .with_weights_bytes(10_000),
    );
    let mut managers = HashMap::new();
    managers.insert("qwen".into(), manager);
    let pool = InstancePool::from_managers(managers, None);
    engine_cycle(&pool, &policy, &["qwen"]).await;
    assert!(
        stub.recorded()
            .iter()
            .any(|(m, p, _)| m == "GET" && p == "/props"),
        "the plain-model branch must poll /props"
    );
}

// -- load-time admission control (make_room_for) -------------------------
//
// Admission runs through the shared engine over `LlamaWeights` adapters, so
// these tests wire a real engine (budgets from the same sidecar policy) and
// a supervisor with test servers (no processes spawned). A pool with no
// supervisor cannot build adapters and skips admission gracefully.

/// The shared residency engine handle.
type ResidencyEngine = Arc<fluent_llm::runtime::LlmResidencyEngine>;

fn engine_for_policy(policy: &crate::config::SidecarConfig) -> ResidencyEngine {
    fluent_llm::runtime::LlmResidencyEngine::new(
        std::time::Duration::from_secs(1),
        policy.reactive_limit(),
        policy.onnx_working_set_budget_bytes,
        30,
        policy.evict_batch,
    )
    .with_admission_budget(policy.allocation_limit())
}

/// One shared-engine residency pass over the pool's managers, through the
/// same `LlamaWeights` adapters the fleet build uses. Every residency
/// behavior below is pinned through the engine (the pool owns no eviction
/// ordering of its own).
async fn engine_cycle(pool: &InstancePool, policy: &crate::config::SidecarConfig, keys: &[&str]) {
    let sup = supervisor_with_servers(keys);
    let engine = engine_for_policy(policy);
    let weights = crate::instances::traits::llama_weights_for_pool(pool, &sup, policy);
    engine.residency_cycle(&weights).await.expect("residency");
}

fn supervisor_with_servers(keys: &[&str]) -> Arc<crate::supervisor::LlamaServerSupervisor> {
    let sup = Arc::new(
        crate::supervisor::LlamaServerSupervisor::with_client_for_test(
            std::path::PathBuf::from("/bin/false"),
            reqwest::Client::new(),
        ),
    );
    for key in keys {
        sup.register_test_server(key);
    }
    sup
}

#[tokio::test]
async fn make_room_for_no_eviction_within_budget() {
    // swarm holds one unpinned instance (used 3000); loading gemma (1000)
    // projects 4000 <= budget 8000 -> nothing evicted.
    let swarm_envelope = serde_json::json!({
        "instances": [ instance_info("scratch", "scratch", false, 5) ],
        "snapshots": [],
        "total": { "model": 2000, "context": 500, "compute": 500, "total": 3000 }
    });
    let swarm_stub = residency_stub(&swarm_envelope);
    let gemma_stub = plain_stub(&serde_json::json!({
        "is_sleeping": false,
        "default_generation_settings": { "n_ctx": 8192 }
    }));
    let policy = sidecar_policy();
    let swarm = Arc::new(InstanceManager::new(
        "swarm",
        InstanceClient::new(reqwest::Client::new(), swarm_stub.base_url(), None),
        Vec::new(),
        policy.clone(),
    ));
    let gemma = Arc::new(
        InstanceManager::new(
            "gemma",
            InstanceClient::new(reqwest::Client::new(), gemma_stub.base_url(), None),
            Vec::new(),
            policy.clone(),
        )
        .with_weights_bytes(1000),
    );
    let mut managers = HashMap::new();
    managers.insert("swarm".into(), swarm);
    managers.insert("gemma".into(), gemma);
    let pool =
        InstancePool::from_managers(managers, Some(supervisor_with_servers(&["swarm", "gemma"])));
    pool.set_admission_engine(engine_for_policy(&policy));
    pool.make_room_for("gemma", 1000).await;
    assert!(
        swarm_stub.recorded().iter().all(|(m, _, _)| m != "DELETE"),
        "no eviction within budget"
    );
}

#[tokio::test]
async fn make_room_for_evicts_unpinned_instance_over_budget() {
    // Budget 4000 - 2000 = 2000; used 3000 + gemma 1000 = 4000 -> over.
    // The whole-model candidate wins (largest footprint); its eviction
    // destroys the unpinned `scratch` context on the way out. The row
    // carries the shared weights footprint (the engine accounts VRAM from
    // rows, never the envelope totals).
    let mut scratch = instance_info("scratch", "scratch", false, 5);
    scratch.model_bytes = 2000;
    let envelope = serde_json::json!({
        "instances": [ scratch ],
        "snapshots": [],
        "total": { "model": 2000, "context": 500, "compute": 500, "total": 3000 }
    });
    let stub = residency_stub(&envelope);
    let mut policy = sidecar_policy();
    policy.vram_total_bytes = Some(4000);
    let manager = Arc::new(InstanceManager::new(
        "swarm",
        InstanceClient::new(reqwest::Client::new(), stub.base_url(), None),
        Vec::new(),
        policy.clone(),
    ));
    let mut managers = HashMap::new();
    managers.insert("swarm".into(), manager);
    let pool = InstancePool::from_managers(managers, Some(supervisor_with_servers(&["swarm"])));
    pool.set_admission_engine(engine_for_policy(&policy));
    pool.make_room_for("gemma", 1000).await;
    let recorded = stub.recorded();
    let deletes: Vec<&str> = recorded
        .iter()
        .filter(|(m, _, _)| m == "DELETE")
        .map(|(_, p, _)| p.as_str())
        .collect();
    assert!(
        deletes.contains(&"/instances/scratch"),
        "unpinned instance evicted to make room: {deletes:?}"
    );
}

#[tokio::test]
async fn make_room_for_excludes_target_and_skips_without_supervisor() {
    // qwen (plain, awake, 10_000) resident; gemma (plain, 7_000) is the
    // cold target. Budget 2000 -> over budget. The cold target is excluded
    // from the gather (never polled); without a supervisor there are no
    // adapters to evict through, so admission is skipped gracefully.
    let props = serde_json::json!({
        "is_sleeping": false,
        "default_generation_settings": { "n_ctx": 8192 }
    });
    let qwen_stub = plain_stub(&props.clone());
    let gemma_stub = plain_stub(&props);
    let mut policy = sidecar_policy();
    policy.vram_total_bytes = Some(4000);
    let qwen = Arc::new(
        InstanceManager::new(
            "qwen",
            InstanceClient::new(reqwest::Client::new(), qwen_stub.base_url(), None),
            Vec::new(),
            policy.clone(),
        )
        .with_weights_bytes(10_000),
    );
    let gemma = Arc::new(
        InstanceManager::new(
            "gemma",
            InstanceClient::new(reqwest::Client::new(), gemma_stub.base_url(), None),
            Vec::new(),
            policy.clone(),
        )
        .with_weights_bytes(7_000),
    );
    let mut managers = HashMap::new();
    managers.insert("qwen".into(), qwen);
    managers.insert("gemma".into(), gemma);
    let pool = InstancePool::from_managers(managers, None);
    pool.set_admission_engine(engine_for_policy(&policy));
    pool.make_room_for("gemma", 7_000).await;
    assert!(
        gemma_stub.recorded().is_empty(),
        "the cold target must be excluded from the gather: {:?}",
        gemma_stub.recorded()
    );
}

// -- pre-admission against the allocation budget ---------------------------
//
// A cold load must free room BEFORE the spawn, sized as the incoming
// footprint (weights + the KV window the new context needs), against the
// allocation budget (`total - minimum_remaining`). The reactive watermark
// floor never gates admission: a load that fits the allocation budget stays
// quiet even when it would trip the watermark.

fn ledger_profile() -> InstanceProfile {
    InstanceProfile {
        name: Some("ledger".into()),
        ..profile("ledger", "ledger")
    }
}

fn ledger_sized_profile() -> InstanceProfile {
    InstanceProfile {
        num_ctx: 262144,
        ..ledger_profile()
    }
}

fn quick_profile() -> InstanceProfile {
    InstanceProfile {
        name: Some("quick".into()),
        ..profile("quick", "quick")
    }
}

#[test]
fn residency_admission_load_bytes_adds_kv_window() {
    use super::manager::{estimated_kv_bytes, KV_BYTES_PER_TOKEN};
    assert_eq!(
        estimated_kv_bytes(8192),
        8192 * KV_BYTES_PER_TOKEN,
        "KV estimate scales linearly with context size"
    );
    assert_eq!(
        estimated_kv_bytes(262144),
        262144 * KV_BYTES_PER_TOKEN,
        "ledger window KV is weights-independent"
    );
    let weights = 1_600_000_000u64;
    let manager = Arc::new(
        InstanceManager::new(
            "ledger-model",
            InstanceClient::new(reqwest::Client::new(), "http://x", None),
            vec![ledger_sized_profile()],
            sidecar_policy(),
        )
        .with_weights_bytes(weights),
    );
    assert_eq!(
        manager.load_bytes_for(Some("ledger")),
        weights + estimated_kv_bytes(262144),
        "targeted load sizes weights plus its own KV window"
    );
    assert_eq!(
        manager.load_bytes_for(Some("ghost")),
        weights,
        "unknown instance falls back to weights alone"
    );
    assert_eq!(
        manager.load_bytes_for(None),
        weights + estimated_kv_bytes(262144),
        "bare load sizes the largest configured window"
    );
    let plain = Arc::new(
        InstanceManager::new(
            "qwen",
            InstanceClient::new(reqwest::Client::new(), "http://x", None),
            Vec::new(),
            sidecar_policy(),
        )
        .with_weights_bytes(weights),
    );
    assert_eq!(
        plain.load_bytes_for(None),
        weights,
        "window-less servers load weights alone"
    );
}

#[tokio::test]
async fn residency_admission_ledger_load_evicts_before_spawn() {
    // Allocation budget 16G - 1G = 15G. The victim holds 2G shared weights +
    // a 1G unpinned scratch window (3G used) plus a pinned ledger window that
    // must survive. The incoming ledger load (1.6G weights + 262144-ctx KV)
    // projects far over budget, so admission evicts scratch before the spawn
    // is even attempted.
    let mut pinned = instance_info("ledger", "ledger", true, 1);
    pinned.model_bytes = 2_000_000_000;
    pinned.vram_bytes = 500_000_000;
    let mut scratch = instance_info("scratch", "scratch", false, 5);
    scratch.model_bytes = 2_000_000_000;
    scratch.vram_bytes = 1_000_000_000;
    let victim_env = serde_json::json!({
        "instances": [ pinned, scratch ],
        "snapshots": [],
        "total": { "model": 2000000000u64, "context": 1500000000u64, "compute": 0, "total": 3500000000u64 }
    });
    let victim_stub = residency_stub(&victim_env);
    let mut policy = sidecar_policy();
    policy.vram_total_bytes = Some(16_000_000_000);
    policy.minimum_remaining_vram = Some(1_000_000_000);
    let victim = Arc::new(InstanceManager::new(
        "swarm",
        InstanceClient::new(reqwest::Client::new(), victim_stub.base_url(), None),
        Vec::new(),
        policy.clone(),
    ));
    let target = Arc::new(
        InstanceManager::new(
            "ledger-model",
            InstanceClient::new(reqwest::Client::new(), "http://x", None),
            vec![ledger_sized_profile()],
            policy.clone(),
        )
        .with_weights_bytes(1_600_000_000),
    );
    let required = target.load_bytes_for(Some("ledger"));
    let mut managers = HashMap::new();
    managers.insert("swarm".into(), victim);
    managers.insert("ledger-model".into(), Arc::clone(&target));
    let pool = InstancePool::from_managers(
        managers,
        Some(supervisor_with_servers(&["swarm", "ledger-model"])),
    );
    pool.set_admission_engine(engine_for_policy(&policy));
    pool.make_room_for("ledger-model", required).await;
    let recorded = victim_stub.recorded();
    let deletes: Vec<String> = recorded
        .iter()
        .filter(|(m, _, _)| m == "DELETE")
        .map(|(_, p, _)| p.clone())
        .collect();
    assert!(
        deletes.iter().any(|p| p.ends_with("/instances/scratch")),
        "unpinned scratch evicted before the ledger spawn: {deletes:?}"
    );
    // The 1G scratch window cannot cover the ~36G requirement, so the pinned
    // ledger yields last-resort — snapshotted before it drops, and only
    // after the unpinned room is already freed.
    let scratch_idx = recorded
        .iter()
        .position(|(m, p, _)| m == "DELETE" && p.ends_with("/instances/scratch"));
    let snapshot_idx = recorded
        .iter()
        .position(|(m, p, _)| m == "POST" && p == "/instances/ledger/snapshot");
    let ledger_idx = recorded
        .iter()
        .position(|(m, p, _)| m == "DELETE" && p == "/instances/ledger");
    assert!(
        snapshot_idx.is_some() && ledger_idx.is_some(),
        "pinned ledger snapshotted then evicted: {recorded:?}"
    );
    assert!(
        scratch_idx < snapshot_idx && snapshot_idx < ledger_idx,
        "unpinned first, then snapshot-before-destroy: {recorded:?}"
    );
}

#[tokio::test]
async fn residency_admission_small_load_within_allocation_ignores_watermark() {
    // Allocation budget 48G - 8G = 40G; the reactive floor is 48G - 40G = 8G.
    // Used is 9G (past the reactive floor) and the small incoming load (0.5G
    // weights + a 16384-ctx KV window, ~2.6G) projects ~11.6G: still inside
    // the allocation budget. Admission must stay quiet — the watermark is the
    // reactive loop's floor, never a pre-admission gate.
    let mut pinned = instance_info("keep", "g", true, 1);
    pinned.model_bytes = 6_000_000_000;
    pinned.vram_bytes = 0;
    let mut warm = instance_info("warm", "g", false, 5);
    warm.model_bytes = 6_000_000_000;
    warm.vram_bytes = 3_000_000_000;
    let victim_env = serde_json::json!({
        "instances": [ pinned, warm ],
        "snapshots": [],
        "total": { "model": 6000000000u64, "context": 3000000000u64, "compute": 0, "total": 9000000000u64 }
    });
    let victim_stub = residency_stub(&victim_env);
    let mut policy = sidecar_policy();
    policy.vram_total_bytes = Some(48_000_000_000);
    policy.minimum_remaining_vram = Some(8_000_000_000);
    policy.vram_low_watermark_bytes = 40_000_000_000;
    let victim = Arc::new(InstanceManager::new(
        "swarm",
        InstanceClient::new(reqwest::Client::new(), victim_stub.base_url(), None),
        Vec::new(),
        policy.clone(),
    ));
    let target = Arc::new(
        InstanceManager::new(
            "small-model",
            InstanceClient::new(reqwest::Client::new(), "http://x", None),
            vec![quick_profile()],
            policy.clone(),
        )
        .with_weights_bytes(500_000_000),
    );
    let required = target.load_bytes_for(Some("quick"));
    let mut managers = HashMap::new();
    managers.insert("swarm".into(), victim);
    managers.insert("small-model".into(), Arc::clone(&target));
    let pool = InstancePool::from_managers(
        managers,
        Some(supervisor_with_servers(&["swarm", "small-model"])),
    );
    pool.set_admission_engine(engine_for_policy(&policy));
    pool.make_room_for("small-model", required).await;
    assert!(
        victim_stub.recorded().iter().all(|(m, _, _)| m != "DELETE"),
        "fitting load stays quiet despite the watermark floor: {:?}",
        victim_stub.recorded()
    );
}

#[tokio::test]
async fn residency_admission_pinned_evicts_last_resort_with_snapshot() {
    // Over budget with only pinned candidates: admission evicts the pinned
    // unit last-resort — snapshotted before it drops so it loads back and
    // restores — and the load proceeds best-effort (the loop corrects any
    // overshoot).
    let mut pinned = instance_info("ledger", "ledger", true, 1);
    pinned.model_bytes = 2_000_000_000;
    pinned.vram_bytes = 1_000_000_000;
    let victim_env = serde_json::json!({
        "instances": [ pinned ],
        "snapshots": [],
        "total": { "model": 2000000000u64, "context": 1000000000u64, "compute": 0, "total": 3000000000u64 }
    });
    let victim_stub = residency_stub(&victim_env);
    let mut policy = sidecar_policy();
    policy.vram_total_bytes = Some(16_000_000_000);
    policy.minimum_remaining_vram = Some(1_000_000_000);
    let victim = Arc::new(InstanceManager::new(
        "swarm",
        InstanceClient::new(reqwest::Client::new(), victim_stub.base_url(), None),
        Vec::new(),
        policy.clone(),
    ));
    let target = Arc::new(
        InstanceManager::new(
            "ledger-model",
            InstanceClient::new(reqwest::Client::new(), "http://x", None),
            vec![ledger_sized_profile()],
            policy.clone(),
        )
        .with_weights_bytes(1_600_000_000),
    );
    let required = target.load_bytes_for(Some("ledger"));
    let mut managers = HashMap::new();
    managers.insert("swarm".into(), victim);
    managers.insert("ledger-model".into(), Arc::clone(&target));
    let pool = InstancePool::from_managers(
        managers,
        Some(supervisor_with_servers(&["swarm", "ledger-model"])),
    );
    pool.set_admission_engine(engine_for_policy(&policy));
    pool.make_room_for("ledger-model", required).await;
    let recorded = victim_stub.recorded();
    let snapshot_idx = recorded
        .iter()
        .position(|(m, p, _)| m == "POST" && p == "/instances/ledger/snapshot");
    let delete_idx = recorded
        .iter()
        .position(|(m, p, _)| m == "DELETE" && p == "/instances/ledger");
    assert!(
        snapshot_idx.is_some() && delete_idx.is_some(),
        "pinned-only pressure still evicts (snapshotted first): {recorded:?}"
    );
    assert!(
        snapshot_idx < delete_idx,
        "snapshot before destroy: {recorded:?}"
    );
}

#[tokio::test]
async fn residency_admission_none_budget_disables() {
    // No ceiling and no floor: admission is off, so even a huge load frees
    // nothing (and the engine issues no fork polls deciding that).
    let mut warm = instance_info("warm", "g", false, 5);
    warm.model_bytes = 6_000_000_000;
    warm.vram_bytes = 1_000_000_000;
    let victim_env = serde_json::json!({
        "instances": [ warm ],
        "snapshots": [],
        "total": { "model": 6000000000u64, "context": 1000000000u64, "compute": 0, "total": 7000000000u64 }
    });
    let victim_stub = residency_stub(&victim_env);
    let mut policy = sidecar_policy();
    policy.vram_total_bytes = None;
    policy.minimum_remaining_vram = None;
    let victim = Arc::new(InstanceManager::new(
        "swarm",
        InstanceClient::new(reqwest::Client::new(), victim_stub.base_url(), None),
        Vec::new(),
        policy.clone(),
    ));
    let mut managers = HashMap::new();
    managers.insert("swarm".into(), victim);
    let pool = InstancePool::from_managers(managers, Some(supervisor_with_servers(&["swarm"])));
    pool.set_admission_engine(engine_for_policy(&policy));
    pool.make_room_for("cold", 1_000_000_000_000).await;
    assert!(
        victim_stub.recorded().is_empty(),
        "no budget means no admission I/O at all: {:?}",
        victim_stub.recorded()
    );
}

#[tokio::test]
async fn is_sleeping_reflects_fork_state_and_skips_instance_models() {
    // Grammar-less adopted servers (no /instances API) are the only models
    // that poll /props: their single context sleeps fork-side.
    let props = serde_json::json!({
        "is_sleeping": true,
        "default_generation_settings": { "n_ctx": 8192 }
    });
    let stub = plain_stub(&props);
    let manager = plain_manager(&stub, 1000);
    manager.set_instances_supported(false);
    assert_eq!(
        manager.is_sleeping().await,
        Some(true),
        "fork reports sleeping"
    );

    let stub2 = plain_stub(&serde_json::json!({
        "is_sleeping": false,
        "default_generation_settings": { "n_ctx": 8192 }
    }));
    let manager2 = plain_manager(&stub2, 1000);
    manager2.set_instances_supported(false);
    assert_eq!(manager2.is_sleeping().await, Some(false), "awake");

    // Instance models never poll /props — keyed on API support, not pool
    // fullness, so models serving only through on-demand role windows
    // (empty configured pool) resolve identically. Windows sleep
    // individually fork-side; the weights unload with the last window,
    // which the envelope reports.
    let stub3 = plain_stub(&serde_json::json!({ "is_sleeping": true }));
    let instance_manager = InstanceManager::new(
        "swarm",
        InstanceClient::new(reqwest::Client::new(), stub3.base_url(), None),
        vec![profile("ledger", "ledger")],
        sidecar_policy(),
    );
    assert_eq!(instance_manager.is_sleeping().await, Some(false));
    assert!(
        stub3.recorded().is_empty(),
        "instance models must not poll /props: {:?}",
        stub3.recorded()
    );
}

// -- resume (preserve-on-evict) ------------------------------------------

#[test]
fn eviction_score_weights_size_and_coldness() {
    use common_core::cache::eviction_score;
    let now = 1_000_000i64;
    // Equal coldness: the larger footprint scores higher (evicted first) -
    // a 10 GB weight pool outranks a context buffer of any recency within
    // reach, which is the OOM-avoidance priority.
    assert!(eviction_score(10_000_000_000, 100, now) > eviction_score(1_000, 100, now));
    assert!(eviction_score(10_000_000_000, now - 1, now) > eviction_score(1_000, now - 3600, now));
    // Equal size: the colder (older last_used) scores higher.
    assert!(eviction_score(1_000, 50, now) > eviction_score(1_000, 900, now));
    // Coldness scales within a size class: the same 10 GB pool idle a
    // minute is far more evictable than when used a second ago, so active
    // work is relatively protected by recency.
    assert!(
        eviction_score(10_000_000_000, now - 60, now)
            > eviction_score(10_000_000_000, now - 1, now)
    );
    // Never used = maximally cold.
    assert!(eviction_score(1_000, -1, now) > eviction_score(1_000, 1, now));
}

#[test]
fn resume_flag_round_trips_through_profiles() {
    // A profile with `resume: true` seeds the manager's map so the
    // aggregate and eviction see it.
    let manager = InstanceManager::new(
        "base",
        InstanceClient::new(reqwest::Client::new(), "http://x", None),
        vec![
            InstanceProfile {
                resume: true,
                ..profile("agent", "g")
            },
            profile("scratch", "g"),
        ],
        sidecar_policy(),
    );
    assert!(manager.resume_for("agent"));
    assert!(!manager.resume_for("scratch"));
    manager.set_resume("scratch", true);
    assert!(manager.resume_for("scratch"));
    manager.set_resume("agent", false);
    assert!(!manager.resume_for("agent"));
}

#[tokio::test]
async fn aggregate_reports_resume_overlay() {
    let envelope = serde_json::json!({
        "instances": [ instance_info("agent", "g", false, 1) ],
        "snapshots": [],
        "total": { "model": 1000, "context": 500, "compute": 500, "total": 2000 }
    });
    let stub = residency_stub(&envelope);
    let manager = manager_for_stub(&stub);
    manager.set_resume("agent", true);
    let mut managers = HashMap::new();
    managers.insert("swarm".into(), manager);
    let pool = InstancePool::from_managers(managers, None);
    let agg = pool.aggregate(None).await.expect("aggregate");
    let entry = agg["instances"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == "swarm:agent")
        .expect("aggregated entry");
    assert_eq!(
        entry["resume"], true,
        "aggregate overlays the router-side flag"
    );
}

#[tokio::test]
async fn aggregate_reports_weights_identity_overlay() {
    // The weights identity (`short_id`/`arch`/`quant`) set on the manager
    // is surfaced on each aggregated instance row, so `coral-router ps`
    // can show it without the weights file on the CLI's host.
    let envelope = serde_json::json!({
        "instances": [ instance_info("agent", "g", false, 1) ],
        "snapshots": [],
        "total": { "model": 1000, "context": 500, "compute": 500, "total": 2000 }
    });
    let stub = residency_stub(&envelope);
    let manager = Arc::new(
        InstanceManager::new(
            "swarm",
            InstanceClient::new(reqwest::Client::new(), stub.base_url(), None),
            Vec::new(),
            sidecar_policy(),
        )
        .with_weights_identity(WeightsIdentity {
            short_id: "deadbeefcafe".into(),
            arch: "llama".into(),
            quant: "q4_k_m".into(),
        }),
    );
    let mut managers = HashMap::new();
    managers.insert("swarm".into(), manager);
    let pool = InstancePool::from_managers(managers, None);
    let agg = pool.aggregate(None).await.expect("aggregate");
    let entry = agg["instances"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == "swarm:agent")
        .expect("aggregated entry");
    assert_eq!(entry["short_id"], "deadbeefcafe");
    assert_eq!(entry["arch"], "llama");
    assert_eq!(entry["quant"], "q4_k_m");
}

#[tokio::test]
async fn eviction_snapshots_resume_context_before_destroy() {
    // Budget 2000; over budget by a resume-marked unpinned context with a
    // pinned sibling keeping the weights resident. The resume context is
    // snapshotted (`POST .../agent/snapshot`) before it is destroyed, and
    // the pinned sibling is never touched.
    let mut agent = instance_info("agent", "g", false, 100);
    agent.vram_bytes = 2000;
    let envelope = serde_json::json!({
        "instances": [ instance_info("keep", "g", true, 0), agent ],
        "snapshots": [],
        "total": { "model": 5000, "context": 3000, "compute": 3000, "total": 11000 }
    });
    let stub = residency_stub(&envelope);
    let mut policy = sidecar_policy();
    policy.vram_total_bytes = Some(4000); // budget = 4000 - 2000 = 2000
    let manager = Arc::new(InstanceManager::new(
        "base",
        InstanceClient::new(reqwest::Client::new(), stub.base_url(), None),
        vec![session_profile("agent", "g", true)],
        policy.clone(),
    ));
    manager.set_resume("agent", true);
    let mut managers = HashMap::new();
    managers.insert("base".into(), manager);
    let pool = InstancePool::from_managers(managers, None);
    engine_cycle(&pool, &policy, &["base"]).await;

    let recorded = stub.recorded();
    let snapshot_posts: Vec<&str> = recorded
        .iter()
        .filter(|(m, p, _)| m == "POST" && *p == "/instances/agent/snapshot")
        .map(|(_, p, _)| p.as_str())
        .collect();
    assert_eq!(
        snapshot_posts.len(),
        1,
        "resume context snapshotted: {recorded:?}"
    );
    let deletes: Vec<&str> = recorded
        .iter()
        .filter(|(m, _, _)| m == "DELETE")
        .map(|(_, p, _)| p.as_str())
        .collect();
    assert!(
        deletes.contains(&"/instances/agent"),
        "resume context evicted"
    );
    assert!(
        !deletes.iter().any(|p| p.contains("keep")),
        "pinned context never evicted"
    );
}

#[tokio::test]
async fn pressure_evicts_pinned_only_last_resort_with_snapshot_first() {
    // The ledger scenario in miniature: the ONLY resident instance is
    // pinned (no session/resume flags anywhere), over budget with no
    // unpinned room to free. The pinned unit must still be evicted —
    // snapshot (`POST .../ledger/snapshot`) BEFORE destroy (`DELETE ...`),
    // then the weights unload — so it loads back and restores.
    let mut ledger = instance_info("ledger", "ledger", true, 0);
    ledger.model_bytes = 8000;
    ledger.vram_bytes = 2000;
    let envelope = serde_json::json!({
        "instances": [ ledger ],
        "snapshots": [],
        "total": { "model": 8000, "context": 1000, "compute": 1000, "total": 10000 }
    });
    let stub = residency_stub(&envelope);
    let policy = sidecar_policy(); // budget = 10000 - 2000 = 8000 < used 10000
    let mut managers = HashMap::new();
    managers.insert("swarm".into(), manager_for_stub(&stub));
    let pool = InstancePool::from_managers(managers, None);
    engine_cycle(&pool, &policy, &["swarm"]).await;

    let recorded = stub.recorded();
    let snapshot_idx = recorded
        .iter()
        .position(|(m, p, _)| m == "POST" && p == "/instances/ledger/snapshot");
    let delete_idx = recorded
        .iter()
        .position(|(m, p, _)| m == "DELETE" && p == "/instances/ledger");
    assert!(
        snapshot_idx.is_some(),
        "pinned evict snapshots first: {recorded:?}"
    );
    assert!(delete_idx.is_some(), "pinned context evicted: {recorded:?}");
    assert!(
        snapshot_idx < delete_idx,
        "snapshot before destroy: {recorded:?}"
    );
}

#[tokio::test]
async fn expire_resume_clears_idle_context_and_deletes_snapshot() {
    // `resume_ttl_s = 60`: an ancient (idle) resume context has its flag
    // cleared and its `-resume` snapshot deleted - the router concluding
    // the work is done. Within budget, so no eviction happens.
    let envelope = serde_json::json!({
        "instances": [
            instance_info("agent", "g", false, 100), // idle ~50 years
            instance_info("keep", "g", true, 0),
        ],
        "snapshots": [],
        "total": { "model": 1000, "context": 500, "compute": 500, "total": 2000 }
    });
    let stub = residency_stub(&envelope);
    let mut policy = sidecar_policy();
    policy.resume_ttl_s = Some(60);
    let manager = Arc::new(InstanceManager::new(
        "base",
        InstanceClient::new(reqwest::Client::new(), stub.base_url(), None),
        vec![session_profile("agent", "g", true)],
        policy.clone(),
    ));
    manager.set_resume("agent", true);
    let mut managers = HashMap::new();
    managers.insert("base".into(), manager);
    let pool = InstancePool::from_managers(managers, None);
    engine_cycle(&pool, &policy, &["base"]).await;

    assert!(
        !pool.manager("base").unwrap().resume_for("agent"),
        "idle resume cleared"
    );
    let recorded = stub.recorded();
    let deletes: Vec<&str> = recorded
        .iter()
        .filter(|(m, _, _)| m == "DELETE")
        .map(|(_, p, _)| p.as_str())
        .collect();
    assert!(
        deletes.contains(&"/instances/agent/snapshot/agent-resume"),
        "resume snapshot deleted on expiry: {deletes:?}"
    );
}

fn snapshot_entry(name: &str, instance: Option<&str>, size: u64, mtime: i64) -> serde_json::Value {
    let mut entry = serde_json::json!({
        "name": name,
        "size": size,
        "mtime": mtime,
        "n_ctx_seq": 1,
    });
    if let Some(instance) = instance {
        entry["instance"] = serde_json::Value::String(instance.into());
    }
    entry
}

fn retention_manager(
    stub: &StubServer,
    policy: &crate::config::SidecarConfig,
) -> Arc<InstanceManager> {
    Arc::new(InstanceManager::new(
        "base",
        InstanceClient::new(reqwest::Client::new(), stub.base_url(), None),
        vec![session_profile("agent", "g", true)],
        policy.clone(),
    ))
}

fn snapshot_deletes(stub: &StubServer) -> Vec<String> {
    stub.recorded()
        .iter()
        .filter(|(m, _, _)| m == "DELETE")
        .map(|(_, p, _)| p.clone())
        .collect()
}

#[tokio::test]
async fn snapshot_retention_deletes_only_expired_non_resume() {
    // `snapshot_ttl_s = 3600`: the ancient per-turn snapshot is deleted; the
    // fresh one, the resume-owned one (the resume lifecycle owns it, whatever
    // its age), and the legacy flat file (no owning instance) all survive.
    let now = common_core::now_secs() as i64;
    let envelope = serde_json::json!({
        "instances": [ instance_info("agent", "g", false, 100) ],
        "snapshots": [
            snapshot_entry("sess-000001-aaaaaaaa", Some("agent"), 1000, 100),
            snapshot_entry("sess-000002-bbbbbbbb", Some("agent"), 1000, now),
            snapshot_entry("agent-resume", Some("agent"), 1000, 100),
            snapshot_entry("legacy-flat", None, 1000, 100),
        ],
        "total": { "model": 1000, "context": 500, "compute": 500, "total": 2000 }
    });
    let stub = residency_stub(&envelope);
    let mut policy = sidecar_policy();
    policy.snapshot_ttl_s = Some(3600);
    let mut managers = HashMap::new();
    managers.insert("base".into(), retention_manager(&stub, &policy));
    let pool = InstancePool::from_managers(managers, None);
    engine_cycle(&pool, &policy, &["base"]).await;

    assert_eq!(
        snapshot_deletes(&stub),
        vec!["/instances/agent/snapshot/sess-000001-aaaaaaaa"],
        "only the expired non-resume snapshot is deleted",
    );
}

#[tokio::test]
async fn snapshot_retention_budget_deletes_oldest_first() {
    // No TTL, budget 10000 against two 6000-byte snapshots: the oldest goes,
    // the newest stays (6000 <= 10000).
    let now = common_core::now_secs() as i64;
    let envelope = serde_json::json!({
        "instances": [ instance_info("agent", "g", false, 100) ],
        "snapshots": [
            snapshot_entry("sess-old", Some("agent"), 6000, 100),
            snapshot_entry("sess-new", Some("agent"), 6000, now),
        ],
        "total": { "model": 1000, "context": 500, "compute": 500, "total": 2000 }
    });
    let stub = residency_stub(&envelope);
    let mut policy = sidecar_policy();
    policy.snapshot_budget_bytes = Some(10_000);
    let mut managers = HashMap::new();
    managers.insert("base".into(), retention_manager(&stub, &policy));
    let pool = InstancePool::from_managers(managers, None);
    engine_cycle(&pool, &policy, &["base"]).await;

    assert_eq!(
        snapshot_deletes(&stub),
        vec!["/instances/agent/snapshot/sess-old"],
        "over budget deletes oldest-first until under budget",
    );
}

#[tokio::test]
async fn snapshot_retention_disabled_without_limits() {
    // Neither knob set: even ancient snapshots are kept (today's behavior).
    let envelope = serde_json::json!({
        "instances": [ instance_info("agent", "g", false, 100) ],
        "snapshots": [ snapshot_entry("sess-old", Some("agent"), 6000, 100) ],
        "total": { "model": 1000, "context": 500, "compute": 500, "total": 2000 }
    });
    let stub = residency_stub(&envelope);
    let policy = sidecar_policy();
    let mut managers = HashMap::new();
    managers.insert("base".into(), retention_manager(&stub, &policy));
    let pool = InstancePool::from_managers(managers, None);
    engine_cycle(&pool, &policy, &["base"]).await;

    assert!(
        snapshot_deletes(&stub).is_empty(),
        "no limits configured -> no snapshot deleted",
    );
}

#[tokio::test]
async fn set_resume_false_deletes_snapshot() {
    let envelope = serde_json::json!({
        "instances": [ instance_info("agent", "g", false, 1) ],
        "snapshots": [],
        "total": { "model": 1000, "context": 500, "compute": 500, "total": 2000 }
    });
    let stub = residency_stub(&envelope);
    let mut managers = HashMap::new();
    managers.insert("swarm".into(), manager_for_stub(&stub));
    let pool = InstancePool::from_managers(managers, None);
    pool.set_resume("swarm", "agent", true)
        .await
        .expect("enable");
    assert!(pool.manager("swarm").unwrap().resume_for("agent"));
    pool.set_resume("swarm", "agent", false)
        .await
        .expect("disable");
    assert!(!pool.manager("swarm").unwrap().resume_for("agent"));
    let recorded = stub.recorded();
    let deletes: Vec<&str> = recorded
        .iter()
        .filter(|(m, _, _)| m == "DELETE")
        .map(|(_, p, _)| p.as_str())
        .collect();
    assert!(
        deletes.contains(&"/instances/agent/snapshot/agent-resume"),
        "disable deletes the resume snapshot: {deletes:?}"
    );
}

#[tokio::test]
async fn whole_model_is_largest_footprint_candidate() {
    // A model with NO pinned instances is a whole-model candidate: its
    // weights + all contexts. The whole-model unit outranks the individual
    // contexts, so its eviction drops every context on the way out. Rows
    // carry the shared weights footprint (the engine accounts from rows).
    let mut ctx_a = instance_info("ctx-a", "g", false, 100);
    ctx_a.model_bytes = 8000;
    let mut ctx_b = instance_info("ctx-b", "g", false, 200);
    ctx_b.model_bytes = 8000;
    let envelope = serde_json::json!({
        "instances": [ ctx_a, ctx_b ],
        "snapshots": [],
        "total": { "model": 8000, "context": 2000, "compute": 2000, "total": 12000 }
    });
    let stub = residency_stub(&envelope);
    let policy = sidecar_policy();
    let mut managers = HashMap::new();
    managers.insert("base".into(), manager_for_stub(&stub));
    let pool = InstancePool::from_managers(managers, None);
    engine_cycle(&pool, &policy, &["swarm"]).await;
    let recorded = stub.recorded();
    let deletes: Vec<&str> = recorded
        .iter()
        .filter(|(m, _, _)| m == "DELETE")
        .map(|(_, p, _)| p.as_str())
        .collect();
    assert!(
        deletes.contains(&"/instances/ctx-a") && deletes.contains(&"/instances/ctx-b"),
        "whole-model eviction drops every context: {deletes:?}"
    );
}

#[tokio::test]
async fn residency_all_pinned_over_budget_evicts_nothing() {
    // M10.1 characterization: over budget (used 10000 > budget 8000) but
    // every instance is pinned — there are no eviction candidates, so the
    // pass must DELETE nothing. Pinned instances never appear in the
    // engine's candidate set, and a model with any pinned instance is
    // never a whole-model candidate.
    let envelope = serde_json::json!({
        "instances": [
            instance_info("pinned-a", "g", true, 100),
            instance_info("pinned-b", "g", true, 200),
        ],
        "snapshots": [],
        "total": { "model": 5000, "context": 2500, "compute": 2500, "total": 10000 }
    });
    let stub = residency_stub(&envelope);
    let policy = sidecar_policy();
    let mut managers = HashMap::new();
    managers.insert("base".into(), manager_for_stub(&stub));
    let pool = InstancePool::from_managers(managers, None);
    engine_cycle(&pool, &policy, &["swarm"]).await;
    assert!(
        stub.recorded().iter().all(|(m, _, _)| m != "DELETE"),
        "all-pinned device over budget must still evict nothing"
    );
}

fn session_profile(name: &str, group: &str, resume: bool) -> InstanceProfile {
    InstanceProfile {
        embedding: None,
        name: Some(name.into()),
        group: Some(group.into()),
        count: 1,
        num_ctx: 16384,
        parallel: None,
        pinned: false,
        no_sleep: false,
        sleep_idle_seconds: None,
        default: false,
        resume,
        params: None,
        max_ctx: None,
        session: true,
    }
}

#[test]
fn session_for_reports_declared_intent() {
    // The manager answers whether a named context holds multi-step state
    // from its configured profiles; unknown names are one-shot (fail-open:
    // no snapshot).
    let manager = InstanceManager::new(
        "base",
        InstanceClient::new(reqwest::Client::new(), "http://x", None),
        vec![session_profile("agent", "g", true), profile("scratch", "g")],
        sidecar_policy(),
    );
    assert!(manager.session_for("agent"), "session:true profile");
    assert!(!manager.session_for("scratch"), "one-shot profile");
    assert!(
        !manager.session_for("unknown"),
        "unknown instance → one-shot (no snapshot)"
    );
}

#[tokio::test]
async fn one_shot_evict_destroys_without_snapshot() {
    // A one-shot context is plain-destroyed: zero snapshot calls even when
    // its router-side resume flag was set — inapplicable fields are dropped,
    // never errors.
    use fluent_llm::runtime::LlmContext as _LlmContext;

    let stub = residency_stub(&serde_json::json!({
        "instances": [],
        "snapshots": [],
        "total": { "model": 0, "context": 0, "compute": 0, "total": 0 }
    }));
    let manager = Arc::new(InstanceManager::new(
        "base",
        InstanceClient::new(reqwest::Client::new(), stub.base_url(), None),
        vec![profile("work", "g")],
        sidecar_policy(),
    ));
    manager.set_resume("work", true);
    let info = instance_info("work", "g", false, 100);
    let ctx = LlamaContext::from_info(Arc::clone(&manager), manager.client().clone(), &info, None);
    ctx.evict().await.expect("evict");

    let posts: Vec<String> = stub
        .recorded()
        .iter()
        .filter(|(m, p, _)| *m == "POST" && p.as_str().ends_with("/snapshot"))
        .map(|(m, p, _)| format!("{m} {p}"))
        .collect();
    assert!(
        posts.is_empty(),
        "one-shot eviction must issue zero snapshot calls, got: {posts:?}"
    );
    assert!(
        stub.recorded()
            .iter()
            .any(|(m, p, _)| *m == "DELETE" && p.as_str() == "/instances/work"),
        "one-shot eviction still destroys the context"
    );
}

#[tokio::test]
async fn session_evict_snapshots_before_destroy() {
    // A `session: true` context with `resume: true` keeps the
    // snapshot-before-destroy order through the real adapter.
    use fluent_llm::runtime::LlmContext as _LlmContext;

    let stub = residency_stub(&serde_json::json!({
        "instances": [],
        "snapshots": [],
        "total": { "model": 0, "context": 0, "compute": 0, "total": 0 }
    }));
    let manager = Arc::new(InstanceManager::new(
        "base",
        InstanceClient::new(reqwest::Client::new(), stub.base_url(), None),
        vec![session_profile("work", "g", true)],
        sidecar_policy(),
    ));
    let info = instance_info("work", "g", false, 100);
    let ctx = LlamaContext::from_info(Arc::clone(&manager), manager.client().clone(), &info, None);
    ctx.evict().await.expect("evict");

    let order: Vec<String> = stub
        .recorded()
        .iter()
        .filter(|(m, p, _)| {
            (*m == "POST" && p.as_str() == "/instances/work/snapshot")
                || (*m == "DELETE" && p.as_str() == "/instances/work")
        })
        .map(|(m, p, _)| format!("{m} {p}"))
        .collect();
    assert_eq!(
        order,
        vec![
            "POST /instances/work/snapshot".to_string(),
            "DELETE /instances/work".to_string(),
        ],
        "session eviction snapshots before destroying"
    );
}

#[test]
fn snapshot_identity_mode_resolution_prefers_model_then_role_then_auto() {
    use crate::config::{ModelEntry, SnapshotConfig, SnapshotMode};
    use std::collections::HashMap;
    let mut roles = HashMap::new();
    roles.insert(
        "quick".to_string(),
        crate::config::routing::RoleEntry {
            max_parallel: None,
            pinned: false,
            enable_thinking: None,
            filter_thinking: false,
            preserve_thinking: None,
            params: Default::default(),
            models: vec!["m".into()],
            snapshot: Some(SnapshotConfig {
                mode: SnapshotMode::Manual,
            }),
            escalation: None,
        },
    );
    // Unset everywhere → Auto (today's behavior).
    assert_eq!(
        super::manager::snapshot_mode_for("m", &ModelEntry::default(), &HashMap::new()),
        SnapshotMode::Auto
    );
    // Serving role with a mode → inherited.
    assert_eq!(
        super::manager::snapshot_mode_for("m", &ModelEntry::default(), &roles),
        SnapshotMode::Manual
    );
    // A non-serving role never leaks in.
    assert_eq!(
        super::manager::snapshot_mode_for("other", &ModelEntry::default(), &roles),
        SnapshotMode::Auto
    );
    // The model's own entry wins over every role binding.
    let entry = ModelEntry {
        snapshot: Some(SnapshotConfig {
            mode: SnapshotMode::Auto,
        }),
        ..ModelEntry::default()
    };
    assert_eq!(
        super::manager::snapshot_mode_for("m", &entry, &roles),
        SnapshotMode::Auto
    );
}

#[tokio::test]
async fn snapshot_identity_restore_rejects_on_quant_drift() {
    // The fork lists the snapshot (exists), but the stored record's quant
    // differs from the live identity → restore rejects instead of serving
    // stale KV. A matching identity restores.
    use fluent_llm::runtime::LlmKVCache as _LlmKVCache;

    let handler: StubHandler = Arc::new(|method, path, _body| {
        if method == "GET" && path == "/instances/work/snapshots" {
            (
                200,
                serde_json::json!([{ "name": "snap", "size": 1, "mtime": 0, "n_ctx_seq": 1 }])
                    .to_string(),
            )
        } else {
            (200, "{}".into())
        }
    });
    let stub = StubServer::start(handler);
    let client = InstanceClient::new(reqwest::Client::new(), stub.base_url(), None);
    let store = Arc::new(crate::kv_cache::SnapshotStore::new(
        Arc::new(crate::kv_cache::HotSnapshotIndex::new(10, 1024)),
        Arc::new(crate::kv_cache::ColdSnapshotIndex::metadata_only(86400)),
    ));
    store
        .store(crate::kv_cache::KvSnapshot {
            model: "base".into(),
            adapter: None,
            session_id: "work".into(),
            snapshot_name: "snap".into(),
            instance: Some("work".into()),
            file_path: std::path::PathBuf::new(),
            token_count: None,
            created_at: 0,
            last_used_at: 0,
            llama_cpp_version: None,
            model_quant: Some("Q4_K_M".into()),
            base_model_hash: None,
            turn_seq: None,
        })
        .expect("store record");
    let drifted = LlamaKVCache::new(client.clone(), "work".into(), "base".into())
        .with_store(Arc::clone(&store))
        .with_expected_identity(crate::kv_cache::SnapshotIdentity {
            base_model_hash: None,
            model_quant: Some("Q8_0".into()),
            llama_cpp_version: None,
        });
    assert!(
        drifted.restore("snap").await.is_err(),
        "quant drift must reject the restore"
    );
    let matching = LlamaKVCache::new(client, "work".into(), "base".into())
        .with_store(store)
        .with_expected_identity(crate::kv_cache::SnapshotIdentity {
            base_model_hash: None,
            model_quant: Some("Q4_K_M".into()),
            llama_cpp_version: None,
        });
    assert!(
        matching.restore("snap").await.is_ok(),
        "matching identity restores"
    );
    // No store attached → today's existence check, never an identity reject.
    let bare_handler: StubHandler = Arc::new(|method, path, _body| {
        if method == "GET" && path == "/instances/work/snapshots" {
            (
                200,
                serde_json::json!([{ "name": "snap", "size": 1, "mtime": 0, "n_ctx_seq": 1 }])
                    .to_string(),
            )
        } else {
            (200, "{}".into())
        }
    });
    let bare_stub = StubServer::start(bare_handler);
    let bare_client = InstanceClient::new(reqwest::Client::new(), bare_stub.base_url(), None);
    let bare = LlamaKVCache::new(bare_client, "work".into(), "base".into());
    assert!(bare.restore("snap").await.is_ok());
    assert!(bare.restore("ghost").await.is_err());
}

#[tokio::test]
async fn snapshot_identity_manual_evict_saves_nothing() {
    // `manual` snapshot mode: a resume-marked session context is destroyed
    // WITHOUT the snapshot-before-destroy save — the operator asked for no
    // silent saves. The destroy still happens.
    use fluent_llm::runtime::LlmContext as _LlmContext;

    let stub = residency_stub(&serde_json::json!({
        "instances": [],
        "snapshots": [],
        "total": { "model": 0, "context": 0, "compute": 0, "total": 0 }
    }));
    let manager = Arc::new(
        InstanceManager::new(
            "base",
            InstanceClient::new(reqwest::Client::new(), stub.base_url(), None),
            vec![session_profile("work", "g", true)],
            sidecar_policy(),
        )
        .with_snapshot_mode(crate::config::SnapshotMode::Manual),
    );
    assert_eq!(manager.snapshot_mode(), crate::config::SnapshotMode::Manual);
    let info = instance_info("work", "g", false, 100);
    let ctx = LlamaContext::from_info(Arc::clone(&manager), manager.client().clone(), &info, None);
    ctx.evict().await.expect("evict");

    let posts: Vec<String> = stub
        .recorded()
        .iter()
        .filter(|(m, p, _)| *m == "POST" && p.as_str().ends_with("/snapshot"))
        .map(|(m, p, _)| format!("{m} {p}"))
        .collect();
    assert!(
        posts.is_empty(),
        "manual eviction must issue zero snapshot calls, got: {posts:?}"
    );
    assert!(
        stub.recorded()
            .iter()
            .any(|(m, p, _)| *m == "DELETE" && p.as_str() == "/instances/work"),
        "manual eviction still destroys the context"
    );
}

#[tokio::test]
async fn snapshot_identity_auto_evict_preserves_save_before_destroy() {
    // Explicit `auto` is today's behavior: the save-before-destroy order
    // holds, and the default mode is `auto` (compat: unset behaves as today).
    use fluent_llm::runtime::LlmContext as _LlmContext;

    let stub = residency_stub(&serde_json::json!({
        "instances": [],
        "snapshots": [],
        "total": { "model": 0, "context": 0, "compute": 0, "total": 0 }
    }));
    let default_manager = Arc::new(InstanceManager::new(
        "base",
        InstanceClient::new(reqwest::Client::new(), stub.base_url(), None),
        vec![session_profile("work", "g", true)],
        sidecar_policy(),
    ));
    assert_eq!(
        default_manager.snapshot_mode(),
        crate::config::SnapshotMode::Auto,
        "unset snapshot mode defaults to auto"
    );
    let manager = Arc::new(
        InstanceManager::new(
            "base",
            InstanceClient::new(reqwest::Client::new(), stub.base_url(), None),
            vec![session_profile("work", "g", true)],
            sidecar_policy(),
        )
        .with_snapshot_mode(crate::config::SnapshotMode::Auto),
    );
    let info = instance_info("work", "g", false, 100);
    let ctx = LlamaContext::from_info(Arc::clone(&manager), manager.client().clone(), &info, None);
    ctx.evict().await.expect("evict");

    let order: Vec<String> = stub
        .recorded()
        .iter()
        .filter(|(m, p, _)| {
            (*m == "POST" && p.as_str() == "/instances/work/snapshot")
                || (*m == "DELETE" && p.as_str() == "/instances/work")
        })
        .map(|(m, p, _)| format!("{m} {p}"))
        .collect();
    assert_eq!(
        order,
        vec![
            "POST /instances/work/snapshot".to_string(),
            "DELETE /instances/work".to_string(),
        ],
        "auto eviction keeps save-before-destroy"
    );
}

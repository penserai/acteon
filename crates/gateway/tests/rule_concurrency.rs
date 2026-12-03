use std::sync::{Arc, Mutex};
use std::time::Duration;

use acteon_core::{Action, ActionOutcome};
use acteon_gateway::GatewayBuilder;
use acteon_rules::{
    Rule, RuleAction, RuleError, RuleFrontend,
    ir::expr::{BinaryOp, Expr},
};
use acteon_state::{
    KeyKind, StateKey, StateStore,
    testing::faults::{FaultStore, FaultTiming, ReadOperation},
};
use acteon_state_memory::{MemoryDistributedLock, MemoryStateStore};

fn policy(name: &str) -> Rule {
    Rule::new(name, Expr::Bool(true), RuleAction::Suppress)
}

struct RulesDirectory(std::path::PathBuf);
impl RulesDirectory {
    fn path(&self) -> &std::path::Path {
        &self.0
    }
}
impl Drop for RulesDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct PausedFrontend {
    entered: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    resume: Mutex<std::sync::mpsc::Receiver<()>>,
}
impl RuleFrontend for PausedFrontend {
    fn extensions(&self) -> &[&str] {
        &["test"]
    }
    fn parse(&self, _: &str) -> Result<Vec<Rule>, RuleError> {
        self.entered
            .lock()
            .unwrap()
            .take()
            .unwrap()
            .send(())
            .unwrap();
        self.resume
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        Ok(vec![policy("older")])
    }
}

#[tokio::test]
async fn slow_reload_cannot_replace_newer_reload_or_toggle() {
    for newer in ["reload", "toggle", "failed"] {
        let gateway = Arc::new(
            GatewayBuilder::new()
                .state(Arc::new(MemoryStateStore::new()))
                .lock(Arc::new(MemoryDistributedLock::new()))
                .rules(vec![policy("original")])
                .build()
                .unwrap(),
        );
        let directory = RulesDirectory(
            std::env::temp_dir().join(format!("acteon-concurrency-{}", uuid::Uuid::new_v4())),
        );
        std::fs::create_dir(directory.path()).unwrap();
        std::fs::write(directory.path().join("policy.test"), "paused").unwrap();
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (resume_tx, resume_rx) = std::sync::mpsc::channel();
        let frontend: Arc<dyn RuleFrontend> = Arc::new(PausedFrontend {
            entered: Mutex::new(Some(entered_tx)),
            resume: Mutex::new(resume_rx),
        });
        let path = directory.path().to_path_buf();
        let worker_gateway = gateway.clone();
        let loading = tokio::spawn(async move {
            worker_gateway
                .load_rules_from_directory_async(path, vec![frontend])
                .await
        });
        tokio::time::timeout(Duration::from_secs(2), entered_rx)
            .await
            .unwrap()
            .unwrap();
        match newer {
            "reload" => {
                std::fs::write(directory.path().join("new.yaml"), "rules:\n  - name: newer\n    condition:\n      field: action.action_type\n      eq: send\n    action:\n      type: suppress\n").unwrap();
                gateway
                    .load_rules_from_directory_async(
                        directory.path().to_path_buf(),
                        vec![Arc::new(acteon_rules_yaml::YamlFrontend)],
                    )
                    .await
                    .unwrap();
            }
            "toggle" => assert!(gateway.disable_rule("original")),
            _ => assert!(
                gateway
                    .load_rules_from_directory_async(directory.path().join("missing"), vec![])
                    .await
                    .is_err()
            ),
        }
        resume_tx.send(()).unwrap();
        let result = loading.await.unwrap();
        if newer == "failed" {
            assert_eq!(result.unwrap(), 1);
            assert_eq!(gateway.rules()[0].name, "older");
        } else {
            assert!(result.unwrap_err().to_string().contains("superseded"));
            assert_eq!(
                gateway.rules()[0].name,
                if newer == "reload" {
                    "newer"
                } else {
                    "original"
                }
            );
            if newer == "toggle" {
                assert!(!gateway.rules()[0].enabled);
            }
        }
    }
}

#[tokio::test]
async fn dispatch_keeps_rule_metadata_and_interval_references_from_one_snapshot() {
    let store = Arc::new(FaultStore::new(Arc::new(MemoryStateStore::new())));
    store
        .set(
            &StateKey::new("ns", "tenant", KeyKind::State, "gate"),
            "ready",
            None,
        )
        .await
        .unwrap();
    let mut old = Rule::new(
        "policy",
        Expr::Binary(
            BinaryOp::Eq,
            Box::new(Expr::StateGet("gate".into())),
            Box::new(Expr::String("ready".into())),
        ),
        RuleAction::Allow,
    );
    old.metadata
        .insert("llm_policy".into(), "old-policy".into());
    old.mute_time_intervals.push("always".into());
    let mut new = old.clone();
    new.metadata
        .insert("llm_policy".into(), "new-policy".into());
    new.mute_time_intervals.clear();
    // Missing provider after the new policy is intentional: only the old
    // snapshot should mute. No external effect is needed to observe the change.
    let evaluator = Arc::new(acteon_llm::CapturingLlmEvaluator::new());
    let now = chrono::Utc::now();
    let interval = acteon_core::TimeInterval {
        name: "always".into(),
        namespace: "ns".into(),
        tenant: "tenant".into(),
        time_ranges: vec![acteon_core::TimeRange::default()],
        location: None,
        description: None,
        created_by: "test".into(),
        created_at: now,
        updated_at: now,
    };
    let gateway = Arc::new(
        GatewayBuilder::new()
            .state(store.clone())
            .lock(Arc::new(MemoryDistributedLock::new()))
            .rules(vec![old])
            .llm_evaluator(evaluator.clone())
            .time_intervals(vec![interval])
            .build()
            .unwrap(),
    );
    let (entered, resume) = store
        .pause_next_read(KeyKind::State, ReadOperation::Get, FaultTiming::Before)
        .unwrap();
    let worker_gateway = gateway.clone();
    let dispatch = tokio::spawn(async move {
        worker_gateway
            .dispatch(
                Action::new("ns", "tenant", "sink", "send", serde_json::json!({})),
                None,
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(2), entered)
        .await
        .unwrap()
        .unwrap();
    gateway.reload_rules(vec![new]);
    resume.send(()).unwrap();
    assert!(matches!(
        dispatch.await.unwrap().unwrap(),
        ActionOutcome::Muted { .. }
    ));
    assert_eq!(evaluator.captured_policies(), vec!["old-policy"]);
    let outcome = gateway
        .dispatch(
            Action::new("ns", "tenant", "sink", "send", serde_json::json!({})),
            None,
        )
        .await;
    assert!(!matches!(outcome, Ok(ActionOutcome::Muted { .. })));
    assert_eq!(
        evaluator.captured_policies(),
        vec!["old-policy", "new-policy"]
    );
}

use acteon_provider::{Provider, ProviderError};
struct PausedProvider {
    entered: Arc<tokio::sync::Notify>,
    resume: Arc<tokio::sync::Notify>,
}
impl Provider for PausedProvider {
    fn name(&self) -> &'static str {
        "sink"
    }
    async fn execute(&self, _: &Action) -> Result<acteon_core::ProviderResponse, ProviderError> {
        self.entered.notify_one();
        self.resume.notified().await;
        Ok(acteon_core::ProviderResponse::success(
            serde_json::json!({}),
        ))
    }
    fn health_check(&self) -> impl std::future::Future<Output = Result<(), ProviderError>> {
        std::future::ready(Ok(()))
    }
}

/// Reproducible contention experiment, not a latency SLA. The legacy arm
/// reconstructs the former server lock boundary around the same runtime.
#[tokio::test]
#[ignore = "explicit contention measurement; adds about five seconds"]
async fn measure_slow_provider_reload_contention() {
    let directory = RulesDirectory(
        std::env::temp_dir().join(format!("acteon-contention-{}", uuid::Uuid::new_v4())),
    );
    std::fs::create_dir(directory.path()).unwrap();
    std::fs::write(directory.path().join("rules.yaml"), "rules: []").unwrap();
    for legacy in [true, false] {
        let entered = Arc::new(tokio::sync::Notify::new());
        let resume = Arc::new(tokio::sync::Notify::new());
        let gateway = Arc::new(
            GatewayBuilder::new()
                .state(Arc::new(MemoryStateStore::new()))
                .lock(Arc::new(MemoryDistributedLock::new()))
                .provider(Arc::new(PausedProvider {
                    entered: entered.clone(),
                    resume: resume.clone(),
                }))
                .build()
                .unwrap(),
        );
        let outer = Arc::new(tokio::sync::RwLock::new(gateway.clone()));
        let mut samples = Vec::new();
        for _ in 0..100 {
            let gw = gateway.clone();
            let locked = outer.clone();
            let dispatch = tokio::spawn(async move {
                let action = Action::new("ns", "tenant", "sink", "send", serde_json::json!({}));
                if legacy {
                    locked.read().await.dispatch(action, None).await
                } else {
                    gw.dispatch(action, None).await
                }
            });
            entered.notified().await;
            let release = resume.clone();
            let timer = tokio::spawn(async move {
                // A defined latency workload; correctness tests above use
                // barriers exclusively and do not depend on this timer.
                tokio::time::sleep(Duration::from_millis(20)).await;
                release.notify_one();
            });
            let start = std::time::Instant::now();
            if legacy {
                outer
                    .write()
                    .await
                    .load_rules_from_directory(
                        directory.path(),
                        &[&acteon_rules_yaml::YamlFrontend],
                    )
                    .unwrap();
            } else {
                gateway
                    .load_rules_from_directory_async(
                        directory.path().to_path_buf(),
                        vec![Arc::new(acteon_rules_yaml::YamlFrontend)],
                    )
                    .await
                    .unwrap();
            }
            samples.push(start.elapsed());
            assert!(matches!(
                dispatch.await.unwrap().unwrap(),
                ActionOutcome::Executed(_)
            ));
            timer.await.unwrap();
        }
        samples.sort_unstable();
        println!(
            "{}: n=100 provider=20ms reload p50={:.3}ms p95={:.3}ms p99={:.3}ms",
            if legacy {
                "legacy outer lock"
            } else {
                "shared runtime"
            },
            samples[49].as_secs_f64() * 1000.0,
            samples[94].as_secs_f64() * 1000.0,
            samples[98].as_secs_f64() * 1000.0
        );
    }
}

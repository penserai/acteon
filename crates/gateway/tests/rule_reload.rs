//! Reload failures must preserve policy, not turn the gateway into allow-all.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use acteon_core::{Action, ActionOutcome};
use acteon_gateway::{Gateway, GatewayBuilder};
use acteon_provider::LogProvider;
use acteon_rules::ir::expr::Expr;
use acteon_rules::{Rule, RuleAction, RuleError, RuleFrontend};
use acteon_rules_yaml::YamlFrontend;
use acteon_state_memory::{MemoryDistributedLock, MemoryStateStore};

struct RulesDirectory(PathBuf);

impl RulesDirectory {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("acteon-rule-reload-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn write(&self, name: &str, content: &str) {
        std::fs::write(self.0.join(name), content).unwrap();
    }
}

impl Drop for RulesDirectory {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
        }
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn gateway() -> Gateway {
    GatewayBuilder::new()
        .state(Arc::new(MemoryStateStore::new()))
        .lock(Arc::new(MemoryDistributedLock::new()))
        .provider(Arc::new(LogProvider::new("sink")))
        .rules(vec![
            Rule::new("original-policy", Expr::Bool(true), RuleAction::Suppress)
                .with_version(7)
                .with_description("Must survive a failed reload"),
        ])
        .build()
        .unwrap()
}

async fn dispatch(gateway: &Gateway) -> ActionOutcome {
    gateway
        .dispatch(
            Action::new("ns", "tenant", "sink", "send", serde_json::json!({})),
            None,
        )
        .await
        .unwrap()
}

async fn assert_original_policy(gateway: &Gateway, original: &serde_json::Value) {
    assert_eq!(serde_json::to_value(gateway.rules()).unwrap(), *original);
    assert!(matches!(
        dispatch(gateway).await,
        ActionOutcome::Suppressed { rule } if rule == "original-policy"
    ));
}

#[tokio::test]
async fn malformed_yaml_preserves_active_rules_and_dispatch_verdict() {
    let directory = RulesDirectory::new();
    directory.write("broken.yaml", "rules: [");
    let gateway = gateway();
    let original = serde_json::to_value(gateway.rules()).unwrap();

    assert!(
        gateway
            .load_rules_from_directory(&directory.0, &[&YamlFrontend])
            .is_err()
    );
    assert_original_policy(&gateway, &original).await;
}

/// Fail after one successful parse regardless of filesystem iteration order.
struct FailSecondFile(AtomicUsize);

impl RuleFrontend for FailSecondFile {
    fn extensions(&self) -> &[&str] {
        &["test"]
    }

    fn parse(&self, _content: &str) -> Result<Vec<Rule>, RuleError> {
        if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
            Ok(vec![Rule::new(
                "partial-replacement",
                Expr::Bool(true),
                RuleAction::Allow,
            )])
        } else {
            Err(RuleError::Parse("second file failed".into()))
        }
    }
}

#[tokio::test]
async fn failure_after_a_successful_parse_never_installs_partial_policy() {
    let directory = RulesDirectory::new();
    directory.write("one.test", "first");
    directory.write("two.test", "second");
    let frontend = FailSecondFile(AtomicUsize::new(0));
    let gateway = gateway();
    let original = serde_json::to_value(gateway.rules()).unwrap();

    assert!(
        gateway
            .load_rules_from_directory(&directory.0, &[&frontend])
            .is_err()
    );
    assert_eq!(frontend.0.load(Ordering::SeqCst), 2);
    assert_original_policy(&gateway, &original).await;
}

#[tokio::test]
async fn directory_read_errors_preserve_active_policy() {
    let directory = RulesDirectory::new();
    directory.write("not-a-directory", "contents");
    let gateway = gateway();
    let original = serde_json::to_value(gateway.rules()).unwrap();

    for name in ["missing", "not-a-directory"] {
        assert!(
            gateway
                .load_rules_from_directory(&directory.0.join(name), &[&YamlFrontend])
                .is_err()
        );
        assert_original_policy(&gateway, &original).await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn unreadable_directory_preserves_active_policy() {
    use std::os::unix::fs::PermissionsExt;

    let directory = RulesDirectory::new();
    std::fs::set_permissions(&directory.0, std::fs::Permissions::from_mode(0o000)).unwrap();
    // Root can bypass directory permissions. Other read errors are covered above.
    if std::fs::read_dir(&directory.0).is_ok() {
        return;
    }
    let gateway = gateway();
    let original = serde_json::to_value(gateway.rules()).unwrap();
    assert!(
        gateway
            .load_rules_from_directory(&directory.0, &[&YamlFrontend])
            .is_err()
    );
    assert_original_policy(&gateway, &original).await;
}

#[tokio::test]
async fn successful_reload_replaces_all_rules_and_preserves_metadata_and_priority() {
    let directory = RulesDirectory::new();
    directory.write(
        "rules.yaml",
        r"
rules:
  - name: fallback-allow
    priority: 90
    condition: {field: action.action_type, eq: send}
    action: {type: allow}
  - name: disabled-allow
    priority: 0
    enabled: false
    condition: {field: action.action_type, eq: send}
    action: {type: allow}
  - name: replacement-policy
    priority: 10
    description: Replacement suppression policy
    metadata: {owner: operations}
    condition: {field: action.action_type, eq: send}
    action: {type: suppress}
",
    );
    let mut expected = YamlFrontend
        .parse_file(&directory.0.join("rules.yaml"))
        .unwrap();
    expected.sort_by_key(|rule| rule.priority);
    let gateway = gateway();

    assert_eq!(
        gateway
            .load_rules_from_directory(&directory.0, &[&YamlFrontend])
            .unwrap(),
        3
    );
    assert_eq!(
        serde_json::to_value(gateway.rules()).unwrap(),
        serde_json::to_value(expected).unwrap()
    );
    assert!(
        matches!(dispatch(&gateway).await, ActionOutcome::Suppressed { rule } if rule == "replacement-policy")
    );
}

#[tokio::test]
async fn successful_empty_reload_explicitly_clears_rules() {
    let directory = RulesDirectory::new();
    directory.write("ignored.txt", "not a rule file");
    let gateway = gateway();

    assert_eq!(
        gateway
            .load_rules_from_directory(&directory.0, &[&YamlFrontend])
            .unwrap(),
        0
    );
    assert!(gateway.rules().is_empty());
    assert!(matches!(
        dispatch(&gateway).await,
        ActionOutcome::Executed(_)
    ));
}

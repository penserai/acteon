use std::collections::HashSet;

use acteon_core::{ChainConfig, ChainState, ChainStatus, ChainStepConfig, StepKind};

use crate::audit_helpers::is_adjacent_in_path;
use crate::error::GatewayError;

use super::Gateway;

impl Gateway {
    /// Build a DAG visualization for a chain configuration, optionally enriched
    /// with runtime state from a running or completed chain execution.
    pub fn build_chain_dag<'a>(
        &'a self,
        chain_name: &'a str,
        chain_state: Option<&'a ChainState>,
        depth: usize,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<acteon_core::DagResponse, GatewayError>>
                + Send
                + 'a,
        >,
    > {
        Box::pin(async move {
            const MAX_DEPTH: usize = 10;
            if depth > MAX_DEPTH {
                return Err(GatewayError::ChainError(format!(
                    "sub-chain DAG depth exceeds maximum of {MAX_DEPTH}"
                )));
            }

            // Instance DAGs render the definition the execution actually
            // runs against; definition DAGs use the live registry.
            let pinned = match chain_state {
                Some(state) => self.execution_config(state).await?,
                None => None,
            };
            let chain_config = match pinned {
                Some(config) => config,
                None => self.chain_domain.get(chain_name).ok_or_else(|| {
                    GatewayError::ChainError(format!(
                        "chain configuration not found for DAG: {chain_name}"
                    ))
                })?,
            };

            let mut nodes = Vec::new();
            let mut edges = Vec::new();
            let execution_path = chain_state
                .map(|s| s.execution_path.clone())
                .unwrap_or_default();
            let execution_path_set: HashSet<&str> =
                execution_path.iter().map(String::as_str).collect();

            for (i, step) in chain_config.steps.iter().enumerate() {
                nodes.push(self.build_dag_step_node(step, i, chain_state, depth).await);
                Self::append_dag_step_edges(
                    &chain_config,
                    step,
                    i,
                    &execution_path,
                    &execution_path_set,
                    &mut edges,
                );
            }

            Ok(acteon_core::DagResponse {
                chain_name: chain_name.to_string(),
                chain_id: chain_state.map(|s| s.chain_id.clone()),
                status: chain_state.map(|s| Self::chain_status_label(&s.status).to_string()),
                nodes,
                edges,
                execution_path,
            })
        })
    }

    async fn build_dag_step_node(
        &self,
        step: &ChainStepConfig,
        step_idx: usize,
        chain_state: Option<&ChainState>,
        depth: usize,
    ) -> acteon_core::DagNode {
        let step_status = chain_state.map(|s| Self::compute_dag_step_status(step, step_idx, s));
        let (node_type, sub_chain_name) = match step.kind() {
            StepKind::Provider => ("step".to_string(), None),
            StepKind::SubChain(name) => (step.kind().label().to_string(), Some(name.to_string())),
            kind => (kind.label().to_string(), None),
        };

        let (child_chain_id, children) = if let StepKind::SubChain(sub_name) = step.kind() {
            self.resolve_sub_chain_dag(sub_name, step_idx, chain_state, depth)
                .await
        } else {
            (None, None)
        };

        let (parallel_children, parallel_join) = if let StepKind::Parallel(group) = step.kind() {
            Self::build_parallel_dag_children(group, chain_state)
        } else {
            (None, None)
        };

        let attempt = chain_state
            .and_then(|s| s.step_attempts.get(step_idx).copied())
            .filter(|&a| a > 0);
        let max_retries = step.retry.as_ref().map(|r| r.max_retries);

        acteon_core::DagNode {
            name: step.name.clone(),
            node_type,
            provider: match step.kind() {
                StepKind::Dispatch(dispatch) => Some(dispatch.provider.clone()),
                _ if step.provider.is_empty() => None,
                _ => Some(step.provider.clone()),
            },
            action_type: match step.kind() {
                StepKind::Dispatch(dispatch) => Some(dispatch.action_type.clone()),
                _ if step.action_type.is_empty() => None,
                _ => Some(step.action_type.clone()),
            },
            sub_chain_name,
            status: step_status,
            child_chain_id,
            children,
            parallel_children,
            parallel_join,
            attempt,
            max_retries,
        }
    }

    fn compute_dag_step_status(
        step: &ChainStepConfig,
        step_idx: usize,
        state: &ChainState,
    ) -> String {
        if let Some(result) = state.step_results.get(step_idx).and_then(Option::as_ref) {
            if result.success {
                "completed".to_string()
            } else {
                "failed".to_string()
            }
        } else if state.current_step == step_idx
            && matches!(
                state.status,
                ChainStatus::Running | ChainStatus::WaitingSubChain | ChainStatus::WaitingParallel
            )
        {
            if matches!(step.kind(), StepKind::SubChain(_))
                && state.status == ChainStatus::WaitingSubChain
            {
                "waiting_sub_chain".to_string()
            } else if matches!(step.kind(), StepKind::Parallel(_))
                && state.status == ChainStatus::WaitingParallel
            {
                "waiting_parallel".to_string()
            } else {
                "running".to_string()
            }
        } else {
            "pending".to_string()
        }
    }

    async fn resolve_sub_chain_dag(
        &self,
        sub_name: &str,
        step_idx: usize,
        chain_state: Option<&ChainState>,
        depth: usize,
    ) -> (Option<String>, Option<Box<acteon_core::DagResponse>>) {
        if let Some(state) = chain_state
            && let Ok(Some(child_state)) = self
                .find_child_chain_for_step(state, sub_name, step_idx)
                .await
        {
            let child_id = Some(child_state.chain_id.clone());
            let children = self
                .build_chain_dag(sub_name, Some(&child_state), depth + 1)
                .await
                .ok()
                .map(Box::new);
            return (child_id, children);
        }
        let children = self
            .build_chain_dag(sub_name, None, depth + 1)
            .await
            .ok()
            .map(Box::new);
        (None, children)
    }

    fn build_parallel_dag_children(
        group: &acteon_core::chain::ParallelStepGroup,
        chain_state: Option<&ChainState>,
    ) -> (Option<Vec<acteon_core::DagNode>>, Option<String>) {
        let p_children: Vec<acteon_core::DagNode> = group
            .steps
            .iter()
            .map(|sub_step| {
                let sub_status = chain_state.and_then(|s| {
                    s.parallel_sub_results.get(&sub_step.name).map(|r| {
                        if r.success {
                            "completed".to_string()
                        } else {
                            "failed".to_string()
                        }
                    })
                });
                acteon_core::DagNode {
                    name: sub_step.name.clone(),
                    node_type: "step".to_string(),
                    provider: (!sub_step.provider.is_empty()).then(|| sub_step.provider.clone()),
                    action_type: (!sub_step.action_type.is_empty())
                        .then(|| sub_step.action_type.clone()),
                    sub_chain_name: None,
                    status: sub_status,
                    child_chain_id: None,
                    children: None,
                    parallel_children: None,
                    parallel_join: None,
                    attempt: None,
                    max_retries: None,
                }
            })
            .collect();
        let join_str = match group.join {
            acteon_core::chain::ParallelJoinPolicy::All => "all",
            acteon_core::chain::ParallelJoinPolicy::Any => "any",
        };
        (Some(p_children), Some(join_str.to_string()))
    }

    fn append_dag_step_edges(
        chain_config: &ChainConfig,
        step: &ChainStepConfig,
        step_idx: usize,
        execution_path: &[String],
        execution_path_set: &HashSet<&str>,
        edges: &mut Vec<acteon_core::DagEdge>,
    ) {
        let on_edge = |source: &str, target: &str| {
            execution_path_set.contains(source)
                && execution_path_set.contains(target)
                && is_adjacent_in_path(execution_path, source, target)
        };

        if !step.has_branches() && step_idx + 1 < chain_config.steps.len() {
            let target = &chain_config.steps[step_idx + 1].name;
            edges.push(acteon_core::DagEdge {
                source: step.name.clone(),
                target: target.clone(),
                label: None,
                on_execution_path: on_edge(&step.name, target),
            });
        }

        for branch in &step.branches {
            let label = format!(
                "{} {:?} {}",
                branch.field,
                branch.operator,
                branch
                    .value
                    .as_ref()
                    .map_or_else(String::new, std::string::ToString::to_string)
            );
            edges.push(acteon_core::DagEdge {
                source: step.name.clone(),
                target: branch.target.clone(),
                label: Some(label),
                on_execution_path: on_edge(&step.name, &branch.target),
            });
        }

        if let Some(ref default_next) = step.default_next {
            edges.push(acteon_core::DagEdge {
                source: step.name.clone(),
                target: default_next.clone(),
                label: Some("default".to_string()),
                on_execution_path: on_edge(&step.name, default_next),
            });
        }
    }

    fn chain_status_label(status: &ChainStatus) -> &'static str {
        match status {
            ChainStatus::Running => "running",
            ChainStatus::Completed => "completed",
            ChainStatus::Failed => "failed",
            ChainStatus::Cancelled => "cancelled",
            ChainStatus::TimedOut => "timed_out",
            ChainStatus::WaitingSubChain => "waiting_sub_chain",
            ChainStatus::WaitingParallel => "waiting_parallel",
            ChainStatus::WaitingTimer => "waiting_timer",
            ChainStatus::WaitingSignal => "waiting_signal",
            ChainStatus::WaitingWorker => "waiting_worker",
            ChainStatus::WaitingProvider => "waiting_provider",
        }
    }
}

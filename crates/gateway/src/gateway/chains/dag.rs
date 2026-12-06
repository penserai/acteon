use acteon_core::{ChainState, ChainStatus, StepKind};

use crate::audit_helpers::is_adjacent_in_path;
use crate::error::GatewayError;

use super::Gateway;

impl Gateway {
    /// Build a DAG visualization for a chain configuration, optionally enriched
    /// with runtime state from a running or completed chain execution.
    #[allow(clippy::too_many_lines)]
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
            let execution_path_set: std::collections::HashSet<&str> =
                execution_path.iter().map(String::as_str).collect();

            for (i, step) in chain_config.steps.iter().enumerate() {
                let step_status = chain_state.map(|s| {
                    // `step_results` is sized to the chain's ORIGINAL length; if
                    // the definition has since grown, `i` can exceed it. Use
                    // `.get` so a not-yet-recorded step reads as pending rather
                    // than panicking (reachable via the public DAG endpoints).
                    if let Some(result) = s.step_results.get(i).and_then(Option::as_ref) {
                        if result.success {
                            "completed".to_string()
                        } else {
                            "failed".to_string()
                        }
                    } else if s.current_step == i
                        && (s.status == ChainStatus::Running
                            || s.status == ChainStatus::WaitingSubChain
                            || s.status == ChainStatus::WaitingParallel)
                    {
                        if matches!(step.kind(), StepKind::SubChain(_))
                            && s.status == ChainStatus::WaitingSubChain
                        {
                            "waiting_sub_chain".to_string()
                        } else if matches!(step.kind(), StepKind::Parallel(_))
                            && s.status == ChainStatus::WaitingParallel
                        {
                            "waiting_parallel".to_string()
                        } else {
                            "running".to_string()
                        }
                    } else {
                        "pending".to_string()
                    }
                });

                // Provider steps keep the legacy `"step"` node type; the
                // other kinds use their definition-field label, giving the
                // DAG distinct timer / wait_for_signal / worker nodes.
                let (node_type, sub_chain_name) = match step.kind() {
                    StepKind::Provider => ("step".to_string(), None),
                    StepKind::SubChain(name) => {
                        (step.kind().label().to_string(), Some(name.to_string()))
                    }
                    kind => (kind.label().to_string(), None),
                };

                // For sub-chain steps, recurse into the sub-chain definition.
                // If a child chain exists at runtime, use its state; otherwise show
                // the definition-only structure so the hierarchy is always visible.
                let mut child_chain_id = None;
                let mut children = None;
                if let StepKind::SubChain(sub_name) = step.kind() {
                    if let Some(state) = chain_state {
                        if let Ok(Some(child_state)) =
                            self.find_child_chain_for_step(state, sub_name, i).await
                        {
                            child_chain_id = Some(child_state.chain_id.clone());
                            if let Ok(child_dag) = self
                                .build_chain_dag(sub_name, Some(&child_state), depth + 1)
                                .await
                            {
                                children = Some(Box::new(child_dag));
                            }
                        } else if let Ok(child_dag) =
                            self.build_chain_dag(sub_name, None, depth + 1).await
                        {
                            // No child chain spawned yet — show definition structure.
                            children = Some(Box::new(child_dag));
                        }
                    } else if let Ok(child_dag) =
                        self.build_chain_dag(sub_name, None, depth + 1).await
                    {
                        children = Some(Box::new(child_dag));
                    }
                }

                // Build parallel child DagNodes if this is a parallel step.
                let (parallel_children, parallel_join) =
                    if let StepKind::Parallel(group) = step.kind() {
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
                                    provider: if sub_step.provider.is_empty() {
                                        None
                                    } else {
                                        Some(sub_step.provider.clone())
                                    },
                                    action_type: if sub_step.action_type.is_empty() {
                                        None
                                    } else {
                                        Some(sub_step.action_type.clone())
                                    },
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
                    } else {
                        (None, None)
                    };

                // Retry metadata from config + runtime state.
                let attempt = chain_state
                    .and_then(|s| s.step_attempts.get(i).copied())
                    .filter(|&a| a > 0);
                let max_retries = step.retry.as_ref().map(|r| r.max_retries);

                nodes.push(acteon_core::DagNode {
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
                });

                // Build edges: sequential edge to next step.
                if !step.has_branches() && i + 1 < chain_config.steps.len() {
                    let source = &step.name;
                    let target = &chain_config.steps[i + 1].name;
                    let on_path = execution_path_set.contains(source.as_str())
                        && execution_path_set.contains(target.as_str())
                        && is_adjacent_in_path(&execution_path, source, target);
                    edges.push(acteon_core::DagEdge {
                        source: source.clone(),
                        target: target.clone(),
                        label: None,
                        on_execution_path: on_path,
                    });
                }

                // Build edges for branches.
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
                    let on_path = execution_path_set.contains(step.name.as_str())
                        && execution_path_set.contains(branch.target.as_str())
                        && is_adjacent_in_path(&execution_path, &step.name, &branch.target);
                    edges.push(acteon_core::DagEdge {
                        source: step.name.clone(),
                        target: branch.target.clone(),
                        label: Some(label),
                        on_execution_path: on_path,
                    });
                }

                // Default next edge.
                if let Some(ref default_next) = step.default_next {
                    let on_path = execution_path_set.contains(step.name.as_str())
                        && execution_path_set.contains(default_next.as_str())
                        && is_adjacent_in_path(&execution_path, &step.name, default_next);
                    edges.push(acteon_core::DagEdge {
                        source: step.name.clone(),
                        target: default_next.clone(),
                        label: Some("default".to_string()),
                        on_execution_path: on_path,
                    });
                }
            }

            let status_str = chain_state.map(|s| match s.status {
                ChainStatus::Running => "running".to_string(),
                ChainStatus::Completed => "completed".to_string(),
                ChainStatus::Failed => "failed".to_string(),
                ChainStatus::Cancelled => "cancelled".to_string(),
                ChainStatus::TimedOut => "timed_out".to_string(),
                ChainStatus::WaitingSubChain => "waiting_sub_chain".to_string(),
                ChainStatus::WaitingParallel => "waiting_parallel".to_string(),
                ChainStatus::WaitingTimer => "waiting_timer".to_string(),
                ChainStatus::WaitingSignal => "waiting_signal".to_string(),
                ChainStatus::WaitingWorker => "waiting_worker".to_string(),
                ChainStatus::WaitingProvider => "waiting_provider".to_string(),
            });

            Ok(acteon_core::DagResponse {
                chain_name: chain_name.to_string(),
                chain_id: chain_state.map(|s| s.chain_id.clone()),
                status: status_str,
                nodes,
                edges,
                execution_path,
            })
        }) // end Box::pin(async move { ... })
    }
}

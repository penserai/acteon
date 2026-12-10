use std::path::Path;

use acteon_rules::ir::expr::{BinaryOp, Expr};
use acteon_rules::ir::rule::{Rule, RuleAction, RuleSource};
use acteon_rules::{RuleError, RuleFrontend};

use crate::parser::{
    YamlAction, YamlCondition, YamlFieldOp, YamlNestedCondition, YamlPredicate, YamlRule,
    YamlRuleFile,
};
use crate::template::parse_field_path;

/// A [`RuleFrontend`] implementation that parses YAML rule files and compiles
/// them into the Acteon expression IR.
pub struct YamlFrontend;

impl RuleFrontend for YamlFrontend {
    fn extensions(&self) -> &[&str] {
        &["yaml", "yml"]
    }

    fn parse(&self, content: &str) -> Result<Vec<Rule>, RuleError> {
        let file: YamlRuleFile = serde_yaml_ng::from_str(content)
            .map_err(|e| RuleError::Parse(format!("YAML parse error: {e}")))?;

        file.rules
            .into_iter()
            .map(|yaml_rule| compile_rule(yaml_rule, None))
            .collect()
    }

    fn parse_file(&self, path: &Path) -> Result<Vec<Rule>, RuleError> {
        let content = std::fs::read_to_string(path)
            .map_err(|e| RuleError::Parse(format!("cannot read {}: {e}", path.display())))?;

        let file: YamlRuleFile = serde_yaml_ng::from_str(&content).map_err(|e| {
            RuleError::Parse(format!("YAML parse error in {}: {e}", path.display()))
        })?;

        file.rules
            .into_iter()
            .map(|yaml_rule| compile_rule(yaml_rule, Some(path)))
            .collect()
    }
}

/// Compile a single `YamlRule` into the IR `Rule`.
fn compile_rule(yaml: YamlRule, file: Option<&Path>) -> Result<Rule, RuleError> {
    let condition = compile_condition(&yaml.condition)?;
    let action = compile_action(&yaml.action);
    let source = RuleSource::Yaml {
        file: file.map(|p| p.display().to_string()),
    };

    let mut rule = Rule {
        name: yaml.name,
        priority: yaml.priority,
        description: yaml.description,
        enabled: yaml.enabled,
        condition,
        action,
        source,
        version: 0,
        metadata: yaml.metadata,
        timezone: None,
        mute_time_intervals: yaml.mute_time_intervals,
        active_time_intervals: yaml.active_time_intervals,
    };
    if let Some(tz) = yaml.timezone {
        rule = rule.with_timezone(tz);
    }
    Ok(rule)
}

/// Maximum allowed nesting depth for condition expressions.
const MAX_CONDITION_DEPTH: usize = 16;

/// Compile a `YamlCondition` into an `Expr`.
fn compile_condition(cond: &YamlCondition) -> Result<Expr, RuleError> {
    compile_condition_inner(cond, 0)
}

/// Depth-limited compilation of a `YamlCondition`.
fn compile_condition_inner(cond: &YamlCondition, depth: usize) -> Result<Expr, RuleError> {
    if depth > MAX_CONDITION_DEPTH {
        return Err(RuleError::Parse(
            "condition nesting depth exceeded maximum of 16".to_owned(),
        ));
    }
    match cond {
        YamlCondition::All { all } => {
            let exprs: Result<Vec<Expr>, RuleError> = all
                .iter()
                .map(|p| compile_predicate_inner(p, depth))
                .collect();
            Ok(Expr::All(exprs?))
        }
        YamlCondition::Any { any } => {
            let exprs: Result<Vec<Expr>, RuleError> = any
                .iter()
                .map(|p| compile_predicate_inner(p, depth))
                .collect();
            Ok(Expr::Any(exprs?))
        }
        YamlCondition::Single(pred) => compile_predicate_inner(pred.as_ref(), depth),
    }
}

/// Compile a `YamlNestedCondition` (only `all`/`any`) into an `Expr`.
fn compile_nested_condition(cond: &YamlNestedCondition, depth: usize) -> Result<Expr, RuleError> {
    if depth > MAX_CONDITION_DEPTH {
        return Err(RuleError::Parse(
            "condition nesting depth exceeded maximum of 16".to_owned(),
        ));
    }
    match cond {
        YamlNestedCondition::All { all } => {
            let exprs: Result<Vec<Expr>, RuleError> = all
                .iter()
                .map(|p| compile_predicate_inner(p, depth))
                .collect();
            Ok(Expr::All(exprs?))
        }
        YamlNestedCondition::Any { any } => {
            let exprs: Result<Vec<Expr>, RuleError> = any
                .iter()
                .map(|p| compile_predicate_inner(p, depth))
                .collect();
            Ok(Expr::Any(exprs?))
        }
    }
}

/// Depth-limited compilation of a `YamlPredicate`.
fn compile_predicate_inner(pred: &YamlPredicate, depth: usize) -> Result<Expr, RuleError> {
    if depth > MAX_CONDITION_DEPTH {
        return Err(RuleError::Parse(
            "condition nesting depth exceeded maximum of 16".to_owned(),
        ));
    }
    match pred {
        YamlPredicate::FieldCheck { field, op } => {
            let field_expr = parse_field_path(field)?;
            compile_field_op(&field_expr, op)
        }
        YamlPredicate::StateSeen {
            state_seen,
            within_seconds,
        } => {
            let time_since = Expr::StateTimeSince(state_seen.clone());
            match within_seconds {
                Some(secs) => {
                    // state_time_since < within_seconds means the state was seen recently.
                    Ok(Expr::Binary(
                        BinaryOp::Lt,
                        Box::new(time_since),
                        Box::new(Expr::Int(i64::try_from(*secs).map_err(|e| {
                            RuleError::Parse(format!("within_seconds overflow: {e}"))
                        })?)),
                    ))
                }
                None => {
                    // Without a time bound, check that the time since is not i64::MAX
                    // (which means "never seen").
                    Ok(Expr::Binary(
                        BinaryOp::Lt,
                        Box::new(time_since),
                        Box::new(Expr::Int(i64::MAX)),
                    ))
                }
            }
        }
        YamlPredicate::StateCounter { state_counter, op } => {
            let counter_expr = Expr::StateCounter(state_counter.clone());
            compile_field_op(&counter_expr, op)
        }
        YamlPredicate::SemanticMatch {
            semantic_match,
            threshold,
            text_field,
        } => {
            let text_field_expr = text_field
                .as_ref()
                .map(|p| parse_field_path(p))
                .transpose()?
                .map(Box::new);
            Ok(Expr::SemanticMatch {
                topic: semantic_match.clone(),
                threshold: *threshold,
                text_field: text_field_expr,
            })
        }
        YamlPredicate::WasmCall {
            wasm_plugin,
            wasm_function,
        } => Ok(Expr::WasmCall {
            plugin: wasm_plugin.clone(),
            function: wasm_function.clone(),
        }),
        YamlPredicate::Nested(inner_cond) => {
            compile_nested_condition(inner_cond.as_ref(), depth + 1)
        }
    }
}

/// Compile a `YamlFieldOp` into a comparison expression against the given `lhs`.
///
/// If multiple operator fields are set simultaneously, they are combined with
/// logical AND.
fn compile_field_op(lhs: &Expr, op: &YamlFieldOp) -> Result<Expr, RuleError> {
    let mut checks: Vec<Expr> = Vec::new();

    if let Some(ref val) = op.eq {
        checks.push(Expr::Binary(
            BinaryOp::Eq,
            Box::new(lhs.clone()),
            Box::new(json_to_expr(val)),
        ));
    }
    if let Some(ref val) = op.ne {
        checks.push(Expr::Binary(
            BinaryOp::Ne,
            Box::new(lhs.clone()),
            Box::new(json_to_expr(val)),
        ));
    }
    if let Some(ref val) = op.gt {
        checks.push(Expr::Binary(
            BinaryOp::Gt,
            Box::new(lhs.clone()),
            Box::new(json_to_expr(val)),
        ));
    }
    if let Some(ref val) = op.lt {
        checks.push(Expr::Binary(
            BinaryOp::Lt,
            Box::new(lhs.clone()),
            Box::new(json_to_expr(val)),
        ));
    }
    if let Some(ref val) = op.gte {
        checks.push(Expr::Binary(
            BinaryOp::Ge,
            Box::new(lhs.clone()),
            Box::new(json_to_expr(val)),
        ));
    }
    if let Some(ref val) = op.lte {
        checks.push(Expr::Binary(
            BinaryOp::Le,
            Box::new(lhs.clone()),
            Box::new(json_to_expr(val)),
        ));
    }
    if let Some(ref val) = op.contains {
        checks.push(Expr::Binary(
            BinaryOp::Contains,
            Box::new(lhs.clone()),
            Box::new(Expr::String(val.clone())),
        ));
    }
    if let Some(ref val) = op.starts_with {
        checks.push(Expr::Binary(
            BinaryOp::StartsWith,
            Box::new(lhs.clone()),
            Box::new(Expr::String(val.clone())),
        ));
    }
    if let Some(ref val) = op.ends_with {
        checks.push(Expr::Binary(
            BinaryOp::EndsWith,
            Box::new(lhs.clone()),
            Box::new(Expr::String(val.clone())),
        ));
    }
    if let Some(ref val) = op.matches {
        checks.push(Expr::Binary(
            BinaryOp::Matches,
            Box::new(lhs.clone()),
            Box::new(Expr::String(val.clone())),
        ));
    }
    if let Some(ref vals) = op.in_list {
        let list_items: Vec<Expr> = vals.iter().map(json_to_expr).collect();
        checks.push(Expr::Binary(
            BinaryOp::In,
            Box::new(lhs.clone()),
            Box::new(Expr::List(list_items)),
        ));
    }

    match checks.len() {
        0 => Err(RuleError::Parse(
            "field operation has no comparison operator".to_owned(),
        )),
        1 => Ok(checks.into_iter().next().expect("length checked")),
        _ => Ok(Expr::All(checks)),
    }
}

/// Convert a `serde_json::Value` into the corresponding `Expr` literal.
fn json_to_expr(val: &serde_json::Value) -> Expr {
    match val {
        serde_json::Value::Null => Expr::Null,
        serde_json::Value::Bool(b) => Expr::Bool(*b),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Expr::Int(i)
            } else if let Some(f) = n.as_f64() {
                Expr::Float(f)
            } else {
                Expr::Null
            }
        }
        serde_json::Value::String(s) => Expr::String(s.clone()),
        serde_json::Value::Array(arr) => Expr::List(arr.iter().map(json_to_expr).collect()),
        serde_json::Value::Object(obj) => Expr::Map(
            obj.iter()
                .map(|(k, v)| (k.clone(), json_to_expr(v)))
                .collect(),
        ),
    }
}

/// Compile a `YamlAction` into a `RuleAction`.
fn compile_action(action: &YamlAction) -> RuleAction {
    match action {
        YamlAction::Allow => RuleAction::Allow,
        YamlAction::Deny => RuleAction::Deny,
        YamlAction::Deduplicate { ttl_seconds } => RuleAction::Deduplicate {
            ttl_seconds: *ttl_seconds,
        },
        YamlAction::Suppress => RuleAction::Suppress,
        YamlAction::Reroute { target_provider } => RuleAction::Reroute {
            target_provider: target_provider.clone(),
        },
        YamlAction::Throttle {
            max_count,
            window_seconds,
        } => RuleAction::Throttle {
            max_count: *max_count,
            window_seconds: *window_seconds,
        },
        YamlAction::Modify { changes } => RuleAction::Modify {
            changes: changes.clone(),
        },
        YamlAction::StateMachine {
            state_machine,
            fingerprint_fields,
        } => RuleAction::StateMachine {
            state_machine: state_machine.clone(),
            fingerprint_fields: fingerprint_fields.clone(),
        },
        YamlAction::Group {
            group_by,
            group_wait_seconds,
            group_interval_seconds,
            repeat_interval_seconds,
            max_group_size,
            template,
        } => RuleAction::Group {
            group_by: group_by.clone(),
            group_wait_seconds: *group_wait_seconds,
            group_interval_seconds: *group_interval_seconds,
            repeat_interval_seconds: *repeat_interval_seconds,
            max_group_size: *max_group_size,
            template: template.clone(),
        },
        YamlAction::RequestApproval {
            notify_provider,
            timeout_seconds,
            message,
        } => RuleAction::RequestApproval {
            notify_provider: notify_provider.clone(),
            timeout_seconds: *timeout_seconds,
            message: message.clone(),
        },
        YamlAction::Chain { chain } => RuleAction::Chain {
            chain: chain.clone(),
        },
        YamlAction::Schedule { delay_seconds } => RuleAction::Schedule {
            delay_seconds: *delay_seconds,
        },
    }
}

#[cfg(test)]
mod tests;

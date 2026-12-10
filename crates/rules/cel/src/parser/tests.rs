use super::*;

// --- Literal tests ---

#[test]
fn parse_null_literal() {
    let expr = parse_cel_expr("null").unwrap();
    assert!(matches!(expr, Expr::Null));
}

#[test]
fn parse_bool_true() {
    let expr = parse_cel_expr("true").unwrap();
    assert!(matches!(expr, Expr::Bool(true)));
}

#[test]
fn parse_bool_false() {
    let expr = parse_cel_expr("false").unwrap();
    assert!(matches!(expr, Expr::Bool(false)));
}

#[test]
fn parse_integer() {
    let expr = parse_cel_expr("42").unwrap();
    assert!(matches!(expr, Expr::Int(42)));
}

#[test]
fn parse_zero() {
    let expr = parse_cel_expr("0").unwrap();
    assert!(matches!(expr, Expr::Int(0)));
}

#[test]
fn parse_float() {
    let expr = parse_cel_expr("3.14").unwrap();
    match expr {
        Expr::Float(f) => assert!((f - 3.14).abs() < f64::EPSILON),
        other => panic!("expected Float, got {other:?}"),
    }
}

#[test]
fn parse_string() {
    let expr = parse_cel_expr(r#""hello world""#).unwrap();
    assert!(matches!(expr, Expr::String(s) if s == "hello world"));
}

#[test]
fn parse_string_with_escapes() {
    let expr = parse_cel_expr(r#""line1\nline2""#).unwrap();
    assert!(matches!(expr, Expr::String(s) if s == "line1\nline2"));
}

#[test]
fn parse_empty_string() {
    let expr = parse_cel_expr(r#""""#).unwrap();
    assert!(matches!(expr, Expr::String(s) if s.is_empty()));
}

// --- Identifier tests ---

#[test]
fn parse_identifier() {
    let expr = parse_cel_expr("action").unwrap();
    assert!(matches!(expr, Expr::Ident(s) if s == "action"));
}

#[test]
fn parse_identifier_with_underscore() {
    let expr = parse_cel_expr("my_var").unwrap();
    assert!(matches!(expr, Expr::Ident(s) if s == "my_var"));
}

// --- Field access ---

#[test]
fn parse_field_access() {
    let expr = parse_cel_expr("action.action_type").unwrap();
    match expr {
        Expr::Field(base, field) => {
            assert!(matches!(*base, Expr::Ident(s) if s == "action"));
            assert_eq!(field, "action_type");
        }
        other => panic!("expected Field, got {other:?}"),
    }
}

#[test]
fn parse_nested_field_access() {
    let expr = parse_cel_expr("action.payload.to").unwrap();
    match expr {
        Expr::Field(base, field) => {
            assert_eq!(field, "to");
            match *base {
                Expr::Field(inner, ref mid) => {
                    assert!(matches!(*inner, Expr::Ident(s) if s == "action"));
                    assert_eq!(mid, "payload");
                }
                other => panic!("expected inner Field, got {other:?}"),
            }
        }
        other => panic!("expected Field, got {other:?}"),
    }
}

// --- Index access ---

#[test]
fn parse_index_access() {
    let expr = parse_cel_expr("items[0]").unwrap();
    match expr {
        Expr::Index(base, index) => {
            assert!(matches!(*base, Expr::Ident(s) if s == "items"));
            assert!(matches!(*index, Expr::Int(0)));
        }
        other => panic!("expected Index, got {other:?}"),
    }
}

#[test]
fn parse_string_index_access() {
    let expr = parse_cel_expr(r#"map["key"]"#).unwrap();
    match expr {
        Expr::Index(base, index) => {
            assert!(matches!(*base, Expr::Ident(s) if s == "map"));
            assert!(matches!(*index, Expr::String(s) if s == "key"));
        }
        other => panic!("expected Index, got {other:?}"),
    }
}

// --- Unary operators ---

#[test]
fn parse_not_operator() {
    let expr = parse_cel_expr("!true").unwrap();
    match expr {
        Expr::Unary(UnaryOp::Not, inner) => {
            assert!(matches!(*inner, Expr::Bool(true)));
        }
        other => panic!("expected Unary(Not, ...), got {other:?}"),
    }
}

#[test]
fn parse_neg_operator() {
    let expr = parse_cel_expr("-42").unwrap();
    match expr {
        Expr::Unary(UnaryOp::Neg, inner) => {
            assert!(matches!(*inner, Expr::Int(42)));
        }
        other => panic!("expected Unary(Neg, ...), got {other:?}"),
    }
}

#[test]
fn parse_double_not() {
    let expr = parse_cel_expr("!!false").unwrap();
    match expr {
        Expr::Unary(UnaryOp::Not, inner) => {
            assert!(matches!(*inner, Expr::Unary(UnaryOp::Not, _)));
        }
        other => panic!("expected Unary(Not, Unary(Not, ...)), got {other:?}"),
    }
}

// --- Binary operators ---

#[test]
fn parse_add() {
    let expr = parse_cel_expr("1 + 2").unwrap();
    match expr {
        Expr::Binary(BinaryOp::Add, lhs, rhs) => {
            assert!(matches!(*lhs, Expr::Int(1)));
            assert!(matches!(*rhs, Expr::Int(2)));
        }
        other => panic!("expected Binary(Add, ...), got {other:?}"),
    }
}

#[test]
fn parse_sub() {
    let expr = parse_cel_expr("5 - 3").unwrap();
    match expr {
        Expr::Binary(BinaryOp::Sub, lhs, rhs) => {
            assert!(matches!(*lhs, Expr::Int(5)));
            assert!(matches!(*rhs, Expr::Int(3)));
        }
        other => panic!("expected Binary(Sub, ...), got {other:?}"),
    }
}

#[test]
fn parse_mul() {
    let expr = parse_cel_expr("2 * 3").unwrap();
    match expr {
        Expr::Binary(BinaryOp::Mul, lhs, rhs) => {
            assert!(matches!(*lhs, Expr::Int(2)));
            assert!(matches!(*rhs, Expr::Int(3)));
        }
        other => panic!("expected Binary(Mul, ...), got {other:?}"),
    }
}

#[test]
fn parse_div() {
    let expr = parse_cel_expr("10 / 3").unwrap();
    match expr {
        Expr::Binary(BinaryOp::Div, lhs, rhs) => {
            assert!(matches!(*lhs, Expr::Int(10)));
            assert!(matches!(*rhs, Expr::Int(3)));
        }
        other => panic!("expected Binary(Div, ...), got {other:?}"),
    }
}

#[test]
fn parse_modulo() {
    let expr = parse_cel_expr("10 % 3").unwrap();
    match expr {
        Expr::Binary(BinaryOp::Mod, lhs, rhs) => {
            assert!(matches!(*lhs, Expr::Int(10)));
            assert!(matches!(*rhs, Expr::Int(3)));
        }
        other => panic!("expected Binary(Mod, ...), got {other:?}"),
    }
}

#[test]
fn parse_eq() {
    let expr = parse_cel_expr("x == 5").unwrap();
    match expr {
        Expr::Binary(BinaryOp::Eq, lhs, rhs) => {
            assert!(matches!(*lhs, Expr::Ident(s) if s == "x"));
            assert!(matches!(*rhs, Expr::Int(5)));
        }
        other => panic!("expected Binary(Eq, ...), got {other:?}"),
    }
}

#[test]
fn parse_ne() {
    let expr = parse_cel_expr("x != 5").unwrap();
    assert!(matches!(expr, Expr::Binary(BinaryOp::Ne, _, _)));
}

#[test]
fn parse_lt() {
    let expr = parse_cel_expr("x < 5").unwrap();
    assert!(matches!(expr, Expr::Binary(BinaryOp::Lt, _, _)));
}

#[test]
fn parse_le() {
    let expr = parse_cel_expr("x <= 5").unwrap();
    assert!(matches!(expr, Expr::Binary(BinaryOp::Le, _, _)));
}

#[test]
fn parse_gt() {
    let expr = parse_cel_expr("x > 5").unwrap();
    assert!(matches!(expr, Expr::Binary(BinaryOp::Gt, _, _)));
}

#[test]
fn parse_ge() {
    let expr = parse_cel_expr("x >= 5").unwrap();
    assert!(matches!(expr, Expr::Binary(BinaryOp::Ge, _, _)));
}

#[test]
fn parse_and() {
    let expr = parse_cel_expr("a && b").unwrap();
    match expr {
        Expr::Binary(BinaryOp::And, lhs, rhs) => {
            assert!(matches!(*lhs, Expr::Ident(s) if s == "a"));
            assert!(matches!(*rhs, Expr::Ident(s) if s == "b"));
        }
        other => panic!("expected Binary(And, ...), got {other:?}"),
    }
}

#[test]
fn parse_or() {
    let expr = parse_cel_expr("a || b").unwrap();
    match expr {
        Expr::Binary(BinaryOp::Or, lhs, rhs) => {
            assert!(matches!(*lhs, Expr::Ident(s) if s == "a"));
            assert!(matches!(*rhs, Expr::Ident(s) if s == "b"));
        }
        other => panic!("expected Binary(Or, ...), got {other:?}"),
    }
}

#[test]
fn parse_in_operator() {
    let expr = parse_cel_expr("x in [1, 2, 3]").unwrap();
    match expr {
        Expr::Binary(BinaryOp::In, lhs, rhs) => {
            assert!(matches!(*lhs, Expr::Ident(s) if s == "x"));
            assert!(matches!(*rhs, Expr::List(items) if items.len() == 3));
        }
        other => panic!("expected Binary(In, ...), got {other:?}"),
    }
}

// --- Precedence tests ---

#[test]
fn precedence_mul_over_add() {
    // 1 + 2 * 3 should be 1 + (2 * 3)
    let expr = parse_cel_expr("1 + 2 * 3").unwrap();
    match expr {
        Expr::Binary(BinaryOp::Add, lhs, rhs) => {
            assert!(matches!(*lhs, Expr::Int(1)));
            assert!(matches!(*rhs, Expr::Binary(BinaryOp::Mul, _, _)));
        }
        other => panic!("expected Add(1, Mul(2, 3)), got {other:?}"),
    }
}

#[test]
fn precedence_and_over_or() {
    // a || b && c should be a || (b && c)
    let expr = parse_cel_expr("a || b && c").unwrap();
    match expr {
        Expr::Binary(BinaryOp::Or, lhs, rhs) => {
            assert!(matches!(*lhs, Expr::Ident(s) if s == "a"));
            assert!(matches!(*rhs, Expr::Binary(BinaryOp::And, _, _)));
        }
        other => panic!("expected Or(a, And(b, c)), got {other:?}"),
    }
}

#[test]
fn precedence_eq_over_and() {
    // a == 1 && b == 2 should be (a == 1) && (b == 2)
    let expr = parse_cel_expr("a == 1 && b == 2").unwrap();
    match expr {
        Expr::Binary(BinaryOp::And, lhs, rhs) => {
            assert!(matches!(*lhs, Expr::Binary(BinaryOp::Eq, _, _)));
            assert!(matches!(*rhs, Expr::Binary(BinaryOp::Eq, _, _)));
        }
        other => panic!("expected And(Eq(a, 1), Eq(b, 2)), got {other:?}"),
    }
}

#[test]
fn precedence_comparison_over_eq() {
    // a < 5 == true should be (a < 5) == true
    let expr = parse_cel_expr("a < 5 == true").unwrap();
    match expr {
        Expr::Binary(BinaryOp::Eq, lhs, rhs) => {
            assert!(matches!(*lhs, Expr::Binary(BinaryOp::Lt, _, _)));
            assert!(matches!(*rhs, Expr::Bool(true)));
        }
        other => panic!("expected Eq(Lt(a, 5), true), got {other:?}"),
    }
}

#[test]
fn parentheses_override_precedence() {
    // (1 + 2) * 3 should be Mul(Add(1, 2), 3)
    let expr = parse_cel_expr("(1 + 2) * 3").unwrap();
    match expr {
        Expr::Binary(BinaryOp::Mul, lhs, rhs) => {
            assert!(matches!(*lhs, Expr::Binary(BinaryOp::Add, _, _)));
            assert!(matches!(*rhs, Expr::Int(3)));
        }
        other => panic!("expected Mul(Add(1, 2), 3), got {other:?}"),
    }
}

// --- Ternary ---

#[test]
fn parse_ternary_expr() {
    let expr = parse_cel_expr("x > 0 ? x : 0").unwrap();
    match expr {
        Expr::Ternary(cond, then_expr, else_expr) => {
            assert!(matches!(*cond, Expr::Binary(BinaryOp::Gt, _, _)));
            assert!(matches!(*then_expr, Expr::Ident(s) if s == "x"));
            assert!(matches!(*else_expr, Expr::Int(0)));
        }
        other => panic!("expected Ternary, got {other:?}"),
    }
}

#[test]
fn parse_nested_ternary() {
    // a ? b ? c : d : e => a ? (b ? c : d) : e  (right-associative)
    let expr = parse_cel_expr("a ? b ? c : d : e").unwrap();
    match expr {
        Expr::Ternary(_, then_expr, _) => {
            assert!(matches!(*then_expr, Expr::Ternary(_, _, _)));
        }
        other => panic!("expected nested Ternary, got {other:?}"),
    }
}

// --- Method calls ---

#[test]
fn parse_contains_method() {
    let expr = parse_cel_expr(r#"name.contains("test")"#).unwrap();
    match expr {
        Expr::Binary(BinaryOp::Contains, lhs, rhs) => {
            assert!(matches!(*lhs, Expr::Ident(s) if s == "name"));
            assert!(matches!(*rhs, Expr::String(s) if s == "test"));
        }
        other => panic!("expected Binary(Contains, ...), got {other:?}"),
    }
}

#[test]
fn parse_starts_with_method() {
    let expr = parse_cel_expr(r#"name.startsWith("pre")"#).unwrap();
    assert!(matches!(expr, Expr::Binary(BinaryOp::StartsWith, _, _)));
}

#[test]
fn parse_ends_with_method() {
    let expr = parse_cel_expr(r#"name.endsWith("fix")"#).unwrap();
    assert!(matches!(expr, Expr::Binary(BinaryOp::EndsWith, _, _)));
}

#[test]
fn parse_matches_method() {
    let expr = parse_cel_expr(r#"name.matches("^test.*$")"#).unwrap();
    assert!(matches!(expr, Expr::Binary(BinaryOp::Matches, _, _)));
}

#[test]
fn parse_size_method() {
    let expr = parse_cel_expr("items.size()").unwrap();
    match expr {
        Expr::Call(name, args) => {
            assert_eq!(name, "len");
            assert_eq!(args.len(), 1);
            assert!(matches!(&args[0], Expr::Ident(s) if s == "items"));
        }
        other => panic!("expected Call(len, ...), got {other:?}"),
    }
}

#[test]
fn parse_chained_method_and_field() {
    let expr = parse_cel_expr(r#"action.payload.to.contains("@")"#).unwrap();
    match expr {
        Expr::Binary(BinaryOp::Contains, lhs, _) => {
            // lhs should be action.payload.to
            assert!(matches!(*lhs, Expr::Field(_, f) if f == "to"));
        }
        other => panic!("expected Binary(Contains, ...), got {other:?}"),
    }
}

// --- Function calls ---

#[test]
fn parse_size_function() {
    let expr = parse_cel_expr("size(items)").unwrap();
    match expr {
        Expr::Call(name, args) => {
            assert_eq!(name, "len");
            assert_eq!(args.len(), 1);
        }
        other => panic!("expected Call(len, ...), got {other:?}"),
    }
}

#[test]
fn parse_int_function() {
    let expr = parse_cel_expr(r#"int("42")"#).unwrap();
    match expr {
        Expr::Call(name, args) => {
            assert_eq!(name, "to_int");
            assert_eq!(args.len(), 1);
        }
        other => panic!("expected Call(to_int, ...), got {other:?}"),
    }
}

#[test]
fn parse_string_function() {
    let expr = parse_cel_expr("string(42)").unwrap();
    match expr {
        Expr::Call(name, args) => {
            assert_eq!(name, "to_string");
            assert_eq!(args.len(), 1);
        }
        other => panic!("expected Call(to_string, ...), got {other:?}"),
    }
}

// --- List and map literals ---

#[test]
fn parse_empty_list() {
    let expr = parse_cel_expr("[]").unwrap();
    assert!(matches!(expr, Expr::List(items) if items.is_empty()));
}

#[test]
fn parse_list_with_items() {
    let expr = parse_cel_expr("[1, 2, 3]").unwrap();
    match expr {
        Expr::List(items) => {
            assert_eq!(items.len(), 3);
            assert!(matches!(items[0], Expr::Int(1)));
            assert!(matches!(items[1], Expr::Int(2)));
            assert!(matches!(items[2], Expr::Int(3)));
        }
        other => panic!("expected List, got {other:?}"),
    }
}

#[test]
fn parse_empty_map() {
    let expr = parse_cel_expr("{}").unwrap();
    assert!(matches!(expr, Expr::Map(items) if items.is_empty()));
}

#[test]
fn parse_map_with_string_keys() {
    let expr = parse_cel_expr(r#"{"a": 1, "b": 2}"#).unwrap();
    match expr {
        Expr::Map(entries) => {
            assert_eq!(entries.len(), 2);
            assert_eq!(entries[0].0, "a");
            assert!(matches!(entries[0].1, Expr::Int(1)));
            assert_eq!(entries[1].0, "b");
            assert!(matches!(entries[1].1, Expr::Int(2)));
        }
        other => panic!("expected Map, got {other:?}"),
    }
}

#[test]
fn parse_map_with_bare_keys() {
    let expr = parse_cel_expr("{key: true}").unwrap();
    match expr {
        Expr::Map(entries) => {
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].0, "key");
            assert!(matches!(entries[0].1, Expr::Bool(true)));
        }
        other => panic!("expected Map, got {other:?}"),
    }
}

// --- Complex expressions ---

#[test]
fn parse_complex_condition() {
    let expr =
        parse_cel_expr(r#"action.action_type == "send_email" && action.payload.to.contains("@")"#)
            .unwrap();
    match expr {
        Expr::Binary(BinaryOp::And, lhs, rhs) => {
            assert!(matches!(*lhs, Expr::Binary(BinaryOp::Eq, _, _)));
            assert!(matches!(*rhs, Expr::Binary(BinaryOp::Contains, _, _)));
        }
        other => panic!("expected And(Eq, Contains), got {other:?}"),
    }
}

#[test]
fn parse_expression_with_whitespace() {
    let expr = parse_cel_expr("  1  +  2  ").unwrap();
    assert!(matches!(expr, Expr::Binary(BinaryOp::Add, _, _)));
}

#[test]
fn parse_deeply_nested() {
    let expr = parse_cel_expr("((((42))))").unwrap();
    assert!(matches!(expr, Expr::Int(42)));
}

// --- Error cases ---

#[test]
fn parse_empty_input() {
    assert!(parse_cel_expr("").is_err());
}

#[test]
fn parse_trailing_garbage() {
    assert!(parse_cel_expr("1 + 2 @@@").is_err());
}

#[test]
fn parse_unclosed_paren() {
    assert!(parse_cel_expr("(1 + 2").is_err());
}

#[test]
fn parse_unclosed_string() {
    assert!(parse_cel_expr(r#""unclosed"#).is_err());
}

// --- Subtraction edge cases ---

#[test]
fn parse_sub_after_ident() {
    let expr = parse_cel_expr("a - b").unwrap();
    match expr {
        Expr::Binary(BinaryOp::Sub, lhs, rhs) => {
            assert!(matches!(*lhs, Expr::Ident(s) if s == "a"));
            assert!(matches!(*rhs, Expr::Ident(s) if s == "b"));
        }
        other => panic!("expected Binary(Sub, ...), got {other:?}"),
    }
}

#[test]
fn parse_sub_chain() {
    // 10 - 3 - 2 should be (10 - 3) - 2 (left associative)
    let expr = parse_cel_expr("10 - 3 - 2").unwrap();
    match expr {
        Expr::Binary(BinaryOp::Sub, lhs, rhs) => {
            assert!(matches!(*lhs, Expr::Binary(BinaryOp::Sub, _, _)));
            assert!(matches!(*rhs, Expr::Int(2)));
        }
        other => panic!("expected Sub(Sub(10, 3), 2), got {other:?}"),
    }
}

#[test]
fn parse_unary_neg_in_expression() {
    // 5 + -3 should be 5 + (-(3))
    let expr = parse_cel_expr("5 + -3").unwrap();
    match expr {
        Expr::Binary(BinaryOp::Add, lhs, rhs) => {
            assert!(matches!(*lhs, Expr::Int(5)));
            assert!(matches!(*rhs, Expr::Unary(UnaryOp::Neg, _)));
        }
        other => panic!("expected Add(5, Neg(3)), got {other:?}"),
    }
}

// --- in keyword edge case ---

#[test]
fn parse_ident_starting_with_in() {
    // "index" should parse as an identifier, not "in" + "dex"
    let expr = parse_cel_expr("index").unwrap();
    assert!(matches!(expr, Expr::Ident(s) if s == "index"));
}

#[test]
fn parse_null_not_prefix() {
    // "nullable" should parse as an identifier
    let expr = parse_cel_expr("nullable").unwrap();
    assert!(matches!(expr, Expr::Ident(s) if s == "nullable"));
}

#[test]
fn parse_true_not_prefix() {
    // "trueval" should parse as an identifier
    let expr = parse_cel_expr("trueval").unwrap();
    assert!(matches!(expr, Expr::Ident(s) if s == "trueval"));
}

// --- Associativity ---

#[test]
fn left_associative_arithmetic() {
    // 1 + 2 + 3 should be (1 + 2) + 3
    let expr = parse_cel_expr("1 + 2 + 3").unwrap();
    match expr {
        Expr::Binary(BinaryOp::Add, lhs, rhs) => {
            assert!(matches!(*lhs, Expr::Binary(BinaryOp::Add, _, _)));
            assert!(matches!(*rhs, Expr::Int(3)));
        }
        other => panic!("expected Add(Add(1, 2), 3), got {other:?}"),
    }
}

// --- Mixed list expressions ---

#[test]
fn parse_list_with_expressions() {
    let expr = parse_cel_expr("[1 + 2, x, true]").unwrap();
    match expr {
        Expr::List(items) => {
            assert_eq!(items.len(), 3);
            assert!(matches!(items[0], Expr::Binary(BinaryOp::Add, _, _)));
            assert!(matches!(items[1], Expr::Ident(_)));
            assert!(matches!(items[2], Expr::Bool(true)));
        }
        other => panic!("expected List, got {other:?}"),
    }
}

// --- Semantic match ---

#[test]
fn parse_semantic_match_method_with_threshold() {
    let expr =
        parse_cel_expr(r#"action.payload.message.semanticMatch("server issues", 0.75)"#).unwrap();
    match expr {
        Expr::SemanticMatch {
            topic,
            threshold,
            text_field,
        } => {
            assert_eq!(topic, "server issues");
            assert!((threshold - 0.75).abs() < f64::EPSILON);
            assert!(text_field.is_some());
        }
        other => panic!("expected SemanticMatch, got {other:?}"),
    }
}

#[test]
fn parse_semantic_match_method_default_threshold() {
    let expr = parse_cel_expr(r#"action.payload.message.semanticMatch("server issues")"#).unwrap();
    match expr {
        Expr::SemanticMatch {
            topic,
            threshold,
            text_field,
        } => {
            assert_eq!(topic, "server issues");
            assert!((threshold - 0.8).abs() < f64::EPSILON);
            assert!(text_field.is_some());
        }
        other => panic!("expected SemanticMatch, got {other:?}"),
    }
}

#[test]
fn parse_semantic_match_function_two_args() {
    let expr = parse_cel_expr(r#"semantic_match("billing issues", 0.7)"#).unwrap();
    match expr {
        Expr::SemanticMatch {
            topic,
            threshold,
            text_field,
        } => {
            assert_eq!(topic, "billing issues");
            assert!((threshold - 0.7).abs() < f64::EPSILON);
            assert!(text_field.is_none());
        }
        other => panic!("expected SemanticMatch, got {other:?}"),
    }
}

#[test]
fn parse_semantic_match_function_three_args() {
    let expr =
        parse_cel_expr(r#"semantic_match("billing issues", 0.7, action.payload.msg)"#).unwrap();
    match expr {
        Expr::SemanticMatch {
            topic,
            threshold,
            text_field,
        } => {
            assert_eq!(topic, "billing issues");
            assert!((threshold - 0.7).abs() < f64::EPSILON);
            assert!(text_field.is_some());
        }
        other => panic!("expected SemanticMatch, got {other:?}"),
    }
}

// --- WASM call ---

#[test]
fn parse_wasm_call_default_function() {
    let expr = parse_cel_expr(r#"wasm("fraud-detector")"#).unwrap();
    match expr {
        Expr::WasmCall { plugin, function } => {
            assert_eq!(plugin, "fraud-detector");
            assert_eq!(function, "evaluate");
        }
        other => panic!("expected WasmCall, got {other:?}"),
    }
}

#[test]
fn parse_wasm_call_custom_function() {
    let expr = parse_cel_expr(r#"wasm("my-plugin", "check")"#).unwrap();
    match expr {
        Expr::WasmCall { plugin, function } => {
            assert_eq!(plugin, "my-plugin");
            assert_eq!(function, "check");
        }
        other => panic!("expected WasmCall, got {other:?}"),
    }
}

#[test]
fn parse_wasm_call_combined_with_and() {
    let expr =
        parse_cel_expr(r#"wasm("fraud-detector") && action.action_type == "send_email""#).unwrap();
    match expr {
        Expr::Binary(BinaryOp::And, lhs, rhs) => {
            assert!(matches!(*lhs, Expr::WasmCall { .. }));
            assert!(matches!(*rhs, Expr::Binary(BinaryOp::Eq, _, _)));
        }
        other => panic!("expected Binary(And, WasmCall, Eq), got {other:?}"),
    }
}

#[test]
fn parse_wasm_call_combined_with_or() {
    let expr = parse_cel_expr(r#"wasm("checker-a") || wasm("checker-b", "validate")"#).unwrap();
    match expr {
        Expr::Binary(BinaryOp::Or, lhs, rhs) => {
            match *lhs {
                Expr::WasmCall {
                    ref plugin,
                    ref function,
                } => {
                    assert_eq!(plugin, "checker-a");
                    assert_eq!(function, "evaluate");
                }
                ref other => panic!("expected WasmCall, got {other:?}"),
            }
            match *rhs {
                Expr::WasmCall {
                    ref plugin,
                    ref function,
                } => {
                    assert_eq!(plugin, "checker-b");
                    assert_eq!(function, "validate");
                }
                ref other => panic!("expected WasmCall, got {other:?}"),
            }
        }
        other => panic!("expected Binary(Or, ...), got {other:?}"),
    }
}

#[test]
fn parse_wasm_call_negated() {
    let expr = parse_cel_expr(r#"!wasm("blocklist")"#).unwrap();
    match expr {
        Expr::Unary(UnaryOp::Not, inner) => {
            assert!(matches!(*inner, Expr::WasmCall { .. }));
        }
        other => panic!("expected Unary(Not, WasmCall), got {other:?}"),
    }
}

// --- Time-based expressions ---

#[test]
fn parse_time_hour_field_access() {
    let expr = parse_cel_expr("time.hour").unwrap();
    match expr {
        Expr::Field(base, field) => {
            assert!(matches!(*base, Expr::Ident(s) if s == "time"));
            assert_eq!(field, "hour");
        }
        other => panic!("expected Field(Ident(time), hour), got {other:?}"),
    }
}

#[test]
fn parse_time_business_hours_condition() {
    let expr = parse_cel_expr("time.hour >= 9 && time.hour < 17 && time.weekday_num <= 5").unwrap();
    // Should be: And(And(Ge(time.hour, 9), Lt(time.hour, 17)), Le(time.weekday_num, 5))
    match expr {
        Expr::Binary(BinaryOp::And, _, _) => {} // nested AND structure
        other => panic!("expected And(...), got {other:?}"),
    }
}

#[test]
fn parse_time_weekday_comparison() {
    let expr = parse_cel_expr(r#"time.weekday != "Saturday""#).unwrap();
    match expr {
        Expr::Binary(BinaryOp::Ne, lhs, rhs) => {
            match *lhs {
                Expr::Field(base, ref field) => {
                    assert!(matches!(*base, Expr::Ident(ref s) if s == "time"));
                    assert_eq!(field, "weekday");
                }
                ref other => panic!("expected Field, got {other:?}"),
            }
            assert!(matches!(*rhs, Expr::String(ref s) if s == "Saturday"));
        }
        other => panic!("expected Binary(Ne, ...), got {other:?}"),
    }
}

#[test]
fn parse_time_combined_with_action() {
    let expr =
        parse_cel_expr(r#"action.action_type == "send_email" && time.hour >= 9 && time.hour < 17"#)
            .unwrap();
    assert!(matches!(expr, Expr::Binary(BinaryOp::And, _, _)));
}

// -- Recursion-depth guard (stack-overflow DoS) -------------------------

#[test]
fn deeply_nested_parens_error_not_overflow() {
    // Far past the limit — must return a clean error, not overflow.
    let depth = MAX_PARSE_DEPTH + 50;
    let expr = format!("{}1{}", "(".repeat(depth), ")".repeat(depth));
    assert!(
        parse_cel_expr(&expr).is_err(),
        "deeply nested parens must error, not stack-overflow"
    );
}

#[test]
fn deeply_nested_unary_error_not_overflow() {
    let expr = format!("{}x", "!".repeat(MAX_PARSE_DEPTH + 50));
    assert!(parse_cel_expr(&expr).is_err());
    let expr = format!("{}x", "-".repeat(MAX_PARSE_DEPTH + 50));
    assert!(parse_cel_expr(&expr).is_err());
}

#[test]
fn deeply_nested_list_error_not_overflow() {
    let depth = MAX_PARSE_DEPTH + 50;
    let expr = format!("{}1{}", "[".repeat(depth), "]".repeat(depth));
    assert!(parse_cel_expr(&expr).is_err());
}

#[test]
fn moderately_nested_expression_still_parses() {
    // Well within the limit — legitimate deep-ish nesting must succeed.
    let depth = 20;
    let expr = format!("{}1 + 2{}", "(".repeat(depth), ")".repeat(depth));
    assert!(
        parse_cel_expr(&expr).is_ok(),
        "a 20-level nested expression should parse fine"
    );
}

#[test]
fn depth_counter_resets_between_parses() {
    // A failed deep parse must not leave the counter elevated and break
    // the next (shallow) parse.
    let deep = format!(
        "{}1{}",
        "(".repeat(MAX_PARSE_DEPTH + 50),
        ")".repeat(MAX_PARSE_DEPTH + 50)
    );
    let _ = parse_cel_expr(&deep);
    assert!(
        parse_cel_expr("1 + 2").is_ok(),
        "counter must reset after a deep-parse failure"
    );
    assert_eq!(PARSE_DEPTH.with(std::cell::Cell::get), 0);
}

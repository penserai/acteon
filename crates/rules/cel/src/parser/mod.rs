//! Hand-written recursive descent parser for a CEL expression subset.
//!
//! The parser uses `nom` for low-level token recognition and implements
//! precedence climbing manually. The output is the [`Expr`] IR defined in
//! `acteon-rules`.

use nom::{
    IResult, Parser,
    branch::alt,
    bytes::complete::{tag, take_while, take_while1},
    character::complete::{char, multispace0},
    combinator::{opt, recognize},
    multi::separated_list0,
    sequence::delimited,
};

use acteon_rules::RuleError;
use acteon_rules::ir::expr::{BinaryOp, Expr, UnaryOp};

/// Maximum nesting depth for a CEL expression. Every nesting level
/// (parentheses, list/map elements, ternary branches, function arguments,
/// index expressions, unary chains) re-enters the recursive descent through
/// `parse_ternary`/`parse_unary`, so without a bound a pathologically nested
/// input — `((((…))))`, `!!!!…x` — overflows the stack and crashes the
/// process. Legitimate rules nest only a handful of levels; this is far above
/// any real expression yet well below the stack-overflow point. Each nesting
/// level enters `parse_ternary` *and* (via the precedence cascade)
/// `parse_unary`, so this counter ≈ 2× the bracket-nesting depth — i.e. ~32
/// levels of `(`/`[`/`{` nesting, which is far more than any legitimate rule.
const MAX_PARSE_DEPTH: usize = 64;

thread_local! {
    static PARSE_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// RAII guard that increments the recursion-depth counter on entry to a
/// recursive parse step and decrements on exit — including error/backtrack
/// unwind, since `Drop` runs whichever way the function returns. Construction
/// fails (a nom `Failure`, which aborts rather than backtracks) once the depth
/// limit is exceeded, so the parser returns a clean error instead of
/// overflowing the stack.
struct DepthGuard;

impl DepthGuard {
    fn enter(input: &str) -> IResult<&str, Self> {
        let depth = PARSE_DEPTH.with(|d| {
            let n = d.get() + 1;
            d.set(n);
            n
        });
        if depth > MAX_PARSE_DEPTH {
            // We never construct the guard on this path, so undo the increment
            // here; ancestor guards unwind their own on the propagating error.
            PARSE_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
            return Err(nom::Err::Failure(nom::error::Error::new(
                input,
                nom::error::ErrorKind::TooLarge,
            )));
        }
        Ok((input, DepthGuard))
    }
}

impl Drop for DepthGuard {
    fn drop(&mut self) {
        PARSE_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
    }
}

/// Parse a complete CEL expression string into an [`Expr`].
///
/// Returns a [`RuleError::Parse`] if the input cannot be parsed or has
/// trailing tokens.
pub fn parse_cel_expr(input: &str) -> Result<Expr, RuleError> {
    // Reset the per-thread depth counter defensively (RAII keeps it balanced,
    // but this guarantees a clean start even after an earlier unwind).
    PARSE_DEPTH.with(|d| d.set(0));
    let input = input.trim();
    if input.is_empty() {
        return Err(RuleError::Parse("empty expression".to_owned()));
    }
    let (rest, expr) =
        parse_ternary(input).map_err(|e| RuleError::Parse(format!("CEL parse error: {e}")))?;
    let rest = rest.trim();
    if !rest.is_empty() {
        return Err(RuleError::Parse(format!(
            "unexpected trailing input: {rest:?}"
        )));
    }
    Ok(expr)
}

// ---------------------------------------------------------------------------
// Whitespace helper
// ---------------------------------------------------------------------------

/// Consume optional whitespace around a parser.
fn ws<'a, F, O>(inner: F) -> impl Parser<&'a str, Output = O, Error = nom::error::Error<&'a str>>
where
    F: Parser<&'a str, Output = O, Error = nom::error::Error<&'a str>>,
{
    delimited(multispace0, inner, multispace0)
}

// ---------------------------------------------------------------------------
// Atoms (literals, identifiers, parenthesised expressions, lists, maps)
// ---------------------------------------------------------------------------

/// Parse an atom: literal, identifier, parenthesised expression, list, or map.
fn parse_atom(input: &str) -> IResult<&str, Expr> {
    let (input, _) = multispace0(input)?;
    alt((
        parse_null,
        parse_bool,
        parse_number,
        parse_string_literal,
        parse_list_literal,
        parse_map_literal,
        parse_paren,
        parse_function_or_ident,
    ))
    .parse(input)
}

/// Parse the `null` keyword.
fn parse_null(input: &str) -> IResult<&str, Expr> {
    let (rest, _) = tag("null")(input)?;
    // Ensure it's not just a prefix of an identifier.
    if rest
        .chars()
        .next()
        .is_some_and(|c| c.is_alphanumeric() || c == '_')
    {
        return Err(nom::Err::Error(nom::error::Error::new(
            input,
            nom::error::ErrorKind::Tag,
        )));
    }
    Ok((rest, Expr::Null))
}

/// Parse boolean literals `true` and `false`.
fn parse_bool(input: &str) -> IResult<&str, Expr> {
    let (rest, word) = alt((tag("true"), tag("false"))).parse(input)?;
    // Ensure it's not just a prefix of an identifier.
    if rest
        .chars()
        .next()
        .is_some_and(|c| c.is_alphanumeric() || c == '_')
    {
        return Err(nom::Err::Error(nom::error::Error::new(
            input,
            nom::error::ErrorKind::Tag,
        )));
    }
    Ok((rest, Expr::Bool(word == "true")))
}

/// Parse a number literal (integer or float).
fn parse_number(input: &str) -> IResult<&str, Expr> {
    let (rest, num_str) = recognize((
        opt(char('-')),
        take_while1(|c: char| c.is_ascii_digit()),
        opt((char('.'), take_while1(|c: char| c.is_ascii_digit()))),
    ))
    .parse(input)?;

    // Do not consume a leading `-` in number parsing when it appears as part
    // of a binary expression such as `5 - 3`.  Number parsing should only
    // match bare numeric literals (without a leading sign); the unary
    // negation operator is handled separately at the unary-expression level.
    // We accept a leading minus only if the parser was called at a position
    // that starts with `-` AND the next character is a digit (i.e. this is
    // not a standalone unary minus before whitespace or an identifier).
    //
    // However, because parse_number is invoked from parse_atom, which is
    // always preceded by whitespace consumption, we should NOT greedily eat
    // a leading minus here -- let the unary layer deal with it.
    // For simplicity: if the source starts with `-`, reject and let the
    // unary handler take care of it.
    if num_str.starts_with('-') {
        return Err(nom::Err::Error(nom::error::Error::new(
            input,
            nom::error::ErrorKind::Digit,
        )));
    }

    if num_str.contains('.') {
        let f: f64 = num_str.parse().map_err(|_| {
            nom::Err::Error(nom::error::Error::new(input, nom::error::ErrorKind::Float))
        })?;
        Ok((rest, Expr::Float(f)))
    } else {
        let i: i64 = num_str.parse().map_err(|_| {
            nom::Err::Error(nom::error::Error::new(input, nom::error::ErrorKind::Digit))
        })?;
        Ok((rest, Expr::Int(i)))
    }
}

/// Parse a double-quoted string literal.
fn parse_string_literal(input: &str) -> IResult<&str, Expr> {
    let (input, _) = char('"')(input)?;
    let mut result = String::new();
    let mut chars = input.chars();
    let mut consumed = 0;
    loop {
        match chars.next() {
            Some('"') => {
                consumed += 1;
                return Ok((&input[consumed..], Expr::String(result)));
            }
            Some('\\') => {
                consumed += 1;
                match chars.next() {
                    Some('n') => {
                        result.push('\n');
                        consumed += 1;
                    }
                    Some('t') => {
                        result.push('\t');
                        consumed += 1;
                    }
                    Some('\\') => {
                        result.push('\\');
                        consumed += 1;
                    }
                    Some('"') => {
                        result.push('"');
                        consumed += 1;
                    }
                    Some(c) => {
                        result.push('\\');
                        result.push(c);
                        consumed += c.len_utf8();
                    }
                    None => {
                        return Err(nom::Err::Error(nom::error::Error::new(
                            input,
                            nom::error::ErrorKind::Char,
                        )));
                    }
                }
            }
            Some(c) => {
                result.push(c);
                consumed += c.len_utf8();
            }
            None => {
                return Err(nom::Err::Error(nom::error::Error::new(
                    input,
                    nom::error::ErrorKind::Char,
                )));
            }
        }
    }
}

/// Parse a list literal: `[expr, expr, ...]`.
fn parse_list_literal(input: &str) -> IResult<&str, Expr> {
    let (input, _) = char('[')(input)?;
    let (input, _) = multispace0(input)?;
    let (input, items) = separated_list0(ws(char(',')), parse_ternary).parse(input)?;
    let (input, _) = multispace0(input)?;
    let (input, _) = char(']')(input)?;
    Ok((input, Expr::List(items)))
}

/// Parse a map literal: `{key: value, ...}`.
///
/// Keys can be either string literals (`"key"`) or bare identifiers (`key`).
fn parse_map_literal(input: &str) -> IResult<&str, Expr> {
    let (input, _) = char('{')(input)?;
    let (input, _) = multispace0(input)?;
    let (input, entries) = separated_list0(ws(char(',')), parse_map_entry).parse(input)?;
    let (input, _) = multispace0(input)?;
    let (input, _) = char('}')(input)?;
    Ok((input, Expr::Map(entries)))
}

/// Parse a single map entry: `key: value`.
fn parse_map_entry(input: &str) -> IResult<&str, (String, Expr)> {
    let (input, _) = multispace0(input)?;
    let (input, key) = alt((parse_map_key_string, parse_map_key_ident)).parse(input)?;
    let (input, _) = ws(char(':')).parse(input)?;
    let (input, value) = parse_ternary(input)?;
    Ok((input, (key, value)))
}

/// Parse a string key in a map literal.
fn parse_map_key_string(input: &str) -> IResult<&str, String> {
    let (rest, expr) = parse_string_literal(input)?;
    match expr {
        Expr::String(s) => Ok((rest, s)),
        _ => unreachable!(),
    }
}

/// Parse an identifier key in a map literal.
fn parse_map_key_ident(input: &str) -> IResult<&str, String> {
    let (rest, ident) = parse_ident_str(input)?;
    Ok((rest, ident.to_owned()))
}

/// Parse a parenthesised expression.
fn parse_paren(input: &str) -> IResult<&str, Expr> {
    let (input, _) = char('(')(input)?;
    let (input, _) = multispace0(input)?;
    let (input, expr) = parse_ternary(input)?;
    let (input, _) = multispace0(input)?;
    let (input, _) = char(')')(input)?;
    Ok((input, expr))
}

/// Parse a bare identifier string matching `[a-zA-Z_][a-zA-Z0-9_]*`.
fn parse_ident_str(input: &str) -> IResult<&str, &str> {
    let (rest, ident) = recognize((
        take_while1(|c: char| c.is_ascii_alphabetic() || c == '_'),
        take_while(|c: char| c.is_alphanumeric() || c == '_'),
    ))
    .parse(input)?;
    Ok((rest, ident))
}

/// Parse a function call or a plain identifier.
///
/// Built-in functions `size`, `int`, and `string` are recognized here as
/// function calls if followed by `(`.
fn parse_function_or_ident(input: &str) -> IResult<&str, Expr> {
    let (rest, ident) = parse_ident_str(input)?;
    let (rest2, _) = multispace0(rest)?;

    // Check if this is a function call.
    if rest2.starts_with('(') {
        let (rest3, _) = char('(')(rest2)?;
        let (rest3, _) = multispace0(rest3)?;
        let (rest3, args) = separated_list0(ws(char(',')), parse_ternary).parse(rest3)?;
        let (rest3, _) = multispace0(rest3)?;
        let (rest3, _) = char(')')(rest3)?;

        let expr = match ident {
            "size" => {
                // size(expr) -> Call("len", [expr])
                Expr::Call("len".to_owned(), args)
            }
            "int" => Expr::Call("to_int".to_owned(), args),
            "string" => Expr::Call("to_string".to_owned(), args),
            "wasm" if args.len() == 1 || args.len() == 2 => {
                let mut args_iter = args.into_iter();
                let plugin_expr = args_iter.next().expect("checked length");
                let function_expr = args_iter.next();

                let Expr::String(plugin) = plugin_expr else {
                    let mut full = vec![plugin_expr];
                    full.extend(function_expr);
                    return Ok((rest3, Expr::Call("wasm".to_owned(), full)));
                };
                let function = if let Some(Expr::String(f)) = function_expr {
                    f
                } else {
                    "evaluate".to_owned()
                };
                return Ok((rest3, Expr::WasmCall { plugin, function }));
            }
            #[allow(clippy::cast_precision_loss)]
            "semantic_match" if args.len() == 2 || args.len() == 3 => {
                let mut args_iter = args.into_iter();
                let topic_expr = args_iter.next().expect("checked length");
                let threshold_expr = args_iter.next().expect("checked length");
                let text_field_expr = args_iter.next();

                let Expr::String(topic) = topic_expr else {
                    let mut full = vec![topic_expr, threshold_expr];
                    full.extend(text_field_expr);
                    return Ok((rest3, Expr::Call("semantic_match".to_owned(), full)));
                };
                let threshold = match threshold_expr {
                    Expr::Float(f) => f,
                    Expr::Int(i) => i as f64,
                    other => {
                        let mut full = vec![Expr::String(topic), other];
                        full.extend(text_field_expr);
                        return Ok((rest3, Expr::Call("semantic_match".to_owned(), full)));
                    }
                };
                Expr::SemanticMatch {
                    topic,
                    threshold,
                    text_field: text_field_expr.map(Box::new),
                }
            }
            _ => Expr::Call(ident.to_owned(), args),
        };
        return Ok((rest3, expr));
    }

    Ok((rest, Expr::Ident(ident.to_owned())))
}

// ---------------------------------------------------------------------------
// Postfix: field access, index access, method calls
// ---------------------------------------------------------------------------

/// Parse postfix operations: `.field`, `[index]`, `.method(args)`.
fn parse_postfix(input: &str) -> IResult<&str, Expr> {
    let (mut input, mut expr) = parse_atom(input)?;

    loop {
        let (next, _) = multispace0(input)?;

        // Field access or method call: `.ident` or `.ident(args)`
        if let Ok((rest, _)) = char::<&str, nom::error::Error<&str>>('.')(next) {
            let (rest, _) = multispace0(rest)?;
            let (rest, field) = parse_ident_str(rest)?;
            let (rest2, _) = multispace0(rest)?;

            // Check for method call.
            if rest2.starts_with('(') {
                let (rest3, _) = char('(')(rest2)?;
                let (rest3, _) = multispace0(rest3)?;
                let (rest3, args) = separated_list0(ws(char(',')), parse_ternary).parse(rest3)?;
                let (rest3, _) = multispace0(rest3)?;
                let (rest3, _) = char(')')(rest3)?;

                expr = compile_method_call(expr, field, args);
                input = rest3;
                continue;
            }

            // Plain field access.
            expr = Expr::Field(Box::new(expr), field.to_owned());
            input = rest;
            continue;
        }

        // Index access: `[expr]`
        if let Ok((rest, _)) = char::<&str, nom::error::Error<&str>>('[')(next) {
            let (rest, _) = multispace0(rest)?;
            let (rest, index_expr) = parse_ternary(rest)?;
            let (rest, _) = multispace0(rest)?;
            let (rest, _) = char(']')(rest)?;
            expr = Expr::Index(Box::new(expr), Box::new(index_expr));
            input = rest;
            continue;
        }

        input = next;
        break;
    }

    Ok((input, expr))
}

/// Compile a method call into the appropriate Expr node.
fn compile_method_call(receiver: Expr, method: &str, args: Vec<Expr>) -> Expr {
    match method {
        "contains" if args.len() == 1 => Expr::Binary(
            BinaryOp::Contains,
            Box::new(receiver),
            Box::new(args.into_iter().next().expect("checked length")),
        ),
        "startsWith" if args.len() == 1 => Expr::Binary(
            BinaryOp::StartsWith,
            Box::new(receiver),
            Box::new(args.into_iter().next().expect("checked length")),
        ),
        "endsWith" if args.len() == 1 => Expr::Binary(
            BinaryOp::EndsWith,
            Box::new(receiver),
            Box::new(args.into_iter().next().expect("checked length")),
        ),
        "matches" if args.len() == 1 => Expr::Binary(
            BinaryOp::Matches,
            Box::new(receiver),
            Box::new(args.into_iter().next().expect("checked length")),
        ),
        "size" if args.is_empty() => Expr::Call("len".to_owned(), vec![receiver]),
        #[allow(clippy::cast_precision_loss)]
        "semanticMatch" if args.len() == 1 || args.len() == 2 => {
            let mut args_iter = args.into_iter();
            let topic_expr = args_iter.next().expect("checked length");
            let Expr::String(topic) = topic_expr else {
                return Expr::Call("semanticMatch".to_owned(), {
                    let mut full = vec![receiver];
                    full.push(topic_expr);
                    full.extend(args_iter);
                    full
                });
            };
            let threshold = if let Some(t) = args_iter.next() {
                match t {
                    Expr::Float(f) => f,
                    Expr::Int(i) => i as f64,
                    _ => {
                        return Expr::Call("semanticMatch".to_owned(), {
                            let mut full = vec![receiver, Expr::String(topic), t];
                            full.extend(args_iter);
                            full
                        });
                    }
                }
            } else {
                0.8
            };
            Expr::SemanticMatch {
                topic,
                threshold,
                text_field: Some(Box::new(receiver)),
            }
        }
        _ => {
            // Generic method call: receiver becomes the first argument.
            let mut full_args = vec![receiver];
            full_args.extend(args);
            Expr::Call(method.to_owned(), full_args)
        }
    }
}

// ---------------------------------------------------------------------------
// Unary operators
// ---------------------------------------------------------------------------

/// Parse unary operators `!` and `-`.
fn parse_unary(input: &str) -> IResult<&str, Expr> {
    // Unary self-recurses (`!!!…`, `---…`) without passing through
    // `parse_ternary`, so it needs its own depth guard.
    let (input, _depth_guard) = DepthGuard::enter(input)?;
    let (input, _) = multispace0(input)?;

    if let Ok((rest, _)) = char::<&str, nom::error::Error<&str>>('!')(input) {
        let (rest, _) = multispace0(rest)?;
        let (rest, operand) = parse_unary(rest)?;
        return Ok((rest, Expr::Unary(UnaryOp::Not, Box::new(operand))));
    }

    // Unary minus: only if followed by a non-space character and NOT a digit
    // directly (numbers handle their own sign). We need to be careful not to
    // confuse unary minus with the binary subtract operator.
    if let Some(after_minus) = input.strip_prefix('-') {
        let after_ws = after_minus.trim_start();
        // This is a unary minus if the next non-whitespace character is:
        // - an alphabetic char or underscore (identifier)
        // - '(' (parenthesised expression)
        // - '!' (nested unary)
        // - a digit (negative number literal)
        // - '-' (nested unary minus)
        if let Some(c) = after_ws.chars().next()
            && (c.is_alphanumeric() || c == '_' || c == '(' || c == '!' || c == '-')
        {
            let (rest, _) = char('-')(input)?;
            let (rest, _) = multispace0(rest)?;
            let (rest, operand) = parse_unary(rest)?;
            return Ok((rest, Expr::Unary(UnaryOp::Neg, Box::new(operand))));
        }
    }

    parse_postfix(input)
}

// ---------------------------------------------------------------------------
// Binary operators with precedence climbing
// ---------------------------------------------------------------------------

/// Precedence level 6: `*`, `/`, `%`
fn parse_mul(input: &str) -> IResult<&str, Expr> {
    let (mut input, mut left) = parse_unary(input)?;

    loop {
        let (next, _) = multispace0(input)?;
        let op = if next.starts_with('*') {
            Some((BinaryOp::Mul, 1))
        } else if next.starts_with('/') {
            Some((BinaryOp::Div, 1))
        } else if next.starts_with('%') {
            Some((BinaryOp::Mod, 1))
        } else {
            None
        };

        if let Some((op, len)) = op {
            let rest = &next[len..];
            let (rest, _) = multispace0(rest)?;
            let (rest, right) = parse_unary(rest)?;
            left = Expr::Binary(op, Box::new(left), Box::new(right));
            input = rest;
        } else {
            input = next;
            break;
        }
    }

    Ok((input, left))
}

/// Precedence level 5: `+`, `-`
fn parse_add(input: &str) -> IResult<&str, Expr> {
    let (mut input, mut left) = parse_mul(input)?;

    loop {
        let (next, _) = multispace0(input)?;
        let op = if next.starts_with('+') {
            Some((BinaryOp::Add, 1))
        } else if next.starts_with('-') {
            // Distinguish binary minus from unary minus.
            // Binary minus: the `-` follows a completed expression and the
            // next token after `-` is something that can start an expression.
            // We accept it as binary if `-` is not followed by `>` (arrow)
            // and the previous expression was completed (which it always is
            // here since we have `left`).
            Some((BinaryOp::Sub, 1))
        } else {
            None
        };

        if let Some((op, len)) = op {
            let rest = &next[len..];
            let (rest, _) = multispace0(rest)?;
            // For subtraction, the right-hand side should be parsed without
            // consuming a leading unary minus first -- we let parse_unary
            // handle that.
            let (rest, right) = parse_mul(rest)?;
            left = Expr::Binary(op, Box::new(left), Box::new(right));
            input = rest;
        } else {
            input = next;
            break;
        }
    }

    Ok((input, left))
}

/// Precedence level 4: `<`, `>`, `<=`, `>=`, `in`
fn parse_relational(input: &str) -> IResult<&str, Expr> {
    let (mut input, mut left) = parse_add(input)?;

    loop {
        let (next, _) = multispace0(input)?;
        let op = if next.starts_with("<=") {
            Some((BinaryOp::Le, 2))
        } else if next.starts_with(">=") {
            Some((BinaryOp::Ge, 2))
        } else if next.starts_with('<') {
            Some((BinaryOp::Lt, 1))
        } else if next.starts_with('>') {
            Some((BinaryOp::Gt, 1))
        } else {
            None
        };

        if let Some((op, len)) = op {
            let rest = &next[len..];
            let (rest, _) = multispace0(rest)?;
            let (rest, right) = parse_add(rest)?;
            left = Expr::Binary(op, Box::new(left), Box::new(right));
            input = rest;
        } else {
            // Check for `in` keyword.
            if let Ok((after_in, _)) = tag::<&str, &str, nom::error::Error<&str>>("in")(next) {
                // Make sure `in` is not a prefix of an identifier.
                if after_in
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_alphanumeric() || c == '_')
                {
                    break;
                }
                let (rest, _) = multispace0(after_in)?;
                let (rest, right) = parse_add(rest)?;
                left = Expr::Binary(BinaryOp::In, Box::new(left), Box::new(right));
                input = rest;
            } else {
                input = next;
                break;
            }
        }
    }

    Ok((input, left))
}

/// Precedence level 3: `==`, `!=`
fn parse_equality(input: &str) -> IResult<&str, Expr> {
    let (mut input, mut left) = parse_relational(input)?;

    loop {
        let (next, _) = multispace0(input)?;
        let op = if next.starts_with("==") {
            Some((BinaryOp::Eq, 2))
        } else if next.starts_with("!=") {
            Some((BinaryOp::Ne, 2))
        } else {
            None
        };

        if let Some((op, len)) = op {
            let rest = &next[len..];
            let (rest, _) = multispace0(rest)?;
            let (rest, right) = parse_relational(rest)?;
            left = Expr::Binary(op, Box::new(left), Box::new(right));
            input = rest;
        } else {
            input = next;
            break;
        }
    }

    Ok((input, left))
}

/// Precedence level 2: `&&`
fn parse_and(input: &str) -> IResult<&str, Expr> {
    let (mut input, mut left) = parse_equality(input)?;

    loop {
        let (next, _) = multispace0(input)?;
        if let Some(stripped) = next.strip_prefix("&&") {
            let (rest, _) = multispace0(stripped)?;
            let (rest, right) = parse_equality(rest)?;
            left = Expr::Binary(BinaryOp::And, Box::new(left), Box::new(right));
            input = rest;
        } else {
            input = next;
            break;
        }
    }

    Ok((input, left))
}

/// Precedence level 1: `||`
fn parse_or(input: &str) -> IResult<&str, Expr> {
    let (mut input, mut left) = parse_and(input)?;

    loop {
        let (next, _) = multispace0(input)?;
        if let Some(stripped) = next.strip_prefix("||") {
            let (rest, _) = multispace0(stripped)?;
            let (rest, right) = parse_and(rest)?;
            left = Expr::Binary(BinaryOp::Or, Box::new(left), Box::new(right));
            input = rest;
        } else {
            input = next;
            break;
        }
    }

    Ok((input, left))
}

/// Top-level expression: ternary `condition ? then : else`
fn parse_ternary(input: &str) -> IResult<&str, Expr> {
    // Every nested sub-expression (parens, list/map elements, ternary
    // branches, function args, index) re-enters here — bound the depth.
    let (input, _depth_guard) = DepthGuard::enter(input)?;
    let (input, cond) = parse_or(input)?;
    let (input, _) = multispace0(input)?;

    if let Ok((rest, _)) = char::<&str, nom::error::Error<&str>>('?')(input) {
        let (rest, _) = multispace0(rest)?;
        let (rest, then_expr) = parse_ternary(rest)?;
        let (rest, _) = multispace0(rest)?;
        let (rest, _) = char(':')(rest)?;
        let (rest, _) = multispace0(rest)?;
        let (rest, else_expr) = parse_ternary(rest)?;
        Ok((
            rest,
            Expr::Ternary(Box::new(cond), Box::new(then_expr), Box::new(else_expr)),
        ))
    } else {
        Ok((input, cond))
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;

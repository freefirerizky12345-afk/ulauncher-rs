//! The calculator mode, mirroring `ulauncher/modes/calc/calc_mode.py`.
//!
//! The Python version parses the query with `ast.parse` and evaluates it with
//! `Decimal`. This port parses with [`crate::py_expr`] and evaluates with
//! [`crate::mpdecimal`], so the arithmetic — including the 28-digit context, the
//! 15-decimal result rounding, and the exact float-to-decimal conversion for
//! `pi`/`e` and the `math` functions — matches digit for digit.
//!
//! The three normalisation regexes are reimplemented as scanners because the
//! `regex` crate has no lookbehind (one pattern uses it) and because a
//! hand-written scanner pins the exact leftmost-match behaviour the Python
//! patterns rely on.

use crate::internals::{self, ActionDef, Actions, Effect, Query, Result};
use crate::mpdecimal::{self, Decimal};
use crate::paths;
use crate::pymath;

/// Functions exposed to queries, in the order `calc_mode.py` declares them.
/// The order matters: it is the declaration order used by the completion list
/// before sorting, and it decides which names exist at all.
pub const FUNCTIONS: [&str; 20] = [
    "sqrt", "exp", "ln", "log10", "sin", "cos", "tan", "asin", "acos", "atan", "sinh", "cosh",
    "tanh", "asinh", "acosh", "atanh", "erf", "erfc", "gamma", "lgamma",
];

/// Constants, in declaration order (`pi` before `e`).
pub const CONSTANTS: [&str; 2] = ["pi", "e"];

const DESCRIPTIONS: [(&str, &str); 22] = [
    ("sqrt", "Square root"),
    ("exp", "Exponential (e to the power of x)"),
    ("ln", "Natural logarithm"),
    ("log10", "Base-10 logarithm"),
    ("sin", "Sine (radians)"),
    ("cos", "Cosine (radians)"),
    ("tan", "Tangent (radians)"),
    ("asin", "Arc sine (radians)"),
    ("acos", "Arc cosine (radians)"),
    ("atan", "Arc tangent (radians)"),
    ("sinh", "Hyperbolic sine"),
    ("cosh", "Hyperbolic cosine"),
    ("tanh", "Hyperbolic tangent"),
    ("asinh", "Inverse hyperbolic sine"),
    ("acosh", "Inverse hyperbolic cosine"),
    ("atanh", "Inverse hyperbolic tangent"),
    ("erf", "Error function"),
    ("erfc", "Complementary error function"),
    ("gamma", "Gamma function"),
    ("lgamma", "Natural logarithm of the gamma function"),
    ("pi", "Pi (3.14159...)"),
    ("e", "Euler's number (2.71828...)"),
];

/// A result larger than this is refused, like `_max_result_exponent`.
const MAX_RESULT_EXPONENT: i64 = 1000;

const COPY_ACTION: &str = "copy";
const COMPLETE_ACTION: &str = "complete";

fn calc_icon() -> String {
    paths::assets()
        .join("icons")
        .join("calculator.png")
        .to_string_lossy()
        .into_owned()
}

pub fn description_for(name: &str) -> Option<&'static str> {
    DESCRIPTIONS
        .iter()
        .find(|(candidate, _)| *candidate == name)
        .map(|(_, description)| *description)
}

fn is_function(name: &str) -> bool {
    FUNCTIONS.contains(&name)
}

fn is_constant(name: &str) -> bool {
    CONSTANTS.contains(&name)
}

/// Python's `str.isalpha()` for the ASCII subset: the parser only accepts
/// ASCII identifiers, and the mode's name/function tables are ASCII too.
fn is_alpha(ch: char) -> bool {
    ch.is_ascii_alphabetic()
}

fn is_word(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn is_python_space(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c')
}

/// `_trailing_operator_re = re.compile(r"\s*[.+\-*/%]\*?\s*$")`
///
/// `re.sub` replaces the leftmost match; because the pattern is anchored at the
/// end, that is the match starting at the smallest possible offset. The character
/// class is checked against a single character, and a single `.` also matches the
/// class, so `"5."` loses its dot.
fn strip_trailing_operator(expr: &str) -> String {
    let chars: Vec<char> = expr.chars().collect();
    let length = chars.len();
    // Try every start offset from the left; the first that matches wins.
    for start in 0..=length {
        let mut index = start;
        while index < length && is_python_space(chars[index]) {
            index += 1;
        }
        if index >= length || !matches!(chars[index], '.' | '+' | '-' | '*' | '/' | '%') {
            continue;
        }
        index += 1;
        if index < length && chars[index] == '*' {
            index += 1;
        }
        let mut tail = index;
        while tail < length && is_python_space(chars[tail]) {
            tail += 1;
        }
        if tail == length {
            return chars[..start].iter().collect();
        }
    }
    expr.to_string()
}

/// `_incomplete_call_re`:
/// `r"\s*[.+\-*/%]?\*?\s*(?:(?<![\w.])(?:<functions>))?\(\s*$"`
///
/// `re.sub` again takes the leftmost match. The negative lookbehind rejects a
/// known function name that is itself the tail of a longer word or a dotted
/// name, which is what keeps `"5*foo("` from being reduced to `"5"`.
fn strip_incomplete_call(expr: &str) -> String {
    let chars: Vec<char> = expr.chars().collect();
    let length = chars.len();
    for start in 0..=length {
        let mut index = start;
        while index < length && is_python_space(chars[index]) {
            index += 1;
        }
        if index < length && matches!(chars[index], '.' | '+' | '-' | '*' | '/' | '%') {
            index += 1;
        }
        if index < length && chars[index] == '*' {
            index += 1;
        }
        while index < length && is_python_space(chars[index]) {
            index += 1;
        }
        // Optional function name.
        let mut cursor = index;
        while cursor < length && is_word(chars[cursor]) {
            cursor += 1;
        }
        if cursor > index {
            let name: String = chars[index..cursor].iter().collect();
            let is_known = is_function(&name);
            let previous = if index == 0 {
                None
            } else {
                Some(chars[index - 1])
            };
            // The lookbehind is evaluated at the start of the name.
            let lookbehind_ok = match previous {
                Some(previous) => !is_word(previous) && previous != '.',
                None => true,
            };
            if !is_known || !lookbehind_ok {
                // Without a function name the match must start right at the
                // parenthesis, so only proceed when there is nothing in between.
                cursor = index;
            }
        }
        // Optional whitespace, then the opening parenthesis.
        while cursor < length && is_python_space(chars[cursor]) {
            cursor += 1;
        }
        if cursor >= length || chars[cursor] != '(' {
            continue;
        }
        let mut tail = cursor + 1;
        while tail < length && is_python_space(chars[tail]) {
            tail += 1;
        }
        if tail == length {
            return chars[..start].iter().collect();
        }
    }
    expr.to_string()
}

/// `_partial_name_re = re.compile(r"^(?P<head>.*[-+*/%^(]\s*)(?P<partial>[a-zA-Z_]\w*)$")`
///
/// Greedy `.*` makes the last qualifying operator the split point.
fn partial_name(query: &str) -> Option<(String, String)> {
    let chars: Vec<char> = query.chars().collect();
    // Greedy `.*` means the last qualifying operator is the split point.
    let operator = chars
        .iter()
        .rposition(|ch| matches!(ch, '-' | '+' | '*' | '/' | '%' | '('))?;
    let mut partial_start = operator + 1;
    while partial_start < chars.len() && is_python_space(chars[partial_start]) {
        partial_start += 1;
    }
    if partial_start >= chars.len()
        || !(is_alpha(chars[partial_start]) || chars[partial_start] == '_')
    {
        return None;
    }
    let mut end = partial_start + 1;
    while end < chars.len() && is_word(chars[end]) {
        end += 1;
    }
    if end != chars.len() {
        return None;
    }
    let head: String = chars[..partial_start].iter().collect();
    let partial: String = chars[partial_start..].iter().collect();
    Some((head, partial))
}

/// `normalize_expr`: show a friendlier output for incomplete queries.
pub fn normalize_expr(expr: &str) -> String {
    // Dot is the Python notation for decimals.
    let mut normalized = expr.replace(',', ".");
    // `^` means xor in Python; `**` is the power operator.
    normalized = normalized.replace('^', "**");
    normalized = strip_trailing_operator(&normalized);
    loop {
        let stripped = strip_incomplete_call(&normalized);
        if stripped == normalized {
            break;
        }
        normalized = stripped;
    }
    let open = normalized.matches('(').count();
    let closed = normalized.matches(')').count();
    if open > closed {
        normalized.push_str(&")".repeat(open - closed));
    }
    normalized
}

/// `_matches_name`: subsequence match, anchored on the first character.
fn matches_name(partial: &str, name: &str) -> bool {
    let mut partial_chars = partial.chars();
    let Some(first) = partial_chars.next() else {
        return true;
    };
    if !name.starts_with(first) {
        return false;
    }
    let mut name_rest = name.chars().skip(1);
    partial_chars.all(|wanted| name_rest.any(|candidate| candidate == wanted))
}

/// `get_completions`: pairs of (name, completed query).
pub fn get_completions(query: &str) -> Vec<(String, String)> {
    let trimmed = query.trim_end_matches(is_python_space);
    let Some((head, partial)) = partial_name(trimmed) else {
        return Vec::new();
    };
    if !is_enabled(&normalize_expr(&format!("{head}1"))) {
        return Vec::new();
    }
    let mut names: Vec<&str> = FUNCTIONS
        .iter()
        .copied()
        .chain(CONSTANTS.iter().copied())
        .filter(|name| matches_name(&partial, name))
        .collect();
    names.sort_by_key(|name| (!name.starts_with(partial.as_str()), *name));
    names
        .into_iter()
        .map(|name| {
            let completion = if is_function(name) {
                format!("{head}{name}(")
            } else {
                format!("{head}{name}")
            };
            (name.to_string(), completion)
        })
        .filter(|(_, completion)| completion != trimmed)
        .collect()
}

/// `eval_expr`: normalize, evaluate, and format like Python's `str`.
pub fn eval_expr(expr: &str) -> Option<String> {
    evaluate_normalized(&normalize_expr(expr))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EvalError {
    /// `SyntaxError`, `TypeError`, `IndexError`: the expression is not valid.
    Invalid,
    /// `ArithmeticError`/`ValueError` from the arithmetic itself, and
    /// `OverflowError` for results with too many digits.
    Arithmetic,
}

impl From<crate::py_expr::ParseError> for EvalError {
    fn from(_: crate::py_expr::ParseError) -> Self {
        EvalError::Invalid
    }
}

fn evaluate_normalized(expr: &str) -> Option<String> {
    // `ast.parse(expr.strip(), mode="eval")`: leading and trailing whitespace
    // are fine, an empty expression is a syntax error.
    let trimmed = expr.trim_matches(is_python_space);
    if trimmed.is_empty() {
        return None;
    }
    let node = crate::py_expr::parse(trimmed).ok()?;
    let result = evaluate(&node).ok()?;
    // Check the exponent before materialising every digit.
    if result.adjusted() > MAX_RESULT_EXPONENT {
        return None;
    }
    // Fewer significant digits left than 15 decimals need: nothing to round.
    let rounded = if result.adjusted() + 1 + 15 <= 28 {
        match mpdecimal::quantize_exponent() {
            Some(exponent) => result.quantize(&exponent).unwrap_or(result),
            None => result,
        }
    } else {
        result
    };
    let integral = rounded.int_string()?;
    if let Some(integer) = Decimal::from_str_exact(&integral) {
        if rounded.cmp(&integer) == Some(std::cmp::Ordering::Equal) {
            return Some(integral);
        }
    }
    let normalized = rounded.normalize().unwrap_or(rounded);
    Some(normalized.to_sci(1))
}

/// `_is_enabled(query_str)`: whether the query is a math expression.
pub fn is_enabled(query_str: &str) -> bool {
    let trimmed = query_str.trim_matches(is_python_space);
    let Ok(node) = crate::py_expr::parse(trimmed) else {
        return false;
    };
    match &node {
        crate::py_expr::Node::Number(_) => true,
        crate::py_expr::Node::BinOp { .. } => is_math_operand(&node),
        crate::py_expr::Node::Unary {
            op: crate::py_expr::UnaryOp::Neg,
            operand,
        } => is_math_operand(operand),
        crate::py_expr::Node::Call { .. } => is_math_operand(&node),
        _ => false,
    }
}

/// `_is_math_operand`: every leaf must be a number, constant, or function call.
fn is_math_operand(node: &crate::py_expr::Node) -> bool {
    use crate::py_expr::Node;
    match node {
        Node::Number(_) => true,
        Node::Name(name) => is_constant(name),
        Node::BinOp { left, right, .. } => is_math_operand(left) && is_math_operand(right),
        Node::Unary { operand, .. } => is_math_operand(operand),
        Node::Call { func, args } => {
            matches!(&**func, Node::Name(name) if is_function(name))
                && args.iter().all(is_math_operand)
        }
        Node::Unsupported => false,
    }
}

/// `_eval`: every numeric node stays a `Decimal`; floats only enter through
/// `math.*`, whose result is wrapped back into a `Decimal`.
fn evaluate(node: &crate::py_expr::Node) -> std::result::Result<Decimal, EvalError> {
    use crate::py_expr::{BinOp, Node, NumberLit, UnaryOp};
    match node {
        Node::Number(NumberLit::Int(digits)) => {
            Decimal::from_str_exact(digits).ok_or(EvalError::Arithmetic)
        }
        Node::Number(NumberLit::Float(value)) => {
            // `Decimal(str(node.value))`: the shortest repr of the float, which
            // is what `str()` produces for a float constant.
            Decimal::from_str(&py_float_repr(*value)).ok_or(EvalError::Arithmetic)
        }
        Node::Name(name) => match name.as_str() {
            "pi" => Decimal::from_f64(std::f64::consts::PI).ok_or(EvalError::Arithmetic),
            "e" => Decimal::from_f64(std::f64::consts::E).ok_or(EvalError::Arithmetic),
            _ => Err(EvalError::Invalid),
        },
        Node::BinOp { op, left, right } => {
            let left = evaluate(left)?;
            let right = evaluate(right)?;
            let result = match op {
                BinOp::Add => left.add(&right),
                BinOp::Sub => left.sub(&right),
                BinOp::Mul => left.mul(&right),
                BinOp::Div => left.div(&right),
                BinOp::Mod => left.rem(&right),
                BinOp::Pow => left.pow(&right),
                // Parsed by Python, but absent from the `operators` table, so
                // evaluation raises `TypeError`.
                BinOp::FloorDiv
                | BinOp::MatMul
                | BinOp::BitAnd
                | BinOp::BitOr
                | BinOp::BitXor
                | BinOp::LShift
                | BinOp::RShift => return Err(EvalError::Invalid),
            };
            result.ok_or(EvalError::Arithmetic)
        }
        Node::Unary { op, operand } => {
            let value = evaluate(operand)?;
            let result = match op {
                UnaryOp::Neg => value.neg(),
                // `operators` has no entry for `ast.UAdd` (nor `ast.Invert`), so
                // Python raises `TypeError` for both.
                UnaryOp::Pos | UnaryOp::Invert => return Err(EvalError::Invalid),
            };
            result.ok_or(EvalError::Arithmetic)
        }
        Node::Call { func, args } => {
            let Node::Name(name) = &**func else {
                return Err(EvalError::Invalid);
            };
            if !is_function(name) {
                return Err(EvalError::Invalid);
            }
            // `node.args[0]`: a call without positional arguments raises
            // `IndexError`, which the mode treats as an invalid expression.
            let Some(argument) = args.first() else {
                return Err(EvalError::Invalid);
            };
            let value = evaluate(argument)?;
            match name.as_str() {
                "sqrt" => value.sqrt(),
                "exp" => value.exp(),
                "ln" => value.ln(),
                "log10" => value.log10(),
                other => {
                    // `Decimal(math_fn(float(value)))`: the argument is
                    // converted to a float, and the result back to a Decimal.
                    let float_value = value.to_f64().ok_or(EvalError::Arithmetic)?;
                    let outcome = pymath::call(other, float_value).ok_or(EvalError::Invalid)?;
                    let result = outcome.map_err(|_| EvalError::Arithmetic)?;
                    return Decimal::from_f64(result).ok_or(EvalError::Arithmetic);
                }
            }
            .ok_or(EvalError::Arithmetic)
        }
        Node::Unsupported => Err(EvalError::Invalid),
    }
}

/// Python's `str(float)`: shortest round-tripping repr, with `.0` added for
/// integral values and `e+NN`/`e-NN` exponent spelling.
fn py_float_repr(value: f64) -> String {
    crate::json::format_float_py(value)
}

/// The calc result classes, distinguished by their actions.
#[derive(Debug, Clone, PartialEq)]
pub struct CalcResult {
    pub name: String,
    pub description: String,
    pub result: String,
}

/// Handle a query, returning the rendered results.
pub fn handle_query(query: &Query) -> Vec<Result> {
    let query_str = query.argument.clone().unwrap_or_default();
    let completions = get_completions(&query_str);
    let enabled = is_enabled(&normalize_expr(&query_str));
    let mut results = Vec::new();
    // An incomplete name has no value to show, but a complete one like "5*e"
    // has both.
    if completions.is_empty() || enabled {
        results.push(calc_result(&query_str));
    }
    for (name, completion) in completions {
        results.push(completion_result(&name, &completion));
    }
    results
}

fn calc_result(query_str: &str) -> Result {
    match eval_expr(query_str) {
        Some(value) => {
            let text = format_result_text(&value);
            let mut result = Result {
                name: text.clone(),
                description: "Enter to copy to the clipboard".to_string(),
                icon: calc_icon(),
                result: Some(text),
                ..Result::default()
            };
            let mut actions = Actions::new();
            actions.insert(
                COPY_ACTION.to_string(),
                ActionDef::with_icon("Copy to clipboard", "edit-copy"),
            );
            result.actions = actions;
            result
        }
        None => error_result(),
    }
}

/// `f"{Decimal(calc_result):n}"`: the same digits, without the exponent.
fn format_result_text(value: &str) -> String {
    match Decimal::from_str_exact(value) {
        Some(decimal) => decimal.to_sci(0),
        None => value.to_string(),
    }
}

fn completion_result(name: &str, completion: &str) -> Result {
    let mut result = Result {
        name: completion.to_string(),
        description: description_for(name).unwrap_or_default().to_string(),
        icon: calc_icon(),
        completion: Some(completion.to_string()),
        ..Result::default()
    };
    let mut actions = Actions::new();
    actions.insert(
        COMPLETE_ACTION.to_string(),
        ActionDef::with_icon("Complete expression", "go-next"),
    );
    result.actions = actions;
    result
}

fn error_result() -> Result {
    Result {
        name: "Error!".to_string(),
        description: "Invalid expression".to_string(),
        icon: calc_icon(),
        ..Result::default()
    }
}

/// `matches_query_str`: completions or a complete expression.
pub fn matches_query_str(query_str: &str) -> bool {
    !get_completions(query_str).is_empty() || is_enabled(&normalize_expr(query_str))
}

/// Activate a calc result, returning the effect to run.
pub fn activate_result(action_id: &str, result: &Result) -> Effect {
    if action_id == COPY_ACTION {
        let is_calc = result.actions.contains_key(COPY_ACTION);
        if !is_calc {
            log::error!(
                "Unexpected result type for calc copy action: {}",
                result.name
            );
            return internals::do_nothing();
        }
        let text = result.result.clone().unwrap_or_default();
        crate::eventbus::EventBus::new()
            .emit("app:copy_and_close", vec![crate::json::Json::Str(text)]);
        return internals::close_window();
    }
    if action_id == COMPLETE_ACTION {
        let Some(completion) = &result.completion else {
            log::error!(
                "Unexpected result type for calc complete action: {}",
                result.name
            );
            return internals::do_nothing();
        };
        return internals::set_query(completion.clone());
    }
    log::error!(
        "Unexpected action '{action_id}' for Calc mode result '{}'",
        result.name
    );
    internals::do_nothing()
}

/// Placeholder icon for async results; the calc mode has none.
pub fn placeholder_icon() -> Option<String> {
    None
}

/// `CalcMode`: evaluates math queries and offers completions.
#[derive(Debug, Default, Clone, Copy)]
pub struct CalcMode;

impl CalcMode {
    pub fn new() -> Self {
        Self
    }
}

impl crate::mode::Mode for CalcMode {
    fn name(&self) -> &'static str {
        "CalcMode"
    }

    fn matches_query_str(&self, query_str: &str) -> bool {
        matches_query_str(query_str)
    }

    fn handle_query(
        &self,
        query: &Query,
        callback: &crate::mode::EffectCallback,
    ) -> std::result::Result<(), crate::mode::ModeError> {
        callback(internals::render_results(handle_query(query)));
        Ok(())
    }

    fn get_placeholder_icon(&self) -> Option<String> {
        placeholder_icon()
    }

    fn activate_result(
        &self,
        action_id: &str,
        result: &Result,
        _query: &Query,
        callback: &crate::mode::EffectCallback,
    ) {
        callback(activate_result(action_id, result));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn completions(query: &str) -> Vec<(String, String)> {
        get_completions(query)
    }

    fn completions_of(query: &str) -> Vec<(String, String)> {
        completions(query).into_iter().collect::<Vec<_>>()
    }

    #[test]
    fn normalize_matches_python() {
        let cases = [
            ("5+", "5"),
            ("5*sqrt(", "5"),
            ("2**", "2"),
            ("5***", "5*"),
            ("(5/0", "(5/0)"),
            ("  5  *  ", "  5"),
            ("5*foo(", "5*foo"),
            ("sin(", ""),
            ("5*sin(", "5"),
            ("5*mysin(", "5*mysin"),
            ("7-zip(", "7-zip"),
            ("5,5+2", "5.5+2"),
            ("2^3", "2**3"),
            ("5.", "5"),
            ("7 **", "7"),
            ("(7", "(7)"),
            ("3,", "3"),
            ("12 / 1,5", "12 / 1.5"),
        ];
        for (input, expected) in cases {
            assert_eq!(normalize_expr(input), expected, "{input:?}");
        }
    }

    #[test]
    fn completions_match_python() {
        assert_eq!(
            completions_of("5*s"),
            vec![
                ("sin".to_string(), "5*sin(".to_string()),
                ("sinh".to_string(), "5*sinh(".to_string()),
                ("sqrt".to_string(), "5*sqrt(".to_string()),
            ]
        );
        assert_eq!(
            completions_of("5 * sq"),
            vec![("sqrt".to_string(), "5 * sqrt(".to_string())]
        );
        assert_eq!(
            completions_of("sqrt(2)+ta"),
            vec![
                ("tan".to_string(), "sqrt(2)+tan(".to_string()),
                ("tanh".to_string(), "sqrt(2)+tanh(".to_string()),
            ]
        );
        assert_eq!(
            completions_of("5*p"),
            vec![("pi".to_string(), "5*pi".to_string())]
        );
        assert!(completions_of("5*pi").is_empty());
        assert_eq!(
            completions_of("5*e"),
            vec![
                ("erf".to_string(), "5*erf(".to_string()),
                ("erfc".to_string(), "5*erfc(".to_string()),
                ("exp".to_string(), "5*exp(".to_string()),
            ]
        );
        assert_eq!(
            completions_of("5*sqrt"),
            vec![("sqrt".to_string(), "5*sqrt(".to_string())]
        );
        assert!(completions_of("0ad").is_empty());
        assert!(completions_of("5*zz").is_empty());
        assert_eq!(
            completions_of("5*st"),
            vec![("sqrt".to_string(), "5*sqrt(".to_string())]
        );
        assert_eq!(
            completions_of("5*ah"),
            vec![
                ("acosh".to_string(), "5*acosh(".to_string()),
                ("asinh".to_string(), "5*asinh(".to_string()),
                ("atanh".to_string(), "5*atanh(".to_string()),
            ]
        );
        assert_eq!(
            completions_of("5*as"),
            vec![
                ("asin".to_string(), "5*asin(".to_string()),
                ("asinh".to_string(), "5*asinh(".to_string()),
                ("acos".to_string(), "5*acos(".to_string()),
                ("acosh".to_string(), "5*acosh(".to_string()),
            ]
        );
        assert!(completions_of("5*qt").is_empty());
    }

    #[test]
    fn enabled_matches_python() {
        for query in [
            "5",
            "-5",
            "5+",
            "(5/0",
            "0.5/0",
            "0.5e3+ (11**3+-2^3)",
            "5%2",
            "sqrt(2)",
            "1+sin(pi/2)",
            "pi * 2",
            "sqrt()+1",
        ] {
            assert!(
                is_enabled(&normalize_expr(query)),
                "{query} should be enabled"
            );
        }
        for query in [
            "a+b",
            "Add/Remove",
            "relative/path/to/file.ext",
            "+2",
            ")+3",
            "asdf()",
            "pi",
            "e",
            "exp",
            "cos",
            "tan",
            "pi e",
            "pie",
            "pi2",
            "cospitanagamma",
            "1j",
            "1+1j",
            "~5",
            "1<2",
            "1+(2 and 3)",
            "1 if 2 else 3",
            "True+1",
            "'a'+'b'",
        ] {
            assert!(
                !is_enabled(&normalize_expr(query)),
                "{query} should not be enabled"
            );
        }
        // Unsupported operators count as expressions so an error is shown, but
        // their operands still have to be math.
        for query in ["5//2", "5<<2", "5@2", "1+~5"] {
            assert!(
                is_enabled(&normalize_expr(query)),
                "{query} should be enabled"
            );
        }
    }

    #[test]
    fn enabled_partial_names_match_python() {
        for query in [
            "5*s",
            "5*sq",
            "5*sqrt",
            "5*sqrt(",
            "5 * si",
            "2*sqrt(3)+co",
            "sqrt(s",
            "(co",
            "-s",
            "5*st",
            "5*ah",
        ] {
            assert!(matches_query_str(query), "{query} should match");
        }
        for query in [
            "0ad", "2fa", "10a", "2-player", "wifi-s", "5*zz", "5*sqx", "sq", "5*foo(", "7-zip(",
            "5*mysin(", "co",
        ] {
            assert!(!matches_query_str(query), "{query} should not match");
        }
    }

    #[test]
    fn eval_expr_matches_python() {
        let cases = [
            ("2^6", "64"),
            ("2**6", "64"),
            ("2*6+", "12"),
            ("110 / 3", "36.666666666666667"),
            ("1.1 + 2.2", "3.3"),
            ("sin(pi)", "0"),
            ("exp(ln(100))", "100"),
            ("exp(ln(1000000))", "1000000"),
            ("10^30", "1000000000000000000000000000000"),
            ("2^50", "1125899906842624"),
            ("10000000000000.5", "10000000000000.5"),
            ("123456789012345.6789", "123456789012345.67"),
            ("3.300 + 7.1", "10.4"),
            ("5.5 + 3.50", "9"),
            ("10 / 3.0", "3.333333333333333"),
            ("12 / 1,5", "8"),
            ("7+", "7"),
            ("7 **", "7"),
            ("(7", "7"),
            ("sqrt(2)**2", "2"),
            ("gamma(6)", "120"),
            ("lgamma(3)", "0.693147180559945"),
            ("ln(gamma(3))", "0.693147180559945"),
            ("pi * 2 + exp(4)", "60.881335340323825"),
            ("log10(e) / cos(5)", "1.531027060212625"),
            ("cos(tanh(tan(2", "0.561155145812412"),
            ("atan(sin(erf(8", "0.69952164434852"),
            ("cosh(erfc(1.2))", "1.004024487774208"),
            ("asin(acosh(1.2))", "0.671757384841459"),
            ("sinh(acos(0.4", "1.436961780213685"),
            ("asinh(6) + atanh(0.9) + ln(0.7)", "3.6073243982894"),
            ("0.1+0.2", "0.3"),
            ("1.234567890123456789", "1.234567890123457"),
            ("-0.0", "0"),
            ("5%2", "1"),
            ("2**-1", "0.5"),
            ("5*sqrt(", "5"),
            ("5*sqrt(2", "7.071067811865475"),
            ("sqrt(2,3)", "1.51657508881031"),
            ("(sqrt)(2)", "1.414213562373095"),
            ("0b11+0x1", "4"),
            ("1.5e-3", "0.0015"),
            ("1.5E+3", "1500"),
            ("5e-1", "0.5"),
            ("2**0.5", "1.414213562373095"),
            ("10**-2", "0.01"),
            ("(-2)**2", "4"),
            ("-2**2", "-4"),
            ("2**3**2", "512"),
            ("1/3", "0.333333333333333"),
            ("1e16", "10000000000000000"),
            ("1e-7", "1E-7"),
            ("1e-1000", "0"),
            ("0x10", "16"),
            ("0o17", "15"),
            ("0b101", "5"),
            ("1_000", "1000"),
            ("1_0.5", "10.5"),
            (".5", "0.5"),
            ("5.", "5"),
            ("5.e3", "5000"),
            ("pi", "3.141592653589793"),
            ("e", "2.718281828459045"),
            ("-pi", "-3.141592653589793"),
            ("-e", "-2.718281828459045"),
            ("e**2", "7.389056098930649"),
            ("exp(2)", "7.38905609893065"),
            ("2**-1", "0.5"),
            (
                "123456789012345678901234567890",
                "123456789012345678901234567890",
            ),
        ];
        for (expr, expected) in cases {
            assert_eq!(eval_expr(expr).as_deref(), Some(expected), "{expr}");
        }
        assert_eq!(eval_expr("10^1000").unwrap().len(), 1001);
        assert!(eval_expr("2^1000000").is_none());
        // 309 digits: large, but under the 1e1000 cutoff.
        assert_eq!(eval_expr("1e308*10").unwrap().len(), 310);
    }

    #[test]
    fn unevaluable_expressions_are_none() {
        for expr in [
            "1/0",
            "1%0",
            "0**0",
            "sqrt(-1)",
            "ln(0)",
            "acos(2)",
            "gamma(-1)",
            "1e1000",
            "3++",
            "6 2",
            "()*2",
            "a+b",
            "sqrt()+1",
            "2pi",
            "sqrt(x=1)",
            "sqrt(*2)",
            "1j",
            "1+~5",
            "5//2",
            "5<<2",
            "5@2",
            "True+1",
            "'a'+'b'",
        ] {
            assert!(eval_expr(expr).is_none(), "{expr} should not evaluate");
        }
    }

    #[test]
    fn handle_query_renders_results() {
        let results = handle_query(&Query::new(None, Some("5*s".to_string())));
        let names: Vec<&str> = results.iter().map(|result| result.name.as_str()).collect();
        assert_eq!(names, vec!["5*sin(", "5*sinh(", "5*sqrt("]);
        assert_eq!(results[2].description, "Square root");
        assert!(results[0].actions.contains_key(COMPLETE_ACTION));
        assert_eq!(results[2].completion.as_deref(), Some("5*sqrt("));

        let results = handle_query(&Query::new(None, Some("5*e".to_string())));
        let names: Vec<&str> = results.iter().map(|result| result.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["13.591409142295225", "5*erf(", "5*erfc(", "5*exp("]
        );

        let results = handle_query(&Query::new(None, Some("3+2".to_string())));
        assert_eq!(results[0].name, "5");
        assert_eq!(results[0].result.as_deref(), Some("5"));
        assert_eq!(results[0].description, "Enter to copy to the clipboard");
        assert!(results[0].actions.contains_key(COPY_ACTION));

        for query in [
            "3++",
            "6 2",
            "()*2",
            "a+b",
            "sqrt()+1",
            "2pi",
            "1/0",
            "2**100000",
        ] {
            let results = handle_query(&Query::new(None, Some(query.to_string())));
            assert_eq!(results[0].name, "Error!", "{query}");
            assert_eq!(results[0].description, "Invalid expression", "{query}");
            assert!(results[0].actions.is_empty(), "{query}");
        }
    }

    #[test]
    fn activation_returns_effects() {
        let results = handle_query(&Query::new(None, Some("5*sq".to_string())));
        let effect = activate_result(COMPLETE_ACTION, &results[0]);
        assert_eq!(effect, internals::set_query("5*sqrt("));

        let results = handle_query(&Query::new(None, Some("3+2".to_string())));
        let effect = activate_result(COPY_ACTION, &results[0]);
        assert_eq!(effect, internals::close_window());

        // Wrong result kind for the action: no effect.
        let completion = handle_query(&Query::new(None, Some("5*sq".to_string())));
        assert_eq!(
            activate_result(COPY_ACTION, &completion[0]),
            internals::do_nothing()
        );
        let value = handle_query(&Query::new(None, Some("3+2".to_string())));
        assert_eq!(
            activate_result(COMPLETE_ACTION, &value[0]),
            internals::do_nothing()
        );
        assert_eq!(
            activate_result("unknown", &value[0]),
            internals::do_nothing()
        );
    }
}

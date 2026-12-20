//! A parser for the subset of Python expressions the calc mode accepts.
//!
//! `calc_mode.py` parses queries with `ast.parse(query, mode="eval")` and walks
//! the tree. Rust has no Python parser, so this reproduces the grammar the mode
//! can actually reach:
//!
//! * numbers (decimal, hex, octal, binary, floats, underscores),
//! * names, calls, unary `+`/`-`/`~`, and the binary operators,
//! * parentheses (which are transparent, like in `ast`).
//!
//! Anything outside that subset — comparisons, boolean operators, attributes,
//! subscripts, strings, complex literals — fails to parse. That is deliberate:
//! Python still parses those trees, but `_is_math_operand` rejects every node
//! that is not a number, constant name, call, or arithmetic operation, so such
//! queries are never handled by the calc mode either way.

#[derive(Debug, Clone, PartialEq)]
pub enum NumberLit {
    /// Decimal digits, canonicalized like `str(int)`.
    Int(String),
    Float(f64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    FloorDiv,
    Mod,
    Pow,
    MatMul,
    BitAnd,
    BitOr,
    BitXor,
    LShift,
    RShift,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Neg,
    Pos,
    Invert,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Number(NumberLit),
    Name(String),
    BinOp {
        op: BinOp,
        left: Box<Node>,
        right: Box<Node>,
    },
    Unary {
        op: UnaryOp,
        operand: Box<Node>,
    },
    Call {
        func: Box<Node>,
        /// Positional arguments only. Starred arguments are represented as
        /// [`Node::Unsupported`], so they never count as math operands.
        args: Vec<Node>,
    },
    /// A node the mode can only reject: starred call arguments.
    Unsupported,
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Number(NumberLit),
    Name(String),
    Op(&'static str),
    LeftParen,
    RightParen,
    Comma,
    Equal,
}

const TWO_CHAR_OPS: [&str; 4] = ["**", "//", "<<", ">>"];
const ONE_CHAR_OPS: [&str; 13] = [
    "+", "-", "*", "/", "%", "@", "&", "|", "^", "~", "<", ">", ".",
];

fn is_python_space(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c')
}

/// Parse `expr` the way `ast.parse(expr, mode="eval")` would, restricted to the
/// node types the calc mode understands.
pub fn parse(expr: &str) -> Result<Node, ParseError> {
    let tokens = tokenize(expr)?;
    let mut parser = Parser {
        tokens: &tokens,
        pos: 0,
    };
    let node = parser.expression()?;
    if parser.pos != tokens.len() {
        return Err(ParseError);
    }
    Ok(node)
}

/// The expression is outside the grammar `ast.parse(..., mode="eval")` accepts
/// for the node types the calc mode understands; Python would raise
/// `SyntaxError`, which the mode treats as "not a math query".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseError;

fn tokenize(expr: &str) -> Result<Vec<Token>, ParseError> {
    let chars: Vec<char> = expr.chars().collect();
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if is_python_space(ch) {
            index += 1;
            continue;
        }
        if ch.is_ascii_digit()
            || (ch == '.' && chars.get(index + 1).is_some_and(char::is_ascii_digit))
        {
            let (token, next) = number(&chars, index)?;
            tokens.push(token);
            index = next;
            continue;
        }
        if ch.is_ascii_alphabetic() || ch == '_' {
            let start = index;
            while index < chars.len() && (chars[index].is_alphanumeric() || chars[index] == '_') {
                index += 1;
            }
            tokens.push(Token::Name(chars[start..index].iter().collect()));
            continue;
        }
        if ch == '(' {
            tokens.push(Token::LeftParen);
            index += 1;
            continue;
        }
        if ch == ')' {
            tokens.push(Token::RightParen);
            index += 1;
            continue;
        }
        if ch == ',' {
            tokens.push(Token::Comma);
            index += 1;
            continue;
        }
        if ch == '=' {
            tokens.push(Token::Equal);
            index += 1;
            continue;
        }
        let pair: String = chars[index..chars.len().min(index + 2)].iter().collect();
        if let Some(op) = TWO_CHAR_OPS.iter().find(|op| **op == pair) {
            tokens.push(Token::Op(op));
            index += 2;
            continue;
        }
        if let Some(op) = ONE_CHAR_OPS.iter().find(|op| op.starts_with(ch)) {
            tokens.push(Token::Op(op));
            index += 1;
            continue;
        }
        return Err(ParseError);
    }
    Ok(tokens)
}

/// Scan a numeric literal starting at `start`, returning the token and the index
/// after it. The index advances past a `j` suffix, but a complex literal is
/// rejected because `ast.Constant` then holds a complex number, which the mode
/// never treats as a math operand.
fn number(chars: &[char], start: usize) -> Result<(Token, usize), ParseError> {
    let mut index = start;
    let mut text = String::new();
    while index < chars.len() && (chars[index].is_ascii_digit() || chars[index] == '_') {
        text.push(chars[index]);
        index += 1;
    }
    // `0x`, `0o`, `0b`: the prefix and its digits are part of the literal.
    if text == "0" && index < chars.len() {
        let base = match chars[index] {
            'x' | 'X' => Some(16),
            'o' | 'O' => Some(8),
            'b' | 'B' => Some(2),
            _ => None,
        };
        if let Some(base) = base {
            text.push(chars[index]);
            index += 1;
            let digits_start = index;
            while index < chars.len()
                && (chars[index].is_ascii_alphanumeric() || chars[index] == '_')
            {
                text.push(chars[index]);
                index += 1;
            }
            if index == digits_start {
                return Err(ParseError);
            }
            let cleaned: String = text.chars().filter(|ch| *ch != '_').collect();
            let rest = &cleaned[2..];
            return Ok((
                Token::Number(NumberLit::Int(base_digits(rest, base)?)),
                index,
            ));
        }
    }
    let mut is_float = false;
    if index < chars.len() && chars[index] == '.' {
        // A second dot ends the literal: `.5.6` is two numbers, not one.
        is_float = true;
        text.push('.');
        index += 1;
        while index < chars.len() && (chars[index].is_ascii_digit() || chars[index] == '_') {
            text.push(chars[index]);
            index += 1;
        }
    }
    if index < chars.len() && matches!(chars[index], 'e' | 'E') {
        let exponent_start = index + 1;
        let mut exponent = String::new();
        let mut cursor = exponent_start;
        if cursor < chars.len() && matches!(chars[cursor], '+' | '-') {
            exponent.push(chars[cursor]);
            cursor += 1;
        }
        let digits_start = cursor;
        while cursor < chars.len() && (chars[cursor].is_ascii_digit() || chars[cursor] == '_') {
            exponent.push(chars[cursor]);
            cursor += 1;
        }
        if cursor > digits_start {
            is_float = true;
            text.push('e');
            text.push_str(&exponent);
            index = cursor;
        }
    }
    if index < chars.len() && matches!(chars[index], 'j' | 'J') {
        return Err(ParseError);
    }
    if is_float {
        let cleaned: String = text.chars().filter(|ch| *ch != '_').collect();
        let value = cleaned.parse::<f64>().map_err(|_| ParseError)?;
        return Ok((Token::Number(NumberLit::Float(value)), index));
    }
    // Plain decimal integer.
    let cleaned: String = text.chars().filter(|ch| *ch != '_').collect();
    if cleaned.is_empty() || !cleaned.chars().all(|ch| ch.is_ascii_digit()) {
        return Err(ParseError);
    }
    let trimmed = cleaned.trim_start_matches('0');
    let digits = if trimmed.is_empty() {
        "0".to_string()
    } else {
        trimmed.to_string()
    };
    Ok((Token::Number(NumberLit::Int(digits)), index))
}

fn base_digits(text: &str, base: u32) -> Result<String, ParseError> {
    if text.is_empty() {
        return Err(ParseError);
    }
    // Little-endian base-1e9 accumulator; literals in queries are short.
    let mut limbs: Vec<u64> = vec![0];
    for ch in text.chars() {
        let digit = ch.to_digit(base).ok_or(ParseError)? as u64;
        let mut carry = digit;
        for limb in &mut limbs {
            let value = *limb * u64::from(base) + carry;
            *limb = value % 1_000_000_000;
            carry = value / 1_000_000_000;
        }
        while carry > 0 {
            limbs.push(carry % 1_000_000_000);
            carry /= 1_000_000_000;
        }
    }
    let mut output = limbs.last().map(u64::to_string).unwrap_or_default();
    for limb in limbs.iter().rev().skip(1) {
        output.push_str(&format!("{limb:09}"));
    }
    Ok(output)
}

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn peek_op(&self, op: &str) -> bool {
        matches!(self.peek(), Some(Token::Op(candidate)) if *candidate == op)
    }

    fn eat(&mut self, token: &Token) -> bool {
        if self.peek() == Some(token) {
            self.pos += 1;
            return true;
        }
        false
    }

    fn expect_right_paren(&mut self) -> Result<(), ParseError> {
        if self.eat(&Token::RightParen) {
            Ok(())
        } else {
            Err(ParseError)
        }
    }

    fn expression(&mut self) -> Result<Node, ParseError> {
        let left = self.bitwise_or()?;
        if let Some(Token::Name(name)) = self.peek() {
            // `if`, `else`, `for`, `and`, `or`, `not`, `in`, `is`, `lambda`:
            // Python builds a node the mode rejects, so reject it here.
            if matches!(
                name.as_str(),
                "if" | "else" | "for" | "and" | "or" | "not" | "in" | "is" | "lambda"
            ) {
                return Err(ParseError);
            }
        }
        Ok(left)
    }

    fn binary_level(
        &mut self,
        operators: &[(&'static str, BinOp)],
        next: fn(&mut Self) -> Result<Node, ParseError>,
    ) -> Result<Node, ParseError> {
        let mut left = next(self)?;
        loop {
            let Some(Token::Op(op)) = self.peek() else {
                break;
            };
            let Some((_, bin_op)) = operators.iter().find(|(name, _)| name == op) else {
                break;
            };
            let bin_op = *bin_op;
            self.pos += 1;
            let right = next(self)?;
            left = Node::BinOp {
                op: bin_op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn bitwise_or(&mut self) -> Result<Node, ParseError> {
        self.binary_level(&[("|", BinOp::BitOr)], Self::bitwise_xor)
    }

    fn bitwise_xor(&mut self) -> Result<Node, ParseError> {
        self.binary_level(&[("^", BinOp::BitXor)], Self::bitwise_and)
    }

    fn bitwise_and(&mut self) -> Result<Node, ParseError> {
        self.binary_level(&[("&", BinOp::BitAnd)], Self::shift)
    }

    fn shift(&mut self) -> Result<Node, ParseError> {
        self.binary_level(
            &[("<<", BinOp::LShift), (">>", BinOp::RShift)],
            Self::additive,
        )
    }

    fn additive(&mut self) -> Result<Node, ParseError> {
        self.binary_level(
            &[("+", BinOp::Add), ("-", BinOp::Sub)],
            Self::multiplicative,
        )
    }

    fn multiplicative(&mut self) -> Result<Node, ParseError> {
        self.binary_level(
            &[
                ("*", BinOp::Mul),
                ("/", BinOp::Div),
                ("//", BinOp::FloorDiv),
                ("%", BinOp::Mod),
                ("@", BinOp::MatMul),
            ],
            Self::factor,
        )
    }

    fn factor(&mut self) -> Result<Node, ParseError> {
        let unary = match self.peek() {
            Some(Token::Op("-")) => Some(UnaryOp::Neg),
            Some(Token::Op("+")) => Some(UnaryOp::Pos),
            Some(Token::Op("~")) => Some(UnaryOp::Invert),
            _ => None,
        };
        if let Some(op) = unary {
            self.pos += 1;
            let operand = self.factor()?;
            return Ok(Node::Unary {
                op,
                operand: Box::new(operand),
            });
        }
        self.power()
    }

    fn power(&mut self) -> Result<Node, ParseError> {
        let base = self.atom()?;
        if self.peek_op("**") {
            self.pos += 1;
            let exponent = self.factor()?;
            return Ok(Node::BinOp {
                op: BinOp::Pow,
                left: Box::new(base),
                right: Box::new(exponent),
            });
        }
        Ok(base)
    }

    fn atom(&mut self) -> Result<Node, ParseError> {
        let mut node = match self.peek().cloned() {
            Some(Token::Number(literal)) => {
                self.pos += 1;
                Node::Number(literal)
            }
            Some(Token::Name(name)) => {
                self.pos += 1;
                Node::Name(name)
            }
            Some(Token::LeftParen) => {
                self.pos += 1;
                let inner = self.expression()?;
                self.expect_right_paren()?;
                inner
            }
            _ => return Err(ParseError),
        };
        // Call trailers. Attributes and subscripts are outside the subset.
        while let Some(token) = self.peek() {
            match token {
                Token::LeftParen => {
                    self.pos += 1;
                    let args = self.call_args()?;
                    node = Node::Call {
                        func: Box::new(node),
                        args,
                    };
                }
                _ => break,
            }
        }
        Ok(node)
    }

    fn call_args(&mut self) -> Result<Vec<Node>, ParseError> {
        let mut args = Vec::new();
        if self.eat(&Token::RightParen) {
            return Ok(args);
        }
        loop {
            if self.eat(&Token::Op("*")) || self.eat(&Token::Op("**")) {
                // Starred and double-starred arguments are not math operands.
                self.expression()?;
                args.push(Node::Unsupported);
            } else if matches!(
                (self.peek(), self.tokens.get(self.pos + 1)),
                (Some(Token::Name(_)), Some(Token::Equal))
            ) {
                // Keyword argument: Python keeps it out of `node.args`.
                self.pos += 2;
                self.expression()?;
            } else {
                args.push(self.expression()?);
            }
            if self.eat(&Token::Comma) {
                continue;
            }
            self.expect_right_paren()?;
            return Ok(args);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn int(digits: &str) -> Node {
        Node::Number(NumberLit::Int(digits.to_string()))
    }

    #[test]
    fn parses_numbers_like_python() {
        assert_eq!(parse("5").unwrap(), int("5"));
        assert_eq!(parse("0x10").unwrap(), int("16"));
        assert_eq!(parse("0o17").unwrap(), int("15"));
        assert_eq!(parse("0b101").unwrap(), int("5"));
        assert_eq!(parse("1_000").unwrap(), int("1000"));
        assert_eq!(
            parse("1_0.5").unwrap(),
            Node::Number(NumberLit::Float(10.5))
        );
        assert_eq!(parse(".5").unwrap(), Node::Number(NumberLit::Float(0.5)));
        assert_eq!(parse("5.").unwrap(), Node::Number(NumberLit::Float(5.0)));
        assert_eq!(
            parse("5.e3").unwrap(),
            Node::Number(NumberLit::Float(5000.0))
        );
        assert!(matches!(
            parse("1e1000").unwrap(),
            Node::Number(NumberLit::Float(value)) if value.is_infinite()
        ));
    }

    #[test]
    fn honours_python_precedence() {
        let node = parse("-2**2").unwrap();
        let Node::Unary {
            op: UnaryOp::Neg,
            operand,
        } = node
        else {
            panic!("expected unary minus");
        };
        assert!(matches!(*operand, Node::BinOp { op: BinOp::Pow, .. }));

        let node = parse("2**3**2").unwrap();
        let Node::BinOp { right, .. } = node else {
            panic!("expected power");
        };
        assert!(matches!(*right, Node::BinOp { op: BinOp::Pow, .. }));

        assert!(matches!(
            parse("2**-1").unwrap(),
            Node::BinOp { op: BinOp::Pow, .. }
        ));
        assert!(matches!(
            parse("1+~5").unwrap(),
            Node::BinOp { op: BinOp::Add, .. }
        ));
        assert!(matches!(
            parse("5//2").unwrap(),
            Node::BinOp {
                op: BinOp::FloorDiv,
                ..
            }
        ));
        assert!(matches!(
            parse("5@2").unwrap(),
            Node::BinOp {
                op: BinOp::MatMul,
                ..
            }
        ));
    }

    #[test]
    fn parentheses_are_transparent() {
        assert_eq!(parse("(sqrt)(2)").unwrap(), parse("sqrt(2)").unwrap());
        assert_eq!(parse("(7)").unwrap(), int("7"));
    }

    #[test]
    fn keyword_arguments_are_not_positional() {
        let node = parse("sqrt(x=1)").unwrap();
        let Node::Call { args, .. } = node else {
            panic!("expected a call");
        };
        assert!(args.is_empty());
    }

    #[test]
    fn starred_arguments_are_unsupported() {
        let node = parse("sqrt(*2)").unwrap();
        let Node::Call { args, .. } = node else {
            panic!("expected a call");
        };
        assert_eq!(args, vec![Node::Unsupported]);
    }

    #[test]
    fn rejects_non_arithmetic_syntax() {
        for query in [
            "6 2",
            "2pi",
            "0ad",
            "1j",
            "'a'+'b'",
            "1<2",
            "1 if 2 else 3",
            "1+(2 and 3)",
            "not 5",
            "x.real",
            "x[0]",
            "x = 1",
            "",
        ] {
            assert!(parse(query).is_err(), "{query} should not parse");
        }
    }

    #[test]
    fn parses_calls_and_names() {
        assert!(matches!(parse("pi").unwrap(), Node::Name(name) if name == "pi"));
        assert!(matches!(
            parse("sin(pi/2)").unwrap(),
            Node::Call { args, .. } if args.len() == 1
        ));
        assert!(matches!(
            parse("sqrt()").unwrap(),
            Node::Call { args, .. } if args.is_empty()
        ));
    }
}

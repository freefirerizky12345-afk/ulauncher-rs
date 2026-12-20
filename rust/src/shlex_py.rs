//! `shlex.split`, the way Python implements it.
//!
//! The `shlex` crate follows POSIX rules closely enough for simple commands but
//! differs from Python on comments (`#`), on some escape sequences, and on empty
//! tokens. The app mode parses `Exec=` lines from desktop entries, which come in
//! every shape users and packagers produce, so the splitter has to agree with
//! Python down to the error cases: `launch_app` treats a bad `Exec` line as
//! "cannot launch" and a bad `terminal_command` setting as "fall back to the
//! default terminal".
//!
//! This is a port of `shlex.shlex.read_token` configured the way `shlex.split`
//! configures it: POSIX mode, `whitespace_split=True`, no comment characters.

/// Why splitting failed. Python raises `ValueError` for both cases.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShlexError {
    /// An opening quote was never closed.
    NoClosingQuotation,
    /// The input ends with a backslash.
    NoEscapedCharacter,
}

/// Split like `shlex.split(text, comments=False, posix=True)`.
pub fn split(text: &str) -> Result<Vec<String>, ShlexError> {
    let mut lexer = Lexer::new(text);
    let mut tokens = Vec::new();
    while let Some(token) = lexer.read_token()? {
        tokens.push(token);
    }
    Ok(tokens)
}

/// Quote like `shlex.quote`, so a value can be pasted into a shell command.
///
/// Python uses `re.compile(r"[^\w@%+=:,./-]", re.ASCII).search`: anything outside
/// ASCII word characters and `@%+=:,./-` forces single quoting.
pub fn quote(text: &str) -> String {
    if text.is_empty() {
        return "''".to_string();
    }
    let is_safe = text.chars().all(|ch| {
        ch.is_ascii_alphanumeric()
            || matches!(
                ch,
                '_' | '@' | '%' | '+' | '=' | ':' | ',' | '.' | '/' | '-'
            )
    });
    if is_safe {
        return text.to_string();
    }
    format!("'{}'", text.replace('\'', "'\"'\"'"))
}

fn is_whitespace(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\r' | '\n')
}
fn is_quote(ch: char) -> bool {
    ch == '"' || ch == '\''
}

/// Quotes that still honour backslash escapes. Only `"` does; inside `'` a
/// backslash is a literal character.
fn escapes_inside(ch: char) -> bool {
    ch == '"'
}

/// The state `read_token` returns to after an escape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Resume {
    Word,
    Quote(char),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Whitespace,
    Word,
    Quote(char),
    Escape(Resume),
}

struct Lexer {
    chars: Vec<char>,
    position: usize,
    token: String,
}

impl Lexer {
    fn new(text: &str) -> Self {
        Self {
            chars: text.chars().collect(),
            position: 0,
            token: String::new(),
        }
    }

    fn advance(&mut self) -> Option<char> {
        let ch = self.chars.get(self.position).copied()?;
        self.position += 1;
        Some(ch)
    }

    /// One `read_token` call: `Ok(None)` is end of input, and an empty string can
    /// still be a real token (`""`).
    fn read_token(&mut self) -> Result<Option<String>, ShlexError> {
        self.token.clear();
        // Local to one token: it makes `""` produce an empty argument instead of
        // being skipped as "nothing here".
        let mut quoted = false;
        let mut state = State::Whitespace;
        loop {
            let next = self.advance();
            match state {
                State::Whitespace => match next {
                    None => break,
                    Some(ch) if is_whitespace(ch) => {
                        if !self.token.is_empty() || quoted {
                            break;
                        }
                    }
                    Some('\\') => state = State::Escape(Resume::Word),
                    Some(ch) if is_quote(ch) => state = State::Quote(ch),
                    // With `whitespace_split` every other character starts a word
                    // that does not need to be in `wordchars`.
                    Some(ch) => {
                        self.token.push(ch);
                        state = State::Word;
                    }
                },
                State::Quote(quote) => {
                    quoted = true;
                    let Some(ch) = next else {
                        return Err(ShlexError::NoClosingQuotation);
                    };
                    if ch == quote {
                        state = State::Word;
                    } else if escapes_inside(quote) && ch == '\\' {
                        state = State::Escape(Resume::Quote(quote));
                    } else {
                        self.token.push(ch);
                    }
                }
                State::Escape(resume) => {
                    let Some(ch) = next else {
                        return Err(ShlexError::NoEscapedCharacter);
                    };
                    // Only the quote itself and the backslash may be escaped
                    // inside double quotes; anything else keeps its backslash.
                    if let Resume::Quote(quote) = resume {
                        if escapes_inside(quote) && ch != '\\' && ch != quote {
                            self.token.push('\\');
                        }
                    }
                    self.token.push(ch);
                    state = match resume {
                        Resume::Word => State::Word,
                        Resume::Quote(quote) => State::Quote(quote),
                    };
                }
                State::Word => match next {
                    None => break,
                    Some(ch) if is_whitespace(ch) => break,
                    Some(ch) if is_quote(ch) => state = State::Quote(ch),
                    Some('\\') => state = State::Escape(Resume::Word),
                    Some(ch) => self.token.push(ch),
                },
            }
        }
        let result = std::mem::take(&mut self.token);
        // Whitespace state with nothing accumulated: end of input.
        if result.is_empty() && !quoted {
            return Ok(None);
        }
        Ok(Some(result))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(text: &str) -> Option<Vec<String>> {
        split(text).ok()
    }

    #[test]
    fn matches_python_split() {
        // Every expectation below was produced by `shlex.split` in Python 3.14.
        let cases: &[(&str, &[&str])] = &[
            ("", &[]),
            ("   ", &[]),
            ("foo baz", &["foo", "baz"]),
            ("   foo \nbar", &["foo", "bar"]),
            ("foo #bar", &["foo", "#bar"]),
            ("foo#bar", &["foo#bar"]),
            ("a # b", &["a", "#", "b"]),
            ("a#b #c", &["a#b", "#c"]),
            ("foo\"bar\"baz", &["foobarbaz"]),
            ("foo \"bar\"baz", &["foo", "barbaz"]),
            (
                "\"C:\\Program Files\\x.exe\"",
                &["C:\\Program Files\\x.exe"],
            ),
            ("'it''s'", &["its"]),
            ("a'b'c", &["abc"]),
            ("a\"b\"c", &["abc"]),
            ("$HOME", &["$HOME"]),
            ("~", &["~"]),
            ("*", &["*"]),
            ("a\tb\nc", &["a", "b", "c"]),
            ("gnome-terminal --", &["gnome-terminal", "--"]),
            (
                "env GDK_BACKEND=x11 foo %U",
                &["env", "GDK_BACKEND=x11", "foo", "%U"],
            ),
            ("a\\ b", &["a b"]),
            ("'a\\b'", &["a\\b"]),
            ("\"a\\b\"", &["a\\b"]),
            ("\"a\\\\b\"", &["a\\b"]),
            ("\\\\server\\share", &["\\servershare"]),
            ("foo\\\nbar", &["foo\nbar"]),
            ("\"\"", &[""]),
            ("''", &[""]),
        ];
        for (input, expected) in cases {
            let expected: Vec<String> = expected.iter().map(|item| item.to_string()).collect();
            assert_eq!(ok(input), Some(expected), "{input:?}");
        }
    }

    #[test]
    fn reports_python_value_errors() {
        assert_eq!(split("'unterminated"), Err(ShlexError::NoClosingQuotation));
        assert_eq!(split("\"unterminated"), Err(ShlexError::NoClosingQuotation));
        assert_eq!(split("'a\\'b'"), Err(ShlexError::NoClosingQuotation));
        assert_eq!(split("\\"), Err(ShlexError::NoEscapedCharacter));
        assert_eq!(split("foo\\"), Err(ShlexError::NoEscapedCharacter));
        assert_eq!(split("\"\\"), Err(ShlexError::NoEscapedCharacter));
    }

    #[test]
    fn matches_python_quote() {
        // Expectations produced by `shlex.quote` in Python 3.14.
        let cases: &[(&str, &str)] = &[
            ("", "''"),
            ("abc", "abc"),
            ("a_b-c.d/e:f,g@h%i+j=k", "a_b-c.d/e:f,g@h%i+j=k"),
            ("with space", "'with space'"),
            ("it's", "'it'\"'\"'s'"),
            ("$HOME", "'$HOME'"),
            ("~/x", "'~/x'"),
            ("a\nb", "'a\nb'"),
            ("æøå", "'æøå'"),
            ("''", "''\"'\"''\"'\"''"),
            ("a\"b", "'a\"b'"),
        ];
        for (input, expected) in cases {
            assert_eq!(quote(input), *expected, "{input:?}");
        }
    }
}

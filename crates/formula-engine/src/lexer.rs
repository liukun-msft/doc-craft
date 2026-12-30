use crate::value::FormulaError;

#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    Number(f64),
    String(String),
    Bool(bool),
    Error(FormulaError),
    Ident(String),
    QuotedSheet(String),
    Bang,
    Colon,
    Comma,
    LParen,
    RParen,
    Plus,
    Minus,
    Star,
    Slash,
    Caret,
    Amp,
    Percent,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Eof,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LexError {
    pub pos: usize,
    pub message: String,
}

pub fn tokenize(input: &str) -> Result<Vec<Token>, LexError> {
    let s = input.trim();
    let s = s.strip_prefix('=').unwrap_or(s);
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut tokens = Vec::new();

    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }

        match b {
            b'+' => {
                tokens.push(Token::Plus);
                i += 1;
            }
            b'-' => {
                tokens.push(Token::Minus);
                i += 1;
            }
            b'*' => {
                tokens.push(Token::Star);
                i += 1;
            }
            b'/' => {
                tokens.push(Token::Slash);
                i += 1;
            }
            b'^' => {
                tokens.push(Token::Caret);
                i += 1;
            }
            b'&' => {
                tokens.push(Token::Amp);
                i += 1;
            }
            b'%' => {
                tokens.push(Token::Percent);
                i += 1;
            }
            b'(' => {
                tokens.push(Token::LParen);
                i += 1;
            }
            b')' => {
                tokens.push(Token::RParen);
                i += 1;
            }
            b',' => {
                tokens.push(Token::Comma);
                i += 1;
            }
            b':' => {
                tokens.push(Token::Colon);
                i += 1;
            }
            b'!' => {
                tokens.push(Token::Bang);
                i += 1;
            }
            b'=' => {
                tokens.push(Token::Eq);
                i += 1;
            }
            b'<' => {
                if bytes.get(i + 1) == Some(&b'=') {
                    tokens.push(Token::Le);
                    i += 2;
                } else if bytes.get(i + 1) == Some(&b'>') {
                    tokens.push(Token::Ne);
                    i += 2;
                } else {
                    tokens.push(Token::Lt);
                    i += 1;
                }
            }
            b'>' => {
                if bytes.get(i + 1) == Some(&b'=') {
                    tokens.push(Token::Ge);
                    i += 2;
                } else {
                    tokens.push(Token::Gt);
                    i += 1;
                }
            }
            b'"' => {
                i += 1;
                let mut out = String::new();
                let mut closed = false;
                while i < bytes.len() {
                    if bytes[i] == b'"' {
                        if bytes.get(i + 1) == Some(&b'"') {
                            out.push('"');
                            i += 2;
                            continue;
                        }
                        i += 1;
                        closed = true;
                        break;
                    }
                    let ch = s[i..].chars().next().ok_or_else(|| LexError {
                        pos: i,
                        message: "unexpected end of string".into(),
                    })?;
                    out.push(ch);
                    i += ch.len_utf8();
                }
                if !closed {
                    return Err(LexError {
                        pos: i,
                        message: "unterminated string literal".into(),
                    });
                }
                tokens.push(Token::String(out));
            }
            b'\'' => {
                i += 1;
                let mut out = String::new();
                let mut closed = false;
                while i < bytes.len() {
                    if bytes[i] == b'\'' {
                        if bytes.get(i + 1) == Some(&b'\'') {
                            out.push('\'');
                            i += 2;
                            continue;
                        }
                        i += 1;
                        closed = true;
                        break;
                    }
                    let ch = s[i..].chars().next().ok_or_else(|| LexError {
                        pos: i,
                        message: "unexpected end of sheet name".into(),
                    })?;
                    out.push(ch);
                    i += ch.len_utf8();
                }
                if !closed {
                    return Err(LexError {
                        pos: i,
                        message: "unterminated quoted sheet name".into(),
                    });
                }
                tokens.push(Token::QuotedSheet(out));
            }
            b'#' => {
                let start = i;
                i += 1;
                while i < bytes.len() {
                    let c = bytes[i];
                    if c.is_ascii_alphanumeric() || c == b'/' || c == b'!' || c == b'?' {
                        i += 1;
                        if c == b'!' || c == b'?' {
                            break;
                        }
                    } else {
                        break;
                    }
                }
                let raw = &s[start..i];
                if let Some(err) = FormulaError::parse(raw) {
                    tokens.push(Token::Error(err));
                } else {
                    return Err(LexError {
                        pos: start,
                        message: format!("unknown error literal '{raw}'"),
                    });
                }
            }
            b'0'..=b'9' | b'.' => {
                let start = i;
                let mut has_dot = b == b'.';
                i += 1;
                while i < bytes.len() {
                    match bytes[i] {
                        b'0'..=b'9' => i += 1,
                        b'.' if !has_dot => {
                            has_dot = true;
                            i += 1;
                        }
                        b'e' | b'E' => {
                            let exp_pos = i;
                            i += 1;
                            if matches!(bytes.get(i), Some(b'+') | Some(b'-')) {
                                i += 1;
                            }
                            let dig_start = i;
                            while i < bytes.len() && bytes[i].is_ascii_digit() {
                                i += 1;
                            }
                            if i == dig_start {
                                i = exp_pos;
                            }
                            break;
                        }
                        _ => break,
                    }
                }
                let raw = &s[start..i];
                let num: f64 = raw.parse().map_err(|_| LexError {
                    pos: start,
                    message: format!("invalid number '{raw}'"),
                })?;
                tokens.push(Token::Number(num));
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' | b'$' => {
                let start = i;
                i += 1;
                while i < bytes.len() {
                    let c = bytes[i];
                    if c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c == b'.' {
                        i += 1;
                    } else {
                        break;
                    }
                }
                let raw = &s[start..i];
                // Only treat TRUE/FALSE as boolean literal when NOT followed by '(' or '!'
                let next_non_ws = bytes[i..]
                    .iter()
                    .copied()
                    .find(|c| !c.is_ascii_whitespace());
                if next_non_ws != Some(b'(') && next_non_ws != Some(b'!') {
                    if raw.eq_ignore_ascii_case("TRUE") {
                        tokens.push(Token::Bool(true));
                        continue;
                    }
                    if raw.eq_ignore_ascii_case("FALSE") {
                        tokens.push(Token::Bool(false));
                        continue;
                    }
                }
                tokens.push(Token::Ident(raw.to_string()));
            }
            _ => {
                return Err(LexError {
                    pos: i,
                    message: format!("unexpected character '{}'", b as char),
                });
            }
        }
    }

    tokens.push(Token::Eof);
    Ok(tokens)
}

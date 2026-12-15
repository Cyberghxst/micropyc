//! Lexer: turns source text into a flat list of tokens.
//!
//! The syntax is BDFD-style (like Bot Designer For Discord, BDJS and
//! aoi.js): everything is a `$function[field;field]` call. There are no
//! infix operators, so the token set is small: function names, brackets,
//! field separators, identifiers, numbers and comparison operators.
//! Every token carries the line it came from so parser errors can
//! point at the right place.

#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    /// `$pinMode`, `$while`, ... (stored without the `$`)
    Func(String),
    /// Pin names (RB0), variable names, `output` / `input` / `true` / `false`
    Ident(String),
    Number(u32),
    LBracket,  // [
    RBracket,  // ]
    Semicolon, // ; (field separator)
    EqEq,      // ==
    NotEq,     // !=
    Lt,        // <
    Gt,        // >
    LtEq,      // <=
    GtEq,      // >=
    Eof,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Spanned {
    pub token: Token,
    pub line: usize,
}

pub fn lex(source: &str) -> Result<Vec<Spanned>, String> {
    let chars: Vec<char> = source.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0usize;
    let mut line = 1usize;

    while i < chars.len() {
        let c = chars[i];
        match c {
            '\n' => {
                line += 1;
                i += 1;
            }
            c if c.is_whitespace() => {
                i += 1;
            }
            // Line comment: // until end of line.
            '/' if chars.get(i + 1) == Some(&'/') => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            '[' => {
                tokens.push(Spanned { token: Token::LBracket, line });
                i += 1;
            }
            ']' => {
                tokens.push(Spanned { token: Token::RBracket, line });
                i += 1;
            }
            ';' => {
                tokens.push(Spanned { token: Token::Semicolon, line });
                i += 1;
            }
            // $functionName
            '$' => {
                let start_line = line;
                i += 1;
                let start = i;
                while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                if start == i {
                    return Err(format!(
                        "line {start_line}: expected a function name after '$'"
                    ));
                }
                let name: String = chars[start..i].iter().collect();
                tokens.push(Spanned { token: Token::Func(name), line: start_line });
            }
            // Comparison operators. A lone '=' or '!' is a typo worth
            // calling out, since assignment is $set[...] in this syntax.
            '=' => {
                if chars.get(i + 1) == Some(&'=') {
                    tokens.push(Spanned { token: Token::EqEq, line });
                    i += 2;
                } else {
                    return Err(format!(
                        "line {line}: unexpected '=' (comparisons use '==', \
                         assignment is $set[name;value])"
                    ));
                }
            }
            '!' => {
                if chars.get(i + 1) == Some(&'=') {
                    tokens.push(Spanned { token: Token::NotEq, line });
                    i += 2;
                } else {
                    return Err(format!("line {line}: unexpected '!' (did you mean '!='?)"));
                }
            }
            '<' => {
                if chars.get(i + 1) == Some(&'=') {
                    tokens.push(Spanned { token: Token::LtEq, line });
                    i += 2;
                } else {
                    tokens.push(Spanned { token: Token::Lt, line });
                    i += 1;
                }
            }
            '>' => {
                if chars.get(i + 1) == Some(&'=') {
                    tokens.push(Spanned { token: Token::GtEq, line });
                    i += 2;
                } else {
                    tokens.push(Spanned { token: Token::Gt, line });
                    i += 1;
                }
            }
            // Numbers: decimal, 0x hex, 0b binary.
            c if c.is_ascii_digit() => {
                let start_line = line;
                let (value, consumed) = lex_number(&chars[i..])
                    .map_err(|err| format!("line {start_line}: {err}"))?;
                tokens.push(Spanned { token: Token::Number(value), line: start_line });
                i += consumed;
            }
            // Identifiers: pin names, variable names, keywords.
            c if c.is_alphabetic() || c == '_' => {
                let start = i;
                while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                let name: String = chars[start..i].iter().collect();
                tokens.push(Spanned { token: Token::Ident(name), line });
            }
            other => {
                return Err(format!("line {line}: unexpected character '{other}'"));
            }
        }
    }

    tokens.push(Spanned { token: Token::Eof, line });
    Ok(tokens)
}

/// Lex one number at the start of `chars`; returns value + chars used.
fn lex_number(chars: &[char]) -> Result<(u32, usize), String> {
    let (radix, digits_start) = if chars.len() > 2 && chars[0] == '0' && chars[1] == 'x' {
        (16, 2)
    } else if chars.len() > 2 && chars[0] == '0' && chars[1] == 'b' {
        (2, 2)
    } else {
        (10, 0)
    };
    let mut i = digits_start;
    let mut value: u32 = 0;
    while i < chars.len() {
        match chars[i].to_digit(radix) {
            Some(digit) => {
                value = value
                    .checked_mul(radix)
                    .and_then(|v| v.checked_add(digit))
                    .ok_or_else(|| "number is too large".to_string())?;
                i += 1;
            }
            None => break,
        }
    }
    if i == digits_start {
        return Err("expected digits after number prefix".to_string());
    }
    // A letter glued to a number (e.g. `12abc`) is almost surely a typo.
    if i < chars.len() && (chars[i].is_alphabetic() || chars[i] == '_') {
        return Err(format!("unexpected '{}' right after number", chars[i]));
    }
    Ok((value, i))
}

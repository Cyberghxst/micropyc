//! Python / MicroPython-style frontend: `from machine import Pin`,
//! `led.on()`, `time.sleep(0.5)`, indentation blocks — translated
//! into the shared AST (`crate::ast`) that codegen, the assembler
//! and the HEX writer consume.
//!
//! This is NOT MicroPython running on the PIC (a 16F877A has 368
//! bytes of RAM; no interpreter fits). It is a compiler that accepts
//! a MicroPython-shaped subset of Python and emits a .hex:
//!
//! ```python
//! from machine import Pin
//! import time
//!
//! led = Pin("RB0", Pin.OUT)
//! while True:
//!     led.on()
//!     time.sleep(0.5)
//!     led.off()
//!     time.sleep(0.5)
//! ```
//!
//! Pipeline inside this module: indentation-aware lexer -> recursive
//! descent parser (a small Python AST with line numbers) -> semantic
//! translation into `crate::ast::Program`. Errors use a
//! `line N: ...` shape.

use std::collections::{HashMap, HashSet};

use crate::ast::{
    AnalogPin, BinOp, CmpOp, Cond, Expr, Function, Pin, Port, Program, PwmChannel,
    PwmDuty, Stmt,
};

/// Parse Python-style source into the shared AST.
pub fn parse_python(source: &str) -> Result<Program, String> {
    let tokens = lex(source)?;
    let mut parser = Parser { tokens, pos: 0 };
    let stmts = parser.parse_program()?;
    translate(&stmts)
}

// ---------------------------------------------------------------------------
// Lexer
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Ident(String),
    Int(i64),
    Float(f64),
    Str(String),
    /// Operators and punctuation: `(`, `==`, `+=`, `//`, ...
    Op(&'static str),
    Newline,
    Indent,
    Dedent,
    Eof,
}

#[derive(Debug, Clone)]
struct Spanned {
    tok: Tok,
    line: usize,
}

fn err(line: usize, message: impl std::fmt::Display) -> String {
    format!("line {line}: {message}")
}

/// Indentation-aware lexer, modelled on Python's: logical lines get
/// NEWLINE tokens, deeper indentation after a `:` line becomes
/// INDENT, and dedents must land exactly on a previous level.
/// Blank lines and comment-only lines never affect indentation, and
/// lines inside brackets are continuations (no NEWLINE/INDENT).
fn lex(source: &str) -> Result<Vec<Spanned>, String> {
    let mut tokens: Vec<Spanned> = Vec::new();
    let mut indent_stack: Vec<usize> = vec![0];
    // The file must pick spaces or tabs for indentation, not both.
    let mut indent_style: Option<char> = None;
    // Open brackets with the line they opened on, for continuations
    // and for a useful "unclosed bracket" error.
    let mut brackets: Vec<(char, usize)> = Vec::new();
    let mut last_line = 1usize;

    for (index, raw_line) in source.lines().enumerate() {
        let line = index + 1;
        last_line = line;
        let raw = raw_line.strip_suffix('\r').unwrap_or(raw_line);

        if brackets.is_empty() {
            // Measure the indentation prefix of this logical line.
            let indent_len = raw
                .chars()
                .take_while(|c| *c == ' ' || *c == '\t')
                .map(char::len_utf8)
                .sum::<usize>();
            let (indent, rest) = raw.split_at(indent_len);
            if rest.is_empty() || rest.starts_with('#') {
                continue; // blank / comment-only: no indentation effect
            }
            let width = if indent.is_empty() {
                0
            } else {
                let style = indent.chars().next().unwrap();
                if indent.chars().any(|c| c != style) {
                    return Err(err(
                        line,
                        "indentation mixes tabs and spaces; use one or the other",
                    ));
                }
                match indent_style {
                    None => indent_style = Some(style),
                    Some(expected) if expected != style => {
                        return Err(err(
                            line,
                            "inconsistent indentation: this file already indents \
                             with the other character (tabs vs spaces)",
                        ));
                    }
                    _ => {}
                }
                // A tab counts as one level of 4 columns.
                if style == '\t' {
                    indent.len() * 4
                } else {
                    indent.len()
                }
            };
            let current = *indent_stack.last().unwrap();
            if width > current {
                indent_stack.push(width);
                tokens.push(Spanned { tok: Tok::Indent, line });
            } else if width < current {
                while *indent_stack.last().unwrap() > width {
                    indent_stack.pop();
                    tokens.push(Spanned { tok: Tok::Dedent, line });
                }
                if *indent_stack.last().unwrap() != width {
                    return Err(err(
                        line,
                        "unindent does not match any outer indentation level",
                    ));
                }
            }
            tokenize_line(rest, line, &mut brackets, &mut tokens)?;
        } else {
            // Continuation line inside brackets: indentation is free.
            tokenize_line(raw, line, &mut brackets, &mut tokens)?;
        }

        if brackets.is_empty() {
            tokens.push(Spanned { tok: Tok::Newline, line });
        }
    }

    if let Some((bracket, opened)) = brackets.last() {
        return Err(err(*opened, format!("unclosed '{bracket}'")));
    }
    while indent_stack.len() > 1 {
        indent_stack.pop();
        tokens.push(Spanned { tok: Tok::Dedent, line: last_line });
    }
    tokens.push(Spanned { tok: Tok::Eof, line: last_line });
    Ok(tokens)
}

/// Tokenize one physical line (comment stripped, strings honoured),
/// updating the bracket stack. Newline/indent tokens are the
/// caller's job.
fn tokenize_line(
    text: &str,
    line: usize,
    brackets: &mut Vec<(char, usize)>,
    tokens: &mut Vec<Spanned>,
) -> Result<(), String> {
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0usize;
    let push = |tokens: &mut Vec<Spanned>, tok: Tok| tokens.push(Spanned { tok, line });

    while i < chars.len() {
        let c = chars[i];
        match c {
            ' ' | '\t' => i += 1,
            '#' => break, // comment to end of line
            '$' => {
                return Err(err(
                    line,
                    "unexpected character '$': this compiler only \
                     accepts Python/MicroPython-style syntax",
                ));
            }
            '"' | '\'' => {
                let quote = c;
                i += 1;
                let mut value = String::new();
                loop {
                    match chars.get(i) {
                        None => return Err(err(line, "unterminated string")),
                        Some(&ch) if ch == quote => {
                            i += 1;
                            break;
                        }
                        Some('\\') => {
                            i += 1;
                            match chars.get(i) {
                                None => return Err(err(line, "unterminated string")),
                                Some('n') => value.push('\n'),
                                Some('t') => value.push('\t'),
                                Some('r') => value.push('\r'),
                                Some(&other) => value.push(other),
                            }
                            i += 1;
                        }
                        Some(&ch) => {
                            value.push(ch);
                            i += 1;
                        }
                    }
                }
                push(tokens, Tok::Str(value));
            }
            '0'..='9' => {
                let (tok, next) = lex_number(&chars, i, line)?;
                push(tokens, tok);
                i = next;
            }
            '.' if chars.get(i + 1).is_some_and(|d| d.is_ascii_digit()) => {
                let (tok, next) = lex_number(&chars, i, line)?;
                push(tokens, tok);
                i = next;
            }
            _ if c.is_ascii_alphabetic() || c == '_' => {
                let start = i;
                while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                push(tokens, Tok::Ident(chars[start..i].iter().collect()));
            }
            '(' | '[' | '{' => {
                brackets.push((c, line));
                push(tokens, Tok::Op(match c {
                    '(' => "(",
                    '[' => "[",
                    _ => "{",
                }));
                i += 1;
            }
            ')' | ']' | '}' => {
                let expected = match c {
                    ')' => '(',
                    ']' => '[',
                    _ => '{',
                };
                match brackets.pop() {
                    Some((open, _)) if open == expected => {}
                    _ => return Err(err(line, format!("unmatched '{c}'"))),
                }
                push(tokens, Tok::Op(match c {
                    ')' => ")",
                    ']' => "]",
                    _ => "}",
                }));
                i += 1;
            }
            _ => {
                // Two-character operators first, then single ones.
                let two: String = chars[i..].iter().take(2).collect();
                let op = match two.as_str() {
                    "==" => Some("=="),
                    "!=" => Some("!="),
                    "<=" => Some("<="),
                    ">=" => Some(">="),
                    "//" => Some("//"),
                    "+=" => Some("+="),
                    "-=" => Some("-="),
                    "*=" => Some("*="),
                    "/=" => Some("/="),
                    "%=" => Some("%="),
                    "**" => Some("**"),
                    _ => None,
                };
                if let Some(op) = op {
                    push(tokens, Tok::Op(op));
                    i += 2;
                    continue;
                }
                let single = match c {
                    '+' => "+",
                    '-' => "-",
                    '*' => "*",
                    '/' => "/",
                    '%' => "%",
                    ',' => ",",
                    ':' => ":",
                    '.' => ".",
                    '=' => "=",
                    '<' => "<",
                    '>' => ">",
                    ';' => ";",
                    _ => {
                        return Err(err(line, format!("unexpected character '{c}'")));
                    }
                };
                push(tokens, Tok::Op(single));
                i += 1;
            }
        }
    }
    Ok(())
}

/// Lex an integer (decimal, 0x, 0b, 0o, `_` separators) or a float
/// (`0.5`, `.5`, `1e3`). Floats are only meaningful in time.sleep().
fn lex_number(chars: &[char], start: usize, line: usize) -> Result<(Tok, usize), String> {
    let mut i = start;
    if chars[i] == '0' && matches!(chars.get(i + 1), Some('x' | 'X' | 'b' | 'B' | 'o' | 'O')) {
        let radix = match chars[i + 1] {
            'x' | 'X' => 16,
            'b' | 'B' => 2,
            _ => 8,
        };
        i += 2;
        let digits_start = i;
        while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
            i += 1;
        }
        let text: String = chars[digits_start..i]
            .iter()
            .filter(|c| **c != '_')
            .collect();
        let value = i64::from_str_radix(&text, radix)
            .map_err(|_| err(line, format!("invalid number literal '{text}'")))?;
        return Ok((Tok::Int(value), i));
    }

    let mut is_float = false;
    while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '_') {
        i += 1;
    }
    if chars.get(i) == Some(&'.')
        && chars.get(i + 1).is_some_and(|d| d.is_ascii_digit())
    {
        is_float = true;
        i += 1;
        while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '_') {
            i += 1;
        }
    }
    if matches!(chars.get(i), Some('e' | 'E')) {
        let mut j = i + 1;
        if matches!(chars.get(j), Some('+' | '-')) {
            j += 1;
        }
        if chars.get(j).is_some_and(|d| d.is_ascii_digit()) {
            is_float = true;
            i = j;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
        }
    }
    let text: String = chars[start..i].iter().filter(|c| **c != '_').collect();
    if is_float {
        let value: f64 = text
            .parse()
            .map_err(|_| err(line, format!("invalid number literal '{text}'")))?;
        Ok((Tok::Float(value), i))
    } else {
        let value: i64 = text
            .parse()
            .map_err(|_| err(line, format!("number literal '{text}' is too large")))?;
        Ok((Tok::Int(value), i))
    }
}

// ---------------------------------------------------------------------------
// Parser: tokens -> a small Python AST (every node carries its line)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
enum PyBinOp {
    Add,
    Sub,
    Mul,
    Div,
    FloorDiv,
    Mod,
}

#[derive(Debug, Clone)]
struct PyExpr {
    kind: PyExprKind,
    line: usize,
}

#[derive(Debug, Clone)]
enum PyExprKind {
    Int(i64),
    Float(f64),
    Bool(bool),
    NoneLit,
    Str(String),
    Name(String),
    Bin(Box<PyExpr>, PyBinOp, Box<PyExpr>),
    Neg(Box<PyExpr>),
    Not(Box<PyExpr>),
    Compare(Box<PyExpr>, CmpOp, Box<PyExpr>),
    BoolOp(&'static str, Box<PyExpr>, Box<PyExpr>),
    Call {
        func: Box<PyExpr>,
        args: Vec<PyExpr>,
        /// `name=value` arguments. Only the PWM constructor accepts
        /// them (`freq=`, `duty_u16=`, `duty_u8=`); everywhere else
        /// translation rejects them with a clear error.
        kwargs: Vec<(String, PyExpr)>,
    },
    Attr(Box<PyExpr>, String),
}

#[derive(Debug, Clone)]
struct PyStmt {
    kind: PyStmtKind,
    line: usize,
}

#[derive(Debug, Clone)]
enum PyImport {
    /// `import time` / `import time, machine`
    Modules(Vec<String>),
    /// `from machine import Pin`
    Names { module: String, names: Vec<String> },
}

#[derive(Debug, Clone)]
enum PyStmtKind {
    Import(PyImport),
    Assign { name: String, expr: PyExpr },
    AugAssign { name: String, op: PyBinOp, expr: PyExpr },
    ExprStmt(PyExpr),
    If { branches: Vec<(PyExpr, Vec<PyStmt>)>, els: Vec<PyStmt> },
    While { cond: PyExpr, body: Vec<PyStmt> },
    For { var: String, iter: PyExpr, body: Vec<PyStmt> },
    Def { name: String, params: Vec<String>, body: Vec<PyStmt> },
    Return(Option<PyExpr>),
    Pass,
    Break,
    Continue,
}

const KEYWORDS: &[&str] = &[
    "if", "elif", "else", "while", "for", "in", "def", "return", "import",
    "from", "pass", "break", "continue", "not", "and", "or", "class", "try",
    "except", "finally", "with", "as", "global", "nonlocal", "del", "assert",
    "raise", "yield", "lambda", "async", "await", "is", "True", "False", "None",
];

struct Parser {
    tokens: Vec<Spanned>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> &Tok {
        &self.tokens[self.pos.min(self.tokens.len() - 1)].tok
    }

    fn peek2(&self) -> &Tok {
        &self.tokens[(self.pos + 1).min(self.tokens.len() - 1)].tok
    }

    fn line(&self) -> usize {
        self.tokens[self.pos.min(self.tokens.len() - 1)].line
    }

    fn bump(&mut self) -> Spanned {
        let spanned = self.tokens[self.pos.min(self.tokens.len() - 1)].clone();
        if self.pos < self.tokens.len() - 1 {
            self.pos += 1;
        }
        spanned
    }

    fn describe(tok: &Tok) -> String {
        match tok {
            Tok::Ident(name) => format!("'{name}'"),
            Tok::Int(value) => format!("number {value}"),
            Tok::Float(value) => format!("number {value}"),
            Tok::Str(_) => "a string".to_string(),
            Tok::Op(op) => format!("'{op}'"),
            Tok::Newline => "end of line".to_string(),
            Tok::Indent => "an indented block".to_string(),
            Tok::Dedent => "a dedent".to_string(),
            Tok::Eof => "end of file".to_string(),
        }
    }

    fn accept_op(&mut self, op: &'static str) -> bool {
        if self.peek() == &Tok::Op(op) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn expect_op(&mut self, op: &'static str) -> Result<(), String> {
        if self.accept_op(op) {
            Ok(())
        } else {
            Err(err(
                self.line(),
                format!("expected '{op}', found {}", Self::describe(self.peek())),
            ))
        }
    }

    fn accept_keyword(&mut self, word: &str) -> bool {
        if self.peek() == &Tok::Ident(word.to_string()) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn expect_keyword(&mut self, word: &str) -> Result<(), String> {
        if self.accept_keyword(word) {
            Ok(())
        } else {
            Err(err(
                self.line(),
                format!("expected '{word}', found {}", Self::describe(self.peek())),
            ))
        }
    }

    fn expect_name(&mut self, what: &str) -> Result<String, String> {
        match self.peek().clone() {
            Tok::Ident(name) if !KEYWORDS.contains(&name.as_str()) => {
                self.bump();
                Ok(name)
            }
            other => Err(err(
                self.line(),
                format!("expected {what}, found {}", Self::describe(&other)),
            )),
        }
    }

    fn expect_newline(&mut self) -> Result<(), String> {
        match self.peek() {
            Tok::Newline => {
                self.bump();
                Ok(())
            }
            Tok::Eof => Ok(()),
            other => Err(err(
                self.line(),
                format!(
                    "expected end of line, found {}",
                    Self::describe(other)
                ),
            )),
        }
    }

    fn parse_program(&mut self) -> Result<Vec<PyStmt>, String> {
        let mut stmts = Vec::new();
        while self.peek() != &Tok::Eof {
            if self.peek() == &Tok::Indent {
                return Err(err(
                    self.line(),
                    "unexpected indent (this block does not follow a ':' line)",
                ));
            }
            stmts.extend(self.parse_stmt()?);
        }
        Ok(stmts)
    }

    /// Statements of an indented block, up to its DEDENT.
    fn parse_block(&mut self) -> Result<Vec<PyStmt>, String> {
        let mut stmts = Vec::new();
        while !matches!(self.peek(), Tok::Dedent | Tok::Eof) {
            stmts.extend(self.parse_stmt()?);
        }
        Ok(stmts)
    }

    /// The suite after a `:` — either an indented block on the next
    /// lines, or simple statements on the same line (`if x: led.on()`).
    fn parse_suite(&mut self, header_line: usize) -> Result<Vec<PyStmt>, String> {
        if self.peek() == &Tok::Newline {
            self.bump();
            if self.peek() != &Tok::Indent {
                return Err(err(
                    header_line,
                    "expected an indented block after ':'",
                ));
            }
            self.bump(); // INDENT
            let body = self.parse_block()?;
            if self.peek() == &Tok::Dedent {
                self.bump();
            }
            Ok(body)
        } else {
            let mut stmts = self.parse_simple_stmt()?;
            while self.accept_op(";") {
                if self.peek() == &Tok::Newline {
                    break;
                }
                stmts.extend(self.parse_simple_stmt()?);
            }
            self.expect_newline()?;
            Ok(stmts)
        }
    }

    /// One statement; `;`-separated simple statements expand to many.
    fn parse_stmt(&mut self) -> Result<Vec<PyStmt>, String> {
        let line = self.line();
        if let Tok::Ident(word) = self.peek().clone() {
            match word.as_str() {
                "if" => return Ok(vec![self.parse_if()?]),
                "while" => return Ok(vec![self.parse_while()?]),
                "for" => return Ok(vec![self.parse_for()?]),
                "def" => return Ok(vec![self.parse_def()?]),
                "elif" | "else" => {
                    return Err(err(line, format!("'{word}' without a matching 'if'")));
                }
                "class" | "try" | "with" | "global" | "nonlocal" | "del"
                | "assert" | "raise" | "async" => {
                    return Err(err(
                        line,
                        format!("'{word}' is not supported in this Python subset"),
                    ));
                }
                _ => {}
            }
        }
        let mut stmts = self.parse_simple_stmt()?;
        while self.accept_op(";") {
            if self.peek() == &Tok::Newline {
                break;
            }
            stmts.extend(self.parse_simple_stmt()?);
        }
        self.expect_newline()?;
        Ok(stmts)
    }

    fn parse_if(&mut self) -> Result<PyStmt, String> {
        let line = self.line();
        self.bump(); // if
        let cond = self.parse_expr()?;
        self.expect_op(":")?;
        let body = self.parse_suite(line)?;
        let mut branches = vec![(cond, body)];
        let mut els = Vec::new();
        loop {
            if self.peek() == &Tok::Ident("elif".to_string()) {
                let elif_line = self.line();
                self.bump();
                let cond = self.parse_expr()?;
                self.expect_op(":")?;
                let body = self.parse_suite(elif_line)?;
                branches.push((cond, body));
            } else if self.peek() == &Tok::Ident("else".to_string()) {
                let else_line = self.line();
                self.bump();
                self.expect_op(":")?;
                els = self.parse_suite(else_line)?;
                break;
            } else {
                break;
            }
        }
        Ok(PyStmt { kind: PyStmtKind::If { branches, els }, line })
    }

    fn parse_while(&mut self) -> Result<PyStmt, String> {
        let line = self.line();
        self.bump(); // while
        let cond = self.parse_expr()?;
        self.expect_op(":")?;
        let body = self.parse_suite(line)?;
        if self.peek() == &Tok::Ident("else".to_string()) {
            return Err(err(line, "'while ... else' is not supported"));
        }
        Ok(PyStmt { kind: PyStmtKind::While { cond, body }, line })
    }

    fn parse_for(&mut self) -> Result<PyStmt, String> {
        let line = self.line();
        self.bump(); // for
        let var = self.expect_name("a loop variable")?;
        self.expect_keyword("in")?;
        let iter = self.parse_expr()?;
        self.expect_op(":")?;
        let body = self.parse_suite(line)?;
        if self.peek() == &Tok::Ident("else".to_string()) {
            return Err(err(line, "'for ... else' is not supported"));
        }
        Ok(PyStmt { kind: PyStmtKind::For { var, iter, body }, line })
    }

    fn parse_def(&mut self) -> Result<PyStmt, String> {
        let line = self.line();
        self.bump(); // def
        let name = self.expect_name("a function name")?;
        self.expect_op("(")?;
        let mut params = Vec::new();
        if self.peek() != &Tok::Op(")") {
            loop {
                if self.peek() == &Tok::Op("*") {
                    return Err(err(line, "*args/**kwargs are not supported"));
                }
                let param = self.expect_name("a parameter name")?;
                if self.peek() == &Tok::Op("=") {
                    return Err(err(
                        line,
                        "default parameter values are not supported",
                    ));
                }
                if params.contains(&param) {
                    return Err(err(
                        line,
                        format!("duplicate parameter '{param}' in function '{name}'"),
                    ));
                }
                params.push(param);
                if !self.accept_op(",") {
                    break;
                }
                if self.peek() == &Tok::Op(")") {
                    break; // trailing comma
                }
            }
        }
        self.expect_op(")")?;
        self.expect_op(":")?;
        let body = self.parse_suite(line)?;
        Ok(PyStmt { kind: PyStmtKind::Def { name, params, body }, line })
    }

    /// Simple statements: import, return, pass, break, continue,
    /// assignment, augmented assignment, or an expression statement.
    /// The trailing newline is the caller's job.
    fn parse_simple_stmt(&mut self) -> Result<Vec<PyStmt>, String> {
        let line = self.line();
        if let Tok::Ident(word) = self.peek().clone() {
            match word.as_str() {
                "import" | "from" => return Ok(vec![self.parse_import()?]),
                "return" => {
                    self.bump();
                    let expr = match self.peek() {
                        Tok::Newline | Tok::Eof => None,
                        Tok::Op(";") => None,
                        _ => Some(self.parse_expr()?),
                    };
                    if self.peek() == &Tok::Op(",") {
                        return Err(err(
                            line,
                            "returning several values (tuples) is not supported",
                        ));
                    }
                    return Ok(vec![PyStmt { kind: PyStmtKind::Return(expr), line }]);
                }
                "pass" => {
                    self.bump();
                    return Ok(vec![PyStmt { kind: PyStmtKind::Pass, line }]);
                }
                "break" => {
                    self.bump();
                    return Ok(vec![PyStmt { kind: PyStmtKind::Break, line }]);
                }
                "continue" => {
                    self.bump();
                    return Ok(vec![PyStmt { kind: PyStmtKind::Continue, line }]);
                }
                "if" | "while" | "for" | "def" => {
                    return Err(err(
                        line,
                        format!(
                            "'{word}' cannot go on the same line after ':'; \
                             indent it on the next line"
                        ),
                    ));
                }
                _ => {}
            }
        }

        let lhs = self.parse_expr()?;
        // Assignment / augmented assignment to a plain name.
        let aug_op = match self.peek() {
            Tok::Op("+=") => Some(PyBinOp::Add),
            Tok::Op("-=") => Some(PyBinOp::Sub),
            Tok::Op("*=") => Some(PyBinOp::Mul),
            Tok::Op("/=") => Some(PyBinOp::Div),
            Tok::Op("%=") => Some(PyBinOp::Mod),
            _ => None,
        };
        if self.peek() == &Tok::Op("=") || aug_op.is_some() {
            let is_assign = self.peek() == &Tok::Op("=");
            self.bump();
            let name = match lhs.kind {
                PyExprKind::Name(name) => name,
                PyExprKind::Attr(_, attr) => {
                    return Err(err(
                        line,
                        format!("cannot assign to attribute '{attr}'"),
                    ));
                }
                _ => {
                    return Err(err(line, "invalid assignment target"));
                }
            };
            let expr = self.parse_expr()?;
            if self.peek() == &Tok::Op(",") {
                return Err(err(
                    line,
                    "tuple assignment/unpacking is not supported",
                ));
            }
            let kind = if is_assign {
                PyStmtKind::Assign { name, expr }
            } else {
                PyStmtKind::AugAssign { name, op: aug_op.unwrap(), expr }
            };
            return Ok(vec![PyStmt { kind, line }]);
        }
        if self.peek() == &Tok::Op(",") {
            return Err(err(line, "tuples are not supported"));
        }
        Ok(vec![PyStmt { kind: PyStmtKind::ExprStmt(lhs), line }])
    }

    fn parse_import(&mut self) -> Result<PyStmt, String> {
        let line = self.line();
        if self.accept_keyword("import") {
            let mut modules = Vec::new();
            loop {
                modules.push(self.expect_name("a module name")?);
                if self.peek() == &Tok::Ident("as".to_string()) {
                    return Err(err(line, "import aliases ('as') are not supported"));
                }
                if self.peek() == &Tok::Op(".") {
                    return Err(err(line, "dotted imports are not supported"));
                }
                if !self.accept_op(",") {
                    break;
                }
            }
            return Ok(PyStmt {
                kind: PyStmtKind::Import(PyImport::Modules(modules)),
                line,
            });
        }
        self.expect_keyword("from")?;
        let module = self.expect_name("a module name")?;
        self.expect_keyword("import")?;
        let mut names = Vec::new();
        loop {
            if self.peek() == &Tok::Op("*") {
                return Err(err(line, "'import *' is not supported"));
            }
            names.push(self.expect_name("an imported name")?);
            if self.peek() == &Tok::Ident("as".to_string()) {
                return Err(err(line, "import aliases ('as') are not supported"));
            }
            if !self.accept_op(",") {
                break;
            }
        }
        Ok(PyStmt {
            kind: PyStmtKind::Import(PyImport::Names { module, names }),
            line,
        })
    }

    // -- expressions, loosest binding first -------------------------------

    fn parse_expr(&mut self) -> Result<PyExpr, String> {
        self.parse_or()
    }

    fn parse_or(&mut self) -> Result<PyExpr, String> {
        let mut left = self.parse_and()?;
        while self.peek() == &Tok::Ident("or".to_string()) {
            let line = self.line();
            self.bump();
            let right = self.parse_and()?;
            left = PyExpr {
                kind: PyExprKind::BoolOp("or", Box::new(left), Box::new(right)),
                line,
            };
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<PyExpr, String> {
        let mut left = self.parse_not()?;
        while self.peek() == &Tok::Ident("and".to_string()) {
            let line = self.line();
            self.bump();
            let right = self.parse_not()?;
            left = PyExpr {
                kind: PyExprKind::BoolOp("and", Box::new(left), Box::new(right)),
                line,
            };
        }
        Ok(left)
    }

    fn parse_not(&mut self) -> Result<PyExpr, String> {
        if self.peek() == &Tok::Ident("not".to_string()) {
            let line = self.line();
            self.bump();
            let inner = self.parse_not()?;
            return Ok(PyExpr { kind: PyExprKind::Not(Box::new(inner)), line });
        }
        self.parse_comparison()
    }

    fn parse_comparison(&mut self) -> Result<PyExpr, String> {
        let left = self.parse_arith()?;
        let op = match self.peek() {
            Tok::Op("==") => Some(CmpOp::Eq),
            Tok::Op("!=") => Some(CmpOp::Ne),
            Tok::Op("<") => Some(CmpOp::Lt),
            Tok::Op(">") => Some(CmpOp::Gt),
            Tok::Op("<=") => Some(CmpOp::Le),
            Tok::Op(">=") => Some(CmpOp::Ge),
            Tok::Ident(word) if word == "in" || word == "is" => {
                return Err(err(
                    self.line(),
                    format!("'{word}' comparisons are not supported"),
                ));
            }
            _ => None,
        };
        let Some(op) = op else { return Ok(left) };
        let line = self.line();
        self.bump();
        let right = self.parse_arith()?;
        if matches!(
            self.peek(),
            Tok::Op("==" | "!=" | "<" | ">" | "<=" | ">=")
        ) {
            return Err(err(
                self.line(),
                "chained comparisons (a < b < c) are not supported; split them",
            ));
        }
        Ok(PyExpr {
            kind: PyExprKind::Compare(Box::new(left), op, Box::new(right)),
            line,
        })
    }

    fn parse_arith(&mut self) -> Result<PyExpr, String> {
        let mut left = self.parse_term()?;
        loop {
            let op = match self.peek() {
                Tok::Op("+") => PyBinOp::Add,
                Tok::Op("-") => PyBinOp::Sub,
                _ => break,
            };
            let line = self.line();
            self.bump();
            let right = self.parse_term()?;
            left = PyExpr {
                kind: PyExprKind::Bin(Box::new(left), op, Box::new(right)),
                line,
            };
        }
        Ok(left)
    }

    fn parse_term(&mut self) -> Result<PyExpr, String> {
        let mut left = self.parse_factor()?;
        loop {
            let op = match self.peek() {
                Tok::Op("*") => PyBinOp::Mul,
                Tok::Op("/") => PyBinOp::Div,
                Tok::Op("//") => PyBinOp::FloorDiv,
                Tok::Op("%") => PyBinOp::Mod,
                Tok::Op("**") => {
                    return Err(err(self.line(), "'**' (power) is not supported"));
                }
                _ => break,
            };
            let line = self.line();
            self.bump();
            let right = self.parse_factor()?;
            left = PyExpr {
                kind: PyExprKind::Bin(Box::new(left), op, Box::new(right)),
                line,
            };
        }
        Ok(left)
    }

    fn parse_factor(&mut self) -> Result<PyExpr, String> {
        let line = self.line();
        if self.accept_op("-") {
            let inner = self.parse_factor()?;
            return Ok(PyExpr { kind: PyExprKind::Neg(Box::new(inner)), line });
        }
        if self.accept_op("+") {
            return self.parse_factor();
        }
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> Result<PyExpr, String> {
        let mut expr = self.parse_atom()?;
        loop {
            if self.peek() == &Tok::Op(".") {
                let line = self.line();
                self.bump();
                let attr = match self.peek().clone() {
                    Tok::Ident(name) => {
                        self.bump();
                        name
                    }
                    other => {
                        return Err(err(
                            line,
                            format!(
                                "expected an attribute name after '.', found {}",
                                Self::describe(&other)
                            ),
                        ));
                    }
                };
                expr = PyExpr {
                    kind: PyExprKind::Attr(Box::new(expr), attr),
                    line,
                };
            } else if self.peek() == &Tok::Op("(") {
                let line = self.line();
                self.bump();
                let mut args = Vec::new();
                let mut kwargs: Vec<(String, PyExpr)> = Vec::new();
                if self.peek() != &Tok::Op(")") {
                    loop {
                        if self.peek() == &Tok::Op("*") {
                            return Err(err(line, "*args in calls are not supported"));
                        }
                        // Keyword argument: name = value. Parsed
                        // generically; translation only accepts
                        // them on the PWM constructor.
                        if let Tok::Ident(name) = self.peek().clone() {
                            if self.peek2() == &Tok::Op("=") {
                                if KEYWORDS.contains(&name.as_str()) {
                                    return Err(err(
                                        line,
                                        format!("'{name}' is a keyword and cannot be a keyword argument"),
                                    ));
                                }
                                self.bump(); // name
                                self.bump(); // =
                                if kwargs.iter().any(|(seen, _)| seen == &name) {
                                    return Err(err(
                                        line,
                                        format!("keyword argument '{name}' given twice"),
                                    ));
                                }
                                let value = self.parse_expr()?;
                                kwargs.push((name, value));
                                if !self.accept_op(",") {
                                    break;
                                }
                                if self.peek() == &Tok::Op(")") {
                                    break; // trailing comma
                                }
                                continue;
                            }
                        }
                        if !kwargs.is_empty() {
                            return Err(err(
                                line,
                                "positional argument after a keyword argument",
                            ));
                        }
                        args.push(self.parse_expr()?);
                        if !self.accept_op(",") {
                            break;
                        }
                        if self.peek() == &Tok::Op(")") {
                            break; // trailing comma
                        }
                    }
                }
                self.expect_op(")")?;
                expr = PyExpr {
                    kind: PyExprKind::Call { func: Box::new(expr), args, kwargs },
                    line,
                };
            } else {
                break;
            }
        }
        Ok(expr)
    }

    fn parse_atom(&mut self) -> Result<PyExpr, String> {
        let spanned = self.bump();
        let line = spanned.line;
        let kind = match spanned.tok {
            Tok::Int(value) => PyExprKind::Int(value),
            Tok::Float(value) => PyExprKind::Float(value),
            Tok::Str(value) => PyExprKind::Str(value),
            Tok::Ident(name) => match name.as_str() {
                "True" => PyExprKind::Bool(true),
                "False" => PyExprKind::Bool(false),
                "None" => PyExprKind::NoneLit,
                "lambda" => {
                    return Err(err(line, "'lambda' is not supported"));
                }
                _ if KEYWORDS.contains(&name.as_str()) => {
                    return Err(err(line, format!("unexpected keyword '{name}'")));
                }
                _ => PyExprKind::Name(name),
            },
            Tok::Op("(") => {
                let inner = self.parse_expr()?;
                if self.peek() == &Tok::Op(",") {
                    return Err(err(line, "tuples are not supported"));
                }
                self.expect_op(")")?;
                return Ok(inner);
            }
            Tok::Op("[") => {
                return Err(err(
                    line,
                    "lists are not supported (variables are single u8 values)",
                ));
            }
            Tok::Op("{") => {
                return Err(err(line, "dicts/sets are not supported"));
            }
            other => {
                return Err(err(
                    line,
                    format!(
                        "expected an expression, found {}",
                        Self::describe(&other)
                    ),
                ));
            }
        };
        Ok(PyExpr { kind, line })
    }
}

// ---------------------------------------------------------------------------
// Semantic translation: Python AST -> shared AST
// ---------------------------------------------------------------------------

/// Names the frontend reserves for built-ins; user code cannot
/// declare variables or functions with them.
const RESERVED: &[&str] = &[
    "Pin", "ADC", "PWM", "machine", "time", "print", "range", "sleep", "sleep_ms",
    "sleep_us",
];

/// Longest literal sleep accepted, in milliseconds. The backend
/// splits a delay into 255 ms chunks, one CALL each, so an hour-long
/// literal would blow the 2048-word page; a loop is the honest way.
const MAX_LITERAL_SLEEP_MS: u32 = 60_000;

/// Hidden loop counter for `time.sleep_ms(variable)`. User names
/// starting with `__py_` are rejected, so it can never collide.
const SLEEP_COUNTER: &str = "__py_sleep_i";

#[derive(Debug, Clone, Default)]
struct Imports {
    pin: bool,     // from machine import Pin
    adc: bool,     // from machine import ADC
    pwm: bool,     // from machine import PWM
    machine: bool, // import machine
    time: bool,    // import time
    sleep: bool,   // from time import sleep
    sleep_ms: bool,
    sleep_us: bool,
}

impl Imports {
    fn apply(&mut self, import: &PyImport, line: usize) -> Result<(), String> {
        match import {
            PyImport::Modules(modules) => {
                for module in modules {
                    match module.as_str() {
                        "machine" => self.machine = true,
                        "time" => self.time = true,
                        other => {
                            return Err(err(
                                line,
                                format!(
                                    "module '{other}' is not available; only \
                                     'machine' (Pin, ADC, PWM) and 'time' (sleep) exist here"
                                ),
                            ));
                        }
                    }
                }
            }
            PyImport::Names { module, names } => match module.as_str() {
                "machine" => {
                    for name in names {
                        match name.as_str() {
                            "Pin" => self.pin = true,
                            "ADC" => self.adc = true,
                            "PWM" => self.pwm = true,
                            _ => {
                                return Err(err(
                                    line,
                                    format!(
                                        "'machine' only provides Pin, ADC and PWM \
                                         here, not '{name}'"
                                    ),
                                ));
                            }
                        }
                    }
                }
                "time" => {
                    for name in names {
                        match name.as_str() {
                            "sleep" => self.sleep = true,
                            "sleep_ms" => self.sleep_ms = true,
                            "sleep_us" => self.sleep_us = true,
                            other => {
                                return Err(err(
                                    line,
                                    format!(
                                        "'time' only provides sleep, sleep_ms \
                                         and sleep_us here, not '{other}'"
                                    ),
                                ));
                            }
                        }
                    }
                }
                other => {
                    return Err(err(
                        line,
                        format!(
                            "module '{other}' is not available; only 'machine' \
                             (Pin, ADC, PWM) and 'time' (sleep) exist here"
                        ),
                    ));
                }
            },
        }
        Ok(())
    }
}

/// Where a block is being translated, for name resolution. Scope is
/// flat: variables are global u8 slots, only
/// function parameters are private.
struct Scope {
    in_function: bool,
    params: HashSet<String>,
    /// Names readable right now (assigned earlier, parameters,
    /// top-level globals inside a function, loop counters).
    available: HashSet<String>,
    /// Loop counters of enclosing `for`s (reusing one is an error).
    active_for: Vec<String>,
    /// Enclosing `while`/`for` loops in this body. `break` and
    /// `continue` need at least one; a `def` body gets a fresh
    /// scope with 0, so they can never reach the caller's loop.
    loop_depth: usize,
}

/// The shared Timer2 configuration behind every PWM channel:
/// both CCP modules run off Timer2, so a program has exactly one
/// PWM frequency. Computed from the first `freq=` seen; a second
/// channel must ask for the same frequency.
#[derive(Debug, Clone, Copy)]
struct PwmConfig {
    freq_requested: u32,
    prescaler: u16,
    pr2: u8,
    /// Real frequency in milli-Hz: 1e9 / ((PR2 + 1) * prescaler)
    /// at a 4 MHz crystal.
    freq_actual_millihz: u32,
}

impl PwmConfig {
    /// Period length in Timer2 counts, PR2 + 1 (4..=256).
    fn period_counts(&self) -> u16 {
        self.pr2 as u16 + 1
    }

    /// Full-scale 10-bit duty: 4 * period counts = always on.
    fn duty_steps(&self) -> u16 {
        4 * self.period_counts()
    }
}

/// One named PWM object: its channel plus the shared config
/// (copied, so methods know the period without a lookup).
#[derive(Debug, Clone, Copy)]
struct PwmInfo {
    channel: PwmChannel,
    config: PwmConfig,
}

struct Translator {
    functions: HashMap<String, Vec<String>>, // name -> params
    pins: HashMap<String, (Pin, bool)>,      // name -> (pin, is_output)
    adcs: HashMap<String, AnalogPin>,        // name -> analog pin
    pwms: HashMap<String, PwmInfo>,          // name -> PWM object
    /// Every distinct analog channel the program reads, in first-
    /// use order. Drives the one-time ADC setup (PCFG + TRIS)
    /// inserted at the start of main after translation.
    adc_channels: Vec<AnalogPin>,
    /// Every distinct PWM channel the program drives, in first-use
    /// order, plus the shared Timer2 config. Drives the one-time
    /// PWM setup inserted at the start of main.
    pwm_channels: Vec<PwmChannel>,
    pwm_config: Option<PwmConfig>,
    /// Variables whose slot exists already (a Let was emitted, or a
    /// `for` auto-declared the counter).
    declared: HashSet<String>,
    imports: Imports,
}

fn check_user_name(name: &str, line: usize) -> Result<(), String> {
    if RESERVED.contains(&name) {
        return Err(err(
            line,
            format!("'{name}' is a built-in name and cannot be redefined"),
        ));
    }
    if name.starts_with("__py_") {
        return Err(err(
            line,
            format!("names starting with '__py_' are reserved ('{name}')"),
        ));
    }
    Ok(())
}

/// Constant-fold a pure literal expression, Python-exact (i64).
/// Returns None for anything that reads a variable/pin or calls.
fn const_eval(expr: &PyExpr) -> Option<i64> {
    match &expr.kind {
        PyExprKind::Int(value) => Some(*value),
        PyExprKind::Bool(value) => Some(*value as i64),
        PyExprKind::Neg(inner) => const_eval(inner).map(|v| -v),
        PyExprKind::Not(inner) => const_eval(inner).map(|v| (v == 0) as i64),
        PyExprKind::Bin(left, op, right) => {
            let (a, b) = (const_eval(left)?, const_eval(right)?);
            match op {
                PyBinOp::Add => Some(a + b),
                PyBinOp::Sub => Some(a - b),
                PyBinOp::Mul => Some(a * b),
                PyBinOp::Div | PyBinOp::FloorDiv => {
                    if b == 0 { None } else { Some(a.div_euclid(b)) }
                }
                PyBinOp::Mod => {
                    if b == 0 { None } else { Some(a.rem_euclid(b)) }
                }
            }
        }
        PyExprKind::Compare(left, op, right) => {
            let (a, b) = (const_eval(left)?, const_eval(right)?);
            let result = match op {
                CmpOp::Eq => a == b,
                CmpOp::Ne => a != b,
                CmpOp::Lt => a < b,
                CmpOp::Gt => a > b,
                CmpOp::Le => a <= b,
                CmpOp::Ge => a >= b,
            };
            Some(result as i64)
        }
        _ => None,
    }
}

impl Translator {
    /// Keyword arguments only exist on the PWM constructor
    /// (`freq=`, `duty_u16=`, `duty_u8=`); everywhere else they
    /// are a clear error, like `Pin(..., pull=...)` always was.
    fn reject_kwargs(
        &self,
        kwargs: &[(String, PyExpr)],
        line: usize,
        what: &str,
    ) -> Result<(), String> {
        if let Some((name, _)) = kwargs.first() {
            return Err(err(
                line,
                format!(
                    "keyword arguments are not supported for {what} \
                     ('{name}=...' included; only PWM accepts \
                     freq=/duty_u16=/duty_u8=, and a Pin pull needs \
                     an external pull-up/pull-down resistor)"
                ),
            ));
        }
        Ok(())
    }

    // -- expressions -------------------------------------------------------

    fn expr(&mut self, expr: &PyExpr, scope: &Scope) -> Result<Expr, String> {
        // Pure literal arithmetic folds exactly, then must fit u8:
        // `x = 200 + 100` is an error, `x = 200 + 100 - 100` is 200.
        if let Some(value) = const_eval(expr) {
            if !(0..=255).contains(&value) {
                return Err(err(
                    expr.line,
                    format!("value {value} does not fit in u8 (0..=255)"),
                ));
            }
            return Ok(Expr::Lit(value as u32));
        }
        match &expr.kind {
            PyExprKind::Int(_) | PyExprKind::Bool(_) => {
                unreachable!("constants folded above")
            }
            PyExprKind::Float(_) => Err(err(
                expr.line,
                "floats are only allowed in time.sleep(...) \
                 (variables are u8 integers)",
            )),
            PyExprKind::Str(_) => Err(err(
                expr.line,
                "strings are only allowed as a pin name, e.g. Pin(\"RB0\", Pin.OUT)",
            )),
            PyExprKind::NoneLit => Err(err(
                expr.line,
                "None is only allowed as a bare 'return'",
            )),
            PyExprKind::Name(name) => self.name_expr(name, expr.line, scope),
            PyExprKind::Neg(inner) => {
                // -x in u8 arithmetic is 0 - x (wraps, like hardware).
                let inner = self.expr(inner, scope)?;
                Ok(Expr::Bin(
                    Box::new(Expr::Lit(0)),
                    BinOp::Sub,
                    Box::new(inner),
                ))
            }
            PyExprKind::Not(_) => Err(err(
                expr.line,
                "'not' can only be used in an if/while condition",
            )),
            PyExprKind::Compare(..) => Err(err(
                expr.line,
                "comparisons can only be used in an if/while condition",
            )),
            // and/or only live in conditions. As a value Python
            // returns one of the operands (`x = a and b` is a or
            // b, not a boolean), which would need statement-level
            // branching to materialize into a u8 slot; an if that
            // assigns says it plainly.
            PyExprKind::BoolOp(word, ..) => Err(err(
                expr.line,
                format!(
                    "'{word}' can only be used in an if/while condition; \
                     to pick a value, assign inside an if instead"
                ),
            )),
            PyExprKind::Bin(left, op, right) => self.bin_expr(left, *op, right, expr.line, scope),
            PyExprKind::Attr(obj, attr) => Err(err(
                expr.line,
                format!(
                    "'{attr}' needs a call here{}",
                    match &obj.kind {
                        PyExprKind::Name(name)
                            if self.pins.contains_key(name)
                                || self.adcs.contains_key(name)
                                || self.pwms.contains_key(name) =>
                        {
                            format!(" (did you mean {name}.{attr}()?)")
                        }
                        _ => String::new(),
                    }
                ),
            )),
            PyExprKind::Call { func, args, kwargs } => self.call_expr(func, args, kwargs, expr.line, scope),
        }
    }

    fn name_expr(&self, name: &str, line: usize, scope: &Scope) -> Result<Expr, String> {
        if scope.params.contains(name) || scope.available.contains(name) {
            return Ok(Expr::Var(name.to_string()));
        }
        if self.pins.contains_key(name) {
            return Err(err(
                line,
                format!(
                    "pin '{name}' cannot be used as a value; \
                     read it with {name}.value()"
                ),
            ));
        }
        if self.adcs.contains_key(name) {
            return Err(err(
                line,
                format!(
                    "ADC '{name}' cannot be used as a value; \
                     read it with {name}.read()"
                ),
            ));
        }
        if self.pwms.contains_key(name) {
            return Err(err(
                line,
                format!(
                    "PWM '{name}' cannot be used as a value; \
                     drive it with {name}.duty_u8(x) or {name}.duty_u16(x)"
                ),
            ));
        }
        if self.functions.contains_key(name) {
            return Err(err(
                line,
                format!("function '{name}' cannot be used as a value; call it: {name}(...)"),
            ));
        }
        if RESERVED.contains(&name) {
            return Err(err(
                line,
                format!("'{name}' is a built-in and cannot be used as a value"),
            ));
        }
        Err(err(
            line,
            format!("undefined variable '{name}' (assign it first: {name} = 0)"),
        ))
    }

    fn bin_expr(
        &mut self,
        left: &PyExpr,
        op: PyBinOp,
        right: &PyExpr,
        line: usize,
        scope: &Scope,
    ) -> Result<Expr, String> {
        match op {
            PyBinOp::Add | PyBinOp::Sub => {
                let left = self.expr(left, scope)?;
                let right = self.expr(right, scope)?;
                Ok(Expr::Bin(
                    Box::new(left),
                    if op == PyBinOp::Add { BinOp::Add } else { BinOp::Sub },
                    Box::new(right),
                ))
            }
            PyBinOp::Mul => {
                // The PIC16 has no multiply instruction. A small
                // constant factor becomes repeated addition of a
                // plain variable; anything else is a clear error.
                let (factor, var_side) = match (const_eval(left), const_eval(right)) {
                    (Some(k), _) => (k, right),
                    (_, Some(k)) => (k, left),
                    _ => {
                        return Err(err(
                            line,
                            "multiplication of two variables is not supported \
                             (the PIC16 has no multiply instruction); \
                             multiply by a small constant or add in a loop",
                        ));
                    }
                };
                if !(0..=16).contains(&factor) {
                    return Err(err(
                        line,
                        format!(
                            "multiplication by {factor} is not supported; \
                             only small constants (0..=16) become repeated addition"
                        ),
                    ));
                }
                let var = match &var_side.kind {
                    PyExprKind::Name(name)
                        if scope.params.contains(name)
                            || scope.available.contains(name) =>
                    {
                        Expr::Var(name.clone())
                    }
                    _ => {
                        return Err(err(
                            line,
                            "multiplication only supports a plain variable \
                             times a small constant, e.g. x * 3",
                        ));
                    }
                };
                if factor == 0 {
                    return Ok(Expr::Lit(0));
                }
                let mut result = var.clone();
                for _ in 1..factor {
                    result = Expr::Bin(Box::new(result), BinOp::Add, Box::new(var.clone()));
                }
                Ok(result)
            }
            PyBinOp::Div | PyBinOp::FloorDiv | PyBinOp::Mod => Err(err(
                line,
                "division/modulo of variables is not supported \
                 (the PIC16 has no divide instruction); \
                 constant expressions like 10 // 3 do fold",
            )),
        }
    }

    /// A call used as a value: user function, pin.value(),
    /// sensor.read() or motor.freq().
    fn call_expr(
        &mut self,
        func: &PyExpr,
        args: &[PyExpr],
        kwargs: &[(String, PyExpr)],
        line: usize,
        scope: &Scope,
    ) -> Result<Expr, String> {
        match &func.kind {
            PyExprKind::Name(name) => {
                if let Some(params) = self.functions.get(name).cloned() {
                    self.reject_kwargs(kwargs, line, "a user function")?;
                    if params.len() != args.len() {
                        return Err(err(
                            line,
                            format!(
                                "function '{name}' expects {} argument(s), got {}",
                                params.len(),
                                args.len()
                            ),
                        ));
                    }
                    let args = args
                        .iter()
                        .map(|arg| self.expr(arg, scope))
                        .collect::<Result<Vec<_>, _>>()?;
                    return Ok(Expr::Call { name: name.clone(), args, line });
                }
                Err(self.builtin_call_error(name, line, true))
            }
            PyExprKind::Attr(obj, method) => {
                self.reject_kwargs(kwargs, line, "a method call")?;
                if let Some(info) = self.pwm_target(obj, line)? {
                    return self.pwm_method_expr(info, method, args, line);
                }
                // Direct constructor as a value: only .freq() makes
                // sense, and an initial duty would be a side effect
                // an expression cannot emit.
                if let PyExprKind::Call { func: ctor, args: ctor_args, kwargs: ctor_kwargs } =
                    &obj.kind
                {
                    if self.is_pwm_constructor(ctor) {
                        let via_machine = matches!(&ctor.kind, PyExprKind::Attr(..));
                        let (info, initial_duty) = self.parse_pwm_constructor(
                            ctor_args,
                            ctor_kwargs,
                            line,
                            via_machine,
                        )?;
                        if initial_duty.is_some() {
                            return Err(err(
                                line,
                                "assign the PWM to a variable first: \
                                 motor = PWM(Pin(\"RC2\"), freq=1000)",
                            ));
                        }
                        return self.pwm_method_expr(info, method, args, line);
                    }
                }
                if let Some(analog) = self.adc_target(obj, line)? {
                    return self.adc_read_expr(analog, method, args, line);
                }
                if let Some((pin, _output)) = self.pin_target(obj, line)? {
                    if method == "value" && args.is_empty() {
                        return Ok(Expr::PinRead(pin));
                    }
                    if matches!(method.as_str(), "on" | "off" | "toggle")
                        || (method == "value" && !args.is_empty())
                    {
                        return Err(err(
                            line,
                            format!(
                                ".{method}() is a statement, not a value; \
                                 put it on its own line"
                            ),
                        ));
                    }
                    return Err(self.unknown_method_error(method, line));
                }
                if self.is_time_attr(obj, method) || self.is_sleep_name(func) {
                    return Err(err(
                        line,
                        "sleep is a statement, not a value; put it on its own line",
                    ));
                }
                if self.is_pin_constructor(func) {
                    return Err(err(
                        line,
                        "assign the pin to a variable first: led = Pin(\"RB0\", Pin.OUT)",
                    ));
                }
                if self.is_adc_constructor(func) {
                    return Err(err(
                        line,
                        "assign the ADC to a variable first: \
                         sensor = ADC(Pin(\"RA0\"))",
                    ));
                }
                if self.is_pwm_constructor(func) {
                    return Err(err(
                        line,
                        "assign the PWM to a variable first: \
                         motor = PWM(Pin(\"RC2\"), freq=1000)",
                    ));
                }
                Err(err(line, "this expression is not callable"))
            }
            _ => Err(err(line, "this expression is not callable")),
        }
    }

    /// Friendly errors for built-in names used as calls.
    fn builtin_call_error(&self, name: &str, line: usize, as_value: bool) -> String {
        match name {
            "print" => err(
                line,
                "print() is not supported: the PIC has no console \
                 (watch a pin or an LED instead)",
            ),
            "range" => err(
                line,
                "range() is only allowed in a for loop: for i in range(5):",
            ),
            "Pin" if !self.imports.pin => err(
                line,
                "Pin is not imported; add 'from machine import Pin' at the top",
            ),
            "Pin" => err(
                line,
                "assign the pin to a variable first: led = Pin(\"RB0\", Pin.OUT)",
            ),
            "ADC" if !self.imports.adc => err(
                line,
                "ADC is not imported; add 'from machine import ADC' at the top",
            ),
            "ADC" => err(
                line,
                "assign the ADC to a variable first: sensor = ADC(Pin(\"RA0\"))",
            ),
            "PWM" if !self.imports.pwm => err(
                line,
                "PWM is not imported; add 'from machine import PWM' at the top",
            ),
            "PWM" => err(
                line,
                "assign the PWM to a variable first: \
                 motor = PWM(Pin(\"RC2\"), freq=1000)",
            ),
            "sleep" | "sleep_ms" | "sleep_us" if as_value => err(
                line,
                "sleep is a statement, not a value; put it on its own line",
            ),
            "sleep" | "sleep_ms" | "sleep_us" => err(
                line,
                format!(
                    "{name} is not imported; add 'import time' and use \
                     time.{name}(...), or 'from time import {name}'"
                ),
            ),
            _ => err(
                line,
                format!("undefined function '{name}' (define it with def {name}(...):)"),
            ),
        }
    }

    fn unknown_method_error(&self, method: &str, line: usize) -> String {
        err(
            line,
            format!(
                "unknown pin method '.{method}()'; supported: \
                 .on(), .off(), .value(), .value(0|1), .toggle()"
            ),
        )
    }

    fn unknown_adc_method_error(&self, method: &str, line: usize) -> String {
        if method == "read_u16" {
            return err(
                line,
                "read_u16() is not supported: variables are u8 here, \
                 so use .read() (0..=255)",
            );
        }
        err(
            line,
            format!(
                "unknown ADC method '.{method}()'; supported: .read() (0..=255)"
            ),
        )
    }

    /// `sensor.read()` as a value. The channel is registered for
    /// the one-time setup here too, so a direct `ADC(...).read()`
    /// with no named object still gets its PCFG/TRIS setup.
    fn adc_read_expr(
        &mut self,
        analog: AnalogPin,
        method: &str,
        args: &[PyExpr],
        line: usize,
    ) -> Result<Expr, String> {
        if method != "read" {
            return Err(self.unknown_adc_method_error(method, line));
        }
        if !args.is_empty() {
            return Err(err(line, ".read() takes no arguments"));
        }
        self.register_adc_channel(analog);
        Ok(Expr::AdcRead(analog))
    }

    fn register_adc_channel(&mut self, analog: AnalogPin) {
        if !self.adc_channels.iter().any(|p| p.channel == analog.channel) {
            self.adc_channels.push(analog);
        }
    }

    // -- conditions ---------------------------------------------------------

    fn cond(&mut self, expr: &PyExpr, scope: &Scope) -> Result<Cond, String> {
        self.cond_polarity(expr, scope, false)
    }

    /// Translate a condition; `negated` carries an enclosing `not`
    /// down instead of building a Not node: comparisons invert,
    /// `not (a and b)` becomes `not a or not b` (De Morgan), and
    /// `not x` becomes `x == 0`. Precedence was already resolved by
    /// the parser (not > and > or), so the tree shape is Python's.
    fn cond_polarity(
        &mut self,
        expr: &PyExpr,
        scope: &Scope,
        negated: bool,
    ) -> Result<Cond, String> {
        if let Some(value) = const_eval(expr) {
            return Ok(if (value != 0) != negated {
                Cond::True
            } else {
                Cond::False
            });
        }
        match &expr.kind {
            PyExprKind::BoolOp(word, left, right) => {
                // A constant left side that already decides the
                // result short-circuits at compile time too: the
                // right side is not even translated, like Python
                // never evaluating it (`if False and x:` is fine
                // even if x would not resolve).
                if let Some(value) = const_eval(left) {
                    let decided = match *word {
                        "and" => value == 0,
                        _ => value != 0, // "or"
                    };
                    if decided {
                        let result = *word == "or";
                        return Ok(if result != negated {
                            Cond::True
                        } else {
                            Cond::False
                        });
                    }
                    return self.cond_polarity(right, scope, negated);
                }
                let left = self.cond_polarity(left, scope, negated)?;
                let right = self.cond_polarity(right, scope, negated)?;
                // and/or swap under negation (De Morgan).
                Ok(match (*word, negated) {
                    ("and", false) | ("or", true) => {
                        Cond::And(Box::new(left), Box::new(right))
                    }
                    _ => Cond::Or(Box::new(left), Box::new(right)),
                })
            }
            PyExprKind::Not(inner) => self.cond_polarity(inner, scope, !negated),
            PyExprKind::Compare(left, op, right) => {
                let op = if negated {
                    match op {
                        CmpOp::Eq => CmpOp::Ne,
                        CmpOp::Ne => CmpOp::Eq,
                        CmpOp::Lt => CmpOp::Ge,
                        CmpOp::Ge => CmpOp::Lt,
                        CmpOp::Gt => CmpOp::Le,
                        CmpOp::Le => CmpOp::Gt,
                    }
                } else {
                    *op
                };
                let left = self.expr(left, scope)?;
                let right = self.expr(right, scope)?;
                Ok(Cond::Cmp(left, op, right))
            }
            _ => {
                // Bare value: `if boton.value():` / `if x:` means
                // != 0 (and `if not x:` means == 0).
                let value = self.expr(expr, scope)?;
                let op = if negated { CmpOp::Eq } else { CmpOp::Ne };
                Ok(Cond::Cmp(value, op, Expr::Lit(0)))
            }
        }
    }

    // -- pins and sleep ------------------------------------------------------

    fn is_pin_constructor(&self, func: &PyExpr) -> bool {
        match &func.kind {
            PyExprKind::Name(name) => name == "Pin",
            PyExprKind::Attr(obj, attr) => {
                attr == "Pin"
                    && matches!(&obj.kind, PyExprKind::Name(name) if name == "machine")
            }
            _ => false,
        }
    }

    fn is_adc_constructor(&self, func: &PyExpr) -> bool {
        match &func.kind {
            PyExprKind::Name(name) => name == "ADC",
            PyExprKind::Attr(obj, attr) => {
                attr == "ADC"
                    && matches!(&obj.kind, PyExprKind::Name(name) if name == "machine")
            }
            _ => false,
        }
    }

    fn is_pwm_constructor(&self, func: &PyExpr) -> bool {
        match &func.kind {
            PyExprKind::Name(name) => name == "PWM",
            PyExprKind::Attr(obj, attr) => {
                attr == "PWM"
                    && matches!(&obj.kind, PyExprKind::Name(name) if name == "machine")
            }
            _ => false,
        }
    }

    fn is_time_attr(&self, obj: &PyExpr, method: &str) -> bool {
        matches!(&obj.kind, PyExprKind::Name(name) if name == "time")
            && matches!(method, "sleep" | "sleep_ms" | "sleep_us")
    }

    fn is_sleep_name(&self, func: &PyExpr) -> bool {
        matches!(&func.kind, PyExprKind::Name(name)
            if matches!(name.as_str(), "sleep" | "sleep_ms" | "sleep_us"))
    }

    /// Parse and validate `Pin("RB0", Pin.OUT)`; returns (pin, output).
    fn parse_pin_constructor(
        &self,
        args: &[PyExpr],
        line: usize,
        via_machine: bool,
    ) -> Result<(Pin, bool), String> {
        if via_machine && !self.imports.machine {
            return Err(err(
                line,
                "machine is not imported; add 'import machine' at the top",
            ));
        }
        if !via_machine && !self.imports.pin {
            return Err(err(
                line,
                "Pin is not imported; add 'from machine import Pin' at the top",
            ));
        }
        if args.len() != 2 {
            return Err(err(
                line,
                "Pin needs a pin name and a mode: Pin(\"RB0\", Pin.OUT) \
                 or Pin(\"RB1\", Pin.IN)",
            ));
        }
        let pin = match &args[0].kind {
            PyExprKind::Str(name) => parse_pin_name(name, args[0].line)?,
            _ => {
                return Err(err(
                    args[0].line,
                    "the pin name must be a string like \"RB0\" \
                     (ports B, C and D)",
                ));
            }
        };
        let output = match &args[1].kind {
            PyExprKind::Attr(obj, mode)
                if (matches!(&obj.kind, PyExprKind::Name(name) if name == "Pin")
                    || self.is_pin_constructor(obj))
                    && matches!(mode.as_str(), "OUT" | "IN") =>
            {
                mode == "OUT"
            }
            _ => {
                return Err(err(
                    args[1].line,
                    "the pin mode must be Pin.OUT or Pin.IN",
                ));
            }
        };
        Ok((pin, output))
    }

    /// If `obj` names a pin object (or is a direct `Pin(...)` call),
    /// return (pin, is_output). Direct constructors are reported by
    /// the caller, which must also emit the PinMode statement.
    fn pin_target(
        &self,
        obj: &PyExpr,
        line: usize,
    ) -> Result<Option<(Pin, bool)>, String> {
        match &obj.kind {
            PyExprKind::Name(name) => Ok(self.pins.get(name).copied()),
            PyExprKind::Call { func, args, kwargs } if self.is_pin_constructor(func) => {
                self.reject_kwargs(kwargs, line, "Pin")?;
                let via_machine = matches!(&func.kind, PyExprKind::Attr(..));
                Ok(Some(self.parse_pin_constructor(args, line, via_machine)?))
            }
            _ => Ok(None),
        }
    }

    /// Parse and validate `ADC(Pin("RA0"))` (canonical MicroPython
    /// form) or `ADC("RA0")`. The inner Pin may carry Pin.IN; a
    /// digital mode makes no sense for an analog input.
    fn parse_adc_constructor(
        &self,
        args: &[PyExpr],
        line: usize,
        via_machine: bool,
    ) -> Result<AnalogPin, String> {
        if via_machine && !self.imports.machine {
            return Err(err(
                line,
                "machine is not imported; add 'import machine' at the top",
            ));
        }
        if !via_machine && !self.imports.adc {
            return Err(err(
                line,
                "ADC is not imported; add 'from machine import ADC' at the top",
            ));
        }
        if args.len() != 1 {
            return Err(err(
                line,
                "ADC needs one analog pin: ADC(Pin(\"RA0\"))",
            ));
        }
        let arg = &args[0];
        match &arg.kind {
            PyExprKind::Str(name) => parse_analog_pin_name(name, arg.line),
            PyExprKind::Call { func, args: pin_args, kwargs: pin_kwargs } if self.is_pin_constructor(func) => {
                self.reject_kwargs(pin_kwargs, arg.line, "Pin")?;
                // The inner Pin is just a pin name here; it does not
                // need its own import beyond ADC's, but if it is
                // written machine.Pin the module import is checked
                // by the ADC import above (same module).
                if pin_args.is_empty() || pin_args.len() > 2 {
                    return Err(err(
                        arg.line,
                        "ADC needs one analog pin: ADC(Pin(\"RA0\"))",
                    ));
                }
                if pin_args.len() == 2 {
                    let is_in = matches!(
                        &pin_args[1].kind,
                        PyExprKind::Attr(obj, mode)
                            if (matches!(&obj.kind, PyExprKind::Name(n) if n == "Pin")
                                || self.is_pin_constructor(obj))
                                && mode == "IN"
                    );
                    if !is_in {
                        return Err(err(
                            pin_args[1].line,
                            "an ADC pin is an analog input; write \
                             ADC(Pin(\"RA0\")) or ADC(Pin(\"RA0\", Pin.IN))",
                        ));
                    }
                }
                match &pin_args[0].kind {
                    PyExprKind::Str(name) => parse_analog_pin_name(name, pin_args[0].line),
                    _ => Err(err(
                        pin_args[0].line,
                        "the pin name must be a string like \"RA0\"",
                    )),
                }
            }
            _ => Err(err(
                arg.line,
                "ADC needs one analog pin: ADC(Pin(\"RA0\")) \
                 (RA0, RA1, RA2, RA3, RA5, RE0, RE1 or RE2)",
            )),
        }
    }

    /// If `obj` names an ADC object (or is a direct `ADC(...)`
    /// call), return its analog pin.
    fn adc_target(
        &self,
        obj: &PyExpr,
        line: usize,
    ) -> Result<Option<AnalogPin>, String> {
        match &obj.kind {
            PyExprKind::Name(name) => Ok(self.adcs.get(name).copied()),
            PyExprKind::Call { func, args, kwargs } if self.is_adc_constructor(func) => {
                self.reject_kwargs(kwargs, line, "ADC")?;
                let via_machine = matches!(&func.kind, PyExprKind::Attr(..));
                Ok(Some(self.parse_adc_constructor(args, line, via_machine)?))
            }
            _ => Ok(None),
        }
    }

    /// If `obj` names a PWM object, return it. A direct
    /// `PWM(...)` constructor is handled by the caller, which
    /// must also emit any initial-duty statement.
    fn pwm_target(
        &self,
        obj: &PyExpr,
        _line: usize,
    ) -> Result<Option<PwmInfo>, String> {
        match &obj.kind {
            PyExprKind::Name(name) => Ok(self.pwms.get(name).copied()),
            _ => Ok(None),
        }
    }

    fn unknown_pwm_method_error(&self, method: &str, line: usize) -> String {
        err(
            line,
            format!(
                "unknown PWM method '.{method}()'; supported: \
                 .duty_u16(x), .duty_u8(x), .freq(), .deinit()"
            ),
        )
    }

    /// Parse and validate `PWM(Pin("RC2"), freq=1000, duty_u8=0)`
    /// (freq may also be the second positional argument), register
    /// the channel and the shared Timer2 config, and return the
    /// object plus the optional initial duty as
    /// `(is_u16, expression)` for the caller to translate in scope.
    fn parse_pwm_constructor(
        &mut self,
        args: &[PyExpr],
        kwargs: &[(String, PyExpr)],
        line: usize,
        via_machine: bool,
    ) -> Result<(PwmInfo, Option<(bool, PyExpr)>), String> {
        if via_machine && !self.imports.machine {
            return Err(err(
                line,
                "machine is not imported; add 'import machine' at the top",
            ));
        }
        if !via_machine && !self.imports.pwm {
            return Err(err(
                line,
                "PWM is not imported; add 'from machine import PWM' at the top",
            ));
        }
        if args.is_empty() || args.len() > 2 {
            return Err(err(
                line,
                "PWM needs a pin and a frequency: \
                 PWM(Pin(\"RC2\"), freq=1000)",
            ));
        }
        // Pin argument: Pin("RC2"), Pin("RC2", Pin.OUT) or "RC2".
        let pin_arg = &args[0];
        let pin_name = match &pin_arg.kind {
            PyExprKind::Str(name) => name.clone(),
            PyExprKind::Call { func, args: pin_args, kwargs: pin_kwargs }
                if self.is_pin_constructor(func) =>
            {
                self.reject_kwargs(pin_kwargs, pin_arg.line, "Pin")?;
                if pin_args.is_empty() || pin_args.len() > 2 {
                    return Err(err(
                        pin_arg.line,
                        "PWM needs a pin and a frequency: \
                         PWM(Pin(\"RC2\"), freq=1000)",
                    ));
                }
                if pin_args.len() == 2 {
                    let is_out = matches!(
                        &pin_args[1].kind,
                        PyExprKind::Attr(obj, mode)
                            if (matches!(&obj.kind, PyExprKind::Name(n) if n == "Pin")
                                || self.is_pin_constructor(obj))
                                && mode == "OUT"
                    );
                    if !is_out {
                        return Err(err(
                            pin_args[1].line,
                            "a PWM pin is an output; write \
                             PWM(Pin(\"RC2\"), freq=1000) or \
                             PWM(Pin(\"RC2\", Pin.OUT), freq=1000)",
                        ));
                    }
                }
                match &pin_args[0].kind {
                    PyExprKind::Str(name) => name.clone(),
                    _ => {
                        return Err(err(
                            pin_args[0].line,
                            "the pin name must be a string like \"RC2\"",
                        ));
                    }
                }
            }
            _ => {
                return Err(err(
                    pin_arg.line,
                    "PWM needs a pin and a frequency: \
                     PWM(Pin(\"RC2\"), freq=1000) (RC2 is CCP1, RC1 is CCP2)",
                ));
            }
        };
        let channel = match pin_name.as_str() {
            "RC2" => PwmChannel { channel: 1, bit: 2, name: "RC2" },
            "RC1" => PwmChannel { channel: 2, bit: 1, name: "RC1" },
            other => {
                return Err(err(
                    pin_arg.line,
                    format!(
                        "pin '{other}' has no PWM channel; PWM outputs are \
                         RC2 (CCP1) and RC1 (CCP2) on the 16F877A"
                    ),
                ));
            }
        };
        // Frequency: second positional or freq=, a literal integer.
        let mut freq_expr: Option<&PyExpr> = args.get(1);
        let mut initial_duty: Option<(bool, PyExpr)> = None;
        for (name, value) in kwargs {
            match name.as_str() {
                "freq" => {
                    if freq_expr.is_some() {
                        return Err(err(
                            value.line,
                            "freq given twice (positional and freq=)",
                        ));
                    }
                    freq_expr = Some(value);
                }
                "duty_u16" | "duty_u8" => {
                    if initial_duty.is_some() {
                        return Err(err(
                            value.line,
                            "initial duty given twice; use duty_u16= or duty_u8=",
                        ));
                    }
                    initial_duty = Some((name == "duty_u16", value.clone()));
                }
                "duty" => {
                    return Err(err(
                        value.line,
                        "duty= is not supported; use duty_u16= (0..=65535) \
                         or duty_u8= (0..=255)",
                    ));
                }
                other => {
                    return Err(err(
                        value.line,
                        format!(
                            "unknown PWM argument '{other}='; supported: \
                             freq=, duty_u16=, duty_u8="
                        ),
                    ));
                }
            }
        }
        let Some(freq_expr) = freq_expr else {
            return Err(err(
                line,
                "PWM needs a frequency: PWM(Pin(\"RC2\"), freq=1000) \
                 (244..=250000 Hz at a 4 MHz crystal)",
            ));
        };
        let Some(freq) = const_eval(freq_expr) else {
            return Err(err(
                freq_expr.line,
                "freq must be a literal integer in Hz, e.g. freq=1000 \
                 (the Timer2 period is fixed at compile time)",
            ));
        };
        if !(244..=250_000).contains(&freq) {
            return Err(err(
                freq_expr.line,
                format!(
                    "freq={freq} Hz is out of range: Timer2 PWM at 4 MHz \
                     covers 244..=250000 Hz{}",
                    if freq < 244 {
                        " (a 50 Hz servo signal cannot come from Timer2; \
                         it needs a software pulse or Timer1, not supported yet)"
                    } else {
                        ""
                    }
                ),
            ));
        }
        let config = pwm_config_for_freq(freq as u32);
        // Both channels share Timer2: one frequency per program.
        if let Some(existing) = self.pwm_config {
            if existing.freq_requested != config.freq_requested {
                return Err(err(
                    line,
                    format!(
                        "PWM frequency {} Hz conflicts with the {} Hz \
                         already in use: CCP1 (RC2) and CCP2 (RC1) share \
                         Timer2, so both channels must use the same freq",
                        config.freq_requested, existing.freq_requested
                    ),
                ));
            }
        }
        // One object per channel, and never on a digital Pin.
        if self
            .pwm_channels
            .iter()
            .any(|used| used.channel == channel.channel)
        {
            return Err(err(
                line,
                format!(
                    "pin {} already has a PWM object (CCP{}); reuse it \
                     or alias it instead of creating a second one",
                    channel.name, channel.channel
                ),
            ));
        }
        if self.pins.values().any(|(pin, _)| pin.name() == channel.name) {
            return Err(err(
                line,
                format!(
                    "pin {} is already used as a digital Pin; it cannot \
                     also be a PWM output",
                    channel.name
                ),
            ));
        }
        if self.pwm_config.is_none() {
            self.pwm_config = Some(config);
        }
        self.pwm_channels.push(channel);
        Ok((PwmInfo { channel, config }, initial_duty))
    }

    /// Translate a duty value into a statement. Literals scale at
    /// compile time (duty_u16 to the full 10-bit hardware duty,
    /// duty_u8 through the same mapping the runtime scaling
    /// uses, so a value means the same duty either way); a
    /// runtime u8 expression scales in the
    /// `__pwm_scale_u8` subroutine.
    fn pwm_duty_stmt(
        &mut self,
        info: PwmInfo,
        is_u16: bool,
        expr: &PyExpr,
        scope: &Scope,
    ) -> Result<Stmt, String> {
        if matches!(expr.kind, PyExprKind::Float(_)) {
            return Err(err(
                expr.line,
                "duty must be an integer: duty_u16(0..=65535) or \
                 duty_u8(0..=255)",
            ));
        }
        if let Some(value) = const_eval(expr) {
            let duty10 = if is_u16 {
                if !(0..=65535).contains(&value) {
                    return Err(err(
                        expr.line,
                        format!("duty_u16({value}) is out of range 0..=65535"),
                    ));
                }
                // round(value * steps / 65535); 65535 is exactly
                // full scale (always on), 0 is always off.
                ((value as u32 * info.config.duty_steps() as u32 + 32767)
                    / 65535) as u16
            } else {
                if !(0..=255).contains(&value) {
                    return Err(err(
                        expr.line,
                        format!("duty_u8({value}) is out of range 0..=255"),
                    ));
                }
                // Same mapping as the runtime scaling: CCPRxL =
                // round(value * period / 255), low bits zero.
                let ccprl = (value as u32 * info.config.period_counts() as u32
                    + 127)
                    / 255;
                (ccprl * 4) as u16
            };
            return Ok(Stmt::PwmDuty {
                channel: info.channel,
                duty: PwmDuty::Literal(duty10),
            });
        }
        // Runtime value: a u8 expression (variable, ADC reading,
        // call...). duty_u16(variable) scales the same way: the
        // variable is a u8 fraction of full scale.
        let value = self.expr(expr, scope)?;
        Ok(Stmt::PwmDuty {
            channel: info.channel,
            duty: PwmDuty::ScaledU8(value),
        })
    }

    /// A PWM method used as a value: only `.freq()`.
    fn pwm_method_expr(
        &mut self,
        info: PwmInfo,
        method: &str,
        args: &[PyExpr],
        line: usize,
    ) -> Result<Expr, String> {
        match method {
            "freq" => {
                if !args.is_empty() {
                    return Err(err(
                        line,
                        "the PWM frequency is fixed at construction \
                         (both channels share Timer2); .freq() only \
                         reads it back",
                    ));
                }
                // The real frequency is a compile-time constant,
                // but variables are u8: above 255 Hz it cannot be
                // a value here, so say what it is instead.
                let actual_hz = (info.config.freq_actual_millihz + 500) / 1000;
                if actual_hz > 255 {
                    return Err(err(
                        line,
                        format!(
                            ".freq() is {} Hz, which does not fit in a u8 \
                             variable; it is known at compile time from \
                             freq={}",
                            format_millihz(info.config.freq_actual_millihz),
                            info.config.freq_requested
                        ),
                    ));
                }
                Ok(Expr::Lit(actual_hz))
            }
            "duty_u16" | "duty_u8" | "deinit" => Err(err(
                line,
                format!(
                    ".{method}() is a statement, not a value; \
                     put it on its own line"
                ),
            )),
            other => Err(self.unknown_pwm_method_error(other, line)),
        }
    }

    /// A PWM method as a statement: duty writes and deinit.
    fn pwm_method_stmt(
        &mut self,
        info: PwmInfo,
        method: &str,
        args: &[PyExpr],
        line: usize,
        scope: &Scope,
    ) -> Result<Vec<Stmt>, String> {
        match method {
            "duty_u16" | "duty_u8" => {
                if args.len() != 1 {
                    return Err(err(
                        line,
                        format!(".{method}() takes exactly one argument"),
                    ));
                }
                Ok(vec![self.pwm_duty_stmt(
                    info,
                    method == "duty_u16",
                    &args[0],
                    scope,
                )?])
            }
            "deinit" => {
                if !args.is_empty() {
                    return Err(err(line, ".deinit() takes no arguments"));
                }
                Ok(vec![Stmt::PwmDeinit { channel: info.channel }])
            }
            "freq" => {
                // Reading and discarding: harmless, emit nothing
                // (but .freq(x) as a setter is still an error).
                let _ = self.pwm_method_expr(info, method, args, line)
                    .or_else(|e| {
                        if args.is_empty() {
                            // Above-255 Hz readback only errors as a
                            // value; discarding it is fine.
                            Ok(Expr::Lit(0))
                        } else {
                            Err(e)
                        }
                    })?;
                Ok(Vec::new())
            }
            other => Err(self.unknown_pwm_method_error(other, line)),
        }
    }
}

/// Format milli-Hz like the assembly comments: whole Hz when
/// exact, one decimal otherwise.
fn format_millihz(millihz: u32) -> String {
    if millihz % 1000 == 0 {
        format!("{}", millihz / 1000)
    } else {
        format!("{}.{}", millihz / 1000, (millihz % 1000) / 100)
    }
}

/// Pick the Timer2 prescaler (1, 4 or 16) and PR2 for a requested
/// frequency at a 4 MHz crystal: period counts N = PR2 + 1 in
/// 4..=256, real frequency 1e6 / (N * prescaler) Hz. Closest
/// real frequency wins; ties go to the larger N (more duty
/// resolution). The caller range-checks 244..=250000 Hz, which
/// is exactly what this search can reach (244.1 Hz at prescaler
/// 16 / N 256, 250000 Hz at prescaler 1 / N 4).
fn pwm_config_for_freq(freq_requested: u32) -> PwmConfig {
    let mut best: Option<(u64, u16, u16)> = None; // (error, N, prescaler)
    for prescaler in [1u16, 4, 16] {
        for period_counts in 4..=256u16 {
            let denom = period_counts as u32 * prescaler as u32;
            let actual_millihz = (1_000_000_000 + denom / 2) / denom;
            let error = actual_millihz.abs_diff(freq_requested * 1000) as u64;
            let better = match best {
                None => true,
                Some((best_error, best_n, _)) => {
                    error < best_error
                        || (error == best_error && period_counts > best_n)
                }
            };
            if better {
                best = Some((error, period_counts, prescaler));
            }
        }
    }
    let (_, period_counts, prescaler) = best.expect("search space is non-empty");
    let denom = period_counts as u32 * prescaler as u32;
    PwmConfig {
        freq_requested,
        prescaler,
        pr2: (period_counts - 1) as u8,
        freq_actual_millihz: (1_000_000_000 + denom / 2) / denom,
    }
}

/// The 16F877A analog inputs: AN0-AN7 on RA0, RA1, RA2, RA3, RA5,
/// RE0, RE1, RE2 (RA4 has no ADC channel).
const ANALOG_PINS: &[AnalogPin] = &[
    AnalogPin { channel: 0, tris_f: 0x05, bit: 0, name: "RA0" },
    AnalogPin { channel: 1, tris_f: 0x05, bit: 1, name: "RA1" },
    AnalogPin { channel: 2, tris_f: 0x05, bit: 2, name: "RA2" },
    AnalogPin { channel: 3, tris_f: 0x05, bit: 3, name: "RA3" },
    AnalogPin { channel: 4, tris_f: 0x05, bit: 5, name: "RA5" },
    AnalogPin { channel: 5, tris_f: 0x09, bit: 0, name: "RE0" },
    AnalogPin { channel: 6, tris_f: 0x09, bit: 1, name: "RE1" },
    AnalogPin { channel: 7, tris_f: 0x09, bit: 2, name: "RE2" },
];

/// Validate an analog pin name for `ADC(...)`.
fn parse_analog_pin_name(name: &str, line: usize) -> Result<AnalogPin, String> {
    if let Some(pin) = ANALOG_PINS.iter().find(|pin| pin.name == name) {
        return Ok(*pin);
    }
    Err(err(
        line,
        format!(
            "pin '{name}' is not an analog input; ADC pins are \
             RA0, RA1, RA2, RA3, RA5, RE0, RE1 and RE2 \
             (AN0-AN7; RA4 has no ADC channel)"
        ),
    ))
}

/// ADCON1 PCFG configurations with Vref = VDD/VSS, as
/// (PCFG, analog channel mask), from the datasheet table. The
/// other PCFG values spend RA3/RA2 as external references, which
/// micropyc does not use.
const PCFG_VDD_VSS: &[(u8, u8)] = &[
    (0b1110, 0b0000_0001), // AN0
    (0b0100, 0b0000_1011), // AN0, AN1, AN3 (AN2 digital)
    (0b0010, 0b0001_1111), // AN0-AN4
    (0b1001, 0b0011_1111), // AN0-AN5
    (0b0000, 0b1111_1111), // AN0-AN7
];

/// Pick the PCFG that leaves every used channel analog while
/// keeping as few unused pins analog as the hardware allows.
/// Returns (PCFG, analog mask). The all-analog config is the
/// fallback, so a choice always exists for a non-empty mask.
fn choose_pcfg(used_mask: u8) -> (u8, u8) {
    PCFG_VDD_VSS
        .iter()
        .filter(|(_, mask)| mask & used_mask == used_mask)
        .min_by_key(|(_, mask)| (mask & !used_mask).count_ones())
        .copied()
        .unwrap_or((0b0000, 0b1111_1111))
}

/// Validate a pin name string: RB0-RB7, RC0-RC7, RD0-RD7.
fn parse_pin_name(name: &str, line: usize) -> Result<Pin, String> {
    let chars: Vec<char> = name.chars().collect();
    if chars.len() == 3 && chars[0] == 'R' {
        let port = match chars[1] {
            'B' => Some(Port::B),
            'C' => Some(Port::C),
            'D' => Some(Port::D),
            'A' | 'E' => {
                return Err(err(
                    line,
                    format!(
                        "pin '{name}': ports A and E are not digital here \
                         (they are the ADC inputs); use RB, RC or RD for \
                         digital, or ADC(Pin(\"{name}\")) to read it analog"
                    ),
                ));
            }
            _ => None,
        };
        if let (Some(port), Some(bit)) = (port, chars[2].to_digit(10)) {
            if bit <= 7 {
                return Ok(Pin { port, bit: bit as u8 });
            }
        }
    }
    Err(err(
        line,
        format!(
            "invalid pin '{name}'; use \"RB0\"..\"RB7\", \"RC0\"..\"RC7\" \
             or \"RD0\"..\"RD7\" (uppercase)"
        ),
    ))
}

impl Translator {
    // -- statements ----------------------------------------------------------

    fn block(
        &mut self,
        stmts: &[PyStmt],
        scope: &mut Scope,
        top_level: bool,
    ) -> Result<Vec<Stmt>, String> {
        let mut out = Vec::new();
        for stmt in stmts {
            out.extend(self.stmt(stmt, scope, top_level)?);
        }
        Ok(out)
    }

    fn stmt(
        &mut self,
        stmt: &PyStmt,
        scope: &mut Scope,
        top_level: bool,
    ) -> Result<Vec<Stmt>, String> {
        let line = stmt.line;
        match &stmt.kind {
            PyStmtKind::Import(import) => {
                if !top_level {
                    return Err(err(
                        line,
                        "imports must be at the top level of the file",
                    ));
                }
                self.imports.apply(import, line)?;
                Ok(Vec::new())
            }
            PyStmtKind::Pass => Ok(Vec::new()),
            PyStmtKind::Break => {
                if scope.loop_depth == 0 {
                    return Err(err(line, "'break' outside a loop"));
                }
                Ok(vec![Stmt::Break { line }])
            }
            PyStmtKind::Continue => {
                if scope.loop_depth == 0 {
                    return Err(err(line, "'continue' outside a loop"));
                }
                Ok(vec![Stmt::Continue { line }])
            }
            PyStmtKind::Def { name, .. } => {
                if top_level {
                    // Definitions were collected up front and are
                    // emitted after main; they never run inline.
                    Ok(Vec::new())
                } else {
                    Err(err(
                        line,
                        format!(
                            "def {name}(...) is only allowed at the top level"
                        ),
                    ))
                }
            }
            PyStmtKind::Return(expr) => {
                if !scope.in_function {
                    return Err(err(line, "'return' outside a function"));
                }
                let expr = match expr {
                    None => None,
                    Some(expr) if matches!(expr.kind, PyExprKind::NoneLit) => None,
                    Some(expr) => Some(self.expr(expr, scope)?),
                };
                Ok(vec![Stmt::Return { expr, line }])
            }
            PyStmtKind::Assign { name, expr } => self.assign(name, expr, line, scope),
            PyStmtKind::AugAssign { name, op, expr } => {
                self.aug_assign(name, *op, expr, line, scope)
            }
            PyStmtKind::ExprStmt(expr) => self.expr_stmt(expr, scope),
            PyStmtKind::If { branches, els } => {
                // elif chains become nested ifs in the else branch.
                fn build(
                    translator: &mut Translator,
                    branches: &[(PyExpr, Vec<PyStmt>)],
                    els: &[PyStmt],
                    scope: &mut Scope,
                ) -> Result<Vec<Stmt>, String> {
                    let Some(((cond, body), rest)) = branches.split_first() else {
                        return translator.block(els, scope, false);
                    };
                    let cond = translator.cond(cond, scope)?;
                    let then = translator.block(body, scope, false)?;
                    let els = build(translator, rest, els, scope)?;
                    Ok(vec![Stmt::If { cond, then, els }])
                }
                build(self, branches, els, scope)
            }
            PyStmtKind::While { cond, body } => {
                let cond = self.cond(cond, scope)?;
                scope.loop_depth += 1;
                let body = self.block(body, scope, false);
                scope.loop_depth -= 1;
                Ok(vec![Stmt::While { cond, body: body? }])
            }
            PyStmtKind::For { var, iter, body } => self.for_stmt(var, iter, body, line, scope),
        }
    }

    fn assign(
        &mut self,
        name: &str,
        expr: &PyExpr,
        line: usize,
        scope: &mut Scope,
    ) -> Result<Vec<Stmt>, String> {
        check_user_name(name, line)?;
        if self.functions.contains_key(name) {
            return Err(err(
                line,
                format!("'{name}' is a function and cannot be assigned"),
            ));
        }

        // led = Pin("RB0", Pin.OUT)
        if let PyExprKind::Call { func, args, kwargs } = &expr.kind {
            if self.is_pin_constructor(func) {
                if scope.params.contains(name) || self.declared.contains(name) {
                    return Err(err(
                        line,
                        format!("'{name}' is already a variable; use another name for the pin"),
                    ));
                }
                if self.adcs.contains_key(name) {
                    return Err(err(
                        line,
                        format!("'{name}' is already an ADC; use another name for the pin"),
                    ));
                }
                if self.pwms.contains_key(name) {
                    return Err(err(
                        line,
                        format!("'{name}' is already a PWM; use another name for the pin"),
                    ));
                }
                self.reject_kwargs(kwargs, line, "Pin")?;
                let via_machine = matches!(&func.kind, PyExprKind::Attr(..));
                let (pin, output) = self.parse_pin_constructor(args, line, via_machine)?;
                if self
                    .pwm_channels
                    .iter()
                    .any(|channel| channel.name == pin.name())
                {
                    return Err(err(
                        line,
                        format!(
                            "pin {} is already a PWM output; it cannot also \
                             be a digital Pin",
                            pin.name()
                        ),
                    ));
                }
                self.pins.insert(name.to_string(), (pin, output));
                return Ok(vec![Stmt::PinMode { pin, output }]);
            }
            // sensor = ADC(Pin("RA0"))  /  sensor = ADC("RA0")
            if self.is_adc_constructor(func) {
                if scope.params.contains(name) || self.declared.contains(name) {
                    return Err(err(
                        line,
                        format!("'{name}' is already a variable; use another name for the ADC"),
                    ));
                }
                if self.pins.contains_key(name) {
                    return Err(err(
                        line,
                        format!("'{name}' is already a pin; use another name for the ADC"),
                    ));
                }
                if self.pwms.contains_key(name) {
                    return Err(err(
                        line,
                        format!("'{name}' is already a PWM; use another name for the ADC"),
                    ));
                }
                self.reject_kwargs(kwargs, line, "ADC")?;
                let via_machine = matches!(&func.kind, PyExprKind::Attr(..));
                let analog = self.parse_adc_constructor(args, line, via_machine)?;
                // Same physical pin as digital and analog is a
                // conflict (today the port sets are disjoint --
                // digital B/C/D, analog A/E -- but say so plainly
                // if that ever changes).
                if self.pins.values().any(|(pin, _)| pin.name() == analog.name) {
                    return Err(err(
                        line,
                        format!(
                            "pin {} is already used as a digital Pin; \
                             it cannot also be an ADC input",
                            analog.name
                        ),
                    ));
                }
                self.register_adc_channel(analog);
                self.adcs.insert(name.to_string(), analog);
                // No statement here: the one-time setup (PCFG for
                // every channel used) is inserted at the start of
                // main once translation knows all the channels.
                return Ok(Vec::new());
            }
            // motor = PWM(Pin("RC2"), freq=1000, duty_u8=0)
            if self.is_pwm_constructor(func) {
                if scope.params.contains(name) || self.declared.contains(name) {
                    return Err(err(
                        line,
                        format!("'{name}' is already a variable; use another name for the PWM"),
                    ));
                }
                if self.pins.contains_key(name) {
                    return Err(err(
                        line,
                        format!("'{name}' is already a pin; use another name for the PWM"),
                    ));
                }
                if self.adcs.contains_key(name) {
                    return Err(err(
                        line,
                        format!("'{name}' is already an ADC; use another name for the PWM"),
                    ));
                }
                if self.pwms.contains_key(name) {
                    return Err(err(
                        line,
                        format!(
                            "'{name}' is already a PWM; drive it with \
                             {name}.duty_u8(x) instead of recreating it"
                        ),
                    ));
                }
                let via_machine = matches!(&func.kind, PyExprKind::Attr(..));
                let (info, initial_duty) =
                    self.parse_pwm_constructor(args, kwargs, line, via_machine)?;
                self.pwms.insert(name.to_string(), info);
                // The one-time Timer2 setup is inserted at the
                // start of main once translation knows every
                // channel; the initial duty (if any) runs here,
                // where the constructor sits.
                return match initial_duty {
                    Some((is_u16, duty_expr)) => {
                        Ok(vec![self.pwm_duty_stmt(info, is_u16, &duty_expr, scope)?])
                    }
                    None => Ok(Vec::new()),
                };
            }
        }
        // otro = sensor  (ADC alias, same channel)
        if let PyExprKind::Name(other) = &expr.kind {
            if let Some(&analog) = self.adcs.get(other) {
                if scope.params.contains(name)
                    || self.declared.contains(name)
                    || self.pins.contains_key(name)
                    || self.pwms.contains_key(name)
                {
                    return Err(err(
                        line,
                        format!("'{name}' is already taken; use another name for the ADC"),
                    ));
                }
                self.adcs.insert(name.to_string(), analog);
                return Ok(Vec::new());
            }
        }
        // led2 = led  (pin alias, no new PinMode needed)
        if let PyExprKind::Name(other) = &expr.kind {
            if let Some(&(pin, output)) = self.pins.get(other) {
                if scope.params.contains(name)
                    || self.declared.contains(name)
                    || self.adcs.contains_key(name)
                    || self.pwms.contains_key(name)
                {
                    return Err(err(
                        line,
                        format!("'{name}' is already taken; use another name for the pin"),
                    ));
                }
                self.pins.insert(name.to_string(), (pin, output));
                return Ok(Vec::new());
            }
        }
        // otro = motor  (PWM alias, same channel)
        if let PyExprKind::Name(other) = &expr.kind {
            if let Some(&info) = self.pwms.get(other) {
                if scope.params.contains(name)
                    || self.declared.contains(name)
                    || self.pins.contains_key(name)
                    || self.adcs.contains_key(name)
                {
                    return Err(err(
                        line,
                        format!("'{name}' is already taken; use another name for the PWM"),
                    ));
                }
                self.pwms.insert(name.to_string(), info);
                return Ok(Vec::new());
            }
        }
        if self.pins.contains_key(name) {
            return Err(err(
                line,
                format!(
                    "'{name}' is a pin; write it with {name}.on() / \
                     {name}.off() / {name}.value(0|1)"
                ),
            ));
        }
        if self.adcs.contains_key(name) {
            return Err(err(
                line,
                format!(
                    "'{name}' is an ADC; read it with {name}.read()"
                ),
            ));
        }
        if self.pwms.contains_key(name) {
            return Err(err(
                line,
                format!(
                    "'{name}' is a PWM; drive it with {name}.duty_u8(x) \
                     or {name}.duty_u16(x)"
                ),
            ));
        }

        // Translate the value before marking the name available, so
        // `x = x + 1` as a first assignment is an undefined error.
        let value = self.expr(expr, scope)?;
        let stmt = if scope.params.contains(name) || self.declared.contains(name) {
            Stmt::Assign { name: name.to_string(), expr: value }
        } else {
            self.declared.insert(name.to_string());
            Stmt::Let { name: name.to_string(), init: Some(value) }
        };
        scope.available.insert(name.to_string());
        Ok(vec![stmt])
    }

    fn aug_assign(
        &mut self,
        name: &str,
        op: PyBinOp,
        expr: &PyExpr,
        line: usize,
        scope: &mut Scope,
    ) -> Result<Vec<Stmt>, String> {
        check_user_name(name, line)?;
        if self.pins.contains_key(name) {
            return Err(err(
                line,
                format!("'{name}' is a pin; it cannot be used with augmented assignment"),
            ));
        }
        if self.adcs.contains_key(name) {
            return Err(err(
                line,
                format!("'{name}' is an ADC; it cannot be used with augmented assignment"),
            ));
        }
        if self.pwms.contains_key(name) {
            return Err(err(
                line,
                format!("'{name}' is a PWM; it cannot be used with augmented assignment"),
            ));
        }
        if !scope.params.contains(name) && !scope.available.contains(name) {
            return Err(err(
                line,
                format!("undefined variable '{name}' (assign it first: {name} = 0)"),
            ));
        }
        // x += e  ==  x = x + e, built as a synthetic expression so
        // multiplication-by-constant etc. share one code path.
        let synthetic = PyExpr {
            kind: PyExprKind::Bin(
                Box::new(PyExpr {
                    kind: PyExprKind::Name(name.to_string()),
                    line,
                }),
                op,
                Box::new(expr.clone()),
            ),
            line,
        };
        let value = self.expr(&synthetic, scope)?;
        Ok(vec![Stmt::Assign { name: name.to_string(), expr: value }])
    }

    fn for_stmt(
        &mut self,
        var: &str,
        iter: &PyExpr,
        body: &[PyStmt],
        line: usize,
        scope: &mut Scope,
    ) -> Result<Vec<Stmt>, String> {
        check_user_name(var, line)?;
        if self.pins.contains_key(var)
            || self.adcs.contains_key(var)
            || self.pwms.contains_key(var)
            || self.functions.contains_key(var)
        {
            return Err(err(
                line,
                format!("'{var}' is already a pin/ADC/PWM/function; use another loop variable"),
            ));
        }
        if scope.active_for.iter().any(|active| active == var) {
            return Err(err(
                line,
                format!(
                    "loop variable '{var}' is already used by the enclosing for; \
                     use a different name"
                ),
            ));
        }
        let args = match &iter.kind {
            PyExprKind::Call { func, args, kwargs }
                if matches!(&func.kind, PyExprKind::Name(name) if name == "range") =>
            {
                self.reject_kwargs(kwargs, line, "range")?;
                args
            }
            _ => {
                return Err(err(
                    line,
                    "for loops only support range(...): \
                     for i in range(5): or for i in range(1, 5):",
                ));
            }
        };
        // range(256) / range(a, 256): the one bound past u8, for
        // ramps over the whole 0..=255 range. Codegen exits when
        // the counter wraps; any other 256 is still an error.
        let end_expr = |translator: &mut Self, arg: &PyExpr| {
            if const_eval(arg) == Some(256) {
                Ok(Expr::Lit(256))
            } else {
                translator.expr(arg, scope)
            }
        };
        let (start, end) = match args.len() {
            1 => (Expr::Lit(0), end_expr(self, &args[0])?),
            2 => (self.expr(&args[0], scope)?, end_expr(self, &args[1])?),
            3 => {
                if const_eval(&args[2]) != Some(1) {
                    return Err(err(
                        args[2].line,
                        "range() step must be 1 (the counter only counts up by 1)",
                    ));
                }
                (self.expr(&args[0], scope)?, end_expr(self, &args[1])?)
            }
            _ => {
                return Err(err(
                    line,
                    "range() takes 1 or 2 arguments: range(5) or range(1, 5)",
                ));
            }
        };
        // The backend auto-declares a fresh counter; a parameter or
        // an existing variable is reused as-is.
        if !scope.params.contains(var) {
            self.declared.insert(var.to_string());
        }
        scope.available.insert(var.to_string());
        scope.active_for.push(var.to_string());
        scope.loop_depth += 1;
        let body = self.block(body, scope, false);
        scope.loop_depth -= 1;
        scope.active_for.pop();
        Ok(vec![Stmt::For {
            var: var.to_string(),
            start,
            end,
            body: body?,
        }])
    }

    /// Expression statements: pin methods, sleep, user calls.
    fn expr_stmt(&mut self, expr: &PyExpr, scope: &mut Scope) -> Result<Vec<Stmt>, String> {
        let line = expr.line;
        let PyExprKind::Call { func, args, kwargs } = &expr.kind else {
            return Err(err(
                line,
                "this expression has no effect; assign it or call something",
            ));
        };
        match &func.kind {
            PyExprKind::Name(name) => {
                if self.functions.contains_key(name) {
                    self.reject_kwargs(kwargs, line, "a user function")?;
                    let params = self.functions[name].clone();
                    if params.len() != args.len() {
                        return Err(err(
                            line,
                            format!(
                                "function '{name}' expects {} argument(s), got {}",
                                params.len(),
                                args.len()
                            ),
                        ));
                    }
                    let args = args
                        .iter()
                        .map(|arg| self.expr(arg, scope))
                        .collect::<Result<Vec<_>, _>>()?;
                    return Ok(vec![Stmt::Call { name: name.clone(), args, line }]);
                }
                if matches!(name.as_str(), "sleep" | "sleep_ms" | "sleep_us") {
                    let imported = match name.as_str() {
                        "sleep" => self.imports.sleep,
                        "sleep_ms" => self.imports.sleep_ms,
                        _ => self.imports.sleep_us,
                    };
                    if !imported {
                        return Err(self.builtin_call_error(name, line, false));
                    }
                    self.reject_kwargs(kwargs, line, "sleep")?;
                    return self.sleep_stmt(name, args, line, scope);
                }
                Err(self.builtin_call_error(name, line, false))
            }
            PyExprKind::Attr(obj, method) => {
                self.reject_kwargs(kwargs, line, "a method call")?;
                // time.sleep(...) / time.sleep_ms(...)
                if matches!(&obj.kind, PyExprKind::Name(name) if name == "time")
                    && matches!(method.as_str(), "sleep" | "sleep_ms" | "sleep_us")
                {
                    if !self.imports.time {
                        return Err(err(
                            line,
                            "time is not imported; add 'import time' at the top",
                        ));
                    }
                    return self.sleep_stmt(method, args, line, scope);
                }
                // PWM methods: motor.duty_u8(x), motor.deinit(), ...
                if let Some(info) = self.pwm_target(obj, line)? {
                    return self.pwm_method_stmt(info, method, args, line, scope);
                }
                // Direct constructor: PWM(Pin("RC2"), freq=1000).duty_u8(128)
                if let PyExprKind::Call { func: ctor, args: ctor_args, kwargs: ctor_kwargs } =
                    &obj.kind
                {
                    if self.is_pwm_constructor(ctor) {
                        let via_machine = matches!(&ctor.kind, PyExprKind::Attr(..));
                        let (info, initial_duty) = self.parse_pwm_constructor(
                            ctor_args,
                            ctor_kwargs,
                            line,
                            via_machine,
                        )?;
                        let mut stmts = Vec::new();
                        if let Some((is_u16, duty_expr)) = initial_duty {
                            stmts.push(self.pwm_duty_stmt(
                                info, is_u16, &duty_expr, scope,
                            )?);
                        }
                        stmts.extend(
                            self.pwm_method_stmt(info, method, args, line, scope)?,
                        );
                        return Ok(stmts);
                    }
                }
                // ADC read as a statement: convert and discard.
                if let Some(analog) = self.adc_target(obj, line)? {
                    let read = self.adc_read_expr(analog, method, args, line)?;
                    return Ok(vec![Stmt::Discard(read)]);
                }
                // Pin methods: led.on(), Pin("RB0", Pin.OUT).on(), ...
                if let Some((pin, output)) = self.pin_target(obj, line)? {
                    if self
                        .pwm_channels
                        .iter()
                        .any(|channel| channel.name == pin.name())
                    {
                        return Err(err(
                            line,
                            format!(
                                "pin {} is already a PWM output; it cannot \
                                 also be a digital Pin",
                                pin.name()
                            ),
                        ));
                    }
                    let mut stmts = Vec::new();
                    if matches!(&obj.kind, PyExprKind::Call { .. }) {
                        // Direct constructor: set the mode first.
                        stmts.push(Stmt::PinMode { pin, output });
                    }
                    stmts.extend(self.pin_method(pin, output, method, args, line, scope)?);
                    return Ok(stmts);
                }
                if let PyExprKind::Name(name) = &obj.kind {
                    if !self.pins.contains_key(name)
                        && !scope.available.contains(name)
                        && !scope.params.contains(name)
                    {
                        return Err(err(
                            line,
                            format!(
                                "undefined name '{name}' (is it a pin, ADC or PWM? \
                                 create it first: {name} = Pin(\"RB0\", Pin.OUT), \
                                 {name} = ADC(Pin(\"RA0\")) or \
                                 {name} = PWM(Pin(\"RC2\"), freq=1000))"
                            ),
                        ));
                    }
                    return Err(err(
                        line,
                        format!(
                            "'{name}' is not a pin, ADC or PWM, so it has no method '.{method}()'"
                        ),
                    ));
                }
                Err(err(line, "this expression is not callable"))
            }
            _ => Err(err(line, "this expression is not callable")),
        }
    }

    fn pin_method(
        &mut self,
        pin: Pin,
        output: bool,
        method: &str,
        args: &[PyExpr],
        line: usize,
        scope: &Scope,
    ) -> Result<Vec<Stmt>, String> {
        let write = |value: u32| vec![Stmt::PinWrite { pin, value }];
        match method {
            "on" | "off" | "toggle" => {
                if !args.is_empty() {
                    return Err(err(line, format!(".{method}() takes no arguments")));
                }
                if !output {
                    return Err(err(
                        line,
                        format!(
                            "pin {} is an input (Pin.IN); .{method}() needs Pin.OUT",
                            pin.name()
                        ),
                    ));
                }
                Ok(match method {
                    "on" => write(1),
                    "off" => write(0),
                    _ => vec![Stmt::If {
                        cond: Cond::Cmp(Expr::PinRead(pin), CmpOp::Eq, Expr::Lit(1)),
                        then: write(0),
                        els: write(1),
                    }],
                })
            }
            "value" => {
                if args.is_empty() {
                    // Reading and discarding: harmless, emit nothing.
                    return Ok(Vec::new());
                }
                if args.len() > 1 {
                    return Err(err(line, ".value() takes at most one argument"));
                }
                if !output {
                    return Err(err(
                        line,
                        format!(
                            "pin {} is an input (Pin.IN); .value(x) needs Pin.OUT",
                            pin.name()
                        ),
                    ));
                }
                if let Some(value) = const_eval(&args[0]) {
                    return match value {
                        0 | 1 => Ok(write(value as u32)),
                        other => Err(err(
                            args[0].line,
                            format!(".value() only accepts 0 or 1, found {other}"),
                        )),
                    };
                }
                // value(expr): the backend writes literal 0/1 only,
                // so branch on the expression (evaluated once).
                let value = self.expr(&args[0], scope)?;
                Ok(vec![Stmt::If {
                    cond: Cond::Cmp(value, CmpOp::Ne, Expr::Lit(0)),
                    then: write(1),
                    els: write(0),
                }])
            }
            other => Err(self.unknown_method_error(other, line)),
        }
    }

    /// time.sleep / sleep_ms / sleep_us as statements.
    fn sleep_stmt(
        &mut self,
        kind: &str,
        args: &[PyExpr],
        line: usize,
        scope: &Scope,
    ) -> Result<Vec<Stmt>, String> {
        if args.len() != 1 {
            return Err(err(line, format!("{kind}() takes exactly one argument")));
        }
        let arg = &args[0];
        // Literal durations fold to a single backend Delay.
        let literal: Option<f64> = match &arg.kind {
            PyExprKind::Int(value) => Some(*value as f64),
            PyExprKind::Float(value) => Some(*value),
            PyExprKind::Neg(inner) => match &inner.kind {
                PyExprKind::Int(value) => Some(-(*value as f64)),
                PyExprKind::Float(value) => Some(-value),
                _ => None,
            },
            _ => None,
        };
        if let Some(value) = literal {
            if value < 0.0 {
                return Err(err(line, format!("{kind}() cannot be negative")));
            }
            let ms = match kind {
                "sleep" => (value * 1000.0).round(),
                "sleep_ms" => {
                    if value.fract() != 0.0 {
                        return Err(err(
                            line,
                            "sleep_ms() takes whole milliseconds; \
                             use time.sleep(seconds) for fractions",
                        ));
                    }
                    value
                }
                _ => {
                    // sleep_us
                    if value < 1000.0 {
                        return Err(err(
                            line,
                            "sleep_us() below 1000 is not supported: \
                             the delay resolution is 1 ms",
                        ));
                    }
                    (value / 1000.0).round()
                }
            };
            if ms > MAX_LITERAL_SLEEP_MS as f64 {
                return Err(err(
                    line,
                    format!(
                        "literal sleep over {} seconds is not supported; \
                         loop instead: for i in range(n): time.sleep(1)",
                        MAX_LITERAL_SLEEP_MS / 1000
                    ),
                ));
            }
            return Ok(vec![Stmt::Delay { ms: ms as u32 }]);
        }
        // Variable durations loop with the hidden counter. The bound
        // is evaluated once by the backend for; each pass delays
        // 1 s (sleep) or 1 ms (sleep_ms), approximately like all
        // delays here.
        if kind == "sleep_us" {
            return Err(err(
                line,
                "sleep_us() only accepts a literal; use sleep_ms(variable)",
            ));
        }
        let end = self.expr(arg, scope)?;
        self.declared.insert(SLEEP_COUNTER.to_string());
        Ok(vec![Stmt::For {
            var: SLEEP_COUNTER.to_string(),
            start: Expr::Lit(0),
            end,
            body: vec![Stmt::Delay {
                ms: if kind == "sleep" { 1000 } else { 1 },
            }],
        }])
    }
}

/// Names assigned at the top level (module scope), including inside
/// top-level if/while/for bodies but not inside defs. Functions may
/// read these globals.
fn collect_globals(stmts: &[PyStmt], globals: &mut HashSet<String>) {
    for stmt in stmts {
        match &stmt.kind {
            PyStmtKind::Assign { name, .. } | PyStmtKind::AugAssign { name, .. } => {
                globals.insert(name.clone());
            }
            PyStmtKind::If { branches, els } => {
                for (_, body) in branches {
                    collect_globals(body, globals);
                }
                collect_globals(els, globals);
            }
            PyStmtKind::While { body, .. } => collect_globals(body, globals),
            PyStmtKind::For { var, body, .. } => {
                globals.insert(var.clone());
                collect_globals(body, globals);
            }
            _ => {}
        }
    }
}

/// Reject direct/mutual recursion: parameter slots are static, so a
/// function can never be active twice. Reports the cycle path.
fn check_recursion(defs: &[&PyStmt]) -> Result<(), String> {
    let names: HashSet<&str> = defs
        .iter()
        .filter_map(|stmt| match &stmt.kind {
            PyStmtKind::Def { name, .. } => Some(name.as_str()),
            _ => None,
        })
        .collect();

    fn collect_calls(stmts: &[PyStmt], names: &HashSet<&str>, out: &mut Vec<String>) {
        fn in_expr(expr: &PyExpr, names: &HashSet<&str>, out: &mut Vec<String>) {
            match &expr.kind {
                PyExprKind::Call { func, args, kwargs } => {
                    if let PyExprKind::Name(name) = &func.kind {
                        if names.contains(name.as_str()) {
                            out.push(name.clone());
                        }
                    }
                    in_expr(func, names, out);
                    for arg in args {
                        in_expr(arg, names, out);
                    }
                    for (_, value) in kwargs {
                        in_expr(value, names, out);
                    }
                }
                PyExprKind::Bin(left, _, right) | PyExprKind::BoolOp(_, left, right) => {
                    in_expr(left, names, out);
                    in_expr(right, names, out);
                }
                PyExprKind::Compare(left, _, right) => {
                    in_expr(left, names, out);
                    in_expr(right, names, out);
                }
                PyExprKind::Neg(inner) | PyExprKind::Not(inner) => in_expr(inner, names, out),
                PyExprKind::Attr(obj, _) => in_expr(obj, names, out),
                _ => {}
            }
        }
        for stmt in stmts {
            match &stmt.kind {
                PyStmtKind::Assign { expr, .. }
                | PyStmtKind::AugAssign { expr, .. }
                | PyStmtKind::ExprStmt(expr) => in_expr(expr, names, out),
                PyStmtKind::If { branches, els } => {
                    for (cond, body) in branches {
                        in_expr(cond, names, out);
                        collect_calls(body, names, out);
                    }
                    collect_calls(els, names, out);
                }
                PyStmtKind::While { cond, body } => {
                    in_expr(cond, names, out);
                    collect_calls(body, names, out);
                }
                PyStmtKind::For { iter, body, .. } => {
                    in_expr(iter, names, out);
                    collect_calls(body, names, out);
                }
                PyStmtKind::Return(Some(expr)) => in_expr(expr, names, out),
                _ => {}
            }
        }
    }

    let mut graph: HashMap<&str, Vec<String>> = HashMap::new();
    let mut def_lines: HashMap<&str, usize> = HashMap::new();
    for stmt in defs {
        if let PyStmtKind::Def { name, body, .. } = &stmt.kind {
            let mut calls = Vec::new();
            collect_calls(body, &names, &mut calls);
            graph.insert(name.as_str(), calls);
            def_lines.insert(name.as_str(), stmt.line);
        }
    }

    fn visit<'a>(
        name: &'a str,
        graph: &HashMap<&'a str, Vec<String>>,
        state: &mut HashMap<&'a str, u8>, // 1 = in stack, 2 = done
        stack: &mut Vec<&'a str>,
    ) -> Result<(), Vec<String>> {
        state.insert(name, 1);
        stack.push(name);
        if let Some(callees) = graph.get(name) {
            for callee in callees {
                match state.get(callee.as_str()).copied().unwrap_or(0) {
                    1 => {
                        let start = stack.iter().position(|n| *n == callee.as_str()).unwrap();
                        let mut cycle: Vec<String> =
                            stack[start..].iter().map(|n| n.to_string()).collect();
                        cycle.push(callee.clone());
                        return Err(cycle);
                    }
                    0 => visit(
                        // The callee name lives in the graph keys.
                        graph.keys().find(|k| **k == callee.as_str()).unwrap(),
                        graph,
                        state,
                        stack,
                    )?,
                    _ => {}
                }
            }
        }
        stack.pop();
        state.insert(name, 2);
        Ok(())
    }

    let mut state: HashMap<&str, u8> = HashMap::new();
    let mut stack: Vec<&str> = Vec::new();
    for name in graph.keys() {
        if state.get(name).copied().unwrap_or(0) == 0 {
            if let Err(cycle) = visit(name, &graph, &mut state, &mut stack) {
                let line = def_lines[cycle[0].as_str()];
                return Err(err(
                    line,
                    format!(
                        "recursion is not supported: {}",
                        cycle.join(" -> ")
                    ),
                ));
            }
        }
    }
    Ok(())
}

fn translate(stmts: &[PyStmt]) -> Result<Program, String> {
    let mut translator = Translator {
        functions: HashMap::new(),
        pins: HashMap::new(),
        adcs: HashMap::new(),
        pwms: HashMap::new(),
        adc_channels: Vec::new(),
        pwm_channels: Vec::new(),
        pwm_config: None,
        declared: HashSet::new(),
        imports: Imports::default(),
    };

    // Collect top-level defs first: a def may appear before
    // or after the code that calls it, and bodies are emitted after
    // main. Imports are also pre-scanned so function bodies see the
    // final import state; main still enforces use-after-import.
    let mut defs: Vec<&PyStmt> = Vec::new();
    let mut final_imports = Imports::default();
    for stmt in stmts {
        match &stmt.kind {
            PyStmtKind::Def { name, params, .. } => {
                check_user_name(name, stmt.line)?;
                for param in params {
                    check_user_name(param, stmt.line)?;
                }
                if translator.functions.contains_key(name) {
                    return Err(err(
                        stmt.line,
                        format!("function '{name}' is already defined"),
                    ));
                }
                translator.functions.insert(name.clone(), params.clone());
                defs.push(stmt);
            }
            PyStmtKind::Import(import) => final_imports.apply(import, stmt.line)?,
            _ => {}
        }
    }
    check_recursion(&defs)?;

    let mut globals = HashSet::new();
    collect_globals(stmts, &mut globals);
    // A pin name is not a variable global, even though collect_globals
    // saw the assignment; functions resolve pins through the pin map.
    // (Removed after main translation, once pins are known.)

    // Main first, in source order, so undefined-variable and
    // use-before-import errors point at the real line.
    let mut main_scope = Scope {
        in_function: false,
        params: HashSet::new(),
        available: HashSet::new(),
        active_for: Vec::new(),
        loop_depth: 0,
    };
    let mut body = translator.block(stmts, &mut main_scope, true)?;
    for pin_name in translator.pins.keys() {
        globals.remove(pin_name);
    }
    for adc_name in translator.adcs.keys() {
        globals.remove(adc_name);
    }
    for pwm_name in translator.pwms.keys() {
        globals.remove(pwm_name);
    }

    // Then each function body, with globals and the final imports
    // visible, and a private copy of the pin map (a pin created
    // inside one function does not leak into the next).
    let main_pins = translator.pins.clone();
    let main_adcs = translator.adcs.clone();
    let main_pwms = translator.pwms.clone();
    let mut functions = Vec::new();
    for stmt in defs {
        let PyStmtKind::Def { name, params, body } = &stmt.kind else {
            unreachable!("defs only holds Def statements")
        };
        translator.pins = main_pins.clone();
        translator.adcs = main_adcs.clone();
        translator.pwms = main_pwms.clone();
        translator.imports = final_imports.clone();
        let mut scope = Scope {
            in_function: true,
            params: params.iter().cloned().collect(),
            available: globals.clone(),
            active_for: Vec::new(),
            loop_depth: 0,
        };
        let body = translator.block(body, &mut scope, false)?;
        functions.push(Function {
            name: name.clone(),
            params: params.clone(),
            body,
            line: stmt.line,
        });
    }

    // One-time PWM setup at the very start of main, now that
    // every channel the program drives (main + functions) is
    // known. Programs without PWM get no setup statement, so
    // their .hex is unchanged. (Inserted before the ADC setup
    // below, which then lands in front of it; the two modules
    // are independent, so the order does not matter.)
    if let Some(config) = translator.pwm_config {
        body.insert(
            0,
            Stmt::PwmSetup {
                prescaler: config.prescaler,
                pr2: config.pr2,
                freq_requested: config.freq_requested,
                freq_actual_millihz: config.freq_actual_millihz,
                channels: translator.pwm_channels.clone(),
            },
        );
    }

    // One-time ADC setup at the very start of main, now that every
    // channel the program reads (main + functions) is known: the
    // PCFG choice depends on the whole set. Programs without ADC
    // get no setup statement, so their .hex is unchanged.
    if !translator.adc_channels.is_empty() {
        let used_mask = translator
            .adc_channels
            .iter()
            .fold(0u8, |mask, pin| mask | (1 << pin.channel));
        let (pcfg, analog_mask) = choose_pcfg(used_mask);
        body.insert(
            0,
            Stmt::AdcSetup {
                pcfg,
                pins: translator.adc_channels.clone(),
                analog_mask,
            },
        );
    }

    Ok(Program { body, functions })
}

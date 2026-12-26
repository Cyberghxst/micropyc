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

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::ast::{
    AnalogPin, BinOp, CallArg, CmpOp, Cond, Expr, Expr16, Function, Pin, Port, Program,
    PwmChannel, PwmDuty, ShiftDir, Stmt,
};

/// Parse Python-style source into the shared AST. Imports of user
/// modules are resolved relative to the current directory and to
/// `lib/` folders (see the module system below); the built-in
/// standard library (`lib/leds.py`) also works from memory, which
/// is what the IDE uses.
pub fn parse_python(source: &str) -> Result<Program, String> {
    parse_python_named(source, "", None)
}

/// Parse a `.py` file, resolving its imports relative to the
/// file's own directory first.
pub fn parse_python_file(path: &Path) -> Result<Program, String> {
    let source = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let dir = path.parent().map(|d| d.to_path_buf());
    parse_python_named(&source, &path.display().to_string(), dir)
}

fn parse_python_named(
    source: &str,
    display: &str,
    main_dir: Option<PathBuf>,
) -> Result<Program, String> {
    let mut loader = Loader::new(main_dir);
    let main = loader.load_main(source, display)?;
    let merged = loader.merge(main)?;
    let program = translate(&merged)?;
    set_current_file("");
    Ok(program)
}

thread_local! {
    /// File whose code is being parsed/translated right now, for
    /// `file: line N:` errors. Empty for unnamed source (IDE text
    /// before any file is involved), where errors keep the plain
    /// `line N:` shape.
    static CURRENT_FILE: RefCell<String> = const { RefCell::new(String::new()) };
}

fn set_current_file(file: &str) {
    CURRENT_FILE.with(|current| *current.borrow_mut() = file.to_string());
}

// ---------------------------------------------------------------------------
// Lexer
// ---------------------------------------------------------------------------

/// One piece of an f-string literal as lexed: literal text
/// (escapes already resolved, `{{`/`}}` folded) or an
/// interpolation whose expression source and format spec the
/// parser turns into a real expression.
#[derive(Debug, Clone, PartialEq)]
enum FStrPart {
    Lit(String),
    Expr { source: String, spec: Option<String> },
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Ident(String),
    Int(i64),
    Float(f64),
    Str(String),
    FStr(Vec<FStrPart>),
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
    CURRENT_FILE.with(|current| {
        let file = current.borrow();
        if file.is_empty() {
            format!("line {line}: {message}")
        } else {
            format!("{file}: line {line}: {message}")
        }
    })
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

/// One escape sequence: `chars[i]` is the character after the
/// backslash. Returns the decoded character and the index just
/// past the escape.
fn lex_escape(chars: &[char], i: usize, line: usize) -> Result<(char, usize), String> {
    match chars.get(i) {
        None => Err(err(line, "unterminated string")),
        Some('n') => Ok(('\n', i + 1)),
        Some('t') => Ok(('\t', i + 1)),
        Some('r') => Ok(('\r', i + 1)),
        Some('0') => Ok(('\0', i + 1)),
        Some('\\') => Ok(('\\', i + 1)),
        Some('\'') => Ok(('\'', i + 1)),
        Some('"') => Ok(('"', i + 1)),
        Some('x') => {
            // \xNN: one raw byte, exactly two hex digits.
            let hex: String = chars.iter().skip(i + 1).take(2).collect();
            let byte = u8::from_str_radix(&hex, 16)
                .ok()
                .filter(|_| hex.len() == 2)
                .ok_or_else(|| {
                    err(
                        line,
                        "invalid \\x escape: write two hex digits, e.g. \\x41",
                    )
                })?;
            Ok((byte as char, i + 3))
        }
        Some(&other) => Err(err(
            line,
            format!(
                "unknown escape '\\{other}' in string; supported: \
                 \\n \\t \\r \\0 \\\\ \\' \\\" \\xNN"
            ),
        )),
    }
}

/// Lex an f-string body: `chars[i]` is the opening quote.
/// Literal pieces get the usual escapes plus `{{` / `}}` for
/// literal braces; `{expr}` and `{expr:spec}` interpolations
/// keep their source for the parser. Braces and brackets nest
/// inside an interpolation, and a quoted string inside one may
/// use either quote character.
fn lex_fstring(
    chars: &[char],
    start: usize,
    line: usize,
) -> Result<(Tok, usize), String> {
    let quote = chars[start];
    if chars.get(start + 1) == Some(&quote)
        && chars.get(start + 2) == Some(&quote)
    {
        return Err(err(
            line,
            "triple-quoted f-strings are not supported; use a \
             one-line f-string with \\n escapes",
        ));
    }
    let mut i = start + 1;
    let mut parts: Vec<FStrPart> = Vec::new();
    let mut literal = String::new();
    loop {
        match chars.get(i) {
            None => return Err(err(line, "unterminated f-string")),
            Some(&ch) if ch == quote => {
                i += 1;
                break;
            }
            Some('\\') => {
                let (decoded, next) = lex_escape(chars, i + 1, line)?;
                literal.push(decoded);
                i = next;
            }
            Some('{') if chars.get(i + 1) == Some(&'{') => {
                literal.push('{');
                i += 2;
            }
            Some('}') if chars.get(i + 1) == Some(&'}') => {
                literal.push('}');
                i += 2;
            }
            Some('}') => {
                return Err(err(
                    line,
                    "single '}' in f-string; write '}}' for a \
                     literal brace",
                ));
            }
            Some('{') => {
                if !literal.is_empty() {
                    parts.push(FStrPart::Lit(std::mem::take(&mut literal)));
                }
                i += 1; // past '{'
                let mut source = String::new();
                let mut spec: Option<String> = None;
                // Nesting inside the interpolation: brackets and
                // braces nest, a ':' at depth 0 starts the
                // format spec, '}' at depth 0 ends it.
                let mut depth = 0usize;
                let mut inner_quote: Option<char> = None;
                loop {
                    match chars.get(i) {
                        None => {
                            return Err(err(
                                line,
                                "unterminated f-string interpolation: \
                                 missing '}'",
                            ));
                        }
                        Some(&ch) => {
                            if let Some(open) = inner_quote {
                                if ch == '\\' {
                                    source.push(ch);
                                    if let Some(&next) = chars.get(i + 1) {
                                        source.push(next);
                                        i += 2;
                                    } else {
                                        i += 1;
                                    }
                                    continue;
                                }
                                if ch == open {
                                    inner_quote = None;
                                }
                                source.push(ch);
                                i += 1;
                                continue;
                            }
                            match ch {
                                '"' | '\'' => {
                                    inner_quote = Some(ch);
                                    source.push(ch);
                                    i += 1;
                                }
                                '(' | '[' | '{' => {
                                    depth += 1;
                                    source.push(ch);
                                    i += 1;
                                }
                                ')' | ']' => {
                                    depth = depth.saturating_sub(1);
                                    source.push(ch);
                                    i += 1;
                                }
                                '}' if depth == 0 => {
                                    i += 1;
                                    break;
                                }
                                '}' => {
                                    depth -= 1;
                                    source.push(ch);
                                    i += 1;
                                }
                                ':' if depth == 0 && spec.is_none() => {
                                    spec = Some(String::new());
                                    i += 1;
                                }
                                '!' if depth == 0
                                    && spec.is_none()
                                    && chars.get(i + 1) != Some(&'=') =>
                                {
                                    return Err(err(
                                        line,
                                        "f-string conversions (!r, !s, \
                                         !a) are not supported; format \
                                         the value directly: {x} / \
                                         {x:03d}",
                                    ));
                                }
                                _ => {
                                    match &mut spec {
                                        Some(spec) => spec.push(ch),
                                        None => source.push(ch),
                                    }
                                    i += 1;
                                }
                            }
                        }
                    }
                }
                if source.trim().is_empty() {
                    return Err(err(
                        line,
                        "empty f-string interpolation '{}'; write \
                         the value: {x}",
                    ));
                }
                parts.push(FStrPart::Expr { source, spec });
            }
            Some(&ch) => {
                literal.push(ch);
                i += 1;
            }
        }
    }
    if !literal.is_empty() || parts.is_empty() {
        parts.push(FStrPart::Lit(literal));
    }
    Ok((Tok::FStr(parts), i))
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
                // Triple-quoted strings would need multi-line
                // lexing; say so instead of misreading them as an
                // empty string followed by another one.
                if chars.get(i + 1) == Some(&quote)
                    && chars.get(i + 2) == Some(&quote)
                {
                    return Err(err(
                        line,
                        "triple-quoted strings are not supported; \
                         use a one-line string with \\n escapes",
                    ));
                }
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
                                None => {
                                    return Err(err(line, "unterminated string"))
                                }
                                Some('n') => value.push('\n'),
                                Some('t') => value.push('\t'),
                                Some('r') => value.push('\r'),
                                Some('0') => value.push('\0'),
                                Some('\\') => value.push('\\'),
                                Some('\'') => value.push('\''),
                                Some('"') => value.push('"'),
                                Some('x') => {
                                    // \xNN: one raw byte, exactly
                                    // two hex digits like Python.
                                    let hex: String = chars
                                        .iter()
                                        .skip(i + 1)
                                        .take(2)
                                        .collect();
                                    let byte = u8::from_str_radix(&hex, 16)
                                        .ok()
                                        .filter(|_| hex.len() == 2)
                                        .ok_or_else(|| {
                                            err(
                                                line,
                                                "invalid \\x escape: write \
                                                 two hex digits, e.g. \\x41",
                                            )
                                        })?;
                                    value.push(byte as char);
                                    i += 2;
                                }
                                Some(&other) => {
                                    return Err(err(
                                        line,
                                        format!(
                                            "unknown escape '\\{other}' in \
                                             string; supported: \\n \\t \
                                             \\r \\0 \\\\ \\' \\\" \\xNN"
                                        ),
                                    ));
                                }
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
                let word: String = chars[start..i].iter().collect();
                // String prefixes glued to a quote: f"..." is an
                // f-string; b"..." / r"..." have no meaning here
                // and get a clear error instead of a parse error.
                if word.len() <= 2
                    && word.chars().all(|ch| "fFbBrR".contains(ch))
                    && matches!(chars.get(i), Some('"' | '\''))
                {
                    if word.eq_ignore_ascii_case("f") {
                        let (tok, next) = lex_fstring(&chars, i, line)?;
                        push(tokens, tok);
                        i = next;
                        continue;
                    }
                    return Err(err(
                        line,
                        format!(
                            "string prefix '{word}' is not supported; \
                             write a plain string \"hello\" or an \
                             f-string f\"value: {{x}}\""
                        ),
                    ));
                }
                push(tokens, Tok::Ident(word));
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
                // Three-character operators first (`<<=`, `//=`),
                // then two-character ones, then single ones.
                let three: String = chars[i..].iter().take(3).collect();
                let op3 = match three.as_str() {
                    "<<=" => Some("<<="),
                    ">>=" => Some(">>="),
                    "//=" => Some("//="),
                    "**=" => Some("**="),
                    _ => None,
                };
                if let Some(op) = op3 {
                    push(tokens, Tok::Op(op));
                    i += 3;
                    continue;
                }
                let two: String = chars[i..].iter().take(2).collect();
                let op = match two.as_str() {
                    "==" => Some("=="),
                    "!=" => Some("!="),
                    "<=" => Some("<="),
                    ">=" => Some(">="),
                    "<<" => Some("<<"),
                    ">>" => Some(">>"),
                    "//" => Some("//"),
                    "+=" => Some("+="),
                    "-=" => Some("-="),
                    "*=" => Some("*="),
                    "/=" => Some("/="),
                    "%=" => Some("%="),
                    "&=" => Some("&="),
                    "|=" => Some("|="),
                    "^=" => Some("^="),
                    "**" => Some("**"),
                    "->" => Some("->"),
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
                    '&' => "&",
                    '|' => "|",
                    '^' => "^",
                    '~' => "~",
                    ',' => ",",
                    ':' => ":",
                    '.' => ".",
                    '=' => "=",
                    '<' => "<",
                    '>' => ">",
                    ';' => ";",
                    '@' => "@",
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
    Pow,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}


#[derive(Debug, Clone)]
struct PyExpr {
    kind: PyExprKind,
    line: usize,
}

/// How one f-string interpolation is formatted: `{x}`,
/// `{x:03d}`, `{x:3d}`, `{x:x}`, `{x:04X}`, `{x:08b}`.
/// The width is a minimum, like Python: a wider value simply
/// takes more room when printing, and the fixed-size string
/// an f-string assignment builds reserves the larger of the
/// width and the widest value the type can hold.
#[derive(Debug, Clone, Copy, PartialEq)]
struct FmtSpec {
    width: Option<usize>,
    zero_pad: bool,
    kind: FmtKind,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum FmtKind {
    Dec,
    Hex,
    HexUpper,
    Bin,
}

impl FmtSpec {
    fn plain() -> Self {
        FmtSpec { width: None, zero_pad: false, kind: FmtKind::Dec }
    }

    /// Widest rendering of a value of the given width
    /// (3/5 decimal digits, 2/4 hex, 8/16 binary).
    fn max_digits(&self, is16: bool) -> usize {
        match (self.kind, is16) {
            (FmtKind::Dec, false) => 3,
            (FmtKind::Dec, true) => 5,
            (FmtKind::Hex | FmtKind::HexUpper, false) => 2,
            (FmtKind::Hex | FmtKind::HexUpper, true) => 4,
            (FmtKind::Bin, false) => 8,
            (FmtKind::Bin, true) => 16,
        }
    }

    fn max_len(&self, is16: bool) -> usize {
        self.max_digits(is16).max(self.width.unwrap_or(0))
    }

    fn base(&self) -> u32 {
        match self.kind {
            FmtKind::Dec => 10,
            FmtKind::Hex | FmtKind::HexUpper => 16,
            FmtKind::Bin => 2,
        }
    }

    fn pad_byte(&self) -> u8 {
        if self.zero_pad { b'0' } else { b' ' }
    }

    fn is_plain(&self) -> bool {
        self.width.is_none() && !self.zero_pad && self.kind == FmtKind::Dec
    }

    /// Exact Python rendering of a constant (minimum digits,
    /// padded only up to the requested width).
    fn format_exact(&self, value: u32) -> Vec<u8> {
        let text = match self.kind {
            FmtKind::Dec => format!("{value}"),
            FmtKind::Hex => format!("{value:x}"),
            FmtKind::HexUpper => format!("{value:X}"),
            FmtKind::Bin => format!("{value:b}"),
        };
        let width = self.width.unwrap_or(0);
        let mut out = Vec::new();
        for _ in text.len()..width {
            out.push(self.pad_byte());
        }
        out.extend(text.bytes());
        out
    }

    /// Fixed-size rendering: padded to the widest value the
    /// type can hold, so the length is known at compile time.
    fn format_fixed(&self, value: u32, is16: bool) -> Vec<u8> {
        let mut out = self.format_exact(value);
        let target = self.max_len(is16);
        while out.len() < target {
            out.insert(0, self.pad_byte());
        }
        out
    }
}

/// One piece of a parsed f-string.
#[derive(Debug, Clone)]
enum FPart {
    Lit(String),
    Expr(Box<PyExpr>, FmtSpec),
}

/// A decorator on a `def` inside a class: the only two that
/// exist here. Anything else is a parse error naming what is
/// supported.
#[derive(Debug, Clone, PartialEq)]
enum Decorator {
    /// `@property` — the getter.
    Property,
    /// `@name.setter` — the setter for property `name`.
    Setter(String),
}

#[derive(Debug, Clone)]
enum PyExprKind {
    Int(i64),
    Float(f64),
    Bool(bool),
    NoneLit,
    Str(String),
    /// `f"value: {x:03d}"` — literal pieces and formatted
    /// interpolations. In print/write it streams piece by
    /// piece; assigned, it builds a fixed-size string padded
    /// to the widest rendering (see the strings section).
    FString(Vec<FPart>),
    /// Internal only (never parsed): `then` when `cond` holds,
    /// else `els`. Builds the padded digits of an f-string
    /// assigned to a fixed-size string. The ternary syntax
    /// itself stays unsupported in source.
    Select {
        cond: Box<PyExpr>,
        then: Box<PyExpr>,
        els: Box<PyExpr>,
    },
    Name(String),
    Bin(Box<PyExpr>, PyBinOp, Box<PyExpr>),
    Neg(Box<PyExpr>),
    /// `~x` bitwise invert (width decided at translation).
    Invert(Box<PyExpr>),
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
    /// `[1, 2, 3]` fixed-size list literal (elements are u8).
    List(Vec<PyExpr>),
    /// `(1, 2)`, `(5,)` or bare `1, 2` tuple literal.
    Tuple(Vec<PyExpr>),
    /// `data[i]` element access.
    Index(Box<PyExpr>, Box<PyExpr>),
}

#[derive(Debug, Clone)]
struct PyStmt {
    kind: PyStmtKind,
    line: usize,
    /// Display path of the file this statement came from ("" for
    /// unnamed source), so errors can name file and line even
    /// after modules are merged into one program.
    file: String,
}

#[derive(Debug, Clone)]
enum PyImport {
    /// `import time`, `import package.module as alias`, ...
    /// Each entry is the dotted path plus the optional alias.
    Modules(Vec<(Vec<String>, Option<String>)>),
    /// `from package.module import function as alias, CONSTANT`
    /// or `from module import *` (`star`).
    Names {
        module: Vec<String>,
        names: Vec<(String, Option<String>)>,
        star: bool,
    },
}

#[derive(Debug, Clone)]
enum PyStmtKind {
    Import(PyImport),
    Assign { name: String, expr: PyExpr },
    AugAssign { name: String, op: PyBinOp, expr: PyExpr },
    /// `obj.field = expr` (class fields; anything else is an
    /// error during class desugaring).
    AssignAttr { obj: PyExpr, attr: String, expr: PyExpr },
    AugAssignAttr { obj: PyExpr, attr: String, op: PyBinOp, expr: PyExpr },
    /// `data[i] = expr` / `obj.field[i] = expr`.
    AssignIndex { obj: PyExpr, index: PyExpr, expr: PyExpr },
    AugAssignIndex { obj: PyExpr, index: PyExpr, op: PyBinOp, expr: PyExpr },
    /// `a, b = point` / `a, b = 1, 2` unpacking into plain names.
    AssignTuple { names: Vec<String>, expr: PyExpr },
    ExprStmt(PyExpr),
    If { branches: Vec<(PyExpr, Vec<PyStmt>)>, els: Vec<PyStmt> },
    While { cond: PyExpr, body: Vec<PyStmt> },
    For { var: String, iter: PyExpr, body: Vec<PyStmt> },
    Def {
        name: String,
        params: Vec<String>,
        /// Per-parameter width annotation (`x: u16` = true). A
        /// default past 255 (`wait=1000`) also makes it u16.
        param16: Vec<bool>,
        /// Per-parameter default value, when written
        /// (`def blink(times=3, wait=200):`). Defaults are
        /// constants (a number, True/False, or a string for an
        /// `__init__` field); call sites fill them in.
        defaults: Vec<Option<PyExpr>>,
        /// Return annotation (`-> u16`); a u16 return value is
        /// also inferred during translation when unannotated.
        return16: bool,
        /// `@property` / `@name.setter` lines above the def.
        /// Only meaningful inside a class; anywhere else they
        /// are an error during translation.
        decorators: Vec<Decorator>,
        body: Vec<PyStmt>,
    },
    /// `class Name:` / `class Name(Base):` with only `def`
    /// methods inside (checked during desugaring). The base is
    /// a name or dotted name (`module.Base`); single inheritance
    /// only, resolved after modules are merged.
    Class {
        name: String,
        base: Option<PyExpr>,
        body: Vec<PyStmt>,
    },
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
    file: String,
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
            Tok::FStr(_) => "an f-string".to_string(),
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
        if self.peek() == &Tok::Op("@") {
            // Decorator lines above a def: only @property and
            // @name.setter exist here, and only inside a class
            // (checked when classes are collected; a decorated
            // top-level def errors during translation).
            let mut decorators = Vec::new();
            while self.peek() == &Tok::Op("@") {
                let deco_line = self.line();
                self.bump(); // @
                let name = self.expect_name("a decorator name")?;
                if self.accept_op(".") {
                    let attr = self.expect_name("a decorator attribute")?;
                    if attr == "setter" {
                        decorators.push(Decorator::Setter(name));
                    } else {
                        return Err(err(
                            deco_line,
                            format!(
                                "decorator '@{name}.{attr}' is not \
                                 supported; the only decorators here \
                                 are @property and @name.setter, on \
                                 methods inside a class"
                            ),
                        ));
                    }
                } else if name == "property" {
                    decorators.push(Decorator::Property);
                } else {
                    return Err(err(
                        deco_line,
                        format!(
                            "decorator '@{name}' is not supported; \
                             the only decorators here are @property \
                             and @name.setter, on methods inside a \
                             class (no @staticmethod/@classmethod: \
                             methods always take self)"
                        ),
                    ));
                }
                self.expect_newline()?;
            }
            if self.peek() != &Tok::Ident("def".to_string()) {
                return Err(err(
                    line,
                    "a decorator must be followed by a def method \
                     inside a class: @property / def percent(self):",
                ));
            }
            return Ok(vec![self.parse_def(decorators)?]);
        }
        if let Tok::Ident(word) = self.peek().clone() {
            match word.as_str() {
                "if" => return Ok(vec![self.parse_if()?]),
                "while" => return Ok(vec![self.parse_while()?]),
                "for" => return Ok(vec![self.parse_for()?]),
                "def" => return Ok(vec![self.parse_def(Vec::new())?]),
                "class" => return Ok(vec![self.parse_class()?]),
                "elif" | "else" => {
                    return Err(err(line, format!("'{word}' without a matching 'if'")));
                }
                "try" | "with" | "global" | "nonlocal" | "del"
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
        Ok(PyStmt { kind: PyStmtKind::If { branches, els }, line, file: self.file.clone() })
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
        Ok(PyStmt { kind: PyStmtKind::While { cond, body }, line, file: self.file.clone() })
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
        Ok(PyStmt { kind: PyStmtKind::For { var, iter, body }, line, file: self.file.clone() })
    }

    fn parse_def(
        &mut self,
        decorators: Vec<Decorator>,
    ) -> Result<PyStmt, String> {
        let line = self.line();
        self.bump(); // def
        let name = self.expect_name("a function name")?;
        self.expect_op("(")?;
        let mut params = Vec::new();
        let mut param16 = Vec::new();
        let mut defaults: Vec<Option<PyExpr>> = Vec::new();
        let mut seen_default: Option<String> = None;
        if self.peek() != &Tok::Op(")") {
            loop {
                if self.peek() == &Tok::Op("*") || self.peek() == &Tok::Op("**") {
                    return Err(err(
                        line,
                        "*args/**kwargs are not supported; name every \
                         parameter, with a default when it is \
                         optional: def blink(times=3, wait=200):",
                    ));
                }
                let param = self.expect_name("a parameter name")?;
                // Optional width annotation: def f(x: u16):
                let mut annotated: Option<bool> = None;
                if self.accept_op(":") {
                    annotated = Some(self.parse_width_annotation(line)?);
                }
                // Optional default value: def f(wait=200):
                // Constants only, so the call site can fill the
                // argument in without running code at def time.
                let mut default = None;
                if self.accept_op("=") {
                    let value = self.parse_expr()?;
                    validate_default(&name, &param, &value)?;
                    seen_default = Some(param.clone());
                    default = Some(value);
                } else if let Some(with_default) = &seen_default {
                    return Err(err(
                        line,
                        format!(
                            "parameter '{param}' has no default but \
                             follows '{with_default}', which has one; \
                             parameters with defaults go last: \
                             def {name}({param}, {with_default}=...):"
                        ),
                    ));
                }
                // A default past 255 makes the parameter u16,
                // like assigning a big literal declares a u16.
                let default16 = default
                    .as_ref()
                    .and_then(const_eval)
                    .is_some_and(|value| value > 255);
                let is16 = match annotated {
                    Some(true) => true,
                    Some(false) if default16 => {
                        return Err(err(
                            line,
                            format!(
                                "parameter '{param}' is annotated u8 \
                                 but its default does not fit in u8 \
                                 (0..=255); annotate it u16 or use a \
                                 smaller default"
                            ),
                        ));
                    }
                    Some(false) => false,
                    None => default16,
                };
                if params.contains(&param) {
                    return Err(err(
                        line,
                        format!("duplicate parameter '{param}' in function '{name}'"),
                    ));
                }
                params.push(param);
                param16.push(is16);
                defaults.push(default);
                if !self.accept_op(",") {
                    break;
                }
                if self.peek() == &Tok::Op(")") {
                    break; // trailing comma
                }
            }
        }
        self.expect_op(")")?;
        // Optional return annotation: def f(x) -> u16:
        let mut return16 = false;
        if self.accept_op("->") {
            return16 = self.parse_width_annotation(line)?;
        }
        self.expect_op(":")?;
        let body = self.parse_suite(line)?;
        Ok(PyStmt {
            kind: PyStmtKind::Def {
                name,
                params,
                param16,
                defaults,
                return16,
                decorators,
                body,
            },
            line,
            file: self.file.clone(),
        })
    }

    /// A width annotation after `:` or `->`: only `u8` / `u16`
    /// exist here. Returns true for u16.
    fn parse_width_annotation(&mut self, line: usize) -> Result<bool, String> {
        let name = self.expect_name("a width annotation (u8 or u16)")?;
        match name.as_str() {
            "u8" => Ok(false),
            "u16" => Ok(true),
            other => Err(err(
                line,
                format!(
                    "annotation '{other}' is not supported; widths here \
                     are u8 (0..=255) and u16 (0..=65535): \
                     def f(x: u16) -> u16:"
                ),
            )),
        }
    }

    fn parse_class(&mut self) -> Result<PyStmt, String> {
        let line = self.line();
        self.bump(); // class
        let name = self.expect_name("a class name")?;
        let mut base = None;
        if self.accept_op("(") {
            if !self.accept_op(")") {
                // `class Led(metaclass=...)`: keyword bases are
                // not a thing here.
                if let Tok::Ident(word) = self.peek().clone() {
                    if self.peek2() == &Tok::Op("=") {
                        return Err(err(
                            line,
                            format!(
                                "keyword arguments in a class header \
                                 ('{word}=...') are not supported; \
                                 write 'class {name}(Base):' with a \
                                 single base class"
                            ),
                        ));
                    }
                }
                let base_expr = self.parse_expr()?;
                if !matches!(
                    base_expr.kind,
                    PyExprKind::Name(_) | PyExprKind::Attr(_, _)
                ) {
                    return Err(err(
                        line,
                        "the base class must be a class name: \
                         'class Led(Device):' or \
                         'class Led(module.Device):'",
                    ));
                }
                base = Some(base_expr);
                if self.accept_op(",") {
                    if !self.accept_op(")") {
                        return Err(err(
                            line,
                            "multiple inheritance is not supported; \
                             a class has a single base class: \
                             'class Led(Device):'",
                        ));
                    }
                } else {
                    self.expect_op(")")?;
                }
            }
        }
        self.expect_op(":")?;
        let body = self.parse_suite(line)?;
        Ok(PyStmt {
            kind: PyStmtKind::Class { name, base, body },
            line,
            file: self.file.clone(),
        })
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
                    return Ok(vec![PyStmt { kind: PyStmtKind::Return(expr), line, file: self.file.clone() }]);
                }
                "pass" => {
                    self.bump();
                    return Ok(vec![PyStmt { kind: PyStmtKind::Pass, line, file: self.file.clone() }]);
                }
                "break" => {
                    self.bump();
                    return Ok(vec![PyStmt { kind: PyStmtKind::Break, line, file: self.file.clone() }]);
                }
                "continue" => {
                    self.bump();
                    return Ok(vec![PyStmt { kind: PyStmtKind::Continue, line, file: self.file.clone() }]);
                }
                "if" | "while" | "for" | "def" | "class" => {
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
        // Unpacking targets: `a, b = ...` (also `(a, b) = ...`,
        // which the atom parser returns as a Tuple of names).
        let unpack_names: Option<Vec<String>> = match &lhs.kind {
            PyExprKind::Tuple(items)
                if items.iter().all(|item| matches!(item.kind, PyExprKind::Name(_))) =>
            {
                Some(
                    items
                        .iter()
                        .map(|item| match &item.kind {
                            PyExprKind::Name(name) => name.clone(),
                            _ => unreachable!(),
                        })
                        .collect(),
                )
            }
            _ => None,
        };
        if self.peek() == &Tok::Op(",") && unpack_names.is_none() {
            // `a, b = ...`: the first name was parsed as a plain
            // expression; collect the rest of the target list.
            if let PyExprKind::Name(first) = &lhs.kind {
                let mut names = vec![first.clone()];
                while self.accept_op(",") {
                    if self.peek() == &Tok::Op("=") {
                        break; // trailing comma: `a, = point`
                    }
                    names.push(self.expect_name("a variable name to unpack into")?);
                }
                if self.peek() != &Tok::Op("=") {
                    return Err(err(
                        line,
                        "expected '=' after the unpacking targets",
                    ));
                }
                self.bump(); // =
                let expr = self.parse_expr()?;
                let expr = self.maybe_bare_tuple(expr)?;
                return Ok(vec![PyStmt {
                    kind: PyStmtKind::AssignTuple { names, expr },
                    line,
                    file: self.file.clone(),
                }]);
            }
            return Err(err(line, "invalid unpacking target"));
        }
        // Annotated assignment: `x: u16 = 0`, `x: u16` (starts
        // at 0), `self.total: u16 = 0`. Desugars to the explicit
        // conversion call, so width rules live in one place.
        if self.peek() == &Tok::Op(":")
            && matches!(lhs.kind, PyExprKind::Name(_) | PyExprKind::Attr(..))
        {
            self.bump(); // :
            let is16 = self.parse_width_annotation(line)?;
            let value = if self.accept_op("=") {
                self.parse_expr()?
            } else {
                PyExpr { kind: PyExprKind::Int(0), line }
            };
            let expr = PyExpr {
                kind: PyExprKind::Call {
                    func: Box::new(PyExpr {
                        kind: PyExprKind::Name(
                            if is16 { "u16" } else { "u8" }.to_string(),
                        ),
                        line,
                    }),
                    args: vec![value],
                    kwargs: Vec::new(),
                },
                line,
            };
            let kind = match lhs.kind {
                PyExprKind::Name(name) => PyStmtKind::Assign { name, expr },
                PyExprKind::Attr(obj, attr) => {
                    PyStmtKind::AssignAttr { obj: *obj, attr, expr }
                }
                _ => unreachable!("checked above"),
            };
            return Ok(vec![PyStmt { kind, line, file: self.file.clone() }]);
        }
        // Assignment / augmented assignment to a plain name.
        let aug_op = match self.peek() {
            Tok::Op("+=") => Some(PyBinOp::Add),
            Tok::Op("-=") => Some(PyBinOp::Sub),
            Tok::Op("*=") => Some(PyBinOp::Mul),
            Tok::Op("/=") => Some(PyBinOp::Div),
            Tok::Op("//=") => Some(PyBinOp::FloorDiv),
            Tok::Op("%=") => Some(PyBinOp::Mod),
            Tok::Op("**=") => Some(PyBinOp::Pow),
            Tok::Op("&=") => Some(PyBinOp::BitAnd),
            Tok::Op("|=") => Some(PyBinOp::BitOr),
            Tok::Op("^=") => Some(PyBinOp::BitXor),
            Tok::Op("<<=") => Some(PyBinOp::Shl),
            Tok::Op(">>=") => Some(PyBinOp::Shr),
            _ => None,
        };
        if self.peek() == &Tok::Op("=") || aug_op.is_some() {
            let is_assign = self.peek() == &Tok::Op("=");
            self.bump();
            let expr = self.parse_expr()?;
            // Bare tuple on the right: `point = 10, 20`.
            let expr = if is_assign {
                self.maybe_bare_tuple(expr)?
            } else {
                if self.peek() == &Tok::Op(",") {
                    return Err(err(
                        line,
                        "augmented assignment takes one value, not a tuple",
                    ));
                }
                expr
            };
            let kind = match lhs.kind {
                PyExprKind::Tuple(_) if is_assign => {
                    let names = unpack_names.ok_or_else(|| {
                        err(line, "unpacking targets must be plain variable names")
                    })?;
                    PyStmtKind::AssignTuple { names, expr }
                }
                PyExprKind::Index(obj, index) => {
                    if is_assign {
                        PyStmtKind::AssignIndex { obj: *obj, index: *index, expr }
                    } else {
                        PyStmtKind::AugAssignIndex {
                            obj: *obj,
                            index: *index,
                            op: aug_op.unwrap(),
                            expr,
                        }
                    }
                }
                PyExprKind::Name(name) => {
                    if is_assign {
                        PyStmtKind::Assign { name, expr }
                    } else {
                        PyStmtKind::AugAssign { name, op: aug_op.unwrap(), expr }
                    }
                }
                // obj.field = expr / self.field += expr: class
                // fields, validated during desugaring.
                PyExprKind::Attr(obj, attr) => {
                    if is_assign {
                        PyStmtKind::AssignAttr { obj: *obj, attr, expr }
                    } else {
                        PyStmtKind::AugAssignAttr {
                            obj: *obj,
                            attr,
                            op: aug_op.unwrap(),
                            expr,
                        }
                    }
                }
                _ => {
                    return Err(err(line, "invalid assignment target"));
                }
            };
            return Ok(vec![PyStmt { kind, line, file: self.file.clone() }]);
        }
        if self.peek() == &Tok::Op(",") {
            return Err(err(
                line,
                "a bare tuple has no effect here; assign it: point = 10, 20",
            ));
        }
        Ok(vec![PyStmt { kind: PyStmtKind::ExprStmt(lhs), line, file: self.file.clone() }])
    }

    /// After parsing one expression in an assignment, fold a
    /// following `, expr, ...` into a bare tuple (`point = 10, 20`
    /// and the right side of `a, b = 1, 2`).
    fn maybe_bare_tuple(&mut self, first: PyExpr) -> Result<PyExpr, String> {
        if self.peek() != &Tok::Op(",") {
            return Ok(first);
        }
        let line = first.line;
        let mut items = vec![first];
        while self.accept_op(",") {
            if matches!(self.peek(), Tok::Newline | Tok::Eof | Tok::Op(";")) {
                break; // trailing comma: `point = (10,),` shape
            }
            items.push(self.parse_expr()?);
        }
        Ok(PyExpr { kind: PyExprKind::Tuple(items), line })
    }

    /// `import a`, `import package.module as alias`,
    /// `from package.module import function as alias, CONSTANT`,
    /// `from module import *`. Parentheses around the from-list
    /// are accepted, like Python.
    fn parse_import(&mut self) -> Result<PyStmt, String> {
        let line = self.line();
        let dotted = |parser: &mut Self| -> Result<Vec<String>, String> {
            let mut parts = vec![parser.expect_name("a module name")?];
            while parser.accept_op(".") {
                parts.push(parser.expect_name("a module name after '.'")?);
            }
            Ok(parts)
        };
        let alias = |parser: &mut Self| -> Result<Option<String>, String> {
            if parser.accept_keyword("as") {
                Ok(Some(parser.expect_name("an alias after 'as'")?))
            } else {
                Ok(None)
            }
        };
        if self.accept_keyword("import") {
            let mut modules = Vec::new();
            loop {
                let path = dotted(self)?;
                let alias = alias(self)?;
                modules.push((path, alias));
                if !self.accept_op(",") {
                    break;
                }
            }
            return Ok(PyStmt {
                kind: PyStmtKind::Import(PyImport::Modules(modules)),
                line,
                file: self.file.clone(),
            });
        }
        self.expect_keyword("from")?;
        if self.peek() == &Tok::Op(".") {
            return Err(err(
                line,
                "relative imports ('from . import ...') are not                  supported; import by module name: from module import name",
            ));
        }
        let module = dotted(self)?;
        self.expect_keyword("import")?;
        if self.accept_op("*") {
            return Ok(PyStmt {
                kind: PyStmtKind::Import(PyImport::Names {
                    module,
                    names: Vec::new(),
                    star: true,
                }),
                line,
                file: self.file.clone(),
            });
        }
        let parenthesized = self.accept_op("(");
        let mut names = Vec::new();
        loop {
            let name = self.expect_name("an imported name")?;
            let alias = alias(self)?;
            names.push((name, alias));
            if !self.accept_op(",") {
                break;
            }
            if parenthesized && self.peek() == &Tok::Op(")") {
                break; // trailing comma
            }
        }
        if parenthesized {
            self.expect_op(")")?;
        }
        Ok(PyStmt {
            kind: PyStmtKind::Import(PyImport::Names { module, names, star: false }),
            line,
            file: self.file.clone(),
        })
    }

    // -- expressions, loosest binding first -------------------------------

    fn parse_expr(&mut self) -> Result<PyExpr, String> {
        let expr = self.parse_or()?;
        // `a if cond else b`: a conditional expression would
        // need statement-level branching to materialise into a
        // u8/u16 slot (the condition compares through the same
        // temporaries an enclosing expression parks values in),
        // so it stays out, with the way around it.
        if self.peek() == &Tok::Ident("if".to_string()) {
            return Err(err(
                self.line(),
                "conditional expressions (a if cond else b) are not \
                 supported; assign inside an if/else instead",
            ));
        }
        Ok(expr)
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

    /// Comparisons, including chained ones: `0 < x < 10` is
    /// `(0 < x) and (x < 10)` with the usual short-circuit.
    /// The middle operand is evaluated twice in that
    /// desugaring, so a call there (a pin read, readchar(),
    /// a user function) is rejected instead of silently
    /// running twice: assign it to a variable first.
    fn parse_comparison(&mut self) -> Result<PyExpr, String> {
        let first = self.parse_bitor()?;
        let mut operands = vec![first];
        let mut ops: Vec<(CmpOp, usize)> = Vec::new();
        loop {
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
            let Some(op) = op else { break };
            let line = self.line();
            self.bump();
            ops.push((op, line));
            operands.push(self.parse_bitor()?);
        }
        if ops.is_empty() {
            return Ok(operands.pop().unwrap());
        }
        // Middle operands run twice in the desugaring.
        for middle in &operands[1..operands.len() - 1] {
            if expr_has_call(middle) {
                return Err(err(
                    middle.line,
                    "the middle of a chained comparison cannot be a \
                     call (it would run twice); assign it to a \
                     variable first: value = ... then 0 < value < 10",
                ));
            }
        }
        let mut result: Option<PyExpr> = None;
        for (index, (op, line)) in ops.into_iter().enumerate() {
            let compare = PyExpr {
                kind: PyExprKind::Compare(
                    Box::new(operands[index].clone()),
                    op,
                    Box::new(operands[index + 1].clone()),
                ),
                line,
            };
            result = Some(match result {
                None => compare,
                Some(prev) => PyExpr {
                    kind: PyExprKind::BoolOp(
                        "and",
                        Box::new(prev),
                        Box::new(compare),
                    ),
                    line,
                },
            });
        }
        Ok(result.unwrap())
    }

    // Python precedence below comparisons, loosest first:
    // `|` < `^` < `&` < `<<`/`>>` < `+`/`-` < `*`/`//`/`%`
    // < unary `-`/`~` < `**` (right-associative, and binding
    // tighter than a unary on its left: -2 ** 2 is -(2 ** 2)).

    fn parse_bitor(&mut self) -> Result<PyExpr, String> {
        let mut left = self.parse_bitxor()?;
        if self.peek() == &Tok::Op("@") {
            return Err(err(
                self.line(),
                "'@' is only for decorators (@property) here;                  matrix multiplication is not supported",
            ));
        }
        while self.peek() == &Tok::Op("|") {
            let line = self.line();
            self.bump();
            let right = self.parse_bitxor()?;
            left = PyExpr {
                kind: PyExprKind::Bin(Box::new(left), PyBinOp::BitOr, Box::new(right)),
                line,
            };
        }
        Ok(left)
    }

    fn parse_bitxor(&mut self) -> Result<PyExpr, String> {
        let mut left = self.parse_bitand()?;
        while self.peek() == &Tok::Op("^") {
            let line = self.line();
            self.bump();
            let right = self.parse_bitand()?;
            left = PyExpr {
                kind: PyExprKind::Bin(Box::new(left), PyBinOp::BitXor, Box::new(right)),
                line,
            };
        }
        Ok(left)
    }

    fn parse_bitand(&mut self) -> Result<PyExpr, String> {
        let mut left = self.parse_shift()?;
        while self.peek() == &Tok::Op("&") {
            let line = self.line();
            self.bump();
            let right = self.parse_shift()?;
            left = PyExpr {
                kind: PyExprKind::Bin(Box::new(left), PyBinOp::BitAnd, Box::new(right)),
                line,
            };
        }
        Ok(left)
    }

    fn parse_shift(&mut self) -> Result<PyExpr, String> {
        let mut left = self.parse_arith()?;
        loop {
            let op = match self.peek() {
                Tok::Op("<<") => PyBinOp::Shl,
                Tok::Op(">>") => PyBinOp::Shr,
                _ => break,
            };
            let line = self.line();
            self.bump();
            let right = self.parse_arith()?;
            left = PyExpr {
                kind: PyExprKind::Bin(Box::new(left), op, Box::new(right)),
                line,
            };
        }
        Ok(left)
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
        if self.accept_op("~") {
            let inner = self.parse_factor()?;
            return Ok(PyExpr { kind: PyExprKind::Invert(Box::new(inner)), line });
        }
        self.parse_power()
    }

    /// `x ** n`: right-associative, and the exponent is a
    /// factor so `2 ** -1` parses (translation rejects the
    /// negative exponent: the result would be a float).
    fn parse_power(&mut self) -> Result<PyExpr, String> {
        let left = self.parse_postfix()?;
        if self.peek() == &Tok::Op("**") {
            let line = self.line();
            self.bump();
            let right = self.parse_factor()?;
            return Ok(PyExpr {
                kind: PyExprKind::Bin(Box::new(left), PyBinOp::Pow, Box::new(right)),
                line,
            });
        }
        Ok(left)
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
            } else if self.peek() == &Tok::Op("[") {
                let line = self.line();
                self.bump();
                if self.peek() == &Tok::Op(":") {
                    return Err(err(
                        line,
                        "slices (data[1:3]) are not supported; \
                         index one element: data[i]",
                    ));
                }
                let index = self.parse_expr()?;
                if self.peek() == &Tok::Op(":") {
                    return Err(err(
                        line,
                        "slices (data[1:3]) are not supported; \
                         index one element: data[i]",
                    ));
                }
                if self.peek() == &Tok::Op(",") {
                    return Err(err(
                        line,
                        "multi-dimensional indexing is not supported; \
                         lists hold single u8 values",
                    ));
                }
                self.expect_op("]")?;
                expr = PyExpr {
                    kind: PyExprKind::Index(Box::new(expr), Box::new(index)),
                    line,
                };
            } else if self.peek() == &Tok::Op("(") {
                let line = self.line();
                self.bump();
                let mut args = Vec::new();
                let mut kwargs: Vec<(String, PyExpr)> = Vec::new();
                if self.peek() != &Tok::Op(")") {
                    loop {
                        if self.peek() == &Tok::Op("**") {
                            return Err(err(
                                line,
                                "**kwargs in calls are not supported;                                  pass keyword arguments by name:                                  blink(times=3, wait=200)",
                            ));
                        }
                        if self.peek() == &Tok::Op("*") {
                            return Err(err(
                                line,
                                "*args in calls are not supported;                                  pass arguments by position or name:                                  blink(3, wait=200)",
                            ));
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
            Tok::Str(mut value) => {
                // Adjacent literals concatenate, like Python:
                // "he" "llo" is "hello", and "value: " f"{x}"
                // is one f-string.
                loop {
                    match self.peek().clone() {
                        Tok::Str(next) => {
                            self.bump();
                            value.push_str(&next);
                        }
                        Tok::FStr(parts) => {
                            self.bump();
                            let mut all = vec![FPart::Lit(value)];
                            all.extend(self.parse_fstring_parts(parts, line)?);
                            return Ok(PyExpr {
                                kind: PyExprKind::FString(
                                    self.adjacent_fstring_tail(all, line)?,
                                ),
                                line,
                            });
                        }
                        _ => break,
                    }
                }
                PyExprKind::Str(value)
            }
            Tok::FStr(parts) => {
                let all = self.parse_fstring_parts(parts, line)?;
                PyExprKind::FString(self.adjacent_fstring_tail(all, line)?)
            }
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
                if self.accept_op(")") {
                    return Ok(PyExpr { kind: PyExprKind::Tuple(Vec::new()), line });
                }
                let first = self.parse_expr()?;
                if self.peek() == &Tok::Op(",") {
                    let mut items = vec![first];
                    while self.accept_op(",") {
                        if self.peek() == &Tok::Op(")") {
                            break; // trailing comma, incl. `(5,)`
                        }
                        items.push(self.parse_expr()?);
                    }
                    self.expect_op(")")?;
                    return Ok(PyExpr { kind: PyExprKind::Tuple(items), line });
                }
                self.expect_op(")")?;
                return Ok(first);
            }
            Tok::Op("[") => {
                let mut items = Vec::new();
                if self.peek() != &Tok::Op("]") {
                    loop {
                        items.push(self.parse_expr()?);
                        if !self.accept_op(",") {
                            break;
                        }
                        if self.peek() == &Tok::Op("]") {
                            break; // trailing comma
                        }
                    }
                }
                self.expect_op("]")?;
                return Ok(PyExpr { kind: PyExprKind::List(items), line });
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

    /// Adjacent string/f-string literals after an f-string
    /// concatenate into it: f"{x}" " units".
    fn adjacent_fstring_tail(
        &mut self,
        mut parts: Vec<FPart>,
        line: usize,
    ) -> Result<Vec<FPart>, String> {
        loop {
            match self.peek().clone() {
                Tok::Str(next) => {
                    self.bump();
                    parts.push(FPart::Lit(next));
                }
                Tok::FStr(more) => {
                    self.bump();
                    parts.extend(self.parse_fstring_parts(more, line)?);
                }
                _ => break,
            }
        }
        Ok(parts)
    }

    /// Turn lexed f-string pieces into parsed parts: each
    /// interpolation source is parsed as an expression of its
    /// own, and its format spec is validated.
    fn parse_fstring_parts(
        &mut self,
        parts: Vec<FStrPart>,
        line: usize,
    ) -> Result<Vec<FPart>, String> {
        let mut out = Vec::new();
        for part in parts {
            match part {
                FStrPart::Lit(text) => out.push(FPart::Lit(text)),
                FStrPart::Expr { source, spec } => {
                    // The debug form f"{x=}" prints the source
                    // text and an equals sign before the value.
                    let trimmed = source.trim_end();
                    let (expr_source, label) =
                        if trimmed.ends_with('=')
                            && !trimmed.ends_with("==")
                            && !trimmed.ends_with("<=")
                            && !trimmed.ends_with(">=")
                            && !trimmed.ends_with("!=")
                            && spec.is_none()
                        {
                            let label = format!(
                                "{}{}",
                                &source[..source.len()
                                    - (source.len() - trimmed.len())],
                                &source[trimmed.len()..]
                            );
                            (trimmed[..trimmed.len() - 1].to_string(), Some(label))
                        } else {
                            (source.clone(), None)
                        };
                    if let Some(label) = label {
                        out.push(FPart::Lit(label));
                    }
                    let expr = parse_fstring_expr(&expr_source, line, &self.file)?;
                    let spec = match &spec {
                        Some(spec) => parse_fmt_spec(spec, line)?,
                        None => FmtSpec::plain(),
                    };
                    out.push(FPart::Expr(Box::new(expr), spec));
                }
            }
        }
        Ok(out)
    }
}

/// Parse the expression inside one f-string interpolation.
/// It is a fragment of the same line, so errors are re-pointed
/// at the f-string's line.
fn parse_fstring_expr(
    source: &str,
    line: usize,
    file: &str,
) -> Result<PyExpr, String> {
    let tokens = lex(source).map_err(|message| {
        err(line, format!("in f-string expression '{{{source}}}': {message}"))
    })?;
    let mut parser = Parser { tokens, pos: 0, file: file.to_string() };
    let mut expr = parser.parse_expr().map_err(|message| {
        err(line, format!("in f-string expression '{{{source}}}': {message}"))
    })?;
    if !matches!(parser.peek(), Tok::Newline | Tok::Eof) {
        return Err(err(
            line,
            format!(
                "in f-string expression '{{{source}}}': unexpected {}",
                Parser::describe(parser.peek())
            ),
        ));
    }
    fn set_line(expr: &mut PyExpr, line: usize) {
        expr.line = line;
        match &mut expr.kind {
            PyExprKind::Bin(left, _, right)
            | PyExprKind::Compare(left, _, right)
            | PyExprKind::BoolOp(_, left, right) => {
                set_line(left, line);
                set_line(right, line);
            }
            PyExprKind::Neg(inner)
            | PyExprKind::Invert(inner)
            | PyExprKind::Not(inner)
            | PyExprKind::Attr(inner, _) => set_line(inner, line),
            PyExprKind::Call { func, args, kwargs } => {
                set_line(func, line);
                for arg in args {
                    set_line(arg, line);
                }
                for (_, value) in kwargs {
                    set_line(value, line);
                }
            }
            PyExprKind::List(items) | PyExprKind::Tuple(items) => {
                for item in items {
                    set_line(item, line);
                }
            }
            PyExprKind::Index(obj, index) => {
                set_line(obj, line);
                set_line(index, line);
            }
            PyExprKind::FString(parts) => {
                for part in parts {
                    if let FPart::Expr(inner, _) = part {
                        set_line(inner, line);
                    }
                }
            }
            PyExprKind::Select { cond, then, els } => {
                set_line(cond, line);
                set_line(then, line);
                set_line(els, line);
            }
            _ => {}
        }
    }
    set_line(&mut expr, line);
    Ok(expr)
}

/// Validate an f-string format spec: an optional leading `0`
/// (zero-pad), an optional width, and an optional type
/// (`d`, `x`, `X`, `b`): `{x}`, `{x:3d}`, `{x:03d}`,
/// `{x:04x}`, `{x:08b}`. Alignment, fill, sign, grouping and
/// precision have no meaning for unsigned fixed-width values
/// here and get a clear error.
fn parse_fmt_spec(spec: &str, line: usize) -> Result<FmtSpec, String> {
    let unsupported = |spec: &str| {
        err(
            line,
            format!(
                "format spec ':{spec}' is not supported; supported: \
                 {{x}}, {{x:3d}} (space-pad to width), {{x:03d}} \
                 (zero-pad), {{x:x}} / {{x:04X}} (hex), {{x:08b}} \
                 (binary)"
            ),
        )
    };
    let mut rest = spec;
    let mut zero_pad = false;
    if let Some(stripped) = rest.strip_prefix('0') {
        // A lone "0" is a width of 0, not zero-padding.
        if !stripped.is_empty()
            && stripped.chars().next().is_some_and(|c| c.is_ascii_digit())
        {
            zero_pad = true;
            rest = stripped;
        }
    }
    let digit_len = rest.chars().take_while(|c| c.is_ascii_digit()).count();
    let (width_text, type_text) = rest.split_at(digit_len);
    let width = if width_text.is_empty() {
        None
    } else {
        match width_text.parse::<usize>() {
            Ok(width) if width <= 32 => Some(width),
            _ => return Err(unsupported(spec)),
        }
    };
    let kind = match type_text {
        "" | "d" => FmtKind::Dec,
        "x" => FmtKind::Hex,
        "X" => FmtKind::HexUpper,
        "b" => FmtKind::Bin,
        _ => return Err(unsupported(spec)),
    };
    if zero_pad && width.is_none() {
        return Err(unsupported(spec));
    }
    Ok(FmtSpec { width, zero_pad, kind })
}

// ---------------------------------------------------------------------------
// Semantic translation: Python AST -> shared AST
// ---------------------------------------------------------------------------

/// Names the frontend reserves for built-ins; user code cannot
/// declare variables or functions with them.
const RESERVED: &[&str] = &[
    "Pin", "ADC", "PWM", "UART", "machine", "time", "print", "range", "sleep",
    "sleep_ms",
    "sleep_us", "u8", "u16", "super", "isinstance",
];

/// Longest literal sleep accepted, in milliseconds. The backend
/// splits a delay into 255 ms chunks, one CALL each, so an hour-long
/// literal would blow the 2048-word page; a loop is the honest way.
const MAX_LITERAL_SLEEP_MS: u32 = 60_000;

/// Hidden loop counter for `time.sleep_ms(variable)`. User names
/// starting with `__py_` are rejected, so it can never collide.
const SLEEP_COUNTER: &str = "__py_sleep_i";
const SLEEP_COUNTER16: &str = "__py_sleep_i16";

#[derive(Debug, Clone, Default)]
struct Imports {
    pin: bool,     // from machine import Pin
    adc: bool,     // from machine import ADC
    pwm: bool,     // from machine import PWM
    uart: bool,    // from machine import UART
    machine: bool, // import machine
    time: bool,    // import time
    sleep: bool,   // from time import sleep
    sleep_ms: bool,
    sleep_us: bool,
}

impl Imports {
    /// Apply a canonical built-in import. User-module imports are
    /// resolved and removed by the module system before
    /// translation, and aliases are rewritten to the canonical
    /// names, so only `machine`/`time` shapes reach here.
    fn apply(&mut self, import: &PyImport, line: usize) -> Result<(), String> {
        match import {
            PyImport::Modules(modules) => {
                for (path, _alias) in modules {
                    match path.join(".").as_str() {
                        "machine" => self.machine = true,
                        "time" => self.time = true,
                        other => {
                            return Err(err(
                                line,
                                format!(
                                    "module '{other}' was not resolved; only                                      'machine' (Pin, ADC, PWM, UART) and 'time'                                      (sleep) are built in, other modules                                      are loaded from .py files"
                                ),
                            ));
                        }
                    }
                }
            }
            PyImport::Names { module, names, star } => {
                if *star {
                    return Err(err(
                        line,
                        "'import *' from a built-in module is not                          supported; name what you use:                          from machine import Pin",
                    ));
                }
                match module.join(".").as_str() {
                    "machine" => {
                        for (name, _alias) in names {
                            match name.as_str() {
                                "Pin" => self.pin = true,
                                "ADC" => self.adc = true,
                                "PWM" => self.pwm = true,
                                "UART" => self.uart = true,
                                _ => {
                                    return Err(err(
                                        line,
                                        format!(
                                            "'machine' only provides Pin, ADC, PWM and UART \
                                             here, not '{name}'"
                                        ),
                                    ));
                                }
                            }
                        }
                    }
                    "time" => {
                        for (name, _alias) in names {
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
                                "module '{other}' was not resolved; only \
                                 'machine' (Pin, ADC, PWM, UART) and 'time' \
                                 (sleep) are built in, other modules are \
                                 loaded from .py files"
                            ),
                        ));
                    }
                }
            }
        }
        Ok(())
    }
}

/// Where a block is being translated, for name resolution. Scope is
/// flat: variables are global u8 slots, only
/// function parameters are private.
struct Scope {
    in_function: bool,
    /// Enclosing function name (None in main), for hidden
    /// temporaries that must not collide across a call.
    function_name: Option<String>,
    params: HashSet<String>,
    /// Parameters annotated `x: u16` in the enclosing function.
    params16: HashSet<String>,
    /// The enclosing function returns u16 (`-> u16` or inferred).
    return16: bool,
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

/// The one UART configuration of a program: the 16F877A has a
/// single USART (TX on RC6, RX on RC7), so every `UART(...)`
/// object and `print` share it. Computed from the first baud
/// rate seen; a second, different rate is an error. `print`
/// with no UART created yet fixes the default, 9600 baud.
#[derive(Debug, Clone, Copy)]
struct UartConfig {
    baud_requested: u32,
    /// Real baud rate at 4 MHz, rounded to whole baud.
    baud_actual: u32,
    spbrg: u8,
    brgh: bool,
}

/// What a fixed-size allocation holds. Lists mutate by index;
/// tuples and strings are immutable (rebinding the whole value
/// at the same size is still allowed, like Python).
#[derive(Debug, Clone, Copy, PartialEq)]
enum ArrayKind {
    List,
    Tuple,
    Str,
}

impl ArrayKind {
    fn name(self) -> &'static str {
        match self {
            ArrayKind::List => "list",
            ArrayKind::Tuple => "tuple",
            ArrayKind::Str => "string",
        }
    }

    fn immutable(self) -> bool {
        self != ArrayKind::List
    }
}

/// One fixed-size list/tuple/string known to the translator.
/// Aliases share the canonical name (and therefore the same RAM).
/// A string is exactly this: `len` bank-0 bytes, one u8 code per
/// character, initialised from the literal. No terminator byte:
/// the length is known at compile time everywhere it is used.
#[derive(Debug, Clone)]
struct ArrayInfo {
    canonical: String,
    len: usize,
    kind: ArrayKind,
}

/// A user function's signature: parameter names and widths,
/// default values, and whether it returns u16.
#[derive(Debug, Clone)]
struct FnSig {
    params: Vec<String>,
    param16: Vec<bool>,
    defaults: Vec<Option<PyExpr>>,
    return16: bool,
}

/// Bind call arguments to parameters the Python way:
/// positional arguments fill parameters in order, keyword
/// arguments fill by name, and whatever is left takes its
/// default. Returns one expression per parameter, in order.
/// `display` names the callee in errors (`blink`, `Led
/// __init__`, `method 'toggle'`...).
fn bind_arguments(
    display: &str,
    params: &[String],
    defaults: &[Option<PyExpr>],
    args: &[PyExpr],
    kwargs: &[(String, PyExpr)],
    line: usize,
) -> Result<Vec<PyExpr>, String> {
    if args.len() > params.len() {
        return Err(err(
            line,
            format!(
                "{display} expects {} argument(s) at most, got {}",
                params.len(),
                args.len()
            ),
        ));
    }
    let mut bound: Vec<Option<PyExpr>> = vec![None; params.len()];
    for (index, arg) in args.iter().enumerate() {
        bound[index] = Some(arg.clone());
    }
    for (name, value) in kwargs {
        let Some(index) = params.iter().position(|param| param == name)
        else {
            return Err(err(
                line,
                format!(
                    "{display} got an unexpected keyword argument \
                     '{name}='{}",
                    if params.is_empty() {
                        String::new()
                    } else {
                        format!(" (parameters: {})", params.join(", "))
                    }
                ),
            ));
        };
        if bound[index].is_some() {
            return Err(err(
                line,
                format!(
                    "{display} got multiple values for argument \
                     '{name}'"
                ),
            ));
        }
        bound[index] = Some(value.clone());
    }
    let mut out = Vec::with_capacity(params.len());
    for (index, slot) in bound.into_iter().enumerate() {
        match slot {
            Some(expr) => out.push(expr),
            None => match defaults.get(index).cloned().flatten() {
                Some(default) => out.push(default),
                None => {
                    return Err(err(
                        line,
                        format!(
                            "{display} expects {} argument(s) and \
                             is missing the required argument '{}' \
                             ({} of {})",
                            params.len(),
                            params[index],
                            index + 1,
                            params.len()
                        ),
                    ));
                }
            },
        }
    }
    Ok(out)
}

struct Translator {
    functions: HashMap<String, FnSig>,
    /// Global variables declared u16 (two bank-0 bytes). A name
    /// is in `declared` too; this set is the width record.
    vars16: HashSet<String>,
    /// Fixed-size lists/tuples by source name (aliases included).
    arrays: HashMap<String, ArrayInfo>,
    /// Counter for hidden names (literal iterables in for loops).
    hidden_counter: usize,
    pins: HashMap<String, (Pin, bool)>,      // name -> (pin, is_output)
    adcs: HashMap<String, AnalogPin>,        // name -> analog pin
    pwms: HashMap<String, PwmInfo>,          // name -> PWM object
    uarts: HashMap<String, UartConfig>,      // name -> UART object
    /// Every distinct analog channel the program reads, in first-
    /// use order. Drives the one-time ADC setup (PCFG + TRIS)
    /// inserted at the start of main after translation.
    adc_channels: Vec<AnalogPin>,
    /// Every distinct PWM channel the program drives, in first-use
    /// order, plus the shared Timer2 config. Drives the one-time
    /// PWM setup inserted at the start of main.
    pwm_channels: Vec<PwmChannel>,
    pwm_config: Option<PwmConfig>,
    /// The shared UART config, once a UART is created or
    /// `print` fixes the 9600-baud default. Drives the one-time
    /// UART setup inserted at the start of main.
    uart_config: Option<UartConfig>,
    /// Every digital pin constructed anywhere (named or direct
    /// `Pin("RC6", ...)`), so a later UART/print can reject
    /// RC6/RC7 already being driven as GPIO.
    digital_pins: Vec<Pin>,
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
    if name.starts_with("__mod_") || name.starts_with("__cls_") {
        return Err(err(
            line,
            format!(
                "names starting with '__mod_'/'__cls_' are reserved                  for imported modules and classes ('{name}')"
            ),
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

/// Does this expression contain a call anywhere? Used where
/// an operand would be evaluated twice by a desugaring
/// (chained comparisons, `x ** 2`): a pin read or readchar()
/// must not silently run twice.
fn expr_has_call(expr: &PyExpr) -> bool {
    match &expr.kind {
        PyExprKind::Call { .. } => true,
        PyExprKind::Bin(left, _, right) => {
            expr_has_call(left) || expr_has_call(right)
        }
        PyExprKind::Neg(inner)
        | PyExprKind::Invert(inner)
        | PyExprKind::Not(inner) => expr_has_call(inner),
        PyExprKind::Compare(left, _, right) => {
            expr_has_call(left) || expr_has_call(right)
        }
        PyExprKind::BoolOp(_, left, right) => {
            expr_has_call(left) || expr_has_call(right)
        }
        PyExprKind::Attr(obj, _) => expr_has_call(obj),
        PyExprKind::Index(obj, index) => {
            expr_has_call(obj) || expr_has_call(index)
        }
        PyExprKind::List(items) | PyExprKind::Tuple(items) => {
            items.iter().any(expr_has_call)
        }
        PyExprKind::FString(parts) => parts.iter().any(|part| match part {
            FPart::Expr(inner, _) => expr_has_call(inner),
            FPart::Lit(_) => false,
        }),
        PyExprKind::Select { cond, then, els } => {
            expr_has_call(cond) || expr_has_call(then) || expr_has_call(els)
        }
        _ => false,
    }
}

/// Does this expression contain an f-string anywhere?
fn contains_fstring(expr: &PyExpr) -> bool {
    match &expr.kind {
        PyExprKind::FString(_) => true,
        PyExprKind::Bin(left, _, right)
        | PyExprKind::Compare(left, _, right)
        | PyExprKind::BoolOp(_, left, right) => {
            contains_fstring(left) || contains_fstring(right)
        }
        PyExprKind::Neg(inner)
        | PyExprKind::Invert(inner)
        | PyExprKind::Not(inner)
        | PyExprKind::Attr(inner, _) => contains_fstring(inner),
        PyExprKind::Call { func, args, kwargs } => {
            contains_fstring(func)
                || args.iter().any(contains_fstring)
                || kwargs.iter().any(|(_, value)| contains_fstring(value))
        }
        PyExprKind::List(items) | PyExprKind::Tuple(items) => {
            items.iter().any(contains_fstring)
        }
        PyExprKind::Index(obj, index) => {
            contains_fstring(obj) || contains_fstring(index)
        }
        PyExprKind::Select { cond, then, els } => {
            contains_fstring(cond)
                || contains_fstring(then)
                || contains_fstring(els)
        }
        _ => false,
    }
}

fn py_int(value: i64, line: usize) -> PyExpr {
    PyExpr { kind: PyExprKind::Int(value), line }
}

fn py_bin(left: PyExpr, op: PyBinOp, right: PyExpr, line: usize) -> PyExpr {
    PyExpr { kind: PyExprKind::Bin(Box::new(left), op, Box::new(right)), line }
}

fn clone_scope(scope: &Scope) -> Scope {
    Scope {
        in_function: scope.in_function,
        function_name: scope.function_name.clone(),
        params: scope.params.clone(),
        params16: scope.params16.clone(),
        return16: scope.return16,
        available: scope.available.clone(),
        active_for: scope.active_for.clone(),
        loop_depth: scope.loop_depth,
    }
}

/// Constant-fold a pure literal expression, Python-exact (i64).
/// Returns None for anything that reads a variable/pin or calls.
/// `~x` deliberately does not fold here: its result depends on
/// the width (~0 is 255 in u8, 65535 in u16), so translation
/// handles it per context instead of Python's -1.
fn const_eval(expr: &PyExpr) -> Option<i64> {
    match &expr.kind {
        PyExprKind::Int(value) => Some(*value),
        PyExprKind::Bool(value) => Some(*value as i64),
        PyExprKind::Neg(inner) => const_eval(inner).map(|v| -v),
        PyExprKind::Not(inner) => const_eval(inner).map(|v| (v == 0) as i64),
        PyExprKind::Bin(left, op, right) => {
            let (a, b) = (const_eval(left)?, const_eval(right)?);
            match op {
                PyBinOp::Add => a.checked_add(b),
                PyBinOp::Sub => a.checked_sub(b),
                PyBinOp::Mul => a.checked_mul(b),
                PyBinOp::Div | PyBinOp::FloorDiv => {
                    if b == 0 { None } else { Some(a.div_euclid(b)) }
                }
                PyBinOp::Mod => {
                    if b == 0 { None } else { Some(a.rem_euclid(b)) }
                }
                PyBinOp::Pow => {
                    if (0..=62).contains(&b) {
                        a.checked_pow(b as u32)
                    } else {
                        None
                    }
                }
                PyBinOp::BitAnd => Some(a & b),
                PyBinOp::BitOr => Some(a | b),
                PyBinOp::BitXor => Some(a ^ b),
                PyBinOp::Shl => {
                    if (0..=62).contains(&b) {
                        a.checked_shl(b as u32)
                    } else {
                        None
                    }
                }
                PyBinOp::Shr => {
                    if (0..=62).contains(&b) {
                        Some(a >> b)
                    } else {
                        None
                    }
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

/// Map a Python binary operator to the AST operator of the
/// same meaning. Div/Pow/shifts never reach here (they error
/// or desugar first); they map to Add only to stay total.
fn map_binop(op: PyBinOp) -> BinOp {
    match op {
        PyBinOp::Add => BinOp::Add,
        PyBinOp::Sub => BinOp::Sub,
        PyBinOp::BitAnd => BinOp::And,
        PyBinOp::BitOr => BinOp::Or,
        PyBinOp::BitXor => BinOp::Xor,
        PyBinOp::Mul => BinOp::Mul,
        PyBinOp::FloorDiv => BinOp::FloorDiv,
        PyBinOp::Mod => BinOp::Mod,
        PyBinOp::Div | PyBinOp::Pow | PyBinOp::Shl | PyBinOp::Shr => BinOp::Add,
    }
}

/// A literal zero divisor is a compile error. A variable
/// divisor that turns out zero at runtime saturates the
/// quotient to the width's maximum (255 / 65535) and leaves
/// the dividend as the remainder: documented, never a hang.
fn check_divisor(right: &PyExpr, op: PyBinOp, line: usize) -> Result<(), String> {
    if const_eval(right) == Some(0) {
        return Err(err(
            line,
            format!(
                "{} by zero: the divisor is the literal 0",
                if op == PyBinOp::Mod { "modulo" } else { "division" }
            ),
        ));
    }
    Ok(())
}

/// `x ** n` desugars to repeated multiplication, so it
/// inherits the width/wrap rules of `*`. The exponent must
/// be a small literal (0..=8): a variable exponent would be
/// a loop, and a negative one a float. The base is evaluated
/// once per factor in the desugaring, so a call there is
/// rejected instead of running several times.
fn pow_desugar(base: &PyExpr, exponent: &PyExpr, line: usize) -> Result<PyExpr, String> {
    let Some(exp) = const_eval(exponent) else {
        return Err(err(
            line,
            "'**' needs a small literal exponent (x ** 2, x ** 3): \
             a variable exponent would be a loop; write it with \
             a for and *= instead",
        ));
    };
    if exp < 0 {
        return Err(err(
            line,
            format!(
                "negative exponent ({exp}) would give a float, and \
                 there are no floats here; use // for division"
            ),
        ));
    }
    if exp > 8 {
        return Err(err(
            line,
            format!(
                "exponent {exp} is too large for '**' here \
                 (0..=8, repeated multiplication); use a loop \
                 with *= for bigger powers"
            ),
        ));
    }
    if exp == 1 {
        return Ok(base.clone());
    }
    if expr_has_call(base) {
        return Err(err(
            line,
            "the base of '**' cannot be a call (it would run \
             once per factor); assign it to a variable first: \
             value = ... then value ** 2",
        ));
    }
    if exp == 0 {
        return Ok(PyExpr { kind: PyExprKind::Int(1), line });
    }
    let mut result = base.clone();
    for _ in 1..exp {
        result = PyExpr {
            kind: PyExprKind::Bin(
                Box::new(result),
                PyBinOp::Mul,
                Box::new(base.clone()),
            ),
            line,
        };
    }
    Ok(result)
}

/// The bytes of a string literal. Characters are single u8 codes
/// (ASCII / Latin-1), NOT UTF-8: the n-tilde is code 241, one byte. A
/// character past 255 cannot be a byte here, so it is an error
/// that points at the `\xNN` escape for raw bytes.
fn string_bytes(value: &str, line: usize) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::with_capacity(value.chars().count());
    for ch in value.chars() {
        let code = ch as u32;
        if code > 255 {
            return Err(err(
                line,
                format!(
                    "character '{ch}' (code {code}) does not fit in \
                     one byte: strings here are u8 codes (ASCII / \
                     Latin-1), use a \\xNN escape for a raw byte"
                ),
            ));
        }
        bytes.push(code as u8);
    }
    Ok(bytes)
}

/// Constant-fold a string expression made only of literals:
/// `"he" + "llo"`, `"ab" * 3`, `chr(65)`, `"hello".upper()`.
/// Returns None for anything that reads a variable. Used for
/// ALL-CAPS module constants and class fields, where the length
/// (and content) must be known without a scope.
fn const_string(expr: &PyExpr) -> Option<Vec<u8>> {
    match &expr.kind {
        PyExprKind::Str(value) => string_bytes(value, expr.line).ok(),
        PyExprKind::FString(parts) => {
            let mut out = Vec::new();
            for part in parts {
                match part {
                    FPart::Lit(text) => {
                        out.extend(string_bytes(text, expr.line).ok()?);
                    }
                    FPart::Expr(inner, spec) => {
                        if let PyExprKind::Bool(value) = &inner.kind {
                            if spec.is_plain() {
                                out.extend(if *value {
                                    b"True".to_vec()
                                } else {
                                    b"False".to_vec()
                                });
                                continue;
                            }
                        }
                        if let Some(bytes) = const_string(inner) {
                            if !spec.is_plain() {
                                return None;
                            }
                            out.extend(bytes);
                            continue;
                        }
                        let value = const_eval(inner)?;
                        if !(0..=65535).contains(&value) {
                            return None;
                        }
                        out.extend(
                            spec.format_fixed(value as u32, value > 255),
                        );
                    }
                }
            }
            Some(out)
        }
        PyExprKind::Bin(left, PyBinOp::Add, right) => {
            let mut bytes = const_string(left)?;
            bytes.extend(const_string(right)?);
            Some(bytes)
        }
        PyExprKind::Bin(left, PyBinOp::Mul, right) => {
            let (bytes, count) = match (const_string(left), const_eval(right)) {
                (Some(bytes), Some(count)) => (bytes, count),
                _ => (const_string(right)?, const_eval(left)?),
            };
            if !(0..=64).contains(&count) {
                return None;
            }
            Some(bytes.repeat(count as usize))
        }
        PyExprKind::Call { func, args, kwargs } => {
            if !kwargs.is_empty() {
                return None;
            }
            match &func.kind {
                PyExprKind::Name(name) if name == "chr" && args.len() == 1 => {
                    let code = const_eval(&args[0])?;
                    if (0..=255).contains(&code) {
                        Some(vec![code as u8])
                    } else {
                        None
                    }
                }
                PyExprKind::Attr(obj, method)
                    if args.is_empty()
                        && matches!(method.as_str(), "upper" | "lower") =>
                {
                    let mut bytes = const_string(obj)?;
                    for byte in &mut bytes {
                        *byte = if method == "upper" {
                            byte.to_ascii_uppercase()
                        } else {
                            byte.to_ascii_lowercase()
                        };
                    }
                    Some(bytes)
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// A parameter default must be a constant: a number (or
/// constant arithmetic), True/False, or a string. Call sites
/// fill defaults in as if written there, so nothing may run
/// at def time and no name may be read.
fn validate_default(
    function: &str,
    param: &str,
    value: &PyExpr,
) -> Result<(), String> {
    if let Some(number) = const_eval(value) {
        if !(0..=65535).contains(&number) {
            return Err(err(
                value.line,
                format!(
                    "default {number} for parameter '{param}' of \\
                     '{function}' does not fit in u8 (0..=255) or \\
                     u16 (0..=65535): variables are unsigned"
                ),
            ));
        }
        return Ok(());
    }
    if const_string(value).is_some() {
        return Ok(());
    }
    Err(err(
        value.line,
        format!(
            "the default for parameter '{param}' of '{function}' \\
             must be a constant: a number, True/False or a string \\
             (def {function}({param}=200):); a variable or call \\
             cannot be a default here"
        ),
    ))
}

/// One element of a string operand being resolved: a known byte
/// (from a literal) or a u8 expression to evaluate once (the
/// argument of `chr(x)`, or an index read of a named string).
#[derive(Debug, Clone)]
enum StrElem {
    Byte(u8),
    Expr(PyExpr),
}

/// A string value whose length is known at compile time: a
/// literal, a named string, a concatenation, `chr(x)`,
/// `"hello".upper()`, ... Every string context (assignment,
/// equality, len, for, index) resolves its operand to this and
/// then works element by element, so no runtime string object
/// ever exists.
#[derive(Debug, Clone)]
struct StrOperand {
    elems: Vec<StrElem>,
    /// For error messages: `'message'`, `a string literal`, ...
    display: String,
}

impl Translator {
    /// Keyword arguments only exist on the PWM constructor
    /// (`freq=`, `duty_u16=`, `duty_u8=`) and the UART
    /// constructor (`baudrate=`); everywhere else they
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
                     ('{name}=...' included; only PWM \
                     (freq=/duty_u16=/duty_u8=) and UART \
                     (baudrate=) accept them, and a Pin pull \
                     needs an external pull-up/pull-down resistor)"
                ),
            ));
        }
        Ok(())
    }

    // -- expressions -------------------------------------------------------

    // -- fixed-size lists and tuples -------------------------------------

    /// The array behind a name, if it is available in this scope
    /// (declared earlier here, or a top-level global inside a
    /// function). Aliases resolve to the canonical allocation.
    fn array_info(&self, name: &str, scope: &Scope) -> Option<ArrayInfo> {
        if scope.params.contains(name) {
            return None;
        }
        if !scope.available.contains(name) {
            return None;
        }
        self.arrays.get(name).cloned()
    }

    // -- strings -----------------------------------------------------------

    /// Error for string methods that need runtime work. Only
    /// `.upper()` / `.lower()` of a literal fold at compile time
    /// (handled in `str_operand`); everything else is an error
    /// that says what to do instead.
    fn string_method_error(&self, display: &str, method: &str, line: usize) -> String {
        match method {
            "upper" | "lower" => err(
                line,
                format!(
                    ".{method}() only folds on a string literal at \
                     compile time: \"hello\".{method}() or \
                     command == \"ON\".lower(); {display} is read at \
                     runtime, so compare against the exact text"
                ),
            ),
            "strip" | "lstrip" | "rstrip" | "split" | "join" | "format"
            | "replace" | "find" | "index" | "count" | "startswith"
            | "endswith" | "title" | "capitalize" | "swapcase"
            | "encode" | "decode" => err(
                line,
                format!(
                    "string method '.{method}()' is not supported: \
                     strings are fixed u8 codes with no runtime \
                     library; use indexing ({display}[i]), len(...), \
                     a for loop, or == comparison"
                ),
            ),
            other => err(
                line,
                format!(
                    "strings have no method '.{other}()' here; use \
                     indexing, len(...) or == comparison"
                ),
            ),
        }
    }


    /// Fixed-size elements of an f-string: literal bytes plus,
    /// per interpolation, the widest rendering of its type
    /// padded on the left (spaces, or zeros with `03d`-style
    /// specs), so `message = f"value: {x}"` with a u8 `x`
    /// reserves 3 characters (`"value:   5"` / `"value: 255"`).
    /// Print/write do NOT use this: they stream exact digits.
    fn fstring_elems(
        &self,
        parts: &[FPart],
        scope: &Scope,
        line: usize,
    ) -> Result<Vec<StrElem>, String> {
        let mut out = Vec::new();
        for part in parts {
            match part {
                FPart::Lit(text) => {
                    out.extend(
                        string_bytes(text, line)?
                            .into_iter()
                            .map(StrElem::Byte),
                    );
                }
                FPart::Expr(inner, spec) => {
                    out.extend(
                        self.fixed_interpolation_elems(inner, *spec, scope)?,
                    );
                }
            }
        }
        Ok(out)
    }

    fn fixed_interpolation_elems(
        &self,
        inner: &PyExpr,
        spec: FmtSpec,
        scope: &Scope,
    ) -> Result<Vec<StrElem>, String> {
        if let PyExprKind::Bool(value) = &inner.kind {
            if spec.is_plain() {
                let text: &[u8] = if *value { b"True" } else { b"False" };
                return Ok(text.iter().map(|b| StrElem::Byte(*b)).collect());
            }
            return Ok(spec
                .format_fixed(*value as u32, false)
                .into_iter()
                .map(StrElem::Byte)
                .collect());
        }
        if let Some(bytes) = const_string(inner) {
            if !spec.is_plain() {
                return Err(err(
                    inner.line,
                    "a format spec like :03d only applies to numbers; \
                     a string interpolation takes no spec: f\"{message}\"",
                ));
            }
            return Ok(bytes.into_iter().map(StrElem::Byte).collect());
        }
        if let Some(operand) = self.str_operand(inner, scope)? {
            if !spec.is_plain() {
                return Err(err(
                    inner.line,
                    "a format spec like :03d only applies to numbers; \
                     a string interpolation takes no spec: f\"{message}\"",
                ));
            }
            return Ok(operand.elems);
        }
        if let PyExprKind::Name(name) = &inner.kind {
            if let Some(info) = self.array_info(name, scope) {
                if info.kind != ArrayKind::Str {
                    return Err(err(
                        inner.line,
                        "lists/tuples cannot be interpolated in an \
                         f-string; print them separately: print(data) \
                         or interpolate one element: f\"{data[0]}\"",
                    ));
                }
            }
        }
        match &inner.kind {
            PyExprKind::List(_) | PyExprKind::Tuple(_) => {
                return Err(err(
                    inner.line,
                    "lists/tuples cannot be interpolated in an \
                     f-string; print them separately: print(data) \
                     or interpolate one element: f\"{data[0]}\"",
                ));
            }
            PyExprKind::NoneLit => {
                return Err(err(
                    inner.line,
                    "None cannot be interpolated in an f-string",
                ));
            }
            PyExprKind::Float(_) => {
                return Err(err(
                    inner.line,
                    "floats cannot be interpolated in an f-string \
                     (variables are u8/u16 integers)",
                ));
            }
            PyExprKind::Compare(..)
            | PyExprKind::BoolOp(..)
            | PyExprKind::Not(_) => {
                return Err(err(
                    inner.line,
                    "a comparison cannot be interpolated in an \
                     f-string; assign the flag first with an if, \
                     then interpolate the variable",
                ));
            }
            _ => {}
        }
        if expr_has_call(inner) {
            return Err(err(
                inner.line,
                "a call inside an f-string interpolation is only \
                 evaluated once in print/write or a plain string \
                 assignment; here assign the value first: \
                 value = ... then f\"{value}\"",
            ));
        }
        if let Some(value) = const_eval(inner) {
            if !(0..=65535).contains(&value) {
                return Err(err(
                    inner.line,
                    format!(
                        "value {value} does not fit in u8 (0..=255) \
                         or u16 (0..=65535): variables are unsigned"
                    ),
                ));
            }
            return Ok(spec
                .format_fixed(value as u32, value > 255)
                .into_iter()
                .map(StrElem::Byte)
                .collect());
        }
        let is16 = self.is_u16_expr(inner, scope);
        Ok(self.fixed_digit_elems(inner, spec, is16))
    }

    /// Padded digit elements for one numeric interpolation,
    /// built as internal Select expressions (digit character
    /// when the value reaches that power, pad byte otherwise).
    fn fixed_digit_elems(
        &self,
        value: &PyExpr,
        spec: FmtSpec,
        is16: bool,
    ) -> Vec<StrElem> {
        let line = value.line;
        let base = spec.base();
        let max_digits = spec.max_digits(is16);
        let total = spec.max_len(is16);
        let pad = spec.pad_byte();
        let mut out = Vec::new();
        for power in (0..total).rev() {
            if power >= max_digits {
                out.push(StrElem::Byte(pad));
                continue;
            }
            let divisor = base.pow(power as u32);
            let digit = if spec.kind == FmtKind::Bin {
                py_bin(
                    py_bin(
                        value.clone(),
                        PyBinOp::Shr,
                        py_int(power as i64, line),
                        line,
                    ),
                    PyBinOp::BitAnd,
                    py_int(1, line),
                    line,
                )
            } else {
                py_bin(
                    py_bin(
                        value.clone(),
                        PyBinOp::FloorDiv,
                        py_int(divisor as i64, line),
                        line,
                    ),
                    PyBinOp::Mod,
                    py_int(base as i64, line),
                    line,
                )
            };
            let digit_u8 = PyExpr {
                kind: PyExprKind::Call {
                    func: Box::new(PyExpr {
                        kind: PyExprKind::Name("u8".to_string()),
                        line,
                    }),
                    args: vec![digit.clone()],
                    kwargs: Vec::new(),
                },
                line,
            };
            let char_expr = match spec.kind {
                FmtKind::Hex | FmtKind::HexUpper => {
                    let letter = if spec.kind == FmtKind::Hex {
                        b'a' as i64
                    } else {
                        b'A' as i64
                    };
                    PyExpr {
                        kind: PyExprKind::Select {
                            cond: Box::new(PyExpr {
                                kind: PyExprKind::Compare(
                                    Box::new(digit),
                                    CmpOp::Ge,
                                    Box::new(py_int(10, line)),
                                ),
                                line,
                            }),
                            then: Box::new(py_bin(
                                py_bin(
                                    py_int(letter, line),
                                    PyBinOp::Add,
                                    digit_u8.clone(),
                                    line,
                                ),
                                PyBinOp::Sub,
                                py_int(10, line),
                                line,
                            )),
                            els: Box::new(py_bin(
                                py_int(b'0' as i64, line),
                                PyBinOp::Add,
                                digit_u8,
                                line,
                            )),
                        },
                        line,
                    }
                }
                _ => py_bin(
                    py_int(b'0' as i64, line),
                    PyBinOp::Add,
                    digit_u8,
                    line,
                ),
            };
            let cond = if power == 0 {
                PyExpr { kind: PyExprKind::Bool(true), line }
            } else {
                PyExpr {
                    kind: PyExprKind::Compare(
                        Box::new(value.clone()),
                        CmpOp::Ge,
                        Box::new(py_int(divisor as i64, line)),
                    ),
                    line,
                }
            };
            out.push(StrElem::Expr(PyExpr {
                kind: PyExprKind::Select {
                    cond: Box::new(cond),
                    then: Box::new(char_expr),
                    els: Box::new(py_int(pad as i64, line)),
                },
                line,
            }));
        }
        out
    }

    /// Evaluate call interpolations inside f-strings once,
    /// into hidden temporaries, before the statement that uses
    /// the string: `print(f"{sensor.read()}")` and
    /// `message = f"{obj.percent}"` must not re-run the call
    /// per digit. Returns the rewritten expression plus the
    /// temporary assignments to emit first.
    fn extract_fstring_calls(
        &mut self,
        expr: &PyExpr,
        scope: &mut Scope,
    ) -> Result<(PyExpr, Vec<Stmt>), String> {
        let mut counter = 0usize;
        let mut prelude = Vec::new();
        let rewritten =
            self.extract_fstring_calls_inner(expr, scope, &mut counter, &mut prelude)?;
        Ok((rewritten, prelude))
    }

    fn extract_fstring_calls_inner(
        &mut self,
        expr: &PyExpr,
        scope: &mut Scope,
        counter: &mut usize,
        prelude: &mut Vec<Stmt>,
    ) -> Result<PyExpr, String> {
        let line = expr.line;
        let kind = match &expr.kind {
            PyExprKind::FString(parts) => {
                let mut new_parts = Vec::new();
                for part in parts {
                    match part {
                        FPart::Lit(text) => {
                            new_parts.push(FPart::Lit(text.clone()));
                        }
                        FPart::Expr(inner, spec) => {
                            let mut inner = self.extract_fstring_calls_inner(
                                inner, scope, counter, prelude,
                            )?;
                            // chr(call): keep the character shape,
                            // park the code in a u8 temporary.
                            let chr_arg = match &inner.kind {
                                PyExprKind::Call { func, args, kwargs }
                                    if matches!(&func.kind, PyExprKind::Name(n) if n == "chr")
                                        && args.len() == 1
                                        && kwargs.is_empty()
                                        && expr_has_call(&args[0]) =>
                                {
                                    Some(args[0].clone())
                                }
                                _ => None,
                            };
                            if let Some(arg) = chr_arg {
                                let temp = self.fmt_temp_for_value(
                                    &arg, true, scope, counter, prelude,
                                )?;
                                inner = PyExpr {
                                    kind: PyExprKind::Call {
                                        func: Box::new(PyExpr {
                                            kind: PyExprKind::Name(
                                                "chr".to_string(),
                                            ),
                                            line,
                                        }),
                                        args: vec![temp],
                                        kwargs: Vec::new(),
                                    },
                                    line,
                                };
                            } else if expr_has_call(&inner)
                                && self.str_operand(&inner, scope)?.is_none()
                            {
                                inner = self.fmt_temp_for_value(
                                    &inner, false, scope, counter, prelude,
                                )?;
                            }
                            new_parts
                                .push(FPart::Expr(Box::new(inner), *spec));
                        }
                    }
                }
                PyExprKind::FString(new_parts)
            }
            PyExprKind::Bin(left, op, right) => PyExprKind::Bin(
                Box::new(self.extract_fstring_calls_inner(left, scope, counter, prelude)?),
                *op,
                Box::new(self.extract_fstring_calls_inner(right, scope, counter, prelude)?),
            ),
            PyExprKind::Compare(left, op, right) => PyExprKind::Compare(
                Box::new(self.extract_fstring_calls_inner(left, scope, counter, prelude)?),
                *op,
                Box::new(self.extract_fstring_calls_inner(right, scope, counter, prelude)?),
            ),
            PyExprKind::BoolOp(word, left, right) => PyExprKind::BoolOp(
                word,
                Box::new(self.extract_fstring_calls_inner(left, scope, counter, prelude)?),
                Box::new(self.extract_fstring_calls_inner(right, scope, counter, prelude)?),
            ),
            PyExprKind::Neg(inner) => PyExprKind::Neg(Box::new(
                self.extract_fstring_calls_inner(inner, scope, counter, prelude)?,
            )),
            PyExprKind::Invert(inner) => PyExprKind::Invert(Box::new(
                self.extract_fstring_calls_inner(inner, scope, counter, prelude)?,
            )),
            PyExprKind::Not(inner) => PyExprKind::Not(Box::new(
                self.extract_fstring_calls_inner(inner, scope, counter, prelude)?,
            )),
            PyExprKind::Attr(obj, attr) => PyExprKind::Attr(
                Box::new(self.extract_fstring_calls_inner(obj, scope, counter, prelude)?),
                attr.clone(),
            ),
            PyExprKind::Call { func, args, kwargs } => PyExprKind::Call {
                func: Box::new(self.extract_fstring_calls_inner(func, scope, counter, prelude)?),
                args: args
                    .iter()
                    .map(|arg| {
                        self.extract_fstring_calls_inner(arg, scope, counter, prelude)
                    })
                    .collect::<Result<Vec<_>, _>>()?,
                kwargs: kwargs
                    .iter()
                    .map(|(name, value)| {
                        Ok((
                            name.clone(),
                            self.extract_fstring_calls_inner(value, scope, counter, prelude)?,
                        ))
                    })
                    .collect::<Result<Vec<_>, String>>()?,
            },
            PyExprKind::List(items) => PyExprKind::List(
                items
                    .iter()
                    .map(|item| {
                        self.extract_fstring_calls_inner(item, scope, counter, prelude)
                    })
                    .collect::<Result<Vec<_>, _>>()?,
            ),
            PyExprKind::Tuple(items) => PyExprKind::Tuple(
                items
                    .iter()
                    .map(|item| {
                        self.extract_fstring_calls_inner(item, scope, counter, prelude)
                    })
                    .collect::<Result<Vec<_>, _>>()?,
            ),
            PyExprKind::Index(obj, index) => PyExprKind::Index(
                Box::new(self.extract_fstring_calls_inner(obj, scope, counter, prelude)?),
                Box::new(self.extract_fstring_calls_inner(index, scope, counter, prelude)?),
            ),
            PyExprKind::Select { cond, then, els } => PyExprKind::Select {
                cond: Box::new(self.extract_fstring_calls_inner(cond, scope, counter, prelude)?),
                then: Box::new(self.extract_fstring_calls_inner(then, scope, counter, prelude)?),
                els: Box::new(self.extract_fstring_calls_inner(els, scope, counter, prelude)?),
            },
            _ => return Ok(expr.clone()),
        };
        Ok(PyExpr { kind, line })
    }

    fn fmt_temp_for_value(
        &mut self,
        value: &PyExpr,
        force_u8: bool,
        scope: &mut Scope,
        counter: &mut usize,
        prelude: &mut Vec<Stmt>,
    ) -> Result<PyExpr, String> {
        let is16 = !force_u8
            && (self.is_u16_expr(value, scope)
                || const_eval(value).is_some_and(|v| v > 255));
        let name = format!(
            "__py_fmt{}_{}",
            if is16 { 16 } else { 8 },
            *counter
        );
        *counter += 1;
        if is16 {
            let translated = self.expr16(value, scope)?;
            if self.declared.insert(name.clone()) {
                prelude.push(Stmt::Let16 {
                    name: name.clone(),
                    init: Some(translated),
                });
            } else {
                prelude.push(Stmt::Assign16 {
                    name: name.clone(),
                    expr: translated,
                });
            }
            self.vars16.insert(name.clone());
        } else {
            let translated = self.expr(value, scope)?;
            if self.declared.insert(name.clone()) {
                prelude.push(Stmt::Let {
                    name: name.clone(),
                    init: Some(translated),
                });
            } else {
                prelude.push(Stmt::Assign {
                    name: name.clone(),
                    expr: translated,
                });
            }
        }
        scope.available.insert(name.clone());
        Ok(PyExpr { kind: PyExprKind::Name(name), line: value.line })
    }

    /// Exact streaming form for print/write: literal bytes and
    /// interpolations with Python digit counts (no padding to
    /// the type maximum; width is a minimum). Returns None
    /// when the expression is not string-shaped.
    fn stream_string_stmts(
        &mut self,
        expr: &PyExpr,
        scope: &Scope,
    ) -> Result<Option<Vec<Stmt>>, String> {
        match &expr.kind {
            PyExprKind::FString(parts) => {
                let mut stmts = Vec::new();
                for part in parts {
                    match part {
                        FPart::Lit(text) => {
                            for byte in string_bytes(text, expr.line)? {
                                stmts.push(Stmt::UartWriteByte(Expr::Lit(
                                    byte as u32,
                                )));
                            }
                        }
                        FPart::Expr(inner, spec) => {
                            stmts.extend(self.stream_interpolation_stmts(
                                inner, *spec, scope,
                            )?);
                        }
                    }
                }
                Ok(Some(stmts))
            }
            PyExprKind::Bin(left, PyBinOp::Add, right) => {
                let left_stmts = self.stream_string_stmts(left, scope)?;
                let right_stmts = self.stream_string_stmts(right, scope)?;
                match (left_stmts, right_stmts) {
                    (Some(mut a), Some(b)) => {
                        a.extend(b);
                        Ok(Some(a))
                    }
                    (Some(_), None) | (None, Some(_)) => Err(err(
                        expr.line,
                        "cannot concatenate a string with a \
                         non-string; both sides of + must be strings",
                    )),
                    (None, None) => Ok(None),
                }
            }
            PyExprKind::Bin(left, PyBinOp::Mul, right) => {
                let left_stmts = self.stream_string_stmts(left, scope)?;
                let right_stmts = self.stream_string_stmts(right, scope)?;
                let (stmts, count_expr) = match (left_stmts, right_stmts) {
                    (Some(a), None) => (a, right),
                    (None, Some(b)) => (b, left),
                    (Some(_), Some(_)) => {
                        return Err(err(
                            expr.line,
                            "cannot multiply two strings; repetition \
                             is string * count: \"ab\" * 3",
                        ));
                    }
                    (None, None) => return Ok(None),
                };
                let Some(count) = const_eval(count_expr) else {
                    return Err(err(
                        count_expr.line,
                        "string repetition count must be a literal: \
                         \"ab\" * 3 (the length is fixed at compile time)",
                    ));
                };
                if !(0..=64).contains(&count) {
                    return Err(err(
                        count_expr.line,
                        format!(
                            "string repetition count {count} is out of \
                             range 0..=64"
                        ),
                    ));
                }
                let mut out = Vec::new();
                for _ in 0..count {
                    out.extend(stmts.iter().cloned());
                }
                Ok(Some(out))
            }
            _ => {
                if let Some(operand) = self.str_operand(expr, scope)? {
                    let mut stmts = Vec::new();
                    for elem in &operand.elems {
                        stmts.push(Stmt::UartWriteByte(
                            self.str_elem_expr(elem, scope)?,
                        ));
                    }
                    return Ok(Some(stmts));
                }
                Ok(None)
            }
        }
    }

    fn stream_interpolation_stmts(
        &mut self,
        inner: &PyExpr,
        spec: FmtSpec,
        scope: &Scope,
    ) -> Result<Vec<Stmt>, String> {
        if let PyExprKind::Bool(value) = &inner.kind {
            if spec.is_plain() {
                let text: &[u8] = if *value { b"True" } else { b"False" };
                return Ok(text
                    .iter()
                    .map(|b| Stmt::UartWriteByte(Expr::Lit(*b as u32)))
                    .collect());
            }
            return Ok(spec
                .format_exact(*value as u32)
                .into_iter()
                .map(|b| Stmt::UartWriteByte(Expr::Lit(b as u32)))
                .collect());
        }
        if let Some(bytes) = const_string(inner) {
            if !spec.is_plain() {
                return Err(err(
                    inner.line,
                    "a format spec like :03d only applies to numbers; \
                     a string interpolation takes no spec: f\"{message}\"",
                ));
            }
            return Ok(bytes
                .into_iter()
                .map(|b| Stmt::UartWriteByte(Expr::Lit(b as u32)))
                .collect());
        }
        if let Some(operand) = self.str_operand(inner, scope)? {
            if !spec.is_plain() {
                return Err(err(
                    inner.line,
                    "a format spec like :03d only applies to numbers; \
                     a string interpolation takes no spec: f\"{message}\"",
                ));
            }
            let mut stmts = Vec::new();
            for elem in &operand.elems {
                stmts.push(Stmt::UartWriteByte(
                    self.str_elem_expr(elem, scope)?,
                ));
            }
            return Ok(stmts);
        }
        if let PyExprKind::Name(name) = &inner.kind {
            if let Some(info) = self.array_info(name, scope) {
                if info.kind != ArrayKind::Str {
                    return Err(err(
                        inner.line,
                        "lists/tuples cannot be interpolated in an \
                         f-string; print them separately: print(data) \
                         or interpolate one element: f\"{data[0]}\"",
                    ));
                }
            }
        }
        match &inner.kind {
            PyExprKind::List(_) | PyExprKind::Tuple(_) => {
                return Err(err(
                    inner.line,
                    "lists/tuples cannot be interpolated in an \
                     f-string; print them separately: print(data) \
                     or interpolate one element: f\"{data[0]}\"",
                ));
            }
            PyExprKind::NoneLit => {
                return Err(err(
                    inner.line,
                    "None cannot be interpolated in an f-string",
                ));
            }
            PyExprKind::Float(_) => {
                return Err(err(
                    inner.line,
                    "floats cannot be interpolated in an f-string \
                     (variables are u8/u16 integers)",
                ));
            }
            PyExprKind::Compare(..)
            | PyExprKind::BoolOp(..)
            | PyExprKind::Not(_) => {
                return Err(err(
                    inner.line,
                    "a comparison cannot be interpolated in an \
                     f-string; assign the flag first with an if, \
                     then interpolate the variable",
                ));
            }
            _ => {}
        }
        if let Some(value) = const_eval(inner) {
            if !(0..=65535).contains(&value) {
                return Err(err(
                    inner.line,
                    format!(
                        "value {value} does not fit in u8 (0..=255) \
                         or u16 (0..=65535): variables are unsigned"
                    ),
                ));
            }
            return Ok(spec
                .format_exact(value as u32)
                .into_iter()
                .map(|b| Stmt::UartWriteByte(Expr::Lit(b as u32)))
                .collect());
        }
        let is16 = self.is_u16_expr(inner, scope);
        let width = spec.width.unwrap_or(0);
        if spec.kind == FmtKind::Dec && width == 0 && !spec.zero_pad {
            // Plain decimal reuses the UART decimal subroutine.
            return Ok(vec![Stmt::UartPrintDec(
                self.expr16(inner, scope)?,
            )]);
        }
        // Formatted forms park the value in a u16 temporary so
        // digit tests never re-evaluate it.
        let temp = "__py_fmt16_0".to_string();
        let translated = self.expr16(inner, scope)?;
        let mut stmts = Vec::new();
        if self.declared.insert(temp.clone()) {
            stmts.push(Stmt::Let16 {
                name: temp.clone(),
                init: Some(translated),
            });
        } else {
            stmts.push(Stmt::Assign16 {
                name: temp.clone(),
                expr: translated,
            });
        }
        self.vars16.insert(temp.clone());
        let temp16 = || Expr16::Var(temp.clone());
        if spec.kind == FmtKind::Dec {
            // One conditional pad per width slot, then the
            // exact decimal subroutine.
            for slot in 1..width {
                let threshold = 10u64.pow((width - slot) as u32);
                let pad_stmt =
                    Stmt::UartWriteByte(Expr::Lit(spec.pad_byte() as u32));
                if threshold > 65535 {
                    stmts.push(pad_stmt);
                } else {
                    stmts.push(Stmt::If {
                        cond: Cond::Cmp16(
                            temp16(),
                            CmpOp::Lt,
                            Expr16::Lit(threshold as u16),
                        ),
                        then: vec![pad_stmt],
                        els: Vec::new(),
                    });
                }
            }
            stmts.push(Stmt::UartPrintDec(temp16()));
            return Ok(stmts);
        }
        // Hex/binary: conditional digit per power, suppressed
        // above the width like Python.
        let base = spec.base();
        let max_digits = spec.max_digits(is16);
        let total = spec.max_len(is16);
        for power in (0..total).rev() {
            if power >= max_digits {
                stmts.push(Stmt::UartWriteByte(Expr::Lit(
                    spec.pad_byte() as u32,
                )));
                continue;
            }
            let divisor = base.pow(power as u32);
            let digit16 = if spec.kind == FmtKind::Bin {
                Expr16::Bin(
                    Box::new(Expr16::Shift {
                        left: Box::new(temp16()),
                        dir: ShiftDir::Right,
                        count: Box::new(Expr16::Lit(power as u16)),
                    }),
                    BinOp::And,
                    Box::new(Expr16::Lit(1)),
                )
            } else {
                Expr16::Bin(
                    Box::new(Expr16::Bin(
                        Box::new(temp16()),
                        BinOp::FloorDiv,
                        Box::new(Expr16::Lit(divisor as u16)),
                    )),
                    BinOp::Mod,
                    Box::new(Expr16::Lit(base as u16)),
                )
            };
            let char_expr = match spec.kind {
                FmtKind::Hex | FmtKind::HexUpper => {
                    let letter = if spec.kind == FmtKind::Hex {
                        b'a' as u16
                    } else {
                        b'A' as u16
                    };
                    Expr::Select {
                        cond: Box::new(Cond::Cmp16(
                            digit16.clone(),
                            CmpOp::Ge,
                            Expr16::Lit(10),
                        )),
                        then: Box::new(Expr::LowByte(Box::new(Expr16::Bin(
                            Box::new(Expr16::Bin(
                                Box::new(Expr16::Lit(letter)),
                                BinOp::Add,
                                Box::new(digit16.clone()),
                            )),
                            BinOp::Sub,
                            Box::new(Expr16::Lit(10)),
                        )))),
                        els: Box::new(Expr::LowByte(Box::new(Expr16::Bin(
                            Box::new(Expr16::Lit(b'0' as u16)),
                            BinOp::Add,
                            Box::new(digit16),
                        )))),
                    }
                }
                _ => Expr::LowByte(Box::new(Expr16::Bin(
                    Box::new(Expr16::Lit(b'0' as u16)),
                    BinOp::Add,
                    Box::new(digit16),
                ))),
            };
            let pad_needed = power + 1 <= width;
            if power == 0 {
                stmts.push(Stmt::UartWriteByte(char_expr));
            } else {
                stmts.push(Stmt::If {
                    cond: Cond::Cmp16(
                        temp16(),
                        CmpOp::Ge,
                        Expr16::Lit(divisor as u16),
                    ),
                    then: vec![Stmt::UartWriteByte(char_expr)],
                    els: if pad_needed {
                        vec![Stmt::UartWriteByte(Expr::Lit(
                            spec.pad_byte() as u32,
                        ))]
                    } else {
                        Vec::new()
                    },
                });
            }
        }
        Ok(stmts)
    }

    /// Resolve a string-shaped expression to its elements, or
    /// None when the expression is not a string at all (a u8, a
    /// list, a pin...). String-shaped but invalid (concatenating
    /// a number, `.split()`, repeating by a variable) is an
    /// error, so callers can tell "not a string" from "bad
    /// string" and phrase their own errors.
    fn str_operand(
        &self,
        expr: &PyExpr,
        scope: &Scope,
    ) -> Result<Option<StrOperand>, String> {
        match &expr.kind {
            PyExprKind::Str(value) => Ok(Some(StrOperand {
                elems: string_bytes(value, expr.line)?
                    .into_iter()
                    .map(StrElem::Byte)
                    .collect(),
                display: "a string literal".to_string(),
            })),
            PyExprKind::FString(parts) => Ok(Some(StrOperand {
                elems: self.fstring_elems(parts, scope, expr.line)?,
                display: "an f-string".to_string(),
            })),
            PyExprKind::Name(name) => {
                if let Some(info) = self.array_info(name, scope) {
                    if info.kind == ArrayKind::Str {
                        let elems = (0..info.len)
                            .map(|i| {
                                StrElem::Expr(PyExpr {
                                    kind: PyExprKind::Index(
                                        Box::new(PyExpr {
                                            kind: PyExprKind::Name(name.clone()),
                                            line: expr.line,
                                        }),
                                        Box::new(PyExpr {
                                            kind: PyExprKind::Int(i as i64),
                                            line: expr.line,
                                        }),
                                    ),
                                    line: expr.line,
                                })
                            })
                            .collect();
                        return Ok(Some(StrOperand {
                            elems,
                            display: format!("'{name}'"),
                        }));
                    }
                }
                Ok(None)
            }
            PyExprKind::Bin(left, PyBinOp::Add, right) => {
                let left_op = self.str_operand(left, scope)?;
                let right_op = self.str_operand(right, scope)?;
                match (left_op, right_op) {
                    (Some(mut a), Some(b)) => {
                        a.elems.extend(b.elems);
                        a.display = "a concatenated string".to_string();
                        Ok(Some(a))
                    }
                    (Some(a), None) => Err(err(
                        expr.line,
                        format!(
                            "cannot concatenate {} with a non-string; \
                             both sides of + must be strings (use \
                             chr(x) to turn a u8 code into a \
                             1-character string)",
                            a.display
                        ),
                    )),
                    (None, Some(b)) => Err(err(
                        expr.line,
                        format!(
                            "cannot concatenate a non-string with {}; \
                             both sides of + must be strings (use \
                             chr(x) to turn a u8 code into a \
                             1-character string)",
                            b.display
                        ),
                    )),
                    (None, None) => Ok(None),
                }
            }
            PyExprKind::Bin(left, PyBinOp::Mul, right) => {
                let left_op = self.str_operand(left, scope)?;
                let right_op = self.str_operand(right, scope)?;
                let (operand, count_expr) = match (left_op, right_op) {
                    (Some(a), None) => (a, right),
                    (None, Some(b)) => (b, left),
                    (Some(_), Some(_)) => {
                        return Err(err(
                            expr.line,
                            "cannot multiply two strings; repetition \
                             is string * count: \"ab\" * 3",
                        ));
                    }
                    (None, None) => return Ok(None),
                };
                let Some(count) = const_eval(count_expr) else {
                    return Err(err(
                        count_expr.line,
                        "string repetition count must be a literal: \
                         \"ab\" * 3 (the length is fixed at compile time)",
                    ));
                };
                if !(0..=64).contains(&count) {
                    return Err(err(
                        count_expr.line,
                        format!(
                            "string repetition count {count} is out of \
                             range 0..=64"
                        ),
                    ));
                }
                let elems: Vec<StrElem> = (0..count as usize)
                    .flat_map(|_| operand.elems.iter().cloned())
                    .collect();
                Ok(Some(StrOperand {
                    elems,
                    display: "a repeated string".to_string(),
                }))
            }
            PyExprKind::Call { func, args, kwargs } => {
                match &func.kind {
                    // chr(x): a 1-character string with code x.
                    PyExprKind::Name(name)
                        if name == "chr" && !self.functions.contains_key(name) =>
                    {
                        self.reject_kwargs(kwargs, expr.line, "chr")?;
                        if args.len() != 1 {
                            return Err(err(
                                expr.line,
                                "chr() takes exactly one argument: chr(65)",
                            ));
                        }
                        if let Some(code) = const_eval(&args[0]) {
                            if !(0..=255).contains(&code) {
                                return Err(err(
                                    args[0].line,
                                    format!(
                                        "chr({code}) is out of range: \
                                         codes are u8 (0..=255)"
                                    ),
                                ));
                            }
                            return Ok(Some(StrOperand {
                                elems: vec![StrElem::Byte(code as u8)],
                                display: "chr(...)".to_string(),
                            }));
                        }
                        Ok(Some(StrOperand {
                            elems: vec![StrElem::Expr(args[0].clone())],
                            display: "chr(...)".to_string(),
                        }))
                    }
                    // "hello".upper() / message.strip(): method on
                    // a string operand.
                    PyExprKind::Attr(obj, method) => {
                        let Some(mut operand) = self.str_operand(obj, scope)?
                        else {
                            return Ok(None);
                        };
                        self.reject_kwargs(kwargs, expr.line, "a method call")?;
                        if matches!(method.as_str(), "upper" | "lower") {
                            if !args.is_empty() {
                                return Err(err(
                                    expr.line,
                                    format!(".{method}() takes no arguments"),
                                ));
                            }
                            for elem in &mut operand.elems {
                                match elem {
                                    StrElem::Byte(byte) => {
                                        *byte = if method == "upper" {
                                            byte.to_ascii_uppercase()
                                        } else {
                                            byte.to_ascii_lowercase()
                                        };
                                    }
                                    StrElem::Expr(_) => {
                                        return Err(self.string_method_error(
                                            &operand.display,
                                            method,
                                            expr.line,
                                        ));
                                    }
                                }
                            }
                            operand.display =
                                format!("a .{method}() string");
                            return Ok(Some(operand));
                        }
                        Err(self.string_method_error(
                            &operand.display,
                            method,
                            expr.line,
                        ))
                    }
                    _ => Ok(None),
                }
            }
            _ => Ok(None),
        }
    }

    /// Translate one string element to a u8 expression.
    fn str_elem_expr(
        &mut self,
        elem: &StrElem,
        scope: &Scope,
    ) -> Result<Expr, String> {
        match elem {
            StrElem::Byte(byte) => Ok(Expr::Lit(*byte as u32)),
            StrElem::Expr(expr) => self.expr(expr, scope),
        }
    }

    /// Validate an index expression against a length. A literal
    /// index (negative counts from the end, like Python) is
    /// checked at compile time and folded; a variable index is
    /// translated as-is and is NOT bounds-checked at runtime.
    fn index_expr(
        &mut self,
        array_name: &str,
        len: usize,
        index: &PyExpr,
        scope: &Scope,
    ) -> Result<Expr, String> {
        if let Some(value) = const_eval(index) {
            let resolved = if value < 0 { value + len as i64 } else { value };
            if resolved < 0 || resolved >= len as i64 {
                return Err(err(
                    index.line,
                    if len == 0 {
                        format!(
                            "index {value} is out of range for \
                             '{array_name}': it is empty"
                        )
                    } else {
                        format!(
                            "index {value} is out of range for \
                             '{array_name}' with {len} element(s) \
                             (valid: 0..={} or -{len}..=-1)",
                            len - 1
                        )
                    },
                ));
            }
            return Ok(Expr::Lit(resolved as u32));
        }
        self.expr(index, scope)
    }

    /// `data[i]` as a value.
    fn index_read(
        &mut self,
        obj: &PyExpr,
        index: &PyExpr,
        line: usize,
        scope: &Scope,
    ) -> Result<Expr, String> {
        match &obj.kind {
            PyExprKind::Name(name) => {
                if scope.params.contains(name) {
                    return Err(err(
                        line,
                        format!(
                            "'{name}' is a parameter; lists/tuples/strings \
                             cannot be passed as parameters (use a \
                             top-level one instead)"
                        ),
                    ));
                }
                if let Some(info) = self.array_info(name, scope) {
                    let index = self.index_expr(name, info.len, index, scope)?;
                    return Ok(Expr::Index { name: info.canonical, index: Box::new(index) });
                }
                if self.arrays.contains_key(name) {
                    return Err(err(
                        line,
                        format!(
                            "undefined list/tuple/string '{name}' here \
                             (assign it first: {name} = [0, 0] or \
                             {name} = \"hello\"; one created inside \
                             another function is not visible)"
                        ),
                    ));
                }
                if scope.available.contains(name) {
                    return Err(err(
                        line,
                        format!(
                            "'{name}' is a single u8 variable, not a \
                             list/tuple/string; only those can be indexed"
                        ),
                    ));
                }
                Err(err(
                    line,
                    format!("undefined variable '{name}' (assign it first: {name} = [0, 0])"),
                ))
            }
            PyExprKind::List(items) | PyExprKind::Tuple(items) => {
                // A literal indexed by a literal folds to the
                // element; a variable index needs real storage.
                if let Some(value) = const_eval(index) {
                    let len = items.len();
                    let resolved = if value < 0 { value + len as i64 } else { value };
                    if resolved < 0 || resolved >= len as i64 {
                        return Err(err(
                            index.line,
                            format!("index {value} is out of range for a literal with {len} element(s)"),
                        ));
                    }
                    return self.expr(&items[resolved as usize], scope);
                }
                Err(err(
                    line,
                    "assign the list to a variable first to index it                      with a variable: data = [10, 20]; x = data[i]",
                ))
            }
            PyExprKind::Index(..) => Err(err(
                line,
                "list/string elements are single u8 codes and cannot \
                 be indexed again",
            )),
            _ => {
                // "hello"[1], ("he" + "llo")[-1], chr(x)[0]: a
                // string operand indexed by a literal folds to
                // that character's code; a variable index needs
                // real storage, so assign it first.
                if let Some(operand) = self.str_operand(obj, scope)? {
                    if let Some(value) = const_eval(index) {
                        let len = operand.elems.len();
                        let resolved =
                            if value < 0 { value + len as i64 } else { value };
                        if resolved < 0 || resolved >= len as i64 {
                            return Err(err(
                                index.line,
                                format!(
                                    "index {value} is out of range for \
                                     {} with {len} character(s)",
                                    operand.display
                                ),
                            ));
                        }
                        let elem = operand.elems[resolved as usize].clone();
                        return self.str_elem_expr(&elem, scope);
                    }
                    return Err(err(
                        line,
                        "assign the string to a variable first to \
                         index it with a variable: message = \"hello\"; \
                         x = message[i]",
                    ));
                }
                Err(err(
                    line,
                    "only a list/tuple/string variable can be \
                     indexed: data[i] / message[i]",
                ))
            }
        }
    }

    /// Error for methods on a named list/tuple/string: fixed
    /// size means no growth, strings have no runtime library,
    /// and search methods would need a loop an expression
    /// cannot emit.
    fn list_method_error(
        &self,
        name: &str,
        kind: ArrayKind,
        method: &str,
        line: usize,
    ) -> String {
        if kind == ArrayKind::Str {
            return self.string_method_error(&format!("'{name}'"), method, line);
        }
        match method {
            "append" | "pop" | "insert" | "remove" | "extend" | "clear"
            | "sort" | "reverse" => err(
                line,
                format!(
                    "'{name}.{method}()' is not supported: lists have a                      fixed size decided at compile time, so they cannot                      grow or shrink; assign elements by index instead:                      {name}[i] = value"
                ),
            ),
            "index" | "count" => err(
                line,
                format!(
                    "'{name}.{method}()' is not supported; search with a                      loop instead: for i in range(len({name})): ..."
                ),
            ),
            other => err(
                line,
                format!(
                    "lists have no method '.{other}()' here; use indexing                      ({name}[i]), len({name}) or a for loop"
                ),
            ),
        }
    }

    /// If `obj.method(...)` is a method call on a list/tuple/
    /// string, the error for it; None when obj is something else
    /// (pin, ADC, PWM, module...). String `.upper()`/`.lower()`
    /// of a literal DO fold, but only in a string context
    /// (assignment, comparison, len, for): as a bare value or
    /// statement there is nowhere for the result to go.
    fn array_method_error(
        &self,
        obj: &PyExpr,
        method: &str,
        line: usize,
        scope: &Scope,
    ) -> Result<Option<String>, String> {
        if let PyExprKind::Name(name) = &obj.kind {
            if let Some(info) = self.array_info(name, scope) {
                return Ok(Some(
                    self.list_method_error(name, info.kind, method, line),
                ));
            }
        }
        if let Some(operand) = self.str_operand(obj, scope)? {
            if matches!(method, "upper" | "lower")
                && operand
                    .elems
                    .iter()
                    .all(|elem| matches!(elem, StrElem::Byte(_)))
            {
                return Ok(Some(err(
                    line,
                    format!(
                        ".{method}() makes a string; assign it or \
                         compare it: message = \"hello\".{method}() \
                         or command == \"ON\".lower()"
                    ),
                )));
            }
            return Ok(Some(self.string_method_error(
                &operand.display,
                method,
                line,
            )));
        }
        Ok(None)
    }

    /// `len(data)` / `len("hello")`: a compile-time constant.
    fn len_expr(
        &mut self,
        args: &[PyExpr],
        kwargs: &[(String, PyExpr)],
        line: usize,
        scope: &Scope,
    ) -> Result<Expr, String> {
        self.reject_kwargs(kwargs, line, "len")?;
        if args.len() != 1 {
            return Err(err(line, "len() takes exactly one argument: len(data)"));
        }
        match &args[0].kind {
            PyExprKind::Name(name) => {
                if let Some(info) = self.array_info(name, scope) {
                    return Ok(Expr::Lit(info.len as u32));
                }
                if scope.params.contains(name) || scope.available.contains(name) {
                    return Err(err(
                        line,
                        format!(
                            "len() needs a list/tuple/string; '{name}' \
                             is a single u8 value"
                        ),
                    ));
                }
                Err(err(
                    line,
                    format!("undefined variable '{name}' (assign it first: {name} = [0, 0])"),
                ))
            }
            PyExprKind::List(items) | PyExprKind::Tuple(items) => {
                Ok(Expr::Lit(items.len() as u32))
            }
            _ => {
                if let Some(operand) = self.str_operand(&args[0], scope)? {
                    return Ok(Expr::Lit(operand.elems.len() as u32));
                }
                Err(err(
                    line,
                    "len() needs a list/tuple/string: len(data) / \
                     len(message)",
                ))
            }
        }
    }



    /// Is this expression u16-typed in this scope? Pure check,
    /// no translation side effects: a literal past 255, a u16
    /// variable/parameter, `u16(...)`, `sensor.read_u16()`, a
    /// `-> u16` call, or arithmetic over any of those. Everything
    /// else (u8 variables, pins, lists elements, len/ord/chr,
    /// comparisons) is u8 here; invalid shapes still error when
    /// actually translated.
    fn is_u16_expr(&self, expr: &PyExpr, scope: &Scope) -> bool {
        if let Some(value) = const_eval(expr) {
            return value > 255;
        }
        match &expr.kind {
            PyExprKind::Name(name) => {
                scope.params16.contains(name)
                    || (!scope.params.contains(name)
                        && scope.available.contains(name)
                        && self.vars16.contains(name))
            }
            PyExprKind::Call { func, .. } => match &func.kind {
                PyExprKind::Name(name) => {
                    name == "u16"
                        || self
                            .functions
                            .get(name)
                            .is_some_and(|sig| sig.return16)
                }
                PyExprKind::Attr(obj, method) => {
                    method == "read_u16"
                        && matches!(&obj.kind, PyExprKind::Name(name)
                            if self.adcs.contains_key(name))
                }
                _ => false,
            },
            // Shifts and power take the left side's width: the
            // count/exponent may be u16 without widening the
            // result (`x << counter` stays u8, `x ** 2` too).
            PyExprKind::Bin(left, op, right) => {
                self.is_u16_expr(left, scope)
                    || (!matches!(op, PyBinOp::Shl | PyBinOp::Shr | PyBinOp::Pow)
                        && self.is_u16_expr(right, scope))
            }
            PyExprKind::Neg(inner) | PyExprKind::Invert(inner) => {
                self.is_u16_expr(inner, scope)
            }
            PyExprKind::Select { then, els, .. } => {
                self.is_u16_expr(then, scope) || self.is_u16_expr(els, scope)
            }
            _ => false,
        }
    }

    /// Translate an expression in a u16 context: u16 values stay
    /// u16, u8 values promote (high byte zero), literals must
    /// fit 0..=65535. Arithmetic wraps modulo 65536.
    fn expr16(&mut self, expr: &PyExpr, scope: &Scope) -> Result<Expr16, String> {
        if let Some(value) = const_eval(expr) {
            if !(0..=65535).contains(&value) {
                return Err(err(
                    expr.line,
                    format!("value {value} does not fit in u16 (0..=65535)"),
                ));
            }
            return Ok(Expr16::Lit(value as u16));
        }
        match &expr.kind {
            PyExprKind::Name(name)
                if scope.params16.contains(name)
                    || (!scope.params.contains(name)
                        && scope.available.contains(name)
                        && self.vars16.contains(name)) =>
            {
                Ok(Expr16::Var(name.clone()))
            }
            PyExprKind::Call { func, args, kwargs } => {
                // u16(x): explicit widening / forcing the width.
                if matches!(&func.kind, PyExprKind::Name(name) if name == "u16") {
                    self.reject_kwargs(kwargs, expr.line, "u16")?;
                    if args.len() != 1 {
                        return Err(err(
                            expr.line,
                            "u16() takes exactly one argument: u16(0) or u16(value)",
                        ));
                    }
                    return self.expr16(&args[0], scope);
                }
                // A -> u16 user function.
                if let PyExprKind::Name(name) = &func.kind {
                    if let Some(sig) = self.functions.get(name).cloned() {
                        if sig.return16 {
                            let args = self.translate_call_args(
                                name, &sig, args, kwargs, expr.line, scope,
                            )?;
                            return Ok(Expr16::Call {
                                name: name.clone(),
                                args,
                                line: expr.line,
                            });
                        }
                    }
                }
                // sensor.read_u16(): the full 10-bit conversion.
                if let PyExprKind::Attr(obj, method) = &func.kind {
                    if method == "read_u16" {
                        self.reject_kwargs(kwargs, expr.line, "a method call")?;
                        if let Some(analog) = self.adc_target(obj, expr.line)? {
                            if !args.is_empty() {
                                return Err(err(
                                    expr.line,
                                    ".read_u16() takes no arguments",
                                ));
                            }
                            self.register_adc_channel(analog);
                            return Ok(Expr16::AdcRead(analog));
                        }
                    }
                    // motor.freq() past 255 Hz fits in u16.
                    if method == "freq" {
                        if let Some(info) = self.pwm_target(obj, expr.line)? {
                            if !args.is_empty() {
                                return Err(err(
                                    expr.line,
                                    "the PWM frequency is fixed at construction \
                                     (both channels share Timer2); .freq() only \
                                     reads it back",
                                ));
                            }
                            let actual_hz =
                                (info.config.freq_actual_millihz + 500) / 1000;
                            return Ok(Expr16::Lit(actual_hz as u16));
                        }
                    }
                }
                // Anything else is a u8 value promoted: pin reads,
                // sensor.read(), len(), u8(...) truncation, a u8
                // function's return, ...
                Ok(Expr16::FromU8(Box::new(self.expr(expr, scope)?)))
            }
            PyExprKind::Select { .. } => {
                Ok(Expr16::FromU8(Box::new(self.expr(expr, scope)?)))
            }
            PyExprKind::FString(_) => Err(err(
                expr.line,
                "an f-string cannot be used as a number; assign it                  (message = f\"value: {x}\") or print it directly:                  print(f\"value: {x}\")",
            )),
            PyExprKind::Bin(left, op, right) => {
                if self.str_operand(left, scope)?.is_some()
                    || self.str_operand(right, scope)?.is_some()
                {
                    return Err(err(
                        expr.line,
                        "a string cannot be used as a number here; \
                         assign the string first (message = \"he\" + \"llo\"), \
                         compare it (command == \"on\"), or use a character \
                         code: message[0] / ord(\"A\")",
                    ));
                }
                match op {
                    PyBinOp::Add
                    | PyBinOp::Sub
                    | PyBinOp::BitAnd
                    | PyBinOp::BitOr
                    | PyBinOp::BitXor => Ok(Expr16::Bin(
                        Box::new(self.expr16_masked(left, scope, *op)?),
                        map_binop(*op),
                        Box::new(self.expr16_masked(right, scope, *op)?),
                    )),
                    PyBinOp::Mul => {
                        // Small constant factor stays repeated
                        // 16-bit addition of the operand evaluated
                        // once (the code this always generated);
                        // anything else is the __mul16 subroutine.
                        let small = match (const_eval(left), const_eval(right)) {
                            (Some(k), _) if (0..=16).contains(&k) => {
                                Some((k, right))
                            }
                            (_, Some(k)) if (0..=16).contains(&k) => {
                                Some((k, left))
                            }
                            _ => None,
                        };
                        if let Some((factor, var_side)) = small {
                            let operand = self.expr16(var_side, scope)?;
                            if factor == 1 {
                                return Ok(operand);
                            }
                            return Ok(Expr16::MulConst(
                                Box::new(operand),
                                factor as u16,
                            ));
                        }
                        Ok(Expr16::Bin(
                            Box::new(self.expr16(left, scope)?),
                            BinOp::Mul,
                            Box::new(self.expr16(right, scope)?),
                        ))
                    }
                    PyBinOp::FloorDiv | PyBinOp::Mod => {
                        check_divisor(right, *op, expr.line)?;
                        Ok(Expr16::Bin(
                            Box::new(self.expr16(left, scope)?),
                            map_binop(*op),
                            Box::new(self.expr16(right, scope)?),
                        ))
                    }
                    PyBinOp::Div => Err(err(
                        expr.line,
                        "'/' is float division and there are no floats \
                         here; use '//' for integer division: \
                         value // 10",
                    )),
                    PyBinOp::Shl | PyBinOp::Shr => Ok(Expr16::Shift {
                        left: Box::new(self.expr16(left, scope)?),
                        dir: if *op == PyBinOp::Shl {
                            ShiftDir::Left
                        } else {
                            ShiftDir::Right
                        },
                        count: Box::new(self.shift_count(right, scope, expr.line)?),
                    }),
                    PyBinOp::Pow => {
                        let synthetic = pow_desugar(left, right, expr.line)?;
                        self.expr16(&synthetic, scope)
                    }
                }
            }
            PyExprKind::Neg(inner) => Ok(Expr16::Bin(
                Box::new(Expr16::Lit(0)),
                BinOp::Sub,
                Box::new(self.expr16(inner, scope)?),
            )),
            PyExprKind::Invert(inner) => {
                // ~x inside the u16 width; a constant folds to
                // 65535 - x (~0 is 65535, ~-1 is 0 like Python).
                if let Some(value) = const_eval(inner) {
                    let inverted = -value - 1;
                    if (0..=65535).contains(&inverted) {
                        return Ok(Expr16::Lit(inverted as u16));
                    }
                }
                Ok(Expr16::Invert(Box::new(self.expr16(inner, scope)?)))
            }
            // Plain u8 shapes promote; invalid shapes (strings,
            // lists, comparisons, floats) error inside expr().
            _ => Ok(Expr16::FromU8(Box::new(self.expr(expr, scope)?))),
        }
    }

    /// Translate call arguments against a signature: keyword
    /// arguments bind by name and defaults fill the rest
    /// (bind_arguments), then u16 parameters take u16
    /// expressions (u8 values promote) and u8 parameters
    /// reject u16 values with the conversion hint.
    fn translate_call_args(
        &mut self,
        name: &str,
        sig: &FnSig,
        args: &[PyExpr],
        kwargs: &[(String, PyExpr)],
        line: usize,
        scope: &Scope,
    ) -> Result<Vec<CallArg>, String> {
        let display = name.rsplit("__").next().unwrap_or(name);
        let bound = bind_arguments(
            &format!("function '{display}'"),
            &sig.params,
            &sig.defaults,
            args,
            kwargs,
            line,
        )?;
        for arg in &bound {
            self.reject_list_argument(arg, display, scope)?;
        }
        let mut out = Vec::new();
        for (index, arg) in bound.iter().enumerate() {
            let param16 = sig.param16.get(index).copied().unwrap_or(false);
            if param16 {
                out.push(CallArg::U16(self.expr16(arg, scope)?));
            } else if self.is_u16_expr(arg, scope) {
                return Err(err(
                    arg.line,
                    format!(
                        "argument {} ('{}') of '{name}' is u8 but the value \
                         is u16; convert it with u8(...) (low byte) or \
                         annotate the parameter: def {display}({}: u16, ...):",
                        index + 1,
                        sig.params[index],
                        sig.params[index]
                    ),
                ));
            } else {
                out.push(CallArg::U8(self.expr(arg, scope)?));
            }
        }
        Ok(out)
    }

    fn expr(&mut self, expr: &PyExpr, scope: &Scope) -> Result<Expr, String> {
        // Pure literal arithmetic folds exactly, then must fit u8
        // in this context: `x = 200 + 100` declares a u16 (the
        // assignment path routes it to expr16 before reaching
        // here), so a big literal here means a u8 slot was
        // expected: a list element, a pin value, ...
        if let Some(value) = const_eval(expr) {
            if !(0..=255).contains(&value) {
                return Err(err(
                    expr.line,
                    if value < 0 {
                        format!(
                            "value {value} does not fit in u8 (0..=255) \
                             or u16 (0..=65535): variables are unsigned; \
                             subtraction wraps instead (0 - 1 is 255 in \
                             u8, 65535 in u16)"
                        )
                    } else {
                        format!(
                            "value {value} does not fit in u8 (0..=255); \
                             it is a u16 value: assign it to a u16 \
                             variable (counter = {value}) or convert \
                             it with u8(...) (low byte)"
                        )
                    },
                ));
            }
            return Ok(Expr::Lit(value as u32));
        }
        // A u16 value in a u8 context never narrows silently.
        if self.is_u16_expr(expr, scope) {
            return Err(err(
                expr.line,
                "this is a u16 value and cannot be used as u8; \
                 assign it to a u16 variable, use it in a u16 \
                 expression/comparison, or convert it explicitly \
                 with u8(...) (keeps the low byte)",
            ));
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
            PyExprKind::Str(value) => Err(err(
                expr.line,
                format!(
                    "a string of {} character(s) cannot be used as a \
                     single u8 value; assign it (message = \"hello\"), \
                     compare it (command == \"on\"), index it \
                     (\"hello\"[0] is the code) or take len(...)",
                    value.chars().count()
                ),
            )),
            PyExprKind::FString(_) => Err(err(
                expr.line,
                "an f-string cannot be used as a single u8 value;                  assign it (message = f\"value: {x}\"), compare it,                  index it, take len(...) or print it directly:                  print(f\"value: {x}\")",
            )),
            PyExprKind::Select { cond, then, els } => Ok(Expr::Select {
                cond: Box::new(self.cond(cond, scope)?),
                then: Box::new(self.expr(then, scope)?),
                els: Box::new(self.expr(els, scope)?),
            }),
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
            PyExprKind::Invert(inner) => {
                // ~x inside the u8 width; a constant folds to
                // 255 - x (~0 is 255, ~-1 is 0 like Python).
                if let Some(value) = const_eval(inner) {
                    let inverted = -value - 1;
                    if (0..=255).contains(&inverted) {
                        return Ok(Expr::Lit(inverted as u32));
                    }
                }
                Ok(Expr::Invert(Box::new(self.expr(inner, scope)?)))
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
                                || self.pwms.contains_key(name)
                                || self.uarts.contains_key(name) =>
                        {
                            format!(" (did you mean {name}.{attr}()?)")
                        }
                        _ => String::new(),
                    }
                ),
            )),
            PyExprKind::Call { func, args, kwargs } => self.call_expr(func, args, kwargs, expr.line, scope),
            PyExprKind::Index(obj, index) => self.index_read(obj, index, expr.line, scope),
            PyExprKind::List(items) => Err(err(
                expr.line,
                format!(
                    "a list of {} element(s) cannot be used as a single                      value; assign it first: data = [...]",
                    items.len()
                ),
            )),
            PyExprKind::Tuple(items) => Err(err(
                expr.line,
                format!(
                    "a tuple of {} element(s) cannot be used as a single                      value; assign it first: point = (...) or unpack it:                      a, b = ...",
                    items.len()
                ),
            )),
        }
    }

    fn name_expr(&self, name: &str, line: usize, scope: &Scope) -> Result<Expr, String> {
        if let Some(info) = self.array_info(name, scope) {
            return Err(err(
                line,
                format!(
                    "'{name}' is a {} of {} element(s) and cannot be \
                     used as a single value; index it ({name}[i]), \
                     take len({name}), iterate it (for x in {name}:){}",
                    info.kind.name(),
                    info.len,
                    if info.kind == ArrayKind::Str {
                        " or compare it (== / !=)"
                    } else {
                        ""
                    }
                ),
            ));
        }
        if scope.params16.contains(name)
            || (!scope.params.contains(name)
                && scope.available.contains(name)
                && self.vars16.contains(name))
        {
            return Err(err(
                line,
                format!(
                    "'{name}' is a u16 variable (0..=65535) and cannot \
                     be used as u8; convert it with u8({name}) (low \
                     byte) or use it in a u16 expression/comparison"
                ),
            ));
        }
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
        if self.uarts.contains_key(name) {
            return Err(err(
                line,
                format!(
                    "UART '{name}' cannot be used as a value; \
                     send with {name}.write(...) or print(...), \
                     receive with {name}.readchar()"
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
        // A string in a numeric expression: concatenation and
        // repetition only make sense where a string is expected
        // (assignment, comparison, len, for), which resolve the
        // operand before ever reaching here.
        if self.str_operand(left, scope)?.is_some()
            || self.str_operand(right, scope)?.is_some()
        {
            return Err(err(
                line,
                "a string cannot be used as a u8 number here; \
                 assign the string first (message = \"he\" + \"llo\"), \
                 compare it (command == \"on\"), or use a character \
                 code: message[0] / ord(\"A\")",
            ));
        }
        match op {
            PyBinOp::Add
            | PyBinOp::Sub
            | PyBinOp::BitAnd
            | PyBinOp::BitOr
            | PyBinOp::BitXor => {
                let left = self.expr_masked(left, scope, op)?;
                let right = self.expr_masked(right, scope, op)?;
                Ok(Expr::Bin(Box::new(left), map_binop(op), Box::new(right)))
            }
            PyBinOp::Mul => {
                // The PIC16 has no multiply instruction. A small
                // constant factor on a plain variable stays
                // repeated addition (the code this always
                // generated); anything else is the __mul16
                // subroutine, wrapping in u8.
                let small = match (const_eval(left), const_eval(right)) {
                    (Some(k), _) if (0..=16).contains(&k) => Some((k, right)),
                    (_, Some(k)) if (0..=16).contains(&k) => Some((k, left)),
                    _ => None,
                };
                if let Some((factor, var_side)) = small {
                    let plain = match &var_side.kind {
                        PyExprKind::Name(name)
                            if (scope.params.contains(name)
                                || scope.available.contains(name))
                                && self.array_info(name, scope).is_none() =>
                        {
                            Some(Expr::Var(name.clone()))
                        }
                        // data[i] * 3: repeated addition re-reads
                        // the element, so the index must be a
                        // literal or a plain variable (no call
                        // side effects).
                        PyExprKind::Index(obj, index)
                            if const_eval(index).is_some()
                                || matches!(&index.kind, PyExprKind::Name(n)
                                    if scope.params.contains(n)
                                        || scope.available.contains(n)) =>
                        {
                            Some(self.index_read(obj, index, line, scope)?)
                        }
                        _ => None,
                    };
                    if let Some(var) = plain {
                        if factor == 0 {
                            return Ok(Expr::Lit(0));
                        }
                        let mut result = var.clone();
                        for _ in 1..factor {
                            result = Expr::Bin(
                                Box::new(result),
                                BinOp::Add,
                                Box::new(var.clone()),
                            );
                        }
                        return Ok(result);
                    }
                }
                let left = self.expr(left, scope)?;
                let right = self.expr(right, scope)?;
                Ok(Expr::Bin(Box::new(left), BinOp::Mul, Box::new(right)))
            }
            PyBinOp::FloorDiv | PyBinOp::Mod => {
                check_divisor(right, op, line)?;
                let left = self.expr(left, scope)?;
                let right = self.expr(right, scope)?;
                Ok(Expr::Bin(Box::new(left), map_binop(op), Box::new(right)))
            }
            PyBinOp::Div => Err(err(
                line,
                "'/' is float division and there are no floats \
                 here; use '//' for integer division: value // 10",
            )),
            PyBinOp::Shl | PyBinOp::Shr => Ok(Expr::Shift {
                left: Box::new(self.expr(left, scope)?),
                dir: if op == PyBinOp::Shl {
                    ShiftDir::Left
                } else {
                    ShiftDir::Right
                },
                count: Box::new(self.shift_count(right, scope, line)?),
            }),
            PyBinOp::Pow => {
                let synthetic = pow_desugar(left, right, line)?;
                self.expr(&synthetic, scope)
            }
        }
    }

    /// One operand of a bitwise operator: a negative constant
    /// is a two's-complement mask truncated to the width
    /// (`x & -1` is x, `x & ~0x0F` clears the low nibble),
    /// everything else translates normally.
    fn expr_masked(
        &mut self,
        expr: &PyExpr,
        scope: &Scope,
        op: PyBinOp,
    ) -> Result<Expr, String> {
        if matches!(op, PyBinOp::BitAnd | PyBinOp::BitOr | PyBinOp::BitXor) {
            if let Some(value) = const_eval(expr) {
                if value < 0 {
                    return Ok(Expr::Lit(value.rem_euclid(256) as u32));
                }
            }
        }
        self.expr(expr, scope)
    }

    /// The u16 twin of `expr_masked`.
    fn expr16_masked(
        &mut self,
        expr: &PyExpr,
        scope: &Scope,
        op: PyBinOp,
    ) -> Result<Expr16, String> {
        if matches!(op, PyBinOp::BitAnd | PyBinOp::BitOr | PyBinOp::BitXor) {
            if let Some(value) = const_eval(expr) {
                if value < 0 {
                    return Ok(Expr16::Lit(value.rem_euclid(65536) as u16));
                }
            }
        }
        self.expr16(expr, scope)
    }

    /// A shift count as a u16 expression: a negative literal
    /// is an error (Python raises too), a huge literal caps
    /// at 255 (any count past the width already gives 0, and
    /// the left side still evaluates for its side effects).
    fn shift_count(
        &mut self,
        expr: &PyExpr,
        scope: &Scope,
        line: usize,
    ) -> Result<Expr16, String> {
        if let Some(value) = const_eval(expr) {
            if value < 0 {
                return Err(err(
                    line,
                    format!(
                        "negative shift count ({value}): shifting \
                         by a negative amount is an error, like \
                         in Python"
                    ),
                ));
            }
            if value > 255 {
                return Ok(Expr16::Lit(255));
            }
        }
        self.expr16(expr, scope)
    }

    /// Lists/tuples/strings cannot travel through parameters or
    /// returns: they are static allocations, so a function works
    /// on a top-level one directly instead of receiving it.
    fn reject_list_argument(
        &self,
        arg: &PyExpr,
        func_name: &str,
        scope: &Scope,
    ) -> Result<(), String> {
        let is_array = match &arg.kind {
            PyExprKind::List(_) | PyExprKind::Tuple(_) => true,
            PyExprKind::Name(name) => self.array_info(name, scope).is_some(),
            _ => self.str_operand(arg, scope)?.is_some(),
        };
        if is_array {
            return Err(err(
                arg.line,
                format!(
                    "lists/tuples/strings cannot be passed to \
                     '{func_name}(...)': they are fixed allocations; \
                     make it top-level and index/compare it inside \
                     the function (or pass one u8 code: message[0])"
                ),
            ));
        }
        Ok(())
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
                if name == "len" && !self.functions.contains_key(name) {
                    return self.len_expr(args, kwargs, line, scope);
                }
                if name == "ord" && !self.functions.contains_key(name) {
                    // ord("A") / ord(message) with len 1: the
                    // character's u8 code.
                    self.reject_kwargs(kwargs, line, "ord")?;
                    if args.len() != 1 {
                        return Err(err(
                            line,
                            "ord() takes exactly one argument: ord(\"A\")",
                        ));
                    }
                    let Some(operand) = self.str_operand(&args[0], scope)?
                    else {
                        return Err(err(
                            line,
                            "ord() needs a 1-character string: \
                             ord(\"A\") (a u8 code is already a number)",
                        ));
                    };
                    if operand.elems.len() != 1 {
                        return Err(err(
                            line,
                            format!(
                                "ord() needs exactly 1 character, {} \
                                 has {}; index it instead: message[i]",
                                operand.display,
                                operand.elems.len()
                            ),
                        ));
                    }
                    let elem = operand.elems[0].clone();
                    return self.str_elem_expr(&elem, scope);
                }
                if name == "chr" && !self.functions.contains_key(name) {
                    // chr(x) in a numeric context is just the
                    // code x; as a string it is resolved by
                    // str_operand in string contexts.
                    self.reject_kwargs(kwargs, line, "chr")?;
                    if args.len() != 1 {
                        return Err(err(
                            line,
                            "chr() takes exactly one argument: chr(65)",
                        ));
                    }
                    return self.expr(&args[0], scope);
                }
                if name == "u8" {
                    // u8(x): explicit truncation to the low byte.
                    // A u8 argument passes through; a constant
                    // wraps modulo 256.
                    self.reject_kwargs(kwargs, line, "u8")?;
                    if args.len() != 1 {
                        return Err(err(
                            line,
                            "u8() takes exactly one argument: u8(counter)",
                        ));
                    }
                    if let Some(value) = const_eval(&args[0]) {
                        return Ok(Expr::Lit(value.rem_euclid(256) as u32));
                    }
                    if self.is_u16_expr(&args[0], scope) {
                        return Ok(Expr::LowByte(Box::new(
                            self.expr16(&args[0], scope)?,
                        )));
                    }
                    return self.expr(&args[0], scope);
                }
                if let Some(sig) = self.functions.get(name).cloned() {
                    if sig.return16 {
                        return Err(err(
                            line,
                            format!(
                                "'{name}' returns u16 and cannot be used \
                                 as u8; assign it to a u16 variable or \
                                 convert it with u8({name}(...))"
                            ),
                        ));
                    }
                    let args = self.translate_call_args(
                        name, &sig, args, kwargs, line, scope,
                    )?;
                    return Ok(Expr::Call { name: name.clone(), args, line });
                }
                Err(self.builtin_call_error(name, line, true))
            }
            PyExprKind::Attr(obj, method) => {
                self.reject_kwargs(kwargs, line, "a method call")?;
                if let Some(error) =
                    self.array_method_error(obj, method, line, scope)?
                {
                    return Err(error);
                }
                if self.uart_target(obj, line)?.is_some() {
                    return self.uart_method_expr(method, args, line);
                }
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
                if self.is_uart_constructor(func) {
                    return Err(err(
                        line,
                        "assign the UART to a variable first: \
                         uart = UART(1, baudrate=9600)",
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
                "print() is a statement, not a value; put it on \
                 its own line: print(\"value:\", value)",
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
            "UART" if !self.imports.uart => err(
                line,
                "UART is not imported; add 'from machine import UART' at the top",
            ),
            "UART" => err(
                line,
                "assign the UART to a variable first: \
                 uart = UART(1, baudrate=9600)",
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
                "read_u16() returns a u16 (0..=1023) and cannot be \
                 used as u8; assign it to a u16 variable \
                 (value = sensor.read_u16()) or use .read() (0..=255)",
            );
        }
        err(
            line,
            format!(
                "unknown ADC method '.{method}()'; supported: .read() \
                 (0..=255) and .read_u16() (0..=1023)"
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

    /// `command == "on"` / `!=`: element-by-element code
    /// comparison with short-circuit (Cond::And / Cond::Or), so
    /// the first differing character decides. Different lengths
    /// are decided at compile time. Ordering (<, >, ...) is not
    /// supported: compare codes or lengths explicitly. Returns
    /// None when neither side is a string.
    fn string_compare(
        &mut self,
        left: &PyExpr,
        op: CmpOp,
        right: &PyExpr,
        line: usize,
        scope: &Scope,
    ) -> Result<Option<Cond>, String> {
        let left_op = self.str_operand(left, scope)?;
        let right_op = self.str_operand(right, scope)?;
        let (a, b) = match (left_op, right_op) {
            (Some(a), Some(b)) => (a, b),
            (Some(a), None) => {
                return Err(err(
                    line,
                    format!(
                        "cannot compare {} with a non-string; \
                         compare strings with strings (== / !=) or \
                         one character code: message[0] == ord(\"o\")",
                        a.display
                    ),
                ));
            }
            (None, Some(b)) => {
                return Err(err(
                    line,
                    format!(
                        "cannot compare a non-string with {}; \
                         compare strings with strings (== / !=) or \
                         one character code: message[0] == ord(\"o\")",
                        b.display
                    ),
                ));
            }
            (None, None) => return Ok(None),
        };
        if !matches!(op, CmpOp::Eq | CmpOp::Ne) {
            return Err(err(
                line,
                "strings only compare with == and != here (no \
                 lexicographic order); compare len(...) or \
                 character codes: message[0] < ord(\"m\")",
            ));
        }
        if a.elems.len() != b.elems.len() {
            // Decided at compile time; still translate the
            // element expressions so an undefined name inside
            // chr(...) is reported instead of silently skipped.
            for elem in a.elems.iter().chain(&b.elems) {
                if let StrElem::Expr(inner) = elem {
                    self.expr(inner, scope)?;
                }
            }
            return Ok(Some(if op == CmpOp::Eq {
                Cond::False
            } else {
                Cond::True
            }));
        }
        if a.elems.is_empty() {
            return Ok(Some(if op == CmpOp::Eq {
                Cond::True
            } else {
                Cond::False
            }));
        }
        // == is "every character equal" (And, short-circuit);
        // != is "some character differs" (Or).
        let mut cond: Option<Cond> = None;
        for (elem_a, elem_b) in a.elems.iter().zip(&b.elems) {
            let left = self.str_elem_expr(elem_a, scope)?;
            let right = self.str_elem_expr(elem_b, scope)?;
            let cmp = Cond::Cmp(left, op, right);
            cond = Some(match cond {
                None => cmp,
                Some(prev) if op == CmpOp::Eq => {
                    Cond::And(Box::new(prev), Box::new(cmp))
                }
                Some(prev) => Cond::Or(Box::new(prev), Box::new(cmp)),
            });
        }
        Ok(cond)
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
                if let Some(cond) =
                    self.string_compare(left, op, right, expr.line, scope)?
                {
                    return Ok(cond);
                }
                // Either side u16: compare in 16 bits, the
                // other side promotes (counter > 255, x < 1000).
                if self.is_u16_expr(left, scope) || self.is_u16_expr(right, scope)
                {
                    let left = self.expr16(left, scope)?;
                    let right = self.expr16(right, scope)?;
                    return Ok(Cond::Cmp16(left, op, right));
                }
                let left = self.expr(left, scope)?;
                let right = self.expr(right, scope)?;
                Ok(Cond::Cmp(left, op, right))
            }
            _ => {
                // Bare string: `if message:` is true when it is
                // not empty, like Python (length is compile-time).
                if let Some(operand) = self.str_operand(expr, scope)? {
                    let truthy = !operand.elems.is_empty();
                    return Ok(if truthy != negated {
                        Cond::True
                    } else {
                        Cond::False
                    });
                }
                // Bare value: `if button.value():` / `if x:` means
                // != 0 (and `if not x:` means == 0). A bare u16
                // compares both bytes against 0.
                let op = if negated { CmpOp::Eq } else { CmpOp::Ne };
                if self.is_u16_expr(expr, scope) {
                    let value = self.expr16(expr, scope)?;
                    return Ok(Cond::Cmp16(value, op, Expr16::Lit(0)));
                }
                let value = self.expr(expr, scope)?;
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

    fn is_uart_constructor(&self, func: &PyExpr) -> bool {
        match &func.kind {
            PyExprKind::Name(name) => name == "UART",
            PyExprKind::Attr(obj, attr) => {
                attr == "UART"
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
        &mut self,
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
        if (pin.name() == "RC6" || pin.name() == "RC7")
            && self.uart_config.is_some()
        {
            return Err(err(
                line,
                format!(
                    "pin {} is the UART {} pin (the program already \
                     uses the UART/print); it cannot also be a \
                     digital Pin",
                    pin.name(),
                    if pin.name() == "RC6" { "TX" } else { "RX" }
                ),
            ));
        }
        if !self.digital_pins.contains(&pin) {
            self.digital_pins.push(pin);
        }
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
        &mut self,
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
        // Runtime u16 value: duty_u16(counter) scales the
        // 0..=65535 range (codegen rounds to the nearest 1/256
        // step). duty_u8 of a u16 is a width error.
        if self.is_u16_expr(expr, scope) {
            if !is_u16 {
                return Err(err(
                    expr.line,
                    "duty_u8() takes a u8 (0..=255) but this value \
                     is u16; use duty_u16(...) for the full \
                     0..=65535 range, or duty_u8(u8(...)) for the \
                     low byte",
                ));
            }
            let value = self.expr16(expr, scope)?;
            return Ok(Stmt::PwmDuty {
                channel: info.channel,
                duty: PwmDuty::ScaledU16(value),
            });
        }
        // Runtime u8 value (variable, ADC reading, call...).
        // duty_u16(u8_variable) scales the same way: the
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
                             variable; assign it to a u16 variable \
                             (f = u16(motor.freq())) or note it is known \
                             at compile time from freq={}",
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

    // -- UART and print ------------------------------------------------------

    /// Register the program's one UART configuration. The first
    /// baud rate seen wins (a `UART(...)` constructor, or the
    /// 9600 default `print` fixes when no UART exists yet); a
    /// later constructor must ask for the same hardware setting.
    /// RC6/RC7 must not already be digital Pins.
    fn register_uart(
        &mut self,
        config: UartConfig,
        line: usize,
        context: &str,
    ) -> Result<UartConfig, String> {
        if let Some(existing) = self.uart_config {
            if existing.spbrg != config.spbrg || existing.brgh != config.brgh {
                return Err(err(
                    line,
                    format!(
                        "the UART is already configured at {} baud \
                         ({} real); {context} asks for {} baud, but \
                         the PIC16F877A has a single USART (RC6 TX / \
                         RC7 RX), so the whole program shares one \
                         baud rate (create the UART before the \
                         first print to choose it)",
                        existing.baud_requested,
                        existing.baud_actual,
                        config.baud_requested
                    ),
                ));
            }
            return Ok(existing);
        }
        for (name, (pin, _output)) in &self.pins {
            if pin.name() == "RC6" || pin.name() == "RC7" {
                return Err(err(
                    line,
                    format!(
                        "pin {} is already used as a digital Pin \
                         ('{name}'); it is the UART {} pin and \
                         cannot do both",
                        pin.name(),
                        if pin.name() == "RC6" { "TX" } else { "RX" }
                    ),
                ));
            }
        }
        for pin in &self.digital_pins {
            if pin.name() == "RC6" || pin.name() == "RC7" {
                return Err(err(
                    line,
                    format!(
                        "pin {} is already used as a digital Pin; \
                         it is the UART {} pin and cannot do both",
                        pin.name(),
                        if pin.name() == "RC6" { "TX" } else { "RX" }
                    ),
                ));
            }
        }
        self.uart_config = Some(config);
        Ok(config)
    }

    /// The config `print` sends through: the program's UART if
    /// one was created, otherwise a default 9600-baud UART
    /// created on the spot (the setup is inserted at the start
    /// of main either way, so print works with no boilerplate).
    fn print_uart_config(&mut self, line: usize) -> Result<UartConfig, String> {
        if let Some(config) = self.uart_config {
            return Ok(config);
        }
        let config = uart_config_for_baud(9600, line)?;
        self.register_uart(config, line, "print")
    }

    /// Parse and validate `UART(1, baudrate=9600)` /
    /// `UART(1, 9600)` / `UART(1)`. Only UART 1 exists (the
    /// 16F877A USART on RC6/RC7), 8 data bits, no parity, 1
    /// stop bit; the baud rate is fixed at construction, like
    /// the PWM frequency. Registers the shared configuration.
    fn parse_uart_constructor(
        &mut self,
        args: &[PyExpr],
        kwargs: &[(String, PyExpr)],
        line: usize,
        via_machine: bool,
    ) -> Result<UartConfig, String> {
        if via_machine && !self.imports.machine {
            return Err(err(
                line,
                "machine is not imported; add 'import machine' at the top",
            ));
        }
        if !via_machine && !self.imports.uart {
            return Err(err(
                line,
                "UART is not imported; add 'from machine import UART' at the top",
            ));
        }
        if args.len() > 2 {
            return Err(err(
                line,
                "UART takes an id and a baud rate: \
                 UART(1, baudrate=9600) (TX on RC6, RX on RC7)",
            ));
        }
        if let Some(id) = args.first() {
            match const_eval(id) {
                Some(1) => {}
                Some(other) if other > 10 => {
                    return Err(err(
                        id.line,
                        format!(
                            "UART({other}) looks like a baud rate with \
                             no id; write UART(1, {other}) or \
                             UART(1, baudrate={other})"
                        ),
                    ));
                }
                Some(other) => {
                    return Err(err(
                        id.line,
                        format!(
                            "UART {other} does not exist here: the \
                             PIC16F877A has a single USART, UART(1) \
                             with TX on RC6 and RX on RC7"
                        ),
                    ));
                }
                None => {
                    return Err(err(
                        id.line,
                        "the UART id must be the literal 1: UART(1, baudrate=9600)",
                    ));
                }
            }
        }
        let mut baud: Option<i64> = None;
        if let Some(arg) = args.get(1) {
            baud = Some(const_eval(arg).ok_or_else(|| {
                err(
                    arg.line,
                    "the baud rate must be a literal: UART(1, 9600) \
                     (it is fixed at construction)",
                )
            })?);
        }
        for (name, value) in kwargs {
            match name.as_str() {
                "baudrate" => {
                    if baud.is_some() {
                        return Err(err(
                            line,
                            "the baud rate was given twice: \
                             UART(1, 9600) or UART(1, baudrate=9600), \
                             not both",
                        ));
                    }
                    baud = Some(const_eval(value).ok_or_else(|| {
                        err(
                            value.line,
                            "the baud rate must be a literal: \
                             UART(1, baudrate=9600) (it is fixed at \
                             construction)",
                        )
                    })?);
                }
                "bits" => {
                    if const_eval(value) != Some(8) {
                        return Err(err(
                            value.line,
                            "only bits=8 is supported (8 data bits, \
                             no parity, 1 stop bit)",
                        ));
                    }
                }
                "stop" => {
                    if const_eval(value) != Some(1) {
                        return Err(err(
                            value.line,
                            "only stop=1 is supported (8 data bits, \
                             no parity, 1 stop bit)",
                        ));
                    }
                }
                "parity" => {
                    if !matches!(value.kind, PyExprKind::NoneLit) {
                        return Err(err(
                            value.line,
                            "only parity=None is supported (8 data \
                             bits, no parity, 1 stop bit)",
                        ));
                    }
                }
                "tx" | "rx" => {
                    return Err(err(
                        line,
                        "the UART pins are fixed on the PIC16F877A: \
                         TX is RC6 and RX is RC7 (no tx=/rx= choice)",
                    ));
                }
                other => {
                    return Err(err(
                        line,
                        format!(
                            "unknown UART argument '{other}='; \
                             supported: baudrate= (bits=8, \
                             parity=None, stop=1 are the fixed \
                             format)"
                        ),
                    ));
                }
            }
        }
        let baud = baud.unwrap_or(9600);
        if baud <= 0 {
            return Err(err(
                line,
                format!("the baud rate must be positive, found {baud}"),
            ));
        }
        let config = uart_config_for_baud(baud as u32, line)?;
        self.register_uart(config, line, "this UART")
    }

    /// If `obj` names a UART object (or is a direct `UART(...)`
    /// constructor), return its config.
    fn uart_target(
        &mut self,
        obj: &PyExpr,
        line: usize,
    ) -> Result<Option<UartConfig>, String> {
        match &obj.kind {
            PyExprKind::Name(name) => Ok(self.uarts.get(name).copied()),
            PyExprKind::Call { func, args, kwargs } if self.is_uart_constructor(func) => {
                let via_machine = matches!(&func.kind, PyExprKind::Attr(..));
                Ok(Some(
                    self.parse_uart_constructor(args, kwargs, line, via_machine)?,
                ))
            }
            _ => Ok(None),
        }
    }

    fn unknown_uart_method_error(&self, method: &str, line: usize) -> String {
        if method == "readline" {
            return err(
                line,
                "readline() is not supported: a received line has \
                 no compile-time length to reserve RAM for; \
                 accumulate readchar() codes into a fixed-size \
                 list until '\\n' instead (see examples/uart.py)",
            );
        }
        if method == "init" {
            return err(
                line,
                "the baud rate is fixed at construction; create \
                 the UART with the rate you need: \
                 UART(1, baudrate=9600)",
            );
        }
        err(
            line,
            format!(
                "unknown UART method '.{method}()'; supported: \
                 .write(text), .writechar(code), .any(), \
                 .readchar() and .read(1)"
            ),
        )
    }

    /// Statements that send a string / list of byte codes:
    /// `uart.write("hello")`, `uart.write(message)`,
    /// `uart.write([72, 105])`, `uart.write(data)`. Returns
    /// None when the expression is none of those (a number, a
    /// pin...), so the caller can phrase its own error. The
    /// length is known at compile time, so this unrolls to one
    /// send per byte.
    fn uart_write_stmts(
        &mut self,
        expr: &PyExpr,
        scope: &Scope,
    ) -> Result<Option<Vec<Stmt>>, String> {
        if contains_fstring(expr) {
            // Exact Python digits, call interpolations once.
            let mut owned_scope = clone_scope(scope);
            let (rewritten, mut stmts) =
                self.extract_fstring_calls(expr, &mut owned_scope)?;
            match self.stream_string_stmts(&rewritten, &owned_scope)? {
                Some(stream) => {
                    stmts.extend(stream);
                    return Ok(Some(stmts));
                }
                None => return Ok(None),
            }
        }
        if let Some(operand) = self.str_operand(expr, scope)? {
            let mut stmts = Vec::new();
            for elem in &operand.elems {
                stmts.push(Stmt::UartWriteByte(self.str_elem_expr(elem, scope)?));
            }
            return Ok(Some(stmts));
        }
        let elements: Vec<PyExpr> = match &expr.kind {
            PyExprKind::List(items) | PyExprKind::Tuple(items) => items.clone(),
            PyExprKind::Name(name) => {
                let Some(info) = self.array_info(name, scope) else {
                    return Ok(None);
                };
                if info.kind == ArrayKind::Str {
                    return Ok(None); // handled by str_operand above
                }
                (0..info.len)
                    .map(|i| PyExpr {
                        kind: PyExprKind::Index(
                            Box::new(PyExpr {
                                kind: PyExprKind::Name(name.clone()),
                                line: expr.line,
                            }),
                            Box::new(PyExpr {
                                kind: PyExprKind::Int(i as i64),
                                line: expr.line,
                            }),
                        ),
                        line: expr.line,
                    })
                    .collect()
            }
            _ => return Ok(None),
        };
        let mut stmts = Vec::new();
        for element in &elements {
            stmts.push(Stmt::UartWriteByte(self.expr(element, scope)?));
        }
        Ok(Some(stmts))
    }

    /// A UART method as a value: `.any()`, `.readchar()`,
    /// `.read(1)` (all return a u8 code / flag).
    fn uart_method_expr(
        &mut self,
        method: &str,
        args: &[PyExpr],
        line: usize,
    ) -> Result<Expr, String> {
        match method {
            "any" => {
                if !args.is_empty() {
                    return Err(err(line, ".any() takes no arguments"));
                }
                Ok(Expr::UartAny)
            }
            "readchar" => {
                if !args.is_empty() {
                    return Err(err(line, ".readchar() takes no arguments"));
                }
                Ok(Expr::UartReadChar)
            }
            "read" => {
                // read(1) returns the byte code itself (a u8),
                // not a bytes object: there is no runtime bytes
                // type to return. Blocking, like readchar().
                let count = match args {
                    [] => 1,
                    [arg] => const_eval(arg).ok_or_else(|| {
                        err(
                            arg.line,
                            ".read() count must be the literal 1: \
                             code = uart.read(1)",
                        )
                    })?,
                    _ => {
                        return Err(err(
                            line,
                            ".read() takes at most one argument: \
                             code = uart.read(1)",
                        ));
                    }
                };
                if count != 1 {
                    return Err(err(
                        line,
                        format!(
                            ".read({count}) is not supported: bytes \
                             are read one at a time here; loop over \
                             .readchar() (or .read(1)) and store \
                             the codes in a fixed-size list"
                        ),
                    ));
                }
                Ok(Expr::UartReadChar)
            }
            "write" | "writechar" => Err(err(
                line,
                format!(
                    ".{method}() is a statement, not a value; \
                     put it on its own line"
                ),
            )),
            other => Err(self.unknown_uart_method_error(other, line)),
        }
    }

    /// A UART method as a statement: writes, plus reads whose
    /// value is discarded.
    fn uart_method_stmt(
        &mut self,
        method: &str,
        args: &[PyExpr],
        line: usize,
        scope: &Scope,
    ) -> Result<Vec<Stmt>, String> {
        match method {
            "write" => {
                if args.len() != 1 {
                    return Err(err(
                        line,
                        ".write() takes exactly one argument: \
                         uart.write(\"hello\")",
                    ));
                }
                match self.uart_write_stmts(&args[0], scope)? {
                    Some(stmts) => Ok(stmts),
                    None => Err(err(
                        args[0].line,
                        ".write() needs a string or a list of byte \
                         codes: uart.write(\"hello\"), \
                         uart.write(message) or \
                         uart.write([72, 105]); for one code use \
                         uart.writechar(code), for a number use \
                         print(value)",
                    )),
                }
            }
            "writechar" => {
                if args.len() != 1 {
                    return Err(err(
                        line,
                        ".writechar() takes exactly one argument: \
                         uart.writechar(65)",
                    ));
                }
                if let Some(operand) = self.str_operand(&args[0], scope)? {
                    if operand.elems.len() != 1 {
                        return Err(err(
                            args[0].line,
                            format!(
                                ".writechar() sends one character, \
                                 {} has {}; use .write(...) for \
                                 text",
                                operand.display,
                                operand.elems.len()
                            ),
                        ));
                    }
                    let elem = operand.elems[0].clone();
                    return Ok(vec![Stmt::UartWriteByte(
                        self.str_elem_expr(&elem, scope)?,
                    )]);
                }
                Ok(vec![Stmt::UartWriteByte(self.expr(&args[0], scope)?)])
            }
            "any" | "readchar" | "read" => {
                let value = self.uart_method_expr(method, args, line)?;
                Ok(vec![Stmt::Discard(value)])
            }
            other => Err(self.unknown_uart_method_error(other, line)),
        }
    }

    /// One `print(...)` argument as send statements: a string
    /// goes out as-is, a list/tuple of numbers as `[1, 2]`,
    /// True/False as words, and any u8/u16 value as decimal
    /// digits (no leading zeros).
    fn print_arg_stmts(
        &mut self,
        arg: &PyExpr,
        scope: &Scope,
    ) -> Result<Vec<Stmt>, String> {
        if let PyExprKind::Bool(value) = &arg.kind {
            let text: &[u8] = if *value { b"True" } else { b"False" };
            return Ok(text
                .iter()
                .map(|byte| Stmt::UartWriteByte(Expr::Lit(*byte as u32)))
                .collect());
        }
        // A named list/tuple (strings fall through to the write
        // path below) prints Python-style: [1, 2, 3].
        let array: Option<(Vec<PyExpr>, ArrayKind)> = match &arg.kind {
            PyExprKind::List(items) => Some((items.clone(), ArrayKind::List)),
            PyExprKind::Tuple(items) => Some((items.clone(), ArrayKind::Tuple)),
            PyExprKind::Name(name) => self.array_info(name, scope).and_then(|info| {
                if info.kind == ArrayKind::Str {
                    None
                } else {
                    let elements = (0..info.len)
                        .map(|i| PyExpr {
                            kind: PyExprKind::Index(
                                Box::new(PyExpr {
                                    kind: PyExprKind::Name(name.clone()),
                                    line: arg.line,
                                }),
                                Box::new(PyExpr {
                                    kind: PyExprKind::Int(i as i64),
                                    line: arg.line,
                                }),
                            ),
                            line: arg.line,
                        })
                        .collect();
                    Some((elements, info.kind))
                }
            }),
            _ => None,
        };
        if let Some((elements, kind)) = array {
            let (open, close) = if kind == ArrayKind::Tuple {
                (b'(', b')')
            } else {
                (b'[', b']')
            };
            let mut stmts = vec![Stmt::UartWriteByte(Expr::Lit(open as u32))];
            for (index, element) in elements.iter().enumerate() {
                if index > 0 {
                    stmts.push(Stmt::UartWriteByte(Expr::Lit(b',' as u32)));
                    stmts.push(Stmt::UartWriteByte(Expr::Lit(b' ' as u32)));
                }
                stmts.push(Stmt::UartPrintDec(self.expr16(element, scope)?));
            }
            stmts.push(Stmt::UartWriteByte(Expr::Lit(close as u32)));
            return Ok(stmts);
        }
        if let Some(stmts) = self.uart_write_stmts(arg, scope)? {
            return Ok(stmts);
        }
        // A number (u8 or u16, pin/ADC reads, calls...): decimal.
        Ok(vec![Stmt::UartPrintDec(self.expr16(arg, scope)?)])
    }

    /// `print(...)`: send each argument over the UART, joined
    /// by `sep` (a space by default), finished by `end` (a
    /// newline by default). With no UART created yet, print
    /// creates the default 9600-baud one.
    fn print_stmt(
        &mut self,
        args: &[PyExpr],
        kwargs: &[(String, PyExpr)],
        line: usize,
        scope: &Scope,
    ) -> Result<Vec<Stmt>, String> {
        let mut sep: Option<StrOperand> = None;
        let mut end: Option<StrOperand> = None;
        for (name, value) in kwargs {
            let slot = match name.as_str() {
                "sep" => &mut sep,
                "end" => &mut end,
                other => {
                    return Err(err(
                        line,
                        format!(
                            "print() got an unknown keyword \
                             '{other}='; supported: sep= and end= \
                             (strings), e.g. print(a, b, sep=\"-\", \
                             end=\"\\r\\n\")"
                        ),
                    ));
                }
            };
            if slot.is_some() {
                return Err(err(
                    line,
                    format!("print() got '{name}=' twice"),
                ));
            }
            let Some(operand) = self.str_operand(value, scope)? else {
                return Err(err(
                    value.line,
                    format!(
                        "print() {name}= must be a string: \
                         print(a, b, {name}=\" \")"
                    ),
                ));
            };
            *slot = Some(operand);
        }
        self.print_uart_config(line)?;
        let sep = sep.unwrap_or(StrOperand {
            elems: vec![StrElem::Byte(b' ')],
            display: "the default separator".to_string(),
        });
        let end = end.unwrap_or(StrOperand {
            elems: vec![StrElem::Byte(b'\n')],
            display: "the default end".to_string(),
        });
        let mut stmts = Vec::new();
        for (index, arg) in args.iter().enumerate() {
            if index > 0 {
                for elem in &sep.elems {
                    stmts.push(Stmt::UartWriteByte(
                        self.str_elem_expr(elem, scope)?,
                    ));
                }
            }
            stmts.extend(self.print_arg_stmts(arg, scope)?);
        }
        for elem in &end.elems {
            stmts.push(Stmt::UartWriteByte(self.str_elem_expr(elem, scope)?));
        }
        Ok(stmts)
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

/// Pick SPBRG/BRGH for a requested baud rate at a 4 MHz
/// crystal: asynchronous baud = Fosc / (16 * (SPBRG + 1)) with
/// BRGH = 1, Fosc / (64 * (SPBRG + 1)) with BRGH = 0. The
/// closest setting wins (ties go to BRGH = 1), but only when
/// it lands within 2.5% of the request: past that, a serial
/// link corrupts bytes, so it is an error instead. At 4 MHz
/// that makes 9600 (9615 real, SPBRG 25) and 19200 (19231
/// real, SPBRG 12) the practical rates; 38400 and up cannot
/// be hit closely enough (115200's nearest is 125000, 8.5%
/// off) and are rejected with the nearest rate named.
fn uart_config_for_baud(baud_requested: u32, line: usize) -> Result<UartConfig, String> {
    let mut best: Option<(u64, u8, bool, u64)> = None;
    // (error in milli-baud, SPBRG, BRGH, actual milli-baud)
    for brgh in [true, false] {
        let divisor: u64 = if brgh { 16 } else { 64 };
        for spbrg in 0..=255u16 {
            let denom = divisor * (spbrg as u64 + 1);
            let actual_millibaud = 4_000_000_000 / denom;
            let error = actual_millibaud.abs_diff(baud_requested as u64 * 1000);
            if best.is_none_or(|(best_error, _, _, _)| error < best_error) {
                best = Some((error, spbrg as u8, brgh, actual_millibaud));
            }
        }
    }
    let (error, spbrg, brgh, actual_millibaud) =
        best.expect("search space is non-empty");
    // 2.5% of the request, in milli-baud.
    if error > baud_requested as u64 * 25 {
        let nearest = (actual_millibaud + 500) / 1000;
        let percent_tenths = error / (baud_requested as u64 * 10);
        return Err(err(
            line,
            format!(
                "{baud_requested} baud cannot be reached at a \
                 4 MHz crystal: the nearest setting is {nearest} \
                 baud ({}.{}% off), which would corrupt bytes; \
                 use 9600 or 19200 baud instead (9615 / 19231 \
                 real, well within tolerance)",
                percent_tenths / 10,
                percent_tenths % 10
            ),
        ));
    }
    Ok(UartConfig {
        baud_requested,
        baud_actual: ((actual_millibaud + 500) / 1000) as u32,
        spbrg,
        brgh,
    })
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
        set_current_file(&stmt.file);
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
                    Some(expr) => Some(expr),
                };
                if let Some(expr) = expr {
                    if matches!(expr.kind, PyExprKind::List(_) | PyExprKind::Tuple(_))
                        || matches!(&expr.kind, PyExprKind::Name(name)
                            if self.array_info(name, scope).is_some())
                        || self.str_operand(expr, scope)?.is_some()
                    {
                        return Err(err(
                            line,
                            "lists/tuples/strings cannot be returned; \
                             keep it at the top level and return one \
                             element/character code or a computed value",
                        ));
                    }
                }
                if scope.return16 {
                    // u8 values promote into the u16 return.
                    let expr = match expr {
                        Some(expr) => Some(self.expr16(expr, scope)?),
                        None => None,
                    };
                    return Ok(vec![Stmt::Return16 { expr, line }]);
                }
                if let Some(expr) = expr {
                    if self.is_u16_expr(expr, scope) {
                        return Err(err(
                            line,
                            "this function returns u8 but the return \
                             value is u16; annotate it: \
                             def name(...) -> u16: or convert the \
                             value with u8(...)",
                        ));
                    }
                }
                let expr = match expr {
                    Some(expr) => Some(self.expr(expr, scope)?),
                    None => None,
                };
                Ok(vec![Stmt::Return { expr, line }])
            }
            PyStmtKind::Assign { name, expr } => self.assign(name, expr, line, scope),
            PyStmtKind::AssignAttr { attr, .. }
            | PyStmtKind::AugAssignAttr { attr, .. } => Err(err(
                line,
                format!(
                    "cannot assign to attribute '{attr}' here: only                      class fields (obj.field / self.field) can be assigned"
                ),
            )),
            PyStmtKind::Class { name, .. } => Err(err(
                line,
                format!(
                    "class {name} is only allowed at the top level of a file"
                ),
            )),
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
            PyStmtKind::AssignIndex { obj, index, expr } => {
                self.assign_index(obj, index, expr, None, line, scope)
            }
            PyStmtKind::AugAssignIndex { obj, index, op, expr } => {
                self.assign_index(obj, index, expr, Some(*op), line, scope)
            }
            PyStmtKind::AssignTuple { names, expr } => {
                self.assign_tuple(names, expr, line, scope)
            }
        }
    }

    fn assign(
        &mut self,
        name: &str,
        expr: &PyExpr,
        line: usize,
        scope: &mut Scope,
    ) -> Result<Vec<Stmt>, String> {
        if !name.starts_with("__mod_") && !name.starts_with("__cls_") {
            check_user_name(name, line)?;
        }
        if self.functions.contains_key(name) {
            return Err(err(
                line,
                format!("'{name}' is a function and cannot be assigned"),
            ));
        }

        // data = [1, 2, 3] / point = (10, 20): fixed-size
        // list/tuple declaration or re-initialisation.
        if let PyExprKind::List(items) | PyExprKind::Tuple(items) = &expr.kind {
            let kind = if matches!(expr.kind, PyExprKind::Tuple(_)) {
                ArrayKind::Tuple
            } else {
                ArrayKind::List
            };
            return self.assign_list_literal(name, items, kind, line, scope);
        }
        // message = "hello" / greeting = "he" + "llo" / letter =
        // chr(x): a fixed-size string. A plain name on the right
        // (other = message) goes through the alias/copy path
        // below, like lists.
        if !matches!(expr.kind, PyExprKind::Name(_)) {
            // chr(x) is ambiguous: a 1-character string for a new
            // name, but the plain code when the name already is
            // a u8 variable (x = chr(y) after x = 0).
            let chr_to_u8 = matches!(
                &expr.kind,
                PyExprKind::Call { func, .. }
                    if matches!(&func.kind, PyExprKind::Name(n) if n == "chr")
            ) && (self.declared.contains(name)
                || scope.params.contains(name));
            if !chr_to_u8 {
                if contains_fstring(expr) {
                    let (rewritten, mut stmts) =
                        self.extract_fstring_calls(expr, scope)?;
                    let Some(operand) =
                        self.str_operand(&rewritten, scope)?
                    else {
                        return Err(err(
                            line,
                            "an f-string assignment must build a                              string: message = f\"value: {x}\"",
                        ));
                    };
                    stmts.extend(
                        self.assign_string(name, operand, line, scope)?,
                    );
                    return Ok(stmts);
                }
                if let Some(operand) = self.str_operand(expr, scope)? {
                    return self.assign_string(name, operand, line, scope);
                }
            }
        }
        // other = data: alias (same RAM) for a new name, or an
        // element-by-element copy when the name is already a list.
        if let PyExprKind::Name(other) = &expr.kind {
            if let Some(info) = self.array_info(other, scope) {
                if scope.params.contains(name)
                    || self.pins.contains_key(name)
                    || self.adcs.contains_key(name)
                    || self.pwms.contains_key(name)
                    || self.uarts.contains_key(name)
                {
                    return Err(err(
                        line,
                        format!("'{name}' is already taken; use another name for the {}", info.kind.name()),
                    ));
                }
                if let Some(existing) = self.arrays.get(name).cloned() {
                    if existing.canonical == info.canonical {
                        return Ok(Vec::new()); // data = data / alias = data
                    }
                    if existing.len != info.len {
                        return Err(err(
                            line,
                            format!(
                                "cannot copy '{other}' ({} element(s)) \
                                 into '{name}' ({} element(s)): the \
                                 size is fixed",
                                info.len, existing.len
                            ),
                        ));
                    }
                    if existing.kind.immutable() && info.kind != existing.kind {
                        return Err(err(
                            line,
                            format!(
                                "'{name}' is a {} and cannot be \
                                 reassigned from a {}; assign a whole \
                                 new {} of {} element(s) instead",
                                existing.kind.name(),
                                info.kind.name(),
                                existing.kind.name(),
                                existing.len
                            ),
                        ));
                    }
                    // Copying into an existing allocation keeps
                    // its kind (a string stays a string); an
                    // empty string has no allocation to write.
                    scope.available.insert(name.to_string());
                    if info.len == 0 {
                        return Ok(Vec::new());
                    }
                    let inits = (0..info.len)
                        .map(|i| Expr::Index {
                            name: info.canonical.clone(),
                            index: Box::new(Expr::Lit(i as u32)),
                        })
                        .collect();
                    return Ok(vec![Stmt::AssignArray {
                        name: existing.canonical,
                        inits,
                    }]);
                }
                if self.declared.contains(name) {
                    return Err(err(
                        line,
                        format!(
                            "'{name}' is already a {} variable; use another name for the {}",
                            if self.vars16.contains(name) { "u16" } else { "u8" },
                            info.kind.name()
                        ),
                    ));
                }
                self.arrays.insert(name.to_string(), info);
                scope.available.insert(name.to_string());
                return Ok(Vec::new());
            }
        }
        if self.arrays.contains_key(name) && scope.available.contains(name) {
            let info = self.arrays[name].clone();
            return Err(err(
                line,
                format!(
                    "'{name}' is a {} of {} element(s); assign {}or a                      whole new {} of the same size",
                    info.kind.name(),
                    info.len,
                    if info.kind == ArrayKind::List {
                        format!("one element ({name}[i] = value) ")
                    } else {
                        String::new()
                    },
                    info.kind.name()
                ),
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
                if self.uarts.contains_key(name) {
                    return Err(err(
                        line,
                        format!("'{name}' is already a UART; use another name for the pin"),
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
                if self.uarts.contains_key(name) {
                    return Err(err(
                        line,
                        format!("'{name}' is already a UART; use another name for the ADC"),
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
                if self.uarts.contains_key(name) {
                    return Err(err(
                        line,
                        format!("'{name}' is already a UART; use another name for the PWM"),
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
            // uart = UART(1, baudrate=9600)
            if self.is_uart_constructor(func) {
                if scope.params.contains(name) || self.declared.contains(name) {
                    return Err(err(
                        line,
                        format!("'{name}' is already a variable; use another name for the UART"),
                    ));
                }
                if self.pins.contains_key(name) {
                    return Err(err(
                        line,
                        format!("'{name}' is already a pin; use another name for the UART"),
                    ));
                }
                if self.adcs.contains_key(name) {
                    return Err(err(
                        line,
                        format!("'{name}' is already an ADC; use another name for the UART"),
                    ));
                }
                if self.pwms.contains_key(name) {
                    return Err(err(
                        line,
                        format!("'{name}' is already a PWM; use another name for the UART"),
                    ));
                }
                if self.uarts.contains_key(name) {
                    return Err(err(
                        line,
                        format!(
                            "'{name}' is already a UART; use it with \
                             {name}.write(...) / print(...) instead \
                             of recreating it"
                        ),
                    ));
                }
                let via_machine = matches!(&func.kind, PyExprKind::Attr(..));
                let config =
                    self.parse_uart_constructor(args, kwargs, line, via_machine)?;
                self.uarts.insert(name.to_string(), config);
                // No statement here: the one-time setup is
                // inserted at the start of main.
                return Ok(Vec::new());
            }
        }
        // other = sensor  (ADC alias, same channel)
        if let PyExprKind::Name(other) = &expr.kind {
            if let Some(&analog) = self.adcs.get(other) {
                if scope.params.contains(name)
                    || self.declared.contains(name)
                    || self.pins.contains_key(name)
                    || self.pwms.contains_key(name)
                    || self.uarts.contains_key(name)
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
                    || self.uarts.contains_key(name)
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
        // other = motor  (PWM alias, same channel)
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
        // other = uart  (UART alias, same USART)
        if let PyExprKind::Name(other) = &expr.kind {
            if let Some(&config) = self.uarts.get(other) {
                if scope.params.contains(name)
                    || self.declared.contains(name)
                    || self.pins.contains_key(name)
                    || self.adcs.contains_key(name)
                    || self.pwms.contains_key(name)
                    || self.uarts.contains_key(name)
                {
                    return Err(err(
                        line,
                        format!("'{name}' is already taken; use another name for the UART"),
                    ));
                }
                self.uarts.insert(name.to_string(), config);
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
        if self.uarts.contains_key(name) {
            return Err(err(
                line,
                format!(
                    "'{name}' is a UART; use it with {name}.write(...) \
                     or print(...)"
                ),
            ));
        }

        // Width of the target and the value decide the path:
        // a u16 value (literal past 255, u16(...), read_u16(),
        // a u16 variable/function) declares or assigns a u16;
        // a u8 value promotes into an existing u16; a u16 value
        // into an existing u8 is an error (convert with u8()).
        // Translate the value before marking the name available,
        // so `x = x + 1` as a first assignment is undefined.
        let target16 = scope.params16.contains(name)
            || (!scope.params.contains(name) && self.vars16.contains(name));
        let target_exists =
            scope.params.contains(name) || self.declared.contains(name);
        if self.is_u16_expr(expr, scope) {
            if target_exists && !target16 {
                return Err(err(
                    line,
                    format!(
                        "'{name}' is a u8 variable and cannot hold a \
                         u16 value; convert it with u8(...) (low \
                         byte) or declare it u16 from the start: \
                         {name} = u16(0)"
                    ),
                ));
            }
            let value = self.expr16(expr, scope)?;
            let stmt = if target_exists {
                Stmt::Assign16 { name: name.to_string(), expr: value }
            } else {
                self.declared.insert(name.to_string());
                self.vars16.insert(name.to_string());
                Stmt::Let16 { name: name.to_string(), init: Some(value) }
            };
            scope.available.insert(name.to_string());
            return Ok(vec![stmt]);
        }
        if target16 {
            // u8 value promoting into the u16 target.
            let value = self.expr16(expr, scope)?;
            scope.available.insert(name.to_string());
            return Ok(vec![Stmt::Assign16 {
                name: name.to_string(),
                expr: value,
            }]);
        }
        let value = self.expr(expr, scope)?;
        let stmt = if target_exists {
            Stmt::Assign { name: name.to_string(), expr: value }
        } else {
            self.declared.insert(name.to_string());
            Stmt::Let { name: name.to_string(), init: Some(value) }
        };
        scope.available.insert(name.to_string());
        Ok(vec![stmt])
    }


    /// `data = [1, 2, 3]` / `point = (10, 20)`: declare the
    /// fixed allocation on first assignment, re-initialise it
    /// (same size only) afterwards. Elements are u8 expressions
    /// evaluated left to right.
    fn assign_list_literal(
        &mut self,
        name: &str,
        items: &[PyExpr],
        kind: ArrayKind,
        line: usize,
        scope: &mut Scope,
    ) -> Result<Vec<Stmt>, String> {
        if items.is_empty() {
            return Err(err(
                line,
                format!(
                    "empty {}s are not supported: the size is fixed \
                     at compile time, so write the elements out, \
                     e.g. {name} = [0, 0, 0]",
                    kind.name()
                ),
            ));
        }
        // Elements first, while the name is not yet (re)declared,
        // so a first declaration cannot read itself.
        let mut inits = Vec::new();
        for item in items {
            if matches!(item.kind, PyExprKind::List(_) | PyExprKind::Tuple(_)) {
                return Err(err(
                    item.line,
                    "nested lists/tuples are not supported: elements \
                     are single u8 values",
                ));
            }
            if self.is_u16_expr(item, scope) {
                return Err(err(
                    item.line,
                    "list/tuple elements are u8 (0..=255); lists of \
                     u16 are not supported: store the value in a \
                     u16 variable, or keep two u8 lists (low/high \
                     bytes) and combine them",
                ));
            }
            inits.push(self.expr(item, scope)?);
        }
        self.assign_array(name, inits, kind, line, scope)
    }

    /// `message = "hello"` / `greeting = "he" + "llo"` /
    /// `letter = chr(x)`: a fixed-size string, one bank-0 byte
    /// per character. An empty string is the one zero-size
    /// allocation: it exists only at compile time (len 0, never
    /// equal to a non-empty string, no RAM).
    fn assign_string(
        &mut self,
        name: &str,
        operand: StrOperand,
        line: usize,
        scope: &mut Scope,
    ) -> Result<Vec<Stmt>, String> {
        // Elements first, like list literals: a first
        // declaration cannot read itself, and reassigning from
        // itself (message = message + "!") reads the old bytes
        // before the size check rejects the growth.
        let mut inits = Vec::new();
        for elem in &operand.elems {
            inits.push(self.str_elem_expr(elem, scope)?);
        }
        self.assign_array(name, inits, ArrayKind::Str, line, scope)
    }

    /// Shared tail of list/tuple/string assignment: declare the
    /// fixed allocation, or re-initialise an existing one of
    /// exactly the same size (rebinding may change the kind:
    /// list <-> tuple <-> string, like Python rebinding).
    fn assign_array(
        &mut self,
        name: &str,
        inits: Vec<Expr>,
        kind: ArrayKind,
        line: usize,
        scope: &mut Scope,
    ) -> Result<Vec<Stmt>, String> {
        if inits.len() > 64 {
            return Err(err(
                line,
                format!(
                    "{} '{name}' has {} element(s) and cannot fit in \
                     bank 0 RAM (64 bytes for every variable); \
                     shorten it",
                    kind.name(),
                    inits.len()
                ),
            ));
        }
        if scope.params.contains(name) {
            return Err(err(
                line,
                format!(
                    "'{name}' is a parameter; lists/tuples/strings \
                     cannot be stored in parameters (declare it at \
                     the top level or as a plain assignment)"
                ),
            ));
        }
        if self.pins.contains_key(name)
            || self.adcs.contains_key(name)
            || self.pwms.contains_key(name)
                    || self.uarts.contains_key(name)
        {
            return Err(err(
                line,
                format!(
                    "'{name}' is already a pin/ADC/PWM/UART; use another \
                     name for the {}",
                    kind.name()
                ),
            ));
        }
        if let Some(existing) = self.arrays.get(name).cloned() {
            if existing.len != inits.len() {
                return Err(err(
                    line,
                    format!(
                        "'{name}' already has {} element(s) and its \
                         size is fixed; cannot assign a {} of {} \
                         element(s) (use a new name for a different \
                         size)",
                        existing.len,
                        kind.name(),
                        inits.len()
                    ),
                ));
            }
            self.arrays.insert(
                name.to_string(),
                ArrayInfo {
                    canonical: existing.canonical.clone(),
                    len: existing.len,
                    kind,
                },
            );
            scope.available.insert(name.to_string());
            if inits.is_empty() {
                return Ok(Vec::new()); // empty string: no RAM
            }
            return Ok(vec![Stmt::AssignArray {
                name: existing.canonical,
                inits,
            }]);
        }
        if self.declared.contains(name) {
            return Err(err(
                line,
                format!(
                    "'{name}' is already a {} variable; use another \
                     name for the {}",
                    if self.vars16.contains(name) { "u16" } else { "u8" },
                    kind.name()
                ),
            ));
        }
        self.arrays.insert(
            name.to_string(),
            ArrayInfo {
                canonical: name.to_string(),
                len: inits.len(),
                kind,
            },
        );
        scope.available.insert(name.to_string());
        if inits.is_empty() {
            return Ok(Vec::new()); // empty string: no RAM
        }
        Ok(vec![Stmt::LetArray {
            name: name.to_string(),
            inits,
        }])
    }

    /// `data[i] = expr` / `data[i] += expr`.
    fn assign_index(
        &mut self,
        obj: &PyExpr,
        index: &PyExpr,
        expr: &PyExpr,
        aug_op: Option<PyBinOp>,
        line: usize,
        scope: &mut Scope,
    ) -> Result<Vec<Stmt>, String> {
        let PyExprKind::Name(name) = &obj.kind else {
            return Err(err(
                line,
                "only a list variable can be assigned by index: \
                 data[i] = value (strings/tuples are immutable)",
            ));
        };
        if scope.params.contains(name) {
            return Err(err(
                line,
                format!(
                    "'{name}' is a parameter; lists/tuples/strings \
                     cannot be passed as parameters (use a top-level \
                     one instead)"
                ),
            ));
        }
        let Some(info) = self.array_info(name, scope) else {
            if scope.available.contains(name) {
                return Err(err(
                    line,
                    format!(
                        "'{name}' is a single {} variable, not a list",
                        if self.vars16.contains(name) { "u16" } else { "u8" }
                    ),
                ));
            }
            return Err(err(
                line,
                format!(
                    "undefined list '{name}' (assign it first: \
                     {name} = [0, 0])"
                ),
            ));
        };
        if info.kind.immutable() {
            return Err(err(
                line,
                format!(
                    "'{name}' is a {} and {}s are immutable; assign \
                     a whole new {} of {} element(s), use a new name \
                     for a different size, or a list [...] if \
                     elements must change",
                    info.kind.name(),
                    info.kind.name(),
                    info.kind.name(),
                    info.len
                ),
            ));
        }
        // *=, //=, %=, <<=, >>=, **= on an element desugar to
        // data[i] = data[i] <op> expr, which reads the index
        // twice; a call in the index would run twice, so that
        // shape asks for a variable first. (+=, -=, &=, |=, ^=
        // update INDF in place and evaluate the index once.)
        if let Some(op) = aug_op {
            if matches!(
                op,
                PyBinOp::Mul
                    | PyBinOp::Div
                    | PyBinOp::FloorDiv
                    | PyBinOp::Mod
                    | PyBinOp::Pow
                    | PyBinOp::Shl
                    | PyBinOp::Shr
            ) {
                if expr_has_call(index) {
                    return Err(err(
                        line,
                        "augmented assignment on a list element \
                         cannot have a call in the index (it \
                         would run twice); assign the index to a \
                         variable first",
                    ));
                }
                let synthetic = PyExpr {
                    kind: PyExprKind::Bin(
                        Box::new(PyExpr {
                            kind: PyExprKind::Index(
                                Box::new(PyExpr {
                                    kind: PyExprKind::Name(name.clone()),
                                    line,
                                }),
                                Box::new(index.clone()),
                            ),
                            line,
                        }),
                        op,
                        Box::new(expr.clone()),
                    ),
                    line,
                };
                let index = self.index_expr(name, info.len, index, scope)?;
                let value = self.expr(&synthetic, scope)?;
                return Ok(vec![Stmt::AssignIndex {
                    name: info.canonical,
                    index,
                    expr: value,
                }]);
            }
        }
        let index = self.index_expr(name, info.len, index, scope)?;
        if self.is_u16_expr(expr, scope) {
            return Err(err(
                line,
                "list elements are u8 (0..=255); lists of u16 are \
                 not supported: convert with u8(...) (low byte) or \
                 keep the value in a u16 variable",
            ));
        }
        // data[i] &= -1: a negative constant is a mask
        // truncated to u8, like in a bitwise expression.
        let value = match (aug_op, const_eval(expr)) {
            (
                Some(PyBinOp::BitAnd | PyBinOp::BitOr | PyBinOp::BitXor),
                Some(mask),
            ) if mask < 0 => Expr::Lit(mask.rem_euclid(256) as u32),
            _ => self.expr(expr, scope)?,
        };
        match aug_op {
            None => Ok(vec![Stmt::AssignIndex {
                name: info.canonical,
                index,
                expr: value,
            }]),
            Some(op) => Ok(vec![Stmt::AugAssignIndex {
                name: info.canonical,
                index,
                op: map_binop(op),
                expr: value,
            }]),
        }
    }

    /// `a, b = point` / `a, b = 1, 2`: the right side is fully
    /// evaluated into hidden temporaries first, so swaps work.
    fn assign_tuple(
        &mut self,
        names: &[String],
        expr: &PyExpr,
        line: usize,
        scope: &mut Scope,
    ) -> Result<Vec<Stmt>, String> {
        // Resolve the source elements as expressions.
        let elements: Vec<PyExpr> = match &expr.kind {
            PyExprKind::Tuple(items) | PyExprKind::List(items) => items.clone(),
            PyExprKind::Name(other) => {
                let Some(info) = self.array_info(other, scope) else {
                    return Err(err(
                        line,
                        format!(
                            "cannot unpack '{other}': only a list/tuple/string                       can be unpacked (a, b = point)"
                        ),
                    ));
                };
                (0..info.len)
                    .map(|i| PyExpr {
                        kind: PyExprKind::Index(
                            Box::new(PyExpr {
                                kind: PyExprKind::Name(other.clone()),
                                line,
                            }),
                            Box::new(PyExpr { kind: PyExprKind::Int(i as i64), line }),
                        ),
                        line,
                    })
                    .collect()
            }
            _ => {
                // a, b = "xy" / a, b = "x" + chr(y): unpack the
                // character codes.
                match self.str_operand(expr, scope)? {
                    Some(operand) => operand
                        .elems
                        .iter()
                        .map(|elem| match elem {
                            StrElem::Byte(byte) => PyExpr {
                                kind: PyExprKind::Int(*byte as i64),
                                line,
                            },
                            StrElem::Expr(inner) => inner.clone(),
                        })
                        .collect(),
                    None => {
                        return Err(err(
                            line,
                            "cannot unpack this value: only a \
                             list/tuple/string can be unpacked \
                             (a, b = point or a, b = 1, 2)",
                        ));
                    }
                }
            }
        };
        if elements.len() != names.len() {
            return Err(err(
                line,
                format!(
                    "cannot unpack {} value(s) into {} variable(s)",
                    elements.len(),
                    names.len()
                ),
            ));
        }
        for name in names {
            if !name.starts_with("__mod_") && !name.starts_with("__cls_") {
                check_user_name(name, line)?;
            }
            if self.functions.contains_key(name)
                || self.pins.contains_key(name)
                || self.adcs.contains_key(name)
                || self.pwms.contains_key(name)
                    || self.uarts.contains_key(name)
                || self.array_info(name, scope).is_some()
            {
                return Err(err(
                    line,
                    format!(
                        "'{name}' is already a function/pin/ADC/PWM/UART/list/string;                   unpack into plain u8 variables"
                    ),
                ));
            }
        }
        for element in &elements {
            if self.is_u16_expr(element, scope) {
                return Err(err(
                    element.line,
                    "unpacking moves u8 values; assign the u16 value \
                     on its own line instead: counter = 1000",
                ));
            }
        }
        for name in names {
            if scope.params16.contains(name) || self.vars16.contains(name) {
                return Err(err(
                    line,
                    format!(
                        "'{name}' is u16; unpacking moves u8 values: \
                         unpack into u8 variables and assign {name} \
                         separately"
                    ),
                ));
            }
        }
        // Hidden temporaries, per enclosing function so a call on
        // the right side cannot clobber an earlier element.
        let owner = scope
            .function_name
            .clone()
            .unwrap_or_else(|| "main".to_string());
        let mut out = Vec::new();
        let mut temps = Vec::new();
        for (i, element) in elements.iter().enumerate() {
            let temp = format!("__py_unpack_{owner}_{i}");
            let value = self.expr(element, scope)?;
            if self.declared.insert(temp.clone()) {
                out.push(Stmt::Let { name: temp.clone(), init: Some(value) });
            } else {
                out.push(Stmt::Assign { name: temp.clone(), expr: value });
            }
            temps.push(temp);
        }
        for (name, temp) in names.iter().zip(&temps) {
            let value = Expr::Var(temp.clone());
            if scope.params.contains(name) || self.declared.contains(name) {
                out.push(Stmt::Assign { name: name.clone(), expr: value });
            } else {
                self.declared.insert(name.clone());
                out.push(Stmt::Let { name: name.clone(), init: Some(value) });
            }
            scope.available.insert(name.clone());
        }
        Ok(out)
    }

    fn aug_assign(
        &mut self,
        name: &str,
        op: PyBinOp,
        expr: &PyExpr,
        line: usize,
        scope: &mut Scope,
    ) -> Result<Vec<Stmt>, String> {
        if !name.starts_with("__mod_") && !name.starts_with("__cls_") {
            check_user_name(name, line)?;
        }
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
        if self.uarts.contains_key(name) {
            return Err(err(
                line,
                format!("'{name}' is a UART; it cannot be used with augmented assignment"),
            ));
        }
        if let Some(info) = self.array_info(name, scope) {
            return Err(err(
                line,
                if info.kind == ArrayKind::Str {
                    format!(
                        "'{name}' is a fixed-size string of {} \
                         character(s); it cannot grow with += \
                         (the allocation is decided at compile \
                         time): build the longer string under a \
                         new name: other = {name} + \"...\"",
                        info.len
                    )
                } else {
                    format!(
                        "'{name}' is a fixed-size {}; it cannot \
                         grow with += and has no single value to \
                         update: assign an element instead \
                         ({name}[i] += 1)",
                        info.kind.name()
                    )
                },
            ));
        }
        if self.str_operand(expr, scope)?.is_some() {
            return Err(err(
                line,
                format!(
                    "cannot use += with a string on '{name}'; \
                     strings are assigned whole: message = \"hello\""
                ),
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
        // A u16 target computes in 16 bits (u8 values promote);
        // a u8 target rejects a u16 value.
        let target16 = scope.params16.contains(name)
            || (!scope.params.contains(name) && self.vars16.contains(name));
        if !target16
            && !matches!(op, PyBinOp::Shl | PyBinOp::Shr)
            && self.is_u16_expr(expr, scope)
        {
            return Err(err(
                line,
                format!(
                    "'{name}' is a u8 variable and cannot be updated \
                     with a u16 value; convert it with u8(...) (low \
                     byte) or declare {name} u16 from the start: \
                     {name} = u16(0)"
                ),
            ));
        }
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
        if target16 {
            let value = self.expr16(&synthetic, scope)?;
            return Ok(vec![Stmt::Assign16 {
                name: name.to_string(),
                expr: value,
            }]);
        }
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
        if !var.starts_with("__mod_") && !var.starts_with("__cls_") {
            check_user_name(var, line)?;
        }
        if self.pins.contains_key(var)
            || self.adcs.contains_key(var)
            || self.pwms.contains_key(var)
            || self.uarts.contains_key(var)
            || self.functions.contains_key(var)
            || self.array_info(var, scope).is_some()
        {
            return Err(err(
                line,
                format!("'{var}' is already a pin/ADC/PWM/UART/function/list/string; use another loop variable"),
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
        // for x in data: / for c in message: / for x in (1, 2, 3):
        // iterate the elements/character codes with a hidden
        // counter. A literal iterable is stored in a hidden fixed
        // allocation, re-initialised each time the for statement
        // runs (elements may read pins/ADC).
        let iterable_array: Option<(String, usize, Vec<Stmt>)> = match &iter.kind {
            PyExprKind::Name(name) => match self.array_info(name, scope) {
                Some(info) => Some((info.canonical, info.len, Vec::new())),
                None => None,
            },
            PyExprKind::List(items) | PyExprKind::Tuple(items) => {
                if items.is_empty() {
                    return Err(err(
                        line,
                        "cannot iterate an empty list/tuple: the size is \
                         fixed at compile time and needs at least one element",
                    ));
                }
                let mut inits = Vec::new();
                for item in items {
                    if matches!(item.kind, PyExprKind::List(_) | PyExprKind::Tuple(_)) {
                        return Err(err(
                            item.line,
                            "nested lists/tuples are not supported: elements \
                             are single u8 values",
                        ));
                    }
                    inits.push(self.expr(item, scope)?);
                }
                self.hidden_counter += 1;
                let hidden = format!("__py_iter_{}", self.hidden_counter);
                let len = items.len();
                let first = !self.arrays.contains_key(&hidden);
                self.arrays.insert(
                    hidden.clone(),
                    ArrayInfo { canonical: hidden.clone(), len, kind: ArrayKind::Tuple },
                );
                let init_stmt = if first {
                    Stmt::LetArray { name: hidden.clone(), inits }
                } else {
                    Stmt::AssignArray { name: hidden.clone(), inits }
                };
                Some((hidden, len, vec![init_stmt]))
            }
            _ => None,
        };
        // for c in "hello": / for c in "he" + "llo": / for c in
        // chr(x): a string operand gets the same hidden storage.
        // An empty string iterates zero times and needs none.
        let iterable_array = match iterable_array {
            Some(found) => Some(found),
            None if !matches!(iter.kind, PyExprKind::Name(_)) => {
                match self.str_operand(iter, scope)? {
                    Some(operand) if operand.elems.is_empty() => {
                        Some((String::new(), 0, Vec::new()))
                    }
                    Some(operand) => {
                        let mut inits = Vec::new();
                        for elem in &operand.elems {
                            inits.push(self.str_elem_expr(elem, scope)?);
                        }
                        self.hidden_counter += 1;
                        let hidden =
                            format!("__py_iter_{}", self.hidden_counter);
                        let len = inits.len();
                        let first = !self.arrays.contains_key(&hidden);
                        self.arrays.insert(
                            hidden.clone(),
                            ArrayInfo {
                                canonical: hidden.clone(),
                                len,
                                kind: ArrayKind::Str,
                            },
                        );
                        let init_stmt = if first {
                            Stmt::LetArray { name: hidden.clone(), inits }
                        } else {
                            Stmt::AssignArray { name: hidden.clone(), inits }
                        };
                        Some((hidden, len, vec![init_stmt]))
                    }
                    None => None,
                }
            }
            None => None,
        };
        if let Some((array_name, len, mut prefix)) = iterable_array {
            let owner = scope
                .function_name
                .clone()
                .unwrap_or_else(|| "main".to_string());
            let counter = format!("__py_for_{owner}_{}", scope.loop_depth);
            self.declared.insert(counter.clone());
            if !scope.params.contains(var) && self.declared.insert(var.to_string()) {
                // First sight of the loop variable: declare its
                // slot before the loop (the body assigns it).
                prefix.push(Stmt::Let { name: var.to_string(), init: None });
            }
            scope.available.insert(var.to_string());
            scope.active_for.push(var.to_string());
            scope.loop_depth += 1;
            let inner_body = self.block(body, scope, false);
            scope.loop_depth -= 1;
            scope.active_for.pop();
            // An empty string has no allocation to index; the
            // loop runs zero times, body still translated above
            // so its errors are reported.
            let element = Expr::Index {
                name: array_name,
                index: Box::new(Expr::Var(counter.clone())),
            };
            // An existing u16 loop variable receives the u8
            // element promoted; a fresh one is declared u8 above.
            let var16 = scope.params16.contains(var)
                || (!scope.params.contains(var) && self.vars16.contains(var));
            let mut loop_body = if len == 0 {
                Vec::new()
            } else if var16 {
                vec![Stmt::Assign16 {
                    name: var.to_string(),
                    expr: Expr16::FromU8(Box::new(element)),
                }]
            } else {
                vec![Stmt::Assign {
                    name: var.to_string(),
                    expr: element,
                }]
            };
            loop_body.extend(inner_body?);
            prefix.push(Stmt::For {
                var: counter,
                start: Expr::Lit(0),
                end: Expr::Lit(len as u32),
                body: loop_body,
            });
            return Ok(prefix);
        }
        let args = match &iter.kind {
            PyExprKind::Call { func, args, kwargs }
                if matches!(&func.kind, PyExprKind::Name(name) if name == "range") =>
            {
                self.reject_kwargs(kwargs, line, "range")?;
                args
            }
            PyExprKind::Name(name) if scope.params.contains(name) => {
                return Err(err(
                    line,
                    format!(
                        "'{name}' is a parameter; lists/tuples/strings \
                         cannot be passed as parameters (iterate a \
                         top-level one instead)"
                    ),
                ));
            }
            _ => {
                return Err(err(
                    line,
                    "for loops support range(...), a list/tuple or \
                     a string: for i in range(5):, for x in data: \
                     or for c in message:",
                ));
            }
        };
        if !(1..=3).contains(&args.len()) {
            return Err(err(
                line,
                "range() takes 1 or 2 arguments: range(5) or range(1, 5)",
            ));
        }
        if args.len() == 3 && const_eval(&args[2]) != Some(1) {
            return Err(err(
                args[2].line,
                "range() step must be 1 (the counter only counts up by 1)",
            ));
        }
        let (start_arg, end_arg) = if args.len() == 1 {
            (None, &args[0])
        } else {
            (Some(&args[0]), &args[1])
        };
        // Width: a u16 bound (range(1000), range(counter)) or
        // an existing u16 loop variable makes a u16 loop. The
        // one exception is range(256) / range(a, 256) with a
        // fresh/u8 counter: the u8 ramp that exits on the wrap,
        // kept byte-identical.
        let var16 = scope.params16.contains(var)
            || (!scope.params.contains(var) && self.vars16.contains(var));
        let var_exists =
            scope.params.contains(var) || self.declared.contains(var);
        let end_is_256 = const_eval(end_arg) == Some(256);
        let bound16 = start_arg.is_some_and(|arg| self.is_u16_expr(arg, scope))
            || (self.is_u16_expr(end_arg, scope) && !end_is_256);
        if bound16 || var16 {
            if var_exists && !var16 {
                return Err(err(
                    line,
                    format!(
                        "'{var}' is a u8 variable but the range bound \
                         is u16; use a new loop variable (it becomes \
                         u16) or convert the bound with u8(...)"
                    ),
                ));
            }
            if const_eval(end_arg) == Some(65536) {
                return Err(err(
                    end_arg.line,
                    "range(65536) does not fit the u16 bound; count \
                     with a while instead: while counter < 65535: \
                     ... counter += 1 (plus the last pass)",
                ));
            }
            let start = match start_arg {
                Some(arg) => self.expr16(arg, scope)?,
                None => Expr16::Lit(0),
            };
            let end = self.expr16(end_arg, scope)?;
            if !scope.params.contains(var) {
                self.declared.insert(var.to_string());
                self.vars16.insert(var.to_string());
            }
            scope.available.insert(var.to_string());
            scope.active_for.push(var.to_string());
            scope.loop_depth += 1;
            let body = self.block(body, scope, false);
            scope.loop_depth -= 1;
            scope.active_for.pop();
            return Ok(vec![Stmt::For16 {
                var: var.to_string(),
                start,
                end,
                body: body?,
            }]);
        }
        // range(256) / range(a, 256): the one bound past u8, for
        // ramps over the whole 0..=255 range. Codegen exits when
        // the counter wraps.
        let end_expr = |translator: &mut Self, arg: &PyExpr| {
            if const_eval(arg) == Some(256) {
                Ok(Expr::Lit(256))
            } else {
                translator.expr(arg, scope)
            }
        };
        let (start, end) = match start_arg {
            None => (Expr::Lit(0), end_expr(self, end_arg)?),
            Some(start_arg) => {
                (self.expr(start_arg, scope)?, end_expr(self, end_arg)?)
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
            // A bare string literal is not a docstring here:
            // there is no runtime to keep it in.
            if matches!(expr.kind, PyExprKind::Str(_)) {
                return Err(err(
                    line,
                    "a string on its own has no effect (no \
                     docstrings here); assign it: message = \"hello\" \
                     or use a # comment",
                ));
            }
            return Err(err(
                line,
                "this expression has no effect; assign it or call something",
            ));
        };
        match &func.kind {
            PyExprKind::Name(name) => {
                if self.functions.contains_key(name) {
                    let sig = self.functions[name].clone();
                    let args = self.translate_call_args(
                        name, &sig, args, kwargs, line, scope,
                    )?;
                    return Ok(vec![Stmt::Call { name: name.clone(), args, line }]);
                }
                if name == "print" {
                    return self.print_stmt(args, kwargs, line, scope);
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
                if matches!(name.as_str(), "len" | "ord" | "chr" | "u8" | "u16") {
                    return Err(err(
                        line,
                        format!(
                            "{name}(...) has no effect on its own; \
                             assign it or use it in an expression"
                        ),
                    ));
                }
                Err(self.builtin_call_error(name, line, false))
            }
            PyExprKind::Attr(obj, method) => {
                self.reject_kwargs(kwargs, line, "a method call")?;
                if let Some(error) =
                    self.array_method_error(obj, method, line, scope)?
                {
                    return Err(error);
                }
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
                // UART methods: uart.write("hello"), uart.writechar(c),
                // and direct UART(1, 9600).write(...) too.
                if self.uart_target(obj, line)?.is_some() {
                    return self.uart_method_stmt(method, args, line, scope);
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
                    if method == "read_u16" {
                        if !args.is_empty() {
                            return Err(err(
                                line,
                                ".read_u16() takes no arguments",
                            ));
                        }
                        self.register_adc_channel(analog);
                        return Ok(vec![Stmt::Discard16(Expr16::AdcRead(
                            analog,
                        ))]);
                    }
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
                                "undefined name '{name}' (is it a pin, ADC, PWM \
                                 or UART? create it first: \
                                 {name} = Pin(\"RB0\", Pin.OUT), \
                                 {name} = ADC(Pin(\"RA0\")), \
                                 {name} = PWM(Pin(\"RC2\"), freq=1000) or \
                                 {name} = UART(1, baudrate=9600))"
                            ),
                        ));
                    }
                    return Err(err(
                        line,
                        format!(
                            "'{name}' is not a pin, ADC, PWM or UART, so it has no method '.{method}()'"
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
        // A u16 duration loops on a hidden u16 counter:
        // sleep_ms(wait) with wait up to 65535 ms.
        if self.is_u16_expr(arg, scope) {
            let end = self.expr16(arg, scope)?;
            self.declared.insert(SLEEP_COUNTER16.to_string());
            self.vars16.insert(SLEEP_COUNTER16.to_string());
            return Ok(vec![Stmt::For16 {
                var: SLEEP_COUNTER16.to_string(),
                start: Expr16::Lit(0),
                end,
                body: vec![Stmt::Delay {
                    ms: if kind == "sleep" { 1000 } else { 1 },
                }],
            }]);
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
            PyStmtKind::AssignTuple { names, .. } => {
                for name in names {
                    globals.insert(name.clone());
                }
            }
            PyStmtKind::AssignAttr { .. } | PyStmtKind::AugAssignAttr { .. } => {}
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
                PyExprKind::Neg(inner)
                | PyExprKind::Invert(inner)
                | PyExprKind::Not(inner) => in_expr(inner, names, out),
                PyExprKind::FString(parts) => {
                    for part in parts {
                        if let FPart::Expr(inner, _) = part {
                            in_expr(inner, names, out);
                        }
                    }
                }
                PyExprKind::Select { cond, then, els } => {
                    in_expr(cond, names, out);
                    in_expr(then, names, out);
                    in_expr(els, names, out);
                }
                PyExprKind::Attr(obj, _) => in_expr(obj, names, out),
                PyExprKind::List(items) | PyExprKind::Tuple(items) => {
                    for item in items {
                        in_expr(item, names, out);
                    }
                }
                PyExprKind::Index(obj, index) => {
                    in_expr(obj, names, out);
                    in_expr(index, names, out);
                }
                _ => {}
            }
        }
        for stmt in stmts {
            match &stmt.kind {
                PyStmtKind::Assign { expr, .. }
                | PyStmtKind::AugAssign { expr, .. }
                | PyStmtKind::AssignAttr { expr, .. }
                | PyStmtKind::AugAssignAttr { expr, .. }
                | PyStmtKind::ExprStmt(expr) => in_expr(expr, names, out),
                PyStmtKind::AssignIndex { obj, index, expr }
                | PyStmtKind::AugAssignIndex { obj, index, expr, .. } => {
                    in_expr(obj, names, out);
                    in_expr(index, names, out);
                    in_expr(expr, names, out);
                }
                PyStmtKind::AssignTuple { expr, .. } => in_expr(expr, names, out),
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

// ---------------------------------------------------------------------------
// Module system: imports of user files and libraries, then classes.
//
// Everything still compiles to one .hex. The loader reads every
// imported `.py` file, each module's names are rewritten to
// qualified internal names (`__mod_leds__blink`), module
// top-level code becomes initialization statements that run before
// main (in dependency order), and only reachable functions from
// imported modules are kept, so unused library code costs no
// flash. Classes are desugared after the merge (see below).
//
// Resolution order for `import package.module`:
//   1. the main file's directory (package/module.py or
//      package/module/__init__.py; __init__.py is optional, a
//      folder without it is a namespace package),
//   2. `lib/` next to the main file, in the current directory,
//      and next to / above the micropyc executable,
//   3. the built-in standard library embedded in the compiler
//      (lib/leds.py), which is what the IDE sees.
// ---------------------------------------------------------------------------

const BUILTIN_NAMES: &[&str] = &[
    "Pin", "ADC", "PWM", "UART", "machine", "time", "sleep", "sleep_ms",
    "sleep_us",
];

fn is_builtin_module(path: &[String]) -> bool {
    path.len() == 1 && matches!(path[0].as_str(), "machine" | "time")
}

fn mangle(dotted: &str, name: &str) -> String {
    format!("__mod_{}__{}", dotted.replace('.', "_"), name)
}

#[derive(Debug, Clone)]
enum Binding {
    Func(String),
    Class(String),
    Var(String),
    Const(i64),
    /// ALL-CAPS string constant: substituted as a literal at
    /// every use, no RAM (like numeric constants).
    ConstStr(Vec<u8>),
    Builtin(String),
    Module(String),
}

impl Binding {
    fn describe(&self) -> &'static str {
        match self {
            Binding::Func(_) => "function",
            Binding::Class(_) => "class",
            Binding::Var(_) => "variable",
            Binding::Const(_) | Binding::ConstStr(_) => "constant",
            Binding::Builtin(_) => "built-in",
            Binding::Module(_) => "module",
        }
    }
}

struct ModuleData {
    dotted: String,
    display: String,
    is_main: bool,
    namespace: bool,
    stmts: Vec<PyStmt>,
    symbols: HashMap<String, Binding>,
    bindings: HashMap<String, Binding>,
    builtin_names: HashSet<String>,
    canonical_imports: Vec<PyStmt>,
    rewritten: Vec<PyStmt>,
}

impl ModuleData {
    fn lookup(&self, name: &str) -> Option<&Binding> {
        self.symbols.get(name).or_else(|| self.bindings.get(name))
    }

    fn public_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .symbols
            .keys()
            .filter(|name| !name.starts_with('_'))
            .cloned()
            .collect();
        names.sort();
        names
    }
}

struct Loader {
    search_dirs: Vec<PathBuf>,
    modules: Vec<ModuleData>,
    index: HashMap<String, usize>,
    path_index: HashMap<PathBuf, String>,
    stack: Vec<String>,
    main_path: Option<PathBuf>,
}

impl Loader {
    fn new(main_dir: Option<PathBuf>) -> Self {
        let mut search_dirs: Vec<PathBuf> = Vec::new();
        let mut push = |dir: PathBuf| {
            if !search_dirs.contains(&dir) {
                search_dirs.push(dir);
            }
        };
        if let Some(dir) = &main_dir {
            push(dir.clone());
            push(dir.join("lib"));
        }
        if let Ok(cwd) = std::env::current_dir() {
            push(cwd.clone());
            push(cwd.join("lib"));
        }
        if let Ok(exe) = std::env::current_exe() {
            let mut dir = exe.parent().map(|d| d.to_path_buf());
            for _ in 0..4 {
                let Some(current) = dir else { break };
                push(current.join("lib"));
                dir = current.parent().map(|d| d.to_path_buf());
            }
        }
        Loader {
            search_dirs,
            modules: Vec::new(),
            index: HashMap::new(),
            path_index: HashMap::new(),
            stack: Vec::new(),
            main_path: None,
        }
    }

    fn parse(&self, source: &str, display: &str) -> Result<Vec<PyStmt>, String> {
        set_current_file(display);
        let tokens = lex(source)?;
        let mut parser = Parser {
            tokens,
            pos: 0,
            file: display.to_string(),
        };
        parser.parse_program()
    }

    fn load_main(&mut self, source: &str, display: &str) -> Result<usize, String> {
        if !display.is_empty() {
            self.main_path = std::fs::canonicalize(display).ok();
        }
        let stmts = self.parse(source, display)?;
        let mut module = ModuleData {
            dotted: String::new(),
            display: display.to_string(),
            is_main: true,
            namespace: false,
            stmts,
            symbols: HashMap::new(),
            bindings: HashMap::new(),
            builtin_names: HashSet::new(),
            canonical_imports: Vec::new(),
            rewritten: Vec::new(),
        };
        collect_own_symbols(&mut module)?;
        self.stack.push(String::new());
        let deps = self.load_dependencies(&module.stmts.clone(), display);
        self.stack.pop();
        deps?;
        self.modules.push(module);
        let idx = self.modules.len() - 1;
        self.index.insert(String::new(), idx);
        Ok(idx)
    }

    /// Find the file for a dotted module path, if any.
    fn resolve_file(&self, dotted: &str) -> Option<PathBuf> {
        let parts: Vec<&str> = dotted.split('.').collect();
        for dir in &self.search_dirs {
            let mut base = dir.clone();
            for part in &parts {
                base.push(part);
            }
            let file = base.with_extension("py");
            if file.is_file() {
                return Some(file);
            }
            let init = base.join("__init__.py");
            if init.is_file() {
                return Some(init);
            }
        }
        None
    }

    fn is_namespace(&self, dotted: &str) -> bool {
        let parts: Vec<&str> = dotted.split('.').collect();
        self.search_dirs.iter().any(|dir| {
            let mut base = dir.clone();
            for part in &parts {
                base.push(part);
            }
            base.is_dir()
        })
    }

    fn load_module(
        &mut self,
        dotted: &str,
        importer_display: &str,
        line: usize,
    ) -> Result<usize, String> {
        if let Some(&idx) = self.index.get(dotted) {
            return Ok(idx);
        }
        if self.stack.iter().any(|name| name == dotted) {
            let start = self.stack.iter().position(|name| name == dotted).unwrap();
            let mut chain: Vec<String> = self.stack[start..]
                .iter()
                .map(|name| if name.is_empty() { "<main>".to_string() } else { name.clone() })
                .collect();
            chain.push(dotted.to_string());
            set_current_file(importer_display);
            return Err(err(
                line,
                format!("import cycle: {}", chain.join(" -> ")),
            ));
        }
        let (source, display, namespace) = match self.resolve_file(dotted) {
            Some(path) => {
                if let Some(main_path) = &self.main_path {
                    if std::fs::canonicalize(&path).ok().as_ref() == Some(main_path) {
                        set_current_file(importer_display);
                        return Err(err(
                            line,
                            format!(
                                "import cycle: '{dotted}' is the main file itself"
                            ),
                        ));
                    }
                }
                if let Ok(canonical) = std::fs::canonicalize(&path) {
                    if let Some(existing) = self.path_index.get(&canonical).cloned() {
                        if let Some(&idx) = self.index.get(&existing) {
                            self.index.insert(dotted.to_string(), idx);
                            return Ok(idx);
                        }
                    }
                    self.path_index.insert(canonical, dotted.to_string());
                }
                let source = std::fs::read_to_string(&path).map_err(|e| {
                    set_current_file(importer_display);
                    err(line, format!("cannot read {}: {e}", path.display()))
                })?;
                (source, path.display().to_string(), false)
            }
            None if dotted == "leds" => (
                include_str!("../lib/leds.py").to_string(),
                "lib/leds.py".to_string(),
                false,
            ),
            None if self.is_namespace(dotted) => (String::new(), dotted.to_string(), true),
            None => {
                set_current_file(importer_display);
                let searched: Vec<String> = self
                    .search_dirs
                    .iter()
                    .map(|dir| dir.display().to_string())
                    .collect();
                return Err(err(
                    line,
                    format!(
                        "module '{dotted}' not found; only 'machine' and \
                         'time' are built in, other modules are loaded \
                         from .py files (searched: {})",
                        searched.join(", ")
                    ),
                ));
            }
        };
        let stmts = if namespace {
            Vec::new()
        } else {
            self.parse(&source, &display)?
        };
        let mut module = ModuleData {
            dotted: dotted.to_string(),
            display: display.clone(),
            is_main: false,
            namespace,
            stmts,
            symbols: HashMap::new(),
            bindings: HashMap::new(),
            builtin_names: HashSet::new(),
            canonical_imports: Vec::new(),
            rewritten: Vec::new(),
        };
        collect_own_symbols(&mut module)?;
        self.stack.push(dotted.to_string());
        let deps = self.load_dependencies(&module.stmts.clone(), &display);
        self.stack.pop();
        deps?;
        self.modules.push(module);
        let idx = self.modules.len() - 1;
        self.index.insert(dotted.to_string(), idx);
        Ok(idx)
    }

    /// Load every user module named by the top-level imports of
    /// one file, recursively. Built-in imports need no file.
    fn load_dependencies(
        &mut self,
        stmts: &[PyStmt],
        display: &str,
    ) -> Result<(), String> {
        for stmt in stmts {
            let PyStmtKind::Import(import) = &stmt.kind else {
                continue;
            };
            match import {
                PyImport::Modules(modules) => {
                    for (path, _alias) in modules {
                        if is_builtin_module(path) {
                            continue;
                        }
                        // import package.module loads both levels.
                        for end in 1..=path.len() {
                            self.load_module(&path[..end].join("."), display, stmt.line)?;
                        }
                    }
                }
                PyImport::Names { module, names, star } => {
                    if is_builtin_module(module) {
                        continue;
                    }
                    for end in 1..=module.len() {
                        self.load_module(&module[..end].join("."), display, stmt.line)?;
                    }
                    if !star {
                        // from package import module: load the
                        // submodule when the package does not define
                        // that name itself.
                        let parent = module.join(".");
                        let parent_idx = self.index[&parent];
                        for (name, _alias) in names {
                            if self.modules[parent_idx].symbols.contains_key(name) {
                                continue;
                            }
                            let sub = format!("{parent}.{name}");
                            if self.resolve_file(&sub).is_some()
                                || self.is_namespace(&sub)
                            {
                                self.load_module(&sub, display, stmt.line)?;
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn merge(mut self, main_idx: usize) -> Result<Vec<PyStmt>, String> {
        // Bindings need every module's own symbols; snapshot them
        // so building bindings can borrow freely.
        let symbols_snapshot: Vec<HashMap<String, Binding>> =
            self.modules.iter().map(|m| m.symbols.clone()).collect();
        let index = self.index.clone();
        let public_snapshot: Vec<Vec<String>> =
            self.modules.iter().map(|m| m.public_names()).collect();
        let namespace_snapshot: Vec<bool> =
            self.modules.iter().map(|m| m.namespace).collect();
        for idx in 0..self.modules.len() {
            build_bindings(
                &mut self.modules[idx],
                &symbols_snapshot,
                &index,
                &public_snapshot,
                &namespace_snapshot,
            )?;
        }
        for idx in 0..self.modules.len() {
            let rewritten = rewrite_module(&self.modules, &index, idx)?;
            self.modules[idx].rewritten = rewritten;
        }

        let mut merged: Vec<PyStmt> = Vec::new();
        let mut imported_defs: Vec<PyStmt> = Vec::new();
        // Modules are stored dependencies-first, main last.
        for (idx, module) in self.modules.iter().enumerate() {
            if idx == main_idx {
                continue;
            }
            merged.extend(module.canonical_imports.iter().cloned());
            for stmt in &module.rewritten {
                match &stmt.kind {
                    PyStmtKind::Def { .. } | PyStmtKind::Class { .. } => {
                        imported_defs.push(stmt.clone())
                    }
                    _ => merged.push(stmt.clone()),
                }
            }
        }
        merged.extend(self.modules[main_idx].rewritten.iter().cloned());
        merged.extend(imported_defs);

        let merged = desugar_classes(merged)?;
        Ok(prune_unreachable(merged))
    }
}

/// Collect a module's own top-level names: functions, classes,
/// variables (including assignments inside top-level if/while/for)
/// and, for imported modules, compile-time constants.
fn collect_own_symbols(module: &mut ModuleData) -> Result<(), String> {
    set_current_file(&module.display);
    let qualify = |module: &ModuleData, name: &str| {
        if module.is_main {
            name.to_string()
        } else {
            mangle(&module.dotted, name)
        }
    };
    // Names assigned anywhere in the module (any scope): a
    // constant must be assigned exactly once, at the top level,
    // with a constant expression, and never touched again.
    fn count_assignments(stmts: &[PyStmt], counts: &mut HashMap<String, usize>) {
        for stmt in stmts {
            match &stmt.kind {
                PyStmtKind::Assign { name, .. }
                | PyStmtKind::AugAssign { name, .. } => {
                    *counts.entry(name.clone()).or_insert(0) += 1;
                }
                PyStmtKind::AssignTuple { names, .. } => {
                    for name in names {
                        *counts.entry(name.clone()).or_insert(0) += 1;
                    }
                }
                PyStmtKind::If { branches, els } => {
                    for (_, body) in branches {
                        count_assignments(body, counts);
                    }
                    count_assignments(els, counts);
                }
                PyStmtKind::While { body, .. } => count_assignments(body, counts),
                PyStmtKind::For { var, body, .. } => {
                    *counts.entry(var.clone()).or_insert(0) += 1;
                    count_assignments(body, counts);
                }
                PyStmtKind::Def { body, .. } => count_assignments(body, counts),
                PyStmtKind::Class { body, .. } => count_assignments(body, counts),
                _ => {}
            }
        }
    }
    let mut assign_counts: HashMap<String, usize> = HashMap::new();
    count_assignments(&module.stmts, &mut assign_counts);

    fn collect_vars(
        module: &ModuleData,
        stmts: &[PyStmt],
        symbols: &mut HashMap<String, Binding>,
        qualify: &dyn Fn(&ModuleData, &str) -> String,
    ) -> Result<(), String> {
        for stmt in stmts {
            match &stmt.kind {
                PyStmtKind::Assign { name, .. } | PyStmtKind::AugAssign { name, .. } => {
                    check_user_name(name, stmt.line)?;
                    symbols
                        .entry(name.clone())
                        .or_insert_with(|| Binding::Var(qualify(module, name)));
                }
                PyStmtKind::AssignTuple { names, .. } => {
                    for name in names {
                        check_user_name(name, stmt.line)?;
                        symbols
                            .entry(name.clone())
                            .or_insert_with(|| Binding::Var(qualify(module, name)));
                    }
                }
                PyStmtKind::If { branches, els } => {
                    for (_, body) in branches {
                        collect_vars(module, body, symbols, qualify)?;
                    }
                    collect_vars(module, els, symbols, qualify)?;
                }
                PyStmtKind::While { body, .. } => {
                    collect_vars(module, body, symbols, qualify)?
                }
                PyStmtKind::For { var, body, .. } => {
                    check_user_name(var, stmt.line)?;
                    symbols
                        .entry(var.clone())
                        .or_insert_with(|| Binding::Var(qualify(module, var)));
                    collect_vars(module, body, symbols, qualify)?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    let mut symbols: HashMap<String, Binding> = HashMap::new();
    for stmt in &module.stmts {
        match &stmt.kind {
            PyStmtKind::Def { name, .. } => {
                check_user_name(name, stmt.line)?;
                if symbols.contains_key(name) {
                    return Err(err(
                        stmt.line,
                        format!("'{name}' is already defined in this module"),
                    ));
                }
                symbols.insert(name.clone(), Binding::Func(qualify(module, name)));
            }
            PyStmtKind::Class { name, .. } => {
                check_user_name(name, stmt.line)?;
                if symbols.contains_key(name) {
                    return Err(err(
                        stmt.line,
                        format!("'{name}' is already defined in this module"),
                    ));
                }
                symbols.insert(name.clone(), Binding::Class(qualify(module, name)));
            }
            _ => {}
        }
    }
    collect_vars(module, &module.stmts, &mut symbols, &qualify)?;
    // A variable and a function/class with the same name: the
    // function/class was inserted first, so check assignments.
    for stmt in &module.stmts {
        if let PyStmtKind::Assign { name, .. } = &stmt.kind {
            if matches!(
                symbols.get(name),
                Some(Binding::Func(_)) | Some(Binding::Class(_))
            ) {
                return Err(err(
                    stmt.line,
                    format!(
                        "'{name}' is a {} and cannot be assigned",
                        symbols[name].describe()
                    ),
                ));
            }
        }
    }
    if !module.is_main {
        for stmt in &module.stmts {
            if let PyStmtKind::Assign { name, expr } = &stmt.kind {
                // Only ALL-CAPS names become compile-time
                // constants (the Python convention); a lowercase
                // module variable stays assignable, including
                // from other modules as module.variable = x.
                let is_constant_name = name.chars().any(|c| c.is_ascii_alphabetic())
                    && name
                        .chars()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
                if is_constant_name
                    && assign_counts.get(name).copied().unwrap_or(0) == 1
                {
                    if let Some(value) = const_eval(expr) {
                        // Past 255 it is a u16 constant: substituted
                        // as a literal, so width rules apply at
                        // every use (x = LIMIT declares u16).
                        if (0..=65535).contains(&value) {
                            symbols.insert(name.clone(), Binding::Const(value));
                        }
                    } else if let Some(bytes) = const_string(expr) {
                        symbols.insert(name.clone(), Binding::ConstStr(bytes));
                    }
                }
            }
        }
    }
    module.symbols = symbols;
    Ok(())
}

fn canonical_import_stmt(import: PyImport, line: usize, file: &str) -> PyStmt {
    PyStmt {
        kind: PyStmtKind::Import(import),
        line,
        file: file.to_string(),
    }
}

/// Resolve one module's import statements into name bindings.
fn build_bindings(
    module: &mut ModuleData,
    symbols_snapshot: &[HashMap<String, Binding>],
    index: &HashMap<String, usize>,
    public_snapshot: &[Vec<String>],
    namespace_snapshot: &[bool],
) -> Result<(), String> {
    set_current_file(&module.display);
    let mut bindings: HashMap<String, Binding> = HashMap::new();
    let mut builtin_names: HashSet<String> = HashSet::new();
    let mut canonical: Vec<PyStmt> = Vec::new();

    let bind = |bindings: &mut HashMap<String, Binding>,
                    name: &str,
                    binding: Binding,
                    line: usize|
     -> Result<(), String> {
        check_user_name(name, line).or_else(|e| {
            // Built-in aliases are user names too; the canonical
            // names themselves never reach here as binding names
            // unless the user wrote them, which is the error.
            Err(e)
        })?;
        if module.symbols.contains_key(name) {
            return Err(err(
                line,
                format!(
                    "imported name '{name}' conflicts with the {name} \
                     defined in this module; use an alias: ... as other_name"
                ),
            ));
        }
        if bindings.contains_key(name) {
            return Err(err(
                line,
                format!(
                    "name '{name}' is imported twice; use an alias \
                     for one of them: ... as other_name"
                ),
            ));
        }
        bindings.insert(name.to_string(), binding);
        Ok(())
    };

    for stmt in &module.stmts {
        let PyStmtKind::Import(import) = &stmt.kind else {
            continue;
        };
        let line = stmt.line;
        match import {
            PyImport::Modules(list) => {
                for (path, alias) in list {
                    if is_builtin_module(path) {
                        let name = path[0].clone();
                        builtin_names.insert(name.clone());
                        canonical.push(canonical_import_stmt(
                            PyImport::Modules(vec![(path.clone(), None)]),
                            line,
                            &module.display,
                        ));
                        if let Some(alias) = alias {
                            bind(
                                &mut bindings,
                                alias,
                                Binding::Builtin(name),
                                line,
                            )?;
                        }
                        continue;
                    }
                    let dotted = path.join(".");
                    let bound_name = alias.clone().unwrap_or_else(|| path[0].clone());
                    let target = if alias.is_some() {
                        dotted
                    } else {
                        path[0].clone()
                    };
                    bind(&mut bindings, &bound_name, Binding::Module(target), line)?;
                }
            }
            PyImport::Names { module: path, names, star } => {
                if is_builtin_module(path) {
                    if *star {
                        return Err(err(
                            line,
                            format!(
                                "'from {} import *' is not supported; name \
                                 what you use",
                                path[0]
                            ),
                        ));
                    }
                    let provided: &[&str] = if path[0] == "machine" {
                        &["Pin", "ADC", "PWM", "UART"]
                    } else {
                        &["sleep", "sleep_ms", "sleep_us"]
                    };
                    for (name, alias) in names {
                        if !provided.contains(&name.as_str()) {
                            return Err(err(
                                line,
                                format!(
                                    "'{}' only provides {} here, not '{name}'",
                                    path[0],
                                    format!(
                                        "{} and {}",
                                        provided[..provided.len() - 1].join(", "),
                                        provided[provided.len() - 1]
                                    )
                                ),
                            ));
                        }
                        builtin_names.insert(name.clone());
                        canonical.push(canonical_import_stmt(
                            PyImport::Names {
                                module: path.clone(),
                                names: vec![(name.clone(), None)],
                                star: false,
                            },
                            line,
                            &module.display,
                        ));
                        if let Some(alias) = alias {
                            bind(
                                &mut bindings,
                                alias,
                                Binding::Builtin(name.clone()),
                                line,
                            )?;
                        }
                    }
                    continue;
                }
                let dotted = path.join(".");
                let Some(&target_idx) = index.get(&dotted) else {
                    return Err(err(line, format!("module '{dotted}' not found")));
                };
                let target_symbols = &symbols_snapshot[target_idx];
                if *star {
                    let mut public: Vec<&String> = target_symbols
                        .keys()
                        .filter(|name| !name.starts_with('_'))
                        .collect();
                    public.sort();
                    for name in public {
                        bind(
                            &mut bindings,
                            name,
                            target_symbols[name].clone(),
                            line,
                        )?;
                    }
                    continue;
                }
                for (name, alias) in names {
                    let bound_name = alias.clone().unwrap_or_else(|| name.clone());
                    if let Some(symbol) = target_symbols.get(name) {
                        bind(&mut bindings, &bound_name, symbol.clone(), line)?;
                    } else {
                        let sub = format!("{dotted}.{name}");
                        if index.contains_key(&sub) {
                            bind(
                                &mut bindings,
                                &bound_name,
                                Binding::Module(sub),
                                line,
                            )?;
                        } else {
                            let available = &public_snapshot[target_idx];
                            return Err(err(
                                line,
                                format!(
                                    "module '{dotted}' has no name '{name}'{}",
                                    if available.is_empty() {
                                        if namespace_snapshot[target_idx] {
                                            " (it is a package folder; import \
                                             a submodule: from package import module)"
                                                .to_string()
                                        } else {
                                            String::new()
                                        }
                                    } else {
                                        format!(
                                            " (it provides: {})",
                                            available.join(", ")
                                        )
                                    }
                                ),
                            ));
                        }
                    }
                }
            }
        }
    }
    module.bindings = bindings;
    module.builtin_names = builtin_names;
    module.canonical_imports = canonical;
    Ok(())
}

// -- rewriting one module's names to qualified internal names -------------

#[derive(Clone, Default)]
struct RwScope {
    params: HashSet<String>,
    locals: HashSet<String>,
    in_function: bool,
    top_level: bool,
}

struct Rewriter<'a> {
    modules: &'a [ModuleData],
    index: &'a HashMap<String, usize>,
    module_idx: usize,
}

impl<'a> Rewriter<'a> {
    fn module(&self) -> &'a ModuleData {
        &self.modules[self.module_idx]
    }

    fn qualify_local(&self, name: &str) -> String {
        if self.module().is_main {
            name.to_string()
        } else {
            mangle(&self.module().dotted, name)
        }
    }

    fn apply_binding(&self, binding: &Binding, line: usize) -> Result<PyExpr, String> {
        let kind = match binding {
            Binding::Func(name) | Binding::Class(name) | Binding::Var(name) => {
                PyExprKind::Name(name.clone())
            }
            Binding::Const(value) => PyExprKind::Int(*value),
            Binding::ConstStr(bytes) => PyExprKind::Str(
                bytes.iter().map(|byte| *byte as char).collect(),
            ),
            Binding::Builtin(name) => PyExprKind::Name(name.clone()),
            Binding::Module(dotted) => {
                return Err(err(
                    line,
                    format!(
                        "module '{dotted}' cannot be used as a value; \
                         use {dotted}.name"
                    ),
                ));
            }
        };
        Ok(PyExpr { kind, line })
    }

    fn rewrite_stmts(
        &self,
        stmts: &[PyStmt],
        scope: &RwScope,
    ) -> Result<Vec<PyStmt>, String> {
        let mut out = Vec::new();
        for stmt in stmts {
            out.extend(self.rewrite_stmt(stmt, scope)?);
        }
        Ok(out)
    }

    fn rewrite_stmt(
        &self,
        stmt: &PyStmt,
        scope: &RwScope,
    ) -> Result<Vec<PyStmt>, String> {
        set_current_file(&stmt.file);
        let line = stmt.line;
        let make = |kind: PyStmtKind| PyStmt {
            kind,
            line,
            file: stmt.file.clone(),
        };
        match &stmt.kind {
            PyStmtKind::Import(import) => {
                if !scope.top_level {
                    return Err(err(
                        line,
                        "imports must be at the top level of the file",
                    ));
                }
                if !self.module().is_main {
                    // Imported modules: canonical built-in imports
                    // are prepended at merge time; user imports
                    // were resolved into bindings.
                    return Ok(Vec::new());
                }
                // Main: keep built-in imports in place (canonical
                // form), drop user imports. Use-before-import in
                // main stays an error, as before.
                let mut out = Vec::new();
                match import {
                    PyImport::Modules(list) => {
                        for (path, _alias) in list {
                            if is_builtin_module(path) {
                                out.push(make(PyStmtKind::Import(
                                    PyImport::Modules(vec![(path.clone(), None)]),
                                )));
                            }
                        }
                    }
                    PyImport::Names { module: path, names, star } => {
                        if is_builtin_module(path) && !star {
                            for (name, _alias) in names {
                                out.push(make(PyStmtKind::Import(
                                    PyImport::Names {
                                        module: path.clone(),
                                        names: vec![(name.clone(), None)],
                                        star: false,
                                    },
                                )));
                            }
                        }
                    }
                }
                Ok(out)
            }
            PyStmtKind::Def { name, params, param16, defaults, return16, decorators, body } => {
                let mut inner = RwScope {
                    params: params.iter().cloned().collect(),
                    locals: assigned_names(body),
                    in_function: true,
                    top_level: false,
                };
                for param in params {
                    inner.locals.remove(param);
                }
                let new_name = if scope.top_level {
                    match self.module().symbols.get(name) {
                        Some(Binding::Func(mangled)) => mangled.clone(),
                        _ => name.clone(),
                    }
                } else {
                    name.clone()
                };
                Ok(vec![make(PyStmtKind::Def {
                    name: new_name,
                    params: params.clone(),
                    param16: param16.clone(),
                    defaults: defaults.clone(),
                    return16: *return16,
                    decorators: decorators.clone(),
                    body: self.rewrite_stmts(body, &inner)?,
                })])
            }
            PyStmtKind::Class { name, base, body } => {
                if !scope.top_level {
                    return Err(err(
                        line,
                        format!(
                            "class {name} is only allowed at the top level of a file"
                        ),
                    ));
                }
                let new_name = match self.module().symbols.get(name) {
                    Some(Binding::Class(mangled)) => mangled.clone(),
                    _ => name.clone(),
                };
                let new_base = match base {
                    Some(base) => Some(self.rewrite_base(base, scope)?),
                    None => None,
                };
                let mut new_body = Vec::new();
                for item in body {
                    match &item.kind {
                        PyStmtKind::Def { name: method, params, param16, defaults, return16, decorators, body } => {
                            let mut inner = RwScope {
                                params: params.iter().cloned().collect(),
                                locals: assigned_names(body),
                                in_function: true,
                                top_level: false,
                            };
                            for param in params {
                                inner.locals.remove(param);
                            }
                            new_body.push(PyStmt {
                                kind: PyStmtKind::Def {
                                    name: method.clone(),
                                    params: params.clone(),
                                    param16: param16.clone(),
                                    defaults: defaults.clone(),
                                    return16: *return16,
                                    decorators: decorators.clone(),
                                    body: self.rewrite_stmts(body, &inner)?,
                                },
                                line: item.line,
                                file: item.file.clone(),
                            });
                        }
                        _ => new_body.push(item.clone()),
                    }
                }
                Ok(vec![make(PyStmtKind::Class {
                    name: new_name,
                    base: new_base,
                    body: new_body,
                })])
            }
            PyStmtKind::Assign { name, expr } => {
                // Module constants are substituted, not emitted.
                if scope.top_level
                    && matches!(
                        self.module().symbols.get(name),
                        Some(Binding::Const(_) | Binding::ConstStr(_))
                    )
                {
                    return Ok(Vec::new());
                }
                let target = self.assign_target(name, line, scope)?;
                Ok(vec![make(PyStmtKind::Assign {
                    name: target,
                    expr: self.rewrite_expr(expr, scope)?,
                })])
            }
            PyStmtKind::AugAssign { name, op, expr } => {
                let target = self.assign_target(name, line, scope)?;
                Ok(vec![make(PyStmtKind::AugAssign {
                    name: target,
                    op: *op,
                    expr: self.rewrite_expr(expr, scope)?,
                })])
            }
            PyStmtKind::AssignAttr { obj, attr, expr } => {
                // module.variable = expr: assignment to a module
                // global through its qualified name.
                let qualified = PyExpr {
                    kind: PyExprKind::Attr(Box::new(obj.clone()), attr.clone()),
                    line,
                };
                if let Some(resolved) = self.resolve_module_attr(&qualified, scope)? {
                    if let PyExprKind::Name(target) = resolved.kind {
                        return Ok(vec![make(PyStmtKind::Assign {
                            name: target,
                            expr: self.rewrite_expr(expr, scope)?,
                        })]);
                    }
                    return Err(err(
                        line,
                        format!(
                            "cannot assign to '{attr}': module constants                              (ALL-CAPS names) are fixed at compile time"
                        ),
                    ));
                }
                Ok(vec![make(PyStmtKind::AssignAttr {
                    obj: self.rewrite_expr(obj, scope)?,
                    attr: attr.clone(),
                    expr: self.rewrite_expr(expr, scope)?,
                })])
            }
            PyStmtKind::AugAssignAttr { obj, attr, op, expr } => {
                let qualified = PyExpr {
                    kind: PyExprKind::Attr(Box::new(obj.clone()), attr.clone()),
                    line,
                };
                if let Some(resolved) = self.resolve_module_attr(&qualified, scope)? {
                    if let PyExprKind::Name(target) = resolved.kind {
                        return Ok(vec![make(PyStmtKind::AugAssign {
                            name: target,
                            op: *op,
                            expr: self.rewrite_expr(expr, scope)?,
                        })]);
                    }
                    return Err(err(
                        line,
                        format!(
                            "cannot assign to '{attr}': module constants                              (ALL-CAPS names) are fixed at compile time"
                        ),
                    ));
                }
                Ok(vec![make(PyStmtKind::AugAssignAttr {
                    obj: self.rewrite_expr(obj, scope)?,
                    attr: attr.clone(),
                    op: *op,
                    expr: self.rewrite_expr(expr, scope)?,
                })])
            }
            PyStmtKind::AssignIndex { obj, index, expr } => {
                Ok(vec![make(PyStmtKind::AssignIndex {
                    obj: self.rewrite_expr(obj, scope)?,
                    index: self.rewrite_expr(index, scope)?,
                    expr: self.rewrite_expr(expr, scope)?,
                })])
            }
            PyStmtKind::AugAssignIndex { obj, index, op, expr } => {
                Ok(vec![make(PyStmtKind::AugAssignIndex {
                    obj: self.rewrite_expr(obj, scope)?,
                    index: self.rewrite_expr(index, scope)?,
                    op: *op,
                    expr: self.rewrite_expr(expr, scope)?,
                })])
            }
            PyStmtKind::AssignTuple { names, expr } => {
                let mut targets = Vec::new();
                for name in names {
                    targets.push(self.assign_target(name, line, scope)?);
                }
                Ok(vec![make(PyStmtKind::AssignTuple {
                    names: targets,
                    expr: self.rewrite_expr(expr, scope)?,
                })])
            }
            PyStmtKind::ExprStmt(expr) => Ok(vec![make(PyStmtKind::ExprStmt(
                self.rewrite_expr(expr, scope)?,
            ))]),
            PyStmtKind::If { branches, els } => {
                let inner = RwScope { top_level: false, ..scope.clone() };
                let mut new_branches = Vec::new();
                for (cond, body) in branches {
                    new_branches.push((
                        self.rewrite_expr(cond, scope)?,
                        self.rewrite_stmts(body, &inner)?,
                    ));
                }
                Ok(vec![make(PyStmtKind::If {
                    branches: new_branches,
                    els: self.rewrite_stmts(els, &inner)?,
                })])
            }
            PyStmtKind::While { cond, body } => {
                let inner = RwScope { top_level: false, ..scope.clone() };
                Ok(vec![make(PyStmtKind::While {
                    cond: self.rewrite_expr(cond, scope)?,
                    body: self.rewrite_stmts(body, &inner)?,
                })])
            }
            PyStmtKind::For { var, iter, body } => {
                let target = self.assign_target(var, line, scope)?;
                let inner = RwScope { top_level: false, ..scope.clone() };
                Ok(vec![make(PyStmtKind::For {
                    var: target,
                    iter: self.rewrite_expr(iter, scope)?,
                    body: self.rewrite_stmts(body, &inner)?,
                })])
            }
            PyStmtKind::Return(expr) => Ok(vec![make(PyStmtKind::Return(
                match expr {
                    Some(expr) => Some(self.rewrite_expr(expr, scope)?),
                    None => None,
                },
            ))]),
            PyStmtKind::Pass | PyStmtKind::Break | PyStmtKind::Continue => {
                Ok(vec![stmt.clone()])
            }
        }
    }

    fn assign_target(
        &self,
        name: &str,
        line: usize,
        scope: &RwScope,
    ) -> Result<String, String> {
        if scope.params.contains(name) {
            return Ok(name.to_string());
        }
        if let Some(binding) = self.module().bindings.get(name) {
            return Err(err(
                line,
                format!(
                    "cannot assign to imported name '{name}' ({}); \
                     assign to a variable of this module instead",
                    binding.describe()
                ),
            ));
        }
        match self.module().symbols.get(name) {
            Some(Binding::Var(mangled)) => Ok(mangled.clone()),
            Some(Binding::Const(_) | Binding::ConstStr(_)) => Err(err(
                line,
                format!(
                    "cannot assign to constant '{name}' (module \
                     constants are fixed at compile time)"
                ),
            )),
            Some(other) => Err(err(
                line,
                format!("'{name}' is a {} and cannot be assigned", other.describe()),
            )),
            None => {
                if scope.in_function && scope.locals.contains(name) {
                    Ok(self.qualify_local(name))
                } else if scope.top_level {
                    Ok(self.qualify_local(name))
                } else {
                    // Assignment inside a top-level if/while/for in
                    // an imported module: a module global.
                    Ok(self.qualify_local(name))
                }
            }
        }
    }

    /// Rewrite a base-class expression to the internal class
    /// name. A class defined here or imported by name becomes
    /// its qualified internal name; `module.Base` resolves
    /// through the module; a built-in (`Pin`, also via an alias
    /// or `machine.Pin`) keeps its built-in name so class
    /// collection can reject inheriting from it; anything else
    /// is kept as written so the error can name it.
    fn rewrite_base(
        &self,
        expr: &PyExpr,
        scope: &RwScope,
    ) -> Result<PyExpr, String> {
        let line = expr.line;
        match &expr.kind {
            PyExprKind::Name(name) => {
                let rewritten = match self.module().lookup(name) {
                    Some(Binding::Class(mangled)) => mangled.clone(),
                    Some(Binding::Builtin(builtin)) => builtin.clone(),
                    _ => name.clone(),
                };
                Ok(PyExpr {
                    kind: PyExprKind::Name(rewritten),
                    line,
                })
            }
            PyExprKind::Attr(_, _) => {
                if let Some(resolved) = self.resolve_module_attr(expr, scope)? {
                    return Ok(resolved);
                }
                Ok(expr.clone())
            }
            _ => Ok(expr.clone()),
        }
    }

    fn rewrite_expr(
        &self,
        expr: &PyExpr,
        scope: &RwScope,
    ) -> Result<PyExpr, String> {
        let line = expr.line;
        match &expr.kind {
            PyExprKind::Name(name) => {
                if scope.params.contains(name) {
                    return Ok(expr.clone());
                }
                if let Some(binding) = self.module().lookup(name) {
                    // A function-local assignment shadows nothing:
                    // assigning an imported/own name was already
                    // rejected or qualified as the module global.
                    return self.apply_binding(binding, line);
                }
                if scope.in_function && scope.locals.contains(name) {
                    return Ok(PyExpr {
                        kind: PyExprKind::Name(self.qualify_local(name)),
                        line,
                    });
                }
                if BUILTIN_NAMES.contains(&name.as_str())
                    && !self.module().builtin_names.contains(name)
                {
                    let hint = match name.as_str() {
                        "Pin" | "ADC" | "PWM" | "UART" => {
                            format!("add 'from machine import {name}' at the top of this file")
                        }
                        "machine" => "add 'import machine' at the top of this file".to_string(),
                        "time" => "add 'import time' at the top of this file".to_string(),
                        other => {
                            format!("add 'from time import {other}' at the top of this file")
                        }
                    };
                    return Err(err(line, format!("'{name}' is not imported; {hint}")));
                }
                Ok(expr.clone())
            }
            PyExprKind::Attr(_, _) => {
                if let Some(resolved) = self.resolve_module_attr(expr, scope)? {
                    return Ok(resolved);
                }
                let PyExprKind::Attr(obj, attr) = &expr.kind else {
                    unreachable!()
                };
                Ok(PyExpr {
                    kind: PyExprKind::Attr(
                        Box::new(self.rewrite_expr(obj, scope)?),
                        attr.clone(),
                    ),
                    line,
                })
            }
            PyExprKind::Call { func, args, kwargs } => Ok(PyExpr {
                kind: PyExprKind::Call {
                    func: Box::new(self.rewrite_expr(func, scope)?),
                    args: args
                        .iter()
                        .map(|arg| self.rewrite_expr(arg, scope))
                        .collect::<Result<Vec<_>, _>>()?,
                    kwargs: kwargs
                        .iter()
                        .map(|(name, value)| {
                            Ok((name.clone(), self.rewrite_expr(value, scope)?))
                        })
                        .collect::<Result<Vec<_>, String>>()?,
                },
                line,
            }),
            PyExprKind::Bin(left, op, right) => Ok(PyExpr {
                kind: PyExprKind::Bin(
                    Box::new(self.rewrite_expr(left, scope)?),
                    *op,
                    Box::new(self.rewrite_expr(right, scope)?),
                ),
                line,
            }),
            PyExprKind::BoolOp(word, left, right) => Ok(PyExpr {
                kind: PyExprKind::BoolOp(
                    word,
                    Box::new(self.rewrite_expr(left, scope)?),
                    Box::new(self.rewrite_expr(right, scope)?),
                ),
                line,
            }),
            PyExprKind::Compare(left, op, right) => Ok(PyExpr {
                kind: PyExprKind::Compare(
                    Box::new(self.rewrite_expr(left, scope)?),
                    *op,
                    Box::new(self.rewrite_expr(right, scope)?),
                ),
                line,
            }),
            PyExprKind::Neg(inner) => Ok(PyExpr {
                kind: PyExprKind::Neg(Box::new(self.rewrite_expr(inner, scope)?)),
                line,
            }),
            PyExprKind::Not(inner) => Ok(PyExpr {
                kind: PyExprKind::Not(Box::new(self.rewrite_expr(inner, scope)?)),
                line,
            }),
            PyExprKind::List(items) => Ok(PyExpr {
                kind: PyExprKind::List(
                    items
                        .iter()
                        .map(|item| self.rewrite_expr(item, scope))
                        .collect::<Result<Vec<_>, _>>()?,
                ),
                line,
            }),
            PyExprKind::Tuple(items) => Ok(PyExpr {
                kind: PyExprKind::Tuple(
                    items
                        .iter()
                        .map(|item| self.rewrite_expr(item, scope))
                        .collect::<Result<Vec<_>, _>>()?,
                ),
                line,
            }),
            PyExprKind::Index(obj, index) => Ok(PyExpr {
                kind: PyExprKind::Index(
                    Box::new(self.rewrite_expr(obj, scope)?),
                    Box::new(self.rewrite_expr(index, scope)?),
                ),
                line,
            }),
            PyExprKind::Invert(inner) => Ok(PyExpr {
                kind: PyExprKind::Invert(Box::new(
                    self.rewrite_expr(inner, scope)?,
                )),
                line,
            }),
            PyExprKind::FString(parts) => {
                let mut new_parts = Vec::new();
                for part in parts {
                    match part {
                        FPart::Lit(text) => {
                            new_parts.push(FPart::Lit(text.clone()));
                        }
                        FPart::Expr(inner, spec) => {
                            new_parts.push(FPart::Expr(
                                Box::new(self.rewrite_expr(inner, scope)?),
                                *spec,
                            ));
                        }
                    }
                }
                Ok(PyExpr { kind: PyExprKind::FString(new_parts), line })
            }
            PyExprKind::Select { cond, then, els } => Ok(PyExpr {
                kind: PyExprKind::Select {
                    cond: Box::new(self.rewrite_expr(cond, scope)?),
                    then: Box::new(self.rewrite_expr(then, scope)?),
                    els: Box::new(self.rewrite_expr(els, scope)?),
                },
                line,
            }),
            _ => Ok(expr.clone()),
        }
    }

    /// Resolve `module.name`, `package.module.function`,
    /// `module.led.on` (attribute of a module-level pin) and
    /// friends. Returns None when the base is not a module.
    fn resolve_module_attr(
        &self,
        expr: &PyExpr,
        scope: &RwScope,
    ) -> Result<Option<PyExpr>, String> {
        // Flatten the attribute chain: base.name1.name2...
        let mut segments: Vec<String> = Vec::new();
        let mut base = expr;
        while let PyExprKind::Attr(obj, attr) = &base.kind {
            segments.push(attr.clone());
            base = obj;
        }
        segments.reverse();
        let PyExprKind::Name(base_name) = &base.kind else {
            return Ok(None);
        };
        if scope.params.contains(base_name) {
            return Ok(None);
        }
        let Some(Binding::Module(dotted)) = self.module().bindings.get(base_name)
        else {
            return Ok(None);
        };
        let mut current = dotted.clone();
        let mut i = 0;
        while i < segments.len() {
            let segment = &segments[i];
            let sub = format!("{current}.{segment}");
            if self.index.contains_key(&sub) {
                current = sub;
                i += 1;
                continue;
            }
            let Some(&idx) = self.index.get(&current) else {
                return Err(err(
                    expr.line,
                    format!("module '{current}' not found"),
                ));
            };
            let target = &self.modules[idx];
            match target.symbols.get(segment) {
                Some(binding) => {
                    let rest = &segments[i + 1..];
                    if rest.is_empty() {
                        return Ok(Some(self.apply_binding(binding, expr.line)?));
                    }
                    if rest.len() == 1 {
                        if let Binding::Var(mangled) = binding {
                            return Ok(Some(PyExpr {
                                kind: PyExprKind::Attr(
                                    Box::new(PyExpr {
                                        kind: PyExprKind::Name(mangled.clone()),
                                        line: expr.line,
                                    }),
                                    rest[0].clone(),
                                ),
                                line: expr.line,
                            }));
                        }
                        // module.GREETING.upper(): the constant
                        // substitutes as a literal, then the
                        // method applies to it.
                        if matches!(binding, Binding::ConstStr(_)) {
                            return Ok(Some(PyExpr {
                                kind: PyExprKind::Attr(
                                    Box::new(
                                        self.apply_binding(binding, expr.line)?,
                                    ),
                                    rest[0].clone(),
                                ),
                                line: expr.line,
                            }));
                        }
                    }
                    return Err(err(
                        expr.line,
                        format!(
                            "'{current}.{segment}' is a {} and has no \
                             attribute '{}'",
                            binding.describe(),
                            rest[0]
                        ),
                    ));
                }
                None => {
                    let available = target.public_names();
                    return Err(err(
                        expr.line,
                        format!(
                            "module '{current}' has no name '{segment}'{}",
                            if available.is_empty() {
                                String::new()
                            } else {
                                format!(" (it provides: {})", available.join(", "))
                            }
                        ),
                    ));
                }
            }
        }
        Err(err(
            expr.line,
            format!(
                "module '{current}' cannot be used as a value; \
                 use {current}.name"
            ),
        ))
    }
}

fn assigned_names(stmts: &[PyStmt]) -> HashSet<String> {
    let mut names = HashSet::new();
    fn walk(stmts: &[PyStmt], names: &mut HashSet<String>) {
        for stmt in stmts {
            match &stmt.kind {
                PyStmtKind::Assign { name, .. }
                | PyStmtKind::AugAssign { name, .. } => {
                    names.insert(name.clone());
                }
                PyStmtKind::AssignTuple { names: targets, .. } => {
                    for name in targets {
                        names.insert(name.clone());
                    }
                }
                PyStmtKind::If { branches, els } => {
                    for (_, body) in branches {
                        walk(body, names);
                    }
                    walk(els, names);
                }
                PyStmtKind::While { body, .. } => walk(body, names),
                PyStmtKind::For { var, body, .. } => {
                    names.insert(var.clone());
                    walk(body, names);
                }
                _ => {}
            }
        }
    }
    walk(stmts, &mut names);
    names
}

fn rewrite_module(
    modules: &[ModuleData],
    index: &HashMap<String, usize>,
    idx: usize,
) -> Result<Vec<PyStmt>, String> {
    let rewriter = Rewriter {
        modules,
        index,
        module_idx: idx,
    };
    let scope = RwScope {
        top_level: true,
        ..RwScope::default()
    };
    rewriter.rewrite_stmts(&modules[idx].stmts, &scope)
}

/// Names called anywhere in a statement list (plain `name(...)`
/// calls; method calls were desugared to plain calls already).
fn collect_call_names(stmts: &[PyStmt], out: &mut HashSet<String>) {
    fn in_expr(expr: &PyExpr, out: &mut HashSet<String>) {
        match &expr.kind {
            PyExprKind::Call { func, args, kwargs } => {
                if let PyExprKind::Name(name) = &func.kind {
                    out.insert(name.clone());
                }
                in_expr(func, out);
                for arg in args {
                    in_expr(arg, out);
                }
                for (_, value) in kwargs {
                    in_expr(value, out);
                }
            }
            PyExprKind::Bin(left, _, right)
            | PyExprKind::BoolOp(_, left, right)
            | PyExprKind::Compare(left, _, right) => {
                in_expr(left, out);
                in_expr(right, out);
            }
            PyExprKind::Neg(inner)
            | PyExprKind::Invert(inner)
            | PyExprKind::Not(inner) => in_expr(inner, out),
            PyExprKind::FString(parts) => {
                for part in parts {
                    if let FPart::Expr(inner, _) = part {
                        in_expr(inner, out);
                    }
                }
            }
            PyExprKind::Select { cond, then, els } => {
                in_expr(cond, out);
                in_expr(then, out);
                in_expr(els, out);
            }
            PyExprKind::Attr(obj, _) => in_expr(obj, out),
            PyExprKind::List(items) | PyExprKind::Tuple(items) => {
                for item in items {
                    in_expr(item, out);
                }
            }
            PyExprKind::Index(obj, index) => {
                in_expr(obj, out);
                in_expr(index, out);
            }
            _ => {}
        }
    }
    for stmt in stmts {
        match &stmt.kind {
            PyStmtKind::Assign { expr, .. }
            | PyStmtKind::AugAssign { expr, .. }
            | PyStmtKind::ExprStmt(expr) => in_expr(expr, out),
            PyStmtKind::AssignAttr { obj, expr, .. }
            | PyStmtKind::AugAssignAttr { obj, expr, .. } => {
                in_expr(obj, out);
                in_expr(expr, out);
            }
            PyStmtKind::AssignIndex { obj, index, expr }
            | PyStmtKind::AugAssignIndex { obj, index, expr, .. } => {
                in_expr(obj, out);
                in_expr(index, out);
                in_expr(expr, out);
            }
            PyStmtKind::AssignTuple { expr, .. } => in_expr(expr, out),
            PyStmtKind::If { branches, els } => {
                for (cond, body) in branches {
                    in_expr(cond, out);
                    collect_call_names(body, out);
                }
                collect_call_names(els, out);
            }
            PyStmtKind::While { cond, body } => {
                in_expr(cond, out);
                collect_call_names(body, out);
            }
            PyStmtKind::For { iter, body, .. } => {
                in_expr(iter, out);
                collect_call_names(body, out);
            }
            PyStmtKind::Return(Some(expr)) => in_expr(expr, out),
            _ => {}
        }
    }
}

/// Drop imported-module and generated class-method functions that
/// nothing calls, so unused library code costs no flash. The main
/// file's own functions are always kept, exactly as before.
fn prune_unreachable(stmts: Vec<PyStmt>) -> Vec<PyStmt> {
    let prunable = |name: &str| name.starts_with("__mod_") || name.starts_with("__cls_");
    let mut graph: HashMap<String, HashSet<String>> = HashMap::new();
    let mut roots: HashSet<String> = HashSet::new();
    for stmt in &stmts {
        match &stmt.kind {
            PyStmtKind::Def { name, body, .. } => {
                let mut calls = HashSet::new();
                collect_call_names(body, &mut calls);
                graph.insert(name.clone(), calls);
                if !prunable(name) {
                    roots.insert(name.clone());
                }
            }
            _ => collect_call_names(std::slice::from_ref(stmt), &mut roots),
        }
    }
    let mut reachable: HashSet<String> = HashSet::new();
    let mut work: Vec<String> = roots.into_iter().collect();
    while let Some(name) = work.pop() {
        if reachable.insert(name.clone()) {
            if let Some(calls) = graph.get(&name) {
                work.extend(calls.iter().cloned());
            }
        }
    }
    stmts
        .into_iter()
        .filter(|stmt| match &stmt.kind {
            PyStmtKind::Def { name, .. } => {
                !prunable(name) || reachable.contains(name)
            }
            _ => true,
        })
        .collect()
}


// ---------------------------------------------------------------------------
// Classes: static instances, desugared before translation.
//
// A class is a compile-time template. Each instance created at
// the top level (`led = Led(Pin("RB0", Pin.OUT))`) reserves its
// u8 fields as ordinary variables (`led__state`), a Pin/ADC/PWM/UART
// field becomes a named pin object (`led__pin`), and every method
// compiles to a plain function per instance
// (`__cls_Led__toggle__led`) with `self` resolved to that
// instance. Single inheritance (`class Led(Device):`) flattens
// the base's fields and methods into the subclass at compile
// time: an override wins, `self.other()` inside a base method
// dispatches to the subclass override for that instance, and
// `super().method()` / `super().__init__(...)` call the base
// version. No multiple inheritance, no dynamic attributes, no
// objects as parameters or return values: instances are static,
// like everything else on a 368-byte-RAM microcontroller.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
enum FieldKind {
    U8,
    /// `self.total = 1000` / `u16(0)` / `sensor.read_u16()`:
    /// a u16 field, two bank-0 bytes per instance.
    U16,
    Pin,
    Adc,
    Pwm,
    Uart,
    /// `self.pin = pin` in __init__: the kind is decided by the
    /// argument each instance passes (a Pin/ADC/PWM/UART constructor
    /// or object, or a plain u8 value).
    Param,
    /// `self.data = [1, 2, 3]` / `self.name = "hello"` in
    /// __init__: a fixed-size list/tuple/string field, one
    /// bank-0 byte per element/character.
    List { len: usize, kind: ArrayKind },
}

#[derive(Clone)]
struct MethodInfo {
    /// Internal name of the class that defines this method
    /// (the subclass for an override, the base for an inherited
    /// method). Generated function names and `super()` are
    /// resolved from it.
    owner: String,
    params: Vec<String>,
    param16: Vec<bool>,
    /// Default values per parameter (index 0 is self, never
    /// a default). Call sites bind arguments against these.
    defaults: Vec<Option<PyExpr>>,
    return16: bool,
    body: Vec<PyStmt>,
    line: usize,
    file: String,
}

/// A `@property` getter/setter pair. Either side may be
/// missing (read-only or write-only), and inheritance merges
/// per accessor: overriding only the getter keeps the base
/// setter, and a subclass may add a setter to an inherited
/// getter.
#[derive(Clone)]
struct PropertyInfo {
    getter: Option<MethodInfo>,
    setter: Option<MethodInfo>,
}

#[derive(Clone)]
struct FieldInfo {
    name: String,
    kind: FieldKind,
    /// For FieldKind::Param, the __init__ parameter it comes from.
    param: Option<String>,
    /// Internal name of the class whose __init__ parameter
    /// `param` is (the defining class; a subclass may feed it
    /// through `super().__init__(...)` under another name).
    param_owner: Option<String>,
    line: usize,
    file: String,
}

#[derive(Clone)]
struct ClassInfo {
    display: String,
    /// Internal name of the single base class, if any.
    base: Option<String>,
    line: usize,
    file: String,
    /// Methods defined in this class only, in source order.
    own_methods: Vec<(String, MethodInfo)>,
    /// Properties defined in this class only, in source order.
    own_properties: Vec<(String, PropertyInfo)>,
    /// Fields discovered in this class only, in source order.
    own_fields: Vec<FieldInfo>,
    /// Effective methods (inherited, with overrides winning),
    /// in deterministic order: base order first, an override
    /// keeps the base slot, new methods append in source order.
    methods: Vec<(String, MethodInfo)>,
    /// Effective properties (inherited, merged per accessor),
    /// in the same deterministic order as methods.
    properties: Vec<(String, PropertyInfo)>,
    /// Effective fields: base fields first (RAM order), then
    /// fields first seen in this class, in source order. Field
    /// discovery scans methods in source order, so field RAM
    /// addresses (and the generated .asm/.hex) are deterministic
    /// across runs.
    fields: Vec<FieldInfo>,
}

impl ClassInfo {
    fn field(&self, name: &str) -> Option<&FieldInfo> {
        self.fields.iter().find(|field| field.name == name)
    }

    fn method(&self, name: &str) -> Option<&MethodInfo> {
        self.methods
            .iter()
            .find(|(method_name, _)| method_name == name)
            .map(|(_, info)| info)
    }

    fn own_method(&self, name: &str) -> Option<&MethodInfo> {
        self.own_methods
            .iter()
            .find(|(method_name, _)| method_name == name)
            .map(|(_, info)| info)
    }

    fn property(&self, name: &str) -> Option<&PropertyInfo> {
        self.properties
            .iter()
            .find(|(prop_name, _)| prop_name == name)
            .map(|(_, info)| info)
    }
}

/// Display form of a base-class expression as written
/// (`Device`, `module.Device`, `machine.Pin`).
fn base_display(expr: &PyExpr) -> String {
    match &expr.kind {
        PyExprKind::Name(name) => name
            .rsplit("__")
            .next()
            .unwrap_or(name.as_str())
            .to_string(),
        PyExprKind::Attr(obj, attr) => format!("{}.{attr}", base_display(obj)),
        _ => "the base".to_string(),
    }
}

/// The built-in a base expression names, if any: `Pin` (also
/// through an alias, already rewritten to the built-in name) or
/// `machine.Pin`.
fn base_builtin(expr: &PyExpr) -> Option<String> {
    match &expr.kind {
        PyExprKind::Name(name)
            if matches!(name.as_str(), "Pin" | "ADC" | "PWM" | "UART") =>
        {
            Some(name.clone())
        }
        PyExprKind::Attr(obj, attr)
            if matches!(&obj.kind, PyExprKind::Name(name) if name == "machine")
                && matches!(attr.as_str(), "Pin" | "ADC" | "PWM" | "UART") =>
        {
            Some(attr.clone())
        }
        _ => None,
    }
}

#[derive(Clone)]
struct InstanceInfo {
    class_name: String,
    /// Canonical instance name (aliases point here).
    canonical: String,
    /// Resolved kind per field name.
    field_kinds: HashMap<String, FieldKind>,
}

/// Does this expression obviously produce a u16 value, without
/// a scope? A literal past 255, `u16(...)`, `sensor.read_u16()`,
/// or arithmetic over those. Used where widths must be decided
/// before translation (class fields, return inference); the
/// translator's own width check is the precise one.
fn expr_is_u16_shape(expr: &PyExpr) -> bool {
    if let Some(value) = const_eval(expr) {
        return value > 255;
    }
    match &expr.kind {
        PyExprKind::Call { func, .. } => match &func.kind {
            PyExprKind::Name(name) => name == "u16",
            PyExprKind::Attr(_, method) => method == "read_u16",
            _ => false,
        },
        PyExprKind::Bin(left, op, right) => {
            expr_is_u16_shape(left)
                || (!matches!(op, PyBinOp::Shl | PyBinOp::Shr | PyBinOp::Pow)
                    && expr_is_u16_shape(right))
        }
        PyExprKind::Neg(inner) | PyExprKind::Invert(inner) => {
            expr_is_u16_shape(inner)
        }
        _ => false,
    }
}

fn constructor_kind(expr: &PyExpr) -> Option<FieldKind> {
    let PyExprKind::Call { func, .. } = &expr.kind else {
        return None;
    };
    match &func.kind {
        PyExprKind::Name(name) => match name.as_str() {
            "Pin" => Some(FieldKind::Pin),
            "ADC" => Some(FieldKind::Adc),
            "PWM" => Some(FieldKind::Pwm),
            "UART" => Some(FieldKind::Uart),
            _ => None,
        },
        PyExprKind::Attr(obj, attr)
            if matches!(&obj.kind, PyExprKind::Name(name) if name == "machine") =>
        {
            match attr.as_str() {
                "Pin" => Some(FieldKind::Pin),
                "ADC" => Some(FieldKind::Adc),
                "PWM" => Some(FieldKind::Pwm),
                "UART" => Some(FieldKind::Uart),
                _ => None,
            }
        }
        _ => None,
    }
}

fn collect_classes(
    stmts: Vec<PyStmt>,
) -> Result<(HashMap<String, ClassInfo>, Vec<PyStmt>), String> {
    let mut classes: HashMap<String, ClassInfo> = HashMap::new();
    // Base expressions as rewritten, resolved after every class
    // is collected (a base may be defined later in the file or
    // arrive from a library merged after main).
    let mut bases: HashMap<String, Option<PyExpr>> = HashMap::new();
    let mut indexed_map: HashMap<String, Vec<(String, usize, String)>> =
        HashMap::new();
    let mut order: Vec<String> = Vec::new();
    let mut rest: Vec<PyStmt> = Vec::new();
    for stmt in stmts {
        let PyStmtKind::Class { name, base, body } = &stmt.kind else {
            rest.push(stmt);
            continue;
        };
        set_current_file(&stmt.file);
        let display = name
            .rsplit("__")
            .next()
            .unwrap_or(name.as_str())
            .to_string();
        let mut methods: Vec<(String, MethodInfo)> = Vec::new();
        let mut properties: Vec<(String, PropertyInfo)> = Vec::new();
        for item in body {
            match &item.kind {
                PyStmtKind::Def {
                    name: method,
                    params,
                    param16,
                    defaults,
                    return16,
                    decorators,
                    body,
                } => {
                    set_current_file(&item.file);
                    if params.is_empty() {
                        return Err(err(
                            item.line,
                            format!(
                                "method '{method}' of class {display} needs \
                                 'self' as its first parameter: \
                                 def {method}(self, ...):"
                            ),
                        ));
                    }
                    let info = MethodInfo {
                        owner: name.clone(),
                        params: params.clone(),
                        param16: param16.clone(),
                        defaults: defaults.clone(),
                        return16: *return16,
                        body: body.clone(),
                        line: item.line,
                        file: item.file.clone(),
                    };
                    if decorators.is_empty() {
                        if methods.iter().any(|(name, _)| name == method) {
                            return Err(err(
                                item.line,
                                format!(
                                    "method '{method}' is defined twice in \
                                     class {display}"
                                ),
                            ));
                        }
                        if properties.iter().any(|(name, _)| name == method) {
                            return Err(err(
                                item.line,
                                format!(
                                    "'{method}' is already a property of \
                                     class {display}; it cannot also be \
                                     a method"
                                ),
                            ));
                        }
                        methods.push((method.clone(), info));
                        continue;
                    }
                    if decorators.len() > 1 {
                        return Err(err(
                            item.line,
                            format!(
                                "method '{method}' of class {display} has \
                                 several decorators; only one of \
                                 @property / @{method}.setter goes on \
                                 a def"
                            ),
                        ));
                    }
                    if method == "__init__" {
                        return Err(err(
                            item.line,
                            "__init__ cannot be a property",
                        ));
                    }
                    if methods.iter().any(|(name, _)| name == method) {
                        return Err(err(
                            item.line,
                            format!(
                                "'{method}' is already a method of \
                                 class {display}; it cannot also be \
                                 a property"
                            ),
                        ));
                    }
                    let slot = match properties
                        .iter_mut()
                        .find(|(name, _)| name == method)
                    {
                        Some((_, slot)) => slot,
                        None => {
                            properties.push((
                                method.clone(),
                                PropertyInfo { getter: None, setter: None },
                            ));
                            &mut properties.last_mut().unwrap().1
                        }
                    };
                    match &decorators[0] {
                        Decorator::Property => {
                            if params.len() != 1 {
                                return Err(err(
                                    item.line,
                                    format!(
                                        "the getter of property \
                                         '{method}' in class {display} \
                                         takes only self: \
                                         def {method}(self):"
                                    ),
                                ));
                            }
                            if slot.getter.is_some() {
                                return Err(err(
                                    item.line,
                                    format!(
                                        "property '{method}' of class \
                                         {display} already has a getter"
                                    ),
                                ));
                            }
                            slot.getter = Some(info);
                        }
                        Decorator::Setter(prop) => {
                            if prop != method {
                                return Err(err(
                                    item.line,
                                    format!(
                                        "@{prop}.setter must decorate a \
                                         def named '{prop}', not \
                                         '{method}'"
                                    ),
                                ));
                            }
                            if params.len() != 2 {
                                return Err(err(
                                    item.line,
                                    format!(
                                        "the setter of property \
                                         '{method}' in class {display} \
                                         takes self and the new value: \
                                         def {method}(self, value):"
                                    ),
                                ));
                            }
                            if defaults.get(1).is_some_and(|d| d.is_some()) {
                                return Err(err(
                                    item.line,
                                    format!(
                                        "the setter of property \
                                         '{method}' cannot have a \
                                         default value; assignment \
                                         always passes one"
                                    ),
                                ));
                            }
                            if slot.setter.is_some() {
                                return Err(err(
                                    item.line,
                                    format!(
                                        "property '{method}' of class \
                                         {display} already has a setter"
                                    ),
                                ));
                            }
                            slot.setter = Some(info);
                        }
                    }
                }
                PyStmtKind::Pass => {}
                PyStmtKind::Assign { name: attr, .. } => {
                    return Err(err(
                        item.line,
                        format!(
                            "class attributes are not supported \
                             ('{attr}' in class {display}); set fields \
                             in __init__: self.{attr} = ..."
                        ),
                    ));
                }
                PyStmtKind::Class { name: inner, .. } => {
                    return Err(err(
                        item.line,
                        format!(
                            "nested classes are not supported ('{inner}' \
                             inside {display}); define it at the top level"
                        ),
                    ));
                }
                _ => {
                    return Err(err(
                        item.line,
                        format!(
                            "only def methods can go inside class \
                             {display}"
                        ),
                    ));
                }
            }
        }
        // Discover fields from self.x assignments in any method.
        let mut fields: Vec<FieldInfo> = Vec::new();
        let mut field_index: HashMap<String, usize> = HashMap::new();
        // Indexed fields are checked after every method was
        // scanned: the method that creates a list field in
        // __init__ may be visited after a method that indexes it.
        let mut indexed_fields: Vec<(String, usize, String)> = Vec::new();
        // Scan methods and property accessors alike: a setter
        // storing self._percent creates the backing field.
        // Assigning self.percent itself is a setter call, not a
        // field, so own property names are skipped below.
        let property_names: Vec<String> =
            properties.iter().map(|(name, _)| name.clone()).collect();
        let mut scannable: Vec<(&String, &MethodInfo)> =
            methods.iter().map(|(name, info)| (name, info)).collect();
        for (prop_name, prop) in &properties {
            if let Some(getter) = &prop.getter {
                scannable.push((prop_name, getter));
            }
            if let Some(setter) = &prop.setter {
                scannable.push((prop_name, setter));
            }
        }
        for (method_name, method) in scannable {
            let self_name = &method.params[0];
            fn scan(
                stmts: &[PyStmt],
                self_name: &str,
                method_name: &str,
                method: &MethodInfo,
                display: &str,
                property_names: &[String],
                fields: &mut Vec<FieldInfo>,
                field_index: &mut HashMap<String, usize>,
                indexed_fields: &mut Vec<(String, usize, String)>,
            ) -> Result<(), String> {
                for stmt in stmts {
                    set_current_file(&stmt.file);
                    match &stmt.kind {
                        PyStmtKind::AssignAttr { obj, attr, expr } => {
                            if matches!(&obj.kind, PyExprKind::Name(name) if name == self_name)
                                && !property_names.contains(attr)
                            {
                                let (kind, param) = if let PyExprKind::List(items)
                                | PyExprKind::Tuple(items) = &expr.kind
                                {
                                    if items.is_empty() {
                                        return Err(err(
                                            stmt.line,
                                            format!(
                                                "field 'self.{attr}' of class \
                                                 {display} cannot be an empty \
                                                 list/tuple: the size is fixed \
                                                 at compile time, write the \
                                                 elements out"
                                            ),
                                        ));
                                    }
                                    (
                                        FieldKind::List {
                                            len: items.len(),
                                            kind: if matches!(
                                                expr.kind,
                                                PyExprKind::Tuple(_)
                                            ) {
                                                ArrayKind::Tuple
                                            } else {
                                                ArrayKind::List
                                            },
                                        },
                                        None,
                                    )
                                } else if let Some(bytes) = const_string(expr) {
                                    // self.name = "hello" (or a
                                    // literal concatenation): a
                                    // fixed-size string field.
                                    (
                                        FieldKind::List {
                                            len: bytes.len(),
                                            kind: ArrayKind::Str,
                                        },
                                        None,
                                    )
                                } else if let Some(kind) =
                                    constructor_kind(expr)
                                {
                                    if method_name != "__init__" {
                                        return Err(err(
                                            stmt.line,
                                            format!(
                                                "field 'self.{attr}' of class \
                                                 {display} is a Pin/ADC/PWM/UART; \
                                                 create it in __init__, not \
                                                 in {method_name}"
                                            ),
                                        ));
                                    }
                                    (kind, None)
                                } else if expr_is_u16_shape(expr) {
                                    // self.total = 1000 / u16(0) /
                                    // sensor.read_u16(): a u16 field.
                                    (FieldKind::U16, None)
                                } else if method_name == "__init__"
                                    && matches!(&expr.kind, PyExprKind::Name(name)
                                        if method.params[1..].contains(name))
                                {
                                    let PyExprKind::Name(param) = &expr.kind else {
                                        unreachable!()
                                    };
                                    // An annotated u16 parameter
                                    // makes a u16 field directly.
                                    let param_index = method
                                        .params
                                        .iter()
                                        .position(|p| p == param)
                                        .unwrap_or(0);
                                    if method
                                        .param16
                                        .get(param_index)
                                        .copied()
                                        .unwrap_or(false)
                                    {
                                        (FieldKind::U16, Some(param.clone()))
                                    } else {
                                        (FieldKind::Param, Some(param.clone()))
                                    }
                                } else {
                                    (FieldKind::U8, None)
                                };
                                match field_index.get(attr) {
                                    Some(&idx) => {
                                        let existing = &fields[idx];
                                        let compatible = existing.kind == kind
                                            || (existing.kind == FieldKind::Param
                                                && matches!(
                                                    kind,
                                                    FieldKind::U8 | FieldKind::U16
                                                ))
                                            || (matches!(
                                                existing.kind,
                                                FieldKind::U8 | FieldKind::U16
                                            ) && kind == FieldKind::Param)
                                            // A u16 assignment upgrades
                                            // a u8 field (and the
                                            // reverse is promotion).
                                            || (existing.kind == FieldKind::U8
                                                && kind == FieldKind::U16)
                                            || (existing.kind == FieldKind::U16
                                                && kind == FieldKind::U8);
                                        if !compatible {
                                            return Err(err(
                                                stmt.line,
                                                format!(
                                                    "field 'self.{attr}' of class \
                                                     {display} is assigned \
                                                     incompatible kinds of value"
                                                ),
                                            ));
                                        }
                                        if existing.kind == FieldKind::U8
                                            && kind == FieldKind::Param
                                        {
                                            fields[idx].kind = FieldKind::Param;
                                            fields[idx].param = param.clone();
                                        }
                                        if kind == FieldKind::U16
                                            && matches!(
                                                fields[idx].kind,
                                                FieldKind::U8 | FieldKind::Param
                                            )
                                        {
                                            fields[idx].kind = FieldKind::U16;
                                            if param.is_some() {
                                                fields[idx].param = param;
                                            }
                                        }
                                    }
                                    None => {
                                        field_index.insert(attr.clone(), fields.len());
                                        fields.push(FieldInfo {
                                            name: attr.clone(),
                                            kind,
                                            param,
                                            param_owner: None,
                                            line: stmt.line,
                                            file: stmt.file.clone(),
                                        });
                                    }
                                }
                            }
                        }
                        PyStmtKind::AugAssignAttr { obj, attr, expr, .. } => {
                            if matches!(&obj.kind, PyExprKind::Name(name) if name == self_name)
                                && !property_names.contains(attr)
                                && !field_index.contains_key(attr)
                            {
                                field_index.insert(attr.clone(), fields.len());
                                fields.push(FieldInfo {
                                    name: attr.clone(),
                                    kind: if expr_is_u16_shape(expr) {
                                        FieldKind::U16
                                    } else {
                                        FieldKind::U8
                                    },
                                    param: None,
                                    param_owner: None,
                                    line: stmt.line,
                                    file: stmt.file.clone(),
                                });
                            }
                        }
                        PyStmtKind::AssignIndex { obj, .. }
                        | PyStmtKind::AugAssignIndex { obj, .. } => {
                            if let PyExprKind::Attr(inner, attr) = &obj.kind {
                                if matches!(&inner.kind, PyExprKind::Name(name) if name == self_name) {
                                    indexed_fields.push((attr.clone(), stmt.line, stmt.file.clone()));
                                }
                            }
                        }
                        PyStmtKind::If { branches, els } => {
                            for (_, body) in branches {
                                scan(body, self_name, method_name, method, display, property_names, fields, field_index, indexed_fields)?;
                            }
                            scan(els, self_name, method_name, method, display, property_names, fields, field_index, indexed_fields)?;
                        }
                        PyStmtKind::While { body, .. }
                        | PyStmtKind::For { body, .. } => {
                            scan(body, self_name, method_name, method, display, property_names, fields, field_index, indexed_fields)?;
                        }
                        _ => {}
                    }
                }
                Ok(())
            }
            scan(
                &method.body,
                self_name,
                method_name,
                method,
                &display,
                &property_names,
                &mut fields,
                &mut field_index,
                &mut indexed_fields,
            )?;
        }
        // Indexed fields are validated after inheritance is
        // resolved: a subclass may index a list field created
        // by its base.
        if classes.contains_key(name) {
            return Err(err(
                stmt.line,
                format!("class {display} is already defined"),
            ));
        }
        for field in &mut fields {
            if field.param.is_some() {
                field.param_owner = Some(name.clone());
            }
        }
        // A setter whose getter returns u16, or that stores
        // its value into a u16 field, takes a u16 value (so
        // obj.prop += 1 feeds the getter result back in).
        for (_, prop) in &mut properties {
            let getter16 = prop
                .getter
                .as_ref()
                .is_some_and(|getter| getter.return16);
            if let Some(setter) = &mut prop.setter {
                let value_name = setter.params.get(1).cloned();
                let stores_u16 = value_name.is_some_and(|value_name| {
                    fn scan(
                        stmts: &[PyStmt],
                        self_name: &str,
                        value_name: &str,
                        fields: &[FieldInfo],
                    ) -> bool {
                        stmts.iter().any(|stmt| match &stmt.kind {
                            PyStmtKind::AssignAttr { obj, attr, expr } => {
                                matches!(&obj.kind, PyExprKind::Name(n) if n == self_name)
                                    && matches!(&expr.kind, PyExprKind::Name(n) if n == &value_name)
                                    && fields.iter().any(|field| {
                                        &field.name == attr
                                            && field.kind == FieldKind::U16
                                    })
                            }
                            PyStmtKind::If { branches, els } => {
                                branches.iter().any(|(_, body)| {
                                    scan(body, self_name, value_name, fields)
                                }) || scan(els, self_name, value_name, fields)
                            }
                            PyStmtKind::While { body, .. }
                            | PyStmtKind::For { body, .. } => {
                                scan(body, self_name, value_name, fields)
                            }
                            _ => false,
                        })
                    }
                    scan(
                        &setter.body,
                        &setter.params[0].clone(),
                        &value_name,
                        &fields,
                    )
                });
                if (getter16 || stores_u16) && setter.param16.len() > 1 {
                    setter.param16[1] = true;
                }
            }
        }
        bases.insert(name.clone(), base.clone());
        indexed_map.insert(name.clone(), indexed_fields);
        order.push(name.clone());
        classes.insert(
            name.clone(),
            ClassInfo {
                display,
                base: None,
                line: stmt.line,
                file: stmt.file.clone(),
                own_methods: methods.clone(),
                own_properties: properties.clone(),
                own_fields: fields.clone(),
                methods,
                properties,
                fields,
            },
        );
    }
    // Resolve single inheritance: validate bases, reject
    // cycles, and flatten base fields/methods into each
    // subclass (overrides win).
    fn resolve_class(
        name: &str,
        classes: &mut HashMap<String, ClassInfo>,
        bases: &HashMap<String, Option<PyExpr>>,
        stack: &mut Vec<String>,
        resolved: &mut HashSet<String>,
    ) -> Result<(), String> {
        if resolved.contains(name) {
            return Ok(());
        }
        if let Some(start) = stack.iter().position(|item| item == name) {
            let mut chain: Vec<String> = stack[start..]
                .iter()
                .map(|item| classes[item].display.clone())
                .collect();
            chain.push(classes[name].display.clone());
            set_current_file(&classes[name].file);
            return Err(err(
                classes[name].line,
                format!("inheritance cycle: {}", chain.join(" -> ")),
            ));
        }
        let Some(base_expr) = bases.get(name).cloned().flatten() else {
            resolved.insert(name.to_string());
            return Ok(());
        };
        let (display, line, file) = {
            let class = &classes[name];
            (class.display.clone(), class.line, class.file.clone())
        };
        set_current_file(&file);
        if let Some(builtin) = base_builtin(&base_expr) {
            return Err(err(
                line,
                format!(
                    "class {display} cannot inherit from the \
                     built-in {builtin}; inherit from a class you \
                     define and hold the {builtin} in a field: \
                     self.pin = pin"
                ),
            ));
        }
        let base_name = match &base_expr.kind {
            PyExprKind::Name(base_name) if classes.contains_key(base_name) => {
                base_name.clone()
            }
            _ => {
                let mut available: Vec<String> = classes
                    .values()
                    .map(|class| class.display.clone())
                    .collect();
                available.sort();
                available.dedup();
                return Err(err(
                    line,
                    format!(
                        "inheritance: unknown base class '{}' for \
                         class {display}{}; define it or import it \
                         first (from module import Base)",
                        base_display(&base_expr),
                        if available.is_empty() {
                            String::new()
                        } else {
                            format!(" (classes here: {})", available.join(", "))
                        }
                    ),
                ));
            }
        };
        stack.push(name.to_string());
        let result = resolve_class(&base_name, classes, bases, stack, resolved);
        stack.pop();
        result?;
        let base_class = classes[&base_name].clone();
        let own_methods = classes[name].own_methods.clone();
        let own_properties = classes[name].own_properties.clone();
        let own_fields = classes[name].own_fields.clone();
        // A name is a field, a method or a property, never two
        // of them across the hierarchy.
        for (method_name, method) in &own_methods {
            if base_class.property(method_name).is_some() {
                set_current_file(&method.file);
                return Err(err(
                    method.line,
                    format!(
                        "'{method_name}' is a property inherited \
                         from {}; class {display} cannot also \
                         define it as a method",
                        base_class.display
                    ),
                ));
            }
        }
        for (prop_name, prop) in &own_properties {
            if base_class.method(prop_name).is_some() {
                let line = prop
                    .getter
                    .as_ref()
                    .or(prop.setter.as_ref())
                    .map(|info| info.line)
                    .unwrap_or(line);
                return Err(err(
                    line,
                    format!(
                        "'{prop_name}' is a method inherited from \
                         {}; class {display} cannot also define \
                         it as a property",
                        base_class.display
                    ),
                ));
            }
            if base_class.field(prop_name).is_some() {
                let line = prop
                    .getter
                    .as_ref()
                    .or(prop.setter.as_ref())
                    .map(|info| info.line)
                    .unwrap_or(line);
                return Err(err(
                    line,
                    format!(
                        "'{prop_name}' is a field inherited from \
                         {}; a property cannot shadow it: rename \
                         the property or the field (self._{prop_name})",
                        base_class.display
                    ),
                ));
            }
        }
        // Methods: base order, override keeps the base slot,
        // new methods append in source order.
        let mut methods = base_class.methods.clone();
        for (method_name, method) in own_methods {
            if let Some(slot) = methods
                .iter_mut()
                .find(|(existing, _)| existing == &method_name)
            {
                slot.1 = method;
            } else {
                methods.push((method_name, method));
            }
        }
        // Properties merge per accessor, in the same order:
        // overriding only the getter keeps the base setter,
        // and a subclass may add a setter to an inherited
        // getter with a plain @name.setter.
        let mut properties = base_class.properties.clone();
        for (prop_name, prop) in own_properties {
            if let Some(slot) = properties
                .iter_mut()
                .find(|(existing, _)| existing == &prop_name)
            {
                if prop.getter.is_some() {
                    slot.1.getter = prop.getter;
                }
                if prop.setter.is_some() {
                    slot.1.setter = prop.setter;
                }
            } else {
                properties.push((prop_name, prop));
            }
        }
        // Fields: base fields first, then new fields from this
        // class. Assigning an inherited field in a subclass
        // method reconciles with the base field instead of
        // creating a second slot. Assigning an inherited
        // property (self.percent = x in a subclass __init__)
        // is a setter call, not a field, so it drops out here.
        let mut fields = base_class.fields.clone();
        for own in own_fields {
            if base_class.property(&own.name).is_some()
                || properties.iter().any(|(prop, _)| prop == &own.name)
                    && base_class.field(&own.name).is_none()
            {
                continue;
            }
            if let Some(existing) =
                fields.iter_mut().find(|field| field.name == own.name)
            {
                let compatible = existing.kind == own.kind
                    || (existing.kind == FieldKind::Param
                        && matches!(own.kind, FieldKind::U8 | FieldKind::U16))
                    || (matches!(existing.kind, FieldKind::U8 | FieldKind::U16)
                        && own.kind == FieldKind::Param)
                    || (existing.kind == FieldKind::U8
                        && own.kind == FieldKind::U16)
                    || (existing.kind == FieldKind::U16
                        && own.kind == FieldKind::U8);
                if !compatible {
                    set_current_file(&own.file);
                    return Err(err(
                        own.line,
                        format!(
                            "field 'self.{}' of class {display} is \
                             assigned an incompatible kind of value \
                             for the field inherited from {}",
                            own.name, base_class.display
                        ),
                    ));
                }
                if own.kind == FieldKind::U16
                    && matches!(existing.kind, FieldKind::U8 | FieldKind::Param)
                {
                    existing.kind = FieldKind::U16;
                } else if existing.kind == FieldKind::U8
                    && own.kind == FieldKind::Param
                {
                    existing.kind = FieldKind::Param;
                }
                // A subclass __init__ that stores the field from
                // its own parameter feeds it directly; otherwise
                // the base parameter (fed via super().__init__)
                // stays the source.
                if own.param.is_some() {
                    existing.param = own.param.clone();
                    existing.param_owner = own.param_owner.clone();
                }
            } else {
                fields.push(own);
            }
        }
        let class = classes.get_mut(name).unwrap();
        class.base = Some(base_name);
        class.methods = methods;
        class.properties = properties;
        class.fields = fields;
        resolved.insert(name.to_string());
        Ok(())
    }
    let mut resolved: HashSet<String> = HashSet::new();
    for name in &order {
        resolve_class(
            name,
            &mut classes,
            &bases,
            &mut Vec::new(),
            &mut resolved,
        )?;
    }
    for name in &order {
        let class = &classes[name];
        if let Some(indexed) = indexed_map.get(name) {
            for (attr, line, file) in indexed {
                if class.field(attr).is_none() {
                    set_current_file(file);
                    return Err(err(
                        *line,
                        format!(
                            "field 'self.{attr}' of class {} is \
                             indexed but never created; create it in \
                             __init__ with a fixed-size list: \
                             self.{attr} = [0, 0, 0]",
                            class.display
                        ),
                    ));
                }
            }
        }
    }
    Ok((classes, rest))
}

/// Every `super().__init__(...)` call in a method body, with
/// its argument expressions, in source order.
fn find_super_init_calls(stmts: &[PyStmt]) -> Vec<Vec<PyExpr>> {
    fn in_expr(expr: &PyExpr, out: &mut Vec<Vec<PyExpr>>) {
        match &expr.kind {
            PyExprKind::Call { func, args, kwargs } => {
                let is_super_init = matches!(
                    &func.kind,
                    PyExprKind::Attr(obj, method)
                        if method == "__init__"
                            && matches!(
                                &obj.kind,
                                PyExprKind::Call { func: inner, args: inner_args, .. }
                                    if inner_args.is_empty()
                                        && matches!(
                                            &inner.kind,
                                            PyExprKind::Name(name)
                                                if name == "super"
                                        )
                            )
                );
                if is_super_init {
                    out.push(args.clone());
                }
                in_expr(func, out);
                for arg in args {
                    in_expr(arg, out);
                }
                for (_, value) in kwargs {
                    in_expr(value, out);
                }
            }
            PyExprKind::Bin(left, _, right)
            | PyExprKind::BoolOp(_, left, right)
            | PyExprKind::Compare(left, _, right) => {
                in_expr(left, out);
                in_expr(right, out);
            }
            PyExprKind::Neg(inner)
            | PyExprKind::Invert(inner)
            | PyExprKind::Not(inner) => in_expr(inner, out),
            PyExprKind::Attr(obj, _) => in_expr(obj, out),
            PyExprKind::List(items) | PyExprKind::Tuple(items) => {
                for item in items {
                    in_expr(item, out);
                }
            }
            PyExprKind::Index(obj, index) => {
                in_expr(obj, out);
                in_expr(index, out);
            }
            _ => {}
        }
    }
    fn in_stmts(stmts: &[PyStmt], out: &mut Vec<Vec<PyExpr>>) {
        for stmt in stmts {
            match &stmt.kind {
                PyStmtKind::Assign { expr, .. }
                | PyStmtKind::AugAssign { expr, .. }
                | PyStmtKind::ExprStmt(expr) => in_expr(expr, out),
                PyStmtKind::AssignAttr { obj, expr, .. }
                | PyStmtKind::AugAssignAttr { obj, expr, .. } => {
                    in_expr(obj, out);
                    in_expr(expr, out);
                }
                PyStmtKind::AssignIndex { obj, index, expr }
                | PyStmtKind::AugAssignIndex { obj, index, expr, .. } => {
                    in_expr(obj, out);
                    in_expr(index, out);
                    in_expr(expr, out);
                }
                PyStmtKind::AssignTuple { expr, .. } => in_expr(expr, out),
                PyStmtKind::If { branches, els } => {
                    for (cond, body) in branches {
                        in_expr(cond, out);
                        in_stmts(body, out);
                    }
                    in_stmts(els, out);
                }
                PyStmtKind::While { cond, body } => {
                    in_expr(cond, out);
                    in_stmts(body, out);
                }
                PyStmtKind::For { iter, body, .. } => {
                    in_expr(iter, out);
                    in_stmts(body, out);
                }
                PyStmtKind::Return(Some(expr)) => in_expr(expr, out),
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    in_stmts(stmts, &mut out);
    out
}

/// The effective `__init__` of a class and the class that
/// defines it (itself, or the nearest ancestor that does).
fn effective_init(
    classes: &HashMap<String, ClassInfo>,
    class_name: &str,
) -> Option<(String, MethodInfo)> {
    let init = classes.get(class_name)?.method("__init__")?;
    Some((init.owner.clone(), init.clone()))
}

/// Fields of an instance fed by one `__init__` parameter:
/// directly (`self.pin = pin` in the defining class) or passed
/// through `super().__init__(...)` under any name, recursively.
/// This is how a hardware/string argument passed to a subclass
/// constructor reaches the base field that stores it.
fn mapped_init_fields(
    classes: &HashMap<String, ClassInfo>,
    instance_class: &str,
    init_owner: &str,
    param: &str,
) -> Vec<FieldInfo> {
    let mut out: Vec<FieldInfo> = Vec::new();
    if let Some(class) = classes.get(instance_class) {
        for field in &class.fields {
            if field.param.as_deref() == Some(param)
                && field.param_owner.as_deref() == Some(init_owner)
            {
                out.push(field.clone());
            }
        }
    }
    // Through super().__init__(param) in the defining class.
    if let Some(owner_class) = classes.get(init_owner) {
        if let (Some(base), Some(init)) =
            (&owner_class.base, owner_class.own_method("__init__"))
        {
            if let Some((base_owner, base_init)) = effective_init(classes, base) {
                for args in find_super_init_calls(&init.body) {
                    for (index, arg) in args.iter().enumerate() {
                        if matches!(&arg.kind, PyExprKind::Name(name) if name == param)
                        {
                            if let Some(base_param) =
                                base_init.params.get(index + 1)
                            {
                                for field in mapped_init_fields(
                                    classes,
                                    instance_class,
                                    &base_owner,
                                    base_param,
                                ) {
                                    if !out.iter().any(|f| f.name == field.name)
                                    {
                                        out.push(field);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    out
}

/// Is `class_name` the same class as `ancestor` or a subclass
/// of it? (For `isinstance`, decided at compile time.)
fn class_is_a(
    classes: &HashMap<String, ClassInfo>,
    class_name: &str,
    ancestor: &str,
) -> bool {
    let mut current = Some(class_name.to_string());
    while let Some(name) = current {
        if name == ancestor {
            return true;
        }
        current = classes.get(&name).and_then(|class| class.base.clone());
    }
    false
}

struct Desugar {
    classes: HashMap<String, ClassInfo>,
    instances: HashMap<String, InstanceInfo>,
    generated: Vec<PyStmt>,
    /// Generated function name -> identity that claimed it,
    /// so a property getter never collides with a method
    /// that happens to share its generated name.
    generated_names: HashMap<String, String>,
    /// Names of pin/ADC/PWM/UART objects created at the top level, to
    /// tell `Led(led_existente)` from `Led(5)`.
    hardware_objects: HashMap<String, FieldKind>,
}

#[derive(Clone, Default)]
struct DsScope {
    params: HashSet<String>,
    /// Instance that `self` refers to, inside a generated method.
    self_instance: Option<String>,
    self_name: Option<String>,
    /// Class that defines the method being desugared, so
    /// `super()` resolves against its base.
    self_class: Option<String>,
    top_level: bool,
}

impl Desugar {
    fn class_of(&self, instance: &str) -> &ClassInfo {
        let info = &self.instances[instance];
        &self.classes[&info.class_name]
    }

    fn field_kind(&self, instance: &str, field: &str) -> Option<FieldKind> {
        self.instances[instance]
            .field_kinds
            .get(field)
            .copied()
    }

    fn method_function_name(class: &str, method: &str, instance: &str) -> String {
        let sanitize = |text: &str| {
            text.chars()
                .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' })
                .collect::<String>()
        };
        format!(
            "__cls_{}__{}__{}",
            sanitize(class),
            sanitize(method),
            sanitize(instance)
        )
    }

    /// Is this `__init__` parameter consumed at the
    /// instantiation site (it became a hardware or string
    /// field, directly or through `super().__init__(...)`), so
    /// the generated function does not take it?
    fn init_param_consumed(
        &self,
        instance_class: &str,
        init_owner: &str,
        param: &str,
        instance_info: &InstanceInfo,
    ) -> bool {
        mapped_init_fields(&self.classes, instance_class, init_owner, param)
            .iter()
            .any(|field| {
                matches!(
                    instance_info.field_kinds.get(&field.name),
                    Some(
                        FieldKind::Pin
                            | FieldKind::Adc
                            | FieldKind::Pwm
                            | FieldKind::Uart
                            | FieldKind::List {
                                kind: ArrayKind::Str,
                                ..
                            }
                    )
                )
            })
    }

    /// Does this `__init__` parameter feed a u16 field for this
    /// instance (directly or through `super().__init__(...)`)?
    fn init_param_u16(
        &self,
        instance_class: &str,
        init_owner: &str,
        param: &str,
        instance_info: &InstanceInfo,
    ) -> bool {
        mapped_init_fields(&self.classes, instance_class, init_owner, param)
            .iter()
            .any(|field| {
                matches!(
                    instance_info.field_kinds.get(&field.name),
                    Some(FieldKind::U16)
                )
            })
    }

    /// Generate (once) the plain function behind
    /// `instance.method(...)` and return its name. Dispatch is
    /// static per instance: the effective method of the
    /// instance's class wins, so a base method calling
    /// `self.other()` reaches the subclass override.
    fn ensure_method(
        &mut self,
        instance: &str,
        method: &str,
        line: usize,
        file: &str,
    ) -> Result<String, String> {
        let class_name = self.instances[instance].class_name.clone();
        self.ensure_method_from(instance, &class_name, method, line, file)
    }

    /// Like `ensure_method`, but resolving the method starting
    /// at `start_class` instead of the instance's class: this
    /// is `super().method(...)`, which must reach the base
    /// version even when the subclass overrides it. The
    /// generated function is named after the defining class,
    /// so the base and override versions coexist per instance.
    fn ensure_method_from(
        &mut self,
        instance: &str,
        start_class: &str,
        method: &str,
        line: usize,
        file: &str,
    ) -> Result<String, String> {
        let class = &self.classes[start_class];
        let Some(method_info) = class.method(method).cloned() else {
            set_current_file(file);
            let mut available: Vec<&String> =
                class.methods.iter().map(|(name, _)| name).collect();
            available.sort();
            let property_hint = if class.property(method).is_some() {
                format!(
                    "; '{method}' is a property: read it without \
                     parentheses (obj.{method})"
                )
            } else {
                String::new()
            };
            return Err(err(
                line,
                format!(
                    "class {} has no method '{method}'{}{property_hint}",
                    class.display,
                    if available.is_empty() {
                        String::new()
                    } else {
                        format!(
                            " (it provides: {})",
                            available
                                .iter()
                                .map(|name| name.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    }
                ),
            ));
        };
        self.ensure_generated(instance, method, &method_info)
    }

    /// The generated function behind a property access:
    /// `obj.percent` calls the getter, `obj.percent = x` the
    /// setter, resolved from `start_class` (the instance's
    /// class, or the base for `super().percent`).
    fn ensure_property_from(
        &mut self,
        instance: &str,
        start_class: &str,
        prop: &str,
        setter: bool,
        line: usize,
        file: &str,
    ) -> Result<String, String> {
        let class = &self.classes[start_class];
        let display = class.display.clone();
        let Some(info) = class.property(prop).cloned() else {
            set_current_file(file);
            return Err(err(
                line,
                format!("class {display} has no property '{prop}'"),
            ));
        };
        let accessor = if setter { &info.setter } else { &info.getter };
        let Some(method_info) = accessor.clone() else {
            set_current_file(file);
            return Err(err(
                line,
                if setter {
                    format!(
                        "property '{prop}' of class {display} is \
                         read-only: it has a getter but no \
                         @{prop}.setter"
                    )
                } else {
                    format!(
                        "property '{prop}' of class {display} is \
                         write-only: it has a setter but no \
                         @property getter"
                    )
                },
            ));
        };
        let segment = format!(
            "{prop}__{}",
            if setter { "set" } else { "get" }
        );
        self.ensure_generated(instance, &segment, &method_info)
    }

    /// Generate (once) the plain function behind one method or
    /// property accessor of one instance, and return its name.
    /// `segment` is the method name, or `name__get`/`name__set`
    /// for a property accessor.
    fn ensure_generated(
        &mut self,
        instance: &str,
        segment: &str,
        method_info: &MethodInfo,
    ) -> Result<String, String> {
        let canonical = self.instances[instance].canonical.clone();
        let instance_class = self.instances[instance].class_name.clone();
        let owner = method_info.owner.clone();
        let method = segment;
        let identity = format!("{owner}/{segment}/{canonical}");
        let base_name =
            Self::method_function_name(&owner, segment, &canonical);
        let mut function_name = base_name.clone();
        let mut suffix = 2;
        loop {
            match self.generated_names.get(&function_name) {
                Some(existing) if existing == &identity => {
                    return Ok(function_name);
                }
                Some(_) => {
                    function_name = format!("{base_name}_{suffix}");
                    suffix += 1;
                }
                None => break,
            }
        }
        self.generated_names
            .insert(function_name.clone(), identity);
        // Parameters: drop self, and drop __init__ parameters that
        // became hardware fields (the pin object is created at
        // the instantiation site, not passed in).
        let instance_info = self.instances[&canonical].clone();
        let mut params: Vec<String> = Vec::new();
        let mut param16: Vec<bool> = Vec::new();
        let mut defaults: Vec<Option<PyExpr>> = Vec::new();
        for (index, param) in method_info.params[1..].iter().enumerate() {
            let consumed = method == "__init__"
                && self.init_param_consumed(
                    &instance_class,
                    &owner,
                    param,
                    &instance_info,
                );
            if !consumed {
                params.push(param.clone());
                // Annotated width, or a u16 field fed by this
                // __init__ parameter (self.total = total with a
                // u16 argument at the instantiation site).
                let field16 = method == "__init__"
                    && self.init_param_u16(
                        &instance_class,
                        &owner,
                        param,
                        &instance_info,
                    );
                param16.push(
                    method_info.param16.get(index + 1).copied().unwrap_or(false)
                        || field16,
                );
                defaults.push(
                    method_info.defaults.get(index + 1).cloned().flatten(),
                );
            }
        }
        let method_return16 = method_info.return16;
        let body = method_info.body.clone();
        let method_line = method_info.line;
        let method_file = method_info.file.clone();
        let self_name = method_info.params[0].clone();
        let scope = DsScope {
            params: params.iter().cloned().collect(),
            self_instance: Some(canonical.clone()),
            self_name: Some(self_name),
            self_class: Some(owner),
            top_level: false,
        };
        let body = self.desugar_stmts(&body, &scope)?;
        self.generated.push(PyStmt {
            kind: PyStmtKind::Def {
                name: function_name.clone(),
                params,
                param16,
                defaults,
                return16: method_return16,
                decorators: Vec::new(),
                body,
            },
            line: method_line,
            file: method_file,
        });
        Ok(function_name)
    }

    fn desugar_stmts(
        &mut self,
        stmts: &[PyStmt],
        scope: &DsScope,
    ) -> Result<Vec<PyStmt>, String> {
        let mut out = Vec::new();
        for stmt in stmts {
            out.extend(self.desugar_stmt(stmt, scope)?);
        }
        Ok(out)
    }

    fn desugar_stmt(
        &mut self,
        stmt: &PyStmt,
        scope: &DsScope,
    ) -> Result<Vec<PyStmt>, String> {
        set_current_file(&stmt.file);
        let line = stmt.line;
        let make = |kind: PyStmtKind| PyStmt {
            kind,
            line,
            file: stmt.file.clone(),
        };
        match &stmt.kind {
            PyStmtKind::Class { name, .. } => Err(err(
                line,
                format!(
                    "class {name} is only allowed at the top level of a file"
                ),
            )),
            PyStmtKind::Def { name, params, param16, defaults, return16, decorators, body } => {
                let inner = DsScope {
                    params: params.iter().cloned().collect(),
                    self_instance: None,
                    self_name: None,
                    self_class: None,
                    top_level: false,
                };
                Ok(vec![make(PyStmtKind::Def {
                    name: name.clone(),
                    params: params.clone(),
                    param16: param16.clone(),
                    defaults: defaults.clone(),
                    return16: *return16,
                    decorators: decorators.clone(),
                    body: self.desugar_stmts(body, &inner)?,
                })])
            }
            PyStmtKind::Assign { name, expr } => {
                // obj = Clase(args): instantiation.
                if let PyExprKind::Call { func, args, kwargs } = &expr.kind {
                    if let PyExprKind::Name(class_name) = &func.kind {
                        if self.classes.contains_key(class_name) {
                            return self.instantiate(
                                name, class_name, args, kwargs, stmt, scope,
                            );
                        }
                    }
                }
                // alias = obj: same static instance.
                if let PyExprKind::Name(other) = &expr.kind {
                    if let Some(info) = self.instances.get(other).cloned() {
                        if scope.params.contains(name) {
                            return Err(err(
                                line,
                                format!(
                                    "objects cannot be stored in a \
                                     parameter ('{name}')"
                                ),
                            ));
                        }
                        self.instances.insert(name.clone(), info);
                        return Ok(Vec::new());
                    }
                    if self.classes.contains_key(other) {
                        return Err(err(
                            line,
                            format!(
                                "class {} cannot be assigned; create an \
                                 instance: {name} = {}(...)",
                                self.classes[other].display,
                                self.classes[other].display
                            ),
                        ));
                    }
                }
                if self.instances.contains_key(name) {
                    return Err(err(
                        line,
                        format!(
                            "'{name}' is an object; assign its fields \
                             ({name}.field = ...) or create it again \
                             with its class"
                        ),
                    ));
                }
                Ok(vec![make(PyStmtKind::Assign {
                    name: name.clone(),
                    expr: self.desugar_expr(expr, scope)?,
                })])
            }
            PyStmtKind::AugAssign { name, op, expr } => {
                if self.instances.contains_key(name) {
                    return Err(err(
                        line,
                        format!(
                            "'{name}' is an object; use a field: \
                             {name}.field += ..."
                        ),
                    ));
                }
                Ok(vec![make(PyStmtKind::AugAssign {
                    name: name.clone(),
                    op: *op,
                    expr: self.desugar_expr(expr, scope)?,
                })])
            }
            PyStmtKind::AssignAttr { obj, attr, expr } => {
                self.assign_attr(obj, attr, expr, None, stmt, scope)
            }
            PyStmtKind::AugAssignAttr { obj, attr, op, expr } => {
                self.assign_attr(obj, attr, expr, Some(*op), stmt, scope)
            }
            PyStmtKind::ExprStmt(expr) => Ok(vec![make(PyStmtKind::ExprStmt(
                self.desugar_expr(expr, scope)?,
            ))]),
            PyStmtKind::If { branches, els } => {
                let inner = DsScope { top_level: false, ..scope.clone() };
                let mut new_branches = Vec::new();
                for (cond, body) in branches {
                    new_branches.push((
                        self.desugar_expr(cond, scope)?,
                        self.desugar_stmts(body, &inner)?,
                    ));
                }
                Ok(vec![make(PyStmtKind::If {
                    branches: new_branches,
                    els: self.desugar_stmts(els, &inner)?,
                })])
            }
            PyStmtKind::While { cond, body } => {
                let inner = DsScope { top_level: false, ..scope.clone() };
                Ok(vec![make(PyStmtKind::While {
                    cond: self.desugar_expr(cond, scope)?,
                    body: self.desugar_stmts(body, &inner)?,
                })])
            }
            PyStmtKind::For { var, iter, body } => {
                if self.instances.contains_key(var) {
                    return Err(err(
                        line,
                        format!("'{var}' is an object and cannot be a loop variable"),
                    ));
                }
                let inner = DsScope { top_level: false, ..scope.clone() };
                Ok(vec![make(PyStmtKind::For {
                    var: var.clone(),
                    iter: self.desugar_expr(iter, scope)?,
                    body: self.desugar_stmts(body, &inner)?,
                })])
            }
            PyStmtKind::AssignIndex { obj, index, expr } => {
                Ok(vec![make(PyStmtKind::AssignIndex {
                    obj: self.desugar_expr(obj, scope)?,
                    index: self.desugar_expr(index, scope)?,
                    expr: self.desugar_expr(expr, scope)?,
                })])
            }
            PyStmtKind::AugAssignIndex { obj, index, op, expr } => {
                Ok(vec![make(PyStmtKind::AugAssignIndex {
                    obj: self.desugar_expr(obj, scope)?,
                    index: self.desugar_expr(index, scope)?,
                    op: *op,
                    expr: self.desugar_expr(expr, scope)?,
                })])
            }
            PyStmtKind::AssignTuple { names, expr } => {
                for name in names {
                    if self.instances.contains_key(name) {
                        return Err(err(
                            line,
                            format!(
                                "'{name}' is an object; unpack into plain \
                                 u8 variables"
                            ),
                        ));
                    }
                }
                Ok(vec![make(PyStmtKind::AssignTuple {
                    names: names.clone(),
                    expr: self.desugar_expr(expr, scope)?,
                })])
            }
            PyStmtKind::Return(expr) => Ok(vec![make(PyStmtKind::Return(
                match expr {
                    Some(expr) => Some(self.desugar_expr(expr, scope)?),
                    None => None,
                },
            ))]),
            PyStmtKind::Import(_) | PyStmtKind::Pass | PyStmtKind::Break
            | PyStmtKind::Continue => Ok(vec![stmt.clone()]),
        }
    }

    fn resolve_instance(
        &self,
        obj: &PyExpr,
        scope: &DsScope,
    ) -> Option<String> {
        let PyExprKind::Name(name) = &obj.kind else {
            return None;
        };
        if scope.self_name.as_deref() == Some(name.as_str()) {
            return scope.self_instance.clone();
        }
        if scope.params.contains(name) {
            return None;
        }
        self.instances
            .get(name)
            .map(|info| info.canonical.clone())
    }

    /// If `obj` is `super()` inside a subclass method, the
    /// instance and the base class to resolve against.
    fn super_target(
        &self,
        obj: &PyExpr,
        line: usize,
        scope: &DsScope,
    ) -> Result<Option<(String, String)>, String> {
        let PyExprKind::Call { func, args, kwargs } = &obj.kind else {
            return Ok(None);
        };
        if !matches!(&func.kind, PyExprKind::Name(name) if name == "super") {
            return Ok(None);
        }
        if !args.is_empty() || !kwargs.is_empty() {
            return Err(err(
                line,
                "super() takes no arguments here: \
                 super().__init__(...) / super().method(...)",
            ));
        }
        let (Some(instance), Some(owner)) =
            (&scope.self_instance, &scope.self_class)
        else {
            return Err(err(
                line,
                "super() is only available inside a method of a \
                 subclass: super().__init__(...) / \
                 super().method(...)",
            ));
        };
        let Some(base) = self.classes[owner].base.clone() else {
            return Err(err(
                line,
                format!(
                    "super() in class {}: it has no base class to call",
                    self.classes[owner].display
                ),
            ));
        };
        Ok(Some((instance.clone(), base)))
    }

    /// `obj.prop = value` / `obj.prop += value` through the
    /// setter; the augmented form reads through the getter
    /// first, each side evaluated once.
    fn property_assign(
        &mut self,
        instance: &str,
        start_class: &str,
        attr: &str,
        expr: &PyExpr,
        aug_op: Option<PyBinOp>,
        stmt: &PyStmt,
        scope: &DsScope,
    ) -> Result<Vec<PyStmt>, String> {
        let line = stmt.line;
        let setter = self.ensure_property_from(
            instance,
            start_class,
            attr,
            true,
            line,
            &stmt.file,
        )?;
        let value = self.desugar_expr(expr, scope)?;
        let value = match aug_op {
            None => value,
            Some(op) => {
                let getter = self.ensure_property_from(
                    instance,
                    start_class,
                    attr,
                    false,
                    line,
                    &stmt.file,
                )?;
                PyExpr {
                    kind: PyExprKind::Bin(
                        Box::new(PyExpr {
                            kind: PyExprKind::Call {
                                func: Box::new(PyExpr {
                                    kind: PyExprKind::Name(getter),
                                    line,
                                }),
                                args: Vec::new(),
                                kwargs: Vec::new(),
                            },
                            line,
                        }),
                        op,
                        Box::new(value),
                    ),
                    line,
                }
            }
        };
        Ok(vec![PyStmt {
            kind: PyStmtKind::ExprStmt(PyExpr {
                kind: PyExprKind::Call {
                    func: Box::new(PyExpr {
                        kind: PyExprKind::Name(setter),
                        line,
                    }),
                    args: vec![value],
                    kwargs: Vec::new(),
                },
                line,
            }),
            line,
            file: stmt.file.clone(),
        }])
    }

    fn assign_attr(
        &mut self,
        obj: &PyExpr,
        attr: &str,
        expr: &PyExpr,
        aug_op: Option<PyBinOp>,
        stmt: &PyStmt,
        scope: &DsScope,
    ) -> Result<Vec<PyStmt>, String> {
        let line = stmt.line;
        set_current_file(&stmt.file);
        // super().prop = value: the base setter.
        if let Some((instance, base)) = self.super_target(obj, line, scope)? {
            if self.classes[&base].property(attr).is_some() {
                return self.property_assign(
                    &instance, &base, attr, expr, aug_op, stmt, scope,
                );
            }
            return Err(err(
                line,
                format!(
                    "class {} has no property '{attr}' to assign \
                     through super()",
                    self.classes[&base].display
                ),
            ));
        }
        let Some(instance) = self.resolve_instance(obj, scope) else {
            let target = match &obj.kind {
                PyExprKind::Name(name) => name.clone(),
                _ => "this value".to_string(),
            };
            return Err(err(
                line,
                format!(
                    "cannot assign to '{target}.{attr}': only class \
                     fields (obj.field / self.field) can be assigned"
                ),
            ));
        };
        let class = self.class_of(&instance);
        if class.property(attr).is_some() {
            let class_name = self.instances[&instance].class_name.clone();
            return self.property_assign(
                &instance, &class_name, attr, expr, aug_op, stmt, scope,
            );
        }
        let Some(field) = class.field(attr) else {
            let mut available: Vec<&str> =
                class.fields.iter().map(|field| field.name.as_str()).collect();
            available.extend(
                class.properties.iter().map(|(name, _)| name.as_str()),
            );
            available.sort();
            return Err(err(
                line,
                format!(
                    "class {} has no field '{attr}'{} (fields are \
                     created in __init__: self.{attr} = ...)",
                    class.display,
                    if available.is_empty() {
                        String::new()
                    } else {
                        format!(" (it has: {})", available.join(", "))
                    }
                ),
            ));
        };
        let kind = self.field_kind(&instance, attr).unwrap_or(field.kind);
        // self.name = name in __init__, where the instance
        // passed a string literal: already emitted at the
        // instantiation site and the parameter was consumed.
        // The parameter may reach the field through
        // super().__init__(...) under another name, so check
        // the mapping from the defining class too.
        if matches!(kind, FieldKind::List { kind: ArrayKind::Str, .. })
            && scope.self_instance.as_deref() == Some(instance.as_str())
            && aug_op.is_none()
        {
            if let PyExprKind::Name(expr_name) = &expr.kind {
                if !scope.params.contains(expr_name) {
                    let direct = field.param.as_deref()
                        == Some(expr_name.as_str());
                    let mapped = match &scope.self_class {
                        Some(owner) => mapped_init_fields(
                            &self.classes,
                            &self.instances[&instance].class_name,
                            owner,
                            expr_name,
                        )
                        .iter()
                        .any(|mapped| mapped.name == attr),
                        None => false,
                    };
                    if direct || mapped {
                        return Ok(Vec::new());
                    }
                }
            }
        }
        if let FieldKind::List { len, kind: array_kind } = kind {
            if aug_op.is_some() {
                return Err(err(
                    line,
                    format!(
                        "field '{attr}' is a fixed-size {}; it cannot \
                         grow with += : {}",
                        array_kind.name(),
                        if array_kind == ArrayKind::List {
                            format!("assign an element instead (.{attr}[i] += 1)")
                        } else {
                            format!(
                                "assign a whole new {} of {len} \
                                 element(s)",
                                array_kind.name()
                            )
                        }
                    ),
                ));
            }
            if !matches!(
                expr.kind,
                PyExprKind::List(_)
                    | PyExprKind::Tuple(_)
                    | PyExprKind::Name(_)
                    | PyExprKind::Str(_)
                    | PyExprKind::Bin(..)
                    | PyExprKind::Call { .. }
            ) {
                return Err(err(
                    line,
                    format!(
                        "field '{attr}' is a {} of {len} element(s); \
                         assign a whole new {} of the same size{}",
                        array_kind.name(),
                        array_kind.name(),
                        if array_kind == ArrayKind::List {
                            format!(" or one element (.{attr}[i] = value)")
                        } else {
                            String::new()
                        }
                    ),
                ));
            }
            let target = format!("{instance}__{attr}");
            return Ok(vec![PyStmt {
                kind: PyStmtKind::Assign {
                    name: target,
                    expr: self.desugar_expr(expr, scope)?,
                },
                line,
                file: stmt.file.clone(),
            }]);
        }
        if kind != FieldKind::U8 && kind != FieldKind::U16 {
            // Hardware field assignment inside __init__ was
            // already emitted at the instantiation site.
            let in_init = scope.self_instance.as_deref() == Some(instance.as_str());
            if in_init && aug_op.is_none() {
                return Ok(Vec::new());
            }
            return Err(err(
                line,
                format!(
                    "field '{attr}' holds a Pin/ADC/PWM/UART object and \
                     cannot be reassigned; drive it with its methods"
                ),
            ));
        }
        let target = format!("{instance}__{attr}");
        let value = self.desugar_expr(expr, scope)?;
        let kind = match aug_op {
            None => PyStmtKind::Assign { name: target, expr: value },
            Some(op) => PyStmtKind::AugAssign { name: target, op, expr: value },
        };
        Ok(vec![PyStmt {
            kind,
            line,
            file: stmt.file.clone(),
        }])
    }

    fn instantiate(
        &mut self,
        name: &str,
        class_name: &str,
        args: &[PyExpr],
        kwargs: &[(String, PyExpr)],
        stmt: &PyStmt,
        scope: &DsScope,
    ) -> Result<Vec<PyStmt>, String> {
        let line = stmt.line;
        set_current_file(&stmt.file);
        if !scope.top_level {
            return Err(err(
                line,
                "instances are static and must be created at the \
                 top level of the file (not inside a def, if or loop)",
            ));
        }
        let class = self.classes[class_name].clone();
        let display = class.display.clone();
        // The effective __init__ may be inherited: its owner is
        // the class that defines it.
        let init = effective_init(&self.classes, class_name);
        let (init_owner, init_params, init_defaults): (
            Option<String>,
            Vec<String>,
            Vec<Option<PyExpr>>,
        ) = match &init {
            Some((owner, init)) => (
                Some(owner.clone()),
                init.params[1..].to_vec(),
                init.defaults[1..].to_vec(),
            ),
            None => (None, Vec::new(), Vec::new()),
        };
        // Keyword arguments bind by parameter name and
        // defaults fill the rest, like any call.
        let bound = bind_arguments(
            &format!("class {display} __init__"),
            &init_params,
            &init_defaults,
            args,
            kwargs,
            line,
        )?;
        let args = &bound;
        // Resolve field kinds for this instance and collect the
        // hardware objects to create here. A parameter may feed
        // a field directly or through super().__init__(...)
        // under another name (mapped_init_fields).
        let mut field_kinds: HashMap<String, FieldKind> = HashMap::new();
        let mut hardware_assigns: Vec<PyStmt> = Vec::new();
        let mut init_args: Vec<PyExpr> = Vec::new();
        for (index, param) in init_params.iter().enumerate() {
            let arg = &args[index];
            if matches!(arg.kind, PyExprKind::List(_) | PyExprKind::Tuple(_)) {
                return Err(err(
                    line,
                    format!(
                        "lists/tuples cannot be passed to \
                         {display}.__init__ ('{param}'); create the \
                         list field inside __init__: \
                         self.data = [0, 0, 0]"
                    ),
                ));
            }
            let param_fields = match &init_owner {
                Some(owner) => {
                    mapped_init_fields(&self.classes, class_name, owner, param)
                }
                None => Vec::new(),
            };
            // A string literal argument can only be stored in a
            // field (self.name = name): the field becomes a
            // fixed-size string of that length for this instance,
            // created here like a hardware object.
            if let Some(bytes) = const_string(arg) {
                if param_fields.is_empty() {
                    return Err(err(
                        line,
                        format!(
                            "argument '{param}' of {display}.__init__ \
                             is a string but is never stored in a \
                             field (self.field = {param}); strings \
                             cannot be passed as plain parameters"
                        ),
                    ));
                }
                for field in &param_fields {
                    field_kinds.insert(
                        field.name.clone(),
                        FieldKind::List {
                            len: bytes.len(),
                            kind: ArrayKind::Str,
                        },
                    );
                    hardware_assigns.push(PyStmt {
                        kind: PyStmtKind::Assign {
                            name: format!("{name}__{}", field.name),
                            expr: arg.clone(),
                        },
                        line,
                        file: stmt.file.clone(),
                    });
                }
                continue;
            }
            if matches!(arg.kind, PyExprKind::Str(_)) {
                return Err(err(
                    line,
                    format!(
                        "argument '{param}' of {display}.__init__ is \
                         a string with characters past code 255; \
                         strings here are u8 codes (ASCII / Latin-1)"
                    ),
                ));
            }
            let arg_kind = constructor_kind(arg).or_else(|| match &arg.kind {
                PyExprKind::Name(object) => {
                    self.hardware_objects.get(object).copied()
                }
                _ => None,
            });
            match (param_fields.is_empty(), arg_kind) {
                (false, Some(kind)) => {
                    for field in &param_fields {
                        field_kinds.insert(field.name.clone(), kind);
                        hardware_assigns.push(PyStmt {
                            kind: PyStmtKind::Assign {
                                name: format!("{name}__{}", field.name),
                                expr: arg.clone(),
                            },
                            line,
                            file: stmt.file.clone(),
                        });
                    }
                }
                (false, None) => {
                    // A u16-shaped argument (literal past 255,
                    // u16(...), read_u16()) makes the field u16
                    // for this instance; the generated __init__
                    // parameter follows (see ensure_method).
                    for field in &param_fields {
                        let kind = if field.kind == FieldKind::U16
                            || expr_is_u16_shape(arg)
                        {
                            FieldKind::U16
                        } else {
                            FieldKind::U8
                        };
                        field_kinds.insert(field.name.clone(), kind);
                    }
                    init_args.push(self.desugar_expr(arg, scope)?);
                }
                (true, Some(_)) => {
                    return Err(err(
                        line,
                        format!(
                            "argument '{param}' of {display}.__init__ is \
                             a Pin/ADC/PWM/UART but is never stored in a \
                             field (self.field = {param}); objects \
                             cannot be passed as plain parameters"
                        ),
                    ));
                }
                (true, None) => {
                    init_args.push(self.desugar_expr(arg, scope)?);
                }
            }
        }
        // Hardware/string arguments written directly in a
        // super().__init__(...) call along the chain
        // (super().__init__(Pin("RB0", Pin.OUT))): created here
        // like an argument passed to the instance itself. An
        // argument that is just a parameter name was handled
        // above from the instantiation site.
        {
            let mut current = Some(class_name.to_string());
            while let Some(current_name) = current {
                let current_class = self.classes[&current_name].clone();
                if let (Some(base), Some(init)) = (
                    &current_class.base,
                    current_class.own_method("__init__").cloned(),
                ) {
                    if let Some((base_owner, base_init)) =
                        effective_init(&self.classes, base)
                    {
                        for call_args in find_super_init_calls(&init.body) {
                            for (index, arg) in call_args.iter().enumerate() {
                                // A parameter name was handled from
                                // the instantiation site; a global
                                // hardware object name is created
                                // here like a constructor.
                                if let PyExprKind::Name(arg_name) = &arg.kind {
                                    if init.params.contains(arg_name)
                                        || !self
                                            .hardware_objects
                                            .contains_key(arg_name)
                                    {
                                        continue;
                                    }
                                }
                                let Some(base_param) =
                                    base_init.params.get(index + 1)
                                else {
                                    continue;
                                };
                                let fields = mapped_init_fields(
                                    &self.classes,
                                    class_name,
                                    &base_owner,
                                    base_param,
                                );
                                if let Some(bytes) = const_string(arg) {
                                    for field in &fields {
                                        field_kinds.insert(
                                            field.name.clone(),
                                            FieldKind::List {
                                                len: bytes.len(),
                                                kind: ArrayKind::Str,
                                            },
                                        );
                                        hardware_assigns.push(PyStmt {
                                            kind: PyStmtKind::Assign {
                                                name: format!(
                                                    "{name}__{}",
                                                    field.name
                                                ),
                                                expr: arg.clone(),
                                            },
                                            line: arg.line,
                                            file: init.file.clone(),
                                        });
                                    }
                                } else if let Some(kind) =
                                    constructor_kind(arg).or_else(|| {
                                        match &arg.kind {
                                            PyExprKind::Name(object) => self
                                                .hardware_objects
                                                .get(object)
                                                .copied(),
                                            _ => None,
                                        }
                                    })
                                {
                                    for field in &fields {
                                        field_kinds
                                            .insert(field.name.clone(), kind);
                                        hardware_assigns.push(PyStmt {
                                            kind: PyStmtKind::Assign {
                                                name: format!(
                                                    "{name}__{}",
                                                    field.name
                                                ),
                                                expr: arg.clone(),
                                            },
                                            line: arg.line,
                                            file: init.file.clone(),
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
                current = current_class.base.clone();
            }
        }
        // A parameter field of a base class that nothing fed
        // (the subclass overrode __init__ without calling
        // super().__init__(...) and never stores the field
        // itself) would leave a hardware/string field with no
        // object behind it: say so at the instantiation site.
        for field in &class.fields {
            if field.kind != FieldKind::Param
                || field_kinds.contains_key(&field.name)
            {
                continue;
            }
            let mut initialized = false;
            let mut current = Some(class_name.to_string());
            while let Some(current_name) = current {
                let current_class = self.classes[&current_name].clone();
                if let Some(init) = current_class.own_method("__init__") {
                    for item in &init.body {
                        if let PyStmtKind::AssignAttr { obj, attr, expr } =
                            &item.kind
                        {
                            let is_self = matches!(&obj.kind, PyExprKind::Name(n)
                                if n == &init.params[0]);
                            let is_unfed_store = field.param_owner.as_deref()
                                == Some(current_name.as_str())
                                && matches!(&expr.kind, PyExprKind::Name(n)
                                    if Some(n.as_str()) == field.param.as_deref());
                            if is_self && attr == &field.name && !is_unfed_store
                            {
                                initialized = true;
                            }
                        }
                    }
                }
                current = current_class.base.clone();
            }
            if !initialized {
                let owner_display = field
                    .param_owner
                    .as_ref()
                    .map(|owner| self.classes[owner].display.clone())
                    .unwrap_or_else(|| display.clone());
                return Err(err(
                    line,
                    format!(
                        "field 'self.{}' inherited from {owner_display} \
                         is never initialized for {display}: call \
                         super().__init__(...) in {display}.__init__ \
                         (or store the field there)",
                        field.name
                    ),
                ));
            }
        }
        for field in &class.fields {
            field_kinds.entry(field.name.clone()).or_insert(match field.kind {
                FieldKind::Param => FieldKind::U8,
                other => other,
            });
        }
        // Hardware fields created inside an __init__ of the
        // chain itself (self.pin = Pin(...) in the base or the
        // subclass): allocation happens here, so the object
        // exists even before __init__ runs.
        {
            let mut current = Some(class_name.to_string());
            while let Some(current_name) = current {
                let current_class = self.classes[&current_name].clone();
                if let Some(init) = current_class.own_method("__init__") {
                    for item in &init.body {
                        if let PyStmtKind::AssignAttr { obj, attr, expr } =
                            &item.kind
                        {
                            let is_self = matches!(&obj.kind, PyExprKind::Name(n)
                                if n == &init.params[0]);
                            if is_self && constructor_kind(expr).is_some() {
                                hardware_assigns.push(PyStmt {
                                    kind: PyStmtKind::Assign {
                                        name: format!("{name}__{attr}"),
                                        expr: expr.clone(),
                                    },
                                    line: item.line,
                                    file: item.file.clone(),
                                });
                            }
                        }
                    }
                }
                current = current_class.base.clone();
            }
        }
        // One creation per field: the first source wins (an
        // argument passed in, then a super().__init__ literal,
        // then a constructor in the subclass, then the base).
        {
            let mut seen: HashSet<String> = HashSet::new();
            hardware_assigns.retain(|assign| match &assign.kind {
                PyStmtKind::Assign { name: target, .. } => {
                    seen.insert(target.clone())
                }
                _ => true,
            });
        }
        self.instances.insert(
            name.to_string(),
            InstanceInfo {
                class_name: class_name.to_string(),
                canonical: name.to_string(),
                field_kinds,
            },
        );
        let mut out: Vec<PyStmt> = Vec::new();
        // u8 fields start at 0, then hardware objects, then
        // __init__ runs with the remaining arguments.
        for field in &class.fields {
            match self.field_kind(name, &field.name) {
                Some(FieldKind::U8) => {
                    out.push(PyStmt {
                        kind: PyStmtKind::Assign {
                            name: format!("{name}__{}", field.name),
                            expr: PyExpr { kind: PyExprKind::Int(0), line },
                        },
                        line,
                        file: stmt.file.clone(),
                    });
                }
                Some(FieldKind::U16) => {
                    // u16 fields start at 0 too, declared with
                    // the explicit conversion so the translator
                    // reserves two bytes before __init__ runs.
                    out.push(PyStmt {
                        kind: PyStmtKind::Assign {
                            name: format!("{name}__{}", field.name),
                            expr: PyExpr {
                                kind: PyExprKind::Call {
                                    func: Box::new(PyExpr {
                                        kind: PyExprKind::Name("u16".to_string()),
                                        line,
                                    }),
                                    args: vec![PyExpr {
                                        kind: PyExprKind::Int(0),
                                        line,
                                    }],
                                    kwargs: Vec::new(),
                                },
                                line,
                            },
                        },
                        line,
                        file: stmt.file.clone(),
                    });
                }
                Some(FieldKind::List { len, kind }) if len > 0 => {
                    // Zero-filled fixed allocation; __init__ then
                    // re-initialises it with its literal (a string
                    // field starts as a zero list and rebinds to
                    // a string of the same size). An empty string
                    // field (len 0) has no allocation at all.
                    let zeros = (0..len)
                        .map(|_| PyExpr { kind: PyExprKind::Int(0), line })
                        .collect();
                    out.push(PyStmt {
                        kind: PyStmtKind::Assign {
                            name: format!("{name}__{}", field.name),
                            expr: PyExpr {
                                kind: if kind == ArrayKind::Tuple {
                                    PyExprKind::Tuple(zeros)
                                } else {
                                    PyExprKind::List(zeros)
                                },
                                line,
                            },
                        },
                        line,
                        file: stmt.file.clone(),
                    });
                }
                _ => {}
            }
        }
        out.extend(hardware_assigns);
        if class.method("__init__").is_some() {
            let function_name =
                self.ensure_method(name, "__init__", line, &stmt.file)?;
            out.push(PyStmt {
                kind: PyStmtKind::ExprStmt(PyExpr {
                    kind: PyExprKind::Call {
                        func: Box::new(PyExpr {
                            kind: PyExprKind::Name(function_name),
                            line,
                        }),
                        args: init_args,
                        kwargs: Vec::new(),
                    },
                    line,
                }),
                line,
                file: stmt.file.clone(),
            });
        }
        Ok(out)
    }

    /// `isinstance(obj, Class)` / `isinstance(obj, (A, B))`:
    /// instances are static, so this folds to 1 or 0 at compile
    /// time (true for the class itself and every ancestor).
    fn desugar_isinstance(
        &mut self,
        args: &[PyExpr],
        kwargs: &[(String, PyExpr)],
        line: usize,
        scope: &DsScope,
    ) -> Result<PyExpr, String> {
        if !kwargs.is_empty() || args.len() != 2 {
            return Err(err(
                line,
                "isinstance takes exactly two arguments: \
                 isinstance(obj, Class)",
            ));
        }
        let Some(instance) = self.resolve_instance(&args[0], scope) else {
            return Err(err(
                line,
                "isinstance needs a static instance created at the \
                 top level: isinstance(obj, Class)",
            ));
        };
        let instance_class = self.instances[&instance].class_name.clone();
        let class_names: Vec<&PyExpr> = match &args[1].kind {
            PyExprKind::Tuple(items) => items.iter().collect(),
            _ => vec![&args[1]],
        };
        if class_names.is_empty() {
            return Err(err(
                line,
                "isinstance needs a class: isinstance(obj, Class)",
            ));
        }
        let mut result = 0;
        for class_expr in class_names {
            let PyExprKind::Name(class_name) = &class_expr.kind else {
                return Err(err(
                    line,
                    "isinstance needs a class name: \
                     isinstance(obj, Class)",
                ));
            };
            if !self.classes.contains_key(class_name) {
                let mut available: Vec<String> = self
                    .classes
                    .values()
                    .map(|class| class.display.clone())
                    .collect();
                available.sort();
                available.dedup();
                return Err(err(
                    line,
                    format!(
                        "isinstance: unknown class '{}'{}",
                        base_display(class_expr),
                        if available.is_empty() {
                            String::new()
                        } else {
                            format!(" (classes here: {})", available.join(", "))
                        }
                    ),
                ));
            }
            if class_is_a(&self.classes, &instance_class, class_name) {
                result = 1;
            }
        }
        Ok(PyExpr {
            kind: PyExprKind::Int(result),
            line,
        })
    }

    /// `super().method(args)` / `super().__init__(args)` inside
    /// a method: call the base class version for this instance,
    /// even when the subclass overrides it. Consumed
    /// `__init__` arguments (hardware/string fields created at
    /// the instantiation site) are dropped, like at the
    /// instantiation site itself.
    fn desugar_super_call(
        &mut self,
        method: &str,
        args: &[PyExpr],
        kwargs: &[(String, PyExpr)],
        line: usize,
        scope: &DsScope,
    ) -> Result<PyExpr, String> {
        let (Some(instance), Some(owner)) =
            (&scope.self_instance, &scope.self_class)
        else {
            return Err(err(
                line,
                "super() is only available inside a method of a \
                 subclass: super().__init__(...) / \
                 super().method(...)",
            ));
        };
        let instance = instance.clone();
        let owner = owner.clone();
        let Some(base) = self.classes[&owner].base.clone() else {
            return Err(err(
                line,
                format!(
                    "super() in class {}: it has no base class to \
                     call",
                    self.classes[&owner].display
                ),
            ));
        };
        let signature = self.classes[&base].method(method).map(|info| {
            (info.params[1..].to_vec(), info.defaults[1..].to_vec())
        });
        let function_name =
            self.ensure_method_from(&instance, &base, method, line, &current_file_string())?;
        let bound = match &signature {
            Some((params, defaults)) => bind_arguments(
                &format!("method '{method}'"),
                params,
                defaults,
                args,
                kwargs,
                line,
            )?,
            None => args.to_vec(),
        };
        let args = &bound;
        // Drop consumed __init__ arguments: the hardware/string
        // object was already created at the instantiation site.
        let mut kept_args: Vec<PyExpr> = Vec::new();
        if method == "__init__" {
            if let Some((init_owner, init)) =
                effective_init(&self.classes, &base)
            {
                let instance_class =
                    self.instances[&instance].class_name.clone();
                let instance_info = self.instances[&instance].clone();
                for (index, arg) in args.iter().enumerate() {
                    let consumed = init
                        .params
                        .get(index + 1)
                        .map(|param| {
                            self.init_param_consumed(
                                &instance_class,
                                &init_owner,
                                param,
                                &instance_info,
                            )
                        })
                        .unwrap_or(false);
                    if !consumed {
                        kept_args.push(self.desugar_expr(arg, scope)?);
                    }
                }
            } else {
                for arg in args {
                    kept_args.push(self.desugar_expr(arg, scope)?);
                }
            }
        } else {
            for arg in args {
                kept_args.push(self.desugar_expr(arg, scope)?);
            }
        }
        Ok(PyExpr {
            kind: PyExprKind::Call {
                func: Box::new(PyExpr {
                    kind: PyExprKind::Name(function_name),
                    line,
                }),
                args: kept_args,
                kwargs: Vec::new(),
            },
            line,
        })
    }

    fn desugar_expr(
        &mut self,
        expr: &PyExpr,
        scope: &DsScope,
    ) -> Result<PyExpr, String> {
        let line = expr.line;
        match &expr.kind {
            PyExprKind::Name(name) => {
                if name == "super" || name == "isinstance" {
                    return Err(err(
                        line,
                        format!(
                            "'{name}' needs a call: {}",
                            if name == "super" {
                                "super().__init__(...) / super().method(...)"
                            } else {
                                "isinstance(obj, Class)"
                            }
                        ),
                    ));
                }
                if scope.self_name.as_deref() == Some(name.as_str()) {
                    return Err(err(
                        line,
                        "objects cannot be used as values or passed \
                         as parameters (instances are static)",
                    ));
                }
                if !scope.params.contains(name)
                    && self.instances.contains_key(name)
                {
                    return Err(err(
                        line,
                        format!(
                            "object '{name}' cannot be used as a value \
                             or passed as a parameter; use its fields \
                             and methods ({name}.field, {name}.method())"
                        ),
                    ));
                }
                if self.classes.contains_key(name) {
                    return Err(err(
                        line,
                        format!(
                            "class {} cannot be used as a value; create \
                             an instance: obj = {}(...)",
                            self.classes[name].display,
                            self.classes[name].display
                        ),
                    ));
                }
                Ok(expr.clone())
            }
            PyExprKind::Attr(obj, attr) => {
                // super().prop: the base getter.
                if let Some((instance, base)) =
                    self.super_target(obj, line, scope)?
                {
                    if self.classes[&base].property(attr).is_some() {
                        let getter = self.ensure_property_from(
                            &instance,
                            &base,
                            attr,
                            false,
                            line,
                            &current_file_string(),
                        )?;
                        return Ok(PyExpr {
                            kind: PyExprKind::Call {
                                func: Box::new(PyExpr {
                                    kind: PyExprKind::Name(getter),
                                    line,
                                }),
                                args: Vec::new(),
                                kwargs: Vec::new(),
                            },
                            line,
                        });
                    }
                    return Err(err(
                        line,
                        format!(
                            "super().{attr} needs a call: \
                             super().{attr}(...) (or define it as a \
                             @property in the base class)"
                        ),
                    ));
                }
                // self.pin / obj.pin as a base for a method call
                // is handled in the Call arm; here it is a field
                // or property read.
                if let Some(instance) = self.resolve_instance(obj, scope) {
                    let class = self.class_of(&instance);
                    if class.property(attr).is_some() {
                        let class_name =
                            self.instances[&instance].class_name.clone();
                        let getter = self.ensure_property_from(
                            &instance,
                            &class_name,
                            attr,
                            false,
                            line,
                            &current_file_string(),
                        )?;
                        return Ok(PyExpr {
                            kind: PyExprKind::Call {
                                func: Box::new(PyExpr {
                                    kind: PyExprKind::Name(getter),
                                    line,
                                }),
                                args: Vec::new(),
                                kwargs: Vec::new(),
                            },
                            line,
                        });
                    }
                    if class.method(attr).is_some() {
                        return Err(err(
                            line,
                            format!("method '{attr}' needs a call: .{attr}(...)"),
                        ));
                    }
                    let Some(field) = class.field(attr) else {
                        return Err(err(
                            line,
                            format!(
                                "class {} has no field '{attr}' (fields \
                                 are created in __init__: self.{attr} = ...)",
                                class.display
                            ),
                        ));
                    };
                    let kind =
                        self.field_kind(&instance, attr).unwrap_or(field.kind);
                    if kind != FieldKind::U8
                        && kind != FieldKind::U16
                        && !matches!(kind, FieldKind::List { .. })
                    {
                        return Err(err(
                            line,
                            format!(
                                "field '{attr}' holds a Pin/ADC/PWM/UART \
                                 object; use its methods, e.g. \
                                 .{attr}.on() / .{attr}.read()"
                            ),
                        ));
                    }
                    return Ok(PyExpr {
                        kind: PyExprKind::Name(format!("{instance}__{attr}")),
                        line,
                    });
                }
                Ok(PyExpr {
                    kind: PyExprKind::Attr(
                        Box::new(self.desugar_expr(obj, scope)?),
                        attr.clone(),
                    ),
                    line,
                })
            }
            PyExprKind::Call { func, args, kwargs } => {
                // isinstance(obj, Class): folds at compile time.
                if matches!(&func.kind, PyExprKind::Name(name) if name == "isinstance")
                {
                    return self.desugar_isinstance(args, kwargs, line, scope);
                }
                // super().method(...) / super().__init__(...)
                if let PyExprKind::Attr(obj, method) = &func.kind {
                    if let PyExprKind::Call {
                        func: inner,
                        args: inner_args,
                        kwargs: inner_kwargs,
                    } = &obj.kind
                    {
                        if matches!(&inner.kind, PyExprKind::Name(name) if name == "super")
                        {
                            if !inner_args.is_empty() || !inner_kwargs.is_empty()
                            {
                                return Err(err(
                                    line,
                                    "super() takes no arguments here: \\
                                     super().__init__(...) / \\
                                     super().method(...)",
                                ));
                            }
                            return self.desugar_super_call(
                                method, args, kwargs, line, scope,
                            );
                        }
                    }
                }
                if matches!(&func.kind, PyExprKind::Name(name) if name == "super") {
                    return Err(err(
                        line,
                        "super() needs a method call: \\
                         super().__init__(...) / super().method(...)",
                    ));
                }
                if let PyExprKind::Attr(obj, method) = &func.kind {
                    // obj.method(...) / self.method(...)
                    if let Some(instance) = self.resolve_instance(obj, scope) {
                        let class = self.class_of(&instance);
                        if class.property(method).is_some() {
                            return Err(err(
                                line,
                                format!(
                                    "'{method}' is a property of class \
                                     {}, not a method: read it without \
                                     parentheses (obj.{method})",
                                    class.display
                                ),
                            ));
                        }
                        if let Some(field) = class.field(method) {
                            let kind = self
                                .field_kind(&instance, method)
                                .unwrap_or(field.kind);
                            if kind != FieldKind::U8 && kind != FieldKind::U16 {
                                return Err(err(
                                    line,
                                    format!(
                                        "field '{method}' is a Pin/ADC/PWM/UART \
                                         object; call its methods: \
                                         .{method}.on()"
                                    ),
                                ));
                            }
                            return Err(err(
                                line,
                                format!(
                                    "field '{method}' is a {} value, not callable",
                                    if kind == FieldKind::U16 { "u16" } else { "u8" }
                                ),
                            ));
                        }
                        let signature = class.method(method).map(|info| {
                            (
                                info.params[1..].to_vec(),
                                info.defaults[1..].to_vec(),
                            )
                        });
                        let function_name = self.ensure_method(
                            &instance,
                            method,
                            line,
                            &current_file_string(),
                        )?;
                        let bound = match &signature {
                            Some((params, defaults)) => bind_arguments(
                                &format!("method '{method}'"),
                                params,
                                defaults,
                                args,
                                kwargs,
                                line,
                            )?,
                            None => args.to_vec(),
                        };
                        return Ok(PyExpr {
                            kind: PyExprKind::Call {
                                func: Box::new(PyExpr {
                                    kind: PyExprKind::Name(function_name),
                                    line,
                                }),
                                args: bound
                                    .iter()
                                    .map(|arg| self.desugar_expr(arg, scope))
                                    .collect::<Result<Vec<_>, _>>()?,
                                kwargs: Vec::new(),
                            },
                            line,
                        });
                    }
                    // obj.pin.on() / self.pin.on(): hardware field
                    // method.
                    if let PyExprKind::Attr(inner_obj, field_name) = &obj.kind {
                        if let Some(instance) =
                            self.resolve_instance(inner_obj, scope)
                        {
                            let class = self.class_of(&instance);
                            if class.field(field_name).is_some() {
                                return Ok(PyExpr {
                                    kind: PyExprKind::Call {
                                        func: Box::new(PyExpr {
                                            kind: PyExprKind::Attr(
                                                Box::new(PyExpr {
                                                    kind: PyExprKind::Name(
                                                        format!(
                                                            "{instance}__{field_name}"
                                                        ),
                                                    ),
                                                    line,
                                                }),
                                                method.clone(),
                                            ),
                                            line,
                                        }),
                                        args: args
                                            .iter()
                                            .map(|arg| {
                                                self.desugar_expr(arg, scope)
                                            })
                                            .collect::<Result<Vec<_>, _>>()?,
                                        kwargs: kwargs.clone(),
                                    },
                                    line,
                                });
                            }
                        }
                    }
                }
                if let PyExprKind::Name(name) = &func.kind {
                    if self.classes.contains_key(name) {
                        return Err(err(
                            line,
                            format!(
                                "assign the instance to a variable: \
                                 obj = {}(...)",
                                self.classes[name].display
                            ),
                        ));
                    }
                }
                Ok(PyExpr {
                    kind: PyExprKind::Call {
                        func: Box::new(self.desugar_expr(func, scope)?),
                        args: args
                            .iter()
                            .map(|arg| self.desugar_expr(arg, scope))
                            .collect::<Result<Vec<_>, _>>()?,
                        kwargs: kwargs
                            .iter()
                            .map(|(name, value)| {
                                Ok((name.clone(), self.desugar_expr(value, scope)?))
                            })
                            .collect::<Result<Vec<_>, String>>()?,
                    },
                    line,
                })
            }
            PyExprKind::Bin(left, op, right) => Ok(PyExpr {
                kind: PyExprKind::Bin(
                    Box::new(self.desugar_expr(left, scope)?),
                    *op,
                    Box::new(self.desugar_expr(right, scope)?),
                ),
                line,
            }),
            PyExprKind::BoolOp(word, left, right) => Ok(PyExpr {
                kind: PyExprKind::BoolOp(
                    word,
                    Box::new(self.desugar_expr(left, scope)?),
                    Box::new(self.desugar_expr(right, scope)?),
                ),
                line,
            }),
            PyExprKind::Compare(left, op, right) => Ok(PyExpr {
                kind: PyExprKind::Compare(
                    Box::new(self.desugar_expr(left, scope)?),
                    *op,
                    Box::new(self.desugar_expr(right, scope)?),
                ),
                line,
            }),
            PyExprKind::Neg(inner) => Ok(PyExpr {
                kind: PyExprKind::Neg(Box::new(self.desugar_expr(inner, scope)?)),
                line,
            }),
            PyExprKind::Not(inner) => Ok(PyExpr {
                kind: PyExprKind::Not(Box::new(self.desugar_expr(inner, scope)?)),
                line,
            }),
            PyExprKind::List(items) => Ok(PyExpr {
                kind: PyExprKind::List(
                    items
                        .iter()
                        .map(|item| self.desugar_expr(item, scope))
                        .collect::<Result<Vec<_>, _>>()?,
                ),
                line,
            }),
            PyExprKind::Tuple(items) => Ok(PyExpr {
                kind: PyExprKind::Tuple(
                    items
                        .iter()
                        .map(|item| self.desugar_expr(item, scope))
                        .collect::<Result<Vec<_>, _>>()?,
                ),
                line,
            }),
            PyExprKind::Index(obj, index) => Ok(PyExpr {
                kind: PyExprKind::Index(
                    Box::new(self.desugar_expr(obj, scope)?),
                    Box::new(self.desugar_expr(index, scope)?),
                ),
                line,
            }),
            PyExprKind::Invert(inner) => Ok(PyExpr {
                kind: PyExprKind::Invert(Box::new(
                    self.desugar_expr(inner, scope)?,
                )),
                line,
            }),
            PyExprKind::FString(parts) => {
                let mut new_parts = Vec::new();
                for part in parts {
                    match part {
                        FPart::Lit(text) => {
                            new_parts.push(FPart::Lit(text.clone()));
                        }
                        FPart::Expr(inner, spec) => {
                            new_parts.push(FPart::Expr(
                                Box::new(self.desugar_expr(inner, scope)?),
                                *spec,
                            ));
                        }
                    }
                }
                Ok(PyExpr { kind: PyExprKind::FString(new_parts), line })
            }
            PyExprKind::Select { cond, then, els } => Ok(PyExpr {
                kind: PyExprKind::Select {
                    cond: Box::new(self.desugar_expr(cond, scope)?),
                    then: Box::new(self.desugar_expr(then, scope)?),
                    els: Box::new(self.desugar_expr(els, scope)?),
                },
                line,
            }),
            _ => Ok(expr.clone()),
        }
    }
}

fn current_file_string() -> String {
    CURRENT_FILE.with(|current| current.borrow().clone())
}

/// Desugar every class in the merged program. Instances must be
/// created at the top level; a pre-scan registers them so method
/// calls inside functions defined before the instance still
/// resolve.
fn desugar_classes(stmts: Vec<PyStmt>) -> Result<Vec<PyStmt>, String> {
    let (classes, rest) = collect_classes(stmts)?;
    if classes.is_empty() {
        // Still reject stray attribute assignments clearly.
        let mut desugar = Desugar {
            classes,
            instances: HashMap::new(),
            generated: Vec::new(),
            generated_names: HashMap::new(),
            hardware_objects: HashMap::new(),
        };
        let scope = DsScope {
            top_level: true,
            ..DsScope::default()
        };
        return desugar.desugar_stmts(&rest, &scope);
    }
    // Hardware objects created at the top level, by name.
    let mut hardware_objects: HashMap<String, FieldKind> = HashMap::new();
    for stmt in &rest {
        if let PyStmtKind::Assign { name, expr } = &stmt.kind {
            if let Some(kind) = constructor_kind(expr) {
                hardware_objects.insert(name.clone(), kind);
            }
        }
    }
    let mut desugar = Desugar {
        classes,
        instances: HashMap::new(),
        generated: Vec::new(),
        generated_names: HashMap::new(),
        hardware_objects,
    };
    // Pre-register top-level instances so a def written before
    // the instance can still call its methods. The instantiation
    // statement itself is desugared in order below and emits the
    // field defaults, hardware objects and the __init__ call.
    for stmt in &rest {
        let PyStmtKind::Assign { name, expr } = &stmt.kind else {
            continue;
        };
        if let PyExprKind::Name(other) = &expr.kind {
            if let Some(info) = desugar.instances.get(other).cloned() {
                desugar.instances.insert(name.clone(), info);
            }
            continue;
        }
        let PyExprKind::Call { func, args, kwargs } = &expr.kind else {
            continue;
        };
        let PyExprKind::Name(class_name) = &func.kind else {
            continue;
        };
        let Some(class) = desugar.classes.get(class_name).cloned() else {
            continue;
        };
        let init = effective_init(&desugar.classes, class_name);
        let (init_owner, init_params, init_defaults): (
            Option<String>,
            Vec<String>,
            Vec<Option<PyExpr>>,
        ) = match &init {
            Some((owner, init)) => (
                Some(owner.clone()),
                init.params[1..].to_vec(),
                init.defaults[1..].to_vec(),
            ),
            None => (None, Vec::new(), Vec::new()),
        };
        // Best effort: a binding error is reported properly
        // when the instantiation statement is desugared below.
        let bound = bind_arguments(
            "class __init__",
            &init_params,
            &init_defaults,
            args,
            kwargs,
            stmt.line,
        )
        .unwrap_or_else(|_| args.clone());
        let args = &bound;
        let mut field_kinds: HashMap<String, FieldKind> = HashMap::new();
        for (index, param) in init_params.iter().enumerate() {
            let Some(arg) = args.get(index) else { break };
            let Some(owner) = &init_owner else { continue };
            let fields =
                mapped_init_fields(&desugar.classes, class_name, owner, param);
            let kind = if let Some(bytes) = const_string(arg) {
                FieldKind::List {
                    len: bytes.len(),
                    kind: ArrayKind::Str,
                }
            } else if let Some(kind) = constructor_kind(arg).or_else(|| {
                match &arg.kind {
                    PyExprKind::Name(object) => {
                        desugar.hardware_objects.get(object).copied()
                    }
                    _ => None,
                }
            }) {
                kind
            } else if expr_is_u16_shape(arg) {
                FieldKind::U16
            } else {
                FieldKind::U8
            };
            for field in fields {
                field_kinds.insert(field.name.clone(), kind);
            }
        }
        for field in &class.fields {
            field_kinds.entry(field.name.clone()).or_insert(match field.kind {
                FieldKind::Param => FieldKind::U8,
                other => other,
            });
        }
        desugar.instances.insert(
            name.clone(),
            InstanceInfo {
                class_name: class_name.clone(),
                canonical: name.clone(),
                field_kinds,
            },
        );
    }
    let scope = DsScope {
        top_level: true,
        ..DsScope::default()
    };
    let mut out = desugar.desugar_stmts(&rest, &scope)?;
    out.extend(desugar.generated);
    Ok(out)
}


/// Is this expression obviously u16 given the names already
/// known u16 and the functions known to return u16? Used only
/// to infer a function's return width when it has no `-> u16`
/// annotation: `return 1000`, `return counter + 1` and
/// `return sensor.read_u16()` all make the function return u16.
fn expr_u16_known(
    expr: &PyExpr,
    known: &HashSet<String>,
    fn_return16: &HashSet<String>,
) -> bool {
    if expr_is_u16_shape(expr) {
        return true;
    }
    match &expr.kind {
        PyExprKind::Name(name) => known.contains(name),
        PyExprKind::Bin(left, op, right) => {
            expr_u16_known(left, known, fn_return16)
                || (!matches!(op, PyBinOp::Shl | PyBinOp::Shr | PyBinOp::Pow)
                    && expr_u16_known(right, known, fn_return16))
        }
        PyExprKind::Neg(inner) | PyExprKind::Invert(inner) => {
            expr_u16_known(inner, known, fn_return16)
        }
        PyExprKind::Call { func, .. } => match &func.kind {
            PyExprKind::Name(name) => fn_return16.contains(name),
            _ => false,
        },
        _ => false,
    }
}

/// Collect names assigned an obviously-u16 value in a statement
/// list (recursing into if/while/for, not into defs), until no
/// new name appears: `x = 1000` then `y = x + 1` marks both.
fn scan_u16_assignments(
    stmts: &[PyStmt],
    known: &mut HashSet<String>,
    fn_return16: &HashSet<String>,
) {
    loop {
        let before = known.len();
        scan_u16_assignments_once(stmts, known, fn_return16);
        if known.len() == before {
            break;
        }
    }
}

fn scan_u16_assignments_once(
    stmts: &[PyStmt],
    known: &mut HashSet<String>,
    fn_return16: &HashSet<String>,
) {
    for stmt in stmts {
        match &stmt.kind {
            PyStmtKind::Assign { name, expr } => {
                if expr_u16_known(expr, known, fn_return16) {
                    known.insert(name.clone());
                }
            }
            PyStmtKind::For { var, iter, body } => {
                if let PyExprKind::Call { func, args, .. } = &iter.kind {
                    if matches!(&func.kind, PyExprKind::Name(n) if n == "range")
                        && args.iter().any(|arg| {
                            expr_u16_known(arg, known, fn_return16)
                                && const_eval(arg) != Some(256)
                        })
                    {
                        known.insert(var.clone());
                    }
                }
                scan_u16_assignments_once(body, known, fn_return16);
            }
            PyStmtKind::If { branches, els } => {
                for (_, body) in branches {
                    scan_u16_assignments_once(body, known, fn_return16);
                }
                scan_u16_assignments_once(els, known, fn_return16);
            }
            PyStmtKind::While { body, .. } => {
                scan_u16_assignments_once(body, known, fn_return16)
            }
            _ => {}
        }
    }
}

/// Does any return in this body obviously return a u16?
fn body_returns_u16(
    stmts: &[PyStmt],
    known: &HashSet<String>,
    fn_return16: &HashSet<String>,
) -> bool {
    stmts.iter().any(|stmt| match &stmt.kind {
        PyStmtKind::Return(Some(expr)) => {
            expr_u16_known(expr, known, fn_return16)
        }
        PyStmtKind::If { branches, els } => {
            branches
                .iter()
                .any(|(_, body)| body_returns_u16(body, known, fn_return16))
                || body_returns_u16(els, known, fn_return16)
        }
        PyStmtKind::While { body, .. } | PyStmtKind::For { body, .. } => {
            body_returns_u16(body, known, fn_return16)
        }
        _ => false,
    })
}

fn translate(stmts: &[PyStmt]) -> Result<Program, String> {
    let mut translator = Translator {
        functions: HashMap::new(),
        arrays: HashMap::new(),
        hidden_counter: 0,
        pins: HashMap::new(),
        adcs: HashMap::new(),
        pwms: HashMap::new(),
        uarts: HashMap::new(),
        adc_channels: Vec::new(),
        pwm_channels: Vec::new(),
        pwm_config: None,
        uart_config: None,
        digital_pins: Vec::new(),
        declared: HashSet::new(),
        vars16: HashSet::new(),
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
            PyStmtKind::Def {
                name,
                params,
                param16,
                defaults,
                return16,
                decorators,
                ..
            } => {
                if !decorators.is_empty() {
                    return Err(err(
                        stmt.line,
                        "@property/@name.setter only go on methods \
                         inside a class, not on a top-level def",
                    ));
                }
                // Generated names (imported modules, class
                // methods) carry the reserved prefixes on purpose.
                if !name.starts_with("__mod_") && !name.starts_with("__cls_") {
                    check_user_name(name, stmt.line)?;
                }
                for param in params {
                    check_user_name(param, stmt.line)?;
                }
                if translator.functions.contains_key(name) {
                    return Err(err(
                        stmt.line,
                        format!("function '{name}' is already defined"),
                    ));
                }
                translator.functions.insert(
                    name.clone(),
                    FnSig {
                        params: params.clone(),
                        param16: param16.clone(),
                        defaults: defaults.clone(),
                        return16: *return16,
                    },
                );
                defs.push(stmt);
            }
            PyStmtKind::Import(import) => final_imports.apply(import, stmt.line)?,
            _ => {}
        }
    }
    check_recursion(&defs)?;

    // Infer u16 returns for defs without a `-> u16` annotation:
    // a return of an obviously-u16 value (literal past 255,
    // u16(...), read_u16(), a u16 global/parameter/local, or a
    // call to a u16-returning function) makes the function
    // return u16. Passes repeat so chains of calls resolve.
    let mut global16 = HashSet::new();
    scan_u16_assignments(stmts, &mut global16, &HashSet::new());
    loop {
        let fn_return16: HashSet<String> = translator
            .functions
            .iter()
            .filter(|(_, sig)| sig.return16)
            .map(|(name, _)| name.clone())
            .collect();
        let mut changed = false;
        for stmt in &defs {
            let PyStmtKind::Def {
                name,
                params,
                param16,
                body,
                ..
            } = &stmt.kind
            else {
                unreachable!("defs only holds Def statements")
            };
            if translator.functions[name].return16 {
                continue;
            }
            let mut known = global16.clone();
            for (param, is16) in params.iter().zip(param16) {
                if *is16 {
                    known.insert(param.clone());
                }
            }
            scan_u16_assignments(body, &mut known, &fn_return16);
            if body_returns_u16(body, &known, &fn_return16) {
                translator.functions.get_mut(name).unwrap().return16 = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    let mut globals = HashSet::new();
    collect_globals(stmts, &mut globals);
    // A pin name is not a variable global, even though collect_globals
    // saw the assignment; functions resolve pins through the pin map.
    // (Removed after main translation, once pins are known.)

    // Main first, in source order, so undefined-variable and
    // use-before-import errors point at the real line.
    let mut main_scope = Scope {
        in_function: false,
        function_name: None,
        params: HashSet::new(),
        params16: HashSet::new(),
        return16: false,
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
    for uart_name in translator.uarts.keys() {
        globals.remove(uart_name);
    }
    // Lists stay in globals: functions may index a top-level
    // list, and availability is how that is checked.

    // Then each function body, with globals and the final imports
    // visible, and a private copy of the pin map (a pin created
    // inside one function does not leak into the next).
    let main_pins = translator.pins.clone();
    let main_adcs = translator.adcs.clone();
    let main_pwms = translator.pwms.clone();
    let main_uarts = translator.uarts.clone();
    let mut functions = Vec::new();
    for stmt in defs {
        let PyStmtKind::Def {
            name,
            params,
            param16,
            body,
            ..
        } = &stmt.kind
        else {
            unreachable!("defs only holds Def statements")
        };
        let sig = translator.functions[name].clone();
        translator.pins = main_pins.clone();
        translator.adcs = main_adcs.clone();
        translator.pwms = main_pwms.clone();
        translator.uarts = main_uarts.clone();
        translator.imports = final_imports.clone();
        let mut scope = Scope {
            in_function: true,
            function_name: Some(name.clone()),
            params: params.iter().cloned().collect(),
            params16: params
                .iter()
                .zip(param16)
                .filter(|(_, is16)| **is16)
                .map(|(param, _)| param.clone())
                .collect(),
            return16: sig.return16,
            available: globals.clone(),
            active_for: Vec::new(),
            loop_depth: 0,
        };
        let body = translator.block(body, &mut scope, false)?;
        functions.push(Function {
            name: name.clone(),
            params: params.clone(),
            param16: param16.clone(),
            return16: sig.return16,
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

    // One-time UART setup at the very start of main, when a
    // UART was created or print fixed the default. Programs
    // without either get no setup statement, so their .hex is
    // unchanged.
    if let Some(config) = translator.uart_config {
        body.insert(
            0,
            Stmt::UartSetup {
                spbrg: config.spbrg,
                brgh: config.brgh,
                baud_requested: config.baud_requested,
                baud_actual: config.baud_actual,
            },
        );
    }

    Ok(Program { body, functions })
}

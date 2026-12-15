//! Recursive-descent parser: tokens in, AST out.
//!
//! The syntax is BDFD-style: `$function[field;field]`, fields split by
//! `;`, statements separated by whitespace. There is no `fn main()`
//! wrapper: top-level statements run in order from reset.
//!
//! Grammar:
//!   program := (stmt | fn_def)*
//!   fn_def  := "$fn" "[" name (";" param)* ";" stmt* "]"
//!              (top level only; may appear before or after its calls)
//!   stmt    := "$pinMode" "[" pin ";" ("output" | "input") "]"
//!            | "$setPin"  "[" pin ";" ("0" | "1") "]"
//!            | "$delay"   "[" number "]"
//!            | "$let"     "[" name ";" expr "]"
//!            | "$set"     "[" name ";" expr "]"
//!            | "$if"      "[" cond ";" stmt* (";" stmt*)? "]"
//!            | "$while"   "[" cond ";" stmt* "]"
//!            | "$for"     "[" name ";" expr ";" expr ";" stmt* "]"
//!            | "$call"    "[" name (";" expr)* "]"
//!            | "$return"  "[" expr? "]"   (inside $fn only)
//!   pin     := "RB" digit | "RC" digit | "RD" digit   (digit 0..7)
//!   expr    := number
//!            | "$get" "[" name "]"
//!            | "$getPin" "[" pin "]"
//!            | "$sum" "[" expr ";" expr "]"
//!            | "$sub" "[" expr ";" expr "]"
//!            | "$call" "[" name (";" expr)* "]"
//!   cond    := "true" | "false" | expr cmp expr
//!   cmp     := "==" | "!=" | "<" | ">" | "<=" | ">="
//!
//! Nested blocks need no special field-splitting pass: a nested
//! `$if[...]` consumes its own brackets and semicolons while parsing,
//! so a `;` seen at statement level always belongs to the enclosing
//! `$if` / `$while` field list.
//!
//! The parser also tracks declared variables (flat scope, declaration
//! order = source order) so undefined-variable and redeclaration
//! errors carry line numbers. Function parameters count as declared
//! only while their body is being parsed; a `$let` inside a function
//! declares a global, visible from that point on. Calls are recorded
//! and validated after the whole program is parsed, so a function may
//! be called before its definition appears; that final pass also
//! rejects recursion (parameters live in static slots, so a function
//! cannot call itself, directly or through others).

use std::collections::{HashMap, HashSet};

use crate::ast::{BinOp, CmpOp, Cond, Expr, Function, Pin, Port, Program, Stmt};
use crate::lexer::{Spanned, Token};

const STATEMENT_FUNCTIONS: [&str; 11] = [
    "pinMode", "setPin", "delay", "let", "set", "if", "while", "for", "fn", "call",
    "return",
];
const EXPRESSION_FUNCTIONS: [&str; 5] = ["get", "getPin", "sum", "sub", "call"];

/// One `$call[...]` site, recorded during parsing and validated once
/// every `$fn` definition is known.
struct CallSite {
    /// The function containing the call, or `None` for main code.
    caller: Option<String>,
    callee: String,
    argc: usize,
    line: usize,
}

pub fn parse(tokens: Vec<Spanned>) -> Result<Program, String> {
    let mut parser = Parser {
        tokens,
        pos: 0,
        declared: HashSet::new(),
        for_vars: Vec::new(),
        functions: Vec::new(),
        calls: Vec::new(),
        in_function: None,
    };
    let body = parser.parse_top_level()?;
    parser.validate_calls()?;
    Ok(Program {
        body,
        functions: parser.functions,
    })
}

/// "RB0".."RB7", "RC0".."RC7", "RD0".."RD7" -> Pin, anything else
/// (RA0, RB8, RX1, ...) -> None.
pub fn pin_from_name(name: &str) -> Option<Pin> {
    let mut chars = name.chars();
    if chars.next()? != 'R' {
        return None;
    }
    let port = match chars.next()? {
        'B' => Port::B,
        'C' => Port::C,
        'D' => Port::D,
        _ => return None,
    };
    let bit = chars.next()?.to_digit(8)? as u8;
    if chars.next().is_some() {
        return None;
    }
    Some(Pin { port, bit })
}

struct Parser {
    tokens: Vec<Spanned>,
    pos: usize,
    declared: HashSet<String>,
    /// Variables of the `$for` loops currently being parsed, outermost
    /// first. A nested `$for` may not reuse an enclosing loop's
    /// variable: both loops would fight over the same counter.
    for_vars: Vec<String>,
    /// `$fn` definitions collected so far, in source order.
    functions: Vec<Function>,
    /// Every `$call[...]` seen, validated at the end of parsing.
    calls: Vec<CallSite>,
    /// Name of the function whose body is being parsed, if any.
    /// Gates `$return` and labels call sites with their caller.
    in_function: Option<String>,
}

impl Parser {
    fn peek(&self) -> &Token {
        &self.tokens[self.pos].token
    }

    fn peek_at(&self, offset: usize) -> &Token {
        let index = (self.pos + offset).min(self.tokens.len() - 1);
        &self.tokens[index].token
    }

    fn line(&self) -> usize {
        self.tokens[self.pos].line
    }

    fn advance(&mut self) -> Spanned {
        let spanned = self.tokens[self.pos].clone();
        if self.pos < self.tokens.len() - 1 {
            self.pos += 1;
        }
        spanned
    }

    fn describe(token: &Token) -> String {
        match token {
            Token::Func(name) => format!("${name}"),
            Token::Ident(name) => format!("'{name}'"),
            Token::Number(value) => format!("number {value}"),
            Token::LBracket => "'['".to_string(),
            Token::RBracket => "']'".to_string(),
            Token::Semicolon => "';'".to_string(),
            Token::EqEq => "'=='".to_string(),
            Token::NotEq => "'!='".to_string(),
            Token::Lt => "'<'".to_string(),
            Token::Gt => "'>'".to_string(),
            Token::LtEq => "'<='".to_string(),
            Token::GtEq => "'>='".to_string(),
            Token::Eof => "end of file".to_string(),
        }
    }

    /// Top level: statements and `$fn` definitions until end of
    /// file. A stray `]` or `;` here is an error, not a terminator.
    /// Definitions are collected separately: main execution skips
    /// over them wherever they appear.
    fn parse_top_level(&mut self) -> Result<Vec<Stmt>, String> {
        let mut stmts = Vec::new();
        while *self.peek() != Token::Eof {
            if matches!(self.peek(), Token::Func(name) if name == "fn") {
                self.parse_fn_definition()?;
            } else {
                stmts.push(self.parse_stmt()?);
            }
        }
        Ok(stmts)
    }

    /// `$fn[nombre;param1;param2;body]` — first field is the name,
    /// last field is the body, fields between are parameter names.
    /// A field that is a bare identifier followed by `;` is a
    /// parameter; the body field is a statement sequence (possibly
    /// empty), so it starts with a `$function` or ends the call.
    fn parse_fn_definition(&mut self) -> Result<(), String> {
        let line = self.line();
        self.advance(); // $fn
        self.expect_open("fn", line)?;
        let name = self.parse_function_name()?;
        if STATEMENT_FUNCTIONS.contains(&name.as_str())
            || EXPRESSION_FUNCTIONS.contains(&name.as_str())
        {
            return Err(format!(
                "line {line}: '{name}' is a built-in function and \
                 cannot be redefined with $fn"
            ));
        }
        if self.functions.iter().any(|f| f.name == name) {
            return Err(format!(
                "line {line}: function '{name}' is already defined"
            ));
        }
        self.expect_semi("fn", line, "$fn[nombre;param;body]")?;

        let mut params: Vec<String> = Vec::new();
        while let Token::Ident(param) = self.peek().clone() {
            if *self.peek_at(1) != Token::Semicolon {
                break;
            }
            let param_line = self.line();
            self.advance(); // parameter name
            self.advance(); // ';'
            validate_name(&param, param_line, "parameter")?;
            if params.contains(&param) {
                return Err(format!(
                    "line {param_line}: duplicate parameter '{param}' \
                     in function '{name}'"
                ));
            }
            params.push(param);
        }

        // Parameters are declared only for the body. A parameter that
        // shadows an existing global is fine (codegen gives it its
        // own slot); one that does not is removed again afterwards,
        // so main code cannot read it. A `$let` inside the body, by
        // contrast, declares a global and stays declared.
        let added: Vec<String> = params
            .iter()
            .filter(|param| !self.declared.contains(*param))
            .cloned()
            .collect();
        for param in &params {
            self.declared.insert(param.clone());
        }
        self.in_function = Some(name.clone());
        let body = self.parse_block();
        self.in_function = None;
        for param in &added {
            self.declared.remove(param);
        }
        let body = body?;
        self.expect_close("fn", line, "$fn[nombre;param;body]")?;
        self.functions.push(Function {
            name,
            params,
            body,
            line,
        });
        Ok(())
    }

    /// The name field of a `$fn[...]` definition.
    fn parse_function_name(&mut self) -> Result<String, String> {
        match self.advance() {
            Spanned { token: Token::Ident(name), line } => {
                validate_name(&name, line, "function")?;
                Ok(name)
            }
            other => Err(format!(
                "line {}: expected a function name in $fn, found {}",
                other.line,
                Self::describe(&other.token)
            )),
        }
    }

    /// After the whole program is parsed: every `$call` must name a
    /// defined function with the right number of arguments, and the
    /// call graph must be acyclic. Parameters live in static slots,
    /// so recursion — direct or mutual — would overwrite the
    /// caller's own parameters.
    fn validate_calls(&self) -> Result<(), String> {
        let signatures: HashMap<&str, usize> = self
            .functions
            .iter()
            .map(|f| (f.name.as_str(), f.params.len()))
            .collect();
        for call in &self.calls {
            match signatures.get(call.callee.as_str()) {
                None => {
                    return Err(format!(
                        "line {}: undefined function '{}' \
                         (define it with $fn[{};...])",
                        call.line, call.callee, call.callee
                    ));
                }
                Some(&expected) if expected != call.argc => {
                    return Err(format!(
                        "line {}: function '{}' expects {} argument(s), got {}",
                        call.line, call.callee, expected, call.argc
                    ));
                }
                _ => {}
            }
        }

        // Cycle detection over function -> function edges (calls
        // from main cannot be part of a cycle). Depth-first search
        // keeping the current path so the error can name the cycle.
        let mut edges: HashMap<&str, Vec<(&str, usize)>> = HashMap::new();
        for call in &self.calls {
            if let Some(caller) = &call.caller {
                edges
                    .entry(caller.as_str())
                    .or_default()
                    .push((call.callee.as_str(), call.line));
            }
        }
        #[derive(Clone, Copy, PartialEq)]
        enum Mark {
            Visiting,
            Done,
        }
        fn visit<'a>(
            node: &'a str,
            edges: &HashMap<&'a str, Vec<(&'a str, usize)>>,
            marks: &mut HashMap<&'a str, Mark>,
            path: &mut Vec<&'a str>,
        ) -> Result<(), String> {
            marks.insert(node, Mark::Visiting);
            path.push(node);
            if let Some(outgoing) = edges.get(node) {
                for &(next, line) in outgoing {
                    match marks.get(next) {
                        Some(Mark::Visiting) => {
                            let start = path.iter().position(|n| *n == next).unwrap();
                            let mut cycle: Vec<&str> = path[start..].to_vec();
                            cycle.push(next);
                            return Err(format!(
                                "line {line}: recursion is not supported: {}",
                                cycle.join(" -> ")
                            ));
                        }
                        Some(Mark::Done) => {}
                        None => visit(next, edges, marks, path)?,
                    }
                }
            }
            path.pop();
            marks.insert(node, Mark::Done);
            Ok(())
        }
        let mut marks: HashMap<&str, Mark> = HashMap::new();
        let mut path: Vec<&str> = Vec::new();
        for function in &self.functions {
            if !marks.contains_key(function.name.as_str()) {
                visit(&function.name, &edges, &mut marks, &mut path)?;
            }
        }
        Ok(())
    }

    /// A block inside an `$if` / `$while` / `$for` field: statements until the
    /// field separator `;`, the closing `]`, or end of file (the
    /// caller reports the unclosed bracket). The terminator is not
    /// consumed. Nested calls consume their own `;` and `]`, so this
    /// stops exactly at this level's field boundary.
    fn parse_block(&mut self) -> Result<Vec<Stmt>, String> {
        let mut stmts = Vec::new();
        loop {
            match self.peek() {
                Token::Semicolon | Token::RBracket | Token::Eof => return Ok(stmts),
                _ => stmts.push(self.parse_stmt()?),
            }
        }
    }

    fn parse_stmt(&mut self) -> Result<Stmt, String> {
        let (name, line) = match self.peek().clone() {
            Token::Func(name) => {
                let line = self.line();
                self.advance();
                (name, line)
            }
            other => {
                return Err(format!(
                    "line {}: expected a $function[...] statement, found {}",
                    self.line(),
                    Self::describe(&other)
                ));
            }
        };

        // $call is both a statement and an expression; the other
        // expression functions are not statements.
        if EXPRESSION_FUNCTIONS.contains(&name.as_str())
            && !STATEMENT_FUNCTIONS.contains(&name.as_str())
        {
            return Err(format!(
                "line {line}: ${name}[...] is an expression, not a statement"
            ));
        }
        if !STATEMENT_FUNCTIONS.contains(&name.as_str()) {
            return Err(format!("line {line}: unknown function ${name}"));
        }
        self.expect_open(&name, line)?;

        match name.as_str() {
            "pinMode" => {
                let pin = self.parse_pin(&name)?;
                self.expect_semi(&name, line, "$pinMode[pin;output]")?;
                let output = match self.advance() {
                    Spanned { token: Token::Ident(mode), .. } if mode == "output" => true,
                    Spanned { token: Token::Ident(mode), .. } if mode == "input" => false,
                    other => {
                        return Err(format!(
                            "line {}: expected 'output' or 'input' in $pinMode, found {}",
                            other.line,
                            Self::describe(&other.token)
                        ));
                    }
                };
                self.expect_close(&name, line, "$pinMode[pin;output]")?;
                Ok(Stmt::PinMode { pin, output })
            }
            "setPin" => {
                let pin = self.parse_pin(&name)?;
                self.expect_semi(&name, line, "$setPin[pin;1]")?;
                let value = match self.advance() {
                    Spanned { token: Token::Number(value), line: value_line } => {
                        if value > 1 {
                            return Err(format!(
                                "line {value_line}: $setPin only accepts 0 or 1, found {value}"
                            ));
                        }
                        value
                    }
                    other => {
                        return Err(format!(
                            "line {}: expected literal 0 or 1 in $setPin, found {}",
                            other.line,
                            Self::describe(&other.token)
                        ));
                    }
                };
                self.expect_close(&name, line, "$setPin[pin;1]")?;
                Ok(Stmt::PinWrite { pin, value })
            }
            "delay" => {
                let ms = match self.advance() {
                    Spanned { token: Token::Number(ms), .. } => ms,
                    other => {
                        return Err(format!(
                            "line {}: expected a millisecond count in $delay, found {}",
                            other.line,
                            Self::describe(&other.token)
                        ));
                    }
                };
                self.expect_close(&name, line, "$delay[500]")?;
                Ok(Stmt::Delay { ms })
            }
            "let" => {
                let var = self.parse_var_name(&name)?;
                if self.declared.contains(&var) {
                    return Err(format!(
                        "line {line}: variable '{var}' is already declared"
                    ));
                }
                // Declared before the initializer is parsed, matching
                // codegen, which allocates the slot first.
                self.declared.insert(var.clone());
                self.expect_semi(&name, line, "$let[x;5]")?;
                let init = self.parse_expr()?;
                self.expect_close(&name, line, "$let[x;5]")?;
                Ok(Stmt::Let { name: var, init: Some(init) })
            }
            "set" => {
                let var = self.parse_var_name(&name)?;
                if !self.declared.contains(&var) {
                    return Err(format!(
                        "line {line}: undefined variable '{var}' \
                         (declare it with $let[{var};0] first)"
                    ));
                }
                self.expect_semi(&name, line, "$set[x;5]")?;
                let expr = self.parse_expr()?;
                self.expect_close(&name, line, "$set[x;5]")?;
                Ok(Stmt::Assign { name: var, expr })
            }
            "if" => {
                let cond = self.parse_cond()?;
                self.expect_semi(&name, line, "$if[cond;then;else]")?;
                let then = self.parse_block()?;
                let els = if *self.peek() == Token::Semicolon {
                    self.advance();
                    self.parse_block()?
                } else {
                    Vec::new()
                };
                self.expect_close(&name, line, "$if[cond;then;else]")?;
                Ok(Stmt::If { cond, then, els })
            }
            "while" => {
                let cond = self.parse_cond()?;
                self.expect_semi(&name, line, "$while[cond;body]")?;
                let body = self.parse_block()?;
                self.expect_close(&name, line, "$while[cond;body]")?;
                Ok(Stmt::While { cond, body })
            }
            "for" => {
                let var = self.parse_var_name(&name)?;
                if self.for_vars.contains(&var) {
                    return Err(format!(
                        "line {line}: variable '{var}' is already used by \
                         an enclosing $for loop"
                    ));
                }
                self.expect_semi(&name, line, "$for[i;inicio;fin;body]")?;
                let start = self.parse_expr()?;
                self.expect_semi(&name, line, "$for[i;inicio;fin;body]")?;
                let end = self.parse_expr()?;
                self.expect_semi(&name, line, "$for[i;inicio;fin;body]")?;
                // Auto-declare the counter if it is new, after the
                // bounds are parsed (so $get[i] in a bound still needs
                // a previous $let) and before the body (so the body
                // can read it). An existing variable is reused as-is.
                self.declared.insert(var.clone());
                self.for_vars.push(var.clone());
                let body = self.parse_block();
                self.for_vars.pop();
                let body = body?;
                self.expect_close(&name, line, "$for[i;inicio;fin;body]")?;
                Ok(Stmt::For { var, start, end, body })
            }
            "fn" => Err(format!(
                "line {line}: $fn[...] definitions are only allowed \
                 at the top level"
            )),
            "call" => {
                let (callee, args) = self.parse_call_fields(line)?;
                Ok(Stmt::Call {
                    name: callee,
                    args,
                    line,
                })
            }
            "return" => {
                if self.in_function.is_none() {
                    return Err(format!(
                        "line {line}: $return[...] can only be used \
                         inside a $fn[...] function"
                    ));
                }
                if *self.peek() == Token::RBracket {
                    self.advance();
                    return Ok(Stmt::Return { expr: None, line });
                }
                let expr = self.parse_expr()?;
                self.expect_close(&name, line, "$return[expr]")?;
                Ok(Stmt::Return {
                    expr: Some(expr),
                    line,
                })
            }
            _ => unreachable!("statement functions are checked above"),
        }
    }

    fn parse_expr(&mut self) -> Result<Expr, String> {
        match self.peek().clone() {
            Token::Number(value) => {
                let line = self.line();
                self.advance();
                if value > 255 {
                    return Err(format!(
                        "line {line}: literal {value} does not fit in u8 (0..=255)"
                    ));
                }
                Ok(Expr::Lit(value))
            }
            Token::Func(name) => {
                let line = self.line();
                self.advance();
                if STATEMENT_FUNCTIONS.contains(&name.as_str())
                    && !EXPRESSION_FUNCTIONS.contains(&name.as_str())
                {
                    return Err(format!(
                        "line {line}: ${name}[...] is a statement, not an expression"
                    ));
                }
                if !EXPRESSION_FUNCTIONS.contains(&name.as_str()) {
                    return Err(format!("line {line}: unknown function ${name}"));
                }
                self.expect_open(&name, line)?;
                match name.as_str() {
                    "get" => {
                        let var = self.parse_var_name(&name)?;
                        if !self.declared.contains(&var) {
                            return Err(format!(
                                "line {line}: undefined variable '{var}' \
                                 (declare it with $let[{var};0] first)"
                            ));
                        }
                        self.expect_close(&name, line, "$get[x]")?;
                        Ok(Expr::Var(var))
                    }
                    "getPin" => {
                        let pin = self.parse_pin(&name)?;
                        self.expect_close(&name, line, "$getPin[pin]")?;
                        Ok(Expr::PinRead(pin))
                    }
                    "sum" | "sub" => {
                        let op = if name == "sum" { BinOp::Add } else { BinOp::Sub };
                        let shape = if name == "sum" { "$sum[a;b]" } else { "$sub[a;b]" };
                        let left = self.parse_expr()?;
                        self.expect_semi(&name, line, shape)?;
                        let right = self.parse_expr()?;
                        self.expect_close(&name, line, shape)?;
                        Ok(Expr::Bin(Box::new(left), op, Box::new(right)))
                    }
                    "call" => {
                        let (callee, args) = self.parse_call_fields(line)?;
                        Ok(Expr::Call {
                            name: callee,
                            args,
                            line,
                        })
                    }
                    _ => unreachable!("expression functions are checked above"),
                }
            }
            Token::Ident(name) => Err(format!(
                "line {}: unexpected '{name}' in expression \
                 (read a variable with $get[{name}])",
                self.line()
            )),
            other => Err(format!(
                "line {}: expected an expression, found {}",
                self.line(),
                Self::describe(&other)
            )),
        }
    }

    fn parse_cond(&mut self) -> Result<Cond, String> {
        // Bare true/false, but only when the field ends right after;
        // anything else goes through the comparison path and errors.
        if let Token::Ident(word) = self.peek() {
            if (word == "true" || word == "false")
                && *self.peek_at(1) == Token::Semicolon
            {
                let value = word == "true";
                self.advance();
                return Ok(if value { Cond::True } else { Cond::False });
            }
        }
        let left = self.parse_expr()?;
        let op = match self.peek() {
            Token::EqEq => CmpOp::Eq,
            Token::NotEq => CmpOp::Ne,
            Token::Lt => CmpOp::Lt,
            Token::Gt => CmpOp::Gt,
            Token::LtEq => CmpOp::Le,
            Token::GtEq => CmpOp::Ge,
            other => {
                return Err(format!(
                    "line {}: expected a comparison (==, !=, <, >, <=, >=) \
                     in condition, found {}",
                    self.line(),
                    Self::describe(other)
                ));
            }
        };
        self.advance();
        let right = self.parse_expr()?;
        Ok(Cond::Cmp(left, op, right))
    }

    /// Fields of a `$call[...]` after the opening bracket:
    /// `nombre` then one `;expr` per argument, then `]`. Records the
    /// call site for the end-of-parse validation (the function may
    /// not be defined yet at this point in the source).
    fn parse_call_fields(&mut self, line: usize) -> Result<(String, Vec<Expr>), String> {
        let callee = match self.advance() {
            Spanned { token: Token::Ident(name), .. } => name,
            other => {
                return Err(format!(
                    "line {}: expected a function name in $call, found {}",
                    other.line,
                    Self::describe(&other.token)
                ));
            }
        };
        let mut args = Vec::new();
        loop {
            match self.peek() {
                Token::RBracket => {
                    self.advance();
                    break;
                }
                Token::Semicolon => {
                    self.advance();
                    args.push(self.parse_expr()?);
                }
                Token::Eof => return Err(unclosed("call", line)),
                other => {
                    return Err(format!(
                        "line {}: expected ';' or ']' in $call[...], found {}",
                        self.line(),
                        Self::describe(other)
                    ));
                }
            }
        }
        self.calls.push(CallSite {
            caller: self.in_function.clone(),
            callee: callee.clone(),
            argc: args.len(),
            line,
        });
        Ok((callee, args))
    }

    fn parse_pin(&mut self, func: &str) -> Result<Pin, String> {
        match self.advance() {
            Spanned { token: Token::Ident(name), line } => {
                pin_from_name(&name).ok_or_else(|| {
                    format!(
                        "line {line}: bad pin name '{name}' in ${func} \
                         (expected RB0..RB7, RC0..RC7 or RD0..RD7)"
                    )
                })
            }
            other => Err(format!(
                "line {}: expected a pin name like RB0, RC0 or RD0 in \
                 ${func}, found {}",
                other.line,
                Self::describe(&other.token)
            )),
        }
    }

    fn parse_var_name(&mut self, func: &str) -> Result<String, String> {
        match self.advance() {
            Spanned { token: Token::Ident(name), line } => {
                validate_name(&name, line, "variable")?;
                Ok(name)
            }
            other => Err(format!(
                "line {}: expected a variable name in ${func}, found {}",
                other.line,
                Self::describe(&other.token)
            )),
        }
    }

    fn expect_open(&mut self, func: &str, func_line: usize) -> Result<(), String> {
        if *self.peek() == Token::LBracket {
            self.advance();
            Ok(())
        } else {
            Err(format!(
                "line {func_line}: expected '[' after ${func}, found {}",
                Self::describe(self.peek())
            ))
        }
    }

    /// Consume the `;` between fields. `]` here means too few fields,
    /// end of file means the bracket was never closed.
    fn expect_semi(&mut self, func: &str, func_line: usize, shape: &str) -> Result<(), String> {
        match self.peek() {
            Token::Semicolon => {
                self.advance();
                Ok(())
            }
            Token::RBracket => Err(format!(
                "line {}: wrong number of fields in ${func}[...], expected {shape}",
                self.line()
            )),
            Token::Eof => Err(unclosed(func, func_line)),
            other => Err(format!(
                "line {}: expected ';' between fields in ${func}[...], found {}",
                self.line(),
                Self::describe(other)
            )),
        }
    }

    /// Consume the closing `]`. `;` here means too many fields,
    /// end of file means the bracket was never closed.
    fn expect_close(&mut self, func: &str, func_line: usize, shape: &str) -> Result<(), String> {
        match self.peek() {
            Token::RBracket => {
                self.advance();
                Ok(())
            }
            Token::Semicolon => Err(format!(
                "line {}: wrong number of fields in ${func}[...], expected {shape}",
                self.line()
            )),
            Token::Eof => Err(unclosed(func, func_line)),
            other => Err(format!(
                "line {}: expected ']' to close ${func}[...], found {}",
                self.line(),
                Self::describe(other)
            )),
        }
    }
}

fn unclosed(func: &str, func_line: usize) -> String {
    format!("line {func_line}: unclosed bracket: ${func}[...] is missing its ']'")
}

/// Keywords and pin names cannot name variables, parameters or
/// functions: `$let[true;1]`, `$fn[RB0;...]` and friends are errors.
fn validate_name(name: &str, line: usize, kind: &str) -> Result<(), String> {
    if ["true", "false", "output", "input"].contains(&name)
        || pin_from_name(name).is_some()
    {
        return Err(format!(
            "line {line}: '{name}' cannot be used as a {kind} name"
        ));
    }
    Ok(())
}

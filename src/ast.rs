//! Abstract syntax tree: what the parser produces and codegen walks.

/// One of the digital ports the language can drive. PORTA/PORTE are
/// left out on purpose: on the 16F877A they are tied to the ADC and
/// the parallel slave port, so they need extra setup first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Port {
    B,
    C,
    D,
}

impl Port {
    /// File-register address of PORTx (bank 0). TRISx is the same
    /// 7-bit `f` with RP0 = 1 (0x86 / 0x87 / 0x88).
    pub fn addr(self) -> u8 {
        match self {
            Port::B => 0x06,
            Port::C => 0x07,
            Port::D => 0x08,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Port::B => "PORTB",
            Port::C => "PORTC",
            Port::D => "PORTD",
        }
    }

    pub fn tris_name(self) -> &'static str {
        match self {
            Port::B => "TRISB",
            Port::C => "TRISC",
            Port::D => "TRISD",
        }
    }

    pub fn letter(self) -> char {
        match self {
            Port::B => 'B',
            Port::C => 'C',
            Port::D => 'D',
        }
    }
}

/// A single pin, e.g. `RD0` is `Pin { port: Port::D, bit: 0 }`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pin {
    pub port: Port,
    pub bit: u8,
}

impl Pin {
    /// Source-level name, e.g. "RD0".
    pub fn name(self) -> String {
        format!("R{}{}", self.port.letter(), self.bit)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Lit(u32),
    Var(String),
    /// `boton.value()` — reads a pin as 0 or 1.
    PinRead(Pin),
    Bin(Box<Expr>, BinOp, Box<Expr>),
    /// `doble(2)` as an expression: evaluates to the return
    /// value the function leaves in W.
    Call {
        name: String,
        args: Vec<Expr>,
        line: usize,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BinOp {
    Add,
    Sub,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Cond {
    True,
    False,
    Cmp(Expr, CmpOp, Expr),
    /// `a and b` in a condition. Codegen short-circuits: when the
    /// left side is false it jumps straight out, so the right side
    /// (a pin read, a call) is never evaluated.
    And(Box<Cond>, Box<Cond>),
    /// `a or b` in a condition, short-circuiting the same way:
    /// a true left side skips the right side entirely.
    Or(Box<Cond>, Box<Cond>),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CmpOp {
    Eq, // ==
    Ne, // !=
    Lt, // <
    Gt, // >
    Le, // <=
    Ge, // >=
}

#[derive(Debug, Clone, PartialEq)]
pub enum Stmt {
    /// `x = expr` declaring a variable (init is optional in the
    /// AST; defaults to 0)
    Let { name: String, init: Option<Expr> },
    /// `x = expr` assigning an existing variable
    Assign { name: String, expr: Expr },
    /// `Pin("RD0", Pin.OUT)` / `Pin("RB1", Pin.IN)`
    PinMode { pin: Pin, output: bool },
    /// `led.on()` / `led.off()` (value is 0 or 1)
    PinWrite { pin: Pin, value: u32 },
    /// `time.sleep_ms(500)`
    Delay { ms: u32 },
    If {
        cond: Cond,
        then: Vec<Stmt>,
        els: Vec<Stmt>,
    },
    While { cond: Cond, body: Vec<Stmt> },
    /// `for i in range(start, end):` — `var` counts from `start` up to
    /// (not including) `end`, +1 per iteration. `end` is evaluated
    /// once, before the loop starts.
    For {
        var: String,
        start: Expr,
        end: Expr,
        body: Vec<Stmt>,
    },
    /// `parpadeo(3)` as a statement: the return value in W is
    /// discarded.
    Call {
        name: String,
        args: Vec<Expr>,
        line: usize,
    },
    /// `return expr` inside a `def` body. `None` is a bare `return`,
    /// which returns 0.
    Return { expr: Option<Expr>, line: usize },
    /// `break` — leave the innermost enclosing loop. The frontend
    /// rejects it outside a loop (a `def` body starts fresh, so a
    /// break there never reaches the caller's loop).
    Break { line: usize },
    /// `continue` — jump to the next iteration of the innermost
    /// loop: re-test the `while` condition, or run the `for`
    /// counter increment first and then re-test.
    Continue { line: usize },
}

/// A user function: `def nombre(param1, param2):`. Definitions
/// live at the top level only, but may appear anywhere there —
/// before or after the code that calls them. Parameters are u8
/// slots private to each function; variables assigned inside
/// inside the body are global, like everywhere else (flat scope).
#[derive(Debug, Clone, PartialEq)]
pub struct Function {
    pub name: String,
    pub params: Vec<String>,
    pub body: Vec<Stmt>,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Program {
    /// Top-level statements, run in order from reset. `def`
    /// definitions are not statements and never run inline; they are
    /// collected in `functions` and emitted after main.
    pub body: Vec<Stmt>,
    pub functions: Vec<Function>,
}

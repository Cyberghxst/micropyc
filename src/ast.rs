//! Abstract syntax tree: what the parser produces and codegen walks.

/// One of the digital ports the language can drive. PORTA/PORTE are
/// not digital here: on the 16F877A they are tied to the ADC (and
/// the parallel slave port), so they are only reachable through
/// [`AnalogPin`] / `machine.ADC`.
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

/// An analog input pin of the 16F877A ADC: AN0-AN7 on
/// RA0, RA1, RA2, RA3, RA5, RE0, RE1, RE2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnalogPin {
    /// ADC channel 0..=7 (the CHS bits in ADCON0).
    pub channel: u8,
    /// 7-bit file address of the TRIS register (TRISA = 0x05,
    /// TRISE = 0x09; both reached with RP0 = 1).
    pub tris_f: u8,
    /// Bit of the pin inside PORTA/PORTE (and its TRIS).
    pub bit: u8,
    /// Source-level name, e.g. "RA0".
    pub name: &'static str,
}

impl AnalogPin {
    pub fn tris_name(self) -> &'static str {
        if self.tris_f == 0x05 { "TRISA" } else { "TRISE" }
    }
}

/// A PWM output channel of the 16F877A: CCP1 on RC2 or CCP2 on
/// RC1. Both share Timer2, so both channels always run at the
/// same frequency; only the duty cycle is per-channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PwmChannel {
    /// CCP module number: 1 (RC2) or 2 (RC1).
    pub channel: u8,
    /// Bit of the pin inside PORTC/TRISC.
    pub bit: u8,
    /// Source-level name, "RC2" or "RC1".
    pub name: &'static str,
}

impl PwmChannel {
    /// File-register address of CCPRxL (bank 0): the top 8 bits
    /// of the 10-bit duty value.
    pub fn ccprl_addr(self) -> u8 {
        if self.channel == 1 { 0x15 } else { 0x1B }
    }

    pub fn ccprl_name(self) -> &'static str {
        if self.channel == 1 { "CCPR1L" } else { "CCPR2L" }
    }

    /// File-register address of CCPxCON (bank 0): PWM mode in the
    /// low nibble (1100), duty low bits in bits 5:4.
    pub fn ccpcon_addr(self) -> u8 {
        if self.channel == 1 { 0x17 } else { 0x1D }
    }

    pub fn ccpcon_name(self) -> &'static str {
        if self.channel == 1 { "CCP1CON" } else { "CCP2CON" }
    }
}

/// How a `duty_u16(...)` / `duty_u8(...)` value reaches the
/// hardware.
#[derive(Debug, Clone, PartialEq)]
pub enum PwmDuty {
    /// A compile-time duty, already scaled to the 10-bit hardware
    /// value: 0 = always off, `4 * (PR2 + 1)` = always on.
    Literal(u16),
    /// A runtime u8 (0..=255, e.g. an ADC reading or a loop
    /// counter), scaled by the `__pwm_scale_u8` subroutine to
    /// `round(value * (PR2 + 1) / 255)` in CCPRxL with the two
    /// low duty bits zero, so 0 is off and 255 is fully on.
    ScaledU8(Expr),
    /// A runtime u16 duty (0..=65535): scaled by its high byte
    /// (rounded to the nearest 256) through the same subroutine,
    /// so it has 256 levels like `duty_u8`; only a literal
    /// `duty_u16(...)` uses the full 10-bit hardware duty.
    ScaledU16(Expr16),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Lit(u32),
    Var(String),
    /// `button.value()` — reads a pin as 0 or 1.
    PinRead(Pin),
    /// `sensor.read()` — one ADC conversion, 0..=255 (the top
    /// 8 bits of the 10-bit result, left-justified in ADRESH).
    AdcRead(AnalogPin),
    Bin(Box<Expr>, BinOp, Box<Expr>),
    /// `~x` — bitwise invert inside the u8 width (255 - x).
    Invert(Box<Expr>),
    /// `x << n` / `x >> n` in u8: the result width is the
    /// left side's, so the count travels as a u16 expression
    /// (a u16 count is allowed; shifting by 8 or more gives
    /// 0, checked at runtime for a variable count).
    Shift {
        left: Box<Expr>,
        dir: ShiftDir,
        count: Box<Expr16>,
    },
    /// `data[i]` / `message[i]` — one element/character code
    /// of a fixed-size list/tuple/string.
    /// `name` is the array's base variable; codegen knows its
    /// bank-0 base address and adds the index through FSR/INDF
    /// (a literal index could be direct, but one path keeps the
    /// semantics identical). The frontend validates literal
    /// indices against the length; a variable index is NOT
    /// bounds-checked at runtime (documented behaviour).
    Index { name: String, index: Box<Expr> },
    /// `double(2)` as an expression: evaluates to the return
    /// value the function leaves in W.
    Call {
        name: String,
        args: Vec<CallArg>,
        line: usize,
    },
    /// `u8(counter)`: the low byte of a u16 value (explicit
    /// truncation; the frontend never narrows silently).
    LowByte(Box<Expr16>),
    /// `uart.any()` — 1 when a received byte is waiting in
    /// RCREG (PIR1.RCIF set), 0 otherwise. Never blocks.
    UartAny,
    /// `uart.readchar()` — block until a byte arrives and
    /// return its u8 code. Framing-error bytes are discarded
    /// and an overrun (OERR) is cleared by toggling CREN, so
    /// a noisy line cannot wedge the receiver forever.
    UartReadChar,
    /// Internal conditional value built by the frontend for
    /// padded f-string digits: evaluate `then` when `cond`
    /// holds, otherwise `els`; the result stays in W. This is
    /// not source-level ternary syntax.
    Select {
        cond: Box<Cond>,
        then: Box<Expr>,
        els: Box<Expr>,
    },
}

/// One argument of a user-function call: u8 parameters take a
/// plain expression, u16 parameters (annotated `x: u16`) take a
/// 16-bit expression. The frontend matches each argument to the
/// parameter width, promoting u8 values into u16 parameters.
#[derive(Debug, Clone, PartialEq)]
pub enum CallArg {
    U8(Expr),
    U16(Expr16),
}

/// A 16-bit unsigned expression (0..=65535). Codegen evaluates
/// it into a temporary pair of bank-0 bytes (low, high) carved
/// from the same scratch area the u8 temporaries use, two bytes
/// per nesting level. Arithmetic wraps modulo 65536, like the
/// hardware: 65535 + 1 = 0 and 0 - 1 = 65535.
#[derive(Debug, Clone, PartialEq)]
pub enum Expr16 {
    Lit(u16),
    /// A u16 variable/parameter: two contiguous bank-0 bytes,
    /// low first.
    Var(String),
    /// A u8 value promoted to u16 (high byte zero).
    FromU8(Box<Expr>),
    /// `sensor.read_u16()` — one ADC conversion, the full
    /// 10-bit result 0..=1023.
    AdcRead(AnalogPin),
    Bin(Box<Expr16>, BinOp, Box<Expr16>),
    /// `~counter` — bitwise invert inside the u16 width
    /// (65535 - counter).
    Invert(Box<Expr16>),
    /// `counter << n` / `counter >> n` in u16; shifting by
    /// 16 or more gives 0.
    Shift {
        left: Box<Expr16>,
        dir: ShiftDir,
        count: Box<Expr16>,
    },
    /// `counter * 3`: a small constant factor (0..=16) as
    /// repeated 16-bit addition of the operand, evaluated once.
    MulConst(Box<Expr16>, u16),
    /// A call to a function declared/inferred `-> u16`: the low
    /// byte returns in W, the high byte in a dedicated slot.
    Call {
        name: String,
        args: Vec<CallArg>,
        line: usize,
    },
}

/// Binary operators that work at both widths. `Mul`,
/// `FloorDiv` and `Mod` with two runtime operands go through
/// the shared `__mul16` / `__div16` shift subroutines (the
/// PIC16 has no multiply/divide instruction); division by
/// zero at runtime saturates the quotient to the width's
/// maximum and leaves the dividend as the remainder, so it
/// never hangs (a literal zero divisor is a compile error).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BinOp {
    Add,
    Sub,
    /// Bitwise `&`.
    And,
    /// Bitwise `|`.
    Or,
    /// Bitwise `^`.
    Xor,
    /// `*` variable by variable (wraps in the result width).
    Mul,
    /// `//` floor division (unsigned, so plain division).
    FloorDiv,
    /// `%` remainder.
    Mod,
}

/// Shift direction for `<<` / `>>` (logical shifts; the
/// values are unsigned, so zeros shift in).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ShiftDir {
    Left,
    Right,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Cond {
    True,
    False,
    Cmp(Expr, CmpOp, Expr),
    /// A 16-bit comparison: either side is u16 (the other side
    /// is promoted), compared high byte first, then low.
    Cmp16(Expr16, CmpOp, Expr16),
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
    /// `counter = 1000` declaring a u16 variable: two
    /// contiguous bank-0 bytes (low, high).
    Let16 { name: String, init: Option<Expr16> },
    /// `counter = expr` assigning an existing u16 variable or
    /// u16 parameter.
    Assign16 { name: String, expr: Expr16 },
    /// `data = [1, 2, 3]` / `message = "hello"` declaring a
    /// fixed-size list/tuple/string: one bank-0 byte per
    /// element/character, allocated contiguously in declaration
    /// order, initialised in order. (An empty string never
    /// reaches the AST: it has no allocation.)
    LetArray { name: String, inits: Vec<Expr> },
    /// `data = [4, 5, 6]` re-initialising an existing
    /// list/tuple/string of the same length (the frontend
    /// rejects a different size: the allocation is fixed).
    AssignArray { name: String, inits: Vec<Expr> },
    /// `data[i] = expr`. The index is evaluated once, parked,
    /// then the value is evaluated, so `data[i] = data[j]`
    /// and an index expression with a call are safe.
    AssignIndex { name: String, index: Expr, expr: Expr },
    /// `data[i] += expr` / `-=` / `&=` / `|=` / `^=`: index
    /// evaluated once, then INDF is updated in place. (Other
    /// augmented operators on elements desugar in the
    /// frontend to a plain indexed assignment.)
    AugAssignIndex { name: String, index: Expr, op: BinOp, expr: Expr },
    /// `Pin("RD0", Pin.OUT)` / `Pin("RB1", Pin.IN)`
    PinMode { pin: Pin, output: bool },
    /// `led.on()` / `led.off()` (value is 0 or 1)
    PinWrite { pin: Pin, value: u32 },
    /// `time.sleep_ms(500)`
    Delay { ms: u32 },
    /// One-time ADC setup, emitted once at the start of main when
    /// the program uses any `machine.ADC`: ADCON1 (ADFM = 0 left
    /// justified, ADCS2 = 0, PCFG for the channels used with
    /// Vref = VDD/VSS), TRIS bits of the used analog pins set to
    /// input, and ADCON0 with ADON = 1. `analog_mask` bit n is set
    /// when channel ANn ends up analog under the chosen PCFG
    /// (which can include pins the program does not read).
    AdcSetup {
        pcfg: u8,
        pins: Vec<AnalogPin>,
        analog_mask: u8,
    },
    /// One-time PWM setup, emitted once at the start of main when
    /// the program uses any `machine.PWM`: PR2 and the Timer2
    /// prescaler for the requested frequency (both CCP channels
    /// share Timer2), each used channel in PWM mode with duty 0,
    /// Timer2 on, and the TRISC bits as outputs. `freq_actual` is
    /// the real frequency in Hz (one decimal kept by the frontend
    /// as milli-Hz) for the assembly comment: the hardware can
    /// only hit discrete frequencies, so it may differ a little
    /// from `freq_requested`.
    PwmSetup {
        prescaler: u16,
        pr2: u8,
        freq_requested: u32,
        freq_actual_millihz: u32,
        channels: Vec<PwmChannel>,
    },
    /// `motor.duty_u16(x)` / `motor.duty_u8(x)`, also the initial
    /// duty from the constructor. Re-asserts PWM mode and the
    /// TRISC output bit, so it also restarts a channel stopped
    /// with `deinit()`.
    PwmDuty { channel: PwmChannel, duty: PwmDuty },
    /// `motor.deinit()`: CCP module off and the pin back to input,
    /// so the output stops driving.
    PwmDeinit { channel: PwmChannel },
    /// One-time UART setup, emitted once at the start of main
    /// when the program creates a `machine.UART` (or uses
    /// `print`, which creates a default 9600-baud one): SPBRG
    /// and TXSTA (TXEN = 1, SYNC = 0, BRGH as computed) in
    /// bank 1, TRISC6/TRISC7 as inputs (the USART drives RC6
    /// TX / RC7 RX itself), and RCSTA with SPEN + CREN.
    /// `baud_actual` is the real baud rate at 4 MHz for the
    /// assembly comment; the frontend only accepts requests
    /// the hardware can hit within a small error.
    UartSetup {
        spbrg: u8,
        brgh: bool,
        baud_requested: u32,
        baud_actual: u32,
    },
    /// Send one byte: `uart.writechar(c)`, one character of a
    /// `uart.write("...")` / `print(...)` string, a separator
    /// space, or the newline at the end of `print`. Evaluates
    /// the expression into W and calls `__uart_putc`, which
    /// waits for TXIF before writing TXREG.
    UartWriteByte(Expr),
    /// `print(value)` for a u8/u16 value: decimal digits with
    /// no leading zeros (0 prints as "0"), via the
    /// `__uart_print_u16` subroutine (repeated subtraction of
    /// 10000/1000/100/10). A u8 argument arrives promoted.
    UartPrintDec(Expr16),
    /// An expression evaluated for its side effect, value thrown
    /// away (`sensor.read()` on its own line).
    Discard(Expr),
    /// The u16 twin (`sensor.read_u16()` on its own line).
    Discard16(Expr16),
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
    /// `for i in range(1000):` — the u16 twin: the counter is a
    /// u16 variable (declared by the loop when the name is new),
    /// the bound is evaluated once into a pair of limit slots,
    /// and the increment is a 16-bit increment with carry.
    For16 {
        var: String,
        start: Expr16,
        end: Expr16,
        body: Vec<Stmt>,
    },
    /// `blink(3)` as a statement: the return value in W is
    /// discarded.
    Call {
        name: String,
        args: Vec<CallArg>,
        line: usize,
    },
    /// `return expr` inside a `def` body. `None` is a bare `return`,
    /// which returns 0.
    Return { expr: Option<Expr>, line: usize },
    /// `return expr` in a `-> u16` function: low byte in W,
    /// high byte in the dedicated return slot. `None` returns 0.
    Return16 { expr: Option<Expr16>, line: usize },
    /// `break` — leave the innermost enclosing loop. The frontend
    /// rejects it outside a loop (a `def` body starts fresh, so a
    /// break there never reaches the caller's loop).
    Break { line: usize },
    /// `continue` — jump to the next iteration of the innermost
    /// loop: re-test the `while` condition, or run the `for`
    /// counter increment first and then re-test.
    Continue { line: usize },
}

/// A user function: `def name(param1, param2):`. Definitions
/// live at the top level only, but may appear anywhere there —
/// before or after the code that calls them. Parameters are
/// slots private to each function (u8, or two bytes when
/// annotated `x: u16`); variables assigned inside the body are
/// global, like everywhere else (flat scope). The return value
/// travels in W, plus a dedicated high-byte slot when the
/// function is `-> u16` (annotated or inferred from a u16
/// `return`).
#[derive(Debug, Clone, PartialEq)]
pub struct Function {
    pub name: String,
    pub params: Vec<String>,
    /// Per-parameter width: true = u16 (two slots).
    pub param16: Vec<bool>,
    pub return16: bool,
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

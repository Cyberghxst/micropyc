//! Code generation: AST -> PIC16F877A instructions.
//!
//! Register map (bank 0 unless noted):
//!   0x03 STATUS   (RP0 = bit 5, Z = bit 2, C = bit 0)
//!   0x06 PORTB    (TRISB is 0x86: same f = 0x06 with RP0 = 1)
//!   0x07 PORTC    (TRISC is 0x87: same f = 0x07 with RP0 = 1)
//!   0x08 PORTD    (TRISD is 0x88: same f = 0x08 with RP0 = 1)
//!   0x1E ADRESH   ADC result high byte (left-justified: top 8 bits)
//!   0x1F ADCON0   ADC control 0 (ADCS1:0, CHS2:0, GO/DONE, ADON)
//!                 ADCON1 is 0x9F: same f = 0x1F with RP0 = 1
//!                 (ADFM, ADCS2, PCFG3:0). TRISA/TRISE are
//!                 0x85/0x89: f = 0x05/0x09 with RP0 = 1.
//!   0x12          T2CON (Timer2 prescaler + on); PR2 is 0x92,
//!                 same f with RP0 = 1
//!   0x15 / 0x17   CCPR1L / CCP1CON (PWM channel 1 on RC2)
//!   0x1B / 0x1D   CCPR2L / CCP2CON (PWM channel 2 on RC1)
//!   0x0C          PIR1 (TXIF = bit 4, RCIF = bit 5)
//!   0x18 / 0x19   RCSTA / TXREG (USART; TXSTA/SPBRG are the
//!                 same f with RP0 = 1); 0x1A RCREG. RC6 = TX,
//!                 RC7 = RX.
//!   0x00 INDF     indirect access through FSR (list elements)
//!   0x04 FSR      indirect address; IRP (STATUS bit 7) stays 0,
//!                 so FSR points into bank 0 where lists live
//!   0x20..=0x5F   user variables, fixed-size lists/tuples (one
//!                 contiguous byte per element), function
//!                 parameters and the scratch blocks below,
//!                 allocated in that order
//!   0x60..=0x6E   main-code expression temporaries (__tmp0, ...)
//!   0x6F          main-code __cmp, left side of a comparison
//!   0x70, 0x71    delay counters (shared: the delay never re-enters)
//!   0x72..=0x79   main-code for-loop limits, one per nesting level
//!   0x7A..=0x7F   PWM duty scaling scratch (shared like the delay:
//!                 the scaling subroutine never re-enters). The
//!                 UART decimal-print subroutine borrows
//!                 0x7A..=0x7D the same way (it never nests inside
//!                 the PWM scaling, and its argument is fully
//!                 evaluated before the CALL).
//!
//! Variable-by-variable `*`, `//` and `%` call the shared
//! `__mul16` / `__div16` shift subroutines (the PIC16 has no
//! multiply/divide instruction). Their 8-byte scratch block
//! (__arith_a/b/r pairs + counter) is carved out of the
//! variable space after the variables, parameters, call-level
//! scratch and the u16 return slot, and only when a program
//! actually multiplies or divides runtime values, so other
//! programs keep identical addresses. Operands are fully
//! evaluated before the inputs are loaded, so the subroutines
//! never nest inside themselves; a user-function call inside
//! an operand finishes before the CALL. Division by zero at
//! runtime saturates the quotient to the width's maximum and
//! leaves the dividend as the remainder.
//!
//! u16 variables take two contiguous bytes (low, high) in the
//! variable space; u16 expressions evaluate into temporary pairs
//! (__tmp0/__tmp1, __tmp2/__tmp3, ...) in the same scratch area,
//! and a u16 return value travels as low byte in W plus a
//! dedicated high-byte slot allocated after the scratch blocks.
//!
//! Expressions evaluate into W. For `a + b` / `a - b` the left side is
//! parked in a temporary, the right side is evaluated into W, and one
//! ADDWF/SUBWF finishes the job. Nested expressions use deeper
//! temporaries, so `(a + b) - (c + d)` works.
//!
//! Functions (def/call/return) add one wrinkle: a call can happen
//! while the caller has a value parked in a temporary, a comparison
//! in __cmp or a for bound in a limit slot, and the callee needs
//! scratch space of its own. So scratch (temporaries, __cmp, for
//! limits) is allocated per CALL LEVEL: main is level 0 (the fixed
//! map above), and each function gets level 1 + the highest level of
//! its callers. Recursion is rejected by the parser, so the call
//! graph is a DAG and every active frame sits at a different level
//! from its caller — scratch blocks can never collide at runtime.
//! Level >= 1 blocks (8 temporaries + __cmp + 4 for limits) are
//! carved out of the variable space after all variables and
//! parameters. Parameters themselves are static slots private to
//! each function; the return value travels in W.

use std::collections::HashMap;

use crate::asm::{self, Assembler};
use crate::ast::{
    BinOp, CallArg, CmpOp, Cond, Expr, Expr16, Function, Program, PwmChannel, PwmDuty,
    ShiftDir, Stmt,
};

const STATUS: u8 = 0x03;
const INDF: u8 = 0x00;
const FSR: u8 = 0x04;
const IRP: u8 = 7;
const RP0: u8 = 5;
const Z_FLAG: u8 = 2;
const C_FLAG: u8 = 0;

// ADC registers (bank 0 f; ADCON1/TRISA/TRISE share the f with
// RP0 = 1, exactly like TRISB).
const ADRESH: u8 = 0x1E;
const ADCON0: u8 = 0x1F; // ADCON1 = 0x9F in bank 1
const GO_DONE: u8 = 2; // ADCON0 bit 2
/// ADCON0 template for one conversion: ADCS1:ADCS0 = 01 selects
/// Fosc/8 (with ADCS2 = 0 in ADCON1), so at 4 MHz TAD = 2 us,
/// inside the datasheet window; ADON = 1. The channel goes into
/// CHS2:CHS0 (bits 5-3) and GO/DONE is set separately, after the
/// acquisition delay.
const ADCON0_BASE: u8 = 0b0100_0001;

// PWM / Timer2 registers (bank 0 f; PR2 and TRISC share the f
// with RP0 = 1).
const T2CON: u8 = 0x12; // PR2 = 0x92 in bank 1
const TRISC_F: u8 = 0x07;
/// CCPxCON value for PWM mode with duty low bits 00:
/// CCPxM3:CCPxM0 = 1100. The two low duty bits go into bits 5:4.
const CCP_PWM_MODE: u8 = 0b0000_1100;

// Scratch for __pwm_scale_u8, in the bank-0 bytes above the main
// for-loop limits. Shared at every call level like the delay
// counters: the subroutine runs to completion and holds nothing
// between calls, and its input is evaluated before the CALL.
const PWM_COUNTER: u8 = 0x7A; // multiply loop counter
const PWM_LO: u8 = 0x7B; // product low byte
const PWM_HI: u8 = 0x7C; // product high byte
const PWM_MC_LO: u8 = 0x7D; // multiplicand low byte
const PWM_MC_HI: u8 = 0x7E; // multiplicand high byte
const PWM_MULT: u8 = 0x7F; // multiplier, then the quotient

// USART registers. RCSTA/TXREG/RCREG are bank 0; TXSTA and
// SPBRG share the f of RCSTA/TXREG with RP0 = 1 (bank 1).
const PIR1: u8 = 0x0C;
const TXIF: u8 = 4; // PIR1: transmit register empty
const RCIF: u8 = 5; // PIR1: receive register full
const RCSTA: u8 = 0x18; // TXSTA = 0x98 in bank 1
const TXREG: u8 = 0x19; // SPBRG = 0x99 in bank 1
const RCREG: u8 = 0x1A;
const CREN: u8 = 4; // RCSTA: continuous receive enable
const OERR: u8 = 1; // RCSTA: overrun error
const FERR: u8 = 2; // RCSTA: framing error

// Scratch for __uart_print_u16, borrowed from the PWM scaling
// area (see the module docs): the value being converted, the
// current digit, and whether any digit has been printed yet
// (leading zeros are skipped, but 0 itself prints as "0").
const UART_DEC_LO: u8 = 0x7A;
const UART_DEC_HI: u8 = 0x7B;
const UART_DEC_DIGIT: u8 = 0x7C;
const UART_DEC_STARTED: u8 = 0x7D;

const FIRST_VAR: u8 = 0x20;
const LAST_VAR: u8 = 0x5F;
const TEMP_BASE: u8 = 0x60;
const CMP_TMP: u8 = 0x6F;
const DELAY_INNER: u8 = 0x70;
const DELAY_MS: u8 = 0x71;
const FOR_LIMIT_BASE: u8 = 0x72;
const MAX_FOR_DEPTH: usize = 8; // main-code limit slots 0x72..=0x79

/// Scratch space for one call level: expression temporaries, the
/// comparison slot and for-loop limit slots. Level 0 (main) uses the
/// fixed addresses above; deeper levels get a block carved out of
/// the variable space (see the module docs for why).
#[derive(Clone, Copy)]
struct Scratch {
    temp_base: u8,
    temp_count: u8,
    cmp: u8,
    for_limit_base: u8,
    for_limit_count: usize,
}

const MAIN_SCRATCH: Scratch = Scratch {
    temp_base: TEMP_BASE,
    temp_count: CMP_TMP - TEMP_BASE, // 0x60..=0x6E
    cmp: CMP_TMP,
    for_limit_base: FOR_LIMIT_BASE,
    for_limit_count: MAX_FOR_DEPTH,
};

/// Block size for level >= 1: 8 temporaries + __cmp + 4 for limits.
const FN_SCRATCH_SIZE: u8 = 8 + 1 + 4;

/// Everything codegen needs to know about one user function.
#[derive(Clone)]
struct FnInfo {
    /// (parameter name, slot address, is_u16) in declaration
    /// order. A u16 parameter occupies the slot and the next
    /// byte (low, high).
    params: Vec<(String, u8, bool)>,
    level: usize,
    label: String,
}

pub fn generate(program: &Program) -> Result<Assembler, String> {
    let mut gen = Codegen {
        asm: Assembler::new(),
        vars: HashMap::new(),
        arrays: HashMap::new(),
        next_var: FIRST_VAR,
        label_counter: 0,
        for_depth: 0,
        loops: Vec::new(),
        functions: HashMap::new(),
        current_params: HashMap::new(),
        scratch: vec![MAIN_SCRATCH],
        current_level: 0,
        ret_hi: None,
        arith_base: None,
        arith_mul: false,
        arith_div: false,
    };

    // Allocate every variable and parameter up front: a call in
    // main needs the callee's parameter slots before the function
    // body is emitted (bodies go after main). Main variables first,
    // in the same preorder the old single pass allocated them, so
    // programs without functions keep identical addresses; then each
    // function's parameters and its assigned/for variables.
    gen.alloc_block(&program.body, &[])?;
    let levels = call_levels(program);
    for function in &program.functions {
        let mut params = Vec::new();
        for (index, param) in function.params.iter().enumerate() {
            let is16 = function.param16.get(index).copied().unwrap_or(false);
            let address = if is16 {
                gen.alloc_pair(&format!("u16 parameter '{param}'"))?
            } else {
                gen.alloc_slot()?
            };
            params.push((param.clone(), address, is16));
        }
        gen.alloc_block(&function.body, &function.params)?;
        gen.functions.insert(
            function.name.clone(),
            FnInfo {
                params,
                level: levels[&function.name],
                label: format!("__fn_{}", function.name),
            },
        );
    }
    // One scratch block per call level above main.
    let max_level = levels.values().copied().max().unwrap_or(0);
    for _ in 1..=max_level {
        let base = gen.next_var;
        if base + FN_SCRATCH_SIZE - 1 > LAST_VAR {
            return Err(
                "not enough RAM for function scratch space \
                 (too many variables or call levels)"
                    .to_string(),
            );
        }
        gen.next_var += FN_SCRATCH_SIZE;
        gen.scratch.push(Scratch {
            temp_base: base,
            temp_count: 8,
            cmp: base + 8,
            for_limit_base: base + 9,
            for_limit_count: 4,
        });
    }
    // One dedicated slot for the high byte of a u16 return value,
    // allocated only when some function actually returns u16, so
    // programs without one keep identical addresses.
    if program.functions.iter().any(|f| f.return16) {
        gen.ret_hi = Some(gen.alloc_slot().map_err(|_| {
            "not enough RAM for the u16 return slot (bank 0 space exhausted)"
                .to_string()
        })?);
    }

    // Multiply/divide scratch, only when used (see module docs).
    let (arith_mul, arith_div) = {
        let (m1, d1) = uses_arith(&program.body);
        let (mut m, mut d) = (m1, d1);
        for function in &program.functions {
            let (fm, fd) = uses_arith(&function.body);
            m |= fm;
            d |= fd;
        }
        (m, d)
    };
    gen.arith_mul = arith_mul;
    gen.arith_div = arith_div;
    if arith_mul || arith_div {
        if gen.next_var as usize + 7 > LAST_VAR as usize {
            return Err(
                "not enough RAM for the multiply/divide scratch \
                 (8 bytes): bank 0 variable space is exhausted; \
                 use fewer variables or shorter lists/strings"
                    .to_string(),
            );
        }
        gen.arith_base = Some(gen.next_var);
        gen.next_var += 8;
    }

    // Reset vector: jump over the interrupt vector at 0x0004.
    gen.asm.goto("main");
    gen.asm.label("main");
    gen.block(&program.body)?;

    // Falling off the end of the program: halt in a tight loop.
    // Function bodies live after the halt, so main never falls
    // into them.
    gen.asm.label("__halt");
    gen.asm.goto("__halt");

    for function in &program.functions {
        gen.function(function)?;
    }
    if uses_delay(&program.body)
        || program.functions.iter().any(|f| uses_delay(&f.body))
    {
        gen.delay_subroutine();
    }
    // The u8 duty scaling subroutine is emitted only when a duty
    // actually comes from a runtime value; literal duties are
    // scaled at compile time. Its multiplier is the period count
    // from the one-time setup (both channels share Timer2, so
    // there is only ever one period).
    let scaled_duty = uses_scaled_duty(&program.body)
        || program.functions.iter().any(|f| uses_scaled_duty(&f.body));
    if scaled_duty {
        let period_counts = program
            .body
            .iter()
            .find_map(|stmt| match stmt {
                Stmt::PwmSetup { pr2, .. } => Some(*pr2 as u16 + 1),
                _ => None,
            })
            .unwrap_or(256);
        gen.pwm_scale_subroutine(period_counts);
    }
    // UART subroutines, only when used: __uart_putc (wait for
    // TXIF, write TXREG) behind every write/print byte, and
    // __uart_print_u16 (decimal conversion) behind print(value).
    let print_dec = uses_uart_print_dec(&program.body)
        || program.functions.iter().any(|f| uses_uart_print_dec(&f.body));
    if print_dec
        || uses_uart_write(&program.body)
        || program.functions.iter().any(|f| uses_uart_write(&f.body))
    {
        gen.uart_putc_subroutine();
    }
    if print_dec {
        gen.uart_print_u16_subroutine();
    }
    if gen.arith_mul {
        gen.mul16_subroutine();
    }
    if gen.arith_div {
        gen.div16_subroutine();
    }
    Ok(gen.asm)
}

/// Call level of every function: 1 + the highest level among its
/// callers, with main at level 0. The parser already rejected
/// recursion, so the call graph is a DAG and this terminates.
fn call_levels(program: &Program) -> HashMap<String, usize> {
    // callee -> caller names (None = main)
    let mut callers: HashMap<&str, Vec<Option<&str>>> = HashMap::new();
    fn record<'a>(
        callers: &mut HashMap<&'a str, Vec<Option<&'a str>>>,
        caller: Option<&'a str>,
        stmts: &'a [Stmt],
    ) {
        let mut found = Vec::new();
        collect_calls(stmts, &mut found);
        for callee in found {
            callers.entry(callee).or_default().push(caller);
        }
    }
    record(&mut callers, None, &program.body);
    for function in &program.functions {
        record(&mut callers, Some(&function.name), &function.body);
    }

    fn level_of<'a>(
        name: &'a str,
        callers: &HashMap<&'a str, Vec<Option<&'a str>>>,
        memo: &mut HashMap<&'a str, usize>,
        visiting: &mut Vec<&'a str>,
    ) -> usize {
        if let Some(&level) = memo.get(name) {
            return level;
        }
        if visiting.contains(&name) {
            return 0; // cycle: the parser rejects these; stay safe
        }
        visiting.push(name);
        let level = match callers.get(name) {
            // Never called: level 1, sharing the block with other
            // level-1 functions it can never be active alongside.
            None => 1,
            Some(list) => {
                1 + list
                    .iter()
                    .map(|caller| match caller {
                        None => 0,
                        Some(caller) => level_of(caller, callers, memo, visiting),
                    })
                    .max()
                    .unwrap_or(0)
            }
        };
        visiting.pop();
        memo.insert(name, level);
        level
    }

    let mut memo: HashMap<&str, usize> = HashMap::new();
    let mut visiting = Vec::new();
    program
        .functions
        .iter()
        .map(|f| {
            let level = level_of(&f.name, &callers, &mut memo, &mut visiting);
            (f.name.clone(), level)
        })
        .collect()
}

/// Names of every function called anywhere inside these statements.
fn collect_calls<'a>(stmts: &'a [Stmt], out: &mut Vec<&'a str>) {
    fn in_expr<'a>(expr: &'a Expr, out: &mut Vec<&'a str>) {
        match expr {
            Expr::Bin(left, _, right) => {
                in_expr(left, out);
                in_expr(right, out);
            }
            Expr::Call { name, args, .. } => {
                out.push(name);
                for arg in args {
                    in_arg(arg, out);
                }
            }
            Expr::Index { index, .. } => in_expr(index, out),
            Expr::LowByte(inner) => in_expr16(inner, out),
            Expr::Invert(inner) => in_expr(inner, out),
            Expr::Shift { left, count, .. } => {
                in_expr(left, out);
                in_expr16(count, out);
            }
            Expr::Select { cond, then, els } => {
                in_cond(cond, out);
                in_expr(then, out);
                in_expr(els, out);
            }
            _ => {}
        }
    }
    fn in_arg<'a>(arg: &'a CallArg, out: &mut Vec<&'a str>) {
        match arg {
            CallArg::U8(expr) => in_expr(expr, out),
            CallArg::U16(expr) => in_expr16(expr, out),
        }
    }
    fn in_expr16<'a>(expr: &'a Expr16, out: &mut Vec<&'a str>) {
        match expr {
            Expr16::FromU8(inner) => in_expr(inner, out),
            Expr16::Bin(left, _, right) => {
                in_expr16(left, out);
                in_expr16(right, out);
            }
            Expr16::MulConst(inner, _) => in_expr16(inner, out),
            Expr16::Invert(inner) => in_expr16(inner, out),
            Expr16::Shift { left, count, .. } => {
                in_expr16(left, out);
                in_expr16(count, out);
            }
            Expr16::Call { name, args, .. } => {
                out.push(name);
                for arg in args {
                    in_arg(arg, out);
                }
            }
            _ => {}
        }
    }
    fn in_cond<'a>(cond: &'a Cond, out: &mut Vec<&'a str>) {
        match cond {
            Cond::Cmp(left, _, right) => {
                in_expr(left, out);
                in_expr(right, out);
            }
            Cond::Cmp16(left, _, right) => {
                in_expr16(left, out);
                in_expr16(right, out);
            }
            Cond::And(left, right) | Cond::Or(left, right) => {
                in_cond(left, out);
                in_cond(right, out);
            }
            Cond::True | Cond::False => {}
        }
    }
    for stmt in stmts {
        match stmt {
            Stmt::Let { init, .. } => {
                if let Some(expr) = init {
                    in_expr(expr, out);
                }
            }
            Stmt::Assign { expr, .. } => in_expr(expr, out),
            Stmt::Let16 { init, .. } => {
                if let Some(expr) = init {
                    in_expr16(expr, out);
                }
            }
            Stmt::Assign16 { expr, .. } => in_expr16(expr, out),
            Stmt::LetArray { inits, .. } | Stmt::AssignArray { inits, .. } => {
                for init in inits {
                    in_expr(init, out);
                }
            }
            Stmt::AssignIndex { index, expr, .. }
            | Stmt::AugAssignIndex { index, expr, .. } => {
                in_expr(index, out);
                in_expr(expr, out);
            }
            Stmt::Discard(expr) => in_expr(expr, out),
            Stmt::UartWriteByte(expr) => in_expr(expr, out),
            Stmt::UartPrintDec(expr) => in_expr16(expr, out),
            Stmt::Discard16(expr) => in_expr16(expr, out),
            Stmt::PwmDuty { duty: PwmDuty::ScaledU8(expr), .. } => in_expr(expr, out),
            Stmt::PwmDuty { duty: PwmDuty::ScaledU16(expr), .. } => {
                in_expr16(expr, out)
            }
            Stmt::If { cond, then, els } => {
                in_cond(cond, out);
                collect_calls(then, out);
                collect_calls(els, out);
            }
            Stmt::While { cond, body } => {
                in_cond(cond, out);
                collect_calls(body, out);
            }
            Stmt::For { start, end, body, .. } => {
                in_expr(start, out);
                in_expr(end, out);
                collect_calls(body, out);
            }
            Stmt::For16 { start, end, body, .. } => {
                in_expr16(start, out);
                in_expr16(end, out);
                collect_calls(body, out);
            }
            Stmt::Call { name, args, .. } => {
                out.push(name);
                for arg in args {
                    in_arg(arg, out);
                }
            }
            Stmt::Return { expr, .. } => {
                if let Some(expr) = expr {
                    in_expr(expr, out);
                }
            }
            Stmt::Return16 { expr, .. } => {
                if let Some(expr) = expr {
                    in_expr16(expr, out);
                }
            }
            _ => {}
        }
    }
}

/// Format a frequency stored as milli-Hz for assembly comments:
/// whole Hz when exact, one decimal otherwise (244.1 Hz).
fn format_hz(millihz: u32) -> String {
    if millihz % 1000 == 0 {
        format!("{}", millihz / 1000)
    } else {
        format!("{}.{}", millihz / 1000, (millihz % 1000) / 100)
    }
}

fn uses_scaled_duty(stmts: &[Stmt]) -> bool {
    stmts.iter().any(|stmt| match stmt {
        Stmt::PwmDuty { duty: PwmDuty::ScaledU8(_) | PwmDuty::ScaledU16(_), .. } => true,
        Stmt::If { then, els, .. } => uses_scaled_duty(then) || uses_scaled_duty(els),
        Stmt::While { body, .. } => uses_scaled_duty(body),
        Stmt::For { body, .. } | Stmt::For16 { body, .. } => uses_scaled_duty(body),
        _ => false,
    })
}

fn uses_uart_write(stmts: &[Stmt]) -> bool {
    stmts.iter().any(|stmt| match stmt {
        Stmt::UartWriteByte(_) => true,
        Stmt::If { then, els, .. } => uses_uart_write(then) || uses_uart_write(els),
        Stmt::While { body, .. } => uses_uart_write(body),
        Stmt::For { body, .. } | Stmt::For16 { body, .. } => uses_uart_write(body),
        _ => false,
    })
}

fn uses_uart_print_dec(stmts: &[Stmt]) -> bool {
    stmts.iter().any(|stmt| match stmt {
        Stmt::UartPrintDec(_) => true,
        Stmt::If { then, els, .. } => {
            uses_uart_print_dec(then) || uses_uart_print_dec(els)
        }
        Stmt::While { body, .. } => uses_uart_print_dec(body),
        Stmt::For { body, .. } | Stmt::For16 { body, .. } => {
            uses_uart_print_dec(body)
        }
        _ => false,
    })
}

fn uses_delay(stmts: &[Stmt]) -> bool {
    stmts.iter().any(|stmt| match stmt {
        Stmt::Delay { .. } => true,
        Stmt::If { then, els, .. } => uses_delay(then) || uses_delay(els),
        Stmt::While { body, .. } => uses_delay(body),
        Stmt::For { body, .. } | Stmt::For16 { body, .. } => uses_delay(body),
        _ => false,
    })
}

/// Does this block multiply / divide runtime values anywhere
/// (so the __mul16 / __div16 subroutine and its scratch block
/// are needed)? Walks every expression position, like
/// `collect_calls`.
fn uses_arith(stmts: &[Stmt]) -> (bool, bool) {
    fn in_expr(expr: &Expr, out: &mut (bool, bool)) {
        match expr {
            Expr::Bin(left, op, right) => {
                match op {
                    BinOp::Mul => out.0 = true,
                    BinOp::FloorDiv | BinOp::Mod => out.1 = true,
                    _ => {}
                }
                in_expr(left, out);
                in_expr(right, out);
            }
            Expr::Invert(inner) => in_expr(inner, out),
            Expr::Shift { left, count, .. } => {
                in_expr(left, out);
                in_expr16(count, out);
            }
            Expr::Call { args, .. } => {
                for arg in args {
                    in_arg(arg, out);
                }
            }
            Expr::Index { index, .. } => in_expr(index, out),
            Expr::LowByte(inner) => in_expr16(inner, out),
            Expr::Select { cond, then, els } => {
                in_cond(cond, out);
                in_expr(then, out);
                in_expr(els, out);
            }
            _ => {}
        }
    }
    fn in_arg(arg: &CallArg, out: &mut (bool, bool)) {
        match arg {
            CallArg::U8(expr) => in_expr(expr, out),
            CallArg::U16(expr) => in_expr16(expr, out),
        }
    }
    fn in_expr16(expr: &Expr16, out: &mut (bool, bool)) {
        match expr {
            Expr16::FromU8(inner) => in_expr(inner, out),
            Expr16::Bin(left, op, right) => {
                match op {
                    BinOp::Mul => out.0 = true,
                    BinOp::FloorDiv | BinOp::Mod => out.1 = true,
                    _ => {}
                }
                in_expr16(left, out);
                in_expr16(right, out);
            }
            Expr16::MulConst(inner, _) => in_expr16(inner, out),
            Expr16::Invert(inner) => in_expr16(inner, out),
            Expr16::Shift { left, count, .. } => {
                in_expr16(left, out);
                in_expr16(count, out);
            }
            Expr16::Call { args, .. } => {
                for arg in args {
                    in_arg(arg, out);
                }
            }
            _ => {}
        }
    }
    fn in_cond(cond: &Cond, out: &mut (bool, bool)) {
        match cond {
            Cond::Cmp(left, _, right) => {
                in_expr(left, out);
                in_expr(right, out);
            }
            Cond::Cmp16(left, _, right) => {
                in_expr16(left, out);
                in_expr16(right, out);
            }
            Cond::And(left, right) | Cond::Or(left, right) => {
                in_cond(left, out);
                in_cond(right, out);
            }
            Cond::True | Cond::False => {}
        }
    }
    let mut out = (false, false);
    for stmt in stmts {
        match stmt {
            Stmt::Let { init, .. } => {
                if let Some(expr) = init {
                    in_expr(expr, &mut out);
                }
            }
            Stmt::Assign { expr, .. } => in_expr(expr, &mut out),
            Stmt::Let16 { init, .. } => {
                if let Some(expr) = init {
                    in_expr16(expr, &mut out);
                }
            }
            Stmt::Assign16 { expr, .. } => in_expr16(expr, &mut out),
            Stmt::LetArray { inits, .. } | Stmt::AssignArray { inits, .. } => {
                for init in inits {
                    in_expr(init, &mut out);
                }
            }
            Stmt::AssignIndex { index, expr, .. }
            | Stmt::AugAssignIndex { index, expr, .. } => {
                in_expr(index, &mut out);
                in_expr(expr, &mut out);
            }
            Stmt::Discard(expr) => in_expr(expr, &mut out),
            Stmt::UartWriteByte(expr) => in_expr(expr, &mut out),
            Stmt::UartPrintDec(expr) => in_expr16(expr, &mut out),
            Stmt::Discard16(expr) => in_expr16(expr, &mut out),
            Stmt::PwmDuty { duty: PwmDuty::ScaledU8(expr), .. } => {
                in_expr(expr, &mut out)
            }
            Stmt::PwmDuty { duty: PwmDuty::ScaledU16(expr), .. } => {
                in_expr16(expr, &mut out)
            }
            Stmt::If { cond, then, els } => {
                in_cond(cond, &mut out);
                let (m, d) = uses_arith(then);
                out.0 |= m;
                out.1 |= d;
                let (m, d) = uses_arith(els);
                out.0 |= m;
                out.1 |= d;
            }
            Stmt::While { cond, body } => {
                in_cond(cond, &mut out);
                let (m, d) = uses_arith(body);
                out.0 |= m;
                out.1 |= d;
            }
            Stmt::For { start, end, body, .. } => {
                in_expr(start, &mut out);
                in_expr(end, &mut out);
                let (m, d) = uses_arith(body);
                out.0 |= m;
                out.1 |= d;
            }
            Stmt::For16 { start, end, body, .. } => {
                in_expr16(start, &mut out);
                in_expr16(end, &mut out);
                let (m, d) = uses_arith(body);
                out.0 |= m;
                out.1 |= d;
            }
            Stmt::Call { args, .. } => {
                for arg in args {
                    in_arg(arg, &mut out);
                }
            }
            Stmt::Return { expr, .. } => {
                if let Some(expr) = expr {
                    in_expr(expr, &mut out);
                }
            }
            Stmt::Return16 { expr, .. } => {
                if let Some(expr) = expr {
                    in_expr16(expr, &mut out);
                }
            }
            _ => {}
        }
    }
    out
}

/// Jump targets of one enclosing loop, for `break`/`continue`.
/// Only the innermost loop is reachable, exactly like Python.
struct LoopLabels {
    /// `break` target: just past the loop.
    break_label: String,
    /// `continue` target: the `while` test, or the `for` counter
    /// increment (so the counter still advances before re-testing).
    continue_label: String,
    /// Whether any `continue` actually jumped here. The `for`
    /// increment label is only emitted when used, so loops without
    /// `continue` generate byte-identical assembly to before.
    continue_used: bool,
}

struct Codegen {
    asm: Assembler,
    vars: HashMap<String, u8>,
    /// Fixed-size lists/tuples/strings: name -> (base, length).
    /// Elements are contiguous bank-0 bytes from the base.
    arrays: HashMap<String, (u8, usize)>,
    next_var: u8,
    label_counter: usize,
    /// Current for-loop nesting level; picks the limit slot so nested
    /// loops each keep their own bound.
    for_depth: usize,
    /// Enclosing loops, innermost last. Reset inside each function
    /// body: a `break` there can never reach the caller's loop
    /// (the frontend rejects it first; this is belt and braces).
    loops: Vec<LoopLabels>,
    functions: HashMap<String, FnInfo>,
    /// Parameters of the function being emitted (empty in main).
    /// They shadow globals of the same name.
    current_params: HashMap<String, u8>,
    /// Scratch block per call level; index 0 is main.
    scratch: Vec<Scratch>,
    current_level: usize,
    /// Dedicated slot for the high byte of a u16 return value
    /// (the low byte travels in W). Allocated only when some
    /// function returns u16.
    ret_hi: Option<u8>,
    /// Base of the 8-byte __mul16/__div16 scratch block
    /// (a pair, b pair, result/remainder pair, counter, and
    /// the division remainder's 17th bit),
    /// allocated only when the program multiplies or divides
    /// runtime values.
    arith_base: Option<u8>,
    arith_mul: bool,
    arith_div: bool,
}

impl Codegen {
    fn fresh_label(&mut self, prefix: &str) -> String {
        self.label_counter += 1;
        format!("__{prefix}_{}", self.label_counter)
    }

    fn scratch(&self) -> Scratch {
        self.scratch[self.current_level]
    }

    /// Resolve a variable: the current function's parameters first
    /// (they shadow globals), then the flat global scope.
    fn var_address(&self, name: &str) -> Result<u8, String> {
        self.current_params
            .get(name)
            .or_else(|| self.vars.get(name))
            .copied()
            .ok_or_else(|| format!("undefined variable '{name}' (assign it first, e.g. {name} = 0)"))
    }

    fn array_base(&self, name: &str) -> Result<(u8, usize), String> {
        self.arrays
            .get(name)
            .copied()
            .ok_or_else(|| {
                format!(
                    "undefined list/tuple/string '{name}' (assign it \
                     first, e.g. {name} = [0, 0] or {name} = \"hello\")"
                )
            })
    }

    /// Store a u16 temporary pair (lo, hi) into the variable at
    /// `address` (low byte there, high byte at address + 1).
    fn store_pair(&mut self, name: &str, address: u8, lo: u8, hi: u8) {
        let temp_base = self.scratch().temp_base;
        self.asm.emit(
            format!("MOVF __tmp{},W ; u16 low", lo - temp_base),
            asm::movf_w(lo),
        );
        self.asm
            .emit(format!("MOVWF {name} ; u16 low byte"), asm::movwf(address));
        self.asm.emit(
            format!("MOVF __tmp{},W ; u16 high", hi - temp_base),
            asm::movf_w(hi),
        );
        self.asm.emit(
            format!("MOVWF {name}+1 ; u16 high byte"),
            asm::movwf(address + 1),
        );
    }

    /// Point FSR at `name[index]`: evaluate the index into W at
    /// `depth`, add the base address, store to FSR and clear IRP
    /// so the indirect access lands in bank 0. Leaves W = the
    /// element address. The caller reads/writes INDF next; any
    /// nested index evaluation in between would move FSR, so
    /// statement forms park the address first (see AssignIndex).
    fn point_fsr(&mut self, name: &str, index: &Expr, depth: u8) -> Result<(), String> {
        let (base, _len) = self.array_base(name)?;
        self.expr(index, depth)?;
        if base != 0 {
            self.asm.emit(
                format!("ADDLW {base} ; {name} base address"),
                asm::addlw(base),
            );
        }
        self.asm.emit(
            format!("MOVWF FSR ; &{name}[index]"),
            asm::movwf(FSR),
        );
        self.asm.emit(
            "BCF STATUS,IRP ; indirect access in bank 0".to_string(),
            asm::bcf(STATUS, IRP),
        );
        Ok(())
    }

    /// Take the next bank-0 slot from the variable space.
    fn alloc_slot(&mut self) -> Result<u8, String> {
        if self.next_var > LAST_VAR {
            return Err("too many variables (bank 0 space exhausted)".to_string());
        }
        let address = self.next_var;
        self.next_var += 1;
        Ok(address)
    }

    /// Take two contiguous bank-0 slots (low, high) for a u16
    /// variable or parameter, with an error that says so.
    fn alloc_pair(&mut self, what: &str) -> Result<u8, String> {
        if self.next_var as usize + 1 > LAST_VAR as usize {
            return Err(format!(
                "not enough RAM for {what} (2 bytes, u16): bank 0 \
                 variable space (0x20..=0x5F) is exhausted; use \
                 fewer variables or shorter lists/strings"
            ));
        }
        let address = self.next_var;
        self.next_var += 2;
        Ok(address)
    }

    /// Pre-allocate the global variables a block declares (assignments
    /// and auto-declared for counters), in the preorder emission would
    /// have met them. `params` are the enclosing function's
    /// parameters: a for reusing one needs no global slot.
    fn alloc_block(&mut self, stmts: &[Stmt], params: &[String]) -> Result<(), String> {
        for stmt in stmts {
            match stmt {
                Stmt::Let { name, .. } => {
                    if self.vars.contains_key(name) || self.arrays.contains_key(name) {
                        return Err(format!("variable '{name}' is already declared"));
                    }
                    let address = self.alloc_slot()?;
                    self.vars.insert(name.clone(), address);
                }
                Stmt::Let16 { name, .. } => {
                    if self.vars.contains_key(name) || self.arrays.contains_key(name) {
                        return Err(format!("variable '{name}' is already declared"));
                    }
                    let address =
                        self.alloc_pair(&format!("u16 variable '{name}'"))?;
                    self.vars.insert(name.clone(), address);
                }
                Stmt::LetArray { name, inits } => {
                    if self.vars.contains_key(name) || self.arrays.contains_key(name) {
                        return Err(format!("variable '{name}' is already declared"));
                    }
                    let len = inits.len();
                    if len == 0 || self.next_var as usize + len - 1 > LAST_VAR as usize {
                        return Err(format!(
                            "not enough RAM for '{name}' ({len} bytes, \
                             fixed-size list/tuple/string): bank 0 \
                             variable space (0x20..=0x5F) is \
                             exhausted; shorten it or use fewer \
                             variables"
                        ));
                    }
                    let base = self.next_var;
                    self.next_var += len as u8;
                    self.arrays.insert(name.clone(), (base, len));
                }
                Stmt::If { then, els, .. } => {
                    self.alloc_block(then, params)?;
                    self.alloc_block(els, params)?;
                }
                Stmt::While { body, .. } => self.alloc_block(body, params)?,
                Stmt::For { var, body, .. } => {
                    if !params.contains(var)
                        && !self.vars.contains_key(var)
                        && !self.arrays.contains_key(var)
                    {
                        let address = self.alloc_slot()?;
                        self.vars.insert(var.clone(), address);
                    }
                    self.alloc_block(body, params)?;
                }
                Stmt::For16 { var, body, .. } => {
                    if !params.contains(var)
                        && !self.vars.contains_key(var)
                        && !self.arrays.contains_key(var)
                    {
                        let address =
                            self.alloc_pair(&format!("u16 loop variable '{var}'"))?;
                        self.vars.insert(var.clone(), address);
                    }
                    self.alloc_block(body, params)?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Emit one function body after main: label, body, and a
    /// fall-off-the-end return of 0 (skipped when the body already
    /// ends in return).
    fn function(&mut self, function: &Function) -> Result<(), String> {
        let info = self.functions[&function.name].clone();
        self.current_params = info
            .params
            .iter()
            .map(|(name, address, _)| (name.clone(), *address))
            .collect();
        self.current_level = info.level;
        self.for_depth = 0;
        let saved_loops = std::mem::take(&mut self.loops);
        self.asm.label(&info.label);
        let result = self.block(&function.body);
        self.loops = saved_loops;
        self.current_params.clear();
        self.current_level = 0;
        result?;
        if !matches!(
            function.body.last(),
            Some(Stmt::Return { .. } | Stmt::Return16 { .. })
        ) {
            if function.return16 {
                if let Some(ret_hi) = self.ret_hi {
                    self.asm.emit(
                        "CLRF __ret_hi ; fall off the end: return 0 (high byte)"
                            .to_string(),
                        asm::clrf(ret_hi),
                    );
                }
            }
            self.asm
                .emit("MOVLW 0 ; fall off the end: return 0".to_string(), asm::movlw(0));
            self.asm.emit("RETURN".to_string(), asm::return_());
        }
        Ok(())
    }

    /// Emit a call: evaluate each argument and store it into the
    /// callee's parameter slot(s), then CALL. Arguments are
    /// evaluated left to right; `base` is the first scratch
    /// temporary index the argument evaluation may use (the
    /// caller's parked operands live below it: u8 parks at
    /// `__tmp0..base`, u16 parks as pairs below `base`). A nested
    /// call inside an argument runs at a deeper call level with
    /// its own scratch block, and parameter slots are distinct
    /// from temporaries, so already-stored arguments cannot be
    /// clobbered. The return value arrives in W (plus `__ret_hi`
    /// for a u16 return).
    fn call(&mut self, name: &str, args: &[CallArg], base: u8) -> Result<(), String> {
        let info = self
            .functions
            .get(name)
            .cloned()
            .ok_or_else(|| format!("undefined function '{name}'"))?;
        if info.params.len() != args.len() {
            return Err(format!(
                "function '{name}' expects {} argument(s), got {}",
                info.params.len(),
                args.len()
            ));
        }
        for (arg, (param, slot, is16)) in args.iter().zip(&info.params) {
            match arg {
                CallArg::U8(expr) => {
                    self.expr(expr, base)?;
                    self.asm.emit(
                        format!("MOVWF {name}.{param} ; argument"),
                        asm::movwf(*slot),
                    );
                }
                CallArg::U16(expr) => {
                    // Pair depth whose two temporaries start at or
                    // above `base`, clear of the caller's parks.
                    let pair_depth = base.div_ceil(2);
                    let (lo, hi) = self.expr16(expr, pair_depth)?;
                    self.asm.emit(
                        format!("MOVF __tmp{},W ; u16 argument low", lo - self.scratch().temp_base),
                        asm::movf_w(lo),
                    );
                    self.asm.emit(
                        format!("MOVWF {name}.{param} ; argument (low byte)"),
                        asm::movwf(*slot),
                    );
                    if *is16 {
                        self.asm.emit(
                            format!(
                                "MOVF __tmp{},W ; u16 argument high",
                                hi - self.scratch().temp_base
                            ),
                            asm::movf_w(hi),
                        );
                        self.asm.emit(
                            format!("MOVWF {name}.{param}+1 ; argument (high byte)"),
                            asm::movwf(slot + 1),
                        );
                    }
                }
            }
        }
        self.asm.call(&info.label);
        Ok(())
    }

    fn block(&mut self, stmts: &[Stmt]) -> Result<(), String> {
        for stmt in stmts {
            self.stmt(stmt)?;
        }
        Ok(())
    }

    fn stmt(&mut self, stmt: &Stmt) -> Result<(), String> {
        match stmt {
            Stmt::Let { name, init } => {
                // Allocated up front (see generate); an assignment inside a
                // function declares a global, never a parameter.
                let address = *self.vars.get(name).ok_or_else(|| {
                    format!("undefined variable '{name}' (assign it first, e.g. {name} = 0)")
                })?;
                match init {
                    Some(expr) => {
                        self.expr(expr, 0)?;
                        self.asm.emit(format!("MOVWF {name}"), asm::movwf(address));
                    }
                    None => {
                        self.asm.emit(format!("CLRF {name}"), asm::clrf(address));
                    }
                }
                Ok(())
            }
            Stmt::Assign { name, expr } => {
                let address = self.var_address(name)?;
                self.expr(expr, 0)?;
                self.asm.emit(format!("MOVWF {name}"), asm::movwf(address));
                Ok(())
            }
            Stmt::Let16 { name, init } => {
                let address = *self.vars.get(name).ok_or_else(|| {
                    format!("undefined variable '{name}' (assign it first, e.g. {name} = 0)")
                })?;
                match init {
                    Some(expr) => {
                        let (lo, hi) = self.expr16(expr, 0)?;
                        self.store_pair(name, address, lo, hi);
                    }
                    None => {
                        self.asm.emit(format!("CLRF {name} ; u16 low"), asm::clrf(address));
                        self.asm
                            .emit(format!("CLRF {name}+1 ; u16 high"), asm::clrf(address + 1));
                    }
                }
                Ok(())
            }
            Stmt::Assign16 { name, expr } => {
                let address = self.var_address(name)?;
                let (lo, hi) = self.expr16(expr, 0)?;
                self.store_pair(name, address, lo, hi);
                Ok(())
            }
            Stmt::LetArray { name, inits } | Stmt::AssignArray { name, inits } => {
                let (base, len) = self.array_base(name)?;
                if inits.len() != len {
                    return Err(format!(
                        "list '{name}' has {len} element(s) but {} value(s) were assigned",
                        inits.len()
                    ));
                }
                // In order, left to right like Python: a later
                // element may read an earlier one of the same list.
                for (offset, init) in inits.iter().enumerate() {
                    self.expr(init, 0)?;
                    self.asm.emit(
                        format!("MOVWF {name}[{offset}]"),
                        asm::movwf(base + offset as u8),
                    );
                }
                Ok(())
            }
            Stmt::AssignIndex { name, index, expr } => {
                // Index once, park the element address in __cmp
                // (free outside conditions), evaluate the value
                // (which may itself index a list and move FSR),
                // then restore FSR and store through INDF.
                let scratch = self.scratch();
                self.point_fsr(name, index, 0)?;
                self.asm.emit(
                    "MOVWF __cmp ; park element address".to_string(),
                    asm::movwf(scratch.cmp),
                );
                self.expr(expr, 0)?;
                // W holds the value; FSR must be restored without
                // clobbering it: swap through __tmp0. The value
                // expression is done, so __tmp0 is free again.
                let tmp = scratch.temp_base;
                self.asm.emit(
                    "MOVWF __tmp0 ; park value".to_string(),
                    asm::movwf(tmp),
                );
                self.asm.emit(
                    "MOVF __cmp,W ; element address".to_string(),
                    asm::movf_w(scratch.cmp),
                );
                self.asm.emit("MOVWF FSR".to_string(), asm::movwf(FSR));
                self.asm.emit(
                    "BCF STATUS,IRP ; indirect access in bank 0".to_string(),
                    asm::bcf(STATUS, IRP),
                );
                self.asm.emit("MOVF __tmp0,W".to_string(), asm::movf_w(tmp));
                self.asm.emit(
                    format!("MOVWF INDF ; {name}[index] = value"),
                    asm::movwf(INDF),
                );
                Ok(())
            }
            Stmt::AugAssignIndex { name, index, op, expr } => {
                let scratch = self.scratch();
                self.point_fsr(name, index, 0)?;
                self.asm.emit(
                    "MOVWF __cmp ; park element address".to_string(),
                    asm::movwf(scratch.cmp),
                );
                self.expr(expr, 0)?;
                let tmp = scratch.temp_base;
                self.asm.emit(
                    "MOVWF __tmp0 ; park value".to_string(),
                    asm::movwf(tmp),
                );
                self.asm.emit(
                    "MOVF __cmp,W ; element address".to_string(),
                    asm::movf_w(scratch.cmp),
                );
                self.asm.emit("MOVWF FSR".to_string(), asm::movwf(FSR));
                self.asm.emit(
                    "BCF STATUS,IRP ; indirect access in bank 0".to_string(),
                    asm::bcf(STATUS, IRP),
                );
                self.asm.emit("MOVF __tmp0,W".to_string(), asm::movf_w(tmp));
                match op {
                    // INDF += W, in place.
                    BinOp::Add => {
                        self.asm.emit(
                            format!("ADDWF INDF,F ; {name}[index] += value"),
                            asm::addwf_f(INDF),
                        );
                    }
                    // SUBWF f,F computes f - W: INDF -= W.
                    BinOp::Sub => {
                        self.asm.emit(
                            format!("SUBWF INDF,F ; {name}[index] -= value"),
                            asm::subwf_f(INDF),
                        );
                    }
                    BinOp::And => {
                        self.asm.emit(
                            format!("ANDWF INDF,F ; {name}[index] &= value"),
                            asm::andwf_f(INDF),
                        );
                    }
                    BinOp::Or => {
                        self.asm.emit(
                            format!("IORWF INDF,F ; {name}[index] |= value"),
                            asm::iorwf_f(INDF),
                        );
                    }
                    BinOp::Xor => {
                        self.asm.emit(
                            format!("XORWF INDF,F ; {name}[index] ^= value"),
                            asm::xorwf_f(INDF),
                        );
                    }
                    // *=, //=, %=, <<=, >>= on elements desugar
                    // in the frontend to a plain indexed
                    // assignment, so they never reach here.
                    BinOp::Mul | BinOp::FloorDiv | BinOp::Mod => {
                        return Err(
                            "internal: augmented multiply/divide on a \
                             list element was not desugared"
                                .to_string(),
                        );
                    }
                }
                Ok(())
            }
            Stmt::PinMode { pin, output } => {
                // TRISx lives in bank 1 (0x86/0x87/0x88): the
                // instruction holds the same 7-bit f as PORTx, so set
                // RP0, touch TRISx, clear RP0.
                let f = pin.port.addr();
                let tris = pin.port.tris_name();
                self.asm
                    .emit("BSF STATUS,RP0".to_string(), asm::bsf(STATUS, RP0));
                if *output {
                    self.asm
                        .emit(format!("BCF {tris},{}", pin.bit), asm::bcf(f, pin.bit));
                } else {
                    self.asm
                        .emit(format!("BSF {tris},{}", pin.bit), asm::bsf(f, pin.bit));
                }
                self.asm
                    .emit("BCF STATUS,RP0".to_string(), asm::bcf(STATUS, RP0));
                Ok(())
            }
            Stmt::PinWrite { pin, value } => {
                let f = pin.port.addr();
                let port = pin.port.name();
                match value {
                    1 => {
                        self.asm
                            .emit(format!("BSF {port},{}", pin.bit), asm::bsf(f, pin.bit));
                        Ok(())
                    }
                    0 => {
                        self.asm
                            .emit(format!("BCF {port},{}", pin.bit), asm::bcf(f, pin.bit));
                        Ok(())
                    }
                    other => Err(format!("a pin can only be assigned 0 or 1, found {other}")),
                }
            }
            Stmt::Delay { ms } => {
                if *ms == 0 {
                    self.asm.emit("NOP ; sleep_ms(0)".to_string(), asm::nop());
                    return Ok(());
                }
                // The subroutine takes the millisecond count in W (1..=255),
                // so longer delays are split into chunks.
                let mut remaining = *ms;
                while remaining > 0 {
                    let chunk = remaining.min(255);
                    self.asm.emit(
                        format!("MOVLW {chunk} ; delay chunk"),
                        asm::movlw(chunk as u8),
                    );
                    self.asm.call("__delay_ms");
                    remaining -= chunk;
                }
                Ok(())
            }
            Stmt::AdcSetup { pcfg, pins, analog_mask } => {
                // ADCON1 and TRISA/TRISE live in bank 1. ADCON1 gets
                // ADFM = 0 (left justified, so ADRESH alone is the
                // 0..=255 reading), ADCS2 = 0 (with ADCS1:0 = 01 in
                // ADCON0 that is Fosc/8), and PCFG chosen by the
                // frontend for the channels used, Vref = VDD/VSS.
                let analog: Vec<String> = (0..8)
                    .filter(|ch| analog_mask & (1 << ch) != 0)
                    .map(|ch| format!("AN{ch}"))
                    .collect();
                self.asm.emit(
                    "BSF STATUS,RP0 ; ADC setup (bank 1)".to_string(),
                    asm::bsf(STATUS, RP0),
                );
                self.asm.emit(
                    format!(
                        "MOVLW 0x{pcfg:02X} ; ADCON1: ADFM=0, ADCS2=0, PCFG={pcfg:04b} \
                         ({} analog, Vref=VDD/VSS)",
                        analog.join("/")
                    ),
                    asm::movlw(*pcfg),
                );
                self.asm
                    .emit("MOVWF ADCON1".to_string(), asm::movwf(ADCON0));
                for pin in pins {
                    self.asm.emit(
                        format!(
                            "BSF {},{} ; {} (AN{}) as input",
                            pin.tris_name(),
                            pin.bit,
                            pin.name,
                            pin.channel
                        ),
                        asm::bsf(pin.tris_f, pin.bit),
                    );
                }
                self.asm
                    .emit("BCF STATUS,RP0".to_string(), asm::bcf(STATUS, RP0));
                // Turn the module on now; each read re-selects its
                // channel in ADCON0 anyway.
                self.asm.emit(
                    format!(
                        "MOVLW 0x{ADCON0_BASE:02X} ; ADCON0: Fosc/8, ADON=1"
                    ),
                    asm::movlw(ADCON0_BASE),
                );
                self.asm
                    .emit("MOVWF ADCON0".to_string(), asm::movwf(ADCON0));
                Ok(())
            }
            Stmt::PwmSetup {
                prescaler,
                pr2,
                freq_requested,
                freq_actual_millihz,
                channels,
            } => {
                // Datasheet order: keep the pins as inputs while
                // configuring, set the period (PR2, bank 1), duty
                // 0 in CCPRxL, PWM mode in CCPxCON, Timer2 on with
                // its prescaler, and only then make the pins
                // outputs, so the output starts cleanly at 0%.
                let period_counts = *pr2 as u32 + 1;
                self.asm.emit(
                    "BSF STATUS,RP0 ; PWM setup (bank 1)".to_string(),
                    asm::bsf(STATUS, RP0),
                );
                for channel in channels {
                    self.asm.emit(
                        format!(
                            "BSF TRISC,{} ; {} input while configuring CCP{}",
                            channel.bit, channel.name, channel.channel
                        ),
                        asm::bsf(TRISC_F, channel.bit),
                    );
                }
                self.asm.emit(
                    format!(
                        "MOVLW {pr2} ; PR2: period {} counts, prescaler {prescaler}, \
                         {} Hz (requested {freq_requested} Hz)",
                        period_counts,
                        format_hz(*freq_actual_millihz)
                    ),
                    asm::movlw(*pr2),
                );
                self.asm.emit("MOVWF PR2".to_string(), asm::movwf(T2CON));
                self.asm
                    .emit("BCF STATUS,RP0".to_string(), asm::bcf(STATUS, RP0));
                for channel in channels {
                    self.asm.emit(
                        format!("CLRF {} ; duty 0", channel.ccprl_name()),
                        asm::clrf(channel.ccprl_addr()),
                    );
                    self.asm.emit(
                        format!(
                            "MOVLW 0x{CCP_PWM_MODE:02X} ; {}: PWM mode, duty low bits 00",
                            channel.ccpcon_name()
                        ),
                        asm::movlw(CCP_PWM_MODE),
                    );
                    self.asm.emit(
                        format!("MOVWF {}", channel.ccpcon_name()),
                        asm::movwf(channel.ccpcon_addr()),
                    );
                }
                // T2CKPS1:T2CKPS0 = 00 (1:1), 01 (1:4) or 10 (1:16);
                // TMR2ON (bit 2) starts Timer2. The postscaler only
                // affects the (unused) Timer2 interrupt, so it
                // stays 1:1.
                let t2con = 0b0000_0100
                    | match prescaler {
                        1 => 0b00,
                        4 => 0b01,
                        _ => 0b10, // 16
                    };
                self.asm.emit(
                    format!(
                        "MOVLW 0x{t2con:02X} ; T2CON: prescaler {prescaler}, TMR2ON=1"
                    ),
                    asm::movlw(t2con),
                );
                self.asm.emit("MOVWF T2CON".to_string(), asm::movwf(T2CON));
                self.asm
                    .emit("BSF STATUS,RP0".to_string(), asm::bsf(STATUS, RP0));
                for channel in channels {
                    self.asm.emit(
                        format!(
                            "BCF TRISC,{} ; {} output (CCP{} PWM)",
                            channel.bit, channel.name, channel.channel
                        ),
                        asm::bcf(TRISC_F, channel.bit),
                    );
                }
                self.asm
                    .emit("BCF STATUS,RP0".to_string(), asm::bcf(STATUS, RP0));
                Ok(())
            }
            Stmt::PwmDuty { channel, duty } => {
                // CCPRxL takes the top 8 duty bits, CCPxCON<5:4>
                // the low 2. Writing CCPxCON also re-asserts PWM
                // mode, and the TRISC bit is re-asserted as output
                // below, so a duty call restarts a channel stopped
                // with deinit().
                match duty {
                    PwmDuty::Literal(duty10) => {
                        self.asm.emit(
                            format!(
                                "MOVLW {} ; {} duty {duty10} (top 8 bits)",
                                duty10 >> 2,
                                channel.ccprl_name()
                            ),
                            asm::movlw((duty10 >> 2) as u8),
                        );
                        self.asm.emit(
                            format!("MOVWF {}", channel.ccprl_name()),
                            asm::movwf(channel.ccprl_addr()),
                        );
                        let ccpcon = CCP_PWM_MODE | (((duty10 & 0b11) as u8) << 4);
                        self.asm.emit(
                            format!(
                                "MOVLW 0x{ccpcon:02X} ; {}: PWM mode, duty low bits {:02b}",
                                channel.ccpcon_name(),
                                duty10 & 0b11
                            ),
                            asm::movlw(ccpcon),
                        );
                        self.asm.emit(
                            format!("MOVWF {}", channel.ccpcon_name()),
                            asm::movwf(channel.ccpcon_addr()),
                        );
                    }
                    PwmDuty::ScaledU16(expr) => {
                        // Scale by the high byte, rounded to the
                        // nearest 256 (add 128 with carry, unless
                        // already 0xFFxx), then the u8 scaling:
                        // 256 duty levels, like duty_u8. A literal
                        // duty_u16 keeps the full 10-bit duty.
                        let (lo, hi) = self.expr16(expr, 0)?;
                        let skip = self.fresh_label("duty_round");
                        self.asm.emit(
                            "MOVF __tmp1,W ; duty high byte".to_string(),
                            asm::movf_w(hi),
                        );
                        self.asm.emit(
                            "SUBLW 255 ; already full scale?".to_string(),
                            asm::sublw(255),
                        );
                        self.asm.emit(
                            "BTFSC STATUS,Z".to_string(),
                            asm::btfsc(STATUS, Z_FLAG),
                        );
                        self.asm.goto(&skip);
                        self.asm.emit(
                            "MOVLW 128 ; round to nearest 256".to_string(),
                            asm::movlw(128),
                        );
                        self.asm.emit(
                            "ADDWF __tmp0,F".to_string(),
                            asm::addwf_f(lo),
                        );
                        self.asm.emit(
                            "BTFSC STATUS,C".to_string(),
                            asm::btfsc(STATUS, C_FLAG),
                        );
                        self.asm.emit(
                            "INCF __tmp1,F".to_string(),
                            asm::incf_f(hi),
                        );
                        self.asm.label(&skip);
                        self.asm.emit(
                            "MOVF __tmp1,W ; scaled duty high byte".to_string(),
                            asm::movf_w(hi),
                        );
                        self.asm.call("__pwm_scale_u8");
                        self.asm.emit(
                            format!(
                                "MOVWF {} ; scaled duty 0..=65535 -> CCPRxL",
                                channel.ccprl_name()
                            ),
                            asm::movwf(channel.ccprl_addr()),
                        );
                        self.asm.emit(
                            format!(
                                "MOVLW 0x{CCP_PWM_MODE:02X} ; {}: PWM mode, duty low bits 00",
                                channel.ccpcon_name()
                            ),
                            asm::movlw(CCP_PWM_MODE),
                        );
                        self.asm.emit(
                            format!("MOVWF {}", channel.ccpcon_name()),
                            asm::movwf(channel.ccpcon_addr()),
                        );
                    }
                    PwmDuty::ScaledU8(expr) => {
                        self.expr(expr, 0)?;
                        self.asm.call("__pwm_scale_u8");
                        self.asm.emit(
                            format!(
                                "MOVWF {} ; scaled duty 0..=255 -> CCPRxL",
                                channel.ccprl_name()
                            ),
                            asm::movwf(channel.ccprl_addr()),
                        );
                        self.asm.emit(
                            format!(
                                "MOVLW 0x{CCP_PWM_MODE:02X} ; {}: PWM mode, duty low bits 00",
                                channel.ccpcon_name()
                            ),
                            asm::movlw(CCP_PWM_MODE),
                        );
                        self.asm.emit(
                            format!("MOVWF {}", channel.ccpcon_name()),
                            asm::movwf(channel.ccpcon_addr()),
                        );
                    }
                }
                self.pwm_pin_output(*channel);
                Ok(())
            }
            Stmt::PwmDeinit { channel } => {
                // CCP module off first, then the pin back to input
                // so it stops driving whatever is connected.
                self.asm.emit(
                    format!(
                        "CLRF {} ; CCP{} off (deinit)",
                        channel.ccpcon_name(),
                        channel.channel
                    ),
                    asm::clrf(channel.ccpcon_addr()),
                );
                self.asm
                    .emit("BSF STATUS,RP0".to_string(), asm::bsf(STATUS, RP0));
                self.asm.emit(
                    format!(
                        "BSF TRISC,{} ; {} input (deinit)",
                        channel.bit, channel.name
                    ),
                    asm::bsf(TRISC_F, channel.bit),
                );
                self.asm
                    .emit("BCF STATUS,RP0".to_string(), asm::bcf(STATUS, RP0));
                Ok(())
            }
            Stmt::UartSetup {
                spbrg,
                brgh,
                baud_requested,
                baud_actual,
            } => {
                // Datasheet order: baud generator (SPBRG) and
                // transmitter (TXSTA: TXEN = 1, SYNC = 0 for
                // asynchronous, BRGH as computed) in bank 1,
                // TRISC6/TRISC7 as inputs so the USART controls
                // RC6 (TX) / RC7 (RX), then RCSTA with SPEN
                // (serial port on) and CREN (continuous receive).
                self.asm.emit(
                    "BSF STATUS,RP0 ; UART setup (bank 1)".to_string(),
                    asm::bsf(STATUS, RP0),
                );
                self.asm.emit(
                    format!(
                        "MOVLW {spbrg} ; SPBRG: {baud_actual} baud \
                         (requested {baud_requested}, BRGH={})",
                        *brgh as u8
                    ),
                    asm::movlw(*spbrg),
                );
                self.asm.emit("MOVWF SPBRG".to_string(), asm::movwf(TXREG));
                let txsta = 0b0010_0000 | if *brgh { 0b0000_0100 } else { 0 };
                self.asm.emit(
                    format!(
                        "MOVLW 0x{txsta:02X} ; TXSTA: TXEN=1, SYNC=0, BRGH={}",
                        *brgh as u8
                    ),
                    asm::movlw(txsta),
                );
                self.asm.emit("MOVWF TXSTA".to_string(), asm::movwf(RCSTA));
                self.asm.emit(
                    "BSF TRISC,6 ; RC6 (TX) input: USART drives it".to_string(),
                    asm::bsf(TRISC_F, 6),
                );
                self.asm.emit(
                    "BSF TRISC,7 ; RC7 (RX) input".to_string(),
                    asm::bsf(TRISC_F, 7),
                );
                self.asm
                    .emit("BCF STATUS,RP0".to_string(), asm::bcf(STATUS, RP0));
                self.asm.emit(
                    "MOVLW 0x90 ; RCSTA: SPEN=1, CREN=1 (8-bit async)"
                        .to_string(),
                    asm::movlw(0x90),
                );
                self.asm.emit("MOVWF RCSTA".to_string(), asm::movwf(RCSTA));
                Ok(())
            }
            Stmt::UartWriteByte(expr) => {
                self.expr(expr, 0)?;
                self.asm.call("__uart_putc");
                Ok(())
            }
            Stmt::UartPrintDec(expr) => {
                let (lo, hi) = self.expr16(expr, 0)?;
                let temp_base = self.scratch().temp_base;
                self.asm.emit(
                    format!(
                        "MOVF __tmp{},W ; print value low",
                        lo - temp_base
                    ),
                    asm::movf_w(lo),
                );
                self.asm.emit(
                    "MOVWF __uart_dec_lo".to_string(),
                    asm::movwf(UART_DEC_LO),
                );
                self.asm.emit(
                    format!(
                        "MOVF __tmp{},W ; print value high",
                        hi - temp_base
                    ),
                    asm::movf_w(hi),
                );
                self.asm.emit(
                    "MOVWF __uart_dec_hi".to_string(),
                    asm::movwf(UART_DEC_HI),
                );
                self.asm.call("__uart_print_u16");
                Ok(())
            }
            Stmt::Discard(expr) => self.expr(expr, 0),
            Stmt::Discard16(expr) => {
                self.expr16(expr, 0)?;
                Ok(())
            }
            Stmt::If { cond, then, els } => {
                let else_label = self.fresh_label("else");
                let end_label = self.fresh_label("endif");
                self.jump_if_false(cond, &else_label)?;
                self.block(then)?;
                if !els.is_empty() {
                    self.asm.goto(&end_label);
                    self.asm.label(&else_label);
                    self.block(els)?;
                    self.asm.label(&end_label);
                } else {
                    self.asm.label(&else_label);
                }
                // A label must attach to a real instruction; if the if is
                // the last thing in main, __halt follows, so this is fine.
                // Inside a block followed by more code it attaches there.
                Ok(())
            }
            Stmt::While { cond, body } => {
                let start_label = self.fresh_label("while");
                let end_label = self.fresh_label("endwhile");
                self.asm.label(&start_label);
                self.jump_if_false(cond, &end_label)?;
                // break -> end, continue -> re-test the condition.
                self.loops.push(LoopLabels {
                    break_label: end_label.clone(),
                    continue_label: start_label.clone(),
                    continue_used: false,
                });
                let body_result = self.block(body);
                self.loops.pop();
                body_result?;
                self.asm.goto(&start_label);
                self.asm.label(&end_label);
                Ok(())
            }
            Stmt::For { var, start, end, body } => {
                let scratch = self.scratch();
                if self.for_depth >= scratch.for_limit_count {
                    return Err(format!(
                        "for loops nested too deeply (max {} levels{})",
                        scratch.for_limit_count,
                        if self.current_level == 0 {
                            ""
                        } else {
                            " inside a function"
                        }
                    ));
                }
                // Counter slot: a parameter of the current function,
                // or the pre-allocated global.
                let address = self.var_address(var)?;
                let depth = self.for_depth;
                let limit = scratch.for_limit_base + depth as u8;
                // range(256) is the one bound a u8 slot cannot
                // hold: the counter runs start..=255 and the loop
                // exits when the increment wraps it to 0 (below),
                // so there is no bound to evaluate or test.
                let end_is_256 = matches!(end, Expr::Lit(256));
                if !end_is_256 {
                    // The bound is evaluated ONCE, before the loop, into a
                    // dedicated slot for this nesting level: changing
                    // variables in the body cannot move the goalposts.
                    self.expr(end, 0)?;
                    self.asm.emit(
                        format!("MOVWF __for_limit{depth} ; for bound, evaluated once"),
                        asm::movwf(limit),
                    );
                }
                self.expr(start, 0)?;
                self.asm
                    .emit(format!("MOVWF {var} ; for start"), asm::movwf(address));

                let start_label = self.fresh_label("for");
                let end_label = self.fresh_label("endfor");
                self.asm.label(&start_label);
                if !end_is_256 {
                    // Test var < bound: SUBWF computes var - bound, and
                    // C = 0 (borrow) exactly when var < bound. If
                    // start >= bound this jumps out immediately and the
                    // body never runs.
                    self.asm
                        .emit(format!("MOVF {var},W"), asm::movf_w(address));
                    self.asm
                        .emit("MOVWF __cmp".to_string(), asm::movwf(scratch.cmp));
                    self.asm.emit(
                        format!("MOVF __for_limit{depth},W"),
                        asm::movf_w(limit),
                    );
                    self.asm
                        .emit("SUBWF __cmp,W".to_string(), asm::subwf_w(scratch.cmp));
                    self.skip_jump_if_bit(STATUS, C_FLAG, false, &end_label);
                }

                // break -> end, continue -> the increment below, so
                // the counter advances before the bound is re-tested
                // (skipping it would loop forever on the same value).
                let continue_label = self.fresh_label("for_next");
                self.loops.push(LoopLabels {
                    break_label: end_label.clone(),
                    continue_label: continue_label.clone(),
                    continue_used: false,
                });
                self.for_depth += 1;
                let body_result = self.block(body);
                self.for_depth -= 1;
                let loop_labels = self.loops.pop().expect("loop just pushed");
                body_result?;

                if loop_labels.continue_used {
                    self.asm.label(&continue_label);
                }
                self.asm
                    .emit(format!("INCF {var},F"), asm::incf_f(address));
                if end_is_256 {
                    // Wrapped 255 -> 0: that was the last pass.
                    self.asm.emit(
                        "BTFSC STATUS,Z ; range(256) wrapped: done".to_string(),
                        asm::btfsc(STATUS, Z_FLAG),
                    );
                    self.asm.goto(&end_label);
                }
                self.asm.goto(&start_label);
                self.asm.label(&end_label);
                Ok(())
            }
            Stmt::For16 { var, start, end, body } => {
                let scratch = self.scratch();
                // A u16 loop takes two limit slots (low, high);
                // for_depth counts slots, so a u8 loop nested
                // inside lands past both and vice versa.
                if self.for_depth + 2 > scratch.for_limit_count {
                    return Err(format!(
                        "for loops nested too deeply (max {} limit slots{}; \
                         a u16 for takes two)",
                        scratch.for_limit_count,
                        if self.current_level == 0 {
                            ""
                        } else {
                            " inside a function"
                        }
                    ));
                }
                let address = self.var_address(var)?;
                let depth = self.for_depth;
                let limit_lo = scratch.for_limit_base + depth as u8;
                let limit_hi = limit_lo + 1;
                // Bound evaluated once, like the u8 for.
                let (lo, hi) = self.expr16(end, 0)?;
                self.asm.emit(
                    "MOVF __tmp0,W ; u16 for bound low".to_string(),
                    asm::movf_w(lo),
                );
                self.asm.emit(
                    format!("MOVWF __for_limit{depth} ; for bound, evaluated once"),
                    asm::movwf(limit_lo),
                );
                self.asm.emit(
                    "MOVF __tmp1,W ; u16 for bound high".to_string(),
                    asm::movf_w(hi),
                );
                self.asm.emit(
                    format!("MOVWF __for_limit{} ; for bound high", depth + 1),
                    asm::movwf(limit_hi),
                );
                let (lo, hi) = self.expr16(start, 0)?;
                self.store_pair(var, address, lo, hi);

                let start_label = self.fresh_label("for16");
                let end_label = self.fresh_label("endfor16");
                let body_label = self.fresh_label("for16_body");
                let lo_label = self.fresh_label("for16_lo");
                self.asm.label(&start_label);
                // Test var < bound, high byte first.
                self.asm.emit(
                    format!("MOVF __for_limit{},W", depth + 1),
                    asm::movf_w(limit_hi),
                );
                self.asm.emit(
                    format!("SUBWF {var}+1,W ; var high - bound high"),
                    asm::subwf_w(address + 1),
                );
                self.asm.emit(
                    "BTFSS STATUS,C ; var high < bound high: run".to_string(),
                    asm::btfss(STATUS, C_FLAG),
                );
                self.asm.goto(&body_label);
                self.asm.emit(
                    "BTFSC STATUS,Z ; high bytes equal: compare low".to_string(),
                    asm::btfsc(STATUS, Z_FLAG),
                );
                self.asm.goto(&lo_label);
                self.asm.goto(&end_label);
                self.asm.label(&lo_label);
                self.asm.emit(
                    format!("MOVF __for_limit{depth},W"),
                    asm::movf_w(limit_lo),
                );
                self.asm.emit(
                    format!("SUBWF {var},W ; var low - bound low"),
                    asm::subwf_w(address),
                );
                self.asm.emit(
                    "BTFSS STATUS,C ; var low < bound low: run".to_string(),
                    asm::btfss(STATUS, C_FLAG),
                );
                self.asm.goto(&body_label);
                self.asm.goto(&end_label);
                self.asm.label(&body_label);
                self.asm.emit("NOP ; u16 for body".to_string(), asm::nop());

                let continue_label = self.fresh_label("for16_next");
                self.loops.push(LoopLabels {
                    break_label: end_label.clone(),
                    continue_label: continue_label.clone(),
                    continue_used: false,
                });
                self.for_depth += 2;
                let body_result = self.block(body);
                self.for_depth -= 2;
                let loop_labels = self.loops.pop().expect("loop just pushed");
                body_result?;

                if loop_labels.continue_used {
                    self.asm.label(&continue_label);
                }
                // 16-bit increment: carry into the high byte when
                // the low byte wraps 255 -> 0 (INCF sets Z then).
                self.asm
                    .emit(format!("INCF {var},F ; u16 counter low"), asm::incf_f(address));
                self.asm.emit(
                    "BTFSC STATUS,Z ; low byte wrapped?".to_string(),
                    asm::btfsc(STATUS, Z_FLAG),
                );
                self.asm.emit(
                    format!("INCF {var}+1,F ; u16 counter high"),
                    asm::incf_f(address + 1),
                );
                self.asm.goto(&start_label);
                self.asm.label(&end_label);
                Ok(())
            }
            Stmt::Call { name, args, .. } => self.call(name, args, 0),
            Stmt::Return { expr, .. } => {
                match expr {
                    Some(expr) => self.expr(expr, 0)?,
                    None => {
                        self.asm.emit("MOVLW 0".to_string(), asm::movlw(0));
                    }
                }
                self.asm.emit("RETURN".to_string(), asm::return_());
                Ok(())
            }
            Stmt::Return16 { expr, .. } => {
                let ret_hi = self.ret_hi.ok_or_else(|| {
                    "u16 return in a program with no u16 function".to_string()
                })?;
                match expr {
                    Some(expr) => {
                        let (lo, hi) = self.expr16(expr, 0)?;
                        self.asm.emit(
                            "MOVF __tmp1,W ; u16 return high".to_string(),
                            asm::movf_w(hi),
                        );
                        self.asm.emit(
                            "MOVWF __ret_hi".to_string(),
                            asm::movwf(ret_hi),
                        );
                        self.asm.emit(
                            "MOVF __tmp0,W ; u16 return low".to_string(),
                            asm::movf_w(lo),
                        );
                    }
                    None => {
                        self.asm.emit(
                            "CLRF __ret_hi ; return 0 (high byte)".to_string(),
                            asm::clrf(ret_hi),
                        );
                        self.asm.emit("MOVLW 0".to_string(), asm::movlw(0));
                    }
                }
                self.asm.emit("RETURN".to_string(), asm::return_());
                Ok(())
            }
            Stmt::Break { line } => {
                let target = self
                    .loops
                    .last()
                    .map(|loop_labels| loop_labels.break_label.clone())
                    .ok_or_else(|| format!("line {line}: 'break' outside a loop"))?;
                self.asm.goto(&target);
                Ok(())
            }
            Stmt::Continue { line } => {
                let target = {
                    let loop_labels = self.loops.last_mut().ok_or_else(|| {
                        format!("line {line}: 'continue' outside a loop")
                    })?;
                    loop_labels.continue_used = true;
                    loop_labels.continue_label.clone()
                };
                self.asm.goto(&target);
                Ok(())
            }
        }
    }

    /// One logical shift step on a single byte slot: carry
    /// cleared first so a zero shifts in.
    fn shift_byte(&mut self, slot: u8, dir: ShiftDir, symbol: &str) {
        self.asm
            .emit("BCF STATUS,C".to_string(), asm::bcf(STATUS, C_FLAG));
        match dir {
            ShiftDir::Left => self.asm.emit(
                format!("RLF {},F ; {symbol}", self.slot_name(slot)),
                asm::rlf_f(slot),
            ),
            ShiftDir::Right => self.asm.emit(
                format!("RRF {},F ; {symbol}", self.slot_name(slot)),
                asm::rrf_f(slot),
            ),
        }
    }

    /// One logical shift step on a u16 pair: the carry chains
    /// low -> high going left, high -> low going right.
    fn shift_pair(&mut self, lo: u8, hi: u8, dir: ShiftDir, symbol: &str) {
        self.asm
            .emit("BCF STATUS,C".to_string(), asm::bcf(STATUS, C_FLAG));
        match dir {
            ShiftDir::Left => {
                self.asm.emit(
                    format!("RLF {},F ; {symbol} low", self.slot_name(lo)),
                    asm::rlf_f(lo),
                );
                self.asm.emit(
                    format!("RLF {},F ; {symbol} high", self.slot_name(hi)),
                    asm::rlf_f(hi),
                );
            }
            ShiftDir::Right => {
                self.asm.emit(
                    format!("RRF {},F ; {symbol} high", self.slot_name(hi)),
                    asm::rrf_f(hi),
                );
                self.asm.emit(
                    format!("RRF {},F ; {symbol} low", self.slot_name(lo)),
                    asm::rrf_f(lo),
                );
            }
        }
    }

    /// Evaluate an expression into W. `depth` picks the temporary used
    /// to park the left side of a binary operation.
    fn expr(&mut self, expr: &Expr, depth: u8) -> Result<(), String> {
        match expr {
            Expr::Lit(value) => {
                if *value > 255 {
                    return Err(format!(
                        "literal {value} does not fit in u8 (0..=255)"
                    ));
                }
                self.asm
                    .emit(format!("MOVLW {value}"), asm::movlw(*value as u8));
                Ok(())
            }
            Expr::Var(name) => {
                let address = self.var_address(name)?;
                self.asm.emit(format!("MOVF {name},W"), asm::movf_w(address));
                Ok(())
            }
            Expr::PinRead(pin) => {
                // W = 0, unless the pin reads high: BTFSC skips the
                // MOVLW 1 when the pin is clear, so W ends up 0 or 1.
                self.asm.emit("MOVLW 0".to_string(), asm::movlw(0));
                self.asm.emit(
                    format!("BTFSC {},{}", pin.port.name(), pin.bit),
                    asm::btfsc(pin.port.addr(), pin.bit),
                );
                self.asm.emit("MOVLW 1".to_string(), asm::movlw(1));
                Ok(())
            }
            Expr::AdcRead(pin) => {
                // One conversion, result (0..=255) in W:
                // select channel + ADON, wait for the sample-and-
                // hold to charge (acquisition), set GO/DONE, poll
                // until hardware clears it, read ADRESH.
                let adcon0 = ADCON0_BASE | (pin.channel << 3);
                self.asm.emit(
                    format!(
                        "MOVLW 0x{adcon0:02X} ; ADCON0: AN{} ({}), Fosc/8, ADON=1",
                        pin.channel, pin.name
                    ),
                    asm::movlw(adcon0),
                );
                self.asm
                    .emit("MOVWF ADCON0".to_string(), asm::movwf(ADCON0));
                // Acquisition time: the datasheet wants roughly
                // 20 us after selecting a channel before GO. At
                // 4 MHz (1 us cycle) this 7-pass loop is ~21 us.
                // It borrows the delay inner counter, which holds
                // nothing between delays.
                self.asm.emit(
                    "MOVLW 7 ; acquisition ~20 us".to_string(),
                    asm::movlw(7),
                );
                self.asm.emit(
                    "MOVWF __adc_acq".to_string(),
                    asm::movwf(DELAY_INNER),
                );
                let acq_label = self.fresh_label("adc_acq");
                self.asm.label(&acq_label);
                self.asm.emit(
                    "DECFSZ __adc_acq,F".to_string(),
                    asm::decfsz_f(DELAY_INNER),
                );
                self.asm.goto(&acq_label);
                self.asm.emit(
                    "BSF ADCON0,GO/DONE ; start conversion".to_string(),
                    asm::bsf(ADCON0, GO_DONE),
                );
                let wait_label = self.fresh_label("adc_wait");
                self.asm.label(&wait_label);
                self.asm.emit(
                    "BTFSC ADCON0,GO/DONE ; still converting?".to_string(),
                    asm::btfsc(ADCON0, GO_DONE),
                );
                self.asm.goto(&wait_label);
                self.asm.emit(
                    "MOVF ADRESH,W ; 0..=255".to_string(),
                    asm::movf_w(ADRESH),
                );
                Ok(())
            }
            Expr::Index { name, index } => {
                self.point_fsr(name, index, depth)?;
                self.asm.emit(
                    format!("MOVF INDF,W ; {name}[index]"),
                    asm::movf_w(INDF),
                );
                Ok(())
            }
            Expr::Bin(left, op, right) => {
                let scratch = self.scratch();
                if depth >= scratch.temp_count {
                    return Err("expression nested too deeply".to_string());
                }
                let temp = scratch.temp_base + depth;
                self.expr(left, depth)?;
                self.asm
                    .emit(format!("MOVWF __tmp{depth}"), asm::movwf(temp));
                self.expr(right, depth + 1)?;
                match op {
                    // W = right + left (addition commutes).
                    BinOp::Add => {
                        self.asm
                            .emit(format!("ADDWF __tmp{depth},W"), asm::addwf_w(temp));
                    }
                    // SUBWF f,W computes f - W = left - right.
                    BinOp::Sub => {
                        self.asm
                            .emit(format!("SUBWF __tmp{depth},W"), asm::subwf_w(temp));
                    }
                    BinOp::And => {
                        self.asm
                            .emit(format!("ANDWF __tmp{depth},W ; &"), asm::andwf_w(temp));
                    }
                    BinOp::Or => {
                        self.asm
                            .emit(format!("IORWF __tmp{depth},W ; |"), asm::iorwf_w(temp));
                    }
                    BinOp::Xor => {
                        self.asm
                            .emit(format!("XORWF __tmp{depth},W ; ^"), asm::xorwf_w(temp));
                    }
                    // Variable-by-variable *, //, %: both operands
                    // are evaluated (left parked, right in W)
                    // before the __arith_* inputs load, so the
                    // subroutine never nests inside itself. The
                    // u8 operands promote to 16 bits with a zero
                    // high byte and the result wraps in u8.
                    BinOp::Mul | BinOp::FloorDiv | BinOp::Mod => {
                        let a_lo = self.arith_slot(0)?;
                        let a_hi = self.arith_slot(1)?;
                        let b_lo = self.arith_slot(2)?;
                        let b_hi = self.arith_slot(3)?;
                        let r_lo = self.arith_slot(4)?;
                        self.asm.emit(
                            "MOVWF __arith_b_lo".to_string(),
                            asm::movwf(b_lo),
                        );
                        self.asm.emit(
                            "CLRF __arith_b_hi".to_string(),
                            asm::clrf(b_hi),
                        );
                        self.asm.emit(
                            format!("MOVF __tmp{depth},W"),
                            asm::movf_w(temp),
                        );
                        self.asm.emit(
                            "MOVWF __arith_a_lo".to_string(),
                            asm::movwf(a_lo),
                        );
                        self.asm.emit(
                            "CLRF __arith_a_hi".to_string(),
                            asm::clrf(a_hi),
                        );
                        match op {
                            BinOp::Mul => {
                                self.asm.call("__mul16");
                                self.asm.emit(
                                    "MOVF __arith_r_lo,W ; product low byte"
                                        .to_string(),
                                    asm::movf_w(r_lo),
                                );
                            }
                            BinOp::FloorDiv => {
                                self.asm.call("__div16");
                                self.asm.emit(
                                    "MOVF __arith_a_lo,W ; quotient"
                                        .to_string(),
                                    asm::movf_w(a_lo),
                                );
                            }
                            _ => {
                                self.asm.call("__div16");
                                self.asm.emit(
                                    "MOVF __arith_r_lo,W ; remainder"
                                        .to_string(),
                                    asm::movf_w(r_lo),
                                );
                            }
                        }
                    }
                }
                Ok(())
            }
            Expr::Invert(inner) => {
                self.expr(inner, depth)?;
                self.asm.emit(
                    "XORLW 255 ; ~x in u8".to_string(),
                    asm::xorlw(0xFF),
                );
                Ok(())
            }
            Expr::Shift { left, dir, count } => {
                let scratch = self.scratch();
                if depth >= scratch.temp_count {
                    return Err("expression nested too deeply".to_string());
                }
                let temp = scratch.temp_base + depth;
                self.expr(left, depth)?;
                self.asm
                    .emit(format!("MOVWF __tmp{depth}"), asm::movwf(temp));
                let symbol = if *dir == ShiftDir::Left { "<<" } else { ">>" };
                match count.as_ref() {
                    // Literal count: unroll, or clear past the
                    // width (x << 8 is 0 in u8).
                    Expr16::Lit(n) => {
                        if *n >= 8 {
                            self.asm.emit(
                                format!("CLRF __tmp{depth} ; {symbol} {n}: past u8 width"),
                                asm::clrf(temp),
                            );
                        } else {
                            for _ in 0..*n {
                                self.shift_byte(temp, *dir, symbol);
                            }
                        }
                    }
                    // Variable count: cap first (8 or more, or
                    // any high byte, gives 0), then loop the
                    // count down. The count pair sits above
                    // this depth's parked temporary.
                    _ => {
                        let pair_depth = depth / 2 + 1;
                        let (c_lo, c_hi) = self.expr16(count, pair_depth)?;
                        let zero_label = self.fresh_label("shift_zero");
                        let loop_label = self.fresh_label("shift_loop");
                        let done_label = self.fresh_label("shift_done");
                        self.asm.emit(
                            format!("MOVF {},W ; shift count high", self.slot_name(c_hi)),
                            asm::movf_w(c_hi),
                        );
                        self.asm.emit(
                            "BTFSS STATUS,Z ; count >= 256: result 0".to_string(),
                            asm::btfss(STATUS, Z_FLAG),
                        );
                        self.asm.goto(&zero_label);
                        self.asm.emit(
                            "MOVLW 8".to_string(),
                            asm::movlw(8),
                        );
                        self.asm.emit(
                            format!("SUBWF {},W ; count - 8", self.slot_name(c_lo)),
                            asm::subwf_w(c_lo),
                        );
                        self.asm.emit(
                            "BTFSC STATUS,C ; count >= 8: result 0".to_string(),
                            asm::btfsc(STATUS, C_FLAG),
                        );
                        self.asm.goto(&zero_label);
                        self.asm.emit(
                            format!("MOVF {},W", self.slot_name(c_lo)),
                            asm::movf_w(c_lo),
                        );
                        self.asm.emit(
                            "BTFSC STATUS,Z ; count 0: unchanged".to_string(),
                            asm::btfsc(STATUS, Z_FLAG),
                        );
                        self.asm.goto(&done_label);
                        self.asm.label(&loop_label);
                        self.shift_byte(temp, *dir, symbol);
                        self.asm.emit(
                            format!("DECFSZ {},F ; shift count down", self.slot_name(c_lo)),
                            asm::decfsz_f(c_lo),
                        );
                        self.asm.goto(&loop_label);
                        self.asm.goto(&done_label);
                        self.asm.label(&zero_label);
                        self.asm.emit(
                            format!("CLRF __tmp{depth} ; shifted past u8 width"),
                            asm::clrf(temp),
                        );
                        self.asm.label(&done_label);
                        self.asm.emit("NOP ; shift done".to_string(), asm::nop());
                    }
                }
                self.asm.emit(
                    format!("MOVF __tmp{depth},W ; {symbol} result"),
                    asm::movf_w(temp),
                );
                Ok(())
            }
            // The return value arrives in W, exactly where an
            // expression result belongs. Arguments evaluate above
            // this depth's parked temporaries; the callee runs at
            // a deeper call level with its own scratch, so a value
            // parked in this level's temporaries or __cmp survives
            // the call.
            Expr::Call { name, args, .. } => self.call(name, args, depth),
            Expr::UartAny => {
                // W = 0, unless RCIF says a byte is waiting.
                self.asm.emit("MOVLW 0".to_string(), asm::movlw(0));
                self.asm.emit(
                    "BTFSC PIR1,RCIF ; byte waiting?".to_string(),
                    asm::btfsc(PIR1, RCIF),
                );
                self.asm.emit("MOVLW 1".to_string(), asm::movlw(1));
                Ok(())
            }
            Expr::UartReadChar => {
                // Block for RCIF, recover from receiver errors,
                // return RCREG in W. An overrun (OERR: bytes
                // arrived faster than they were read) stops the
                // receiver until CREN is toggled; a framing
                // error (FERR: bad stop bit, e.g. wrong baud)
                // marks the byte in RCREG, which is discarded.
                let wait_label = self.fresh_label("uart_rx_wait");
                let ferr_label = self.fresh_label("uart_rx_ferr");
                let read_label = self.fresh_label("uart_rx_read");
                self.asm.label(&wait_label);
                self.asm.emit(
                    "BTFSS PIR1,RCIF ; byte waiting?".to_string(),
                    asm::btfss(PIR1, RCIF),
                );
                self.asm.goto(&wait_label);
                self.asm.emit(
                    "BTFSS RCSTA,OERR ; overrun?".to_string(),
                    asm::btfss(RCSTA, OERR),
                );
                self.asm.goto(&ferr_label);
                self.asm.emit(
                    "BCF RCSTA,CREN ; clear overrun".to_string(),
                    asm::bcf(RCSTA, CREN),
                );
                self.asm.emit(
                    "BSF RCSTA,CREN ; receiver back on".to_string(),
                    asm::bsf(RCSTA, CREN),
                );
                self.asm.goto(&wait_label);
                self.asm.label(&ferr_label);
                self.asm.emit(
                    "BTFSS RCSTA,FERR ; framing error?".to_string(),
                    asm::btfss(RCSTA, FERR),
                );
                self.asm.goto(&read_label);
                self.asm.emit(
                    "MOVF RCREG,W ; discard bad byte (clears FERR)"
                        .to_string(),
                    asm::movf_w(RCREG),
                );
                self.asm.goto(&wait_label);
                self.asm.label(&read_label);
                self.asm.emit(
                    "MOVF RCREG,W ; received byte".to_string(),
                    asm::movf_w(RCREG),
                );
                Ok(())
            }
            Expr::Select { cond, then, els } => {
                // The condition comparison reuses __cmp, which an
                // enclosing comparison may have parked its left
                // side in (string == f-string digits). Save it in
                // this depth's temporary and restore it after,
                // parking the result one temporary deeper.
                let scratch = self.scratch();
                if depth + 1 >= scratch.temp_count {
                    return Err("expression nested too deeply".to_string());
                }
                let save = scratch.temp_base + depth;
                let result = save + 1;
                self.asm.emit(
                    "MOVF __cmp,W ; select: save comparison slot".to_string(),
                    asm::movf_w(scratch.cmp),
                );
                self.asm.emit(
                    format!("MOVWF __tmp{depth}"),
                    asm::movwf(save),
                );
                let else_label = self.fresh_label("select_else");
                let end_label = self.fresh_label("select_end");
                self.jump_if_false(cond, &else_label)?;
                self.expr(then, depth + 1)?;
                self.asm.goto(&end_label);
                self.asm.label(&else_label);
                self.expr(els, depth + 1)?;
                self.asm.label(&end_label);
                self.asm.emit(
                    format!("MOVWF __tmp{} ; select result", depth + 1),
                    asm::movwf(result),
                );
                self.asm.emit(
                    format!("MOVF __tmp{depth},W ; select: restore __cmp"),
                    asm::movf_w(save),
                );
                self.asm.emit("MOVWF __cmp".to_string(), asm::movwf(scratch.cmp));
                self.asm.emit(
                    format!("MOVF __tmp{},W ; select done", depth + 1),
                    asm::movf_w(result),
                );
                Ok(())
            }
            Expr::LowByte(inner) => {
                // u8(x): evaluate the u16 value into a pair clear
                // of this depth's parked temporaries, keep low.
                let (lo, _hi) = self.expr16(inner, depth.div_ceil(2))?;
                self.asm.emit(
                    format!(
                        "MOVF __tmp{},W ; u8() low byte",
                        lo - self.scratch().temp_base
                    ),
                    asm::movf_w(lo),
                );
                Ok(())
            }
        }
    }

    /// Evaluate a u16 expression into the temporary pair at
    /// `pair_depth` (two scratch bytes: low, high) and return
    /// their addresses. Nested u16 operations use deeper pairs;
    /// a u8 subexpression inside evaluates above the pair, so
    /// parked pairs below are never clobbered. Addition and
    /// subtraction propagate carry/borrow between the bytes and
    /// wrap modulo 65536.
    fn expr16(&mut self, expr: &Expr16, pair_depth: u8) -> Result<(u8, u8), String> {
        let scratch = self.scratch();
        if 2 * pair_depth + 1 >= scratch.temp_count {
            return Err("u16 expression nested too deeply".to_string());
        }
        let lo = scratch.temp_base + 2 * pair_depth;
        let hi = lo + 1;
        let lo_name = format!("__tmp{}", 2 * pair_depth);
        let hi_name = format!("__tmp{}", 2 * pair_depth + 1);
        match expr {
            Expr16::Lit(value) => {
                self.asm.emit(
                    format!("MOVLW {} ; u16 {value} low", value & 0xFF),
                    asm::movlw((value & 0xFF) as u8),
                );
                self.asm.emit(format!("MOVWF {lo_name}"), asm::movwf(lo));
                if value >> 8 == 0 {
                    self.asm.emit(format!("CLRF {hi_name} ; u16 high"), asm::clrf(hi));
                } else {
                    self.asm.emit(
                        format!("MOVLW {} ; u16 {value} high", value >> 8),
                        asm::movlw((value >> 8) as u8),
                    );
                    self.asm.emit(format!("MOVWF {hi_name}"), asm::movwf(hi));
                }
                Ok((lo, hi))
            }
            Expr16::Var(name) => {
                let address = self.var_address(name)?;
                self.asm
                    .emit(format!("MOVF {name},W ; u16 low"), asm::movf_w(address));
                self.asm.emit(format!("MOVWF {lo_name}"), asm::movwf(lo));
                self.asm.emit(
                    format!("MOVF {name}+1,W ; u16 high"),
                    asm::movf_w(address + 1),
                );
                self.asm.emit(format!("MOVWF {hi_name}"), asm::movwf(hi));
                Ok((lo, hi))
            }
            Expr16::FromU8(inner) => {
                // The u8 expression parks its own operands at
                // temporaries from 2*pair_depth+2 up, above this
                // pair and every enclosing pair.
                self.expr(inner, 2 * pair_depth + 2)?;
                self.asm.emit(
                    format!("MOVWF {lo_name} ; promoted u8 low"),
                    asm::movwf(lo),
                );
                self.asm
                    .emit(format!("CLRF {hi_name} ; promoted u8 high"), asm::clrf(hi));
                Ok((lo, hi))
            }
            Expr16::AdcRead(pin) => {
                // Same conversion as the u8 read (ADFM = 0, left
                // justified): ADRESH holds value bits 9..2 and
                // ADRESL (bank 1) bits 7..6 hold value bits 1..0.
                // Rebuild value = (ADRESH << 2) | (ADRESL >> 6).
                let adcon0 = ADCON0_BASE | (pin.channel << 3);
                self.asm.emit(
                    format!(
                        "MOVLW 0x{adcon0:02X} ; ADCON0: AN{} ({}), Fosc/8, ADON=1",
                        pin.channel, pin.name
                    ),
                    asm::movlw(adcon0),
                );
                self.asm
                    .emit("MOVWF ADCON0".to_string(), asm::movwf(ADCON0));
                self.asm.emit(
                    "MOVLW 7 ; acquisition ~20 us".to_string(),
                    asm::movlw(7),
                );
                self.asm.emit(
                    "MOVWF __adc_acq".to_string(),
                    asm::movwf(DELAY_INNER),
                );
                let acq_label = self.fresh_label("adc_acq");
                self.asm.label(&acq_label);
                self.asm.emit(
                    "DECFSZ __adc_acq,F".to_string(),
                    asm::decfsz_f(DELAY_INNER),
                );
                self.asm.goto(&acq_label);
                self.asm.emit(
                    "BSF ADCON0,GO/DONE ; start conversion".to_string(),
                    asm::bsf(ADCON0, GO_DONE),
                );
                let wait_label = self.fresh_label("adc_wait");
                self.asm.label(&wait_label);
                self.asm.emit(
                    "BTFSC ADCON0,GO/DONE ; still converting?".to_string(),
                    asm::btfsc(ADCON0, GO_DONE),
                );
                self.asm.goto(&wait_label);
                // Low byte: ADRESH << 2 (bits 9..2 -> 7..0).
                self.asm.emit(
                    "MOVF ADRESH,W ; ADC bits 9..2".to_string(),
                    asm::movf_w(ADRESH),
                );
                self.asm.emit(format!("MOVWF {lo_name}"), asm::movwf(lo));
                for _ in 0..2 {
                    self.asm
                        .emit("BCF STATUS,C".to_string(), asm::bcf(STATUS, C_FLAG));
                    self.asm.emit(
                        format!("RLF {lo_name},F ; ADRESH << 2"),
                        asm::rlf_f(lo),
                    );
                }
                // Low two bits from ADRESL (bank 1, same f as
                // ADRESH with RP0 = 1), shifted down into the
                // scratch high byte, then OR-ed in.
                self.asm
                    .emit("BSF STATUS,RP0 ; ADRESL is in bank 1".to_string(), asm::bsf(STATUS, RP0));
                self.asm.emit(
                    "MOVF ADRESL,W ; ADC bits 1..0 in bits 7..6".to_string(),
                    asm::movf_w(ADRESH),
                );
                self.asm
                    .emit("BCF STATUS,RP0".to_string(), asm::bcf(STATUS, RP0));
                self.asm.emit(format!("MOVWF {hi_name}"), asm::movwf(hi));
                for _ in 0..6 {
                    self.asm
                        .emit("BCF STATUS,C".to_string(), asm::bcf(STATUS, C_FLAG));
                    self.asm.emit(
                        format!("RRF {hi_name},F ; ADRESL >> 6"),
                        asm::rrf_f(hi),
                    );
                }
                self.asm.emit(
                    format!("MOVF {hi_name},W"),
                    asm::movf_w(hi),
                );
                self.asm.emit(
                    format!("IORWF {lo_name},F ; read_u16 low byte (0..=1023)"),
                    asm::iorwf_f(lo),
                );
                // High byte: ADRESH >> 6 (bits 9..8).
                self.asm.emit(
                    "MOVF ADRESH,W".to_string(),
                    asm::movf_w(ADRESH),
                );
                self.asm.emit(format!("MOVWF {hi_name}"), asm::movwf(hi));
                for _ in 0..6 {
                    self.asm
                        .emit("BCF STATUS,C".to_string(), asm::bcf(STATUS, C_FLAG));
                    self.asm.emit(
                        format!("RRF {hi_name},F ; ADRESH >> 6"),
                        asm::rrf_f(hi),
                    );
                }
                Ok((lo, hi))
            }
            Expr16::Bin(left, op, right) => {
                let (left_lo, left_hi) = self.expr16(left, pair_depth)?;
                let (right_lo, right_hi) = self.expr16(right, pair_depth + 1)?;
                match op {
                    BinOp::Add => {
                        self.add_pair(left_lo, left_hi, right_lo, right_hi);
                    }
                    BinOp::Sub => {
                        self.sub_pair(left_lo, left_hi, right_lo, right_hi);
                    }
                    // Bitwise operators work byte by byte.
                    BinOp::And | BinOp::Or | BinOp::Xor => {
                        let (mnemonic, symbol) = match op {
                            BinOp::And => ("ANDWF", "&"),
                            BinOp::Or => ("IORWF", "|"),
                            _ => ("XORWF", "^"),
                        };
                        for (dst, src_byte, half) in [
                            (left_lo, right_lo, "low"),
                            (left_hi, right_hi, "high"),
                        ] {
                            self.asm.emit(
                                format!("MOVF {},W", self.slot_name(src_byte)),
                                asm::movf_w(src_byte),
                            );
                            let word = match op {
                                BinOp::And => asm::andwf_f(dst),
                                BinOp::Or => asm::iorwf_f(dst),
                                _ => asm::xorwf_f(dst),
                            };
                            self.asm.emit(
                                format!(
                                    "{mnemonic} {},F ; {symbol} {half}",
                                    self.slot_name(dst)
                                ),
                                word,
                            );
                        }
                    }
                    // Variable-by-variable *, //, % through the
                    // shared subroutines; operands are fully
                    // evaluated into pairs before the __arith_*
                    // inputs load, so they never nest.
                    BinOp::Mul | BinOp::FloorDiv | BinOp::Mod => {
                        let a_lo = self.arith_slot(0)?;
                        let a_hi = self.arith_slot(1)?;
                        let b_lo = self.arith_slot(2)?;
                        let b_hi = self.arith_slot(3)?;
                        let r_lo = self.arith_slot(4)?;
                        let r_hi = self.arith_slot(5)?;
                        self.copy_pair(a_lo, a_hi, left_lo, left_hi);
                        self.copy_pair(b_lo, b_hi, right_lo, right_hi);
                        match op {
                            BinOp::Mul => {
                                self.asm.call("__mul16");
                                self.copy_pair(left_lo, left_hi, r_lo, r_hi);
                            }
                            BinOp::FloorDiv => {
                                self.asm.call("__div16");
                                self.copy_pair(left_lo, left_hi, a_lo, a_hi);
                            }
                            _ => {
                                self.asm.call("__div16");
                                self.copy_pair(left_lo, left_hi, r_lo, r_hi);
                            }
                        }
                    }
                }
                Ok((lo, hi))
            }
            Expr16::Invert(inner) => {
                let (inner_lo, inner_hi) = self.expr16(inner, pair_depth)?;
                for slot in [inner_lo, inner_hi] {
                    self.asm.emit(
                        format!("MOVF {},W", self.slot_name(slot)),
                        asm::movf_w(slot),
                    );
                    self.asm.emit(
                        "XORLW 255 ; ~x in u16".to_string(),
                        asm::xorlw(0xFF),
                    );
                    self.asm.emit(
                        format!("MOVWF {}", self.slot_name(slot)),
                        asm::movwf(slot),
                    );
                }
                Ok((lo, hi))
            }
            Expr16::Shift { left, dir, count } => {
                let (left_lo, left_hi) = self.expr16(left, pair_depth)?;
                let symbol = if *dir == ShiftDir::Left { "<<" } else { ">>" };
                match count.as_ref() {
                    Expr16::Lit(n) => {
                        if *n >= 16 {
                            self.asm.emit(
                                format!("CLRF {lo_name} ; {symbol} {n}: past u16 width"),
                                asm::clrf(left_lo),
                            );
                            self.asm.emit(
                                format!("CLRF {hi_name}"),
                                asm::clrf(left_hi),
                            );
                        } else {
                            for _ in 0..*n {
                                self.shift_pair(left_lo, left_hi, *dir, symbol);
                            }
                        }
                    }
                    _ => {
                        let (c_lo, c_hi) =
                            self.expr16(count, pair_depth + 1)?;
                        let zero_label = self.fresh_label("shift16_zero");
                        let loop_label = self.fresh_label("shift16_loop");
                        let done_label = self.fresh_label("shift16_done");
                        self.asm.emit(
                            format!("MOVF {},W ; shift count high", self.slot_name(c_hi)),
                            asm::movf_w(c_hi),
                        );
                        self.asm.emit(
                            "BTFSS STATUS,Z ; count >= 256: result 0".to_string(),
                            asm::btfss(STATUS, Z_FLAG),
                        );
                        self.asm.goto(&zero_label);
                        self.asm.emit("MOVLW 16".to_string(), asm::movlw(16));
                        self.asm.emit(
                            format!("SUBWF {},W ; count - 16", self.slot_name(c_lo)),
                            asm::subwf_w(c_lo),
                        );
                        self.asm.emit(
                            "BTFSC STATUS,C ; count >= 16: result 0".to_string(),
                            asm::btfsc(STATUS, C_FLAG),
                        );
                        self.asm.goto(&zero_label);
                        self.asm.emit(
                            format!("MOVF {},W", self.slot_name(c_lo)),
                            asm::movf_w(c_lo),
                        );
                        self.asm.emit(
                            "BTFSC STATUS,Z ; count 0: unchanged".to_string(),
                            asm::btfsc(STATUS, Z_FLAG),
                        );
                        self.asm.goto(&done_label);
                        self.asm.label(&loop_label);
                        self.shift_pair(left_lo, left_hi, *dir, symbol);
                        self.asm.emit(
                            format!("DECFSZ {},F ; shift count down", self.slot_name(c_lo)),
                            asm::decfsz_f(c_lo),
                        );
                        self.asm.goto(&loop_label);
                        self.asm.goto(&done_label);
                        self.asm.label(&zero_label);
                        self.asm.emit(
                            format!("CLRF {lo_name} ; shifted past u16 width"),
                            asm::clrf(left_lo),
                        );
                        self.asm.emit(
                            format!("CLRF {hi_name}"),
                            asm::clrf(left_hi),
                        );
                        self.asm.label(&done_label);
                        self.asm.emit("NOP ; shift done".to_string(), asm::nop());
                    }
                }
                Ok((lo, hi))
            }
            Expr16::MulConst(inner, factor) => {
                // Operand evaluated once into the deeper pair;
                // result accumulates it `factor` times.
                let (src_lo, src_hi) = self.expr16(inner, pair_depth + 1)?;
                self.asm.emit(format!("CLRF {lo_name} ; u16 product low"), asm::clrf(lo));
                self.asm.emit(format!("CLRF {hi_name} ; u16 product high"), asm::clrf(hi));
                for _ in 0..*factor {
                    self.add_pair(lo, hi, src_lo, src_hi);
                }
                Ok((lo, hi))
            }
            Expr16::Call { name, args, .. } => {
                self.call(name, args, 2 * pair_depth)?;
                let ret_hi = self.ret_hi.ok_or_else(|| {
                    "u16 call in a program with no u16 function".to_string()
                })?;
                self.asm.emit(
                    format!("MOVWF {lo_name} ; u16 return low"),
                    asm::movwf(lo),
                );
                self.asm.emit(
                    "MOVF __ret_hi,W ; u16 return high".to_string(),
                    asm::movf_w(ret_hi),
                );
                self.asm.emit(format!("MOVWF {hi_name}"), asm::movwf(hi));
                Ok((lo, hi))
            }
        }
    }

    /// Display name of a scratch slot for the listing:
    /// __tmpN for expression temporaries, __arith_* for the
    /// multiply/divide block.
    fn slot_name(&self, address: u8) -> String {
        if let Some(base) = self.arith_base {
            if (base..base + 8).contains(&address) {
                return [
                    "__arith_a_lo",
                    "__arith_a_hi",
                    "__arith_b_lo",
                    "__arith_b_hi",
                    "__arith_r_lo",
                    "__arith_r_hi",
                    "__arith_cnt",
                    "__arith_tmp",
                ][(address - base) as usize]
                    .to_string();
            }
        }
        format!("__tmp{}", address - self.scratch().temp_base)
    }

    /// One __arith_* slot address by offset (0=a_lo .. 7=tmp).
    fn arith_slot(&self, offset: u8) -> Result<u8, String> {
        self.arith_base
            .map(|base| base + offset)
            .ok_or_else(|| "multiply/divide without arith scratch".to_string())
    }

    /// dst pair += src pair, with carry from low to high.
    /// INCF does not touch C, so the carry test stays valid.
    fn add_pair(&mut self, dst_lo: u8, dst_hi: u8, src_lo: u8, src_hi: u8) {
        self.asm.emit(
            format!("MOVF {},W", self.slot_name(src_lo)),
            asm::movf_w(src_lo),
        );
        self.asm.emit(
            format!("ADDWF {},F ; u16 low + low", self.slot_name(dst_lo)),
            asm::addwf_f(dst_lo),
        );
        self.asm.emit(
            "BTFSC STATUS,C ; carry into high byte".to_string(),
            asm::btfsc(STATUS, C_FLAG),
        );
        self.asm.emit(
            format!("INCF {},F", self.slot_name(dst_hi)),
            asm::incf_f(dst_hi),
        );
        self.asm.emit(
            format!("MOVF {},W", self.slot_name(src_hi)),
            asm::movf_w(src_hi),
        );
        self.asm.emit(
            format!("ADDWF {},F ; u16 high + high", self.slot_name(dst_hi)),
            asm::addwf_f(dst_hi),
        );
    }

    /// dst pair -= src pair, with borrow from low to high.
    /// The value is exact; the final C flag is NOT a reliable
    /// borrow indicator (the DECF-then-subtract high byte can
    /// mask it), so callers must not test it — __div16
    /// compares before subtracting for exactly this reason.
    fn sub_pair(&mut self, dst_lo: u8, dst_hi: u8, src_lo: u8, src_hi: u8) {
        self.asm.emit(
            format!("MOVF {},W", self.slot_name(src_lo)),
            asm::movf_w(src_lo),
        );
        self.asm.emit(
            format!("SUBWF {},F ; u16 low - low", self.slot_name(dst_lo)),
            asm::subwf_f(dst_lo),
        );
        self.asm.emit(
            "BTFSS STATUS,C ; borrow from high byte?".to_string(),
            asm::btfss(STATUS, C_FLAG),
        );
        self.asm.emit(
            format!("DECF {},F", self.slot_name(dst_hi)),
            asm::decf_f(dst_hi),
        );
        self.asm.emit(
            format!("MOVF {},W", self.slot_name(src_hi)),
            asm::movf_w(src_hi),
        );
        self.asm.emit(
            format!("SUBWF {},F ; u16 high - high", self.slot_name(dst_hi)),
            asm::subwf_f(dst_hi),
        );
    }

    /// Copy a pair of slots (low, high) into another pair.
    fn copy_pair(&mut self, dst_lo: u8, dst_hi: u8, src_lo: u8, src_hi: u8) {
        self.asm.emit(
            format!("MOVF {},W", self.slot_name(src_lo)),
            asm::movf_w(src_lo),
        );
        self.asm.emit(
            format!("MOVWF {}", self.slot_name(dst_lo)),
            asm::movwf(dst_lo),
        );
        self.asm.emit(
            format!("MOVF {},W", self.slot_name(src_hi)),
            asm::movf_w(src_hi),
        );
        self.asm.emit(
            format!("MOVWF {}", self.slot_name(dst_hi)),
            asm::movwf(dst_hi),
        );
    }

    /// Emit code that jumps to `false_label` when the condition is false
    /// and falls through when it is true.
    ///
    /// Comparisons compute a - b with SUBWF, which sets:
    ///   Z = 1  iff  a == b
    ///   C = 1  iff  a >= b   (no borrow)
    ///   C = 0  iff  a <  b   (borrow)
    /// Each test is a BTFSC/BTFSS that skips the GOTO when the
    /// condition holds:
    ///   a == b : skip jump when Z = 1        -> BTFSS STATUS,Z
    ///   a != b : skip jump when Z = 0        -> BTFSC STATUS,Z
    ///   a <  b : skip jump when C = 0        -> BTFSC STATUS,C
    ///   a >= b : skip jump when C = 1        -> BTFSS STATUS,C
    ///   a >  b : false when C = 0 or Z = 1   -> BTFSS C / BTFSC Z
    ///   a <= b : false when C = 1 and Z = 0  -> two checks below
    fn jump_if_false(&mut self, cond: &Cond, false_label: &str) -> Result<(), String> {
        match cond {
            Cond::True => Ok(()),
            Cond::False => {
                self.asm.goto(false_label);
                Ok(())
            }
            // `a and b`: either side false jumps out. When `a` is
            // false the jump skips `b`'s code entirely — that is
            // the short-circuit (no pin read, no call).
            Cond::And(left, right) => {
                self.jump_if_false(left, false_label)?;
                self.jump_if_false(right, false_label)
            }
            // `a or b`: a true `a` jumps over `b`'s code to the
            // fall-through; only a false `a` evaluates `b`.
            Cond::Or(left, right) => {
                let true_label = self.fresh_label("or_true");
                self.jump_if_true(left, &true_label)?;
                self.jump_if_false(right, false_label)?;
                self.asm.label(&true_label);
                // Attach the label to a NOP so it always exists.
                self.asm.emit("NOP ; or short-circuit".to_string(), asm::nop());
                Ok(())
            }
            Cond::Cmp16(left, op, right) => {
                self.jump_if_false_cmp16(left, *op, right, false_label)
            }
            Cond::Cmp(left, op, right) => {
                let cmp = self.scratch().cmp;
                self.expr(left, 0)?;
                self.asm.emit("MOVWF __cmp".to_string(), asm::movwf(cmp));
                self.expr(right, 0)?;
                // W = __cmp - W = left - right; flags describe the relation.
                self.asm
                    .emit("SUBWF __cmp,W".to_string(), asm::subwf_w(cmp));
                match op {
                    CmpOp::Eq => self.skip_jump_if_bit(STATUS, Z_FLAG, true, false_label),
                    CmpOp::Ne => self.skip_jump_if_bit(STATUS, Z_FLAG, false, false_label),
                    CmpOp::Lt => self.skip_jump_if_bit(STATUS, C_FLAG, false, false_label),
                    CmpOp::Ge => self.skip_jump_if_bit(STATUS, C_FLAG, true, false_label),
                    CmpOp::Gt => {
                        // Jump if C = 0 (a < b) or Z = 1 (a == b).
                        self.skip_jump_if_bit(STATUS, C_FLAG, true, false_label);
                        self.skip_jump_if_bit(STATUS, Z_FLAG, false, false_label);
                    }
                    CmpOp::Le => {
                        // True when C = 0 (a < b) or Z = 1 (a == b).
                        // If Z = 1 we are done: skip both jumps.
                        let ok_label = self.fresh_label("cmp_ok");
                        self.asm.emit(
                            "BTFSC STATUS,Z".to_string(),
                            asm::btfsc(STATUS, Z_FLAG),
                        );
                        self.asm.goto(&ok_label);
                        // Here a != b, so a <= b iff C = 0.
                        self.skip_jump_if_bit(STATUS, C_FLAG, false, false_label);
                        self.asm.label(&ok_label);
                        // Attach the label to a NOP so it always exists.
                        self.asm.emit("NOP ; comparison ok".to_string(), asm::nop());
                    }
                }
                Ok(())
            }
        }
    }

    /// Jump to `false_label` when a 16-bit comparison is false.
    /// High bytes decide first; only equal high bytes fall
    /// through to the low-byte comparison. `>`/`<=` swap the
    /// operands into `<`/`>=`. Each byte comparison is
    /// `SUBWF` (left - right): Z = equal, C = left >= right.
    fn jump_if_false_cmp16(
        &mut self,
        left: &Expr16,
        op: CmpOp,
        right: &Expr16,
        false_label: &str,
    ) -> Result<(), String> {
        let (left, op, right) = match op {
            CmpOp::Gt => (right, CmpOp::Lt, left),
            CmpOp::Le => (right, CmpOp::Ge, left),
            _ => (left, op, right),
        };
        let (a_lo, a_hi) = self.expr16(left, 0)?;
        let (b_lo, b_hi) = self.expr16(right, 1)?;
        // Compare one byte pair: W = b, SUBWF a,W leaves
        // a - b in the flags (Z equal, C a >= b).
        let compare_byte = |gen: &mut Self, a: u8, b: u8, what: &str| {
            let temp_base = gen.scratch().temp_base;
            gen.asm.emit(
                format!("MOVF __tmp{},W", b - temp_base),
                asm::movf_w(b),
            );
            gen.asm.emit(
                format!("SUBWF __tmp{},W ; u16 compare {what}", a - temp_base),
                asm::subwf_w(a),
            );
        };
        match op {
            CmpOp::Eq => {
                compare_byte(self, a_hi, b_hi, "high");
                self.skip_jump_if_bit(STATUS, Z_FLAG, true, false_label);
                compare_byte(self, a_lo, b_lo, "low");
                self.skip_jump_if_bit(STATUS, Z_FLAG, true, false_label);
            }
            CmpOp::Ne => {
                let lo_label = self.fresh_label("cmp16_lo");
                let ok_label = self.fresh_label("cmp16_ok");
                compare_byte(self, a_hi, b_hi, "high");
                // High bytes differ: not equal, done. Equal:
                // the low bytes decide.
                self.asm.emit(
                    "BTFSC STATUS,Z".to_string(),
                    asm::btfsc(STATUS, Z_FLAG),
                );
                self.asm.goto(&lo_label);
                self.asm.goto(&ok_label);
                self.asm.label(&lo_label);
                compare_byte(self, a_lo, b_lo, "low");
                self.asm.emit(
                    "BTFSC STATUS,Z".to_string(),
                    asm::btfsc(STATUS, Z_FLAG),
                );
                self.asm.goto(false_label);
                self.asm.label(&ok_label);
                self.asm.emit("NOP ; u16 != ok".to_string(), asm::nop());
            }
            CmpOp::Lt => {
                let lo_label = self.fresh_label("cmp16_lo");
                let ok_label = self.fresh_label("cmp16_ok");
                compare_byte(self, a_hi, b_hi, "high");
                // a_hi < b_hi (C = 0): true. a_hi > b_hi
                // (C = 1, Z = 0): false. Equal: low decides.
                self.asm.emit(
                    "BTFSS STATUS,C".to_string(),
                    asm::btfss(STATUS, C_FLAG),
                );
                self.asm.goto(&ok_label);
                self.asm.emit(
                    "BTFSC STATUS,Z".to_string(),
                    asm::btfsc(STATUS, Z_FLAG),
                );
                self.asm.goto(&lo_label);
                self.asm.goto(false_label);
                self.asm.label(&lo_label);
                compare_byte(self, a_lo, b_lo, "low");
                self.skip_jump_if_bit(STATUS, C_FLAG, false, false_label);
                self.asm.label(&ok_label);
                self.asm.emit("NOP ; u16 < ok".to_string(), asm::nop());
            }
            CmpOp::Ge => {
                let lo_label = self.fresh_label("cmp16_lo");
                let ok_label = self.fresh_label("cmp16_ok");
                compare_byte(self, a_hi, b_hi, "high");
                // Equal high bytes: low decides. a_hi > b_hi
                // (C = 1, Z = 0): true. a_hi < b_hi: false.
                self.asm.emit(
                    "BTFSC STATUS,Z".to_string(),
                    asm::btfsc(STATUS, Z_FLAG),
                );
                self.asm.goto(&lo_label);
                self.asm.emit(
                    "BTFSS STATUS,C".to_string(),
                    asm::btfss(STATUS, C_FLAG),
                );
                self.asm.goto(false_label);
                self.asm.goto(&ok_label);
                self.asm.label(&lo_label);
                compare_byte(self, a_lo, b_lo, "low");
                self.skip_jump_if_bit(STATUS, C_FLAG, true, false_label);
                self.asm.label(&ok_label);
                self.asm.emit("NOP ; u16 >= ok".to_string(), asm::nop());
            }
            CmpOp::Gt | CmpOp::Le => unreachable!("swapped above"),
        }
        Ok(())
    }

    /// Emit code that jumps to `true_label` when the condition is
    /// true and falls through when it is false. The dual of
    /// `jump_if_false`, used for the left side of `or` (and nested
    /// combinations), with the same short-circuiting: in `a and b`
    /// a false `a` skips `b`; in `a or b` a true `a` skips `b`.
    fn jump_if_true(&mut self, cond: &Cond, true_label: &str) -> Result<(), String> {
        match cond {
            Cond::True => {
                self.asm.goto(true_label);
                Ok(())
            }
            Cond::False => Ok(()),
            // A comparison jumps-if-true exactly when its inverse
            // jumps-if-false.
            Cond::Cmp(left, op, right) => {
                let inverted = match op {
                    CmpOp::Eq => CmpOp::Ne,
                    CmpOp::Ne => CmpOp::Eq,
                    CmpOp::Lt => CmpOp::Ge,
                    CmpOp::Ge => CmpOp::Lt,
                    CmpOp::Gt => CmpOp::Le,
                    CmpOp::Le => CmpOp::Gt,
                };
                self.jump_if_false(
                    &Cond::Cmp(left.clone(), inverted, right.clone()),
                    true_label,
                )
            }
            Cond::Cmp16(left, op, right) => {
                let inverted = match op {
                    CmpOp::Eq => CmpOp::Ne,
                    CmpOp::Ne => CmpOp::Eq,
                    CmpOp::Lt => CmpOp::Ge,
                    CmpOp::Ge => CmpOp::Lt,
                    CmpOp::Gt => CmpOp::Le,
                    CmpOp::Le => CmpOp::Gt,
                };
                self.jump_if_false(
                    &Cond::Cmp16(left.clone(), inverted, right.clone()),
                    true_label,
                )
            }
            Cond::And(left, right) => {
                let false_label = self.fresh_label("and_false");
                self.jump_if_false(left, &false_label)?;
                self.jump_if_true(right, true_label)?;
                self.asm.label(&false_label);
                self.asm.emit("NOP ; and short-circuit".to_string(), asm::nop());
                Ok(())
            }
            Cond::Or(left, right) => {
                self.jump_if_true(left, true_label)?;
                self.jump_if_true(right, true_label)
            }
        }
    }

    /// Emit `BTFSS/BTFSC f,b` + `GOTO false_label`, arranged so the jump
    /// is skipped exactly when bit `b` of `f` equals `wanted`.
    fn skip_jump_if_bit(&mut self, f: u8, b: u8, wanted: bool, false_label: &str) {
        let bit_name = if f == STATUS && b == Z_FLAG {
            "STATUS,Z".to_string()
        } else if f == STATUS && b == C_FLAG {
            "STATUS,C".to_string()
        } else {
            format!("0x{f:02X},{b}")
        };
        if wanted {
            // Skip the GOTO when the bit is set.
            self.asm
                .emit(format!("BTFSS {bit_name}"), asm::btfss(f, b));
        } else {
            // Skip the GOTO when the bit is clear.
            self.asm
                .emit(format!("BTFSC {bit_name}"), asm::btfsc(f, b));
        }
        self.asm.goto(false_label);
    }

    /// Make a PWM pin an output (TRISC lives in bank 1).
    fn pwm_pin_output(&mut self, channel: PwmChannel) {
        self.asm
            .emit("BSF STATUS,RP0".to_string(), asm::bsf(STATUS, RP0));
        self.asm.emit(
            format!(
                "BCF TRISC,{} ; {} output (CCP{} PWM)",
                channel.bit, channel.name, channel.channel
            ),
            asm::bcf(TRISC_F, channel.bit),
        );
        self.asm
            .emit("BCF STATUS,RP0".to_string(), asm::bcf(STATUS, RP0));
    }

    /// __pwm_scale_u8: W in = duty 0..=255, W out =
    /// round(W * period_counts / 255), the CCPRxL value for that
    /// duty (the two low duty bits stay zero). 0 maps to 0 (off)
    /// and 255 maps to period_counts, whose 10-bit duty
    /// 4 * period_counts is the whole period: always on.
    ///
    /// The PIC16 has no multiply or divide, so this is a shift-add
    /// 8x8 multiply (value x period_counts, 16-bit product) plus
    /// a divide-by-255 by repeated subtraction (at most 255
    /// passes, ~2.5 ms worst case at 4 MHz — fine next to a
    /// sleep_ms in a control loop, worth knowing in a tight one).
    /// period_counts is baked in: both channels share Timer2, so
    /// a program only ever has one period.
    fn pwm_scale_subroutine(&mut self, period_counts: u16) {
        self.asm.label("__pwm_scale_u8");
        if period_counts == 256 {
            // round(W * 256 / 255) would exceed a byte at W = 255;
            // the exact CCPRxL for a 256-count period is W itself
            // (255 -> 255, duty 1020 of 1024, a hair under full).
            self.asm.emit(
                "RETURN ; period 256: CCPRxL = duty value".to_string(),
                asm::return_(),
            );
            return;
        }
        // Multiplicand = W (16-bit), product = 0, multiplier =
        // period_counts, 8 passes.
        self.asm.emit(
            "MOVWF __pwm_mc_lo".to_string(),
            asm::movwf(PWM_MC_LO),
        );
        self.asm
            .emit("CLRF __pwm_mc_hi".to_string(), asm::clrf(PWM_MC_HI));
        self.asm.emit("CLRF __pwm_lo".to_string(), asm::clrf(PWM_LO));
        self.asm.emit("CLRF __pwm_hi".to_string(), asm::clrf(PWM_HI));
        self.asm.emit(
            format!("MOVLW {period_counts} ; period counts (PR2 + 1)"),
            asm::movlw(period_counts as u8),
        );
        self.asm
            .emit("MOVWF __pwm_mult".to_string(), asm::movwf(PWM_MULT));
        self.asm.emit("MOVLW 8".to_string(), asm::movlw(8));
        self.asm
            .emit("MOVWF __pwm_cnt".to_string(), asm::movwf(PWM_COUNTER));
        self.asm.label("__pwm_mul_loop");
        // If the multiplier's low bit is set, product += multiplicand.
        self.asm.emit(
            "BTFSS __pwm_mult,0".to_string(),
            asm::btfss(PWM_MULT, 0),
        );
        self.asm.goto("__pwm_mul_skip");
        self.asm.emit(
            "MOVF __pwm_mc_lo,W".to_string(),
            asm::movf_w(PWM_MC_LO),
        );
        self.asm
            .emit("ADDWF __pwm_lo,F".to_string(), asm::addwf_f(PWM_LO));
        self.asm.emit(
            "BTFSC STATUS,C ; carry into the high byte".to_string(),
            asm::btfsc(STATUS, C_FLAG),
        );
        self.asm
            .emit("INCF __pwm_hi,F".to_string(), asm::incf_f(PWM_HI));
        self.asm.emit(
            "MOVF __pwm_mc_hi,W".to_string(),
            asm::movf_w(PWM_MC_HI),
        );
        self.asm
            .emit("ADDWF __pwm_hi,F".to_string(), asm::addwf_f(PWM_HI));
        self.asm.label("__pwm_mul_skip");
        // multiplicand <<= 1 (through carry), multiplier >>= 1.
        self.asm
            .emit("BCF STATUS,C".to_string(), asm::bcf(STATUS, C_FLAG));
        self.asm
            .emit("RLF __pwm_mc_lo,F".to_string(), asm::rlf_f(PWM_MC_LO));
        self.asm
            .emit("RLF __pwm_mc_hi,F".to_string(), asm::rlf_f(PWM_MC_HI));
        self.asm
            .emit("BCF STATUS,C".to_string(), asm::bcf(STATUS, C_FLAG));
        self.asm
            .emit("RRF __pwm_mult,F".to_string(), asm::rrf_f(PWM_MULT));
        self.asm.emit(
            "DECFSZ __pwm_cnt,F".to_string(),
            asm::decfsz_f(PWM_COUNTER),
        );
        self.asm.goto("__pwm_mul_loop");
        // Round to nearest: product += 127 before dividing by 255.
        self.asm.emit("MOVLW 127".to_string(), asm::movlw(127));
        self.asm
            .emit("ADDWF __pwm_lo,F".to_string(), asm::addwf_f(PWM_LO));
        self.asm.emit(
            "BTFSC STATUS,C".to_string(),
            asm::btfsc(STATUS, C_FLAG),
        );
        self.asm
            .emit("INCF __pwm_hi,F".to_string(), asm::incf_f(PWM_HI));
        // Quotient = product / 255 by repeated subtraction, counted
        // in __pwm_mult (free now that the multiply is done).
        self.asm
            .emit("CLRF __pwm_mult ; quotient".to_string(), asm::clrf(PWM_MULT));
        self.asm.label("__pwm_div_loop");
        // Product >= 255 iff the high byte is nonzero, or the low
        // byte is exactly 255.
        self.asm
            .emit("MOVF __pwm_hi,W".to_string(), asm::movf_w(PWM_HI));
        self.asm.emit(
            "BTFSS STATUS,Z".to_string(),
            asm::btfss(STATUS, Z_FLAG),
        );
        self.asm.goto("__pwm_div_sub");
        self.asm.emit("MOVLW 255".to_string(), asm::movlw(255));
        self.asm
            .emit("SUBWF __pwm_lo,W".to_string(), asm::subwf_w(PWM_LO));
        self.asm.emit(
            "BTFSS STATUS,Z".to_string(),
            asm::btfss(STATUS, Z_FLAG),
        );
        self.asm.goto("__pwm_div_done");
        self.asm.label("__pwm_div_sub");
        self.asm.emit("MOVLW 255".to_string(), asm::movlw(255));
        self.asm
            .emit("SUBWF __pwm_lo,F".to_string(), asm::subwf_f(PWM_LO));
        self.asm.emit(
            "BTFSS STATUS,C ; borrow from the high byte?".to_string(),
            asm::btfss(STATUS, C_FLAG),
        );
        self.asm
            .emit("DECF __pwm_hi,F".to_string(), asm::decf_f(PWM_HI));
        self.asm
            .emit("INCF __pwm_mult,F".to_string(), asm::incf_f(PWM_MULT));
        self.asm.goto("__pwm_div_loop");
        self.asm.label("__pwm_div_done");
        self.asm.emit(
            "MOVF __pwm_mult,W ; CCPRxL value".to_string(),
            asm::movf_w(PWM_MULT),
        );
        self.asm.emit("RETURN".to_string(), asm::return_());
    }

    /// __uart_putc: send the byte in W. Waits for TXIF (TXREG
    /// empty) first, so back-to-back writes pace themselves at
    /// the baud rate; W is preserved (MOVWF does not touch it),
    /// which the decimal printer relies on.
    fn uart_putc_subroutine(&mut self) {
        self.asm.label("__uart_putc");
        self.asm.emit(
            "BTFSS PIR1,TXIF ; TXREG empty?".to_string(),
            asm::btfss(PIR1, TXIF),
        );
        self.asm.goto("__uart_putc");
        self.asm.emit("MOVWF TXREG ; send byte".to_string(), asm::movwf(TXREG));
        self.asm.emit("RETURN".to_string(), asm::return_());
    }

    /// __uart_print_u16: print __uart_dec_lo/hi as decimal, no
    /// leading zeros, 0 as "0". The PIC16 has no divide, so each
    /// digit is counted by repeated subtraction of its power of
    /// ten (10000, 1000, 100, 10; at most 9 subtractions each),
    /// then the ones digit is whatever is left. A digit is sent
    /// only when it is nonzero or an earlier digit was sent.
    /// Verified by simulating the emitted code for the border
    /// values (0, 9, 10, 99, 100, 255, 1000, 65535) in
    /// tests/uart.rs.
    fn uart_print_u16_subroutine(&mut self) {
        self.asm.label("__uart_print_u16");
        self.asm.emit(
            "CLRF __uart_dec_started ; no digit printed yet".to_string(),
            asm::clrf(UART_DEC_STARTED),
        );
        for power in [10000u16, 1000, 100, 10] {
            self.uart_dec_digit(power);
        }
        // Ones: the remainder is below 10 and the high byte is 0.
        self.asm.emit(
            "MOVF __uart_dec_lo,W ; ones digit".to_string(),
            asm::movf_w(UART_DEC_LO),
        );
        self.asm.emit(
            "ADDLW 48 ; to ASCII '0'..'9'".to_string(),
            asm::addlw(b'0'),
        );
        self.asm.call("__uart_putc");
        self.asm.emit("RETURN".to_string(), asm::return_());
    }

    /// One decimal digit of __uart_print_u16: count how many
    /// times `power` subtracts from the value, print the count
    /// as a digit unless it is a leading zero.
    fn uart_dec_digit(&mut self, power: u16) {
        let loop_label = format!("__uart_dec_{power}_loop");
        let low_label = format!("__uart_dec_{power}_low");
        let sub_label = format!("__uart_dec_{power}_sub");
        let done_label = format!("__uart_dec_{power}_done");
        let print_label = format!("__uart_dec_{power}_print");
        let skip_label = format!("__uart_dec_{power}_skip");
        let power_lo = (power & 0xFF) as u8;
        let power_hi = (power >> 8) as u8;
        self.asm.emit(
            format!("CLRF __uart_dec_digit ; {power}s digit"),
            asm::clrf(UART_DEC_DIGIT),
        );
        self.asm.label(&loop_label);
        // Value >= power? Compare the high byte first.
        self.asm.emit(
            format!("MOVLW {power_hi} ; {power} high byte"),
            asm::movlw(power_hi),
        );
        self.asm.emit(
            "SUBWF __uart_dec_hi,W ; value high - power high".to_string(),
            asm::subwf_w(UART_DEC_HI),
        );
        self.asm.emit(
            "BTFSS STATUS,C ; value high < power high: digit done"
                .to_string(),
            asm::btfss(STATUS, C_FLAG),
        );
        self.asm.goto(&done_label);
        self.asm.emit(
            "BTFSC STATUS,Z ; high bytes equal: compare low".to_string(),
            asm::btfsc(STATUS, Z_FLAG),
        );
        self.asm.goto(&low_label);
        self.asm.goto(&sub_label);
        self.asm.label(&low_label);
        self.asm.emit(
            format!("MOVLW {power_lo} ; {power} low byte"),
            asm::movlw(power_lo),
        );
        self.asm.emit(
            "SUBWF __uart_dec_lo,W ; value low - power low".to_string(),
            asm::subwf_w(UART_DEC_LO),
        );
        self.asm.emit(
            "BTFSS STATUS,C ; value < power: digit done".to_string(),
            asm::btfss(STATUS, C_FLAG),
        );
        self.asm.goto(&done_label);
        self.asm.label(&sub_label);
        // Value -= power, with borrow into the high byte.
        self.asm.emit(
            format!("MOVLW {power_lo}"),
            asm::movlw(power_lo),
        );
        self.asm.emit(
            "SUBWF __uart_dec_lo,F".to_string(),
            asm::subwf_f(UART_DEC_LO),
        );
        self.asm.emit(
            "BTFSS STATUS,C ; borrow from the high byte?".to_string(),
            asm::btfss(STATUS, C_FLAG),
        );
        self.asm.emit(
            "DECF __uart_dec_hi,F".to_string(),
            asm::decf_f(UART_DEC_HI),
        );
        self.asm.emit(
            format!("MOVLW {power_hi}"),
            asm::movlw(power_hi),
        );
        self.asm.emit(
            "SUBWF __uart_dec_hi,F".to_string(),
            asm::subwf_f(UART_DEC_HI),
        );
        self.asm.emit(
            "INCF __uart_dec_digit,F".to_string(),
            asm::incf_f(UART_DEC_DIGIT),
        );
        self.asm.goto(&loop_label);
        self.asm.label(&done_label);
        // Print the digit unless it is a leading zero.
        self.asm.emit(
            "MOVF __uart_dec_digit,W".to_string(),
            asm::movf_w(UART_DEC_DIGIT),
        );
        self.asm.emit(
            "BTFSS STATUS,Z ; nonzero digit: print it".to_string(),
            asm::btfss(STATUS, Z_FLAG),
        );
        self.asm.goto(&print_label);
        self.asm.emit(
            "MOVF __uart_dec_started,W".to_string(),
            asm::movf_w(UART_DEC_STARTED),
        );
        self.asm.emit(
            "BTFSC STATUS,Z ; leading zero: skip".to_string(),
            asm::btfsc(STATUS, Z_FLAG),
        );
        self.asm.goto(&skip_label);
        self.asm.label(&print_label);
        self.asm.emit(
            "MOVF __uart_dec_digit,W".to_string(),
            asm::movf_w(UART_DEC_DIGIT),
        );
        self.asm.emit(
            "ADDLW 48 ; to ASCII '0'..'9'".to_string(),
            asm::addlw(b'0'),
        );
        self.asm.call("__uart_putc");
        self.asm.emit("MOVLW 1".to_string(), asm::movlw(1));
        self.asm.emit(
            "MOVWF __uart_dec_started".to_string(),
            asm::movwf(UART_DEC_STARTED),
        );
        self.asm.label(&skip_label);
        // The skip label attaches to the next digit's CLRF (or
        // the ones digit): no NOP needed.
    }

    /// __mul16: __arith_r = __arith_a * __arith_b (low 16
    /// bits, wrapping), shift-and-add over 16 passes: when
    /// the multiplier's low bit is set the multiplicand joins
    /// the product, then multiplicand <<= 1 and multiplier
    /// >>= 1. Inputs are loaded by the caller after both
    /// operands evaluated, so it never nests. Verified by
    /// simulating the emitted code in tests/operators.rs.
    fn mul16_subroutine(&mut self) {
        let a_lo = self.arith_slot(0).expect("arith scratch allocated");
        let a_hi = self.arith_slot(1).expect("arith scratch allocated");
        let b_lo = self.arith_slot(2).expect("arith scratch allocated");
        let b_hi = self.arith_slot(3).expect("arith scratch allocated");
        let r_lo = self.arith_slot(4).expect("arith scratch allocated");
        let r_hi = self.arith_slot(5).expect("arith scratch allocated");
        let cnt = self.arith_slot(6).expect("arith scratch allocated");
        self.asm.label("__mul16");
        self.asm.emit("CLRF __arith_r_lo ; product".to_string(), asm::clrf(r_lo));
        self.asm.emit("CLRF __arith_r_hi".to_string(), asm::clrf(r_hi));
        self.asm.emit("MOVLW 16".to_string(), asm::movlw(16));
        self.asm.emit("MOVWF __arith_cnt".to_string(), asm::movwf(cnt));
        self.asm.label("__mul16_loop");
        self.asm.emit(
            "BTFSS __arith_b_lo,0 ; multiplier bit set?".to_string(),
            asm::btfss(b_lo, 0),
        );
        self.asm.goto("__mul16_skip");
        self.add_pair(r_lo, r_hi, a_lo, a_hi);
        self.asm.label("__mul16_skip");
        self.shift_pair(a_lo, a_hi, ShiftDir::Left, "<<");
        self.shift_pair(b_lo, b_hi, ShiftDir::Right, ">>");
        self.asm.emit(
            "DECFSZ __arith_cnt,F".to_string(),
            asm::decfsz_f(cnt),
        );
        self.asm.goto("__mul16_loop");
        self.asm.emit("RETURN".to_string(), asm::return_());
    }

    /// __div16: __arith_a = __arith_a // __arith_b (quotient,
    /// in place) and __arith_r = __arith_a % __arith_b
    /// (remainder), restoring division over 16 passes: shift
    /// remainder:dividend left one bit, and when the
    /// remainder reaches the divisor subtract it and set the
    /// quotient bit. The remainder is 17 bits wide during
    /// the shift (its top bit lands in __arith_tmp): with a
    /// divisor past 32767 the shifted remainder can pass
    /// 65535, and a 16-bit remainder would lose that bit.
    /// The compare comes before the subtraction because the
    /// 16-bit subtract's final carry is not a reliable
    /// borrow flag. A zero divisor is always "reached", so
    /// the quotient saturates to 65535 and the remainder is
    /// the dividend: documented behaviour, never a hang.
    /// Verified by simulating the emitted code in
    /// tests/operators.rs.
    fn div16_subroutine(&mut self) {
        let a_lo = self.arith_slot(0).expect("arith scratch allocated");
        let a_hi = self.arith_slot(1).expect("arith scratch allocated");
        let b_lo = self.arith_slot(2).expect("arith scratch allocated");
        let b_hi = self.arith_slot(3).expect("arith scratch allocated");
        let r_lo = self.arith_slot(4).expect("arith scratch allocated");
        let r_hi = self.arith_slot(5).expect("arith scratch allocated");
        let cnt = self.arith_slot(6).expect("arith scratch allocated");
        let tmp = self.arith_slot(7).expect("arith scratch allocated");
        self.asm.label("__div16");
        self.asm.emit("CLRF __arith_r_lo ; remainder".to_string(), asm::clrf(r_lo));
        self.asm.emit("CLRF __arith_r_hi".to_string(), asm::clrf(r_hi));
        self.asm.emit("MOVLW 16".to_string(), asm::movlw(16));
        self.asm.emit("MOVWF __arith_cnt".to_string(), asm::movwf(cnt));
        self.asm.label("__div16_loop");
        // Shift the 33-bit remainder:dividend left by one:
        // dividend low, dividend high, remainder low,
        // remainder high, carry chaining through; the bit
        // that falls out of the remainder is its 17th bit.
        self.asm.emit("BCF STATUS,C".to_string(), asm::bcf(STATUS, C_FLAG));
        self.asm.emit(
            "RLF __arith_a_lo,F ; dividend <<= 1".to_string(),
            asm::rlf_f(a_lo),
        );
        self.asm.emit(
            "RLF __arith_a_hi,F".to_string(),
            asm::rlf_f(a_hi),
        );
        self.asm.emit(
            "RLF __arith_r_lo,F ; remainder takes the bit".to_string(),
            asm::rlf_f(r_lo),
        );
        self.asm.emit(
            "RLF __arith_r_hi,F".to_string(),
            asm::rlf_f(r_hi),
        );
        self.asm.emit(
            "CLRF __arith_tmp ; remainder bit 16".to_string(),
            asm::clrf(tmp),
        );
        self.asm.emit(
            "BTFSC STATUS,C ; carry out of the remainder?".to_string(),
            asm::btfsc(STATUS, C_FLAG),
        );
        self.asm.emit(
            "INCF __arith_tmp,F".to_string(),
            asm::incf_f(tmp),
        );
        // Remainder >= divisor? A set 17th bit decides it
        // alone (65536 beats any divisor); otherwise compare
        // high bytes, then low bytes.
        self.asm.emit(
            "MOVF __arith_tmp,W".to_string(),
            asm::movf_w(tmp),
        );
        self.asm.emit(
            "BTFSS STATUS,Z ; bit 16 set: subtract".to_string(),
            asm::btfss(STATUS, Z_FLAG),
        );
        self.asm.goto("__div16_sub");
        self.asm.emit(
            "MOVF __arith_b_hi,W".to_string(),
            asm::movf_w(b_hi),
        );
        self.asm.emit(
            "SUBWF __arith_r_hi,W ; remainder high - divisor high"
                .to_string(),
            asm::subwf_w(r_hi),
        );
        self.asm.emit(
            "BTFSS STATUS,C ; remainder high < divisor high"
                .to_string(),
            asm::btfss(STATUS, C_FLAG),
        );
        self.asm.goto("__div16_next");
        self.asm.emit(
            "BTFSC STATUS,Z ; high bytes equal: compare low"
                .to_string(),
            asm::btfsc(STATUS, Z_FLAG),
        );
        self.asm.goto("__div16_cmp_lo");
        self.asm.goto("__div16_sub");
        self.asm.label("__div16_cmp_lo");
        self.asm.emit(
            "MOVF __arith_b_lo,W".to_string(),
            asm::movf_w(b_lo),
        );
        self.asm.emit(
            "SUBWF __arith_r_lo,W ; remainder low - divisor low"
                .to_string(),
            asm::subwf_w(r_lo),
        );
        self.asm.emit(
            "BTFSS STATUS,C ; remainder < divisor".to_string(),
            asm::btfss(STATUS, C_FLAG),
        );
        self.asm.goto("__div16_next");
        self.asm.label("__div16_sub");
        self.sub_pair(r_lo, r_hi, b_lo, b_hi);
        self.asm.emit(
            "BSF __arith_a_lo,0 ; quotient bit".to_string(),
            asm::bsf(a_lo, 0),
        );
        self.asm.label("__div16_next");
        self.asm.emit(
            "DECFSZ __arith_cnt,F".to_string(),
            asm::decfsz_f(cnt),
        );
        self.asm.goto("__div16_loop");
        self.asm.emit("RETURN".to_string(), asm::return_());
    }

    /// __delay_ms (the delay subroutine): wait roughly W milliseconds at a 4 MHz crystal
    /// (1 us instruction cycle). The inner loop runs 250 times at
    /// 4 cycles per pass (NOP + DECFSZ + GOTO), about 999 cycles,
    /// plus a few cycles of outer-loop overhead: roughly 1.004 ms
    /// per requested millisecond. Approximate on purpose.
    fn delay_subroutine(&mut self) {
        self.asm.label("__delay_ms");
        self.asm
            .emit("MOVWF __delay_ms_cnt".to_string(), asm::movwf(DELAY_MS));
        self.asm.label("__delay_outer");
        self.asm.emit("MOVLW 250".to_string(), asm::movlw(250));
        self.asm
            .emit("MOVWF __delay_inner_cnt".to_string(), asm::movwf(DELAY_INNER));
        self.asm.label("__delay_inner");
        self.asm.emit("NOP".to_string(), asm::nop());
        self.asm.emit(
            "DECFSZ __delay_inner_cnt,F".to_string(),
            asm::decfsz_f(DELAY_INNER),
        );
        self.asm.goto("__delay_inner");
        self.asm.emit(
            "DECFSZ __delay_ms_cnt,F".to_string(),
            asm::decfsz_f(DELAY_MS),
        );
        self.asm.goto("__delay_outer");
        self.asm.emit("RETURN".to_string(), asm::return_());
    }
}

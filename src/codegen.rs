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
//!   0x20..=0x5F   user variables, function parameters and the
//!                 scratch blocks below, allocated in that order
//!   0x60..=0x6E   main-code expression temporaries (__tmp0, ...)
//!   0x6F          main-code __cmp, left side of a comparison
//!   0x70, 0x71    delay counters (shared: the delay never re-enters)
//!   0x72..=0x79   main-code for-loop limits, one per nesting level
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
use crate::ast::{BinOp, CmpOp, Cond, Expr, Function, Program, Stmt};

const STATUS: u8 = 0x03;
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
    /// (parameter name, slot address) in declaration order.
    params: Vec<(String, u8)>,
    level: usize,
    label: String,
}

pub fn generate(program: &Program) -> Result<Assembler, String> {
    let mut gen = Codegen {
        asm: Assembler::new(),
        vars: HashMap::new(),
        next_var: FIRST_VAR,
        label_counter: 0,
        for_depth: 0,
        loops: Vec::new(),
        functions: HashMap::new(),
        current_params: HashMap::new(),
        scratch: vec![MAIN_SCRATCH],
        current_level: 0,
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
        for param in &function.params {
            let address = gen.alloc_slot()?;
            params.push((param.clone(), address));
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
                    in_expr(arg, out);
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
            Stmt::Discard(expr) => in_expr(expr, out),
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
            Stmt::Call { name, args, .. } => {
                out.push(name);
                for arg in args {
                    in_expr(arg, out);
                }
            }
            Stmt::Return { expr, .. } => {
                if let Some(expr) = expr {
                    in_expr(expr, out);
                }
            }
            _ => {}
        }
    }
}

fn uses_delay(stmts: &[Stmt]) -> bool {
    stmts.iter().any(|stmt| match stmt {
        Stmt::Delay { .. } => true,
        Stmt::If { then, els, .. } => uses_delay(then) || uses_delay(els),
        Stmt::While { body, .. } => uses_delay(body),
        Stmt::For { body, .. } => uses_delay(body),
        _ => false,
    })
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

    /// Take the next bank-0 slot from the variable space.
    fn alloc_slot(&mut self) -> Result<u8, String> {
        if self.next_var > LAST_VAR {
            return Err("too many variables (bank 0 space exhausted)".to_string());
        }
        let address = self.next_var;
        self.next_var += 1;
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
                    if self.vars.contains_key(name) {
                        return Err(format!("variable '{name}' is already declared"));
                    }
                    let address = self.alloc_slot()?;
                    self.vars.insert(name.clone(), address);
                }
                Stmt::If { then, els, .. } => {
                    self.alloc_block(then, params)?;
                    self.alloc_block(els, params)?;
                }
                Stmt::While { body, .. } => self.alloc_block(body, params)?,
                Stmt::For { var, body, .. } => {
                    if !params.contains(var) && !self.vars.contains_key(var) {
                        let address = self.alloc_slot()?;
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
        self.current_params = info.params.iter().cloned().collect();
        self.current_level = info.level;
        self.for_depth = 0;
        let saved_loops = std::mem::take(&mut self.loops);
        self.asm.label(&info.label);
        let result = self.block(&function.body);
        self.loops = saved_loops;
        self.current_params.clear();
        self.current_level = 0;
        result?;
        if !matches!(function.body.last(), Some(Stmt::Return { .. })) {
            self.asm
                .emit("MOVLW 0 ; fall off the end: return 0".to_string(), asm::movlw(0));
            self.asm.emit("RETURN".to_string(), asm::return_());
        }
        Ok(())
    }

    /// Emit a call: evaluate each argument and store it into the
    /// callee's parameter slot, then CALL. Arguments are evaluated
    /// left to right at the caller's expression `depth`; a nested
    /// call inside an argument runs at a deeper call level with its
    /// own scratch block, and parameter slots are distinct from
    /// temporaries, so already-stored arguments cannot be clobbered.
    /// The return value arrives in W.
    fn call(&mut self, name: &str, args: &[Expr], depth: u8) -> Result<(), String> {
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
        for (arg, (param, slot)) in args.iter().zip(&info.params) {
            self.expr(arg, depth)?;
            self.asm.emit(
                format!("MOVWF {name}.{param} ; argument"),
                asm::movwf(*slot),
            );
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
            Stmt::Discard(expr) => self.expr(expr, 0),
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
                // The bound is evaluated ONCE, before the loop, into a
                // dedicated slot for this nesting level: changing
                // variables in the body cannot move the goalposts.
                self.expr(end, 0)?;
                self.asm.emit(
                    format!("MOVWF __for_limit{depth} ; for bound, evaluated once"),
                    asm::movwf(limit),
                );
                self.expr(start, 0)?;
                self.asm
                    .emit(format!("MOVWF {var} ; for start"), asm::movwf(address));

                let start_label = self.fresh_label("for");
                let end_label = self.fresh_label("endfor");
                self.asm.label(&start_label);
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
                }
                Ok(())
            }
            // The return value arrives in W, exactly where an
            // expression result belongs. Arguments evaluate at this
            // depth; the callee runs at a deeper call level with
            // its own scratch, so a value parked in this level's
            // temporaries or __cmp survives the call.
            Expr::Call { name, args, .. } => self.call(name, args, depth),
        }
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

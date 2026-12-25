//! Tests for 16-bit unsigned integers (u16): declaration by
//! literal past 255, `u16(...)` and `: u16` annotations,
//! carry/borrow arithmetic (checked by simulating the emitted
//! machine code, including the 255+1, 65535+1 and 0-1 wraps),
//! comparisons with promotion, explicit `u8(...)` conversion,
//! big `range()` loops, function parameters/returns, class
//! fields, module constants, `read_u16()`, PWM `duty_u16` with
//! a variable, `sleep_ms` with a u16, and clear errors (out of
//! range, u16 into u8, lists of u16, RAM).

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

fn ok(source: &str) -> micropyc::Compiled {
    micropyc::compile(source)
        .unwrap_or_else(|err| panic!("should compile: {err}\n{source}"))
}

fn err(source: &str) -> String {
    micropyc::compile(source).expect_err("should not compile")
}

/// Bank-0 address of a variable, recovered from the first
/// `MOVWF name` in the listing (the instruction's f field).
fn addr_of(compiled: &micropyc::Compiled, name: &str) -> usize {
    for line in compiled.asm.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        // addr word [label:] MOVWF name ...
        if let Some(pos) = fields.iter().position(|f| *f == "MOVWF") {
            if fields.get(pos + 1) == Some(&name) {
                let word = u16::from_str_radix(fields[1], 16).unwrap();
                return (word & 0x7F) as usize;
            }
        }
    }
    panic!("no MOVWF {name} in asm:\n{}", compiled.asm);
}

/// Minimal PIC16 simulator for the instruction subset micropyc
/// emits in these tests (no ADC/PWM setup): runs until the
/// halt loop (`GOTO $`) and returns final RAM.
fn simulate(compiled: &micropyc::Compiled) -> [u8; 512] {
    let words = &compiled.words;
    let mut mem = [0u8; 512];
    let mut w: u8 = 0;
    let mut pc: usize = 0;
    let mut stack: Vec<usize> = Vec::new();
    let addr = |mem: &[u8; 512], f: usize| -> usize {
        let rp0 = (mem[0x03] >> 5) & 1;
        if f >= 0x70 || f < 0x20 {
            f
        } else {
            f | ((rp0 as usize) << 7)
        }
    };
    for _ in 0..2_000_000 {
        let word = words[pc];
        // Literal ops.
        match word >> 8 {
            0x30..=0x33 => {
                w = (word & 0xFF) as u8;
                pc += 1;
                continue;
            }
            0x34..=0x37 => {
                w = (word & 0xFF) as u8;
                pc = stack.pop().expect("RETLW with empty stack");
                continue;
            }
            0x38 => {
                w |= (word & 0xFF) as u8;
                mem[0x03] = (mem[0x03] & !0x04) | if w == 0 { 0x04 } else { 0 };
                pc += 1;
                continue;
            }
            0x39 => {
                w &= (word & 0xFF) as u8;
                mem[0x03] = (mem[0x03] & !0x04) | if w == 0 { 0x04 } else { 0 };
                pc += 1;
                continue;
            }
            0x3A => {
                w ^= (word & 0xFF) as u8;
                mem[0x03] = (mem[0x03] & !0x04) | if w == 0 { 0x04 } else { 0 };
                pc += 1;
                continue;
            }
            0x3C | 0x3D => {
                // SUBLW: W = k - W, C = no borrow.
                let k = (word & 0xFF) as u16;
                let result = k.wrapping_sub(w as u16);
                w = result as u8;
                mem[0x03] = (mem[0x03] & !0x05)
                    | if k >= result & 0xFF && (result >> 8) == 0 { 0x01 } else { 0 }
                    | if w == 0 { 0x04 } else { 0 };
                pc += 1;
                continue;
            }
            0x3E | 0x3F => {
                let sum = w as u16 + (word & 0xFF);
                w = sum as u8;
                mem[0x03] = (mem[0x03] & !0x05)
                    | if sum > 0xFF { 0x01 } else { 0 }
                    | if w == 0 { 0x04 } else { 0 };
                pc += 1;
                continue;
            }
            _ => {}
        }
        if word & 0x3800 == 0x2000 {
            stack.push(pc + 1);
            pc = (word & 0x07FF) as usize;
            continue;
        }
        if word & 0x3800 == 0x2800 {
            let target = (word & 0x07FF) as usize;
            if target == pc {
                return mem; // halt loop
            }
            pc = target;
            continue;
        }
        if word == 0x0008 {
            pc = stack.pop().expect("RETURN with empty stack");
            continue;
        }
        if word >> 12 == 0b01 {
            // Bit ops.
            let b = ((word >> 7) & 0x07) as u8;
            let a = addr(&mem, (word & 0x7F) as usize);
            match (word >> 10) & 0x03 {
                0 => mem[a] &= !(1 << b),
                1 => mem[a] |= 1 << b,
                2 => {
                    if mem[a] & (1 << b) == 0 {
                        pc += 1;
                    }
                }
                _ => {
                    if mem[a] & (1 << b) != 0 {
                        pc += 1;
                    }
                }
            }
            pc += 1;
            continue;
        }
        // Byte ops.
        let op = (word >> 8) & 0x3F;
        let d = (word >> 7) & 1 == 1;
        let a = addr(&mem, (word & 0x7F) as usize);
        let f = mem[a];
        let mut skip = false;
        let result: Option<u8> = match op {
            0x00 => { // MOVWF (d bit is fixed 1)
                mem[a] = w;
                None
            }
            0x01 => {
                // CLRW (d=0) / CLRF (d=1), Z=1.
                mem[0x03] |= 0x04;
                if d {
                    mem[a] = 0;
                    None
                } else {
                    w = 0;
                    None
                }
            }
            0x02 => {
                // SUBWF: f - W, C = no borrow.
                let r = (f as u16).wrapping_sub(w as u16);
                mem[0x03] = (mem[0x03] & !0x05)
                    | if f >= w { 0x01 } else { 0 }
                    | if r as u8 == 0 { 0x04 } else { 0 };
                Some(r as u8)
            }
            0x03 => {
                let r = f.wrapping_sub(1);
                mem[0x03] = (mem[0x03] & !0x04) | if r == 0 { 0x04 } else { 0 };
                Some(r)
            }
            0x04 => {
                let r = f | w;
                mem[0x03] = (mem[0x03] & !0x04) | if r == 0 { 0x04 } else { 0 };
                Some(r)
            }
            0x05 => {
                let r = f & w;
                mem[0x03] = (mem[0x03] & !0x04) | if r == 0 { 0x04 } else { 0 };
                Some(r)
            }
            0x06 => {
                let r = f ^ w;
                mem[0x03] = (mem[0x03] & !0x04) | if r == 0 { 0x04 } else { 0 };
                Some(r)
            }
            0x07 => {
                let sum = f as u16 + w as u16;
                mem[0x03] = (mem[0x03] & !0x05)
                    | if sum > 0xFF { 0x01 } else { 0 }
                    | if sum as u8 == 0 { 0x04 } else { 0 };
                Some(sum as u8)
            }
            0x08 => {
                mem[0x03] = (mem[0x03] & !0x04) | if f == 0 { 0x04 } else { 0 };
                Some(f)
            }
            0x09 => {
                let r = !f;
                mem[0x03] = (mem[0x03] & !0x04) | if r == 0 { 0x04 } else { 0 };
                Some(r)
            }
            0x0A => {
                let r = f.wrapping_add(1);
                mem[0x03] = (mem[0x03] & !0x04) | if r == 0 { 0x04 } else { 0 };
                Some(r)
            }
            0x0B => {
                let r = f.wrapping_sub(1);
                skip = r == 0;
                Some(r)
            }
            0x0C => {
                let carry = mem[0x03] & 0x01;
                mem[0x03] = (mem[0x03] & !0x01) | (f & 0x01);
                Some((f >> 1) | (carry << 7))
            }
            0x0D => {
                let carry = mem[0x03] & 0x01;
                mem[0x03] = (mem[0x03] & !0x01) | (f >> 7);
                Some((f << 1) | carry)
            }
            0x0E => Some((f << 4) | (f >> 4)),
            0x0F => {
                let r = f.wrapping_add(1);
                skip = r == 0;
                Some(r)
            }
            _ => panic!("simulator: unhandled word {word:#06x} at pc {pc}"),
        };
        if let Some(r) = result {
            if d {
                mem[a] = r;
            } else {
                w = r;
            }
        }
        pc += if skip { 2 } else { 1 };
    }
    panic!("simulator: step limit reached");
}

/// Compile, run, and read back a u16 variable.
fn run_u16(source: &str, name: &str) -> u16 {
    let compiled = ok(source);
    let mem = simulate(&compiled);
    let a = addr_of(&compiled, name);
    mem[a] as u16 | ((mem[a + 1] as u16) << 8)
}

/// Compile, run, and read back a u8 variable.
fn run_u8(source: &str, name: &str) -> u8 {
    let compiled = ok(source);
    let mem = simulate(&compiled);
    mem[addr_of(&compiled, name)]
}

#[test]
fn declaration_forms_and_range() {
    // Literal past 255 declares u16; u16(...) forces the width;
    // the annotation forms work too.
    assert_eq!(run_u16("contador = 1000\n", "contador"), 1000);
    assert_eq!(run_u16("contador = u16(0)\ncontador = 1000\n", "contador"), 1000);
    assert_eq!(run_u16("contador: u16 = 0\ncontador = 1000\n", "contador"), 1000);
    assert_eq!(run_u16("contador: u16\ncontador = 1000\n", "contador"), 1000);
    assert_eq!(run_u16("contador = 65535\n", "contador"), 65535);
    // Out of range literals are clear errors.
    assert!(err("contador = 65536\n").contains("65535"));
    assert!(err("contador = u16(65536)\n").contains("65535"));
    assert!(err("contador = u16(-1)\n").contains("u16"));
    assert!(err("contador: u32 = 0\n").contains("u16"));
    // u8/u16 are built-in names.
    assert!(err("u16 = 5\n").contains("built-in"));
    assert!(err("def f(u16):\n    pass\n").contains("built-in"));
}

#[test]
fn arithmetic_carry_and_wrap() {
    // 255 + 1 carries into the high byte.
    assert_eq!(run_u16("a = u16(255)\nb = a + 1\n", "b"), 256);
    // 65535 + 1 wraps to 0; 0 - 1 wraps to 65535.
    assert_eq!(run_u16("a = 65535\nb = a + 1\n", "b"), 0);
    assert_eq!(run_u16("a = u16(0)\nb = a - 1\n", "b"), 65535);
    // Borrow across bytes: 1000 - 1, 256 - 1.
    assert_eq!(run_u16("a = 1000\nb = a - 1\n", "b"), 999);
    assert_eq!(run_u16("a = 256\nb = a - 1\n", "b"), 255);
    // u16 + u16, u16 + u8 (promotion), u8 - u16.
    assert_eq!(run_u16("a = 1000\nb = 2000\nc = a + b\n", "c"), 3000);
    assert_eq!(run_u16("x = 200\na = u16(100)\nb = a + x\n", "b"), 300);
    assert_eq!(run_u16("a = 1000\nb = 2000 - a\n", "b"), 1000);
    // Augmented assignment and multiply by a small constant.
    assert_eq!(
        run_u16("a = 1000\na += 1\na -= 2\na *= 3\n", "a"),
        2997
    );
    assert_eq!(run_u16("a = u16(300)\nb = a * 3\n", "b"), 900);
    assert_eq!(run_u16("a = u16(300)\nb = 3 * a\n", "b"), 900);
    assert_eq!(run_u16("a = 5000\nb = -a\n", "b"), 60536);
    // No variable multiply/divide yet, with clear errors.
    assert!(err("a = 1000\nb = 2000\nc = a * b\n").contains("multiply"));
    assert!(err("a = 1000\nb = a * 17\n").contains("16"));
    assert!(err("a = 1000\nb = a // 2\n").contains("divide"));
    assert!(err("a = 1000\nb = a % 2\n").contains("divide"));
}

#[test]
fn comparisons_with_promotion() {
    // Each comparison runs for real; r ends 1 when true.
    let check = |cond: &str| -> u8 {
        run_u8(
            &format!("r = 0\na = 1000\nb = 999\nif {cond}:\n    r = 1\n"),
            "r",
        )
    };
    // High byte decides first (1000 = 0x03E8, 999 = 0x03E7,
    // and 0x0100 > 0x00FF even though the low byte is smaller).
    assert_eq!(check("a > b"), 1);
    assert_eq!(check("a >= b"), 1);
    assert_eq!(check("b < a"), 1);
    assert_eq!(check("b <= a"), 1);
    assert_eq!(check("a != b"), 1);
    assert_eq!(check("a == 1000"), 1);
    assert_eq!(check("a > 255"), 1);
    assert_eq!(check("255 < a"), 1);
    assert_eq!(check("a < b"), 0);
    assert_eq!(check("a == b"), 0);
    assert_eq!(check("a <= 999"), 0);
    assert_eq!(
        run_u8("r = 0\na = 256\nif a > 255:\n    r = 1\n", "r"),
        1
    );
    // and/or/not and the bare-value form.
    assert_eq!(check("a > 10 and b < 2000"), 1);
    assert_eq!(check("a < 10 or b == 999"), 1);
    assert_eq!(check("not a == 999"), 1);
    assert_eq!(run_u8("r = 0\na = 1000\nif a:\n    r = 1\n", "r"), 1);
    assert_eq!(run_u8("r = 0\na = u16(0)\nif not a:\n    r = 1\n", "r"), 1);
    assert_eq!(run_u8("r = 0\na = 256\nif a:\n    r = 1\n", "r"), 1);
    // while with a u16 counter.
    assert_eq!(
        run_u16(
            "a = u16(0)\nwhile a < 300:\n    a += 1\n",
            "a"
        ),
        300
    );
}

#[test]
fn conversion_rules() {
    // u8 promotes into u16; u16 into u8 needs u8(...).
    assert_eq!(run_u16("x = 5\na = u16(x)\n", "a"), 5);
    assert_eq!(run_u16("a = u16(0)\na = 5\n", "a"), 5);
    assert_eq!(run_u8("a = 1000\ny = u8(a)\n", "y"), 232); // low byte
    assert_eq!(run_u8("y = u8(300)\n", "y"), 44);
    let e = err("a = 1000\ny = 0\ny = a\n");
    assert!(e.contains("u8("), "{e}");
    let e = err("y = 0\ny = 1000\n");
    assert!(e.contains("u16(0)"), "{e}");
    ok("a = 1000\ny = a + 1\n"); // new name: y becomes u16
    let e = err("a = 1000\ny = 0\ny = a + 1\n");
    assert!(e.contains("u16"), "{e}");
    // A u16 in a u8 slot (pin value, list element) errors too.
    assert!(err("a = 1000\ndatos = [a, 2]\n").contains("lists of u16"));
    assert!(err("datos = [0, 0]\ndatos[0] = 1000\n").contains("u8"));
}

#[test]
fn range_with_u16_bound() {
    ok("for i in range(1000):\n    pass\n");
    assert_eq!(
        run_u16(
            "total = u16(0)\nfor i in range(300):\n    total += 1\n",
            "total"
        ),
        300
    );
    assert_eq!(
        run_u16(
            "total = u16(0)\nfor i in range(900, 1000):\n    total += 1\n",
            "total"
        ),
        100
    );
    // The loop variable itself is u16 and readable in the body.
    assert_eq!(
        run_u16(
            "ultimo = u16(0)\nfor i in range(1000):\n    ultimo = i\n",
            "ultimo"
        ),
        999
    );
    // An existing u16 variable can be the counter; a u8 one
    // cannot take a u16 bound.
    ok("i = u16(0)\nfor i in range(10):\n    pass\n");
    assert!(err("i = 0\nfor i in range(1000):\n    pass\n").contains("u8"));
    assert!(err("for i in range(65536):\n    pass\n").contains("while"));
    // Nested u16 loops do not clobber each other's bounds.
    assert_eq!(
        run_u16(
            "total = u16(0)\nfor i in range(300):\n    for j in range(2):\n        total += 1\n",
            "total"
        ),
        600
    );
}

#[test]
fn function_param_and_return() {
    // Annotated parameter and return.
    assert_eq!(
        run_u16(
            "def doble(n: u16) -> u16:\n    return n * 2\nr = doble(1000)\n",
            "r"
        ),
        2000
    );
    // Inferred return: a u16 literal / global / local.
    assert_eq!(
        run_u16("def limite():\n    return 1000\nr = limite()\n", "r"),
        1000
    );
    assert_eq!(
        run_u16(
            "contador = 1000\ndef siguiente():\n    return contador + 1\nr = siguiente()\n",
            "r"
        ),
        1001
    );
    // Mixed widths: u8 argument promotes, u16 argument into a
    // u8 parameter is an error.
    assert_eq!(
        run_u16(
            "def suma_uno(n: u16) -> u16:\n    return n + 1\nx = 5\nr = suma_uno(x)\n",
            "r"
        ),
        6
    );
    assert!(err("def f(n):\n    return n\na = 1000\nr = f(a)\n")
        .contains("u16"));
    // A u16 return used as u8 errors; u8(...) converts.
    assert!(err("def limite():\n    return 1000\ny = 0\ny = limite()\n")
        .contains("u8"));
    assert_eq!(
        run_u8("def limite():\n    return 1000\ny = u8(limite())\n", "y"),
        232
    );
    // Nested u16 calls keep both operands alive.
    assert_eq!(
        run_u16(
            "def doble(n: u16) -> u16:\n    return n * 2\nr = doble(500) + doble(250)\n",
            "r"
        ),
        1500
    );
}

#[test]
fn class_field_u16() {
    let source = concat!(
        "class Contador:\n",
        "    def __init__(self, inicio: u16):\n",
        "        self.total = inicio\n",
        "    def subir(self):\n",
        "        self.total += 1\n",
        "    def leer(self) -> u16:\n",
        "        return self.total\n",
        "c = Contador(1000)\n",
        "c.subir()\n",
        "r = c.leer()\n",
    );
    assert_eq!(run_u16(source, "r"), 1001);
    // Two instances keep independent u16 fields.
    let source = concat!(
        "class Contador:\n",
        "    def __init__(self, inicio):\n",
        "        self.total = inicio\n",
        "    def subir(self):\n",
        "        self.total += 1\n",
        "a = Contador(1000)\n",
        "b = Contador(2000)\n",
        "a.subir()\n",
        "r = b.total\n",
    );
    assert_eq!(run_u16(source, "r"), 2000);
    // A field declared by a big literal in __init__.
    let source = concat!(
        "class Limite:\n",
        "    def __init__(self):\n",
        "        self.total = 5000\n",
        "x = Limite()\n",
        "r = x.total\n",
    );
    assert_eq!(run_u16(source, "r"), 5000);
}

static COUNTER: AtomicUsize = AtomicUsize::new(0);

#[test]
fn module_constant_and_variable_u16() {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir: PathBuf = std::env::temp_dir().join(format!(
        "micropyc-u16-test-{}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("limites.py"),
        "LIMITE = 1000\ncontador = u16(0)\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("main.py"),
        "import limites\n\
         from limites import LIMITE\n\
         limites.contador = LIMITE + 1\n\
         r = limites.contador\n",
    )
    .unwrap();
    let compiled = micropyc::compile_file(&dir.join("main.py"))
        .unwrap_or_else(|err| panic!("should compile: {err}"));
    // The ALL-CAPS constant is substituted (no RAM); the module
    // u16 variable allocates two bytes.
    assert!(!compiled.asm.contains("MOVWF LIMITE"));
    assert!(compiled.asm.contains("__mod_limites__contador"));
    let mem = simulate(&compiled);
    let a = addr_of(&compiled, "r");
    assert_eq!(mem[a] as u16 | ((mem[a + 1] as u16) << 8), 1001);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn read_u16_adc() {
    let compiled = ok(concat!(
        "from machine import ADC, Pin\n",
        "sensor = ADC(Pin(\"RA0\"))\n",
        "valor = sensor.read_u16()\n",
        "if valor > 512:\n",
        "    valor = 512\n",
    ));
    // 10-bit reconstruction from ADRESH/ADRESL (ADFM=0).
    assert!(compiled.asm.contains("ADRESL"), "{}", compiled.asm);
    assert!(compiled.asm.contains("IORWF"), "{}", compiled.asm);
    assert!(compiled.asm.contains("PCFG=1110"), "{}", compiled.asm);
    // Directly in a condition, and mixed with .read().
    ok("from machine import ADC, Pin\ns = ADC(Pin(\"RA0\"))\nif s.read_u16() > 512:\n    pass\n");
    ok("from machine import ADC, Pin\ns = ADC(Pin(\"RA0\"))\nx = s.read()\nv = s.read_u16()\n");
    // As u8 it is a width error; u8(...) converts explicitly.
    assert!(err("from machine import ADC, Pin\ns = ADC(Pin(\"RA0\"))\nx = 0\nx = s.read_u16()\n")
        .contains("u8"));
    ok("from machine import ADC, Pin\ns = ADC(Pin(\"RA0\"))\nx = u8(s.read_u16())\n");
}

#[test]
fn pwm_duty_and_sleep_with_u16() {
    let compiled = ok(concat!(
        "from machine import PWM, Pin\n",
        "motor = PWM(Pin(\"RC2\"), freq=1000)\n",
        "nivel = 40000\n",
        "motor.duty_u16(nivel)\n",
    ));
    assert!(compiled.asm.contains("__pwm_scale_u8"), "{}", compiled.asm);
    assert!(err(concat!(
        "from machine import PWM, Pin\n",
        "motor = PWM(Pin(\"RC2\"), freq=1000)\n",
        "nivel = 40000\n",
        "motor.duty_u8(nivel)\n",
    ))
    .contains("duty_u16"));
    // sleep_ms with a u16 variable loops on a hidden counter.
    let compiled = ok("import time\nespera = 1500\ntime.sleep_ms(espera)\n");
    assert!(compiled.asm.contains("__py_sleep_i16"), "{}", compiled.asm);
    ok("import time\nespera = 1500\ntime.sleep_ms(espera)\n");
}

#[test]
fn ram_and_other_errors() {
    // 33 u16 variables need 66 bytes; bank 0 has 64 for vars.
    let mut source = String::new();
    for i in 0..33 {
        source.push_str(&format!("v{i} = u16(0)\n"));
    }
    let e = err(&source);
    assert!(e.contains("RAM") && e.contains("u16"), "{e}");
    // Unpacking stays u8.
    assert!(err("a, b = 1000, 2\n").contains("unpack"));
    // A u16 list index needs an explicit conversion.
    assert!(err("datos = [1, 2, 3]\ni = 1000\nx = datos[i]\n")
        .contains("u8"));
    ok("datos = [1, 2, 3]\ni = 1000\nx = datos[u8(i)]\n");
}

#[test]
fn u16_example_compiles() {
    let compiled = ok(include_str!("../examples/u16.py"));
    assert!(compiled.asm.contains("read_u16"), "{}", compiled.asm);
    // ADC 10-bit threshold + sample counter to 1000: 163 words.
    assert_eq!(compiled.word_count(), 163);
}

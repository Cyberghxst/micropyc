//! Tests for the full operator set: bitwise `& | ^ ~`,
//! shifts `<< >>`, variable-by-variable `*`, `//` and `%`
//! through the __mul16/__div16 shift subroutines, `**` with
//! a small literal exponent, augmented forms, and chained
//! comparisons. Arithmetic results are checked by
//! simulating the emitted machine code, including the
//! border cases (255*255, 65535*2, 1000//7, 1000%7, shifts
//! by 0/7/8/15/16, division by zero saturating).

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
        if f == 0 {
            // INDF: the byte FSR points at (bank 0 here).
            return mem[0x04] as usize;
        }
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
fn multiply_u8_and_promotion() {
    // Variable by variable wraps in u8.
    assert_eq!(run_u8("x = 255\ny = 255\nz = x * y\n", "z"), 1);
    assert_eq!(run_u8("x = 16\ny = 16\nz = x * y\n", "z"), 0);
    assert_eq!(run_u8("x = 200\ny = 3\nz = x * y\n", "z"), 88);
    assert_eq!(run_u8("x = 0\ny = 255\nz = x * y\n", "z"), 0);
    // A u16 context promotes: the full product survives.
    assert_eq!(
        run_u16("x = 255\ny = 255\ntotal = u16(0)\ntotal = x * y\n", "total"),
        65025
    );
    // One u16 operand makes the whole product u16.
    assert_eq!(run_u16("x = 255\na = u16(255)\nb = x * a\n", "b"), 65025);
    // Nested products and a product inside a sum.
    assert_eq!(
        run_u8("a = 3\nb = 4\nc = 5\nd = 6\nr = a * b + c * d\n", "r"),
        42
    );
    // Small-constant multiplication stays repeated addition:
    // no subroutine, no scratch.
    let compiled = ok("x = 7\ny = x * 3\n");
    assert!(!compiled.asm.contains("__mul16"));
    assert!(!compiled.asm.contains("__arith"));
}

#[test]
fn multiply_u16_wraps() {
    assert_eq!(run_u16("a = 65535\nb = u16(2)\nc = a * b\n", "c"), 65534);
    assert_eq!(run_u16("a = 1000\nb = 2000\nc = a * b\n", "c"), 33920);
    assert_eq!(run_u16("a = u16(300)\nb = u16(300)\nc = a * b\n", "c"), 24464);
    assert_eq!(run_u16("a = u16(0)\nb = 65535\nc = a * b\n", "c"), 0);
    // Augmented forms, both widths.
    assert_eq!(run_u8("x = 20\ny = 13\nx *= y\n", "x"), 4);
    assert_eq!(run_u16("a = u16(1000)\na *= 100\n", "a"), 34464);
}

#[test]
fn divide_and_modulo() {
    assert_eq!(run_u8("x = 200\ny = 7\nz = x // y\n", "z"), 28);
    assert_eq!(run_u8("x = 200\ny = 7\nz = x % y\n", "z"), 4);
    assert_eq!(run_u8("x = 255\ny = 255\nz = x // y\n", "z"), 1);
    assert_eq!(run_u8("x = 5\ny = 10\nz = x // y\n", "z"), 0);
    assert_eq!(run_u8("x = 5\ny = 10\nz = x % y\n", "z"), 5);
    assert_eq!(run_u16("a = 1000\nb = a // 7\n", "b"), 142);
    assert_eq!(run_u16("a = 1000\nb = a % 7\n", "b"), 6);
    assert_eq!(run_u16("a = 65535\nb = a // 2\n", "b"), 32767);
    assert_eq!(run_u16("a = 65535\nb = a % 2\n", "b"), 1);
    // Divisors past 32767: the 17-bit remainder path.
    assert_eq!(run_u16("a = 65535\nb = 65535\nc = a // b\n", "c"), 1);
    assert_eq!(run_u16("a = 65535\nb = 65535\nc = a % b\n", "c"), 0);
    assert_eq!(run_u16("a = 50000\nb = 40000\nc = a // b\n", "c"), 1);
    assert_eq!(run_u16("a = 50000\nb = 40000\nc = a % b\n", "c"), 10000);
    assert_eq!(run_u16("a = 30000\nb = 40000\nc = a // b\n", "c"), 0);
    assert_eq!(run_u16("a = 30000\nb = 40000\nc = a % b\n", "c"), 30000);
    // Augmented forms.
    assert_eq!(run_u8("x = 200\nx //= 7\n", "x"), 28);
    assert_eq!(run_u8("x = 200\nx %= 7\n", "x"), 4);
    assert_eq!(run_u16("a = 1000\na //= 7\n", "a"), 142);
    // Only the used subroutine is emitted.
    let compiled = ok("x = 10\ny = 3\nz = x // y\n");
    assert!(compiled.asm.contains("__div16"));
    assert!(!compiled.asm.contains("__mul16"));
}

#[test]
fn division_by_zero() {
    // Literal zero divisor: compile error.
    assert!(err("x = 10\ny = x // 0\n").contains("division by zero"));
    assert!(err("x = 10\ny = x % 0\n").contains("modulo by zero"));
    assert!(err("a = 1000\nb = a // 0\n").contains("division by zero"));
    // Runtime zero: quotient saturates, remainder is the
    // dividend, and it never hangs.
    assert_eq!(run_u8("x = 10\ny = 0\nz = x // y\n", "z"), 255);
    assert_eq!(run_u8("x = 10\ny = 0\nz = x % y\n", "z"), 10);
    assert_eq!(run_u16("a = 1000\nb = u16(0)\nc = a // b\n", "c"), 65535);
    assert_eq!(run_u16("a = 1000\nb = u16(0)\nc = a % b\n", "c"), 1000);
    // '/' is float division: rejected, pointing at '//'.
    assert!(err("x = 10\ny = x / 2\n").contains("//"));
    assert!(err("x = 10\nx /= 2\n").contains("//"));
}

#[test]
fn bitwise_operators() {
    assert_eq!(run_u8("x = 0b1010\ny = x & 0b1100\n", "y"), 0b1000);
    assert_eq!(run_u8("x = 0b1010\ny = x | 0b0101\n", "y"), 0b1111);
    assert_eq!(run_u8("x = 0b1010\ny = x ^ 0b1111\n", "y"), 0b0101);
    assert_eq!(run_u8("x = 0b1010\ny = ~x\n", "y"), 245);
    assert_eq!(run_u8("x = 0\ny = ~x\n", "y"), 255);
    // Negative constants are masks truncated to the width.
    assert_eq!(run_u8("x = 0xAB\ny = x & -1\n", "y"), 0xAB);
    assert_eq!(run_u8("x = 0xAB\ny = x & ~0x0F\n", "y"), 0xA0);
    // u16 bitwise, byte by byte.
    assert_eq!(run_u16("a = 0x1234\nb = a & 0x0FF0\n", "b"), 0x0230);
    assert_eq!(run_u16("a = 0x1234\nb = a | 0xF000\n", "b"), 0xF234);
    assert_eq!(run_u16("a = 0x1234\nb = a ^ 0xFFFF\n", "b"), 0xEDCB);
    assert_eq!(run_u16("a = u16(0)\nb = ~a\n", "b"), 65535);
    assert_eq!(run_u16("a = 0x1234\nb = ~a\n", "b"), 0xEDCB);
    // Augmented forms, variables and list elements.
    assert_eq!(run_u8("x = 0b1111\nx &= 0b1010\n", "x"), 0b1010);
    assert_eq!(run_u8("x = 0b1010\nx |= 0b0101\n", "x"), 0b1111);
    assert_eq!(run_u8("x = 0b1010\nx ^= 0b1111\n", "x"), 0b0101);
    assert_eq!(
        run_u8("data = [0b1111, 0]\ndata[0] &= 0b1010\nr = data[0]\n", "r"),
        0b1010
    );
    assert_eq!(
        run_u8("data = [1, 0]\ndata[0] <<= 4\nr = data[0]\n", "r"),
        16
    );
    assert_eq!(
        run_u8("data = [200, 0]\ndata[0] //= 7\nr = data[0]\n", "r"),
        28
    );
    // Constants fold.
    assert_eq!(run_u8("x = 0b1010 & 0b1100\n", "x"), 0b1000);
    assert_eq!(run_u16("a = 1 << 12\n", "a"), 4096);
}

#[test]
fn shifts_literal_and_variable() {
    // Literal counts unroll; past the width gives 0.
    assert_eq!(run_u8("x = 1\ny = x << 0\n", "y"), 1);
    assert_eq!(run_u8("x = 1\ny = x << 7\n", "y"), 128);
    assert_eq!(run_u8("x = 1\ny = x << 8\n", "y"), 0);
    assert_eq!(run_u8("x = 128\ny = x >> 7\n", "y"), 1);
    assert_eq!(run_u8("x = 255\ny = x >> 8\n", "y"), 0);
    assert_eq!(run_u16("a = u16(1)\nb = a << 15\n", "b"), 32768);
    assert_eq!(run_u16("a = u16(1)\nb = a << 16\n", "b"), 0);
    assert_eq!(run_u16("a = 0x8000\nb = a >> 15\n", "b"), 1);
    assert_eq!(run_u16("a = 0xFFFF\nb = a >> 16\n", "b"), 0);
    // Variable counts loop, capped at the width.
    assert_eq!(run_u8("x = 3\nn = 0\ny = x << n\n", "y"), 3);
    assert_eq!(run_u8("x = 3\nn = 4\ny = x << n\n", "y"), 48);
    assert_eq!(run_u8("x = 3\nn = 8\ny = x << n\n", "y"), 0);
    assert_eq!(run_u8("x = 200\nn = 3\ny = x >> n\n", "y"), 25);
    assert_eq!(run_u8("x = 200\nn = 255\ny = x >> n\n", "y"), 0);
    assert_eq!(run_u16("a = u16(1)\nn = 15\nb = a << n\n", "b"), 32768);
    assert_eq!(run_u16("a = u16(1)\nn = 16\nb = a << n\n", "b"), 0);
    assert_eq!(run_u16("a = 0x8000\nn = 15\nb = a >> n\n", "b"), 1);
    // A u16 count is allowed and does not widen the result.
    assert_eq!(run_u8("x = 1\nn = 300\ny = x << n\n", "y"), 0);
    assert_eq!(run_u8("x = 1\nn = u16(4)\ny = x << n\n", "y"), 16);
    // Augmented shifts.
    assert_eq!(run_u8("x = 1\nx <<= 5\n", "x"), 32);
    assert_eq!(run_u8("x = 128\nn = 2\nx >>= n\n", "x"), 32);
    assert_eq!(run_u16("a = u16(1)\na <<= 12\n", "a"), 4096);
    // Negative counts are errors, like Python.
    assert!(err("x = 1\ny = x << -1\n").contains("negative shift"));
    assert!(err("x = 1\ny = x >> -2\n").contains("negative shift"));
}

#[test]
fn power_small_literal_exponent() {
    assert_eq!(run_u8("x = 3\ny = x ** 0\n", "y"), 1);
    assert_eq!(run_u8("x = 3\ny = x ** 1\n", "y"), 3);
    assert_eq!(run_u8("x = 3\ny = x ** 2\n", "y"), 9);
    assert_eq!(run_u8("x = 2\ny = x ** 7\n", "y"), 128);
    assert_eq!(run_u8("x = 16\ny = x ** 2\n", "y"), 0); // wraps in u8
    assert_eq!(run_u16("a = u16(100)\nb = a ** 2\n", "b"), 10000);
    assert_eq!(run_u8("x = 3\nx **= 3\n", "x"), 27);
    // Pure literals fold, right-associative like Python.
    assert_eq!(run_u16("a = 2 ** 10\n", "a"), 1024);
    assert_eq!(run_u16("a = 2 ** 3 ** 2\n", "a"), 512);
    // Errors: variable/negative/huge exponent, call base.
    assert!(err("x = 3\nn = 2\ny = x ** n\n").contains("literal exponent"));
    assert!(err("x = 3\ny = x ** -1\n").contains("negative exponent"));
    assert!(err("x = 3\ny = x ** 9\n").contains("too large"));
    assert!(err(
        "def f():\n    return 3\ny = f() ** 2\n"
    )
    .contains("cannot be a call"));
}

#[test]
fn precedence_is_pythons() {
    // + binds tighter than <<; * tighter than +.
    assert_eq!(run_u8("x = 1\ny = x + 1 << 3\n", "y"), 16);
    assert_eq!(run_u8("x = 1\ny = x << 2 + 1\n", "y"), 8);
    assert_eq!(run_u8("x = 2\ny = 3\nz = x + y * 4\n", "z"), 14);
    assert_eq!(run_u8("x = 10\ny = x - 4 // 2\n", "y"), 8);
    assert_eq!(run_u8("x = 2\ny = 3\nz = x * y % 4\n", "z"), 2);
    // & tighter than ^ tighter than |.
    assert_eq!(run_u8("x = 1\ny = x | 2 & 3 ^ 4\n", "y"), 7);
    assert_eq!(run_u8("x = 0xFF\ny = x & 0x0F | 0x30\n", "y"), 0x3F);
    // ~ binds like a unary, tighter than +.
    assert_eq!(run_u8("x = 1\ny = ~x + 2\n", "y"), 0);
    // Comparisons looser than bitwise: (x & 1) == 1.
    assert_eq!(
        run_u8("x = 3\nr = 0\nif x & 1 == 1:\n    r = 1\n", "r"),
        1
    );
    // ** tighter than a unary on its left: -(2 ** 2) folds
    // to -4, which fits neither width.
    assert!(err("x = -2 ** 2\n").contains("does not fit"));
}

#[test]
fn chained_comparisons() {
    let check = |cond: &str| -> u8 {
        run_u8(
            &format!("x = 5\nr = 0\nif {cond}:\n    r = 1\n"),
            "r",
        )
    };
    assert_eq!(check("0 < x < 10"), 1);
    assert_eq!(check("0 < x < 5"), 0);
    assert_eq!(check("5 <= x <= 5"), 1);
    assert_eq!(check("10 > x > 0"), 1);
    assert_eq!(check("0 < x < 10 < 20"), 1);
    assert_eq!(check("0 < x < 10 == 10"), 1);
    // u16 middle and mixed widths.
    assert_eq!(
        run_u8("a = 1000\nr = 0\nif 500 < a < 2000:\n    r = 1\n", "r"),
        1
    );
    // Short-circuit: the right link never evaluates when the
    // left one is false.
    assert_eq!(
        run_u8(
            "calls = 0\ndef mark():\n    calls += 1\n    return 5\n\
             x = 0\nr = 0\nif 0 < x < mark():\n    r = 1\n",
            "calls",
        ),
        0
    );
    // A call in the middle would run twice: clear error.
    assert!(err(
        "def mark():\n    return 5\nr = 0\nif 0 < mark() < 10:\n    r = 1\n"
    )
    .contains("chained comparison"));
    // Ternary stays out, with the way around it.
    assert!(err("x = 1\ny = 2 if x else 3\n").contains("conditional expressions"));
}

#[test]
fn operators_in_functions_and_classes() {
    // Multiply/divide inside a def (scratch is shared, the
    // call finishes before the subroutine loads its inputs).
    assert_eq!(
        run_u16(
            "def percent(value: u16) -> u16:\n    return (value >> 2) * 100 // 255\n\
             a = 1023\nb = percent(a)\n",
            "b",
        ),
        100
    );
    assert_eq!(
        run_u8(
            "def area(w, h):\n    return w * h\nr = area(12, 9)\n",
            "r",
        ),
        108
    );
    // A call inside an operand: it finishes before __mul16.
    assert_eq!(
        run_u8(
            "def three():\n    return 3\nx = 7\nr = three() * x\n",
            "r",
        ),
        21
    );
    // Class field augmented with the new operators.
    assert_eq!(
        run_u8(
            "class Counter:\n    def __init__(self):\n        self.n = 3\n    \
             def grow(self):\n        self.n *= self.n\n\
             c = Counter()\nc.grow()\nr = c.n\n",
            "r",
        ),
        9
    );
}

#[test]
fn subroutines_only_when_used_and_ram() {
    // No multiply/divide: no subroutine, no scratch block.
    let compiled = ok("x = 1\ny = x + 1\nz = y & 3\n");
    assert!(!compiled.asm.contains("__mul16"));
    assert!(!compiled.asm.contains("__div16"));
    assert!(!compiled.asm.contains("__arith"));
    // The 8-byte scratch comes out of the variable space:
    // filling bank 0 and then multiplying is a clear error.
    let mut source = String::from("x = 3\ny = 4\nz = x * y\n");
    for i in 0..58 {
        source.push_str(&format!("v{i} = {i}\n"));
    }
    assert!(err(&source).contains("multiply/divide scratch"));
}

#[test]
fn operators_example_compiles() {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("examples/operators.py");
    let compiled = micropyc::compile_file(&path)
        .unwrap_or_else(|err| panic!("operators.py should compile: {err}"));
    assert_eq!(compiled.words.len(), 614);
    assert!(compiled.asm.contains("__mul16"));
    assert!(compiled.asm.contains("__div16"));
    // Deterministic: same words on a second compile.
    let again = micropyc::compile_file(&path).unwrap();
    assert_eq!(compiled.words, again.words);
}

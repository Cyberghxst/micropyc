//! Tests for default arguments / keyword arguments,
//! @property getters and setters, and f-strings. Sent UART
//! bytes are checked by simulating the emitted machine code
//! (the simulator is shared in spirit with tests/uart.rs), so
//! defaults binding, property dispatch and exact f-string
//! digits are verified, not just compilation.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

fn ok(source: &str) -> micropyc::Compiled {
    micropyc::compile(source)
        .unwrap_or_else(|err| panic!("should compile: {err}\n{source}"))
}

fn err(source: &str) -> String {
    micropyc::compile(source).expect_err("should not compile")
}

fn simulate(compiled: &micropyc::Compiled, rx: Option<u8>) -> (Vec<u8>, [u8; 512]) {
    let words = &compiled.words;
    let mut mem = [0u8; 512];
    mem[0x0C] = 0x10; // PIR1: TXIF set
    if let Some(byte) = rx {
        mem[0x1A] = byte; // RCREG
        mem[0x0C] |= 0x20; // PIR1: RCIF set
    }
    let mut sent: Vec<u8> = Vec::new();
    let mut w: u8 = 0;
    let mut pc: usize = 0;
    let mut stack: Vec<usize> = Vec::new();
    // Effective address: INDF goes through FSR; STATUS/FSR are
    // shared; other bank-1 registers (TXSTA/SPBRG/TRISC) live
    // 0x80 above their bank-0 twins (RCSTA/TXREG/PORTC).
    let addr = |mem: &[u8; 512], f: usize| -> usize {
        if f == 0x00 {
            return (mem[0x04] & 0x7F) as usize; // INDF -> FSR, bank 0
        }
        if f == 0x03 || f == 0x04 {
            return f; // STATUS / FSR, shared across banks
        }
        let rp0 = (mem[0x03] >> 5) & 1;
        if f >= 0x70 {
            f // shared GPRs 0x70..=0x7F
        } else {
            f | ((rp0 as usize) << 7)
        }
    };
    let set_z = |mem: &mut [u8; 512], value: u8| {
        mem[0x03] = (mem[0x03] & !0x04) | if value == 0 { 0x04 } else { 0 };
    };
    for _ in 0..2_000_000 {
        let word = words[pc];
        match word >> 8 {
            0x30..=0x33 => {
                w = (word & 0xFF) as u8; // MOVLW
                pc += 1;
                continue;
            }
            0x3C | 0x3D => {
                // SUBLW: W = k - W, C = no borrow.
                let k = (word & 0xFF) as u8;
                let result = k.wrapping_sub(w);
                mem[0x03] = (mem[0x03] & !0x05)
                    | if k >= w { 0x01 } else { 0 }
                    | if result == 0 { 0x04 } else { 0 };
                w = result;
                pc += 1;
                continue;
            }
            0x3E | 0x3F => {
                // ADDLW: W = W + k.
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
            stack.push(pc + 1); // CALL
            pc = (word & 0x07FF) as usize;
            continue;
        }
        if word & 0x3800 == 0x2800 {
            let target = (word & 0x07FF) as usize; // GOTO
            if target == pc {
                return (sent, mem); // halt loop
            }
            pc = target;
            continue;
        }
        if word == 0x0008 {
            pc = stack.pop().expect("RETURN with empty stack");
            continue;
        }
        if word >> 12 == 0b01 {
            // Bit ops: BCF / BSF / BTFSC / BTFSS.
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
            0x00 => {
                // MOVWF (a TXREG write is a sent byte).
                if a == 0x19 {
                    sent.push(w);
                }
                mem[a] = w;
                None
            }
            0x01 => {
                // CLRW / CLRF.
                mem[0x03] |= 0x04;
                if d {
                    mem[a] = 0;
                } else {
                    w = 0;
                }
                None
            }
            0x02 => {
                // SUBWF: f - W, C = no borrow.
                let r = f.wrapping_sub(w);
                mem[0x03] = (mem[0x03] & !0x05)
                    | if f >= w { 0x01 } else { 0 }
                    | if r == 0 { 0x04 } else { 0 };
                Some(r)
            }
            0x03 => {
                let r = f.wrapping_sub(1); // DECF
                set_z(&mut mem, r);
                Some(r)
            }
            0x04 => {
                let r = f | w; // IORWF
                set_z(&mut mem, r);
                Some(r)
            }
            0x05 => {
                let r = f & w; // ANDWF
                set_z(&mut mem, r);
                Some(r)
            }
            0x06 => {
                let r = f ^ w; // XORWF
                set_z(&mut mem, r);
                Some(r)
            }
            0x07 => {
                // ADDWF.
                let sum = f as u16 + w as u16;
                mem[0x03] = (mem[0x03] & !0x05)
                    | if sum > 0xFF { 0x01 } else { 0 }
                    | if sum as u8 == 0 { 0x04 } else { 0 };
                Some(sum as u8)
            }
            0x08 => {
                set_z(&mut mem, f); // MOVF
                Some(f)
            }
            0x09 => {
                let r = !f; // COMF
                set_z(&mut mem, r);
                Some(r)
            }
            0x0A => {
                let r = f.wrapping_add(1); // INCF
                set_z(&mut mem, r);
                Some(r)
            }
            0x0B => {
                let r = f.wrapping_sub(1); // DECFSZ
                skip = r == 0;
                Some(r)
            }
            0x0C => {
                // RRF through carry.
                let carry = mem[0x03] & 0x01;
                mem[0x03] = (mem[0x03] & !0x01) | (f & 0x01);
                Some((carry << 7) | (f >> 1))
            }
            0x0D => {
                // RLF through carry.
                let carry = mem[0x03] & 0x01;
                mem[0x03] = (mem[0x03] & !0x01) | (f >> 7);
                Some((f << 1) | carry)
            }
            0x0E => {
                let r = (f << 4) | (f >> 4); // SWAPF
                Some(r)
            }
            0x0F => {
                let r = f.wrapping_add(1); // INCFSZ
                skip = r == 0;
                Some(r)
            }
            _ => panic!("simulator: unhandled word {word:04X} at {pc}"),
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
    panic!("simulator: step limit reached (program never halted)");
}


fn sent_text(source: &str) -> String {
    let (sent, _mem) = simulate(&ok(source), None);
    String::from_utf8(sent).expect("sent bytes are text")
}

#[test]
fn defaults_and_kwargs_bind_like_python() {
    assert_eq!(
        sent_text(
            "def add(a, b=2, c=3):\n    return a + b + c\n\
             print(add(1), add(1, 10), add(1, c=10), add(a=1, b=10))\n"
        ),
        "6 14 13 14\n"
    );
    // u16 default infers a u16 parameter.
    assert_eq!(
        sent_text("def wait(ms=1000):\n    return ms\nprint(wait(), wait(5))\n"),
        "1000 5\n"
    );
    // Methods and constructors, including a string default
    // stored in a class field.
    assert_eq!(
        sent_text(
            "class Counter:\n    def __init__(self, start=5, step=2):\n        self.value = start\n        self.step = step\n    def advance(self, times=1):\n        self.value += self.step * times\n        return self.value\n\
             class Card:\n    def __init__(self, name=\"red\"):\n        self.name = name\n\
             counter = Counter(step=3)\n\
             print(counter.advance(), counter.advance(times=2))\n\
             a = Card()\nb = Card(\"blue\")\nprint(a.name, b.name)\n"
        ),
        "8 14\nred blue\n"
    );
}

#[test]
fn default_and_kwarg_errors_are_clear() {
    assert!(err("def f(a, b=2):\n    return a + b\nx = f(1, b=3, b=4)\n")
        .contains("given twice"));
    assert!(err("def f(a, b=2):\n    return a + b\nx = f(1, 3, b=4)\n")
        .contains("multiple values for argument 'b'"));
    assert!(err("def f(a, b=2):\n    return a + b\nx = f(1, z=3)\n")
        .contains("unexpected keyword argument 'z='"));
    assert!(err("def f(a, b=2):\n    return a + b\nx = f()\n")
        .contains("missing the required argument 'a'"));
    assert!(err("def f(a, b=2):\n    return a + b\nx = f(b=3, 1)\n")
        .contains("positional argument after a keyword argument"));
    assert!(err("def f(*args):\n    pass\n").contains("*args/**kwargs"));
    assert!(err("def f(**kwargs):\n    pass\n").contains("*args/**kwargs"));
    assert!(err("def f(a):\n    return a\nx = f(*[1])\n")
        .contains("*args in calls"));
    assert!(err("def f(a):\n    return a\nx = f(**{})\n")
        .contains("**kwargs in calls"));
    assert!(err("def f(a=1, b):\n    return a + b\n")
        .contains("has no default but follows"));
    assert!(err("x = 1\ndef f(a=x):\n    return a\n")
        .contains("must be a constant"));
    assert!(err("def f(a=70000):\n    return a\n").contains("does not fit"));
}

#[test]
fn property_getter_setter_and_aug_assign() {
    assert_eq!(
        sent_text(
            "class Gauge:\n    def __init__(self):\n        self._level = u16(0)\n    @property\n    def level(self):\n        return self._level\n    @level.setter\n    def level(self, value):\n        self._level = value\n    @property\n    def percent(self):\n        return self._level * 100 // 255\n\
             gauge = Gauge()\ngauge.level = 255\ngauge.level += 0\n\
             print(gauge.level, gauge.percent)\n"
        ),
        "255 100\n"
    );
    // __init__ assigning the property runs the setter.
    assert_eq!(
        sent_text(
            "class Box:\n    def __init__(self, value=7):\n        self._value = 0\n        self.value = value\n    @property\n    def value(self):\n        return self._value\n    @value.setter\n    def value(self, new):\n        self._value = new + 1\n\
             box = Box()\nprint(box.value)\n"
        ),
        "8\n"
    );
}

#[test]
fn property_inheritance_and_override() {
    // Subclass adds only the setter; base getter is kept.
    assert_eq!(
        sent_text(
            "class Base:\n    def __init__(self):\n        self._x = 1\n    @property\n    def x(self):\n        return self._x\n\
             class Child(Base):\n    @x.setter\n    def x(self, value):\n        self._x = value\n\
             child = Child()\nchild.x = 7\nprint(child.x)\n"
        ),
        "7\n"
    );
    // Override getter, super().prop reads the base version.
    assert_eq!(
        sent_text(
            "class Base:\n    def __init__(self):\n        self._x = 3\n    @property\n    def x(self):\n        return self._x\n\
             class Child(Base):\n    @property\n    def x(self):\n        return super().x + 10\n\
             child = Child()\nprint(child.x)\n"
        ),
        "13\n"
    );
}

#[test]
fn property_errors_are_clear() {
    let readonly = "class A:\n    def __init__(self):\n        self._x = 1\n    @property\n    def x(self):\n        return self._x\n\na = A()\n";
    assert!(err(&format!("{readonly}a.x = 2\n")).contains("read-only"));
    assert!(err(&format!("{readonly}y = a.x()\n"))
        .contains("not a method"));
    let writeonly = "class A:\n    def __init__(self):\n        self._x = 1\n    @x.setter\n    def x(self, value):\n        self._x = value\n\na = A()\n";
    assert!(err(&format!("{writeonly}y = a.x\n")).contains("write-only"));
    assert!(err("class A:\n    @staticmethod\n    def f():\n        pass\n")
        .contains("staticmethod"));
    assert!(err("@property\ndef x():\n    return 1\n")
        .contains("only go on methods inside a class"));
    assert!(err("class A:\n    @property\n    def x(self, extra):\n        return extra\n")
        .contains("getter"));
    assert!(err("class A:\n    @y.setter\n    def x(self, value):\n        pass\n")
        .contains("setter"));
    // A getter reading itself is recursion, rejected as such.
    assert!(err(
        "class A:\n    @property\n    def x(self):\n        return self.x\n\na = A()\ny = a.x\n"
    )
    .contains("recursion"));
}

#[test]
fn fstring_print_streams_exact_digits() {
    assert_eq!(
        sent_text(
            "x = 5\nbig = u16(1000)\nname = \"red\"\n\
             print(f\"value: {x} {x:03d} {x:3d} {big:5d} {x:x} {x:04X} {x:08b} {{ok}} {name} {True}\")\n"
        ),
        "value: 5 005   5  1000 5 0005 00000101 {ok} red True\n"
    );
    assert_eq!(
        sent_text("x = 5\nprint(f\"{x=} {x}\")\n"),
        "x=5 5\n"
    );
    // Call interpolations run once per interpolation.
    assert_eq!(
        sent_text(
            "count = 0\ndef next_value():\n    count += 1\n    return 100 + count\n\
             print(f\"{next_value():03d}\")\nprint(count)\n"
        ),
        "101\n1\n"
    );
    // uart.write streams the same way; print without a UART
    // configures the default (checked by simulation here).
    assert_eq!(
        sent_text(
            "from machine import UART\nuart = UART(1, baudrate=9600)\nx = 42\nuart.write(f\"x={x:03d}\\n\")\n"
        ),
        "x=042\n"
    );
}

#[test]
fn fstring_assignment_is_fixed_and_padded() {
    assert_eq!(
        sent_text(
            "x = 5\nmessage = f\"value: {x}\"\ncode = f\"{x:03d}\"\n\
             big = u16(42)\ntext = f\"{big}\"\n\
             print(message)\nprint(code)\nprint(text)\nprint(len(message), len(code), len(text))\n"
        ),
        "value:   5\n005\n   42\n10 3 5\n"
    );
    // Call interpolation in an assignment also runs once.
    assert_eq!(
        sent_text(
            "count = 0\ndef next_value():\n    count += 1\n    return 100 + count\n\
             message = f\"{next_value():03d}\"\nprint(message, count)\n"
        ),
        "101 1\n"
    );
    // Comparison, for and unpacking over the fixed form.
    assert_eq!(
        sent_text(
            "x = 5\nmessage = f\"value: {x}\"\n\
             if message == f\"value: {x}\":\n    print(\"match\")\n\
             total = 0\nfor c in f\"{x:03d}\":\n    total += c - 48\nprint(total)\n\
             a, b, c = f\"{x:03d}\"\nprint(a, b, c)\n"
        ),
        "match\n5\n48 48 53\n"
    );
}

#[test]
fn fstring_errors_are_clear() {
    assert!(err("x = 1\nprint(f\"{x:.2f}\")\n").contains("format spec"));
    assert!(err("x = 1\nprint(f\"{x:>5}\")\n").contains("format spec"));
    assert!(err("x = 1\nprint(f\"{x!r}\")\n").contains("conversion"));
    assert!(err("message = \"hi\"\nprint(f\"{message:03d}\")\n")
        .contains("only applies to numbers"));
    assert!(err("data = [1, 2]\nprint(f\"{data}\")\n")
        .contains("cannot be interpolated"));
    assert!(err("print(f\"{None}\")\n").contains("None cannot"));
    assert!(err("x = 1\nprint(f\"{x > 0}\")\n")
        .contains("comparison cannot"));
    assert!(err("x = f\"{1}\"\ny = x + 1\n").contains("string"));
    assert!(err("def f():\n    return 1\nif f\"{f()}\" == \"  1\":\n    pass\n")
        .contains("assign the value first"));
}

#[test]
fn sugar_in_libraries() {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "micropyc-sugar-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("things.py"),
        "def add(a, b=2):\n    return a + b\n\n\
         class Gauge:\n    def __init__(self, level=3):\n        self._level = level\n    @property\n    def level(self):\n        return self._level\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("main.py"),
        "from things import add, Gauge\n\
         gauge = Gauge(level=9)\n\
         print(f\"{add(1, b=10)} {gauge.level}\")\n",
    )
    .unwrap();
    let compiled = micropyc::compile_file(&dir.join("main.py"))
        .unwrap_or_else(|err| panic!("should compile: {err}"));
    let (sent, _mem) = simulate(&compiled, None);
    assert_eq!(String::from_utf8(sent).unwrap(), "11 9\n");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sugar_example_compiles_deterministically() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("examples")
        .join("sugar.py");
    let first = micropyc::compile_file(&path)
        .unwrap_or_else(|err| panic!("sugar.py should compile: {err}"));
    let second = micropyc::compile_file(&path).unwrap();
    assert_eq!(first.hex, second.hex);
    assert_eq!(first.words.len(), 439);
}

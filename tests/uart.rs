//! Tests for UART and print: the one-time USART setup (SPBRG /
//! TXSTA / RCSTA / TRISC6-7, real baud rate in the comment),
//! baud rates the 4 MHz crystal cannot reach, `uart.write` /
//! `writechar`, `print` (strings, u8/u16 decimal, multiple
//! arguments, sep/end, the default 9600-baud UART), receiving
//! with `any()` / `readchar()` / `read(1)` including the
//! FERR/OERR recovery code, RC6/RC7 pin conflicts, UART as a
//! class field and in a library module, and the uart.py
//! example. Sent bytes are checked by simulating the emitted
//! machine code and capturing every TXREG write, so the
//! decimal conversion is verified for the border values
//! (0, 9, 10, 99, 100, 255, 1000, 65535).

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

fn ok(source: &str) -> micropyc::Compiled {
    micropyc::compile(source)
        .unwrap_or_else(|err| panic!("should compile: {err}\n{source}"))
}

fn err(source: &str) -> String {
    micropyc::compile(source).expect_err("should not compile")
}

/// Minimal PIC16 simulator for the instruction subset these
/// tests emit. PIR1.TXIF is held set (TXREG always empty), so
/// `__uart_putc` never blocks; every TXREG write is captured.
/// `rx` presets RCREG + PIR1.RCIF, as if a byte had arrived.
/// Runs until the halt loop and returns (sent bytes, RAM).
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
fn setup_registers_and_real_baud() {
    let compiled = ok(
        "from machine import UART\n\
         uart = UART(1, baudrate=9600)\n\
         uart.write(\"hi\")\n",
    );
    // SPBRG 25 with BRGH=1 at 4 MHz is 9615 baud; TXSTA has
    // TXEN + BRGH (0x24), RCSTA has SPEN + CREN (0x90), and
    // TRISC6/TRISC7 are inputs for the USART.
    assert!(compiled.asm.contains("MOVLW 25 ; SPBRG: 9615 baud"));
    assert!(compiled.asm.contains("MOVWF SPBRG"));
    assert!(compiled.asm.contains("MOVLW 0x24 ; TXSTA: TXEN=1, SYNC=0, BRGH=1"));
    assert!(compiled.asm.contains("MOVWF TXSTA"));
    assert!(compiled.asm.contains("BSF TRISC,6"));
    assert!(compiled.asm.contains("BSF TRISC,7"));
    assert!(compiled.asm.contains("MOVLW 0x90 ; RCSTA: SPEN=1, CREN=1"));
    assert!(compiled.asm.contains("MOVWF RCSTA"));
    assert!(compiled.asm.contains("__uart_putc"));
    assert_eq!(sent_text(
        "from machine import UART\nuart = UART(1, baudrate=9600)\nuart.write(\"hi\")\n"
    ), "hi");

    // Positional baud, default baud, machine.UART, and an alias.
    assert!(ok("from machine import UART\nuart = UART(1, 19200)\nprint(1)\n")
        .asm
        .contains("MOVLW 12 ; SPBRG: 19231 baud"));
    assert!(ok("from machine import UART\nuart = UART(1)\nprint(1)\n")
        .asm
        .contains("9615 baud"));
    assert!(ok("import machine\nuart = machine.UART(1, baudrate=9600)\nprint(1)\n")
        .asm
        .contains("9615 baud"));
    assert_eq!(
        sent_text(
            "from machine import UART as Serial\n\
             port = Serial(1, 9600)\nport.write(\"ok\")\n"
        ),
        "ok"
    );
    // A program with no UART/print gets no setup at all.
    let plain = ok("from machine import Pin\nled = Pin(\"RB0\", Pin.OUT)\nled.on()\n");
    assert!(!plain.asm.contains("SPBRG"));
    assert!(!plain.asm.contains("__uart_putc"));
}

#[test]
fn print_default_uart_and_formats() {
    // No UART created: print fixes the 9600 default itself.
    let compiled = ok("print(\"value:\", 42)\n");
    assert!(compiled.asm.contains("9615 baud"));
    assert_eq!(sent_text("print(\"value:\", 42)\n"), "value: 42\n");
    assert_eq!(sent_text("print()\n"), "\n");
    assert_eq!(sent_text("print(\"a\", \"b\", 3)\n"), "a b 3\n");
    assert_eq!(
        sent_text("print(1, 2, sep=\"-\", end=\"\\r\\n\")\n"),
        "1-2\r\n"
    );
    assert_eq!(sent_text("print(1, 2, sep=\"\", end=\"\")\n"), "12");
    // String variable, list, tuple and bool arguments.
    assert_eq!(
        sent_text("message = \"hello\"\nprint(message)\n"),
        "hello\n"
    );
    assert_eq!(
        sent_text("data = [1, 20, 300 - 45]\nprint(data)\n"),
        "[1, 20, 255]\n"
    );
    assert_eq!(sent_text("print((7, 8))\n"), "(7, 8)\n");
    assert_eq!(sent_text("print(True, False)\n"), "True False\n");
    // print through an explicitly created 19200 UART.
    let compiled = ok(
        "from machine import UART\nuart = UART(1, 19200)\nprint(\"fast\")\n",
    );
    assert!(compiled.asm.contains("19231 baud"));
    // print is a statement, not a value; bad keywords are clear.
    assert!(err("x = print(1)\n").contains("print() is a statement"));
    assert!(err("print(1, file=2)\n").contains("unknown keyword 'file='"));
    assert!(err("print(1, sep=2)\n").contains("sep= must be a string"));
}

#[test]
fn decimal_conversion_border_values() {
    for value in [0u32, 9, 10, 99, 100, 255, 1000, 65535] {
        let source = format!("value = u16({value})\nprint(value)\n");
        assert_eq!(sent_text(&source), format!("{value}\n"), "u16 {value}");
    }
    // u8 values promote through the same subroutine.
    assert_eq!(sent_text("value = 255\nprint(value)\n"), "255\n");
    assert_eq!(sent_text("value = 0\nprint(value + 9)\n"), "9\n");
    // A u16 expression and a -> u16 call print in full.
    assert_eq!(
        sent_text("counter = 1000\nprint(counter + 1)\n"),
        "1001\n"
    );
    assert_eq!(
        sent_text(
            "def big() -> u16:\n    return 65535\nprint(big())\n"
        ),
        "65535\n"
    );
}

#[test]
fn write_and_writechar() {
    assert_eq!(
        sent_text(
            "from machine import UART\n\
             uart = UART(1, 9600)\n\
             message = \"he\" + \"llo\"\n\
             uart.write(message)\n\
             uart.write(\"!\")\n"
        ),
        "hello!"
    );
    // Lists of byte codes, literal and named.
    assert_eq!(
        sent_text(
            "from machine import UART\n\
             uart = UART(1, 9600)\n\
             uart.write([72, 105])\n\
             data = [33]\n\
             uart.write(data)\n"
        ),
        "Hi!"
    );
    assert_eq!(
        sent_text(
            "from machine import UART\n\
             uart = UART(1, 9600)\n\
             uart.writechar(65)\n\
             uart.writechar(\"B\")\n\
             code = 67\n\
             uart.writechar(code)\n"
        ),
        "ABC"
    );
    // Direct constructor use, like PWM.
    assert_eq!(
        sent_text(
            "from machine import UART\n\
             UART(1, 9600).write(\"direct\")\n"
        ),
        "direct"
    );
    assert!(err(
        "from machine import UART\nuart = UART(1, 9600)\nuart.write(65)\n"
    )
    .contains("for one code use"));
    assert!(err(
        "from machine import UART\nuart = UART(1, 9600)\nuart.writechar(\"ab\")\n"
    )
    .contains("sends one character"));
    assert!(err(
        "from machine import UART\nuart = UART(1, 9600)\nx = uart.write(\"hi\")\n"
    )
    .contains("is a statement, not a value"));
    assert!(err(
        "from machine import UART\nuart = UART(1, 9600)\nuart.flush()\n"
    )
    .contains("unknown UART method '.flush()'"));
}

#[test]
fn any_readchar_and_read() {
    let source = "from machine import UART\n\
                  uart = UART(1, 9600)\n\
                  waiting = uart.any()\n\
                  print(waiting)\n";
    let (sent, _mem) = simulate(&ok(source), None);
    assert_eq!(String::from_utf8(sent).unwrap(), "0\n");
    let (sent, _mem) = simulate(&ok(source), Some(b'A'));
    assert_eq!(String::from_utf8(sent).unwrap(), "1\n");

    // readchar blocks for a byte and returns its code; echo it.
    let echo = "from machine import UART\n\
                uart = UART(1, 9600)\n\
                code = uart.readchar()\n\
                uart.writechar(code)\n\
                print(code)\n";
    let compiled = ok(echo);
    // Receiver error recovery is in the emitted code.
    assert!(compiled.asm.contains("BTFSS RCSTA,OERR"));
    assert!(compiled.asm.contains("BCF RCSTA,CREN"));
    assert!(compiled.asm.contains("BSF RCSTA,CREN"));
    assert!(compiled.asm.contains("BTFSS RCSTA,FERR"));
    let (sent, _mem) = simulate(&compiled, Some(b'A'));
    assert_eq!(String::from_utf8(sent).unwrap(), "A65\n");

    // read(1) is the same byte code; bigger reads are refused.
    let (sent, _mem) = simulate(
        &ok("from machine import UART\n\
             uart = UART(1, 9600)\n\
             print(uart.read(1))\n"),
        Some(b'B'),
    );
    assert_eq!(String::from_utf8(sent).unwrap(), "66\n");
    assert!(err(
        "from machine import UART\nuart = UART(1, 9600)\ncode = uart.read(4)\n"
    )
    .contains("one at a time"));
    assert!(err(
        "from machine import UART\nuart = UART(1, 9600)\nline = uart.readline()\n"
    )
    .contains("readline() is not supported"));
}

#[test]
fn baud_and_constructor_errors() {
    // At 4 MHz these standard rates cannot be hit closely
    // enough; the error names the nearest real rate.
    let message = err("from machine import UART\nuart = UART(1, baudrate=115200)\n");
    assert!(message.contains("115200 baud cannot be reached"), "{message}");
    assert!(message.contains("125000"), "{message}");
    assert!(message.contains("9600 or 19200"), "{message}");
    assert!(err("from machine import UART\nuart = UART(1, 38400)\n")
        .contains("cannot be reached"));
    assert!(err("from machine import UART\nuart = UART(1, 57600)\n")
        .contains("cannot be reached"));
    // Constructor shape errors.
    assert!(err("from machine import UART\nuart = UART(2, 9600)\n")
        .contains("single USART"));
    assert!(err("from machine import UART\nuart = UART(9600)\n")
        .contains("looks like a baud rate"));
    assert!(err(
        "from machine import UART\nrate = 9600\nuart = UART(1, rate)\n"
    )
    .contains("must be a literal"));
    assert!(err("from machine import UART\nuart = UART(1, 9600, bits=7)\n")
        .contains("only bits=8"));
    assert!(err("from machine import UART\nuart = UART(1, 9600, parity=0)\n")
        .contains("only parity=None"));
    assert!(err("from machine import UART\nuart = UART(1, 9600, tx=6)\n")
        .contains("pins are fixed"));
    assert!(err("uart = UART(1, 9600)\n").contains("is not imported; add 'from machine import UART'"));
    assert!(err("from machine import UART\nuart = UART(1, 9600)\nuart.init(19200)\n")
        .contains("fixed at construction"));
    // The fixed format spelled out is accepted.
    ok("from machine import UART\n\
        uart = UART(1, baudrate=9600, bits=8, parity=None, stop=1)\n\
        print(1)\n");
}

#[test]
fn pin_and_baud_conflicts() {
    // RC6/RC7 as digital Pins conflict with the UART, both ways.
    assert!(err(
        "from machine import Pin, UART\n\
         tx = Pin(\"RC6\", Pin.OUT)\n\
         uart = UART(1, 9600)\n"
    )
    .contains("already used as a digital Pin"));
    assert!(err(
        "from machine import Pin, UART\n\
         uart = UART(1, 9600)\n\
         rx = Pin(\"RC7\", Pin.IN)\n"
    )
    .contains("UART RX pin"));
    // print claims RC6/RC7 too.
    assert!(err(
        "from machine import Pin\n\
         tx = Pin(\"RC6\", Pin.OUT)\n\
         print(\"hi\")\n"
    )
    .contains("already used as a digital Pin"));
    assert!(err(
        "from machine import Pin\n\
         print(\"hi\")\n\
         tx = Pin(\"RC6\", Pin.OUT)\n"
    )
    .contains("UART TX pin"));
    // One USART, one baud rate for the whole program.
    assert!(err(
        "from machine import UART\n\
         a = UART(1, 9600)\n\
         b = UART(1, 19200)\n"
    )
    .contains("single USART"));
    assert!(err(
        "from machine import UART\n\
         print(\"hi\")\n\
         uart = UART(1, 19200)\n"
    )
    .contains("already configured at 9600 baud"));
    // The same rate twice (or after print) is fine.
    ok("from machine import UART\n\
        print(\"hi\")\n\
        uart = UART(1, 9600)\n\
        uart.write(\"ok\")\n");
    // Other PORTC pins stay free next to the UART.
    ok("from machine import Pin, UART\n\
        uart = UART(1, 9600)\n\
        led = Pin(\"RC0\", Pin.OUT)\n\
        led.on()\n\
        print(1)\n");
}

#[test]
fn print_and_uart_in_functions() {
    assert_eq!(
        sent_text(
            "def report(value: u16):\n\
             \x20   print(\"value:\", value)\n\
             report(1000)\n"
        ),
        "value: 1000\n"
    );
    assert_eq!(
        sent_text(
            "from machine import UART\n\
             uart = UART(1, 9600)\n\
             def greet():\n\
             \x20   uart.write(\"hi\\n\")\n\
             greet()\n"
        ),
        "hi\n"
    );
}

#[test]
fn uart_as_class_field() {
    // Passed in as a constructor argument...
    assert_eq!(
        sent_text(
            "from machine import UART\n\
             class Console:\n\
             \x20   def __init__(self, uart):\n\
             \x20       self.uart = uart\n\
             \x20   def hello(self):\n\
             \x20       self.uart.write(\"hi\\n\")\n\
             console = Console(UART(1, baudrate=9600))\n\
             console.hello()\n"
        ),
        "hi\n"
    );
    // ...or created inside __init__.
    assert_eq!(
        sent_text(
            "from machine import UART\n\
             class Console:\n\
             \x20   def __init__(self):\n\
             \x20       self.uart = UART(1, 9600)\n\
             \x20   def hello(self):\n\
             \x20       print(\"hello\")\n\
             console = Console()\n\
             console.hello()\n"
        ),
        "hello\n"
    );
}

// -- UART in a library module ------------------------------------------------

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct Project {
    dir: PathBuf,
}

impl Project {
    fn new(files: &[(&str, &str)]) -> Project {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "micropyc-uart-test-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        for (name, contents) in files {
            let path = dir.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, contents).unwrap();
        }
        Project { dir }
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn uart_in_library_module() {
    let project = Project::new(&[
        (
            "main.py",
            "import console\nconsole.hello()\nprint(\"main\", 7)\n",
        ),
        (
            "console.py",
            "from machine import UART\n\
             uart = UART(1, baudrate=9600)\n\
             def hello():\n\
             \x20   uart.write(\"from library\\n\")\n",
        ),
    ]);
    let compiled = micropyc::compile_file(&project.dir.join("main.py"))
        .unwrap_or_else(|err| panic!("should compile: {err}"));
    let (sent, _mem) = simulate(&compiled, None);
    assert_eq!(
        String::from_utf8(sent).unwrap(),
        "from library\nmain 7\n"
    );
}

#[test]
fn uart_example_compiles() {
    let source = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/uart.py"),
    )
    .unwrap();
    let compiled = ok(&source);
    assert!(compiled.asm.contains("9615 baud"));
    assert!(compiled.asm.contains("__uart_print_u16"));
    assert!(compiled.words.len() < 2048);
    // Deterministic: compiling again gives identical output.
    let again = ok(&source);
    assert_eq!(compiled.asm, again.asm);
    assert_eq!(compiled.hex, again.hex);
}

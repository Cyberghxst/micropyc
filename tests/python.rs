//! Tests for the Python / MicroPython-style frontend: the only
//! syntax the compiler accepts, with clear line-numbered errors
//! for everything outside the subset.

use micropyc::compile;

const HEADER: &str = "from machine import Pin\nimport time\n\n";

fn ok(source: &str) -> micropyc::Compiled {
    compile(source).unwrap_or_else(|err| panic!("should compile: {err}\n{source}"))
}

fn err(source: &str) -> String {
    compile(source).expect_err("should not compile")
}

#[test]
fn spec_example_compiles() {
    // The exact shape Jeff asked for.
    let source = format!(
        "{HEADER}led = Pin(\"RB0\", Pin.OUT)\nbutton = Pin(\"RB1\", Pin.IN)\n\n\
         while True:\n    if button.value():\n        led.on()\n    else:\n\
         \x20       led.off()\n    time.sleep(0.5)\n"
    );
    let compiled = ok(&source);
    assert!(compiled.hex.contains(":02400E00323E40")); // config word
    assert!(compiled.asm.contains("BSF PORTB,0"));
    assert!(compiled.asm.contains("BCF PORTB,0"));
}

#[test]
fn python_examples_compile() {
    for (name, source) in [
        ("blink.py", include_str!("../examples/blink.py")),
        ("button.py", include_str!("../examples/button.py")),
        ("counter.py", include_str!("../examples/counter.py")),
        ("sequence.py", include_str!("../examples/sequence.py")),
        ("for.py", include_str!("../examples/for.py")),
        ("functions.py", include_str!("../examples/functions.py")),
        ("search.py", include_str!("../examples/search.py")),
        ("sensor.py", include_str!("../examples/sensor.py")),
        ("motor.py", include_str!("../examples/motor.py")),
    ] {
        let compiled = compile(source)
            .unwrap_or_else(|e| panic!("{name} should compile: {e}"));
        assert!(compiled.word_count() > 0, "{name}");
    }
}

#[test]
fn blink_example_word_count_is_stable() {
    // The canonical blink: 25 words, config record present.
    let compiled = ok(include_str!("../examples/blink.py"));
    assert_eq!(compiled.word_count(), 25);
    assert!(compiled.hex.contains(":02400E00323E40"));
}

#[test]
fn dollar_syntax_is_rejected_with_a_clear_error() {
    // The old BDFD-style syntax was removed: a clear error, not a
    // silent misparse.
    let e = err("$pinMode[RB0;output]\n");
    assert!(e.contains("line 1"), "{e}");
    assert!(e.contains("only accepts Python/MicroPython-style"), "{e}");
}

#[test]
fn imports_are_validated() {
    assert!(err("import os\n").contains("only"));
    assert!(err("from machine import I2C\n").contains("only provides Pin, ADC, PWM and UART"));
    assert!(err("from time import ticks_ms\n").contains("only provides"));
    // Aliases work now (imports of user modules and built-ins).
    ok("import time as t\nt.sleep_ms(10)\n");
    ok("from machine import Pin as P\nled = P(\"RB0\", P.OUT)\nled.on()\n");
    // Use without import points at the missing import.
    let e = err("led = Pin(\"RB0\", Pin.OUT)\n");
    assert!(e.contains("from machine import Pin"), "{e}");
    let e = err("time.sleep(1)\n");
    assert!(e.contains("import time"), "{e}");
    let e = err("sleep(1)\n");
    assert!(e.contains("not imported"), "{e}");
    // Import inside a block is rejected.
    let e = err("while True:\n    import time\n");
    assert!(e.contains("top level"), "{e}");
}

#[test]
fn alternative_import_forms_work() {
    ok("import machine\nimport time\nled = machine.Pin(\"RB0\", machine.Pin.OUT)\nled.on()\ntime.sleep_ms(10)\n");
    ok("from machine import Pin\nfrom time import sleep, sleep_ms\nled = Pin(\"RB0\", Pin.OUT)\nled.on()\nsleep(0.5)\nsleep_ms(20)\n");
    ok("import time, machine\nled = machine.Pin(\"RD7\", machine.Pin.OUT)\nled.toggle()\ntime.sleep_us(5000)\n");
}

#[test]
fn pin_validation_and_methods() {
    assert!(err(&format!("{HEADER}led = Pin(\"RA0\", Pin.OUT)\n")).contains("ports A and E"));
    assert!(err(&format!("{HEADER}led = Pin(\"RB8\", Pin.OUT)\n")).contains("invalid pin"));
    assert!(err(&format!("{HEADER}led = Pin(\"rb0\", Pin.OUT)\n")).contains("invalid pin"));
    assert!(err(&format!("{HEADER}led = Pin(0, Pin.OUT)\n")).contains("must be a string"));
    assert!(err(&format!("{HEADER}led = Pin(\"RB0\")\n")).contains("Pin.OUT"));
    assert!(err(&format!("{HEADER}led = Pin(\"RB0\", Pin.PULL_UP)\n")).contains("Pin.OUT or Pin.IN"));
    assert!(err(&format!("{HEADER}led = Pin(\"RB0\", Pin.OUT, pull=1)\n")).contains("keyword"));
    // Writing an input pin is an error; reading an output is fine.
    let e = err(&format!("{HEADER}button = Pin(\"RB1\", Pin.IN)\nbutton.on()\n"));
    assert!(e.contains("input"), "{e}");
    ok(&format!("{HEADER}led = Pin(\"RB0\", Pin.OUT)\nx = led.value()\n"));
    // Unknown method lists the supported ones.
    let e = err(&format!("{HEADER}led = Pin(\"RB0\", Pin.OUT)\nled.blink()\n"));
    assert!(e.contains("unknown pin method") && e.contains(".toggle()"), "{e}");
    // value() with a variable branches; with a bad literal errors.
    ok(&format!("{HEADER}led = Pin(\"RB0\", Pin.OUT)\nx = 1\nled.value(x)\n"));
    assert!(err(&format!("{HEADER}led = Pin(\"RB0\", Pin.OUT)\nled.value(2)\n"))
        .contains("only accepts 0 or 1"));
    // Pin as a value, pin reassigned to a value, direct constructor.
    assert!(err(&format!("{HEADER}led = Pin(\"RB0\", Pin.OUT)\nx = led + 1\n"))
        .contains("led.value()"));
    assert!(err(&format!("{HEADER}led = Pin(\"RB0\", Pin.OUT)\nled = 5\n"))
        .contains("is a pin"));
    ok(&format!("{HEADER}Pin(\"RB0\", Pin.OUT).on()\n"));
    // Alias shares the pin object.
    ok(&format!("{HEADER}led = Pin(\"RB0\", Pin.OUT)\nother = led\nother.off()\n"));
}

#[test]
fn sleep_forms_and_limits() {
    // sleep(0.5) == sleep_ms(500)
    let a = ok(&format!("{HEADER}time.sleep(0.5)\n"));
    let b = ok(&format!("{HEADER}time.sleep_ms(500)\n"));
    assert_eq!(a.words, b.words);
    ok(&format!("{HEADER}time.sleep(2)\n"));
    ok(&format!("{HEADER}x = 3\ntime.sleep_ms(x)\n")); // variable ms loops
    ok(&format!("{HEADER}x = 2\ntime.sleep(x)\n")); // variable seconds loop
    assert!(err(&format!("{HEADER}time.sleep(-1)\n")).contains("negative"));
    assert!(err(&format!("{HEADER}time.sleep_ms(1.5)\n")).contains("whole milliseconds"));
    assert!(err(&format!("{HEADER}time.sleep_us(500)\n")).contains("1 ms"));
    assert!(err(&format!("{HEADER}time.sleep(3600)\n")).contains("loop instead"));
    assert!(err(&format!("{HEADER}x = time.sleep(1)\n")).contains("statement"));
}

#[test]
fn variables_arithmetic_and_u8() {
    ok("x = 5\ny = x + 3 - 1\nz = (x + y) - 2\n");
    ok("x = 0x10\ny = 0b1010\nz = 1_0\n");
    ok("x = 5\nx += 1\nx -= 2\nx *= 3\n");
    ok("x = 7\ny = x * 3\nz = 2 * x\n");
    ok("x = 10 // 3\ny = 200 + 100 - 100\n"); // constants fold exactly
    // A literal past 255 declares a u16 now (see tests/u16.rs);
    // negatives fit neither width.
    ok("x = 300\n");
    ok("x = 200 + 100\n");
    assert!(err("x = -1\n").contains("does not fit in u8"));
    assert!(err("x = y + 1\n").contains("undefined variable 'y'"));
    assert!(err("x = x + 1\n").contains("undefined variable 'x'"));
    assert!(err("x += 1\n").contains("undefined variable 'x'"));
    // Multiplication/division of variables go through the
    // __mul16/__div16 subroutines now (see tests/operators.rs).
    assert!(ok("x = 3\ny = 4\nz = x * y\n").asm.contains("__mul16"));
    assert!(ok("x = 10\ny = x // 2\n").asm.contains("__div16"));
    assert!(ok("x = 10\ny = x % 3\n").asm.contains("__div16"));
    ok("x = 3\ny = x * 100\n");
    // Floats/None outside their one allowed place. Strings are
    // fixed-size values now (see tests/strings.rs).
    assert!(err("x = 1.5\n").contains("only allowed in time.sleep"));
    ok("message = \"hello\"\nx = message[0]\n");
    assert!(err("x = None\n").contains("bare 'return'"));
    ok("x = [1, 2]\ny = x[0]\n"); // fixed-size lists (see lists_tuples.rs)
    // print() sends over the UART (default 9600 baud).
    assert!(ok("print(1)\n").asm.contains("SPBRG"));
}

#[test]
fn conditions_if_elif_else_while() {
    ok(&format!(
        "{HEADER}led = Pin(\"RB0\", Pin.OUT)\nx = 2\n\
         if x == 1:\n    led.on()\nelif x == 2:\n    led.off()\nelse:\n    led.toggle()\n"
    ));
    ok("x = 0\nwhile x < 10:\n    x += 1\n");
    ok("x = 0\nwhile not x >= 10:\n    x += 1\n");
    ok(&format!(
        "{HEADER}button = Pin(\"RB1\", Pin.IN)\nled = Pin(\"RB0\", Pin.OUT)\n\
         while True:\n    if not button.value():\n        led.off()\n"
    ));
    ok("x = 1\nif x: x = 2\n"); // inline suite
    ok("x = 1\nif x and x == 1:\n    x = 2\n");
    ok("x = 1\nif 0 < x < 5:\n    x = 2\n"); // chained (see operators.rs)
    assert!(err("x = 1\ny = x < 5\n").contains("if/while condition"));
    assert!(err("else:\n    pass\n").contains("without a matching 'if'"));
}

#[test]
fn for_range_forms() {
    ok(&format!("{HEADER}led = Pin(\"RB0\", Pin.OUT)\nfor i in range(5):\n    led.toggle()\n    time.sleep_ms(100)\n"));
    ok("total = 0\nfor i in range(1, 5):\n    total += i\n");
    ok("n = 3\nfor i in range(n):\n    pass\n");
    ok("for i in range(3):\n    for j in range(3):\n        pass\n");
    assert!(err("for i in range(0, 10, 2):\n    pass\n").contains("step must be 1"));
    ok("for i in [1, 2]:\n    pass\n"); // for-in over a literal (see lists_tuples.rs)
    assert!(err("things = 3\nfor i in things:\n    pass\n").contains("range(...), a list/tuple or"));
    assert!(err("for i in range(3):\n    for i in range(3):\n        pass\n")
        .contains("already used by the enclosing for"));
    ok("while True:\n    break\n");
    ok("x = 0\nwhile x < 3:\n    x += 1\n    continue\n");
}

#[test]
fn functions_def_return_calls() {
    ok(&format!(
        "{HEADER}led = Pin(\"RB0\", Pin.OUT)\n\ndef blink(times):\n\
         \x20   for i in range(times):\n        led.toggle()\n        time.sleep_ms(100)\n\n\
         blink(3)\n"
    ));
    // Return value as an expression, nested calls, def after use.
    ok("x = double(21)\n\ndef double(n):\n    return n + n\n");
    ok("def total(a, b):\n    return a + b\nx = total(total(1, 2), 3)\n");
    ok("def nada():\n    return\nnada()\n");
    ok("def nada():\n    pass\nx = nada()\n");
    // Globals are readable inside functions; pins too.
    ok(&format!(
        "{HEADER}led = Pin(\"RB0\", Pin.OUT)\nlimit = 3\n\ndef count():\n\
         \x20   x = 0\n    while x < limit:\n        x += 1\n    led.on()\n\ncount()\n"
    ));
    assert!(err("def f(a):\n    return a\nx = f(1, 2)\n").contains("expects 1 argument"));
    assert!(err("x = inventada(1)\n").contains("undefined function 'inventada'"));
    assert!(err("return 5\n").contains("outside a function"));
    assert!(err("def f():\n    pass\ndef f():\n    pass\n").contains("already defined"));
    assert!(err("while True:\n    def f():\n        pass\n").contains("top level"));
    assert!(err("def f(x=1):\n    pass\n").contains("default parameter"));
    // Recursion, direct and mutual, is rejected with the cycle.
    let e = err("def f(n):\n    return f(n)\nx = f(1)\n");
    assert!(e.contains("recursion is not supported: f -> f"), "{e}");
    let e = err("def f():\n    g()\ndef g():\n    f()\nf()\n");
    assert!(e.contains("recursion is not supported"), "{e}");
}

#[test]
fn indentation_rules() {
    // Tabs work if consistent; 2-space indent works too.
    ok("x = 0\nwhile x < 3:\n\tx += 1\n");
    ok("x = 0\nwhile x < 3:\n  x += 1\n");
    // Blank and comment lines do not break a block.
    ok("x = 0\nwhile x < 3:\n    x += 1\n\n    # sigue\n    x += 1\n");
    // Continuation inside parentheses.
    ok(&format!("{HEADER}led = Pin(\n    \"RB0\",\n    Pin.OUT)\nled.on()\n"));
    // Dedent to a level that never existed.
    let e = err("x = 0\nif x == 0:\n        x = 1\n    x = 2\n");
    assert!(e.contains("unindent does not match"), "{e}");
    // Indented block with no ':' header.
    assert!(err("x = 1\n    x = 2\n").contains("unexpected indent"));
    // ':' with no indented block after it.
    assert!(err("if True:\nx = 1\n").contains("expected an indented block"));
    // Mixing tabs and spaces.
    assert!(err("x = 0\nwhile x < 3:\n \tx += 1\n").contains("mixes tabs and spaces"));
    assert!(err("x = 0\nwhile x < 3:\n    x += 1\n\tx += 1\n")
        .contains("inconsistent indentation"));
}

#[test]
fn errors_carry_line_numbers() {
    let e = err("x = 1\ny = 2\nz = noexiste\n");
    assert!(e.contains("line 3"), "{e}");
    let e = err(&format!("{HEADER}led = Pin(\"RB0\", Pin.OUT)\nled.blink()\n"));
    assert!(e.contains("line 5"), "{e}");
    let e = err("def f():\n    return noexiste\nf()\n");
    assert!(e.contains("line 2"), "{e}");
}

#[test]
fn break_and_continue_in_loops() {
    // break leaves while and for; continue skips to the next pass.
    ok("x = 0\nwhile True:\n    x += 1\n    if x >= 10:\n        break\n");
    ok("total = 0\nfor i in range(100):\n    if i == 5:\n        break\n    total += i\n");
    ok("x = 0\nwhile x < 10:\n    x += 1\n    if x == 5:\n        continue\n    x += 1\n");
    ok("total = 0\nfor i in range(10):\n    if i == 5:\n        continue\n    total += i\n");
    ok("while True: break\n"); // inline suite
    // A loop inside a function can break; the caller's loop too.
    ok("def busca():\n    x = 0\n    while True:\n        x += 1\n        if x > 3:\n            break\n    return x\ny = busca()\n");
    // continue in a for jumps to the counter increment, not to the
    // bound test: the __for_next label sits on the INCF itself, so
    // the counter advances before re-testing.
    let compiled = ok("total = 0\nfor i in range(10):\n    if i == 5:\n        continue\n    total += i\n");
    assert!(
        compiled
            .asm
            .lines()
            .any(|line| line.contains("__for_next") && line.contains("INCF i,F")),
        "{}",
        compiled.asm
    );
    assert!(compiled.asm.contains("GOTO __for_next"), "{}", compiled.asm);
    // Loops without continue keep the old shape: no __for_next.
    let plain = ok("for i in range(3):\n    pass\n");
    assert!(!plain.asm.contains("__for_next"), "{}", plain.asm);
    // Nested loops: break/continue only touch the innermost. The
    // inner break jumps to the inner __endfor (which then appears
    // twice: loop exit + break), never to the outer one.
    let nested = ok(
        "for i in range(3):\n    for j in range(3):\n        if j == 1:\n            break\n    x = i\n",
    );
    let endfor_targets: Vec<&str> = nested
        .asm
        .lines()
        .filter_map(|line| line.split("GOTO __endfor").nth(1))
        .map(|rest| rest.trim())
        .collect();
    assert_eq!(endfor_targets.len(), 3, "{}", nested.asm);
    assert_eq!(
        endfor_targets.iter().filter(|t| **t == endfor_targets[1]).count(),
        2,
        "inner endfor targeted by exit + break: {endfor_targets:?}"
    );
    // continue in the inner loop, break in the outer, same program.
    ok("for i in range(3):\n    for j in range(3):\n        if j == 1:\n            continue\n    if i == 2:\n        break\n");
}

#[test]
fn break_continue_outside_loop_is_an_error() {
    let e = err("break\n");
    assert!(e.contains("line 1") && e.contains("'break' outside a loop"), "{e}");
    let e = err("continue\n");
    assert!(e.contains("line 1") && e.contains("'continue' outside a loop"), "{e}");
    // Inside an if but no loop around it.
    let e = err("x = 1\nif x == 1:\n    break\n");
    assert!(e.contains("line 3") && e.contains("outside a loop"), "{e}");
    // After the loop has ended.
    let e = err("for i in range(3):\n    pass\nbreak\n");
    assert!(e.contains("line 3") && e.contains("outside a loop"), "{e}");
    // Inside a def with no loop of its own — even when the def is
    // called from inside a loop, it cannot break the caller's loop.
    let e = err("def f():\n    break\nf()\n");
    assert!(e.contains("line 2") && e.contains("'break' outside a loop"), "{e}");
    let e = err("def f():\n    continue\nwhile True:\n    f()\n");
    assert!(e.contains("line 2") && e.contains("'continue' outside a loop"), "{e}");
}

#[test]
fn and_or_in_conditions() {
    // Simple, chained, in if/elif/while, mixed with not and pins.
    ok("x = 1\ny = 2\nif x == 1 and y == 2:\n    x = 3\n");
    ok("x = 1\nif x == 1 or x == 2:\n    x = 3\nelif x == 3 or x == 4:\n    x = 4\n");
    ok("x = 1\ny = 2\nz = 3\nif x == 1 and y == 2 and z == 3:\n    x = 4\n");
    ok("x = 1\nif x == 1 or x == 2 or x == 3:\n    x = 4\n");
    ok(&format!(
        "{HEADER}button = Pin(\"RB1\", Pin.IN)\nx = 0\n\
         while x < 10 and button.value():\n    x += 1\n"
    ));
    ok(&format!(
        "{HEADER}button = Pin(\"RB1\", Pin.IN)\nled = Pin(\"RB0\", Pin.OUT)\n\
         if button.value() or not led.value():\n    led.on()\n"
    ));
    // Precedence is Python's: not > and > or. Parenthesizing the
    // other way must generate different code.
    let plain = ok("x = 1\nif x == 1 or x == 2 and x == 3:\n    x = 4\n");
    let grouped = ok("x = 1\nif (x == 1 or x == 2) and x == 3:\n    x = 4\n");
    assert_ne!(plain.words, grouped.words);
    // `not` binds tighter than `and`.
    let a = ok("x = 1\ny = 2\nif not x == 1 and y == 2:\n    x = 3\n");
    let b = ok("x = 1\ny = 2\nif (not x == 1) and y == 2:\n    x = 3\n");
    assert_eq!(a.words, b.words);
    // De Morgan: not (a and b) == not a or not b, same code.
    let a = ok("x = 1\ny = 2\nif not (x == 1 and y == 2):\n    x = 3\n");
    let b = ok("x = 1\ny = 2\nif not x == 1 or not y == 2:\n    x = 3\n");
    assert_eq!(a.words, b.words);
    let a = ok("x = 1\ny = 2\nif not (x == 1 or y == 2):\n    x = 3\n");
    let b = ok("x = 1\ny = 2\nif not x == 1 and not y == 2:\n    x = 3\n");
    assert_eq!(a.words, b.words);
    // A constant left side that decides the result short-circuits
    // at compile time, like Python never evaluating the right.
    ok("if False and noexiste:\n    x = 1\n");
    ok("if True or noexiste:\n    x = 1\n");
    let a = ok("x = 1\nif True and x == 1:\n    x = 2\n");
    let b = ok("x = 1\nif x == 1:\n    x = 2\n");
    assert_eq!(a.words, b.words);
    // As a value, and/or are rejected with a pointer at if: Python
    // returns an operand there, not a boolean.
    let e = err("a = 1\nb = 2\nx = a and b\n");
    assert!(e.contains("if/while condition") && e.contains("assign inside an if"), "{e}");
    assert!(err("def f(a, b):\n    return a or b\nx = f(1, 2)\n")
        .contains("if/while condition"));
    assert!(err("x = 1 and 2\n").contains("if/while condition"));
}

#[test]
fn and_or_short_circuit_in_generated_code() {
    // `x == 1 and marca()`: the call sits after the jump that
    // leaves the if when x != 1, so it only runs when x == 1.
    let compiled = ok(
        "def marca():\n    return 1\nx = 1\nif x == 1 and marca():\n    x = 2\n",
    );
    let asm = &compiled.asm;
    let jump_out = asm.find("GOTO __else").expect("else jump");
    let call = asm.find("CALL __fn_marca").expect("call");
    let else_label = asm.rfind("__else").expect("else label");
    assert!(jump_out < call && call < else_label, "{asm}");
    // `x == 1 or marca()`: a true left side jumps over the call.
    let compiled = ok(
        "def marca():\n    return 1\nx = 1\nif x == 1 or marca():\n    x = 2\n",
    );
    let asm = &compiled.asm;
    let jump_over = asm.find("GOTO __or_true").expect("or jump");
    let call = asm.find("CALL __fn_marca").expect("call");
    let or_label = asm.find("__or_true").expect("or label");
    // The label definition is the second occurrence (after the GOTO).
    let or_label_def = asm[or_label + 1..].find("__or_true").unwrap() + or_label + 1;
    assert!(jump_over < call && call < or_label_def, "{asm}");
    // Same for a pin read on the right of `and`: the BTFSC only
    // executes when the left side held.
    let compiled = ok(&format!(
        "{HEADER}button = Pin(\"RB1\", Pin.IN)\nx = 1\n\
         if x == 1 and button.value():\n    x = 2\n"
    ));
    let asm = &compiled.asm;
    assert!(
        asm.find("GOTO __else").unwrap() < asm.find("BTFSC PORTB,1").unwrap(),
        "{asm}"
    );
}

#[test]
fn search_example_word_count_is_stable() {
    // break + continue + and/or example: 92 words.
    let compiled = ok(include_str!("../examples/search.py"));
    assert_eq!(compiled.word_count(), 92);
    assert!(compiled.asm.contains("GOTO __for_next"));
    assert!(compiled.asm.contains("or short-circuit"));
}

#[test]
fn reserved_names_cannot_be_redefined() {
    assert!(err("Pin = 5\n").contains("built-in"));
    assert!(err("def print(x):\n    pass\n").contains("built-in"));
    assert!(err("__py_sleep_i = 0\n").contains("reserved"));
    // An empty class is fine; an unknown base is not.
    ok("class Led:\n    pass\n");
    assert!(err("class Led(Other):\n    pass\n").contains("unknown base"));
    assert!(err("super = 1\n").contains("built-in"));
    assert!(err("def isinstance(x):\n    pass\n").contains("built-in"));
}


#[test]
fn adc_spec_example_compiles() {
    // The exact shape Jeff asked for.
    let source = concat!(
        "from machine import ADC, Pin\nimport time\n\n",
        "sensor = ADC(Pin(\"RA0\"))\nled = Pin(\"RB0\", Pin.OUT)\n\n",
        "while True:\n    value = sensor.read()\n",
        "    if value > 128:\n        led.on()\n    else:\n",
        "        led.off()\n    time.sleep_ms(100)\n"
    );
    let compiled = ok(source);
    // One-time setup: PCFG=1110 leaves only AN0 analog.
    assert_eq!(compiled.asm.matches("MOVWF ADCON1").count(), 1, "{}", compiled.asm);
    assert!(compiled.asm.contains("PCFG=1110 (AN0 analog"), "{}", compiled.asm);
    assert!(compiled.asm.contains("BSF TRISA,0"), "{}", compiled.asm);
    // Per-read: channel select, acquisition, GO, poll, ADRESH.
    assert!(compiled.asm.contains("ADCON0: AN0 (RA0), Fosc/8, ADON=1"), "{}", compiled.asm);
    assert!(compiled.asm.contains("acquisition ~20 us"), "{}", compiled.asm);
    assert!(compiled.asm.contains("BSF ADCON0,GO/DONE"), "{}", compiled.asm);
    assert!(compiled.asm.contains("BTFSC ADCON0,GO/DONE"), "{}", compiled.asm);
    assert!(compiled.asm.contains("MOVF ADRESH,W"), "{}", compiled.asm);
    // Programs without ADC get no setup at all.
    let blink = ok(include_str!("../examples/blink.py"));
    assert!(!blink.asm.contains("ADCON"), "{}", blink.asm);
}

#[test]
fn adc_channel_selection_per_pin() {
    // AN0-AN7 = RA0 RA1 RA2 RA3 RA5 RE0 RE1 RE2; ADCON0 carries
    // ADCS=01 (Fosc/8), CHS=channel, ADON=1.
    for (pin, channel, tris) in [
        ("RA0", 0, "BSF TRISA,0"),
        ("RA1", 1, "BSF TRISA,1"),
        ("RA2", 2, "BSF TRISA,2"),
        ("RA3", 3, "BSF TRISA,3"),
        ("RA5", 4, "BSF TRISA,5"),
        ("RE0", 5, "BSF TRISE,0"),
        ("RE1", 6, "BSF TRISE,1"),
        ("RE2", 7, "BSF TRISE,2"),
    ] {
        let compiled = ok(&format!(
            "from machine import ADC, Pin\nsensor = ADC(Pin(\"{pin}\"))\nx = sensor.read()\n"
        ));
        let adcon0 = 0x41u8 | (channel << 3);
        assert!(
            compiled.asm.contains(&format!("MOVLW 0x{adcon0:02X} ; ADCON0: AN{channel} ({pin})")),
            "{pin}: {}",
            compiled.asm
        );
        assert!(compiled.asm.contains(tris), "{pin}: {}", compiled.asm);
    }
    // Alternative forms: ADC("RA0"), Pin.IN inside, machine.ADC,
    // alias, and a direct constructor read.
    ok("from machine import ADC\nsensor = ADC(\"RA0\")\nx = sensor.read()\n");
    ok("from machine import ADC, Pin\nsensor = ADC(Pin(\"RA0\", Pin.IN))\nx = sensor.read()\n");
    ok("import machine\nsensor = machine.ADC(machine.Pin(\"RE1\"))\nx = sensor.read()\n");
    ok("from machine import ADC, Pin\nsensor = ADC(Pin(\"RA0\"))\nother = sensor\nx = other.read()\n");
    ok("from machine import ADC, Pin\nx = ADC(Pin(\"RA0\")).read()\n");
}

#[test]
fn adc_setup_once_and_pcfg_choice() {
    // Two ADCs, two channels: one setup, channel switched per read.
    // RA0+RE2 forces PCFG=0000 (all eight analog, Vref=VDD/VSS).
    let compiled = ok(concat!(
        "from machine import ADC, Pin\n",
        "a = ADC(Pin(\"RA0\"))\nb = ADC(Pin(\"RE2\"))\n",
        "x = a.read()\ny = b.read()\nz = a.read()\n"
    ));
    assert_eq!(compiled.asm.matches("MOVWF ADCON1").count(), 1, "{}", compiled.asm);
    assert!(compiled.asm.contains("PCFG=0000"), "{}", compiled.asm);
    assert!(compiled.asm.contains("BSF TRISA,0"), "{}", compiled.asm);
    assert!(compiled.asm.contains("BSF TRISE,2"), "{}", compiled.asm);
    assert_eq!(compiled.asm.matches("AN0 (RA0)").count(), 2, "{}", compiled.asm);
    assert_eq!(compiled.asm.matches("AN7 (RE2)").count(), 1, "{}", compiled.asm);
    // PCFG keeps as few unused pins analog as hardware allows:
    // RA0+RA1 -> 0100 (AN0/AN1/AN3), RE0 alone -> 1001 (AN0-AN5),
    // RA5+RE0 -> 1001, RA0 alone -> 1110 (only AN0).
    let pcfg = |pins: &[&str]| {
        let mut src = String::from("from machine import ADC, Pin\n");
        for (i, pin) in pins.iter().enumerate() {
            src += &format!("s{i} = ADC(Pin(\"{pin}\"))\nx{i} = s{i}.read()\n");
        }
        let compiled = ok(&src);
        compiled
            .asm
            .split("PCFG=")
            .nth(1)
            .unwrap()
            .chars()
            .take(4)
            .collect::<String>()
    };
    assert_eq!(pcfg(&["RA0"]), "1110");
    assert_eq!(pcfg(&["RA0", "RA1"]), "0100");
    assert_eq!(pcfg(&["RE0"]), "1001");
    assert_eq!(pcfg(&["RA5", "RE0"]), "1001");
    assert_eq!(pcfg(&["RA2"]), "0010");
    assert_eq!(pcfg(&["RE1"]), "0000");
}

#[test]
fn adc_read_in_conditions_and_expressions() {
    ok(concat!(
        "from machine import ADC, Pin\nsensor = ADC(Pin(\"RA0\"))\n",
        "if sensor.read() > 128:\n    x = 1\n"
    ));
    ok(concat!(
        "from machine import ADC, Pin\nsensor = ADC(Pin(\"RA0\"))\n",
        "x = sensor.read() + 1\ny = sensor.read() - x\n"
    ));
    ok(concat!(
        "from machine import ADC, Pin\nsensor = ADC(Pin(\"RA0\"))\n",
        "while sensor.read() < 10:\n    pass\n"
    ));
    ok(concat!(
        "from machine import ADC, Pin\nsensor = ADC(Pin(\"RA0\"))\n",
        "def lee():\n    return sensor.read()\nx = lee()\n"
    ));
    // ADC created inside a function still gets the main setup.
    let compiled = ok(concat!(
        "from machine import ADC, Pin\n",
        "def lee():\n    s = ADC(Pin(\"RA1\"))\n    return s.read()\nx = lee()\n"
    ));
    assert_eq!(compiled.asm.matches("MOVWF ADCON1").count(), 1, "{}", compiled.asm);
    // Discarded read still converts.
    ok("from machine import ADC, Pin\nsensor = ADC(Pin(\"RA0\"))\nsensor.read()\n");
}

#[test]
fn adc_errors_are_clear() {
    // Non-analog pins list the valid ones, with line numbers.
    let e = err("from machine import ADC, Pin\nsensor = ADC(Pin(\"RB0\"))\n");
    assert!(e.contains("line 2") && e.contains("not an analog input"), "{e}");
    assert!(e.contains("RA0") && e.contains("RE2"), "{e}");
    assert!(err("from machine import ADC, Pin\ns = ADC(Pin(\"RA4\"))\n")
        .contains("RA4 has no ADC channel"));
    assert!(err("from machine import ADC, Pin\ns = ADC(Pin(\"ra0\"))\n")
        .contains("not an analog input"));
    // Missing import points at the import to add.
    let e = err("sensor = ADC(Pin(\"RA0\"))\n");
    assert!(e.contains("from machine import ADC"), "{e}");
    let e = err("sensor = machine.ADC(machine.Pin(\"RA0\"))\n");
    assert!(e.contains("import machine"), "{e}");
    // read_u16 returns the 10-bit value as u16 (tests/u16.rs);
    // using it as u8 is a width error naming both reads.
    ok("from machine import ADC, Pin\ns = ADC(Pin(\"RA0\"))\nx = s.read_u16()\n");
    let e = err("from machine import ADC, Pin\ns = ADC(Pin(\"RA0\"))\nx = 0\nx = s.read_u16()\n");
    assert!(e.contains("read_u16") || e.contains("u8"), "{e}");
    assert!(err("from machine import ADC, Pin\ns = ADC(Pin(\"RA0\"))\nx = s.value()\n")
        .contains("unknown ADC method"));
    assert!(err("from machine import ADC, Pin\ns = ADC(Pin(\"RA0\"))\nx = s.read(1)\n")
        .contains("takes no arguments"));
    // A digital mode inside ADC is rejected; so is a bare ADC
    // constructor without assignment.
    assert!(err("from machine import ADC, Pin\ns = ADC(Pin(\"RA0\", Pin.OUT))\n")
        .contains("analog input"));
    assert!(err("from machine import ADC, Pin\nADC(Pin(\"RA0\"))\n")
        .contains("assign the ADC"));
    // Name conflicts: pin vs ADC, ADC as value, ADC reassigned.
    assert!(err(
        "from machine import Pin, ADC\nled = Pin(\"RB0\", Pin.OUT)\nled = ADC(Pin(\"RA0\"))\n"
    )
    .contains("already a pin"));
    assert!(err("from machine import ADC, Pin\ns = ADC(Pin(\"RA0\"))\ns = Pin(\"RB0\", Pin.OUT)\n")
        .contains("already an ADC"));
    // Same physical pin digital + analog: the digital side is
    // rejected and pointed at ADC. (HEADER only imports Pin, so
    // import ADC explicitly here.)
    let e = err(concat!(
        "from machine import ADC, Pin\n",
        "sensor = ADC(Pin(\"RA0\"))\nled = Pin(\"RA0\", Pin.OUT)\n"
    ));
    assert!(e.contains("ADC(Pin"), "{e}");
    assert!(err("from machine import ADC, Pin\ns = ADC(Pin(\"RA0\"))\nx = s + 1\n")
        .contains("s.read()"));
    assert!(err("from machine import ADC, Pin\ns = ADC(Pin(\"RA0\"))\ns = 5\n")
        .contains("is an ADC"));
    assert!(err("ADC = 5\n").contains("built-in"));
}

#[test]
fn sensor_example_word_count_is_stable() {
    // ADC + LED bar example: 100 words, only AN0 analog.
    let compiled = ok(include_str!("../examples/sensor.py"));
    assert_eq!(compiled.word_count(), 100);
    assert!(compiled.asm.contains("PCFG=1110"), "{}", compiled.asm);
    assert!(compiled.asm.contains("MOVF ADRESH,W"), "{}", compiled.asm);
}

#[test]
fn pwm_spec_example_compiles() {
    // The exact shape Jeff asked for: ramp duty_u8 over range(256).
    let source = concat!(
        "from machine import PWM, Pin\nimport time\n\n",
        "motor = PWM(Pin(\"RC2\"), freq=1000, duty_u16=32768)\n",
        "while True:\n    for i in range(256):\n",
        "        motor.duty_u8(i)\n        time.sleep_ms(10)\n"
    );
    let compiled = ok(source);
    // One-time setup: PR2=249 + prescaler 4 is exactly 1000 Hz.
    assert_eq!(compiled.asm.matches("MOVWF PR2").count(), 1, "{}", compiled.asm);
    assert!(compiled.asm.contains("PR2: period 250 counts, prescaler 4, 1000 Hz"), "{}", compiled.asm);
    assert!(compiled.asm.contains("MOVLW 0x05 ; T2CON: prescaler 4, TMR2ON=1"), "{}", compiled.asm);
    assert!(compiled.asm.contains("BSF TRISC,2 ; RC2 input while configuring CCP1"), "{}", compiled.asm);
    assert!(compiled.asm.contains("BCF TRISC,2 ; RC2 output (CCP1 PWM)"), "{}", compiled.asm);
    // Initial duty_u16=32768 of 1000 steps is 500: CCPR1L=125, low bits 00.
    assert!(compiled.asm.contains("MOVLW 125 ; CCPR1L duty 500"), "{}", compiled.asm);
    // Variable duty goes through the scaling subroutine, once.
    assert!(compiled.asm.contains("CALL __pwm_scale_u8"), "{}", compiled.asm);
    assert_eq!(compiled.asm.matches("__pwm_scale_u8:").count(), 1, "{}", compiled.asm);
    assert!(compiled.asm.contains("MOVLW 250 ; period counts (PR2 + 1)"), "{}", compiled.asm);
    // range(256) exits on the counter wrap.
    assert!(compiled.asm.contains("range(256) wrapped: done"), "{}", compiled.asm);
    // Programs without PWM get no setup and no subroutine.
    let blink = ok(include_str!("../examples/blink.py"));
    assert!(!blink.asm.contains("PR2"), "{}", blink.asm);
    assert!(!blink.asm.contains("__pwm"), "{}", blink.asm);
}

#[test]
fn pwm_frequency_prescaler_and_pr2() {
    // (freq, PR2, prescaler, real Hz as printed in the .asm)
    for (freq, pr2, prescaler, real) in [
        (1000, 249, 4, "1000"),
        (5000, 199, 1, "5000"),
        (20000, 49, 1, "20000"),
        (250, 249, 16, "250"),
        (244, 255, 16, "244.1"),
        (250000, 3, 1, "250000"),
        (3906, 255, 1, "3906.2"),
    ] {
        let compiled = ok(&format!(
            "from machine import PWM, Pin\nmotor = PWM(Pin(\"RC2\"), freq={freq})\n"
        ));
        assert!(
            compiled.asm.contains(&format!(
                "MOVLW {pr2} ; PR2: period {} counts, prescaler {prescaler}, {real} Hz (requested {freq} Hz)",
                pr2 + 1
            )),
            "freq={freq}: {}",
            compiled.asm
        );
    }
    // Positional freq, machine.PWM, bare pin name, Pin.OUT inside,
    // alias and a direct constructor duty call all work.
    ok("from machine import PWM, Pin\nmotor = PWM(Pin(\"RC2\"), 1000)\nmotor.duty_u8(128)\n");
    ok("import machine\nmotor = machine.PWM(machine.Pin(\"RC1\"), freq=1000)\nmotor.duty_u16(1000)\n");
    ok("from machine import PWM\nmotor = PWM(\"RC2\", freq=1000)\n");
    ok("from machine import PWM, Pin\nmotor = PWM(Pin(\"RC2\", Pin.OUT), freq=1000)\nother = motor\nother.duty_u8(1)\n");
    ok("from machine import PWM, Pin\nPWM(Pin(\"RC2\"), freq=1000).duty_u8(128)\n");
}

#[test]
fn pwm_duty_literals_and_extremes() {
    // freq=1000: period 250 counts, 1000 duty steps.
    let duty = |call: &str| {
        ok(&format!(
            "from machine import PWM, Pin\nmotor = PWM(Pin(\"RC2\"), freq=1000)\nmotor.{call}\n"
        ))
        .asm
    };
    // duty_u16 literal scales to the full 10 bits.
    assert!(duty("duty_u16(0)").contains("MOVLW 0 ; CCPR1L duty 0"));
    assert!(duty("duty_u16(65535)").contains("MOVLW 250 ; CCPR1L duty 1000"));
    assert!(duty("duty_u16(16384)").contains("MOVLW 62 ; CCPR1L duty 250"));
    // Low two bits land in CCP1CON<5:4>: duty 251 = CCPR1L 62, bits 11.
    let asm = duty("duty_u16(16450)");
    assert!(asm.contains("duty 251"), "{asm}");
    assert!(asm.contains("MOVLW 0x3C ; CCP1CON: PWM mode, duty low bits 11"), "{asm}");
    // duty_u8 literal uses the runtime mapping: 255 is fully on
    // (CCPR1L = period), 0 is off, 128 is CCPR1L 125.
    assert!(duty("duty_u8(255)").contains("MOVLW 250 ; CCPR1L duty 1000"));
    assert!(duty("duty_u8(0)").contains("MOVLW 0 ; CCPR1L duty 0"));
    assert!(duty("duty_u8(128)").contains("MOVLW 125 ; CCPR1L duty 500"));
    // No scaling subroutine for literal-only duties.
    assert!(!duty("duty_u8(128)").contains("__pwm_scale_u8"));
    // Initial duty in the constructor, both spellings.
    ok("from machine import PWM, Pin\nm = PWM(Pin(\"RC2\"), freq=1000, duty_u16=32768)\n");
    ok("from machine import PWM, Pin\nm = PWM(Pin(\"RC2\"), freq=1000, duty_u8=128)\n");
    // Variable duty_u16 scales like duty_u8 (u8 fraction).
    let asm = ok(concat!(
        "from machine import PWM, Pin\nmotor = PWM(Pin(\"RC2\"), freq=1000)\n",
        "x = 200\nmotor.duty_u16(x)\n"
    ))
    .asm;
    assert!(asm.contains("CALL __pwm_scale_u8"), "{asm}");
    // deinit stops the channel; a later duty restarts it.
    let asm = ok(concat!(
        "from machine import PWM, Pin\nmotor = PWM(Pin(\"RC2\"), freq=1000)\n",
        "motor.duty_u8(128)\nmotor.deinit()\nmotor.duty_u8(64)\n"
    ))
    .asm;
    assert!(asm.contains("CLRF CCP1CON ; CCP1 off (deinit)"), "{asm}");
    assert!(asm.contains("BSF TRISC,2 ; RC2 input (deinit)"), "{asm}");
    // freq() reads back when it fits in u8; above that it explains.
    ok("from machine import PWM, Pin\nm = PWM(Pin(\"RC2\"), freq=250)\nx = m.freq()\n");
    let e = err("from machine import PWM, Pin\nm = PWM(Pin(\"RC2\"), freq=1000)\nx = m.freq()\n");
    assert!(e.contains("1000 Hz") && e.contains("u8"), "{e}");
}

#[test]
fn pwm_two_channels_share_timer2() {
    // RC2 (CCP1) + RC1 (CCP2) at the same freq: one setup, both
    // channels configured, independent duties.
    let compiled = ok(concat!(
        "from machine import PWM, Pin\n",
        "motor = PWM(Pin(\"RC2\"), freq=1000)\n",
        "led = PWM(Pin(\"RC1\"), freq=1000)\n",
        "motor.duty_u8(200)\nled.duty_u16(1000)\n"
    ));
    assert_eq!(compiled.asm.matches("MOVWF PR2").count(), 1, "{}", compiled.asm);
    assert!(compiled.asm.contains("CLRF CCPR1L"), "{}", compiled.asm);
    assert!(compiled.asm.contains("CLRF CCPR2L"), "{}", compiled.asm);
    assert!(compiled.asm.contains("MOVWF CCP2CON"), "{}", compiled.asm);
    assert!(compiled.asm.contains("BCF TRISC,1 ; RC1 output (CCP2 PWM)"), "{}", compiled.asm);
    // Different frequencies cannot share Timer2.
    let e = err(concat!(
        "from machine import PWM, Pin\n",
        "a = PWM(Pin(\"RC2\"), freq=1000)\nb = PWM(Pin(\"RC1\"), freq=2000)\n"
    ));
    assert!(e.contains("share Timer2") && e.contains("1000") && e.contains("2000"), "{e}");
}

#[test]
fn pwm_errors_are_clear() {
    // Servo 50 Hz is below Timer2's floor, and says so.
    let e = err("from machine import PWM, Pin\nm = PWM(Pin(\"RC2\"), freq=50)\n");
    assert!(e.contains("line 2") && e.contains("244..=250000"), "{e}");
    assert!(e.contains("servo"), "{e}");
    assert!(err("from machine import PWM, Pin\nm = PWM(Pin(\"RC2\"), freq=1000000)\n")
        .contains("out of range"));
    assert!(err("from machine import PWM, Pin\nm = PWM(Pin(\"RC2\"))\n")
        .contains("needs a frequency"));
    assert!(err("from machine import PWM, Pin\nx = 10\nm = PWM(Pin(\"RC2\"), freq=x)\n")
        .contains("literal integer"));
    // Only RC2/RC1 have CCP channels.
    let e = err("from machine import PWM, Pin\nm = PWM(Pin(\"RB0\"), freq=1000)\n");
    assert!(e.contains("no PWM channel") && e.contains("RC2") && e.contains("RC1"), "{e}");
    assert!(err("from machine import PWM, Pin\nm = PWM(Pin(\"RC2\", Pin.IN), freq=1000)\n")
        .contains("output"));
    // Missing import, unknown kwargs, legacy duty=, double duty.
    assert!(err("m = PWM(Pin(\"RC2\"), freq=1000)\n").contains("from machine import PWM"));
    assert!(err("from machine import PWM, Pin\nm = PWM(Pin(\"RC2\"), freq=1000, duty=512)\n")
        .contains("duty_u16="));
    assert!(err("from machine import PWM, Pin\nm = PWM(Pin(\"RC2\"), freq=1000, speed=1)\n")
        .contains("unknown PWM argument"));
    assert!(err("from machine import PWM, Pin\nm = PWM(Pin(\"RC2\"), freq=1000, duty_u8=1, duty_u16=2)\n")
        .contains("given twice"));
    // Duty ranges.
    assert!(err("from machine import PWM, Pin\nm = PWM(Pin(\"RC2\"), freq=1000)\nm.duty_u16(65536)\n")
        .contains("0..=65535"));
    assert!(err("from machine import PWM, Pin\nm = PWM(Pin(\"RC2\"), freq=1000)\nm.duty_u8(256)\n")
        .contains("0..=255"));
    assert!(err("from machine import PWM, Pin\nm = PWM(Pin(\"RC2\"), freq=1000)\nm.duty_u8(-1)\n")
        .contains("0..=255"));
    // Conflicts: digital Pin on RC2 both ways, second PWM on the
    // same channel, name reuse, PWM as a value.
    let e = err(concat!(
        "from machine import PWM, Pin\n",
        "led = Pin(\"RC2\", Pin.OUT)\nmotor = PWM(Pin(\"RC2\"), freq=1000)\n"
    ));
    assert!(e.contains("already used as a digital Pin"), "{e}");
    let e = err(concat!(
        "from machine import PWM, Pin\n",
        "motor = PWM(Pin(\"RC2\"), freq=1000)\nled = Pin(\"RC2\", Pin.OUT)\n"
    ));
    assert!(e.contains("already a PWM output"), "{e}");
    assert!(err(concat!(
        "from machine import PWM, Pin\n",
        "a = PWM(Pin(\"RC2\"), freq=1000)\nb = PWM(Pin(\"RC2\"), freq=1000)\n"
    ))
    .contains("already has a PWM"));
    assert!(err("from machine import PWM, Pin\nm = PWM(Pin(\"RC2\"), freq=1000)\nx = m + 1\n")
        .contains("duty_u8"));
    assert!(err("from machine import PWM, Pin\nm = PWM(Pin(\"RC2\"), freq=1000)\nm = 5\n")
        .contains("is a PWM"));
    assert!(err("PWM = 5\n").contains("built-in"));
    // Unknown method lists the supported ones; duty as value and
    // freq(x) as setter are clear errors. Kwargs elsewhere too.
    let e = err("from machine import PWM, Pin\nm = PWM(Pin(\"RC2\"), freq=1000)\nm.blink()\n");
    assert!(e.contains("unknown PWM method") && e.contains(".duty_u8(x)"), "{e}");
    assert!(err("from machine import PWM, Pin\nm = PWM(Pin(\"RC2\"), freq=1000)\nx = m.duty_u8(1)\n")
        .contains("statement, not a value"));
    assert!(err("from machine import PWM, Pin\nm = PWM(Pin(\"RC2\"), freq=1000)\nm.freq(2000)\n")
        .contains("fixed at construction"));
    assert!(err(&format!("{HEADER}led = Pin(\"RB0\", Pin.OUT, pull=1)\n"))
        .contains("keyword"));
}

#[test]
fn range_256_ramps_the_whole_u8() {
    // range(256) and range(a, 256) exit on the counter wrap;
    // continue still increments first. Other 256s stay errors.
    let compiled = ok(concat!(
        "from machine import Pin\nled = Pin(\"RB0\", Pin.OUT)\n",
        "for i in range(256):\n    if i == 3:\n        continue\n    led.toggle()\n"
    ));
    assert!(compiled.asm.contains("range(256) wrapped: done"), "{}", compiled.asm);
    ok("for i in range(250, 256):\n    pass\n");
    ok("for i in range(256):\n    break\n");
    // Past 256 the loop variable becomes u16 (tests/u16.rs);
    // a bare 256 assignment is a u16 too.
    ok("x = 256\n");
    ok("for i in range(257):\n    pass\n");
}

#[test]
fn motor_example_word_count_is_stable() {
    // ADC potentiometer -> PWM duty example: 103 words.
    let compiled = ok(include_str!("../examples/motor.py"));
    assert_eq!(compiled.word_count(), 103);
    assert!(compiled.asm.contains("PCFG=1110"), "{}", compiled.asm);
    assert!(compiled.asm.contains("1000 Hz (requested 1000 Hz)"), "{}", compiled.asm);
    assert!(compiled.asm.contains("CALL __pwm_scale_u8"), "{}", compiled.asm);
}

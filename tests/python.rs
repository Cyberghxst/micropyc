//! Tests for the Python / MicroPython-style frontend: it must
//! compile to the same backend as the `$function[...]` language,
//! with clear line-numbered errors for everything outside the subset.

use pic_compiler::{compile, compile_pic, compile_python, detect_syntax, Syntax};

const HEADER: &str = "from machine import Pin\nimport time\n\n";

fn ok(source: &str) -> pic_compiler::Compiled {
    compile_python(source).unwrap_or_else(|err| panic!("should compile: {err}\n{source}"))
}

fn err(source: &str) -> String {
    compile_python(source).expect_err("should not compile")
}

#[test]
fn spec_example_compiles() {
    // The exact shape Jeff asked for.
    let source = format!(
        "{HEADER}led = Pin(\"RB0\", Pin.OUT)\nboton = Pin(\"RB1\", Pin.IN)\n\n\
         while True:\n    if boton.value():\n        led.on()\n    else:\n\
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
        ("funciones.py", include_str!("../examples/funciones.py")),
    ] {
        let compiled = compile_python(source)
            .unwrap_or_else(|e| panic!("{name} should compile: {e}"));
        assert!(compiled.word_count() > 0, "{name}");
    }
}

#[test]
fn blink_py_matches_blink_pic_words() {
    // Same program, both syntaxes, same machine code.
    let py = ok(include_str!("../examples/blink.py"));
    let pic = compile_pic(include_str!("../examples/blink.pic")).unwrap();
    assert_eq!(py.words, pic.words);
    assert_eq!(py.word_count(), 25);
}

#[test]
fn detection_picks_the_right_frontend() {
    assert_eq!(detect_syntax(include_str!("../examples/blink.py")), Syntax::Python);
    assert_eq!(detect_syntax(include_str!("../examples/blink.pic")), Syntax::Pic);
    // The IDE path: compile() with no filename.
    assert_eq!(compile(include_str!("../examples/blink.py")).unwrap().word_count(), 25);
    assert_eq!(compile(include_str!("../examples/blink.pic")).unwrap().word_count(), 25);
    // $ code in a .py file gets a helpful error, not a silent misparse.
    let e = err("$pinMode[RB0;output]\n");
    assert!(e.contains("line 1") && e.contains(".pic"), "{e}");
}

#[test]
fn imports_are_validated() {
    assert!(err("import os\n").contains("only"));
    assert!(err("from machine import ADC\n").contains("only provides Pin"));
    assert!(err("from time import ticks_ms\n").contains("only provides"));
    assert!(err("import time as t\n").contains("aliases"));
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
    let e = err(&format!("{HEADER}boton = Pin(\"RB1\", Pin.IN)\nboton.on()\n"));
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
    ok(&format!("{HEADER}led = Pin(\"RB0\", Pin.OUT)\notro = led\notro.off()\n"));
}

#[test]
fn sleep_forms_and_limits() {
    // sleep(0.5) == sleep_ms(500) == $delay[500]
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
    assert!(err("x = 300\n").contains("does not fit in u8"));
    assert!(err("x = 200 + 100\n").contains("does not fit in u8"));
    assert!(err("x = -1\n").contains("does not fit in u8"));
    assert!(err("x = y + 1\n").contains("undefined variable 'y'"));
    assert!(err("x = x + 1\n").contains("undefined variable 'x'"));
    assert!(err("x += 1\n").contains("undefined variable 'x'"));
    // Multiplication/division of variables: clear errors, no silent wrap.
    assert!(err("x = 3\ny = 4\nz = x * y\n").contains("no multiply instruction"));
    assert!(err("x = 10\ny = x // 2\n").contains("no divide instruction"));
    assert!(err("x = 10\ny = x % 3\n").contains("no divide instruction"));
    assert!(err("x = 3\ny = x * 100\n").contains("small constants"));
    // Floats/strings/None outside their one allowed place.
    assert!(err("x = 1.5\n").contains("only allowed in time.sleep"));
    assert!(err("x = \"hola\"\n").contains("only allowed as a pin name"));
    assert!(err("x = None\n").contains("bare 'return'"));
    assert!(err("x = [1, 2]\n").contains("lists are not supported"));
    assert!(err("print(1)\n").contains("no console"));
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
        "{HEADER}boton = Pin(\"RB1\", Pin.IN)\nled = Pin(\"RB0\", Pin.OUT)\n\
         while True:\n    if not boton.value():\n        led.off()\n"
    ));
    ok("x = 1\nif x: x = 2\n"); // inline suite
    assert!(err("x = 1\nif x and x == 1:\n    x = 2\n").contains("nest if"));
    assert!(err("x = 1\nif 0 < x < 5:\n    x = 2\n").contains("chained"));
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
    assert!(err("for i in [1, 2]:\n    pass\n").contains("lists are not supported"));
    assert!(err("cosas = 3\nfor i in cosas:\n    pass\n").contains("only support range"));
    assert!(err("for i in range(3):\n    for i in range(3):\n        pass\n")
        .contains("already used by the enclosing for"));
    assert!(err("while True:\n    break\n").contains("'break' is not supported"));
    assert!(err("while True:\n    continue\n").contains("'continue' is not supported"));
}

#[test]
fn functions_def_return_calls() {
    ok(&format!(
        "{HEADER}led = Pin(\"RB0\", Pin.OUT)\n\ndef parpadeo(veces):\n\
         \x20   for i in range(veces):\n        led.toggle()\n        time.sleep_ms(100)\n\n\
         parpadeo(3)\n"
    ));
    // Return value as an expression, nested calls, def after use.
    ok("x = doble(21)\n\ndef doble(n):\n    return n + n\n");
    ok("def suma(a, b):\n    return a + b\nx = suma(suma(1, 2), 3)\n");
    ok("def nada():\n    return\nnada()\n");
    ok("def nada():\n    pass\nx = nada()\n");
    // Globals are readable inside functions; pins too.
    ok(&format!(
        "{HEADER}led = Pin(\"RB0\", Pin.OUT)\nlimite = 3\n\ndef cuenta():\n\
         \x20   x = 0\n    while x < limite:\n        x += 1\n    led.on()\n\ncuenta()\n"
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
fn reserved_names_cannot_be_redefined() {
    assert!(err("Pin = 5\n").contains("built-in"));
    assert!(err("def print(x):\n    pass\n").contains("built-in"));
    assert!(err("__py_sleep_i = 0\n").contains("reserved"));
    assert!(err("class Led:\n    pass\n").contains("not supported"));
}

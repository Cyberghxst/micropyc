//! Tests for user-module imports/libraries and classes.
//! File-based tests build a tiny project in a temp directory and
//! compile it through `micropyc::compile_file`, like the CLI.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct Project {
    dir: PathBuf,
}

impl Project {
    fn new(files: &[(&str, &str)]) -> Project {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "micropyc-test-{}-{n}",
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

    fn compile(&self, main: &str) -> Result<micropyc::Compiled, String> {
        micropyc::compile_file(&self.dir.join(main))
    }

    fn ok(&self, main: &str) -> micropyc::Compiled {
        self.compile(main)
            .unwrap_or_else(|err| panic!("should compile: {err}"))
    }

    fn err(&self, main: &str) -> String {
        self.compile(main).expect_err("should not compile")
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn ok(source: &str) -> micropyc::Compiled {
    micropyc::compile(source)
        .unwrap_or_else(|err| panic!("should compile: {err}\n{source}"))
}

fn err(source: &str) -> String {
    micropyc::compile(source).expect_err("should not compile")
}

// -- imports ---------------------------------------------------------------

#[test]
fn import_local_module_function_const_and_var() {
    let project = Project::new(&[
        (
            "main.py",
            "import utilities\nfrom utilities import WAIT\n\
             x = utilities.double(WAIT)\ny = utilities.count\n\
             utilities.count = 3\n",
        ),
        (
            "utilities.py",
            "WAIT = 21\ncount = 7\n\ndef double(n):\n    return n + n\n",
        ),
    ]);
    let compiled = project.ok("main.py");
    assert!(compiled.asm.contains("__mod_utilities__double"));
    assert!(compiled.asm.contains("__mod_utilities__count"));
}

#[test]
fn import_aliases_and_from_import() {
    let project = Project::new(&[
        (
            "main.py",
            "import utilities as u\nfrom utilities import double as d\n\
             x = u.double(2)\ny = d(3)\n",
        ),
        ("utilities.py", "def double(n):\n    return n + n\n"),
    ]);
    project.ok("main.py");
}

#[test]
fn import_package_module_forms() {
    let project = Project::new(&[
        (
            "main.py",
            "import package.module\nfrom package import module as m\n\
             from package.module import double\n\
             x = package.module.double(1)\ny = m.double(2)\nz = double(3)\n",
        ),
        // No __init__.py: namespace package.
        ("package/module.py", "def double(n):\n    return n + n\n"),
    ]);
    project.ok("main.py");

    // With __init__.py defining a name, from package import name.
    let project = Project::new(&[
        ("main.py", "from package import VALUE\nx = VALUE\n"),
        ("package/__init__.py", "VALUE = 9\n"),
    ]);
    project.ok("main.py");
}

#[test]
fn import_star_and_ambiguity() {
    let project = Project::new(&[
        (
            "main.py",
            "from utilities import *\nx = double(4)\ny = WAIT\n",
        ),
        (
            "utilities.py",
            "WAIT = 5\ndef double(n):\n    return n + n\n",
        ),
    ]);
    project.ok("main.py");

    let project = Project::new(&[
        (
            "main.py",
            "from utilities import *\ndouble = 1\n",
        ),
        ("utilities.py", "def double(n):\n    return n + n\n"),
    ]);
    let e = project.err("main.py");
    assert!(e.contains("conflicts"), "{e}");
}

#[test]
fn import_cycle_is_a_clear_error() {
    let project = Project::new(&[
        ("main.py", "import a\nx = a.value\n"),
        ("a.py", "import b\nvalue = 1\n"),
        ("b.py", "import a\nvalue = 2\n"),
    ]);
    let e = project.err("main.py");
    assert!(e.contains("import cycle"), "{e}");
    assert!(e.contains("a -> b -> a"), "{e}");
}

#[test]
fn import_not_found_and_name_not_found() {
    let project = Project::new(&[("main.py", "import noexiste\n")]);
    let e = project.err("main.py");
    assert!(e.contains("module 'noexiste' not found"), "{e}");
    assert!(e.contains("main.py: line 1"), "{e}");

    let project = Project::new(&[
        ("main.py", "from utilities import ghost\n"),
        ("utilities.py", "def double(n):\n    return n + n\n"),
    ]);
    let e = project.err("main.py");
    assert!(e.contains("has no name 'ghost'"), "{e}");
    assert!(e.contains("double"), "{e}");
}

#[test]
fn unused_library_code_costs_no_flash() {
    let project = Project::new(&[
        ("main.py", "import utilities\nx = utilities.double(2)\n"),
        (
            "utilities.py",
            "def double(n):\n    return n + n\n\n\
             def never_used():\n    return 200\n",
        ),
    ]);
    let compiled = project.ok("main.py");
    assert!(!compiled.asm.contains("never_used"), "{}", compiled.asm);
}

#[test]
fn module_init_runs_and_module_pin_works() {
    let project = Project::new(&[
        ("main.py", "import notice\nnotice.blink()\n"),
        (
            "notice.py",
            "from machine import Pin\nimport time\n\
             led = Pin(\"RD0\", Pin.OUT)\nled.on()\n\n\
             def blink():\n    led.off()\n    time.sleep_ms(100)\n    led.on()\n",
        ),
    ]);
    let compiled = project.ok("main.py");
    // Init (PinMode + led.on) lands before main's call.
    let asm = &compiled.asm;
    assert!(asm.find("BSF PORTD,0").unwrap() < asm.find("CALL").unwrap());
}

#[test]
fn error_in_library_names_file_and_line() {
    let project = Project::new(&[
        ("main.py", "import utilities\nx = utilities.double(2)\n"),
        (
            "utilities.py",
            "def double(n):\n    return n + ghost\n",
        ),
    ]);
    let e = project.err("main.py");
    assert!(e.contains("utilities.py: line 2"), "{e}");
}

#[test]
fn builtin_library_leds_works_from_source() {
    // The IDE path: no files, lib/leds.py is embedded.
    let compiled = ok("import leds\nleds.blink(2)\n");
    assert!(compiled.asm.contains("__mod_leds__blink"));
    // Unused library functions are pruned here too.
    assert!(!compiled.asm.contains("toggle"), "{}", compiled.asm);
}

#[test]
fn class_defined_in_a_library() {
    let project = Project::new(&[
        (
            "main.py",
            "from things import Led\nfrom machine import Pin\n\
             red = Led(Pin(\"RB0\", Pin.OUT))\nred.toggle()\n",
        ),
        (
            "things.py",
            "class Led:\n    def __init__(self, pin):\n        self.pin = pin\n        self.state = 0\n\n    def toggle(self):\n        self.state = 1 - self.state\n        self.pin.value(self.state)\n",
        ),
    ]);
    project.ok("main.py");
}

// -- classes ---------------------------------------------------------------

const LED_CLASS: &str = "from machine import Pin\nimport time\n\n\
    class Led:\n    def __init__(self, pin):\n        self.pin = pin\n        self.state = 0\n        self.times = 0\n\n    def toggle(self):\n        if self.state:\n            self.pin.off()\n            self.state = 0\n        else:\n            self.pin.on()\n            self.state = 1\n        self.times += 1\n\n";

#[test]
fn class_with_pin_field_and_two_instances() {
    let compiled = ok(&format!(
        "{LED_CLASS}red = Led(Pin(\"RB0\", Pin.OUT))\n\
         green = Led(Pin(\"RB1\", Pin.OUT))\n\
         red.toggle()\ngreen.toggle()\nx = red.times\ny = green.state\n"
    ));
    // Independent field slots per instance.
    assert!(compiled.asm.contains("red__times"));
    assert!(compiled.asm.contains("green__times"));
    assert!(compiled.asm.contains("red__state"));
    assert!(compiled.asm.contains("green__state"));
}

#[test]
fn class_u8_fields_methods_and_return() {
    let compiled = ok(
        "class Counter:\n    def __init__(self, limit):\n        self.limit = limit\n        self.value = 0\n\n    def advance(self):\n        self.value += 1\n        if self.value >= self.limit:\n            self.value = 0\n            return 1\n        return 0\n\n\
         counter = Counter(3)\ncounter.value = 2\nx = counter.advance()\ny = counter.value\n",
    );
    assert!(compiled.asm.contains("counter__value"));
}

#[test]
fn class_method_calling_method_and_alias() {
    ok(&format!(
        "{LED_CLASS}red = Led(Pin(\"RB0\", Pin.OUT))\n\
         same = red\nsame.toggle()\n"
    ));
}

#[test]
fn classes_example_compiles() {
    let compiled = ok(include_str!("../examples/classes.py"));
    assert_eq!(compiled.word_count(), 132);
}

#[test]
fn class_errors_are_clear() {
    // Unknown base class and nested classes (inheritance
    // itself is covered in tests/inheritance.rs).
    assert!(err("class Led(Other):\n    pass\n").contains("unknown base"));
    let e = err("class A:\n    class B:\n        pass\n");
    assert!(e.contains("nested"), "{e}");
    // Class attributes.
    let e = err("class A:\n    x = 1\n");
    assert!(e.contains("class attributes"), "{e}");
    // Unknown method / field.
    let e = err(&format!(
        "{LED_CLASS}red = Led(Pin(\"RB0\", Pin.OUT))\nred.shine()\n"
    ));
    assert!(e.contains("no method 'shine'"), "{e}");
    let e = err(&format!(
        "{LED_CLASS}red = Led(Pin(\"RB0\", Pin.OUT))\nx = red.color\n"
    ));
    assert!(e.contains("no field 'color'"), "{e}");
    // Objects as parameters / values.
    let e = err(&format!(
        "{LED_CLASS}def usar(obj):\n    return obj\n\n\
         red = Led(Pin(\"RB0\", Pin.OUT))\nx = usar(red)\n"
    ));
    assert!(e.contains("cannot be used as a value"), "{e}");
    // Instance inside a function.
    let e = err(&format!(
        "{LED_CLASS}def crear():\n    other = Led(Pin(\"RB1\", Pin.OUT))\n"
    ));
    assert!(e.contains("top level"), "{e}");
    // Wrong __init__ argument count.
    let e = err(&format!("{LED_CLASS}red = Led()\n"));
    assert!(e.contains("expects 1 argument"), "{e}");
}

#[test]
fn many_instances_exhaust_ram_with_clear_error() {
    // 20 instances x 4 u8 fields = 80 slots, over the 64-byte
    // bank-0 variable space.
    let mut source = String::from(
        "class Caja:\n    def __init__(self):\n        self.a = 0\n        self.b = 0\n        self.c = 0\n        self.d = 0\n\n",
    );
    for i in 0..20 {
        source.push_str(&format!("caja{i} = Caja()\n"));
    }
    let e = err(&source);
    assert!(
        e.contains("RAM") || e.contains("variables"),
        "{e}"
    );
}

#[test]
fn class_field_order_is_deterministic() {
    // Regression: fields were discovered by iterating a HashMap
    // of methods, so field RAM addresses (and the .hex) changed
    // between runs. Methods are now scanned in source order.
    let source = "\
from machine import Pin

class Led:
    def __init__(self, pin):
        self.pin = pin
        self.state = 0
    def toggle(self):
        self.state = 1 - self.state
        self.pin.value(self.state)
    def turn_off(self):
        self.state = 0
        self.pin.off()

class Counter:
    def __init__(self, limit):
        self.limit = limit
        self.count = 0
    def advance(self):
        self.count += 1
        if self.count >= self.limit:
            self.count = 0

red = Led(Pin(\"RB0\", Pin.OUT))
green = Led(Pin(\"RB1\", Pin.OUT))
counter = Counter(10)
while True:
    red.toggle()
    green.toggle()
    counter.advance()
";
    let first = ok(source);
    for _ in 0..20 {
        let again = ok(source);
        assert_eq!(again.asm, first.asm);
        assert_eq!(again.hex, first.hex);
    }
}

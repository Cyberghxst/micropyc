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
            "import utilidades\nfrom utilidades import ESPERA\n\
             x = utilidades.doble(ESPERA)\ny = utilidades.cuenta\n\
             utilidades.cuenta = 3\n",
        ),
        (
            "utilidades.py",
            "ESPERA = 21\ncuenta = 7\n\ndef doble(n):\n    return n + n\n",
        ),
    ]);
    let compiled = project.ok("main.py");
    assert!(compiled.asm.contains("__mod_utilidades__doble"));
    assert!(compiled.asm.contains("__mod_utilidades__cuenta"));
}

#[test]
fn import_aliases_and_from_import() {
    let project = Project::new(&[
        (
            "main.py",
            "import utilidades as u\nfrom utilidades import doble as d\n\
             x = u.doble(2)\ny = d(3)\n",
        ),
        ("utilidades.py", "def doble(n):\n    return n + n\n"),
    ]);
    project.ok("main.py");
}

#[test]
fn import_package_module_forms() {
    let project = Project::new(&[
        (
            "main.py",
            "import paquete.modulo\nfrom paquete import modulo as m\n\
             from paquete.modulo import doble\n\
             x = paquete.modulo.doble(1)\ny = m.doble(2)\nz = doble(3)\n",
        ),
        // No __init__.py: namespace package.
        ("paquete/modulo.py", "def doble(n):\n    return n + n\n"),
    ]);
    project.ok("main.py");

    // With __init__.py defining a name, from paquete import nombre.
    let project = Project::new(&[
        ("main.py", "from paquete import VALOR\nx = VALOR\n"),
        ("paquete/__init__.py", "VALOR = 9\n"),
    ]);
    project.ok("main.py");
}

#[test]
fn import_star_and_ambiguity() {
    let project = Project::new(&[
        (
            "main.py",
            "from utilidades import *\nx = doble(4)\ny = ESPERA\n",
        ),
        (
            "utilidades.py",
            "ESPERA = 5\ndef doble(n):\n    return n + n\n",
        ),
    ]);
    project.ok("main.py");

    let project = Project::new(&[
        (
            "main.py",
            "from utilidades import *\ndoble = 1\n",
        ),
        ("utilidades.py", "def doble(n):\n    return n + n\n"),
    ]);
    let e = project.err("main.py");
    assert!(e.contains("conflicts"), "{e}");
}

#[test]
fn import_cycle_is_a_clear_error() {
    let project = Project::new(&[
        ("main.py", "import a\nx = a.valor\n"),
        ("a.py", "import b\nvalor = 1\n"),
        ("b.py", "import a\nvalor = 2\n"),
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
        ("main.py", "from utilidades import fantasma\n"),
        ("utilidades.py", "def doble(n):\n    return n + n\n"),
    ]);
    let e = project.err("main.py");
    assert!(e.contains("has no name 'fantasma'"), "{e}");
    assert!(e.contains("doble"), "{e}");
}

#[test]
fn unused_library_code_costs_no_flash() {
    let project = Project::new(&[
        ("main.py", "import utilidades\nx = utilidades.doble(2)\n"),
        (
            "utilidades.py",
            "def doble(n):\n    return n + n\n\n\
             def nunca():\n    return 200\n",
        ),
    ]);
    let compiled = project.ok("main.py");
    assert!(!compiled.asm.contains("nunca"), "{}", compiled.asm);
}

#[test]
fn module_init_runs_and_module_pin_works() {
    let project = Project::new(&[
        ("main.py", "import aviso\naviso.parpadear()\n"),
        (
            "aviso.py",
            "from machine import Pin\nimport time\n\
             led = Pin(\"RD0\", Pin.OUT)\nled.on()\n\n\
             def parpadear():\n    led.off()\n    time.sleep_ms(100)\n    led.on()\n",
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
        ("main.py", "import utilidades\nx = utilidades.doble(2)\n"),
        (
            "utilidades.py",
            "def doble(n):\n    return n + fantasma\n",
        ),
    ]);
    let e = project.err("main.py");
    assert!(e.contains("utilidades.py: line 2"), "{e}");
}

#[test]
fn builtin_library_leds_works_from_source() {
    // The IDE path: no files, lib/leds.py is embedded.
    let compiled = ok("import leds\nleds.parpadear(2)\n");
    assert!(compiled.asm.contains("__mod_leds__parpadear"));
    // Unused library functions are pruned here too.
    assert!(!compiled.asm.contains("alternar"), "{}", compiled.asm);
}

#[test]
fn class_defined_in_a_library() {
    let project = Project::new(&[
        (
            "main.py",
            "from cosas import Led\nfrom machine import Pin\n\
             rojo = Led(Pin(\"RB0\", Pin.OUT))\nrojo.alternar()\n",
        ),
        (
            "cosas.py",
            "class Led:\n    def __init__(self, pin):\n        self.pin = pin\n        self.estado = 0\n\n    def alternar(self):\n        self.estado = 1 - self.estado\n        self.pin.value(self.estado)\n",
        ),
    ]);
    project.ok("main.py");
}

// -- classes ---------------------------------------------------------------

const LED_CLASS: &str = "from machine import Pin\nimport time\n\n\
    class Led:\n    def __init__(self, pin):\n        self.pin = pin\n        self.estado = 0\n        self.veces = 0\n\n    def alternar(self):\n        if self.estado:\n            self.pin.off()\n            self.estado = 0\n        else:\n            self.pin.on()\n            self.estado = 1\n        self.veces += 1\n\n";

#[test]
fn class_with_pin_field_and_two_instances() {
    let compiled = ok(&format!(
        "{LED_CLASS}rojo = Led(Pin(\"RB0\", Pin.OUT))\n\
         verde = Led(Pin(\"RB1\", Pin.OUT))\n\
         rojo.alternar()\nverde.alternar()\nx = rojo.veces\ny = verde.estado\n"
    ));
    // Independent field slots per instance.
    assert!(compiled.asm.contains("rojo__veces"));
    assert!(compiled.asm.contains("verde__veces"));
    assert!(compiled.asm.contains("rojo__estado"));
    assert!(compiled.asm.contains("verde__estado"));
}

#[test]
fn class_u8_fields_methods_and_return() {
    let compiled = ok(
        "class Contador:\n    def __init__(self, limite):\n        self.limite = limite\n        self.valor = 0\n\n    def avanzar(self):\n        self.valor += 1\n        if self.valor >= self.limite:\n            self.valor = 0\n            return 1\n        return 0\n\n\
         cuenta = Contador(3)\ncuenta.valor = 2\nx = cuenta.avanzar()\ny = cuenta.valor\n",
    );
    assert!(compiled.asm.contains("cuenta__valor"));
}

#[test]
fn class_method_calling_method_and_alias() {
    ok(&format!(
        "{LED_CLASS}rojo = Led(Pin(\"RB0\", Pin.OUT))\n\
         mismo = rojo\nmismo.alternar()\n"
    ));
}

#[test]
fn clases_example_compiles() {
    let compiled = ok(include_str!("../examples/clases.py"));
    assert_eq!(compiled.word_count(), 132);
}

#[test]
fn class_errors_are_clear() {
    // Inheritance and nested classes.
    assert!(err("class Led(Otro):\n    pass\n").contains("inheritance"));
    let e = err("class A:\n    class B:\n        pass\n");
    assert!(e.contains("nested"), "{e}");
    // Class attributes.
    let e = err("class A:\n    x = 1\n");
    assert!(e.contains("class attributes"), "{e}");
    // Unknown method / field.
    let e = err(&format!(
        "{LED_CLASS}rojo = Led(Pin(\"RB0\", Pin.OUT))\nrojo.brillar()\n"
    ));
    assert!(e.contains("no method 'brillar'"), "{e}");
    let e = err(&format!(
        "{LED_CLASS}rojo = Led(Pin(\"RB0\", Pin.OUT))\nx = rojo.color\n"
    ));
    assert!(e.contains("no field 'color'"), "{e}");
    // Objects as parameters / values.
    let e = err(&format!(
        "{LED_CLASS}def usar(obj):\n    return obj\n\n\
         rojo = Led(Pin(\"RB0\", Pin.OUT))\nx = usar(rojo)\n"
    ));
    assert!(e.contains("cannot be used as a value"), "{e}");
    // Instance inside a function.
    let e = err(&format!(
        "{LED_CLASS}def crear():\n    otro = Led(Pin(\"RB1\", Pin.OUT))\n"
    ));
    assert!(e.contains("top level"), "{e}");
    // Wrong __init__ argument count.
    let e = err(&format!("{LED_CLASS}rojo = Led()\n"));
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
        self.estado = 0
    def alternar(self):
        self.estado = 1 - self.estado
        self.pin.value(self.estado)
    def apagar(self):
        self.estado = 0
        self.pin.off()

class Contador:
    def __init__(self, limite):
        self.limite = limite
        self.cuenta = 0
    def avanzar(self):
        self.cuenta += 1
        if self.cuenta >= self.limite:
            self.cuenta = 0

rojo = Led(Pin(\"RB0\", Pin.OUT))
verde = Led(Pin(\"RB1\", Pin.OUT))
contador = Contador(10)
while True:
    rojo.alternar()
    verde.alternar()
    contador.avanzar()
";
    let first = ok(source);
    for _ in 0..20 {
        let again = ok(source);
        assert_eq!(again.asm, first.asm);
        assert_eq!(again.hex, first.hex);
    }
}

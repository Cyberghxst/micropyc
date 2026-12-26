//! Tests for single inheritance: flattened fields/methods,
//! overrides, `super()`, static dispatch per instance and
//! compile-time `isinstance`.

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
            "micropyc-inheritance-test-{}-{n}",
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

    fn ok(&self, main: &str) -> micropyc::Compiled {
        micropyc::compile_file(&self.dir.join(main))
            .unwrap_or_else(|err| panic!("should compile: {err}"))
    }

    fn err(&self, main: &str) -> String {
        micropyc::compile_file(&self.dir.join(main))
            .expect_err("should not compile")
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

const DEVICE: &str = "from machine import Pin\nimport time\n\n\
    class Device:\n    def __init__(self, pin):\n        self.pin = pin\n        self.state = 0\n        self.changes = 0\n\n    def turn_on(self):\n        self.pin.on()\n        self.state = 1\n\n    def turn_off(self):\n        self.pin.off()\n        self.state = 0\n\n    def toggle(self):\n        if self.state:\n            self.turn_off()\n        else:\n            self.turn_on()\n        self.changes += 1\n\n    def alarm(self):\n        self.turn_on()\n        time.sleep_ms(100)\n        self.turn_off()\n\n    def announce(self):\n        self.alarm()\n\n";

#[test]
fn subclass_inherits_fields_methods_and_adds_its_own() {
    let compiled = ok(&format!(
        "{DEVICE}class Led(Device):\n    def __init__(self, output, brightness):\n        super().__init__(output)\n        self.brightness = brightness\n\n\
         red = Led(Pin(\"RB0\", Pin.OUT), 3)\ngreen = Led(Pin(\"RB1\", Pin.OUT), 5)\n\
         red.toggle()\ngreen.toggle()\nx = red.state + green.changes + red.brightness\n"
    ));
    // Parent and child fields, independent per instance.
    for slot in [
        "red__state",
        "red__changes",
        "red__brightness",
        "green__state",
        "green__changes",
        "green__brightness",
    ] {
        assert!(compiled.asm.contains(slot), "missing {slot}");
    }
    // Inherited toggle is generated for each instance.
    assert!(compiled.asm.contains("__cls_Device__toggle__red"));
    assert!(compiled.asm.contains("__cls_Device__toggle__green"));
}

#[test]
fn subclass_without_init_inherits_the_constructor() {
    ok(&format!(
        "{DEVICE}class Buzzer(Device):\n    pass\n\n\
         buzzer = Buzzer(Pin(\"RB1\", Pin.OUT))\nbuzzer.toggle()\n"
    ));
    // Wrong argument count still names the subclass.
    let e = err(&format!(
        "{DEVICE}class Buzzer(Device):\n    pass\n\nbuzzer = Buzzer()\n"
    ));
    assert!(e.contains("Buzzer __init__ expects 1"), "{e}");
}

#[test]
fn override_wins_and_base_method_dispatches_to_it() {
    let compiled = ok(&format!(
        "{DEVICE}class Led(Device):\n    def alarm(self):\n        self.toggle()\n        time.sleep_ms(50)\n        self.toggle()\n\n\
         red = Led(Pin(\"RB0\", Pin.OUT))\nred.announce()\nred.alarm()\n"
    ));
    // announce (base) calls the Led override for this instance;
    // the base alarm is never generated for red.
    assert!(compiled.asm.contains("__cls_Device__announce__red"));
    assert!(compiled.asm.contains("__cls_Led__alarm__red"));
    assert!(!compiled.asm.contains("__cls_Device__alarm__red"));
}

#[test]
fn super_method_calls_the_base_version() {
    let compiled = ok(&format!(
        "{DEVICE}class Buzzer(Device):\n    def toggle(self):\n        super().toggle()\n        self.changes += 10\n\n\
         buzzer = Buzzer(Pin(\"RB1\", Pin.OUT))\nbuzzer.toggle()\n"
    ));
    // Both versions exist for the instance: the override the
    // outside call reaches, and the base one super() reaches.
    assert!(compiled.asm.contains("__cls_Buzzer__toggle__buzzer"));
    assert!(compiled.asm.contains("__cls_Device__toggle__buzzer"));
}

#[test]
fn grandchild_chain_and_super_at_each_level() {
    let compiled = ok(
        "class A:\n    def __init__(self):\n        self.value = 1\n\n    def describe(self):\n        return self.value\n\n\
         class B(A):\n    def __init__(self):\n        super().__init__()\n        self.extra = 2\n\n    def describe(self):\n        return super().describe() + self.extra\n\n\
         class C(B):\n    def describe(self):\n        return super().describe() + 4\n\n\
         item = C()\nx = item.describe()\ny = item.value + item.extra\n",
    );
    assert!(compiled.asm.contains("__cls_A__describe__item"));
    assert!(compiled.asm.contains("__cls_B__describe__item"));
    assert!(compiled.asm.contains("__cls_C__describe__item"));
}

#[test]
fn base_defined_after_subclass_still_resolves() {
    ok(
        "class Led(Device):\n    pass\n\n\
         class Device:\n    def __init__(self):\n        self.state = 0\n\n\
         led = Led()\nled.state = 1\n",
    );
}

#[test]
fn hardware_field_created_in_base_init() {
    let compiled = ok(
        "from machine import Pin\n\n\
         class Device:\n    def __init__(self):\n        self.pin = Pin(\"RB0\", Pin.OUT)\n        self.state = 0\n\n    def toggle(self):\n        self.state = 1 - self.state\n        self.pin.value(self.state)\n\n\
         class Led(Device):\n    def __init__(self, brightness):\n        super().__init__()\n        self.brightness = brightness\n\n\
         red = Led(3)\nred.toggle()\n",
    );
    assert!(compiled.asm.contains("red__brightness"));
    assert!(compiled.asm.contains("PORTB,0"));
}

#[test]
fn super_init_with_a_direct_hardware_argument() {
    ok(&format!(
        "{DEVICE}class Led(Device):\n    def __init__(self):\n        super().__init__(Pin(\"RB0\", Pin.OUT))\n\n\
         red = Led()\nred.toggle()\n"
    ));
}

#[test]
fn string_and_u16_fields_through_super() {
    let compiled = ok(
        "class Tag:\n    def __init__(self, name, total):\n        self.name = name\n        self.total = total\n\n\
         class Card(Tag):\n    def __init__(self, title, amount):\n        super().__init__(title, amount)\n        self.level = 1\n\n\
         card = Card(\"red\", 1000)\nx = card.total\ny = len(card.name)\nz = card.name[0]\n",
    );
    assert!(compiled.asm.contains("card__total"));
    assert!(compiled.asm.contains("card__name"));
}

#[test]
fn inherited_list_field_indexed_from_subclass() {
    ok(
        "class Buffer:\n    def __init__(self):\n        self.data = [0, 0, 0]\n\n\
         class Sensor(Buffer):\n    def store(self, value):\n        self.data[1] = value\n        return self.data[1]\n\n\
         sensor = Sensor()\nx = sensor.store(7)\ny = sensor.data[1]\n",
    );
}

#[test]
fn isinstance_folds_at_compile_time() {
    let compiled = ok(&format!(
        "{DEVICE}class Led(Device):\n    pass\n\nclass Buzzer(Device):\n    pass\n\n\
         red = Led(Pin(\"RB0\", Pin.OUT))\n\
         a = isinstance(red, Led)\nb = isinstance(red, Device)\n\
         c = isinstance(red, Buzzer)\nd = isinstance(red, (Buzzer, Device))\n\
         e = isinstance(red, (Buzzer,))\n"
    ));
    // a/b/d are 1, c/e are 0: the assignments load literals.
    assert!(compiled.asm.contains("MOVLW 1"));
    assert!(compiled.asm.contains("MOVLW 0"));
    // Inside a method, self works too.
    ok(&format!(
        "{DEVICE}class Led(Device):\n    def is_device(self):\n        return isinstance(self, Device)\n\n\
         red = Led(Pin(\"RB0\", Pin.OUT))\nx = red.is_device()\n"
    ));
    let e = err(&format!(
        "{DEVICE}red = Device(Pin(\"RB0\", Pin.OUT))\nx = isinstance(red, Ghost)\n"
    ));
    assert!(e.contains("unknown class 'Ghost'"), "{e}");
    assert!(e.contains("Device"), "{e}");
    let e = err("x = 1\ny = isinstance(x, Device)\n");
    assert!(e.contains("static instance"), "{e}");
}

#[test]
fn inheritance_from_a_library() {
    // Base imported by name, subclass in main.
    let project = Project::new(&[
        (
            "main.py",
            "from things import Device\nfrom machine import Pin\n\n\
             class Led(Device):\n    def alarm(self):\n        self.toggle()\n\n\
             red = Led(Pin(\"RB0\", Pin.OUT))\nred.announce()\n",
        ),
        (
            "things.py",
            "class Device:\n    def __init__(self, pin):\n        self.pin = pin\n        self.state = 0\n\n    def toggle(self):\n        self.state = 1 - self.state\n        self.pin.value(self.state)\n\n    def alarm(self):\n        self.pin.on()\n\n    def announce(self):\n        self.alarm()\n",
        ),
    ]);
    project.ok("main.py");

    // Base through the module, and through an alias.
    let project = Project::new(&[
        (
            "main.py",
            "import things\nfrom things import Device as Base\nfrom machine import Pin\n\n\
             class Led(things.Device):\n    pass\n\n\
             class Buzzer(Base):\n    pass\n\n\
             red = Led(Pin(\"RB0\", Pin.OUT))\nbuzzer = Buzzer(Pin(\"RB1\", Pin.OUT))\n\
             red.toggle()\nbuzzer.toggle()\n",
        ),
        (
            "things.py",
            "class Device:\n    def __init__(self, pin):\n        self.pin = pin\n        self.state = 0\n\n    def toggle(self):\n        self.state = 1 - self.state\n        self.pin.value(self.state)\n",
        ),
    ]);
    project.ok("main.py");

    // Subclass inside a library inheriting from another library.
    let project = Project::new(&[
        (
            "main.py",
            "from leds import Led\nfrom machine import Pin\n\
             red = Led(Pin(\"RB0\", Pin.OUT))\nred.announce()\n",
        ),
        (
            "devices.py",
            "class Device:\n    def __init__(self, pin):\n        self.pin = pin\n        self.state = 0\n\n    def toggle(self):\n        self.state = 1 - self.state\n        self.pin.value(self.state)\n\n    def alarm(self):\n        self.pin.on()\n\n    def announce(self):\n        self.alarm()\n",
        ),
        (
            "leds.py",
            "from devices import Device\n\nclass Led(Device):\n    def alarm(self):\n        self.toggle()\n",
        ),
    ]);
    project.ok("main.py");

    // Unknown base in a file names the file and line.
    let project = Project::new(&[(
        "main.py",
        "class Device:\n    pass\n\nclass Led(Ghost):\n    pass\n",
    )]);
    let e = project.err("main.py");
    assert!(e.contains("unknown base class 'Ghost'"), "{e}");
    assert!(e.contains("main.py: line 4"), "{e}");
}

#[test]
fn inheritance_errors_are_clear() {
    // Multiple inheritance.
    let e = err("class A:\n    pass\n\nclass B:\n    pass\n\nclass C(A, B):\n    pass\n");
    assert!(e.contains("multiple inheritance"), "{e}");
    // Unknown base, with the classes that exist.
    let e = err("class Device:\n    pass\n\nclass Led(Ghost):\n    pass\n");
    assert!(e.contains("unknown base class 'Ghost'"), "{e}");
    assert!(e.contains("Device"), "{e}");
    // Cycle, including self-inheritance.
    let e = err("class A(B):\n    pass\n\nclass B(A):\n    pass\n");
    assert!(e.contains("inheritance cycle"), "{e}");
    assert!(e.contains("A -> B -> A") || e.contains("B -> A -> B"), "{e}");
    let e = err("class A(A):\n    pass\n");
    assert!(e.contains("inheritance cycle"), "{e}");
    // Built-in bases, plain, aliased and through machine.
    let e = err("from machine import Pin\n\nclass Led(Pin):\n    pass\n");
    assert!(e.contains("cannot inherit from the built-in Pin"), "{e}");
    let e = err("from machine import Pin as P\n\nclass Led(P):\n    pass\n");
    assert!(e.contains("cannot inherit from the built-in Pin"), "{e}");
    let e = err("import machine\n\nclass Led(machine.Pin):\n    pass\n");
    assert!(e.contains("cannot inherit from the built-in Pin"), "{e}");
    // Nested classes and class attributes stay rejected.
    let e = err("class A:\n    pass\n\nclass B(A):\n    class C:\n        pass\n");
    assert!(e.contains("nested"), "{e}");
    let e = err("class A:\n    pass\n\nclass B(A):\n    x = 1\n");
    assert!(e.contains("class attributes"), "{e}");
    // super() with no base, and outside a method.
    let e = err("class A:\n    def go(self):\n        super().go()\n\nitem = A()\nitem.go()\n");
    assert!(e.contains("no base class"), "{e}");
    let e = err("class A:\n    pass\n\nclass B(A):\n    pass\n\nitem = B()\nsuper().go()\n");
    assert!(e.contains("only available inside a method"), "{e}");
    // Unknown method through super lists base methods.
    let e = err(
        "class A:\n    def go(self):\n        return 1\n\n\
         class B(A):\n    def go(self):\n        return super().missing()\n\n\
         item = B()\nx = item.go()\n",
    );
    assert!(e.contains("no method 'missing'"), "{e}");
    assert!(e.contains("go"), "{e}");
    // Overriding __init__ without super().__init__ leaves the
    // inherited hardware field uninitialized.
    let e = err(&format!(
        "{DEVICE}class Led(Device):\n    def __init__(self):\n        self.brightness = 1\n\n\
         red = Led()\nred.toggle()\n"
    ));
    assert!(e.contains("never initialized"), "{e}");
    assert!(e.contains("super().__init__"), "{e}");
    // Incompatible inherited field kind.
    let e = err(
        "class A:\n    def __init__(self):\n        self.data = [0, 0, 0]\n\n\
         class B(A):\n    def __init__(self):\n        self.data = 5\n\n\
         item = B()\n",
    );
    assert!(e.contains("incompatible"), "{e}");
}

#[test]
fn inheritance_example_compiles_and_is_deterministic() {
    let first = ok(include_str!("../examples/inheritance.py"));
    assert_eq!(first.word_count(), 150);
    for _ in 0..20 {
        let again = ok(include_str!("../examples/inheritance.py"));
        assert_eq!(again.asm, first.asm);
        assert_eq!(again.hex, first.hex);
    }
}

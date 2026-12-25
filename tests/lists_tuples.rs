//! Tests for fixed-size lists and tuples: literals, indexing
//! (literal, variable, negative), len(), for-in, unpacking,
//! alias/copy, function and class-field use, and clear errors
//! for everything the fixed allocation cannot do.

use micropyc::compile;

fn ok(source: &str) -> micropyc::Compiled {
    compile(source).unwrap_or_else(|err| panic!("should compile: {err}\n{source}"))
}

fn err(source: &str) -> String {
    compile(source).expect_err("should not compile")
}

#[test]
fn list_literal_and_literal_index() {
    let compiled = ok("datos = [1, 2, 3]\nx = datos[0] + datos[2]\n");
    // Elements are contiguous bank-0 bytes, initialised in order.
    assert!(compiled.asm.contains("MOVWF datos[0]"));
    assert!(compiled.asm.contains("MOVWF datos[2]"));
    assert!(compiled.hex.contains(":02400E00323E40")); // config word
}

#[test]
fn tuple_literals_and_negative_index() {
    ok("punto = (10, 20)\nuno = (5,)\n\
        x = punto[0] + punto[-1] + uno[-1]\n");
    // Bare tuple on the right of an assignment too.
    ok("punto = 10, 20\nx = punto[1]\n");
}

#[test]
fn elements_are_u8_expressions() {
    ok("from machine import ADC, Pin\n\
        sensor = ADC(Pin(\"RA0\"))\n\
        base = 3\n\
        datos = [base, base + 1, sensor.read()]\n\
        x = datos[2]\n");
}

#[test]
fn variable_index_uses_indirect_addressing() {
    let compiled = ok("datos = [1, 2, 3]\ni = 1\nx = datos[i]\n");
    assert!(compiled.asm.contains("MOVWF FSR"));
    assert!(compiled.asm.contains("BCF STATUS,IRP"));
    assert!(compiled.asm.contains("MOVF INDF,W"));
}

#[test]
fn index_assignment_and_augmented() {
    let compiled = ok("datos = [1, 2, 3]\ni = 1\n\
                       datos[i] = 9\ndatos[0] += 1\ndatos[1] -= 1\n");
    assert!(compiled.asm.contains("MOVWF INDF"));
    assert!(compiled.asm.contains("ADDWF INDF,F"));
    assert!(compiled.asm.contains("SUBWF INDF,F"));
}

#[test]
fn len_is_a_compile_time_constant() {
    let compiled = ok("datos = [1, 2, 3]\nn = len(datos)\n");
    assert!(compiled.asm.contains("MOVLW 3"));
    ok("for i in range(len([4, 5])):\n    pass\n");
    assert!(err("x = len(5)\n").contains("len() needs a list/tuple/string"));
}

#[test]
fn for_in_over_list_tuple_and_literal() {
    ok("datos = [1, 2, 3]\ntotal = 0\n\
        for v in datos:\n    total += v\n\
        for v in (4, 5, 6):\n    total += v\n\
        for v in [7, 8]:\n    total += v\n");
    // break/continue keep working inside a for-in.
    ok("datos = [1, 2, 3]\n\
        for v in datos:\n\
        \x20   if v == 2:\n        continue\n\
        \x20   if v == 3:\n        break\n");
    assert!(err("cosas = 3\nfor v in cosas:\n    pass\n")
        .contains("range(...), a list/tuple or"));
}

#[test]
fn for_in_nested_and_in_function() {
    ok("datos = [1, 2]\n\
        def suma():\n\
        \x20   total = 0\n\
        \x20   for v in datos:\n\
        \x20       for w in datos:\n\
        \x20           total += v + w\n\
        \x20   return total\n\
        x = suma()\n");
}

#[test]
fn tuples_are_immutable() {
    assert!(err("punto = (1, 2)\npunto[0] = 9\n").contains("immutable"));
    assert!(err("punto = (1, 2)\npunto[0] += 1\n").contains("immutable"));
    // Rebinding the whole tuple at the same size is fine.
    ok("punto = (1, 2)\npunto = (3, 4)\nx = punto[0]\n");
}

#[test]
fn unpacking_from_tuple_list_and_literals() {
    ok("punto = (10, 20)\na, b = punto\nx = a + b\n");
    ok("a, b = 1, 2\nx = a + b\n");
    ok("a, b = [1, 2]\na, b = b, a\nx = a\n"); // swap
    ok("(a, b) = (1, 2)\nx = a + b\n");
    assert!(err("a, b = (1, 2, 3)\n").contains("cannot unpack 3"));
    assert!(err("a, b = 5\n").contains("only a list/tuple"));
}

#[test]
fn alias_shares_and_copy_copies() {
    // otra = datos aliases the same RAM...
    let compiled = ok("datos = [1, 2, 3]\notra = datos\notra[0] = 9\n");
    assert!(compiled.asm.contains("MOVWF datos[0]"));
    // ...while assigning into an existing list copies elements.
    ok("datos = [1, 2, 3]\ncopia = [0, 0, 0]\ncopia = datos\nx = copia[1]\n");
    assert!(err("datos = [1, 2, 3]\ncorta = [0, 0]\ncorta = datos\n")
        .contains("fixed"));
}

#[test]
fn reassignment_keeps_the_fixed_size() {
    ok("datos = [1, 2]\ndatos = [3, 4]\nx = datos[0]\n");
    ok("datos = [1, 2]\ndatos = (3, 4)\nx = datos[0]\n"); // list -> tuple
    assert!(err("datos = [1, 2]\ndatos = [1, 2, 3]\n").contains("fixed"));
    assert!(err("datos = [1, 2]\ndatos = 5\n").contains("element(s)"));
    assert!(err("x = 5\nx = [1, 2]\n").contains("already a u8"));
}

#[test]
fn lists_in_functions_global_and_local() {
    ok("datos = [3, 1, 4]\n\
        def suma():\n\
        \x20   local = [10, 20]\n\
        \x20   total = local[0] + local[1]\n\
        \x20   for v in datos:\n\
        \x20       total += v\n\
        \x20   datos[0] += 1\n\
        \x20   return total\n\
        x = suma()\n");
}

#[test]
fn lists_cannot_be_parameters_or_returned() {
    assert!(err("datos = [1, 2]\n\
                 def f(d):\n    return d[0]\n\
                 x = f(datos)\n")
        .contains("cannot be passed"));
    assert!(err("def f():\n    return [1, 2]\n").contains("cannot be returned"));
    assert!(err("datos = [1, 2]\n\
                 def f():\n    return datos\n")
        .contains("cannot be returned"));
}

#[test]
fn list_field_of_a_class() {
    ok("class Historial:\n\
        \x20   def __init__(self):\n\
        \x20       self.valores = [0, 0, 0]\n\
        \x20       self.pos = 0\n\
        \x20   def guardar(self, v):\n\
        \x20       self.valores[self.pos] = v\n\
        \x20       self.pos += 1\n\
        \x20       if self.pos >= len(self.valores):\n\
        \x20           self.pos = 0\n\
        h = Historial()\n\
        h.guardar(7)\n\
        h.valores[1] = 8\n\
        x = h.valores[1] + len(h.valores)\n\
        for v in h.valores:\n\
        \x20   x += v\n");
    // Two instances reserve separate bytes.
    ok("class Caja:\n\
        \x20   def __init__(self):\n\
        \x20       self.datos = [0, 0]\n\
        a = Caja()\nb = Caja()\na.datos[0] = 1\nx = b.datos[0]\n");
}

#[test]
fn index_and_method_errors_are_clear() {
    assert!(err("datos = [1, 2, 3]\nx = datos[3]\n").contains("out of range"));
    assert!(err("datos = [1, 2, 3]\nx = datos[-4]\n").contains("out of range"));
    assert!(err("datos = [1, 2]\ndatos.append(3)\n").contains("fixed size"));
    assert!(err("datos = [1, 2]\ndatos.pop()\n").contains("fixed size"));
    assert!(err("datos = [1, 2]\nx = datos.index(1)\n").contains("datos.index()"));
    assert!(err("datos = []\n").contains("empty"));
    assert!(err("datos = [[1], 2]\n").contains("nested"));
    assert!(err("datos = [1, 2]\nx = datos[0:1]\n").contains("slices"));
    assert!(err("x = datos[0]\n").contains("undefined"));
    assert!(err("datos = [1, 2]\nx = datos + 1\n")
        .contains("single value"));
    assert!(err("datos = [1, 2]\nx = 0\nx = datos\n")
        .contains("already a u8"));
    assert!(err("datos = [1, 2]\ndatos += [3]\n").contains("fixed-size"));
}

#[test]
fn ram_exhaustion_is_a_clear_error() {
    let big = format!("datos = [{}]\n", vec!["0"; 65].join(", "));
    assert!(err(&big).contains("cannot fit"));
    // Two lists that together overflow bank 0.
    let two = format!(
        "a = [{}]\nb = [{}]\n",
        vec!["0"; 40].join(", "),
        vec!["0"; 40].join(", ")
    );
    assert!(err(&two).contains("not enough RAM for 'b'"));
}

#[test]
fn listas_example_compiles() {
    let compiled = ok(include_str!("../examples/listas.py"));
    assert_eq!(compiled.words.len(), 93);
}

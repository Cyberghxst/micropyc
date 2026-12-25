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
    let compiled = ok("data = [1, 2, 3]\nx = data[0] + data[2]\n");
    // Elements are contiguous bank-0 bytes, initialised in order.
    assert!(compiled.asm.contains("MOVWF data[0]"));
    assert!(compiled.asm.contains("MOVWF data[2]"));
    assert!(compiled.hex.contains(":02400E00323E40")); // config word
}

#[test]
fn tuple_literals_and_negative_index() {
    ok("point = (10, 20)\none = (5,)\n\
        x = point[0] + point[-1] + one[-1]\n");
    // Bare tuple on the right of an assignment too.
    ok("point = 10, 20\nx = point[1]\n");
}

#[test]
fn elements_are_u8_expressions() {
    ok("from machine import ADC, Pin\n\
        sensor = ADC(Pin(\"RA0\"))\n\
        base = 3\n\
        data = [base, base + 1, sensor.read()]\n\
        x = data[2]\n");
}

#[test]
fn variable_index_uses_indirect_addressing() {
    let compiled = ok("data = [1, 2, 3]\ni = 1\nx = data[i]\n");
    assert!(compiled.asm.contains("MOVWF FSR"));
    assert!(compiled.asm.contains("BCF STATUS,IRP"));
    assert!(compiled.asm.contains("MOVF INDF,W"));
}

#[test]
fn index_assignment_and_augmented() {
    let compiled = ok("data = [1, 2, 3]\ni = 1\n\
                       data[i] = 9\ndata[0] += 1\ndata[1] -= 1\n");
    assert!(compiled.asm.contains("MOVWF INDF"));
    assert!(compiled.asm.contains("ADDWF INDF,F"));
    assert!(compiled.asm.contains("SUBWF INDF,F"));
}

#[test]
fn len_is_a_compile_time_constant() {
    let compiled = ok("data = [1, 2, 3]\nn = len(data)\n");
    assert!(compiled.asm.contains("MOVLW 3"));
    ok("for i in range(len([4, 5])):\n    pass\n");
    assert!(err("x = len(5)\n").contains("len() needs a list/tuple/string"));
}

#[test]
fn for_in_over_list_tuple_and_literal() {
    ok("data = [1, 2, 3]\ntotal = 0\n\
        for v in data:\n    total += v\n\
        for v in (4, 5, 6):\n    total += v\n\
        for v in [7, 8]:\n    total += v\n");
    // break/continue keep working inside a for-in.
    ok("data = [1, 2, 3]\n\
        for v in data:\n\
        \x20   if v == 2:\n        continue\n\
        \x20   if v == 3:\n        break\n");
    assert!(err("things = 3\nfor v in things:\n    pass\n")
        .contains("range(...), a list/tuple or"));
}

#[test]
fn for_in_nested_and_in_function() {
    ok("data = [1, 2]\n\
        def add_up():\n\
        \x20   total = 0\n\
        \x20   for v in data:\n\
        \x20       for w in data:\n\
        \x20           total += v + w\n\
        \x20   return total\n\
        x = add_up()\n");
}

#[test]
fn tuples_are_immutable() {
    assert!(err("point = (1, 2)\npoint[0] = 9\n").contains("immutable"));
    assert!(err("point = (1, 2)\npoint[0] += 1\n").contains("immutable"));
    // Rebinding the whole tuple at the same size is fine.
    ok("point = (1, 2)\npoint = (3, 4)\nx = point[0]\n");
}

#[test]
fn unpacking_from_tuple_list_and_literals() {
    ok("point = (10, 20)\na, b = point\nx = a + b\n");
    ok("a, b = 1, 2\nx = a + b\n");
    ok("a, b = [1, 2]\na, b = b, a\nx = a\n"); // swap
    ok("(a, b) = (1, 2)\nx = a + b\n");
    assert!(err("a, b = (1, 2, 3)\n").contains("cannot unpack 3"));
    assert!(err("a, b = 5\n").contains("only a list/tuple"));
}

#[test]
fn alias_shares_and_copy_copies() {
    // other = data aliases the same RAM...
    let compiled = ok("data = [1, 2, 3]\nother = data\nother[0] = 9\n");
    assert!(compiled.asm.contains("MOVWF data[0]"));
    // ...while assigning into an existing list copies elements.
    ok("data = [1, 2, 3]\ncopy = [0, 0, 0]\ncopy = data\nx = copy[1]\n");
    assert!(err("data = [1, 2, 3]\ncorta = [0, 0]\ncorta = data\n")
        .contains("fixed"));
}

#[test]
fn reassignment_keeps_the_fixed_size() {
    ok("data = [1, 2]\ndata = [3, 4]\nx = data[0]\n");
    ok("data = [1, 2]\ndata = (3, 4)\nx = data[0]\n"); // list -> tuple
    assert!(err("data = [1, 2]\ndata = [1, 2, 3]\n").contains("fixed"));
    assert!(err("data = [1, 2]\ndata = 5\n").contains("element(s)"));
    assert!(err("x = 5\nx = [1, 2]\n").contains("already a u8"));
}

#[test]
fn lists_in_functions_global_and_local() {
    ok("data = [3, 1, 4]\n\
        def add_up():\n\
        \x20   local = [10, 20]\n\
        \x20   total = local[0] + local[1]\n\
        \x20   for v in data:\n\
        \x20       total += v\n\
        \x20   data[0] += 1\n\
        \x20   return total\n\
        x = add_up()\n");
}

#[test]
fn lists_cannot_be_parameters_or_returned() {
    assert!(err("data = [1, 2]\n\
                 def f(d):\n    return d[0]\n\
                 x = f(data)\n")
        .contains("cannot be passed"));
    assert!(err("def f():\n    return [1, 2]\n").contains("cannot be returned"));
    assert!(err("data = [1, 2]\n\
                 def f():\n    return data\n")
        .contains("cannot be returned"));
}

#[test]
fn list_field_of_a_class() {
    ok("class Historial:\n\
        \x20   def __init__(self):\n\
        \x20       self.values = [0, 0, 0]\n\
        \x20       self.pos = 0\n\
        \x20   def store(self, v):\n\
        \x20       self.values[self.pos] = v\n\
        \x20       self.pos += 1\n\
        \x20       if self.pos >= len(self.values):\n\
        \x20           self.pos = 0\n\
        h = Historial()\n\
        h.store(7)\n\
        h.values[1] = 8\n\
        x = h.values[1] + len(h.values)\n\
        for v in h.values:\n\
        \x20   x += v\n");
    // Two instances reserve separate bytes.
    ok("class Caja:\n\
        \x20   def __init__(self):\n\
        \x20       self.data = [0, 0]\n\
        a = Caja()\nb = Caja()\na.data[0] = 1\nx = b.data[0]\n");
}

#[test]
fn index_and_method_errors_are_clear() {
    assert!(err("data = [1, 2, 3]\nx = data[3]\n").contains("out of range"));
    assert!(err("data = [1, 2, 3]\nx = data[-4]\n").contains("out of range"));
    assert!(err("data = [1, 2]\ndata.append(3)\n").contains("fixed size"));
    assert!(err("data = [1, 2]\ndata.pop()\n").contains("fixed size"));
    assert!(err("data = [1, 2]\nx = data.index(1)\n").contains("data.index()"));
    assert!(err("data = []\n").contains("empty"));
    assert!(err("data = [[1], 2]\n").contains("nested"));
    assert!(err("data = [1, 2]\nx = data[0:1]\n").contains("slices"));
    assert!(err("x = data[0]\n").contains("undefined"));
    assert!(err("data = [1, 2]\nx = data + 1\n")
        .contains("single value"));
    assert!(err("data = [1, 2]\nx = 0\nx = data\n")
        .contains("already a u8"));
    assert!(err("data = [1, 2]\ndata += [3]\n").contains("fixed-size"));
}

#[test]
fn ram_exhaustion_is_a_clear_error() {
    let big = format!("data = [{}]\n", vec!["0"; 65].join(", "));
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
fn lists_example_compiles() {
    let compiled = ok(include_str!("../examples/lists.py"));
    assert_eq!(compiled.words.len(), 93);
}

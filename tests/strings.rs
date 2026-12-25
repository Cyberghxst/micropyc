//! Tests for fixed-size strings: literals and escapes, len(),
//! indexing (literal, variable, negative), for-in over character
//! codes, ==/!= comparison, concatenation and repetition,
//! ord()/chr(), upper()/lower() of literals, class fields and
//! module constants, and clear errors for everything that would
//! need a runtime string library (methods, f-strings, growth).

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

fn ok(source: &str) -> micropyc::Compiled {
    micropyc::compile(source)
        .unwrap_or_else(|err| panic!("should compile: {err}\n{source}"))
}

fn err(source: &str) -> String {
    micropyc::compile(source).expect_err("should not compile")
}

#[test]
fn string_literal_lives_in_bank0_ram() {
    let compiled = ok("mensaje = \"hola\"\nx = mensaje[0]\n");
    // One contiguous bank-0 byte per character, no terminator.
    assert!(compiled.asm.contains("MOVWF mensaje[0]"));
    assert!(compiled.asm.contains("MOVWF mensaje[3]"));
    assert!(!compiled.asm.contains("mensaje[4]"));
    assert!(compiled.hex.contains(":02400E00323E40")); // config word
    // Single quotes and adjacent literals, like Python.
    ok("mensaje = 'ho' \"la\"\nx = mensaje[1]\n");
}

#[test]
fn escapes_are_single_bytes() {
    let compiled = ok(
        "mensaje = \"a\\n\\t\\r\\0\\\\\\'\\\"\\x41\"\n\
         n = len(mensaje)\n\
         x = mensaje[1] + mensaje[8]\n",
    );
    assert!(compiled.asm.contains("MOVLW 9")); // len folds to 9
    assert!(err("mensaje = \"hola\\d\"\n").contains("unknown escape"));
    assert!(err("mensaje = \"\\x4\"\n").contains("two hex digits"));
    assert!(err("mensaje = \"\"\"hola\"\"\"\n").contains("triple-quoted"));
    // Characters are u8 codes (Latin-1), not UTF-8: ñ is 241.
    ok("mensaje = \"niño\"\nn = len(mensaje)\n");
    assert!(err("mensaje = \"☃\"\n").contains("does not fit in one byte"));
}

#[test]
fn len_index_and_negative_index() {
    let compiled = ok(
        "mensaje = \"hola\"\n\
         n = len(mensaje) + len(\"abc\")\n\
         x = mensaje[0] + mensaje[-1] + \"hola\"[1]\n\
         i = 2\n\
         y = mensaje[i]\n",
    );
    assert!(compiled.asm.contains("MOVLW 4")); // len(mensaje) folded
    assert!(compiled.asm.contains("MOVWF FSR")); // variable index
    assert!(compiled.asm.contains("MOVF INDF,W"));
    assert!(err("mensaje = \"hola\"\nx = mensaje[4]\n").contains("out of range"));
    assert!(err("mensaje = \"hola\"\nx = mensaje[-5]\n").contains("out of range"));
    assert!(err("x = \"hola\"[i]\n").contains("assign the string"));
}

#[test]
fn empty_string_has_no_ram() {
    let compiled = ok(
        "vacio = \"\"\n\
         n = len(vacio)\n\
         total = 0\n\
         for c in vacio:\n    total += 1\n\
         for c in \"\":\n    total += 1\n\
         if vacio == \"\":\n    total += 1\n\
         if vacio != \"x\":\n    total += 1\n\
         if not vacio:\n    total += 1\n",
    );
    assert!(!compiled.asm.contains("vacio["));
    assert!(err("vacio = \"\"\nx = vacio[0]\n").contains("empty"));
}

#[test]
fn for_in_iterates_character_codes() {
    ok("mensaje = \"hola\"\n\
        total = 0\n\
        for c in mensaje:\n    total += c\n\
        for c in \"ab\":\n    total += c\n\
        for c in \"a\" + \"b\":\n    total += c\n\
        for i in range(len(mensaje)):\n    total += mensaje[i]\n");
}

#[test]
fn equality_and_inequality_compare_codes() {
    ok("comando = \"on \"\n\
        estado = 0\n\
        if comando == \"on \":\n    estado = 1\n\
        elif comando == \"off\":\n    estado = 2\n\
        if comando != \"off\":\n    estado += 1\n\
        if not (comando == \"off\"):\n    estado += 1\n\
        if comando == \"on \" and estado == 1:\n    estado = 3\n\
        otro = \"off\"\n\
        if comando == otro:\n    estado = 4\n\
        if comando == \"on\":\n    estado = 5\n");
    // Different lengths are decided at compile time.
    assert!(err("mensaje = \"on\"\nif mensaje == 1:\n    pass\n")
        .contains("non-string"));
    assert!(err("mensaje = \"on\"\nif mensaje < \"off\":\n    pass\n")
        .contains("only compare with == and !="));
}

#[test]
fn concatenation_and_repetition_have_fixed_length() {
    ok("mensaje = \"ho\" + \"la\"\n\
        saludo = mensaje + \"!\"\n\
        eco = \"ab\" * 3\n\
        doble = mensaje * 2\n\
        n = len(saludo) + len(eco) + len(doble)\n\
        if saludo == \"hola!\" and eco == \"ababab\":\n    n += 1\n");
    assert!(err("mensaje = \"valor=\" + 5\n").contains("chr(x)"));
    assert!(err("n = 3\nmensaje = \"ab\" * n\n").contains("must be a literal"));
    assert!(err("mensaje = \"ho\"\nmensaje += \"la\"\n").contains("cannot grow"));
    assert!(err("mensaje = \"ho\"\nmensaje = mensaje + \"la\"\n")
        .contains("size is fixed"));
    // Rebinding at the same size is fine.
    ok("comando = \"on \"\ncomando = \"off\"\nx = comando[0]\n");
}

#[test]
fn ord_and_chr_are_character_codes() {
    ok("x = ord(\"A\")\n\
        mensaje = \"hola\"\n\
        y = mensaje[0]\n\
        letra = chr(66)\n\
        z = letra[0] + ord(letra)\n\
        codigo = 67\n\
        otra = chr(codigo)\n\
        if otra == \"C\":\n    z += 1\n\
        if chr(codigo) == \"C\":\n    z += 1\n\
        digito = chr(48 + codigo)\n");
    // chr() assigned to an existing u8 variable is just the code.
    ok("x = 0\nx = chr(65)\n");
    assert!(err("x = ord(\"ab\")\n").contains("exactly 1 character"));
    assert!(err("x = ord(65)\n").contains("1-character string"));
    assert!(err("letra = chr(300)\n").contains("out of range"));
}

#[test]
fn upper_lower_fold_on_literals_only() {
    ok("grito = \"hola\".upper()\n\
        comando = \"on\"\n\
        if comando == \"ON\".lower():\n    x = 1\n\
        if grito == \"HOLA\":\n    x = 2\n");
    assert!(err("mensaje = \"hola\"\ngrito = mensaje.upper()\n")
        .contains("only folds on a string literal"));
    assert!(err("mensaje = \"a,b\"\npartes = mensaje.split(\",\")\n")
        .contains("'.split()' is not supported"));
    assert!(err("mensaje = \" hola \"\nmensaje.strip()\n")
        .contains("'.strip()' is not supported"));
    assert!(err("mensaje = \"valor {}\".format(5)\n")
        .contains("'.format()' is not supported"));
}

#[test]
fn strings_are_immutable_and_fixed() {
    assert!(err("mensaje = \"hola\"\nmensaje[0] = 72\n").contains("immutable"));
    assert!(err("mensaje = \"hola\"\nmensaje[0] += 1\n").contains("immutable"));
    // Alias shares RAM; copying into an existing string copies.
    ok("mensaje = \"hola\"\notro = mensaje\nx = otro[0]\n");
    ok("mensaje = \"hola\"\ncopia = \"chao\"\ncopia = mensaje\nx = copia[0]\n");
    assert!(err("mensaje = \"hola\"\nx = mensaje + 1\n").contains("cannot concatenate"));
    assert!(err("datos = [\"hola\", 1]\n").contains("single u8"));
    assert!(err("\"hola\"\nx = 1\n").contains("no docstrings"));
}

#[test]
fn strings_in_functions_global_and_local() {
    ok("mensaje = \"hola\"\n\
        def primera():\n\
        \x20   local = \"ab\"\n\
        \x20   if mensaje == \"hola\":\n\
        \x20       return local[0] + mensaje[1]\n\
        \x20   return 0\n\
        x = primera()\n");
    assert!(err("def f(s):\n    return s[0]\nx = f(\"hola\")\n")
        .contains("cannot be passed"));
    assert!(err("def f():\n    return \"hola\"\n").contains("cannot be returned"));
    assert!(err("mensaje = \"hola\"\ndef f():\n    return mensaje\n")
        .contains("cannot be returned"));
}

#[test]
fn string_field_of_a_class() {
    ok("class Tarjeta:\n\
        \x20   def __init__(self, nombre):\n\
        \x20       self.nombre = nombre\n\
        \x20       self.estado = \"ok\"\n\
        \x20   def es_roja(self):\n\
        \x20       if self.nombre == \"roja\":\n\
        \x20           return 1\n\
        \x20       return 0\n\
        roja = Tarjeta(\"roja\")\n\
        azul = Tarjeta(\"azul\")\n\
        x = roja.es_roja() + len(roja.nombre) + roja.nombre[0]\n\
        for c in azul.estado:\n\
        \x20   x += c\n\
        roja.estado = \"si\"\n");
    assert!(err(
        "class T:\n\
         \x20   def __init__(self, nombre):\n\
         \x20       self.x = 0\n\
         t = T(\"roja\")\n"
    )
    .contains("never stored in a field"));
}

static COUNTER: AtomicUsize = AtomicUsize::new(0);

#[test]
fn module_string_constant_and_variable() {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir: PathBuf = std::env::temp_dir().join(format!(
        "micropyc-strings-test-{}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("textos.py"),
        "SALUDO = \"hola\"\ncomando = \"on\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("main.py"),
        "import textos\n\
         from textos import SALUDO\n\
         x = len(SALUDO) + SALUDO[1] + textos.SALUDO[0]\n\
         copia = SALUDO\n\
         if textos.comando == \"on\" and SALUDO == \"hola\":\n\
         \x20   x += 1\n\
         if copia == textos.SALUDO.upper().lower():\n\
         \x20   x += 1\n",
    )
    .unwrap();
    let compiled = micropyc::compile_file(&dir.join("main.py"))
        .unwrap_or_else(|err| panic!("should compile: {err}"));
    // The ALL-CAPS constant is substituted: no RAM for it, the
    // lowercase module variable does allocate.
    assert!(!compiled.asm.contains("SALUDO["));
    assert!(compiled.asm.contains("__mod_textos__comando[0]"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn fstrings_and_ram_errors_are_clear() {
    assert!(err("x = 1\nmensaje = f\"valor {x}\"\n")
        .contains("f-strings are not supported"));
    let big = format!("mensaje = \"{}\"\n", "a".repeat(65));
    assert!(err(&big).contains("cannot fit"));
    let two = format!(
        "a = \"{}\"\nb = \"{}\"\n",
        "a".repeat(40),
        "b".repeat(40)
    );
    assert!(err(&two).contains("not enough RAM for 'b'"));
}

#[test]
fn unpacking_character_codes() {
    ok("a, b = \"xy\"\nx = a + b\n");
    ok("mensaje = \"xy\"\na, b = mensaje\nx = a\n");
    assert!(err("a, b = \"xyz\"\n").contains("cannot unpack 3"));
}

#[test]
fn strings_example_compiles() {
    let compiled = ok(include_str!("../examples/strings.py"));
    assert_eq!(compiled.words.len(), 207);
}

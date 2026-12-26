//! Tests for fixed-size strings: literals and escapes, len(),
//! indexing (literal, variable, negative), for-in over character
//! codes, ==/!= comparison, concatenation and repetition,
//! ord()/chr(), upper()/lower() of literals, class fields and
//! module constants, and clear errors for everything that would
//! need a runtime string library (methods, growth).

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
    let compiled = ok("message = \"hello\"\nx = message[0]\n");
    // One contiguous bank-0 byte per character, no terminator.
    assert!(compiled.asm.contains("MOVWF message[0]"));
    assert!(compiled.asm.contains("MOVWF message[4]"));
    assert!(!compiled.asm.contains("message[5]"));
    assert!(compiled.hex.contains(":02400E00323E40")); // config word
    // Single quotes and adjacent literals, like Python.
    ok("message = 'he' \"llo\"\nx = message[1]\n");
}

#[test]
fn escapes_are_single_bytes() {
    let compiled = ok(
        "message = \"a\\n\\t\\r\\0\\\\\\'\\\"\\x41\"\n\
         n = len(message)\n\
         x = message[1] + message[8]\n",
    );
    assert!(compiled.asm.contains("MOVLW 9")); // len folds to 9
    assert!(err("message = \"hello\\d\"\n").contains("unknown escape"));
    assert!(err("message = \"\\x4\"\n").contains("two hex digits"));
    assert!(err("message = \"\"\"hello\"\"\"\n").contains("triple-quoted"));
    // Characters are u8 codes (Latin-1), not UTF-8: the n-tilde is 241.
    ok("message = \"ni\\xf1o\"\nn = len(message)\n");
    assert!(err("message = \"☃\"\n").contains("does not fit in one byte"));
}

#[test]
fn len_index_and_negative_index() {
    let compiled = ok(
        "message = \"hello\"\n\
         n = len(message) + len(\"abc\")\n\
         x = message[0] + message[-1] + \"hello\"[1]\n\
         i = 2\n\
         y = message[i]\n",
    );
    assert!(compiled.asm.contains("MOVLW 5")); // len(message) folded
    assert!(compiled.asm.contains("MOVWF FSR")); // variable index
    assert!(compiled.asm.contains("MOVF INDF,W"));
    assert!(err("message = \"hello\"\nx = message[5]\n").contains("out of range"));
    assert!(err("message = \"hello\"\nx = message[-6]\n").contains("out of range"));
    assert!(err("x = \"hello\"[i]\n").contains("assign the string"));
}

#[test]
fn empty_string_has_no_ram() {
    let compiled = ok(
        "empty = \"\"\n\
         n = len(empty)\n\
         total = 0\n\
         for c in empty:\n    total += 1\n\
         for c in \"\":\n    total += 1\n\
         if empty == \"\":\n    total += 1\n\
         if empty != \"x\":\n    total += 1\n\
         if not empty:\n    total += 1\n",
    );
    assert!(!compiled.asm.contains("empty["));
    assert!(err("empty = \"\"\nx = empty[0]\n").contains("empty"));
}

#[test]
fn for_in_iterates_character_codes() {
    ok("message = \"hello\"\n\
        total = 0\n\
        for c in message:\n    total += c\n\
        for c in \"ab\":\n    total += c\n\
        for c in \"a\" + \"b\":\n    total += c\n\
        for i in range(len(message)):\n    total += message[i]\n");
}

#[test]
fn equality_and_inequality_compare_codes() {
    ok("command = \"on \"\n\
        state = 0\n\
        if command == \"on \":\n    state = 1\n\
        elif command == \"off\":\n    state = 2\n\
        if command != \"off\":\n    state += 1\n\
        if not (command == \"off\"):\n    state += 1\n\
        if command == \"on \" and state == 1:\n    state = 3\n\
        other = \"off\"\n\
        if command == other:\n    state = 4\n\
        if command == \"on\":\n    state = 5\n");
    // Different lengths are decided at compile time.
    assert!(err("message = \"on\"\nif message == 1:\n    pass\n")
        .contains("non-string"));
    assert!(err("message = \"on\"\nif message < \"off\":\n    pass\n")
        .contains("only compare with == and !="));
}

#[test]
fn concatenation_and_repetition_have_fixed_length() {
    ok("message = \"he\" + \"llo\"\n\
        greeting = message + \"!\"\n\
        echo = \"ab\" * 3\n\
        double = message * 2\n\
        n = len(greeting) + len(echo) + len(double)\n\
        if greeting == \"hello!\" and echo == \"ababab\":\n    n += 1\n");
    assert!(err("message = \"value=\" + 5\n").contains("chr(x)"));
    assert!(err("n = 3\nmessage = \"ab\" * n\n").contains("must be a literal"));
    assert!(err("message = \"he\"\nmessage += \"llo\"\n").contains("cannot grow"));
    assert!(err("message = \"he\"\nmessage = message + \"llo\"\n")
        .contains("size is fixed"));
    // Rebinding at the same size is fine.
    ok("command = \"on \"\ncommand = \"off\"\nx = command[0]\n");
}

#[test]
fn ord_and_chr_are_character_codes() {
    ok("x = ord(\"A\")\n\
        message = \"hello\"\n\
        y = message[0]\n\
        letter = chr(66)\n\
        z = letter[0] + ord(letter)\n\
        code = 67\n\
        other = chr(code)\n\
        if other == \"C\":\n    z += 1\n\
        if chr(code) == \"C\":\n    z += 1\n\
        digito = chr(48 + code)\n");
    // chr() assigned to an existing u8 variable is just the code.
    ok("x = 0\nx = chr(65)\n");
    assert!(err("x = ord(\"ab\")\n").contains("exactly 1 character"));
    assert!(err("x = ord(65)\n").contains("1-character string"));
    assert!(err("letter = chr(300)\n").contains("out of range"));
}

#[test]
fn upper_lower_fold_on_literals_only() {
    ok("shout = \"hello\".upper()\n\
        command = \"on\"\n\
        if command == \"ON\".lower():\n    x = 1\n\
        if shout == \"HELLO\":\n    x = 2\n");
    assert!(err("message = \"hello\"\nshout = message.upper()\n")
        .contains("only folds on a string literal"));
    assert!(err("message = \"a,b\"\nparts = message.split(\",\")\n")
        .contains("'.split()' is not supported"));
    assert!(err("message = \" hello \"\nmessage.strip()\n")
        .contains("'.strip()' is not supported"));
    assert!(err("message = \"value {}\".format(5)\n")
        .contains("'.format()' is not supported"));
}

#[test]
fn strings_are_immutable_and_fixed() {
    assert!(err("message = \"hello\"\nmessage[0] = 72\n").contains("immutable"));
    assert!(err("message = \"hello\"\nmessage[0] += 1\n").contains("immutable"));
    // Alias shares RAM; copying into an existing string copies.
    ok("message = \"hello\"\nother = message\nx = other[0]\n");
    ok("message = \"hello\"\ncopy = \"world\"\ncopy = message\nx = copy[0]\n");
    assert!(err("message = \"hello\"\nx = message + 1\n").contains("cannot concatenate"));
    assert!(err("data = [\"hello\", 1]\n").contains("single u8"));
    assert!(err("\"hello\"\nx = 1\n").contains("no docstrings"));
}

#[test]
fn strings_in_functions_global_and_local() {
    ok("message = \"hello\"\n\
        def primera():\n\
        \x20   local = \"ab\"\n\
        \x20   if message == \"hello\":\n\
        \x20       return local[0] + message[1]\n\
        \x20   return 0\n\
        x = primera()\n");
    assert!(err("def f(s):\n    return s[0]\nx = f(\"hello\")\n")
        .contains("cannot be passed"));
    assert!(err("def f():\n    return \"hello\"\n").contains("cannot be returned"));
    assert!(err("message = \"hello\"\ndef f():\n    return message\n")
        .contains("cannot be returned"));
}

#[test]
fn string_field_of_a_class() {
    ok("class Card:\n\
        \x20   def __init__(self, name):\n\
        \x20       self.name = name\n\
        \x20       self.state = \"ok\"\n\
        \x20   def is_red(self):\n\
        \x20       if self.name == \"red\":\n\
        \x20           return 1\n\
        \x20       return 0\n\
        red = Card(\"red\")\n\
        blue = Card(\"blue\")\n\
        x = red.is_red() + len(red.name) + red.name[0]\n\
        for c in blue.state:\n\
        \x20   x += c\n\
        red.state = \"no\"\n");
    assert!(err(
        "class T:\n\
         \x20   def __init__(self, name):\n\
         \x20       self.x = 0\n\
         t = T(\"red\")\n"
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
        dir.join("texts.py"),
        "GREETING = \"hello\"\ncommand = \"on\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("main.py"),
        "import texts\n\
         from texts import GREETING\n\
         x = len(GREETING) + GREETING[1] + texts.GREETING[0]\n\
         copy = GREETING\n\
         if texts.command == \"on\" and GREETING == \"hello\":\n\
         \x20   x += 1\n\
         if copy == texts.GREETING.upper().lower():\n\
         \x20   x += 1\n",
    )
    .unwrap();
    let compiled = micropyc::compile_file(&dir.join("main.py"))
        .unwrap_or_else(|err| panic!("should compile: {err}"));
    // The ALL-CAPS constant is substituted: no RAM for it, the
    // lowercase module variable does allocate.
    assert!(!compiled.asm.contains("GREETING["));
    assert!(compiled.asm.contains("__mod_texts__command[0]"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn fstrings_and_ram_errors_are_clear() {
    ok("x = 1\nmessage = f\"value {x}\"\n");
    assert!(err("x = 1\nmessage = f\"value {x:.2f}\"\n")
        .contains("format spec"));
    let big = format!("message = \"{}\"\n", "a".repeat(65));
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
    ok("message = \"xy\"\na, b = message\nx = a\n");
    assert!(err("a, b = \"xyz\"\n").contains("cannot unpack 3"));
}

#[test]
fn strings_example_compiles() {
    let compiled = ok(include_str!("../examples/strings.py"));
    assert_eq!(compiled.words.len(), 215);
}

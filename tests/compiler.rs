//! Integration tests: lexer, parser (BDFD-style syntax), instruction
//! encodings, Intel HEX checksums, comparison codegen and end-to-end
//! compiles of the examples.

use pic_compiler::asm;
use pic_compiler::ast::{CmpOp, Cond, Expr, Pin, Port, Stmt};
use pic_compiler::hex;
use pic_compiler::lexer::{lex, Token};
use pic_compiler::parser::parse;
use pic_compiler::{compile, CONFIG_WORD};

// ---------- Lexer ----------

#[test]
fn lexer_tokenizes_a_program() {
    let tokens = lex("$pinMode[RB0;output] // comment\n$delay[0x2A]").unwrap();
    let kinds: Vec<Token> = tokens.into_iter().map(|t| t.token).collect();
    assert_eq!(
        kinds,
        vec![
            Token::Func("pinMode".to_string()),
            Token::LBracket,
            Token::Ident("RB0".to_string()),
            Token::Semicolon,
            Token::Ident("output".to_string()),
            Token::RBracket,
            Token::Func("delay".to_string()),
            Token::LBracket,
            Token::Number(0x2A),
            Token::RBracket,
            Token::Eof,
        ]
    );
}

#[test]
fn lexer_rejects_unknown_characters_and_lone_equals() {
    assert!(lex("$delay[@]").is_err());
    let err = lex("$let[x = 5]").unwrap_err();
    assert!(err.contains("line 1"), "unexpected error: {err}");
}

// ---------- Parser: nesting and whitespace ----------

#[test]
fn nested_fields_do_not_split_the_outer_call() {
    // The ';' inside the nested $if (including its else separator)
    // must not split the $while's fields: the while body is exactly
    // [If, Delay], and the if has both branches.
    let source = "\
        $let[i;0]\n\
        $while[true;\n\
          $if[$get[i]==0;\n\
            $setPin[RB0;1]\n\
            $set[i;1]\n\
          ;\n\
            $setPin[RB0;0]\n\
            $set[i;0]\n\
          ]\n\
          $delay[300]\n\
        ]";
    let program = parse(lex(source).unwrap()).unwrap();
    assert_eq!(program.body.len(), 2);
    match &program.body[1] {
        Stmt::While { cond, body } => {
            assert_eq!(*cond, Cond::True);
            assert_eq!(body.len(), 2, "while body should be [if, delay]: {body:?}");
            match &body[0] {
                Stmt::If { then, els, .. } => {
                    assert_eq!(then.len(), 2);
                    assert_eq!(els.len(), 2);
                }
                other => panic!("expected $if as first while statement, got {other:?}"),
            }
            assert!(matches!(body[1], Stmt::Delay { ms: 300 }));
        }
        other => panic!("expected $while, got {other:?}"),
    }
    // And the whole thing compiles.
    assert!(compile(source).is_ok());
}

#[test]
fn sum_and_sub_nest_inside_expressions() {
    // x = 1 + (10 - 3), y = (x + 1) + 2: nested $sum/$sub operands.
    let words = words_of(
        "$let[x;$sum[1;$sub[10;3]]] $let[y;$sum[$sum[$get[x];1];2]]",
    );
    assert!(words.contains(&asm::movlw(10)));
    assert!(words.contains(&asm::movlw(3)));
    assert!(words.contains(&asm::movwf(0x20))); // x
    assert!(words.contains(&asm::movwf(0x21))); // y
}

#[test]
fn whitespace_around_fields_is_tolerated() {
    let source = "  $pinMode [ RB0 ; output ]\n\
                  $let [ x ; 5 ]\n\
                  $while [ $get[x] < 10 ;\n\
                    $set [ x ; $sum [ $get[x] ; 1 ] ]\n\
                  ]\n\
                  $setPin[RB0;1]  ";
    assert!(compile(source).is_ok());
}

// ---------- Parser / semantic errors (all with line numbers) ----------

#[test]
fn unknown_function_is_an_error_with_line() {
    let err = compile("$delay[100]\n$blink[RB0]").unwrap_err();
    assert!(err.contains("line 2"), "unexpected error: {err}");
    assert!(err.contains("unknown function $blink"), "unexpected: {err}");
}

#[test]
fn unclosed_bracket_is_an_error_with_line() {
    let err = compile("$pinMode[RB0;output]\n$while[true;\n  $setPin[RB0;1]\n").unwrap_err();
    assert!(err.contains("unclosed bracket"), "unexpected error: {err}");
    assert!(err.contains("line 2"), "unexpected error: {err}");
}

#[test]
fn wrong_field_count_is_an_error() {
    // Too many fields.
    let err = compile("$delay[100;200]").unwrap_err();
    assert!(err.contains("wrong number of fields"), "unexpected: {err}");
    // Too few fields.
    let err = compile("$pinMode[RB0]").unwrap_err();
    assert!(err.contains("wrong number of fields"), "unexpected: {err}");
    let err = compile("$let[x;$sum[1]]").unwrap_err();
    assert!(err.contains("wrong number of fields"), "unexpected: {err}");
}

#[test]
fn undefined_variable_and_redeclaration_are_errors() {
    let err = compile("$set[y;3]").unwrap_err();
    assert!(err.contains("undefined variable 'y'"), "unexpected: {err}");
    assert!(err.contains("line 1"), "unexpected: {err}");

    let err = compile("$let[x;$get[y]]").unwrap_err();
    assert!(err.contains("undefined variable 'y'"), "unexpected: {err}");

    let err = compile("$let[x;1]\n$let[x;2]").unwrap_err();
    assert!(err.contains("already declared"), "unexpected: {err}");
    assert!(err.contains("line 2"), "unexpected: {err}");
}

#[test]
fn bad_pin_and_literal_out_of_range_are_errors() {
    let err = compile("$pinMode[RB9;output]").unwrap_err();
    assert!(err.contains("bad pin name 'RB9'"), "unexpected: {err}");

    let err = compile("$setPin[RA0;1]").unwrap_err();
    assert!(err.contains("bad pin name 'RA0'"), "unexpected: {err}");

    // Bit out of range and unknown port letter, on every port.
    for bad in ["RB8", "RC8", "RD9", "RX1", "RE0", "R0", "RB"] {
        let err = compile(&format!("$pinMode[{bad};output]")).unwrap_err();
        assert!(
            err.contains(&format!("bad pin name '{bad}'")),
            "unexpected for {bad}: {err}"
        );
        assert!(err.contains("line 1"), "unexpected for {bad}: {err}");
    }

    let err = compile("$let[x;300]").unwrap_err();
    assert!(err.contains("line 1"), "unexpected: {err}");
    assert!(err.contains("300"), "unexpected: {err}");
}

// ---------- Instruction encodings ----------
// Expected values come straight from the PIC16 instruction set table.

#[test]
fn instruction_encodings_match_the_datasheet() {
    assert_eq!(asm::nop(), 0x0000);
    assert_eq!(asm::return_(), 0x0008);
    assert_eq!(asm::movlw(0x42), 0x3042);
    assert_eq!(asm::movwf(0x20), 0x00A0);
    assert_eq!(asm::movf_w(0x20), 0x0820);
    assert_eq!(asm::clrf(0x20), 0x01A0);
    assert_eq!(asm::addwf_w(0x20), 0x0720);
    assert_eq!(asm::addwf_f(0x20), 0x07A0);
    assert_eq!(asm::subwf_w(0x20), 0x0220);
    assert_eq!(asm::incf_f(0x20), 0x0AA0);
    assert_eq!(asm::decfsz_f(0x20), 0x0BA0);
    // PORTB is file register 0x06.
    assert_eq!(asm::bcf(0x06, 0), 0x1006); // BCF PORTB,0
    assert_eq!(asm::bsf(0x06, 0), 0x1406); // BSF PORTB,0
    assert_eq!(asm::bsf(0x06, 7), 0x1786); // BSF PORTB,7
    assert_eq!(asm::btfsc(0x06, 1), 0x1886); // BTFSC PORTB,1
    // PORTC is 0x07, PORTD is 0x08 (TRISC/TRISD: same f, bank 1).
    assert_eq!(asm::bsf(0x07, 3), 0x1587); // BSF PORTC,3
    assert_eq!(asm::bcf(0x07, 3), 0x1187); // BCF PORTC,3
    assert_eq!(asm::bsf(0x08, 0), 0x1408); // BSF PORTD,0
    assert_eq!(asm::bcf(0x08, 0), 0x1008); // BCF PORTD,0
    assert_eq!(asm::btfsc(0x08, 1), 0x1888); // BTFSC PORTD,1
    // STATUS is 0x03; Z is bit 2, C is bit 0, RP0 is bit 5.
    assert_eq!(asm::btfsc(0x03, 2), 0x1903); // BTFSC STATUS,Z
    assert_eq!(asm::btfss(0x03, 2), 0x1D03); // BTFSS STATUS,Z
    assert_eq!(asm::btfsc(0x03, 0), 0x1803); // BTFSC STATUS,C
    assert_eq!(asm::btfss(0x03, 0), 0x1C03); // BTFSS STATUS,C
    assert_eq!(asm::bsf(0x03, 5), 0x1683); // BSF STATUS,RP0
    assert_eq!(asm::bcf(0x03, 5), 0x1283); // BCF STATUS,RP0
    assert_eq!(asm::call(0x123), 0x2123);
    assert_eq!(asm::goto(0x123), 0x2923);
}

// ---------- Intel HEX ----------

#[test]
fn hex_checksum_matches_the_classic_example() {
    // The textbook Intel HEX example record:
    // :10 0100 00 214601360121470136007EFE09D21901 40
    let bytes = [
        0x10, 0x01, 0x00, 0x00, 0x21, 0x46, 0x01, 0x36, 0x01, 0x21, 0x47, 0x01, 0x36, 0x00, 0x7E,
        0xFE, 0x09, 0xD2, 0x19, 0x01,
    ];
    assert_eq!(hex::checksum(&bytes), 0x40);
}

#[test]
fn hex_round_trip_and_bad_checksum_detection() {
    let words = [0x2801, 0x1406, 0x1006, 0x0008];
    let text = hex::to_intel_hex(&words, CONFIG_WORD);
    let records = hex::parse_intel_hex(&text).unwrap();
    // Program record at byte address 0, config record at 0x400E.
    assert_eq!(records[0].0, 0x0000);
    assert_eq!(records[0].1, vec![0x01, 0x28, 0x06, 0x14, 0x06, 0x10, 0x08, 0x00]);
    assert_eq!(records[1].0, 0x400E);
    assert_eq!(records[1].1, vec![0x32, 0x3E]); // 0x3E32 little-endian

    let corrupted = text.replacen("2801", "2802", 1);
    // Note: the byte order in the file is little-endian, so corrupt a
    // digit that really exists in the first record instead.
    let corrupted = if corrupted == text {
        text.replacen("0128", "0228", 1)
    } else {
        corrupted
    };
    assert!(hex::parse_intel_hex(&corrupted).is_err());
}

// ---------- Comparison codegen ----------
// After SUBWF __cmp,W (which computes left - right):
//   Z = 1 iff left == right, C = 1 iff left >= right, C = 0 iff left < right.
// The emitted BTFSC/BTFSS must skip the "jump if false" exactly when
// the comparison holds.

fn words_of(source: &str) -> Vec<u16> {
    compile(source).unwrap().words
}

fn contains_pair(words: &[u16], first: u16, second_is_goto: bool) -> bool {
    words.windows(2).any(|pair| {
        pair[0] == first && (!second_is_goto || (pair[1] & 0xF800) == 0x2800)
    })
}

const BTFSC_STATUS_Z: u16 = 0x1903;
const BTFSS_STATUS_Z: u16 = 0x1D03;
const BTFSC_STATUS_C: u16 = 0x1803;
const BTFSS_STATUS_C: u16 = 0x1C03;

#[test]
fn comparison_flag_tests_are_correct() {
    let program = |op: &str| {
        format!(
            "$let[x;3] $if[$get[x]{op}5;$setPin[RB0;1];$setPin[RB0;0]]"
        )
    };
    // x == 5: jump if false is skipped when Z = 1 -> BTFSS STATUS,Z
    assert!(contains_pair(&words_of(&program("==")), BTFSS_STATUS_Z, true));
    // x != 5: skipped when Z = 0 -> BTFSC STATUS,Z
    assert!(contains_pair(&words_of(&program("!=")), BTFSC_STATUS_Z, true));
    // x < 5: true iff C = 0 (borrow) -> BTFSC STATUS,C skips the jump
    assert!(contains_pair(&words_of(&program("<")), BTFSC_STATUS_C, true));
    // x >= 5: true iff C = 1 -> BTFSS STATUS,C
    assert!(contains_pair(&words_of(&program(">=")), BTFSS_STATUS_C, true));
    // x > 5: false when C = 0 or Z = 1 -> both tests appear
    let gt = words_of(&program(">"));
    assert!(contains_pair(&gt, BTFSS_STATUS_C, true));
    assert!(contains_pair(&gt, BTFSC_STATUS_Z, true));
}

// ---------- Pin reading: $getPin ----------

#[test]
fn get_pin_parses_in_conditions_and_let() {
    // In a condition: $if[$getPin[RB1]==1;...]
    let program = parse(
        lex("$pinMode[RB1;input] $if[$getPin[RB1]==1;$setPin[RB0;1]]").unwrap(),
    )
    .unwrap();
    match &program.body[1] {
        Stmt::If { cond, .. } => assert_eq!(
            *cond,
            Cond::Cmp(
                Expr::PinRead(Pin { port: Port::B, bit: 1 }),
                CmpOp::Eq,
                Expr::Lit(1)
            )
        ),
        other => panic!("expected $if, got {other:?}"),
    }

    // In a $let initializer, and assigned later with $set.
    let words = words_of(
        "$pinMode[RB1;input] $let[boton;$getPin[RB1]] $set[boton;$getPin[RB1]]",
    );
    assert!(words.contains(&0x1886), "missing BTFSC PORTB,1");
    assert!(words.contains(&asm::movwf(0x20))); // boton
}

#[test]
fn get_pin_composes_inside_sum() {
    // $sum[$getPin[RB1];$getPin[RB2]]: both pins are read into W and
    // added through the temporary machinery.
    let words = words_of("$let[x;$sum[$getPin[RB1];$getPin[RB2]]]");
    assert!(words.contains(&asm::btfsc(0x06, 1)), "missing BTFSC PORTB,1");
    assert!(words.contains(&asm::btfsc(0x06, 2)), "missing BTFSC PORTB,2");
    assert!(words.contains(&asm::movwf(0x20))); // x
}

#[test]
fn get_pin_errors_carry_line_numbers() {
    // Statement position: it is an expression, like $get.
    let err = compile("$getPin[RB1]").unwrap_err();
    assert!(err.contains("line 1"), "unexpected error: {err}");
    assert!(
        err.contains("$getPin[...] is an expression, not a statement"),
        "unexpected: {err}"
    );

    // Bad pin name.
    let err = compile("$let[x;$getPin[RB9]]").unwrap_err();
    assert!(err.contains("bad pin name 'RB9'"), "unexpected: {err}");
    assert!(err.contains("line 1"), "unexpected: {err}");

    // Wrong field count.
    let err = compile("$let[x;$getPin[RB1;2]]").unwrap_err();
    assert!(err.contains("wrong number of fields"), "unexpected: {err}");
}

// ---------- End to end: the examples ----------

#[test]
fn blink_example_compiles_to_expected_opcodes() {
    let source = include_str!("../examples/blink.pic");
    let compiled = compile(source).unwrap();

    // Same program as the old C-like syntax: still 25 words.
    assert_eq!(compiled.words.len(), 25);

    // The .hex must parse (checksums valid) and reconstruct the words.
    let records = hex::parse_intel_hex(&compiled.hex).unwrap();
    let mut from_hex: Vec<u16> = Vec::new();
    let mut config = None;
    for (address, data) in &records {
        if *address == 0x400E {
            config = Some((data[0] as u16) | ((data[1] as u16) << 8));
        } else {
            for pair in data.chunks(2) {
                from_hex.push((pair[0] as u16) | ((pair[1] as u16) << 8));
            }
        }
    }
    assert_eq!(from_hex, compiled.words);
    assert_eq!(config, Some(CONFIG_WORD));
    assert_eq!(config, Some(0x3E32));

    // BSF PORTB,0 (LED on) and BCF PORTB,0 (LED off) must be present.
    assert!(compiled.words.contains(&0x1406), "missing BSF PORTB,0");
    assert!(compiled.words.contains(&0x1006), "missing BCF PORTB,0");
    // $pinMode must touch TRISB in bank 1: BSF STATUS,RP0 ... BCF STATUS,RP0.
    assert!(compiled.words.contains(&0x1683), "missing BSF STATUS,RP0");
    assert!(compiled.words.contains(&0x1283), "missing BCF STATUS,RP0");
    // The listing names the pins for a human reader.
    assert!(compiled.asm.contains("BSF PORTB,0"));
    assert!(compiled.asm.contains("BCF TRISB,0"));
}

#[test]
fn counter_example_compiles() {
    let source = include_str!("../examples/counter.pic");
    let compiled = compile(source).unwrap();
    assert!(compiled.words.contains(&0x1486)); // BSF PORTB,1 (LED on at 10)
    assert!(hex::parse_intel_hex(&compiled.hex).is_ok());
}

#[test]
fn sequence_example_compiles() {
    let source = include_str!("../examples/sequence.pic");
    let compiled = compile(source).unwrap();
    // Both LEDs are driven in both branches of the nested $if.
    assert!(compiled.words.contains(&0x1406)); // BSF PORTB,0
    assert!(compiled.words.contains(&0x1006)); // BCF PORTB,0
    assert!(compiled.words.contains(&0x1486)); // BSF PORTB,1
    assert!(compiled.words.contains(&0x1086)); // BCF PORTB,1
    assert!(hex::parse_intel_hex(&compiled.hex).is_ok());
}

#[test]
fn button_example_compiles_to_expected_opcodes() {
    let source = include_str!("../examples/button.pic");
    let compiled = compile(source).unwrap();

    // The pin read: BTFSC PORTB,1 = 0x1886, little-endian "8618" in
    // the hex records.
    assert!(compiled.words.contains(&0x1886), "missing BTFSC PORTB,1");
    assert!(compiled.hex.contains("8618"), "hex missing 8618: {}", compiled.hex);
    // LED on/off in the two branches.
    assert!(compiled.words.contains(&0x1406)); // BSF PORTB,0
    assert!(compiled.words.contains(&0x1006)); // BCF PORTB,0
    // RB1 as input: BSF TRISB,1 (f = 0x06, bank 1) = 0x1486.
    assert!(compiled.words.contains(&0x1486), "missing BSF TRISB,1");
    // Config record present and checksums valid.
    assert!(compiled.hex.contains(":02400E00323E40"));
    assert!(hex::parse_intel_hex(&compiled.hex).is_ok());
    assert!(compiled.asm.contains("BTFSC PORTB,1"));
}

// ---------- Ports C and D ----------

#[test]
fn port_c_and_d_pins_parse_and_compile() {
    let compiled = compile(
        "$pinMode[RD0;output] $pinMode[RC2;input] \
         $setPin[RD0;1] $setPin[RD0;0] $setPin[RC7;1] \
         $let[x;$getPin[RD1]]",
    )
    .unwrap();
    // Pin writes on PORTD (0x08) and PORTC (0x07).
    assert!(compiled.words.contains(&0x1408), "missing BSF PORTD,0");
    assert!(compiled.words.contains(&0x1008), "missing BCF PORTD,0");
    assert!(compiled.words.contains(&asm::bsf(0x07, 7)), "missing BSF PORTC,7");
    // Pin read on PORTD: BTFSC PORTD,1.
    assert!(compiled.words.contains(&0x1888), "missing BTFSC PORTD,1");
    // $pinMode touches TRISx in bank 1: RP0 set/clear around it.
    assert!(compiled.words.contains(&0x1683), "missing BSF STATUS,RP0");
    assert!(compiled.words.contains(&0x1283), "missing BCF STATUS,RP0");
    // BCF TRISD,0 encodes like BCF PORTD,0 (same f, bank 1), and
    // BSF TRISC,2 is f = 0x07, bit 2; the listing tells them apart.
    assert!(compiled.words.contains(&asm::bsf(0x07, 2)), "missing BSF TRISC,2");
    assert!(compiled.asm.contains("BCF TRISD,0"));
    assert!(compiled.asm.contains("BSF TRISC,2"));
    assert!(compiled.asm.contains("BSF PORTD,0"));
    assert!(compiled.asm.contains("BTFSC PORTD,1"));
}

#[test]
fn pin_names_cannot_be_variables() {
    for name in ["RB0", "RC7", "RD3"] {
        let err = compile(&format!("$let[{name};1]")).unwrap_err();
        assert!(
            err.contains("cannot be used as a variable name"),
            "unexpected for {name}: {err}"
        );
    }
}

// ---------- $for loops ----------

#[test]
fn for_loop_parses_and_compiles() {
    let program = parse(lex("$for[i;0;5;$delay[100]]").unwrap()).unwrap();
    match &program.body[0] {
        Stmt::For { var, start, end, body } => {
            assert_eq!(var, "i");
            assert_eq!(*start, Expr::Lit(0));
            assert_eq!(*end, Expr::Lit(5));
            assert_eq!(body.len(), 1);
        }
        other => panic!("expected $for, got {other:?}"),
    }
    assert!(compile("$for[i;0;5;$delay[100]]").is_ok());
}

#[test]
fn for_example_compiles_to_expected_opcodes() {
    let source = include_str!("../examples/for.pic");
    let compiled = compile(source).unwrap();
    // RD0 on/off, in the loop and the final $setPin[RD0;1].
    assert!(compiled.words.contains(&0x1408), "missing BSF PORTD,0");
    assert!(compiled.words.contains(&0x1008), "missing BCF PORTD,0");
    // i is the first variable (0x20): INCF i,F = 0x0AA0.
    assert!(compiled.words.contains(&0x0AA0), "missing INCF i,F");
    assert!(compiled.asm.contains("INCF i,F"));
    // The i < 5 test: SUBWF __cmp,W (0x6F) + BTFSC STATUS,C.
    assert!(compiled.words.contains(&asm::subwf_w(0x6F)));
    assert!(compiled.words.contains(&BTFSC_STATUS_C));
    // Bound and start are loaded before the loop.
    assert!(compiled.words.contains(&asm::movlw(5)));
    assert!(compiled.words.contains(&asm::movlw(0)));
    assert!(compiled.hex.contains(":02400E00323E40"));
    assert!(hex::parse_intel_hex(&compiled.hex).is_ok());
}

#[test]
fn for_bound_is_evaluated_once() {
    // n = 3, then the body sets n = 10: the bound must still be the
    // original 3, so $get[n] is read exactly once, before the loop.
    let words = words_of("$let[n;3] $for[i;0;$get[n];$set[n;10]]");
    let read_n = asm::movf_w(0x20); // n is the first variable
    let reads: Vec<usize> = words
        .iter()
        .enumerate()
        .filter(|(_, w)| **w == read_n)
        .map(|(index, _)| index)
        .collect();
    assert_eq!(reads.len(), 1, "bound should be read once: {words:04X?}");
    let incf_i = asm::incf_f(0x21); // i is the second variable
    let incf_at = words.iter().position(|w| *w == incf_i).unwrap();
    assert!(reads[0] < incf_at, "bound read must precede the loop body");
}

#[test]
fn for_with_start_at_or_past_end_compiles() {
    // inicio >= fin: the body never runs at runtime (the first
    // i < fin test jumps straight out), but it must still compile.
    assert!(compile("$for[i;5;5;$setPin[RB0;1]]").is_ok());
    assert!(compile("$for[i;10;3;$setPin[RB0;1]]").is_ok());
}

#[test]
fn nested_for_with_different_variables_compiles() {
    let words = words_of(
        "$pinMode[RD0;output] \
         $for[i;0;3; $for[j;0;2; $setPin[RD0;1] $delay[50] ] ]",
    );
    // Both counters increment: i at 0x20, j at 0x21.
    assert!(words.contains(&asm::incf_f(0x20)), "missing INCF i,F");
    assert!(words.contains(&asm::incf_f(0x21)), "missing INCF j,F");
}

#[test]
fn nested_for_reusing_the_same_variable_is_an_error() {
    let err = compile("$for[i;0;3;\n  $for[i;0;2;$delay[10]]\n]").unwrap_err();
    assert!(err.contains("line 2"), "unexpected error: {err}");
    assert!(
        err.contains("already used by an enclosing $for"),
        "unexpected: {err}"
    );
    // Sequential loops may reuse the variable, and so may a loop
    // whose counter was declared with $let first.
    assert!(compile("$for[i;0;3;$delay[10]] $for[i;0;2;$delay[10]]").is_ok());
    assert!(compile("$let[i;99] $for[i;0;3;$delay[10]]").is_ok());
}

#[test]
fn for_field_and_name_errors_carry_line_numbers() {
    // Missing body field.
    let err = compile("$for[i;0;5]").unwrap_err();
    assert!(err.contains("wrong number of fields"), "unexpected: {err}");
    // Too few fields.
    let err = compile("$for[i;0]").unwrap_err();
    assert!(err.contains("wrong number of fields"), "unexpected: {err}");
    // Bad variable names: pin name and keyword.
    let err = compile("$for[RB0;0;5;$delay[10]]").unwrap_err();
    assert!(
        err.contains("cannot be used as a variable name"),
        "unexpected: {err}"
    );
    let err = compile("$for[true;0;5;$delay[10]]").unwrap_err();
    assert!(
        err.contains("cannot be used as a variable name"),
        "unexpected: {err}"
    );
    // Unclosed bracket reports the $for line.
    let err = compile("$delay[10]\n$for[i;0;5;$delay[10]").unwrap_err();
    assert!(err.contains("unclosed bracket"), "unexpected: {err}");
    assert!(err.contains("line 2"), "unexpected: {err}");
}

// ---------- User functions: $fn / $call / $return ----------

#[test]
fn function_definition_and_call_statement() {
    let source = "$fn[saluda;$setPin[RB0;1]]\n\
                  $pinMode[RB0;output]\n\
                  $call[saluda]";
    let program = parse(lex(source).unwrap()).unwrap();
    assert_eq!(program.functions.len(), 1);
    assert_eq!(program.functions[0].name, "saluda");
    assert!(program.functions[0].params.is_empty());
    // The definition is not a main statement: pinMode + call only.
    assert_eq!(program.body.len(), 2);

    let compiled = compile(source).unwrap();
    assert!(compiled.words.contains(&asm::return_()), "missing RETURN");
    assert!(
        compiled.words.iter().any(|w| (w & 0xF800) == 0x2000),
        "missing CALL opcode"
    );
    assert!(compiled.asm.contains("__fn_saluda:"));
    assert!(compiled.asm.contains("CALL __fn_saluda"));
    // Body ends without $return: fall-off returns 0.
    assert!(compiled.asm.contains("fall off the end: return 0"));
}

#[test]
fn parameters_are_stored_into_their_slots() {
    // x is the main variable (0x20); guarda.n is the parameter slot
    // allocated after main variables (0x21).
    let compiled = compile(
        "$let[x;0] $fn[guarda;n;$set[x;$get[n]]] $call[guarda;7]",
    )
    .unwrap();
    assert!(compiled.words.contains(&asm::movlw(7)));
    assert!(compiled.words.contains(&asm::movwf(0x21)), "arg -> guarda.n");
    assert!(compiled.words.contains(&asm::movf_w(0x21)), "read guarda.n");
    assert!(compiled.words.contains(&asm::movwf(0x20)), "store into x");
    assert!(compiled.asm.contains("MOVWF guarda.n"));
}

#[test]
fn return_value_works_as_an_expression() {
    // x = doble(21): main x at 0x20, doble.n at 0x21.
    let compiled = compile(
        "$fn[doble;n;$return[$sum[$get[n];$get[n]]]] \
         $let[x;$call[doble;21]]",
    )
    .unwrap();
    assert!(compiled.words.contains(&asm::movlw(21)));
    assert!(compiled.words.contains(&asm::movwf(0x21)), "arg -> doble.n");
    assert!(compiled.words.contains(&asm::movwf(0x20)), "return -> x");
    assert!(compiled.words.contains(&asm::return_()));
    // Body ends in $return: no fall-off code is emitted.
    assert!(!compiled.asm.contains("fall off the end"));

    // Composes inside $sum on either side. With the call on the
    // right, the parked left operand (main __tmp0 at 0x60) must
    // survive the call: doble parks its own left operand in its
    // call-level scratch (y=0x20, doble.n=0x21, scratch from 0x22).
    let compiled = compile(
        "$fn[doble;n;$return[$sum[$get[n];$get[n]]]] \
         $let[y;$sum[1;$call[doble;2]]]",
    )
    .unwrap();
    assert!(compiled.words.contains(&asm::movwf(0x60)), "main __tmp0");
    assert!(compiled.words.contains(&asm::movwf(0x22)), "doble __tmp0");
    assert!(compile(
        "$fn[doble;n;$return[$sum[$get[n];$get[n]]]] \
         $let[y;$sum[$call[doble;2];1]]"
    )
    .is_ok());
    // And in a condition.
    assert!(compile(
        "$fn[doble;n;$return[$sum[$get[n];$get[n]]]] \
         $if[$call[doble;2]==4;$setPin[RB0;1]]"
    )
    .is_ok());
}

#[test]
fn nested_call_as_argument_and_multiple_arguments() {
    let compiled = compile(
        "$fn[doble;n;$return[$sum[$get[n];$get[n]]]] \
         $fn[parpadeo;veces;$setPin[RB0;1]] \
         $call[parpadeo;$call[doble;2]]",
    )
    .unwrap();
    // The inner call runs first, its return value becomes the arg.
    let inner = compiled.asm.find("CALL __fn_doble").unwrap();
    let outer = compiled.asm.find("CALL __fn_parpadeo").unwrap();
    assert!(inner < outer, "inner call must come first:\n{}", compiled.asm);
    assert!(compiled.asm.contains("MOVWF parpadeo.veces"));

    // Multiple arguments: arg 1 is stored before arg 2 is evaluated,
    // and a nested call in arg 1 cannot clobber it.
    let compiled = compile(
        "$fn[doble;n;$return[$sum[$get[n];$get[n]]]] \
         $fn[suma2;a;b;$return[$sum[$get[a];$get[b]]]] \
         $let[x;$call[suma2;$call[doble;2];3]]",
    )
    .unwrap();
    let store_a = compiled.asm.find("MOVWF suma2.a").unwrap();
    let load_3 = compiled.asm.find("MOVLW 3").unwrap();
    assert!(store_a < load_3, "arg 1 stored before arg 2:\n{}", compiled.asm);
}

#[test]
fn call_before_definition_and_mutual_calls() {
    // Defined after the call, and interleaved with main code.
    assert!(compile("$call[saluda]\n$fn[saluda;$setPin[RB0;1]]").is_ok());
    assert!(compile(
        "$pinMode[RB0;output]\n$fn[saluda;$setPin[RB0;1]]\n$call[saluda]"
    )
    .is_ok());
    // One function calling another (no cycle) is fine.
    let compiled = compile(
        "$fn[a;$call[b]] $fn[b;$setPin[RB0;1]] $call[a]",
    )
    .unwrap();
    assert!(compiled.asm.contains("CALL __fn_a"));
    assert!(compiled.asm.contains("CALL __fn_b"));
}

#[test]
fn recursion_is_rejected_direct_and_mutual() {
    let err = compile("$fn[f;$call[f]] $call[f]").unwrap_err();
    assert!(
        err.contains("recursion is not supported: f -> f"),
        "unexpected: {err}"
    );
    assert!(err.contains("line 1"), "unexpected: {err}");

    let err = compile("$fn[f;$call[g]]\n$fn[g;$call[f]]\n$call[f]").unwrap_err();
    assert!(
        err.contains("recursion is not supported: f -> g -> f"),
        "unexpected: {err}"
    );
    assert!(err.contains("line 2"), "unexpected: {err}");

    // Recursion through an expression call counts too.
    let err = compile("$fn[f;$return[$call[f]]]").unwrap_err();
    assert!(err.contains("recursion is not supported"), "unexpected: {err}");
}

#[test]
fn function_errors_carry_line_numbers() {
    // Undefined function, as statement and as expression.
    let err = compile("$delay[10]\n$call[nope]").unwrap_err();
    assert!(err.contains("line 2"), "unexpected: {err}");
    assert!(err.contains("undefined function 'nope'"), "unexpected: {err}");
    let err = compile("$let[x;$call[nope;1]]").unwrap_err();
    assert!(err.contains("undefined function 'nope'"), "unexpected: {err}");

    // Wrong argument count, both ways.
    let err = compile("$fn[doble;n;$return[$get[n]]] $call[doble;1;2]").unwrap_err();
    assert!(
        err.contains("function 'doble' expects 1 argument(s), got 2"),
        "unexpected: {err}"
    );
    let err = compile("$fn[doble;n;$return[$get[n]]] $call[doble]").unwrap_err();
    assert!(
        err.contains("function 'doble' expects 1 argument(s), got 0"),
        "unexpected: {err}"
    );

    // Duplicate definition and built-in name collisions.
    let err = compile("$fn[f;$delay[1]]\n$fn[f;$delay[2]]").unwrap_err();
    assert!(err.contains("line 2"), "unexpected: {err}");
    assert!(err.contains("function 'f' is already defined"), "unexpected: {err}");
    for builtin in ["delay", "sum", "if", "call", "return", "fn", "getPin"] {
        let err = compile(&format!("$fn[{builtin};$delay[1]]")).unwrap_err();
        assert!(
            err.contains("built-in function"),
            "unexpected for {builtin}: {err}"
        );
    }

    // $return outside a function.
    let err = compile("$delay[10]\n$return[5]").unwrap_err();
    assert!(err.contains("line 2"), "unexpected: {err}");
    assert!(
        err.contains("$return[...] can only be used inside a $fn"),
        "unexpected: {err}"
    );

    // $fn nested inside a block or another function.
    for source in [
        "$while[true;$fn[f;$delay[1]]]",
        "$if[true;$fn[f;$delay[1]]]",
        "$for[i;0;2;$fn[f;$delay[1]]]",
        "$fn[g;$fn[f;$delay[1]]]",
    ] {
        let err = compile(source).unwrap_err();
        assert!(
            err.contains("only allowed at the top level"),
            "unexpected for {source}: {err}"
        );
    }

    // Duplicate and invalid parameter names; invalid function name.
    let err = compile("$fn[f;n;n;$delay[1]]").unwrap_err();
    assert!(err.contains("duplicate parameter 'n'"), "unexpected: {err}");
    let err = compile("$fn[f;RB0;$delay[1]]").unwrap_err();
    assert!(
        err.contains("cannot be used as a parameter name"),
        "unexpected: {err}"
    );
    let err = compile("$fn[RB0;$delay[1]]").unwrap_err();
    assert!(
        err.contains("cannot be used as a function name"),
        "unexpected: {err}"
    );
}

#[test]
fn parameter_scope_and_flat_globals() {
    // A parameter shadows a global of the same name inside the
    // function: main n=0x20, x=0x21, doble.n=0x22.
    let compiled = compile(
        "$let[n;9] $fn[doble;n;$return[$sum[$get[n];$get[n]]]] \
         $let[x;$call[doble;2]]",
    )
    .unwrap();
    assert!(compiled.words.contains(&asm::movf_w(0x22)), "reads doble.n");
    assert!(!compiled.words.contains(&asm::movf_w(0x20)), "not global n");

    // Parameters are not visible in main code.
    let err = compile("$fn[f;n;$return[$get[n]]] $let[x;$get[n]]").unwrap_err();
    assert!(err.contains("undefined variable 'n'"), "unexpected: {err}");

    // A $let inside a function declares a global (flat scope).
    assert!(compile(
        "$fn[inicia;$let[contador;0]] $call[inicia] $set[contador;5]"
    )
    .is_ok());

    // $return[] returns 0, with no fall-off code after it.
    let compiled = compile("$fn[f;$return[]] $let[x;$call[f]]").unwrap();
    assert!(compiled.words.contains(&asm::return_()));
    assert!(!compiled.asm.contains("fall off the end"));
}

#[test]
fn for_inside_function_called_from_main_loop() {
    // Main $for limit lives at 0x72; the function's $for limit is in
    // its call-level scratch (i=0x20, j=0x21, scratch from 0x22,
    // limit slot at 0x2B), so the call cannot move main's goalposts.
    let compiled = compile(
        "$pinMode[RB0;output] \
         $fn[parpadea;$for[j;0;2;$setPin[RB0;1]]] \
         $for[i;0;3;$call[parpadea]]",
    )
    .unwrap();
    assert!(compiled.words.contains(&asm::movwf(0x72)), "main $for limit");
    assert!(compiled.words.contains(&asm::movwf(0x2B)), "function $for limit");
}

#[test]
fn funciones_example_compiles() {
    let source = include_str!("../examples/funciones.pic");
    let compiled = compile(source).unwrap();
    assert_eq!(compiled.words.len(), 55);
    assert_eq!(compiled.asm.matches("CALL __fn_parpadeo").count(), 2);
    assert_eq!(compiled.asm.matches("CALL __fn_doble").count(), 1);
    assert!(compiled.asm.contains("__fn_parpadeo:"));
    assert!(compiled.asm.contains("__fn_doble:"));
    assert!(compiled.asm.contains("MOVWF parpadeo.veces"));
    assert!(compiled.asm.contains("MOVWF doble.n"));
    assert!(compiled.words.contains(&asm::return_()));
    assert!(compiled.hex.contains(":02400E00323E40"));
    assert!(hex::parse_intel_hex(&compiled.hex).is_ok());
}

#[test]
fn arithmetic_and_variables_compile() {
    // c = (a + b) - 3 with a in 0x20, b in 0x21, c in 0x22.
    let words = words_of(
        "$let[a;10] $let[b;4] $let[c;$sub[$sum[$get[a];$get[b]];3]]",
    );
    assert!(words.contains(&asm::movlw(10)));
    assert!(words.contains(&asm::movwf(0x20)));
    assert!(words.contains(&asm::movwf(0x21)));
    assert!(words.contains(&asm::movwf(0x22))); // c
}

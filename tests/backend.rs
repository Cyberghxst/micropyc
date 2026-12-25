//! Backend tests: instruction encodings, Intel HEX checksums,
//! comparison codegen and end-to-end compiles of the examples.
//! (These used to run through the old `$` syntax; they now drive
//! the same backend through Python/MicroPython-style source.)

use micropyc::asm;
use micropyc::hex;
use micropyc::{compile, CONFIG_WORD};

const HEADER: &str = "from machine import Pin\nimport time\n\n";

fn words_of(source: &str) -> Vec<u16> {
    compile(source).unwrap().words
}

fn contains_pair(words: &[u16], first: u16, second_is_goto: bool) -> bool {
    words.windows(2).any(|pair| {
        pair[0] == first && (!second_is_goto || (pair[1] & 0xF800) == 0x2800)
    })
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
    assert_eq!(asm::subwf_f(0x20), 0x02A0);
    assert_eq!(asm::decf_f(0x20), 0x03A0);
    assert_eq!(asm::rlf_f(0x20), 0x0DA0);
    assert_eq!(asm::rrf_f(0x20), 0x0CA0);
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

    let corrupted = text.replacen("0128", "0228", 1);
    assert_ne!(corrupted, text);
    assert!(hex::parse_intel_hex(&corrupted).is_err());
}

// ---------- Comparison codegen ----------
// After SUBWF __cmp,W (which computes left - right):
//   Z = 1 iff left == right, C = 1 iff left >= right, C = 0 iff left < right.
// The emitted BTFSC/BTFSS must skip the "jump if false" exactly when
// the comparison holds.

const BTFSC_STATUS_Z: u16 = 0x1903;
const BTFSS_STATUS_Z: u16 = 0x1D03;
const BTFSC_STATUS_C: u16 = 0x1803;
const BTFSS_STATUS_C: u16 = 0x1C03;

#[test]
fn comparison_flag_tests_are_correct() {
    let program = |op: &str| {
        format!(
            "{HEADER}led = Pin(\"RB0\", Pin.OUT)\nx = 3\n\
             if x {op} 5:\n    led.on()\nelse:\n    led.off()\n"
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

// ---------- Pin reading ----------

#[test]
fn pin_read_in_conditions_and_expressions() {
    let words = words_of(&format!(
        "{HEADER}button = Pin(\"RB1\", Pin.IN)\nled = Pin(\"RB0\", Pin.OUT)\n\
         if button.value() == 1:\n    led.on()\n"
    ));
    assert!(words.contains(&0x1886), "missing BTFSC PORTB,1");

    // Read into a variable, then reassign from the pin.
    let words = words_of(&format!(
        "{HEADER}button = Pin(\"RB1\", Pin.IN)\nx = button.value()\nx = button.value()\n"
    ));
    assert!(words.contains(&0x1886), "missing BTFSC PORTB,1");
    assert!(words.contains(&asm::movwf(0x20))); // x
}

#[test]
fn pin_reads_compose_inside_expressions() {
    // Both pins are read into W and added through the temporaries.
    let words = words_of(&format!(
        "{HEADER}a = Pin(\"RB1\", Pin.IN)\nb = Pin(\"RB2\", Pin.IN)\n\
         x = a.value() + b.value()\n"
    ));
    assert!(words.contains(&asm::btfsc(0x06, 1)), "missing BTFSC PORTB,1");
    assert!(words.contains(&asm::btfsc(0x06, 2)), "missing BTFSC PORTB,2");
    assert!(words.contains(&asm::movwf(0x20))); // x
}

// ---------- End to end: the examples ----------

#[test]
fn blink_example_compiles_to_expected_opcodes() {
    let compiled = compile(include_str!("../examples/blink.py")).unwrap();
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
    // Pin setup must touch TRISB in bank 1: BSF STATUS,RP0 ... BCF STATUS,RP0.
    assert!(compiled.words.contains(&0x1683), "missing BSF STATUS,RP0");
    assert!(compiled.words.contains(&0x1283), "missing BCF STATUS,RP0");
    // The listing names the pins for a human reader.
    assert!(compiled.asm.contains("BSF PORTB,0"));
    assert!(compiled.asm.contains("BCF TRISB,0"));
}

#[test]
fn counter_and_sequence_examples_compile() {
    let compiled = compile(include_str!("../examples/counter.py")).unwrap();
    assert!(compiled.words.contains(&0x1486)); // BSF PORTB,1 (LED on at 10)
    assert!(hex::parse_intel_hex(&compiled.hex).is_ok());

    let compiled = compile(include_str!("../examples/sequence.py")).unwrap();
    // Both LEDs are driven in both branches of the if/else.
    assert!(compiled.words.contains(&0x1406)); // BSF PORTB,0
    assert!(compiled.words.contains(&0x1006)); // BCF PORTB,0
    assert!(compiled.words.contains(&0x1486)); // BSF PORTB,1
    assert!(compiled.words.contains(&0x1086)); // BCF PORTB,1
    assert!(hex::parse_intel_hex(&compiled.hex).is_ok());
}

#[test]
fn button_example_compiles_to_expected_opcodes() {
    let compiled = compile(include_str!("../examples/button.py")).unwrap();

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

#[test]
fn for_example_compiles_to_expected_opcodes() {
    let compiled = compile(include_str!("../examples/for.py")).unwrap();
    // RD0 on/off, in the loop and the final led.on().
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

// ---------- Ports C and D ----------

#[test]
fn port_c_and_d_pins_compile() {
    let compiled = compile(&format!(
        "{HEADER}led_d = Pin(\"RD0\", Pin.OUT)\nentrada = Pin(\"RC2\", Pin.IN)\n\
         led_c = Pin(\"RC7\", Pin.OUT)\nsensor = Pin(\"RD1\", Pin.IN)\n\
         led_d.on()\nled_d.off()\nled_c.on()\nx = sensor.value()\n"
    ))
    .unwrap();
    // Pin writes on PORTD (0x08) and PORTC (0x07).
    assert!(compiled.words.contains(&0x1408), "missing BSF PORTD,0");
    assert!(compiled.words.contains(&0x1008), "missing BCF PORTD,0");
    assert!(compiled.words.contains(&asm::bsf(0x07, 7)), "missing BSF PORTC,7");
    // Pin read on PORTD: BTFSC PORTD,1.
    assert!(compiled.words.contains(&0x1888), "missing BTFSC PORTD,1");
    // Pin setup touches TRISx in bank 1: RP0 set/clear around it.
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

// ---------- for loops: backend behavior ----------

#[test]
fn for_bound_is_evaluated_once() {
    // n = 3, then the body sets n = 10: the bound must still be the
    // original 3, so n is read exactly once, before the loop.
    let words = words_of("n = 3\nfor i in range(n):\n    n = 10\n");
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
fn nested_for_counters_get_distinct_slots() {
    let words = words_of(&format!(
        "{HEADER}led = Pin(\"RD0\", Pin.OUT)\n\
         for i in range(3):\n    for j in range(2):\n\
         \x20       led.on()\n        time.sleep_ms(50)\n"
    ));
    // Both counters increment: i at 0x20, j at 0x21.
    assert!(words.contains(&asm::incf_f(0x20)), "missing INCF i,F");
    assert!(words.contains(&asm::incf_f(0x21)), "missing INCF j,F");
}

#[test]
fn function_call_levels_do_not_clobber_caller_scratch() {
    // A call inside an expression: the callee runs its own for loop
    // while the caller's partial result is parked in a temporary.
    // Compiles, and the hex is well-formed.
    let compiled = compile(
        "def total_lenta(n):\n    total = 0\n    for i in range(n):\n\
         \x20       total += 1\n    return total\n\n\
         x = total_lenta(3) + total_lenta(4)\n",
    )
    .unwrap();
    assert!(hex::parse_intel_hex(&compiled.hex).is_ok());
    assert!(compiled.words.contains(&asm::return_()));
}

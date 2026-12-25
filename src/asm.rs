//! PIC16 midrange instruction encodings and a tiny two-pass assembler.
//!
//! Every instruction is one 14-bit word. The assembler collects lines
//! (with optional labels), then resolves GOTO/CALL label references to
//! addresses in a second pass. No external assembler is involved: the
//! words produced here are exactly what goes into the .hex file.
//!
//! File-register operands are 7 bits wide in the instruction; the bank
//! is selected separately with STATUS.RP0 (that is how TRISB at 0x86
//! is reached: f = 0x06 with RP0 = 1).

use std::collections::HashMap;

// ---- Instruction encodings (PIC16F877A, 14-bit words) ----

pub fn nop() -> u16 {
    0x0000
}

pub fn return_() -> u16 {
    0x0008
}

/// MOVLW k: load literal k into W.
pub fn movlw(k: u8) -> u16 {
    0x3000 | k as u16
}

/// ADDLW k: W = W + k. Used to add a list's base address to an
/// index before storing the result in FSR.
pub fn addlw(k: u8) -> u16 {
    0x3E00 | k as u16
}

/// SUBLW k: W = k - W. Sets Z if W == k, C if k >= W.
pub fn sublw(k: u8) -> u16 {
    0x3C00 | k as u16
}

/// MOVWF f: store W into file register f.
pub fn movwf(f: u8) -> u16 {
    0x0080 | (f as u16 & 0x7F)
}

/// MOVF f,W: load file register f into W.
pub fn movf_w(f: u8) -> u16 {
    0x0800 | (f as u16 & 0x7F)
}

/// CLRF f: clear file register f (and set Z).
pub fn clrf(f: u8) -> u16 {
    0x0180 | (f as u16 & 0x7F)
}

/// ADDWF f,W: W = W + f.
pub fn addwf_w(f: u8) -> u16 {
    0x0700 | (f as u16 & 0x7F)
}

/// ADDWF f,F: f = W + f.
pub fn addwf_f(f: u8) -> u16 {
    0x0780 | (f as u16 & 0x7F)
}

/// SUBWF f,W: W = f - W. Sets Z if the result is 0, and C if there
/// was no borrow (f >= W). This is the heart of every comparison.
pub fn subwf_w(f: u8) -> u16 {
    0x0200 | (f as u16 & 0x7F)
}

/// SUBWF f,F: f = f - W, with the same Z/C flag rules as SUBWF f,W.
pub fn subwf_f(f: u8) -> u16 {
    0x0280 | (f as u16 & 0x7F)
}

/// IORWF f,F: f = f OR W. Used to merge the ADC low bits
/// (ADRESL) into a read_u16() result.
pub fn iorwf_f(f: u8) -> u16 {
    0x0480 | (f as u16 & 0x7F)
}

/// IORWF f,W: W = f OR W (bitwise `|`).
pub fn iorwf_w(f: u8) -> u16 {
    0x0400 | (f as u16 & 0x7F)
}

/// ANDWF f,W: W = f AND W (bitwise `&`).
pub fn andwf_w(f: u8) -> u16 {
    0x0500 | (f as u16 & 0x7F)
}

/// ANDWF f,F: f = f AND W (`&=` in place).
pub fn andwf_f(f: u8) -> u16 {
    0x0580 | (f as u16 & 0x7F)
}

/// XORWF f,W: W = f XOR W (bitwise `^`).
pub fn xorwf_w(f: u8) -> u16 {
    0x0600 | (f as u16 & 0x7F)
}

/// XORWF f,F: f = f XOR W (`^=` in place).
pub fn xorwf_f(f: u8) -> u16 {
    0x0680 | (f as u16 & 0x7F)
}

/// ANDLW k: W = W AND k.
pub fn andlw(k: u8) -> u16 {
    0x3900 | k as u16
}

/// IORLW k: W = W OR k.
pub fn iorlw(k: u8) -> u16 {
    0x3800 | k as u16
}

/// XORLW k: W = W XOR k. With k = 0xFF this is `~x` in u8.
pub fn xorlw(k: u8) -> u16 {
    0x3A00 | k as u16
}

/// INCF f,F: f = f + 1.
pub fn incf_f(f: u8) -> u16 {
    0x0A80 | (f as u16 & 0x7F)
}

/// DECFSZ f,F: f = f - 1, skip the next instruction if the result is 0.
pub fn decfsz_f(f: u8) -> u16 {
    0x0B80 | (f as u16 & 0x7F)
}

/// DECF f,F: f = f - 1.
pub fn decf_f(f: u8) -> u16 {
    0x0380 | (f as u16 & 0x7F)
}

/// RLF f,F: rotate f left through carry (C becomes the new bit 0,
/// the old bit 7 lands in C). The PWM duty scaling subroutine
/// shifts its 16-bit multiplicand with this.
pub fn rlf_f(f: u8) -> u16 {
    0x0D80 | (f as u16 & 0x7F)
}

/// RRF f,F: rotate f right through carry.
pub fn rrf_f(f: u8) -> u16 {
    0x0C80 | (f as u16 & 0x7F)
}

/// BCF f,b: clear bit b of f.
pub fn bcf(f: u8, b: u8) -> u16 {
    0x1000 | ((b as u16 & 0x7) << 7) | (f as u16 & 0x7F)
}

/// BSF f,b: set bit b of f.
pub fn bsf(f: u8, b: u8) -> u16 {
    0x1400 | ((b as u16 & 0x7) << 7) | (f as u16 & 0x7F)
}

/// BTFSC f,b: skip the next instruction if bit b of f is clear.
pub fn btfsc(f: u8, b: u8) -> u16 {
    0x1800 | ((b as u16 & 0x7) << 7) | (f as u16 & 0x7F)
}

/// BTFSS f,b: skip the next instruction if bit b of f is set.
pub fn btfss(f: u8, b: u8) -> u16 {
    0x1C00 | ((b as u16 & 0x7) << 7) | (f as u16 & 0x7F)
}

/// CALL k: call subroutine at word address k (11-bit, page 0 here).
pub fn call(k: u16) -> u16 {
    0x2000 | (k & 0x07FF)
}

/// GOTO k: jump to word address k (11-bit, page 0 here).
pub fn goto(k: u16) -> u16 {
    0x2800 | (k & 0x07FF)
}

// ---- Assembler ----

enum Fix {
    Word(u16),
    Goto(String),
    Call(String),
}

struct Line {
    labels: Vec<String>,
    text: String,
    fix: Fix,
}

/// Collects instructions with labels, then resolves label addresses.
/// Because every instruction is exactly one word, the address of a
/// line is simply its index.
#[derive(Default)]
pub struct Assembler {
    lines: Vec<Line>,
    /// Labels waiting to attach to the next instruction. Several can
    /// stack up (e.g. an `if` that ends where `__halt` begins).
    pending_labels: Vec<String>,
}

impl Assembler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Attach a label to the next emitted instruction.
    pub fn label(&mut self, name: &str) {
        self.pending_labels.push(name.to_string());
    }

    /// Emit an instruction whose word is already known.
    pub fn emit(&mut self, text: String, word: u16) {
        self.lines.push(Line {
            labels: std::mem::take(&mut self.pending_labels),
            text,
            fix: Fix::Word(word),
        });
    }

    pub fn goto(&mut self, target: &str) {
        self.lines.push(Line {
            labels: std::mem::take(&mut self.pending_labels),
            text: format!("GOTO {target}"),
            fix: Fix::Goto(target.to_string()),
        });
    }

    pub fn call(&mut self, target: &str) {
        self.lines.push(Line {
            labels: std::mem::take(&mut self.pending_labels),
            text: format!("CALL {target}"),
            fix: Fix::Call(target.to_string()),
        });
    }

    /// Second pass: resolve labels to addresses and produce the words.
    pub fn resolve(&self) -> Result<Vec<u16>, String> {
        let mut addresses: HashMap<&str, u16> = HashMap::new();
        for (index, line) in self.lines.iter().enumerate() {
            for label in &line.labels {
                if addresses.insert(label.as_str(), index as u16).is_some() {
                    return Err(format!("duplicate label '{label}'"));
                }
            }
        }
        let mut words = Vec::with_capacity(self.lines.len());
        for line in &self.lines {
            let word = match &line.fix {
                Fix::Word(w) => *w,
                Fix::Goto(target) => {
                    let addr = addresses
                        .get(target.as_str())
                        .ok_or_else(|| format!("unknown label '{target}'"))?;
                    goto(*addr)
                }
                Fix::Call(target) => {
                    let addr = addresses
                        .get(target.as_str())
                        .ok_or_else(|| format!("unknown label '{target}'"))?;
                    call(*addr)
                }
            };
            words.push(word);
        }
        Ok(words)
    }

    /// Human-readable listing: address, encoded word, label, mnemonic.
    pub fn listing(&self, words: &[u16]) -> String {
        let mut out = String::new();
        for (index, line) in self.lines.iter().enumerate() {
            let label = line
                .labels
                .iter()
                .map(|name| format!("{name}:"))
                .collect::<Vec<_>>()
                .join(" ");
            out.push_str(&format!(
                "{index:04X}  {:04X}  {label:<16} {}\n",
                words[index], line.text
            ));
        }
        out
    }
}

//! CLI: `cargo run -- examples/blink.pic`
//!
//! Writes `blink.asm` and `blink.hex` next to the source file.

use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 2 {
        eprintln!("usage: pic-compiler <file.pic>");
        return ExitCode::FAILURE;
    }
    let source_path = PathBuf::from(&args[1]);
    let source = match std::fs::read_to_string(&source_path) {
        Ok(text) => text,
        Err(err) => {
            eprintln!("error: cannot read {}: {err}", source_path.display());
            return ExitCode::FAILURE;
        }
    };
    let compiled = match pic_compiler::compile(&source) {
        Ok(compiled) => compiled,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    };

    let asm_path = source_path.with_extension("asm");
    let hex_path = source_path.with_extension("hex");
    for (path, contents) in [(&asm_path, &compiled.asm), (&hex_path, &compiled.hex)] {
        if let Err(err) = std::fs::write(path, contents) {
            eprintln!("error: cannot write {}: {err}", path.display());
            return ExitCode::FAILURE;
        }
    }

    println!(
        "compiled {} -> {} + {} ({} instruction words)",
        source_path.display(),
        asm_path.display(),
        hex_path.display(),
        compiled.words.len()
    );
    ExitCode::SUCCESS
}

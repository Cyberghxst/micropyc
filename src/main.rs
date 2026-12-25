//! CLI: `cargo run -- examples/blink.py`
//!
//! Only Python / MicroPython-style source (`.py`) is compiled.
//! Writes `blink.asm` and `blink.hex` next to the source.

use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.len() == 2 && matches!(args[1].as_str(), "-h" | "--help") {
        println!("micropyc — MicroPython-style compiler for PIC microcontrollers");
        println!("usage: micropyc <file.py>");
        println!("Compiles Python/MicroPython-style source to PIC16F877A .asm + .hex");
        println!("next to the source file. For the local IDE: micropyc-ide");
        return ExitCode::SUCCESS;
    }
    if args.len() != 2 {
        eprintln!("usage: micropyc <file.py>");
        return ExitCode::FAILURE;
    }
    let source_path = PathBuf::from(&args[1]);
    if source_path.extension().and_then(|ext| ext.to_str()) != Some("py") {
        eprintln!(
            "error: {}: only .py files are compiled now \
             (Python/MicroPython-style syntax)",
            source_path.display()
        );
        return ExitCode::FAILURE;
    }
    let source = match std::fs::read_to_string(&source_path) {
        Ok(text) => text,
        Err(err) => {
            eprintln!("error: cannot read {}: {err}", source_path.display());
            return ExitCode::FAILURE;
        }
    };
    let compiled = match micropyc::compile(&source) {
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

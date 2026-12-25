//! Local web IDE for pic-compiler: `cargo run --bin pic-ide`, then open
//! http://127.0.0.1:7878 in a browser.
//!
//! Hand-rolled minimal HTTP/1.1 on `std::net::TcpListener`, std only, no
//! crates, works fully offline: the page (HTML/CSS/JS) and the example
//! sources are embedded in the binary with `include_str!`.
//!
//! Endpoints:
//!   GET  /              -> the IDE page
//!   POST /compile       -> body is raw source (Python/MicroPython
//!                          style or $function[...] style, detected
//!                          from the content); JSON reply with
//!                          {ok, asm, hex, words} or {ok:false, error}
//!   GET  /files         -> JSON {files:[...]} listing ./proyectos/*.py|*.pic
//!   GET  /file?name=x   -> contents of ./proyectos/x (text/plain)
//!   POST /file?name=x   -> body is source; writes ./proyectos/x
//!   anything else       -> 404
//!
//! User programs live in `./proyectos/` relative to the server's
//! working directory (created on startup). Filenames are validated
//! strictly (see `valid_filename`) so a request can never escape that
//! folder.
//!
//! One request per connection (`Connection: close`), requests handled
//! sequentially — plenty for a single local user.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::time::Duration;

const ADDR: &str = "127.0.0.1:7878";
/// User programs, relative to the server's working directory.
const PROJECTS_DIR: &str = "proyectos";
/// Refuse absurd bodies; a program is a few KB at most.
const MAX_BODY: usize = 1024 * 1024;
const MAX_HEADER: usize = 64 * 1024;

const IDE_HTML: &str = include_str!("../../assets/ide.html");
const EXAMPLE_BLINK_PY: &str = include_str!("../../examples/blink.py");
const EXAMPLE_BUTTON_PY: &str = include_str!("../../examples/button.py");
const EXAMPLE_COUNTER_PY: &str = include_str!("../../examples/counter.py");
const EXAMPLE_FUNCIONES_PY: &str = include_str!("../../examples/funciones.py");
const EXAMPLE_BLINK: &str = include_str!("../../examples/blink.pic");
const EXAMPLE_COUNTER: &str = include_str!("../../examples/counter.pic");
const EXAMPLE_SEQUENCE: &str = include_str!("../../examples/sequence.pic");
const EXAMPLE_BUTTON: &str = include_str!("../../examples/button.pic");
const EXAMPLE_FOR: &str = include_str!("../../examples/for.pic");
const EXAMPLE_FUNCIONES: &str = include_str!("../../examples/funciones.pic");

fn main() {
    if let Err(err) = std::fs::create_dir_all(PROJECTS_DIR) {
        eprintln!(
            "Error: no se pudo crear la carpeta ./{PROJECTS_DIR}/ ({err}). \
             Revisa los permisos de la carpeta actual."
        );
        std::process::exit(1);
    }
    let listener = match TcpListener::bind(ADDR) {
        Ok(listener) => listener,
        Err(err) => {
            eprintln!(
                "Error: no se pudo escuchar en http://{ADDR} ({err}). \
                 ¿Ya hay otro IDE corriendo en ese puerto?"
            );
            std::process::exit(1);
        }
    };
    println!("IDE listo en http://{ADDR}");
    let _ = std::io::stdout().flush();

    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                if let Err(err) = handle(stream) {
                    eprintln!("aviso: conexión fallida: {err}");
                }
            }
            Err(err) => eprintln!("aviso: no se pudo aceptar una conexión: {err}"),
        }
    }
}

/// The IDE page with the example sources injected as a JSON object.
fn ide_page() -> String {
    let examples = format!(
        "{{\"blink.py\":{},\"button.py\":{},\"counter.py\":{},\"funciones.py\":{},\
         \"blink.pic\":{},\"counter.pic\":{},\"sequence.pic\":{},\"button.pic\":{},\
         \"for.pic\":{},\"funciones.pic\":{}}}",
        json_string(EXAMPLE_BLINK_PY),
        json_string(EXAMPLE_BUTTON_PY),
        json_string(EXAMPLE_COUNTER_PY),
        json_string(EXAMPLE_FUNCIONES_PY),
        json_string(EXAMPLE_BLINK),
        json_string(EXAMPLE_COUNTER),
        json_string(EXAMPLE_SEQUENCE),
        json_string(EXAMPLE_BUTTON),
        json_string(EXAMPLE_FOR),
        json_string(EXAMPLE_FUNCIONES),
    );
    IDE_HTML.replace("__EXAMPLES_JSON__", &examples)
}

/// Escape a string as a JSON string literal (including the quotes).
fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A JSON error body in Spanish, the shape the page expects.
fn json_error(message: &str) -> String {
    format!("{{\"ok\":false,\"error\":{}}}", json_string(message))
}

/// Strict filename check for ./proyectos/: only [A-Za-z0-9._-]+ ending
/// in `.py` or `.pic`, no path separators, no leading dot, no `..`
/// anywhere. Anything else is rejected, so a name can never escape
/// the folder.
fn valid_filename(name: &str) -> bool {
    !name.is_empty()
        && name.len() > ".py".len()
        && (name.ends_with(".py") || name.ends_with(".pic"))
        && !name.starts_with('.')
        && !name.contains("..")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Percent-decode a query value (`+` counts as space, per URL rules).
/// Returns None on a malformed `%` escape or non-UTF-8 bytes.
fn url_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                let hex = s.get(i + 1..i + 3)?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

/// Extract and URL-decode one `key=value` pair from a query string.
fn query_param<'a>(query: &'a str, key: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        if k == key {
            url_decode(v)
        } else {
            None
        }
    })
}

/// Sorted names of the *.py/*.pic files in ./proyectos/ (empty if the
/// folder is missing or unreadable).
fn list_project_files() -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(PROJECTS_DIR) {
        for entry in entries.flatten() {
            let is_file = entry.file_type().map(|t| t.is_file()).unwrap_or(false);
            if is_file {
                if let Some(name) = entry.file_name().to_str() {
                    if valid_filename(name) {
                        names.push(name.to_string());
                    }
                }
            }
        }
    }
    names.sort();
    names
}

enum Request {
    Ok(String, String, String, Vec<u8>), // method, path, query, body
    TooLarge,
    Drop,
}

/// Read one HTTP request.
fn read_request(stream: &mut TcpStream) -> std::io::Result<Request> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];

    // Read until the end of the headers.
    let header_end = loop {
        if let Some(pos) = find(&buf, b"\r\n\r\n") {
            break pos + 4;
        }
        if buf.len() > MAX_HEADER {
            return Ok(Request::Drop);
        }
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Ok(Request::Drop); // client went away
        }
        buf.extend_from_slice(&chunk[..n]);
    };

    let header_text = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let mut lines = header_text.lines();
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let raw_path = parts.next().unwrap_or("/").to_string();
    let (path, query) = match raw_path.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (raw_path, String::new()),
    };

    let mut content_length = 0usize;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().unwrap_or(0);
            }
        }
    }
    if content_length > MAX_BODY {
        return Ok(Request::TooLarge);
    }

    // Body: whatever already arrived after the headers, plus the rest.
    let mut body: Vec<u8> = buf.split_off(header_end);
    while body.len() < content_length {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(content_length);
    Ok(Request::Ok(method, path, query, body))
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn respond(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &[u8],
) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\
         \r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

fn handle(mut stream: TcpStream) -> std::io::Result<()> {
    let (method, path, query, body) = match read_request(&mut stream)? {
        Request::Ok(method, path, query, body) => (method, path, query, body),
        Request::TooLarge => {
            return respond(
                &mut stream,
                "413 Payload Too Large",
                "application/json; charset=utf-8",
                json_error("programa demasiado grande").as_bytes(),
            );
        }
        Request::Drop => return Ok(()), // empty connection: just drop it
    };

    match (method.as_str(), path.as_str()) {
        ("GET", "/") => {
            let page = ide_page();
            respond(&mut stream, "200 OK", "text/html; charset=utf-8", page.as_bytes())
        }
        ("POST", "/compile") => {
            let source = String::from_utf8_lossy(&body);
            let json = match pic_compiler::compile_source(&source) {
                Ok(compiled) => format!(
                    "{{\"ok\":true,\"asm\":{},\"hex\":{},\"words\":{}}}",
                    json_string(&compiled.asm),
                    json_string(&compiled.hex),
                    compiled.word_count(),
                ),
                Err(error) => json_error(&error),
            };
            respond(&mut stream, "200 OK", "application/json; charset=utf-8", json.as_bytes())
        }
        ("GET", "/files") => {
            let files: Vec<String> = list_project_files()
                .iter()
                .map(|name| json_string(name))
                .collect();
            let json = format!("{{\"files\":[{}]}}", files.join(","));
            respond(&mut stream, "200 OK", "application/json; charset=utf-8", json.as_bytes())
        }
        ("GET", "/file") => {
            let Some(name) = query_param(&query, "name").filter(|n| valid_filename(n)) else {
                return respond(
                    &mut stream,
                    "400 Bad Request",
                    "application/json; charset=utf-8",
                    json_error("nombre de archivo no válido").as_bytes(),
                );
            };
            match std::fs::read(Path::new(PROJECTS_DIR).join(&name)) {
                Ok(contents) => respond(
                    &mut stream,
                    "200 OK",
                    "text/plain; charset=utf-8",
                    &contents,
                ),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => respond(
                    &mut stream,
                    "404 Not Found",
                    "application/json; charset=utf-8",
                    json_error("archivo no encontrado").as_bytes(),
                ),
                Err(_) => respond(
                    &mut stream,
                    "500 Internal Server Error",
                    "application/json; charset=utf-8",
                    json_error("no se pudo leer el archivo").as_bytes(),
                ),
            }
        }
        ("POST", "/file") => {
            let Some(name) = query_param(&query, "name").filter(|n| valid_filename(n)) else {
                return respond(
                    &mut stream,
                    "400 Bad Request",
                    "application/json; charset=utf-8",
                    json_error("nombre de archivo no válido").as_bytes(),
                );
            };
            // The folder is created at startup; recreate it in case it
            // was deleted while the server runs.
            let saved = std::fs::create_dir_all(PROJECTS_DIR)
                .and_then(|()| std::fs::write(Path::new(PROJECTS_DIR).join(&name), &body));
            match saved {
                Ok(()) => {
                    let json = format!(
                        "{{\"ok\":true,\"name\":{}}}",
                        json_string(&name)
                    );
                    respond(
                        &mut stream,
                        "200 OK",
                        "application/json; charset=utf-8",
                        json.as_bytes(),
                    )
                }
                Err(_) => respond(
                    &mut stream,
                    "500 Internal Server Error",
                    "application/json; charset=utf-8",
                    json_error("no se pudo guardar el archivo").as_bytes(),
                ),
            }
        }
        _ => respond(
            &mut stream,
            "404 Not Found",
            "text/plain; charset=utf-8",
            "404: no encontrado\n".as_bytes(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_string_escapes() {
        assert_eq!(json_string("hola"), "\"hola\"");
        assert_eq!(json_string("a\"b\\c"), "\"a\\\"b\\\\c\"");
        assert_eq!(json_string("línea1\nlínea2\t"), "\"línea1\\nlínea2\\t\"");
        assert_eq!(json_string("\u{1}\u{1f}"), "\"\\u0001\\u001f\"");
        // Non-ASCII text passes through untouched (valid UTF-8 JSON).
        assert_eq!(json_string("áéí"), "\"áéí\"");
    }

    #[test]
    fn valid_filename_accepts_plain_program_names() {
        for name in [
            "a.pic", "blink.pic", "mi-programa_2.pic", "A1.B2.pic",
            "a.py", "blink.py", "mi-programa_2.py",
        ] {
            assert!(valid_filename(name), "{name} should be valid");
        }
    }

    #[test]
    fn valid_filename_rejects_traversal_and_odd_names() {
        for name in [
            "",
            ".pic",
            ".hidden.pic",
            "../evil.pic",
            "..pic",
            "a..pic",
            "a/b.pic",
            "a\\b.pic",
            "sin-extension",
            "programa.txt",
            "programa.PIC",
            "programa.PY",
            ".py",
            "con espacios.pic",
            "con%20espacios.pic",
            "ñandú.pic",
        ] {
            assert!(!valid_filename(name), "{name:?} should be rejected");
        }
    }

    #[test]
    fn url_decode_and_query_param() {
        assert_eq!(url_decode("prueba.pic").as_deref(), Some("prueba.pic"));
        assert_eq!(url_decode("..%2Fevil.pic").as_deref(), Some("../evil.pic"));
        assert_eq!(url_decode("a+b.pic").as_deref(), Some("a b.pic"));
        assert_eq!(url_decode("%zz"), None);
        assert_eq!(url_decode("%"), None);
        assert_eq!(
            query_param("name=prueba.pic&x=1", "name").as_deref(),
            Some("prueba.pic")
        );
        assert_eq!(query_param("x=1", "name"), None);
        // A traversal attempt decodes first, then fails validation.
        let decoded = query_param("name=..%2Fevil.pic", "name").unwrap();
        assert!(!valid_filename(&decoded));
    }

    #[test]
    fn ide_page_embeds_examples() {
        let page = ide_page();
        assert!(!page.contains("__EXAMPLES_JSON__"));
        assert!(page.contains("from machine import Pin")); // blink.py
        assert!(page.contains("def parpadeo(veces):")); // funciones.py
        assert!(page.contains("$pinMode[RB0;output]")); // blink.pic
        assert!(page.contains("$while[$get[x]<10;")); // counter
        assert!(page.contains("$getPin[RB1]==1")); // button
        assert!(page.contains("$for[i;0;5;")); // for
        assert!(page.contains("$fn[parpadeo;veces;")); // funciones
        assert!(page.contains("Compilar"));
    }
}

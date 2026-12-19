use crate::diag::Diagnostic;
use crate::ir::{Compiled, Extension};
use crate::sandbox::{Phase, Sandbox};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const MAX_SOURCE: u64 = 256 * 1024;
pub const WASM_TARGET: &str = "wasm32-unknown-unknown";
const HOST_MACROS: &[&str] = &[
    "include",
    "include_str",
    "include_bytes",
    "env",
    "option_env",
];

#[derive(Debug, PartialEq)]
enum Token {
    Ident(String),
    Punct(char),
}

fn lex(src: &str) -> Vec<Token> {
    let c: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    let ident = |ch: char| ch == '_' || ch.is_alphanumeric();
    let raw_string = |c: &[char], mut i: usize| -> usize {
        let mut hashes = 0;
        while c.get(i) == Some(&'#') {
            hashes += 1;
            i += 1;
        }
        i += 1;
        while i < c.len() {
            if c[i] == '"' && (1..=hashes).all(|k| c.get(i + k) == Some(&'#')) {
                return i + 1 + hashes;
            }
            i += 1;
        }
        i
    };
    let quoted = |c: &[char], mut i: usize, close: char| -> usize {
        i += 1;
        while i < c.len() && c[i] != close {
            i += if c[i] == '\\' { 2 } else { 1 };
        }
        i + 1
    };
    while i < c.len() {
        let ch = c[i];
        let next = c.get(i + 1).copied();
        if ch.is_whitespace() {
            i += 1;
        } else if ch == '/' && next == Some('/') {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
        } else if ch == '/' && next == Some('*') {
            let mut depth = 0;
            while i < c.len() {
                if c[i] == '/' && c.get(i + 1) == Some(&'*') {
                    depth += 1;
                    i += 2;
                } else if c[i] == '*' && c.get(i + 1) == Some(&'/') {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
        } else if ch == '"' {
            i = quoted(&c, i, '"');
        } else if ch == '\'' {
            let char_literal = next == Some('\\') || c.get(i + 2) == Some(&'\'');
            i = if char_literal {
                quoted(&c, i, '\'')
            } else {
                i + 1
            };
        } else if ident(ch) {
            let after = c.get(i + 2).copied();
            if matches!(ch, 'b' | 'c') && next == Some('r') && matches!(after, Some('"' | '#')) {
                i = raw_string(&c, i + 2);
                continue;
            }
            if ch == 'r'
                && (next == Some('"') || (next == Some('#') && matches!(after, Some('"' | '#'))))
            {
                i = raw_string(&c, i + 1);
                continue;
            }
            if matches!(ch, 'b' | 'c') && next == Some('"') {
                i = quoted(&c, i + 1, '"');
                continue;
            }
            if ch == 'b' && next == Some('\'') {
                i = quoted(&c, i + 1, '\'');
                continue;
            }
            if ch == 'r' && next == Some('#') {
                i += 2;
            }
            let start = i;
            while i < c.len() && ident(c[i]) {
                i += 1;
            }
            if !c[start].is_ascii_digit() {
                out.push(Token::Ident(c[start..i].iter().collect()));
            }
        } else {
            out.push(Token::Punct(ch));
            i += 1;
        }
    }
    out
}

pub fn host_access(src: &str) -> Option<String> {
    let tokens = lex(src);
    for (i, t) in tokens.iter().enumerate() {
        let Token::Ident(name) = t else {
            continue;
        };
        let next = tokens.get(i + 1);
        if HOST_MACROS.contains(&name.as_str()) && next == Some(&Token::Punct('!')) {
            return Some(format!("{name}! reads the build machine at compile time"));
        }
        if name == "macro_rules" {
            return Some("macro_rules! is not available in wasm extensions".into());
        }
        if name == "mod"
            && matches!(next, Some(Token::Ident(_)))
            && tokens.get(i + 2) == Some(&Token::Punct(';'))
        {
            return Some(
                "out-of-line modules load other files; keep the extension in one file".into(),
            );
        }
    }
    None
}

fn problem(c: &Compiled, x: &Extension, msg: String) -> Diagnostic {
    Diagnostic::error(
        "E_EXTENSION_SOURCE",
        msg,
        &c.file,
        c.spans.get(&x.id).copied().unwrap_or_default(),
    )
    .node(&x.id)
}

pub fn load(dir: &Path, c: &Compiled) -> Result<BTreeMap<String, String>, Vec<Diagnostic>> {
    let mut sources = BTreeMap::new();
    let mut diags = Vec::new();
    for x in &c.app.extensions {
        let path = dir.join(&x.source);
        let read = fs::symlink_metadata(&path)
            .map_err(|e| format!("cannot read {}: {e}", x.source))
            .and_then(|m| match m {
                m if !m.file_type().is_file() => Err(format!(
                    "{} must be a regular file, not a link or directory",
                    x.source
                )),
                m if m.len() > MAX_SOURCE => Err(format!(
                    "{} is {} bytes; the limit is {MAX_SOURCE}",
                    x.source,
                    m.len()
                )),
                _ => fs::read_to_string(&path)
                    .map_err(|e| format!("cannot read {} as UTF-8: {e}", x.source)),
            })
            .and_then(|src| match host_access(&src) {
                Some(why) if !x.native() => Err(format!(
                    "{}: {why} (isolation = wasm allows values in, values out only)",
                    x.source
                )),
                _ => Ok(src),
            });
        match read {
            Ok(src) => {
                sources.insert(x.name.clone(), src);
            }
            Err(msg) => diags.push(problem(c, x, msg)),
        }
    }
    if diags.is_empty() {
        Ok(sources)
    } else {
        Err(diags)
    }
}

pub fn source_hash_on_disk(dir: &Path, file: &Path, c: &Compiled) -> Option<String> {
    let text = fs::read(file).ok()?;
    let sources = match c.app.extensions.is_empty() {
        true => BTreeMap::new(),
        false => load(dir, c).ok()?,
    };
    Some(crate::ir::source_hash(
        &crate::ir::sha256_hex(&text),
        &sources,
    ))
}

pub fn attach(dir: &Path, c: &mut Compiled) -> Result<(), Vec<Diagnostic>> {
    if c.app.extensions.is_empty() {
        return Ok(());
    }
    let sources = load(dir, c)?;
    c.attach_extensions(sources);
    Ok(())
}

pub fn compile_wasm(
    c: &Compiled,
    generated: &Path,
    sandbox: Option<&Sandbox>,
) -> Result<(), Vec<Diagnostic>> {
    let wasm: Vec<&Extension> = c.app.extensions.iter().filter(|x| !x.native()).collect();
    if wasm.is_empty() {
        return Ok(());
    }
    let app_dir = generated.join("app");
    let tc = crate::pipeline::resolve_toolchain(&app_dir).map_err(|e| {
        vec![Diagnostic::error(
            "E_TOOLCHAIN",
            e,
            &c.file,
            Default::default(),
        )]
    })?;
    let home = std::env::var("HOME").unwrap_or_default();
    let mut env: Vec<(String, String)> = vec![
        ("PATH".into(), format!("{}:/usr/bin:/bin", tc.bin.display())),
        ("HOME".into(), home),
    ];
    for key in ["RUSTUP_HOME", "CARGO_HOME"] {
        if let Ok(v) = std::env::var(key) {
            env.push((key.into(), v));
        }
    }
    let tmp = match sandbox {
        Some(sb) => sb.workspace.join("tmp"),
        None => std::env::temp_dir(),
    };
    env.push(("TMPDIR".into(), tmp.to_string_lossy().into_owned()));
    let mut diags = Vec::new();
    for x in wasm {
        let dir = generated.join("ext").join(&x.name);
        let out: PathBuf = generated.join("ext").join(format!("{}.wasm", x.name));
        let args: Vec<String> = vec![
            "--edition".into(),
            "2024".into(),
            "--crate-type".into(),
            "cdylib".into(),
            "--crate-name".into(),
            format!("nari_ext_{}", x.name),
            "--target".into(),
            WASM_TARGET.into(),
            "-C".into(),
            "opt-level=s".into(),
            "-C".into(),
            "panic=abort".into(),
            "-C".into(),
            "strip=symbols".into(),
            "-C".into(),
            "debuginfo=0".into(),
            format!("--remap-path-prefix={}=ext", dir.display()),
            "-o".into(),
            out.to_string_lossy().into_owned(),
            dir.join("lib.rs").to_string_lossy().into_owned(),
        ];
        let result = match sandbox {
            Some(sb) => {
                let _ = fs::create_dir_all(&tmp);
                let mut cmd = sb.command(Phase::Build, &tc.rustc, &args, &env);
                cmd.current_dir(&app_dir);
                crate::sandbox::run_with_timeout(
                    &mut cmd,
                    crate::sandbox::Limits::for_phase(Phase::Build).wall,
                )
            }
            None => {
                let mut cmd = Command::new(&tc.rustc);
                cmd.args(&args)
                    .current_dir(&app_dir)
                    .env_clear()
                    .stdin(Stdio::null());
                for (k, v) in &env {
                    cmd.env(k, v);
                }
                cmd.output().map_err(|e| format!("cannot run rustc: {e}"))
            }
        };
        match result {
            Ok(o) if o.status.success() => {}
            Ok(o) => {
                let stderr = String::from_utf8_lossy(&o.stderr).trim().to_string();
                let (code, msg) = if stderr.contains("can't find crate for `std`")
                    || stderr.contains("can't find crate for `core`")
                {
                    (
                        "E_TOOLCHAIN",
                        format!(
                            "the {WASM_TARGET} target is not installed; run `rustup target add {WASM_TARGET}`"
                        ),
                    )
                } else {
                    (
                        "E_EXTENSION_COMPILE",
                        format!("extension {} failed to compile to WebAssembly", x.name),
                    )
                };
                diags.push(
                    Diagnostic::error(
                        code,
                        msg,
                        &c.file,
                        c.spans.get(&x.id).copied().unwrap_or_default(),
                    )
                    .node(&x.id)
                    .details(stderr),
                );
            }
            Err(e) => diags.push(Diagnostic::error(
                "E_TOOLCHAIN",
                e,
                &c.file,
                Default::default(),
            )),
        }
    }
    if diags.is_empty() { Ok(()) } else { Err(diags) }
}

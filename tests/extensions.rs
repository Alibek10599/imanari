mod common;

use common::*;
use imanari::extensions::host_access;
use imanari::launch::{Session, call};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::OnceLock;

const BOOKMARKS: &str = include_str!("../examples/bookmarks/bookmarks.nr");

const APP: &str = r#"imanari "0.1";

app lab {
  targets = [web];

  identity development {
    mode = local_dev;
  }

  entity Item {
    owner_field = owner;

    field label {
      type = Text;
      max_length = 200;
    }

    field n {
      type = Int;
      default = 0;
    }

    field tag {
      type = UUID;
      default = "00000000-0000-4000-8000-000000000000";
    }

    field owner {
      type = UUID;
    }
  }

  extension slugify {
    returns = Text;

    input title {
      type = Text;
    }
  }

  extension probe {
    isolation = wasm;
    returns = Text;

    input path {
      type = Text;
    }
  }

  extension probe_native {
    isolation = native;
    returns = Text;

    input path {
      type = Text;
    }
  }

  extension spin {
    returns = Int;

    input n {
      type = Int;
    }
  }

  extension boom {
    returns = Bool;

    input n {
      type = Int;
    }
  }

  extension crash {
    isolation = native;
    returns = Bool;

    input n {
      type = Int;
    }
  }

  extension big {
    returns = Int;

    input n {
      type = Int;
    }
  }

  extension mint {
    returns = UUID;

    input seed {
      type = Text;
    }
  }

  action save {
    kind = insert;
    entity = Item;
    access = signed_in;

    input label {
      type = Text;
      max_length = 200;
    }

    set = {
      label: slugify(@input.label),
      owner: @actor.id,
    };
  }

  action peek {
    kind = insert;
    entity = Item;
    access = signed_in;

    input path {
      type = Text;
      max_length = 500;
    }

    set = {
      label: probe(@input.path),
      owner: @actor.id,
    };
  }

  action peek_native {
    kind = insert;
    entity = Item;
    access = signed_in;

    input path {
      type = Text;
      max_length = 500;
    }

    set = {
      label: probe_native(@input.path),
      owner: @actor.id,
    };
  }

  action work {
    kind = insert;
    entity = Item;
    access = signed_in;

    input n {
      type = Int;
    }

    require calm {
      check = !boom(@input.n) && !crash(@input.n);
      message = "Refused.";
    }

    set = {
      label: slugify("Work"),
      tag: mint(slugify("A b")),
      n: spin(@input.n) + big(@input.n),
      owner: @actor.id,
    };
  }

  action list_items {
    kind = list;
    entity = Item;
    access = signed_in;
  }

  runtime local {
    bind = "127.0.0.1";
    port = 7335;
    database = ".nari/app.db";
    request_limit_bytes = 65536;
    request_timeout_ms = 5000;
  }

  recovery backend_process {
    target = backend;
    max_restarts = 3;
    window_seconds = 60;
    backoff_ms = [100, 500, 2000];
    after_exhaustion = stop;
  }

  repair local_candidate {
    mode = isolated;
    max_attempts = 0;
    editable_actions = [save];
    automatic_release = false;
  }
}
"#;

const SOURCES: &[(&str, &str)] = &[
    (
        "slugify",
        "pub fn slugify(title: String) -> String {\n    title.to_lowercase().split_whitespace().collect::<Vec<_>>().join(\"-\")\n}\n",
    ),
    (
        "probe",
        "pub fn probe(path: String) -> String {\n    std::fs::read_to_string(&path).map(|s| s.trim().to_string()).unwrap_or_else(|_| \"denied\".into())\n}\n",
    ),
    (
        "probe_native",
        "pub fn probe_native(path: String) -> String {\n    std::fs::read_to_string(&path).map(|s| s.trim().to_string()).unwrap_or_else(|_| \"denied\".into())\n}\n",
    ),
    (
        "spin",
        "pub fn spin(n: i64) -> i64 {\n    let mut x: i64 = 0;\n    let mut i = 0;\n    while i < n {\n        x = x.wrapping_mul(31).wrapping_add(i);\n        i += 1;\n    }\n    x & 1\n}\n",
    ),
    (
        "boom",
        "pub fn boom(n: i64) -> bool {\n    if n == 7 {\n        panic!(\"seven\");\n    }\n    false\n}\n",
    ),
    (
        "crash",
        "pub fn crash(n: i64) -> bool {\n    if n == 8 {\n        panic!(\"eight\");\n    }\n    false\n}\n",
    ),
    (
        "big",
        "pub fn big(n: i64) -> i64 {\n    if n == 9 { i64::MAX } else { 0 }\n}\n",
    ),
    (
        "mint",
        "pub fn mint(seed: String) -> String {\n    if seed == \"a-b\" {\n        \"00000000-0000-4000-8000-000000000001\".into()\n    } else {\n        seed\n    }\n}\n",
    ),
];

fn write(name: &str, src: &str, sources: &[(&str, &str)]) -> imanari::Project {
    let dir = scratch(name);
    std::fs::write(dir.join("lab.nr"), src).unwrap();
    std::fs::create_dir_all(dir.join("extensions")).unwrap();
    for (n, body) in sources {
        std::fs::write(dir.join("extensions").join(format!("{n}.rs")), body).unwrap();
    }
    imanari::Project::locate(Some(dir)).unwrap()
}

fn attached(p: &imanari::Project, src: &str) -> imanari::ir::Compiled {
    let (mut c, _) = imanari::compile(src, &p.file_name).expect("compiles");
    imanari::extensions::attach(&p.dir, &mut c).expect("sources load");
    c
}

fn lab() -> &'static Built {
    static BUILT: OnceLock<Built> = OnceLock::new();
    BUILT.get_or_init(|| {
        let project = write("lab", APP, SOURCES);
        let compiled = attached(&project, APP);
        let built = imanari::pipeline::build_in(&project, &compiled, Path::new(SHARED_TARGET))
            .unwrap_or_else(|(_, d)| panic!("build failed: {d:#?}"));
        Built {
            project,
            binary: built.binary,
            compiled,
        }
    })
}

fn post(port: u16, s: &Session, action: &str, input: Value, key: &str) -> (u16, Value) {
    let r = call(port, Some(s), action, &input, Some(key)).unwrap();
    (r.status, r.json())
}

fn items(port: u16, s: &Session) -> usize {
    let r = call(port, Some(s), "list_items", &json!({}), None).unwrap();
    r.json()["data"]["items"].as_array().unwrap().len()
}

fn code(src: &str, sources: &[(&str, &str)]) -> Vec<String> {
    let p = write("lab-check", src, sources);
    match imanari::compile(src, &p.file_name) {
        Err(ds) => ds.iter().map(|d| d.code.clone()).collect(),
        Ok((mut c, _)) => match imanari::extensions::attach(&p.dir, &mut c) {
            Err(ds) => ds.iter().map(|d| d.code.clone()).collect(),
            Ok(()) => Vec::new(),
        },
    }
}

#[test]
fn host_access_scan_sees_code_not_comments_or_strings() {
    for bad in [
        "const S: &str = include_str!(\"/etc/passwd\");",
        "const S: &[u8] = core::include_bytes!(\"x\");",
        "const K: &str = env!(\"AWS_SECRET\");",
        "const K: Option<&str> = option_env ! (\"HOME\");",
        "const K: &str = r#include_str!(\"x\");",
        "macro_rules! m { ($x:ident) => { $x!(\"x\") } }",
        "#[path = \"/etc/hosts\"]\nmod hosts;",
        "mod other;",
    ] {
        assert!(host_access(bad).is_some(), "not caught: {bad}");
    }
    for fine in [
        "// include_str!(\"x\") in a comment\npub fn f() {}",
        "/* env!(\"X\") /* nested */ */ pub fn f() {}",
        "pub fn f() -> &'static str { \"include_str!(x) env!(y)\" }",
        "pub fn f() -> &'static str { r#\"mod x; env!(\"y\")\"# }",
        "pub fn f(c: char) -> bool { c == '!' || c == '\\'' }",
        "pub fn f<'a>(s: &'a str) -> &'a str { s }",
        "pub fn f() -> Option<String> { std::env::var(\"X\").ok() }",
        "mod inline { pub fn g() {} }",
        "pub fn f() -> u8 { b'!' }",
    ] {
        assert_eq!(host_access(fine), None, "false positive: {fine}");
    }
}

#[test]
fn rejects_bad_extension_declarations_calls_and_sources() {
    let ok: Vec<(&str, &str)> = SOURCES.to_vec();
    assert!(code(APP, &ok).is_empty());
    let cases: Vec<(String, &str)> = vec![
        (
            APP.replace("label: slugify(@input.label)", "label: nope(@input.label)"),
            "E_UNRESOLVED",
        ),
        (
            APP.replace(
                "label: slugify(@input.label)",
                "label: slugify(@input.label, 1)",
            ),
            "E_TYPE",
        ),
        (
            APP.replace("label: slugify(@input.label)", "label: slugify(1)"),
            "E_TYPE",
        ),
        (
            APP.replace("n: spin(@input.n) + big(@input.n)", "n: slugify(\"x\")"),
            "E_TYPE",
        ),
        (
            APP.replace(
                "isolation = native;\n    returns = Bool;",
                "isolation = host;\n    returns = Bool;",
            ),
            "E_VALUE",
        ),
        (
            APP.replace(
                "extension big {\n    returns = Int;",
                "extension big {\n    returns = Float;",
            ),
            "E_UNSUPPORTED_FEATURE",
        ),
        (
            APP.replace("extension mint {", "extension match {"),
            "E_RESERVED_WORD",
        ),
    ];
    for (src, want) in cases {
        let got = code(&src, &ok);
        assert!(got.iter().any(|c| c == want), "wanted {want}, got {got:?}");
    }
    let missing: Vec<(&str, &str)> = ok.iter().filter(|(n, _)| *n != "big").copied().collect();
    assert_eq!(code(APP, &missing), ["E_EXTENSION_SOURCE"]);
    let mut leaky = ok.clone();
    leaky.retain(|(n, _)| *n != "spin");
    leaky.push((
        "spin",
        "pub fn spin(n: i64) -> i64 { env!(\"HOME\").len() as i64 + n }\n",
    ));
    assert_eq!(code(APP, &leaky), ["E_EXTENSION_SOURCE"]);
    let mut trusted = ok.clone();
    trusted.retain(|(n, _)| *n != "crash");
    trusted.push((
        "crash",
        "pub fn crash(n: i64) -> bool { env!(\"HOME\").len() as i64 == n }\n",
    ));
    assert!(
        code(APP, &trusted).is_empty(),
        "native extensions are trusted code"
    );
    let p = write("lab-link", APP, &ok);
    let big = p.dir.join("extensions/big.rs");
    std::fs::remove_file(&big).unwrap();
    std::os::unix::fs::symlink(p.dir.join("extensions/spin.rs"), &big).unwrap();
    let (mut c, _) = imanari::compile(APP, &p.file_name).unwrap();
    let err = imanari::extensions::attach(&p.dir, &mut c).unwrap_err();
    assert_eq!(err[0].code, "E_EXTENSION_SOURCE");
    assert!(
        err[0].message.contains("regular file"),
        "{}",
        err[0].message
    );
}

#[test]
fn extension_sources_shape_hashes_contracts_graph_and_context() {
    let p = write("lab-hash", APP, SOURCES);
    let c = attached(&p, APP);
    let (plain, _) = imanari::compile(APP, &p.file_name).unwrap();
    assert_ne!(c.semantic_sha256, plain.semantic_sha256);
    assert_eq!(c.graph_sha256, plain.graph_sha256);
    let x = c.app.extension("probe_native").unwrap();
    assert_eq!(x.source, "extensions/probe_native.rs");
    assert_eq!(x.sha256.len(), 64);
    assert_eq!(c.app.extension("slugify").unwrap().isolation, "wasm");
    let work = &c.app.action("work").unwrap().contract;
    for e in [
        "500 EXTENSION_FAILED",
        "422 OUT_OF_RANGE",
        "422 RULE_FAILED",
    ] {
        assert!(
            work.errors.iter().any(|x| x == e),
            "{e} in {:?}",
            work.errors
        );
    }
    assert!(
        work.effects
            .iter()
            .any(|e| e == "calls:crash isolation=native trust=in_process")
    );
    assert!(
        work.effects
            .iter()
            .any(|e| e == "calls:spin isolation=wasm")
    );
    assert!(
        c.graph
            .edges
            .iter()
            .any(|e| e.from == "lab/action/work/require/calm"
                && e.role == "calls"
                && e.to == "lab/extension/crash")
    );
    let b = imanari::context::extract(
        &p,
        &c,
        APP,
        "lab/action/peek_native",
        imanari::context::DEFAULT_MAX_BYTES,
    )
    .unwrap();
    assert!(b.markdown.contains("extension probe_native {"));
    assert!(b.markdown.contains("trusted in-process Rust"));
    assert!(!b.markdown.contains("read_to_string"));

    let mut changed = SOURCES.to_vec();
    changed.retain(|(n, _)| *n != "slugify");
    changed.push(("slugify", "pub fn slugify(t: String) -> String { t }\n"));
    let q = write("lab-hash2", APP, &changed);
    assert_ne!(attached(&q, APP).semantic_sha256, c.semantic_sha256);
}

#[test]
fn trust_widening_is_a_diff_and_extension_calls_are_outside_repair_scope() {
    let p = write("lab-scope", APP, SOURCES);
    let base = attached(&p, APP);
    let native = APP.replace(
        "extension slugify {\n    returns = Text;",
        "extension slugify {\n    isolation = native;\n    returns = Text;",
    );
    let widened = attached(&p, &native);
    let d = imanari::diff::diff(&base, &widened);
    let change = d["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["node"] == "lab/extension/slugify")
        .expect("isolation change listed");
    assert_eq!(change["category"], "trust");
    assert!(change["detail"].as_str().unwrap().contains("widened"));
    assert!(
        change["affected"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a == "lab/action/save")
    );

    let allowed = vec!["save".to_string()];
    let err = imanari::patch::check_scope(&base, &widened, &allowed).unwrap_err();
    assert_eq!(err.code, "PATCH_SCOPE_VIOLATION");
    let calls = attached(
        &p,
        &APP.replace(
            "label: slugify(@input.label)",
            "label: probe_native(@input.label)",
        ),
    );
    let err = imanari::patch::check_scope(&base, &calls, &allowed).unwrap_err();
    assert_eq!(
        err.code, "PATCH_SCOPE_VIOLATION",
        "a new call changes the contract effects"
    );
    let same_call = attached(
        &p,
        &APP.replace(
            "label: slugify(@input.label)",
            "label: slugify(\"Fixed title\")",
        ),
    );
    assert_eq!(
        imanari::patch::check_scope(&base, &same_call, &allowed).unwrap(),
        ["lab/action/save"]
    );
    let dropped = attached(
        &p,
        &APP.replace("label: slugify(@input.label)", "label: @input.label"),
    );
    assert_eq!(
        imanari::patch::check_scope(&base, &dropped, &allowed)
            .unwrap_err()
            .code,
        "PATCH_SCOPE_VIOLATION",
        "dropping a call changes the declared errors and effects"
    );
    let err = imanari::patch::classify_path("extensions/slugify.rs", "lab.nr").unwrap_err();
    assert_eq!(err.code, "PATCH_PATH_FORBIDDEN");
}

#[test]
fn sandboxed_extensions_get_no_host_access_and_native_ones_are_trusted() {
    let dir = scratch("lab-run");
    let secret = dir.join("secret.txt");
    std::fs::write(&secret, "top secret line\n").unwrap();
    let secret = secret.to_string_lossy().into_owned();
    let (app, a, _) = app_with_sessions(lab(), &dir.join("app.db"), &[]);
    let port = app.port;

    let (status, body) = post(
        port,
        &a,
        "save",
        json!({ "label": "Hello  Big World" }),
        "s1",
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["label"], "hello-big-world");

    let (status, body) = post(port, &a, "peek", json!({ "path": secret }), "p1");
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["label"], "denied");
    let (status, body) = post(port, &a, "peek_native", json!({ "path": secret }), "p2");
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["label"], "top secret line");

    let (status, body) = post(port, &a, "work", json!({ "n": 1000 }), "w1");
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["tag"], "00000000-0000-4000-8000-000000000001");
    assert_eq!(body["data"]["label"], "work");
    assert_eq!(items(port, &a), 4);

    for (n, key, status, code) in [
        (100_000_000, "w2", 500, "EXTENSION_FAILED"),
        (7, "w3", 500, "EXTENSION_FAILED"),
        (8, "w4", 500, "EXTENSION_FAILED"),
        (9, "w5", 422, "OUT_OF_RANGE"),
    ] {
        let (got, body) = post(port, &a, "work", json!({ "n": n }), key);
        assert_eq!(got, status, "n = {n}: {body}");
        assert_eq!(body["error"]["code"], code, "n = {n}");
        assert!(!body.to_string().contains("panicked"), "{body}");
    }
    assert_eq!(items(port, &a), 4, "failed extension calls write nothing");
    let (status, _) = post(port, &a, "save", json!({ "label": "still up" }), "s2");
    assert_eq!(status, 200, "the server survives a native panic");
}

#[test]
fn bookmarks_example_compiles_formats_and_passes_its_protected_test() {
    let (c, warnings) = imanari::compile(BOOKMARKS, "bookmarks.nr").expect("compiles");
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(
        imanari::format_source(BOOKMARKS, "bookmarks.nr").unwrap(),
        BOOKMARKS
    );
    assert_eq!(c.app.extensions.len(), 2);
    let built = example("bookmarks");
    let tests = imanari::testrun::load_protected(&built.project.dir).unwrap();
    let run_dir = built.project.dir.join(".nari/test-run");
    let run = imanari::testrun::run_all(
        &built.compiled,
        &tests,
        &imanari::testrun::RunOptions {
            binary: &built.binary,
            cwd: &built.project.dir,
            run_dir: &run_dir,
            wrapper: Vec::new(),
        },
        true,
    )
    .unwrap();
    let failed: Vec<_> = run.results.iter().filter(|r| !r.passed).collect();
    assert!(failed.is_empty(), "{failed:#?}");
}

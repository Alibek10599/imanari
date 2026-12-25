mod common;

use imanari::diag::Diagnostic;
use imanari::{compile, format_source, ir};

const FIXTURE: &str = include_str!("../examples/fieldwork/fieldwork.nr");
const FILE: &str = "fieldwork.nr";

fn errors(src: &str) -> Vec<Diagnostic> {
    match compile(src, FILE) {
        Ok((_, warnings)) => panic!("expected errors, compiled with warnings {warnings:?}"),
        Err(d) => d,
    }
}

fn mutate(from: &str, to: &str) -> String {
    assert!(FIXTURE.contains(from), "fixture lacks {from:?}");
    FIXTURE.replacen(from, to, 1)
}

#[test]
fn oidc_identity_compiles_with_https_or_loopback_issuers() {
    for issuer in ["https://accounts.example.com", "http://127.0.0.1:8081"] {
        let src = mutate(
            "mode = local_dev;",
            &format!("mode = oidc;\n    issuer = \"{issuer}\";\n    client_id = \"tasks\";"),
        );
        let (c, warnings) = compile(&src, FILE).expect("oidc fixture compiles");
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(c.app.identity.issuer.as_deref(), Some(issuer));
        assert_eq!(c.app.identity.client_id.as_deref(), Some("tasks"));
    }
}

#[test]
fn fixture_checks_without_diagnostics() {
    let (c, warnings) = compile(FIXTURE, FILE).expect("fixture compiles");
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(c.app.name, "fieldwork");
    let ids: Vec<&str> = c.graph.nodes.iter().map(|n| n.id.as_str()).collect();
    for id in [
        "fieldwork/action/complete_task",
        "fieldwork/entity/Task/field/revision",
        "fieldwork/screen/tasks/list/task_list/button/complete",
        "fieldwork/identity/development",
    ] {
        assert!(ids.contains(&id), "missing node {id}");
    }
    let has = |from: &str, role: &str, to: &str| {
        c.graph
            .edges
            .iter()
            .any(|e| e.from == from && e.role == role && e.to == to)
    };
    assert!(has(
        "fieldwork/action/complete_task",
        "writes",
        "fieldwork/entity/Task"
    ));
    assert!(has(
        "fieldwork/screen/tasks",
        "queries",
        "fieldwork/action/list_tasks"
    ));
    assert!(has(
        "fieldwork/identity/development",
        "authenticates",
        "fieldwork/action/create_task"
    ));
    assert!(has(
        "fieldwork/runtime/local",
        "configures",
        "fieldwork/artifact/backend"
    ));
    assert!(has(
        "fieldwork/recovery/backend_process",
        "recovers",
        "fieldwork/artifact/backend"
    ));
    assert!(has(
        "fieldwork/repair/local_candidate",
        "may_edit",
        "fieldwork/action/complete_task"
    ));
}

#[test]
fn fixture_is_formatter_fixed_point() {
    assert_eq!(format_source(FIXTURE, FILE).unwrap(), FIXTURE);
}

#[test]
fn formatting_preserves_comments_and_semantics() {
    let messy: String = FIXTURE
        .lines()
        .map(|l| l.trim_start())
        .collect::<Vec<_>>()
        .join("\n")
        .replace(
            "set = { completed: true };",
            "set = {completed:true,} ; // keep me",
        )
        .replace("targets = [web];", "targets=[ web , ];\n\n\n// floating\n")
        .replace("imanari \"0.1\";", "imanari \"0.1\";\n// leading");
    let formatted = format_source(&messy, FILE).unwrap();
    assert_eq!(
        format_source(&formatted, FILE).unwrap(),
        formatted,
        "idempotent"
    );
    for comment in [
        "// keep me",
        "// floating",
        "// id and revision",
        "// leading",
    ] {
        assert!(formatted.contains(comment), "lost {comment}");
    }
    assert!(formatted.contains("set = { completed: true }; // keep me"));
    let a = compile(&messy, FILE).unwrap().0;
    let b = compile(&formatted, FILE).unwrap().0;
    assert_eq!(a.semantic_sha256, b.semantic_sha256);
    assert_eq!(ir::to_json(&a.app), ir::to_json(&b.app));
    assert_ne!(a.source_sha256, b.source_sha256);
}

#[test]
fn canonical_outputs_are_deterministic() {
    let a = compile(FIXTURE, FILE).unwrap().0;
    let b = compile(FIXTURE, FILE).unwrap().0;
    assert_eq!(ir::canonical(&a.ir_json()), ir::canonical(&b.ir_json()));
    let commented = FIXTURE.replace("app fieldwork {", "// extra\napp fieldwork {");
    let c = compile(&commented, FILE).unwrap().0;
    assert_eq!(a.semantic_sha256, c.semantic_sha256);
    assert_eq!(a.graph_sha256, c.graph_sha256);
    assert_ne!(a.source_sha256, c.source_sha256);
    let json = ir::canonical(&a.ir_json());
    assert!(!json.contains("/Users/") && !json.contains("\"timestamp"));
}

#[test]
fn reordering_declarations_keeps_semantic_hash() {
    let a = compile(FIXTURE, FILE).unwrap().0;
    let block = "  action list_tasks {\n    kind = list;\n    entity = Task;\n    access = signed_in;\n  }\n\n";
    let moved = FIXTURE.replacen(block, "", 1).replacen(
        "  screen tasks {",
        &format!("{block}  screen tasks {{"),
        1,
    );
    assert_ne!(moved, FIXTURE);
    assert_eq!(
        compile(&moved, FILE).unwrap().0.semantic_sha256,
        a.semantic_sha256
    );
}

fn expect(src: &str, code: &str, span_text: Option<&str>) {
    let ds = errors(src);
    let d = ds
        .iter()
        .find(|d| d.code == code)
        .unwrap_or_else(|| panic!("expected {code}, got {ds:#?}"));
    assert!(d.line > 0 && d.column > 0, "{d:?}");
    assert!(d.span.end <= src.len() && d.span.start <= d.span.end);
    if let Some(t) = span_text {
        assert_eq!(&src[d.span.start..d.span.end], t, "span of {code}");
    }
}

#[test]
fn rejects_invalid_programs_with_useful_spans() {
    let cases: Vec<(String, &str, Option<&str>)> = vec![
        (
            mutate("query = list_tasks;", "query = list_taskz;"),
            "E_UNRESOLVED",
            Some("list_taskz"),
        ),
        (
            mutate("submit = create_task;", "submit = nope;"),
            "E_UNRESOLVED",
            Some("nope"),
        ),
        (
            mutate(
                "action list_tasks {",
                "action list_tasks {}\n  action list_tasks {",
            ),
            "E_DUPLICATE",
            Some("list_tasks"),
        ),
        (
            mutate(
                "owner_field = owner;",
                "owner_field = owner;\n    colour = red;",
            ),
            "E_UNKNOWN_PROPERTY",
            Some("colour"),
        ),
        (
            mutate("form add_task {", "widget w {}\n    form add_task {"),
            "E_UNKNOWN_BLOCK",
            Some("widget"),
        ),
        (
            mutate("type = Bool;", "type = Boolean;"),
            "E_TYPE",
            Some("Boolean"),
        ),
        (
            mutate("title: @input.title,", "title: @input.titel,"),
            "E_UNRESOLVED",
            Some("@input.titel"),
        ),
        (
            mutate("title: @input.title,", "title: @item.title,"),
            "E_REFERENCE_SCOPE",
            Some("@item.title"),
        ),
        (
            mutate("source = @query.items;", "source = @query.rows;"),
            "E_REFERENCE",
            Some("@query.rows"),
        ),
        (
            mutate(
                "set = { completed: true };",
                "set = { completed: true, owner: @input.id };",
            ),
            "E_OWNER_REASSIGNMENT",
            Some("owner"),
        ),
        (
            mutate(
                "owner: @actor.id,",
                "owner: \"00000000-0000-4000-8000-000000000001\",",
            ),
            "E_OWNER_ASSIGNMENT",
            None,
        ),
        (
            mutate(
                "field owner {",
                "field id {\n      type = UUID;\n    }\n\n    field owner {",
            ),
            "E_RESERVED_FIELD",
            Some("id"),
        ),
        (
            mutate("set = { completed: true };", "set = { revision: 5 };"),
            "E_RESERVED_FIELD",
            Some("revision"),
        ),
        (
            mutate("targets = [web];", "targets = [web, desktop];"),
            "E_UNSUPPORTED_TARGET",
            Some("desktop"),
        ),
        (
            mutate("default = false;", "default = 1;"),
            "E_TYPE",
            Some("1"),
        ),
        (
            mutate(
                "title: @input.title,",
                "title: @input.title,\n      completed: @input.title,",
            ),
            "E_TYPE",
            Some("@input.title"),
        ),
        (
            mutate("set = { completed: true };", "set = {};"),
            "E_EMPTY_UPDATE",
            Some("{}"),
        ),
        (
            mutate("title: @input.title,\n", ""),
            "E_MISSING_ASSIGNMENT",
            None,
        ),
        (
            mutate("backoff_ms = [100, 500, 2000];", "backoff_ms = [100, 500];"),
            "E_RANGE",
            Some("[100, 500]"),
        ),
        (
            mutate("max_restarts = 3;", "max_restarts = 11;"),
            "E_RANGE",
            Some("11"),
        ),
        (
            mutate("route = \"/\";", "route = \"/../x\";"),
            "E_ROUTE",
            Some("\"/../x\""),
        ),
        (
            mutate("route = \"/\";", "route = \"/api/x\";"),
            "E_ROUTE",
            None,
        ),
        (
            mutate("database = \".nari/app.db\";", "database = \"../app.db\";"),
            "E_PATH",
            None,
        ),
        (
            mutate("bind = \"127.0.0.1\";", "bind = \"0.0.0.0\";"),
            "E_VALUE",
            Some("\"0.0.0.0\""),
        ),
        (
            mutate("automatic_release = false;", "automatic_release = true;").replace(
                "editable_actions = [complete_task];",
                "editable_actions = [];",
            ),
            "E_VALUE",
            Some("true"),
        ),
        (
            mutate("automatic_release = false;", "automatic_release = true;")
                .replace("max_attempts = 2;", "max_attempts = 0;"),
            "E_VALUE",
            Some("true"),
        ),
        (
            mutate("mode = local_dev;", "mode = saml;"),
            "E_UNSUPPORTED_FEATURE",
            Some("saml"),
        ),
        (
            mutate(
                "mode = local_dev;",
                "mode = oidc;\n    client_id = \"tasks\";",
            ),
            "E_MISSING_PROPERTY",
            None,
        ),
        (
            mutate(
                "mode = local_dev;",
                "mode = oidc;\n    issuer = \"http://idp.example.com\";\n    client_id = \"tasks\";",
            ),
            "E_VALUE",
            Some("\"http://idp.example.com\""),
        ),
        (
            mutate(
                "mode = local_dev;",
                "mode = oidc;\n    issuer = \"https://idp.example.com/?x=1\";\n    client_id = \"tasks\";",
            ),
            "E_VALUE",
            Some("\"https://idp.example.com/?x=1\""),
        ),
        (
            mutate(
                "mode = local_dev;",
                "mode = oidc;\n    issuer = \"https://idp.example.com\";\n    client_id = \"has space\";",
            ),
            "E_VALUE",
            Some("\"has space\""),
        ),
        (
            mutate(
                "mode = local_dev;",
                "mode = local_dev;\n    issuer = \"https://idp.example.com\";",
            ),
            "E_UNKNOWN_PROPERTY",
            Some("issuer"),
        ),
        (
            mutate(
                "kind = list;",
                "kind = list;\n\n    input limit {\n      type = Int;\n    }",
            ),
            "E_RESERVED_INPUT",
            Some("limit"),
        ),
        (
            mutate("kind = list;", "kind = delete;"),
            "E_UNSUPPORTED_FEATURE",
            Some("delete"),
        ),
        (
            mutate("runtime local {", "job nightly {}\n\n  runtime local {"),
            "E_UNSUPPORTED_FEATURE",
            Some("job"),
        ),
        (
            mutate(
                "      input title {\n        label = \"Task title\";\n        placeholder = \"What needs doing?\";\n      }\n",
                "",
            ),
            "E_MISSING_CONTROL",
            None,
        ),
        (
            mutate("revision: @item.revision,", ""),
            "E_MISSING_ARGUMENT",
            None,
        ),
        (
            mutate("id: @item.id,", "id: @item.title,"),
            "E_TYPE",
            Some("@item.title"),
        ),
        (
            mutate("action = complete_task;", "action = create_task;"),
            "E_KIND",
            Some("create_task"),
        ),
        (
            mutate(
                "editable_actions = [complete_task];",
                "editable_actions = [list_tasks];",
            ),
            "E_KIND",
            Some("list_tasks"),
        ),
        (
            mutate("identity development {\n    mode = local_dev;\n  }\n", ""),
            "E_MISSING_BLOCK",
            None,
        ),
        (
            mutate("imanari \"0.1\";", "imanari \"0.2\";"),
            "E_UNSUPPORTED_VERSION",
            Some("\"0.2\""),
        ),
        (
            mutate("max_length = 200;", "max_length = 2.5;"),
            "E_INTEGER",
            None,
        ),
        (
            mutate("max_length = 200;", "max_length = 9007199254740992;"),
            "E_INTEGER",
            Some("9007199254740992"),
        ),
        (
            mutate("arguments = {", "arguments = {\n          id: @item.id,"),
            "E_DUPLICATE",
            Some("id"),
        ),
        (
            mutate(
                "label = \"Mark complete\";",
                "label = \"Mark complete\";\n        label = \"again\";",
            ),
            "E_DUPLICATE",
            Some("label"),
        ),
        (
            mutate("title = \"My tasks\";", "title = \"My tasks;"),
            "E_STRING",
            None,
        ),
        (
            mutate("field title {", "field true {"),
            "E_RESERVED_WORD",
            Some("true"),
        ),
        (
            mutate(
                "min_length = 1;\n      max_length = 200;\n    }\n\n    field owner",
                "min_length = 300;\n      max_length = 200;\n    }\n\n    field owner",
            ),
            "E_RANGE",
            None,
        ),
    ];
    for (src, code, span) in cases {
        expect(&src, code, span);
    }
}

#[test]
fn enforces_parser_limits() {
    let big = format!("{FIXTURE}{}", " ".repeat(imanari::syntax::MAX_SOURCE));
    expect(&big, "E_LIMIT_SOURCE", None);
    let deep = mutate(
        "default = false;",
        &format!("default = {}0{};", "[".repeat(70), "]".repeat(70)),
    );
    expect(&deep, "E_LIMIT_DEPTH", None);
    let mut nested = String::new();
    for i in 0..70 {
        nested.push_str(&format!("field f{i} {{ "));
    }
    nested.push_str(&"} ".repeat(70));
    expect(
        &mutate(
            "owner_field = owner;",
            &format!("owner_field = owner; {nested}"),
        ),
        "E_LIMIT_DEPTH",
        None,
    );
    let many: String = (0..10_001).map(|i| format!("p{i} = 1;\n")).collect();
    expect(
        &mutate("owner_field = owner;", &many),
        "E_LIMIT_DECLARATIONS",
        None,
    );
}

#[test]
fn bounded_malformed_input_never_panics() {
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let alphabet = b"{}[]();=@.,:\"\\/ \n\tabz_09-";
    let bytes = FIXTURE.as_bytes();
    let mut rejected = 0;
    for _ in 0..3000 {
        let mut b = bytes.to_vec();
        for _ in 0..(1 + next() % 4) {
            let at = (next() as usize) % b.len();
            match next() % 3 {
                0 => {
                    b.remove(at);
                }
                1 => b.insert(at, alphabet[(next() as usize) % alphabet.len()]),
                _ => b[at] = alphabet[(next() as usize) % alphabet.len()],
            }
        }
        let Ok(src) = String::from_utf8(b) else {
            continue;
        };
        match compile(&src, FILE) {
            Ok(_) => {}
            Err(ds) => {
                rejected += 1;
                assert!(!ds.is_empty());
                for d in ds {
                    assert!(
                        d.span.start <= d.span.end && d.span.end <= src.len(),
                        "{d:?}"
                    );
                }
            }
        }
        if let Ok(f) = format_source(&src, FILE) {
            assert_eq!(
                format_source(&f, FILE).unwrap(),
                f,
                "fmt idempotent for {src}"
            );
        }
    }
    assert!(rejected > 1000);
}

#[test]
fn graph_matches_committed_snapshot() {
    let (c, _) = compile(FIXTURE, FILE).unwrap();
    let graph = ir::canonical(&ir::to_json(&c.graph)) + "\n";
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/snapshots/fieldwork.graph.json"
    );
    let snapshot = std::fs::read_to_string(path)
        .expect("committed snapshot; regenerate with `nari build` and copy .nari/graph.json");
    assert_eq!(graph, snapshot);
    assert_eq!(
        c.graph_sha256,
        ir::sha256_hex(ir::canonical_compact(&ir::to_json(&c.graph)).as_bytes())
    );
}

#[test]
fn init_creates_a_checked_project_and_never_overwrites() {
    let dir = common::scratch("init");
    let run = |args: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_nari"))
            .args(["--project", dir.to_str().unwrap()])
            .args(args)
            .output()
            .unwrap()
    };
    assert!(run(&["init", "demo_app"]).status.success());
    let src = std::fs::read_to_string(dir.join("demo_app/demo_app.nr")).unwrap();
    assert!(compile(&src, "demo_app.nr").is_ok());
    assert!(dir.join("demo_app/acceptance/complete_task.json").exists());
    let again = run(&["init", "demo_app"]);
    assert_eq!(again.status.code(), Some(3));
    assert_eq!(run(&["init", "Bad-Name"]).status.code(), Some(2));
}

#[test]
fn hello_example_compiles_and_is_formatted() {
    let src = include_str!("../examples/hello/hello.nr");
    let (c, warnings) = compile(src, "hello.nr").expect("hello compiles");
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(c.app.name, "hello");
    assert_eq!(format_source(src, "hello.nr").expect("hello formats"), src);
}

const COUNTER: &str = include_str!("../examples/counter/counter.nr");
const SET: &str = "set = { completed: true };";

fn with_set(set: &str) -> String {
    mutate(SET, set)
}

fn with_rule(rule: &str) -> String {
    mutate(SET, &format!("{SET}\n    {rule}"))
}

#[test]
fn counter_example_compiles_and_is_formatted() {
    let (c, warnings) = compile(COUNTER, "counter.nr").expect("counter compiles");
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(
        format_source(COUNTER, "counter.nr").expect("formats"),
        COUNTER
    );
    let add = c.app.action("add").unwrap();
    let names: Vec<&str> = add.rules.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["not_reached", "positive_step", "within_goal"]);
    for code in ["422 OUT_OF_RANGE", "422 RULE_FAILED"] {
        assert!(add.contract.errors.iter().any(|e| e == code), "{code}");
    }
    let create = c.app.action("create_counter").unwrap();
    assert!(
        !create
            .contract
            .errors
            .iter()
            .any(|e| e == "422 OUT_OF_RANGE")
    );
    let has = |from: &str, role: &str, to: &str| {
        c.graph
            .edges
            .iter()
            .any(|e| e.from == from && e.role == role && e.to == to)
    };
    assert!(has(
        "counter/action/add/require/within_goal",
        "reads_field",
        "counter/entity/Counter/field/goal"
    ));
    assert!(has(
        "counter/action/add/set/count",
        "reads_input",
        "counter/action/add/input/by"
    ));
}

#[test]
fn expressions_parse_with_precedence_and_format_canonically() {
    let messy = with_set(
        "set = { completed: !( @record.completed )&&( 1+2 )*3==9 // why\n || -(@input.revision) < - 4 };",
    );
    let formatted = format_source(&messy, FILE).expect("formats");
    assert!(
        formatted.contains(
            "completed: !@record.completed && (1 + 2) * 3 == 9 || -@input.revision < -4, // why"
        ),
        "{formatted}"
    );
    assert_eq!(format_source(&formatted, FILE).unwrap(), formatted);
    let hash = |src: &str| compile(src, FILE).unwrap().0.semantic_sha256;
    assert_eq!(hash(&messy), hash(&formatted));
    assert_eq!(
        hash(&with_set("set = { completed: 1 - (2 - 3) == 2 };")),
        hash(&with_set("set = { completed: 1-(2-3)==2 };"))
    );
    assert_ne!(
        hash(&with_set("set = { completed: 1 - (2 - 3) == 2 };")),
        hash(&with_set("set = { completed: 1 - 2 - 3 == 2 };"))
    );
    assert_eq!(
        hash(&with_set("set = { completed: (true) };")),
        hash(FIXTURE)
    );
}

#[test]
fn rules_keep_the_semantic_hash_when_reordered_and_count_as_input_use() {
    let a = "require a { check = @input.revision > 0; message = \"a\"; }";
    let b = "require b { check = !@record.completed; message = \"b\"; }";
    let (first, warnings) = compile(&with_rule(&format!("{a}\n    {b}")), FILE).unwrap();
    assert!(warnings.is_empty(), "{warnings:?}");
    let (second, _) = compile(&with_rule(&format!("{b}\n    {a}")), FILE).unwrap();
    assert_eq!(first.semantic_sha256, second.semantic_sha256);
    assert_ne!(
        first.semantic_sha256,
        compile(FIXTURE, FILE).unwrap().0.semantic_sha256
    );
}

#[test]
fn rejects_badly_typed_expressions_and_rules() {
    let rule = |body: &str| with_rule(&format!("require r {{ {body} }}"));
    let cases: Vec<(String, &str, Option<&str>)> = vec![
        (
            with_set("set = { completed: 1 + 1 };"),
            "E_TYPE",
            Some("1 + 1"),
        ),
        (
            with_set("set = { completed: @record.title };"),
            "E_TYPE",
            Some("@record.title"),
        ),
        (
            with_set("set = { completed: !@input.revision };"),
            "E_TYPE",
            Some("@input.revision"),
        ),
        (
            with_set("set = { completed: @input.id == \"nope\" };"),
            "E_TYPE",
            Some("\"nope\""),
        ),
        (
            with_set("set = { completed: @input.id == @input.revision };"),
            "E_TYPE",
            Some("@input.id == @input.revision"),
        ),
        (
            with_set("set = { completed: @record.title < @record.title };"),
            "E_TYPE",
            Some("@record.title"),
        ),
        (
            with_set("set = { completed: @record.nope == 1 };"),
            "E_UNKNOWN_FIELD",
            Some("@record.nope"),
        ),
        (
            with_set("set = { completed: @actor.id == @input.id };"),
            "E_REFERENCE_SCOPE",
            Some("@actor.id"),
        ),
        (
            with_set("set = { completed: done == done };"),
            "E_TYPE",
            Some("done"),
        ),
        (
            mutate("title: @input.title,", "title: @record.title,"),
            "E_REFERENCE_SCOPE",
            Some("@record.title"),
        ),
        (
            rule("check = @input.revision + 1; message = \"m\";"),
            "E_TYPE",
            Some("@input.revision + 1"),
        ),
        (rule("check = true;"), "E_MISSING_PROPERTY", None),
        (rule("message = \"m\";"), "E_MISSING_PROPERTY", None),
        (
            rule("check = true; message = \"m\"; severity = high;"),
            "E_UNKNOWN_PROPERTY",
            Some("severity"),
        ),
        (
            mutate(
                "kind = list;",
                "kind = list;\n    require r { check = true; message = \"m\"; }",
            ),
            "E_UNSUPPORTED_FEATURE",
            Some("r"),
        ),
        (
            with_set(&format!(
                "set = {{ completed: 1{} == 1 }};",
                " + 1".repeat(70)
            )),
            "E_LIMIT_DEPTH",
            None,
        ),
        (
            with_set(&format!("set = {{ completed: {}true }};", "!".repeat(70))),
            "E_LIMIT_DEPTH",
            None,
        ),
        (with_set("set = { completed: 1 = 1 };"), "E_SYNTAX", None),
        (with_set("set = { completed: (true };"), "E_SYNTAX", None),
    ];
    for (src, code, span) in cases {
        expect(&src, code, span);
    }
}

#[test]
fn rule_changes_are_behavior_diffs_and_outside_repair_scope() {
    let rule = |check: &str| {
        with_rule(&format!(
            "require open {{ check = {check}; message = \"Already done.\"; }}"
        ))
    };
    let (plain, _) = compile(FIXTURE, FILE).unwrap();
    let (base, _) = compile(&rule("!@record.completed"), FILE).unwrap();
    let (weakened, _) = compile(&rule("true"), FILE).unwrap();
    let d = imanari::diff::diff(&plain, &base);
    let added = d["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["node"] == "fieldwork/action/complete_task/require/open")
        .expect("the rule is listed");
    assert_eq!(added["category"], "behavior");
    assert_eq!(added["change"], "added");
    assert!(
        added["affected"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a == "fieldwork/action/complete_task")
    );

    let allowed = vec!["complete_task".to_string()];
    let err = imanari::patch::check_scope(&base, &weakened, &allowed).unwrap_err();
    assert_eq!(err.code, "PATCH_SCOPE_VIOLATION");
    let src = rule("!@record.completed").replace(SET, "set = { completed: !@record.completed };");
    let (computed, _) = compile(&src, FILE).unwrap();
    assert_eq!(
        imanari::patch::check_scope(&base, &computed, &allowed).unwrap(),
        ["fieldwork/action/complete_task"]
    );
}

fn with_canary(body: &str) -> String {
    mutate(
        "  recovery backend_process {",
        &format!("  canary guarded {{ {body} }}\n\n  recovery backend_process {{"),
    )
}

const CANARY: &str = "traffic_percent = 10; window_seconds = 300; min_requests = 100; max_server_error_increase = 1; max_rejection_increase = 5; max_latency_ratio_percent = 200;";

#[test]
fn canary_policy_is_bounded_reviewed_and_outside_repair_scope() {
    let (plain, _) = compile(FIXTURE, FILE).unwrap();
    let (base, _) = compile(&with_canary(CANARY), FILE).unwrap();
    let policy = base.app.canary.as_ref().unwrap();
    assert_eq!((policy.traffic_percent, policy.window_seconds), (10, 300));
    assert!(
        base.graph
            .edges
            .iter()
            .any(|e| e.from == "fieldwork/canary/guarded" && e.role == "gates")
    );
    assert_ne!(
        imanari::pipeline::policy_hash(&plain),
        imanari::pipeline::policy_hash(&base)
    );
    let formatted = format_source(&with_canary(CANARY), FILE).unwrap();
    assert_eq!(format_source(&formatted, FILE).unwrap(), formatted);
    assert!(formatted.contains("  canary guarded {\n    traffic_percent = 10;\n"));

    for (bad, code) in [
        (
            CANARY.replace("traffic_percent = 10", "traffic_percent = 51"),
            "E_RANGE",
        ),
        (
            CANARY.replace("window_seconds = 300", "window_seconds = 4"),
            "E_RANGE",
        ),
        (
            CANARY.replace("min_requests = 100", "min_requests = 0"),
            "E_RANGE",
        ),
        (
            CANARY.replace(
                "max_latency_ratio_percent = 200",
                "max_latency_ratio_percent = 99",
            ),
            "E_RANGE",
        ),
        (
            CANARY.replace("min_requests = 100;", ""),
            "E_MISSING_PROPERTY",
        ),
        (format!("{CANARY} promote = always;"), "E_UNKNOWN_PROPERTY"),
    ] {
        expect(&with_canary(&bad), code, None);
    }
    let twice = with_canary(CANARY).replace(
        "  recovery backend_process {",
        &format!("  canary second {{ {CANARY} }}\n\n  recovery backend_process {{"),
    );
    expect(&twice, "E_DUPLICATE", None);

    let d = imanari::diff::diff(&plain, &base);
    let added = d["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["node"] == "fieldwork/canary/guarded")
        .expect("the policy is listed");
    assert_eq!(added["category"], "release authority");

    let loosened = CANARY.replace("min_requests = 100", "min_requests = 1");
    let (weak, _) = compile(&with_canary(&loosened), FILE).unwrap();
    let allowed = vec!["complete_task".to_string()];
    let err = imanari::patch::check_scope(&base, &weak, &allowed).unwrap_err();
    assert_eq!(err.code, "PATCH_SCOPE_VIOLATION");
    let err = imanari::patch::check_scope(&base, &plain, &allowed).unwrap_err();
    assert_eq!(err.code, "PATCH_SCOPE_VIOLATION");
}

fn with_remedy(remedy: &str) -> String {
    mutate(
        "  recovery backend_process {",
        &format!(
            "  adapter ops {{\n    base_url = \"https://ops.example.com\";\n    operation clear {{ method = post; path = \"/clear\"; }}\n    operation tag {{ method = post; path = \"/tag\"; input label {{ type = Text; }} }}\n  }}\n\n  remedy unblock {{ {remedy} }}\n\n  recovery backend_process {{"
        ),
    )
}

const REMEDY: &str = "on = [signal, exit]; adapter = ops; operation = clear; max_uses = 2; window_seconds = 600; verify_seconds = 30; compensation = none;";

#[test]
fn remedies_are_declared_bounded_and_outside_repair_scope() {
    let (plain, _) = compile(FIXTURE, FILE).unwrap();
    let (base, _) = compile(&with_remedy(REMEDY), FILE).unwrap();
    let remedy = &base.app.remedies[0];
    assert_eq!(remedy.on, ["exit", "signal"]);
    assert_eq!(
        (remedy.adapter.as_str(), remedy.operation.as_str()),
        ("ops", "clear")
    );
    let edge = |role: &str, to: &str| {
        base.graph
            .edges
            .iter()
            .any(|e| e.from == "fieldwork/remedy/unblock" && e.role == role && e.to == to)
    };
    assert!(edge("sends", "fieldwork/adapter/ops/operation/clear"));
    assert!(edge("recovers", "fieldwork/artifact/backend"));
    assert_ne!(
        imanari::pipeline::policy_hash(&plain),
        imanari::pipeline::policy_hash(&base)
    );
    let formatted = format_source(&with_remedy(REMEDY), FILE).unwrap();
    assert_eq!(format_source(&formatted, FILE).unwrap(), formatted);

    for (bad, code) in [
        (REMEDY.replace("[signal, exit]", "[oom]"), "E_VALUE"),
        (REMEDY.replace("[signal, exit]", "[]"), "E_VALUE"),
        (
            REMEDY.replace("[signal, exit]", "[exit, exit]"),
            "E_DUPLICATE",
        ),
        (
            REMEDY.replace("adapter = ops", "adapter = pager"),
            "E_UNRESOLVED",
        ),
        (
            REMEDY.replace("operation = clear", "operation = wipe"),
            "E_UNRESOLVED",
        ),
        (
            REMEDY.replace("operation = clear", "operation = tag"),
            "E_UNSUPPORTED_FEATURE",
        ),
        (REMEDY.replace("max_uses = 2", "max_uses = 11"), "E_RANGE"),
        (
            REMEDY.replace("verify_seconds = 30", "verify_seconds = 0"),
            "E_RANGE",
        ),
        (
            REMEDY.replace("compensation = none", "compensation = automatic"),
            "E_UNSUPPORTED_FEATURE",
        ),
        (
            REMEDY.replace("compensation = none;", ""),
            "E_MISSING_PROPERTY",
        ),
    ] {
        expect(&with_remedy(&bad), code, None);
    }

    let d = imanari::diff::diff(&plain, &base);
    let added = d["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["node"] == "fieldwork/remedy/unblock")
        .expect("the remedy is listed");
    assert_eq!(added["category"], "recovery authority");

    let wider = REMEDY.replace("max_uses = 2", "max_uses = 10");
    let (wide, _) = compile(&with_remedy(&wider), FILE).unwrap();
    let allowed = vec!["complete_task".to_string()];
    let err = imanari::patch::check_scope(&base, &wide, &allowed).unwrap_err();
    assert_eq!(err.code, "PATCH_SCOPE_VIOLATION");
}

fn with_mobile(targets: &str, block: &str) -> String {
    mutate("targets = [web];", &format!("targets = [{targets}];")).replacen(
        "  recovery backend_process {",
        &format!("{block}\n\n  recovery backend_process {{"),
        1,
    )
}

const OFFLINE: &str =
    "offline complete_task { max_queued = 20; max_age_seconds = 3600; on_conflict = discard; }";

const CACHE: &str = "cache list_tasks { max_age_seconds = 600; }";

fn mobile(body: &str) -> String {
    format!("  mobile clients {{ contract_version = 2; min_client_version = 1; {body} }}")
}

#[test]
fn mobile_clients_are_versioned_explicit_about_offline_and_outside_repair_scope() {
    let (plain, _) = compile(FIXTURE, FILE).unwrap();
    let src = with_mobile("android, web, ios", &mobile(OFFLINE));
    let (base, _) = compile(&src, FILE).unwrap();
    assert_eq!(base.app.targets, ["web", "ios", "android"]);
    let policy = base.app.mobile.as_ref().unwrap();
    assert_eq!((policy.contract_version, policy.min_client_version), (2, 1));
    assert_eq!(policy.offline[0].action, "complete_task");
    let edge = |from: &str, role: &str| {
        base.graph
            .edges
            .iter()
            .any(|e| e.from == from && e.role == role)
    };
    assert!(edge("fieldwork/mobile/clients", "versions"));
    assert!(edge(
        "fieldwork/mobile/clients/offline/complete_task",
        "queues"
    ));
    assert_ne!(
        imanari::pipeline::policy_hash(&plain),
        imanari::pipeline::policy_hash(&base)
    );
    let formatted = format_source(&src, FILE).unwrap();
    assert_eq!(format_source(&formatted, FILE).unwrap(), formatted);
    assert!(formatted.contains("    offline complete_task {\n      max_queued = 20;\n"));

    let contract = imanari::contract::of(&base.app);
    assert_eq!(contract["version"], 2);
    assert_eq!(contract["actions"]["create_task"]["idempotency_key"], true);
    assert_eq!(contract["actions"]["list_tasks"]["returns"], "page");
    assert_eq!(
        contract["entities"]["Task"]["fields"]["title"]["name"],
        "Text"
    );

    let (cached, _) = compile(
        &with_mobile("web, ios, android", &mobile(&format!("{OFFLINE} {CACHE}"))),
        FILE,
    )
    .unwrap();
    let kept = &cached.app.mobile.as_ref().unwrap().cache;
    assert_eq!(
        (kept[0].action.as_str(), kept[0].max_age_seconds),
        ("list_tasks", 600)
    );
    assert!(
        cached.graph.edges.iter().any(|e| {
            e.from == "fieldwork/mobile/clients/cache/list_tasks" && e.role == "caches"
        })
    );
    assert_ne!(
        imanari::pipeline::policy_hash(&base),
        imanari::pipeline::policy_hash(&cached)
    );
    assert_eq!(
        imanari::contract::of(&cached.app),
        contract,
        "a cache policy is not part of the API contract"
    );
    let generated = imanari::mobile::files(&cached.app, &cached.source_sha256);
    assert!(
        generated["ios/Sources/FieldworkClient/Api.swift"].contains("cache: [\"list_tasks\": 600]")
    );
    assert!(
        generated["android/src/main/kotlin/nari/fieldwork/Api.kt"]
            .contains("cache = mapOf(\"list_tasks\" to 600L)")
    );

    let cases = [
        (
            with_mobile(
                "web, ios",
                &mobile(&CACHE.replace("list_tasks", "complete_task")),
            ),
            "E_KIND",
        ),
        (
            with_mobile("web, ios", &mobile(&CACHE.replace("list_tasks", "nope"))),
            "E_UNRESOLVED",
        ),
        (
            with_mobile("web, ios", &mobile(&format!("{CACHE} {CACHE}"))),
            "E_DUPLICATE",
        ),
        (
            with_mobile("web, ios", &mobile(&CACHE.replace("600", "5"))),
            "E_RANGE",
        ),
        (with_mobile("web, ios", ""), "E_MISSING_BLOCK"),
        (with_mobile("web", &mobile("")), "E_VALUE"),
        (with_mobile("ios", &mobile("")), "E_VALUE"),
        (with_mobile("web, ios, ios", &mobile("")), "E_DUPLICATE"),
        (with_mobile("web, watch", &mobile("")), "E_VALUE"),
        (
            with_mobile(
                "web, ios",
                "  mobile clients { contract_version = 1; min_client_version = 2; }",
            ),
            "E_RANGE",
        ),
        (
            with_mobile(
                "web, ios",
                "  mobile clients { contract_version = 0; min_client_version = 0; }",
            ),
            "E_RANGE",
        ),
        (
            with_mobile(
                "web, ios",
                &mobile(&OFFLINE.replace("complete_task", "nope")),
            ),
            "E_UNRESOLVED",
        ),
        (
            with_mobile(
                "web, ios",
                &mobile(&OFFLINE.replace("complete_task", "list_tasks")),
            ),
            "E_KIND",
        ),
        (
            with_mobile("web, ios", &mobile(&format!("{OFFLINE} {OFFLINE}"))),
            "E_DUPLICATE",
        ),
        (
            with_mobile("web, ios", &mobile(&OFFLINE.replace("discard", "merge"))),
            "E_UNSUPPORTED_FEATURE",
        ),
        (
            with_mobile(
                "web, ios",
                &mobile(&OFFLINE.replace("max_queued = 20", "max_queued = 0")),
            ),
            "E_RANGE",
        ),
        (
            with_mobile(
                "web, ios",
                &mobile(&OFFLINE.replace("on_conflict = discard;", "")),
            ),
            "E_MISSING_PROPERTY",
        ),
        (
            with_mobile(
                "web, ios",
                &format!(
                    "{}\n  mobile again {{ contract_version = 1; min_client_version = 1; }}",
                    mobile("")
                ),
            ),
            "E_DUPLICATE",
        ),
    ];
    for (bad, code) in cases {
        expect(&bad, code, None);
    }

    let d = imanari::diff::diff(&plain, &base);
    let added = d["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["node"] == "fieldwork/mobile/clients")
        .expect("the policy is listed");
    assert_eq!(added["category"], "client compatibility");

    let (loosened, _) = compile(
        &with_mobile(
            "web, ios, android",
            &mobile(&OFFLINE.replace("max_queued = 20", "max_queued = 900")),
        ),
        FILE,
    )
    .unwrap();
    let allowed = vec!["complete_task".to_string()];
    let err = imanari::patch::check_scope(&base, &loosened, &allowed).unwrap_err();
    assert_eq!(err.code, "PATCH_SCOPE_VIOLATION");

    let files = imanari::mobile::files(&base.app, &base.source_sha256);
    let swift = &files["ios/Sources/FieldworkClient/Api.swift"];
    assert!(
        swift.contains("public struct TaskRecord: Codable, Identifiable, Equatable, Sendable {")
    );
    assert!(swift.contains("public func createTask(title: String) async throws -> TaskRecord {"));
    assert!(swift.contains(
        "public func completeTask(id: String, revision: Int) async throws -> Sent<TaskRecord> {"
    ));
    assert!(swift.contains("\"complete_task\": OfflinePolicy(maxQueued: 20, maxAgeSeconds: 3600)"));
    let kotlin = &files["android/src/main/kotlin/nari/fieldwork/Api.kt"];
    assert!(kotlin.contains("suspend fun createTask(title: String): TaskRecord ="));
    assert!(
        kotlin.contains("suspend fun completeTask(id: String, revision: Long): Sent<TaskRecord> =")
    );
    assert!(kotlin.contains("const val CONTRACT_VERSION = 2"));
    assert!(
        files["ios/Sources/FieldworkClient/Screens.swift"]
            .contains("@MainActor\npublic struct TasksScreen: View {")
    );
    assert!(
        files["android/src/main/kotlin/nari/fieldwork/Screens.kt"]
            .contains("fun TasksScreen(app: NariApp, api: FieldworkApi) {")
    );
    assert_eq!(
        files["mobile/contract.json"],
        imanari::ir::canonical(&contract) + "\n"
    );
    assert!(imanari::mobile::files(&plain.app, &plain.source_sha256).is_empty());
    let (ios_only, _) = compile(&with_mobile("web, ios", &mobile("")), FILE).unwrap();
    let ios_files = imanari::mobile::files(&ios_only.app, &ios_only.source_sha256);
    assert!(ios_files.keys().all(|k| !k.starts_with("android/")));
    assert!(ios_files["ios/Sources/FieldworkClient/Api.swift"].contains("offline: [:]"));
}

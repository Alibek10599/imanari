mod common;

use common::*;
use imanari::launch::{Session, call};
use serde_json::{Value, json};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const OWNER: &str = "owner-token-for-workflow-tests";

fn compile(src: &str) -> Result<imanari::ir::Compiled, Vec<String>> {
    imanari::compile(src, "chores.nr")
        .map(|(c, _)| c)
        .map_err(|ds| ds.iter().map(|d| d.code.clone()).collect())
}

fn chores() -> &'static Built {
    static BUILT: OnceLock<Built> = OnceLock::new();
    BUILT.get_or_init(|| build_as("chores", "chores.nr", &fast_chores()))
}

fn post(port: u16, s: &Session, action: &str, input: Value, key: &str) -> (u16, Value) {
    let r = call(port, Some(s), action, &input, Some(key)).unwrap();
    (r.status, r.json())
}

fn list(port: u16, s: &Session, action: &str) -> Vec<Value> {
    let r = call(port, Some(s), action, &json!({}), None).unwrap();
    r.json()["data"]["items"].as_array().unwrap().clone()
}

fn workflows(port: u16) -> Value {
    let r = imanari::http::request(
        port,
        "GET",
        "/_nari/metrics",
        &[("X-Nari-Owner", OWNER)],
        b"",
        Duration::from_secs(2),
    )
    .unwrap();
    assert_eq!(r.status, 200);
    r.json()["data"]["workflows"].clone()
}

fn wait_for(what: &str, timeout: Duration, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < timeout, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn rejects_bad_workflows() {
    let (c, warnings) = imanari::compile(CHORES, "chores.nr").expect("compiles");
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(imanari::format_source(CHORES, "chores.nr").unwrap(), CHORES);
    assert_eq!(c.app.workflows.len(), 1);
    let cases: Vec<(String, &str)> = vec![
        (CHORES.replace("on = add_chore;", "on = list_chores;"), "E_KIND"),
        (CHORES.replace("on = add_chore;", "on = nope;"), "E_UNRESOLVED"),
        (
            CHORES.replace("keep_finished_days = 30;", "keep_finished_days = 0;"),
            "E_RANGE",
        ),
        (CHORES.replace("run = remind;", "run = remind_all;"), "E_UNRESOLVED"),
        (
            CHORES.replace("        revision: @event.revision,\n", ""),
            "E_MISSING_ARGUMENT",
        ),
        (
            CHORES.replace("revision: @event.revision,", "revision: @event.title,"),
            "E_TYPE",
        ),
        (
            CHORES.replace("revision: @event.revision,", "revision: @record.revision,"),
            "E_REFERENCE_SCOPE",
        ),
        (
            CHORES.replace("check = !@record.done;", "check = !@event.done;"),
            "E_REFERENCE_SCOPE",
        ),
        (
            CHORES.replace("title: @event.title,", "title: @event.colour,"),
            "E_UNKNOWN_FIELD",
        ),
        (
            CHORES.replace(
                "wait_seconds = 3600;",
                "wait_seconds = 3600;\n      run = remind;",
            ),
            "E_STEP",
        ),
        (CHORES.replace("wait_seconds = 3600;", ""), "E_MISSING_PROPERTY"),
        (
            CHORES.replace("wait_seconds = 3600;", "wait_seconds = 0;"),
            "E_RANGE",
        ),
        (
            CHORES.replace(
                "    step log {\n      run = log_reminder;\n      arguments = {\n        chore: @event.id,\n        title: @event.title,\n      };\n    }\n",
                "    step log {\n      wait_seconds = 5;\n    }\n",
            ),
            "E_STEP",
        ),
        (
            CHORES
                .replace("run = log_reminder;", "run = add_chore;")
                .replace("        chore: @event.id,\n", ""),
            "E_CYCLE",
        ),
    ];
    for (src, want) in cases {
        let got = compile(&src).err().unwrap_or_default();
        assert!(got.iter().any(|c| c == want), "wanted {want}, got {got:?}");
    }
}

#[test]
fn workflows_shape_contracts_graph_diff_and_repair_scope() {
    let c = compile(CHORES).unwrap();
    let w = &c.app.workflows[0];
    assert_eq!(w.on, "add_chore");
    assert_eq!(w.version.len(), 64);
    let names: Vec<&str> = w.steps.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        names,
        ["pause", "flag", "log"],
        "steps keep declaration order"
    );
    assert!(
        c.app
            .action("add_chore")
            .unwrap()
            .contract
            .effects
            .iter()
            .any(|e| e == "starts:remind_later")
    );
    let edge = |from: &str, role: &str, to: &str| {
        c.graph
            .edges
            .iter()
            .any(|e| e.from == from && e.role == role && e.to == to)
    };
    assert!(edge(
        "chores/action/add_chore",
        "starts",
        "chores/workflow/remind_later"
    ));
    assert!(edge(
        "chores/workflow/remind_later/step/flag",
        "runs",
        "chores/action/remind"
    ));
    assert!(edge(
        "chores/workflow/remind_later/step/log",
        "reads_field",
        "chores/entity/Chore/field/title"
    ));

    let slower = compile(&CHORES.replace("wait_seconds = 3600;", "wait_seconds = 60;")).unwrap();
    assert_ne!(slower.app.workflows[0].version, w.version);
    let d = imanari::diff::diff(&c, &slower);
    let changes = d["changes"].as_array().unwrap();
    let version = changes
        .iter()
        .find(|ch| ch["node"] == "chores/workflow/remind_later")
        .expect("workflow version change listed");
    assert_eq!(version["category"], "behavior");
    assert!(
        version["detail"]
            .as_str()
            .unwrap()
            .contains("left for a backend that still runs it")
    );
    assert!(
        changes
            .iter()
            .any(|ch| ch["node"] == "chores/workflow/remind_later/step/pause")
    );
    assert_eq!(
        imanari::patch::check_scope(&c, &slower, &["remind".to_string()])
            .unwrap_err()
            .code,
        "PATCH_SCOPE_VIOLATION"
    );

    let dir = scratch("chores-context");
    std::fs::write(dir.join("chores.nr"), CHORES).unwrap();
    let p = imanari::Project::locate(Some(dir)).unwrap();
    let b = imanari::context::extract(
        &p,
        &c,
        CHORES,
        "chores/action/remind",
        imanari::context::DEFAULT_MAX_BYTES,
    )
    .unwrap();
    assert!(b.markdown.contains("run = remind;"), "{}", b.markdown);
}

#[test]
fn workflows_wait_run_actions_as_the_actor_and_stop_on_conflicts() {
    let dir = scratch("chores-run");
    let (app, a, b) = app_with_sessions(
        chores(),
        &dir.join("app.db"),
        &[("NARI_OWNER_TOKEN", OWNER)],
    );
    let port = app.port;

    let (status, body) = post(
        port,
        &a,
        "add_chore",
        json!({ "title": "Water plants" }),
        "c1",
    );
    assert_eq!(status, 200, "{body}");
    let id = body["data"]["id"].as_str().unwrap().to_string();
    let (status, _) = post(
        port,
        &a,
        "add_chore",
        json!({ "title": "Water plants" }),
        "c1",
    );
    assert_eq!(status, 200);
    assert_eq!(
        workflows(port)["current"]["remind_later"]["running"],
        1,
        "a replay starts nothing"
    );

    let (status, body) = post(port, &a, "add_chore", json!({ "title": "Fix shelf" }), "c2");
    assert_eq!(status, 200, "{body}");
    let raced = body["data"]["id"].as_str().unwrap().to_string();
    let (status, body) = post(
        port,
        &a,
        "finish",
        json!({ "id": raced, "revision": 1 }),
        "f1",
    );
    assert_eq!(status, 200, "{body}");

    wait_for("both instances to settle", Duration::from_secs(10), || {
        workflows(port)["current"]["remind_later"]["running"] == 0
    });
    assert_eq!(
        workflows(port)["current"]["remind_later"],
        json!({ "running": 0, "done": 1, "failed": 1 })
    );

    let chores = list(port, &a, "list_chores");
    let watered = chores.iter().find(|c| c["id"] == id.as_str()).unwrap();
    assert_eq!(watered["reminded"], true);
    assert_eq!(watered["revision"], 2);
    let shelf = chores.iter().find(|c| c["id"] == raced.as_str()).unwrap();
    assert_eq!(
        shelf["reminded"], false,
        "a stale revision stops the workflow"
    );
    assert_eq!(shelf["done"], true);

    let reminders = list(port, &a, "list_reminders");
    assert_eq!(reminders.len(), 1);
    assert_eq!(reminders[0]["title"], "Water plants");
    assert_eq!(reminders[0]["chore"], id.as_str());
    assert!(
        list(port, &b, "list_reminders").is_empty(),
        "steps run as the trigger's actor"
    );
}

#[test]
fn a_step_that_crashes_after_commit_is_not_repeated_and_unknown_versions_wait() {
    let dir = scratch("chores-crash");
    let db = dir.join("app.db");
    let (mut app, a, _) = app_with_sessions(
        chores(),
        &db,
        &[
            ("NARI_OWNER_TOKEN", OWNER),
            ("NARI_FAULT", "crash_after_commit:remind"),
        ],
    );
    let port = app.port;
    let (status, body) = post(port, &a, "add_chore", json!({ "title": "Sweep" }), "c1");
    assert_eq!(status, 200, "{body}");
    let id = body["data"]["id"].as_str().unwrap().to_string();
    wait_for("the injected crash", Duration::from_secs(10), || {
        app.exited()
    });

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let pool = sqlx::SqlitePool::connect(&format!("sqlite://{}", db.display()))
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO \"_nari_workflows\" (\"id\", \"workflow\", \"version\", \"actor\", \"event\", \"step\", \"state\", \"attempts\", \"due_ms\", \"lease_ms\", \"error\", \"created_ms\", \"updated_ms\") VALUES ('old', 'remind_later', 'from-an-older-build', 'x', '{}', 1, 'running', 0, 0, 0, '', 0, 0)",
        )
        .execute(&pool)
        .await
        .unwrap();
        for (id, state) in [("aged-done", "done"), ("aged-failed", "failed")] {
            sqlx::query(
                "INSERT INTO \"_nari_workflows\" (\"id\", \"workflow\", \"version\", \"actor\", \"event\", \"step\", \"state\", \"attempts\", \"due_ms\", \"lease_ms\", \"error\", \"created_ms\", \"updated_ms\") VALUES (?1, 'remind_later', 'from-an-older-build', 'x', '{}', 1, ?2, 0, 0, 0, '', 0, 0)",
            )
            .bind(id)
            .bind(state)
            .execute(&pool)
            .await
            .unwrap();
        }
        pool.close().await;
    });

    let (app, a, _) = app_with_sessions(chores(), &db, &[("NARI_OWNER_TOKEN", OWNER)]);
    let port = app.port;
    wait_for(
        "the crashed instance to finish",
        Duration::from_secs(20),
        || workflows(port)["current"]["remind_later"]["done"] == 1,
    );
    let chore = list(port, &a, "list_chores")
        .into_iter()
        .find(|c| c["id"] == id.as_str())
        .unwrap();
    assert_eq!(
        chore["revision"], 2,
        "the retried step replayed its receipt"
    );
    assert_eq!(chore["reminded"], true);
    assert_eq!(list(port, &a, "list_reminders").len(), 1);
    let w = workflows(port);
    assert_eq!(w["current"]["remind_later"]["failed"], 0);
    assert_eq!(w["running_other_versions"], 1);
    let kept: Vec<String> = rt.block_on(async {
        let pool = sqlx::SqlitePool::connect(&format!("sqlite://{}", db.display()))
            .await
            .unwrap();
        let ids =
            sqlx::query_scalar("SELECT \"id\" FROM \"_nari_workflows\" WHERE \"id\" LIKE 'aged-%'")
                .fetch_all(&pool)
                .await
                .unwrap();
        pool.close().await;
        ids
    });
    assert_eq!(
        kept,
        ["aged-failed"],
        "only finished instances past keep_finished_days are deleted"
    );
}

#[test]
fn chores_example_passes_its_protected_test() {
    let built = example("chores");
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

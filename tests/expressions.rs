mod common;

use common::*;
use imanari::launch::{Session, call};
use serde_json::{Value, json};
use std::sync::{Arc, Barrier, OnceLock};

const MAX: i64 = 9_007_199_254_740_991;

fn counter() -> &'static Built {
    static BUILT: OnceLock<Built> = OnceLock::new();
    BUILT.get_or_init(|| example("counter"))
}

fn post(port: u16, s: &Session, action: &str, input: Value, key: &str) -> (u16, Value) {
    let r = call(port, Some(s), action, &input, Some(key)).unwrap();
    (r.status, r.json())
}

fn create(port: u16, s: &Session, goal: i64, key: &str) -> Value {
    let (status, body) = post(
        port,
        s,
        "create_counter",
        json!({ "label": "Laps", "goal": goal }),
        key,
    );
    assert_eq!(status, 200, "{body}");
    body["data"].clone()
}

fn stored(port: u16, s: &Session) -> Value {
    let r = call(port, Some(s), "list_counters", &json!({}), None).unwrap();
    r.json()["data"]["items"][0].clone()
}

#[test]
fn rules_and_computed_values_run_against_the_stored_record() {
    let dir = scratch("expressions");
    let (app, a, b) = app_with_sessions(counter(), &dir.join("app.db"), &[]);
    let port = app.port;

    let (status, body) = post(
        port,
        &a,
        "create_counter",
        json!({ "label": "Laps", "goal": 0 }),
        "c0",
    );
    assert_eq!(status, 422, "{body}");
    assert_eq!(body["error"]["code"], "RULE_FAILED");
    assert_eq!(body["error"]["rule"], "positive_goal");
    assert_eq!(body["error"]["message"], "The goal must be above zero.");
    assert!(
        stored(port, &a).is_null(),
        "a rejected insert stores nothing"
    );

    let c = create(port, &a, 3, "c1");
    let id = c["id"].clone();
    let (status, body) = post(
        port,
        &a,
        "add",
        json!({ "id": id, "revision": 1, "by": 2 }),
        "a1",
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["count"], 2);
    assert_eq!(body["data"]["reached"], false);

    let (status, body) = post(
        port,
        &a,
        "add",
        json!({ "id": id, "revision": 2, "by": 2 }),
        "a2",
    );
    assert_eq!(status, 422, "{body}");
    assert_eq!(body["error"]["rule"], "within_goal");
    let now = stored(port, &a);
    assert_eq!(
        (&now["count"], &now["revision"]),
        (&json!(2), &json!(2)),
        "a failed rule changes nothing"
    );

    let (status, body) = post(
        port,
        &a,
        "add",
        json!({ "id": id, "revision": 2, "by": 0 }),
        "a3",
    );
    assert_eq!(
        (status, &body["error"]["rule"]),
        (422, &json!("positive_step"))
    );

    let (status, body) = post(
        port,
        &a,
        "add",
        json!({ "id": id, "revision": 1, "by": 0 }),
        "a4",
    );
    assert_eq!(
        (status, &body["error"]["code"]),
        (409, &json!("REVISION_CONFLICT")),
        "a stale revision is reported before any rule"
    );
    let (status, _) = post(
        port,
        &b,
        "add",
        json!({ "id": id, "revision": 2, "by": 0 }),
        "b1",
    );
    assert_eq!(status, 404, "another user learns nothing from rules");

    let last = json!({ "id": id, "revision": 2, "by": 1 });
    let (status, body) = post(port, &a, "add", last.clone(), "a5");
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["count"], 3);
    assert_eq!(body["data"]["reached"], true);
    let (status, replay) = post(port, &a, "add", last, "a5");
    assert_eq!(
        status, 200,
        "a retry returns its receipt, not a rule failure"
    );
    assert_eq!(replay["data"], body["data"]);
    let (status, body) = post(
        port,
        &a,
        "add",
        json!({ "id": id, "revision": 3, "by": 1 }),
        "a6",
    );
    assert_eq!(
        (status, &body["error"]["rule"]),
        (422, &json!("not_reached"))
    );
}

#[test]
fn arithmetic_outside_the_safe_range_is_an_error_not_a_wrap() {
    let dir = scratch("expressions-range");
    let (app, a, _) = app_with_sessions(counter(), &dir.join("app.db"), &[]);
    let port = app.port;
    let c = create(port, &a, MAX, "c1");
    let id = c["id"].clone();
    let (status, body) = post(
        port,
        &a,
        "add",
        json!({ "id": id, "revision": 1, "by": MAX - 1 }),
        "a1",
    );
    assert_eq!(status, 200, "{body}");
    let (status, body) = post(
        port,
        &a,
        "add",
        json!({ "id": id, "revision": 2, "by": 2 }),
        "a2",
    );
    assert_eq!(status, 422, "{body}");
    assert_eq!(body["error"]["code"], "OUT_OF_RANGE");
    assert_eq!(stored(port, &a)["count"], json!(MAX - 1));
}

#[test]
fn concurrent_computed_updates_do_not_lose_an_increment() {
    let dir = scratch("expressions-race");
    let (app, a, _) = app_with_sessions(counter(), &dir.join("app.db"), &[]);
    let port = app.port;
    let c = create(port, &a, 100, "c1");
    let id = c["id"].clone();
    let n = 8;
    let barrier = Arc::new(Barrier::new(n));
    let handles: Vec<_> = (0..n)
        .map(|i| {
            let (barrier, a, id) = (barrier.clone(), a.clone(), id.clone());
            std::thread::spawn(move || {
                barrier.wait();
                post(
                    port,
                    &a,
                    "add",
                    json!({ "id": id, "revision": 1, "by": 1 }),
                    &format!("race-{i}"),
                )
                .0
            })
        })
        .collect();
    let statuses: Vec<u16> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(
        statuses.iter().filter(|s| **s == 200).count(),
        1,
        "{statuses:?}"
    );
    assert_eq!(
        statuses.iter().filter(|s| **s == 409).count(),
        n - 1,
        "{statuses:?}"
    );
    assert_eq!(stored(port, &a)["count"], 1);
}

#[test]
fn generated_and_protected_checks_pass_for_an_app_with_rules() {
    let b = counter();
    let tests = imanari::testrun::load_protected(&b.project.dir).unwrap();
    assert_eq!(tests.len(), 1);
    let run_dir = scratch("expressions-checks");
    let run = imanari::testrun::run_all(
        &b.compiled,
        &tests,
        &imanari::testrun::RunOptions {
            binary: &b.binary,
            cwd: &b.project.dir,
            run_dir: &run_dir,
            wrapper: Vec::new(),
        },
        true,
    )
    .unwrap();
    let failed: Vec<_> = run.results.iter().filter(|r| !r.passed).collect();
    assert!(failed.is_empty(), "{failed:#?}");
    assert!(
        run.results
            .iter()
            .any(|r| r.name == "add: another user cannot update the record")
    );
}

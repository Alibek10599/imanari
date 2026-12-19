mod common;

use common::*;
use imanari::launch::{Session, call};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Barrier};

struct Cluster {
    bin: PathBuf,
    data: PathBuf,
    dir: PathBuf,
    port: u16,
}

fn pg_bin() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("NARI_PG_BIN") {
        return Some(PathBuf::from(dir));
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    if let Some(dir) = std::env::split_paths(&path).find(|d| d.join("initdb").is_file()) {
        return Some(dir);
    }
    let mut found: Vec<PathBuf> = ["/opt/homebrew/opt", "/usr/local/opt", "/usr/lib/postgresql"]
        .iter()
        .flat_map(|root| std::fs::read_dir(root).into_iter().flatten().flatten())
        .map(|e| e.path().join("bin"))
        .filter(|b| b.join("initdb").is_file())
        .collect();
    found.sort();
    found.pop()
}

fn run(bin: &Path, args: &[&str]) {
    let out = Command::new(bin).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "{} {args:?} failed: {}",
        bin.display(),
        String::from_utf8_lossy(&out.stderr)
    );
}

impl Cluster {
    fn start(name: &str, tls: bool) -> Option<Cluster> {
        let Some(bin) = pg_bin() else {
            assert!(
                std::env::var_os("NARI_REQUIRE_POSTGRES").is_none(),
                "NARI_REQUIRE_POSTGRES is set but initdb was not found"
            );
            eprintln!("POSTGRES_UNAVAILABLE: initdb not found; set NARI_PG_BIN to run this test");
            return None;
        };
        let dir = scratch(name);
        let data = dir.join("pg");
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let data_s = data.to_str().unwrap();
        run(
            &bin.join("initdb"),
            &["-D", data_s, "-U", "nari", "--auth=trust", "-E", "UTF8"],
        );
        if tls {
            let key = data.join("server.key");
            run(
                Path::new("openssl"),
                &[
                    "req",
                    "-new",
                    "-x509",
                    "-days",
                    "1",
                    "-nodes",
                    "-subj",
                    "/CN=127.0.0.1",
                    "-keyout",
                    key.to_str().unwrap(),
                    "-out",
                    data.join("server.crt").to_str().unwrap(),
                ],
            );
            imanari::artifacts::restrict(&key, 0o600);
            let conf = data.join("postgresql.conf");
            let mut text = std::fs::read_to_string(&conf).unwrap();
            text.push_str(
                "\nssl = on\nssl_cert_file = 'server.crt'\nssl_key_file = 'server.key'\n",
            );
            std::fs::write(&conf, text).unwrap();
        }
        let log = dir.join("postgres.log");
        run(
            &bin.join("pg_ctl"),
            &[
                "-D",
                data_s,
                "-l",
                log.to_str().unwrap(),
                "-w",
                "-o",
                &format!("-p {port} -h 127.0.0.1 -k ''"),
                "start",
            ],
        );
        Some(Cluster {
            bin,
            data,
            dir,
            port,
        })
    }

    fn database(&self, name: &str) -> String {
        run(
            &self.bin.join("createdb"),
            &[
                "-h",
                "127.0.0.1",
                "-p",
                &self.port.to_string(),
                "-U",
                "nari",
                name,
            ],
        );
        format!("postgres://nari@127.0.0.1:{}/{name}", self.port)
    }

    fn psql(&self, db: &str, sql: &str) -> String {
        let out = Command::new(self.bin.join("psql"))
            .args([
                "-h",
                "127.0.0.1",
                "-p",
                &self.port.to_string(),
                "-U",
                "nari",
            ])
            .args(["-d", db, "-At", "-v", "ON_ERROR_STOP=1", "-c", sql])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }
}

impl Drop for Cluster {
    fn drop(&mut self) {
        let _ = Command::new(self.bin.join("pg_ctl"))
            .args([
                "-D",
                self.data.to_str().unwrap(),
                "-m",
                "immediate",
                "-w",
                "stop",
            ])
            .output();
    }
}

fn on(b: &Built, c: &Cluster, url: &str) -> (imanari::launch::AppProcess, Session, Session) {
    let log_path = c.dir.join(format!("app-{}.db", imanari::random_hex(4)));
    app_with_sessions(b, &log_path, &[("NARI_DATABASE_URL", url)])
}

fn refused(b: &Built, db: &Path, url: &str) -> String {
    let err = start(b, db, &[("NARI_DATABASE_URL", url)])
        .err()
        .expect("startup is refused");
    let log = std::fs::read_to_string(db.with_extension("log")).unwrap_or_default();
    format!("{err}\n{log}")
}

fn create(port: u16, s: &Session, title: &str, key: &str) -> Value {
    let r = call(
        port,
        Some(s),
        "create_task",
        &json!({ "title": title }),
        Some(key),
    )
    .unwrap();
    assert_eq!(r.status, 200, "{:?}", r.json());
    r.json()["data"].clone()
}

fn items(port: u16, s: &Session) -> Vec<Value> {
    let r = call(port, Some(s), "list_tasks", &json!({}), None).unwrap();
    assert_eq!(r.status, 200, "{:?}", r.json());
    r.json()["data"]["items"].as_array().cloned().unwrap()
}

#[test]
fn unsupported_database_urls_fail_before_serving() {
    let b = fieldwork();
    let dir = scratch("pg-url");
    let err = refused(b, &dir.join("app.db"), "mysql://root@localhost/app");
    assert!(err.contains("postgres://"), "{err}");
    assert!(
        !err.contains("root@localhost"),
        "the URL is never echoed: {err}"
    );
}

#[test]
fn postgres_backend_keeps_isolation_idempotency_and_revisions_across_instances() {
    let Some(c) = Cluster::start("pg-app", true) else {
        return;
    };
    let b = fieldwork();
    let strict = format!(
        "postgres://nari@127.0.0.1:{}/postgres?sslmode=verify-full",
        c.port
    );
    let err = refused(b, &c.dir.join("tls.db"), &strict);
    assert!(
        err.contains("certificate"),
        "an untrusted certificate is refused: {err}"
    );

    let url = c.database("fieldwork") + "?sslmode=require";
    let (app, a, other) = on(b, &c, &url);
    let task = create(app.port, &a, "A's secret", "k1");
    assert_eq!(task["owner"], json!(a.actor));
    assert!(items(app.port, &other).is_empty());
    let guess = call(
        app.port,
        Some(&other),
        "complete_task",
        &json!({ "id": task["id"], "revision": 1 }),
        Some("g1"),
    )
    .unwrap();
    assert_eq!(guess.status, 404);
    assert_eq!(create(app.port, &a, "A's secret", "k1")["id"], task["id"]);

    let (app2, a2, _) = on(b, &c, &url);
    assert_eq!(a2.actor, a.actor);
    let barrier = Arc::new(Barrier::new(8));
    let created: Vec<Value> = (0..8)
        .map(|i| {
            let port = if i % 2 == 0 { app.port } else { app2.port };
            let s = if i % 2 == 0 { a.clone() } else { a2.clone() };
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                create(port, &s, "once", "same-key")
            })
        })
        .collect::<Vec<_>>()
        .into_iter()
        .map(|h| h.join().unwrap())
        .collect();
    assert!(
        created.iter().all(|t| t["id"] == created[0]["id"]),
        "two instances converge on one record: {created:?}"
    );

    let racing = create(app.port, &a, "race", "r1");
    let barrier = Arc::new(Barrier::new(8));
    let mut statuses: Vec<u16> = (0..8)
        .map(|i| {
            let port = if i % 2 == 0 { app.port } else { app2.port };
            let s = if i % 2 == 0 { a.clone() } else { a2.clone() };
            let id = racing["id"].clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                call(
                    port,
                    Some(&s),
                    "complete_task",
                    &json!({ "id": id, "revision": 1 }),
                    Some(&format!("c{i}")),
                )
                .unwrap()
                .status
            })
        })
        .collect::<Vec<_>>()
        .into_iter()
        .map(|h| h.join().unwrap())
        .collect();
    statuses.sort();
    assert_eq!(statuses, [200, 409, 409, 409, 409, 409, 409, 409]);
    drop(app);
    drop(app2);

    let (app3, a3, _) = on(b, &c, &url);
    let kept = items(app3.port, &a3);
    assert_eq!(kept.len(), 3, "committed rows survive a restart");
    assert!(
        kept.windows(2)
            .all(|w| w[0]["id"].as_str() < w[1]["id"].as_str()),
        "ids page in byte order"
    );
    assert_eq!(
        c.psql("fieldwork", "SELECT count(*) FROM \"_nari_receipts\""),
        "4",
        "only committed writes keep receipts"
    );
    let encrypted = c.psql(
        "fieldwork",
        "SELECT count(*) FROM pg_stat_ssl s JOIN pg_stat_activity a USING (pid) WHERE s.ssl AND a.datname = 'fieldwork' AND a.application_name <> 'psql'",
    );
    assert_ne!(encrypted, "0", "the app connects over TLS");
}

#[test]
fn postgres_applies_additive_migrations_and_refuses_destructive_ones() {
    let Some(c) = Cluster::start("pg-migration", false) else {
        return;
    };
    let b = fieldwork();
    let url = c.database("migration");
    let (app, a, _) = on(b, &c, &url);
    create(app.port, &a, "keep me", "m1");
    drop(app);
    let changed = FIXTURE.replace(
        "    field completed {",
        "    field notes {\n      type = Text;\n      default = \"it's new\";\n    }\n\n    field completed {",
    );
    let b2 = build("pg-migration-v2", &changed);
    let (app2, a2, _) = on(&b2, &c, &url);
    let kept = items(app2.port, &a2);
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0]["notes"], "it's new");
    assert_eq!(create(app2.port, &a2, "after", "m2")["notes"], "it's new");
    drop(app2);
    assert_eq!(
        c.psql("migration", "SELECT steps FROM _nari_schema_history"),
        r#"["add field Task.notes"]"#
    );
    let (old, a1, _) = on(b, &c, &url);
    assert_eq!(
        items(old.port, &a1).len(),
        2,
        "the previous build runs against the expanded schema"
    );
    create(old.port, &a1, "from v1", "m3");
    drop(old);
    assert_eq!(
        c.psql(
            "migration",
            "SELECT notes FROM \"entity_Task\" WHERE title = 'from v1'"
        ),
        "it's new"
    );
    let retyped = FIXTURE.replace(
        "    field completed {",
        "    field notes {\n      type = Int;\n      default = 0;\n    }\n\n    field completed {",
    );
    let b3 = build("pg-migration-v3", &retyped);
    let err = refused(&b3, &c.dir.join("v3.db"), &url);
    assert!(err.contains("MIGRATION_REQUIRED"), "{err}");
    assert!(err.contains("type of Task.notes changed"), "{err}");

    let foreign = c.database("foreign");
    c.psql("foreign", "CREATE TABLE unrelated (id int)");
    let err = refused(b, &c.dir.join("foreign.db"), &foreign);
    assert!(err.contains("no Imanari schema fingerprint"), "{err}");
}

#[test]
fn postgres_rules_and_computed_updates_hold_across_instances() {
    let Some(c) = Cluster::start("pg-expr", false) else {
        return;
    };
    let b = example("counter");
    let url = c.database("counter");
    let (one, a1, _) = on(&b, &c, &url);
    let (two, a2, other) = on(&b, &c, &url);
    assert_eq!(a1.actor, a2.actor);
    let add = |port: u16, s: &Session, input: Value, key: &str| {
        let r = call(port, Some(s), "add", &input, Some(key)).unwrap();
        (r.status, r.json())
    };
    let made = call(
        one.port,
        Some(&a1),
        "create_counter",
        &json!({ "label": "Laps", "goal": 2 }),
        Some("c1"),
    )
    .unwrap();
    assert_eq!(made.status, 200, "{:?}", made.json());
    let id = made.json()["data"]["id"].clone();

    let n = 8;
    let barrier = Arc::new(Barrier::new(n));
    let handles: Vec<_> = (0..n)
        .map(|i| {
            let (barrier, id) = (barrier.clone(), id.clone());
            let (port, s) = if i % 2 == 0 {
                (one.port, a1.clone())
            } else {
                (two.port, a2.clone())
            };
            std::thread::spawn(move || {
                barrier.wait();
                call(
                    port,
                    Some(&s),
                    "add",
                    &json!({ "id": id, "revision": 1, "by": 1 }),
                    Some(&format!("race-{i}")),
                )
                .unwrap()
                .status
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

    let (status, body) = add(
        two.port,
        &a2,
        json!({ "id": id, "revision": 2, "by": 5 }),
        "over",
    );
    assert_eq!(status, 422, "{body}");
    assert_eq!(body["error"]["rule"], "within_goal");
    let (status, _) = add(
        two.port,
        &other,
        json!({ "id": id, "revision": 2, "by": 5 }),
        "peek",
    );
    assert_eq!(status, 404);
    let (status, body) = add(
        two.port,
        &a2,
        json!({ "id": id, "revision": 2, "by": 1 }),
        "last",
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["count"], 2);
    assert_eq!(body["data"]["reached"], true);
    assert_eq!(
        c.psql(
            "counter",
            "SELECT \"count\", reached, revision FROM \"entity_Counter\""
        ),
        "2|1|3"
    );
}

#[test]
fn postgres_workflow_steps_run_once_across_instances() {
    let Some(c) = Cluster::start("pg-flow", false) else {
        return;
    };
    let b = build_as("chores-pg", "chores.nr", &fast_chores());
    let url = c.database("chores");
    let env = [("NARI_DATABASE_URL", url.as_str())];
    let (one, a1, _) = app_with_sessions(&b, &c.dir.join("one.db"), &env);
    let (two, a2, _) = app_with_sessions(&b, &c.dir.join("two.db"), &env);
    assert_eq!(a1.actor, a2.actor);
    let n = 6;
    for i in 0..n {
        let (port, s) = if i % 2 == 0 {
            (one.port, &a1)
        } else {
            (two.port, &a2)
        };
        let r = call(
            port,
            Some(s),
            "add_chore",
            &json!({ "title": format!("Chore {i}") }),
            Some(&format!("c{i}")),
        )
        .unwrap();
        assert_eq!(r.status, 200, "{:?}", r.json());
    }
    let start = std::time::Instant::now();
    while c.psql(
        "chores",
        "SELECT count(*) FROM \"_nari_workflows\" WHERE state = 'running'",
    ) != "0"
    {
        assert!(
            start.elapsed() < std::time::Duration::from_secs(20),
            "workflows did not finish"
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    assert_eq!(
        c.psql(
            "chores",
            "SELECT state, count(*) FROM \"_nari_workflows\" GROUP BY state"
        ),
        format!("done|{n}")
    );
    assert_eq!(
        c.psql(
            "chores",
            "SELECT count(*) FROM \"entity_Chore\" WHERE reminded = 1 AND revision = 2"
        ),
        n.to_string()
    );
    assert_eq!(
        c.psql("chores", "SELECT count(*) FROM \"entity_Reminder\""),
        n.to_string()
    );
}

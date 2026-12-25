mod common;

use common::*;
use imanari::http;
use imanari::launch::{Session, TIMEOUT, call, dev_sessions};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

fn docker_available() -> bool {
    let ok = Command::new("docker")
        .args(["version", "--format", "{{.Server.Version}}"])
        .output()
        .is_ok_and(|o| o.status.success());
    if !ok {
        assert!(
            std::env::var("NARI_REQUIRE_DOCKER")
                .unwrap_or_default()
                .is_empty(),
            "NARI_REQUIRE_DOCKER is set but no Docker engine is reachable"
        );
        eprintln!("DOCKER_UNAVAILABLE: skipping the deployment test");
    }
    ok
}

fn nari(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> (Option<i32>, Value) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_nari"));
    cmd.args(["--json", "--project", dir.to_str().unwrap()])
        .args(args);
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    (
        out.status.code(),
        serde_json::from_slice(&out.stdout).unwrap_or(Value::Null),
    )
}

fn failure(r: &(Option<i32>, Value)) -> (Option<i32>, &str) {
    (
        r.0,
        r.1["diagnostics"][0]["code"].as_str().unwrap_or_default(),
    )
}

fn actions(plan: &Value) -> Vec<String> {
    plan["resources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            format!(
                "{}:{}",
                r["kind"].as_str().unwrap(),
                r["action"].as_str().unwrap()
            )
        })
        .collect()
}

fn session(name: &str, port: u16) -> Session {
    let out = Command::new("docker")
        .args(["logs", name])
        .output()
        .unwrap();
    let logs = String::from_utf8_lossy(&out.stdout);
    let token = logs
        .lines()
        .filter_map(|l| l.strip_prefix("NARI_BOOTSTRAP "))
        .next_back()
        .and_then(|url| url.rsplit("#bootstrap=").next())
        .unwrap()
        .to_string();
    dev_sessions(port, &token).unwrap().0
}

fn items(port: u16, s: &Session) -> Vec<Value> {
    let r = call(port, Some(s), "list_tasks", &json!({}), None).unwrap();
    assert_eq!(r.status, 200, "{:?}", r.json());
    r.json()["data"]["items"].as_array().cloned().unwrap()
}

struct Cleanup(String);

impl Drop for Cleanup {
    fn drop(&mut self) {
        let n = &self.0;
        let _ = Command::new("docker")
            .args([
                "rm",
                "-f",
                n,
                &format!("{n}-blue"),
                &format!("{n}-green"),
                &format!("{n}-proxy"),
            ])
            .output();
        let _ = Command::new("docker")
            .args(["volume", "rm", "-f", &format!("{n}-data")])
            .output();
        let _ = Command::new("docker").args(["network", "rm", n]).output();
    }
}

struct Load {
    stop: Arc<AtomicBool>,
    handle: std::thread::JoinHandle<(usize, Vec<String>, BTreeSet<String>)>,
}

impl Load {
    fn start(port: u16) -> Load {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let handle = std::thread::spawn(move || {
            let (mut ok, mut failures, mut sources) = (0, Vec::new(), BTreeSet::new());
            while !flag.load(Ordering::Relaxed) {
                match http::request(port, "GET", "/_nari/health", &[], b"", TIMEOUT) {
                    Ok(r) if r.status == 200 => {
                        ok += 1;
                        sources.insert(
                            r.json()["source_sha256"]
                                .as_str()
                                .unwrap_or_default()
                                .to_string(),
                        );
                    }
                    Ok(r) => failures.push(format!("status {}", r.status)),
                    Err(e) => failures.push(e.to_string()),
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            (ok, failures, sources)
        });
        Load { stop, handle }
    }

    fn finish(self) -> (usize, Vec<String>, BTreeSet<String>) {
        self.stop.store(true, Ordering::Relaxed);
        self.handle.join().unwrap()
    }
}

fn containers(name: &str) -> Vec<String> {
    let out = Command::new("docker")
        .args([
            "ps",
            "-a",
            "--filter",
            &format!("name=^{name}"),
            "--format",
            "{{.Names}}",
        ])
        .output()
        .unwrap();
    let mut names: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::to_string)
        .collect();
    names.sort();
    names
}

#[test]
fn docker_blue_green_releases_switch_without_dropping_requests() {
    if !docker_available() {
        return;
    }
    let dir = write_project("deploy", FIXTURE).dir;
    let name = format!("nari-test-{}", imanari::random_hex(4));
    let _cleanup = Cleanup(name.clone());
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let ps = port.to_string();
    let plan_args = ["plan", "--name", name.as_str(), "--port", ps.as_str()];

    let r = nari(&dir, &["plan", "--production"], &[]);
    assert_eq!(failure(&r), (Some(4), "E_DEV_IDENTITY"));

    let (exit, v) = nari(&dir, &plan_args, &[]);
    assert_eq!(exit, Some(0), "{v}");
    let plan = &v["plan"];
    assert_eq!(plan["adapter"], "docker");
    assert!(
        plan["artifact"]["digest"]
            .as_str()
            .unwrap()
            .starts_with("sha256:")
    );
    assert_eq!(
        actions(plan),
        [
            "image:use",
            "network:create",
            "volume:create",
            "container:create",
            "proxy:create"
        ]
    );
    assert_eq!(plan["resources"][3]["name"], format!("{name}-blue"));
    assert_eq!(
        plan["resources"][4]["publish"],
        format!("127.0.0.1:{port}:{port}/tcp")
    );
    assert_eq!(plan["estimated_cost"]["monthly_usd"], 0);
    let h1 = v["plan_sha256"].as_str().unwrap().to_string();

    let file = dir.join(format!(".nari/deploy/plans/{h1}.json"));
    let original = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, original.replace("127.0.0.1:", "0.0.0.0:")).unwrap();
    let r = nari(&dir, &["release", &h1], &[]);
    assert_eq!(failure(&r), (Some(4), "E_PLAN_TAMPERED"));
    std::fs::write(&file, &original).unwrap();

    let (exit, v) = nari(&dir, &["release", &h1], &[]);
    assert_eq!(exit, Some(0), "{v}");
    assert_eq!(v["release"]["outcome"], "released");
    assert_eq!(v["release"]["color"], "blue");
    assert!(!v.to_string().contains("bootstrap="));
    let a = session(&format!("{name}-blue"), port);
    let r = call(
        port,
        Some(&a),
        "create_task",
        &json!({ "title": "deployed" }),
        Some("d1"),
    )
    .unwrap();
    assert_eq!(r.status, 200, "{:?}", r.json());

    let r = nari(&dir, &["release", &h1], &[]);
    assert_eq!(failure(&r), (Some(4), "E_DRIFT"));

    let src = dir.join("fieldwork.nr");
    let v2 = FIXTURE.replace(
        "    field completed {",
        "    field notes {\n      type = Text;\n      default = \"from v2\";\n    }\n\n    field completed {",
    );
    std::fs::write(&src, &v2).unwrap();
    let (exit, v) = nari(&dir, &plan_args, &[]);
    assert_eq!(exit, Some(0), "{v}");
    assert_eq!(
        v["plan"]["schema_transition"]["automatic"],
        json!(["add field Task.notes"])
    );
    assert_eq!(
        actions(&v["plan"]),
        [
            "image:use",
            "network:keep",
            "volume:keep",
            "container:create",
            "proxy:keep",
            "retire:stop and remove"
        ]
    );
    assert_eq!(
        v["plan"]["resources"][4]["route"],
        json!({ "from": "blue", "to": "green" })
    );
    let h2 = v["plan_sha256"].as_str().unwrap().to_string();
    let v2_sha = v["plan"]["app"]["source_sha256"]
        .as_str()
        .unwrap()
        .to_string();
    std::fs::write(&src, format!("{v2}\n// edited after planning\n")).unwrap();
    let r = nari(&dir, &["release", &h2], &[]);
    assert_eq!(failure(&r), (Some(4), "E_STALE_PLAN"));
    std::fs::write(&src, &v2).unwrap();

    let load = Load::start(port);
    std::thread::sleep(std::time::Duration::from_millis(300));
    let (exit, v) = nari(&dir, &["release", &h2], &[]);
    std::thread::sleep(std::time::Duration::from_millis(300));
    let (ok, failures, sources) = load.finish();
    assert_eq!(exit, Some(0), "{v}");
    assert_eq!(v["release"]["color"], "green");
    assert!(
        failures.is_empty(),
        "requests failed during the switch: {failures:?}"
    );
    assert!(ok > 20, "the load ran through the release ({ok} requests)");
    assert_eq!(sources.len(), 2, "both versions answered: {sources:?}");
    assert!(sources.contains(&v2_sha));
    assert_eq!(
        containers(&name),
        [format!("{name}-green"), format!("{name}-proxy")],
        "the old color is retired"
    );
    let a = session(&format!("{name}-green"), port);
    let kept = items(port, &a);
    assert_eq!(kept.len(), 1, "the shared volume keeps data across colors");
    assert_eq!(kept[0]["title"], "deployed");
    assert_eq!(kept[0]["notes"], "from v2");

    let v3 = v2.replace("title = \"My tasks\";", "title = \"Tasks\";");
    std::fs::write(&src, &v3).unwrap();
    let (exit, v) = nari(&dir, &plan_args, &[]);
    assert_eq!(exit, Some(0), "{v}");
    let h_back = v["plan_sha256"].as_str().unwrap().to_string();
    let r = nari(
        &dir,
        &["release", &h_back],
        &[("NARI_RELEASE_FAULT", "new_color_stops_after_switch")],
    );
    assert_eq!(failure(&r), (Some(3), "E_RELEASE_FAILED"));
    assert_eq!(last_release(&dir)["outcome"], "rolled_back");
    assert_eq!(
        containers(&name),
        [format!("{name}-green"), format!("{name}-proxy")],
        "the color that stopped answering is removed and the old one stays"
    );
    assert_eq!(
        items(port, &a).len(),
        1,
        "the proxy routes to the old color again"
    );
    std::fs::write(&src, &v2).unwrap();

    std::fs::write(&src, FIXTURE).unwrap();
    let (exit, v) = nari(&dir, &plan_args, &[]);
    assert_eq!(exit, Some(0), "{v}");
    assert_eq!(v["plan"]["schema_transition"]["behind"], true);
    assert_eq!(v["plan"]["schema_transition"]["automatic"], json!([]));
    let retyped = FIXTURE.replace(
        "    field completed {",
        "    field notes {\n      type = Int;\n      default = 0;\n    }\n\n    field completed {",
    );
    std::fs::write(&src, &retyped).unwrap();
    let r = nari(&dir, &plan_args, &[]);
    assert_eq!(failure(&r), (Some(4), "E_MIGRATION_BLOCKED"));
    assert!(r.1.to_string().contains("type of Task.notes changed"));
    std::fs::write(&src, &v2).unwrap();

    let var = "NARI_TEST_DEPLOY_DATABASE_URL";
    let mut pg_args = plan_args.to_vec();
    pg_args.extend(["--database-url-env", var]);
    let mut scraped = pg_args.clone();
    scraped.extend(["--metrics-token-env", "NARI_TEST_METRICS_TOKEN"]);
    let (exit, with_metrics) = nari(&dir, &scraped, &[]);
    assert_eq!(exit, Some(0), "{with_metrics}");
    assert_eq!(
        with_metrics["plan"]["resources"][2]["secrets"]["NARI_METRICS_TOKEN"],
        "env:NARI_TEST_METRICS_TOKEN"
    );
    let (exit, v) = nari(&dir, &pg_args, &[]);
    assert_eq!(exit, Some(0), "{v}");
    assert_eq!(
        actions(&v["plan"]),
        [
            "image:use",
            "network:keep",
            "container:create",
            "proxy:keep",
            "retire:stop and remove"
        ]
    );
    assert_eq!(
        v["plan"]["resources"][2]["secrets"],
        json!({ "NARI_DATABASE_URL": format!("env:{var}") })
    );
    let h3 = v["plan_sha256"].as_str().unwrap().to_string();
    let r = nari(&dir, &["release", &h3], &[]);
    assert_eq!(failure(&r), (Some(3), "E_SECRET_MISSING"));

    let canary = "postgres://nari:canary-secret-7f3a@127.0.0.1:1/none";
    let load = Load::start(port);
    let r = nari(&dir, &["release", &h3], &[(var, canary)]);
    let (_, failures, sources) = load.finish();
    assert_eq!(failure(&r), (Some(3), "E_RELEASE_FAILED"));
    assert!(r.1.to_string().contains("ended aborted"), "{}", r.1);
    assert!(
        failures.is_empty(),
        "a failed release drops no requests: {failures:?}"
    );
    assert_eq!(
        sources.into_iter().collect::<Vec<_>>(),
        [v2_sha],
        "traffic never moved"
    );
    assert_eq!(
        containers(&name),
        [format!("{name}-green"), format!("{name}-proxy")]
    );
    assert_eq!(
        items(port, &a).len(),
        1,
        "the serving color kept its sessions and data"
    );

    let mut stored = String::new();
    for sub in ["deploy/plans", "deploy/releases"] {
        for entry in std::fs::read_dir(dir.join(".nari").join(sub)).unwrap() {
            stored.push_str(&std::fs::read_to_string(entry.unwrap().path()).unwrap());
        }
    }
    assert!(stored.contains("\"aborted\""));
    assert!(
        !stored.contains("canary-secret-7f3a"),
        "secrets never reach plans or release records"
    );

    let mut local = plan_args.to_vec();
    local.extend(["--public-url", "https://tasks.example.test"]);
    assert_eq!(failure(&nari(&dir, &local, &[])), (Some(2), "E_USAGE"));
    let mut wide = plan_args.to_vec();
    wide.extend(["--publish-address", "0.0.0.0"]);
    assert_eq!(failure(&nari(&dir, &wide, &[])), (Some(2), "E_USAGE"));

    let oidc = v2.replace(
        "    mode = local_dev;",
        "    mode = oidc;\n    issuer = \"https://idp.example.test\";\n    client_id = \"tasks\";",
    );
    std::fs::write(&src, &oidc).unwrap();
    let mut prod = plan_args.to_vec();
    prod.push("--production");
    assert_eq!(failure(&nari(&dir, &prod, &[])), (Some(2), "E_USAGE"));
    prod.extend(["--public-url", "http://tasks.example.test"]);
    assert_eq!(failure(&nari(&dir, &prod, &[])), (Some(2), "E_USAGE"));
    prod.truncate(prod.len() - 2);
    prod.extend([
        "--public-url",
        "https://tasks.example.test",
        "--oidc-secret-env",
        "NARI_TEST_OIDC_SECRET",
        "--publish-address",
        "0.0.0.0",
    ]);
    let (exit, v) = nari(&dir, &prod, &[]);
    assert_eq!(exit, Some(0), "{v}");
    let plan = &v["plan"];
    assert_eq!(plan["environment"], "production");
    assert_eq!(plan["authentication"]["mode"], "oidc");
    assert_eq!(
        plan["authentication"]["public_url"],
        "https://tasks.example.test"
    );
    let container = &plan["resources"][3];
    assert_eq!(
        container["env"]["NARI_PUBLIC_URL"],
        "https://tasks.example.test"
    );
    assert_eq!(
        container["secrets"],
        json!({ "NARI_OIDC_CLIENT_SECRET": "env:NARI_TEST_OIDC_SECRET" })
    );
    assert_eq!(
        plan["resources"][4]["publish"],
        format!("0.0.0.0:{port}:{port}/tcp")
    );
}

fn request_as(
    port: u16,
    agent: &str,
    method: &str,
    path: &str,
    extra: &[(&str, &str)],
    body: &Value,
) -> http::Response {
    let origin = format!("http://127.0.0.1:{port}");
    let mut headers = vec![
        ("User-Agent", agent),
        ("Content-Type", "application/json"),
        ("Origin", origin.as_str()),
    ];
    headers.extend_from_slice(extra);
    let text = if method == "GET" {
        String::new()
    } else {
        body.to_string()
    };
    http::request(port, method, path, &headers, text.as_bytes(), TIMEOUT).unwrap()
}

fn cookie_of(r: &http::Response, name: &str) -> String {
    let value = r.cookies().into_iter().find(|(k, _)| k == name).unwrap().1;
    format!("{name}={value}")
}

fn session_as(container: &str, port: u16, agent: &str) -> Session {
    let out = Command::new("docker")
        .args(["logs", container])
        .output()
        .unwrap();
    let logs = String::from_utf8_lossy(&out.stdout);
    let token = logs
        .lines()
        .filter_map(|l| l.strip_prefix("NARI_BOOTSTRAP "))
        .next_back()
        .and_then(|url| url.rsplit("#bootstrap=").next())
        .unwrap()
        .to_string();
    let r = request_as(
        port,
        agent,
        "POST",
        "/_nari/bootstrap",
        &[],
        &json!({ "token": token }),
    );
    assert_eq!(r.status, 200, "{:?}", r.json());
    let dev = cookie_of(&r, "nari_dev");
    let s = request_as(
        port,
        agent,
        "GET",
        "/_nari/session",
        &[("Cookie", &dev)],
        &Value::Null,
    );
    let csrf = s.json()["data"]["dev"]["csrf"]
        .as_str()
        .unwrap()
        .to_string();
    let r = request_as(
        port,
        agent,
        "POST",
        "/_nari/dev/select",
        &[("Cookie", &dev), ("X-Nari-CSRF", &csrf)],
        &json!({ "user": "a" }),
    );
    let cookie = cookie_of(&r, "nari_session");
    let s = request_as(
        port,
        agent,
        "GET",
        "/_nari/session",
        &[("Cookie", &cookie)],
        &Value::Null,
    );
    let user = &s.json()["data"]["user"];
    Session {
        cookie,
        csrf: user["csrf"].as_str().unwrap().to_string(),
        actor: user["id"].as_str().unwrap().to_string(),
    }
}

fn source_as(port: u16, agent: &str) -> String {
    let r = request_as(port, agent, "GET", "/_nari/health", &[], &Value::Null);
    assert_eq!(r.status, 200, "the proxy answers every client");
    r.json()["source_sha256"].as_str().unwrap().to_string()
}

struct Split {
    canary_session: Session,
    baseline: BTreeSet<u16>,
    canary: BTreeSet<u16>,
}

fn drive_split(
    port: u16,
    canary_container: String,
    canary_sha: String,
    baseline_session: Session,
    action: &'static str,
) -> std::thread::JoinHandle<Split> {
    std::thread::spawn(move || {
        let agents: Vec<String> = (0..40).map(|i| format!("canary-test-{i}")).collect();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
        let (to_canary, to_baseline) = loop {
            assert!(
                std::time::Instant::now() < deadline,
                "the proxy never split traffic"
            );
            if !agents.iter().any(|a| source_as(port, a) == canary_sha) {
                std::thread::sleep(std::time::Duration::from_millis(100));
                continue;
            }
            let on_canary: Vec<bool> = agents
                .iter()
                .map(|a| source_as(port, a) == canary_sha)
                .collect();
            let pick = |want: bool| on_canary.iter().position(|c| *c == want);
            if let (Some(c), Some(b)) = (pick(true), pick(false)) {
                break (agents[c].clone(), agents[b].clone());
            }
        };
        let canary_session = session_as(&canary_container, port, &to_canary);
        let send = |agent: &str, s: &Session, i: usize| {
            let key = format!("{agent}-{i}-{}", imanari::random_hex(4));
            request_as(
                port,
                agent,
                "POST",
                &format!("/api/actions/{action}"),
                &[
                    ("Cookie", &s.cookie),
                    ("X-Nari-CSRF", &s.csrf),
                    ("Idempotency-Key", &key),
                ],
                &json!({ "title": format!("task {i}") }),
            )
            .status
        };
        let mut split = Split {
            canary_session: canary_session.clone(),
            baseline: BTreeSet::new(),
            canary: BTreeSet::new(),
        };
        for i in 0..25 {
            split
                .baseline
                .insert(send(&to_baseline, &baseline_session, i));
            split.canary.insert(send(&to_canary, &canary_session, i));
        }
        split
    })
}

fn last_release(dir: &Path) -> Value {
    std::fs::read_dir(dir.join(".nari/deploy/releases"))
        .unwrap()
        .map(|e| {
            serde_json::from_slice::<Value>(&std::fs::read(e.unwrap().path()).unwrap()).unwrap()
        })
        .max_by_key(|r| r["finished_ms"].as_i64())
        .unwrap()
}

#[test]
fn docker_canary_releases_promote_only_on_evidence() {
    if !docker_available() {
        return;
    }
    let policy = "  canary guarded {\n    traffic_percent = 50;\n    window_seconds = 30;\n    min_requests = 20;\n    max_server_error_increase = 1;\n    max_rejection_increase = 5;\n    max_latency_ratio_percent = 1000;\n  }\n\n  recovery backend_process {";
    let v1 = FIXTURE.replace("  recovery backend_process {", policy);
    assert_ne!(v1, FIXTURE);
    let dir = write_project("canary", &v1).dir;
    let src = dir.join("fieldwork.nr");
    let name = format!("nari-test-{}", imanari::random_hex(4));
    let _cleanup = Cleanup(name.clone());
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let ps = port.to_string();
    let plan_args = ["plan", "--name", name.as_str(), "--port", ps.as_str()];
    let sha = |v: &Value| {
        v["plan"]["app"]["source_sha256"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let hash = |v: &Value| v["plan_sha256"].as_str().unwrap().to_string();

    let (exit, v) = nari(&dir, &plan_args, &[]);
    assert_eq!(exit, Some(0), "{v}");
    assert_eq!(v["plan"]["strategy"]["kind"], "blue_green");
    assert!(
        v["plan"]["strategy"]["reason"]
            .as_str()
            .unwrap()
            .starts_with("first release")
    );
    let v1_sha = sha(&v);
    let (exit, r) = nari(&dir, &["release", &hash(&v)], &[]);
    assert_eq!(exit, Some(0), "{r}");
    let on_blue = session_as(&format!("{name}-blue"), port, "setup");

    let v2 = v1.replace(
        "    field completed {",
        "    field notes {\n      type = Text;\n      default = \"from v2\";\n    }\n\n    field completed {",
    );
    std::fs::write(&src, &v2).unwrap();
    let (exit, v) = nari(&dir, &plan_args, &[]);
    assert_eq!(exit, Some(0), "{v}");
    assert_eq!(v["plan"]["strategy"]["kind"], "canary");
    assert_eq!(v["plan"]["strategy"]["policy"]["min_requests"], 20);
    assert_eq!(
        v["plan"]["resources"][4]["route"],
        json!({ "from": "blue", "to": "green", "canary_percent": 50 })
    );
    let (h2, v2_sha) = (hash(&v), sha(&v));

    let r = nari(&dir, &["release", &h2], &[]);
    assert_eq!(failure(&r), (Some(3), "E_RELEASE_FAILED"));
    assert!(
        r.1.to_string()
            .contains("ended canary_rejected: insufficient evidence"),
        "{}",
        r.1
    );
    let record = last_release(&dir);
    assert_eq!(record["outcome"], "canary_rejected");
    assert_eq!(record["canary"]["promote"], false);
    assert_eq!(record["canary"]["canary"]["requests"], 0);
    assert_eq!(
        containers(&name),
        [format!("{name}-blue"), format!("{name}-proxy")],
        "a canary without evidence is removed"
    );
    for i in 0..10 {
        assert_eq!(source_as(port, &format!("after-{i}")), v1_sha);
    }

    let load = drive_split(
        port,
        format!("{name}-green"),
        v2_sha.clone(),
        on_blue,
        "create_task",
    );
    let (exit, r) = nari(&dir, &["release", &h2], &[]);
    let split = load.join().unwrap();
    assert_eq!(exit, Some(0), "{r}");
    assert_eq!(r["release"]["outcome"], "released");
    assert_eq!(r["release"]["strategy"], "canary");
    let evidence = &r["release"]["canary"];
    assert_eq!(evidence["promote"], true, "{evidence}");
    assert!(evidence["canary"]["requests"].as_u64().unwrap() >= 20);
    assert!(evidence["baseline"]["requests"].as_u64().unwrap() >= 20);
    assert_eq!(split.baseline, BTreeSet::from([200]));
    assert_eq!(split.canary, BTreeSet::from([200]));
    assert_eq!(
        containers(&name),
        [format!("{name}-green"), format!("{name}-proxy")],
        "the baseline is retired after promotion"
    );
    assert_eq!(source_as(port, "after-promotion"), v2_sha);

    let v3 = v2.replace(
        "    set = {\n      title: @input.title,",
        "    require never {\n      check = @input.title == \"no such title\";\n      message = \"This version refuses every task.\";\n    }\n\n    set = {\n      title: @input.title,",
    );
    assert_ne!(v3, v2);
    std::fs::write(&src, &v3).unwrap();
    let (exit, v) = nari(&dir, &plan_args, &[]);
    assert_eq!(exit, Some(0), "{v}");
    assert_eq!(v["plan"]["strategy"]["kind"], "canary");
    let load = drive_split(
        port,
        format!("{name}-blue"),
        sha(&v),
        split.canary_session,
        "create_task",
    );
    let r = nari(&dir, &["release", &hash(&v)], &[]);
    let split = load.join().unwrap();
    assert_eq!(failure(&r), (Some(3), "E_RELEASE_FAILED"));
    assert!(
        r.1.to_string()
            .contains("ended canary_rejected: canary checks failed: rejections"),
        "{}",
        r.1
    );
    assert_eq!(split.baseline, BTreeSet::from([200]));
    assert_eq!(split.canary, BTreeSet::from([422]));
    let record = last_release(&dir);
    assert_eq!(record["canary"]["canary"]["server_errors"], 0);
    assert!(record["canary"]["canary"]["rejections"].as_u64().unwrap() >= 20);
    assert_eq!(
        containers(&name),
        [format!("{name}-green"), format!("{name}-proxy")],
        "the rejected version is removed and the baseline keeps serving"
    );
    for i in 0..10 {
        assert_eq!(source_as(port, &format!("rejected-{i}")), v2_sha);
    }
}

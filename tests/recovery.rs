mod common;

use common::*;
use imanari::launch::{call, dev_sessions};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

struct Dev {
    child: Child,
    lines: Receiver<String>,
}

impl Dev {
    fn start(dir: &Path, env: &[(&str, &str)], args: &[&str]) -> Dev {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_nari"));
        cmd.args(["--project", dir.to_str().unwrap(), "dev"])
            .args(args)
            .env("NARI_TARGET_DIR", SHARED_TARGET)
            .env_remove("NARI_FAULT")
            .env_remove("NARI_DATABASE_URL")
            .env_remove("NARI_PORT")
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (k, v) in env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().unwrap();
        let out = child.stdout.take().unwrap();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for l in BufReader::new(out).lines().map_while(Result::ok) {
                let _ = tx.send(l);
            }
        });
        Dev { child, lines: rx }
    }

    fn expect(&self, prefix: &str, secs: u64) -> String {
        let deadline = std::time::Instant::now() + Duration::from_secs(secs);
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(l) if l.starts_with(prefix) => return l,
                Ok(_) => {}
                Err(_) => panic!("no '{prefix}' line within {secs}s"),
            }
        }
    }

    fn ready(&self) -> (u16, String) {
        let open = self.expect("open: ", 120);
        let token = open.rsplit("#bootstrap=").next().unwrap().to_string();
        let ready = self.expect("ready: ", 30);
        let port = ready
            .split(':')
            .nth(3)
            .unwrap()
            .split('/')
            .next()
            .unwrap()
            .parse()
            .unwrap();
        (port, token)
    }

    fn signal(&self, sig: &str) {
        let ok = Command::new("kill")
            .args([sig, &self.child.id().to_string()])
            .status()
            .unwrap();
        assert!(ok.success());
    }

    fn wait(&mut self, secs: u64) -> Option<i32> {
        let deadline = std::time::Instant::now() + Duration::from_secs(secs);
        while std::time::Instant::now() < deadline {
            if let Some(s) = self.child.try_wait().unwrap() {
                return s.code();
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("nari dev did not exit within {secs}s");
    }
}

impl Drop for Dev {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn nari_json(dir: &Path, args: &[&str]) -> (Option<i32>, Value) {
    let out = Command::new(env!("CARGO_BIN_EXE_nari"))
        .args(["--json", "--project", dir.to_str().unwrap()])
        .args(args)
        .env("NARI_TARGET_DIR", SHARED_TARGET)
        .output()
        .unwrap();
    (
        out.status.code(),
        serde_json::from_slice(&out.stdout).unwrap_or(Value::Null),
    )
}

fn project(name: &str) -> std::path::PathBuf {
    fieldwork();
    write_project(name, FIXTURE).dir
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

#[test]
fn crash_mid_request_restarts_and_preserves_committed_data() {
    let dir = project("recovery-crash");
    let mut dev = Dev::start(
        &dir,
        &[
            ("NARI_PORT", "0"),
            ("NARI_FAULT", "crash_after_commit:create_task"),
        ],
        &[],
    );
    let (port, token) = dev.ready();
    let (a, _) = dev_sessions(port, &token).unwrap();
    let lost = call(
        port,
        Some(&a),
        "create_task",
        &json!({ "title": "survives" }),
        Some("crash-key"),
    );
    assert!(
        lost.is_err(),
        "response lost when the worker died: {lost:?}"
    );
    let restart = dev.expect("worker exited unexpectedly", 10);
    assert!(restart.contains("restart 1/3 in 100 ms"), "{restart}");
    let (port2, token2) = dev.ready();
    let (a2, _) = dev_sessions(port2, &token2).unwrap();
    let retry = call(
        port2,
        Some(&a2),
        "create_task",
        &json!({ "title": "survives" }),
        Some("crash-key"),
    )
    .unwrap();
    assert_eq!(retry.status, 200);
    let list = call(port2, Some(&a2), "list_tasks", &json!({}), None)
        .unwrap()
        .json();
    assert_eq!(list["data"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(list["data"]["items"][0]["id"], retry.json()["data"]["id"]);

    let (_, status) = nari_json(&dir, &["status"]);
    assert_eq!(status["state"], "Healthy");
    assert_eq!(status["restarts_in_window"], 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut pending = vec![dir.join(".nari")];
        let mut side_files = 0;
        while let Some(d) = pending.pop() {
            for entry in std::fs::read_dir(&d).unwrap().flatten() {
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().to_string();
                if path.is_dir() {
                    if name != "build" && name != "generated" {
                        pending.push(path);
                    }
                } else if name.ends_with(".db") || name.ends_with("-wal") || name.ends_with("-shm")
                {
                    side_files += usize::from(!name.ends_with(".db"));
                    let mode = entry.metadata().unwrap().permissions().mode();
                    assert_eq!(mode & 0o077, 0, "{} is readable by others", path.display());
                }
            }
        }
        assert!(side_files > 0, "no WAL or SHM file was checked");
    }
    assert!(
        status["detail"].get("owner_token").is_none(),
        "status never exposes the owner token"
    );
    let metrics = &status["metrics"];
    assert_eq!(metrics["instance"], status["detail"]["instance"]);
    assert_eq!(
        metrics["actions"]["create_task"]["by_status"],
        json!({ "200": 1 })
    );
    assert_eq!(metrics["actions"]["list_tasks"]["requests"], 1);
    let (_, incidents) = nari_json(&dir, &["incidents"]);
    let inc = &incidents["incidents"][0];
    assert_eq!(inc["outcome"], "recovered_by_restart");
    assert_eq!(inc["failure_signature"], "backend:exit:signal:6");
    let id = inc["incident_id"].as_str().unwrap();
    assert!(dir.join(format!(".nari/incidents/{id}.json")).exists());

    dev.signal("-TERM");
    assert_eq!(dev.wait(15), Some(0));
    assert_eq!(nari_json(&dir, &["status"]).1["state"], "Stopped");
    assert!(imanari::launch::wait_port_closed(
        port2,
        Duration::from_secs(5)
    ));
    assert_eq!(
        nari_json(&dir, &["status"]).1["restarts_in_window"],
        1,
        "deliberate shutdown is not a restart"
    );
}

#[test]
fn exhausted_budget_stops_durably_and_survives_supervisor_restart() {
    fieldwork();
    let dir = write_project(
        "recovery-exhaust",
        &FIXTURE.replace("window_seconds = 60;", "window_seconds = 3600;"),
    )
    .dir;
    let mut dev = Dev::start(
        &dir,
        &[("NARI_PORT", "0"), ("NARI_FAULT", "crash_on_start")],
        &[],
    );
    for (attempt, backoff) in [(1, 100), (2, 500), (3, 2000)] {
        let l = dev.expect("worker exited unexpectedly", 120);
        assert!(
            l.contains(&format!("restart {attempt}/3 in {backoff} ms")),
            "{l}"
        );
    }
    dev.expect("STOPPED (needs attention): restart budget exhausted", 15);
    assert_eq!(dev.wait(10), Some(3));
    let (_, status) = nari_json(&dir, &["status"]);
    assert_eq!(status["state"], "StoppedNeedsAttention");
    assert_eq!(status["restarts_in_window"], 3);

    let (code, refused) = nari_json(&dir, &["dev"]);
    assert_eq!(code, Some(3));
    assert_eq!(refused["diagnostics"][0]["code"], "STOPPED_NEEDS_ATTENTION");

    let mut again = Dev::start(
        &dir,
        &[("NARI_PORT", "0"), ("NARI_FAULT", "crash_on_start")],
        &["--acknowledge"],
    );
    let l = again.expect("STOPPED (needs attention): restart budget exhausted", 60);
    assert!(
        l.contains("3 restarts"),
        "budget was not reset by restarting the supervisor: {l}"
    );
    assert_eq!(again.wait(10), Some(3));
    let (_, status) = nari_json(&dir, &["status"]);
    assert_eq!(
        status["restarts_in_window"], 3,
        "no restart was granted after acknowledgement"
    );
    let (_, incidents) = nari_json(&dir, &["incidents"]);
    let outcomes: Vec<&str> = incidents["incidents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["outcome"].as_str().unwrap())
        .collect();
    assert_eq!(
        outcomes
            .iter()
            .filter(|o| **o == "stopped_needs_attention")
            .count(),
        2
    );
    assert_eq!(
        outcomes
            .iter()
            .filter(|o| **o == "restart_scheduled")
            .count(),
        3
    );
}

#[test]
fn supervisor_restart_reconciles_without_duplicate_workers() {
    let dir = project("recovery-reconcile");
    let port = free_port();
    let port_s = port.to_string();
    let mut first = Dev::start(&dir, &[("NARI_PORT", &port_s)], &[]);
    first.ready();
    let mut dup = Dev::start(&dir, &[("NARI_PORT", "0")], &[]);
    assert_eq!(
        dup.wait(120),
        Some(3),
        "a second supervisor is refused while the first holds the lock"
    );

    first.child.kill().unwrap();
    first.child.wait().unwrap();
    assert!(
        imanari::launch::wait_port_closed(port, Duration::from_secs(10)),
        "orphaned worker exits when its supervisor dies"
    );
    assert_eq!(
        nari_json(&dir, &["status"]).1["state"],
        "Healthy",
        "killed supervisor left its last known state"
    );

    let mut second = Dev::start(&dir, &[("NARI_PORT", &port_s)], &[]);
    second.expect("reconciled: previous worker is gone", 120);
    second.ready();
    second.signal("-TERM");
    assert_eq!(second.wait(15), Some(0));

    let b = fieldwork();
    let stray_db = scratch("stray").join("stray.db");
    let stray = imanari::launch::AppProcess::start(&imanari::launch::LaunchOptions {
        binary: b.binary.clone(),
        cwd: dir.clone(),
        database: stray_db,
        port,
        log: None,
        env: Vec::new(),
        wrapper: Vec::new(),
    })
    .unwrap();
    let stray_instance = stray.instance.clone();
    let mut blocked = Dev::start(&dir, &[("NARI_PORT", &port_s)], &[]);
    assert_eq!(blocked.wait(120), Some(3));
    let (_, refused) = nari_json(&dir, &["status"]);
    assert_eq!(refused["state"], "Stopped");
    assert!(
        refused["detail"]["reason"]
            .as_str()
            .unwrap()
            .contains("RECONCILE_FAILED")
    );
    let health = imanari::http::request(
        port,
        "GET",
        "/_nari/health",
        &[],
        b"",
        Duration::from_secs(2),
    )
    .unwrap()
    .json();
    assert_eq!(
        health["instance"],
        stray_instance.as_str(),
        "no duplicate worker replaced the unverified process"
    );
    drop(stray);
    assert!(imanari::launch::wait_port_closed(
        port,
        Duration::from_secs(5)
    ));

    let mut recovered = Dev::start(&dir, &[("NARI_PORT", &port_s)], &[]);
    recovered.ready();
    assert_eq!(nari_json(&dir, &["status"]).1["state"], "Healthy");
    recovered.signal("-TERM");
    assert_eq!(recovered.wait(15), Some(0));
}

const REMEDY: &str = r#"  adapter ops {
    base_url = "https://ops.example.com";
    secret = ops_token;
    timeout_ms = 2000;

    operation clear {
      method = post;
      path = "/v1/poison/clear";
    }
  }

  remedy clear_poison {
    on = [signal];
    adapter = ops;
    operation = clear;
    max_uses = 2;
    window_seconds = 600;
    verify_seconds = 1;
    compensation = none;
  }

  recovery backend_process {
    target = backend;
    max_restarts = 5;
    window_seconds = 60;
    backoff_ms = [100, 100, 100, 100, 100];"#;

type Calls = std::sync::Arc<std::sync::Mutex<Vec<(String, Vec<String>)>>>;

fn ops_mock(marker: std::path::PathBuf) -> (u16, Calls) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let calls = Calls::default();
    let seen = calls.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            while !raw.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut buf) {
                    Ok(n) if n > 0 => raw.extend_from_slice(&buf[..n]),
                    _ => break,
                }
            }
            let text = String::from_utf8_lossy(&raw).to_lowercase();
            let mut lines = text.lines();
            let request = lines.next().unwrap_or_default().to_string();
            let headers = lines.take_while(|l| !l.is_empty()).map(str::to_string);
            seen.lock().unwrap().push((request, headers.collect()));
            let _ = std::fs::remove_file(&marker);
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}");
        }
    });
    (port, calls)
}

#[test]
fn remedies_follow_a_failed_restart_and_lead_once_they_have_worked() {
    fieldwork();
    let start = FIXTURE.find("  recovery backend_process {").unwrap();
    let end = FIXTURE.find("    after_exhaustion = stop;").unwrap();
    let src = format!("{}{REMEDY}\n{}", &FIXTURE[..start], &FIXTURE[end..]);
    let dir = write_project("recovery-remedy", &src).dir;
    let marker = dir.join("poison");
    std::fs::write(&marker, "x").unwrap();
    let (ops, calls) = ops_mock(marker.clone());
    let fault = format!("crash_while_file:{}", marker.display());
    let url = format!("http://127.0.0.1:{ops}");
    let mut dev = Dev::start(
        &dir,
        &[
            ("NARI_PORT", "0"),
            ("NARI_FAULT", &fault),
            ("NARI_ADAPTER_OPS_URL", &url),
            ("NARI_SECRET_OPS_TOKEN", "ops-secret-41c7"),
        ],
        &[],
    );
    let l = dev.expect("worker exited unexpectedly", 300);
    assert!(l.contains("restart 1/5"), "{l}");
    dev.expect("remedy clear_poison answered 200", 60);
    dev.ready();
    let incidents = || {
        nari_json(&dir, &["incidents"]).1["incidents"]
            .as_array()
            .cloned()
            .unwrap()
    };
    let list = incidents();
    let (second, first) = (&list[0], &list[1]);
    assert_eq!(first["intervention"]["kind"], "restart");
    assert_eq!(first["outcome"], "restart_scheduled");
    assert_eq!(
        first["intervention"]["selection"][0]["intervention"],
        "restart"
    );
    assert_eq!(second["failure_signature"], "backend:exit:signal:6");
    assert_eq!(second["intervention"]["kind"], "remedy");
    assert_eq!(second["intervention"]["name"], "clear_poison");
    assert_eq!(second["intervention"]["compensation"], "none");
    assert_eq!(second["intervention"]["call"]["status"], "200");
    assert_eq!(second["outcome"], "recovered_by_remedy");
    let ranked = &second["intervention"]["selection"];
    assert_eq!(ranked[0]["intervention"], "remedy:clear_poison");
    assert_eq!(ranked[0]["basis"], "untried for this failure signature");
    assert_eq!(ranked[1]["intervention"], "restart");
    assert_eq!(ranked[1]["precedent"]["incident_id"], first["incident_id"]);
    {
        let seen = calls.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert!(seen[0].0.starts_with("post /v1/poison/clear "), "{seen:?}");
        let key = format!(
            "idempotency-key: nari-remedy-{}",
            second["incident_id"].as_str().unwrap()
        );
        assert!(seen[0].1.contains(&key), "{seen:?}");
        assert!(
            seen[0]
                .1
                .contains(&"authorization: bearer ops-secret-41c7".to_string())
        );
    }
    assert!(
        !nari_json(&dir, &["incidents"])
            .1
            .to_string()
            .contains("ops-secret-41c7")
    );

    let crash = |dev: &Dev| {
        std::thread::sleep(Duration::from_millis(1500));
        std::fs::write(&marker, "x").unwrap();
        let pid = nari_json(&dir, &["status"]).1["detail"]["pid"]
            .as_i64()
            .unwrap();
        let ok = Command::new("kill")
            .args(["-ABRT", &pid.to_string()])
            .status()
            .unwrap();
        assert!(ok.success());
        dev.expect("worker exited unexpectedly", 30)
    };
    crash(&dev);
    dev.expect("remedy clear_poison answered 200", 60);
    dev.ready();
    let list = incidents();
    let third = &list[0];
    assert_eq!(third["outcome"], "recovered_by_remedy");
    let lead = &third["intervention"]["selection"][0];
    assert_eq!(lead["intervention"], "remedy:clear_poison");
    assert_eq!(
        lead["basis"],
        "validated precedent for this failure signature"
    );
    assert_eq!(lead["precedent"]["incident_id"], second["incident_id"]);
    assert_eq!(
        list[1]["outcome"], "recovered_by_remedy",
        "it held for verify_seconds"
    );
    assert_eq!(calls.lock().unwrap().len(), 2);

    let l = crash(&dev);
    assert!(l.contains("restart 4/5"), "{l}");
    dev.expect("STOPPED (needs attention): restart budget exhausted", 60);
    assert_eq!(dev.wait(10), Some(3));
    assert_eq!(calls.lock().unwrap().len(), 2, "max_uses is a hard limit");
    let list = incidents();
    let fourth = list
        .iter()
        .find(|i| i["intervention"]["attempt"] == 4)
        .unwrap();
    assert_eq!(fourth["intervention"]["kind"], "restart");
    let excluded = fourth["intervention"]["selection"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["intervention"] == "remedy:clear_poison")
        .unwrap();
    assert_eq!(excluded["excluded"], "use budget exhausted for its window");
}

#[test]
fn a_worker_that_never_becomes_ready_is_restarted_within_the_budget() {
    let dir = project("recovery-hang");
    let mut dev = Dev::start(
        &dir,
        &[
            ("NARI_PORT", "0"),
            ("NARI_FAULT", "hang_on_start"),
            ("NARI_READY_TIMEOUT_MS", "1500"),
        ],
        &[],
    );
    let l = dev.expect("worker exited unexpectedly", 120);
    assert!(l.contains("restart 1/3"), "{l}");
    dev.expect("STOPPED (needs attention): restart budget exhausted", 60);
    assert_eq!(dev.wait(10), Some(3));
    let (_, incidents) = nari_json(&dir, &["incidents"]);
    let all = incidents["incidents"].as_array().unwrap();
    assert_eq!(all.len(), 4);
    for i in all {
        assert_eq!(i["failure_signature"], "backend:exit:readiness_timeout");
    }
}

#[test]
fn a_recovery_still_being_verified_survives_a_supervisor_restart() {
    fieldwork();
    let dir = write_project(
        "recovery-verify",
        &FIXTURE.replace("window_seconds = 60;", "window_seconds = 3600;"),
    )
    .dir;
    let block = dir.join("block");
    let fault = format!("crash_while_file:{}", block.display());
    let env = [("NARI_PORT", "0"), ("NARI_FAULT", fault.as_str())];
    let by_id = |id: &str| {
        let (_, incidents) = nari_json(&dir, &["incidents"]);
        incidents["incidents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["incident_id"] == id)
            .cloned()
            .unwrap()
    };

    std::fs::write(&block, "").unwrap();
    let mut dev = Dev::start(&dir, &env, &[]);
    dev.expect("worker exited unexpectedly", 120);
    std::fs::remove_file(&block).unwrap();
    dev.ready();
    let (_, incidents) = nari_json(&dir, &["incidents"]);
    let first = incidents["incidents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["outcome"] == "recovered_by_restart")
        .expect("one incident recovered by restart")["incident_id"]
        .as_str()
        .unwrap()
        .to_string();
    dev.signal("-TERM");
    assert_eq!(dev.wait(15), Some(0));

    std::fs::write(&block, "").unwrap();
    let mut again = Dev::start(&dir, &env, &[]);
    again.expect("worker exited unexpectedly", 60);
    std::fs::remove_file(&block).unwrap();
    again.ready();
    let earlier = by_id(&first);
    assert_eq!(earlier["outcome"], "recurred");
    let later = by_id(earlier["revoked_by"].as_str().expect("a revoking incident"));
    assert_eq!(later["supersedes"], first.as_str());
    again.signal("-TERM");
    assert_eq!(again.wait(15), Some(0));
}

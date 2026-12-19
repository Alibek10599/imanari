mod common;

use common::*;
use imanari::launch::call;
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const OWNER: &str = "owner-token-for-adapter-tests";

const ADAPTER: &str = r#"  adapter notify {
    base_url = "https://hooks.example.com";
    secret = hook_token;
    timeout_ms = 1000;

    operation chore_added {
      method = post;
      path = "/v1/chores";

      input chore {
        type = UUID;
      }

      input title {
        type = Text;
      }
    }
  }

  workflow announce {
    on = add_chore;

    step tell {
      adapter = notify;
      operation = chore_added;
      arguments = {
        chore: @event.id,
        title: @event.title,
      };
    }
  }

  screen chores {"#;

fn source(base: &str) -> String {
    base.replace("  screen chores {", ADAPTER)
}

fn compile(src: &str) -> Result<imanari::ir::Compiled, Vec<String>> {
    imanari::compile(src, "chores.nr")
        .map(|(c, _)| c)
        .map_err(|ds| ds.iter().map(|d| d.code.clone()).collect())
}

fn built() -> &'static Built {
    static BUILT: OnceLock<Built> = OnceLock::new();
    BUILT.get_or_init(|| build_as("chores-adapters", "chores.nr", &source(&fast_chores())))
}

#[derive(Debug, Clone)]
struct Seen {
    method: String,
    path: String,
    headers: BTreeMap<String, String>,
    body: Value,
}

struct Mock {
    port: u16,
    seen: Arc<Mutex<Vec<Seen>>>,
    script: Arc<Mutex<VecDeque<u16>>>,
}

fn mock() -> Mock {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let script = Arc::new(Mutex::new(VecDeque::new()));
    let (s, sc) = (seen.clone(), script.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).is_err() {
                continue;
            }
            let mut parts = line.split_whitespace();
            let (method, path) = (
                parts.next().unwrap_or_default().to_string(),
                parts.next().unwrap_or_default().to_string(),
            );
            let mut headers = BTreeMap::new();
            loop {
                let mut h = String::new();
                if reader.read_line(&mut h).is_err() || h.trim().is_empty() {
                    break;
                }
                if let Some((k, v)) = h.split_once(':') {
                    headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                }
            }
            let len: usize = headers
                .get("content-length")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            let mut body = vec![0; len];
            let _ = reader.read_exact(&mut body);
            s.lock().unwrap().push(Seen {
                method,
                path,
                headers,
                body: serde_json::from_slice(&body).unwrap_or(Value::Null),
            });
            let status = sc.lock().unwrap().pop_front().unwrap_or(200);
            let _ = write!(
                stream,
                "HTTP/1.1 {status} X\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
            );
        }
    });
    Mock { port, seen, script }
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
    r.json()["data"].clone()
}

fn wait_for(what: &str, timeout: Duration, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < timeout, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn rejects_bad_adapters_and_send_steps() {
    let src = source(CHORES);
    assert!(compile(&src).is_ok(), "{:?}", compile(&src).err());
    let cases: Vec<(String, &str)> = vec![
        (
            src.replace("https://hooks.example.com", "http://hooks.example.com"),
            "E_VALUE",
        ),
        (
            src.replace("https://hooks.example.com", "https://hooks.example.com/?x=1"),
            "E_VALUE",
        ),
        (src.replace("path = \"/v1/chores\";", "path = \"/v1/../x\";"), "E_VALUE"),
        (src.replace("path = \"/v1/chores\";", "path = \"v1\";"), "E_VALUE"),
        (src.replace("method = post;", "method = get;"), "E_UNSUPPORTED_FEATURE"),
        (src.replace("secret = hook_token;", "secret = HookToken;"), "E_VALUE"),
        (src.replace("timeout_ms = 1000;", "timeout_ms = 60000;"), "E_RANGE"),
        (src.replace("adapter = notify;", "adapter = billing;"), "E_UNRESOLVED"),
        (
            src.replace("operation = chore_added;", "operation = chore_gone;"),
            "E_UNRESOLVED",
        ),
        (
            src.replace("adapter = notify;", "adapter = notify;\n      run = remind;"),
            "E_STEP",
        ),
        (
            src.replace("run = remind;", "run = remind;\n      operation = chore_added;"),
            "E_UNKNOWN_PROPERTY",
        ),
        (
            src.replace("        chore: @event.id,\n        title: @event.title,\n      };\n    }\n  }\n\n  screen", "        chore: @event.id,\n      };\n    }\n  }\n\n  screen"),
            "E_MISSING_ARGUMENT",
        ),
        (
            src.replace("chore: @event.id,\n        title: @event.title,\n      };\n    }\n  }\n\n  screen", "chore: @event.title,\n        title: @event.title,\n      };\n    }\n  }\n\n  screen"),
            "E_TYPE",
        ),
    ];
    for (s, want) in cases {
        let got = compile(&s).err().unwrap_or_default();
        assert!(got.iter().any(|c| c == want), "wanted {want}, got {got:?}");
    }
}

#[test]
fn adapters_shape_contracts_graph_diff_scope_and_plans() {
    let src = source(CHORES);
    let c = compile(&src).unwrap();
    let a = c.app.adapter("notify").unwrap();
    assert_eq!(a.secret.as_deref(), Some("NARI_SECRET_HOOK_TOKEN"));
    assert_eq!(a.operations[0].method, "POST");
    assert!(
        c.app
            .action("add_chore")
            .unwrap()
            .contract
            .effects
            .iter()
            .any(|e| e == "sends:notify.chore_added via=announce delivery=at_least_once")
    );
    assert!(
        c.graph
            .edges
            .iter()
            .any(|e| e.from == "chores/workflow/announce/step/tell"
                && e.role == "sends"
                && e.to == "chores/adapter/notify/operation/chore_added")
    );

    let moved =
        compile(&src.replace("https://hooks.example.com", "https://hooks.other.example")).unwrap();
    let d = imanari::diff::diff(&c, &moved);
    let change = d["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|ch| ch["node"] == "chores/adapter/notify")
        .expect("adapter change listed")
        .clone();
    assert_eq!(change["category"], "external effects");
    assert!(
        change["detail"]
            .as_str()
            .unwrap()
            .contains("egress destination changed")
    );
    assert_eq!(
        imanari::patch::check_scope(&c, &moved, &["remind".to_string()])
            .unwrap_err()
            .code,
        "PATCH_SCOPE_VIOLATION"
    );
}

#[test]
fn send_steps_carry_one_key_and_the_secret_retry_server_errors_and_stop_on_rejections() {
    let m = mock();
    let dir = scratch("adapters-run");
    let url = format!("http://127.0.0.1:{}", m.port);

    let missing = start(
        built(),
        &dir.join("missing.db"),
        &[("NARI_ADAPTER_NOTIFY_URL", &url)],
    );
    assert!(missing.is_err());
    let log = std::fs::read_to_string(dir.join("missing.log")).unwrap_or_default();
    assert!(
        log.contains("needs the secret NARI_SECRET_HOOK_TOKEN"),
        "{log}"
    );
    let open = start(
        built(),
        &dir.join("open.db"),
        &[
            ("NARI_ADAPTER_NOTIFY_URL", "http://hooks.example.com"),
            ("NARI_SECRET_HOOK_TOKEN", "s3cret"),
        ],
    );
    assert!(open.is_err(), "plain http to a public host is refused");

    let (app, a, _) = app_with_sessions(
        built(),
        &dir.join("app.db"),
        &[
            ("NARI_ADAPTER_NOTIFY_URL", &url),
            ("NARI_SECRET_HOOK_TOKEN", "s3cret"),
            ("NARI_OWNER_TOKEN", OWNER),
        ],
    );
    let port = app.port;
    m.script.lock().unwrap().extend([503, 200]);
    let r = call(
        port,
        Some(&a),
        "add_chore",
        &json!({ "title": "Water" }),
        Some("c1"),
    )
    .unwrap();
    assert_eq!(r.status, 200);
    let id = r.json()["data"]["id"].as_str().unwrap().to_string();
    wait_for("the retried delivery", Duration::from_secs(10), || {
        workflows(port)["workflows"]["current"]["announce"]["done"] == 1
    });
    let seen = m.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2, "{seen:#?}");
    for s in &seen {
        assert_eq!(s.method, "POST");
        assert_eq!(s.path, "/v1/chores");
        assert_eq!(s.headers["authorization"], "Bearer s3cret");
        assert_eq!(s.headers["content-type"], "application/json");
        assert_eq!(s.body, json!({ "chore": id, "title": "Water" }));
    }
    assert_eq!(
        seen[0].headers["idempotency-key"],
        seen[1].headers["idempotency-key"]
    );
    assert!(seen[0].headers["idempotency-key"].starts_with("nari-"));

    m.script.lock().unwrap().push_back(400);
    let r = call(
        port,
        Some(&a),
        "add_chore",
        &json!({ "title": "Nope" }),
        Some("c2"),
    )
    .unwrap();
    assert_eq!(r.status, 200);
    wait_for("the rejected delivery", Duration::from_secs(10), || {
        workflows(port)["workflows"]["current"]["announce"]["failed"] == 1
    });
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(m.seen.lock().unwrap().len(), 3, "a 4xx is not retried");
    let metrics = workflows(port);
    assert_eq!(
        metrics["adapters"]["notify"],
        json!({ "200": 1, "400": 1, "503": 1 })
    );
}

#[test]
fn test_runs_hold_send_steps_instead_of_reaching_the_service() {
    let m = mock();
    let dir = scratch("adapters-off");
    let url = format!("http://127.0.0.1:{}", m.port);
    let (app, a, _) = app_with_sessions(
        built(),
        &dir.join("app.db"),
        &[
            ("NARI_EGRESS", "off"),
            ("NARI_ADAPTER_NOTIFY_URL", &url),
            ("NARI_OWNER_TOKEN", OWNER),
        ],
    );
    let port = app.port;
    let r = call(
        port,
        Some(&a),
        "add_chore",
        &json!({ "title": "Dust" }),
        Some("c1"),
    )
    .unwrap();
    assert_eq!(r.status, 200);
    wait_for("the reminder workflow", Duration::from_secs(10), || {
        workflows(port)["workflows"]["current"]["remind_later"]["done"] == 1
    });
    assert_eq!(
        workflows(port)["workflows"]["current"]["announce"],
        json!({ "running": 1, "done": 0, "failed": 0 })
    );
    assert!(m.seen.lock().unwrap().is_empty());
}

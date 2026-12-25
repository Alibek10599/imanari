use crate::ir::{self, Compiled};
use crate::supervisor::now_ms;
use crate::{Project, artifacts, codegen, pipeline};
use serde_json::{Value as Json, json};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const ADAPTER: &str = "docker";
const RUN_IMAGE: &str = "gcr.io/distroless/cc-debian12:nonroot";
const READY_TIMEOUT: Duration = Duration::from_secs(90);
const PROXY_IMAGE: &str = "nginx:1.30.6-alpine";
const DRAIN: Duration = Duration::from_secs(5);
const COLORS: [&str; 2] = ["blue", "green"];

pub type Fail = (u8, &'static str, String);

pub struct PlanOptions {
    pub name: Option<String>,
    pub port: Option<u16>,
    pub database_url_env: Option<String>,
    pub production: bool,
    pub public_url: Option<String>,
    pub oidc_secret_env: Option<String>,
    pub metrics_token_env: Option<String>,
    pub publish_address: Option<std::net::IpAddr>,
}

pub struct Released {
    pub record: Json,
    pub bootstrap: Option<String>,
}

fn usage(msg: String) -> Fail {
    (2, "E_USAGE", msg)
}

fn io(msg: String) -> Fail {
    (3, "E_IO", msg)
}

fn tail(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| !l.starts_with("NARI_BOOTSTRAP"))
        .collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

fn docker_cmd(args: &[&str]) -> Command {
    let mut cmd = Command::new("docker");
    cmd.args(args).stdin(Stdio::null());
    cmd
}

fn run(mut cmd: Command, what: &str) -> Result<String, Fail> {
    let out = cmd
        .output()
        .map_err(|e| (3, "E_DOCKER_UNAVAILABLE", format!("cannot run docker: {e}")))?;
    if !out.status.success() {
        let mut log = String::from_utf8_lossy(&out.stdout).into_owned();
        log.push_str(&String::from_utf8_lossy(&out.stderr));
        return Err((
            3,
            "E_DOCKER",
            format!("docker {what} failed:\n{}", tail(&log, 30)),
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn docker_input(args: &[&str], input: &str) -> Result<String, Fail> {
    use std::io::Write;
    let mut child = Command::new("docker")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| (3, "E_DOCKER_UNAVAILABLE", format!("cannot run docker: {e}")))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input.as_bytes());
    }
    let out = child
        .wait_with_output()
        .map_err(|e| (3, "E_DOCKER", e.to_string()))?;
    if !out.status.success() {
        return Err((
            3,
            "E_DOCKER",
            format!(
                "docker {} failed: {}",
                args.first().copied().unwrap_or_default(),
                tail(&String::from_utf8_lossy(&out.stderr), 10)
            ),
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn docker(args: &[&str]) -> Result<String, Fail> {
    run(docker_cmd(args), args.first().copied().unwrap_or_default())
}

fn exists(args: &[&str]) -> bool {
    docker_cmd(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn valid_name(n: &str) -> bool {
    (1..=63).contains(&n.len())
        && n.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && n.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "_.-".contains(c))
}

fn valid_env_name(n: &str) -> bool {
    !n.is_empty()
        && !n.starts_with(|c: char| c.is_ascii_digit())
        && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

pub fn civil_date(days: i64) -> String {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

fn connectivity() -> Result<Json, Fail> {
    let server = docker(&["version", "--format", "{{json .Server}}"]).map_err(|(_, _, m)| {
        (
            3,
            "E_DOCKER_UNAVAILABLE",
            format!("no reachable Docker engine: {m}"),
        )
    })?;
    let server: Json = serde_json::from_str(&server).unwrap_or(Json::Null);
    let endpoint = match std::env::var("DOCKER_HOST") {
        Ok(h) if !h.is_empty() => h,
        _ => docker(&[
            "context",
            "inspect",
            "--format",
            "{{.Endpoints.docker.Host}}",
        ])?,
    };
    Ok(json!({
        "endpoint": endpoint,
        "server_version": server["Version"],
        "os": server["Os"],
        "arch": server["Arch"],
    }))
}

fn container(name: &str) -> Option<Json> {
    let out = docker(&["container", "inspect", "--format", "{{json .}}", name]).ok()?;
    let c: Json = serde_json::from_str(&out).ok()?;
    let metrics = c["Config"]["Env"].as_array().is_some_and(|env| {
        env.iter()
            .filter_map(Json::as_str)
            .any(|e| e.starts_with("NARI_OWNER_TOKEN="))
    });
    Some(json!({
        "id": c["Id"],
        "image": c["Image"],
        "running": c["State"]["Running"],
        "metrics": metrics,
    }))
}

fn owner_token(name: &str) -> Option<String> {
    let out = docker(&[
        "container",
        "inspect",
        "--format",
        "{{json .Config.Env}}",
        name,
    ])
    .ok()?;
    let env: Vec<String> = serde_json::from_str(&out).ok()?;
    env.iter()
        .find_map(|e| e.strip_prefix("NARI_OWNER_TOKEN=").map(str::to_string))
}

fn proxy_conf(name: &str, color: &str, port: u64, canary: Option<(&str, u64)>) -> String {
    let (marker, upstream) = match canary {
        Some((c, percent)) => (
            format!(
                "# nari-route active={color} canary={c} percent={percent}\n\
                 split_clients \"${{remote_addr}}${{http_x_forwarded_for}}${{http_user_agent}}\" $nari_color {{\n\
                 \x20   {percent}% {c};\n\
                 \x20   * {color};\n\
                 }}\n"
            ),
            format!("http://{name}-${{nari_color}}:{port}"),
        ),
        None => (
            format!("# nari-route active={color}\n"),
            format!("http://{name}-{color}:{port}"),
        ),
    };
    format!(
        "{marker}resolver 127.0.0.11 valid=5s ipv6=off;\n\
         server {{\n\
         \x20   listen {port};\n\
         \x20   client_max_body_size 1m;\n\
         \x20   location / {{\n\
         \x20       set $nari_upstream {upstream};\n\
         \x20       proxy_pass $nari_upstream;\n\
         \x20       proxy_http_version 1.1;\n\
         \x20       proxy_set_header Host $http_host;\n\
         \x20       proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;\n\
         \x20       proxy_set_header X-Forwarded-Proto $scheme;\n\
         \x20   }}\n\
         }}\n"
    )
}

fn routing(name: &str) -> (Option<&'static str>, Option<&'static str>) {
    let Ok(conf) = docker(&[
        "exec",
        &format!("{name}-proxy"),
        "cat",
        "/etc/nginx/conf.d/default.conf",
    ]) else {
        return (None, None);
    };
    let marked = |key: &str| {
        conf.lines()
            .next()
            .filter(|l| l.starts_with("# nari-route "))
            .and_then(|l| l.split(' ').find_map(|w| w.strip_prefix(key)))
            .and_then(|v| COLORS.into_iter().find(|c| *c == v))
    };
    let active = marked("active=").or_else(|| {
        COLORS
            .into_iter()
            .find(|c| conf.contains(&format!("http://{name}-{c}:")))
    });
    (active, marked("canary="))
}

fn observe(name: &str, volume: Option<&str>) -> Json {
    let proxy = container(&format!("{name}-proxy"));
    let (active, canary) = match &proxy {
        Some(p) if p["running"] == true => routing(name),
        _ => (None, None),
    };
    json!({
        "legacy_container": exists(&["container", "inspect", name]),
        "network": exists(&["network", "inspect", name]),
        "volume": volume.map(|v| exists(&["volume", "inspect", v])),
        "proxy": proxy,
        "active": active,
        "canary": canary,
        "blue": container(&format!("{name}-blue")),
        "green": container(&format!("{name}-green")),
    })
}

fn route(proxy: &str, conf: &str) -> Result<(), Fail> {
    docker(
        &[
            "exec",
            proxy,
            "sh",
            "-c",
            "cp /etc/nginx/conf.d/default.conf /tmp/nari-prev.conf && printf '%s' \"$1\" > /etc/nginx/conf.d/default.conf && if nginx -t 2>/tmp/nari-test; then for i in $(seq 50); do [ -s /run/nginx.pid ] && break; sleep 0.1; done; nginx -s reload; else cp /tmp/nari-prev.conf /etc/nginx/conf.d/default.conf; cat /tmp/nari-test >&2; exit 1; fi",
            "sh",
            conf,
        ],
    )
    .map(|_| ())
}

fn probe(proxy: &str, host: &str, port: u64) -> Option<Json> {
    let out = docker(&[
        "exec",
        proxy,
        "wget",
        "-q",
        "-O",
        "-",
        "-T",
        "5",
        "--header",
        &format!("Host: 127.0.0.1:{port}"),
        &format!("http://{host}:{port}/_nari/health"),
    ])
    .ok()?;
    serde_json::from_str(&out).ok()
}

fn serves(proxy: &str, host: &str, port: u64, expected: &str, wait: Duration) -> bool {
    let deadline = Instant::now() + wait;
    loop {
        if probe(proxy, host, port).is_some_and(|h| h["source_sha256"] == expected) {
            return true;
        }
        if Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn serves_another(proxy: &str, port: u64, rejected: &str, wait: Duration) -> bool {
    let deadline = Instant::now() + wait;
    loop {
        if probe(proxy, "127.0.0.1", port)
            .is_some_and(|h| h["source_sha256"].is_string() && h["source_sha256"] != rejected)
        {
            return true;
        }
        if Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn metrics(proxy: &str, host: &str, port: u64, token: &str) -> Option<Json> {
    let script = format!(
        "read -r t; wget -q -O - -T 5 --header 'Host: 127.0.0.1:{port}' --header \"X-Nari-Owner: $t\" http://{host}:{port}/_nari/metrics"
    );
    let out = docker_input(
        &["exec", "-i", proxy, "sh", "-c", &script],
        &format!("{token}\n"),
    )
    .ok()?;
    let v: Json = serde_json::from_str(&out).ok()?;
    Some(v["data"].clone()).filter(Json::is_object)
}

#[derive(Default)]
struct Totals {
    requests: u64,
    server_errors: u64,
    rejections: u64,
    buckets: Vec<u64>,
}

impl Totals {
    fn of(metrics: &Json) -> Totals {
        let mut t = Totals::default();
        for a in metrics["actions"]
            .as_object()
            .into_iter()
            .flat_map(|o| o.values())
        {
            t.requests += a["requests"].as_u64().unwrap_or(0);
            for (status, n) in a["by_status"].as_object().into_iter().flatten() {
                let n = n.as_u64().unwrap_or(0);
                match status.as_bytes().first() {
                    Some(b'5') => t.server_errors += n,
                    Some(b'4') => t.rejections += n,
                    _ => {}
                }
            }
            let buckets = a["latency_us"]["buckets"].as_array();
            for (i, n) in buckets.into_iter().flatten().enumerate() {
                if t.buckets.len() <= i {
                    t.buckets.resize(i + 1, 0);
                }
                t.buckets[i] += n.as_u64().unwrap_or(0);
            }
        }
        t
    }

    fn since(self, before: &Totals) -> Totals {
        Totals {
            requests: self.requests.saturating_sub(before.requests),
            server_errors: self.server_errors.saturating_sub(before.server_errors),
            rejections: self.rejections.saturating_sub(before.rejections),
            buckets: self
                .buckets
                .iter()
                .enumerate()
                .map(|(i, n)| n.saturating_sub(before.buckets.get(i).copied().unwrap_or(0)))
                .collect(),
        }
    }

    fn p95_bucket(&self) -> usize {
        let total: u64 = self.buckets.iter().sum();
        let rank = (total * 95).div_ceil(100).max(1);
        let mut seen = 0;
        for (i, n) in self.buckets.iter().enumerate() {
            seen += n;
            if seen >= rank {
                return i;
            }
        }
        self.buckets.len()
    }

    fn share(&self, n: u64) -> f64 {
        if self.requests == 0 {
            0.0
        } else {
            n as f64 * 100.0 / self.requests as f64
        }
    }

    fn to_json(&self, bounds: &[u64]) -> Json {
        json!({
            "requests": self.requests,
            "server_errors": self.server_errors,
            "rejections": self.rejections,
            "p95_le_us": (self.requests > 0).then(|| bounds.get(self.p95_bucket())).flatten(),
        })
    }
}

pub fn canary_verdict(
    policy: &Json,
    baseline: (&Json, &Json),
    canary: (&Json, &Json),
    healthy: bool,
) -> Json {
    let limit = |key: &str| policy[key].as_u64().unwrap_or(0);
    let bounds: Vec<u64> = canary.1["latency_bounds_us"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Json::as_u64)
        .collect();
    let base = Totals::of(baseline.1).since(&Totals::of(baseline.0));
    let can = Totals::of(canary.1).since(&Totals::of(canary.0));
    let stable = baseline.0["instance"] == baseline.1["instance"]
        && canary.0["instance"] == canary.1["instance"];
    let enough = base.requests >= limit("min_requests") && can.requests >= limit("min_requests");
    let errors = can.share(can.server_errors)
        <= base.share(base.server_errors) + limit("max_server_error_increase") as f64;
    let rejections = can.share(can.rejections)
        <= base.share(base.rejections) + limit("max_rejection_increase") as f64;
    let latency = match (bounds.get(base.p95_bucket()), bounds.get(can.p95_bucket())) {
        (Some(b), Some(c)) => {
            u128::from(*c) * 100 <= u128::from(*b) * u128::from(limit("max_latency_ratio_percent"))
        }
        (None, _) => true,
        (Some(_), None) => false,
    };
    let checks = [
        (
            "health",
            healthy,
            "the canary kept answering /_nari/health with the planned source",
        ),
        (
            "stable_instances",
            stable,
            "neither color restarted during the window",
        ),
        (
            "evidence",
            enough,
            "both colors served at least min_requests action requests in the window",
        ),
        (
            "server_errors",
            errors,
            "the canary's 5xx share is within max_server_error_increase points of the baseline's",
        ),
        (
            "rejections",
            rejections,
            "the canary's 4xx share is within max_rejection_increase points of the baseline's",
        ),
        (
            "latency",
            latency,
            "the canary's p95 latency bucket is within max_latency_ratio_percent of the baseline's",
        ),
    ];
    let failed: Vec<&str> = checks
        .iter()
        .filter(|(_, ok, _)| !ok)
        .map(|(name, _, _)| *name)
        .collect();
    let reason = if !healthy || !stable {
        Some(format!("canary checks failed: {}", failed.join(", ")))
    } else if !enough {
        Some(format!(
            "insufficient evidence: the canary served {} and the baseline {} of {} required requests",
            can.requests,
            base.requests,
            limit("min_requests")
        ))
    } else if !failed.is_empty() {
        Some(format!("canary checks failed: {}", failed.join(", ")))
    } else {
        None
    };
    json!({
        "policy": policy,
        "baseline": base.to_json(&bounds),
        "canary": can.to_json(&bounds),
        "checks": checks.iter().map(|(name, ok, means)| json!({ "name": name, "passed": ok, "means": means })).collect::<Vec<_>>(),
        "promote": reason.is_none(),
        "reason": reason,
    })
}

struct CanaryRun<'a> {
    proxy: &'a str,
    base: &'a str,
    old: &'a str,
    color: &'a str,
    port: u64,
    expected: &'a str,
    token: &'a str,
    policy: &'a Json,
}

fn run_canary(r: &CanaryRun) -> Result<Json, (String, Json)> {
    let (old_name, new_name) = (
        format!("{}-{}", r.base, r.old),
        format!("{}-{}", r.base, r.color),
    );
    let plain = |m: String| (m, Json::Null);
    let old_token = owner_token(&old_name)
        .ok_or_else(|| plain(format!("{old_name} exposes no metrics to compare against")))?;
    let percent = r.policy["traffic_percent"].as_u64().unwrap_or(1);
    let observed = (|| {
        let read = |name: &str, token: &str| {
            metrics(r.proxy, name, r.port, token)
                .ok_or_else(|| plain(format!("{name} did not answer /_nari/metrics")))
        };
        let before = (read(&old_name, &old_token)?, read(&new_name, r.token)?);
        route(
            r.proxy,
            &proxy_conf(r.base, r.old, r.port, Some((r.color, percent))),
        )
        .map_err(|(_, _, m)| plain(m))?;
        let window = Duration::from_secs(r.policy["window_seconds"].as_u64().unwrap_or(5));
        let deadline = Instant::now() + window;
        let (mut misses, mut healthy) = (0, true);
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_secs(1).min(deadline - Instant::now()));
            let ok =
                probe(r.proxy, &new_name, r.port).is_some_and(|h| h["source_sha256"] == r.expected);
            misses = if ok { 0 } else { misses + 1 };
            if misses >= 3 {
                healthy = false;
                break;
            }
        }
        let after = (read(&old_name, &old_token)?, read(&new_name, r.token)?);
        let verdict = canary_verdict(
            r.policy,
            (&before.0, &after.0),
            (&before.1, &after.1),
            healthy,
        );
        match verdict["reason"].as_str() {
            Some(reason) => Err((reason.to_string(), verdict.clone())),
            None => Ok(verdict),
        }
    })();
    if observed.is_err() {
        route(r.proxy, &proxy_conf(r.base, r.old, r.port, None)).map_err(|(_, _, m)| {
            plain(format!(
                "the canary was rejected and the proxy could not be routed back: {m}"
            ))
        })?;
    }
    observed
}

fn labels(image: &str) -> Json {
    docker(&[
        "image",
        "inspect",
        "--format",
        "{{json .Config.Labels}}",
        image,
    ])
    .ok()
    .and_then(|l| serde_json::from_str(&l).ok())
    .unwrap_or(Json::Null)
}

fn toolchain_channel() -> String {
    pipeline::TOOLCHAIN_PIN
        .lines()
        .find_map(|l| l.trim().strip_prefix("channel = "))
        .map(|v| v.trim_matches('"').to_string())
        .unwrap_or_default()
}

fn build_image(p: &Project, c: &Compiled, repo: &str) -> Result<Json, Fail> {
    let out = artifacts::prepare(p).map_err(io)?;
    let package = pipeline::package_name(p, &c.app.name);
    pipeline::generate(&out, c, &package).map_err(io)?;
    crate::extensions::compile_wasm(c, &out.join("generated"), None).map_err(|ds| {
        let rendered: Vec<String> = ds.iter().map(|d| d.render()).collect();
        (1, "E_EXTENSION_COMPILE", rendered.join("\n"))
    })?;
    let deploy = out.join("deploy");
    artifacts::ensure_real_dir(&deploy).map_err(io)?;
    let channel = toolchain_channel();
    let build_image = format!("rust:{channel}-slim-bookworm");
    let dockerfile = format!(
        "FROM {build_image} AS build\n\
         ENV RUSTUP_TOOLCHAIN={channel} CARGO_TARGET_DIR=/target\n\
         WORKDIR /src\n\
         COPY . .\n\
         RUN --mount=type=cache,sharing=locked,target=/usr/local/cargo/registry --mount=type=cache,sharing=locked,target=/target \
         cargo build --release --manifest-path app/Cargo.toml \
         && install -D /target/release/{package} /out/app && install -d /out/data\n\
         FROM {RUN_IMAGE}\n\
         COPY --from=build /out/app /app\n\
         COPY --from=build --chown=65532:65532 /out/data /data\n\
         ENV NARI_BIND=0.0.0.0 NARI_DATABASE=/data/app.db\n\
         ENTRYPOINT [\"/app\"]\n"
    );
    let file = artifacts::write_file(&deploy, "Dockerfile", dockerfile).map_err(io)?;
    let iid = artifacts::safe_join(&deploy, "image.id").map_err(io)?;
    let _ = std::fs::remove_file(&iid);
    let (_, fingerprint) = codegen::schema(&c.app);
    let shape = serde_json::to_string(&codegen::schema_shape(&c.app)).unwrap_or_default();
    let tag = format!("{repo}:{}", &c.source_sha256[..12]);
    let context = out.join("generated");
    let label = |k: &str, v: &str| format!("nari.{k}={v}");
    let args = [
        "build".to_string(),
        "--iidfile".into(),
        iid.to_string_lossy().into_owned(),
        "-f".into(),
        file.to_string_lossy().into_owned(),
        "-t".into(),
        tag.clone(),
        "--label".into(),
        label("app", &c.app.name),
        "--label".into(),
        label("source_sha256", &c.source_sha256),
        "--label".into(),
        label("semantic_sha256", &c.semantic_sha256),
        "--label".into(),
        label("schema_fingerprint", &fingerprint),
        "--label".into(),
        label("schema_shape", &shape),
        "--label".into(),
        label("compiler", ir::COMPILER_VERSION),
        context.to_string_lossy().into_owned(),
    ];
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    run(docker_cmd(&args), "build")?;
    let digest = std::fs::read_to_string(&iid)
        .map_err(|e| io(format!("docker build wrote no image id: {e}")))?
        .trim()
        .to_string();
    Ok(json!({
        "image": tag,
        "digest": digest,
        "build_image": build_image,
        "run_image": RUN_IMAGE,
        "compiler": format!("nari {}", ir::COMPILER_VERSION),
        "dependency_lock_sha256": pipeline::lock_hash(),
        "toolchain_sha256": pipeline::toolchain_hash(),
    }))
}

fn schema_transition(c: &Compiled, deployed: &Json, postgres: bool) -> Result<Json, Fail> {
    let (_, fingerprint) = codegen::schema(&c.app);
    let from = deployed["nari.schema_fingerprint"].as_str();
    let (automatic, behind): (Vec<String>, bool) =
        match (from, deployed["nari.schema_shape"].as_str()) {
            (Some(fp), _) if fp == fingerprint => (Vec::new(), false),
            (Some(_), Some(shape)) => {
                let old: Vec<imanari_runtime::EntityShape> =
                    serde_json::from_str(shape).map_err(|e| {
                        (
                            4,
                            "E_MIGRATION_BLOCKED",
                            format!("deployed schema shape is unreadable: {e}"),
                        )
                    })?;
                let new = codegen::schema_shape(&c.app);
                let dialect = if postgres {
                    imanari_runtime::Dialect::Postgres
                } else {
                    imanari_runtime::Dialect::Sqlite
                };
                match imanari_runtime::migration_plan(&old, &new, dialect) {
                    Ok(steps) => (steps.into_iter().map(|s| s.summary).collect(), false),
                    Err(_) if imanari_runtime::migration_plan(&new, &old, dialect).is_ok() => {
                        (Vec::new(), true)
                    }
                    Err(blocked) => return Err((4, "E_MIGRATION_BLOCKED", blocked.join("; "))),
                }
            }
            _ => (Vec::new(), false),
        };
    Ok(json!({ "from": from, "to": fingerprint, "automatic": automatic, "behind": behind }))
}

fn plans_dir(p: &Project) -> Result<PathBuf, Fail> {
    let deploy = artifacts::prepare(p).map_err(io)?.join("deploy");
    artifacts::ensure_real_dir(&deploy).map_err(io)?;
    let plans = deploy.join("plans");
    artifacts::ensure_real_dir(&plans).map_err(io)?;
    Ok(plans)
}

pub fn plan(p: &Project, c: &Compiled, o: &PlanOptions) -> Result<Json, Fail> {
    let oidc = c.app.identity.mode == "oidc";
    if o.production && !oidc {
        return Err((
            4,
            "E_DEV_IDENTITY",
            format!(
                "production plans need a production identity adapter, and {} declares identity mode {}; declare mode = oidc, or plan a preview, which publishes on host loopback only",
                c.file, c.app.identity.mode
            ),
        ));
    }
    if !oidc && (o.public_url.is_some() || o.oidc_secret_env.is_some()) {
        return Err(usage(
            "--public-url and --oidc-secret-env apply only to identity mode oidc".into(),
        ));
    }
    if !o.production && o.publish_address.is_some_and(|a| !a.is_loopback()) {
        return Err(usage(
            "preview plans publish on loopback only; use --production to publish elsewhere".into(),
        ));
    }
    for v in [&o.oidc_secret_env, &o.metrics_token_env]
        .into_iter()
        .flatten()
    {
        if !valid_env_name(v) {
            return Err(usage(format!("invalid environment variable name '{v}'")));
        }
    }
    let name = o
        .name
        .clone()
        .unwrap_or_else(|| format!("nari-{}", c.app.name.to_lowercase().replace('_', "-")));
    if !valid_name(&name) {
        return Err(usage(format!(
            "invalid deployment name '{name}': use 1..63 lowercase letters, digits, '_', '.' or '-'"
        )));
    }
    if let Some(v) = &o.database_url_env
        && !valid_env_name(v)
    {
        return Err(usage(format!("invalid environment variable name '{v}'")));
    }
    let port = o.port.unwrap_or(c.app.runtime.port);
    if port < 1024 {
        return Err(usage(format!("port {port} is outside 1024..65535")));
    }
    let public_url = match (&o.public_url, oidc) {
        (Some(u), _) => Some(u.trim_end_matches('/').to_string()),
        (None, true) if !o.production => Some(format!("http://127.0.0.1:{port}")),
        (None, true) => {
            return Err(usage(
                "production plans for oidc apps need --public-url https://<host>".into(),
            ));
        }
        (None, false) => None,
    };
    if let Some(u) = &public_url {
        let host = u
            .strip_prefix("https://")
            .or_else(|| u.strip_prefix("http://"))
            .unwrap_or_default();
        let valid = !host.is_empty()
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b));
        if !valid {
            return Err(usage(format!(
                "invalid --public-url '{u}': use http(s)://host[:port] without a path"
            )));
        }
        if o.production && !u.starts_with("https://") {
            return Err(usage(format!(
                "production plans need an https --public-url, not '{u}'"
            )));
        }
    }
    let address = o
        .publish_address
        .unwrap_or(std::net::IpAddr::from([127, 0, 0, 1]));
    let environment = if o.production {
        "production"
    } else {
        "preview"
    };
    let target = connectivity()?;
    let volume = o.database_url_env.is_none().then(|| format!("{name}-data"));
    let observed = observe(&name, volume.as_deref());
    if observed["legacy_container"] == true {
        return Err((
            4,
            "E_LEGACY_DEPLOYMENT",
            format!(
                "container {name} was released without a proxy; remove it with `docker rm -f {name}` and plan again"
            ),
        ));
    }
    let active = observed["active"]
        .as_str()
        .or_else(|| COLORS.into_iter().find(|c| observed[*c]["running"] == true));
    let color = if active == Some("blue") {
        "green"
    } else {
        "blue"
    };
    let deployed = active
        .and_then(|a| observed[a]["image"].as_str())
        .map(labels)
        .unwrap_or(Json::Null);
    let schema = schema_transition(c, &deployed, o.database_url_env.is_some())?;
    let proxy_ready = observed["proxy"]["running"] == true && observed["active"].is_string();
    let comparable = proxy_ready && active.is_some_and(|a| observed[a]["metrics"] == true);
    let strategy = match (&c.app.canary, active) {
        (Some(policy), Some(_)) if comparable => json!({
            "kind": "canary",
            "policy": ir::to_json(policy),
            "evidence": "action request counts, 5xx and 4xx shares and p95 latency of both colors over the window, read from /_nari/metrics inside the network",
        }),
        (Some(_), Some(a)) => json!({
            "kind": "blue_green",
            "reason": format!("{name}-{a} exposes no metrics or the proxy is being replaced, so there is no baseline to compare a canary against"),
        }),
        (Some(_), None) => json!({
            "kind": "blue_green",
            "reason": "first release: there is no baseline to compare a canary against",
        }),
        (None, _) => json!({ "kind": "blue_green" }),
    };
    let is_canary = strategy["kind"] == "canary";
    let repo = format!("nari-{}", c.app.name.to_lowercase().replace('_', "-"));
    let artifact = build_image(p, c, &repo)?;
    let mut resources = vec![
        json!({
            "kind": "image",
            "ref": artifact["image"],
            "digest": artifact["digest"],
            "action": "use",
        }),
        json!({
            "kind": "network",
            "name": name,
            "action": if observed["network"] == true { "keep" } else { "create" },
        }),
    ];
    if let Some(v) = &volume {
        resources.push(json!({
            "kind": "volume",
            "name": v,
            "mount": "/data",
            "action": if observed["volume"] == true { "keep" } else { "create" },
        }));
    }
    let mut secrets = json!({});
    if let Some(var) = &o.database_url_env {
        secrets["NARI_DATABASE_URL"] = json!(format!("env:{var}"));
    }
    if let Some(var) = &o.oidc_secret_env {
        secrets["NARI_OIDC_CLIENT_SECRET"] = json!(format!("env:{var}"));
    }
    if let Some(var) = &o.metrics_token_env {
        secrets["NARI_METRICS_TOKEN"] = json!(format!("env:{var}"));
    }
    for var in c.app.adapters.iter().filter_map(|a| a.secret.as_ref()) {
        secrets[var] = json!(format!("env:{var}"));
    }
    let mut env = json!({ "NARI_PORT": port.to_string() });
    if let Some(u) = &public_url {
        env["NARI_PUBLIC_URL"] = json!(u);
    }
    let publish = match address {
        std::net::IpAddr::V6(a) => format!("[{a}]:{port}:{port}/tcp"),
        std::net::IpAddr::V4(a) => format!("{a}:{port}:{port}/tcp"),
    };
    resources.push(json!({
        "kind": "container",
        "name": format!("{name}-{color}"),
        "color": color,
        "action": if observed[color].is_null() { "create" } else { "replace" },
        "image": artifact["digest"],
        "network": name,
        "port": port,
        "restart": format!("on-failure:{}", c.app.recovery.max_restarts),
        "env": env,
        "secrets": secrets,
    }));
    resources.push(json!({
        "kind": "proxy",
        "name": format!("{name}-proxy"),
        "action": if observed["proxy"].is_null() {
            "create"
        } else if proxy_ready {
            "keep"
        } else {
            "replace"
        },
        "image": PROXY_IMAGE,
        "publish": publish,
        "route": if is_canary {
            json!({ "from": active, "to": color, "canary_percent": strategy["policy"]["traffic_percent"] })
        } else {
            json!({ "from": active, "to": color })
        },
    }));
    if let Some(a) = active {
        resources.push(json!({
            "kind": "retire",
            "name": format!("{name}-{a}"),
            "action": "stop and remove",
            "drain_seconds": DRAIN.as_secs(),
        }));
    }
    let database = match &o.database_url_env {
        Some(var) => json!({
            "engine": "postgresql",
            "url": format!("env:{var}"),
            "tls": "rustls with webpki roots; the URL's sslmode applies",
        }),
        None => json!({ "engine": "sqlite", "volume": volume }),
    };
    let plan = json!({
        "schema": "nari-plan/0.1",
        "adapter": ADAPTER,
        "environment": environment,
        "app": {
            "name": c.app.name,
            "source_file": c.file,
            "source_sha256": c.source_sha256,
            "semantic_sha256": c.semantic_sha256,
            "policy_sha256": pipeline::policy_hash(c),
            "schema_fingerprint": schema["to"],
        },
        "authentication": {
            "mode": c.app.identity.mode,
            "issuer": c.app.identity.issuer,
            "client_id": c.app.identity.client_id,
            "public_url": public_url,
            "exposure": if address.is_loopback() {
                "host loopback only".to_string()
            } else {
                format!("{address} port {port}; terminate TLS for {} in front of it", public_url.as_deref().unwrap_or_default())
            },
        },
        "connectivity": target,
        "egress": c.app.adapters.iter().map(|a| json!({
            "adapter": a.name,
            "url": a.base_url,
            "operations": a.operations.iter().map(|op| format!("{} {}", op.method, op.path)).collect::<Vec<_>>(),
            "delivery": "at least once, Idempotency-Key per workflow step",
        })).collect::<Vec<_>>(),
        "database": database,
        "artifact": artifact,
        "resources": resources,
        "schema_transition": schema,
        "observed": observed,
        "readiness": {
            "signal": "NARI_READY with the planned source_sha256 in the container log, then /_nari/health from inside the network",
            "timeout_seconds": READY_TIMEOUT.as_secs(),
        },
        "strategy": strategy,
        "switch": if is_canary {
            "once the new color is ready the proxy sends it the declared share of clients for the window; it takes all traffic only if every canary check passes, and the old color drains afterwards"
        } else {
            "the proxy is reloaded to route to the new color only after it is ready; the old color keeps serving until then and drains afterwards"
        },
        "rollback": if is_canary {
            "if the new color is not ready, it is removed and traffic never moves (aborted); if a canary check fails or evidence is missing, the proxy routes everything back to the old color and the new color is removed (canary_rejected); if it does not answer through the proxy after promotion, the proxy routes back to the old color (rolled_back)"
        } else {
            "if the new color is not ready, it is removed and traffic never moves (aborted); if it does not answer through the proxy after the switch, the proxy routes back to the old color (rolled_back)"
        },
        "estimated_cost": {
            "monthly_usd": 0,
            "basis": "runs on an existing Docker engine and creates no metered cloud resources; host, storage and database costs are not included",
            "as_of": civil_date(now_ms().div_euclid(86_400_000)),
        },
        "created_ms": now_ms(),
    });
    let text = ir::canonical(&plan) + "\n";
    let hash = ir::sha256_hex(text.as_bytes());
    let path = artifacts::write_file(&plans_dir(p)?, &format!("{hash}.json"), &text).map_err(io)?;
    Ok(json!({ "plan_sha256": hash, "plan_file": path, "plan": plan }))
}

struct Ready {
    evidence: Json,
    bootstrap: Option<String>,
}

fn wait_ready(name: &str, expected: &str) -> Result<Ready, String> {
    let deadline = Instant::now() + READY_TIMEOUT;
    loop {
        let out = docker_cmd(&["logs", name])
            .output()
            .map_err(|e| e.to_string())?;
        let stdout = String::from_utf8_lossy(&out.stdout);
        let mut bootstrap = None;
        for line in stdout.lines() {
            if let Some(url) = line.strip_prefix("NARI_BOOTSTRAP ") {
                bootstrap = Some(url.to_string());
            } else if let Some(rest) = line.strip_prefix("NARI_STOP ") {
                return Err(format!("app stopped during startup: {rest}"));
            } else if let Some(rest) = line.strip_prefix("NARI_READY ") {
                let ready: Json = serde_json::from_str(rest).unwrap_or(Json::Null);
                if ready["source_sha256"] == expected {
                    return Ok(Ready {
                        evidence: ready,
                        bootstrap,
                    });
                }
            }
        }
        let state = docker(&[
            "container",
            "inspect",
            "--format",
            "{{.State.Status}}",
            name,
        ])
        .unwrap_or_default();
        if state == "exited" || state == "dead" {
            return Err(format!("container {state} before becoming ready"));
        }
        if Instant::now() > deadline {
            return Err(format!("not ready within {} s", READY_TIMEOUT.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

fn container_logs(name: &str) -> String {
    docker_cmd(&["logs", name])
        .output()
        .map(|o| {
            let mut s = String::from_utf8_lossy(&o.stdout).into_owned();
            s.push_str(&String::from_utf8_lossy(&o.stderr));
            tail(&s, 20)
        })
        .unwrap_or_default()
}

pub fn release(p: &Project, c: &Compiled, hash: &str) -> Result<Released, Fail> {
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(usage(format!(
            "'{hash}' is not a plan hash (64 hex characters)"
        )));
    }
    let path = plans_dir(p)?.join(format!("{hash}.json"));
    let text = std::fs::read(&path).map_err(|_| {
        (
            4,
            "E_PLAN_NOT_FOUND",
            format!("no plan {hash} in {}", path.display()),
        )
    })?;
    if ir::sha256_hex(&text) != hash {
        return Err((
            4,
            "E_PLAN_TAMPERED",
            format!("{} no longer matches its hash", path.display()),
        ));
    }
    let plan: Json = serde_json::from_slice(&text)
        .map_err(|e| (4, "E_PLAN_TAMPERED", format!("unreadable plan: {e}")))?;
    if plan["app"]["source_sha256"] != c.source_sha256.as_str() {
        return Err((
            4,
            "E_STALE_PLAN",
            "the source changed since this plan was made; run nari plan again".into(),
        ));
    }
    let target = connectivity()?;
    if target["endpoint"] != plan["connectivity"]["endpoint"] {
        return Err((
            4,
            "E_DRIFT",
            format!(
                "the Docker endpoint is {} but the plan targets {}",
                target["endpoint"], plan["connectivity"]["endpoint"]
            ),
        ));
    }
    let resources = plan["resources"].as_array().cloned().unwrap_or_default();
    let find = |kind: &str| resources.iter().find(|r| r["kind"] == kind).cloned();
    let spec =
        find("container").ok_or_else(|| (4, "E_PLAN_TAMPERED", "plan has no container".into()))?;
    let volume = find("volume");
    let base = find("network")
        .and_then(|n| n["name"].as_str().map(str::to_string))
        .unwrap_or_default();
    let color = spec["color"].as_str().unwrap_or_default().to_string();
    let name = spec["name"].as_str().unwrap_or_default().to_string();
    let image = spec["image"].as_str().unwrap_or_default().to_string();
    if !valid_name(&base) || !COLORS.contains(&color.as_str()) || name != format!("{base}-{color}")
    {
        return Err((
            4,
            "E_PLAN_TAMPERED",
            format!("invalid deployment '{base}' or container '{name}'"),
        ));
    }
    let present = docker(&["image", "inspect", "--format", "{{.Id}}", &image]).unwrap_or_default();
    if present != image {
        return Err((
            4,
            "E_ARTIFACT_MISSING",
            format!("image {image} is not on the Docker engine; run nari plan again"),
        ));
    }
    let observed = observe(&base, volume.as_ref().and_then(|v| v["name"].as_str()));
    if observed != plan["observed"] {
        return Err((
            4,
            "E_DRIFT",
            format!(
                "the target changed since the plan: planned {} but found {}",
                ir::canonical_compact(&plan["observed"]),
                ir::canonical_compact(&observed)
            ),
        ));
    }
    let mut secrets = Vec::new();
    for (key, reference) in spec["secrets"].as_object().into_iter().flatten() {
        let var = reference
            .as_str()
            .and_then(|r| r.strip_prefix("env:"))
            .unwrap_or_default();
        match std::env::var(var) {
            Ok(v) if !v.is_empty() => secrets.push((key.clone(), v)),
            _ => {
                return Err((
                    3,
                    "E_SECRET_MISSING",
                    format!("secret {key} references env:{var}, which is not set"),
                ));
            }
        }
    }
    let proxy = find("proxy").ok_or_else(|| (4, "E_PLAN_TAMPERED", "plan has no proxy".into()))?;
    let network =
        find("network").ok_or_else(|| (4, "E_PLAN_TAMPERED", "plan has no network".into()))?;
    let retire = find("retire");
    let text = |v: &Json| v.as_str().unwrap_or_default().to_string();
    let (proxy_name, network_name) = (format!("{base}-proxy"), base.clone());
    let port = spec["port"].as_u64().unwrap_or_default();
    let expected = text(&plan["app"]["source_sha256"]);
    let release_id = crate::random_hex(8);
    let started_ms = now_ms();
    let app_label = format!("nari.app={}", text(&plan["app"]["name"]));
    if network["action"] == "create" {
        docker(&["network", "create", "--label", &app_label, &network_name])?;
    }
    if let Some(v) = &volume
        && v["action"] == "create"
    {
        docker(&["volume", "create", "--label", &app_label, &text(&v["name"])])?;
    }
    let previous = plan["observed"]["active"].clone();
    if plan["observed"]["canary"].is_string()
        && let Some(old) = previous.as_str()
    {
        route(&proxy_name, &proxy_conf(&base, old, port, None))?;
    }
    if spec["action"] == "replace" {
        docker(&["rm", "-f", &name])?;
    }
    let owner = crate::random_hex(32);
    let mut args: Vec<String> = [
        "run",
        "-d",
        "--name",
        &name,
        "--network",
        &network_name,
        "--restart",
        spec["restart"].as_str().unwrap_or("no"),
        "--label",
        &app_label,
        "--label",
        &format!("nari.plan={hash}"),
        "--label",
        &format!("nari.release={release_id}"),
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    for (key, value) in spec["env"].as_object().into_iter().flatten() {
        args.extend(["-e".into(), format!("{key}={}", text(value))]);
    }
    if let Some(v) = &volume {
        args.extend(["-v".into(), format!("{}:/data", text(&v["name"]))]);
    }
    for (key, _) in &secrets {
        args.extend(["-e".into(), key.clone()]);
    }
    args.extend(["-e".into(), "NARI_OWNER_TOKEN".into()]);
    args.push(image.clone());
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut cmd = docker_cmd(&argv);
    cmd.env("NARI_OWNER_TOKEN", &owner);
    for (key, value) in &secrets {
        cmd.env(key, value);
    }
    let launched = run(cmd, "run");
    let ready = match &launched {
        Ok(_) => wait_ready(&name, &expected),
        Err((_, _, m)) => Err(m.clone()),
    };
    let container_id = launched.unwrap_or_default();
    let mut canary = Json::Null;
    let switched: Result<Ready, (String, &str)> = ready.map_err(|e| (e, "before")).and_then(|r| {
        if proxy["action"] == "keep" {
            if !serves(&proxy_name, &name, port, &expected, Duration::from_secs(10)) {
                return Err((
                    format!("{name} did not answer /_nari/health inside the network"),
                    "before",
                ));
            }
            if plan["strategy"]["kind"] == "canary" {
                let run = run_canary(&CanaryRun {
                    proxy: &proxy_name,
                    base: &base,
                    old: previous.as_str().unwrap_or_default(),
                    color: &color,
                    port,
                    expected: &expected,
                    token: &owner,
                    policy: &plan["strategy"]["policy"],
                });
                match run {
                    Ok(evidence) => canary = evidence,
                    Err((reason, evidence)) => {
                        canary = evidence;
                        return Err((reason, "canary"));
                    }
                }
            }
        } else {
            let _ = docker(&["rm", "-f", &proxy_name]);
            docker(&[
                "run",
                "-d",
                "--name",
                &proxy_name,
                "--network",
                &network_name,
                "--restart",
                "unless-stopped",
                "-p",
                &text(&proxy["publish"]),
                "--label",
                &app_label,
                PROXY_IMAGE,
            ])
            .map_err(|(_, _, m)| (m, "before"))?;
        }
        route(&proxy_name, &proxy_conf(&base, &color, port, None))
            .map_err(|(_, _, m)| (m, "before"))?;
        if std::env::var("NARI_RELEASE_FAULT").is_ok_and(|f| f == "new_color_stops_after_switch") {
            let _ = docker(&["stop", "-t", "0", &name]);
        }
        if serves(
            &proxy_name,
            "127.0.0.1",
            port,
            &expected,
            Duration::from_secs(15),
        ) {
            Ok(r)
        } else {
            Err((
                "the proxy did not reach the new color after the switch".into(),
                "after",
            ))
        }
    });
    let (outcome, reason, evidence, bootstrap, log_tail) = match switched {
        Ok(r) => {
            if let Some(old) = &retire {
                std::thread::sleep(DRAIN);
                let old = text(&old["name"]);
                let _ = docker(&["stop", "-t", "15", &old]);
                let _ = docker(&["rm", &old]);
            }
            ("released", None, r.evidence, r.bootstrap, String::new())
        }
        Err((reason, stage)) => {
            let logs = container_logs(&name);
            let outcome = match (stage, previous.as_str()) {
                ("canary", Some(_)) if !reason.contains("could not be routed back") => {
                    "canary_rejected"
                }
                ("before", Some(_)) => "aborted",
                ("after", Some(old))
                    if route(&proxy_name, &proxy_conf(&base, old, port, None)).is_ok()
                        && serves_another(
                            &proxy_name,
                            port,
                            &expected,
                            Duration::from_secs(15),
                        ) =>
                {
                    "rolled_back"
                }
                _ => "failed",
            };
            let _ = docker(&["rm", "-f", &name]);
            (outcome, Some(reason), Json::Null, None, logs)
        }
    };
    let record = json!({
        "schema": "nari-release/0.1",
        "release_id": release_id,
        "plan_sha256": hash,
        "adapter": ADAPTER,
        "name": name,
        "color": color,
        "image": image,
        "container_id": container_id,
        "previous": previous,
        "strategy": plan["strategy"]["kind"],
        "canary": canary,
        "outcome": outcome,
        "reason": reason,
        "readiness": evidence,
        "log_tail": log_tail,
        "started_ms": started_ms,
        "finished_ms": now_ms(),
    });
    let releases = plans_dir(p)?
        .parent()
        .map(|d| d.join("releases"))
        .ok_or_else(|| io("no deploy directory".into()))?;
    artifacts::ensure_real_dir(&releases).map_err(io)?;
    let record_path = artifacts::write_file(
        &releases,
        &format!("{release_id}.json"),
        ir::canonical(&record) + "\n",
    )
    .map_err(io)?;
    if outcome == "released" {
        Ok(Released { record, bootstrap })
    } else {
        Err((
            3,
            "E_RELEASE_FAILED",
            format!(
                "release {release_id} ended {outcome}: {}; record {}",
                record["reason"].as_str().unwrap_or_default(),
                record_path.display()
            ),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(instance: &str, ok: u64, rejected: u64, failed: u64, slow: u64) -> Json {
        let total = ok + rejected + failed;
        json!({
            "instance": instance,
            "latency_bounds_us": [1000, 10_000],
            "actions": { "a": {
                "requests": total,
                "by_status": { "200": ok, "422": rejected, "500": failed },
                "latency_us": { "buckets": [total - slow, 0, slow] },
            } },
        })
    }

    #[test]
    fn canary_promotes_only_on_enough_matching_evidence() {
        let policy = json!({
            "min_requests": 10,
            "max_server_error_increase": 1,
            "max_rejection_increase": 5,
            "max_latency_ratio_percent": 200,
        });
        let zero = |i: &str| sample(i, 0, 0, 0, 0);
        let verdict = |base: Json, canary: Json, healthy: bool| {
            canary_verdict(
                &policy,
                (&sample("b", 5, 5, 0, 0), &base),
                (&zero("c"), &canary),
                healthy,
            )
        };
        let failed = |v: &Json| -> Vec<String> {
            v["checks"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|c| c["passed"] == false)
                .map(|c| c["name"].as_str().unwrap().to_string())
                .collect()
        };
        let base = sample("b", 105, 5, 0, 0);
        let good = verdict(base.clone(), sample("c", 20, 0, 0, 0), true);
        assert_eq!(good["promote"], true, "{good}");
        assert_eq!(
            good["baseline"]["requests"], 100,
            "counts are window deltas"
        );
        assert_eq!(good["baseline"]["rejections"], 0);

        let thin = verdict(base.clone(), sample("c", 9, 0, 0, 0), true);
        assert_eq!(failed(&thin), ["evidence"]);
        assert!(
            thin["reason"]
                .as_str()
                .unwrap()
                .starts_with("insufficient evidence: the canary served 9")
        );
        let quiet = verdict(sample("b", 6, 5, 0, 0), sample("c", 20, 0, 0, 0), true);
        assert_eq!(
            failed(&quiet),
            ["evidence"],
            "the baseline needs evidence too"
        );

        assert_eq!(
            failed(&verdict(base.clone(), sample("c", 18, 0, 2, 0), true)),
            ["server_errors"]
        );
        assert_eq!(
            failed(&verdict(base.clone(), sample("c", 18, 2, 0, 0), true)),
            ["rejections"]
        );
        assert_eq!(
            failed(&verdict(base.clone(), sample("c", 20, 0, 0, 2), true)),
            ["latency"]
        );
        assert_eq!(
            failed(&verdict(base.clone(), sample("c", 20, 0, 0, 0), false)),
            ["health"]
        );
        let restarted = canary_verdict(
            &policy,
            (&sample("b", 5, 5, 0, 0), &base),
            (&zero("c"), &sample("c2", 20, 0, 0, 0)),
            true,
        );
        assert_eq!(failed(&restarted), ["stable_instances"]);
    }

    #[test]
    fn proxy_routes_name_the_active_and_canary_colors() {
        let plain = proxy_conf("app", "blue", 8080, None);
        assert!(plain.starts_with("# nari-route active=blue\n"));
        assert!(plain.contains("set $nari_upstream http://app-blue:8080;"));
        let split = proxy_conf("app", "blue", 8080, Some(("green", 10)));
        assert!(split.starts_with("# nari-route active=blue canary=green percent=10\n"));
        assert!(split.contains("    10% green;\n    * blue;\n"));
        assert!(split.contains("set $nari_upstream http://app-${nari_color}:8080;"));
    }

    #[test]
    fn civil_dates_and_names() {
        assert_eq!(civil_date(0), "1970-01-01");
        assert_eq!(civil_date(11_016), "2000-02-29");
        assert_eq!(civil_date(20_773), "2026-11-16");
        assert!(valid_name("nari-fieldwork"));
        assert!(!valid_name("Nari"));
        assert!(!valid_name("-x"));
        assert!(!valid_name(&"a".repeat(64)));
        assert!(valid_env_name("FIELDWORK_DATABASE_URL"));
        assert!(!valid_env_name("1X"));
        assert!(!valid_env_name("A-B"));
    }
}

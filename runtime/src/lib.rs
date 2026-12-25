#![forbid(unsafe_code)]

pub use serde_json;
pub use sqlx;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use sqlx::postgres::{PgPool, PgPoolOptions};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions};
use sqlx::{Postgres, Row, Sqlite, Transaction};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::future::Future;
use std::io::Write;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard, Semaphore, mpsc, watch};

pub const RUNTIME_INTERFACE: &str = "imanari-runtime/0.1";
pub const MAX_SAFE_INT: i64 = 9_007_199_254_740_991;
pub const EXIT_CONFIG: u8 = 77;
pub const EXIT_MIGRATION_REQUIRED: u8 = 78;
const SESSION_TTL: Duration = Duration::from_secs(8 * 3600);
const BOOTSTRAP_TTL: Duration = Duration::from_secs(300);
const MAX_CONCURRENT: usize = 100;
const MUTATIONS_PER_MINUTE: usize = 60;
const MAX_MUTATIONS_PER_MINUTE: usize = 1_000_000;
#[cfg(feature = "oidc")]
const MAX_SESSIONS: usize = 100_000;
const TELEMETRY_CAPACITY: usize = 1024;
const TELEMETRY_BATCH: usize = 256;
const LATENCY_BOUNDS_US: [u64; 17] = [
    100, 250, 500, 1_000, 2_500, 5_000, 10_000, 25_000, 50_000, 100_000, 250_000, 500_000,
    1_000_000, 2_500_000, 5_000_000, 10_000_000, 30_000_000,
];
pub const SEEDED_USERS: [(&str, &str, &str); 2] = [
    ("a", "User A", "00000000-0000-4000-8000-00000000000a"),
    ("b", "User B", "00000000-0000-4000-8000-00000000000b"),
];
const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'";

pub type HandlerFuture = Pin<Box<dyn Future<Output = Result<Value, ApiError>> + Send>>;
pub type Handler = fn(Ctx, Input) -> HandlerFuture;

pub struct ActionSpec {
    pub name: &'static str,
    pub mutates: bool,
    pub handler: Handler,
}

pub type StepArguments = fn(&Value) -> Result<Map<String, Value>, ApiError>;

pub enum Step {
    Wait(i64),
    Run {
        action: &'static str,
        arguments: StepArguments,
    },
    Send {
        adapter: &'static str,
        method: &'static str,
        path: &'static str,
        arguments: StepArguments,
    },
}

pub struct AdapterSpec {
    pub name: &'static str,
    pub base_url: &'static str,
    pub url_env: &'static str,
    pub secret: Option<&'static str>,
    pub timeout_ms: u64,
}

pub struct RemedySpec {
    pub name: &'static str,
    pub adapter: &'static str,
    pub method: &'static str,
    pub path: &'static str,
}

#[cfg_attr(not(feature = "adapters"), allow(dead_code))]
struct Endpoint {
    name: &'static str,
    url: String,
    secret: Option<String>,
    timeout: Duration,
}

fn adapter_url_ok(u: &str) -> bool {
    let rest = if let Some(r) = u.strip_prefix("https://") {
        r
    } else if let Some(r) = u.strip_prefix("http://") {
        let host = r.split(['/', ':']).next().unwrap_or_default();
        if host != "127.0.0.1" && host != "localhost" {
            return false;
        }
        r
    } else {
        return false;
    };
    !rest.is_empty()
        && !rest.starts_with('/')
        && !rest.contains(['?', '#', ' ', '@'])
        && rest.is_ascii()
}

fn egress_off() -> bool {
    std::env::var("NARI_EGRESS").as_deref() == Ok("off")
}

fn endpoints(spec: &AppSpec) -> Result<Vec<Endpoint>, String> {
    if !spec.adapters.is_empty() && !cfg!(feature = "adapters") {
        return Err("adapters need a runtime built with the adapters feature".into());
    }
    if egress_off() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for a in spec.adapters {
        let url = std::env::var(a.url_env)
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| a.base_url.to_string());
        let url = url.trim_end_matches('/').to_string();
        if !adapter_url_ok(&url) {
            return Err(format!(
                "adapter {} URL must be https (plain http only for 127.0.0.1 and localhost), without query, fragment or credentials; check {}",
                a.name, a.url_env
            ));
        }
        let secret = match a.secret {
            Some(var) => match std::env::var(var) {
                Ok(v) if !v.is_empty() => Some(v),
                _ => return Err(format!("adapter {} needs the secret {var}", a.name)),
            },
            None => None,
        };
        out.push(Endpoint {
            name: a.name,
            url,
            secret,
            timeout: Duration::from_millis(a.timeout_ms),
        });
    }
    Ok(out)
}

pub struct WorkflowSpec {
    pub name: &'static str,
    pub on: &'static str,
    pub version: &'static str,
    pub keep_finished_days: u32,
    pub steps: &'static [Step],
}

pub struct Asset {
    pub path: &'static str,
    pub content_type: &'static str,
    pub body: &'static str,
}

pub enum Identity {
    LocalDev,
    Oidc {
        issuer: &'static str,
        client_id: &'static str,
    },
}

pub struct AppSpec {
    pub name: &'static str,
    pub identity: Identity,
    pub source_sha256: &'static str,
    pub semantic_sha256: &'static str,
    pub schema_fingerprint: &'static str,
    pub schema_shape: &'static str,
    pub database: &'static str,
    pub port: u16,
    pub request_limit_bytes: usize,
    pub request_timeout_ms: u64,
    pub routes: &'static [&'static str],
    pub index_html: &'static str,
    pub assets: &'static [Asset],
    pub actions: &'static [ActionSpec],
    pub adapters: &'static [AdapterSpec],
    pub workflows: &'static [WorkflowSpec],
    pub remedies: &'static [RemedySpec],
    pub contract_version: u32,
    pub min_client_version: u32,
}

fn client_contract(spec: &AppSpec, h: &HeaderMap) -> Result<(), ApiError> {
    let Some(sent) = header_str(h, "x-nari-contract") else {
        return Ok(());
    };
    match sent.parse::<u32>() {
        Ok(v) if spec.contract_version == 0 || v > spec.contract_version => Err(ApiError::new(
            400,
            "CLIENT_TOO_NEW",
            "this backend does not serve that contract version yet; try again shortly",
        )),
        Ok(v) if v < spec.min_client_version => Err(ApiError::new(
            426,
            "CLIENT_TOO_OLD",
            "this version of the app is no longer supported; update it to continue",
        )),
        Ok(_) => Ok(()),
        Err(_) => Err(ApiError::new(
            400,
            "INVALID_INPUT",
            "X-Nari-Contract must be a contract version number",
        )),
    }
}

#[derive(Debug)]
pub struct ApiError {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
    pub field: Option<String>,
    pub rule: Option<&'static str>,
}

impl ApiError {
    pub fn new(status: u16, code: &'static str, message: impl Into<String>) -> Self {
        ApiError {
            status,
            code,
            message: message.into(),
            field: None,
            rule: None,
        }
    }

    pub fn rule(rule: &'static str, message: &'static str) -> Self {
        ApiError {
            rule: Some(rule),
            ..ApiError::new(422, "RULE_FAILED", message)
        }
    }

    pub fn invalid(field: &str, message: impl Into<String>) -> Self {
        ApiError {
            field: Some(field.into()),
            ..ApiError::new(400, "INVALID_INPUT", message)
        }
    }

    pub fn not_found() -> Self {
        ApiError::new(404, "NOT_FOUND", "record not found")
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(e: sqlx::Error) -> Self {
        let busy = match &e {
            sqlx::Error::PoolTimedOut | sqlx::Error::Io(_) => true,
            sqlx::Error::Database(d) => matches!(
                d.code().as_deref(),
                Some("5" | "6" | "517" | "40001" | "40P01" | "55P03" | "53300" | "57P01")
            ),
            _ => false,
        };
        if busy {
            ApiError::new(
                503,
                "UNAVAILABLE",
                "database temporarily unavailable; retry with the same Idempotency-Key",
            )
        } else {
            log(&format!("database error: {e}"));
            ApiError::new(500, "INTERNAL", "internal error")
        }
    }
}

fn log(msg: &str) {
    let _ = writeln!(std::io::stderr(), "[nari-app] {msg}");
}

pub fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).expect("operating system randomness is available");
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn new_uuid() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("operating system randomness is available");
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

pub fn is_canonical_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c == b'-',
            _ => c.is_ascii_digit() || (b'a'..=b'f').contains(c),
        })
}

pub fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub struct Input {
    map: Map<String, Value>,
}

impl Input {
    pub fn only(&self, allowed: &[&str]) -> Result<(), ApiError> {
        match self.map.keys().find(|k| !allowed.contains(&k.as_str())) {
            Some(k) => Err(ApiError::invalid(k, format!("unknown input field '{k}'"))),
            None => Ok(()),
        }
    }

    fn get(&self, name: &str) -> Result<&Value, ApiError> {
        self.map
            .get(name)
            .ok_or_else(|| ApiError::invalid(name, format!("'{name}' is required")))
    }

    pub fn text(&self, name: &str, min: usize, max: usize) -> Result<String, ApiError> {
        match self.get(name)? {
            Value::String(s) => {
                check_text(name, s, min, max)?;
                Ok(s.clone())
            }
            _ => Err(ApiError::invalid(name, format!("'{name}' must be text"))),
        }
    }

    pub fn boolean(&self, name: &str) -> Result<bool, ApiError> {
        self.get(name)?
            .as_bool()
            .ok_or_else(|| ApiError::invalid(name, format!("'{name}' must be true or false")))
    }

    pub fn uuid(&self, name: &str) -> Result<String, ApiError> {
        match self.get(name)? {
            Value::String(s) if is_canonical_uuid(s) => Ok(s.clone()),
            _ => Err(ApiError::invalid(
                name,
                format!("'{name}' must be a canonical lowercase UUID"),
            )),
        }
    }

    pub fn int(&self, name: &str) -> Result<i64, ApiError> {
        match self.get(name)?.as_i64() {
            Some(n) if (-MAX_SAFE_INT..=MAX_SAFE_INT).contains(&n) => Ok(n),
            _ => Err(ApiError::invalid(
                name,
                format!("'{name}' must be an integer within ±{MAX_SAFE_INT}"),
            )),
        }
    }

    pub fn into_value(self) -> Value {
        Value::Object(self.map)
    }

    pub fn page(&self) -> Result<(i64, Option<String>), ApiError> {
        self.only(&["limit", "after"])?;
        let limit = match self.map.get("limit") {
            None => 50,
            Some(v) => match v.as_i64() {
                Some(n) if (1..=100).contains(&n) => n,
                _ => {
                    return Err(ApiError::invalid(
                        "limit",
                        "'limit' must be an integer in 1..100",
                    ));
                }
            },
        };
        let after = match self.map.get("after") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if is_canonical_uuid(s) => Some(s.clone()),
            Some(_) => {
                return Err(ApiError::invalid(
                    "after",
                    "'after' must be a canonical lowercase UUID",
                ));
            }
        };
        Ok((limit, after))
    }
}

pub fn check_text(name: &str, s: &str, min: usize, max: usize) -> Result<(), ApiError> {
    let n = s.chars().count();
    if n < min || n > max {
        return Err(ApiError::invalid(
            name,
            format!("'{name}' must have {min}..{max} characters"),
        ));
    }
    Ok(())
}

fn in_range(n: Option<i64>) -> Result<i64, ApiError> {
    n.filter(|n| (-MAX_SAFE_INT..=MAX_SAFE_INT).contains(n))
        .ok_or_else(|| {
            ApiError::new(
                422,
                "OUT_OF_RANGE",
                "a computed value is outside the supported integer range",
            )
        })
}

pub fn int_add(a: i64, b: i64) -> Result<i64, ApiError> {
    in_range(a.checked_add(b))
}

pub fn int_sub(a: i64, b: i64) -> Result<i64, ApiError> {
    in_range(a.checked_sub(b))
}

pub fn int_mul(a: i64, b: i64) -> Result<i64, ApiError> {
    in_range(a.checked_mul(b))
}

pub fn int_neg(a: i64) -> Result<i64, ApiError> {
    in_range(a.checked_neg())
}

fn missing_column() -> ApiError {
    ApiError::new(500, "INTERNAL", "internal error")
}

pub fn rec_int(rec: &Value, field: &str) -> Result<i64, ApiError> {
    rec[field].as_i64().ok_or_else(missing_column)
}

pub fn rec_bool(rec: &Value, field: &str) -> Result<bool, ApiError> {
    rec[field].as_bool().ok_or_else(missing_column)
}

pub fn rec_text<'a>(rec: &'a Value, field: &str) -> Result<&'a str, ApiError> {
    rec[field].as_str().ok_or_else(missing_column)
}

pub enum ExtArg<'a> {
    Text(&'a str),
    Int(i64),
    Bool(bool),
}

fn extension_failed(name: &str, why: impl std::fmt::Display) -> ApiError {
    log(&format!("extension {name} failed: {why}"));
    ApiError::new(
        500,
        "EXTENSION_FAILED",
        format!("extension '{name}' failed"),
    )
}

pub fn native<T>(name: &'static str, f: impl FnOnce() -> T) -> Result<T, ApiError> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
        .map_err(|_| extension_failed(name, "panicked"))
}

pub fn ext_int(v: i64) -> Result<i64, ApiError> {
    in_range(Some(v))
}

pub fn ext_uuid(name: &'static str, v: String) -> Result<String, ApiError> {
    if is_canonical_uuid(&v) {
        Ok(v)
    } else {
        Err(extension_failed(
            name,
            "returned a value that is not a canonical UUID",
        ))
    }
}

#[cfg(feature = "wasm")]
pub mod wasm {
    use super::{ApiError, ExtArg, ext_uuid, extension_failed, in_range};
    use std::sync::OnceLock;
    use wasmi::{Config, Engine, Linker, Module, Store, StoreLimits, StoreLimitsBuilder};

    pub const FUEL: u64 = 20_000_000;
    pub const MEMORY_BYTES: usize = 32 << 20;
    pub const MAX_OUTPUT_BYTES: usize = 1 << 20;

    pub struct Wasm {
        pub name: &'static str,
        bytes: &'static [u8],
        module: OnceLock<Result<(Engine, Module), String>>,
    }

    impl Wasm {
        pub const fn new(name: &'static str, bytes: &'static [u8]) -> Self {
            Wasm {
                name,
                bytes,
                module: OnceLock::new(),
            }
        }

        fn compiled(&self) -> Result<&(Engine, Module), String> {
            self.module
                .get_or_init(|| {
                    let mut config = Config::default();
                    config.consume_fuel(true);
                    let engine = Engine::new(&config);
                    let module = Module::new(&engine, self.bytes).map_err(|e| e.to_string())?;
                    if let Some(i) = module.imports().next() {
                        return Err(format!(
                            "module imports {}::{}; extensions get no host functions",
                            i.module(),
                            i.name()
                        ));
                    }
                    Ok((engine, module))
                })
                .as_ref()
                .map_err(Clone::clone)
        }

        pub fn load(&self) -> Result<(), String> {
            self.compiled().map(|_| ())
        }

        fn run(&self, args: &[ExtArg]) -> Result<Vec<u8>, ApiError> {
            let fail = |e: &dyn std::fmt::Display| extension_failed(self.name, e);
            let (engine, module) = self.compiled().map_err(|e| fail(&e))?;
            let mut input = Vec::new();
            for a in args {
                match a {
                    ExtArg::Int(n) => input.extend_from_slice(&n.to_le_bytes()),
                    ExtArg::Bool(b) => input.push(u8::from(*b)),
                    ExtArg::Text(s) => {
                        let len = u32::try_from(s.len()).map_err(|_| fail(&"input too large"))?;
                        input.extend_from_slice(&len.to_le_bytes());
                        input.extend_from_slice(s.as_bytes());
                    }
                }
            }
            let len = u32::try_from(input.len()).map_err(|_| fail(&"input too large"))?;
            let limits = StoreLimitsBuilder::new()
                .memory_size(MEMORY_BYTES)
                .instances(1)
                .memories(1)
                .tables(1)
                .build();
            let mut store = Store::new(engine, limits);
            store.limiter(|l| l);
            store.set_fuel(FUEL).map_err(|e| fail(&e))?;
            let instance = Linker::<StoreLimits>::new(engine)
                .instantiate_and_start(&mut store, module)
                .map_err(|e| fail(&e))?;
            let memory = instance
                .get_memory(&store, "memory")
                .ok_or_else(|| fail(&"module exports no memory"))?;
            let alloc = instance
                .get_typed_func::<u32, u32>(&store, "nari_alloc")
                .map_err(|e| fail(&e))?;
            let call = instance
                .get_typed_func::<(), u64>(&store, "nari_call")
                .map_err(|e| fail(&e))?;
            let ptr = alloc.call(&mut store, len).map_err(|e| fail(&e))?;
            memory
                .write(&mut store, ptr as usize, &input)
                .map_err(|e| fail(&e))?;
            let packed = call.call(&mut store, ()).map_err(|e| fail(&e))?;
            let (ptr, len) = ((packed >> 32) as usize, (packed & 0xffff_ffff) as usize);
            if len > MAX_OUTPUT_BYTES {
                return Err(fail(&format!(
                    "returned {len} bytes; the limit is {MAX_OUTPUT_BYTES}"
                )));
            }
            let mut out = vec![0; len];
            memory.read(&store, ptr, &mut out).map_err(|e| fail(&e))?;
            Ok(out)
        }

        pub fn int(&self, args: &[ExtArg]) -> Result<i64, ApiError> {
            let bytes: [u8; 8] = self
                .run(args)?
                .try_into()
                .map_err(|_| extension_failed(self.name, "returned a malformed Int"))?;
            in_range(Some(i64::from_le_bytes(bytes)))
        }

        pub fn boolean(&self, args: &[ExtArg]) -> Result<bool, ApiError> {
            match self.run(args)?.as_slice() {
                [0] => Ok(false),
                [1] => Ok(true),
                _ => Err(extension_failed(self.name, "returned a malformed Bool")),
            }
        }

        pub fn text(&self, args: &[ExtArg]) -> Result<String, ApiError> {
            String::from_utf8(self.run(args)?)
                .map_err(|_| extension_failed(self.name, "returned invalid UTF-8"))
        }

        pub fn uuid(&self, args: &[ExtArg]) -> Result<String, ApiError> {
            ext_uuid(self.name, self.text(args)?)
        }
    }

    pub fn load(all: &[&Wasm]) -> bool {
        all.iter().all(|w| match w.load() {
            Ok(()) => true,
            Err(e) => {
                super::log(&format!("extension {} cannot load: {e}", w.name));
                false
            }
        })
    }
}

pub fn input_hash(action: &str, fields: &[(&str, Value)]) -> String {
    let mut sorted: Vec<&(&str, Value)> = fields.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(b.0));
    let mut obj = Map::new();
    for (k, v) in sorted {
        obj.insert((*k).to_string(), v.clone());
    }
    let canonical =
        serde_json::to_string(&json!({ "action": action, "input": obj })).unwrap_or_default();
    sha256_hex(canonical.as_bytes())
}

pub fn page(mut items: Vec<Value>, limit: i64) -> Result<Value, ApiError> {
    let more = items.len() as i64 > limit;
    items.truncate(limit as usize);
    let next = if more {
        items
            .last()
            .and_then(|v| v.get("id"))
            .cloned()
            .unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    Ok(json!({ "items": items, "next_cursor": next }))
}

pub enum Arg {
    Text(String),
    Int(i64),
    Null,
}

impl From<&str> for Arg {
    fn from(v: &str) -> Self {
        Arg::Text(v.to_string())
    }
}

impl From<String> for Arg {
    fn from(v: String) -> Self {
        Arg::Text(v)
    }
}

impl From<i64> for Arg {
    fn from(v: i64) -> Self {
        Arg::Int(v)
    }
}

impl From<bool> for Arg {
    fn from(v: bool) -> Self {
        Arg::Int(i64::from(v))
    }
}

impl From<Option<String>> for Arg {
    fn from(v: Option<String>) -> Self {
        v.map_or(Arg::Null, Arg::Text)
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Col {
    Text,
    Int,
    Bool,
}

pub type Cols<'a> = &'a [(&'a str, Col)];

macro_rules! bound {
    ($sql:expr, $args:expr) => {{
        let mut q = sqlx::query($sql);
        for a in $args {
            q = match a {
                Arg::Text(s) => q.bind(s.as_str()),
                Arg::Int(n) => q.bind(*n),
                Arg::Null => q.bind(None::<&str>),
            };
        }
        q
    }};
}

fn decode<R>(row: &R, cols: Cols<'_>) -> Result<Value, sqlx::Error>
where
    R: Row,
    usize: sqlx::ColumnIndex<R>,
    for<'r> String: sqlx::Decode<'r, R::Database> + sqlx::Type<R::Database>,
    for<'r> i64: sqlx::Decode<'r, R::Database> + sqlx::Type<R::Database>,
{
    let mut m = Map::with_capacity(cols.len());
    for (i, (name, col)) in cols.iter().enumerate() {
        let v = match col {
            Col::Text => Value::String(row.try_get::<String, _>(i)?),
            Col::Int => Value::from(row.try_get::<i64, _>(i)?),
            Col::Bool => Value::Bool(row.try_get::<i64, _>(i)? != 0),
        };
        m.insert((*name).to_string(), v);
    }
    Ok(Value::Object(m))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dialect {
    Sqlite,
    Postgres,
}

#[derive(Clone)]
pub enum Pool {
    Sqlite(SqlitePool),
    Postgres(PgPool),
}

pub enum Conn {
    Sqlite(Transaction<'static, Sqlite>),
    Postgres(Transaction<'static, Postgres>),
}

impl Pool {
    pub fn dialect(&self) -> Dialect {
        match self {
            Pool::Sqlite(_) => Dialect::Sqlite,
            Pool::Postgres(_) => Dialect::Postgres,
        }
    }

    pub async fn execute(&self, sql: &str, args: &[Arg]) -> Result<u64, sqlx::Error> {
        Ok(match self {
            Pool::Sqlite(p) => bound!(sql, args).execute(p).await?.rows_affected(),
            Pool::Postgres(p) => bound!(sql, args).execute(p).await?.rows_affected(),
        })
    }

    pub async fn fetch_all(
        &self,
        sql: &str,
        args: &[Arg],
        cols: Cols<'_>,
    ) -> Result<Vec<Value>, sqlx::Error> {
        match self {
            Pool::Sqlite(p) => bound!(sql, args)
                .fetch_all(p)
                .await?
                .iter()
                .map(|r| decode(r, cols))
                .collect(),
            Pool::Postgres(p) => bound!(sql, args)
                .fetch_all(p)
                .await?
                .iter()
                .map(|r| decode(r, cols))
                .collect(),
        }
    }

    async fn begin(&self) -> Result<Conn, sqlx::Error> {
        Ok(match self {
            Pool::Sqlite(p) => Conn::Sqlite(p.begin_with("BEGIN IMMEDIATE").await?),
            Pool::Postgres(p) => Conn::Postgres(p.begin().await?),
        })
    }

    async fn close(&self) {
        match self {
            Pool::Sqlite(p) => p.close().await,
            Pool::Postgres(p) => p.close().await,
        }
    }
}

impl Conn {
    pub async fn fetch_optional(
        &mut self,
        sql: &str,
        args: &[Arg],
        cols: Cols<'_>,
    ) -> Result<Option<Value>, sqlx::Error> {
        match self {
            Conn::Sqlite(c) => bound!(sql, args)
                .fetch_optional(&mut **c)
                .await?
                .map(|r| decode(&r, cols))
                .transpose(),
            Conn::Postgres(c) => bound!(sql, args)
                .fetch_optional(&mut **c)
                .await?
                .map(|r| decode(&r, cols))
                .transpose(),
        }
    }

    pub async fn fetch_one(
        &mut self,
        sql: &str,
        args: &[Arg],
        cols: Cols<'_>,
    ) -> Result<Value, sqlx::Error> {
        self.fetch_optional(sql, args, cols)
            .await?
            .ok_or(sqlx::Error::RowNotFound)
    }

    pub async fn execute(&mut self, sql: &str, args: &[Arg]) -> Result<u64, sqlx::Error> {
        Ok(match self {
            Conn::Sqlite(c) => bound!(sql, args).execute(&mut **c).await?.rows_affected(),
            Conn::Postgres(c) => bound!(sql, args).execute(&mut **c).await?.rows_affected(),
        })
    }

    async fn int(&mut self, sql: &str, args: &[Arg]) -> Result<i64, sqlx::Error> {
        let v = self.fetch_one(sql, args, &[("v", Col::Int)]).await?;
        Ok(v["v"].as_i64().unwrap_or_default())
    }

    async fn text(&mut self, sql: &str, args: &[Arg]) -> Result<Option<String>, sqlx::Error> {
        let v = self.fetch_optional(sql, args, &[("v", Col::Text)]).await?;
        Ok(v.and_then(|v| v["v"].as_str().map(str::to_string)))
    }

    async fn commit(self) -> Result<(), sqlx::Error> {
        match self {
            Conn::Sqlite(c) => c.commit().await,
            Conn::Postgres(c) => c.commit().await,
        }
    }

    async fn rollback(self) -> Result<(), sqlx::Error> {
        match self {
            Conn::Sqlite(c) => c.rollback().await,
            Conn::Postgres(c) => c.rollback().await,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FaultPoint {
    BeforeCommit,
    AfterCommit,
    OnRequest,
}

struct Shared {
    spec: &'static AppSpec,
    db: Pool,
    auth: Mutex<Auth>,
    rate: Mutex<HashMap<String, VecDeque<Instant>>>,
    permits: Arc<Semaphore>,
    writer: Arc<AsyncMutex<()>>,
    hosts: Vec<String>,
    origins: Vec<String>,
    instance: String,
    owner_hash: Option<String>,
    owner_token: Option<String>,
    metrics_token: Option<String>,
    fault: Option<(FaultPoint, String)>,
    mutations_per_minute: usize,
    shutdown: watch::Sender<bool>,
    telemetry: Telemetry,
    secure_cookies: bool,
    #[cfg_attr(not(feature = "adapters"), allow(dead_code))]
    endpoints: Vec<Endpoint>,
    egress_off: bool,
    egress: Mutex<BTreeMap<&'static str, BTreeMap<String, u64>>>,
    #[cfg(feature = "adapters")]
    http: reqwest::Client,
    #[cfg(feature = "oidc")]
    oidc: Option<oidc::Oidc>,
}

struct Event {
    action: &'static str,
    status: u16,
    micros: u64,
}

#[derive(Default)]
struct ActionStats {
    requests: u64,
    by_status: BTreeMap<u16, u64>,
    buckets: [u64; LATENCY_BOUNDS_US.len() + 1],
    max_us: u64,
    sum_us: u64,
}

impl ActionStats {
    fn add(&mut self, e: &Event) {
        self.requests += 1;
        *self.by_status.entry(e.status).or_default() += 1;
        let i = LATENCY_BOUNDS_US.partition_point(|b| *b < e.micros);
        self.buckets[i] += 1;
        self.max_us = self.max_us.max(e.micros);
        self.sum_us = self.sum_us.saturating_add(e.micros);
    }

    fn quantile_le(&self, q: f64) -> u64 {
        let rank = (self.requests as f64 * q).ceil().max(1.0) as u64;
        let mut seen = 0;
        for (i, n) in self.buckets.iter().enumerate() {
            seen += n;
            if seen >= rank {
                return LATENCY_BOUNDS_US.get(i).copied().unwrap_or(self.max_us);
            }
        }
        self.max_us
    }

    fn to_json(&self) -> Value {
        json!({
            "requests": self.requests,
            "by_status": self.by_status.iter().map(|(s, n)| (s.to_string(), json!(n))).collect::<Map<_, _>>(),
            "latency_us": {
                "p50_le": self.quantile_le(0.5),
                "p95_le": self.quantile_le(0.95),
                "max": self.max_us,
                "buckets": self.buckets,
            },
        })
    }
}

struct Telemetry {
    tx: mpsc::Sender<Event>,
    dropped: AtomicU64,
    stats: Arc<Mutex<BTreeMap<&'static str, ActionStats>>>,
    since_ms: i64,
}

impl Telemetry {
    fn start(capacity: usize) -> (Telemetry, mpsc::Receiver<Event>) {
        let (tx, rx) = mpsc::channel(capacity);
        let t = Telemetry {
            tx,
            dropped: AtomicU64::new(0),
            stats: Arc::new(Mutex::new(BTreeMap::new())),
            since_ms: now_ms(),
        };
        (t, rx)
    }

    fn record(&self, action: &'static str, status: u16, elapsed: Duration) {
        let micros = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
        if self
            .tx
            .try_send(Event {
                action,
                status,
                micros,
            })
            .is_err()
        {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn exposition(&self) -> String {
        let mut out = String::from(
            "# TYPE nari_action_requests_total counter\n# TYPE nari_action_duration_seconds histogram\n",
        );
        if let Ok(stats) = self.stats.lock() {
            for (action, s) in stats.iter() {
                for (status, n) in &s.by_status {
                    out.push_str(&format!(
                        "nari_action_requests_total{{action=\"{action}\",status=\"{status}\"}} {n}\n"
                    ));
                }
                let mut seen = 0;
                for (i, n) in s.buckets.iter().enumerate() {
                    seen += n;
                    let le = match LATENCY_BOUNDS_US.get(i) {
                        Some(us) => format!("{}", *us as f64 / 1e6),
                        None => "+Inf".to_string(),
                    };
                    out.push_str(&format!(
                        "nari_action_duration_seconds_bucket{{action=\"{action}\",le=\"{le}\"}} {seen}\n"
                    ));
                }
                out.push_str(&format!(
                    "nari_action_duration_seconds_sum{{action=\"{action}\"}} {}\nnari_action_duration_seconds_count{{action=\"{action}\"}} {}\n",
                    s.sum_us as f64 / 1e6,
                    s.requests
                ));
            }
        }
        out.push_str(&format!(
            "# TYPE nari_telemetry_dropped_events_total counter\nnari_telemetry_dropped_events_total {}\n",
            self.dropped.load(Ordering::Relaxed)
        ));
        out
    }

    fn snapshot(&self) -> Value {
        let actions: Map<String, Value> = self
            .stats
            .lock()
            .map(|s| {
                s.iter()
                    .map(|(k, v)| (k.to_string(), v.to_json()))
                    .collect()
            })
            .unwrap_or_default();
        json!({
            "since_ms": self.since_ms,
            "queue_capacity": self.tx.max_capacity(),
            "queued": self.tx.max_capacity() - self.tx.capacity(),
            "dropped_events": self.dropped.load(Ordering::Relaxed),
            "latency_bounds_us": LATENCY_BOUNDS_US,
            "actions": actions,
        })
    }
}

const WORKFLOW_POLL: Duration = Duration::from_millis(250);
const WORKFLOW_BATCH: i64 = 32;
const WORKFLOW_MAX_ATTEMPTS: i64 = 5;
const WORKFLOW_COLS: Cols<'static> = &[
    ("id", Col::Text),
    ("version", Col::Text),
    ("actor", Col::Text),
    ("event", Col::Text),
    ("step", Col::Int),
    ("attempts", Col::Int),
    ("lease_ms", Col::Int),
];

enum StepOutcome {
    Hold,
    Next(i64),
    Retry(String),
    Failed(String),
}

async fn run_workflows(app: Arc<Shared>) {
    if app.spec.workflows.is_empty() {
        return;
    }
    let mut stop = app.shutdown.subscribe();
    let mut pruned_ms = 0;
    loop {
        if now_ms() - pruned_ms >= 60_000 {
            pruned_ms = now_ms();
            for w in app
                .spec
                .workflows
                .iter()
                .filter(|w| w.keep_finished_days > 0)
            {
                let before = pruned_ms - i64::from(w.keep_finished_days) * 86_400_000;
                if let Err(e) = app
                    .db
                    .execute(
                        "DELETE FROM \"_nari_workflows\" WHERE \"workflow\" = $1 AND \"state\" = 'done' AND \"updated_ms\" < $2",
                        &[w.name.into(), before.into()],
                    )
                    .await
                {
                    log(&format!("workflow retention: {e}"));
                }
            }
        }
        let worked = match workflow_tick(&app).await {
            Ok(n) => n > 0,
            Err(e) => {
                log(&format!("workflow runner: {e}"));
                false
            }
        };
        if *stop.borrow() {
            return;
        }
        if !worked {
            tokio::select! {
                _ = tokio::time::sleep(WORKFLOW_POLL) => {}
                _ = stop.wait_for(|v| *v) => return,
            }
        }
    }
}

async fn workflow_tick(app: &Arc<Shared>) -> Result<usize, sqlx::Error> {
    let now = now_ms();
    let versions: Vec<String> = (0..app.spec.workflows.len())
        .map(|i| format!("${}", i + 2))
        .collect();
    let sql = format!(
        "SELECT \"id\", \"version\", \"actor\", \"event\", \"step\", \"attempts\", \"lease_ms\" FROM \"_nari_workflows\" WHERE \"state\" = 'running' AND \"due_ms\" <= $1 AND \"lease_ms\" <= $1 AND \"version\" IN ({}) ORDER BY \"due_ms\" ASC LIMIT {WORKFLOW_BATCH}",
        versions.join(", ")
    );
    let mut args: Vec<Arg> = vec![now.into()];
    args.extend(app.spec.workflows.iter().map(|w| Arg::from(w.version)));
    let rows = app.db.fetch_all(&sql, &args, WORKFLOW_COLS).await?;
    let longest = app
        .spec
        .adapters
        .iter()
        .map(|a| a.timeout_ms)
        .chain([app.spec.request_timeout_ms])
        .max()
        .unwrap_or(30_000);
    let lease_ms = i64::try_from(longest).unwrap_or(30_000) * 2 + 5_000;
    let mut advanced = 0;
    for row in rows {
        let text = |k: &str| row[k].as_str().unwrap_or_default().to_string();
        let int = |k: &str| row[k].as_i64().unwrap_or_default();
        let (id, version) = (text("id"), text("version"));
        let Some(w) = app.spec.workflows.iter().find(|w| w.version == version) else {
            continue;
        };
        let claimed = app
            .db
            .execute(
                "UPDATE \"_nari_workflows\" SET \"lease_ms\" = $1 WHERE \"id\" = $2 AND \"lease_ms\" = $3 AND \"state\" = 'running'",
                &[(now_ms() + lease_ms).into(), id.clone().into(), int("lease_ms").into()],
            )
            .await?;
        if claimed != 1 {
            continue;
        }
        let step = int("step");
        let attempts = int("attempts");
        let outcome = run_step(app, w, &id, &text("actor"), &text("event"), step).await;
        let now = now_ms();
        let last = usize::try_from(step + 1).is_ok_and(|n| n >= w.steps.len());
        let (sql, args): (&str, Vec<Arg>) = match outcome {
            StepOutcome::Hold => (
                "UPDATE \"_nari_workflows\" SET \"due_ms\" = $1, \"lease_ms\" = 0, \"updated_ms\" = $2 WHERE \"id\" = $3",
                vec![(now + 60_000).into(), now.into(), id.clone().into()],
            ),
            StepOutcome::Next(_) if last => (
                "UPDATE \"_nari_workflows\" SET \"step\" = $1, \"state\" = 'done', \"attempts\" = 0, \"lease_ms\" = 0, \"updated_ms\" = $2 WHERE \"id\" = $3",
                vec![(step + 1).into(), now.into(), id.clone().into()],
            ),
            StepOutcome::Next(due) => (
                "UPDATE \"_nari_workflows\" SET \"step\" = $1, \"due_ms\" = $2, \"attempts\" = 0, \"lease_ms\" = 0, \"updated_ms\" = $3 WHERE \"id\" = $4",
                vec![(step + 1).into(), due.into(), now.into(), id.clone().into()],
            ),
            StepOutcome::Retry(code) if attempts + 1 < WORKFLOW_MAX_ATTEMPTS => (
                "UPDATE \"_nari_workflows\" SET \"attempts\" = $1, \"due_ms\" = $2, \"error\" = $3, \"lease_ms\" = 0, \"updated_ms\" = $4 WHERE \"id\" = $5",
                vec![
                    (attempts + 1).into(),
                    (now + 1000 * (1 << attempts.min(10))).into(),
                    code.into(),
                    now.into(),
                    id.clone().into(),
                ],
            ),
            StepOutcome::Retry(code) | StepOutcome::Failed(code) => {
                log(&format!(
                    "workflow {} instance {id} failed at step {step}: {code}",
                    w.name
                ));
                (
                    "UPDATE \"_nari_workflows\" SET \"state\" = 'failed', \"error\" = $1, \"lease_ms\" = 0, \"updated_ms\" = $2 WHERE \"id\" = $3",
                    vec![code.into(), now.into(), id.clone().into()],
                )
            }
        };
        app.db.execute(sql, &args).await?;
        advanced += 1;
    }
    Ok(advanced)
}

async fn run_step(
    app: &Arc<Shared>,
    w: &WorkflowSpec,
    id: &str,
    actor: &str,
    event: &str,
    step: i64,
) -> StepOutcome {
    let index = usize::try_from(step).unwrap_or(usize::MAX);
    let arguments = match w.steps.get(index) {
        Some(Step::Wait(seconds)) => return StepOutcome::Next(now_ms() + seconds * 1000),
        Some(Step::Run { arguments, .. } | Step::Send { arguments, .. }) => arguments,
        None => return StepOutcome::Next(now_ms()),
    };
    let Ok(event) = serde_json::from_str::<Value>(event) else {
        return StepOutcome::Failed("INTERNAL".into());
    };
    let map = match arguments(&event) {
        Ok(map) => map,
        Err(e) if e.status >= 500 => return StepOutcome::Retry(e.code.into()),
        Err(e) => return StepOutcome::Failed(e.code.into()),
    };
    let action = match &w.steps[index] {
        Step::Send {
            adapter,
            method,
            path,
            ..
        } => {
            return send(
                app,
                adapter,
                method,
                path,
                map,
                &format!("nari-{id}-{step}"),
            )
            .await;
        }
        Step::Run { action, .. } => *action,
        Step::Wait(_) => return StepOutcome::Next(now_ms()),
    };
    let Some(spec) = app.spec.actions.iter().find(|a| a.name == action) else {
        return StepOutcome::Failed("UNKNOWN_ACTION".into());
    };
    let ctx = Ctx {
        shared: app.clone(),
        actor: actor.to_string(),
        action: spec.name,
        key: Some(format!("workflow {id} {step}")),
    };
    let started = Instant::now();
    let timeout = Duration::from_millis(app.spec.request_timeout_ms);
    let result = tokio::time::timeout(timeout, (spec.handler)(ctx, Input { map })).await;
    let status = match &result {
        Ok(Ok(_)) => 200,
        Ok(Err(e)) => e.status,
        Err(_) => 503,
    };
    app.telemetry.record(spec.name, status, started.elapsed());
    match result {
        Ok(Ok(_)) => StepOutcome::Next(now_ms()),
        Ok(Err(e)) if e.status < 500 => StepOutcome::Failed(e.code.into()),
        Ok(Err(e)) => StepOutcome::Retry(e.code.into()),
        Err(_) => StepOutcome::Retry("TIMEOUT".into()),
    }
}

#[cfg(feature = "adapters")]
async fn deliver(
    http: &reqwest::Client,
    ep: &Endpoint,
    method: &str,
    path: &str,
    body: String,
    key: &str,
) -> Result<u16, &'static str> {
    let method = reqwest::Method::from_bytes(method.as_bytes()).unwrap_or(reqwest::Method::POST);
    let mut req = http
        .request(method, format!("{}{path}", ep.url))
        .timeout(ep.timeout)
        .header("content-type", "application/json")
        .header("idempotency-key", key)
        .header("user-agent", "imanari-runtime")
        .body(body);
    if let Some(secret) = &ep.secret {
        req = req.bearer_auth(secret);
    }
    match req.send().await {
        Ok(resp) => Ok(resp.status().as_u16()),
        Err(e) if e.is_timeout() => Err("timeout"),
        Err(_) => Err("unreachable"),
    }
}

#[cfg(feature = "adapters")]
async fn remedy_call(remedy: &RemedySpec, endpoints: &[Endpoint], key: &str) -> String {
    let Some(ep) = endpoints.iter().find(|e| e.name == remedy.adapter) else {
        return "unknown_adapter".into();
    };
    let Ok(http) = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
    else {
        return "unreachable".into();
    };
    match deliver(&http, ep, remedy.method, remedy.path, "{}".into(), key).await {
        Ok(status) => status.to_string(),
        Err(label) => label.into(),
    }
}

#[cfg(not(feature = "adapters"))]
async fn remedy_call(_: &RemedySpec, _: &[Endpoint], _: &str) -> String {
    "adapters_disabled".into()
}

async fn remedy(spec: &AppSpec, name: &str) -> ExitCode {
    let Some(remedy) = spec.remedies.iter().find(|r| r.name == name) else {
        log(&format!("unknown remedy '{name}'"));
        return ExitCode::from(EXIT_CONFIG);
    };
    let status = if egress_off() {
        "held".to_string()
    } else {
        match endpoints(spec) {
            Ok(endpoints) => {
                let key = std::env::var("NARI_REMEDY_KEY").unwrap_or_else(|_| new_uuid());
                remedy_call(remedy, &endpoints, &format!("nari-remedy-{key}")).await
            }
            Err(m) => {
                log(&m);
                return ExitCode::from(EXIT_CONFIG);
            }
        }
    };
    let ok = status.parse::<u16>().is_ok_and(|s| (200..300).contains(&s));
    println!(
        "NARI_REMEDY {}",
        json!({ "name": remedy.name, "adapter": remedy.adapter, "status": status, "ok": ok })
    );
    ExitCode::SUCCESS
}

#[cfg(feature = "adapters")]
async fn send(
    app: &Arc<Shared>,
    adapter: &'static str,
    method: &str,
    path: &str,
    map: Map<String, Value>,
    key: &str,
) -> StepOutcome {
    if app.egress_off {
        return StepOutcome::Hold;
    }
    let Some(ep) = app.endpoints.iter().find(|e| e.name == adapter) else {
        return StepOutcome::Failed("UNKNOWN_ADAPTER".into());
    };
    let body = Value::Object(map).to_string();
    let (outcome, label) = match deliver(&app.http, ep, method, path, body, key).await {
        Ok(status) => {
            let code = format!("ADAPTER_HTTP_{status}");
            match status {
                200..=299 => (StepOutcome::Next(now_ms()), status.to_string()),
                408 | 425 | 429 | 500..=599 => (StepOutcome::Retry(code), status.to_string()),
                _ => (StepOutcome::Failed(code), status.to_string()),
            }
        }
        Err(label) => (
            StepOutcome::Retry(format!("ADAPTER_{}", label.to_uppercase())),
            label.to_string(),
        ),
    };
    if let Ok(mut stats) = app.egress.lock() {
        *stats.entry(adapter).or_default().entry(label).or_default() += 1;
    }
    outcome
}

#[cfg(not(feature = "adapters"))]
async fn send(
    app: &Arc<Shared>,
    _: &'static str,
    _: &str,
    _: &str,
    _: Map<String, Value>,
    _: &str,
) -> StepOutcome {
    match app.egress_off {
        true => StepOutcome::Hold,
        false => StepOutcome::Failed("ADAPTERS_DISABLED".into()),
    }
}

async fn workflow_counts(app: &Shared) -> Option<Value> {
    if app.spec.workflows.is_empty() {
        return None;
    }
    let rows = app
        .db
        .fetch_all(
            "SELECT \"version\", \"state\", count(*) FROM \"_nari_workflows\" GROUP BY \"version\", \"state\"",
            &[],
            &[("version", Col::Text), ("state", Col::Text), ("n", Col::Int)],
        )
        .await
        .ok()?;
    let mut out = Map::new();
    for w in app.spec.workflows {
        out.insert(
            w.name.into(),
            json!({ "running": 0, "done": 0, "failed": 0 }),
        );
    }
    let mut other = 0;
    for r in rows {
        let n = r["n"].as_i64().unwrap_or_default();
        let state = r["state"].as_str().unwrap_or_default();
        match app
            .spec
            .workflows
            .iter()
            .find(|w| Some(w.version) == r["version"].as_str())
        {
            Some(w) => out[w.name][state] = json!(n),
            None if state == "running" => other += n,
            None => {}
        }
    }
    Some(json!({ "current": out, "running_other_versions": other }))
}

async fn drain_telemetry(
    mut rx: mpsc::Receiver<Event>,
    stats: Arc<Mutex<BTreeMap<&'static str, ActionStats>>>,
) {
    let mut batch = Vec::with_capacity(TELEMETRY_BATCH);
    while rx.recv_many(&mut batch, TELEMETRY_BATCH).await > 0 {
        if let Ok(mut s) = stats.lock() {
            for e in &batch {
                s.entry(e.action).or_default().add(e);
            }
        }
        batch.clear();
    }
}

struct Session {
    actor: Option<(String, String)>,
    csrf: String,
    controller: bool,
    expires: Instant,
}

struct Auth {
    sessions: HashMap<String, Session>,
    user_tokens: Vec<String>,
    bootstrap: Option<(String, Instant)>,
}

#[derive(Clone)]
pub struct Ctx {
    shared: Arc<Shared>,
    actor: String,
    action: &'static str,
    key: Option<String>,
}

pub enum Begin {
    Replay(Value),
    Fresh(Tx),
}

pub struct Tx {
    tx: Conn,
    hash: String,
    _writer: Option<OwnedMutexGuard<()>>,
}

impl Tx {
    pub fn conn(&mut self) -> &mut Conn {
        &mut self.tx
    }
}

impl Ctx {
    pub fn actor(&self) -> &str {
        &self.actor
    }

    pub fn db(&self) -> &Pool {
        &self.shared.db
    }

    fn fault(&self, point: FaultPoint) {
        if let Some((p, action)) = &self.shared.fault
            && *p == point
            && action == self.action
        {
            log(&format!("fault injection {point:?} in {}", self.action));
            std::process::abort();
        }
    }

    pub async fn begin_mutation(&self, input_hash: String) -> Result<Begin, ApiError> {
        let key = self.key.as_deref().unwrap_or_default();
        let writer = match self.shared.db {
            Pool::Sqlite(_) => Some(self.shared.writer.clone().lock_owned().await),
            Pool::Postgres(_) => None,
        };
        let mut tx = self.shared.db.begin().await?;
        if let Conn::Postgres(_) = tx {
            tx.execute(
                "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
                &[Arg::Text(json!([self.actor, self.action, key]).to_string())],
            )
            .await?;
        }
        let found = tx
            .fetch_optional(
                "SELECT \"input_sha256\", \"response\" FROM \"_nari_receipts\" WHERE \"actor\" = $1 AND \"action\" = $2 AND \"key\" = $3",
                &[self.actor().into(), self.action.into(), key.into()],
                &[("hash", Col::Text), ("response", Col::Text)],
            )
            .await?;
        if let Some(found) = found {
            tx.rollback().await?;
            let hash = found["hash"].as_str().unwrap_or_default();
            let response = found["response"].as_str().unwrap_or_default();
            if hash != input_hash {
                return Err(ApiError::new(
                    409,
                    "IDEMPOTENCY_CONFLICT",
                    "this Idempotency-Key was already used with different input",
                ));
            }
            let data = serde_json::from_str(response)
                .map_err(|_| ApiError::new(500, "INTERNAL", "internal error"))?;
            return Ok(Begin::Replay(data));
        }
        Ok(Begin::Fresh(Tx {
            tx,
            hash: input_hash,
            _writer: writer,
        }))
    }

    pub async fn commit_mutation(&self, mut tx: Tx, data: Value) -> Result<Value, ApiError> {
        let key = self.key.as_deref().unwrap_or_default();
        for w in self
            .shared
            .spec
            .workflows
            .iter()
            .filter(|w| w.on == self.action)
        {
            let now = now_ms();
            tx.tx
                .execute(
                    "INSERT INTO \"_nari_workflows\" (\"id\", \"workflow\", \"version\", \"actor\", \"event\", \"step\", \"state\", \"attempts\", \"due_ms\", \"lease_ms\", \"error\", \"created_ms\", \"updated_ms\") VALUES ($1, $2, $3, $4, $5, 0, 'running', 0, $6, 0, '', $6, $6)",
                    &[
                        new_uuid().into(),
                        w.name.into(),
                        w.version.into(),
                        self.actor().into(),
                        data.to_string().into(),
                        now.into(),
                    ],
                )
                .await?;
        }
        tx.tx
            .execute(
                "INSERT INTO \"_nari_receipts\" (\"actor\", \"action\", \"key\", \"input_sha256\", \"response\", \"created_ms\") VALUES ($1, $2, $3, $4, $5, $6)",
                &[
                    self.actor().into(),
                    self.action.into(),
                    key.into(),
                    tx.hash.clone().into(),
                    data.to_string().into(),
                    now_ms().into(),
                ],
            )
            .await?;
        self.fault(FaultPoint::BeforeCommit);
        tx.tx.commit().await?;
        self.fault(FaultPoint::AfterCommit);
        Ok(data)
    }

    pub async fn reject(&self, tx: Tx, error: ApiError) -> ApiError {
        let _ = tx.tx.rollback().await;
        error
    }

    pub async fn update_miss(
        &self,
        mut tx: Tx,
        exists_sql: &str,
        id: &str,
        expected: i64,
    ) -> ApiError {
        let current = tx
            .tx
            .fetch_optional(
                exists_sql,
                &[id.into(), self.actor().into()],
                &[("revision", Col::Int)],
            )
            .await
            .map(|row| row.and_then(|r| r["revision"].as_i64()));
        let _ = tx.tx.rollback().await;
        match current {
            Err(e) => e.into(),
            Ok(None) => ApiError::not_found(),
            Ok(Some(rev)) if rev == expected && rev >= MAX_SAFE_INT => ApiError::new(
                409,
                "REVISION_EXHAUSTED",
                "record revision cannot be incremented further",
            ),
            Ok(Some(_)) => ApiError::new(
                409,
                "REVISION_CONFLICT",
                "the record changed since it was loaded; refresh and retry",
            ),
        }
    }
}

fn json_response(status: u16, body: Value) -> Response {
    let mut resp = (
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        body.to_string(),
    )
        .into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    resp
}

fn error_response(e: ApiError, request_id: &str) -> Response {
    let mut err = json!({ "code": e.code, "message": e.message });
    if let Some(f) = e.field {
        err["field"] = Value::String(f);
    }
    if let Some(r) = e.rule {
        err["rule"] = Value::String(r.into());
    }
    json_response(e.status, json!({ "error": err, "request_id": request_id }))
}

fn secure_headers(mut resp: Response) -> Response {
    let h = resp.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        "cross-origin-opener-policy",
        HeaderValue::from_static("same-origin"),
    );
    h.insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static("same-origin"),
    );
    resp
}

fn header_str(h: &HeaderMap, name: impl axum::http::header::AsHeaderName) -> Option<&str> {
    h.get(name).and_then(|v| v.to_str().ok())
}

fn cookie<'a>(h: &'a HeaderMap, name: &str) -> Option<&'a str> {
    h.get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v)
}

fn cookie_header(name: &str, value: &str, attrs: &str, secure: bool) -> HeaderValue {
    let secure = if secure { "; Secure" } else { "" };
    HeaderValue::from_str(&format!("{name}={value}; HttpOnly; {attrs}{secure}"))
        .expect("hex token forms a valid header")
}

fn session_cookie(name: &str, token: &str, secure: bool) -> HeaderValue {
    cookie_header(
        name,
        token,
        &format!("SameSite=Strict; Path=/; Max-Age={}", SESSION_TTL.as_secs()),
        secure,
    )
}

impl Shared {
    fn guard(&self, h: &HeaderMap, state_changing: bool) -> Result<(), ApiError> {
        let host = header_str(h, header::HOST).unwrap_or_default();
        if h.get_all(header::HOST).iter().count() != 1 || !self.hosts.iter().any(|a| a == host) {
            return Err(ApiError::new(403, "FORBIDDEN", "unexpected Host header"));
        }
        if state_changing {
            if let Some(origin) = header_str(h, header::ORIGIN)
                && !self.origins.iter().any(|o| o == origin)
            {
                return Err(ApiError::new(
                    403,
                    "FORBIDDEN",
                    "cross-origin request rejected",
                ));
            }
            if header_str(h, "sec-fetch-site").is_some_and(|s| s != "same-origin" && s != "none") {
                return Err(ApiError::new(
                    403,
                    "FORBIDDEN",
                    "cross-site request rejected",
                ));
            }
        }
        Ok(())
    }

    async fn hydrate(&self, h: &HeaderMap) {
        if matches!(self.spec.identity, Identity::LocalDev) {
            return;
        }
        let Some(token) = cookie(h, "nari_session").filter(|t| !t.is_empty()) else {
            return;
        };
        if self
            .auth
            .lock()
            .expect("auth lock")
            .sessions
            .contains_key(token)
        {
            return;
        }
        let now = now_ms();
        let found = self
            .db
            .fetch_all(
                "SELECT \"actor\", \"label\", \"csrf\", \"expires_ms\" FROM \"_nari_sessions\" WHERE \"token_sha256\" = $1 AND \"expires_ms\" > $2",
                &[sha256_hex(token.as_bytes()).into(), now.into()],
                &[
                    ("actor", Col::Text),
                    ("label", Col::Text),
                    ("csrf", Col::Text),
                    ("expires_ms", Col::Int),
                ],
            )
            .await;
        let Some(row) = found.ok().and_then(|rows| rows.into_iter().next()) else {
            return;
        };
        let text = |k: &str| row[k].as_str().unwrap_or_default().to_string();
        let left = u64::try_from(row["expires_ms"].as_i64().unwrap_or(now) - now).unwrap_or(0);
        self.auth.lock().expect("auth lock").sessions.insert(
            token.to_string(),
            Session {
                actor: Some((text("label"), text("actor"))),
                csrf: text("csrf"),
                controller: false,
                expires: Instant::now() + Duration::from_millis(left),
            },
        );
    }

    fn owner(&self, h: &HeaderMap, state_changing: bool) -> bool {
        let token = header_str(h, "x-nari-owner").unwrap_or_default();
        self.guard(h, state_changing).is_ok()
            && self.owner_token.as_deref().is_some_and(|t| same(t, token))
    }

    fn session<'a>(&self, auth: &'a mut Auth, h: &HeaderMap, name: &str) -> Option<&'a Session> {
        let token = cookie(h, name)?;
        let expired = auth
            .sessions
            .get(token)
            .is_some_and(|s| s.expires <= Instant::now());
        if expired {
            auth.sessions.remove(token);
            return None;
        }
        auth.sessions.get(token)
    }

    fn actor(&self, h: &HeaderMap) -> Result<String, ApiError> {
        let mut auth = self.auth.lock().expect("auth lock");
        let s = self
            .session(&mut auth, h, "nari_session")
            .filter(|s| !s.controller)
            .ok_or_else(|| ApiError::new(401, "UNAUTHENTICATED", "sign in first"))?;
        let csrf = header_str(h, "x-nari-csrf").unwrap_or_default();
        if !same(csrf, &s.csrf) {
            return Err(ApiError::new(
                403,
                "FORBIDDEN",
                "missing or invalid X-Nari-CSRF header",
            ));
        }
        s.actor
            .as_ref()
            .map(|(_, id)| id.clone())
            .ok_or_else(|| ApiError::new(401, "UNAUTHENTICATED", "session has no actor"))
    }

    fn rate_limited(&self, actor: &str) -> bool {
        let mut rate = self.rate.lock().expect("rate lock");
        let q = rate.entry(actor.to_string()).or_default();
        let now = Instant::now();
        while q
            .front()
            .is_some_and(|t| now.duration_since(*t) >= Duration::from_secs(60))
        {
            q.pop_front();
        }
        if q.len() >= self.mutations_per_minute {
            return true;
        }
        q.push_back(now);
        false
    }
}

async fn drain(body: Body, limit: usize) -> Result<axum::body::Bytes, ApiError> {
    axum::body::to_bytes(body, limit).await.map_err(|_| {
        ApiError::new(
            413,
            "PAYLOAD_TOO_LARGE",
            format!("request body exceeds {limit} bytes"),
        )
    })
}

fn parse_json(
    bytes: Result<axum::body::Bytes, ApiError>,
    h: &HeaderMap,
) -> Result<Map<String, Value>, ApiError> {
    let bytes = bytes?;
    let ctype = header_str(h, header::CONTENT_TYPE).unwrap_or_default();
    if !ctype
        .split(';')
        .next()
        .is_some_and(|t| t.trim().eq_ignore_ascii_case("application/json"))
    {
        return Err(ApiError::new(
            400,
            "INVALID_INPUT",
            "Content-Type must be application/json",
        ));
    }
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(Value::Object(m)) => Ok(m),
        Ok(_) => Err(ApiError::new(
            400,
            "INVALID_INPUT",
            "request body must be a JSON object",
        )),
        Err(_) => Err(ApiError::new(
            400,
            "INVALID_INPUT",
            "request body is not valid JSON",
        )),
    }
}

async fn action_route(
    State(app): State<Arc<Shared>>,
    Path(name): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let started = Instant::now();
    let request_id = new_uuid();
    let result = match app.permits.clone().try_acquire_owned() {
        Ok(permit) => {
            let bytes = drain(body, app.spec.request_limit_bytes).await;
            let r = handle_action(app.clone(), &name, &headers, bytes).await;
            drop(permit);
            r
        }
        Err(_) => Err(ApiError::new(
            429,
            "RATE_LIMITED",
            "server is at its concurrent request limit",
        )),
    };
    let resp = match result {
        Ok(data) => json_response(200, json!({ "data": data, "request_id": request_id })),
        Err(e) => error_response(e, &request_id),
    };
    let action = app
        .spec
        .actions
        .iter()
        .find(|a| a.name == name)
        .map_or("(unknown)", |a| a.name);
    app.telemetry
        .record(action, resp.status().as_u16(), started.elapsed());
    secure_headers(resp)
}

async fn handle_action(
    app: Arc<Shared>,
    name: &str,
    h: &HeaderMap,
    body: Result<axum::body::Bytes, ApiError>,
) -> Result<Value, ApiError> {
    app.guard(h, true)?;
    client_contract(app.spec, h)?;
    let spec = app
        .spec
        .actions
        .iter()
        .find(|a| a.name == name)
        .ok_or_else(|| ApiError::new(404, "UNKNOWN_ACTION", "no such action"))?;
    app.hydrate(h).await;
    let actor = app.actor(h)?;
    let key = if spec.mutates {
        let key = header_str(h, "idempotency-key").unwrap_or_default();
        if key.is_empty() || key.len() > 128 || !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(ApiError::new(
                400,
                "INVALID_INPUT",
                "mutations require an Idempotency-Key header of 1..128 visible ASCII characters",
            ));
        }
        if app.rate_limited(&actor) {
            return Err(ApiError::new(
                429,
                "RATE_LIMITED",
                "too many mutations; retry later",
            ));
        }
        Some(key.to_string())
    } else {
        None
    };
    let map = parse_json(body, h)?;
    let ctx = Ctx {
        shared: app.clone(),
        actor,
        action: spec.name,
        key,
    };
    ctx.fault(FaultPoint::OnRequest);
    let timeout = Duration::from_millis(app.spec.request_timeout_ms);
    match tokio::time::timeout(timeout, (spec.handler)(ctx, Input { map })).await {
        Ok(r) => r,
        Err(_) => Err(ApiError::new(
            503,
            "TIMEOUT",
            "request timed out; the write may or may not have committed, retry with the same Idempotency-Key",
        )),
    }
}

async fn bootstrap_route(
    State(app): State<Arc<Shared>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let rid = new_uuid();
    let bytes = drain(body, 1024).await;
    let result: Result<Response, ApiError> = async {
        app.guard(&headers, true)?;
        let map = parse_json(bytes, &headers)?;
        let token = map.get("token").and_then(Value::as_str).unwrap_or_default();
        let mut auth = app.auth.lock().expect("auth lock");
        let valid =
            matches!(&auth.bootstrap, Some((t, exp)) if same(t, token) && *exp > Instant::now());
        if !valid {
            return Err(ApiError::new(
                401,
                "UNAUTHENTICATED",
                "bootstrap token is invalid, used or expired",
            ));
        }
        auth.bootstrap = None;
        let controller = random_hex(32);
        auth.sessions.insert(
            controller.clone(),
            Session {
                actor: None,
                csrf: random_hex(32),
                controller: true,
                expires: Instant::now() + SESSION_TTL,
            },
        );
        let user = auth.user_tokens[0].clone();
        let mut resp = json_response(200, json!({ "data": { "ok": true }, "request_id": rid }));
        resp.headers_mut().append(
            header::SET_COOKIE,
            session_cookie("nari_dev", &controller, app.secure_cookies),
        );
        resp.headers_mut().append(
            header::SET_COOKIE,
            session_cookie("nari_session", &user, app.secure_cookies),
        );
        Ok(resp)
    }
    .await;
    secure_headers(result.unwrap_or_else(|e| error_response(e, &rid)))
}

async fn select_route(State(app): State<Arc<Shared>>, headers: HeaderMap, body: Body) -> Response {
    let rid = new_uuid();
    let bytes = drain(body, 1024).await;
    let result: Result<Response, ApiError> = async {
        app.guard(&headers, true)?;
        {
            let mut auth = app.auth.lock().expect("auth lock");
            let s = app
                .session(&mut auth, &headers, "nari_dev")
                .filter(|s| s.controller)
                .ok_or_else(|| {
                    ApiError::new(
                        401,
                        "UNAUTHENTICATED",
                        "development controller session required",
                    )
                })?;
            if !same(
                header_str(&headers, "x-nari-csrf").unwrap_or_default(),
                &s.csrf,
            ) {
                return Err(ApiError::new(
                    403,
                    "FORBIDDEN",
                    "missing or invalid X-Nari-CSRF header",
                ));
            }
        }
        let map = parse_json(bytes, &headers)?;
        let user = map.get("user").and_then(Value::as_str).unwrap_or_default();
        let idx = SEEDED_USERS
            .iter()
            .position(|(k, _, _)| *k == user)
            .ok_or_else(|| ApiError::invalid("user", "unknown development user"))?;
        let token = app.auth.lock().expect("auth lock").user_tokens[idx].clone();
        let mut resp = json_response(200, json!({ "data": { "user": user }, "request_id": rid }));
        resp.headers_mut().append(
            header::SET_COOKIE,
            session_cookie("nari_session", &token, app.secure_cookies),
        );
        Ok(resp)
    }
    .await;
    secure_headers(result.unwrap_or_else(|e| error_response(e, &rid)))
}

async fn session_route(State(app): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    let rid = new_uuid();
    if let Err(e) = app.guard(&headers, false) {
        return secure_headers(error_response(e, &rid));
    }
    app.hydrate(&headers).await;
    let mut auth = app.auth.lock().expect("auth lock");
    let user = app
        .session(&mut auth, &headers, "nari_session")
        .filter(|s| !s.controller)
        .map(|s| {
            let (label, id) = s.actor.clone().unwrap_or_default();
            json!({ "id": id, "label": label, "csrf": s.csrf })
        });
    let dev = app
        .session(&mut auth, &headers, "nari_dev")
        .filter(|s| s.controller)
        .map(|s| {
            let users: Vec<Value> = SEEDED_USERS
                .iter()
                .map(|(k, label, id)| json!({ "key": k, "label": label, "id": id }))
                .collect();
            json!({ "csrf": s.csrf, "users": users })
        });
    let resp = if user.is_none() && dev.is_none() {
        error_response(ApiError::new(401, "UNAUTHENTICATED", "no session"), &rid)
    } else {
        json_response(
            200,
            json!({ "data": { "user": user, "dev": dev }, "request_id": rid }),
        )
    };
    secure_headers(resp)
}

#[cfg(feature = "oidc")]
async fn login_route(
    State(app): State<Arc<Shared>>,
    headers: HeaderMap,
    uri: axum::http::Uri,
) -> Response {
    let rid = new_uuid();
    let result = app.guard(&headers, false).and_then(|_| {
        let o = app.oidc.as_ref().ok_or_else(ApiError::not_found)?;
        let challenge = uri
            .query()
            .unwrap_or_default()
            .split('&')
            .find_map(|p| p.strip_prefix("client_challenge="));
        let valid = |c: &str| c.len() == 64 && c.bytes().all(|b| b.is_ascii_hexdigit());
        match challenge {
            Some(c) if app.spec.contract_version > 0 && valid(c) => {
                o.begin(Some(c.to_ascii_lowercase()))
            }
            Some(_) => Err(ApiError::new(
                400,
                "INVALID_INPUT",
                "client_challenge must be the SHA-256 of the verifier as 64 hex characters, and the app must declare mobile clients",
            )),
            None => o.begin(None),
        }
    });
    let resp = match result {
        Ok((url, state)) => {
            let mut resp = redirect(&url);
            resp.headers_mut().append(
                header::SET_COOKIE,
                cookie_header(
                    "nari_login",
                    &state,
                    "SameSite=Lax; Path=/_nari/callback; Max-Age=600",
                    app.secure_cookies,
                ),
            );
            resp
        }
        Err(e) => error_response(e, &rid),
    };
    secure_headers(resp)
}

#[cfg(feature = "oidc")]
async fn callback_route(
    State(app): State<Arc<Shared>>,
    headers: HeaderMap,
    uri: axum::http::Uri,
) -> Response {
    let rid = new_uuid();
    let result: Result<Response, ApiError> = async {
        app.guard(&headers, false)?;
        let o = app.oidc.as_ref().ok_or_else(ApiError::not_found)?;
        let params: HashMap<String, String> =
            openidconnect::url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
                .into_owned()
                .collect();
        if params.contains_key("error") {
            return Err(ApiError::new(
                401,
                "UNAUTHENTICATED",
                "the identity provider did not complete the sign-in",
            ));
        }
        let state = params.get("state").map(String::as_str).unwrap_or_default();
        let code = params.get("code").map(String::as_str).unwrap_or_default();
        let expected = cookie(&headers, "nari_login").unwrap_or_default();
        if state.is_empty() || code.is_empty() || !same(state, expected) {
            return Err(ApiError::new(
                401,
                "UNAUTHENTICATED",
                "sign-in state does not match this browser",
            ));
        }
        let (subject, label, handoff) = o.finish(state, code).await?;
        let actor = oidc_actor(&o.issuer, &subject);
        let clear_login = cookie_header(
            "nari_login",
            "",
            "SameSite=Lax; Path=/_nari/callback; Max-Age=0",
            app.secure_cookies,
        );
        if let Some(challenge) = handoff {
            let code = random_hex(32);
            let now = now_ms();
            app.db
                .execute(
                    "DELETE FROM \"_nari_handoffs\" WHERE \"expires_ms\" <= $1",
                    &[now.into()],
                )
                .await?;
            app.db
                .execute(
                    "INSERT INTO \"_nari_handoffs\" (\"code_sha256\", \"challenge\", \"actor\", \"label\", \"expires_ms\") VALUES ($1, $2, $3, $4, $5)",
                    &[
                        sha256_hex(code.as_bytes()).into(),
                        challenge.as_str().into(),
                        actor.as_str().into(),
                        label.as_str().into(),
                        (now + HANDOFF_TTL.as_millis() as i64).into(),
                    ],
                )
                .await?;
            let mut resp = redirect(&format!(
                "{}://signin?code={code}",
                mobile_scheme(app.spec.name)
            ));
            resp.headers_mut().append(header::SET_COOKIE, clear_login);
            return Ok(resp);
        }
        let (token, _) = open_session(&app, actor, label).await?;
        let mut resp = redirect(app.spec.routes.first().copied().unwrap_or("/"));
        resp.headers_mut().append(
            header::SET_COOKIE,
            session_cookie("nari_session", &token, app.secure_cookies),
        );
        resp.headers_mut().append(header::SET_COOKIE, clear_login);
        Ok(resp)
    }
    .await;
    secure_headers(result.unwrap_or_else(|e| error_response(e, &rid)))
}

#[cfg(feature = "oidc")]
const HANDOFF_TTL: Duration = Duration::from_secs(60);

pub fn mobile_scheme(app: &str) -> String {
    format!("nari-{}", app.to_ascii_lowercase().replace('_', "-"))
}

#[cfg(feature = "oidc")]
async fn open_session(
    app: &Shared,
    actor: String,
    label: String,
) -> Result<(String, String), ApiError> {
    let token = random_hex(32);
    let csrf = random_hex(32);
    {
        let mut auth = app.auth.lock().expect("auth lock");
        let now = Instant::now();
        auth.sessions.retain(|_, s| s.expires > now);
        if auth.sessions.len() >= MAX_SESSIONS {
            return Err(ApiError::new(
                503,
                "UNAVAILABLE",
                "too many active sessions; retry later",
            ));
        }
    }
    let now = now_ms();
    let expires = now + SESSION_TTL.as_millis() as i64;
    app.db
        .execute(
            "DELETE FROM \"_nari_sessions\" WHERE \"expires_ms\" <= $1",
            &[now.into()],
        )
        .await?;
    app.db
        .execute(
            "INSERT INTO \"_nari_sessions\" (\"token_sha256\", \"actor\", \"label\", \"csrf\", \"expires_ms\") VALUES ($1, $2, $3, $4, $5)",
            &[
                sha256_hex(token.as_bytes()).into(),
                actor.as_str().into(),
                label.as_str().into(),
                csrf.as_str().into(),
                expires.into(),
            ],
        )
        .await?;
    app.auth.lock().expect("auth lock").sessions.insert(
        token.clone(),
        Session {
            actor: Some((label, actor)),
            csrf: csrf.clone(),
            controller: false,
            expires: Instant::now() + SESSION_TTL,
        },
    );
    Ok((token, csrf))
}

#[cfg(feature = "oidc")]
async fn mobile_session_route(
    State(app): State<Arc<Shared>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let rid = new_uuid();
    let bytes = drain(body, 1024).await;
    let result: Result<Response, ApiError> = async {
        app.guard(&headers, true)?;
        client_contract(app.spec, &headers)?;
        let map = parse_json(bytes, &headers)?;
        let text = |k: &str| map.get(k).and_then(Value::as_str).unwrap_or_default();
        let refused = || {
            ApiError::new(
                401,
                "UNAUTHENTICATED",
                "sign-in code is invalid, used or expired",
            )
        };
        let code_hash = sha256_hex(text("code").as_bytes());
        let rows = app
            .db
            .fetch_all(
                "SELECT \"challenge\", \"actor\", \"label\" FROM \"_nari_handoffs\" WHERE \"code_sha256\" = $1 AND \"expires_ms\" > $2",
                &[code_hash.as_str().into(), now_ms().into()],
                &[
                    ("challenge", Col::Text),
                    ("actor", Col::Text),
                    ("label", Col::Text),
                ],
            )
            .await?;
        let row = rows.into_iter().next().ok_or_else(refused)?;
        let removed = app
            .db
            .execute(
                "DELETE FROM \"_nari_handoffs\" WHERE \"code_sha256\" = $1",
                &[code_hash.as_str().into()],
            )
            .await?;
        let field = |k: &str| row[k].as_str().unwrap_or_default().to_string();
        if removed != 1 || !same(&sha256_hex(text("verifier").as_bytes()), &field("challenge")) {
            return Err(refused());
        }
        let (label, actor) = (field("label"), field("actor"));
        let (token, csrf) = open_session(&app, actor.clone(), label.clone()).await?;
        let mut resp = json_response(
            200,
            json!({ "data": { "user": { "id": actor, "label": label, "csrf": csrf } }, "request_id": rid }),
        );
        resp.headers_mut().append(
            header::SET_COOKIE,
            session_cookie("nari_session", &token, app.secure_cookies),
        );
        Ok(resp)
    }
    .await;
    secure_headers(result.unwrap_or_else(|e| error_response(e, &rid)))
}

async fn logout_route(State(app): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    let rid = new_uuid();
    app.hydrate(&headers).await;
    let result: Result<Response, ApiError> = (|| {
        app.guard(&headers, true)?;
        let token = cookie(&headers, "nari_session")
            .unwrap_or_default()
            .to_string();
        let mut auth = app.auth.lock().expect("auth lock");
        let s = app
            .session(&mut auth, &headers, "nari_session")
            .filter(|s| !s.controller)
            .ok_or_else(|| ApiError::new(401, "UNAUTHENTICATED", "no session"))?;
        if !same(
            header_str(&headers, "x-nari-csrf").unwrap_or_default(),
            &s.csrf,
        ) {
            return Err(ApiError::new(
                403,
                "FORBIDDEN",
                "missing or invalid X-Nari-CSRF header",
            ));
        }
        auth.sessions.remove(&token);
        drop(auth);
        let mut resp = json_response(
            200,
            json!({ "data": { "signed_out": true }, "request_id": rid }),
        );
        resp.headers_mut().append(
            header::SET_COOKIE,
            cookie_header(
                "nari_session",
                "",
                "SameSite=Strict; Path=/; Max-Age=0",
                app.secure_cookies,
            ),
        );
        Ok(resp)
    })();
    let result = match result {
        Ok(resp) if !matches!(app.spec.identity, Identity::LocalDev) => {
            let token = cookie(&headers, "nari_session").unwrap_or_default();
            app.db
                .execute(
                    "DELETE FROM \"_nari_sessions\" WHERE \"token_sha256\" = $1",
                    &[sha256_hex(token.as_bytes()).into()],
                )
                .await
                .map(|_| resp)
                .map_err(ApiError::from)
        }
        other => other,
    };
    secure_headers(result.unwrap_or_else(|e| error_response(e, &rid)))
}

async fn health_route(State(app): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    if let Err(e) = app.guard(&headers, false) {
        return secure_headers(error_response(e, &new_uuid()));
    }
    secure_headers(json_response(
        200,
        json!({
            "status": "ready",
            "app": app.spec.name,
            "instance": app.instance,
            "pid": std::process::id(),
            "owner_sha256": app.owner_hash,
            "contract_version": app.spec.contract_version,
            "min_client_version": app.spec.min_client_version,
            "source_sha256": app.spec.source_sha256,
            "runtime": RUNTIME_INTERFACE,
        }),
    ))
}

async fn metrics_route(State(app): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    let rid = new_uuid();
    if !app.owner(&headers, false) {
        return secure_headers(error_response(
            ApiError::new(403, "FORBIDDEN", "owner token required"),
            &rid,
        ));
    }
    let mut data = app.telemetry.snapshot();
    if let Some(w) = workflow_counts(&app).await {
        data["workflows"] = w;
    }
    if !app.spec.adapters.is_empty() {
        let stats = app.egress.lock().map(|s| json!(*s)).unwrap_or_default();
        data["adapters"] = stats;
    }
    data["schema"] = json!("nari-metrics/0.1");
    data["instance"] = json!(app.instance);
    data["source_sha256"] = json!(app.spec.source_sha256);
    secure_headers(json_response(
        200,
        json!({ "data": data, "request_id": rid }),
    ))
}

fn label(v: &str) -> String {
    v.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

async fn prometheus_route(State(app): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    let Some(expected) = app.metrics_token.as_deref() else {
        return secure_headers(StatusCode::NOT_FOUND.into_response());
    };
    let given = header_str(&headers, header::AUTHORIZATION)
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or_default();
    if !same(expected, given) {
        return secure_headers(StatusCode::UNAUTHORIZED.into_response());
    }
    let mut out = app.telemetry.exposition();
    out.push_str(&format!(
        "# TYPE nari_build_info gauge\nnari_build_info{{app=\"{}\",source_sha256=\"{}\"}} 1\n",
        label(app.spec.name),
        app.spec.source_sha256
    ));
    if let Some(w) = workflow_counts(&app).await {
        out.push_str("# TYPE nari_workflow_instances gauge\n");
        for (name, states) in w["current"].as_object().into_iter().flatten() {
            for (state, n) in states.as_object().into_iter().flatten() {
                out.push_str(&format!(
                    "nari_workflow_instances{{workflow=\"{name}\",state=\"{state}\"}} {n}\n"
                ));
            }
        }
    }
    if !app.spec.adapters.is_empty() {
        out.push_str("# TYPE nari_adapter_calls_total counter\n");
        if let Ok(stats) = app.egress.lock() {
            for (adapter, outcomes) in stats.iter() {
                for (outcome, n) in outcomes {
                    out.push_str(&format!(
                        "nari_adapter_calls_total{{adapter=\"{adapter}\",outcome=\"{}\"}} {n}\n",
                        label(outcome)
                    ));
                }
            }
        }
    }
    let mut resp = out.into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; version=0.0.4; charset=utf-8"),
    );
    secure_headers(resp)
}

async fn shutdown_route(State(app): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    let rid = new_uuid();
    if !app.owner(&headers, true) {
        return secure_headers(error_response(
            ApiError::new(403, "FORBIDDEN", "owner token required"),
            &rid,
        ));
    }
    let _ = app.shutdown.send(true);
    secure_headers(json_response(
        200,
        json!({ "data": { "stopping": true }, "request_id": rid }),
    ))
}

fn page_response(content_type: &'static str, body: &'static str) -> Response {
    let mut resp = body.into_response();
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    secure_headers(resp)
}

async fn static_route(
    State(app): State<Arc<Shared>>,
    method: Method,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let rid = new_uuid();
    if let Err(e) = app.guard(&headers, false) {
        return secure_headers(error_response(e, &rid));
    }
    let path = uri.path();
    if method == Method::GET {
        if app.spec.routes.contains(&path) {
            return page_response("text/html; charset=utf-8", app.spec.index_html);
        }
        if let Some(a) = app.spec.assets.iter().find(|a| a.path == path) {
            return page_response(a.content_type, a.body);
        }
    }
    secure_headers(error_response(
        ApiError::new(404, "NOT_FOUND", "not found"),
        &rid,
    ))
}

pub enum DbTarget {
    Sqlite(PathBuf),
    Postgres(String),
}

pub struct Config {
    pub public_url: Option<String>,
    pub oidc_client_secret: Option<String>,
    pub mutations_per_minute: usize,
    pub database: DbTarget,
    pub bind: std::net::IpAddr,
    pub port: u16,
    pub owner_token: Option<String>,
    pub metrics_token: Option<String>,
    pub supervised: bool,
    pub fault: Option<String>,
}

impl Config {
    pub fn from_env(spec: &AppSpec) -> Result<Config, String> {
        let database = match std::env::var("NARI_DATABASE_URL")
            .ok()
            .filter(|u| !u.is_empty())
        {
            Some(url) if url.starts_with("postgres://") || url.starts_with("postgresql://") => {
                DbTarget::Postgres(url)
            }
            Some(_) => {
                return Err(
                    "NARI_DATABASE_URL must be a postgres:// or postgresql:// URL".to_string(),
                );
            }
            None => DbTarget::Sqlite(PathBuf::from(
                std::env::var("NARI_DATABASE").unwrap_or_else(|_| spec.database.to_string()),
            )),
        };
        let port = match std::env::var("NARI_PORT") {
            Ok(p) => p.parse().map_err(|_| format!("invalid NARI_PORT '{p}'"))?,
            Err(_) => spec.port,
        };
        let bind = match std::env::var("NARI_BIND") {
            Ok(b) => b.parse().map_err(|_| format!("invalid NARI_BIND '{b}'"))?,
            Err(_) => std::net::IpAddr::from([127, 0, 0, 1]),
        };
        let public_url = match std::env::var("NARI_PUBLIC_URL")
            .ok()
            .filter(|u| !u.is_empty())
        {
            Some(u) => {
                let u = u.trim_end_matches('/').to_string();
                if public_authority(&u).is_none() {
                    return Err(format!(
                        "invalid NARI_PUBLIC_URL '{u}': use http(s)://host[:port] without a path"
                    ));
                }
                Some(u)
            }
            None => None,
        };
        Ok(Config {
            public_url,
            oidc_client_secret: std::env::var("NARI_OIDC_CLIENT_SECRET")
                .ok()
                .filter(|v| !v.is_empty()),
            database,
            bind,
            port,
            owner_token: std::env::var("NARI_OWNER_TOKEN")
                .ok()
                .filter(|t| !t.is_empty()),
            metrics_token: match std::env::var("NARI_METRICS_TOKEN") {
                Ok(t) if t.is_empty() => None,
                Ok(t) if t.len() >= 32 && t.bytes().all(|b| b.is_ascii_graphic()) => Some(t),
                Ok(_) => {
                    return Err(
                        "NARI_METRICS_TOKEN must be at least 32 printable ASCII characters"
                            .to_string(),
                    );
                }
                Err(_) => None,
            },
            supervised: std::env::var("NARI_SUPERVISED").is_ok_and(|v| v == "1"),
            fault: std::env::var("NARI_FAULT").ok().filter(|f| !f.is_empty()),
            mutations_per_minute: match std::env::var("NARI_MUTATIONS_PER_MINUTE") {
                Ok(v) => v
                    .parse()
                    .ok()
                    .filter(|n| (1..=MAX_MUTATIONS_PER_MINUTE).contains(n))
                    .ok_or_else(|| format!("invalid NARI_MUTATIONS_PER_MINUTE '{v}'"))?,
                Err(_) => MUTATIONS_PER_MINUTE,
            },
        })
    }
}

fn public_authority(url: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = url.split_once("://")?;
    let ok = matches!(scheme, "http" | "https")
        && !rest.is_empty()
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b));
    ok.then_some((scheme, rest))
}

pub fn oidc_actor(issuer: &str, subject: &str) -> String {
    let digest =
        Sha256::digest(format!("nari-oidc-actor:{}:{issuer}{subject}", issuer.len()).as_bytes());
    let mut b = [0u8; 16];
    b.copy_from_slice(&digest[..16]);
    b[6] = (b[6] & 0x0f) | 0x80;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

#[cfg(feature = "oidc")]
fn redirect(location: &str) -> Response {
    let mut resp = StatusCode::FOUND.into_response();
    if let Ok(v) = HeaderValue::from_str(location) {
        resp.headers_mut().insert(header::LOCATION, v);
    }
    resp
}

#[cfg(feature = "oidc")]
mod oidc {
    use super::*;
    use openidconnect::core::{CoreAuthenticationFlow, CoreClient, CoreProviderMetadata};
    use openidconnect::{
        AuthorizationCode, ClientId, ClientSecret, CsrfToken, EndpointMaybeSet, EndpointNotSet,
        EndpointSet, IssuerUrl, Nonce, PkceCodeChallenge, PkceCodeVerifier, RedirectUrl, Scope,
        TokenResponse,
    };

    type Client = CoreClient<
        EndpointSet,
        EndpointNotSet,
        EndpointNotSet,
        EndpointNotSet,
        EndpointMaybeSet,
        EndpointMaybeSet,
    >;

    const MAX_PENDING: usize = 10_000;
    const LOGIN_TTL: Duration = Duration::from_secs(600);

    struct Pending {
        verifier: String,
        nonce: String,
        handoff: Option<String>,
        expires: Instant,
    }

    pub struct Oidc {
        pub issuer: String,
        client_id: String,
        secret: Option<String>,
        redirect: String,
        client: Mutex<Client>,
        http: openidconnect::reqwest::Client,
        pending: Mutex<HashMap<String, Pending>>,
    }

    async fn discover(
        http: &openidconnect::reqwest::Client,
        issuer: &str,
        client_id: &str,
        secret: Option<&str>,
        redirect: &str,
    ) -> Result<Client, String> {
        let url = IssuerUrl::new(issuer.to_string()).map_err(|e| e.to_string())?;
        let meta = CoreProviderMetadata::discover_async(url, http)
            .await
            .map_err(|e| format!("OIDC discovery for {issuer} failed: {e}"))?;
        let redirect = RedirectUrl::new(redirect.to_string()).map_err(|e| e.to_string())?;
        Ok(CoreClient::from_provider_metadata(
            meta,
            ClientId::new(client_id.to_string()),
            secret.map(|s| ClientSecret::new(s.to_string())),
        )
        .set_redirect_uri(redirect))
    }

    fn rejected() -> ApiError {
        ApiError::new(401, "UNAUTHENTICATED", "sign-in failed; try again")
    }

    impl Oidc {
        pub async fn start(
            issuer: &str,
            client_id: &str,
            secret: Option<String>,
            public_url: &str,
        ) -> Result<Oidc, String> {
            let http = openidconnect::reqwest::ClientBuilder::new()
                .redirect(openidconnect::reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(10))
                .build()
                .map_err(|e| e.to_string())?;
            let redirect = format!("{public_url}/_nari/callback");
            let client = discover(&http, issuer, client_id, secret.as_deref(), &redirect).await?;
            Ok(Oidc {
                issuer: issuer.to_string(),
                client_id: client_id.to_string(),
                secret,
                redirect,
                client: Mutex::new(client),
                http,
                pending: Mutex::new(HashMap::new()),
            })
        }

        pub fn begin(&self, handoff: Option<String>) -> Result<(String, String), ApiError> {
            let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
            let client = self.client.lock().expect("oidc lock").clone();
            let (url, state, nonce) = client
                .authorize_url(
                    CoreAuthenticationFlow::AuthorizationCode,
                    CsrfToken::new_random,
                    Nonce::new_random,
                )
                .add_scope(Scope::new("email".to_string()))
                .set_pkce_challenge(challenge)
                .url();
            let mut pending = self.pending.lock().expect("pending lock");
            let now = Instant::now();
            pending.retain(|_, p| p.expires > now);
            if pending.len() >= MAX_PENDING {
                return Err(ApiError::new(
                    503,
                    "UNAVAILABLE",
                    "too many sign-ins in progress; retry shortly",
                ));
            }
            pending.insert(
                state.secret().clone(),
                Pending {
                    verifier: verifier.secret().clone(),
                    nonce: nonce.secret().clone(),
                    handoff,
                    expires: now + LOGIN_TTL,
                },
            );
            Ok((url.to_string(), state.secret().clone()))
        }

        pub async fn finish(
            &self,
            state: &str,
            code: &str,
        ) -> Result<(String, String, Option<String>), ApiError> {
            let p = self
                .pending
                .lock()
                .expect("pending lock")
                .remove(state)
                .filter(|p| p.expires > Instant::now())
                .ok_or_else(|| {
                    ApiError::new(401, "UNAUTHENTICATED", "sign-in expired or already used")
                })?;
            let client = self.client.lock().expect("oidc lock").clone();
            let token = client
                .exchange_code(AuthorizationCode::new(code.to_string()))
                .map_err(|e| {
                    log(&format!("OIDC token endpoint missing: {e}"));
                    rejected()
                })?
                .set_pkce_verifier(PkceCodeVerifier::new(p.verifier))
                .request_async(&self.http)
                .await
                .map_err(|e| {
                    log(&format!("OIDC code exchange failed: {e}"));
                    rejected()
                })?;
            let id_token = token.id_token().ok_or_else(|| {
                log("OIDC token response has no id_token");
                rejected()
            })?;
            let nonce = Nonce::new(p.nonce);
            let claims = match id_token.claims(&client.id_token_verifier(), &nonce) {
                Ok(c) => c.clone(),
                Err(first) => {
                    let fresh = discover(
                        &self.http,
                        &self.issuer,
                        &self.client_id,
                        self.secret.as_deref(),
                        &self.redirect,
                    )
                    .await
                    .map_err(|e| {
                        log(&e);
                        rejected()
                    })?;
                    let claims = id_token
                        .claims(&fresh.id_token_verifier(), &nonce)
                        .map_err(|e| {
                            log(&format!(
                                "OIDC ID token rejected: {first}; after refresh: {e}"
                            ));
                            rejected()
                        })?
                        .clone();
                    *self.client.lock().expect("oidc lock") = fresh;
                    claims
                }
            };
            let subject = claims.subject().as_str().to_string();
            let label = claims
                .email()
                .map(|e| e.as_str().to_string())
                .unwrap_or_else(|| subject.clone());
            Ok((subject, label, p.handoff))
        }
    }
}

fn parse_fault(f: &str) -> Result<Option<(FaultPoint, String)>, String> {
    let (point, action) = f.split_once(':').unwrap_or((f, ""));
    let p = match point {
        "crash_before_commit" => FaultPoint::BeforeCommit,
        "crash_after_commit" => FaultPoint::AfterCommit,
        "crash_on_request" => FaultPoint::OnRequest,
        "crash_on_start" | "crash_while_file" | "hang_on_start" => return Ok(None),
        _ => return Err(format!("unknown NARI_FAULT '{f}'")),
    };
    Ok(Some((p, action.to_string())))
}

fn check_db_path(path: &std::path::Path) -> Result<(), String> {
    let checked = if path.is_absolute() { 1 } else { usize::MAX };
    for ancestor in path.ancestors().skip(1).take(checked) {
        if ancestor.as_os_str().is_empty() {
            break;
        }
        if std::fs::symlink_metadata(ancestor).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(format!(
                "database path component {} is a symlink",
                ancestor.display()
            ));
        }
    }
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(format!("database {} is a symlink", path.display()));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct EntityShape {
    pub name: String,
    pub owner: String,
    pub fields: Vec<FieldShape>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FieldShape {
    pub name: String,
    #[serde(rename = "type")]
    pub ty: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MigrationStep {
    pub summary: String,
    pub sql: Vec<String>,
}

pub fn quote(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

pub fn table(entity: &str) -> String {
    quote(&format!("entity_{entity}"))
}

fn int_type(d: Dialect) -> &'static str {
    match d {
        Dialect::Sqlite => "INTEGER",
        Dialect::Postgres => "BIGINT",
    }
}

fn strict(d: Dialect) -> &'static str {
    match d {
        Dialect::Sqlite => " STRICT",
        Dialect::Postgres => "",
    }
}

fn column_def(f: &FieldShape, d: Dialect) -> String {
    let name = quote(&f.name);
    match f.ty["name"].as_str() {
        Some("Bool") => format!("{name} {} NOT NULL CHECK ({name} IN (0, 1))", int_type(d)),
        Some("Int") => format!("{name} {} NOT NULL", int_type(d)),
        _ => format!("{name} TEXT NOT NULL"),
    }
}

fn sql_literal(v: &Value) -> String {
    match v {
        Value::String(s) => format!("'{}'", s.replace('\'', "''")),
        Value::Bool(b) => i32::from(*b).to_string(),
        other => other.to_string(),
    }
}

pub fn entity_ddl(e: &EntityShape, d: Dialect) -> Vec<String> {
    let id = match d {
        Dialect::Sqlite => "\"id\" TEXT PRIMARY KEY NOT NULL",
        Dialect::Postgres => "\"id\" TEXT COLLATE \"C\" PRIMARY KEY NOT NULL",
    };
    let mut cols = vec![
        id.to_string(),
        format!(
            "\"revision\" {} NOT NULL CHECK (\"revision\" >= 1)",
            int_type(d)
        ),
    ];
    cols.extend(e.fields.iter().map(|f| column_def(f, d)));
    vec![
        format!(
            "CREATE TABLE {} ({}){}",
            table(&e.name),
            cols.join(", "),
            strict(d)
        ),
        format!(
            "CREATE INDEX {} ON {} ({}, \"id\")",
            quote(&format!("entity_{}_owner", e.name)),
            table(&e.name),
            quote(&e.owner)
        ),
    ]
}

fn add_column(e: &EntityShape, f: &FieldShape, d: Dialect) -> Option<String> {
    f.default.as_ref().map(|v| {
        format!(
            "ALTER TABLE {} ADD COLUMN {} DEFAULT {}",
            table(&e.name),
            column_def(f, d),
            sql_literal(v)
        )
    })
}

fn type_label(t: &Value) -> String {
    let name = t["name"].as_str().unwrap_or("?");
    match (t["min_length"].as_i64(), t["max_length"].as_i64()) {
        (Some(min), Some(max)) => format!("{name} {min}..{max}"),
        _ => name.to_string(),
    }
}

fn widens(old: &Value, new: &Value) -> bool {
    let bounds = |t: &Value| {
        (t["name"] == "Text").then(|| (t["min_length"].as_i64(), t["max_length"].as_i64()))
    };
    match (bounds(old), bounds(new)) {
        (Some((Some(omin), Some(omax))), Some((Some(nmin), Some(nmax)))) => {
            nmin <= omin && nmax >= omax
        }
        _ => false,
    }
}

pub fn migration_plan(
    old: &[EntityShape],
    new: &[EntityShape],
    d: Dialect,
) -> Result<Vec<MigrationStep>, Vec<String>> {
    let mut steps = Vec::new();
    let mut blocked = Vec::new();
    for o in old.iter().filter(|o| !new.iter().any(|n| n.name == o.name)) {
        blocked.push(format!(
            "entity {} was removed, which would drop its stored rows",
            o.name
        ));
    }
    for n in new {
        let Some(o) = old.iter().find(|o| o.name == n.name) else {
            steps.push(MigrationStep {
                summary: format!("create entity {}", n.name),
                sql: entity_ddl(n, d),
            });
            continue;
        };
        if o.owner != n.owner {
            blocked.push(format!(
                "owner field of {} changed from {} to {}, which would change who owns stored rows",
                n.name, o.owner, n.owner
            ));
        }
        for of in o
            .fields
            .iter()
            .filter(|f| !n.fields.iter().any(|g| g.name == f.name))
        {
            blocked.push(format!(
                "field {}.{} was removed, which would drop its stored values",
                n.name, of.name
            ));
        }
        for nf in &n.fields {
            let path = format!("{}.{}", n.name, nf.name);
            match (o.fields.iter().find(|f| f.name == nf.name), add_column(n, nf, d)) {
                (None, Some(sql)) => steps.push(MigrationStep {
                    summary: format!("add field {path}"),
                    sql: vec![sql],
                }),
                (None, None) => blocked.push(format!(
                    "field {path} was added without a default, so existing rows have no value for it"
                )),
                (Some(of), _) if of.ty == nf.ty => {}
                (Some(of), _) if widens(&of.ty, &nf.ty) => steps.push(MigrationStep {
                    summary: format!(
                        "widen {path} from {} to {}",
                        type_label(&of.ty),
                        type_label(&nf.ty)
                    ),
                    sql: Vec::new(),
                }),
                (Some(of), _) => blocked.push(format!(
                    "type of {path} changed from {} to {}, which stored values may not satisfy",
                    type_label(&of.ty),
                    type_label(&nf.ty)
                )),
            }
        }
    }
    if blocked.is_empty() {
        Ok(steps)
    } else {
        Err(blocked)
    }
}

pub enum OpenError {
    Config(String),
    MigrationRequired(String),
    Db(sqlx::Error),
}

impl From<sqlx::Error> for OpenError {
    fn from(e: sqlx::Error) -> Self {
        OpenError::Db(e)
    }
}

async fn connect(target: &DbTarget) -> Result<(Pool, bool), OpenError> {
    match target {
        DbTarget::Postgres(url) => {
            let pool = PgPoolOptions::new()
                .max_connections(8)
                .acquire_timeout(Duration::from_secs(5))
                .connect(url)
                .await?;
            Ok((Pool::Postgres(pool), true))
        }
        DbTarget::Sqlite(path) => {
            check_db_path(path).map_err(OpenError::Config)?;
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent).map_err(|e| {
                    OpenError::Config(format!("cannot create {}: {e}", parent.display()))
                })?;
                check_db_path(path).map_err(OpenError::Config)?;
            }
            let existed = path.exists();
            private_database(path);
            let opts = SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true)
                .journal_mode(SqliteJournalMode::Wal)
                .busy_timeout(Duration::from_secs(5))
                .foreign_keys(true);
            let pool = SqlitePoolOptions::new()
                .max_connections(8)
                .connect_with(opts)
                .await?;
            private_database(path);
            Ok((Pool::Sqlite(pool), existed))
        }
    }
}

pub fn private_database(path: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let _ = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path);
        for suffix in ["", "-wal", "-shm"] {
            let mut file = path.as_os_str().to_os_string();
            file.push(suffix);
            let _ = std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600));
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

fn workflows_ddl(d: Dialect) -> [String; 2] {
    let int = int_type(d);
    [
        format!(
            "CREATE TABLE IF NOT EXISTS \"_nari_workflows\" (\"id\" TEXT PRIMARY KEY NOT NULL, \"workflow\" TEXT NOT NULL, \"version\" TEXT NOT NULL, \"actor\" TEXT NOT NULL, \"event\" TEXT NOT NULL, \"step\" {int} NOT NULL, \"state\" TEXT NOT NULL, \"attempts\" {int} NOT NULL, \"due_ms\" {int} NOT NULL, \"lease_ms\" {int} NOT NULL, \"error\" TEXT NOT NULL, \"created_ms\" {int} NOT NULL, \"updated_ms\" {int} NOT NULL){}",
            strict(d)
        ),
        "CREATE INDEX IF NOT EXISTS \"_nari_workflows_due\" ON \"_nari_workflows\" (\"state\", \"due_ms\")".into(),
    ]
}

fn handoffs_ddl(d: Dialect) -> String {
    format!(
        "CREATE TABLE IF NOT EXISTS \"_nari_handoffs\" (\"code_sha256\" TEXT PRIMARY KEY NOT NULL, \"challenge\" TEXT NOT NULL, \"actor\" TEXT NOT NULL, \"label\" TEXT NOT NULL, \"expires_ms\" {} NOT NULL){}",
        int_type(d),
        strict(d)
    )
}

fn sessions_ddl(d: Dialect) -> String {
    format!(
        "CREATE TABLE IF NOT EXISTS \"_nari_sessions\" (\"token_sha256\" TEXT PRIMARY KEY NOT NULL, \"actor\" TEXT NOT NULL, \"label\" TEXT NOT NULL, \"csrf\" TEXT NOT NULL, \"expires_ms\" {} NOT NULL){}",
        int_type(d),
        strict(d)
    )
}

const STARTUP_LOCK: i64 = 0x6e61_7269_5f6d_6967;

pub async fn open_database(spec: &AppSpec, target: &DbTarget) -> Result<Pool, OpenError> {
    let shapes: Vec<EntityShape> = serde_json::from_str(spec.schema_shape)
        .map_err(|e| OpenError::Config(format!("compiled schema shape is invalid: {e}")))?;
    let (pool, existed) = connect(target).await?;
    let d = pool.dialect();
    let tables_sql = match d {
        Dialect::Sqlite => "SELECT count(*) FROM sqlite_master WHERE type = 'table'",
        Dialect::Postgres => {
            "SELECT count(*) FROM information_schema.tables WHERE table_schema = current_schema()"
        }
    };
    let mut tx = pool.begin().await?;
    if d == Dialect::Postgres {
        tx.execute("SELECT pg_advisory_xact_lock($1)", &[STARTUP_LOCK.into()])
            .await?;
    }
    let has_meta = tx
        .int(
            &format!(
                "{tables_sql} AND {} = '_nari_meta'",
                match d {
                    Dialect::Sqlite => "name",
                    Dialect::Postgres => "table_name",
                }
            ),
            &[],
        )
        .await?
        > 0;
    if !has_meta {
        if existed && tx.int(tables_sql, &[]).await? > 0 {
            return Err(OpenError::MigrationRequired(
                "database contains tables but no Imanari schema fingerprint".into(),
            ));
        }
        let int = int_type(d);
        let strict = strict(d);
        tx.execute(&format!("CREATE TABLE \"_nari_meta\" (\"key\" TEXT PRIMARY KEY NOT NULL, \"value\" TEXT NOT NULL){strict}"), &[])
            .await?;
        tx.execute(&sessions_ddl(d), &[]).await?;
        tx.execute(&handoffs_ddl(d), &[]).await?;
        for stmt in workflows_ddl(d) {
            tx.execute(&stmt, &[]).await?;
        }
        tx.execute(&format!("CREATE TABLE \"_nari_receipts\" (\"actor\" TEXT NOT NULL, \"action\" TEXT NOT NULL, \"key\" TEXT NOT NULL, \"input_sha256\" TEXT NOT NULL, \"response\" TEXT NOT NULL, \"created_ms\" {int} NOT NULL, PRIMARY KEY (\"actor\", \"action\", \"key\")){strict}"), &[])
            .await?;
        for stmt in shapes.iter().flat_map(|e| entity_ddl(e, d)) {
            tx.execute(&stmt, &[]).await?;
        }
        tx.execute(
            "INSERT INTO \"_nari_meta\" (\"key\", \"value\") VALUES ('schema_fingerprint', $1), ('app', $2), ('schema_shape', $3)",
            &[
                spec.schema_fingerprint.into(),
                spec.name.into(),
                spec.schema_shape.into(),
            ],
        )
        .await?;
        tx.commit().await?;
        return Ok(pool);
    }
    tx.execute(&sessions_ddl(d), &[]).await?;
    tx.execute(&handoffs_ddl(d), &[]).await?;
    for stmt in workflows_ddl(d) {
        tx.execute(&stmt, &[]).await?;
    }
    let meta_sql = "SELECT \"value\" FROM \"_nari_meta\" WHERE \"key\" = $1";
    let Some(stored) = tx.text(meta_sql, &["schema_fingerprint".into()]).await? else {
        return Err(OpenError::MigrationRequired(
            "schema fingerprint missing".into(),
        ));
    };
    let stored_shape = tx.text(meta_sql, &["schema_shape".into()]).await?;
    if stored == spec.schema_fingerprint {
        if stored_shape.is_none() {
            tx.execute(
                "INSERT INTO \"_nari_meta\" (\"key\", \"value\") VALUES ('schema_shape', $1)",
                &[spec.schema_shape.into()],
            )
            .await?;
        }
        tx.commit().await?;
        return Ok(pool);
    }
    let Some(old) = stored_shape else {
        return Err(OpenError::MigrationRequired(format!(
            "stored schema fingerprint {stored} differs from compiled schema {}, and the database predates recorded schema shapes; start the app once with the schema it was created with so the shape is recorded, then apply the change",
            spec.schema_fingerprint
        )));
    };
    let old: Vec<EntityShape> = serde_json::from_str(&old).map_err(|e| {
        OpenError::MigrationRequired(format!("stored schema shape is unreadable: {e}"))
    })?;
    let steps = match migration_plan(&old, &shapes, d) {
        Ok(steps) => steps,
        Err(_) if migration_plan(&shapes, &old, d).is_ok() => {
            tx.commit().await?;
            log(&format!(
                "running against newer schema {stored}: it only adds to what this build uses, so it is left unchanged"
            ));
            return Ok(pool);
        }
        Err(blocked) => return Err(OpenError::MigrationRequired(blocked.join("; "))),
    };
    let claimed = tx
        .execute(
            "UPDATE \"_nari_meta\" SET \"value\" = $1 WHERE \"key\" = 'schema_fingerprint' AND \"value\" = $2",
            &[spec.schema_fingerprint.into(), stored.as_str().into()],
        )
        .await?;
    if claimed != 1 {
        return Err(OpenError::MigrationRequired(
            "schema fingerprint changed while migrating".into(),
        ));
    }
    for sql in steps.iter().flat_map(|s| &s.sql) {
        tx.execute(sql, &[]).await?;
    }
    tx.execute(
        "UPDATE \"_nari_meta\" SET \"value\" = $1 WHERE \"key\" = 'schema_shape'",
        &[spec.schema_shape.into()],
    )
    .await?;
    let history_id = match d {
        Dialect::Sqlite => "\"id\" INTEGER PRIMARY KEY AUTOINCREMENT",
        Dialect::Postgres => "\"id\" BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY",
    };
    tx.execute(&format!("CREATE TABLE IF NOT EXISTS \"_nari_schema_history\" ({history_id}, \"from_fingerprint\" TEXT NOT NULL, \"to_fingerprint\" TEXT NOT NULL, \"steps\" TEXT NOT NULL, \"applied_ms\" {} NOT NULL){}", int_type(d), strict(d)), &[])
        .await?;
    let summaries: Vec<&str> = steps.iter().map(|s| s.summary.as_str()).collect();
    tx.execute(
        "INSERT INTO \"_nari_schema_history\" (\"from_fingerprint\", \"to_fingerprint\", \"steps\", \"applied_ms\") VALUES ($1, $2, $3, $4)",
        &[
            stored.as_str().into(),
            spec.schema_fingerprint.into(),
            json!(summaries).to_string().into(),
            now_ms().into(),
        ],
    )
    .await?;
    tx.commit().await?;
    if summaries.is_empty() {
        log("schema fingerprint updated; no table changes were needed");
    } else {
        log(&format!("schema migrated: {}", summaries.join(", ")));
    }
    Ok(pool)
}

pub fn run(spec: &'static AppSpec) -> ExitCode {
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            log(&format!("cannot start async runtime: {e}"));
            return ExitCode::FAILURE;
        }
    };
    rt.block_on(serve(spec))
}

async fn serve(spec: &'static AppSpec) -> ExitCode {
    let cfg = match Config::from_env(spec) {
        Ok(c) => c,
        Err(e) => {
            log(&e);
            return ExitCode::from(EXIT_CONFIG);
        }
    };
    if let Ok(name) = std::env::var("NARI_REMEDY") {
        return remedy(spec, &name).await;
    }
    let fault = match cfg.fault.as_deref().map(parse_fault).transpose() {
        Ok(f) => f.flatten(),
        Err(e) => {
            log(&e);
            return ExitCode::from(EXIT_CONFIG);
        }
    };
    let blocked = cfg
        .fault
        .as_deref()
        .and_then(|f| f.strip_prefix("crash_while_file:"))
        .is_some_and(|path| std::path::Path::new(path).exists());
    if cfg.fault.as_deref() == Some("hang_on_start") {
        log("fault injection hang_on_start");
        std::future::pending::<()>().await;
    }
    if blocked || cfg.fault.as_deref() == Some("crash_on_start") {
        log("fault injection crash_on_start");
        std::process::abort();
    }
    let endpoints = match endpoints(spec) {
        Ok(e) => e,
        Err(m) => {
            log(&m);
            return ExitCode::from(EXIT_CONFIG);
        }
    };
    #[cfg(feature = "adapters")]
    let http = match reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            log(&format!("cannot start the adapter HTTP client: {e}"));
            return ExitCode::from(EXIT_CONFIG);
        }
    };
    let db = match open_database(spec, &cfg.database).await {
        Ok(db) => db,
        Err(OpenError::MigrationRequired(m)) => {
            log(&format!("MIGRATION_REQUIRED: {m}"));
            println!(
                "NARI_STOP {}",
                json!({ "reason": "MIGRATION_REQUIRED", "message": m })
            );
            return ExitCode::from(EXIT_MIGRATION_REQUIRED);
        }
        Err(OpenError::Config(m)) => {
            log(&m);
            return ExitCode::from(EXIT_CONFIG);
        }
        Err(OpenError::Db(e)) => {
            log(&format!("cannot open database: {e}"));
            return ExitCode::FAILURE;
        }
    };
    let listener = match tokio::net::TcpListener::bind((cfg.bind, cfg.port)).await {
        Ok(l) => l,
        Err(e) => {
            log(&format!("cannot bind {}:{}: {e}", cfg.bind, cfg.port));
            return ExitCode::FAILURE;
        }
    };
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(cfg.port);
    let dev = matches!(spec.identity, Identity::LocalDev);
    let mut hosts = vec![format!("127.0.0.1:{port}"), format!("localhost:{port}")];
    let mut origins = vec![
        format!("http://127.0.0.1:{port}"),
        format!("http://localhost:{port}"),
    ];
    if let Some((_, authority)) = cfg.public_url.as_deref().and_then(public_authority) {
        hosts.push(authority.to_string());
        origins.extend(cfg.public_url.clone());
    }
    let secure_cookies = cfg
        .public_url
        .as_deref()
        .is_some_and(|u| u.starts_with("https://"));
    #[cfg(feature = "oidc")]
    let oidc = match spec.identity {
        Identity::Oidc { issuer, client_id } => {
            let Some(public) = cfg.public_url.as_deref() else {
                log(
                    "identity mode oidc needs NARI_PUBLIC_URL, the URL browsers use to reach this app",
                );
                return ExitCode::from(EXIT_CONFIG);
            };
            match oidc::Oidc::start(issuer, client_id, cfg.oidc_client_secret.clone(), public).await
            {
                Ok(o) => Some(o),
                Err(e) => {
                    log(&e);
                    return ExitCode::FAILURE;
                }
            }
        }
        Identity::LocalDev => None,
    };
    #[cfg(not(feature = "oidc"))]
    if !dev {
        log("identity mode oidc needs a runtime built with the oidc feature");
        return ExitCode::from(EXIT_CONFIG);
    }
    let mut auth = Auth {
        sessions: HashMap::new(),
        user_tokens: Vec::new(),
        bootstrap: dev.then(|| (random_hex(32), Instant::now() + BOOTSTRAP_TTL)),
    };
    for (_, label, id) in SEEDED_USERS.iter().filter(|_| dev) {
        let token = random_hex(32);
        auth.sessions.insert(
            token.clone(),
            Session {
                actor: Some((label.to_string(), id.to_string())),
                csrf: random_hex(32),
                controller: false,
                expires: Instant::now() + SESSION_TTL,
            },
        );
        auth.user_tokens.push(token);
    }
    let bootstrap = auth
        .bootstrap
        .as_ref()
        .map(|(t, _)| t.clone())
        .unwrap_or_default();
    let (tx, mut rx) = watch::channel(false);
    let (telemetry, events) = Telemetry::start(TELEMETRY_CAPACITY);
    tokio::spawn(drain_telemetry(events, telemetry.stats.clone()));
    let shared = Arc::new(Shared {
        spec,
        db,
        auth: Mutex::new(auth),
        rate: Mutex::new(HashMap::new()),
        permits: Arc::new(Semaphore::new(MAX_CONCURRENT)),
        writer: Arc::new(AsyncMutex::new(())),
        hosts,
        origins,
        instance: new_uuid(),
        owner_hash: cfg.owner_token.as_deref().map(|t| sha256_hex(t.as_bytes())),
        owner_token: cfg.owner_token.clone(),
        metrics_token: cfg.metrics_token.clone(),
        fault,
        mutations_per_minute: cfg.mutations_per_minute,
        shutdown: tx,
        telemetry,
        secure_cookies,
        endpoints,
        egress_off: egress_off(),
        egress: Mutex::new(BTreeMap::new()),
        #[cfg(feature = "adapters")]
        http,
        #[cfg(feature = "oidc")]
        oidc,
    });
    let mut router = Router::new()
        .route("/api/actions/{name}", post(action_route))
        .route("/_nari/logout", post(logout_route))
        .route("/_nari/session", get(session_route))
        .route("/_nari/health", get(health_route))
        .route("/_nari/metrics", get(metrics_route))
        .route("/_nari/metrics/prometheus", get(prometheus_route))
        .route("/_nari/control/shutdown", post(shutdown_route))
        .fallback(static_route);
    if dev {
        router = router
            .route("/_nari/bootstrap", post(bootstrap_route))
            .route("/_nari/dev/select", post(select_route));
    }
    #[cfg(feature = "oidc")]
    if !dev {
        router = router
            .route("/_nari/login", get(login_route))
            .route("/_nari/callback", get(callback_route))
            .route("/_nari/mobile/session", post(mobile_session_route));
    }
    let router = router.with_state(shared.clone());
    tokio::spawn(run_workflows(shared.clone()));
    if cfg.supervised {
        let stop = shared.shutdown.clone();
        tokio::spawn(async move {
            use tokio::io::AsyncReadExt;
            let mut stdin = tokio::io::stdin();
            let mut buf = [0u8; 64];
            while let Ok(n) = stdin.read(&mut buf).await {
                if n == 0 {
                    break;
                }
            }
            log("supervisor pipe closed; shutting down");
            let _ = stop.send(true);
        });
    }
    let stop = shared.shutdown.clone();
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        let _ = stop.send(true);
    });
    #[cfg(unix)]
    {
        let stop = shared.shutdown.clone();
        tokio::spawn(async move {
            if let Ok(mut s) =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            {
                s.recv().await;
                let _ = stop.send(true);
            }
        });
    }
    if dev {
        println!("NARI_BOOTSTRAP http://127.0.0.1:{port}/#bootstrap={bootstrap}");
    }
    println!(
        "NARI_READY {}",
        json!({ "port": port, "instance": shared.instance, "pid": std::process::id(), "source_sha256": spec.source_sha256 })
    );
    let _ = std::io::stdout().flush();
    let served = axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            let _ = rx.wait_for(|v| *v).await;
        })
        .await;
    shared.db.close().await;
    match served {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            log(&format!("server error: {e}"));
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oidc_actors_are_stable_canonical_uuids_per_issuer() {
        let a = oidc_actor("https://a.example", "alice");
        assert!(is_canonical_uuid(&a), "{a}");
        assert_eq!(&a[14..15], "8");
        assert!("89ab".contains(&a[19..20]));
        assert_eq!(a, oidc_actor("https://a.example", "alice"));
        assert_ne!(a, oidc_actor("https://b.example", "alice"));
        assert_ne!(
            oidc_actor("https://a.example", "x\0y"),
            oidc_actor("https://a.example\0x", "y")
        );
        assert_eq!(
            public_authority("https://tasks.example.test:8443"),
            Some(("https", "tasks.example.test:8443"))
        );
        assert_eq!(public_authority("https://tasks.example.test/app"), None);
        assert_eq!(public_authority("ftp://x"), None);
    }

    #[tokio::test]
    async fn telemetry_drops_when_full_and_aggregates_batches() {
        let (t, rx) = Telemetry::start(2);
        t.record("a", 200, Duration::from_micros(50));
        t.record("a", 500, Duration::from_micros(3_000));
        t.record("a", 200, Duration::from_micros(10));
        let snap = t.snapshot();
        assert_eq!(snap["dropped_events"], 1);
        assert_eq!(snap["queued"], 2);
        let stats = t.stats.clone();
        drop(t);
        drain_telemetry(rx, stats.clone()).await;
        let a = stats.lock().unwrap()["a"].to_json();
        assert_eq!(a["requests"], 2);
        assert_eq!(a["by_status"], json!({ "200": 1, "500": 1 }));
        assert_eq!(a["latency_us"]["p50_le"], 100);
        assert_eq!(a["latency_us"]["p95_le"], 5_000);
        assert_eq!(a["latency_us"]["max"], 3_000);
    }
}

use crate::diag::Span;
use crate::syntax::{BinaryOp, UnaryOp};
use serde::Serialize;
use serde_json::{Value as Json, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

pub const IR_SCHEMA: &str = "nari-ir/0.1";
pub const LANGUAGE_VERSION: &str = "0.1";
pub const COMPILER_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct App {
    pub id: String,
    pub name: String,
    pub targets: Vec<String>,
    pub identity: Identity,
    pub entities: Vec<Entity>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub extensions: Vec<Extension>,
    pub actions: Vec<Action>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub adapters: Vec<Adapter>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub workflows: Vec<Workflow>,
    pub screens: Vec<Screen>,
    pub runtime: Runtime,
    pub recovery: Recovery,
    pub repair: Repair,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub canary: Option<Canary>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub remedies: Vec<Remedy>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mobile: Option<Mobile>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Identity {
    pub id: String,
    pub name: String,
    pub mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "name")]
pub enum Type {
    Text {
        min_length: u32,
        max_length: u32,
    },
    Bool,
    #[serde(rename = "UUID")]
    Uuid,
    Int,
}

impl Type {
    pub fn base(&self) -> &'static str {
        match self {
            Type::Text { .. } => "Text",
            Type::Bool => "Bool",
            Type::Uuid => "UUID",
            Type::Int => "Int",
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Type::Text {
                min_length,
                max_length,
            } => format!("Text[{min_length}..{max_length}]"),
            other => other.base().into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub enum Literal {
    Text(String),
    Bool(bool),
    #[serde(rename = "UUID")]
    Uuid(String),
    Int(i64),
}

impl Literal {
    pub fn to_json(&self) -> Json {
        match self {
            Literal::Text(s) | Literal::Uuid(s) => Json::String(s.clone()),
            Literal::Bool(b) => Json::Bool(*b),
            Literal::Int(n) => Json::from(*n),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Field {
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub ty: Type,
    pub default: Option<Literal>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Entity {
    pub id: String,
    pub name: String,
    pub owner_field: String,
    pub implicit_fields: Vec<Field>,
    pub fields: Vec<Field>,
}

impl Entity {
    pub fn field(&self, name: &str) -> Option<&Field> {
        self.fields.iter().find(|f| f.name == name)
    }

    pub fn any_field(&self, name: &str) -> Option<&Field> {
        self.implicit_fields
            .iter()
            .chain(&self.fields)
            .find(|f| f.name == name)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionKind {
    Insert,
    List,
    Update,
}

impl ActionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ActionKind::Insert => "insert",
            ActionKind::List => "list",
            ActionKind::Update => "update",
        }
    }

    pub fn mutates(self) -> bool {
        self != ActionKind::List
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Param {
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub ty: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Extension {
    pub id: String,
    pub name: String,
    pub isolation: String,
    pub inputs: Vec<Param>,
    pub returns: String,
    pub source: String,
    pub sha256: String,
}

impl Extension {
    pub fn native(&self) -> bool {
        self.isolation == "native"
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Workflow {
    pub id: String,
    pub name: String,
    pub on: String,
    pub steps: Vec<Step>,
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep_finished_days: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Step {
    pub id: String,
    pub name: String,
    #[serde(flatten)]
    pub kind: StepKind,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StepKind {
    Wait {
        seconds: i64,
    },
    Run {
        action: String,
        arguments: Vec<StepArgument>,
    },
    Send {
        adapter: String,
        operation: String,
        arguments: Vec<StepArgument>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Adapter {
    pub id: String,
    pub name: String,
    pub base_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
    pub timeout_ms: u64,
    pub operations: Vec<Operation>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Operation {
    pub id: String,
    pub name: String,
    pub method: String,
    pub path: String,
    pub inputs: Vec<Param>,
}

impl Adapter {
    pub fn operation(&self, name: &str) -> Option<&Operation> {
        self.operations.iter().find(|o| o.name == name)
    }

    pub fn url_env(&self) -> String {
        format!("NARI_ADAPTER_{}_URL", self.name.to_uppercase())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct StepArgument {
    pub input: String,
    pub expr: Expr,
}

impl StepKind {
    pub fn arguments(&self) -> &[StepArgument] {
        match self {
            StepKind::Run { arguments, .. } | StepKind::Send { arguments, .. } => arguments,
            StepKind::Wait { .. } => &[],
        }
    }
}

impl Workflow {
    pub fn runs(&self) -> impl Iterator<Item = (&Step, &str, &[StepArgument])> {
        self.steps.iter().filter_map(|s| match &s.kind {
            StepKind::Run { action, arguments } => Some((s, action.as_str(), arguments.as_slice())),
            _ => None,
        })
    }

    pub fn sends(&self) -> impl Iterator<Item = (&Step, &str, &str)> {
        self.steps.iter().filter_map(|s| match &s.kind {
            StepKind::Send {
                adapter, operation, ..
            } => Some((s, adapter.as_str(), operation.as_str())),
            _ => None,
        })
    }

    pub fn calls(&self) -> BTreeSet<String> {
        self.steps
            .iter()
            .flat_map(|s| s.kind.arguments())
            .flat_map(|a| a.expr.calls())
            .collect()
    }

    pub fn versioned(mut self) -> Self {
        self.version = String::new();
        self.version = sha256_hex(canonical_compact(&to_json(&self)).as_bytes());
        self
    }
}

pub fn base_name(ty: &str) -> &'static str {
    match ty {
        "Text" => "Text",
        "Bool" => "Bool",
        "UUID" => "UUID",
        _ => "Int",
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Input {
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub ty: Type,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "from", rename_all = "snake_case")]
pub enum Binding {
    Input { input: String },
    ActorId,
    Literal { value: Literal },
    Expr { expr: Expr },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "node", rename_all = "snake_case")]
pub enum Expr {
    Literal {
        value: Literal,
    },
    Input {
        input: String,
    },
    Record {
        field: String,
    },
    Unary {
        op: UnaryOp,
        arg: Box<Expr>,
    },
    Binary {
        op: BinaryOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Call {
        extension: String,
        args: Vec<Expr>,
        returns: String,
    },
}

impl Expr {
    pub fn visit(&self, f: &mut impl FnMut(&Expr)) {
        f(self);
        match self {
            Expr::Unary { arg, .. } => arg.visit(f),
            Expr::Binary { left, right, .. } => {
                left.visit(f);
                right.visit(f);
            }
            Expr::Call { args, .. } => args.iter().for_each(|a| a.visit(f)),
            _ => {}
        }
    }

    pub fn inputs(&self) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        self.visit(&mut |e| {
            if let Expr::Input { input } = e {
                out.insert(input.clone());
            }
        });
        out
    }

    pub fn record_fields(&self) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        self.visit(&mut |e| {
            if let Expr::Record { field } = e {
                out.insert(field.clone());
            }
        });
        out
    }

    pub fn computes(&self) -> bool {
        let mut found = false;
        self.visit(&mut |e| {
            found |= match e {
                Expr::Unary {
                    op: UnaryOp::Neg, ..
                }
                | Expr::Binary {
                    op: BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul,
                    ..
                } => true,
                Expr::Call { returns, .. } => returns == "Int",
                _ => false,
            };
        });
        found
    }

    pub fn calls(&self) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        self.visit(&mut |e| {
            if let Expr::Call { extension, .. } = e {
                out.insert(extension.clone());
            }
        });
        out
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Rule {
    pub id: String,
    pub name: String,
    pub check: Expr,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Assign {
    pub id: String,
    pub field: String,
    pub binding: Binding,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Contract {
    pub transport: String,
    pub inputs: BTreeMap<String, String>,
    pub output: String,
    pub errors: Vec<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub rules: BTreeMap<String, String>,
    pub effects: Vec<String>,
    pub requires_idempotency_key: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Action {
    pub id: String,
    pub name: String,
    pub kind: ActionKind,
    pub entity: String,
    pub access: String,
    pub inputs: Vec<Input>,
    pub id_input: Option<String>,
    pub revision_input: Option<String>,
    pub set: Vec<Assign>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<Rule>,
    pub contract: Contract,
}

impl Action {
    pub fn input(&self, name: &str) -> Option<&Input> {
        self.inputs.iter().find(|i| i.name == name)
    }

    pub fn exprs(&self) -> impl Iterator<Item = &Expr> {
        let set = self.set.iter().filter_map(|s| match &s.binding {
            Binding::Expr { expr } => Some(expr),
            _ => None,
        });
        set.chain(self.rules.iter().map(|r| &r.check))
    }

    pub fn loads_record(&self) -> bool {
        self.kind == ActionKind::Update && self.exprs().next().is_some()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Screen {
    pub id: String,
    pub name: String,
    pub route: String,
    pub title: String,
    pub query: String,
    pub forms: Vec<Form>,
    pub lists: Vec<ListView>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Form {
    pub id: String,
    pub name: String,
    pub submit: String,
    pub inputs: Vec<FormInput>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FormInput {
    pub id: String,
    pub name: String,
    pub label: String,
    pub placeholder: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ListView {
    pub id: String,
    pub name: String,
    pub source: String,
    pub fields: Vec<String>,
    pub buttons: Vec<Button>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Button {
    pub id: String,
    pub name: String,
    pub label: String,
    pub action: String,
    pub arguments: Vec<Argument>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Argument {
    pub input: String,
    pub binding: ArgBinding,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "from", rename_all = "snake_case")]
pub enum ArgBinding {
    Item { field: String },
    Literal { value: Literal },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Runtime {
    pub id: String,
    pub name: String,
    pub bind: String,
    pub port: u16,
    pub database: String,
    pub request_limit_bytes: u32,
    pub request_timeout_ms: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Recovery {
    pub id: String,
    pub name: String,
    pub target: String,
    pub max_restarts: u32,
    pub window_seconds: u32,
    pub backoff_ms: Vec<u32>,
    pub after_exhaustion: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Repair {
    pub id: String,
    pub name: String,
    pub mode: String,
    pub max_attempts: u32,
    pub editable_actions: Vec<String>,
    pub automatic_release: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Canary {
    pub id: String,
    pub name: String,
    pub traffic_percent: u32,
    pub window_seconds: u32,
    pub min_requests: u32,
    pub max_server_error_increase: u32,
    pub max_rejection_increase: u32,
    pub max_latency_ratio_percent: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Mobile {
    pub id: String,
    pub name: String,
    pub contract_version: u32,
    pub min_client_version: u32,
    pub offline: Vec<Offline>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cache: Vec<Cache>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Cache {
    pub id: String,
    pub action: String,
    pub max_age_seconds: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Offline {
    pub id: String,
    pub action: String,
    pub max_queued: u32,
    pub max_age_seconds: u32,
    pub on_conflict: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Remedy {
    pub id: String,
    pub name: String,
    pub on: Vec<String>,
    pub adapter: String,
    pub operation: String,
    pub max_uses: u32,
    pub window_seconds: u32,
    pub verify_seconds: u32,
    pub compensation: String,
}

impl App {
    pub fn entity(&self, name: &str) -> Option<&Entity> {
        self.entities.iter().find(|e| e.name == name)
    }

    pub fn action(&self, name: &str) -> Option<&Action> {
        self.actions.iter().find(|a| a.name == name)
    }

    pub fn extension(&self, name: &str) -> Option<&Extension> {
        self.extensions.iter().find(|x| x.name == name)
    }

    pub fn adapter(&self, name: &str) -> Option<&Adapter> {
        self.adapters.iter().find(|a| a.name == name)
    }

    pub fn started_by<'a>(&'a self, action: &'a str) -> impl Iterator<Item = &'a Workflow> {
        self.workflows.iter().filter(move |w| w.on == action)
    }

    pub fn action_entity(&self, a: &Action) -> &Entity {
        self.entity(&a.entity)
            .expect("validated IR resolves every action entity")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Node {
    pub id: String,
    pub kind: String,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Edge {
    pub from: String,
    pub role: String,
    pub to: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Graph {
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
}

impl Graph {
    pub fn forward(&self, id: &str) -> Vec<&Edge> {
        self.edges.iter().filter(|e| e.from == id).collect()
    }

    pub fn reverse(&self, id: &str) -> Vec<&Edge> {
        self.edges.iter().filter(|e| e.to == id).collect()
    }

    pub fn kind(&self, id: &str) -> Option<&str> {
        self.nodes
            .binary_search_by(|n| n.id.as_str().cmp(id))
            .ok()
            .map(|i| self.nodes[i].kind.as_str())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Compiled {
    pub app: App,
    pub graph: Graph,
    pub file: String,
    pub spans: BTreeMap<String, Span>,
    pub source_sha256: String,
    pub semantic_sha256: String,
    pub graph_sha256: String,
    pub file_sha256: String,
    pub extension_sources: BTreeMap<String, String>,
}

pub fn source_hash(file_sha256: &str, extensions: &BTreeMap<String, String>) -> String {
    if extensions.is_empty() {
        return file_sha256.to_string();
    }
    let mut all = format!("{file_sha256}\n");
    for (name, src) in extensions {
        all.push_str(&format!("{name} {}\n", sha256_hex(src.as_bytes())));
    }
    sha256_hex(all.as_bytes())
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn canonical(v: &Json) -> String {
    let mut out = String::new();
    write_canonical(v, &mut out, 0, true);
    out
}

pub fn canonical_compact(v: &Json) -> String {
    let mut out = String::new();
    write_canonical(v, &mut out, 0, false);
    out
}

fn write_canonical(v: &Json, out: &mut String, indent: usize, pretty: bool) {
    let pad = |out: &mut String, n: usize| {
        if pretty {
            out.push('\n');
            for _ in 0..n {
                out.push_str("  ");
            }
        }
    };
    match v {
        Json::Object(m) if !m.is_empty() => {
            let keys: BTreeSet<&String> = m.keys().collect();
            out.push('{');
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                pad(out, indent + 1);
                out.push_str(&Json::String(k.clone()).to_string());
                out.push(':');
                if pretty {
                    out.push(' ');
                }
                write_canonical(&m[k], out, indent + 1, pretty);
            }
            pad(out, indent);
            out.push('}');
        }
        Json::Array(items) if !items.is_empty() => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                pad(out, indent + 1);
                write_canonical(item, out, indent + 1, pretty);
            }
            pad(out, indent);
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

pub fn to_json<T: Serialize>(v: &T) -> Json {
    serde_json::to_value(v).expect("IR types serialize infallibly")
}

pub fn semantic_hash(app: &App) -> String {
    sha256_hex(canonical_compact(&to_json(app)).as_bytes())
}

pub fn graph_hash(g: &Graph) -> String {
    sha256_hex(canonical_compact(&to_json(g)).as_bytes())
}

impl Compiled {
    pub fn attach_extensions(&mut self, sources: BTreeMap<String, String>) {
        for x in &mut self.app.extensions {
            x.sha256 = sources
                .get(&x.name)
                .map(|s| sha256_hex(s.as_bytes()))
                .unwrap_or_default();
        }
        self.semantic_sha256 = semantic_hash(&self.app);
        self.source_sha256 = source_hash(&self.file_sha256, &sources);
        self.extension_sources = sources;
    }

    pub fn ir_json(&self) -> Json {
        let mut forward: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        let mut reverse: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        for e in &self.graph.edges {
            forward
                .entry(&e.from)
                .or_default()
                .push(format!("{}:{}", e.role, e.to));
            reverse
                .entry(&e.to)
                .or_default()
                .push(format!("{}:{}", e.role, e.from));
        }
        serde_json::json!({
            "schema": IR_SCHEMA,
            "language": LANGUAGE_VERSION,
            "compiler": format!("nari {COMPILER_VERSION}"),
            "app": to_json(&self.app),
            "graph": to_json(&self.graph),
            "dependencies": { "forward": forward, "reverse": reverse },
            "source_map": { "file": self.file, "spans": to_json(&self.spans) },
            "hashes": {
                "source_sha256": self.source_sha256,
                "semantic_sha256": self.semantic_sha256,
                "graph_sha256": self.graph_sha256,
            },
        })
    }
}

pub fn type_json(t: &Type) -> Json {
    match t {
        Type::Text {
            min_length,
            max_length,
        } => json!({ "name": "Text", "min_length": min_length, "max_length": max_length }),
        other => json!({ "name": other.base() }),
    }
}

pub fn web_config(app: &App, source_sha256: &str) -> Json {
    let screens: Vec<Json> = app
        .screens
        .iter()
        .map(|s| {
            let query = app.action(&s.query).expect("validated query");
            let ent = app.action_entity(query);
            let forms: Vec<Json> = s
                .forms
                .iter()
                .map(|f| {
                    let action = app.action(&f.submit).expect("validated submit");
                    let inputs: Vec<Json> = f
                        .inputs
                        .iter()
                        .map(|i| {
                            let ty = &action.input(&i.name).expect("validated control").ty;
                            json!({ "name": i.name, "label": i.label, "placeholder": i.placeholder, "type": type_json(ty) })
                        })
                        .collect();
                    json!({ "name": f.name, "submit": f.submit, "inputs": inputs })
                })
                .collect();
            let lists: Vec<Json> = s
                .lists
                .iter()
                .map(|l| {
                    let fields: Vec<Json> = l
                        .fields
                        .iter()
                        .map(|f| json!({ "name": f, "type": type_json(&ent.any_field(f).expect("validated field").ty) }))
                        .collect();
                    let buttons: Vec<Json> = l
                        .buttons
                        .iter()
                        .map(|b| {
                            let args: Vec<Json> = b
                                .arguments
                                .iter()
                                .map(|a| match &a.binding {
                                    ArgBinding::Item { field } => json!({ "input": a.input, "from": "item", "field": field }),
                                    ArgBinding::Literal { value } => json!({ "input": a.input, "from": "literal", "value": value.to_json() }),
                                })
                                .collect();
                            json!({ "name": b.name, "label": b.label, "action": b.action, "arguments": args })
                        })
                        .collect();
                    json!({ "name": l.name, "fields": fields, "buttons": buttons })
                })
                .collect();
            json!({ "route": s.route, "title": s.title, "query": s.query, "entity": ent.name, "forms": forms, "lists": lists })
        })
        .collect();
    json!({ "app": app.name, "identity": app.identity.mode, "source_sha256": source_sha256, "screens": screens })
}

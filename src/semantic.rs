use crate::diag::{Diagnostic, Span};
use crate::ir::*;
use crate::syntax::{BinaryOp, Block, Document, Entry, Property, UnaryOp, Value, ValueKind};
use std::collections::{BTreeMap, BTreeSet};

const UNSUPPORTED_BLOCKS: &[&str] = &[
    "effect",
    "function",
    "job",
    "deployment",
    "infrastructure",
    "policy",
    "migration",
    "test",
    "secret",
];
pub const TARGETS: &[&str] = &["web", "ios", "android"];

pub const FAILURE_CLASSES: &[&str] = &["exit", "readiness_timeout", "signal"];

fn issuer_problem(v: &str) -> Option<&'static str> {
    let rest = if let Some(r) = v.strip_prefix("https://") {
        r
    } else if let Some(r) = v.strip_prefix("http://") {
        let host = r.split(['/', ':']).next().unwrap_or_default();
        if host != "127.0.0.1" && host != "localhost" {
            return Some("must use https (plain http is allowed only for 127.0.0.1 and localhost)");
        }
        r
    } else {
        return Some("must be an https URL");
    };
    if rest.is_empty() || rest.starts_with('/') {
        return Some("has no host");
    }
    if rest.contains(['?', '#', ' ', '@']) || !rest.is_ascii() {
        return Some("must not contain a query, fragment, credentials or spaces");
    }
    None
}

const RUST_KEYWORDS: &[&str] = &[
    "abstract", "as", "async", "await", "become", "box", "break", "const", "continue", "crate",
    "do", "dyn", "else", "enum", "extern", "final", "fn", "for", "gen", "if", "impl", "in", "let",
    "loop", "macro", "match", "mod", "move", "mut", "override", "priv", "pub", "ref", "return",
    "self", "static", "struct", "super", "trait", "try", "type", "typeof", "unsafe", "unsized",
    "use", "virtual", "where", "while", "yield",
];
const MAX_EXTENSION_INPUTS: usize = 16;
const MAX_WORKFLOW_STEPS: usize = 32;
const MAX_WAIT_SECONDS: i64 = 31_536_000;
const BASE_TYPES: &[&str] = &["Text", "Bool", "UUID", "Int"];
const LATER_TYPES: &[&str] = &["Float", "Decimal", "Date", "DateTime", "Json", "Bytes"];

const RESERVED_ROUTES: &[&str] = &["/api", "/_nari", "/assets"];
const RESERVED_DB_DIRS: &[&str] = &[
    "generated",
    "build",
    "context",
    "incidents",
    "repair",
    "test",
    "run",
    "control.db",
    "ir.json",
    "graph.json",
    "manifest.json",
];

pub fn check(doc: &Document, src: &str) -> Result<(Compiled, Vec<Diagnostic>), Vec<Diagnostic>> {
    let mut c = Checker {
        file: &doc.file,
        app: doc.app.name.clone(),
        diags: Vec::new(),
        spans: BTreeMap::new(),
    };
    let app = c.app_decl(doc);
    let diags: Vec<Diagnostic> = c.diags.into_iter().map(|d| d.locate(src)).collect();
    match app {
        Some(app) if !diags.iter().any(Diagnostic::is_error) => {
            let graph = build_graph(&app);
            let compiled = Compiled {
                semantic_sha256: semantic_hash(&app),
                graph_sha256: graph_hash(&graph),
                source_sha256: sha256_hex(src.as_bytes()),
                file_sha256: sha256_hex(src.as_bytes()),
                file: doc.file.clone(),
                spans: c.spans,
                app,
                graph,
                extension_sources: BTreeMap::new(),
            };
            Ok((compiled, diags))
        }
        _ => Err(diags),
    }
}

struct Checker<'a> {
    file: &'a str,
    app: String,
    diags: Vec<Diagnostic>,
    spans: BTreeMap<String, Span>,
}

struct Env<'e> {
    inputs: &'e [Input],
    record: Option<&'e Entity>,
    record_root: &'static str,
    extensions: &'e [Extension],
}

struct Scope<'a> {
    id: String,
    span: Span,
    props: BTreeMap<&'a str, &'a Property>,
    blocks: Vec<&'a Block>,
}

impl<'a> Scope<'a> {
    fn blocks(&self, kind: &str) -> impl Iterator<Item = &'a Block> + '_ {
        let kind = kind.to_string();
        self.blocks
            .iter()
            .copied()
            .filter(move |b| b.kind.name == kind)
    }
}

fn is_canonical_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c == b'-',
            _ => c.is_ascii_digit() || (b'a'..=b'f').contains(c),
        })
}

impl<'a> Checker<'a> {
    fn err(&mut self, code: &str, msg: impl Into<String>, span: Span, node: &str) {
        self.diags
            .push(Diagnostic::error(code, msg, self.file, span).node(node));
    }

    fn id(&self, parts: &[&str]) -> String {
        let mut s = self.app.clone();
        for p in parts {
            s.push('/');
            s.push_str(p);
        }
        s
    }

    fn scope(
        &mut self,
        id: String,
        span: Span,
        entries: &'a [Entry],
        props: &[&str],
        blocks: &[&str],
        top_level: bool,
    ) -> Scope<'a> {
        self.spans.insert(id.clone(), span);
        let mut s = Scope {
            id,
            span,
            props: BTreeMap::new(),
            blocks: Vec::new(),
        };
        let mut seen_blocks: BTreeMap<(String, String), Span> = BTreeMap::new();
        for e in entries {
            match e {
                Entry::Property(p) => {
                    let key = p.key.name.as_str();
                    if !props.contains(&key) {
                        let allowed = if props.is_empty() {
                            "none".to_string()
                        } else {
                            props.join(", ")
                        };
                        self.err(
                            "E_UNKNOWN_PROPERTY",
                            format!("unknown property '{key}' (allowed here: {allowed})"),
                            p.key.span,
                            &s.id,
                        );
                    } else if let Some(prev) = s.props.insert(key, p) {
                        self.err(
                            "E_DUPLICATE",
                            format!(
                                "duplicate property '{key}' (first defined at byte {})",
                                prev.span.start
                            ),
                            p.key.span,
                            &s.id,
                        );
                    } else {
                        self.spans.insert(format!("{}#{key}", s.id), p.value.span);
                    }
                }
                Entry::Block(b) => {
                    let kind = b.kind.name.as_str();
                    if !blocks.contains(&kind) {
                        if top_level && UNSUPPORTED_BLOCKS.contains(&kind) {
                            self.err(
                                "E_UNSUPPORTED_FEATURE",
                                format!("'{kind}' declarations are not supported in Imanari 0.1"),
                                b.kind.span,
                                &s.id,
                            );
                        } else {
                            let allowed = if blocks.is_empty() {
                                "none".to_string()
                            } else {
                                blocks.join(", ")
                            };
                            self.err(
                                "E_UNKNOWN_BLOCK",
                                format!("unknown block '{kind}' (allowed here: {allowed})"),
                                b.kind.span,
                                &s.id,
                            );
                        }
                        continue;
                    }
                    let key = (kind.to_string(), b.name.name.clone());
                    if let Some(prev) = seen_blocks.insert(key, b.span) {
                        self.err(
                            "E_DUPLICATE",
                            format!(
                                "duplicate {kind} '{}' (first declared at byte {})",
                                b.name.name, prev.start
                            ),
                            b.name.span,
                            &s.id,
                        );
                        continue;
                    }
                    s.blocks.push(b);
                }
            }
        }
        s
    }

    fn require(&mut self, s: &Scope<'a>, key: &str) -> Option<&'a Value> {
        match s.props.get(key) {
            Some(p) => Some(&p.value),
            None => {
                self.err(
                    "E_MISSING_PROPERTY",
                    format!("missing required property '{key}'"),
                    s.span,
                    &s.id,
                );
                None
            }
        }
    }

    fn type_err(&mut self, s: &Scope, v: &Value, expected: &str) {
        self.err(
            "E_TYPE",
            format!("expected {expected}, found {}", v.kind.describe()),
            v.span,
            &s.id,
        );
    }

    fn symbol(&mut self, s: &Scope<'a>, key: &str) -> Option<(&'a str, Span)> {
        let v = self.require(s, key)?;
        match &v.kind {
            ValueKind::Symbol(sym) => Some((sym.as_str(), v.span)),
            _ => {
                self.type_err(s, v, "a symbol");
                None
            }
        }
    }

    fn one_of(
        &mut self,
        s: &Scope<'a>,
        key: &str,
        allowed: &[&str],
        unsupported: &[&str],
    ) -> Option<&'a str> {
        let (sym, span) = self.symbol(s, key)?;
        if allowed.contains(&sym) {
            return Some(sym);
        }
        if unsupported.contains(&sym) {
            self.err(
                "E_UNSUPPORTED_FEATURE",
                format!("{key} = {sym} is not supported in Imanari 0.1"),
                span,
                &s.id,
            );
        } else {
            self.err(
                "E_VALUE",
                format!(
                    "invalid {key} '{sym}' (expected one of: {})",
                    allowed.join(", ")
                ),
                span,
                &s.id,
            );
        }
        None
    }

    fn int_value(&mut self, s: &Scope, v: &Value, name: &str, lo: i64, hi: i64) -> Option<i64> {
        match v.kind {
            ValueKind::Integer(n) if (lo..=hi).contains(&n) => Some(n),
            ValueKind::Integer(n) => {
                self.err(
                    "E_RANGE",
                    format!("{name} = {n} is outside {lo}..{hi}"),
                    v.span,
                    &s.id,
                );
                None
            }
            _ => {
                self.type_err(s, v, "an integer");
                None
            }
        }
    }

    fn int(&mut self, s: &Scope<'a>, key: &str, lo: i64, hi: i64) -> Option<i64> {
        let v = self.require(s, key)?;
        self.int_value(s, v, key, lo, hi)
    }

    fn string(&mut self, s: &Scope<'a>, key: &str, required: bool) -> Option<(&'a str, Span)> {
        let v = if required {
            self.require(s, key)?
        } else {
            &s.props.get(key)?.value
        };
        match &v.kind {
            ValueKind::String(text) if text.trim().is_empty() => {
                self.err("E_VALUE", format!("{key} must not be empty"), v.span, &s.id);
                None
            }
            ValueKind::String(text) => Some((text.as_str(), v.span)),
            _ => {
                self.type_err(s, v, "a string");
                None
            }
        }
    }

    fn app_decl(&mut self, doc: &'a Document) -> Option<App> {
        let app_id = self.app.clone();
        if doc.version != LANGUAGE_VERSION {
            self.err(
                "E_UNSUPPORTED_VERSION",
                format!(
                    "imanari \"{}\" is not supported; this compiler implements \"{LANGUAGE_VERSION}\"",
                    doc.version
                ),
                doc.version_span,
                &app_id,
            );
        }
        let top = self.scope(
            app_id.clone(),
            doc.span,
            &doc.entries,
            &["targets"],
            &[
                "identity",
                "entity",
                "extension",
                "action",
                "adapter",
                "workflow",
                "screen",
                "runtime",
                "recovery",
                "repair",
                "canary",
                "remedy",
                "mobile",
            ],
            true,
        );
        let targets = self.targets(&top);
        for kind in ["identity", "runtime", "recovery", "repair"] {
            let found: Vec<&Block> = top.blocks(kind).collect();
            if found.is_empty() {
                self.err(
                    "E_MISSING_BLOCK",
                    format!("exactly one {kind} block is required"),
                    doc.app.span,
                    &app_id,
                );
            }
            for extra in found.iter().skip(1) {
                self.err(
                    "E_DUPLICATE",
                    format!("only one {kind} block is allowed"),
                    extra.name.span,
                    &app_id,
                );
            }
        }
        let identity = top.blocks("identity").next().and_then(|b| self.identity(b));
        let mut entities: Vec<Entity> = top
            .blocks("entity")
            .filter_map(|b| self.entity(b))
            .collect();
        entities.sort_by(|a, b| a.name.cmp(&b.name));
        let entity_blocks: BTreeSet<&str> =
            top.blocks("entity").map(|b| b.name.name.as_str()).collect();
        let mut extensions: Vec<Extension> = top
            .blocks("extension")
            .filter_map(|b| self.extension(b))
            .collect();
        extensions.sort_by(|a, b| a.name.cmp(&b.name));
        let mut actions: Vec<Action> = top
            .blocks("action")
            .filter_map(|b| self.action(b, &entities, &entity_blocks, &extensions))
            .collect();
        actions.sort_by(|a, b| a.name.cmp(&b.name));
        let action_blocks: BTreeSet<&str> =
            top.blocks("action").map(|b| b.name.name.as_str()).collect();
        let mut adapters: Vec<Adapter> = top
            .blocks("adapter")
            .filter_map(|b| self.adapter(b))
            .collect();
        adapters.sort_by(|a, b| a.name.cmp(&b.name));
        let adapter_blocks: BTreeSet<&str> = top
            .blocks("adapter")
            .map(|b| b.name.name.as_str())
            .collect();
        let mut workflows: Vec<Workflow> = top
            .blocks("workflow")
            .filter_map(|b| {
                self.workflow(
                    b,
                    &actions,
                    &action_blocks,
                    &entities,
                    &extensions,
                    (&adapters, &adapter_blocks),
                )
            })
            .collect();
        workflows.sort_by(|a, b| a.name.cmp(&b.name));
        self.workflow_cycles(&workflows);
        for w in &workflows {
            if let Some(a) = actions.iter_mut().find(|a| a.name == w.on) {
                a.contract.effects.push(format!("starts:{}", w.name));
                for (_, adapter, op) in w.sends() {
                    a.contract.effects.push(format!(
                        "sends:{adapter}.{op} via={} delivery=at_least_once",
                        w.name
                    ));
                }
            }
        }
        let mut screens = Vec::new();
        let mut routes: BTreeMap<String, Span> = BTreeMap::new();
        for b in top.blocks("screen") {
            if let Some(scr) = self.screen(b, &entities, &actions, &action_blocks) {
                let route_span = self.spans[&format!("{}#route", scr.id)];
                if routes.insert(scr.route.clone(), route_span).is_some() {
                    self.err(
                        "E_DUPLICATE",
                        format!("route '{}' is used by more than one screen", scr.route),
                        route_span,
                        &scr.id,
                    );
                }
                screens.push(scr);
            }
        }
        screens.sort_by(|a, b| a.name.cmp(&b.name));
        let runtime = top.blocks("runtime").next().and_then(|b| self.runtime(b));
        let recovery = top.blocks("recovery").next().and_then(|b| self.recovery(b));
        let repair = top
            .blocks("repair")
            .next()
            .and_then(|b| self.repair(b, &actions, &action_blocks));
        let mut remedies: Vec<Remedy> = top
            .blocks("remedy")
            .filter_map(|b| self.remedy(b, &adapters, &adapter_blocks))
            .collect();
        remedies.sort_by(|a, b| a.name.cmp(&b.name));
        let wants_mobile = targets
            .as_ref()
            .is_some_and(|t| t.iter().any(|t| t != "web"));
        let policies: Vec<&Block> = top.blocks("mobile").collect();
        let mobile = match (policies.first(), wants_mobile) {
            (Some(b), true) => Some(self.mobile(b, &actions)?),
            (Some(b), false) => {
                self.err(
                    "E_VALUE",
                    "a mobile block needs ios or android in targets",
                    b.span,
                    &app_id,
                );
                None
            }
            (None, true) => {
                self.err(
                    "E_MISSING_BLOCK",
                    "targets include a mobile client, so exactly one mobile block is required",
                    doc.app.span,
                    &app_id,
                );
                return None;
            }
            (None, false) => None,
        };
        if let Some(extra) = policies.get(1) {
            self.err(
                "E_DUPLICATE",
                "at most one mobile block is allowed",
                extra.span,
                &app_id,
            );
        }
        let canaries: Vec<&Block> = top.blocks("canary").collect();
        if let Some(extra) = canaries.get(1) {
            self.err(
                "E_DUPLICATE",
                "at most one canary block is allowed",
                extra.span,
                &app_id,
            );
        }
        let canary = match canaries.first() {
            Some(b) => Some(self.canary(b)?),
            None => None,
        };
        Some(App {
            id: app_id,
            name: self.app.clone(),
            targets: targets?,
            identity: identity?,
            entities,
            extensions,
            actions,
            adapters,
            workflows,
            screens,
            runtime: runtime?,
            recovery: recovery?,
            repair: repair?,
            canary,
            remedies,
            mobile,
        })
    }

    fn targets(&mut self, top: &Scope<'a>) -> Option<Vec<String>> {
        let v = self.require(top, "targets")?;
        let ValueKind::Array(items) = &v.kind else {
            self.type_err(top, v, "an array of targets");
            return None;
        };
        let mut out = Vec::new();
        for item in items {
            match &item.kind {
                ValueKind::Symbol(t) if TARGETS.contains(&t.as_str()) => {
                    if out.contains(t) {
                        self.err(
                            "E_DUPLICATE",
                            format!("duplicate target '{t}'"),
                            item.span,
                            &top.id,
                        );
                    } else {
                        out.push(t.clone());
                    }
                }
                ValueKind::Symbol(t) if ["mobile", "desktop", "cloud"].contains(&t.as_str()) => {
                    self.err(
                        "E_UNSUPPORTED_TARGET",
                        format!(
                            "target '{t}' is not supported; the targets are {}",
                            TARGETS.join(", ")
                        ),
                        item.span,
                        &top.id,
                    );
                }
                ValueKind::Symbol(t) => self.err(
                    "E_VALUE",
                    format!("unknown target '{t}' (expected {})", TARGETS.join(", ")),
                    item.span,
                    &top.id,
                ),
                _ => self.type_err(top, item, "a target symbol"),
            }
        }
        if !out.iter().any(|t| t == "web") {
            self.err(
                "E_VALUE",
                "targets must include web; the backend always serves the browser client",
                v.span,
                &top.id,
            );
            return None;
        }
        out.sort_by_key(|t| TARGETS.iter().position(|known| known == t));
        Some(out)
    }

    fn identity(&mut self, b: &'a Block) -> Option<Identity> {
        let id = self.id(&["identity", &b.name.name]);
        let s = self.scope(
            id.clone(),
            b.span,
            &b.entries,
            &["mode", "issuer", "client_id"],
            &[],
            false,
        );
        let mode = self.one_of(
            &s,
            "mode",
            &["local_dev", "oidc"],
            &["oauth", "saml", "password", "production"],
        )?;
        if mode == "local_dev" {
            for key in ["issuer", "client_id"] {
                if let Some(p) = s.props.get(key) {
                    self.err(
                        "E_UNKNOWN_PROPERTY",
                        format!("{key} applies only to mode = oidc"),
                        p.key.span,
                        &id,
                    );
                }
            }
            return Some(Identity {
                id,
                name: b.name.name.clone(),
                mode: mode.into(),
                issuer: None,
                client_id: None,
            });
        }
        let issuer =
            self.string(&s, "issuer", true)
                .and_then(|(v, span)| match issuer_problem(v) {
                    Some(p) => {
                        self.err("E_VALUE", format!("issuer '{v}' {p}"), span, &id);
                        None
                    }
                    None => Some(v.to_string()),
                });
        let client_id = self.string(&s, "client_id", true).and_then(|(v, span)| {
            if v.len() <= 255 && v.bytes().all(|c| c.is_ascii_graphic()) {
                Some(v.to_string())
            } else {
                self.err(
                    "E_VALUE",
                    "client_id must be 1..255 visible ASCII characters",
                    span,
                    &id,
                );
                None
            }
        });
        Some(Identity {
            id,
            name: b.name.name.clone(),
            mode: mode.into(),
            issuer: Some(issuer?),
            client_id: Some(client_id?),
        })
    }

    fn typed(&mut self, s: &Scope<'a>, allow_default: bool) -> Option<(Type, Option<Literal>)> {
        let (sym, span) = self.symbol(s, "type")?;
        let has_bounds = s.props.contains_key("min_length") || s.props.contains_key("max_length");
        let ty = match sym {
            "Text" => {
                let min = match s.props.get("min_length") {
                    Some(p) => self.int_value(s, &p.value, "min_length", 0, 65_536)?,
                    None => 0,
                };
                let max = match s.props.get("max_length") {
                    Some(p) => self.int_value(s, &p.value, "max_length", 0, 65_536)?,
                    None => 4096,
                };
                if min > max {
                    self.err(
                        "E_RANGE",
                        format!("min_length {min} exceeds max_length {max}"),
                        s.span,
                        &s.id,
                    );
                    return None;
                }
                Type::Text {
                    min_length: min as u32,
                    max_length: max as u32,
                }
            }
            "Bool" | "UUID" | "Int" if has_bounds => {
                self.err(
                    "E_TYPE",
                    format!("min_length/max_length apply only to Text, not {sym}"),
                    span,
                    &s.id,
                );
                return None;
            }
            "Bool" => Type::Bool,
            "UUID" => Type::Uuid,
            "Int" => Type::Int,
            "Float" | "Decimal" | "Date" | "DateTime" | "Json" | "Bytes" => {
                self.err(
                    "E_UNSUPPORTED_FEATURE",
                    format!("type {sym} is not supported in Imanari 0.1 (Text, Bool, UUID, Int)"),
                    span,
                    &s.id,
                );
                return None;
            }
            other => {
                self.err(
                    "E_TYPE",
                    format!("unknown type '{other}' (expected Text, Bool, UUID or Int)"),
                    span,
                    &s.id,
                );
                return None;
            }
        };
        let default = match (allow_default, s.props.get("default")) {
            (true, Some(p)) => Some(self.literal(s, &p.value, &ty)?),
            _ => None,
        };
        Some((ty, default))
    }

    fn literal(&mut self, s: &Scope, v: &Value, ty: &Type) -> Option<Literal> {
        match (ty, &v.kind) {
            (
                Type::Text {
                    min_length,
                    max_length,
                },
                ValueKind::String(text),
            ) => {
                let n = text.chars().count();
                if n < *min_length as usize || n > *max_length as usize {
                    self.err(
                        "E_CONSTRAINT",
                        format!("text literal has {n} characters; {} requires {min_length}..{max_length}", ty.describe()),
                        v.span,
                        &s.id,
                    );
                    return None;
                }
                Some(Literal::Text(text.clone()))
            }
            (Type::Bool, ValueKind::Bool(b)) => Some(Literal::Bool(*b)),
            (Type::Int, ValueKind::Integer(n)) => Some(Literal::Int(*n)),
            (Type::Uuid, ValueKind::String(u)) if is_canonical_uuid(u) => {
                Some(Literal::Uuid(u.clone()))
            }
            (Type::Uuid, ValueKind::String(_)) => {
                self.err(
                    "E_TYPE",
                    "UUID literals must be canonical lowercase strings",
                    v.span,
                    &s.id,
                );
                None
            }
            _ => {
                self.type_err(s, v, &format!("a {} literal", ty.base()));
                None
            }
        }
    }

    fn entity(&mut self, b: &'a Block) -> Option<Entity> {
        let id = self.id(&["entity", &b.name.name]);
        let s = self.scope(
            id.clone(),
            b.span,
            &b.entries,
            &["owner_field"],
            &["field"],
            false,
        );
        let mut fields = Vec::new();
        let mut ok = true;
        for fb in s.blocks("field") {
            let name = fb.name.name.as_str();
            let fid = format!("{id}/field/{name}");
            let fs = self.scope(
                fid.clone(),
                fb.span,
                &fb.entries,
                &["type", "min_length", "max_length", "default"],
                &[],
                false,
            );
            if name == "id" || name == "revision" {
                self.err(
                    "E_RESERVED_FIELD",
                    format!("'{name}' is a reserved implicit field and cannot be declared"),
                    fb.name.span,
                    &fid,
                );
                ok = false;
                continue;
            }
            match self.typed(&fs, true) {
                Some((ty, default)) => fields.push(Field {
                    id: fid,
                    name: name.into(),
                    ty,
                    default,
                }),
                None => ok = false,
            }
        }
        fields.sort_by(|a, b| a.name.cmp(&b.name));
        let (owner, owner_span) = self.symbol(&s, "owner_field")?;
        match fields.iter().find(|f| f.name == owner) {
            Some(f) if f.ty != Type::Uuid => {
                self.err(
                    "E_OWNER_FIELD",
                    format!("owner_field '{owner}' must have type UUID"),
                    owner_span,
                    &id,
                );
                ok = false;
            }
            Some(f) if f.default.is_some() => {
                self.err(
                    "E_OWNER_FIELD",
                    format!("owner_field '{owner}' cannot declare a default"),
                    owner_span,
                    &id,
                );
                ok = false;
            }
            Some(_) => {}
            None if ok => {
                self.err(
                    "E_OWNER_FIELD",
                    format!("owner_field '{owner}' does not name a declared field"),
                    owner_span,
                    &id,
                );
                ok = false;
            }
            None => ok = false,
        }
        let implicit = |n: &str, ty: Type| Field {
            id: format!("{id}/field/{n}"),
            name: n.into(),
            ty,
            default: None,
        };
        ok.then(|| Entity {
            implicit_fields: vec![implicit("id", Type::Uuid), implicit("revision", Type::Int)],
            id: id.clone(),
            name: b.name.name.clone(),
            owner_field: owner.into(),
            fields,
        })
    }

    fn extension(&mut self, b: &'a Block) -> Option<Extension> {
        let name = b.name.name.as_str();
        let id = self.id(&["extension", name]);
        let s = self.scope(
            id.clone(),
            b.span,
            &b.entries,
            &["isolation", "returns"],
            &["input"],
            false,
        );
        let mut ok = true;
        if RUST_KEYWORDS.contains(&name) {
            self.err(
                "E_RESERVED_WORD",
                format!("'{name}' is a Rust keyword and cannot name an extension"),
                b.name.span,
                &id,
            );
            ok = false;
        }
        let isolation = match s.props.get("isolation") {
            Some(_) => self.one_of(&s, "isolation", &["wasm", "native"], &[]),
            None => Some("wasm"),
        };
        let returns = self.one_of(&s, "returns", BASE_TYPES, LATER_TYPES);
        let mut inputs = Vec::new();
        for ib in s.blocks("input") {
            let iname = ib.name.name.as_str();
            let iid = format!("{id}/input/{iname}");
            let is = self.scope(iid.clone(), ib.span, &ib.entries, &["type"], &[], false);
            match self.one_of(&is, "type", BASE_TYPES, LATER_TYPES) {
                Some(ty) => inputs.push(Param {
                    id: iid,
                    name: iname.into(),
                    ty: ty.into(),
                }),
                None => ok = false,
            }
        }
        if inputs.len() > MAX_EXTENSION_INPUTS {
            self.err(
                "E_LIMIT",
                format!("an extension takes at most {MAX_EXTENSION_INPUTS} inputs"),
                b.name.span,
                &id,
            );
            ok = false;
        }
        let (isolation, returns) = (isolation?, returns?);
        ok.then(|| Extension {
            id,
            name: name.into(),
            isolation: isolation.into(),
            inputs,
            returns: returns.into(),
            source: format!("extensions/{name}.rs"),
            sha256: String::new(),
        })
    }

    fn adapter(&mut self, b: &'a Block) -> Option<Adapter> {
        let name = b.name.name.as_str();
        let id = self.id(&["adapter", name]);
        let s = self.scope(
            id.clone(),
            b.span,
            &b.entries,
            &["base_url", "secret", "timeout_ms"],
            &["operation"],
            false,
        );
        let mut ok = true;
        let base_url = match self.string(&s, "base_url", true) {
            Some((url, span)) => match issuer_problem(url) {
                Some(why) => {
                    self.err("E_VALUE", format!("base_url {why}"), span, &id);
                    None
                }
                None => Some(url.trim_end_matches('/').to_string()),
            },
            None => None,
        };
        let secret = match s.props.get("secret") {
            None => None,
            Some(_) => match self.symbol(&s, "secret") {
                Some((n, _))
                    if n.bytes().next().is_some_and(|c| c.is_ascii_lowercase())
                        && n.bytes()
                            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_') =>
                {
                    Some(format!("NARI_SECRET_{}", n.to_ascii_uppercase()))
                }
                Some((_, span)) => {
                    self.err(
                        "E_VALUE",
                        "secret must be a lowercase name such as billing_token",
                        span,
                        &id,
                    );
                    ok = false;
                    None
                }
                None => {
                    ok = false;
                    None
                }
            },
        };
        let timeout_ms = match s.props.get("timeout_ms") {
            Some(_) => self.int(&s, "timeout_ms", 100, 30_000),
            None => Some(5_000),
        };
        let mut operations = Vec::new();
        for ob in s.blocks("operation") {
            let oname = ob.name.name.as_str();
            let oid = format!("{id}/operation/{oname}");
            let os = self.scope(
                oid.clone(),
                ob.span,
                &ob.entries,
                &["method", "path"],
                &["input"],
                false,
            );
            let method = self.one_of(&os, "method", &["post", "put", "patch"], &["get", "delete"]);
            let path = match self.string(&os, "path", true) {
                Some((p, span))
                    if !p.starts_with('/')
                        || p.len() > 200
                        || !p.bytes().all(|c| c.is_ascii_graphic())
                        || p.contains(['?', '#', '%', '\\'])
                        || p.contains("..")
                        || p.contains("//") =>
                {
                    self.err(
                        "E_VALUE",
                        "path must start with '/' and be a plain ASCII path of at most 200 characters, without query, fragment, escapes or '..'",
                        span,
                        &oid,
                    );
                    None
                }
                other => other.map(|(p, _)| p.to_string()),
            };
            let mut inputs = Vec::new();
            for ib in os.blocks("input") {
                let iname = ib.name.name.as_str();
                let iid = format!("{oid}/input/{iname}");
                let is = self.scope(iid.clone(), ib.span, &ib.entries, &["type"], &[], false);
                match self.one_of(&is, "type", BASE_TYPES, LATER_TYPES) {
                    Some(ty) => inputs.push(Param {
                        id: iid,
                        name: iname.into(),
                        ty: ty.into(),
                    }),
                    None => ok = false,
                }
            }
            inputs.sort_by(|a, b| a.name.cmp(&b.name));
            match (method, path) {
                (Some(method), Some(path)) => operations.push(Operation {
                    id: oid,
                    name: oname.into(),
                    method: method.to_ascii_uppercase(),
                    path,
                    inputs,
                }),
                _ => ok = false,
            }
        }
        if s.blocks("operation").next().is_none() {
            self.err(
                "E_MISSING_BLOCK",
                "an adapter needs at least one operation",
                b.name.span,
                &id,
            );
            ok = false;
        }
        operations.sort_by(|a, b| a.name.cmp(&b.name));
        let (base_url, timeout_ms) = (base_url?, timeout_ms?);
        ok.then(|| Adapter {
            id,
            name: name.into(),
            base_url,
            secret,
            timeout_ms: timeout_ms as u64,
            operations,
        })
    }

    fn input_ref(
        &mut self,
        s: &Scope<'a>,
        key: &str,
        inputs: &[Input],
        want: &Type,
    ) -> Option<String> {
        let v = self.require(s, key)?;
        let ValueKind::Reference(path) = &v.kind else {
            self.type_err(s, v, "an @input reference");
            return None;
        };
        let names: Vec<&str> = path.iter().map(|p| p.name.as_str()).collect();
        let [root, name] = names.as_slice() else {
            self.err("E_REFERENCE", "expected @input.<name>", v.span, &s.id);
            return None;
        };
        if *root != "input" {
            self.err(
                "E_REFERENCE_SCOPE",
                format!("{key} must reference @input, not @{root}"),
                v.span,
                &s.id,
            );
            return None;
        }
        let Some(input) = inputs.iter().find(|i| i.name == *name) else {
            self.err(
                "E_UNRESOLVED",
                format!("unknown input '{name}'"),
                v.span,
                &s.id,
            );
            return None;
        };
        if input.ty.base() != want.base() {
            self.err(
                "E_TYPE",
                format!(
                    "{key} requires a {} input, but '{name}' is {}",
                    want.base(),
                    input.ty.base()
                ),
                v.span,
                &s.id,
            );
            return None;
        }
        Some(input.name.clone())
    }

    fn expr(
        &mut self,
        s: &Scope,
        v: &Value,
        env: &Env,
        hint: Option<&'static str>,
        used: &mut BTreeSet<String>,
    ) -> Option<(Expr, &'static str)> {
        match &v.kind {
            ValueKind::String(text) if hint == Some("UUID") => {
                if !is_canonical_uuid(text) {
                    self.err(
                        "E_TYPE",
                        "UUID literals must be canonical lowercase strings",
                        v.span,
                        &s.id,
                    );
                    return None;
                }
                let value = Literal::Uuid(text.clone());
                Some((Expr::Literal { value }, "UUID"))
            }
            ValueKind::String(text) => {
                let value = Literal::Text(text.clone());
                Some((Expr::Literal { value }, "Text"))
            }
            ValueKind::Integer(n) => {
                let value = Literal::Int(*n);
                Some((Expr::Literal { value }, "Int"))
            }
            ValueKind::Bool(b) => {
                let value = Literal::Bool(*b);
                Some((Expr::Literal { value }, "Bool"))
            }
            ValueKind::Reference(path) => {
                let names: Vec<&str> = path.iter().map(|p| p.name.as_str()).collect();
                let (code, msg) = match names.as_slice() {
                    ["input", name] => match env.inputs.iter().find(|i| i.name == *name) {
                        Some(i) => {
                            used.insert(i.name.clone());
                            let input = i.name.clone();
                            return Some((Expr::Input { input }, i.ty.base()));
                        }
                        None => ("E_UNRESOLVED", format!("unknown input '{name}'")),
                    },
                    [root, name] if *root == env.record_root => {
                        match env.record.map(|e| (e, e.any_field(name))) {
                            Some((_, Some(f))) => {
                                let field = f.name.clone();
                                return Some((Expr::Record { field }, f.ty.base()));
                            }
                            Some((e, None)) => (
                                "E_UNKNOWN_FIELD",
                                format!("entity {} has no field '{name}'", e.name),
                            ),
                            None => (
                                "E_REFERENCE_SCOPE",
                                "@record is only valid in update actions".to_string(),
                            ),
                        }
                    }
                    ["record", ..] => (
                        "E_REFERENCE_SCOPE",
                        "workflows read the record their trigger committed as @event, not @record"
                            .to_string(),
                    ),
                    ["event", ..] => (
                        "E_REFERENCE_SCOPE",
                        "@event is only valid in workflow step arguments".to_string(),
                    ),
                    ["actor", ..] => (
                        "E_REFERENCE_SCOPE",
                        "@actor.id may only assign the owner field of an insert".to_string(),
                    ),
                    ["query" | "item", ..] => (
                        "E_REFERENCE_SCOPE",
                        format!("@{} is only valid inside screens", names[0]),
                    ),
                    _ => (
                        "E_UNRESOLVED",
                        format!("cannot resolve @{}", names.join(".")),
                    ),
                };
                self.err(code, msg, v.span, &s.id);
                None
            }
            ValueKind::Unary(op, arg) => {
                let want = match op {
                    UnaryOp::Not => "Bool",
                    UnaryOp::Neg => "Int",
                };
                let (inner, ty) = self.expr(s, arg, env, None, used)?;
                if ty != want {
                    self.err(
                        "E_TYPE",
                        format!(
                            "operator '{}' needs a {want} operand, found {ty}",
                            op.symbol()
                        ),
                        arg.span,
                        &s.id,
                    );
                    return None;
                }
                let arg = Box::new(inner);
                Some((Expr::Unary { op: *op, arg }, want))
            }
            ValueKind::Binary(op, l, r) => {
                let text = |v: &Value| matches!(v.kind, ValueKind::String(_));
                let (left, right) = if text(l) && !text(r) {
                    let right = self.expr(s, r, env, None, used);
                    let left = self.expr(s, l, env, right.as_ref().map(|x| x.1), used);
                    (left, right)
                } else {
                    let left = self.expr(s, l, env, None, used);
                    let right = self.expr(s, r, env, left.as_ref().map(|x| x.1), used);
                    (left, right)
                };
                let ((left, lt), (right, rt)) = (left?, right?);
                let (want, result) = match op {
                    BinaryOp::Or | BinaryOp::And => (Some("Bool"), "Bool"),
                    BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul => (Some("Int"), "Int"),
                    BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => {
                        (Some("Int"), "Bool")
                    }
                    BinaryOp::Eq | BinaryOp::Ne => (None, "Bool"),
                };
                let mut ok = true;
                match want {
                    Some(want) => {
                        for (ty, side) in [(lt, l), (rt, r)] {
                            if ty != want {
                                self.err(
                                    "E_TYPE",
                                    format!(
                                        "operator '{}' needs {want} operands, found {ty}",
                                        op.symbol()
                                    ),
                                    side.span,
                                    &s.id,
                                );
                                ok = false;
                            }
                        }
                    }
                    None if lt != rt => {
                        self.err(
                            "E_TYPE",
                            format!("cannot compare {lt} with {rt} (no implicit casts)"),
                            v.span,
                            &s.id,
                        );
                        ok = false;
                    }
                    None => {}
                }
                let (left, right) = (Box::new(left), Box::new(right));
                ok.then_some((
                    Expr::Binary {
                        op: *op,
                        left,
                        right,
                    },
                    result,
                ))
            }
            ValueKind::Call(name, args) => {
                let Some(ext) = env.extensions.iter().find(|x| x.name == name.name) else {
                    self.err(
                        "E_UNRESOLVED",
                        format!("unknown extension '{}'", name.name),
                        name.span,
                        &s.id,
                    );
                    return None;
                };
                if args.len() != ext.inputs.len() {
                    self.err(
                        "E_TYPE",
                        format!(
                            "extension '{}' takes {} argument(s), found {}",
                            ext.name,
                            ext.inputs.len(),
                            args.len()
                        ),
                        v.span,
                        &s.id,
                    );
                    return None;
                }
                let mut out = Vec::new();
                let mut ok = true;
                for (arg, param) in args.iter().zip(&ext.inputs) {
                    let hint = (param.ty == "UUID").then_some("UUID");
                    match self.expr(s, arg, env, hint, used) {
                        Some((e, ty)) if ty == param.ty => out.push(e),
                        Some((_, ty)) => {
                            self.err(
                                "E_TYPE",
                                format!(
                                    "input '{}' of extension '{}' is {}, found {ty} (no implicit casts)",
                                    param.name, ext.name, param.ty
                                ),
                                arg.span,
                                &s.id,
                            );
                            ok = false;
                        }
                        None => ok = false,
                    }
                }
                let call = Expr::Call {
                    extension: ext.name.clone(),
                    args: out,
                    returns: ext.returns.clone(),
                };
                ok.then_some((call, base_name(&ext.returns)))
            }
            _ => {
                self.type_err(s, v, "a literal, reference or expression");
                None
            }
        }
    }

    fn rules(
        &mut self,
        s: &Scope<'a>,
        kind: ActionKind,
        env: &Env,
        used: &mut BTreeSet<String>,
    ) -> Option<Vec<Rule>> {
        let mut ok = true;
        let mut out = Vec::new();
        for rb in s.blocks("require") {
            let name = rb.name.name.as_str();
            let id = format!("{}/require/{name}", s.id);
            let rs = self.scope(
                id.clone(),
                rb.span,
                &rb.entries,
                &["check", "message"],
                &[],
                false,
            );
            if kind == ActionKind::List {
                self.err(
                    "E_UNSUPPORTED_FEATURE",
                    "list actions cannot declare require rules",
                    rb.name.span,
                    &id,
                );
                ok = false;
                continue;
            }
            let check = match self.require(&rs, "check") {
                Some(v) => match self.expr(&rs, v, env, None, used) {
                    Some((e, "Bool")) => Some(e),
                    Some((_, ty)) => {
                        self.err(
                            "E_TYPE",
                            format!("check must be a Bool expression, found {ty}"),
                            v.span,
                            &id,
                        );
                        None
                    }
                    None => None,
                },
                None => None,
            };
            let message = match self.string(&rs, "message", true) {
                Some((m, span)) if m.chars().count() > 200 => {
                    self.err(
                        "E_CONSTRAINT",
                        "message must have at most 200 characters",
                        span,
                        &id,
                    );
                    None
                }
                other => other.map(|(m, _)| m.to_string()),
            };
            match (check, message) {
                (Some(check), Some(message)) => out.push(Rule {
                    id,
                    name: name.into(),
                    check,
                    message,
                }),
                _ => ok = false,
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        ok.then_some(out)
    }

    fn action(
        &mut self,
        b: &'a Block,
        entities: &[Entity],
        entity_blocks: &BTreeSet<&str>,
        extensions: &[Extension],
    ) -> Option<Action> {
        let name = b.name.name.as_str();
        let id = self.id(&["action", name]);
        let s = self.scope(
            id.clone(),
            b.span,
            &b.entries,
            &["kind", "entity", "access", "set", "id", "expected_revision"],
            &["input", "require"],
            false,
        );
        let kind = self.one_of(
            &s,
            "kind",
            &["insert", "list", "update"],
            &[
                "delete", "upsert", "custom", "function", "workflow", "effect",
            ],
        );
        let (entity_name, entity_span) = self.symbol(&s, "entity")?;
        let access = self.one_of(
            &s,
            "access",
            &["signed_in"],
            &["public", "anonymous", "role", "policy"],
        );
        let entity = entities.iter().find(|e| e.name == entity_name);
        if entity.is_none() && !entity_blocks.contains(entity_name) {
            self.err(
                "E_UNRESOLVED",
                format!("unknown entity '{entity_name}'"),
                entity_span,
                &id,
            );
        }
        let kind = match kind? {
            "insert" => ActionKind::Insert,
            "list" => ActionKind::List,
            _ => ActionKind::Update,
        };
        let mut inputs = Vec::new();
        let mut inputs_ok = true;
        for ib in s.blocks("input") {
            let iname = ib.name.name.as_str();
            let iid = format!("{id}/input/{iname}");
            let is = self.scope(
                iid.clone(),
                ib.span,
                &ib.entries,
                &["type", "min_length", "max_length"],
                &[],
                false,
            );
            if kind == ActionKind::List {
                if iname == "limit" || iname == "after" {
                    self.err(
                        "E_RESERVED_INPUT",
                        format!("'{iname}' is a reserved list transport input"),
                        ib.name.span,
                        &iid,
                    );
                } else {
                    self.err(
                        "E_UNSUPPORTED_FEATURE",
                        "list actions cannot declare inputs in Imanari 0.1 (no filters)",
                        ib.name.span,
                        &iid,
                    );
                }
                inputs_ok = false;
                continue;
            }
            match self.typed(&is, false) {
                Some((ty, _)) => inputs.push(Input {
                    id: iid,
                    name: iname.into(),
                    ty,
                }),
                None => inputs_ok = false,
            }
        }
        inputs.sort_by(|a, b| a.name.cmp(&b.name));
        let entity = entity?;
        access?;
        let allowed_props: &[&str] = match kind {
            ActionKind::Insert => &["set"],
            ActionKind::List => &[],
            ActionKind::Update => &["set", "id", "expected_revision"],
        };
        for key in ["set", "id", "expected_revision"] {
            if let Some(p) = s.props.get(key).filter(|_| !allowed_props.contains(&key)) {
                self.err(
                    "E_UNKNOWN_PROPERTY",
                    format!("'{key}' is not valid for {} actions", kind.as_str()),
                    p.key.span,
                    &id,
                );
                inputs_ok = false;
            }
        }
        let mut used: BTreeSet<String> = BTreeSet::new();
        let (mut id_input, mut revision_input) = (None, None);
        if kind == ActionKind::Update {
            id_input = self.input_ref(&s, "id", &inputs, &Type::Uuid);
            revision_input = self.input_ref(&s, "expected_revision", &inputs, &Type::Int);
            used.extend(id_input.iter().cloned());
            used.extend(revision_input.iter().cloned());
            if id_input.is_none() || revision_input.is_none() {
                inputs_ok = false;
            }
        }
        let set = if kind == ActionKind::List {
            Vec::new()
        } else {
            let assigns = self.set(&s, kind, entity, &inputs, extensions, &mut used);
            match assigns {
                Some(a) => a,
                None => {
                    inputs_ok = false;
                    Vec::new()
                }
            }
        };
        let env = Env {
            inputs: &inputs,
            record: (kind == ActionKind::Update).then_some(entity),
            record_root: "record",
            extensions,
        };
        let rules = match self.rules(&s, kind, &env, &mut used) {
            Some(r) => r,
            None => {
                inputs_ok = false;
                Vec::new()
            }
        };
        for i in &inputs {
            if !used.contains(&i.name) {
                self.diags.push(
                    Diagnostic::warning(
                        "W_UNUSED_INPUT",
                        format!("input '{}' is never used", i.name),
                        self.file,
                        self.spans[&i.id],
                    )
                    .node(&i.id),
                );
            }
        }
        if !inputs_ok {
            return None;
        }
        let computes = set
            .iter()
            .any(|a| matches!(&a.binding, Binding::Expr { expr } if expr.computes()))
            || rules.iter().any(|r| r.check.computes());
        let called: BTreeSet<String> = set
            .iter()
            .filter_map(|a| match &a.binding {
                Binding::Expr { expr } => Some(expr.calls()),
                _ => None,
            })
            .chain(rules.iter().map(|r| r.check.calls()))
            .flatten()
            .collect();
        let calls: Vec<&Extension> = extensions
            .iter()
            .filter(|x| called.contains(&x.name))
            .collect();
        let contract = contract(name, kind, entity, &inputs, &rules, computes, &calls);
        Some(Action {
            id,
            name: name.into(),
            kind,
            entity: entity.name.clone(),
            access: "signed_in".into(),
            inputs,
            id_input,
            revision_input,
            set,
            rules,
            contract,
        })
    }

    fn set(
        &mut self,
        s: &Scope<'a>,
        kind: ActionKind,
        entity: &Entity,
        inputs: &[Input],
        extensions: &[Extension],
        used: &mut BTreeSet<String>,
    ) -> Option<Vec<Assign>> {
        let v = self.require(s, "set")?;
        let ValueKind::Object(members) = &v.kind else {
            self.type_err(s, v, "an object of field assignments");
            return None;
        };
        let mut ok = true;
        let mut out = Vec::new();
        for (key, val) in members {
            let field_name = key.name.as_str();
            let aid = format!("{}/set/{field_name}", s.id);
            self.spans.insert(aid.clone(), val.span);
            if field_name == "id" || field_name == "revision" {
                self.err(
                    "E_RESERVED_FIELD",
                    format!("'{field_name}' is managed by the runtime and cannot be assigned"),
                    key.span,
                    &s.id,
                );
                ok = false;
                continue;
            }
            let Some(field) = entity.field(field_name) else {
                self.err(
                    "E_UNKNOWN_FIELD",
                    format!("entity {} has no field '{field_name}'", entity.name),
                    key.span,
                    &s.id,
                );
                ok = false;
                continue;
            };
            let is_owner = field_name == entity.owner_field;
            if is_owner && kind == ActionKind::Update {
                self.err(
                    "E_OWNER_REASSIGNMENT",
                    format!("update actions cannot reassign owner field '{field_name}'"),
                    key.span,
                    &s.id,
                );
                ok = false;
                continue;
            }
            let env = Env {
                inputs,
                record: (kind == ActionKind::Update).then_some(entity),
                record_root: "record",
                extensions,
            };
            let binding = match &val.kind {
                ValueKind::Reference(path) if path[0].name != "record" => {
                    let names: Vec<&str> = path.iter().map(|p| p.name.as_str()).collect();
                    match names.as_slice() {
                        ["actor", "id"] if is_owner => Some(Binding::ActorId),
                        ["actor", ..] => {
                            self.err(
                                "E_REFERENCE_SCOPE",
                                "@actor.id may only assign the owner field of an insert",
                                val.span,
                                &s.id,
                            );
                            None
                        }
                        ["input", iname] => match inputs.iter().find(|i| i.name == *iname) {
                            Some(input) if input.ty.base() != field.ty.base() => {
                                self.err(
                                    "E_TYPE",
                                    format!("input '{iname}' is {} but field '{field_name}' is {} (no implicit casts)", input.ty.base(), field.ty.base()),
                                    val.span,
                                    &s.id,
                                );
                                None
                            }
                            Some(input) => {
                                used.insert(input.name.clone());
                                Some(Binding::Input {
                                    input: input.name.clone(),
                                })
                            }
                            None => {
                                self.err(
                                    "E_UNRESOLVED",
                                    format!("unknown input '{iname}'"),
                                    val.span,
                                    &s.id,
                                );
                                None
                            }
                        },
                        ["query" | "item", ..] => {
                            self.err(
                                "E_REFERENCE_SCOPE",
                                format!("@{} is only valid inside screens", names[0]),
                                val.span,
                                &s.id,
                            );
                            None
                        }
                        _ => {
                            self.err(
                                "E_UNRESOLVED",
                                format!("cannot resolve @{}", names.join(".")),
                                val.span,
                                &s.id,
                            );
                            None
                        }
                    }
                }
                ValueKind::Reference(_)
                | ValueKind::Unary(..)
                | ValueKind::Binary(..)
                | ValueKind::Call(..) => match self.expr(s, val, &env, None, used) {
                    Some((_, ty)) if ty != field.ty.base() => {
                        self.err(
                                "E_TYPE",
                                format!(
                                    "expression is {ty} but field '{field_name}' is {} (no implicit casts)",
                                    field.ty.base()
                                ),
                                val.span,
                                &s.id,
                            );
                        None
                    }
                    other => other.map(|(expr, _)| Binding::Expr { expr }),
                },
                _ => self
                    .literal(s, val, &field.ty)
                    .map(|value| Binding::Literal { value }),
            };
            if is_owner && kind == ActionKind::Insert && binding != Some(Binding::ActorId) {
                if binding.is_some() {
                    self.err(
                        "E_OWNER_ASSIGNMENT",
                        format!("insert must assign owner field '{field_name}' from @actor.id"),
                        val.span,
                        &s.id,
                    );
                }
                ok = false;
                continue;
            }
            match binding {
                Some(binding) => out.push(Assign {
                    id: aid,
                    field: field_name.into(),
                    binding,
                }),
                None => ok = false,
            }
        }
        if kind == ActionKind::Insert && ok {
            for f in &entity.fields {
                if f.default.is_none() && !out.iter().any(|a| a.field == f.name) {
                    self.err(
                        "E_MISSING_ASSIGNMENT",
                        format!("insert must assign field '{}' (it has no default)", f.name),
                        v.span,
                        &s.id,
                    );
                    ok = false;
                }
            }
        }
        if kind == ActionKind::Update && members.is_empty() {
            self.err(
                "E_EMPTY_UPDATE",
                "update set must assign at least one field",
                v.span,
                &s.id,
            );
            ok = false;
        }
        out.sort_by(|a, b| a.field.cmp(&b.field));
        ok.then_some(out)
    }

    fn screen(
        &mut self,
        b: &'a Block,
        entities: &[Entity],
        actions: &[Action],
        action_blocks: &BTreeSet<&str>,
    ) -> Option<Screen> {
        let name = b.name.name.as_str();
        let id = self.id(&["screen", name]);
        let s = self.scope(
            id.clone(),
            b.span,
            &b.entries,
            &["route", "title", "query"],
            &["form", "list"],
            false,
        );
        let route = self.string(&s, "route", true).and_then(|(r, span)| {
            let valid_chars = r
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "/_.-".contains(c));
            let reserved = RESERVED_ROUTES
                .iter()
                .any(|p| r == *p || r.starts_with(&format!("{p}/")));
            let problem = if !r.starts_with('/') {
                Some("must be an absolute path starting with '/'")
            } else if r.contains('?') || r.contains('#') {
                Some("must not contain a query string or fragment")
            } else if r.split('/').any(|seg| seg == ".." || seg == ".") {
                Some("must not contain '.' or '..' segments")
            } else if r.contains("//") {
                Some("must not contain empty segments")
            } else if !valid_chars {
                Some("may only contain ASCII letters, digits, '/', '_', '.', '-'")
            } else if reserved {
                Some("collides with a reserved runtime path (/api, /_nari, /assets)")
            } else {
                None
            };
            match problem {
                Some(p) => {
                    self.err("E_ROUTE", format!("route '{r}' {p}"), span, &id);
                    None
                }
                None => Some(r.to_string()),
            }
        });
        let title = self.string(&s, "title", true).map(|(t, _)| t.to_string());
        let query = self.symbol(&s, "query").and_then(|(q, span)| {
            match actions.iter().find(|a| a.name == q) {
                Some(a) if a.kind == ActionKind::List => Some(a),
                Some(a) => {
                    self.err(
                        "E_KIND",
                        format!(
                            "screen query '{q}' must be a list action, not {}",
                            a.kind.as_str()
                        ),
                        span,
                        &id,
                    );
                    None
                }
                None => {
                    if !action_blocks.contains(q) {
                        self.err("E_UNRESOLVED", format!("unknown action '{q}'"), span, &id);
                    }
                    None
                }
            }
        });
        let query_entity = query.and_then(|q| entities.iter().find(|e| e.name == q.entity));
        let mut forms = Vec::new();
        let mut lists = Vec::new();
        let mut ok = true;
        for child in &s.blocks {
            match child.kind.name.as_str() {
                "form" => match self.form(&id, child, actions, action_blocks) {
                    Some(f) => forms.push(f),
                    None => ok = false,
                },
                _ => match query_entity
                    .and_then(|e| self.list(&id, child, e, actions, action_blocks))
                {
                    Some(l) => lists.push(l),
                    None => ok = false,
                },
            }
        }
        if !ok {
            return None;
        }
        Some(Screen {
            id,
            name: name.into(),
            route: route?,
            title: title?,
            query: query?.name.clone(),
            forms,
            lists,
        })
    }

    fn resolve_action<'b>(
        &mut self,
        s: &Scope<'a>,
        key: &str,
        kinds: &[ActionKind],
        actions: &'b [Action],
        action_blocks: &BTreeSet<&str>,
    ) -> Option<&'b Action> {
        let (name, span) = self.symbol(s, key)?;
        match actions.iter().find(|a| a.name == name) {
            Some(a) if kinds.contains(&a.kind) => Some(a),
            Some(a) => {
                let wanted: Vec<&str> = kinds.iter().map(|k| k.as_str()).collect();
                self.err(
                    "E_KIND",
                    format!(
                        "{key} '{name}' must reference {} {} action, not {}",
                        if kinds.len() == 1 && kinds[0] == ActionKind::Insert {
                            "an"
                        } else {
                            "a"
                        },
                        wanted.join(" or "),
                        a.kind.as_str()
                    ),
                    span,
                    &s.id,
                );
                None
            }
            None => {
                if !action_blocks.contains(name) {
                    self.err(
                        "E_UNRESOLVED",
                        format!("unknown action '{name}'"),
                        span,
                        &s.id,
                    );
                }
                None
            }
        }
    }

    fn workflow(
        &mut self,
        b: &'a Block,
        actions: &[Action],
        action_blocks: &BTreeSet<&str>,
        entities: &[Entity],
        extensions: &[Extension],
        (adapters, adapter_blocks): (&[Adapter], &BTreeSet<&str>),
    ) -> Option<Workflow> {
        let name = b.name.name.as_str();
        let id = self.id(&["workflow", name]);
        let s = self.scope(
            id.clone(),
            b.span,
            &b.entries,
            &["on", "keep_finished_days"],
            &["step"],
            false,
        );
        let keep = s
            .props
            .get("keep_finished_days")
            .map(|p| self.int_value(&s, &p.value, "keep_finished_days", 1, 3650));
        let mutating = [ActionKind::Insert, ActionKind::Update];
        let trigger = self.resolve_action(&s, "on", &mutating, actions, action_blocks);
        let event = trigger.and_then(|a| entities.iter().find(|e| e.name == a.entity));
        let blocks: Vec<&Block> = s.blocks("step").collect();
        let mut ok = true;
        if blocks.is_empty() {
            self.err(
                "E_MISSING_BLOCK",
                "a workflow needs at least one step",
                b.name.span,
                &id,
            );
            ok = false;
        }
        if blocks.len() > MAX_WORKFLOW_STEPS {
            self.err(
                "E_LIMIT",
                format!("a workflow has at most {MAX_WORKFLOW_STEPS} steps"),
                b.name.span,
                &id,
            );
            ok = false;
        }
        let mut steps = Vec::new();
        for sb in blocks {
            let sname = sb.name.name.as_str();
            let sid = format!("{id}/step/{sname}");
            let ss = self.scope(
                sid.clone(),
                sb.span,
                &sb.entries,
                &["wait_seconds", "run", "adapter", "operation", "arguments"],
                &[],
                false,
            );
            let does: Vec<&str> = ["wait_seconds", "run", "adapter"]
                .into_iter()
                .filter(|k| ss.props.contains_key(k))
                .collect();
            let stray: Vec<&str> = match does.as_slice() {
                ["wait_seconds"] => vec!["arguments", "operation"],
                ["run"] => vec!["operation"],
                _ => Vec::new(),
            };
            let mut clean = true;
            for key in stray {
                if let Some(p) = ss.props.get(key) {
                    self.err(
                        "E_UNKNOWN_PROPERTY",
                        format!("'{key}' does not belong to a step that uses {}", does[0]),
                        p.key.span,
                        &sid,
                    );
                    clean = false;
                }
            }
            let kind = match does.as_slice() {
                _ if !clean => None,
                ["wait_seconds"] => self
                    .int(&ss, "wait_seconds", 1, MAX_WAIT_SECONDS)
                    .map(|seconds| StepKind::Wait { seconds }),
                ["run"] => {
                    let target = self.resolve_action(&ss, "run", &mutating, actions, action_blocks);
                    match (target, event) {
                        (Some(target), Some(event)) => {
                            let inputs: Vec<(&str, &'static str)> = target
                                .inputs
                                .iter()
                                .map(|i| (i.name.as_str(), i.ty.base()))
                                .collect();
                            let label = format!("action '{}'", target.name);
                            self.step_arguments(&ss, &label, &inputs, event, extensions)
                                .map(|arguments| StepKind::Run {
                                    action: target.name.clone(),
                                    arguments,
                                })
                        }
                        _ => None,
                    }
                }
                ["adapter"] => {
                    let found = self.symbol(&ss, "adapter").and_then(|(n, span)| {
                        let found = adapters.iter().find(|a| a.name == n);
                        if found.is_none() && !adapter_blocks.contains(n) {
                            self.err("E_UNRESOLVED", format!("unknown adapter '{n}'"), span, &sid);
                        }
                        found
                    });
                    let op = self.symbol(&ss, "operation").and_then(|(n, span)| {
                        let a = found?;
                        let op = a.operation(n);
                        if op.is_none() {
                            self.err(
                                "E_UNRESOLVED",
                                format!("adapter '{}' has no operation '{n}'", a.name),
                                span,
                                &sid,
                            );
                        }
                        op
                    });
                    match (found, op, event) {
                        (Some(a), Some(op), Some(event)) => {
                            let inputs: Vec<(&str, &'static str)> = op
                                .inputs
                                .iter()
                                .map(|i| (i.name.as_str(), base_name(&i.ty)))
                                .collect();
                            let label = format!("operation '{}.{}'", a.name, op.name);
                            self.step_arguments(&ss, &label, &inputs, event, extensions)
                                .map(|arguments| StepKind::Send {
                                    adapter: a.name.clone(),
                                    operation: op.name.clone(),
                                    arguments,
                                })
                        }
                        _ => None,
                    }
                }
                [] => {
                    self.err(
                        "E_MISSING_PROPERTY",
                        "a step needs wait_seconds, run or adapter",
                        sb.name.span,
                        &sid,
                    );
                    None
                }
                _ => {
                    self.err(
                        "E_STEP",
                        "a step does exactly one thing: wait_seconds, run or adapter",
                        sb.name.span,
                        &sid,
                    );
                    None
                }
            };
            match kind {
                Some(kind) => steps.push(Step {
                    id: sid,
                    name: sname.into(),
                    kind,
                }),
                None => ok = false,
            }
        }
        if let Some(last) = steps
            .last()
            .filter(|s| matches!(s.kind, StepKind::Wait { .. }))
        {
            self.err(
                "E_STEP",
                "a workflow cannot end with a wait step",
                self.spans[&last.id],
                &last.id,
            );
            ok = false;
        }
        let trigger = trigger?;
        let keep = match keep {
            Some(days) => Some(days? as u32),
            None => None,
        };
        ok.then(|| {
            let mut w = Workflow {
                id,
                name: name.into(),
                on: trigger.name.clone(),
                steps,
                version: String::new(),
                keep_finished_days: None,
            }
            .versioned();
            w.keep_finished_days = keep;
            w
        })
    }

    fn step_arguments(
        &mut self,
        s: &Scope<'a>,
        target: &str,
        inputs: &[(&str, &'static str)],
        event: &Entity,
        extensions: &[Extension],
    ) -> Option<Vec<StepArgument>> {
        let v = self.require(s, "arguments")?;
        let ValueKind::Object(members) = &v.kind else {
            self.type_err(s, v, "an object of action inputs");
            return None;
        };
        let env = Env {
            inputs: &[],
            record: Some(event),
            record_root: "event",
            extensions,
        };
        let mut ok = true;
        let mut out = Vec::new();
        for (key, val) in members {
            let Some(&(input, want)) = inputs.iter().find(|(n, _)| *n == key.name) else {
                self.err(
                    "E_UNRESOLVED",
                    format!("{target} has no input '{}'", key.name),
                    key.span,
                    &s.id,
                );
                ok = false;
                continue;
            };
            let hint = (want == "UUID").then_some("UUID");
            match self.expr(s, val, &env, hint, &mut BTreeSet::new()) {
                Some((expr, ty)) if ty == want => out.push(StepArgument {
                    input: input.into(),
                    expr,
                }),
                Some((_, ty)) => {
                    self.err(
                        "E_TYPE",
                        format!(
                            "argument is {ty} but input '{input}' of {target} is {want} (no implicit casts)"
                        ),
                        val.span,
                        &s.id,
                    );
                    ok = false;
                }
                None => ok = false,
            }
        }
        for (i, _) in inputs {
            if !members.iter().any(|(k, _)| k.name == *i) {
                self.err(
                    "E_MISSING_ARGUMENT",
                    format!("step must pass input '{i}' of {target}"),
                    v.span,
                    &s.id,
                );
                ok = false;
            }
        }
        out.sort_by(|a, b| a.input.cmp(&b.input));
        ok.then_some(out)
    }

    fn workflow_cycles(&mut self, workflows: &[Workflow]) {
        let next = |action: &str| -> Vec<&str> {
            workflows
                .iter()
                .filter(|w| w.on == action)
                .flat_map(|w| w.runs().map(|(_, a, _)| a))
                .collect()
        };
        for w in workflows {
            let mut seen: BTreeSet<&str> = BTreeSet::new();
            let mut queue: Vec<&str> = w.runs().map(|(_, a, _)| a).collect();
            while let Some(a) = queue.pop() {
                if a == w.on {
                    self.err(
                        "E_CYCLE",
                        format!(
                            "workflow '{}' can start itself again: a step leads back to '{}'",
                            w.name, w.on
                        ),
                        self.spans[&format!("{}#on", w.id)],
                        &w.id,
                    );
                    break;
                }
                if seen.insert(a) {
                    queue.extend(next(a));
                }
            }
        }
    }

    fn form(
        &mut self,
        screen: &str,
        b: &'a Block,
        actions: &[Action],
        action_blocks: &BTreeSet<&str>,
    ) -> Option<Form> {
        let id = format!("{screen}/form/{}", b.name.name);
        let s = self.scope(
            id.clone(),
            b.span,
            &b.entries,
            &["submit"],
            &["input"],
            false,
        );
        let action =
            self.resolve_action(&s, "submit", &[ActionKind::Insert], actions, action_blocks);
        let mut inputs = Vec::new();
        let mut ok = true;
        for ib in s.blocks("input") {
            let iid = format!("{id}/input/{}", ib.name.name);
            let is = self.scope(
                iid.clone(),
                ib.span,
                &ib.entries,
                &["label", "placeholder"],
                &[],
                false,
            );
            if let Some(a) = action
                && a.input(&ib.name.name).is_none()
            {
                self.err(
                    "E_UNRESOLVED",
                    format!("action '{}' has no input '{}'", a.name, ib.name.name),
                    ib.name.span,
                    &iid,
                );
                ok = false;
            }
            let label = self.string(&is, "label", true);
            let placeholder = self.string(&is, "placeholder", false);
            match label {
                Some((label, _)) => inputs.push(FormInput {
                    id: iid,
                    name: ib.name.name.clone(),
                    label: label.into(),
                    placeholder: placeholder.map(|(p, _)| p.to_string()),
                }),
                None => ok = false,
            }
        }
        let action = action?;
        for i in &action.inputs {
            if !inputs.iter().any(|fi| fi.name == i.name) {
                self.err(
                    "E_MISSING_CONTROL",
                    format!(
                        "form must provide a control for input '{}' of '{}'",
                        i.name, action.name
                    ),
                    b.name.span,
                    &id,
                );
                ok = false;
            }
        }
        ok.then(|| Form {
            id,
            name: b.name.name.clone(),
            submit: action.name.clone(),
            inputs,
        })
    }

    fn list(
        &mut self,
        screen: &str,
        b: &'a Block,
        entity: &Entity,
        actions: &[Action],
        action_blocks: &BTreeSet<&str>,
    ) -> Option<ListView> {
        let id = format!("{screen}/list/{}", b.name.name);
        let s = self.scope(
            id.clone(),
            b.span,
            &b.entries,
            &["source", "fields"],
            &["button"],
            false,
        );
        let mut ok = true;
        if let Some(v) = self.require(&s, "source") {
            let is_query_items = matches!(&v.kind, ValueKind::Reference(p) if p.len() == 2 && p[0].name == "query" && p[1].name == "items");
            if !is_query_items {
                self.err(
                    "E_REFERENCE",
                    "list source must be @query.items",
                    v.span,
                    &id,
                );
                ok = false;
            }
        } else {
            ok = false;
        }
        let mut fields = Vec::new();
        match self.require(&s, "fields").map(|v| (v, &v.kind)) {
            Some((_, ValueKind::Array(items))) if !items.is_empty() => {
                for item in items {
                    match &item.kind {
                        ValueKind::Symbol(f) if entity.any_field(f).is_some() => {
                            if fields.contains(f) {
                                self.err(
                                    "E_DUPLICATE",
                                    format!("field '{f}' listed twice"),
                                    item.span,
                                    &id,
                                );
                                ok = false;
                            }
                            fields.push(f.clone());
                        }
                        ValueKind::Symbol(f) => {
                            self.err(
                                "E_UNRESOLVED",
                                format!("entity {} has no field '{f}'", entity.name),
                                item.span,
                                &id,
                            );
                            ok = false;
                        }
                        _ => {
                            self.type_err(&s, item, "a field symbol");
                            ok = false;
                        }
                    }
                }
            }
            Some((v, _)) => {
                self.type_err(&s, v, "a non-empty array of field symbols");
                ok = false;
            }
            None => ok = false,
        }
        let mut buttons = Vec::new();
        for bb in s.blocks("button") {
            match self.button(&id, bb, entity, actions, action_blocks) {
                Some(btn) => buttons.push(btn),
                None => ok = false,
            }
        }
        ok.then(|| ListView {
            id,
            name: b.name.name.clone(),
            source: "query.items".into(),
            fields,
            buttons,
        })
    }

    fn button(
        &mut self,
        list: &str,
        b: &'a Block,
        entity: &Entity,
        actions: &[Action],
        action_blocks: &BTreeSet<&str>,
    ) -> Option<Button> {
        let id = format!("{list}/button/{}", b.name.name);
        let s = self.scope(
            id.clone(),
            b.span,
            &b.entries,
            &["label", "action", "arguments"],
            &[],
            false,
        );
        let label = self.string(&s, "label", true);
        let action =
            self.resolve_action(&s, "action", &[ActionKind::Update], actions, action_blocks);
        let args_value = self.require(&s, "arguments");
        let action = action?;
        if action.entity != entity.name {
            let span = self.spans[&format!("{id}#action")];
            self.err(
                "E_KIND",
                format!(
                    "button action '{}' updates {}, but the list shows {}",
                    action.name, action.entity, entity.name
                ),
                span,
                &id,
            );
            return None;
        }
        let v = args_value?;
        let ValueKind::Object(members) = &v.kind else {
            self.type_err(&s, v, "an object of argument bindings");
            return None;
        };
        let mut ok = true;
        let mut arguments = Vec::new();
        for (key, val) in members {
            let Some(input) = action.input(&key.name) else {
                self.err(
                    "E_UNRESOLVED",
                    format!("action '{}' has no input '{}'", action.name, key.name),
                    key.span,
                    &id,
                );
                ok = false;
                continue;
            };
            let binding = match &val.kind {
                ValueKind::Reference(path) => {
                    let names: Vec<&str> = path.iter().map(|p| p.name.as_str()).collect();
                    match names.as_slice() {
                        ["item", f] => match entity.any_field(f) {
                            Some(field) if field.ty.base() == input.ty.base() => {
                                Some(ArgBinding::Item {
                                    field: f.to_string(),
                                })
                            }
                            Some(field) => {
                                self.err(
                                    "E_TYPE",
                                    format!(
                                        "@item.{f} is {} but input '{}' is {}",
                                        field.ty.base(),
                                        input.name,
                                        input.ty.base()
                                    ),
                                    val.span,
                                    &id,
                                );
                                None
                            }
                            None => {
                                self.err(
                                    "E_UNRESOLVED",
                                    format!("entity {} has no field '{f}'", entity.name),
                                    val.span,
                                    &id,
                                );
                                None
                            }
                        },
                        [root, ..] => {
                            self.err(
                                "E_REFERENCE_SCOPE",
                                format!(
                                    "button arguments may only reference @item fields, not @{root}"
                                ),
                                val.span,
                                &id,
                            );
                            None
                        }
                        [] => None,
                    }
                }
                _ => self
                    .literal(&s, val, &input.ty)
                    .map(|value| ArgBinding::Literal { value }),
            };
            match binding {
                Some(binding) => arguments.push(Argument {
                    input: input.name.clone(),
                    binding,
                }),
                None => ok = false,
            }
        }
        for i in &action.inputs {
            if !members.iter().any(|(k, _)| k.name == i.name) {
                self.err(
                    "E_MISSING_ARGUMENT",
                    format!("button must bind input '{}' of '{}'", i.name, action.name),
                    v.span,
                    &id,
                );
                ok = false;
            }
        }
        arguments.sort_by(|a, b| a.input.cmp(&b.input));
        let (label, _) = label?;
        ok.then(|| Button {
            id,
            name: b.name.name.clone(),
            label: label.into(),
            action: action.name.clone(),
            arguments,
        })
    }

    fn runtime(&mut self, b: &'a Block) -> Option<Runtime> {
        let id = self.id(&["runtime", &b.name.name]);
        let s = self.scope(
            id.clone(),
            b.span,
            &b.entries,
            &[
                "bind",
                "port",
                "database",
                "request_limit_bytes",
                "request_timeout_ms",
            ],
            &[],
            false,
        );
        let bind = self.string(&s, "bind", true).and_then(|(v, span)| {
            if v == "127.0.0.1" {
                Some(v.to_string())
            } else {
                self.err(
                    "E_VALUE",
                    format!("bind '{v}' is not allowed; Imanari 0.1 binds only to 127.0.0.1"),
                    span,
                    &id,
                );
                None
            }
        });
        let port = self.int(&s, "port", 1024, 65535);
        let database =
            self.string(&s, "database", true)
                .and_then(|(v, span)| match database_problem(v) {
                    Some(p) => {
                        self.err("E_PATH", format!("database '{v}' {p}"), span, &id);
                        None
                    }
                    None => Some(v.to_string()),
                });
        let limit = self.int(&s, "request_limit_bytes", 1, 65_536);
        let timeout = self.int(&s, "request_timeout_ms", 100, 30_000);
        Some(Runtime {
            id,
            name: b.name.name.clone(),
            bind: bind?,
            port: port? as u16,
            database: database?,
            request_limit_bytes: limit? as u32,
            request_timeout_ms: timeout? as u32,
        })
    }

    fn recovery(&mut self, b: &'a Block) -> Option<Recovery> {
        let id = self.id(&["recovery", &b.name.name]);
        let s = self.scope(
            id.clone(),
            b.span,
            &b.entries,
            &[
                "target",
                "max_restarts",
                "window_seconds",
                "backoff_ms",
                "after_exhaustion",
            ],
            &[],
            false,
        );
        let target = self.one_of(
            &s,
            "target",
            &["backend"],
            &["frontend", "database", "worker", "queue"],
        );
        let max = self.int(&s, "max_restarts", 0, 10);
        let window = self.int(&s, "window_seconds", 1, 3600);
        let backoff = self.require(&s, "backoff_ms").and_then(|v| {
            let ValueKind::Array(items) = &v.kind else {
                self.type_err(&s, v, "an array of integers");
                return None;
            };
            let vals: Vec<Option<i64>> = items
                .iter()
                .map(|i| self.int_value(&s, i, "backoff_ms", 0, 60_000))
                .collect();
            let vals: Option<Vec<u32>> = vals.into_iter().map(|v| v.map(|n| n as u32)).collect();
            if let (Some(vals), Some(max)) = (&vals, max)
                && vals.len() as i64 != max
            {
                self.err(
                    "E_RANGE",
                    format!(
                        "backoff_ms has {} entries but max_restarts is {max}",
                        vals.len()
                    ),
                    v.span,
                    &id,
                );
                return None;
            }
            vals
        });
        let after = self.one_of(
            &s,
            "after_exhaustion",
            &["stop"],
            &["rollback", "failover", "scale", "restart_forever"],
        );
        Some(Recovery {
            id,
            name: b.name.name.clone(),
            target: target?.into(),
            max_restarts: max? as u32,
            window_seconds: window? as u32,
            backoff_ms: backoff?,
            after_exhaustion: after?.into(),
        })
    }

    fn remedy(
        &mut self,
        b: &'a Block,
        adapters: &[Adapter],
        adapter_blocks: &BTreeSet<&str>,
    ) -> Option<Remedy> {
        let id = self.id(&["remedy", &b.name.name]);
        let s = self.scope(
            id.clone(),
            b.span,
            &b.entries,
            &[
                "on",
                "adapter",
                "operation",
                "max_uses",
                "window_seconds",
                "verify_seconds",
                "compensation",
            ],
            &[],
            false,
        );
        let on = self.require(&s, "on").and_then(|v| {
            let ValueKind::Array(items) = &v.kind else {
                self.type_err(&s, v, "an array of failure classes");
                return None;
            };
            let mut out: Vec<String> = Vec::new();
            let mut ok = !items.is_empty();
            if items.is_empty() {
                self.err(
                    "E_VALUE",
                    "on needs at least one failure class",
                    v.span,
                    &id,
                );
            }
            for item in items {
                match &item.kind {
                    ValueKind::Symbol(c) if FAILURE_CLASSES.contains(&c.as_str()) => {
                        if out.contains(c) {
                            self.err("E_DUPLICATE", format!("'{c}' listed twice"), item.span, &id);
                            ok = false;
                        } else {
                            out.push(c.clone());
                        }
                    }
                    ValueKind::Symbol(c) => {
                        self.err(
                            "E_VALUE",
                            format!(
                                "invalid failure class '{c}' (expected one of: {})",
                                FAILURE_CLASSES.join(", ")
                            ),
                            item.span,
                            &id,
                        );
                        ok = false;
                    }
                    _ => {
                        self.type_err(&s, item, "a failure class symbol");
                        ok = false;
                    }
                }
            }
            out.sort();
            ok.then_some(out)
        });
        let adapter = self.symbol(&s, "adapter").and_then(|(n, span)| {
            let found = adapters.iter().find(|a| a.name == n);
            if found.is_none() && !adapter_blocks.contains(n) {
                self.err("E_UNRESOLVED", format!("unknown adapter '{n}'"), span, &id);
            }
            found
        });
        let operation = self.symbol(&s, "operation").and_then(|(n, span)| {
            let a = adapter?;
            let Some(op) = a.operation(n) else {
                self.err(
                    "E_UNRESOLVED",
                    format!("adapter '{}' has no operation '{n}'", a.name),
                    span,
                    &id,
                );
                return None;
            };
            if !op.inputs.is_empty() {
                self.err(
                    "E_UNSUPPORTED_FEATURE",
                    format!(
                        "operation '{}.{n}' declares inputs; a remedy has no event to fill them from, so it can only call an operation without inputs",
                        a.name
                    ),
                    span,
                    &id,
                );
                return None;
            }
            Some(op)
        });
        let uses = self.int(&s, "max_uses", 1, 10);
        let window = self.int(&s, "window_seconds", 1, 86_400);
        let verify = self.int(&s, "verify_seconds", 1, 3600);
        let compensation = self.one_of(&s, "compensation", &["none"], &["automatic", "manual"]);
        Some(Remedy {
            id,
            name: b.name.name.clone(),
            on: on?,
            adapter: adapter?.name.clone(),
            operation: operation?.name.clone(),
            max_uses: uses? as u32,
            window_seconds: window? as u32,
            verify_seconds: verify? as u32,
            compensation: compensation?.into(),
        })
    }

    fn mobile(&mut self, b: &'a Block, actions: &[Action]) -> Option<Mobile> {
        let id = self.id(&["mobile", &b.name.name]);
        let s = self.scope(
            id.clone(),
            b.span,
            &b.entries,
            &["contract_version", "min_client_version"],
            &["offline", "cache"],
            false,
        );
        let mut cache: Vec<Cache> = Vec::new();
        let mut cache_ok = true;
        for o in s.blocks("cache") {
            let name = &o.name.name;
            let oid = self.id(&["mobile", &b.name.name, "cache", name]);
            let os = self.scope(
                oid.clone(),
                o.span,
                &o.entries,
                &["max_age_seconds"],
                &[],
                false,
            );
            let problem = match actions.iter().find(|a| &a.name == name) {
                None => Some(("E_UNRESOLVED", format!("unknown action '{name}'"))),
                Some(a) if a.kind != ActionKind::List => Some((
                    "E_KIND",
                    format!("'{name}' changes data; only list actions can be cached"),
                )),
                Some(_) if cache.iter().any(|x| &x.action == name) => Some((
                    "E_DUPLICATE",
                    format!("action '{name}' already has a cache policy"),
                )),
                Some(_) => None,
            };
            if let Some((code, message)) = problem {
                self.err(code, message, o.name.span, &oid);
                cache_ok = false;
            }
            match self.int(&os, "max_age_seconds", 60, 2_592_000) {
                Some(max_age) => cache.push(Cache {
                    id: oid,
                    action: name.clone(),
                    max_age_seconds: max_age as u32,
                }),
                None => cache_ok = false,
            }
        }
        cache.sort_by(|a, b| a.action.cmp(&b.action));
        let mut offline: Vec<Offline> = Vec::new();
        let mut ok = true;
        for o in s.blocks("offline") {
            let name = &o.name.name;
            let oid = self.id(&["mobile", &b.name.name, "offline", name]);
            let os = self.scope(
                oid.clone(),
                o.span,
                &o.entries,
                &["max_queued", "max_age_seconds", "on_conflict"],
                &[],
                false,
            );
            match actions.iter().find(|a| &a.name == name) {
                None => {
                    self.err(
                        "E_UNRESOLVED",
                        format!("unknown action '{name}'"),
                        o.name.span,
                        &oid,
                    );
                    ok = false;
                }
                Some(a) if a.kind == ActionKind::List => {
                    self.err(
                        "E_KIND",
                        format!(
                            "'{name}' is a list action; only actions that change data can wait in an offline queue"
                        ),
                        o.name.span,
                        &oid,
                    );
                    ok = false;
                }
                Some(_) if offline.iter().any(|x| &x.action == name) => {
                    self.err(
                        "E_DUPLICATE",
                        format!("action '{name}' already has an offline policy"),
                        o.name.span,
                        &oid,
                    );
                    ok = false;
                }
                Some(_) => {}
            }
            let max_queued = self.int(&os, "max_queued", 1, 1000);
            let max_age = self.int(&os, "max_age_seconds", 60, 2_592_000);
            let conflict = self.one_of(&os, "on_conflict", &["discard"], &["overwrite", "merge"]);
            match (max_queued, max_age, conflict) {
                (Some(max_queued), Some(max_age), Some(conflict)) => offline.push(Offline {
                    id: oid,
                    action: name.clone(),
                    max_queued: max_queued as u32,
                    max_age_seconds: max_age as u32,
                    on_conflict: conflict.to_string(),
                }),
                _ => ok = false,
            }
        }
        offline.sort_by(|a, b| a.action.cmp(&b.action));
        let version = self.int(&s, "contract_version", 1, 100_000);
        let oldest = self.int(&s, "min_client_version", 1, 100_000);
        if let (Some(version), Some(oldest)) = (version, oldest)
            && oldest > version
        {
            self.err(
                "E_RANGE",
                format!("min_client_version = {oldest} is above contract_version = {version}"),
                b.span,
                &id,
            );
            return None;
        }
        Some(Mobile {
            id,
            name: b.name.name.clone(),
            contract_version: version? as u32,
            min_client_version: oldest? as u32,
            offline: ok.then_some(offline)?,
            cache: cache_ok.then_some(cache)?,
        })
    }

    fn canary(&mut self, b: &'a Block) -> Option<Canary> {
        let id = self.id(&["canary", &b.name.name]);
        let s = self.scope(
            id.clone(),
            b.span,
            &b.entries,
            &[
                "traffic_percent",
                "window_seconds",
                "min_requests",
                "max_server_error_increase",
                "max_rejection_increase",
                "max_latency_ratio_percent",
            ],
            &[],
            false,
        );
        let traffic = self.int(&s, "traffic_percent", 1, 50);
        let window = self.int(&s, "window_seconds", 5, 3600);
        let requests = self.int(&s, "min_requests", 1, 1_000_000);
        let errors = self.int(&s, "max_server_error_increase", 0, 100);
        let rejections = self.int(&s, "max_rejection_increase", 0, 100);
        let latency = self.int(&s, "max_latency_ratio_percent", 100, 1000);
        Some(Canary {
            id,
            name: b.name.name.clone(),
            traffic_percent: traffic? as u32,
            window_seconds: window? as u32,
            min_requests: requests? as u32,
            max_server_error_increase: errors? as u32,
            max_rejection_increase: rejections? as u32,
            max_latency_ratio_percent: latency? as u32,
        })
    }

    fn repair(
        &mut self,
        b: &'a Block,
        actions: &[Action],
        action_blocks: &BTreeSet<&str>,
    ) -> Option<Repair> {
        let id = self.id(&["repair", &b.name.name]);
        let s = self.scope(
            id.clone(),
            b.span,
            &b.entries,
            &[
                "mode",
                "max_attempts",
                "editable_actions",
                "automatic_release",
            ],
            &[],
            false,
        );
        let mode = self.one_of(
            &s,
            "mode",
            &["isolated"],
            &["in_place", "production", "live"],
        );
        let attempts = self.int(&s, "max_attempts", 0, 3);
        let editable = self.require(&s, "editable_actions").and_then(|v| {
            let ValueKind::Array(items) = &v.kind else {
                self.type_err(&s, v, "an array of action symbols");
                return None;
            };
            let mut out: Vec<String> = Vec::new();
            let mut ok = true;
            for item in items {
                let ValueKind::Symbol(name) = &item.kind else {
                    self.type_err(&s, item, "an action symbol");
                    ok = false;
                    continue;
                };
                match actions.iter().find(|a| &a.name == name) {
                    Some(a) if a.kind == ActionKind::List => {
                        self.err(
                            "E_KIND",
                            format!("'{name}' is a list action and has no editable set bindings"),
                            item.span,
                            &id,
                        );
                        ok = false;
                    }
                    Some(_) if out.contains(name) => {
                        self.err(
                            "E_DUPLICATE",
                            format!("'{name}' listed twice"),
                            item.span,
                            &id,
                        );
                        ok = false;
                    }
                    Some(_) => out.push(name.clone()),
                    None => {
                        if !action_blocks.contains(name.as_str()) {
                            self.err(
                                "E_UNRESOLVED",
                                format!("unknown action '{name}'"),
                                item.span,
                                &id,
                            );
                        }
                        ok = false;
                    }
                }
            }
            out.sort();
            ok.then_some(out)
        });
        let release = self.require(&s, "automatic_release").and_then(|v| match v.kind {
            ValueKind::Bool(false) => Some(false),
            ValueKind::Bool(true)
                if attempts.is_some_and(|n| n > 0)
                    && editable.as_ref().is_some_and(|e| !e.is_empty()) =>
            {
                Some(true)
            }
            ValueKind::Bool(true) => {
                if attempts.is_some() && editable.is_some() {
                    self.err(
                        "E_VALUE",
                        "automatic_release = true needs max_attempts of at least 1 and at least one editable action",
                        v.span,
                        &id,
                    );
                }
                None
            }
            _ => {
                self.type_err(&s, v, "true or false");
                None
            }
        });
        Some(Repair {
            id,
            name: b.name.name.clone(),
            mode: mode?.into(),
            max_attempts: attempts? as u32,
            editable_actions: editable?,
            automatic_release: release?,
        })
    }
}

fn database_problem(v: &str) -> Option<&'static str> {
    let Some(rest) = v.strip_prefix(".nari/") else {
        return Some("must be a relative path under .nari/");
    };
    let parts: Vec<&str> = rest.split('/').collect();
    if rest.is_empty()
        || parts
            .iter()
            .any(|p| p.is_empty() || *p == "." || *p == "..")
    {
        return Some("must not contain empty, '.' or '..' segments");
    }
    if !rest
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "/_.-".contains(c))
    {
        return Some("may only contain ASCII letters, digits, '/', '_', '.', '-'");
    }
    if RESERVED_DB_DIRS.contains(&parts[0]) {
        return Some("collides with a reserved .nari artifact path");
    }
    None
}

fn contract(
    name: &str,
    kind: ActionKind,
    entity: &Entity,
    inputs: &[Input],
    rules: &[Rule],
    computes: bool,
    calls: &[&Extension],
) -> Contract {
    let mut ins: BTreeMap<String, String> = inputs
        .iter()
        .map(|i| (i.name.clone(), i.ty.describe()))
        .collect();
    let mut errors = vec![
        "400 INVALID_INPUT",
        "401 UNAUTHENTICATED",
        "403 FORBIDDEN",
        "413 PAYLOAD_TOO_LARGE",
        "429 RATE_LIMITED",
        "500 INTERNAL",
        "503 UNAVAILABLE",
    ];
    let (output, effects) = match kind {
        ActionKind::List => {
            ins.insert("limit".into(), "Int[1..100] = 50 (transport)".into());
            ins.insert("after".into(), "UUID? (transport cursor)".into());
            (
                format!("{{items: [{}], next_cursor: UUID?}}", entity.name),
                vec![format!("reads:{} owner=actor", entity.name)],
            )
        }
        ActionKind::Insert => {
            errors.push("409 IDEMPOTENCY_CONFLICT");
            (
                entity.name.clone(),
                vec![format!("inserts:{} owner=actor", entity.name)],
            )
        }
        ActionKind::Update => {
            errors.extend([
                "404 NOT_FOUND",
                "409 IDEMPOTENCY_CONFLICT",
                "409 REVISION_CONFLICT",
            ]);
            (
                entity.name.clone(),
                vec![format!(
                    "updates:{} owner=actor revision=checked",
                    entity.name
                )],
            )
        }
    };
    if !rules.is_empty() {
        errors.push("422 RULE_FAILED");
    }
    if computes {
        errors.push("422 OUT_OF_RANGE");
    }
    if !calls.is_empty() {
        errors.push("500 EXTENSION_FAILED");
    }
    errors.sort();
    let mut effects = effects;
    for x in calls {
        effects.push(match x.native() {
            true => format!("calls:{} isolation=native trust=in_process", x.name),
            false => format!("calls:{} isolation=wasm", x.name),
        });
    }
    Contract {
        transport: format!("POST /api/actions/{name}"),
        inputs: ins,
        output,
        errors: errors.into_iter().map(String::from).collect(),
        rules: rules
            .iter()
            .map(|r| (r.name.clone(), r.message.clone()))
            .collect(),
        effects,
        requires_idempotency_key: kind.mutates(),
    }
}

pub fn build_graph(app: &App) -> Graph {
    let mut nodes: BTreeMap<String, String> = BTreeMap::new();
    let mut edges: BTreeSet<Edge> = BTreeSet::new();
    let mut edge = |from: &str, role: &str, to: &str| {
        edges.insert(Edge {
            from: from.into(),
            role: role.into(),
            to: to.into(),
        });
    };
    let mut node = |id: &str, kind: &str| {
        nodes.insert(id.into(), kind.into());
    };
    let artifact = |name: &str| format!("{}/artifact/{name}", app.name);
    let (backend, web, database) = (artifact("backend"), artifact("web"), artifact("database"));
    node(&app.id, "app");
    node(&backend, "artifact");
    node(&web, "artifact");
    node(&database, "artifact");
    node(&app.identity.id, "identity");
    node(&app.runtime.id, "runtime");
    node(&app.recovery.id, "recovery");
    node(&app.repair.id, "repair");
    if let Some(c) = &app.canary {
        node(&c.id, "canary");
    }
    for x in &app.extensions {
        node(&x.id, "extension");
        edge(&x.id, "compiled_into", &backend);
    }
    let extension_id = |name: &str| format!("{}/extension/{name}", app.name);
    for e in &app.entities {
        node(&e.id, "entity");
        edge(&e.id, "stored_in", &database);
        for f in e.implicit_fields.iter().chain(&e.fields) {
            node(&f.id, "field");
            edge(&e.id, "has_field", &f.id);
        }
        edge(
            &e.id,
            "owned_by",
            &format!("{}/field/{}", e.id, e.owner_field),
        );
    }
    for a in &app.actions {
        let ent = app.action_entity(a);
        node(&a.id, "action");
        edge(&a.id, "compiled_into", &backend);
        edge(&app.identity.id, "authenticates", &a.id);
        let role = if a.kind.mutates() { "writes" } else { "reads" };
        edge(&a.id, role, &ent.id);
        edge(
            &a.id,
            "scoped_by",
            &format!("{}/field/{}", ent.id, ent.owner_field),
        );
        for i in &a.inputs {
            node(&i.id, "input");
            edge(&a.id, "has_input", &i.id);
        }
        for s in &a.set {
            node(&s.id, "assignment");
            edge(&a.id, "has_assignment", &s.id);
            edge(&s.id, "assigns", &format!("{}/field/{}", ent.id, s.field));
            match &s.binding {
                Binding::Input { input } => {
                    edge(&s.id, "reads_input", &format!("{}/input/{input}", a.id));
                }
                Binding::Expr { expr } => {
                    for input in expr.inputs() {
                        edge(&s.id, "reads_input", &format!("{}/input/{input}", a.id));
                    }
                    for f in expr.record_fields() {
                        edge(&s.id, "reads_field", &format!("{}/field/{f}", ent.id));
                    }
                    for x in expr.calls() {
                        edge(&s.id, "calls", &extension_id(&x));
                    }
                }
                _ => {}
            }
        }
        for r in &a.rules {
            node(&r.id, "rule");
            edge(&a.id, "has_rule", &r.id);
            for input in r.check.inputs() {
                edge(&r.id, "reads_input", &format!("{}/input/{input}", a.id));
            }
            for f in r.check.record_fields() {
                edge(&r.id, "reads_field", &format!("{}/field/{f}", ent.id));
            }
            for x in r.check.calls() {
                edge(&r.id, "calls", &extension_id(&x));
            }
        }
        if let Some(i) = &a.id_input {
            edge(&a.id, "selects_by", &format!("{}/input/{i}", a.id));
        }
        if let Some(i) = &a.revision_input {
            edge(&a.id, "checks_revision", &format!("{}/input/{i}", a.id));
        }
    }
    let action_id = |name: &str| format!("{}/action/{name}", app.name);
    for a in &app.adapters {
        node(&a.id, "adapter");
        edge(&a.id, "compiled_into", &backend);
        for op in &a.operations {
            node(&op.id, "operation");
            edge(&a.id, "has_operation", &op.id);
        }
    }
    for w in &app.workflows {
        node(&w.id, "workflow");
        edge(&w.id, "compiled_into", &backend);
        edge(&action_id(&w.on), "starts", &w.id);
        let event = app
            .action(&w.on)
            .map(|a| format!("{}/entity/{}", app.name, a.entity))
            .unwrap_or_default();
        for step in &w.steps {
            node(&step.id, "step");
            edge(&w.id, "has_step", &step.id);
            let target = match &step.kind {
                StepKind::Wait { .. } => continue,
                StepKind::Run { action, .. } => {
                    edge(&step.id, "runs", &action_id(action));
                    action_id(action)
                }
                StepKind::Send {
                    adapter, operation, ..
                } => {
                    let op = format!("{}/adapter/{adapter}/operation/{operation}", app.name);
                    edge(&step.id, "sends", &op);
                    op
                }
            };
            for arg in step.kind.arguments() {
                edge(&step.id, "binds", &format!("{target}/input/{}", arg.input));
                for f in arg.expr.record_fields() {
                    edge(&step.id, "reads_field", &format!("{event}/field/{f}"));
                }
                for x in arg.expr.calls() {
                    edge(&step.id, "calls", &extension_id(&x));
                }
            }
        }
    }
    for s in &app.screens {
        node(&s.id, "screen");
        edge(&s.id, "compiled_into", &web);
        edge(&s.id, "queries", &action_id(&s.query));
        for f in &s.forms {
            node(&f.id, "form");
            edge(&s.id, "contains", &f.id);
            edge(&f.id, "submits", &action_id(&f.submit));
            for i in &f.inputs {
                node(&i.id, "control");
                edge(&f.id, "contains", &i.id);
                edge(
                    &i.id,
                    "controls",
                    &format!("{}/input/{}", action_id(&f.submit), i.name),
                );
            }
        }
        let entity = app
            .action(&s.query)
            .map(|q| format!("{}/entity/{}", app.name, q.entity))
            .unwrap_or_default();
        for l in &s.lists {
            node(&l.id, "list");
            edge(&s.id, "contains", &l.id);
            for f in &l.fields {
                edge(&l.id, "displays", &format!("{entity}/field/{f}"));
            }
            for b in &l.buttons {
                node(&b.id, "button");
                edge(&l.id, "contains", &b.id);
                edge(&b.id, "invokes", &action_id(&b.action));
                for arg in &b.arguments {
                    let target = format!("{}/input/{}", action_id(&b.action), arg.input);
                    edge(&b.id, "binds", &target);
                    if let ArgBinding::Item { field } = &arg.binding {
                        edge(&b.id, "passes", &format!("{entity}/field/{field}"));
                    }
                }
            }
        }
    }
    for target in [&backend, &web, &database] {
        edge(&app.runtime.id, "configures", target);
    }
    edge(&app.identity.id, "configures", &backend);
    edge(&app.recovery.id, "recovers", &backend);
    if let Some(c) = &app.canary {
        edge(&c.id, "gates", &backend);
    }
    if let Some(m) = &app.mobile {
        node(&m.id, "mobile");
        edge(&m.id, "versions", &backend);
        for o in &m.offline {
            node(&o.id, "offline");
            edge(&m.id, "contains", &o.id);
            if let Some(a) = app.action(&o.action) {
                edge(&o.id, "queues", &a.id);
            }
        }
        for c in &m.cache {
            node(&c.id, "cache");
            edge(&m.id, "contains", &c.id);
            if let Some(a) = app.action(&c.action) {
                edge(&c.id, "caches", &a.id);
            }
        }
    }
    for r in &app.remedies {
        node(&r.id, "remedy");
        edge(&r.id, "recovers", &backend);
        if let Some(op) = app
            .adapter(&r.adapter)
            .and_then(|a| a.operation(&r.operation))
        {
            edge(&r.id, "sends", &op.id);
        }
    }
    for a in &app.repair.editable_actions {
        edge(&app.repair.id, "may_edit", &action_id(a));
    }
    Graph {
        nodes: nodes
            .into_iter()
            .map(|(id, kind)| Node { id, kind })
            .collect(),
        edges: edges.into_iter().collect(),
    }
}

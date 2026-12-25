use crate::ir::{
    self, Action, ActionKind, App, Assign, Binding, Compiled, Entity, Expr, Extension, Field,
    Literal, StepKind, Type, Workflow,
};
use crate::syntax::{BinaryOp, UnaryOp};
use imanari_runtime as rt;
use serde_json::{Value as Json, json};
use std::collections::BTreeMap;

pub struct Generated {
    pub files: BTreeMap<String, String>,
    pub regions: Vec<Region>,
    pub schema_fingerprint: String,
}

#[derive(Clone, Debug)]
pub struct Region {
    pub start_line: usize,
    pub end_line: usize,
    pub node: String,
}

pub const APP_JS: &str = include_str!("web/app.js");
pub const APP_CSS: &str = include_str!("web/app.css");

fn rs(s: &str) -> String {
    format!("{s:?}")
}

fn q(ident: &str) -> String {
    rt::quote(ident)
}

fn table(e: &Entity) -> String {
    rt::table(&e.name)
}

fn columns(e: &Entity) -> Vec<&Field> {
    e.implicit_fields.iter().chain(&e.fields).collect()
}

fn column_list(e: &Entity) -> String {
    columns(e)
        .iter()
        .map(|f| q(&f.name))
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn schema_shape(app: &App) -> Vec<rt::EntityShape> {
    app.entities
        .iter()
        .map(|e| rt::EntityShape {
            name: e.name.clone(),
            owner: e.owner_field.clone(),
            fields: e
                .fields
                .iter()
                .map(|f| rt::FieldShape {
                    name: f.name.clone(),
                    ty: ir::to_json(&f.ty),
                    default: f.default.as_ref().map(Literal::to_json),
                })
                .collect(),
        })
        .collect()
}

pub fn schema(app: &App) -> (Vec<String>, String) {
    let stmts: Vec<String> = schema_shape(app)
        .iter()
        .flat_map(|e| rt::entity_ddl(e, rt::Dialect::Sqlite))
        .collect();
    let shapes: Vec<Json> = app
        .entities
        .iter()
        .map(|e| {
            let fields: Vec<Json> = e
                .fields
                .iter()
                .map(|f| json!({ "name": f.name, "type": ir::to_json(&f.ty) }))
                .collect();
            json!({ "name": e.name, "owner": e.owner_field, "fields": fields })
        })
        .collect();
    let fingerprint = ir::sha256_hex(
        format!(
            "{}\n{}",
            stmts.join(";\n"),
            ir::canonical_compact(&Json::Array(shapes))
        )
        .as_bytes(),
    );
    (stmts, fingerprint)
}

struct Emitter {
    out: String,
    line: usize,
    regions: Vec<Region>,
}

impl Emitter {
    fn line(&mut self, indent: usize, s: &str) {
        for _ in 0..indent {
            self.out.push_str("    ");
        }
        self.out.push_str(s);
        self.out.push('\n');
        self.line += 1;
    }

    fn region(&mut self, node: &str, f: impl FnOnce(&mut Emitter)) {
        let start = self.line + 1;
        f(self);
        self.regions.push(Region {
            start_line: start,
            end_line: self.line,
            node: node.into(),
        });
    }
}

fn literal_bind(l: &Literal) -> String {
    match l {
        Literal::Text(s) | Literal::Uuid(s) => rs(s),
        Literal::Bool(b) => format!("{}i64", i64::from(*b)),
        Literal::Int(n) => format!("{n}i64"),
    }
}

fn input_reader(i: &ir::Input) -> String {
    let name = rs(&i.name);
    match &i.ty {
        Type::Text {
            min_length,
            max_length,
        } => format!("input.text({name}, {min_length}, {max_length})?"),
        Type::Bool => format!("input.boolean({name})?"),
        Type::Uuid => format!("input.uuid({name})?"),
        Type::Int => format!("input.int({name})?"),
    }
}

fn input_bind(i: &ir::Input, var: &str) -> String {
    match &i.ty {
        Type::Bool => format!("i64::from({var})"),
        Type::Int => var.to_string(),
        _ => format!("{var}.clone()"),
    }
}

type Vars<'a> = BTreeMap<&'a str, String>;

fn expr_base(e: &Expr, a: &Action, ent: &Entity) -> &'static str {
    match e {
        Expr::Literal { value } => match value {
            Literal::Text(_) => "Text",
            Literal::Uuid(_) => "UUID",
            Literal::Bool(_) => "Bool",
            Literal::Int(_) => "Int",
        },
        Expr::Input { input } => a.input(input).expect("validated input").ty.base(),
        Expr::Record { field } => ent.any_field(field).expect("validated field").ty.base(),
        Expr::Unary { op, .. } => match op {
            UnaryOp::Not => "Bool",
            UnaryOp::Neg => "Int",
        },
        Expr::Binary { op, .. } => match arithmetic(*op) {
            Some(_) => "Int",
            None => "Bool",
        },
        Expr::Call { returns, .. } => ir::base_name(returns),
    }
}

fn arithmetic(op: BinaryOp) -> Option<&'static str> {
    match op {
        BinaryOp::Add => Some("int_add"),
        BinaryOp::Sub => Some("int_sub"),
        BinaryOp::Mul => Some("int_mul"),
        _ => None,
    }
}

fn operand_rs(e: &Expr, a: &Action, ent: &Entity, vars: &Vars) -> String {
    let code = expr_rs(e, a, ent, vars);
    match e {
        Expr::Binary { op, .. } if arithmetic(*op).is_none() => format!("({code})"),
        _ => code,
    }
}

fn expr_rs(e: &Expr, a: &Action, ent: &Entity, vars: &Vars) -> String {
    let text = matches!(expr_base(e, a, ent), "Text" | "UUID");
    match e {
        Expr::Literal { value } => match value {
            Literal::Text(s) | Literal::Uuid(s) => rs(s),
            Literal::Bool(b) => b.to_string(),
            Literal::Int(n) => format!("{n}i64"),
        },
        Expr::Input { input } if text => format!("{}.as_str()", vars[input.as_str()]),
        Expr::Input { input } => vars[input.as_str()].clone(),
        Expr::Record { field } => {
            let reader = match expr_base(e, a, ent) {
                "Int" => "rec_int",
                "Bool" => "rec_bool",
                _ => "rec_text",
            };
            format!("rt::{reader}(&rec, {})?", rs(field))
        }
        Expr::Unary { op, arg } => match op {
            UnaryOp::Not => format!("!{}", operand_rs(arg, a, ent, vars)),
            UnaryOp::Neg => format!("rt::int_neg({})?", expr_rs(arg, a, ent, vars)),
        },
        Expr::Binary { op, left, right } => match arithmetic(*op) {
            Some(f) => format!(
                "rt::{f}({}, {})?",
                expr_rs(left, a, ent, vars),
                expr_rs(right, a, ent, vars)
            ),
            None => format!(
                "{} {} {}",
                operand_rs(left, a, ent, vars),
                op.symbol(),
                operand_rs(right, a, ent, vars)
            ),
        },
        Expr::Call {
            extension, args, ..
        } => {
            let args: Vec<String> = args
                .iter()
                .map(|x| {
                    let code = expr_rs(x, a, ent, vars);
                    match x {
                        Expr::Call { returns, .. } if returns == "Text" || returns == "UUID" => {
                            format!("&{code}")
                        }
                        _ => code,
                    }
                })
                .collect();
            format!("ext_{extension}({})?", args.join(", "))
        }
    }
}

fn rust_type(ty: &str) -> &'static str {
    match ty {
        "Text" | "UUID" => "String",
        "Bool" => "bool",
        _ => "i64",
    }
}

fn param_type(ty: &str) -> &'static str {
    match ty {
        "Text" | "UUID" => "&str",
        "Bool" => "bool",
        _ => "i64",
    }
}

fn extension_fn(e: &mut Emitter, x: &Extension) {
    let params: Vec<String> = x
        .inputs
        .iter()
        .enumerate()
        .map(|(i, p)| format!("a{i}: {}", param_type(&p.ty)))
        .collect();
    let upper = x.name.to_uppercase();
    if !x.native() {
        e.line(
            0,
            &format!(
                "static EXT_{upper}: rt::wasm::Wasm = rt::wasm::Wasm::new({}, include_bytes!({}));",
                rs(&x.name),
                rs(&format!("../../ext/{}.wasm", x.name))
            ),
        );
    }
    e.line(
        0,
        &format!(
            "fn ext_{}({}) -> Result<{}, rt::ApiError> {{",
            x.name,
            params.join(", "),
            rust_type(&x.returns)
        ),
    );
    if x.native() {
        let mut args = Vec::new();
        for (i, p) in x.inputs.iter().enumerate() {
            if matches!(p.ty.as_str(), "Text" | "UUID") {
                e.line(1, &format!("let a{i} = a{i}.to_owned();"));
            }
            args.push(format!("a{i}"));
        }
        let call = format!(
            "rt::native({}, move || ext::{}::{}({}))",
            rs(&x.name),
            x.name,
            x.name,
            args.join(", ")
        );
        e.line(
            1,
            &match x.returns.as_str() {
                "Int" => format!("{call}.and_then(rt::ext_int)"),
                "UUID" => format!("{call}.and_then(|v| rt::ext_uuid({}, v))", rs(&x.name)),
                _ => call,
            },
        );
    } else {
        let args: Vec<String> = x
            .inputs
            .iter()
            .enumerate()
            .map(|(i, p)| match p.ty.as_str() {
                "Text" | "UUID" => format!("rt::ExtArg::Text(a{i})"),
                "Bool" => format!("rt::ExtArg::Bool(a{i})"),
                _ => format!("rt::ExtArg::Int(a{i})"),
            })
            .collect();
        let getter = match x.returns.as_str() {
            "Text" => "text",
            "UUID" => "uuid",
            "Bool" => "boolean",
            _ => "int",
        };
        e.line(1, &format!("EXT_{upper}.{getter}(&[{}])", args.join(", ")));
    }
    e.line(0, "}");
}

pub fn wasm_shim(x: &Extension) -> String {
    let mut out = String::from(
        "#![allow(dead_code)]\n\n#[forbid(unsafe_code)]\nmod user;\n\nstatic BUF: std::sync::Mutex<Vec<u8>> = std::sync::Mutex::new(Vec::new());\n\n#[unsafe(no_mangle)]\npub extern \"C\" fn nari_alloc(len: u32) -> u32 {\n    let mut buf = BUF.lock().unwrap_or_else(|e| e.into_inner());\n    *buf = vec![0; len as usize];\n    buf.as_ptr() as u32\n}\n\n#[unsafe(no_mangle)]\npub extern \"C\" fn nari_call() -> u64 {\n    let mut buf = BUF.lock().unwrap_or_else(|e| e.into_inner());\n    let input = std::mem::take(&mut *buf);\n    let mut at = 0;\n",
    );
    let mut args = Vec::new();
    for (i, p) in x.inputs.iter().enumerate() {
        let reader = match p.ty.as_str() {
            "Text" | "UUID" => "text",
            "Bool" => "boolean",
            _ => "int",
        };
        out.push_str(&format!("    let a{i} = {reader}(&input, &mut at);\n"));
        args.push(format!("a{i}"));
    }
    out.push_str(&format!(
        "    let out = user::{}({});\n",
        x.name,
        args.join(", ")
    ));
    out.push_str(match x.returns.as_str() {
        "Text" | "UUID" => "    *buf = String::into_bytes(out);\n",
        "Bool" => "    *buf = vec![u8::from(out)];\n",
        _ => "    *buf = i64::to_le_bytes(out).to_vec();\n",
    });
    out.push_str("    ((buf.as_ptr() as u64) << 32) | buf.len() as u64\n}\n\nfn take<'a>(input: &'a [u8], at: &mut usize, n: usize) -> &'a [u8] {\n    let bytes = &input[*at..*at + n];\n    *at += n;\n    bytes\n}\n\nfn int(input: &[u8], at: &mut usize) -> i64 {\n    i64::from_le_bytes(take(input, at, 8).try_into().unwrap())\n}\n\nfn boolean(input: &[u8], at: &mut usize) -> bool {\n    take(input, at, 1)[0] != 0\n}\n\nfn text(input: &[u8], at: &mut usize) -> String {\n    let len = u32::from_le_bytes(take(input, at, 4).try_into().unwrap()) as usize;\n    String::from_utf8(take(input, at, len).to_vec()).unwrap()\n}\n");
    out
}

fn cols_const(e: &mut Emitter, idx: usize, ent: &Entity) {
    let cols: Vec<String> = columns(ent)
        .iter()
        .map(|f| {
            let col = match f.ty {
                Type::Text { .. } | Type::Uuid => "Text",
                Type::Bool => "Bool",
                Type::Int => "Int",
            };
            format!("({}, rt::Col::{col})", rs(&f.name))
        })
        .collect();
    e.line(
        0,
        &format!(
            "const COLS_{idx}: rt::Cols<'static> = &[{}];",
            cols.join(", ")
        ),
    );
}

fn args(binds: &[String]) -> String {
    let args: Vec<String> = binds
        .iter()
        .map(|b| format!("rt::Arg::from({b})"))
        .collect();
    format!("&[{}]", args.join(", "))
}

fn action_fn(e: &mut Emitter, idx: usize, app: &App, a: &Action, ent_idx: usize) {
    let ent = app.action_entity(a);
    let cols = column_list(ent);
    let vars: Vars = a
        .inputs
        .iter()
        .enumerate()
        .map(|(i, input)| (input.name.as_str(), format!("in_{i}")))
        .collect();
    e.line(
        0,
        &format!("fn action_{idx}(ctx: rt::Ctx, input: rt::Input) -> rt::HandlerFuture {{"),
    );
    e.line(1, "Box::pin(async move {");
    if a.kind == ActionKind::List {
        let sql = format!(
            "SELECT {cols} FROM {} WHERE {} = $1 AND ($2 IS NULL OR {} > $2) ORDER BY {} ASC LIMIT $3",
            table(ent),
            q(&ent.owner_field),
            q("id"),
            q("id")
        );
        e.line(2, "let (limit, after) = input.page()?;");
        e.line(2, "let rows = ctx");
        e.line(3, ".db()");
        e.line(3, &format!(".fetch_all({},", rs(&sql)));
        e.line(
            4,
            &format!(
                "{}, COLS_{ent_idx})",
                args(&["ctx.actor()".into(), "after".into(), "limit + 1".into()])
            ),
        );
        e.line(3, ".await?;");
        e.line(2, "rt::page(rows, limit)");
        e.line(1, "})");
        e.line(0, "}");
        return;
    }
    let names: Vec<String> = a.inputs.iter().map(|i| rs(&i.name)).collect();
    e.line(2, &format!("input.only(&[{}])?;", names.join(", ")));
    for i in &a.inputs {
        e.line(
            2,
            &format!("let {} = {};", vars[i.name.as_str()], input_reader(i)),
        );
    }
    for s in &a.set {
        if let (
            Binding::Input { input },
            Some(Type::Text {
                min_length,
                max_length,
            }),
        ) = (&s.binding, ent.field(&s.field).map(|f| &f.ty))
        {
            e.line(
                2,
                &format!(
                    "rt::check_text({}, &{}, {min_length}, {max_length})?;",
                    rs(input),
                    vars[input.as_str()]
                ),
            );
        }
    }
    let pairs: Vec<String> = a
        .inputs
        .iter()
        .map(|i| {
            format!(
                "({}, Json::from({}.clone()))",
                rs(&i.name),
                vars[i.name.as_str()]
            )
        })
        .collect();
    e.line(
        2,
        &format!(
            "let hash = rt::input_hash({}, &[{}]);",
            rs(&a.name),
            pairs.join(", ")
        ),
    );
    e.line(2, "let mut tx = match ctx.begin_mutation(hash).await? {");
    e.line(3, "rt::Begin::Replay(data) => return Ok(data),");
    e.line(3, "rt::Begin::Fresh(tx) => tx,");
    e.line(2, "};");
    let exists = format!(
        "SELECT {} FROM {} WHERE {} = $1 AND {} = $2",
        q("revision"),
        table(ent),
        q("id"),
        q(&ent.owner_field)
    );
    let miss = |e: &mut Emitter| {
        let id_var = &vars[a.id_input.as_deref().expect("validated id input")];
        let rev_var = &vars[a
            .revision_input
            .as_deref()
            .expect("validated revision input")];
        e.line(
            3,
            &format!(
                "return Err(ctx.update_miss(tx, {}, &{id_var}, {rev_var}).await);",
                rs(&exists)
            ),
        );
    };
    if a.loads_record() {
        let id_var = &vars[a.id_input.as_deref().expect("validated id input")];
        let rev_var = &vars[a
            .revision_input
            .as_deref()
            .expect("validated revision input")];
        let load = format!(
            "SELECT {cols} FROM {} WHERE {} = $1 AND {} = $2",
            table(ent),
            q("id"),
            q(&ent.owner_field)
        );
        e.line(2, "let rec = tx");
        e.line(3, ".conn()");
        e.line(3, &format!(".fetch_optional({},", rs(&load)));
        e.line(
            4,
            &format!(
                "{}, COLS_{ent_idx})",
                args(&[format!("{id_var}.clone()"), "ctx.actor()".into()])
            ),
        );
        e.line(3, ".await?;");
        e.line(
            2,
            &format!("let Some(rec) = rec.filter(|r| r[\"revision\"] == {rev_var}) else {{"),
        );
        miss(e);
        e.line(2, "};");
    }
    for r in &a.rules {
        let failed = match &r.check {
            Expr::Unary {
                op: UnaryOp::Not,
                arg,
            } => expr_rs(arg, a, ent, &vars),
            Expr::Binary { .. } => format!("!({})", expr_rs(&r.check, a, ent, &vars)),
            other => format!("!{}", expr_rs(other, a, ent, &vars)),
        };
        e.line(2, &format!("if {failed} {{"));
        e.line(
            3,
            &format!(
                "return Err(ctx.reject(tx, rt::ApiError::rule({}, {})).await);",
                rs(&r.name),
                rs(&r.message)
            ),
        );
        e.line(2, "}");
    }
    for s in &a.set {
        let Binding::Expr { expr } = &s.binding else {
            continue;
        };
        e.line(
            2,
            &format!("let v_{} = {};", s.field, expr_rs(expr, a, ent, &vars)),
        );
        if let Some(Type::Text {
            min_length,
            max_length,
        }) = ent.field(&s.field).map(|f| &f.ty)
        {
            e.line(
                2,
                &format!(
                    "rt::check_text({}, &v_{}, {min_length}, {max_length})?;",
                    rs(&s.field),
                    s.field
                ),
            );
        }
    }
    let bind_for = |s: &Assign| -> String {
        match &s.binding {
            Binding::Input { input } => input_bind(
                a.input(input).expect("validated input"),
                &vars[input.as_str()],
            ),
            Binding::ActorId => "ctx.actor()".into(),
            Binding::Literal { value } => literal_bind(value),
            Binding::Expr { expr } => match expr_base(expr, a, ent) {
                "Bool" => format!("i64::from(v_{})", s.field),
                _ => format!("v_{}", s.field),
            },
        }
    };
    if a.kind == ActionKind::Insert {
        let mut col_names = vec![q("id"), q("revision")];
        let mut binds = vec!["rt::new_uuid()".to_string(), "1i64".to_string()];
        for f in &ent.fields {
            col_names.push(q(&f.name));
            match a.set.iter().find(|s| s.field == f.name) {
                Some(s) => binds.push(bind_for(s)),
                None => binds.push(literal_bind(f.default.as_ref().expect("validated default"))),
            }
        }
        let params: Vec<String> = (1..=binds.len()).map(|i| format!("${i}")).collect();
        let sql = format!(
            "INSERT INTO {} ({}) VALUES ({}) RETURNING {cols}",
            table(ent),
            col_names.join(", "),
            params.join(", ")
        );
        e.line(2, "let data = tx");
        e.line(3, ".conn()");
        e.line(3, &format!(".fetch_one({},", rs(&sql)));
        e.line(4, &format!("{}, COLS_{ent_idx})", args(&binds)));
        e.line(3, ".await?;");
    } else {
        let mut sets = Vec::new();
        let mut binds = Vec::new();
        for (i, s) in a.set.iter().enumerate() {
            sets.push(format!("{} = ${}", q(&s.field), i + 1));
            binds.push(bind_for(s));
        }
        let n = binds.len();
        let sql = format!(
            "UPDATE {} SET {}, {rev} = {rev} + 1 WHERE {} = ${} AND {} = ${} AND {rev} = ${} AND {rev} < {} RETURNING {cols}",
            table(ent),
            sets.join(", "),
            q("id"),
            n + 1,
            q(&ent.owner_field),
            n + 2,
            n + 3,
            crate::syntax::MAX_SAFE_INT,
            rev = q("revision"),
        );
        let id_var = &vars[a.id_input.as_deref().expect("validated id input")];
        let rev_var = &vars[a
            .revision_input
            .as_deref()
            .expect("validated revision input")];
        binds.extend([
            format!("{id_var}.clone()"),
            "ctx.actor()".into(),
            rev_var.to_string(),
        ]);
        e.line(2, "let row = tx");
        e.line(3, ".conn()");
        e.line(3, &format!(".fetch_optional({},", rs(&sql)));
        e.line(4, &format!("{}, COLS_{ent_idx})", args(&binds)));
        e.line(3, ".await?;");
        e.line(2, "let Some(data) = row else {");
        miss(e);
        e.line(2, "};");
    }
    e.line(2, "ctx.commit_mutation(tx, data).await");
    e.line(1, "})");
    e.line(0, "}");
}

fn workflow_fns(e: &mut Emitter, wi: usize, app: &App, w: &Workflow) {
    let trigger = app.action(&w.on).expect("validated trigger");
    let ent = app.action_entity(trigger);
    for (si, step) in w.steps.iter().enumerate() {
        if matches!(step.kind, StepKind::Wait { .. }) {
            continue;
        }
        let arguments = step.kind.arguments();
        e.line(0, "#[allow(unused_variables)]");
        e.line(
            0,
            &format!(
                "fn wf_{wi}_{si}(rec: &Json) -> Result<rt::serde_json::Map<String, Json>, rt::ApiError> {{"
            ),
        );
        e.line(1, "let mut m = rt::serde_json::Map::new();");
        for arg in arguments {
            e.line(
                1,
                &format!(
                    "m.insert({}.into(), Json::from({}));",
                    rs(&arg.input),
                    expr_rs(&arg.expr, trigger, ent, &Vars::new())
                ),
            );
        }
        e.line(1, "Ok(m)");
        e.line(0, "}");
        e.line(0, "");
    }
}

pub fn rust_main(c: &Compiled, fingerprint: &str) -> (String, Vec<Region>) {
    let app = &c.app;
    let mut e = Emitter {
        out: String::new(),
        line: 0,
        regions: Vec::new(),
    };
    e.line(0, "#![forbid(unsafe_code)]");
    e.line(0, "#![allow(clippy::all)]");
    e.line(0, "");
    e.line(0, "use imanari_runtime as rt;");
    e.line(0, "use rt::serde_json::Value as Json;");
    e.line(0, "");
    if app.extensions.iter().any(Extension::native) {
        e.line(0, "mod ext {");
        for x in app.extensions.iter().filter(|x| x.native()) {
            e.line(1, &format!("pub mod {};", x.name));
        }
        e.line(0, "}");
        e.line(0, "");
    }
    for x in &app.extensions {
        e.region(&x.id, |e| extension_fn(e, x));
        e.line(0, "");
    }
    for (i, ent) in app.entities.iter().enumerate() {
        e.region(&ent.id, |e| cols_const(e, i, ent));
        e.line(0, "");
    }
    for (i, a) in app.actions.iter().enumerate() {
        let ent_idx = app
            .entities
            .iter()
            .position(|x| x.name == a.entity)
            .expect("validated entity");
        e.region(&a.id, |e| action_fn(e, i, app, a, ent_idx));
        e.line(0, "");
    }
    for (wi, w) in app.workflows.iter().enumerate() {
        e.region(&w.id, |e| workflow_fns(e, wi, app, w));
    }
    e.region(&app.runtime.id, |e| {
        e.line(0, "static SPEC: rt::AppSpec = rt::AppSpec {");
        e.line(1, &format!("name: {},", rs(&app.name)));
        match (&app.identity.issuer, &app.identity.client_id) {
            (Some(issuer), Some(client_id)) => e.line(
                1,
                &format!(
                    "identity: rt::Identity::Oidc {{ issuer: {}, client_id: {} }},",
                    rs(issuer),
                    rs(client_id)
                ),
            ),
            _ => e.line(1, "identity: rt::Identity::LocalDev,"),
        }
        e.line(1, &format!("source_sha256: {},", rs(&c.source_sha256)));
        let (contract, oldest) = app
            .mobile
            .as_ref()
            .map_or((0, 0), |m| (m.contract_version, m.min_client_version));
        e.line(1, &format!("contract_version: {contract},"));
        e.line(1, &format!("min_client_version: {oldest},"));
        e.line(1, &format!("semantic_sha256: {},", rs(&c.semantic_sha256)));
        e.line(1, &format!("schema_fingerprint: {},", rs(fingerprint)));
        e.line(
            1,
            &format!(
                "schema_shape: {},",
                rs(&serde_json::to_string(&schema_shape(app)).unwrap_or_default())
            ),
        );
        e.line(1, &format!("database: {},", rs(&app.runtime.database)));
        e.line(1, &format!("port: {},", app.runtime.port));
        e.line(
            1,
            &format!("request_limit_bytes: {},", app.runtime.request_limit_bytes),
        );
        e.line(
            1,
            &format!("request_timeout_ms: {},", app.runtime.request_timeout_ms),
        );
        let routes: Vec<String> = app.screens.iter().map(|s| rs(&s.route)).collect();
        e.line(1, &format!("routes: &[{}],", routes.join(", ")));
        e.line(1, "index_html: include_str!(\"../../web/index.html\"),");
        e.line(1, "assets: &[");
        for (path, ctype) in [
            ("app.js", "text/javascript; charset=utf-8"),
            ("app.css", "text/css; charset=utf-8"),
            ("nari.json", "application/json"),
        ] {
            e.line(
                2,
                &format!(
                    "rt::Asset {{ path: {}, content_type: {}, body: include_str!({}) }},",
                    rs(&format!("/assets/{path}")),
                    rs(ctype),
                    rs(&format!("../../web/{path}"))
                ),
            );
        }
        e.line(1, "],");
        e.line(1, "actions: &[");
        for (i, a) in app.actions.iter().enumerate() {
            e.line(
                2,
                &format!(
                    "rt::ActionSpec {{ name: {}, mutates: {}, handler: action_{i} }},",
                    rs(&a.name),
                    a.kind.mutates()
                ),
            );
        }
        e.line(1, "],");
        e.line(1, "adapters: &[");
        for a in &app.adapters {
            e.line(
                2,
                &format!(
                    "rt::AdapterSpec {{ name: {}, base_url: {}, url_env: {}, secret: {}, timeout_ms: {} }},",
                    rs(&a.name),
                    rs(&a.base_url),
                    rs(&a.url_env()),
                    match &a.secret {
                        Some(env) => format!("Some({})", rs(env)),
                        None => "None".into(),
                    },
                    a.timeout_ms
                ),
            );
        }
        e.line(1, "],");
        e.line(1, "remedies: &[");
        for r in &app.remedies {
            if let Some(op) = app.adapter(&r.adapter).and_then(|a| a.operation(&r.operation)) {
                e.line(
                    2,
                    &format!(
                        "rt::RemedySpec {{ name: {}, adapter: {}, method: {}, path: {} }},",
                        rs(&r.name),
                        rs(&r.adapter),
                        rs(&op.method.to_uppercase()),
                        rs(&op.path)
                    ),
                );
            }
        }
        e.line(1, "],");
        e.line(1, "workflows: &[");
        for (wi, w) in app.workflows.iter().enumerate() {
            e.line(
                2,
                &format!(
                    "rt::WorkflowSpec {{ name: {}, on: {}, version: {}, keep_finished_days: {}, steps: &[",
                    rs(&w.name),
                    rs(&w.on),
                    rs(&w.version),
                    w.keep_finished_days.unwrap_or(0)
                ),
            );
            for (si, step) in w.steps.iter().enumerate() {
                match &step.kind {
                    StepKind::Wait { seconds } => e.line(3, &format!("rt::Step::Wait({seconds}),")),
                    StepKind::Run { action, .. } => e.line(
                        3,
                        &format!(
                            "rt::Step::Run {{ action: {}, arguments: wf_{wi}_{si} }},",
                            rs(action)
                        ),
                    ),
                    StepKind::Send {
                        adapter, operation, ..
                    } => {
                        let op = app
                            .adapter(adapter)
                            .and_then(|a| a.operation(operation))
                            .expect("validated operation");
                        e.line(
                            3,
                            &format!(
                                "rt::Step::Send {{ adapter: {}, method: {}, path: {}, arguments: wf_{wi}_{si} }},",
                                rs(adapter),
                                rs(&op.method),
                                rs(&op.path)
                            ),
                        )
                    }
                }
            }
            e.line(2, "] },");
        }
        e.line(1, "],");
        e.line(0, "};");
    });
    e.line(0, "");
    e.line(0, "fn main() -> std::process::ExitCode {");
    let wasm: Vec<String> = app
        .extensions
        .iter()
        .filter(|x| !x.native())
        .map(|x| format!("&EXT_{}", x.name.to_uppercase()))
        .collect();
    if !wasm.is_empty() {
        e.line(1, &format!("if !rt::wasm::load(&[{}]) {{", wasm.join(", ")));
        e.line(2, "return std::process::ExitCode::from(rt::EXIT_CONFIG);");
        e.line(1, "}");
    }
    e.line(1, "rt::run(&SPEC)");
    e.line(0, "}");
    (e.out, e.regions)
}

fn ts_type(t: &Type) -> &'static str {
    match t {
        Type::Text { .. } | Type::Uuid => "string",
        Type::Bool => "boolean",
        Type::Int => "number",
    }
}

pub fn typescript(app: &App, source_sha256: &str) -> String {
    let mut out = format!(
        "export declare const NARI_SOURCE_SHA256: {};\n\n",
        serde_json::to_string(source_sha256).unwrap_or_default()
    );
    out.push_str("export type ApiError = { code: string; message: string; field?: string };\n");
    out.push_str("export type ApiResponse<T> = { data: T; request_id: string } | { error: ApiError; request_id: string };\n");
    out.push_str("export type Page<T> = { items: T[]; next_cursor: string | null };\n\n");
    for ent in &app.entities {
        out.push_str(&format!("export type Entity_{} = {{\n", ent.name));
        for f in columns(ent) {
            out.push_str(&format!(
                "  {}: {};\n",
                serde_json::to_string(&f.name).unwrap_or_default(),
                ts_type(&f.ty)
            ));
        }
        out.push_str("};\n\n");
    }
    out.push_str("export type Actions = {\n");
    for a in &app.actions {
        let input = if a.kind == ActionKind::List {
            "{ limit?: number; after?: string | null }".to_string()
        } else {
            let fields: Vec<String> = a
                .inputs
                .iter()
                .map(|i| {
                    format!(
                        "{}: {}",
                        serde_json::to_string(&i.name).unwrap_or_default(),
                        ts_type(&i.ty)
                    )
                })
                .collect();
            format!("{{ {} }}", fields.join("; "))
        };
        let output = match a.kind {
            ActionKind::List => format!("Page<Entity_{}>", a.entity),
            _ => format!("Entity_{}", a.entity),
        };
        out.push_str(&format!(
            "  {}: {{ input: {input}; output: {output}; idempotency_key: {} }};\n",
            serde_json::to_string(&a.name).unwrap_or_default(),
            a.kind.mutates()
        ));
    }
    out.push_str("};\n");
    out
}

fn html_escape(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '&' => "&amp;".into(),
            '<' => "&lt;".into(),
            '>' => "&gt;".into(),
            '"' => "&quot;".into(),
            '\'' => "&#39;".into(),
            c => c.to_string(),
        })
        .collect()
}

pub fn index_html(app: &App, source_sha256: &str) -> String {
    format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<meta name=\"nari-source-sha256\" content=\"{}\">\n<title>{}</title>\n<link rel=\"stylesheet\" href=\"/assets/app.css\">\n<script src=\"/assets/app.js\" defer></script>\n</head>\n<body>\n<header id=\"dev-bar\" aria-label=\"Development identity\"></header>\n<main id=\"app\"><p role=\"status\">Loading…</p></main>\n</body>\n</html>\n",
        html_escape(source_sha256),
        html_escape(&app.name)
    )
}

pub const RUNTIME_MANIFEST: &str = include_str!("../runtime/Cargo.toml");
pub const RUNTIME_SOURCE: &str = include_str!("../runtime/src/lib.rs");

pub fn generate(c: &Compiled, package: &str) -> Generated {
    let (_, fingerprint) = schema(&c.app);
    let (main_rs, regions) = rust_main(c, &fingerprint);
    let mut files = BTreeMap::new();
    files.insert("app/src/main.rs".into(), main_rs);
    files.insert(
        "app/Cargo.toml".into(),
        format!(
            "[package]\nname = {}\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n[dependencies]\nimanari-runtime = {{ path = {}{} }}\n\n[profile.release]\ncodegen-units = 16\n\n[workspace]\n",
            toml_str(package),
            toml_str("../runtime"),
            runtime_features(&c.app)
        ),
    );
    for x in &c.app.extensions {
        let source = c
            .extension_sources
            .get(&x.name)
            .cloned()
            .unwrap_or_default();
        if x.native() {
            files.insert(format!("app/src/ext/{}.rs", x.name), source);
        } else {
            files.insert(format!("ext/{}/lib.rs", x.name), wasm_shim(x));
            files.insert(format!("ext/{}/user.rs", x.name), source);
        }
    }
    files.insert("runtime/Cargo.toml".into(), RUNTIME_MANIFEST.to_string());
    files.insert("runtime/src/lib.rs".into(), RUNTIME_SOURCE.to_string());
    files.insert(
        "app/rust-toolchain.toml".into(),
        include_str!("../rust-toolchain.toml").to_string(),
    );
    files.insert(
        "web/index.html".into(),
        index_html(&c.app, &c.source_sha256),
    );
    files.insert("web/app.js".into(), APP_JS.to_string());
    files.insert("web/app.css".into(), APP_CSS.to_string());
    files.insert(
        "web/nari.json".into(),
        ir::canonical(&ir::web_config(&c.app, &c.source_sha256)) + "\n",
    );
    files.insert("web/api.d.ts".into(), typescript(&c.app, &c.source_sha256));
    files.extend(crate::mobile::files(&c.app, &c.source_sha256));
    Generated {
        files,
        regions,
        schema_fingerprint: fingerprint,
    }
}

fn runtime_features(app: &App) -> String {
    let mut features = Vec::new();
    if app.identity.mode == "oidc" {
        features.push("\"oidc\"");
    }
    if app.extensions.iter().any(|x| !x.native()) {
        features.push("\"wasm\"");
    }
    if !app.adapters.is_empty() {
        features.push("\"adapters\"");
    }
    match features.is_empty() {
        true => String::new(),
        false => format!(", features = [{}]", features.join(", ")),
    }
}

fn toml_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_default()
}

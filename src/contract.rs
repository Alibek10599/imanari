use crate::artifacts;
use crate::diag::Diagnostic;
use crate::ir::{self, ActionKind, App, Compiled};
use serde_json::{Map, Value as Json, json};
use std::path::{Path, PathBuf};

pub const DIR: &str = "contracts";

pub fn of(app: &App) -> Json {
    let version = app.mobile.as_ref().map(|m| m.contract_version);
    let entities: Map<String, Json> = app
        .entities
        .iter()
        .map(|e| {
            let fields: Map<String, Json> = e
                .implicit_fields
                .iter()
                .chain(&e.fields)
                .map(|f| (f.name.clone(), ir::type_json(&f.ty)))
                .collect();
            (e.name.clone(), json!({ "fields": fields }))
        })
        .collect();
    let actions: Map<String, Json> = app
        .actions
        .iter()
        .map(|a| {
            let inputs: Map<String, Json> = a
                .inputs
                .iter()
                .map(|i| (i.name.clone(), ir::type_json(&i.ty)))
                .collect();
            (
                a.name.clone(),
                json!({
                    "kind": a.kind,
                    "entity": a.entity,
                    "inputs": inputs,
                    "idempotency_key": a.kind.mutates(),
                    "returns": if a.kind == ActionKind::List { "page" } else { "record" },
                }),
            )
        })
        .collect();
    json!({
        "schema": "nari-contract/0.1",
        "app": app.name,
        "version": version,
        "identity": app.identity.mode,
        "entities": entities,
        "actions": actions,
    })
}

fn narrowed(old: &Json, new: &Json) -> bool {
    old["name"] != new["name"]
        || new["min_length"].as_u64() > old["min_length"].as_u64()
        || new["max_length"].as_u64() < old["max_length"].as_u64()
}

pub fn breaks(old: &Json, new: &Json) -> Vec<String> {
    let mut out = Vec::new();
    if old["identity"] != new["identity"] {
        out.push(format!(
            "identity mode changed from {} to {}",
            old["identity"], new["identity"]
        ));
    }
    let object = |v: &Json| v.as_object().cloned().unwrap_or_default();
    for (name, was) in object(&old["actions"]) {
        let now = &new["actions"][&name];
        if now.is_null() {
            out.push(format!("action {name} was removed"));
            continue;
        }
        for key in ["kind", "entity", "returns"] {
            if was[key] != now[key] {
                out.push(format!(
                    "action {name} changed its {key} from {} to {}",
                    was[key], now[key]
                ));
            }
        }
        for (input, ty) in object(&was["inputs"]) {
            match &now["inputs"][&input] {
                Json::Null => out.push(format!(
                    "action {name} no longer takes input {input}, which older clients send"
                )),
                current if narrowed(&ty, current) => out.push(format!(
                    "input {input} of action {name} now accepts less than older clients may send"
                )),
                _ => {}
            }
        }
        for input in object(&now["inputs"]).keys() {
            if was["inputs"][input].is_null() {
                out.push(format!(
                    "action {name} requires the new input {input}, which older clients do not send"
                ));
            }
        }
    }
    for (name, was) in object(&old["entities"]) {
        for (field, ty) in object(&was["fields"]) {
            match &new["entities"][&name]["fields"][&field] {
                Json::Null => out.push(format!(
                    "field {name}.{field} is gone, and older clients read it"
                )),
                current if current["name"] != ty["name"] => out.push(format!(
                    "field {name}.{field} changed type from {} to {}",
                    ty["name"], current["name"]
                )),
                _ => {}
            }
        }
    }
    out
}

fn path(dir: &Path, version: u32) -> PathBuf {
    dir.join(DIR).join(format!("{version}.json"))
}

fn frozen(dir: &Path, version: u32) -> Option<Json> {
    serde_json::from_slice(&std::fs::read(path(dir, version)).ok()?).ok()
}

pub fn is_frozen(dir: &Path, c: &Compiled) -> bool {
    c.app
        .mobile
        .as_ref()
        .is_none_or(|m| frozen(dir, m.contract_version) == Some(of(&c.app)))
}

pub fn check(dir: &Path, c: &Compiled) -> Result<Vec<Diagnostic>, Vec<Diagnostic>> {
    let Some(policy) = &c.app.mobile else {
        return Ok(Vec::new());
    };
    let current = of(&c.app);
    let fail = |code: &str, message: String| {
        Diagnostic::error(code, message, &c.file, Default::default()).node(policy.id.clone())
    };
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    match frozen(dir, policy.contract_version) {
        Some(stored) if stored == current => {}
        Some(_) => errors.push(fail(
            "E_CONTRACT_CHANGED",
            format!(
                "the API differs from {DIR}/{}.json, which released clients were built against; raise contract_version and run `nari contract freeze`, or undo the change",
                policy.contract_version
            ),
        )),
        None => warnings.push(
            Diagnostic::warning(
                "W_CONTRACT_UNFROZEN",
                format!(
                    "contract {} is not frozen; run `nari contract freeze` before shipping a client or planning a release",
                    policy.contract_version
                ),
                &c.file,
                Default::default(),
            )
            .node(policy.id.clone()),
        ),
    }
    for version in policy.min_client_version..policy.contract_version {
        match frozen(dir, version) {
            None => errors.push(fail(
                "E_CONTRACT_MISSING",
                format!(
                    "min_client_version = {} keeps contract {version} in service, but {DIR}/{version}.json is missing",
                    policy.min_client_version
                ),
            )),
            Some(old) => {
                let reasons = breaks(&old, &current);
                if !reasons.is_empty() {
                    errors.push(fail(
                        "E_CLIENT_INCOMPATIBLE",
                        format!(
                            "clients built against contract {version} would break: {}; keep the API compatible or raise min_client_version above {version}",
                            reasons.join("; ")
                        ),
                    ));
                }
            }
        }
    }
    if errors.is_empty() {
        Ok(warnings)
    } else {
        Err(errors)
    }
}

pub fn freeze(dir: &Path, c: &Compiled) -> Result<(u32, PathBuf, bool), String> {
    let policy = c.app.mobile.as_ref().ok_or(
        "E_NO_MOBILE_POLICY: this app declares no mobile block, so it has no contract version to freeze",
    )?;
    let current = of(&c.app);
    let file = path(dir, policy.contract_version);
    match frozen(dir, policy.contract_version) {
        Some(stored) if stored == current => Ok((policy.contract_version, file, false)),
        Some(_) => Err(format!(
            "E_CONTRACT_CHANGED: {} already holds a different contract {}; raise contract_version instead of rewriting it",
            file.display(),
            policy.contract_version
        )),
        None => {
            let folder = dir.join(DIR);
            std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
            artifacts::ensure_real_dir(&folder)?;
            let name = format!("{}.json", policy.contract_version);
            artifacts::write_file(&folder, &name, ir::canonical(&current) + "\n")?;
            Ok((policy.contract_version, file, true))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(max: u32) -> Json {
        json!({ "name": "Text", "min_length": 1, "max_length": max })
    }

    fn sample(inputs: Json, fields: Json) -> Json {
        json!({
            "identity": "oidc",
            "entities": { "Task": { "fields": fields } },
            "actions": { "add": { "kind": "insert", "entity": "Task", "returns": "record", "inputs": inputs } },
        })
    }

    #[test]
    fn older_clients_survive_additions_and_widening_only() {
        let old = sample(json!({ "title": text(100) }), json!({ "title": text(100) }));
        let grown = sample(
            json!({ "title": text(200) }),
            json!({ "title": text(200), "notes": text(50) }),
        );
        assert!(breaks(&old, &grown).is_empty());
        let mut more = grown.clone();
        more["actions"]["archive"] = json!({ "kind": "update", "entity": "Task", "inputs": {} });
        assert!(breaks(&old, &more).is_empty());

        let one = |new: Json| {
            let found = breaks(&old, &new);
            assert_eq!(found.len(), 1, "{found:?}");
            found[0].clone()
        };
        let fields = json!({ "title": text(100) });
        assert!(one(sample(json!({ "title": text(50) }), fields.clone())).contains("accepts less"));
        assert!(
            one(sample(
                json!({ "title": text(100), "due": { "name": "Int" } }),
                fields.clone()
            ))
            .contains("requires the new input due")
        );
        assert!(one(sample(json!({}), fields.clone())).contains("no longer takes input title"));
        assert!(
            one(sample(json!({ "title": text(100) }), json!({}))).contains("Task.title is gone")
        );
        assert!(
            one(sample(
                json!({ "title": text(100) }),
                json!({ "title": { "name": "Int" } })
            ))
            .contains("changed type")
        );
        let mut removed = old.clone();
        removed["actions"] = json!({});
        assert!(one(removed).contains("action add was removed"));
        let mut other = old.clone();
        other["identity"] = json!("local_dev");
        assert!(one(other).contains("identity mode changed"));
    }
}

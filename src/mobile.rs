use crate::contract;
use crate::ir::{self, ActionKind, App, ArgBinding, Entity, Field, Literal, Screen, Type};
use imanari_runtime as rt;
use std::collections::BTreeMap;

const SWIFT_CLIENT: &str = include_str!("mobile/Nari.swift");
const SWIFT_UI: &str = include_str!("mobile/NariUI.swift");
const KOTLIN_CLIENT: &str = include_str!("mobile/Nari.kt");
const KOTLIN_UI: &str = include_str!("mobile/NariUi.kt");

const SWIFT_WORDS: &[&str] = &[
    "associatedtype",
    "class",
    "deinit",
    "enum",
    "extension",
    "fileprivate",
    "func",
    "import",
    "init",
    "inout",
    "internal",
    "let",
    "open",
    "operator",
    "private",
    "protocol",
    "public",
    "rethrows",
    "static",
    "struct",
    "subscript",
    "typealias",
    "var",
    "break",
    "case",
    "continue",
    "default",
    "defer",
    "do",
    "else",
    "fallthrough",
    "for",
    "guard",
    "if",
    "in",
    "repeat",
    "return",
    "switch",
    "where",
    "while",
    "as",
    "Any",
    "catch",
    "false",
    "is",
    "nil",
    "super",
    "self",
    "Self",
    "throw",
    "throws",
    "true",
    "try",
    "await",
    "async",
];

const KOTLIN_WORDS: &[&str] = &[
    "as",
    "break",
    "class",
    "continue",
    "do",
    "else",
    "false",
    "for",
    "fun",
    "if",
    "in",
    "interface",
    "is",
    "null",
    "object",
    "package",
    "return",
    "super",
    "this",
    "throw",
    "true",
    "try",
    "typealias",
    "typeof",
    "val",
    "var",
    "when",
    "while",
];

fn escaped(name: &str, words: &[&str]) -> String {
    match words.contains(&name) {
        true => format!("`{name}`"),
        false => name.to_string(),
    }
}

fn pascal(name: &str) -> String {
    name.split('_')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let mut c = p.chars();
            c.next()
                .map(|f| f.to_ascii_uppercase().to_string() + c.as_str())
                .unwrap_or_default()
        })
        .collect()
}

fn camel(name: &str) -> String {
    let p = pascal(name);
    let mut c = p.chars();
    c.next()
        .map(|f| f.to_ascii_lowercase().to_string() + c.as_str())
        .unwrap_or_default()
}

fn words(name: &str) -> String {
    name.replace('_', " ")
}

fn text(s: &str, kotlin: bool) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '$' if kotlin => out.push_str("\\$"),
            c if c.is_control() && kotlin => out.push_str(&format!("\\u{:04x}", c as u32)),
            c if c.is_control() => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn literal(l: &Literal, kotlin: bool) -> String {
    match l {
        Literal::Text(s) | Literal::Uuid(s) => text(s, kotlin),
        Literal::Bool(b) => b.to_string(),
        Literal::Int(n) if kotlin => format!("{n}L"),
        Literal::Int(n) => n.to_string(),
    }
}

fn columns(e: &Entity) -> impl Iterator<Item = &Field> {
    e.implicit_fields.iter().chain(&e.fields)
}

fn swift_type(t: &Type) -> &'static str {
    match t {
        Type::Text { .. } | Type::Uuid => "String",
        Type::Bool => "Bool",
        Type::Int => "Int",
    }
}

fn kotlin_type(t: &Type) -> &'static str {
    match t {
        Type::Text { .. } | Type::Uuid => "String",
        Type::Bool => "Boolean",
        Type::Int => "Long",
    }
}

fn kotlin_getter(t: &Type) -> &'static str {
    match t {
        Type::Text { .. } | Type::Uuid => "getString",
        Type::Bool => "getBoolean",
        Type::Int => "getLong",
    }
}

struct Names {
    app: String,
    scheme: String,
    package: String,
    version: u32,
}

fn names(app: &App) -> Names {
    Names {
        app: pascal(&app.name),
        scheme: rt::mobile_scheme(&app.name),
        package: format!("nari.{}", app.name.to_ascii_lowercase()),
        version: app.mobile.as_ref().map_or(0, |m| m.contract_version),
    }
}

fn call(
    app: &App,
    action: &str,
    mut args: Vec<(String, String)>,
    words: &[&str],
    sep: &str,
) -> String {
    let a = app.action(action).expect("validated action");
    args.sort_by_key(|(name, _)| a.inputs.iter().position(|i| &i.name == name));
    let args: Vec<String> = args
        .iter()
        .map(|(name, value)| format!("{}{sep}{value}", escaped(name, words)))
        .collect();
    format!(
        "api.{}({})",
        escaped(&camel(action), words),
        args.join(", ")
    )
}

fn queued(app: &App, action: &str) -> bool {
    app.mobile
        .as_ref()
        .is_some_and(|m| m.offline.iter().any(|o| o.action == action))
}

fn swift_api(app: &App, n: &Names, source_sha256: &str) -> String {
    let s = SWIFT_WORDS;
    let mut o = String::from("import Foundation\n\n");
    for e in &app.entities {
        o.push_str(&format!(
            "public struct {}Record: Codable, Identifiable, Equatable, Sendable {{\n",
            e.name
        ));
        for f in columns(e) {
            o.push_str(&format!(
                "    public let {}: {}\n",
                escaped(&f.name, s),
                swift_type(&f.ty)
            ));
        }
        o.push_str("}\n\n");
    }
    o.push_str(&format!("public struct {}Api: Sendable {{\n", n.app));
    o.push_str(&format!(
        "    public static let contractVersion = {}\n    public static let sourceSHA256 = {}\n    public let client: NariClient\n\n",
        n.version,
        text(source_sha256, false)
    ));
    o.push_str("    public init(baseURL: URL, store: NariStore) {\n        client = NariClient(\n            config: NariConfig(\n                baseURL: baseURL,\n");
    let policies: Vec<String> = app
        .mobile
        .iter()
        .flat_map(|m| &m.offline)
        .map(|p| {
            format!(
                "{}: OfflinePolicy(maxQueued: {}, maxAgeSeconds: {})",
                text(&p.action, false),
                p.max_queued,
                p.max_age_seconds
            )
        })
        .collect();
    let cached: Vec<String> = app
        .mobile
        .iter()
        .flat_map(|m| &m.cache)
        .map(|c| format!("{}: {}", text(&c.action, false), c.max_age_seconds))
        .collect();
    let map = |entries: &[String]| {
        if entries.is_empty() {
            ":".to_string()
        } else {
            entries.join(", ")
        }
    };
    o.push_str(&format!(
        "                app: {},\n                contractVersion: {},\n                identity: {},\n                scheme: {},\n                offline: [{}],\n                cache: [{}]\n            ),\n            store: store\n        )\n    }}\n",
        text(&app.name, false),
        n.version,
        text(&app.identity.mode, false),
        text(&n.scheme, false),
        map(&policies),
        map(&cached)
    ));
    for a in &app.actions {
        let name = escaped(&camel(&a.name), s);
        let action = text(&a.name, false);
        if a.kind == ActionKind::List {
            o.push_str(&format!(
                "\n    public func {name}(after: String? = nil, limit: Int? = nil) async throws -> Page<{}Record> {{\n        var input: [String: Any] = [:]\n        if let after {{ input[\"after\"] = after }}\n        if let limit {{ input[\"limit\"] = limit }}\n        return try await self.client.page({action}, NariClient.encode(input))\n    }}\n",
                a.entity
            ));
            continue;
        }
        let params: Vec<String> = a
            .inputs
            .iter()
            .map(|i| format!("{}: {}", escaped(&i.name, s), swift_type(&i.ty)))
            .collect();
        let pairs: Vec<String> = a
            .inputs
            .iter()
            .map(|i| format!("{}: {}", text(&i.name, false), escaped(&i.name, s)))
            .collect();
        let input = if pairs.is_empty() {
            "[:]".to_string()
        } else {
            format!("[{}]", pairs.join(", "))
        };
        let (ret, call) = match queued(app, &a.name) {
            true => (format!("Sent<{}Record>", a.entity), "sendOrQueue"),
            false => (format!("{}Record", a.entity), "send"),
        };
        o.push_str(&format!(
            "\n    public func {name}({}) async throws -> {ret} {{\n        try await self.client.{call}({action}, NariClient.encode({input}))\n    }}\n",
            params.join(", ")
        ));
    }
    o.push_str("}\n");
    o
}

fn swift_display(ty: &Type, value: &str) -> String {
    match ty {
        Type::Bool => format!("{value} ? \"Yes\" : \"No\""),
        Type::Int => format!("String({value})"),
        _ => value.to_string(),
    }
}

fn swift_screen(app: &App, n: &Names, sc: &Screen) -> String {
    let s = SWIFT_WORDS;
    let query = app.action(&sc.query).expect("validated query");
    let ent = app.action_entity(query);
    let view = format!("{}Screen", pascal(&sc.name));
    let mut o = format!(
        "@MainActor\npublic struct {view}: View {{\n    @ObservedObject private var app: NariApp\n    @StateObject private var list: NariList<{}Record>\n    private let api: {}Api\n",
        ent.name, n.app
    );
    for (fi, f) in sc.forms.iter().enumerate() {
        let action = app.action(&f.submit).expect("validated submit");
        for i in &f.inputs {
            let ty = &action.input(&i.name).expect("validated control").ty;
            let init = if *ty == Type::Bool { "false" } else { "\"\"" };
            o.push_str(&format!(
                "    @State private var form{fi}_{} = {init}\n",
                i.name
            ));
        }
    }
    o.push_str(&format!(
        "\n    public init(app: NariApp, api: {}Api) {{\n        self.app = app\n        self.api = api\n        _list = StateObject(wrappedValue: NariList(app: app) {{ after in try await api.{}(after: after) }})\n    }}\n\n    public var body: some View {{\n        List {{\n            NariNotices(app: app, list: list)\n",
        n.app,
        escaped(&camel(&sc.query), s)
    ));
    for (fi, f) in sc.forms.iter().enumerate() {
        let action = app.action(&f.submit).expect("validated submit");
        o.push_str(&format!(
            "            Section({}) {{\n",
            text(&words(&f.name), false)
        ));
        let mut parse = String::new();
        let mut args = Vec::new();
        let mut reset = String::new();
        for i in &f.inputs {
            let ty = &action.input(&i.name).expect("validated control").ty;
            let state = format!("form{fi}_{}", i.name);
            let label = text(&i.label, false);
            match ty {
                Type::Bool => {
                    o.push_str(&format!(
                        "                Toggle({label}, isOn: ${state})\n"
                    ));
                    args.push((i.name.clone(), state.clone()));
                    reset.push_str(&format!("                            {state} = false\n"));
                }
                Type::Int => {
                    o.push_str(&format!(
                        "                TextField({label}, text: ${state})\n"
                    ));
                    parse.push_str(&format!(
                        "                        guard let {state}_value = Int({state}.trimmingCharacters(in: .whitespaces)) else {{\n                            list.problem = {}\n                            return\n                        }}\n",
                        text(&format!("{} must be a whole number.", i.label), false)
                    ));
                    args.push((i.name.clone(), format!("{state}_value")));
                    reset.push_str(&format!("                            {state} = \"\"\n"));
                }
                _ => {
                    let prompt = i.placeholder.as_ref().map_or(String::new(), |p| {
                        format!(", prompt: Text({})", text(p, false))
                    });
                    o.push_str(&format!(
                        "                TextField({label}, text: ${state}{prompt})\n"
                    ));
                    args.push((i.name.clone(), state.clone()));
                    reset.push_str(&format!("                            {state} = \"\"\n"));
                }
            }
        }
        let call = call(app, &f.submit, args, s, ": ");
        let work = match queued(app, &f.submit) {
            true => format!("try await {call}.isQueued"),
            false => format!("_ = try await {call}\n                            return false"),
        };
        o.push_str(&format!(
            "                Button(\"Save\") {{\n                    Task {{\n{parse}                        let saved = await list.run(\"Saved.\") {{\n                            {work}\n                        }}\n                        if saved {{\n{reset}                        }}\n                    }}\n                }}\n            }}\n"
        ));
    }
    for l in &sc.lists {
        o.push_str(&format!(
            "            Section({}) {{\n                if list.items.isEmpty {{\n                    Text(list.loading ? \"Loading…\" : \"Nothing here yet.\").foregroundColor(.secondary)\n                }}\n                ForEach(list.items) {{ item in\n                    VStack(alignment: .leading, spacing: 4) {{\n",
            text(&words(&l.name), false)
        ));
        for f in &l.fields {
            let ty = &ent.any_field(f).expect("validated field").ty;
            o.push_str(&format!(
                "                        LabeledContent({}, value: {})\n",
                text(&words(f), false),
                swift_display(ty, &format!("item.{}", escaped(f, s)))
            ));
        }
        for b in &l.buttons {
            let args: Vec<(String, String)> = b
                .arguments
                .iter()
                .map(|a| {
                    let value = match &a.binding {
                        ArgBinding::Item { field } => format!("item.{}", escaped(field, s)),
                        ArgBinding::Literal { value } => literal(value, false),
                    };
                    (a.input.clone(), value)
                })
                .collect();
            let call = call(app, &b.action, args, s, ": ");
            let work = match queued(app, &b.action) {
                true => format!("try await {call}.isQueued"),
                false => format!(
                    "_ = try await {call}\n                                    return false"
                ),
            };
            o.push_str(&format!(
                "                        Button({}) {{\n                            Task {{\n                                _ = await list.run({}) {{\n                                    {work}\n                                }}\n                            }}\n                        }}\n                        .buttonStyle(.borderless)\n",
                text(&b.label, false),
                text(&format!("{}: done.", b.label), false)
            ));
        }
        o.push_str("                    }\n                }\n                if list.next != nil {\n                    Button(\"Load more\") {\n                        Task { await list.more() }\n                    }\n                }\n            }\n");
    }
    o.push_str(&format!(
        "        }}\n        .navigationTitle({})\n        .refreshable {{ await list.refresh() }}\n        .task {{ await list.refresh() }}\n    }}\n}}\n",
        text(&sc.title, false)
    ));
    o
}

fn swift_screens(app: &App, n: &Names) -> String {
    let mut o = String::from("#if canImport(SwiftUI)\nimport SwiftUI\n\n");
    for sc in &app.screens {
        o.push_str(&swift_screen(app, n, sc));
        o.push('\n');
    }
    o.push_str(&format!(
        "@MainActor\npublic struct {0}App: View {{\n    @StateObject private var app: NariApp\n    private let api: {0}Api\n\n    public init(api: {0}Api) {{\n        self.api = api\n        _app = StateObject(wrappedValue: NariApp(client: api.client))\n    }}\n\n    public var body: some View {{\n        NariRoot(app: app) {{\n",
        n.app
    ));
    let stack = |sc: &Screen| {
        format!(
            "NavigationStack {{\n                    {}Screen(app: app, api: api)\n                        .toolbar {{\n                            Button(\"Sign out\") {{\n                                Task {{ await app.signOut() }}\n                            }}\n                        }}\n                }}",
            pascal(&sc.name)
        )
    };
    match app.screens.as_slice() {
        [only] => o.push_str(&format!(
            "            {}\n",
            stack(only).replace("\n    ", "\n")
        )),
        many => {
            o.push_str("            TabView {\n");
            for sc in many {
                o.push_str(&format!(
                    "                {}\n                .tabItem {{ Text({}) }}\n",
                    stack(sc),
                    text(&sc.title, false)
                ));
            }
            o.push_str("            }\n");
        }
    }
    o.push_str("        }\n    }\n}\n#endif\n");
    o
}

fn kotlin_api(app: &App, n: &Names, source_sha256: &str) -> String {
    let k = KOTLIN_WORDS;
    let mut o = format!("package {}\n\nimport org.json.JSONObject\n\n", n.package);
    for e in &app.entities {
        let fields: Vec<String> = columns(e)
            .map(|f| format!("    val {}: {},\n", escaped(&f.name, k), kotlin_type(&f.ty)))
            .collect();
        let reads: Vec<String> = columns(e)
            .map(|f| {
                format!(
                    "            {} = o.{}({}),\n",
                    escaped(&f.name, k),
                    kotlin_getter(&f.ty),
                    text(&f.name, true)
                )
            })
            .collect();
        o.push_str(&format!(
            "data class {0}Record(\n{1}) {{\n    companion object {{\n        fun from(o: JSONObject) = {0}Record(\n{2}        )\n    }}\n}}\n\n",
            e.name,
            fields.concat(),
            reads.concat()
        ));
    }
    let policies: Vec<String> = app
        .mobile
        .iter()
        .flat_map(|m| &m.offline)
        .map(|p| {
            format!(
                "{} to OfflinePolicy({}, {}L)",
                text(&p.action, true),
                p.max_queued,
                p.max_age_seconds
            )
        })
        .collect();
    o.push_str(&format!(
        "class {}Api(baseUrl: String, store: NariStore) {{\n    val client = NariClient(\n        NariConfig(\n            baseUrl = baseUrl,\n            app = {},\n            contractVersion = CONTRACT_VERSION,\n            identity = {},\n            scheme = {},\n            offline = mapOf({}),\n            cache = mapOf({}),\n        ),\n        store,\n    )\n",
        n.app,
        text(&app.name, true),
        text(&app.identity.mode, true),
        text(&n.scheme, true),
        policies.join(", "),
        app.mobile
            .iter()
            .flat_map(|m| &m.cache)
            .map(|c| format!("{} to {}L", text(&c.action, true), c.max_age_seconds))
            .collect::<Vec<_>>()
            .join(", ")
    ));
    for a in &app.actions {
        let name = escaped(&camel(&a.name), k);
        let action = text(&a.name, true);
        if a.kind == ActionKind::List {
            o.push_str(&format!(
                "\n    suspend fun {name}(after: String? = null, limit: Int? = null): Page<{0}Record> {{\n        val input = JSONObject()\n        if (after != null) input.put(\"after\", after)\n        if (limit != null) input.put(\"limit\", limit)\n        val (data, stale) = this.client.queryCached({action}, input)\n        return nariPage(data, stale) {{ {0}Record.from(it) }}\n    }}\n",
                a.entity
            ));
            continue;
        }
        let params: Vec<String> = a
            .inputs
            .iter()
            .map(|i| format!("{}: {}", escaped(&i.name, k), kotlin_type(&i.ty)))
            .collect();
        let puts: String = a
            .inputs
            .iter()
            .map(|i| format!(".put({}, {})", text(&i.name, true), escaped(&i.name, k)))
            .collect();
        match queued(app, &a.name) {
            true => o.push_str(&format!(
                "\n    suspend fun {name}({}): Sent<{1}Record> =\n        this.client.sendOrQueue({action}, JSONObject(){puts}).map {{ {1}Record.from(it) }}\n",
                params.join(", "),
                a.entity
            )),
            false => o.push_str(&format!(
                "\n    suspend fun {name}({}): {1}Record =\n        {1}Record.from(this.client.send({action}, JSONObject(){puts}))\n",
                params.join(", "),
                a.entity
            )),
        }
    }
    o.push_str(&format!(
        "\n    companion object {{\n        const val CONTRACT_VERSION = {}\n        const val SOURCE_SHA256 = {}\n    }}\n}}\n",
        n.version,
        text(source_sha256, true)
    ));
    o
}

fn kotlin_screen(app: &App, n: &Names, sc: &Screen) -> String {
    let k = KOTLIN_WORDS;
    let query = app.action(&sc.query).expect("validated query");
    let ent = app.action_entity(query);
    let mut o = format!(
        "@Composable\nfun {}Screen(app: NariApp, api: {}Api) {{\n    val scope = rememberCoroutineScope()\n    val list = remember {{ NariList(app) {{ after -> api.{}(after) }} }}\n",
        pascal(&sc.name),
        n.app,
        escaped(&camel(&sc.query), k)
    );
    for (fi, f) in sc.forms.iter().enumerate() {
        let action = app.action(&f.submit).expect("validated submit");
        for i in &f.inputs {
            let ty = &action.input(&i.name).expect("validated control").ty;
            let init = if *ty == Type::Bool { "false" } else { "\"\"" };
            o.push_str(&format!(
                "    var form{fi}_{} by remember {{ mutableStateOf({init}) }}\n",
                i.name
            ));
        }
    }
    o.push_str(&format!(
        "    LaunchedEffect(Unit) {{ list.refresh() }}\n    LazyColumn(\n        modifier = Modifier.fillMaxSize().padding(16.dp),\n        verticalArrangement = Arrangement.spacedBy(8.dp),\n    ) {{\n        item {{\n            Row(verticalAlignment = Alignment.CenterVertically) {{\n                Text({}, style = MaterialTheme.typography.headlineSmall, modifier = Modifier.weight(1f))\n                TextButton(onClick = {{ scope.launch {{ list.refresh() }} }}) {{ Text(\"Refresh\") }}\n            }}\n        }}\n        item {{ NariNotices(app, list) }}\n",
        text(&sc.title, true)
    ));
    for (fi, f) in sc.forms.iter().enumerate() {
        let action = app.action(&f.submit).expect("validated submit");
        o.push_str(&format!(
            "        item {{\n            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {{\n                Text({}, style = MaterialTheme.typography.titleMedium)\n",
            text(&words(&f.name), true)
        ));
        let mut parse = String::new();
        let mut args = Vec::new();
        let mut reset = String::new();
        for i in &f.inputs {
            let ty = &action.input(&i.name).expect("validated control").ty;
            let state = format!("form{fi}_{}", i.name);
            let label = text(&i.label, true);
            if *ty == Type::Bool {
                o.push_str(&format!(
                    "                Row(verticalAlignment = Alignment.CenterVertically) {{\n                    Checkbox(checked = {state}, onCheckedChange = {{ {state} = it }})\n                    Text({label})\n                }}\n"
                ));
                args.push((i.name.clone(), state.clone()));
                reset.push_str(&format!("                            {state} = false\n"));
                continue;
            }
            let placeholder = i.placeholder.as_ref().map_or(String::new(), |p| {
                format!(
                    "\n                    placeholder = {{ Text({}) }},",
                    text(p, true)
                )
            });
            o.push_str(&format!(
                "                OutlinedTextField(\n                    value = {state},\n                    onValueChange = {{ {state} = it }},\n                    label = {{ Text({label}) }},{placeholder}\n                    singleLine = true,\n                    modifier = Modifier.fillMaxWidth(),\n                )\n"
            ));
            reset.push_str(&format!("                            {state} = \"\"\n"));
            if *ty == Type::Int {
                parse.push_str(&format!(
                    "                        val {state}_value = {state}.trim().toLongOrNull()\n                        if ({state}_value == null) {{\n                            list.problem = {}\n                            return@launch\n                        }}\n",
                    text(&format!("{} must be a whole number.", i.label), true)
                ));
                args.push((i.name.clone(), format!("{state}_value")));
            } else {
                args.push((i.name.clone(), state.clone()));
            }
        }
        let call = call(app, &f.submit, args, k, " = ");
        let work = match queued(app, &f.submit) {
            true => format!("{call}.isQueued"),
            false => format!("{call}\n                            false"),
        };
        o.push_str(&format!(
            "                Button(onClick = {{\n                    scope.launch {{\n{parse}                        val saved = list.run(\"Saved.\") {{\n                            {work}\n                        }}\n                        if (saved) {{\n{reset}                        }}\n                    }}\n                }}) {{ Text(\"Save\") }}\n            }}\n        }}\n"
        ));
    }
    for l in &sc.lists {
        o.push_str(&format!(
            "        item {{ Text({}, style = MaterialTheme.typography.titleMedium) }}\n        if (list.items.isEmpty()) {{\n            item {{ Text(if (list.loading) \"Loading…\" else \"Nothing here yet.\") }}\n        }}\n        items(list.items, key = {{ {} + it.id }}) {{ item ->\n            Card(Modifier.fillMaxWidth()) {{\n                Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {{\n",
            text(&words(&l.name), true),
            text(&format!("{}/", l.name), true)
        ));
        for f in &l.fields {
            let ty = &ent.any_field(f).expect("validated field").ty;
            let value = format!("item.{}", escaped(f, k));
            let shown = match ty {
                Type::Bool => format!("(if ({value}) \"Yes\" else \"No\")"),
                Type::Int => format!("{value}.toString()"),
                _ => value,
            };
            o.push_str(&format!(
                "                    Text({} + {shown})\n",
                text(&format!("{}: ", words(f)), true)
            ));
        }
        for b in &l.buttons {
            let args: Vec<(String, String)> = b
                .arguments
                .iter()
                .map(|a| {
                    let value = match &a.binding {
                        ArgBinding::Item { field } => format!("item.{}", escaped(field, k)),
                        ArgBinding::Literal { value } => literal(value, true),
                    };
                    (a.input.clone(), value)
                })
                .collect();
            let call = call(app, &b.action, args, k, " = ");
            let work = match queued(app, &b.action) {
                true => format!("{call}.isQueued"),
                false => format!("{call}\n                                false"),
            };
            o.push_str(&format!(
                "                    TextButton(onClick = {{\n                        scope.launch {{\n                            list.run({}) {{\n                                {work}\n                            }}\n                        }}\n                    }}) {{ Text({}) }}\n",
                text(&format!("{}: done.", b.label), true),
                text(&b.label, true)
            ));
        }
        o.push_str("                }\n            }\n        }\n        if (list.next != null) {\n            item { TextButton(onClick = { scope.launch { list.more() } }) { Text(\"Load more\") } }\n        }\n");
    }
    o.push_str("    }\n}\n");
    o
}

fn kotlin_screens(app: &App, n: &Names) -> String {
    let mut o = format!(
        "package {}\n\nimport androidx.compose.foundation.layout.Arrangement\nimport androidx.compose.foundation.layout.Column\nimport androidx.compose.foundation.layout.Row\nimport androidx.compose.foundation.layout.fillMaxSize\nimport androidx.compose.foundation.layout.fillMaxWidth\nimport androidx.compose.foundation.layout.padding\nimport androidx.compose.foundation.lazy.LazyColumn\nimport androidx.compose.foundation.lazy.items\nimport androidx.compose.material3.Button\nimport androidx.compose.material3.Card\nimport androidx.compose.material3.Checkbox\nimport androidx.compose.material3.MaterialTheme\nimport androidx.compose.material3.OutlinedTextField\nimport androidx.compose.material3.Surface\nimport androidx.compose.material3.Tab\nimport androidx.compose.material3.TabRow\nimport androidx.compose.material3.Text\nimport androidx.compose.material3.TextButton\nimport androidx.compose.runtime.Composable\nimport androidx.compose.runtime.LaunchedEffect\nimport androidx.compose.runtime.getValue\nimport androidx.compose.runtime.mutableIntStateOf\nimport androidx.compose.runtime.mutableStateOf\nimport androidx.compose.runtime.remember\nimport androidx.compose.runtime.rememberCoroutineScope\nimport androidx.compose.runtime.setValue\nimport androidx.compose.ui.Alignment\nimport androidx.compose.ui.Modifier\nimport androidx.compose.ui.unit.dp\nimport kotlinx.coroutines.launch\n\n",
        n.package
    );
    for sc in &app.screens {
        o.push_str(&kotlin_screen(app, n, sc));
        o.push('\n');
    }
    o.push_str(&format!(
        "@Composable\nfun {0}App(app: NariApp, api: {0}Api) {{\n    val scope = rememberCoroutineScope()\n    MaterialTheme {{\n        Surface(Modifier.fillMaxSize()) {{\n            NariRoot(app) {{\n                Column {{\n",
        n.app
    ));
    if app.screens.len() > 1 {
        o.push_str("                    var tab by remember { mutableIntStateOf(0) }\n                    TabRow(selectedTabIndex = tab) {\n");
        for (i, sc) in app.screens.iter().enumerate() {
            o.push_str(&format!(
                "                        Tab(selected = tab == {i}, onClick = {{ tab = {i} }}, text = {{ Text({}) }})\n",
                text(&sc.title, true)
            ));
        }
        o.push_str("                    }\n                    Column(Modifier.weight(1f)) {\n                        when (tab) {\n");
        for (i, sc) in app.screens.iter().enumerate() {
            let arm = if i + 1 == app.screens.len() {
                "else".to_string()
            } else {
                i.to_string()
            };
            o.push_str(&format!(
                "                            {arm} -> {}Screen(app, api)\n",
                pascal(&sc.name)
            ));
        }
        o.push_str("                        }\n                    }\n");
    } else if let Some(sc) = app.screens.first() {
        o.push_str(&format!(
            "                    Column(Modifier.weight(1f)) {{\n                        {}Screen(app, api)\n                    }}\n",
            pascal(&sc.name)
        ));
    }
    o.push_str("                    TextButton(onClick = { scope.launch { app.signOut() } }) { Text(\"Sign out\") }\n                }\n            }\n        }\n    }\n}\n");
    o
}

fn swift_package(n: &Names) -> String {
    format!(
        "// swift-tools-version:5.9\nimport PackageDescription\n\nlet package = Package(\n    name: \"{0}Client\",\n    platforms: [.iOS(.v17), .macOS(.v14)],\n    products: [.library(name: \"{0}Client\", targets: [\"{0}Client\"])],\n    targets: [.target(name: \"{0}Client\")]\n)\n",
        n.app
    )
}

fn gradle(n: &Names) -> String {
    format!(
        "plugins {{\n    id(\"com.android.library\")\n    id(\"org.jetbrains.kotlin.android\")\n    id(\"org.jetbrains.kotlin.plugin.compose\")\n}}\n\nandroid {{\n    namespace = \"{}\"\n    compileSdk = 34\n\n    defaultConfig {{\n        minSdk = 26\n    }}\n\n    buildFeatures {{\n        compose = true\n    }}\n\n    compileOptions {{\n        sourceCompatibility = JavaVersion.VERSION_17\n        targetCompatibility = JavaVersion.VERSION_17\n    }}\n\n    kotlinOptions {{\n        jvmTarget = \"17\"\n    }}\n}}\n\ndependencies {{\n    implementation(platform(\"androidx.compose:compose-bom:2024.09.00\"))\n    implementation(\"androidx.compose.foundation:foundation\")\n    implementation(\"androidx.compose.material3:material3\")\n    implementation(\"androidx.compose.ui:ui\")\n    implementation(\"org.jetbrains.kotlinx:kotlinx-coroutines-android:1.8.1\")\n    testImplementation(\"junit:junit:4.13.2\")\n    testImplementation(\"org.json:json:20240303\")\n    testImplementation(\"org.jetbrains.kotlinx:kotlinx-coroutines-test:1.8.1\")\n}}\n",
        n.package
    )
}

fn gradle_settings(n: &Names) -> String {
    format!(
        "pluginManagement {{\n    repositories {{\n        google()\n        mavenCentral()\n        gradlePluginPortal()\n    }}\n    plugins {{\n        id(\"com.android.library\") version \"8.5.2\"\n        id(\"org.jetbrains.kotlin.android\") version \"2.0.20\"\n        id(\"org.jetbrains.kotlin.plugin.compose\") version \"2.0.20\"\n    }}\n}}\n\ndependencyResolutionManagement {{\n    repositories {{\n        google()\n        mavenCentral()\n    }}\n}}\n\nrootProject.name = \"{}-client\"\n",
        n.scheme
    )
}

pub fn files(app: &App, source_sha256: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let wants = |t: &str| app.targets.iter().any(|x| x == t);
    if !wants("ios") && !wants("android") {
        return out;
    }
    let n = names(app);
    out.insert(
        "mobile/contract.json".into(),
        ir::canonical(&contract::of(app)) + "\n",
    );
    if wants("ios") {
        let dir = format!("ios/Sources/{}Client", n.app);
        out.insert("ios/Package.swift".into(), swift_package(&n));
        out.insert(format!("{dir}/Nari.swift"), SWIFT_CLIENT.to_string());
        out.insert(format!("{dir}/NariUI.swift"), SWIFT_UI.to_string());
        out.insert(
            format!("{dir}/Api.swift"),
            swift_api(app, &n, source_sha256),
        );
        out.insert(format!("{dir}/Screens.swift"), swift_screens(app, &n));
    }
    if wants("android") {
        let dir = format!("android/src/main/kotlin/{}", n.package.replace('.', "/"));
        let placed = |s: &str| s.replace("__PACKAGE__", &n.package);
        out.insert("android/build.gradle.kts".into(), gradle(&n));
        out.insert("android/settings.gradle.kts".into(), gradle_settings(&n));
        out.insert(
            "android/gradle.properties".into(),
            "android.useAndroidX=true\norg.gradle.jvmargs=-Xmx2g\n".into(),
        );
        out.insert(
            "android/src/main/AndroidManifest.xml".into(),
            "<manifest xmlns:android=\"http://schemas.android.com/apk/res/android\">\n    <uses-permission android:name=\"android.permission.INTERNET\" />\n</manifest>\n".into(),
        );
        out.insert(format!("{dir}/Nari.kt"), placed(KOTLIN_CLIENT));
        out.insert(format!("{dir}/NariUi.kt"), placed(KOTLIN_UI));
        out.insert(format!("{dir}/Api.kt"), kotlin_api(app, &n, source_sha256));
        out.insert(format!("{dir}/Screens.kt"), kotlin_screens(app, &n));
    }
    out
}

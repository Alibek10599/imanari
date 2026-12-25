# The Imanari guide

This guide teaches you to write an Imanari program and run it. It starts with the smallest complete app, explains every part of the language, and then walks through what the runtime does for you: ownership, revision checks, safe retries and crash recovery.

The [web version of this guide](https://alibek10599.github.io/imanari-website/guide.html) has a playground under each example. You can edit the program there and use the app it describes without installing anything. [spec.md](spec.md) is the normative reference when you need the exact rule.

## What a program is

An Imanari program is one `.nr` file that declares a whole app. You do not write handlers, SQL or page templates. You declare:

- **Entities**: the records the app stores, and which field names their owner.
- **Actions**: the only operations that touch those records. An action inserts a record, lists records, or updates one.
- **Screens**: pages made of forms, lists and buttons, each bound to an action.
- **Policy**: who signs in, the request limits, how often a crashed backend may restart, and what an automated repair may change.

The compiler checks the file and turns it into a native Rust backend, a browser UI, a typed description of the app (`ir.json`) and a dependency graph.

Imanari has no functions, loops or expressions in 0.1. Every program is a set of declarations, and the three action kinds are the whole executable vocabulary. That is deliberate: the compiler can prove what each action reads and writes, so it can generate the access checks instead of trusting you to remember them.

## Install

Imanari compiles apps with Cargo, so install Rust with [rustup](https://rustup.rs) first. Then install the `nari` command. On macOS with Apple silicon:

```sh
curl -fsSL https://github.com/Alibek10599/imanari/releases/latest/download/imanari-aarch64-apple-darwin.tar.gz | tar -xz
sudo install imanari-aarch64-apple-darwin/nari /usr/local/bin/nari
```

On Linux, use the `imanari-x86_64-unknown-linux-gnu` or `imanari-aarch64-unknown-linux-gnu` archive the same way. To build from source instead:

```sh
cargo install --locked --git https://github.com/Alibek10599/imanari imanari
```

Check that it works:

```sh
nari --version
```

## Hello, world

Imanari has no `print`. The smallest useful program is an app that stores a line of text for the signed-in user and shows it back. This is [examples/hello/hello.nr](../examples/hello/hello.nr):

```nari
imanari "0.1";

app hello {
  targets = [web];

  identity development {
    mode = local_dev;
  }

  entity Greeting {
    owner_field = owner;

    field text {
      type = Text;
      min_length = 1;
      max_length = 80;
    }

    field owner {
      type = UUID;
    }
  }

  action say {
    kind = insert;
    entity = Greeting;
    access = signed_in;

    input text {
      type = Text;
      min_length = 1;
      max_length = 80;
    }

    set = {
      text: @input.text,
      owner: @actor.id,
    };
  }

  action greetings {
    kind = list;
    entity = Greeting;
    access = signed_in;
  }

  screen home {
    route = "/";
    title = "Hello, world";
    query = greetings;

    form say_hello {
      submit = say;

      input text {
        label = "Say something";
        placeholder = "Hello, world";
      }
    }

    list said {
      source = @query.items;
      fields = [text];
    }
  }

  runtime local {
    bind = "127.0.0.1";
    port = 7332;
    database = ".nari/app.db";
    request_limit_bytes = 65536;
    request_timeout_ms = 5000;
  }

  recovery backend_process {
    target = backend;
    max_restarts = 3;
    window_seconds = 60;
    backoff_ms = [100, 500, 2000];
    after_exhaustion = stop;
  }

  repair local_candidate {
    mode = isolated;
    max_attempts = 0;
    editable_actions = [];
    automatic_release = false;
  }
}
```

Read it top to bottom:

1. `imanari "0.1";` names the language version. Every file starts with it.
2. `app hello { … }` holds everything else. `targets = [web];` builds the browser app; [Mobile clients](#mobile-clients) adds `ios` and `android`.
3. `identity` says how people sign in. `local_dev` gives you two seeded users on your own machine.
4. `entity Greeting` is the stored record. It has a `text` and an `owner`.
5. `action say` inserts a greeting. The text comes from the request and the owner comes from the session.
6. `action greetings` lists the signed-in user's greetings.
7. `screen home` is the page: a form that calls `say`, and a list fed by `greetings`.
8. `runtime`, `recovery` and `repair` are required policy blocks. They are explained under [Policy blocks](#policy-blocks).

## Run it

Put the program in a directory of its own. A project is a directory with exactly one `.nr` file.

```sh
mkdir hello && cd hello
curl -fsSLO https://raw.githubusercontent.com/Alibek10599/imanari/main/examples/hello/hello.nr
nari check
nari dev
```

`nari check` validates the file offline and prints `ok: hello.nr is valid`. `nari dev` builds the app, starts it under a supervisor, and prints a line like this:

```
open: http://127.0.0.1:7332/#bootstrap=…
```

Open that URL. The page signs you in as User A, removes the one-time token from the address bar, and shows the form. Type a greeting and press Save. The bar at the top switches between User A and User B. Stop the app with Ctrl-C.

The first build compiles the backend's dependencies in release mode and takes about a minute. Later builds are fast. To start from a larger example instead, run `nari init myapp`, which creates `myapp/` with a task-list app and its tests.

These are the commands you will use while writing a program:

| Command | What it does |
| --- | --- |
| `nari check` | Parses and validates the file without building anything |
| `nari fmt` | Rewrites the file in the standard layout and keeps your comments; `--check` only reports |
| `nari build` | Writes `.nari/ir.json`, `.nari/graph.json`, the generated Rust and web files, and compiles them |
| `nari dev` | Builds, then runs the app under the supervisor and prints the sign-in URL |
| `nari test` | Runs the generated contract checks and your protected tests against a real build |
| `nari status` | Shows whether the app is running, its restart history and per-action request counts |

Every command accepts `--project PATH` to work on another directory and `--json` for machine-readable output.

## Syntax

The whole grammar is small enough to remember.

- A **property** is `name = value;`.
- A **block** is `kind name { … }` and contains properties and other blocks.
- A **comment** starts with `//` and runs to the end of the line.

Values are one of these:

| Value | Example | Notes |
| --- | --- | --- |
| String | `"My tasks"` | JSON escaping; no interpolation |
| Integer | `200` | Whole numbers only |
| Boolean | `true`, `false` | |
| Symbol | `Text`, `insert`, `Task` | A bare name: a type, a keyword value, or something you declared |
| Reference | `@input.title` | Points at a value the runtime supplies |
| Array | `[title, completed]` | A trailing comma is allowed |
| Object | `{ completed: true }` | A trailing comma is allowed |
| Expression | `@record.count + 1` | Operators over values; see [Expressions and rules](#expressions-and-rules) |

Names use ASCII letters, digits and underscores, and cannot start with a digit. A name must be unique among its siblings of the same kind. Unknown properties, unknown blocks and duplicate keys are errors, so a typo never silently does nothing.

There are five references, and each is valid only where the table says:

| Reference | Valid in | Meaning |
| --- | --- | --- |
| `@input.NAME` | An action's `set`, `id`, `expected_revision` and rules | A declared input of that action |
| `@record.FIELD` | An update action's `set` and rules | A field of the stored record being updated |
| `@actor.id` | An insert action's `set`, for the owner field | The signed-in user's id, taken from the session |
| `@query.items` | A list's `source` | The records returned by the screen's query |
| `@item.FIELD` | A button's `arguments` | A field of the record the button sits next to |

## Entities and fields

An entity is a kind of record. Each `field` block declares one stored value.

```nari
entity Task {
  owner_field = owner;

  field title {
    type = Text;
    min_length = 1;
    max_length = 200;
  }

  field owner {
    type = UUID;
  }

  field completed {
    type = Bool;
    default = false;
  }
}
```

There are four types:

| Type | Holds | Options |
| --- | --- | --- |
| `Text` | A string | `min_length` and `max_length`, counted in characters; the defaults are 0 and 4096 |
| `Int` | A whole number | Limited to ±9,007,199,254,740,991 so every value is exact in a browser |
| `Bool` | `true` or `false` | |
| `UUID` | A lowercase UUID | |

There are no nullable values, floats or implicit casts. A field may have a `default`, which must fit the field's type and bounds.

Every entity also has two fields you do not declare and cannot assign: `id`, a UUID the runtime generates, and `revision`, an integer that starts at 1 and goes up by one on every update.

`owner_field` names the UUID field that says whose record it is. It is required. Every generated query filters on it, which is how [ownership](#ownership) works.

## Actions

An action is a named operation on one entity. Every action has `kind`, `entity` and `access = signed_in`. Mutating actions declare their inputs with `input` blocks, which take the same `type` and bounds as fields. All inputs are required, and a request with an unknown input field is rejected.

| Kind | You write | What it does |
| --- | --- | --- |
| `insert` | `set` | Creates one record owned by the caller and returns it |
| `list` | nothing more | Returns the caller's records, 50 per page by default |
| `update` | `id`, `expected_revision`, `set` | Changes one of the caller's records if its revision still matches, and returns it |

An insert assigns every field that has no default. The owner field must be assigned `@actor.id`; anything else is a compile error.

```nari
action create_task {
  kind = insert;
  entity = Task;
  access = signed_in;

  input title {
    type = Text;
    min_length = 1;
    max_length = 200;
  }

  set = {
    title: @input.title,
    owner: @actor.id,
  };
}
```

An update names the record with `id` and the revision the caller last saw with `expected_revision`. Its `set` may use inputs, literal values or [expressions](#expressions-and-rules). It cannot assign the owner, the id or the revision.

```nari
action complete_task {
  kind = update;
  entity = Task;
  access = signed_in;

  input id {
    type = UUID;
  }

  input revision {
    type = Int;
  }

  id = @input.id;
  expected_revision = @input.revision;
  set = { completed: true };
}
```

A list action takes no inputs of its own. The transport adds `limit` (1 to 100) and `after` (a cursor) for pagination.

Each action becomes one HTTP endpoint, `POST /api/actions/NAME`, with a JSON object as the body. Inserts and updates also require an `Idempotency-Key` header, which is what makes [retries safe](#safe-retries). The generated browser client sends all of this for you.

## Expressions and rules

A `set` value can be computed, and an action can refuse a request with a `require` rule. This action comes from [`examples/counter`](../examples/counter/counter.nr):

```nari
action add {
  kind = update;
  entity = Counter;
  access = signed_in;

  input id {
    type = UUID;
  }

  input revision {
    type = Int;
  }

  input by {
    type = Int;
  }

  require positive_step {
    check = @input.by > 0;
    message = "Add at least one.";
  }

  require within_goal {
    check = @record.count + @input.by <= @record.goal;
    message = "That would go past the goal.";
  }

  id = @input.id;
  expected_revision = @input.revision;
  set = {
    count: @record.count + @input.by,
    reached: @record.count + @input.by == @record.goal,
  };
}
```

`@record.FIELD` is the stored record, read inside the same transaction as the write. It exists only in update actions. Because the value comes from the database and not from the browser, a client cannot send a count of its own.

| Operators | Work on | Give |
| --- | --- | --- |
| `+`, `-`, `*`, unary `-` | Int | Int |
| `<`, `<=`, `>`, `>=` | Int | Bool |
| `==`, `!=` | Two values of the same type | Bool |
| `&&`, `\|\|`, `!` | Bool | Bool |

Multiplication binds tighter than addition, then comparisons, then `&&`, then `||`. Parentheses group. Types never convert on their own, so `@input.by == "1"` is a compile error. Arithmetic is checked: a result outside the safe integer range fails the request with `422 OUT_OF_RANGE` and never wraps around.

A `require` block has a `check`, which must be a Bool expression, and a `message` for the person using the app. When a check is false the request ends with `422 RULE_FAILED`, the rule's name and the message, and nothing is saved. Rules run in name order, after sign-in, input validation, ownership and the revision check, so another user still gets `404` and a stale revision still gets `409`. Insert actions can have rules too, over their inputs. List actions cannot.

## Extensions

When the operators are not enough, write the function in Rust. This comes from [`examples/bookmarks`](../examples/bookmarks/bookmarks.nr):

```nari
extension slugify {
  isolation = wasm;
  returns = Text;

  input title {
    type = Text;
  }
}

action save_bookmark {
  kind = insert;
  entity = Bookmark;
  access = signed_in;

  input title {
    type = Text;
    min_length = 1;
    max_length = 120;
  }

  input url {
    type = Text;
    min_length = 8;
    max_length = 2000;
  }

  require https_only {
    check = is_https(@input.url);
    message = "Use an https:// link.";
  }

  set = {
    title: @input.title,
    url: @input.url,
    slug: slugify(@input.title),
    owner: @actor.id,
  };
}
```

The body lives in `extensions/slugify.rs`, next to the `.nr` file:

```rust
pub fn slugify(title: String) -> String {
    let mut slug = String::new();
    for c in title.chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() {
            slug.push(c);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    slug.chars().take(80).collect()
}
```

An extension takes its inputs in the order you declare them and returns one value. Text and UUID arrive as `String`, Int as `i64` and Bool as `bool`. The file is plain Rust with only the standard library: no crates, no `build.rs`, no other files. A call such as `slugify(@input.title)` works anywhere an expression does, including a `require` check.

`isolation` decides how much you trust the code:

| `isolation` | Runs as | Can do | Use it for |
| --- | --- | --- | --- |
| `wasm` (default) | A fresh WebAssembly sandbox per call, with fuel and memory limits | Compute from its arguments, nothing else | Everything you can, including code an agent wrote |
| `native` | Rust compiled into the backend | Anything the backend process can do | Hot paths you have reviewed, where the sandbox costs too much |

A `wasm` extension cannot read files, the clock, the network or environment variables, and the compiler refuses `include_str!`, `env!` and similar macros that would read the build machine. If it panics, loops forever or returns bad data, the request fails with `500 EXTENSION_FAILED` and nothing is saved. A `native` extension is caught when it panics, and that is all; the action's contract marks it `trust=in_process`, and `nari diff` reports a switch to `native` as a trust widening. Automated repair never edits extension files or adds calls to them.

You need the WebAssembly target once: `rustup target add wasm32-unknown-unknown`.

## Workflows

A workflow does something later, after the request that started it has finished. This comes from [`examples/chores`](../examples/chores/chores.nr):

```nari
workflow remind_later {
  on = add_chore;
  keep_finished_days = 30;

  step pause {
    wait_seconds = 3600;
  }

  step flag {
    run = remind;
    arguments = {
      id: @event.id,
      revision: @event.revision,
    };
  }

  step log {
    run = log_reminder;
    arguments = {
      chore: @event.id,
      title: @event.title,
    };
  }
}
```

Every time `add_chore` commits, an hour later the app calls `remind` on the new chore and then `log_reminder`. `@event` is the record the trigger saved, so `@event.revision` is the revision the chore had then. If the user finished the chore in the meantime, its revision moved on, `remind` answers `409 REVISION_CONFLICT`, and the workflow stops there. Nothing is flagged and nothing is logged. That is usually what "remind me unless I did it" means.

A step either waits (`wait_seconds`) or runs one of the app's insert or update actions. `arguments` must give every input of that action a value of the right type. Steps run in order, as the user whose request started the workflow, so a step can only touch that user's records.

`keep_finished_days` is optional. With it, the record of a workflow that finished is deleted after that many days. Without it, records are kept. A workflow that failed is always kept, so you can look at it.

What you can rely on:

- A workflow starts in the same transaction as its trigger. If the request failed, nothing starts. If the browser retried, the retry starts nothing new.
- Each step happens once. If the backend crashes halfway, the step is retried with the same idempotency key, and the action returns its stored response instead of writing again.
- A step that gets a 4xx answer ends the workflow as `failed`. A 5xx or a timeout is retried up to five times, waiting longer each time.
- Changing a workflow gives it a new version. Running instances of the old version are left alone and finish only on a backend that still has that version, for example the old color during a blue-green release. `nari diff` points this out.

`nari status` shows how many instances of each workflow are running, done and failed.

## Adapters

An adapter tells another service that something happened. Declare the service and its operations, then call an operation from a workflow step:

```nari
adapter notify {
  base_url = "https://hooks.example.com";
  secret = hook_token;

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
```

After `add_chore` commits, the app sends `POST https://hooks.example.com/v1/chores` with the body `{"chore": "...", "title": "..."}`, an `Idempotency-Key` header and `Authorization: Bearer` followed by the value of `NARI_SECRET_HOOK_TOKEN`. Without that variable the app does not start.

Things to know:

- Only workflow steps call adapters, never actions directly, so a slow service never slows a request down.
- Delivery is at least once. A timeout, a 429 or a 5xx is retried with the same `Idempotency-Key`, so the receiving service should ignore a key it has already seen. Any other 4xx fails the instance.
- The URL is fixed in the source and shown in production plans. Arguments go only in the body. For local runs, `NARI_ADAPTER_NOTIFY_URL=http://127.0.0.1:9000` points the adapter at a local server.
- `nari test` runs the app with `NARI_EGRESS=off`, so tests and repair never call real services. Send steps just wait.

## Screens

A screen is one page. It has a `route`, a `title`, and a `query` that names a list action.

```nari
screen tasks {
  route = "/";
  title = "My tasks";
  query = list_tasks;

  form add_task {
    submit = create_task;

    input title {
      label = "Task title";
      placeholder = "What needs doing?";
    }
  }

  list task_list {
    source = @query.items;
    fields = [title, completed];

    button complete {
      label = "Mark complete";
      action = complete_task;
      arguments = {
        id: @item.id,
        revision: @item.revision,
      };
    }
  }
}
```

- A **form** submits to an insert action. Its `input` blocks match the action's inputs by name and add a `label` and an optional `placeholder`. The control type, the required mark and the length limits come from the action.
- A **list** shows the query's records. `fields` picks the columns.
- A **button** inside a list calls an update action for that row. `arguments` must bind every input of the action, either to `@item.FIELD` or to a literal.

The generated page uses native browser controls. It shows loading, empty and error states, blocks double submission, keeps your input when a request fails, and reloads the list after a change. Record content is always rendered as text, never as HTML.

## Policy blocks

Every app has exactly one `identity`, `runtime`, `recovery` and `repair` block. It may have one `canary` block and any number of `remedy` blocks. An app with mobile targets also has one `mobile` block, described in [Mobile clients](#mobile-clients).

`identity` chooses how users sign in. `mode = local_dev` is for development on your own machine. `mode = oidc` with an `issuer` and a `client_id` signs users in through an OpenID Connect provider.

`runtime` holds the limits the backend enforces on every request:

| Property | Allowed | Meaning |
| --- | --- | --- |
| `bind` | `"127.0.0.1"` | The listen address; deployments override it from outside |
| `port` | 1024 to 65535 | The listen port |
| `database` | A path under `.nari/` | The SQLite file |
| `request_limit_bytes` | 1 to 65536 | Largest accepted request body |
| `request_timeout_ms` | 100 to 30000 | How long one request may run |

`recovery` is the restart budget for a crashed backend. `backoff_ms` needs one entry per allowed restart. [Crash recovery](#crash-recovery) shows it working.

`remedy` is optional and may appear several times. It names a call to an outside system that the supervisor may try when the backend keeps failing:

```
remedy clear_poison {
  on = [signal, exit];
  adapter = ops;
  operation = clear;
  max_uses = 2;
  window_seconds = 600;
  verify_seconds = 30;
  compensation = none;
}
```

`on` lists the kinds of failure it applies to: `exit` (a non-zero exit code), `signal` (killed by a signal) and `readiness_timeout`. The operation belongs to an [adapter](#adapters) and takes no inputs. The remedy runs at most `max_uses` times per `window_seconds`. `verify_seconds` is how long the backend must stay up afterwards for the remedy to count as having worked. `compensation = none` states that the call cannot be undone. [Crash recovery](#crash-recovery) explains how one is chosen.

`canary` is optional. With it, a release first sends a share of clients to the new version and only promotes it on evidence:

```
canary guarded {
  traffic_percent = 10;
  window_seconds = 300;
  min_requests = 100;
  max_server_error_increase = 1;
  max_rejection_increase = 5;
  max_latency_ratio_percent = 300;
}
```

For `window_seconds`, `traffic_percent` of clients use the new version. It is promoted only if both versions served at least `min_requests` requests, the new one stayed healthy, its share of 5xx and of 4xx answers is at most that many percentage points above the old one's, and its p95 latency is within the ratio. Otherwise, including when too few requests arrived, everyone goes back to the old version and the new one is removed.

`repair` limits what an automated fix may touch. `editable_actions` lists the actions whose `set` bindings a repair may change. `max_attempts = 0` with an empty list, as in the hello program, switches repair off. With `automatic_release = false`, a validated fix is only applied when you run `nari apply-repair`. With `true`, `nari repair` applies it itself, but only a fix that changes one action, and only once per kind of failure: if the same failure comes back, the next fix waits for you.

## Mobile clients

Add `ios`, `android` or both to `targets` and the same program also builds native client libraries:

```nari
targets = [web, ios, android];
```

`web` stays in the list, and the app then needs one `mobile` block:

```nari
mobile clients {
  contract_version = 1;
  min_client_version = 1;

  offline finish {
    max_queued = 50;
    max_age_seconds = 86400;
    on_conflict = discard;
  }
}
```

`examples/errands` is a complete program with both targets.

### What gets built

`nari build` adds three things under `.nari/generated`:

| Path | What it is |
| --- | --- |
| `ios/` | A Swift package, `<App>Client`, with SwiftUI views |
| `android/` | A Gradle library module in the package `nari.<app>`, with Compose views |
| `mobile/contract.json` | The API contract both were generated from |

Each library has a record type per entity, one function per action, and one view per screen with the same forms, lists and buttons as the browser page. They are libraries, not apps: you create the app project, add the library, and show its root view. Signing, icons and store packaging stay in your project.

In a SwiftUI app:

```swift
import ErrandsClient
import SwiftUI

@main
struct ErrandsMobile: App {
    private let api = ErrandsApi(
        baseURL: URL(string: "https://errands.example.com")!,
        store: FileStore(directory: URL.applicationSupportDirectory.appending(path: "errands"))
    )

    var body: some Scene {
        WindowGroup { ErrandsApp(api: api) }
    }
}
```

In an Android activity:

```kotlin
class MainActivity : ComponentActivity() {
    private lateinit var api: ErrandsApi
    private lateinit var app: NariApp

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        api = ErrandsApi("https://errands.example.com", FileStore(File(filesDir, "errands")))
        app = NariApp(api.client)
        setContent { ErrandsApp(app, api) }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        intent.dataString?.let { url -> lifecycleScope.launch { app.finishSignIn(url) } }
    }
}
```

The store is the one place where the library hands data to your app: it holds the session and the offline queue. `FileStore` keeps them in the app's private files. Implement `NariStore` yourself to keep them in the Keychain or the Keystore.

You can also skip the views and call the API directly, for example `try await api.addErrand(priority: 2, title: "Pick up the parcel", urgent: false)`.

### Signing in

With `mode = oidc`, the sign-in button opens the system browser. After the user signs in, the backend redirects to `nari-<app>://signin`. On iOS the generated view receives that redirect itself. On Android, add an intent filter for the scheme to the activity above, which passes the URL to `finishSignIn`.

With `mode = local_dev`, the sign-in view asks for the bootstrap URL that `nari dev` prints. Paste it before opening it in a browser, because it works once. An Android emulator reaches `nari dev` after `adb reverse tcp:PORT tcp:PORT`, and a development build must allow plain http.

### Contract versions

A phone keeps the client it installed, so the backend has to keep serving older clients. The contract is what a client relies on: the fields of each entity and the inputs and results of each action.

1. Run `nari contract freeze`. It writes `contracts/1.json`. Commit it.
2. From then on `nari check` fails with `E_CONTRACT_CHANGED` if the API no longer matches that file.
3. To change the API, raise `contract_version` and freeze again.
4. With `min_client_version = 1`, the new API must still work for a client built against version 1. Adding an action, adding a field with a default, and widening a text bound are fine. Removing or narrowing something, or adding an input, fails with `E_CLIENT_INCOMPATIBLE` and says what would break.
5. Raise `min_client_version` when you decide to stop serving old clients. They get an "Update required" screen instead of errors.

`nari plan` refuses to deploy an app whose current contract is not frozen.

### Working offline

By default an action needs a connection, and the view says so when there is none. An `offline` block lets one action wait on the device instead:

| Situation | What happens |
| --- | --- |
| No connection when the user saves | The change is stored on the device, up to `max_queued` per action |
| The connection returns | Stored changes are sent in order, each one once, even if an earlier attempt did arrive |
| The record changed in the meantime, or a rule now rejects the change | The change is dropped and the user is told; that is `on_conflict = discard` |
| A change waited longer than `max_age_seconds` | It is dropped unsent |
| The backend is down or busy, or wants a new sign-in | Stored changes are kept and sent later |

A list needs a connection too, unless you give it a `cache` block:

```nari
cache list_errands {
  max_age_seconds = 86400;
}
```

The device then keeps the last page it loaded for that list. With no connection, the same request shows that copy for up to `max_age_seconds`, with a note that it may be out of date. A page the device never loaded is not available, the copy belongs to the user who loaded it, and signing out deletes it.

## Ownership

Every record has an owner, and every action runs as the signed-in user. The compiler adds the owner to each query it generates:

- An insert writes the caller's id into the owner field. The browser never sends it.
- A list returns only rows whose owner is the caller.
- An update only matches a row whose owner is the caller. Someone else's record looks exactly like a record that does not exist, and the answer is `404 NOT_FOUND`.

You cannot write an action that skips the check, because there is no syntax for it. To see it, run the task app and add a task as User A, then switch to User B: the list is empty.

## Revisions and conflicts

Two people, or two browser tabs, can load the same record and both try to change it. An update carries the revision its caller last saw. The backend changes the row only if that revision is still current, and then increments it.

If the revision moved on, the request fails with `409 REVISION_CONFLICT` and nothing is written. The generated page tells the user the item changed and reloads the list. A later write never silently overwrites an earlier one.

## Safe retries

A request can commit on the server and still fail to reach the browser: the connection drops, or the backend crashes after the commit. The client cannot tell whether the change happened.

Every insert and update carries an `Idempotency-Key`. The backend stores the key and the response in the same transaction as the change. When the same user repeats the same action with the same key and the same input, the backend returns the stored response and writes nothing. The generated client keeps a request's key until it gets a definite answer, so pressing Save again after a network error cannot create a duplicate.

Reusing a key with different input is a mistake, and gets `409 IDEMPOTENCY_CONFLICT`.

## Crash recovery

`nari dev` runs the backend as a child of a separate supervisor process. When the backend crashes, the supervisor waits for the next delay in `backoff_ms` and starts it again. Committed data is in the database, so it is still there after the restart.

The budget is `max_restarts` within `window_seconds`. Once it is spent, the supervisor stops, records an incident and reports `StoppedNeedsAttention` instead of restarting forever. `nari status` shows the state, and `nari dev --acknowledge` clears it after you have looked at the cause.

If the app declares remedies, the supervisor chooses between a plain restart and each remedy that applies to this kind of failure. It prefers whatever resolved the same failure before, then something it has not tried, and last something that did not help. A remedy is followed by a restart and uses one restart from the budget. `nari incidents` shows the ranking and the earlier incident behind each choice.

You can inject a crash to watch this happen:

```sh
NARI_FAULT=crash_on_request:create_task nari dev
```

## Testing

`nari test` builds the app and runs two sets of checks against it over real HTTP.

The first set is generated from the program. For every action it checks that an unauthenticated request, a missing CSRF token, an unknown field and an out-of-bounds input are all rejected, and that one user cannot see another's records.

The second set is yours. Each file in `acceptance/` is a scenario written as data:

```json
{
  "name": "a greeting is saved for its author only",
  "covers": ["hello/action/say", "hello/action/greetings"],
  "steps": [
    { "as": "a", "action": "say", "input": { "text": "Hello, world" }, "expect": { "status": 200, "data": { "text": "Hello, world" } } },
    { "as": "b", "action": "say", "input": { "text": "" }, "expect": { "status": 400 } }
  ]
}
```

Each step calls an action as user `a` or `b`. `expect.data` is a subset match. `"save": "task"` keeps a response so that a later step can use `"$task.id"`. These files are called protected tests because an automated repair is never allowed to change them.

## Reading errors

Diagnostics name the file, line and column, an error code, and the id of the declaration at fault:

```
hello.nr:37:14: error E_TYPE: input 'text' is Text but field 'owner' is UUID (no implicit casts) [hello/action/say]
hello.nr:63:17: error E_UNRESOLVED: entity Greeting has no field 'txt' [hello/screen/home/list/said]
```

The first came from assigning `owner: @input.text`. The second came from a list that asked for a field the entity does not have. `nari check --json` gives the same information with byte spans for editors and agents.

The id in brackets is stable. `hello/action/say` stays the same when lines move, and the same id names that action in `ir.json`, the dependency graph, test coverage and incident records.

## Changing a program

Edit the file and run `nari dev` again. When the app starts against a database from an older version of the program, additive changes are applied automatically: new entities, new fields that have a default, and wider text bounds.

Changes that would lose or reinterpret stored data stop startup with `MIGRATION_REQUIRED`. That covers removing or renaming a field, changing a type, and adding a field without a default. `nari diff --base PATH` compares two versions of a program and says which changes apply on their own and which block.

## What 0.1 leaves out

These are rejected with a diagnostic rather than half-supported:

- Public or anonymous access, and sharing a record between users.
- Delete actions, list filters and sorting.
- Division and text operators other than equality. Write an extension instead.
- Floats, dates, nullable fields and references between entities.
- Custom JavaScript, extensions with crate dependencies, calls to external services from anywhere but a workflow step, and reading their answers.
- Offline reads, merging offline changes, and generated mobile app shells.

For deployment with Docker, sign-in with OpenID Connect and the repair pipeline, continue with the [README](../README.md). For exact rules, see the [specification](spec.md).

# Decision records

Each record states the decision, why it was made, and its effect on the SPEC §13 acceptance suite. None of them widens scope or weakens a guarantee unless it says so.

## D1 Oversized request bodies return 413, not 429

SPEC §7 maps "limit exceeded" to 429. 0.1 returns 429 for rate and concurrency limits and `413 PAYLOAD_TOO_LARGE` for bodies over `request_limit_bytes`. A retry-later status for a payload that can never succeed would mislead clients that back off and retry. The inferred contracts list both codes.

Acceptance impact: none. Item 4's input-limit check asserts 413, and the rate limit asserts 429.

## D2 Protected tests are JSON scenarios in `acceptance/`

The grammar has no test syntax, and unknown blocks are errors (§5.1). Protected tests are therefore data files outside the `.nr` source: declarative HTTP steps with subset expectations. They are hashed into context, repair snapshots, and candidates, and the repair path policy forbids edits to `acceptance/`.

Acceptance impact: items 8 and 9 use them as the unchanged protected suite.

## D3 SQLx 0.8.6 rather than 0.9.0

0.9.0 had just been released when implementation started, and 0.8.6 is maintained and has a stable `begin_with("BEGIN IMMEDIATE")` API. Versions are locked in `Cargo.lock`.

Acceptance impact: none.

## D4 Generated apps build against a bundled copy of the runtime

The CLI embeds the `imanari-runtime` manifest and source and writes them to `.nari/generated/runtime/`, next to the generated app, which depends on it as `path = "../runtime"`. The generated tree is position-independent, a released `nari` binary needs no source checkout, and the dependency lock embedded from this workspace still pins every crate. The runtime manifest is standalone (no workspace inheritance), so it can be copied verbatim. Benchmarks build the baseline and the kernel the same way, under `.nari/bench/crates/`. Unchanged files are not rewritten, so Cargo does not rebuild them.

Acceptance impact: none. Earlier builds referenced the checkout's `runtime/` by absolute path.

## D5 `@actor.id` is accepted only as the owner assignment of an insert

§5.2 says set values are literals or `@input` references, with the owner on insert required to be `@actor.id`. Any other use of `@actor` is rejected. This is stricter than permitting it and closes an identity-forwarding path.

## D6 List actions cannot declare inputs

0.1 has no filter semantics, so author inputs on a list could not affect behavior. They are rejected with `E_UNSUPPORTED_FEATURE`, and `limit` and `after` with `E_RESERVED_INPUT`.

## D7 Restart budget across supervisor restarts

Restart attempts are rows in the control DB, counted in a sliding window that a new supervisor never resets. A supervisor's first launch is not a restart, but a crash after it is charged against the persisted window. `StoppedNeedsAttention` blocks `nari dev` until the operator passes `--acknowledge`, which records a transition and keeps the history. Deterministic startup refusals (`MIGRATION_REQUIRED`, configuration errors) stop immediately instead of looping.

Acceptance impact: item 6 verifies exhaustion, refusal, acknowledgement, and an unchanged budget.

## D8 Failed reconciliation records `Stopped` and blocks duplicates

When an unverified process answers on the recorded port, the supervisor records `Stopped` with a `RECONCILE_FAILED` reason, so the control DB never claims a worker it does not manage. Every later start probes the recorded port again. Process IDs are never trusted; ownership is proven by an owner token whose SHA-256 the worker reports.

## D9 Repair budget is per unresolved failure signature

`max_attempts` counts attempts for a failure signature since the last applied repair of that signature. A new incident for an unresolved signature does not reset the budget, while a regression after an applied fix starts a new one. Rejected and inconclusive attempts count, stay visible as precedents, and are never reused.

## D10 Dev and test fault injection through `NARI_FAULT`

Crash points before commit, after commit, on request, and on start are compiled into the runtime and enabled only by an environment variable that the trusted operator or test harness sets. They make the crash and lost-response acceptance checks deterministic.

## D11 Benchmark rate-limit override

`NARI_MUTATIONS_PER_MINUTE` lets the trusted operator raise the per-actor limit (1..1,000,000). The check still runs per request, identically in the generated app and the baseline. It is not a benchmark-only bypass.

## D12 Sandbox resource limits on macOS

Seatbelt confines writes to the workspace, keeps protected fixtures read-only, denies network (loopback inbound only while running), and denies reads of credential directories and the control and app databases. The environment is cleared. A self-test must observe denied writes and connections before isolation is claimed. Wall-clock, CPU, file-size and open-file limits are enforced. Memory and process-count rlimits are not enforced by macOS for this use, and the run phase denies `fork`.

Acceptance impact: item 9's sandbox clause holds on macOS, and other platforms report `SANDBOX_UNAVAILABLE`.

## D14 In-process FIFO writer queue for mutations

SQLite allows one writer. With concurrent `BEGIN IMMEDIATE` transactions, the losers sleep in SQLite's busy handler with coarse backoff, which produced p99 latencies of 10–38 ms and run-to-run p95 swings of 3–4×. Mutations now take an async FIFO lock before `BEGIN IMMEDIATE` and hold it until commit or rollback. The transaction still uses `BEGIN IMMEDIATE`, the receipt primary key still backs idempotency convergence, `synchronous` and the other durability settings are unchanged, and waiting counts toward `request_timeout_ms`.

Acceptance impact: item 5's concurrency tests still pass, and item 12's runtime budgets are now met. The miss recorded before this change stays on record in [progress.md](progress.md).

## D13 Semantic and source hashes

The semantic hash covers the typed IR without spans, so comments, formatting and declaration reordering do not change it. The source hash covers the exact bytes, so any edit makes a captured patch stale (§8).

## D15 The project is named Imanari and the command is `nari`

"Frame" was already taken by a state-machine language with a Rust compiler on crates.io (frame-lang/framec), by Polkadot's FRAME runtime framework, and by the `frame` crate. The language is now Imanari, after the BJJ roll into a leg entanglement. Day-to-day names use the short form `nari`: the CLI, the `.nr` source extension, the `.nari/` artifact directory, `NARI_*` environment variables, and the `nari-*/0.1` artifact schemas. Crates keep the full name (`imanari`, `imanari-runtime`), and source files open with `imanari "0.1";`. The language version stays 0.1, and the tool moves to 0.2.0 because the command, extension and header changed.

Acceptance impact: none. Behavior is unchanged; only names moved.

## D16 Additive schema changes migrate automatically; everything else still stops

Before this, any schema change stopped startup with `MIGRATION_REQUIRED`, so adding one field meant deleting the development database. The database now stores the schema shape next to its fingerprint: each entity's owner field, its create statements, and each field's type and, when the field has a default, an `ALTER TABLE ... ADD COLUMN ... DEFAULT` statement. On a fingerprint mismatch the runtime plans a migration from the stored shape to the compiled one. New entities, new fields with a default, and widened text bounds are applied in one `BEGIN IMMEDIATE` transaction that also swaps the fingerprint (compare-and-set) and appends a row to `_nari_schema_history`. Removed entities or fields, owner or type changes, narrowed bounds, and new fields without a default are refused with a message naming each change, because each of them drops or reinterprets stored data. The planner lives in `imanari-runtime` and the compiler links the same function, so `nari diff` reports exactly what the next start will do. Databases created before this change have no stored shape: they keep working while the fingerprint matches, have the shape recorded on that start, and refuse a mismatch as before.

Acceptance impact: none. The 0.1 guarantee that stored data is never dropped, recreated or reinterpreted still holds, and it is now tested through both outcomes.

## D17 Telemetry is an in-process aggregate behind a bounded queue

§12 asks for batched or queued telemetry with explicit capacity and dropped-event counters, and nothing in 0.1 consumed per-request data. Each action response now pushes one event (action name, HTTP status, elapsed microseconds) into a 1,024-slot queue with `try_send`, so a full queue drops the event and increments a counter instead of slowing the request. One task drains the queue in batches of up to 256 into per-action aggregates: request count, count per status, a fixed latency histogram (100 µs to 30 s) and the maximum. Action names not in the spec share a single `(unknown)` bucket, so attacker-chosen paths cannot grow the map. Events carry no actor, input, idempotency key or request ID. The aggregate is per instance and lost on restart. `GET /_nari/metrics` returns it (`nari-metrics/0.1`) only with the owner token, and `nari status` shows it after checking the worker's owner hash, the same check reconciliation uses before it sends the token. Exporters (OTLP, Prometheus) and persisting aggregates for canary comparison wait for the deployment adapter and staged releases that need them.

Acceptance impact: closes the §12 telemetry gap from 0.1. The benchmark baseline runs on the same runtime routes, so both sides pay the same per-request cost.

## D18 PostgreSQL is chosen at deploy time, and generated code no longer calls SQLx

A `postgres://` URL in `NARI_DATABASE_URL` makes the same binary run on PostgreSQL. The URL is a secret, so it lives in the environment, never in source, logs or error messages, and `runtime.database` stays the development SQLite path. To keep one artifact for both, generated handlers call the runtime (`Pool::fetch_all`, `Conn::fetch_one`, `Conn::fetch_optional`) with typed arguments and column lists, and the runtime binds and decodes for whichever backend is open. SQL uses `$N` placeholders, which both drivers accept. DDL is no longer compiled into the app: the stored schema shape keeps each field's type and default, and the runtime derives `CREATE TABLE` and `ADD COLUMN` statements for its dialect. On PostgreSQL integers are `BIGINT`, booleans stay `0`/`1` integers with a `CHECK` so both backends hold the same values, and `id` uses `COLLATE "C"` so cursor pages keep byte order. The SQLite statements are unchanged, so schema fingerprints, and existing databases, carry over.

SQLite serializes writers in-process (D14). PostgreSQL can have several instances on one database, so each mutation takes `pg_advisory_xact_lock` on its (actor, action, key) before reading the receipt, and revision checks rely on row locks re-evaluating the `WHERE` clause. Startup runs the whole schema check and migration inside one transaction under a fixed advisory lock, so two instances starting together cannot both migrate. A PostgreSQL database that already has tables but no `_nari_meta` is refused, as on SQLite. TLS is not compiled in: `sslmode=require` fails at startup instead of silently connecting in plaintext. TLS comes with the deployment adapter, which decides the certificate roots.

Acceptance impact: none for 0.1. `tests/postgres.rs` runs isolation, replay, cross-instance idempotency, the revision race, restart, migrations and refusals against a throwaway cluster, and CI requires it.

## D19 One deployment adapter: Docker, preview only until production identity exists

The production-web roadmap asks for a single deployment adapter. Docker is the one: an OCI image runs on any Docker engine, local or remote through `DOCKER_HOST`, and it is the artifact most hosts accept. `nari plan` writes the generated app to `.nari/generated`, builds it in `rust:<pinned toolchain>-slim-bookworm`, and copies the binary into `gcr.io/distroless/cc-debian12:nonroot`. Image labels carry the source and semantic hashes, the schema fingerprint and the schema shape, so the next plan reads the deployed schema from the running container instead of from local state. The plan records the endpoint and server version, the image digest, each resource with the action it will take, the authentication mode, the database engine and secret reference, the schema migration computed by the same planner the runtime uses, the readiness signal, the rollback rule, the observed target state, and a cost estimate with basis and date. It is written as canonical JSON under its SHA-256.

`nari release HASH` applies exactly that plan. It refuses a file that no longer matches its hash, a source that changed, a missing image, a different Docker endpoint, a target whose containers or volume changed since the plan (drift), and an unset secret variable. All of these are checked before anything is stopped. Readiness is the `NARI_READY` line with the planned source hash in the container log, which the runtime prints only after the database and schema checks pass and which also works on a remote engine. If the new container is not ready, the previous container is restarted, unless the release migrated the schema: the old binary cannot open the newer schema, so it stays stopped as `<name>-prev`, and the next plan refuses to proceed until someone resolves it. Each attempt is recorded in `.nari/deploy/releases/` with its outcome and a log tail that drops the bootstrap line.

Spec §10 requires production plans to reject development identity. Only `local_dev` exists, so `--production` is refused with `E_DEV_IDENTITY`, and preview plans publish on `127.0.0.1` only. Inside the container the app listens on `0.0.0.0` through the new `NARI_BIND` override, and the Host allow-list is unchanged because the host and container ports match. Secrets are passed by name to `docker run`, so they stay out of argv, plans and records. Docker still stores container environment in its configuration, which is readable by anyone who can control the engine. The runtime now compiles sqlx with rustls and webpki roots, so `sslmode=require` and `verify-full` work against managed PostgreSQL, which closes the TLS gap in D18. Staged releases, telemetry-based promotion and a production identity adapter come next.

Acceptance impact: §11's `plan` and `release` exist for the Docker preview environment. Production plans still fail explicitly.

## D20 Production identity is OpenID Connect through the `openidconnect` crate

§5 allowed only `local_dev`, and §10 forbids production plans with development identity. `mode = oidc` with `issuer` and `client_id` works with any compliant provider, so the app does not depend on one vendor. The issuer must be https, except `http://127.0.0.1` and `http://localhost` for local providers. The runtime uses the maintained `openidconnect` crate, behind an `oidc` feature that generated apps enable only for this mode, because it adds about 120 crates (reqwest and RustCrypto) to the build. At startup the app discovers the provider; if discovery fails, the app is not ready. `/_nari/login` creates a PKCE verifier, nonce and state, keeps them for ten minutes in a map capped at 10,000 entries, sets the state in an HttpOnly `SameSite=Lax` cookie scoped to the callback path, and redirects. `/_nari/callback` requires the cookie to match the state, consumes the pending entry so a callback cannot be replayed, exchanges the code with the verifier over an HTTP client that does not follow redirects, and verifies the ID token's signature, issuer, audience, expiry and nonce. A signature failure refreshes the provider's keys once, so signing-key rotation does not lock users out. The actor ID is a version-8 UUID from SHA-256 of the length-prefixed issuer and `sub`; it is stable across sign-ins and cannot collide across issuers. The label shown in the UI is the email claim, or `sub`. Errors returned by the provider are not echoed. Sessions keep the eight-hour lifetime, are capped at 100,000, and `POST /_nari/logout` ends one with CSRF.

`NARI_PUBLIC_URL` adds the public host and origin to the Host and Origin allow-lists and sets the `Secure` cookie flag when it is https. In oidc mode the bootstrap and dev-select routes are not served, and no bootstrap line is printed. `nari plan --production` now accepts oidc apps. It requires an https `--public-url` and takes `--oidc-secret-env` as a secret reference and `--publish-address` for non-loopback publishing; TLS for the public URL is terminated in front of the container.

Acceptance impact: none for 0.1 apps; `local_dev` output, hashes and the graph snapshot are unchanged. `tests/oidc.rs` signs real RS256 tokens with a mock provider. It checks sign-in, isolation by subject, stable actors, rejection of a wrong audience, issuer, expiry, nonce or signature, a forged or replayed callback, key rotation, sign-out, and https cookie flags.

## D21 Blue-green releases behind an nginx proxy, with expand-compatible schemas

D19 replaced the container in place, so every release had a short outage. Releases are now blue-green. An nginx container (`<name>-proxy`, pinned `nginx:1.30.6-alpine`) owns the published port. It routes over a user-defined Docker network to `<name>-blue` or `<name>-green`, which publish nothing. nginx was chosen over a proxy of our own: its graceful reload is a tested zero-downtime switch, and handling HTTP edge cases is not a place for new code. The route uses a variable upstream with Docker's resolver, so nginx starts and reloads even when a color is down. The active color is read back from the proxy's configuration, and it is part of the plan's observed state, so drift checks cover it.

A release runs the new color next to the active one on the same database. It waits for `NARI_READY` with the planned source hash, checks `/_nari/health` from inside the network, and writes the new route. If `nginx -t` passes it reloads; otherwise it restores the previous file. Then it polls through the proxy until the new source hash answers. After a five-second drain, the old color receives SIGTERM, finishes in-flight requests and is removed. A failure before the switch removes the new color, and traffic never moves (`aborted`). A failure after it routes back (`rolled_back`). The first release creates the proxy after the first color is ready. A container from a D19-style release is refused with `E_LEGACY_DEPLOYMENT`, because the proxy needs its port.

Two runtime changes make the overlap safe. First, the expand step: on a fingerprint mismatch where the stored schema only adds to the compiled one (new entities, new fields with defaults, widened text bounds), the runtime now starts against it unchanged instead of refusing. The old color's inserts get the column defaults, and its reads ignore columns it does not know. A plan whose source is behind the deployed schema says `behind: true` and needs no migration, and `nari diff` lists the difference as `database_ahead_by` instead of `blocked`. The runtime cannot tell an old color during a release from a source that removed a field or narrowed a bound, so both run behind: the column and its data stay, unused, and dropping them is a contract step that needs separate authority (spec §10). A change that both builds cannot accept, such as a different type or owner, is still refused. Second, `mode = oidc` sessions are stored in `_nari_sessions`, keyed by the SHA-256 of the token, so a session created on one color is honored by the next. Each instance caches sessions in memory, so a sign-out reaches other instances' caches only when they next miss. `local_dev` sessions stay in memory, so a preview switch asks the developer to open the new bootstrap link.

Acceptance impact: none for 0.1. The D16 guarantee that data is never dropped or reinterpreted still holds. The relaxation only lets an older build run against a strict superset of its schema. `tests/deploy.rs` releases with a migration while a client polls the app through the proxy every 20 ms: no request fails, both versions answer, the old color is retired, and a release that never becomes ready drops nothing and leaves traffic on the old color. The post-switch route-back is implemented but has no automated test.

## D22 Typed expressions in `set`, and `require` rules, evaluated against the stored record

Roadmap item 3 starts with typed business expressions. Before this, a `set` value was a literal or one input, so nothing could be computed and no request could be refused for a business reason. The value grammar now has `+`, `-`, `*`, the six comparisons, `&&`, `||`, `!`, unary minus and parentheses. Operands are literals, `@input.NAME` and, in update actions, `@record.FIELD`. Insert and update actions may declare `require NAME { check; message }` rules.

The choices that matter:

- **No casts and a closed operator set.** Arithmetic and ordering are Int only, and equality needs two values of the same type. Division, text operators and functions are left out until an app needs them; each would add a failure mode (division by zero, length bounds) that deserves its own rule.
- **Checked arithmetic.** Every arithmetic step must stay inside the safe integer range, or the request ends with `422 OUT_OF_RANGE`. Nothing wraps or saturates.
- **`@record` is read in the transaction.** An update that uses an expression or a rule first selects the record by id and owner. A missing record is `404` and a different revision is `409`, both before any rule runs, so rules never describe a record the caller cannot see or has not seen. The write keeps its atomic id, owner and revision predicate, so on PostgreSQL a value computed from a record that changed in between is discarded as a revision conflict.
- **Rules are part of the contract, not of the repairable surface.** They run in name order, so reordering declarations does not change the semantic hash (D13). A false check returns `422 RULE_FAILED` with the rule's name and the author's message, writes nothing and stores no receipt. A replayed request returns its receipt without running rules again. The repair scope check treats a changed rule as a protected change; `set` expressions on editable actions stay editable.
- **`@actor` stays where D5 put it.** It is not an operand.

Existing programs keep their IR, semantic hash and graph: plain literal and input bindings serialize as before, and the new `rules` keys are omitted when empty. A program that uses the new syntax introduces the edge classes `has_rule` and `reads_field`, which `nari diff` reports as unknown the first time and therefore asks for full validation. The language version stays 0.1 because every 0.1 program is still valid, but older tools reject the new syntax.

Acceptance impact: none for the 0.1 suite. The spec's error mapping gains 422. Generated contract checks skip an entity's record checks when the sample insert is stopped by a rule, and say so.

## D23 Extensions are pure functions, sandboxed by default, with native code as an opt-in

Roadmap item 3 continues with extensions: Rust functions an expression can call when the operators of D22 are not enough, such as building a slug or validating an identifier. The spec already says an in-process Rust extension is trusted code that can exceed its declared effects (§10). The question was how to give authors that power without making every app trust every extension.

The choices that matter:

- **Values in, value out.** An extension takes declared `input` parameters in declaration order and returns one `Text`, `Bool`, `UUID` or `Int`. It cannot read the database, the request or the actor. Rejecting a request stays the job of `require`, so an extension answers a question and a rule decides. A call is an expression, valid wherever D22 allows one.
- **Source has one place and no build.** The body of `extension NAME` is always `extensions/NAME.rs`, next to the `.nr` file: one std-only file, no `Cargo.toml`, no dependencies, no `build.rs` and no proc macros. A symlink or a file over 256 KiB is refused. The file's hash goes into the semantic hash, and the `.nr` hash plus every extension hash form `source_sha256`. Editing an extension therefore makes plans, patches and validated repair candidates stale, and changes the deployed image tag.
- **`isolation = wasm` is the default.** The compiler wraps the file in a generated shim and builds it with `rustc` for `wasm32-unknown-unknown`, with a cleared environment and `#[forbid(unsafe_code)]` on the author's module. The source must not use `include!`, `include_str!`, `include_bytes!`, `env!`, `option_env!`, `macro_rules!` or out-of-line modules, because those read the build machine at compile time. At run time the module is checked for imports and refused if it has any, so it has no host functions at all: no files, clock, network or randomness. Each call gets a fresh instance under wasmi with 20 million units of fuel, 32 MiB of memory and 1 MiB of output, so calls cannot share state and an infinite loop ends as `500 EXTENSION_FAILED`.
- **`isolation = native` is an explicit opt-in to trusted code.** The file is compiled into the backend crate, still under `forbid(unsafe_code)`, and called directly, which is faster and allows any std API. A panic is caught and becomes `500 EXTENSION_FAILED`. Nothing else is enforced. The contract lists the call as `calls:NAME isolation=native trust=in_process`, `nari diff` reports a switch to native as a widening in the `trust` category, and context bundles say so.
- **Repair cannot touch extensions.** Patches may edit only the `.nr` file, and a change to an extension declaration is a scope violation. Adding or removing a call changes the action's contract (its effects and errors), so that is a scope violation too. Candidate builds compile wasm extensions inside the repair sandbox, offline, the same as the backend.
- **Errors are typed.** A trap, fuel exhaustion, a memory limit, malformed output or a non-canonical UUID result gives `500 EXTENSION_FAILED`, with details only in the log. An Int result outside the safe range gives `422 OUT_OF_RANGE`. Nothing is written in either case.

The wasmi engine is behind the runtime's `wasm` feature. A generated app enables it only when it declares a wasm extension, the same way `oidc` works, so apps without extensions build exactly as before. The toolchain pin now includes the `wasm32-unknown-unknown` target. Docker releases compile the modules on the host and copy them into the build context.

Existing programs keep their IR, hashes and graph, because the `extensions` key is omitted when empty. Programs with extensions add `extension` nodes and `calls` edges.

Not done here: extensions with crate dependencies, per-extension fuel limits, and isolation for native code beyond the process boundary. Each needs a concrete app that asks for it.

## D24 Workflows start with their trigger's commit and run each step through the action it names

Roadmap item 3 continues with durable workflows: work that happens after a request has finished, possibly much later, and that must survive restarts and deploys. The spec asks for versioned state, effect receipts and at-least-once recovery (§10). The question was how much new machinery that needs, given that actions already have idempotency receipts, revision checks and owner scoping.

The choices that matter:

- **A workflow is a list of steps started by one action.** `workflow NAME { on = ACTION; step NAME { ... } ... }`. Steps run in declaration order, so unlike rules their order is part of the meaning and of the semantic hash. A step either waits (`wait_seconds`, 1 second to 1 year) or runs an insert or update action of the same app (`run` and `arguments`). Arguments are expressions over `@event`, the record the trigger committed, and may call extensions. A workflow cannot end with a wait, needs at least one step and has at most 32. A chain of workflows that could start itself again is a compile error.
- **Starting is part of the trigger's transaction.** The instance row is written next to the record and the idempotency receipt and commits with them. A replayed request returns its receipt and starts nothing, and a rolled-back request leaves no instance behind.
- **Steps are ordinary action calls.** A run step calls the action's generated handler as the trigger's actor, with an internal idempotency key derived from the instance and the step. Owner scoping, input bounds, rules and revision checks all apply, and the step cannot do anything the user could not. Because the key is fixed per step, a step retried after a crash (between the action's commit and the instance's advance) is answered from its receipt, so effects inside the app happen once. The internal keys contain spaces, which the HTTP Idempotency-Key check refuses, so a client cannot pre-empt them.
- **Failures are classified, not retried blindly.** A 4xx from a step (a stale revision, a failed rule, a missing record) is deterministic and ends the instance as `failed` with that code. A 5xx or a timeout is retried with doubling backoff from one second, up to five attempts, then fails. A wait whose record changed is not an error by itself; the next run step decides, usually with `409 REVISION_CONFLICT`. That makes "remind me in an hour unless I finished it" the natural pattern.
- **Instances are versioned and a backend runs only its own versions.** Each instance stores its workflow's version, a hash of the workflow's IR. The runner selects only versions it was compiled with. After a deploy that changes a workflow, older instances wait untouched. Blue-green keeps running them on the old color while it lives, and a rollback picks them up again. `nari diff` says so on the workflow node, and metrics and `nari status` count running instances from other versions. Nothing reinterprets a half-run instance under a new definition.
- **Claims are leases.** The runner in each backend polls every 250 ms for due instances and claims one with a compare-and-set on its lease. A lease lasts twice the request timeout plus five seconds, which covers the step's whole bounded execution. Two instances of the backend on PostgreSQL therefore never run the same step at the same time, and a crashed backend's claims expire.

The state lives in a `_nari_workflows` table created on startup like the session table, outside the schema fingerprint, so apps without workflows are unaffected. Workflows are protected from repair. A trigger's contract lists `starts:NAME` among its effects, and the graph gains `workflow` and `step` nodes with `starts`, `has_step` and `runs` edges.

Not done here: steps that call external services (that is the adapter slice, and needs reconciliation as well as idempotency), reading the results of earlier steps, cancellation, and retention of finished instances.

## D25 Adapters are declared HTTP operations that only workflow steps can call

Roadmap item 3 ends with external adapters: letting an app tell another system that something happened, without giving generated code or patches a way to reach arbitrary hosts. The questions were where outbound calls may start, how a reviewer sees where data goes, and what delivery guarantee is honest.

The choices that matter:

- **Calls come only from workflow steps.** An action never calls out inside its request, so a slow or failing service cannot hold a transaction open or turn a user's write into a 5xx. A step gets `adapter` and `operation` instead of `run`, with `arguments` built from `@event` like any other step. The trigger's contract gains `sends:ADAPTER.OPERATION via=WORKFLOW delivery=at_least_once`.
- **Destinations are fixed in source and in the plan.** `adapter NAME { base_url = "https://..."; operation NAME { method = post; path = "/..."; input ... } }`. The base URL is https (plain http only for loopback), without query, fragment or credentials. Paths are plain ASCII without query, escapes or `..`. Arguments travel only in the JSON body, never in the URL, and redirects are not followed, so no value can steer a request to another host. Production plans list every adapter, URL and operation under `egress`. `NARI_ADAPTER_<NAME>_URL` overrides the URL for local runs and tests; deployment does not pass it, so a production container talks only to the URL in its reviewed plan.
- **Secrets are names, never values.** `secret = billing_token;` makes the backend read `NARI_SECRET_BILLING_TOKEN` at startup and send it as a bearer token. A backend refuses to start without it, and production plans carry it as an `env:` reference that is resolved at apply time, like the OIDC client secret.
- **Delivery is at least once, keyed for the receiver.** Each request carries an `Idempotency-Key` fixed per instance and step, and a retry after a timeout or a crash reuses it. Exactly-once is up to the receiver, which can deduplicate on that key. A 2xx moves the instance on. A 408, 425, 429, 5xx, timeout or connection error is retried with the workflow's backoff. Any other 4xx fails the instance with `ADAPTER_HTTP_<status>`. Response bodies are not read, so a step cannot feed a remote answer back into the app.
- **Egress is opt-in at build time and off in tests.** The HTTP client (reqwest with rustls, already in the lockfile through openidconnect) is compiled in only for apps that declare an adapter. `nari test`, and therefore repair validation, runs apps with `NARI_EGRESS=off`. That holds send steps instead of sending, so candidate patches never reach real services and need no secrets. Adapters and workflows are protected from repair, and a changed `base_url` shows in `nari diff` as an external-effects change with "egress destination changed".

The lease on a claimed step covers the longest adapter timeout as well as the request timeout. Metrics and `nari status` count adapter answers by status.

Not done here: reading responses, GET and DELETE operations, request signing other than bearer tokens, reconciliation for receivers that cannot deduplicate, and inbound webhooks.

## D26 Canary releases: a declared share of clients, a window, and evidence from both colors

Roadmap item 4 starts with canary deployment. Spec §10 says promotion needs a declared observation window, a minimum evidence volume, correct-behavior checks and a comparison against the baseline, and that missing evidence prevents promotion. Blue-green (D21) moved every client at once on the strength of a health check, so a version that started cleanly and then refused valid requests reached everyone.

The choices that matter:

- **The policy is source.** An optional `canary NAME { traffic_percent; window_seconds; min_requests; max_server_error_increase; max_rejection_increase; max_latency_ratio_percent; }` block. It is part of the policy hash, `nari diff` lists a change to it as release authority, and a repair patch cannot touch it. There is no command-line switch to loosen it for one release.
- **The split is by client, in nginx.** `split_clients` hashes the client address, `X-Forwarded-For` and the user agent, so one client stays on one color for the whole window and never loads a page from one version and posts to the other. A client can pick its bucket by changing those headers. That is harmless, because both colors are reviewed releases of the same app.
- **Evidence comes from the colors, not the proxy.** Every release now starts its color with a random owner token. The release reads `/_nari/metrics` (D17) from both colors inside the Docker network before it splits traffic and again when the window ends, and compares the differences. A color released before this version has no token, so the plan says `blue_green` with the reason, as it does for a first release, where there is nothing to compare against.
- **Six checks, all required.** The canary keeps answering `/_nari/health` with the planned source hash. Neither color restarts. Both serve at least `min_requests` action requests. The canary's 5xx share and its 4xx share are within the declared number of percentage points of the baseline's. Its p95 latency bucket is within the declared ratio of the baseline's. The 4xx comparison is the correct-behavior check: a version that wrongly refuses requests shows up as more rejections, not as errors.
- **No evidence, no promotion.** A window that ends with too few requests is `canary_rejected` with `insufficient evidence`, exactly like a failed check: the proxy routes everything back and the new color is removed. The release record keeps the numbers and each check's result.

`nari release` blocks for the window, which is why it is capped at an hour. If the command is killed during the window, the proxy keeps splitting. The plan's observed state records the leftover canary, and the next release routes everything to the active color before it replaces the leftover. Latency is compared by histogram bucket, so small differences inside one bucket are invisible and a ratio below 250 can fail on adjacent buckets. Workflow outcomes are not compared, because both colors work the same queue.

Acceptance impact: none for 0.1. Apps without a `canary` block keep their hashes, graph and blue-green releases. `tests/deploy.rs` runs a canary against a real Docker engine three times: without traffic (rejected for missing evidence), with traffic on both colors (promoted, baseline retired), and with a version whose rule refuses every request (rejected on the rejection share while the baseline keeps serving). The verdict has unit tests.

## D27 Remedies: declared calls to outside systems, chosen by what resolved the failure before

Roadmap item 4 continues with external operational repair and evidence-based recovery selection. Until now the supervisor had one answer to a crashed backend, a restart, and spec §9 warns never to assume a restart repairs a deterministic failure. Some failures sit outside the app: a poisoned message, a stuck lock, a full cache in a service the app only talks to. The spec asks that such a system be controlled through a declared adapter, limited to the controls it really has, and that each intervention states its preconditions, authority, expected effects, verification and compensation.

The choices that matter:

- **A remedy is a declared adapter call.** `remedy NAME { on; adapter; operation; max_uses; window_seconds; verify_seconds; compensation; }`. It reuses D25 adapters, so the destination is fixed in source, the secret is a name, the call carries an idempotency key (`nari-remedy-<incident>`) and is listed with the app's egress. The operation must have no inputs, because a crash has no event to fill them from. `on` lists the failure classes it applies to (`exit`, `signal`, `readiness_timeout`). `compensation = none` must be written out: the supervisor cannot undo the call, and the declaration says so.
- **The supervisor never grows an HTTP client.** The app binary runs the call in a one-shot mode (`NARI_REMEDY=<name>`), with the same URL checks, no-redirect client and secret handling as workflow steps, and prints the status. `NARI_EGRESS=off` holds it. A remedy is followed by a restart and counts as one restart in the recovery budget, so it cannot extend that budget.
- **Selection is by recorded outcome for the exact signature.** For a failure signature, the candidates are the restart and every remedy whose `on` matches. An intervention whose latest outcome for this signature was a recovery ranks first, an untried one next, and one that did not resolve it last. Only incidents recorded by a compatible compiler, dependency lock, runtime and schema count. The incident stores the whole ranking with the precedent behind each choice.
- **A recovery must hold.** An incident is `recovered_by_restart` or `recovered_by_remedy` when the backend is ready again. If the same failure returns within `verify_seconds` (for a restart, within the recovery window), the earlier incident becomes `recurred` and stops counting as a precedent. A restart that only buys a few seconds therefore loses to an untried remedy next time.
- **Success never widens authority.** `max_uses` per `window_seconds` is a hard limit on each remedy. A remedy with a validated precedent that has spent its uses is listed as excluded, and the supervisor falls back to the restart. A failed call is recorded and falls back to a plain restart in the same incident.

Remedies run only under the local supervisor. A Docker deployment restarts containers through the engine's restart policy and does not call them. Remedies are part of the policy hash, a recovery-authority change in `nari diff`, and protected from repair patches.

Acceptance impact: none for 0.1. Apps without remedies record the same incidents as before, plus `versions.compat_sha256`. `tests/recovery.rs` crashes a backend that stays broken until a mock ops service is called: the first restart fails, the remedy is tried and holds, it leads the ranking on the next crash with that incident as its precedent, and after two uses it is excluded and the restart budget runs out. Ranking has unit tests.

## D28 Automatic repair release: one validated one-action fix per failure signature

Roadmap item 4 ends with narrowly scoped automatic repair releases. Until now a validated candidate was only ever applied by an operator running `nari apply-repair`, and `automatic_release = true` was rejected.

`automatic_release = true` is now accepted when the policy allows at least one attempt and lists at least one editable action. With it, `nari repair` applies a candidate itself right after validating it, through the same `apply` path an operator uses: stored candidate hash, unchanged source, unchanged protected tests, static scope check, and the protected suite in the sandbox once more. The scope stays what the repair policy already allows, `set` bindings of listed actions, and is narrowed further:

- **One action.** A candidate that touches more than one action is validated and left for an operator.
- **Once per failure signature.** If a fix for this signature was already released automatically and the failure is back, the first fix evidently did not hold. The new candidate is validated and waits for an operator (`AUTOMATIC_RELEASE_SPENT`). Compatibility does not matter here; the limit never resets on its own.
- **Recorded authority.** The `Applied` transition stores `authority: policy` or `operator`, and the incident ends `repaired_by_automatic_release` or `repaired_by_local_apply`.

"Release" means the project source now holds the fix. It does not deploy: a deployment is still a reviewed `nari plan` and a `nari release`, which a `canary` policy (D26) gates on evidence. Turning the flag on is a repair-authority change in `nari diff`, and a repair patch cannot change it. Isolation is still required, so off macOS nothing is released.

Acceptance impact: none for 0.1; `automatic_release = false` behaves as before. `tests/repair.rs` releases the seeded fix automatically, then brings the bug back and checks that the second candidate is validated but not applied until an operator applies it.

## D29 Mobile clients are generated libraries over the same actions, and the app shell stays yours

Roadmap item 2 asks for generated SwiftUI and Kotlin Compose views, shared API contracts, and native extension boundaries. `targets` now accepts `ios` and `android` beside `web`. `web` stays required, because the backend always serves the browser client.

For each mobile target `nari build` writes a library, not an app:

- `ios/` is a Swift package named `<App>Client`.
- `android/` is a Gradle library module in the package `nari.<app>`.
- `mobile/contract.json` is the contract both were generated from (D30).

Each library has two files the compiler ships unchanged (the client and the view helpers) and two generated ones: a typed API with one record type per entity and one function per action, and one view per `screen`. The views are the browser client's forms, lists and buttons in native controls. Rules, ownership and revisions are still decided by the backend only.

The boundary to native code is deliberately narrow:

- **The app shell is the developer's.** Bundle identifiers, signing, icons, navigation around the generated screens and store distribution are not generated. This follows the spec: native binaries follow platform distribution rules, and a repair cannot replace code on an installed device.
- **One interface for storage.** Generated code reaches the platform through networking, the UI toolkit and `NariStore`, a two-method key-value interface. The session and the offline queue go through it. A file store is the default; an app that wants the Keychain or the Keystore supplies its own.
- **Extensions stay on the backend.** A device is not trusted to evaluate business rules, so no extension code (D23) ships in a client.

The libraries depend only on the platform SDKs, Jetpack Compose, kotlinx-coroutines and the JSON classes Android already has.

What is verified: CI builds the Swift package on macOS, builds it for iOS with `xcodebuild`, builds the Compose module on Linux, and runs one scenario with each client against a real backend. Nothing is run on a device or a simulator, and there are no UI tests.

Acceptance impact: none for 0.1; a program with `targets = [web]` generates what it did before.

## D30 Client compatibility: frozen contract versions and a checked range of supported clients

An installed mobile client cannot be updated together with the backend, so the spec requires that backend changes account for older clients.

The contract is what a client depends on: every entity's fields and types, every action's kind, entity, inputs and return shape, and the identity mode. The `mobile` block states two numbers: `contract_version`, the version this source describes, and `min_client_version`, the oldest version the backend still serves.

`nari contract freeze` writes the contract to `contracts/<contract_version>.json`, to be committed with the source. Every command that loads the project then checks:

- The current API must equal the frozen file for its version (`E_CONTRACT_CHANGED`). A frozen file is never rewritten. An unfrozen version is a warning, and `nari plan` refuses it (`E_CONTRACT_UNFROZEN`), so nothing is deployed that clients could not have been built against.
- For every version from `min_client_version` up to the current one, the frozen file must exist (`E_CONTRACT_MISSING`) and the current API must still serve a client built against it (`E_CLIENT_INCOMPATIBLE`). Breaking changes are: a removed action; a changed kind, entity or return shape; a removed input; a new input, because all inputs are required; an input that accepts less than before; a removed field; a changed field type; and a changed identity mode. New actions, new fields and wider text bounds are compatible.

The only ways out of `E_CLIENT_INCOMPATIBLE` are to keep the API compatible or to raise `min_client_version`, which is a visible decision to stop serving those clients.

At run time a client sends `X-Nari-Contract`. A version below `min_client_version` gets `426 CLIENT_TOO_OLD`, and the generated views show an update screen. A version above the backend's own gets `400 CLIENT_TOO_NEW`, which happens while a release is still switching and is retried. A request without the header is served as before; the browser client ships with the backend and needs no version.

The check covers shapes, not behaviour. A stricter `require` rule can still reject what an older client sends; `nari diff` reports that, the contract check does not. The `mobile` block is part of the policy hash and cannot be changed by a repair patch.

Acceptance impact: none for 0.1. `tests/mobile.rs` walks a project through freeze, an incompatible change, a compatible one and a missing file, and checks each status code against a running backend.

## D31 Offline writes are opt-in per action, queued with their idempotency key, and dropped on conflict

The spec forbids calling an operation offline-safe without explicit queue, idempotency, conflict and retention semantics. So nothing is queued by default: without a connection an action fails and the view says so.

An `offline ACTION { max_queued; max_age_seconds; on_conflict = discard; }` block inside `mobile` opts one data-changing action in. All four semantics are then fixed:

- **Queue.** When the request cannot reach the backend, the call is stored on the device and replayed in order when a connection returns. At most `max_queued` calls of that action wait; beyond that the action is refused at once.
- **Idempotency.** The call is stored with the idempotency key of its first attempt, so a replay of a request that did arrive returns the stored result instead of writing twice.
- **Conflict.** A replay the backend rejects is dropped and the user is told. That covers a revision conflict and any other definite refusal, such as a failed rule. `discard` is the only value; `merge` and `overwrite` are rejected as unsupported, because the language has no way to state a merge.
- **Retention.** A call older than `max_age_seconds` is dropped unsent. A call queued by one user is never sent under another user's sign-in.

The queue is held, not dropped, when the backend is unreachable, answers 5xx or 429, wants a sign-in, or wants a newer client. Reads are never served from a cache.

Acceptance impact: none for 0.1. The client scenario in `tests/mobile/` queues an update and an insert without a server, replays them, and checks that a stale update is dropped.

## D32 Mobile sign-in: a one-time code bound to the app that started it

The backend's sessions are cookies set by the OpenID Connect callback (D20). A native app cannot read the cookie of the browser that showed the sign-in page, and should not embed that page in its own web view.

For an app with a `mobile` block, `/_nari/login?client_challenge=<hex>` starts the usual sign-in and remembers the challenge, which is the SHA-256 of a random verifier that stays in the app. After a successful callback the backend does not give the browser a session. It stores a one-time code for 60 seconds and redirects to `nari-<app>://signin?code=…`. The app posts the code and its verifier to `/_nari/mobile/session` and receives the session.

- A custom URL scheme can be claimed by another app on the device. That app would get the code but not the verifier, so it gets no session.
- A code works once. A wrong verifier spends it.
- Codes are stored in the database, hashed, so the exchange may reach another instance than the callback did.

The generated views open the system browser for this. A `local_dev` app signs in with the bootstrap token `nari dev` prints instead. Mobile sessions are the same sessions as in the browser, with the same eight-hour lifetime and CSRF token.

Acceptance impact: none for 0.1. `tests/oidc.rs` runs the flow against the test identity provider, including a stolen code, a reused code and an app without mobile clients.

## D33 Hardening after the roadmaps: what the supervisor remembers, and what is deleted

Five gaps from `progress.md` are closed together.

- **Database files.** SQLite gives its WAL and SHM files the mode of the main file. The app and control databases are now created with mode `0600` before SQLite opens them, so the side files are private from the first write. Existing side files are tightened at start.
- **Recovery under verification.** The incident whose recovery is still being verified is stored in the control database with the time left. A supervisor that restarts continues the verification, and a deliberate stop keeps only the time the worker had not yet run. Before this, a restart of `nari dev` forgot it, and a failure that came straight back was never recorded as `recurred`.
- **Incident links.** A new incident names the previous incident with the same failure signature in `supersedes`. When that previous incident was marked `recurred`, it gets the new incident in `revoked_by`: the claim that it was resolved is withdrawn by the incident that disproved it. Nothing else sets `revoked_by`.
- **Workflow records.** `keep_finished_days` on a workflow deletes successfully finished instances after that many days. It is optional and off by default, because deleting records is a choice the source should state. It is not part of the workflow version, so changing it does not strand running instances. Failed instances are never deleted.
- **Readiness timeout.** `NARI_READY_TIMEOUT_MS` sets how long the supervisor waits for a worker to report ready. With the new `hang_on_start` fault it makes the timeout path testable in seconds.

Acceptance impact: none for 0.1. `tests/recovery.rs` covers file modes, the timeout path and verification across a supervisor restart; `tests/workflows.rs` covers retention.

## D35 Metrics export: a Prometheus endpoint behind its own token

Telemetry (D17) could only be read with the owner token, which a deployment generates per color and never shows. Nothing outside could collect it.

`GET /_nari/metrics/prometheus` returns the same counters in the Prometheus text format: requests per action and status, a latency histogram per action, dropped telemetry events, workflow instances per state and adapter calls per outcome. It exists only when the operator sets `NARI_METRICS_TOKEN` (at least 32 printable characters) and answers only `Authorization: Bearer <token>`. `nari plan --metrics-token-env VAR` passes the token to a deployment as a secret, like the database URL.

- **A separate, read-only token.** The owner token can stop the process. A scraper's credential must not, so the two tokens do not open each other's routes.
- **No Host check on this route.** The Host check protects cookie sessions against DNS rebinding. This route takes no cookie, and a scraper reaches the app by a service name the app does not know.
- **Pull, not push.** The app opens no connection for telemetry, so egress stays what the source declares.
- **Still in memory.** Counters restart with the process and are per instance. A scraper keeps the history; during a release it sees whichever color the proxy routes to.

Acceptance impact: none for 0.1. `tests/runtime.rs` covers the token rules, the output and that it carries no payloads or identities.

## D36 Offline reads: the last loaded page, only where the source says so

A generated list was empty without a connection, even right after it had been loaded.

A `cache ACTION { max_age_seconds; }` block inside `mobile` opts one list action in. The client stores the last successful response for that action, together with the request that produced it and the user who made it. When a later identical request fails because there is no connection, it returns the stored page with `stale` set, for at most `max_age_seconds`. The generated views say that the list may be out of date.

- **Explicit, like offline writes (D31).** Showing old data as if it were current is a decision about the data, so it is stated per list.
- **One page, one request.** Only the response to the same input is served. There is no local database, no paging through stored data, and queued changes are not applied to the copy.
- **Only when offline.** A refusal from the backend (signed out, client too old, server error) is shown as it is, never hidden behind old data.
- **Bound to the user.** A copy is never shown to another user, and signing out deletes it. It is stored unencrypted in the app's private storage, like the offline queue.
- **Not part of the contract.** The policy changes what a client keeps, not what the API answers.

Acceptance impact: none for 0.1. The client scenarios in `tests/mobile/` cover a list with no copy, a served copy, a different request and sign-out; `tests/language.rs` covers the policy checks.

# Imanari

Imanari is a small, human-readable system language. A `.nr` file declares data, owner-scoped actions, screens, runtime limits, recovery policy, and repair authority. The compiler turns it into a native Rust backend (Axum + SQLx on SQLite or PostgreSQL), a browser UI built from native controls, a typed IR, and a dependency graph. Agents work from bounded, versioned context bundles instead of reconstructing the project from chat history.

New to the language? Start with [the guide](docs/guide.md), which builds a hello-world app and explains every block. Its [web version](https://alibek10599.github.io/imanari-website/guide.html) has playgrounds you can edit in the browser.

Imanari 0.1 is a developer preview. [docs/spec.md](docs/spec.md) is the normative contract and [examples/fieldwork](examples/fieldwork) the reference app. [docs/progress.md](docs/progress.md) maps every acceptance item to its evidence, and [docs/decisions.md](docs/decisions.md) records spec clarifications.

This is a local vertical slice. It is not a production platform, and it makes no universal security or C++-parity claims (see [Non-claims](#limits-and-non-claims)).

## Requirements

- Rust via rustup. Generated apps pin Rust 1.97.1 through `rust-toolchain.toml`, and rustup installs it on first use.
- macOS for isolated repair, which uses Seatbelt (`/usr/bin/sandbox-exec`). On other platforms repair runs proposal and static validation only and reports `SANDBOX_UNAVAILABLE`.
- Network access for the first `nari build`, which downloads crates once. Later builds work offline.
- Optional: Docker (Engine 23+ with BuildKit) for `nari plan` and `nari release`.
- Optional: Node 22+ and a Chromium (Playwright's headless shell or Chrome) for the browser journey test, and `c++` for the C++ kernel benchmark.

## Install

Imanari compiles apps with Cargo, so install Rust with [rustup](https://rustup.rs) first.

Prebuilt binaries for macOS (Apple silicon) and Linux (x86_64 and arm64) are attached to each [release](https://github.com/Alibek10599/imanari/releases/latest). On macOS:

```sh
curl -fsSL https://github.com/Alibek10599/imanari/releases/latest/download/imanari-aarch64-apple-darwin.tar.gz | tar -xz
sudo install imanari-aarch64-apple-darwin/nari /usr/local/bin/nari
```

On Linux, use `imanari-x86_64-unknown-linux-gnu` or `imanari-aarch64-unknown-linux-gnu` instead. Each archive has a `.sha256` file next to it.

To build from source instead:

```sh
cargo install --locked --git https://github.com/Alibek10599/imanari imanari
```

From a checkout, `cargo build --release` puts the CLI at `target/release/nari`.

## Run the reference app

```sh
cd examples/fieldwork
nari check                           # parse, type, reference and policy checks (offline)
nari fmt --check                     # deterministic formatting; comments are preserved
nari build                           # writes .nari/{ir.json,graph.json,generated/,build/,manifest.json}
nari dev                             # builds, starts the supervisor and app, prints a one-time bootstrap URL
```

Open the printed `open: http://127.0.0.1:7331/#bootstrap=…` URL. The page exchanges the token, removes it from the URL, and sets an HttpOnly, SameSite=Strict session. The dev bar switches between the two seeded users (User A and User B). Stop with Ctrl-C.

The first `nari build` compiles Axum, SQLx and Tokio in release mode, which takes about a minute. To share that cache between projects, set `NARI_TARGET_DIR`.

## Commands

| Command | What it does |
| --- | --- |
| `nari init NAME` | Create `NAME/` with an example app and protected tests; never overwrites |
| `nari fmt [--check]` | Format deterministically, preserving comments; refuses output that changes semantics |
| `nari check` | Validate offline, with diagnostics that carry file, line, column, byte span and node id |
| `nari build` | Write IR, graph, Rust backend, web files, mobile client libraries for `ios` and `android` targets, and the artifact manifest, then compile |
| `nari dev [--acknowledge]` | Run the supervisor and app; `--acknowledge` clears `StoppedNeedsAttention` and keeps the restart history |
| `nari test` | Run generated contract checks plus the protected tests in `acceptance/*.json`; failures become incidents |
| `nari context ID [--max-bytes N]` | Write `.nari/context/<id>/context.md` and `manifest.json` |
| `nari diff --base PATH` | Diff behavior and dependencies against another snapshot |
| `nari status` / `nari incidents [--id ID]` | Show supervisor state, live per-action metrics, and redacted incident records |
| `nari repair ID --proposer fixture\|file:PATH` | Run the isolated repair pipeline; never releases |
| `nari apply-repair ID --candidate HASH` | Explicit local apply after rechecking hashes and protected tests. With `automatic_release = true`, `nari repair` does this itself for a one-action fix, once per failure signature |
| `nari bench [--quick]` | Benchmark report in `.nari/bench/report.json` |
| `nari plan [--name N] [--port P] [--database-url-env VAR] [--metrics-token-env VAR]` | Build the app's Docker image and write a reviewable plan to `.nari/deploy/plans/<hash>.json` |
| `nari release HASH` | Apply exactly that plan after hash, source, artifact and drift checks, then wait for readiness |
| `nari contract freeze` / `nari contract show` | Freeze the API contract into `contracts/<version>.json`, or print it |

Every command accepts `--project PATH` and `--json`.

Exit codes:

- 0: success.
- 1: validation or check failure.
- 2: usage error or unsupported feature.
- 3: execution or environment failure.
- 4: stale precondition or policy rejection.

### Seeded-bug repair walkthrough

From the repository root:

```sh
mkdir /tmp/fw && cp -R examples/fieldwork/. /tmp/fw/
sed -i '' 's/set = { completed: true };/set = { completed: false };/' /tmp/fw/fieldwork.nr
nari --project /tmp/fw test                                  # protected test fails; prints the incident id
nari --project /tmp/fw repair <incident> --proposer fixture  # reproduce, propose, validate in Seatbelt; source untouched
nari --project /tmp/fw apply-repair <incident> --candidate <hash>
```

## Protected tests

`acceptance/*.json` files are declarative HTTP scenarios. They are data, not code, and the repair pipeline cannot modify them:

```json
{ "name": "…", "covers": ["fieldwork/action/complete_task"],
  "steps": [ { "as": "a", "action": "create_task", "input": { "title": "x" }, "expect": { "status": 200 }, "save": "task" },
             { "as": "a", "action": "complete_task", "input": { "id": "$task.id", "revision": "$task.revision" },
               "expect": { "status": 200, "data": { "completed": true } } } ] }
```

`expect.data` is a subset match. `$name.field` substitutes a saved response, `as` is `a`, `b` or omitted (unauthenticated), and `key` pins an idempotency key.

## Deploy with Docker

```sh
nari plan --port 8080                # builds the image, prints resources, schema changes, cost and the plan hash
nari release <plan hash>             # applies exactly that plan
```

Releases are blue-green. An nginx proxy (`<name>-proxy`, pinned `nginx:1.30.6-alpine`) owns the published port and routes over a private Docker network to `<name>-blue` or `<name>-green`. A plan names the image digest, the network, the volume or database secret reference, the new color with its restart policy (from the `recovery` block), the proxy route change, the color it retires, the schema migration, and a cost estimate with its basis and date.

`nari release` refuses a plan whose file, source, image or target changed since it was written. It then:

1. Starts the new color next to the running one, on the same database.
2. Waits for the app to report ready, and checks `/_nari/health` from inside the network.
3. Reloads the proxy to route to the new color, and confirms through the proxy that the new version answers.
4. Lets the old color drain for five seconds, then stops it.

An app with a `canary` block is released as a canary instead of switching at step 3. The proxy sends the declared share of clients to the new color for the declared window, and the release compares both colors' request counts, 5xx and 4xx shares and p95 latency. The new color takes all traffic only if every check passes. If a check fails, or too few requests arrived to judge, everyone is routed back and the new color is removed (`canary_rejected`); the release record keeps the numbers. The first release of an app has nothing to compare against and is plain blue-green, and the plan says so.

If the new color never becomes ready, it is removed and traffic never moves (`aborted`). If it fails after the switch, the proxy routes back (`rolled_back`). Schema changes are additive, so the old color keeps working against the migrated database while both run. Sign-in sessions of `mode = oidc` apps are stored in the database and survive the switch.

A `local_dev` app can only be planned as a preview: the container is published on the host's loopback interface. Production plans (`--production`) need `mode = oidc`, an https `--public-url`, and optionally `--oidc-secret-env VAR` and `--publish-address`; terminate TLS for the public URL in front of the container. With `--database-url-env VAR`, the container uses PostgreSQL and reads the URL from `VAR` at release time. The value never reaches the plan or the release record, but Docker keeps container environment in its own configuration.

## Sign-in with OpenID Connect

```
identity users {
  mode = oidc;
  issuer = "https://accounts.example.com";
  client_id = "fieldwork";
}
```

With `mode = oidc` the app has no seeded users or bootstrap link. `/_nari/login` starts an authorization-code flow with PKCE, a nonce and a state cookie, and `/_nari/callback` exchanges the code and verifies the ID token's signature, issuer, audience, expiry and nonce through the `openidconnect` crate. Each user's actor ID is a UUID derived from the issuer and the token's `sub`, so the same person owns the same rows on every sign-in. The app needs `NARI_PUBLIC_URL` (the URL browsers use, registered with the provider as `<url>/_nari/callback`), and `NARI_OIDC_CLIENT_SECRET` for confidential clients. Session cookies get `Secure` when the public URL is https.

## Environment

| Variable | Purpose |
| --- | --- |
| `NARI_TARGET_DIR` | Cargo target dir for generated apps (default `.nari/build/target`) |
| `NARI_PORT`, `NARI_DATABASE` | Trusted operator override of the declared port (0 picks a free one) and the database path |
| `NARI_DATABASE_URL` | A `postgres://` URL. The app then uses PostgreSQL instead of the SQLite file, over TLS when the URL's `sslmode` asks for it (rustls with the bundled webpki roots) |
| `NARI_PUBLIC_URL`, `NARI_OIDC_CLIENT_SECRET` | For `mode = oidc`: the URL browsers use to reach the app, and the client secret if the provider issued one |
| `NARI_BIND` | Trusted operator override of the listen address; deployment images set `0.0.0.0` inside the container |
| `NARI_FAULT` | Dev and test fault injection: `crash_on_start`, `hang_on_start`, `crash_on_request:<action>`, `crash_before_commit:<action>`, `crash_after_commit:<action>` |
| `NARI_METRICS_TOKEN` | Enables `GET /_nari/metrics/prometheus` for a scraper that sends `Authorization: Bearer <token>` (at least 32 characters). Unset, the route answers 404 |
| `NARI_RELEASE_FAULT` | Test fault injection for `nari release`: `new_color_stops_after_switch` |
| `NARI_READY_TIMEOUT_MS` | How long `nari dev` waits for the backend to report ready before restarting it (100..600000, default 30000) |
| `NARI_SECRET_<NAME>` | The value of an adapter's `secret = <name>`, sent as a bearer token; required at startup |
| `NARI_ADAPTER_<NAME>_URL`, `NARI_EGRESS=off` | Local override of an adapter's base URL, and holding all adapter calls (`nari test` always sets it) |
| `NARI_MUTATIONS_PER_MINUTE` | Operator override of the per-actor mutation limit (default 60); the check still runs |
| `NARI_SANDBOX=none` | Force the no-isolation path (repair reports `SANDBOX_UNAVAILABLE`) |
| `NARI_CHROMIUM`, `NARI_REQUIRE_BROWSER` | Browser for the journey test; with `NARI_REQUIRE_BROWSER` set, a missing browser fails the test instead of skipping it |
| `NARI_REQUIRE_DOCKER` | With it set, a missing Docker engine fails the deployment test instead of skipping it |
| `NARI_PG_BIN`, `NARI_REQUIRE_POSTGRES` | Directory holding `initdb` for the PostgreSQL tests (found on `PATH` or in Homebrew and Debian locations otherwise); with `NARI_REQUIRE_POSTGRES` set, a missing PostgreSQL fails the tests instead of skipping them |

## Tests

```sh
cargo test --workspace     # language, runtime, browser, agent workflow, recovery and repair suites
nari bench                # full benchmark (release CLI recommended: target/release/nari)
```

The suites build generated apps into `target/nari-apps` and run real HTTP against real SQLite, a throwaway PostgreSQL cluster, real worker processes, and real Seatbelt sandboxes. Nothing in them is mocked.

## Layout

| Path | Contents |
| --- | --- |
| `src/syntax.rs`, `src/fmt.rs` | Parser with byte spans and comments, and the formatter |
| `src/semantic.rs`, `src/ir.rs` | Schema, type and reference checks, typed IR, graph, canonical JSON and SHA-256 hashes |
| `src/codegen.rs`, `src/web/` | Rust handler generation (parameterized SQL, structurally escaped literals) and web assets |
| `src/mobile.rs`, `src/mobile/`, `src/contract.rs` | Swift and Kotlin client generation, the client support libraries, and contract freezing with the compatibility check |
| `src/pipeline.rs` | Artifacts, cargo invocation as an argv array, and mapping rustc errors back to Imanari spans |
| `runtime/` | `imanari-runtime`: sessions, CSRF/Origin/Host checks, limits, idempotent transactions, readiness |
| `src/testrun.rs`, `src/launch.rs`, `src/http.rs` | Contract checks, the protected test runner, app launcher, and a minimal HTTP client |
| `src/context.rs`, `src/diff.rs`, `src/patch.rs`, `src/progress.rs` | Context bundles, behavior diff, patch preconditions, and resumable task records |
| `src/supervisor.rs` | Supervisor, control DB, restart budget, reconciliation, and incidents |
| `src/repair.rs`, `src/sandbox.rs` | Repair state machine, fixture proposer, Seatbelt sandbox, and precedents |
| `src/bench.rs`, `bench/baseline/` | Benchmark harness and the hand-written baseline backend |
| `examples/fieldwork/`, `examples/hello/`, `examples/counter/`, `examples/bookmarks/`, `examples/chores/`, `examples/errands/` | Reference app, the guide's hello-world app, an app with expressions and rules, an app with sandboxed Rust extensions, an app with a durable workflow, and an app with iOS and Android clients, each with protected acceptance tests |
| `docs/` | Language guide, specification, decision records and the progress report |
| `tests/` | Integration suites; `scripts/collect-evidence.sh` exports acceptance evidence |

## Implemented and unsupported

Implemented:

- The 0.1 grammar and schema, typed IR and graph, formatter, and diagnostics.
- Typed expressions in `set` values and `require` rules on insert and update actions, with checked integer arithmetic.
- Pure-function Rust extensions, sandboxed as WebAssembly by default or compiled in as trusted native code by explicit choice.
- Durable workflows that wait and then run the app's own actions, started atomically with their trigger and resumed after crashes without repeating a step.
- Outbound adapters: declared HTTPS operations that workflow steps call with an idempotency key, at least once, with destinations listed in production plans.
- Rust and web generation with SQLite or PostgreSQL persistence, and additive schema migrations on startup.
- Local development identity and OpenID Connect sign-in, with CSRF, Origin and Host checks, idempotency receipts, and revision checks.
- Request telemetry, and Docker deployments from reviewed plans with blue-green releases and evidence-gated canaries.
- Mobile clients: generated Swift (SwiftUI) and Kotlin (Compose) libraries, frozen contract versions with a checked range of supported clients, per-action offline queues, per-list offline copies, and sign-in through the system browser.
- Supervisor with persisted budgets and reconciliation, incident records, and declared remedies ranked by what resolved the same failure before.
- Context bundles, behavior diff, and stale-patch rejection.
- The isolated repair pipeline with explicit apply or a narrowly scoped automatic release, and the benchmark harness.

Unsupported so far, each rejected with a diagnostic:

- Identity providers other than OpenID Connect, and migrations that remove, rename or retype stored data.
- Generated mobile app shells (signing, icons, store packaging), a synchronized offline database (lists keep only their last loaded page), and merging offline changes.
- Inbound webhooks, reading adapter responses, extensions with crate dependencies, and access policy expressions.
- Public or anonymous access, list filters, and floats or other types beyond Text, Bool, UUID and Int.
- Division and text operators other than equality.
- Live LLM proposers.

## Limits and non-claims

- `local_dev` identity is a convenience for one developer on one machine. It does not protect against a hostile local user or malware.
- First-party crates and generated code use `#![forbid(unsafe_code)]`. Dependencies, SQLite and the OS still contain unsafe code and remain trusted.
- On macOS, the Seatbelt sandbox enforces filesystem confinement, network denial, a wall-clock limit, and CPU, file-size and open-file rlimits. Memory and process-count rlimits are not enforced by macOS for this use; the run phase instead denies `fork`. `sandbox-exec` is deprecated by Apple but still functional.
- Benchmark results are measurements on one machine with stated baselines. Missed budgets are reported, not hidden.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Report security issues privately as described in [SECURITY.md](SECURITY.md). Changes are listed in [CHANGELOG.md](CHANGELOG.md).

## License

Imanari is under the [Imanari License](LICENSE): the MIT terms, with one exception. The licence grants no rights to Anthropic, PBC or its affiliates. Because of that exception it is not an OSI-approved open-source licence. Versions up to 0.4.0 were released under MIT OR Apache-2.0 and stay under those terms.

Unless you explicitly state otherwise, any contribution you intentionally submit for inclusion in Imanari is licensed as above, without any additional terms or conditions.

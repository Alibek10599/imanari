# Changelog

All notable changes to Imanari are documented here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org/spec/v2.0.0.html). Before 1.0, minor versions may contain breaking changes.

## [Unreleased]

## [0.7.0] - 2026-12-25

### Added

- `keep_finished_days` on a workflow deletes successfully finished instances after that many days. Failed instances are kept (D33).
- Incidents are linked: a new incident names the previous one with the same failure signature in `supersedes`, and an incident whose recovery did not hold gets `revoked_by`.
- `NARI_READY_TIMEOUT_MS` for `nari dev`, and the `hang_on_start` fault.
- `cache LIST_ACTION { max_age_seconds; }` inside `mobile`: the generated clients keep the last loaded page of that list and show it, marked as possibly out of date, when there is no connection (D36).
- Metrics export: `GET /_nari/metrics/prometheus` serves request counts, latency histograms, workflow and adapter counters in the Prometheus text format to a scraper holding `NARI_METRICS_TOKEN`. `nari plan --metrics-token-env VAR` passes the token to a deployment (D35).

### Fixed

- SQLite WAL and SHM files of the app and control databases were created with the process umask. They are now private (`0600`) like the main files.
- `nari release` sent the proxy configuration over `docker exec` standard input, which could arrive truncated on a busy engine and fail the release. It is now passed as an argument.
- A release that routes back to the old color now reports `rolled_back` only after the old color answers through the proxy; before, requests could still get `502` for a moment after the command returned.
- Restarting `nari dev` forgot which recovery was still being verified, so a failure that came straight back was not recorded as `recurred`.

## [0.6.0] - 2026-12-24

### Added

- Mobile targets. `targets = [web, ios, android]` makes `nari build` also write a Swift package with SwiftUI views and a Gradle library module with Compose views. Each has a record type per entity, a function per action and a view per screen. They are libraries: the app project, signing and store packaging stay yours (D29).
- The `mobile NAME { contract_version; min_client_version; }` block, required with a mobile target, and `nari contract freeze` / `nari contract show`. Frozen contracts live in `contracts/<version>.json`. `nari check` fails when the API changes a frozen version (`E_CONTRACT_CHANGED`) or would break a client version that is still served (`E_CLIENT_INCOMPATIBLE`), and `nari plan` refuses an unfrozen contract. Clients send `X-Nari-Contract`; versions below `min_client_version` get `426 CLIENT_TOO_OLD` (D30).
- `offline ACTION { max_queued; max_age_seconds; on_conflict = discard; }` inside `mobile`. The generated clients store that action on the device when there is no connection and send it later with the same idempotency key. A change the backend then rejects is dropped and the user is told (D31).
- Sign-in for mobile apps with `mode = oidc`: the system browser signs the user in and the app exchanges a one-time code, bound to a verifier only it holds, for the session (D32).
- `examples/errands`, an app with both mobile targets and a frozen contract.
- `/_nari/health` reports `contract_version` and `min_client_version`.

## [0.5.0] - 2026-12-24

### Changed

- Licence: from this version on, Imanari is under the [Imanari License](LICENSE), which is the MIT text plus a clause that grants no rights to Anthropic, PBC and its affiliates. It replaces the MIT OR Apache-2.0 dual licence, which still covers versions up to 0.4.0. The new licence is not an OSI-approved open-source licence.

### Added

- Canary releases. An optional `canary NAME { traffic_percent; window_seconds; min_requests; max_server_error_increase; max_rejection_increase; max_latency_ratio_percent; }` block makes `nari release` send that share of clients to the new color for the window and compare both colors' metrics. The new color is promoted only if both served enough requests and every check passes; otherwise the release ends `canary_rejected`, traffic returns to the old color and the release record keeps the evidence. Plans state the strategy and why a canary is skipped (first release, or a baseline without metrics).
- Every released container now gets a random owner token, so its `/_nari/metrics` can be read from inside the deployment network.
- Remedies: `remedy NAME { on; adapter; operation; max_uses; window_seconds; verify_seconds; compensation = none; }` declares a call to an outside system that the supervisor may make when the backend fails. For each failure signature the supervisor ranks the restart and the matching remedies by recorded outcome: what resolved it before, then what is untried, then what did not help. A recovery that does not hold becomes `recurred` and stops counting. Each incident stores the ranking.
- `automatic_release = true` in the `repair` block. `nari repair` then applies a validated candidate itself, if it changes one action and no fix for the same failure signature was released automatically before. Incidents end `repaired_by_automatic_release`, and each apply records whether the policy or an operator authorized it.

### Fixed

- Two `nari plan` runs on one Docker engine no longer corrupt the shared build cache; the cache mounts are locked.
- `nari repair` deletes the sandbox build directory of each attempt and apply when it finishes. Each one used to stay under `.nari/repair` and take several GB.

## [0.4.0] - 2026-12-20

### Changed

- Source files now use the `.nr` extension instead of `.nari`. Rename existing sources; the `nari` command and the `.nari/` build directory keep their names.

### Added

- Typed expressions. A `set` value can be computed with `+`, `-`, `*`, comparisons, `&&`, `||`, `!` and parentheses over literals, `@input.NAME` and, in update actions, `@record.FIELD` (the stored record, read inside the transaction). Types never convert implicitly, and integer arithmetic that leaves the safe range fails the request with `422 OUT_OF_RANGE`.
- `require NAME { check = ...; message = "..."; }` rules on insert and update actions. A false check ends the request with `422 RULE_FAILED`, the rule's name and its message, and nothing is written. Rules run after the ownership and revision checks and cannot be edited by the repair pipeline.
- `examples/counter`, an app that uses both.
- Extensions: `extension NAME { ... }` declares a pure function whose body is the Rust file `extensions/NAME.rs`, callable from any expression. The default `isolation = wasm` runs each call in a fresh WebAssembly sandbox with no host access and fixed fuel, memory and output limits. `isolation = native` compiles the function into the backend as trusted code. A failed call returns `500 EXTENSION_FAILED` and writes nothing. Extension sources count toward `source_sha256`, so editing one makes plans and repair candidates stale.
- `examples/bookmarks`, an app with two sandboxed extensions.
- Workflows: `workflow NAME { on = ACTION; step ... }` starts in the same transaction as its trigger and runs steps that wait (`wait_seconds`) or call one of the app's insert or update actions with arguments built from `@event`, the committed record. Steps run as the trigger's actor with a per-step idempotency key, so a step retried after a crash never writes twice. A 4xx answer ends the instance as failed, and 5xx answers are retried with backoff. Instances keep their workflow's version, and a backend runs only versions it was built with. `nari status` shows running, done and failed counts.
- `examples/chores`, an app with a reminder workflow.
- Adapters: `adapter NAME { base_url; secret; operation NAME { method; path; input ... } }` declares an external HTTP service, and a workflow step with `adapter` and `operation` calls it with a JSON body, a per-step `Idempotency-Key` and the secret from `NARI_SECRET_<NAME>` as a bearer token. Delivery is at least once: 408, 429, 5xx and network errors retry, other 4xx fail the instance. URLs are fixed in source and listed under `egress` in production plans; `NARI_EGRESS=off` holds calls, and `nari test` always sets it.
- The toolchain pin includes the `wasm32-unknown-unknown` target.

### Fixed

- Docker releases no longer fail now and then because nginx reloads before the proxy container has written its PID file.
- A language guide, `docs/guide.md`, and a hello-world example in `examples/hello`.

## [0.3.0] - 2026-11-23

### Added

- Additive schema migrations. When an app starts against a database built from an older schema, new entities, new fields with a default, and widened text bounds are applied in one transaction and recorded in `_nari_schema_history`. Changes that would drop or reinterpret stored data still stop startup with `MIGRATION_REQUIRED`, and the message now names each change.
- `nari diff` lists which schema changes apply automatically and which block startup (`migration.automatic` and `migration.blocked` in JSON).
- OpenID Connect sign-in. `identity { mode = oidc; issuer = "..."; client_id = "..."; }` replaces the development bootstrap with an authorization-code flow (PKCE, nonce, state cookie) through the `openidconnect` crate. Actor IDs derive from the issuer and subject, signing-key rotation is handled, and `POST /_nari/logout` ends a session. `nari plan --production` accepts oidc apps with an https `--public-url`.
- Docker deployments. `nari plan` builds the app image and writes a reviewable plan with the image digest, resources, schema migration, readiness rule and cost estimate. `nari release HASH` applies exactly that plan after checking the file, source, image and target for drift. Releases are blue-green behind an nginx proxy: the new color starts next to the old one, passes readiness and health checks, then traffic switches with a graceful reload and the old color drains. A failed release never moves traffic.
- An older build now starts against a database whose schema only adds to its own, so two versions can share a database during a release.
- `mode = oidc` sessions are stored in the database and survive a switch to another instance.
- PostgreSQL connections can use TLS (rustls with webpki roots), following the URL's `sslmode`.
- PostgreSQL. Set `NARI_DATABASE_URL` to a `postgres://` URL and the same app binary stores its data in PostgreSQL, with startup migrations, idempotency receipts and revision checks that hold across several instances on one database.
- Request telemetry. Apps count requests per action and status and keep a latency histogram, fed through a bounded queue that counts dropped events instead of blocking. `nari status` shows the numbers for the running worker, and the owner-only `GET /_nari/metrics` returns them as `nari-metrics/0.1` JSON.

### Changed

- Generated handlers call the runtime's query helpers (`Pool`, `Conn`, `Arg`, `Col`) instead of SQLx, and `AppSpec` no longer carries DDL: the runtime derives it from the schema shape for the open backend. Hand-written apps on `imanari-runtime` need the same change.

## [0.2.0] - 2026-11-04

### Changed

- Frame is now Imanari. The command is `nari`, source files use the `.nari` extension and open with `imanari "0.1";`, and build artifacts live in `.nari/`. Environment variables, internal routes, headers and cookies use the `nari` prefix (for example `NARI_PORT` and `X-Nari-CSRF`). The crates are `imanari` and `imanari-runtime`, and release archives are named `imanari-<target>.tar.gz`. To migrate a project, rename the `.frame` file, change its first line, and delete the old `.frame/` directory.

## [0.1.0] - 2026-11-03

### Added

- `.frame` parser with byte spans and comments, a comment-preserving formatter, and semantic checks with stable diagnostic codes.
- Deterministic typed IR and dependency graph with semantic and source hashes.
- Rust backend generation (Axum, SQLx, SQLite) and a browser UI built from native controls.
- `frame-runtime`: local development identity, CSRF, Origin and Host checks, idempotency receipts, revision-checked updates, rate and size limits, and a FIFO writer queue.
- Bounded context bundles, behavior diff, and stale-patch rejection for agent workflows.
- A supervisor with its own control database, persisted restart budgets, reconciliation, and redacted incident records.
- An isolated repair pipeline in the macOS Seatbelt sandbox with a deterministic fixture proposer, explicit local apply, and version-compatible precedents.
- `frame bench` with a hand-written baseline backend and a C++ kernel comparison.
- Prebuilt `frame` binaries for macOS (Apple silicon) and Linux (x86_64 and arm64). The CLI bundles `frame-runtime`, so generated apps do not need a source checkout.
- CLI commands: `init`, `fmt`, `check`, `build`, `dev`, `test`, `context`, `diff`, `status`, `incidents`, `repair`, `apply-repair` and `bench`. `plan` and `release` fail as unsupported.

[Unreleased]: https://github.com/Alibek10599/imanari/compare/v0.7.0...HEAD
[0.7.0]: https://github.com/Alibek10599/imanari/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/Alibek10599/imanari/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/Alibek10599/imanari/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/Alibek10599/imanari/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/Alibek10599/imanari/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/Alibek10599/imanari/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/Alibek10599/imanari/releases/tag/v0.1.0

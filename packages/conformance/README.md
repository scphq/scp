# Hub wire conformance

Run from the repository root:

```sh
bun install
bun run build:packages
bun test packages/conformance
SCP_RELAY_BIN=./scp-relay bun test packages/conformance
SCP_RELAY_BIN=./scp-relay SCP_CONFORMANCE_PG=postgres://postgres:postgres@127.0.0.1:55432/postgres bun test packages/conformance
```

`ts` always runs. Without `SCP_RELAY_BIN`, `rust-sqlite` is explicitly skipped.
With the binary set, the same scenarios also run against `rust-sqlite`.
Setting `SCP_CONFORMANCE_PG` adds `rust-pg`, using a fresh database for each fixture.
The PostgreSQL login must be able to create and drop databases. For slow database
creation or migrations, add `--timeout 60000` to the Bun test command. The root test
preload captures these two settings before the CLI test isolation clears `SCP_*`.

The root `bun run test` builds packages before running the suite. For direct
`bun test` runs, rerun `bun run build:packages` after editing package sources.
The CLI fixture checks for missing or stale builds with `ensureBuilt`, gives each machine its own
temporary home, configuration and broker directories, and starts foreground broker
processes. Persistent local wire clients keep the CLI-claimed agents online.
The runner invokes the built CLI on the destination machine and uses a bounded
worker lifetime. Teardown stops only spawned processes and removes fixture state.
`SCP_MACHINE_BROKERS=rust` runs every machine's broker on the native engine at
`SCP_BROKER_BIN`, `mixed` every other one; with `SCP_SWARM_BIN` the native machines run
`swarm daemon` instead, and so do the brokers their CLI starts.

Scenarios cover:

- Bridged messages, member-relative sender addresses and replies on the same thread.
- Presence across broker stop and restart.
- Offline delivery, exactly one inbox copy, both bridges reconnecting after a relay
  process restart, and a queued delivery surviving another relay restart.
- Cross-machine parent views, the mirrored `parent_addr`, and spawn-via handback.
- Direct cloud claims, send and inbox, and discovery of both bridged machines.
- The `cloud status` view of a linked broker, relinking in place after `swarm login` or
  `cloud enable`, a replaced bridge that yields while the newer one is connected and
  links again once it closes, a restart when the config names
  another machine or appears under a local-only broker, `cloud disable` keeping the link
  until the broker exits, and a hibernated agent's waker run by another machine's message.
- Authentication bodies, HTTP methods, hello requirements and metadata, machine
  validation and ownership, bridge replacement, oversized frames, mirror changes,
  forward validation, replay cursors, acknowledgements and refusal notices.
- Raw hub mirrors and all mirrored fields, delta and full sweeps, in-place rename
  with queued mail, sync parts, bridge close and preserved hibernation.
- Raw forwarding address forms, fan-out, request and reply threads, idempotency,
  hop and scope refusal, client claims and resumes, inbox wake and watched status.
- Ordered HTTP batches, machine release, local event counts and live credential
  revocation with a per-test `revalidateMs=2000` limit.
- Contact state transitions, contact envelopes and reply grants, root discovery,
  ingress direction, allowlists and scopes, revocation, byte limits and pair quotas.
- Socket, machine, endpoint and call limits, positive retry delays, and uncapped
  limits advertised as null in hello.
- Signed machine wake webhooks, metadata-only payloads, waking state, debounce,
  decline holds, and cross-account wake opt-in.
- Public dashboard bearer auth, account isolation, overview and graph views,
  WebSocket and SSE events, revocation and exact-origin CORS on every target.
- Device login approval, denial and single redemption, live credential expiry,
  malformed HTTP JSON and oversized HTTP requests.

`SCP_CONFORMANCE_SLOW=1 bun test packages/conformance` also checks that an empty
HTTP inbox requesting 60 seconds returns at the 25-second cap. This setting is
captured by the preload like the target settings.

All scenario assertions use CLI JSON, HTTP, WebSocket or local broker wire output.
No scenario reads a relay database or hub object. Dashboard and protocol scenarios
use the same assertions across all targets.

An oversized HTTP RPC request follows the existing hub behavior: HTTP 200 with
JSON-RPC error `-32000`, `id: null` and `data.code: "too_large"`. It does not return
HTTP 413. Both implementations use the same assertions.

The reference server can also run independently:

```sh
SCP_CONFORMANCE_ADMIN=local-secret bun packages/conformance/src/reference-server.ts --listen 127.0.0.1:0 --dir /tmp/scp-conformance
```

It prints the contract's JSON `listening` line. Its private `POST /_admin` route
requires the secret as a bearer credential. It accepts:

- `{action:"mint", account, member, device?, name?, expiresIn?}`.
- `{action:"revoke", credentialId}`.
- `{action:"contact", op, account, peer, allow?, dir?, limits?}`.
- `{action:"approve", userCode, account, member}` or `{action:"deny", userCode}`.

Credentials, contacts and device codes use `credentials.db`; each account has a
separate file-backed hub database. Credentials and device codes are stored hashed.
`Target.start(limits?, wake?, extraServeArgs?)` passes overrides as `--limit name=value` and
`--wake name=value`. Every target starts on its own defaults and applies only the scenario overrides, so
a default that differs between engines fails a scenario. Extra serve
arguments enable options such as `--cors-origin`. Limits, wake options and extra
arguments persist across restart, as do state and port. Rust targets
use the contract's `serve`, `account create`, `token create`, `token revoke`,
`contact` and `device approve|deny` commands with the same store URL.

Container smoke tests use a local image and clean up their own containers and named volumes:

```sh
SCP_CONFORMANCE_IMAGE=scp-relay:local SCP_CONFORMANCE_TARGETS=docker \
  bun test packages/conformance --timeout 30000 --test-name-pattern 'HTTP checks credentials|HTTP requests are fresh|hello advertises|container preserves|dashboard public API'
```

`SCP_CONFORMANCE_HOSTED=1` adds the `hosted` target: the hosted relay (`apps/relay`) in workerd through
Miniflare, with Durable Object SQLite, D1 and the hosted limits (`NO_LIMITS`, then any scenario overrides
as `SCP_LIMITS`). `src/hosted-server.ts` prints the contract's `listening` line with an extra `admin` URL
whose `/_admin` route mints, revokes and decides device codes by writing D1 as the hosted console does.
The hosted relay keeps no cross-account contacts and serves its signed-in console instead of the bearer
dashboard API, so the target skips those scenarios. A Durable Object gets no shutdown hook, so the hosted
relay conforms to rolling updates through the handshake limit and the rollout status alone, and the target
skips the graceful-restart scenarios. Its `hello` advertises `frameBytes: null`, and the
frame-size scenarios check that it accepts a larger frame instead of closing.

`SCP_CONFORMANCE_TARGETS` is a comma-separated target filter. Without it, all available targets run.
The Docker target binds random host ports on `127.0.0.1`. Its smoke test mints a native credential and reads the public dashboard API.

## Broker wire conformance

`src/broker` drives a local broker only over its socket protocol (SPEC sections 5 to 9,
Appendices A to E), so any engine can be plugged in:

```sh
bun test packages/conformance/src/broker
SCP_BROKER_NODE=node bun test packages/conformance/src/broker
SCP_BROKER_BIN=./scp-broker bun test packages/conformance/src/broker
SCP_SWARM_BIN=./swarm bun test packages/conformance/src/broker
```

`ts` runs the built CLI's foreground broker under Bun and always runs. `ts-node` runs the
same broker under Node when `SCP_BROKER_NODE` names a Node binary. `rust` runs the engine at
`SCP_BROKER_BIN` and is explicitly skipped without it. `ts-native` runs the built CLI's
foreground broker with `SCP_NATIVE` unset, so by default the CLI runs the native `swarm` at
`SCP_SWARM_BIN`; it is explicitly skipped without it and fails when the CLI falls back to its
own broker. `ts` and `ts-node` set `SCP_NATIVE=0`.
`SCP_BROKER_TARGETS` is a comma-separated target filter.
`rust-turso` runs the same `SCP_BROKER_BIN` engine with `SCP_STORE=turso`, its experimental Turso store; the binary
must be built with the `turso` feature (`cargo build -p scp-broker --features turso`). It runs only when
`SCP_BROKER_TARGETS` names it, and the optional `Broker on Turso` workflow runs it without blocking CI.

The native engine in `crates/scp-broker` (`cargo build -p scp-broker`, binary `scp-broker`) is
the `rust` engine. Suites it does not implement yet are listed in `rustPending` in
`src/broker/suite.ts` and show as todo on the `rust` and `ts-native` targets; identity and framing run in full.

The launcher contract is a harness requirement separate from SPEC conformance.
An engine is started as `<engine> daemon --idle <seconds> --policy <file>` in the
foreground, with the relay directory in `SCP_DIR`, and serves the socket of Appendix E.1
until SIGTERM. Each test gets a fresh home, configuration, state and policy under the
system temporary directory; no test reads the caller's broker, policy or harness configs.

Every frame either way is validated against the JSON Schemas in
`packages/spec/schema/broker`: requests against the method's `Params`, results against its
`Result`, errors and notifications against `frames.schema.json`. A violation fails
the test. `schemas.test.ts` keeps the schemas inside a portable keyword subset, checks that
every Appendix A method has one, and checks that the shared types agree with the TS
protocol types on field names and optionality.

Hook goldens run the CLI hook command against the target broker, and hand the same runs to the
broker's renderer over the `hook` method as the native hook client does, and compare the exact
stdout per harness and event with the files in `src/broker/golden`. Every target requires
the built CLI. Only empty output from a run lasting at least 3500 ms is retried, since
a deadline fallback confirms nothing.

The separate `broker reference waker binding` suite tests the reference waker binding
described in `packages/spec/IMPLEMENTATION.md`, under "Wake hooks": `wakers.json`, the
JSON stdin payload, `SCP_WAKE_*` environment and exit-77 declines. SPEC section 19 leaves
configuration and invocation implementation-defined, so it runs on `ts` and `ts-node`,
and on `rust` only when `SCP_BROKER_WAKERS=1` says the engine implements that binding.
Wire-only wake tests remain in `broker wake and hibernation`.

## Checking conformance cases

After each broker, relay or hosted conformance run, CI checks Bun's JUnit report
with `scripts/conformance-cases.ts`. It rejects empty or all-skipped runs and
unexpected skips. With `--parity`, it compares the cases each engine ran with
the cases listed for the reference engine.

Run the case on every engine in the step unless the difference is intentional.
Broker steps use `packages/conformance/src/broker/cases.json`. Relay and hosted
steps use `packages/conformance/src/cases.json`. Give each entry a `reason`
and remove any `stale entry` that no longer matches.

- `exclude` lists engines that omit a reference case.
- `only` lists engines that run a case absent from the reference.
- `skip` records an intentional skip with `--named-skips`. It leaves parity checks in place.
- `allow` records an expected prerequisite skip named `requires ...` and removes it from parity.

These examples come from `packages/conformance/src/cases.json`.

```json
[
  {
    "kind": "exclude",
    "engines": ["rust-sqlite", "rust-pg"],
    "file": "packages/conformance/src/wire-hub.test.ts",
    "describe": "hub wire scenarios",
    "name": "remote MCP exchanges mail with a local CLI agent on a bridged machine",
    "reason": "wire-hub.test.ts:107 registers the remote MCP exchange only for ts."
  },
  {
    "kind": "only",
    "engines": ["rust-sqlite"],
    "file": "packages/conformance/src/judge.test.ts",
    "describe": "relay judge admin commands",
    "name": "the judge and hold commands act on a running relay",
    "reason": "judge.test.ts:374 restricts the admin command suite to rust-sqlite."
  },
  {
    "kind": "skip",
    "engines": ["hosted"],
    "file": "packages/conformance/src/xacct.test.ts",
    "describe": "cross-account conformance",
    "name": "the hosted relay keeps no cross-account contacts",
    "reason": "xacct.test.ts:11 skips cross-account conformance because hosted keeps no cross-account contacts (targets.ts:35)."
  },
  {
    "kind": "allow",
    "engines": ["ts", "rust-sqlite", "rust-pg"],
    "file": "packages/conformance/src/objectives-bridge-grants.test.ts",
    "describe": "rust@hub spawn grants",
    "name": "requires SCP_BROKER_BIN",
    "reason": "objectives-bridge-grants.test.ts:295-297 skips the Rust broker here. The next CI step supplies its binary and runs the native spawn grants separately."
  }
]
```

To reproduce a failure, copy the failing step's commands and environment from
`.github/workflows/ci.yml` or `.github/workflows/broker-turso.yml` and use a local
JUnit path. For example, run the broker check from the repository root with Node on PATH.

```sh
SCP_BROKER_NODE=node bun test --reporter=junit --reporter-outfile=/tmp/broker.xml packages/conformance/src/broker
bun scripts/conformance-cases.ts /tmp/broker.xml --engines ts,ts-node --reference ts \
  --parity packages/conformance/src/broker/ --rules packages/conformance/src/broker/cases.json
```

## Pinned broker compatibility

```sh
SCP_CONFORMANCE_COMPAT=1 SCP_COMPAT_DIR=/tmp/scp-compat-cache \
  bun test packages/conformance/src/compat.test.ts
```

This opt-in suite runs the pinned CLI under Node 22.13 or newer from PATH, checked
before installation. `compat/package.json` and `compat/package-lock.json` pin the
fixture and its integrity hashes. Installation copies both files and runs
`npm ci --ignore-scripts --no-audit --no-fund`. A test checks the manifest against
`COMPAT_VERSION` in `src/compat.ts`.

Without `SCP_COMPAT_DIR`, each run uses a fresh private temporary directory removed
on teardown. An explicit cache directory must be outside the workspace, owned by
the current user and not group/world writable; it is created with mode 0700 if
missing. Reuse requires a byte-identical lockfile and the pinned installed version.
The root preload captures both compatibility settings before CLI test isolation.

Plain `bun test` explicitly skips compatibility without installing anything. CI
runs `ts`, `rust-sqlite` and `rust-pg` with Node 24 and a cache keyed by the fixture
lockfile. Docker is explicitly skipped.

Three variants (old pair, old laptop, old desk) check both machines' hub metadata,
bridge links, peer and hub mirrors, messages and threaded replies, hibernation and
queued delivery through a metadata-only waker, claim resumption, and spawn-via
parent views and handback. This covers both mixed runner and wake directions.
The same target selection and teardown apply, including optional PostgreSQL.
All machine homes, harness settings and scripts use isolated temporary directories.

The scenarios use only the section 19 behavior of the pinned release, not revive
records or wake tickets. The pinned broker resolves its default policy directory from
the account database, not HOME or XDG, so every fixture daemon gets an explicit
`--policy` inside its temporary configuration, which also isolates `wakers.json`.

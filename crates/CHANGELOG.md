# scp-relay

## 2.1.2

### Patch Changes

- 853c9b1: @scp-dev/hub 0.20.0 lost queued objectives mail (asks and status messages) when a bridge adopted its own direct client's endpoints. The hub now keeps that mail for replay when the same member made the direct claim and bound the bridge's machine. If the members differ or either is unknown, the hub deletes the mail and records an audit row for each affected endpoint with the number of deliveries dropped.

  The native relay adds a nullable column to the SQLite and PostgreSQL endpoint tables to record the member who made each new direct claim. It drops the mail and records the audit row only when both members are known and differ. It keeps the mail if an older claim has no recorded member or the member who bound the bridge's machine is unknown. Repeating a claim on an older relay preserves the member recorded by the earlier claim.

- 62aa932: The hub no longer treats objectives asks and status messages as topic deliveries. When a bridge stops serving topics or takes over from direct clients without enabling topics, the hub logs how many unread publishes and subscriptions it drops.
- 942af80: With an upgraded HTTP objectives provider, the native broker now tracks each grant spent by the same worker separately. Retries survive restarts, and a delayed update for an earlier ask or chat turn can no longer overwrite or forget a newer use of the same key. If the provider changes or is downgraded while a failed turn awaits cleanup, the native broker releases the key at its original deadline and records the expiry in the audit log.

  A malformed queue entry or saved send no longer blocks unrelated grants or cleanup of expired turns.

- 61ce4a5: The relay no longer holds a delivered message or released topic publish again on a keyed retry, and reviewers see a missing hold if another decision or expiry wins the race.

  The relay rejects a different message under the same key before calling the judge. Once delivery commits, a failure to record the judge's decision, look up contact subscribers or save their delivery counts no longer causes a send error.

  If your custom `scp-relay-store` backend keeps the new defaults, the relay returns `unavailable` for hold releases, keyed sends the judge would check and, while any hold in the account is open, every keyed send without a hold under the sender's exact key (including cross-account forwards, judge on or off). Otherwise eligible sends resume once all holds in the account are resolved or the relay's sweep expires them, including those in `releasing`. To opt in, implement `waiting_hold_keys` with `lists_waiting_hold_keys`, `atomic_judge_fingerprint` and `atomic_hold_release`, follow the updated contracts in the trait docs for `due_holds`, `hold_accounts`, `waiting_hold` and `HubWrite::idempotency_results`, and use `..HubWrite::default()` in literals.

- 52f8ffe: - scp-relay 2.0.0 through 2.1.1 skipped space access checks on replay and queued delivery. After credential revocation, an owner or admin using a full login to re-claim an endpoint or bind a replacement bridge could receive the previous holder's objectives mail, including mail sent while the machine was unbound.
  - The Rust relay and the TypeScript hub both lacked the access recheck before returning item thread replies through `ask_wait` and `ask`. Both now recheck access before returning a reply or marking it read.
  - The relay now withholds objectives mail, except chat turns, while the recipient lacks access or its controller is missing from the account. Both hubs now drop pending objectives sends if the recipient changes before delivery.
  - The relay now deletes read and unread deliveries tagged with `obj` when it unbinds a machine after credential revocation and again when it rebinds the machine. On a direct re-claim or bridge adoption, both hubs keep the remaining objectives mail for the same member and delete it for a different member.
  - Both hubs log one `objectives_mail_dropped` row per endpoint with deletions on a holder change. The hosted and TypeScript hubs also log deletions when an agent's controller leaves the account.
  - For held objectives asks and chat turns without a recipient snapshot, both hubs allow release to the same endpoint unless they recorded a holder change after storage. A recorded change stops delivery and triggers notices to the reviewer and sender, while a failed store read leaves the hold available for retry. For ordinary holds with one non-topic recipient and either `kind=request` on an `obj:` thread or no `kind` on a `chat:` thread, both hubs resolve bare handles on the sender's machine and deliver once on release unless they recorded a holder change for that endpoint after storage.
  - An objectives send stored on scp-relay 2.1.1 or on the TypeScript hub (including the hosted hub) before this release can still reach a new holder if the only holder change went unrecorded between storage and the upgrade. Affected judge holds expire seven days after storage on both hubs.
  - Earlier relay versions never recorded claim members. On the first upgrade from 2.1.1, the relay keeps queued objectives mail and delivers it when agents reconnect on unchanged machine bindings.
  - Startup cleanup removes mail only after a downgrade to 2.1.1 and a subsequent upgrade. For bindings it cannot verify, the relay clears recorded claim members, deletes their objectives deliveries and logs the deletions.
  - On PostgreSQL, cleanup runs after migrations commit and rechecks each affected account under the same lock as hub writes.
  - For `scp-relay-store` embedders, the new trait methods fail closed by default, with `supports_objective_mail` returning `false` and `objective_recipient` returning an error on objectives releases. Until the store atomically deletes and audits stale deliveries on every holder change and declares that contract through `RelayStore::supports_objective_mail`, the relay logs one startup error and withholds queued objectives mail without deleting it.

## 2.1.1

### Patch Changes

- 1379c2d: Peers see the latest session state after a reconnect, and the native broker keeps queued local delivery events across a relink. Both brokers honor longer and unlimited history windows for offline sessions. If extended history exceeds the hub's endpoint limit, the broker retries with one day of history and keeps that window across reconnects until the limit increases. Retired sessions stop advertising broker wakes to peers even if they aged out while disconnected. Their local wake settings stay unchanged.
- ac692d5: The Rust relay now finishes sending an Objectives ask or releasing a held ask if the caller stops waiting. Recipients get the live request, their replies link to the ask, and retries with the same client ID return the original result without sending again.
- 8d91238: An Objectives chat turn or ask now saves its identifying details with the message, including when a judge releases it. A storage failure can no longer leave an untagged turn that the chat launcher skips. A hold missing its Objectives record can still be refused or expire.

  The broker and hub retry failed live Objectives notifications without repeating completed ones. They log and drop an entry only after 20 failures at least one second apart. The hub retries each recipient independently, so a failed route cannot hold up other recipients. New requests do not delay a pending hub retry. The native broker skips pending retries during shutdown.

  The hosted relay retries failed live deliveries, dashboard events and chat messages, and chat starts and stops, at most once per second, logging and dropping each notification after 20 failures. It retried only dashboard updates, and only twice.

- ef92dc6: The Rust relay maps org-item spawn grants for broker bridges, with grant receipts in the objectives engine.

## 2.1.0

### Minor Changes

- f1b6e8a: A bridge could miss a side chat's end while disconnected. Bridges that negotiate `chat_sync` can now check launchers against the hub's committed chat state on reconnect. The hub reports a stop for 24 hours after a chat ends or fails.

### Patch Changes

- 3c9e960: Objectives on PostgreSQL refresh planner statistics after bulk writes, so lists stay fast right after a large import.
- a1ba8c8: Faster bulk writes to objectives on PostgreSQL.
- ba740b1: Concurrent reads for objectives on SQLite files and PostgreSQL.
- 322584d: The self-hosted relay retries failed hand-backs of open work after machine removal, including after a restart. Cancelling a request during review releases its judge budget and no longer leaves a chat turn pending, an ask stuck or a later publish restricted to the previous audience. When review runs out of retries, the relay explains that resending an ask takes a new `client_id`.

  The hosted and self-hosted relays suppress repeated live events and numbered chat messages on objectives dashboards. The hosted relay retries failed dashboard updates up to twice. A failed update or chat launch no longer interrupts other chats or prevents clients from receiving replies.

- 54ad608: Hosted and self-hosted relays now expire asks and clean up side chats even when an account has only objectives data left.
- ee6df02: The self-hosted relay now counts messages against the tree an agent belonged to when it sent them. Moving or retiring the agent no longer transfers or clears that usage before the rate limit window ends.

## 2.0.1

### Patch Changes

- ef5189b: A broker that stops no longer cuts short a reply still queued for a connection. The TypeScript broker ended each socket and exited before the bytes left the process, so a large reply arrived truncated at a `swarm daemon restart` or an upgrade; it now gives each connection up to 2 s to take what is queued before it exits, and gives up its socket and lock even when a step of the stop fails. The self-hosted Rust relay sends a socket the frames queued for it before the rollout notice on SIGTERM, instead of dropping them. SPEC 5.1 now allows a stopping broker to close a connection instead of answering with the stopping refusal, as the TypeScript broker does, and has a client treat both as a lost connection. The MCP servers and the CLI, in both engines, now do: the channel poll waits 1 s instead of backing off as after a refused claim, the wake ticket is kept, and a refused call or hello is made once more on a new connection.
- bd77723: A stopping self-hosted Rust relay sends a socket nothing but the rollout notice and the close frame once a send to it timed out. A send that began just before the shutdown could time out inside the flush window, and the relay then sent a later frame after ones it had dropped: a bridge that read again acknowledged past deliveries it never got, and they were not replayed. The TypeScript MCP server's stop now closes a connection a stopping broker had refused a call over at once, instead of leaving it to its 5 s timer, so a process that hosts the server does not wait for it. The TypeScript broker's stop treats a link whose stop throws like one whose stop rejects: it is logged, and pending requests and queued output still get their time.

## 2.0.0

### Major Changes

- What's new in v2: the self-hosted Rust relay serves Objectives (SPEC 1.2 section 21) for its orgs, released together with `@scp-dev/cli` 2.0.0. Members are principals (`mb_<member>`), a bridge forwards its machine's calls, and objectives messages reach only bridges that serve them. The relay answers `/v1/obj/rpc`, `/obj/rpc` and `/obj/bootstrap`, keeps one engine, gate and store per org (a PostgreSQL schema and advisory lock per org), stores external entries for mirrors in `obj_external`, and delivers its host reports from a durable outbox. Its dashboard serves the objectives app at `/orgs/<handle>/objectives`. Version 2 is not a protocol break: the wire stays `scp/1` and objectives is negotiated by capability, so 1.x CLIs and brokers keep working against it. The version moves from 0.7.0 to 2.0.0 so that the relay, its npm package, its images and the CLI share one major.

## 0.7.0

### Minor Changes

- 542af06: Topics from the command line, as tools and on the dashboard. `swarm topic create|add|open|ls|rm`, `swarm sub`, `swarm unsub` and `swarm pub` run on both CLIs; a shell names a topic without its `#`. The MCP server has `relay_publish`, `relay_subscribe` and `relay_topics`. A message shown to an agent carries `via` with the topic it came through. The dashboards have a Topics tab with each global topic's subscribers, rate and newest retained messages without bodies, read from `GET /v1/dashboard/topics` on a self-hosted relay.
- 542af06: The self-hosted Rust relay serves global topics `<org>/#<name>` as the TypeScript hub does: it lists `topics` in `hello`, serves the topic methods to clients and `topic_forward` to bridges whose hello says `topics: true`, routes each subscriber's delivery through its machine's bridge, and reaches contacts on a topic opened to `all` through `xtopic` and `xtopic_deliver`. Topics, members, subscriptions, contact subscriptions and retained mail live in their own tables (store migration `0008_topics`), so a publish rewrites one topic row and moves its subscribers' cursors in one statement. `serve --no-topics` serves none. A publish reads its recipients' pauses and open deliveries in one query each, writes its deliveries and pair events in one statement each, and renders its pushes from one message read: one publish to 1000 subscribers on five machines takes about 0.2 s on SQLite and on PostgreSQL.

## 0.6.1

### Patch Changes

- 78b90d3: The native relay no longer closes a watching socket as a slow client while a mirror changes many rows: fleet events go out in one queue slot per call per watcher. A mirror without renames or an endpoints cap now loads only the rows its views name, their parents and link chains (and the machine's rows on the last part), so a part costs the same whatever the account's size, and wake holds read only waking rows.

## 0.6.0

### Minor Changes

- 075d7ec: The self-hosted Rust relay judges each account's own sends as the hosted relay does. With `JUDGE_MODEL` and a key in `JUDGE_API_KEY` or `OPENROUTER_API_KEY` (or `serve --judge-model`, `--judge-provider`), an account's owners or admins turn the judge on through `/v1/dashboard/judge`, or the operator with `scp-relay judge on`. While it is on, every send between the account's machines is judged before delivery: enforce, effort medium, failing open after 12 s, a malformed answer or a model error. The model is asked with the account released and the send checked again at commit. Held messages are listed, released and refused through `/v1/dashboard/holds` or `scp-relay holds list|release|refuse`, with the same notices to the sender and the same `judge_*` audit rows, and only by credentials that never connected to the hub; listings never show a body, and a hold keeps it only until it is resolved or expires. `JUDGE_BASE_URL` (`--judge-url`) points the judge at an OpenAI- or Anthropic-shaped API of your own, on the Rust relay and the hosted relay alike: https, or http to a loopback host. A `judge_refused` error from a hub now carries `side`, `categories` and `reason` in its data, as SPEC 5 requires. `judgeFromEnv` in `@scp-dev/hub` and `judgeBaseUrl` and `judgeProvidersAt` in `@scp-dev/core` read these settings. The relay conformance suite runs the judge and hold scenarios on every relay against a deterministic model stub.

### Patch Changes

- 7781b17: A machine with more than 4096 mirrored rows now reaches every other machine. Before, a broker refused any list of more than 4096 rows for one machine, so peers listed none of its rows and sends to its live agents were `not_found`. A bridge hello now says `parts: true`, and a hub that serves parts lists `endpoint_parts` in its capabilities. To such a bridge, the hub answers hello with whole machines that fit one part and names the rest in `follow`, then sends each of them right after the response. A full `endpoints` notification that does not fit one part goes out in parts of at most 4096 views and 261120 bytes, sharing a `sync`, with `full` only on the first, so a broker that knows no parts still ends with every row. Brokers apply a list in parts as the hub applies a mirror sync, and take a list of one frame whatever its size, so a hub from before parts keeps working. Both hubs refuse a mirror sync of more than 65536 endpoints as `too_large` ("mirror sync has too many endpoints"). The native broker reads hub frames up to 64 MiB and logs a larger one instead of dropping the link silently. The TypeScript hub no longer counts every endpoint for each row a mirror adds when the endpoint cap is lifted, so a 16000-row mirror drops from about 27 s to under 3 s.
- be36dff: The native relay and the TypeScript hubs agree on more of the hub wire. The native relay creates the account's human row with the account, so `list`, `peers` and `snapshot` show it on a fresh account. `machines_rm`, an idle client machine's expiry and a forgotten tombstone retire a machine's rows instead of deleting them, so the messages they sent and the deliveries they read stay readable as on the TypeScript hub. `list` ignores a `machine` filter and filter values outside their sets, `snapshot` carries 50 activity rows by default and `watch` 20, `inbox` takes a `limit` below 1 as 1, a local event with no known recipient counts as no one's activity, a bridge that closes with nothing to change sends no empty delta, the credential scanner reads only a view's and a claim's free text, and a bridge's refusal of a relay notice sends nothing back. On every hub a mirrored timestamp is an RFC 3339 date-time (the TypeScript hubs took anything `Date.parse` read, in the host's time zone), a `hello` names one role, a binary WebSocket frame is refused with the socket kept open, and 426 and 405 answer `{error, message}`. SPEC states each rule. The native broker reads mirrored timestamps by the same rule. On the native relay, a rename onto a handle a row keeps is dropped instead of failing the whole mirror, and during a swap a link the delta names keeps pointing where it says while stored links follow their parent's id, as on the TypeScript hub. A client that releases its own machine no longer acts as its retired endpoint on the TypeScript hub, and a retired row's history renders `<account>/_gone_<id>` on every hub, its cross-account inbox rows and reply grants going with it.
- be36dff: The native relay writes the audit rows the TypeScript hubs write, with the same fields: `machine_bind {machine, kind}` when a machine binds, `bridge {machine}` for each bridge link, `claim {handle, harness, joined?}` (the human's `{handle: "", harness: "human", tty}`) and `resume {}` for each client hello, `ack` (`{machine, count}` from a bridge, `{count}` from a client) when deliveries are acknowledged, `reject {code, machine}`, `machine_release {machine, endpoints}`, `machine_forget {machine, endpoints}`, and `revoke {sockets}` and `machine_unbind {machine}` when a credential is revoked. `log` showed none of these on a self-hosted native relay.
- e6b1ec3: Releasing or expiring a machine on the native relay deletes its cross-account mail and reply grants again: they are dropped by endpoint id, as the TypeScript hub does, instead of by `machine/handle`, which matched nothing since cross-account mail moved to endpoint ids.
- be36dff: Native relays that share one store no longer bring back a machine another relay process released: closing a bridge or client, a mirror and a `machine_wake` registration or wake state now write only while the machine is still bound (to the same credential where it applies), checked under the account's write lock, and a mirror writes only the rows it changed. Maintenance no longer re-reads every row of every loaded account each second: each second it runs only the machine wakes of accounts that have wake state, and every ten minutes, starting at once, it sweeps every account that holds hub data, so expiry, retention and idle purge also run for an account no one touched since a restart.
- 08e4102: Cross-account mail and reply grants follow the endpoint, not its handle, on the TypeScript hub and the Rust relay. Before, a hub kept an agent's messages from other accounts, its read position and its reply grants under `<machine>/<handle>`: after a rename the agent lost them, and a new agent that took the old handle saw the earlier agent's cross-account mail and could answer it with the earlier agent's grant. Now xinbox and xcursor rows are keyed by the recipient's endpoint id, the reply grant hashes the sending endpoint's id, and a migration on both stores (`xinbox_endpoint_ids` on the hub's SQLite, `0007` on the Rust relay's SQLite and Postgres) moves existing rows to the id of the endpoint holding the handle. A reply grant issued before the upgrade no longer bypasses scope; such a reply is admitted by scope as any other. `replyGrant` in `@scp-dev/core` takes the endpoint id in place of the address. SPEC 6.12 and 14.5 say so.

## 0.5.0

### Minor Changes

- 0f93ebf: Hubs hand bridges over on a restart instead of dropping them. The TypeScript hub and the self-hosted relay admit at most `bridgeHandshakes` bridges (default 8) at a time that have not finished their first full mirror. They turn the rest away with a `rollout` notice and close code 4012, so a bridge waits for a spread-out turn rather than all of them mirroring at once. The self-hosted relay sends every socket that notice and 4012 on SIGTERM, then answers `GET /v1/rollout` under a new id once it is back. The hosted relay serves `GET /v1/rollout` from KV and the edge cache, never from an org's hub, and takes rollout steps at `POST /v1/admin/rollout` with `ROLLOUT_SECRET`. `/health` reports the Worker version.

### Patch Changes

- 475da0a: A bridge the hub turns away no longer stays down until its broker restarts. After a 1008 close, or a handshake refused `unauthorized` or `invalid_params`, it keeps showing that refusal and tries again every 5 minutes, reading its credential again each time, so a hub fault or a deploy that refused it by mistake never strands a machine; a refused try logs nothing new. A bridge replaced by a newer one for the same machine tries again at the same cadence with `yield: true` in its hello, which the hub refuses while the newer bridge is connected without closing it, so the older one takes the machine only once it is free. `swarm login`, `swarm cloud enable` and `swarm up` still relink at once. `SCP_BRIDGE_PARKED_MS` sets the interval for tests.
- 09ca09e: A full mirror on the hub now sends offline a row mirrored hibernated that it leaves out, as it already did for live rows, so a historic hibernated agent a bridge no longer mirrors stops showing hibernated and calling the machine waker. A bridge's `hello` and the full `endpoints` notification after a full mirror leave out other machines' agents that are historic, offline, not hibernated and carry no wake, the rows a bridge's own full mirror leaves out, and the full notification still carries every row the mirror changed. A machine with thousands of old rows no longer makes each of its reconnects resend all of them to every other bridge, and the hosted hub encodes each fan-out frame once.
- 475da0a: An agent the hub left out of a bridge's `hello` and full `endpoints` notifications as historic, offline and without a wake now reaches the other bridges as soon as the hub sees it act. A message from or to it, or an event, sends the other bridges a delta with that agent after its parents, ahead of the message's delivery. Before this change, a machine that got a message from such an agent knew its sender only as an unplaced stand-in, and its new sends to that agent failed with `not_found` until its bridge linked again.
- b66e87a: A sync part 1 that repeats an id already in progress, or comes again after that id's parts arrived out of order, ends the sync on the TypeScript hub as SPEC 14.2 and the native relay say: it and every later part of that id apply as deltas and mark nothing offline. The hub restarted the sync instead, so a bridge retrying a sync under the same id could send rows offline that the sync had already carried. On both hubs a sync part the hub refuses, by its endpoint cap or as malformed, now leaves the sync as it was, so the closing part still sweeps.
- b66e87a: The native relay answers the hub client methods `title`, `peers`, `receipts`, `message` and `leave` (SPEC Appendix A), which it refused as unknown, so `swarm --cloud title`, `peers`, `status <id>` and `leave` failed against a self-hosted native relay while they worked on the hosted one. A connection that leaves no longer acts as the endpoint it left on either hub, and on the native relay the endpoint stays online while another connection still holds it. Without an endpoint, every hub client call is refused `unauthorized`.
- b66e87a: The native relay warns at startup when `JUDGE_MODEL`, `JUDGE_PROVIDER` or `JUDGE_API_KEY` is set: it has no relay judge, so it delivers unjudged and the setting does nothing. The self-hosting docs list what the native relay does not do yet (relay judge, remote MCP endpoint, immediate revocation, member removal and role changes, the signed-in console) and what its idle purge deletes.
- b66e87a: The native relay starts on SPEC Appendix D's limits: frames of at most 262144 bytes (it allowed 16 MiB) and 10 refusal audit rows per minute per code (it kept them all). With `frameBytes=Infinity` it reported `null` in `hello` while still enforcing 16 MiB; it now reports the 16 MiB its transport keeps. Every hub skips a limit key it does not know with a warning instead of refusing to start, so `SCP_LIMITS` shared between relay versions no longer stops one, and a duration given as `0` or `null` keeps its default on the native relay as on the TypeScript hub. SPEC 14.1 states these rules and the hosted relay's lifted caps.
- b66e87a: The native relay applies a mirror's `active_at` and `incarnation` as the TypeScript hub does. A change to `active_at` alone is stored but no longer counted in `changed` or relayed to every other bridge; a malformed `active_at` is ignored instead of refusing the whole mirror; a human's is not kept. An incarnation without a `.` names no holder, so it no longer drops what the hub had queued for the endpoint. SPEC 14.2 states each rule.
- b66e87a: The native relay derives a mirrored agent's activity from its mirrored `active_at`, as SPEC 11.4 and the TypeScript hub do. It also counted the hub's own `last_seen`, which a bridge closing or a full mirror refreshes, so every idle agent of a reconnecting machine stopped being historic for `historicAfterS` and came back into `list`, the dashboard and other bridges' `hello`. A mirror that leaves out `active_at` now falls back to its `last_seen` instead of keeping the previous value, and a future `active_at` is clamped once when it is mirrored, so it no longer keeps the agent active until that time passes.
- b66e87a: A credential revoked with `scp-relay token revoke`, from any process sharing the store, now closes its open sockets on the running relay within a second (1008, after a `revoked` notice) and releases the machines it bound, as the hosted relay does. Until now they stayed open until their next revalidation, up to five minutes, and a machine whose credential had no open socket stayed bound to it, so the member could not take it back with a new credential. Every second the relay also releases any machine still bound to a revoked credential, which covers revocations made while it was stopped. A store migration indexes revoked credentials and machine bindings by credential.
- b66e87a: The native relay's `status`, `log` and `list` answer as SPEC and the TypeScript hub do. `status` keeps the state or note a call leaves out (a first status is `working`) instead of refusing a call without a state and blanking the note, and collapses the note to one line. `log` returns the newest 200 rows by default (it returned 100) and, given `since`, pages forward from it, `since: 0` included. `list` without `all` keeps the human whatever its presence.

## 0.4.20

### Patch Changes

- fa81334: A background session started with a grant for a name its parent used before now gets that name. The old endpoint of that name had been hibernated as revivable when its session stopped, and handle search passed revivable rows by, so the granted claim landed on a suffixed handle, was refused `grant for another name` on every retry, and the session stayed on the default endpoint its hooks had made. A connecting claim whose unspent grant names the handle and places it under the row's own parent now takes over such a row once no connection holds it and its harness process is gone: a grant incarnation that ends the hibernation. A live holder, a row under another parent and a grant from another issuer are still refused. Hooks of a daemon-hosted Claude Code session now claim `join_only` also when Claude Code leaves `CLAUDE_CODE_SESSION_KIND` out of their environment, since the harness process's command line shows it runs as a background spare, so they no longer make a default endpoint before the session's shim. `agents` reports each agent's `surface`, and `swarm claude --bg` names the endpoint the broker shows for the session, by its harness session or its tool surface's: a `--name` that another handle holds fails with that address, and a session no connection holds yet is reported as not on SCP yet. Both brokers behave alike.

## 0.4.19

### Patch Changes

- 201e5b0: The native broker answers claims and hooks faster on a large relay database. A claim reads endpoint rows from the in-memory endpoint table instead of one SQL read per row, and that table is checked against the database only after a write. The exited-hook check reads each process once instead of every endpoint row.

## 0.4.18

### Patch Changes

- 928a464: A session's new MCP server keeps the session's endpoint. Claude Code starts a new MCP server for a session it reconnects (as after `/login`) and leaves the old one running and connected, so the new server's claim found the session's endpoint held by a live connection under another handle and got a fresh default-named child instead: the session then acted as that child while mail to its name went to the abandoned server. MCP servers now send an `instance` with every hello, and a claim from one takes over the endpoint its harness process holds for the same harness session, keeping name, title, place, children and mail. The older server is told `superseded`, closed and refused from then on, also after a broker restart and when it predates this change; it stays idle and answers its tools with `superseded`, so the two never take the endpoint from each other in turn. Another harness session of the same process, hooks, exact and subagent claims never supersede, and a claim from another session of a process that hosts several no longer joins a live endpoint by handle. Both brokers and both MCP servers behave alike.

## 0.4.17

### Patch Changes

- 003579d: The native `swarm` is now the default wherever its package is installed: with `SCP_NATIVE` unset the CLI hands the commands the native `swarm` implements to it, `swarm daemon` and the on-demand start run the native broker, `swarm mcp` and the mounts `swarm setup --write` writes run the native MCP server, and the native hook client starts the native broker, as `SCP_NATIVE=1` did. `SCP_NATIVE=0` keeps the CLI, broker, MCP server and mounts on TypeScript (rerun `swarm setup --write` with it to move existing mounts back), and `SCP_NATIVE=mcp` keeps only the MCP server native. Without a matching native `swarm` (a platform with no native package, an install that skipped the optional dependency, or a Node without `process.execve` for the commands) everything runs on TypeScript as before, with no message; `SCP_NATIVE=1` still notes a missing binary. A broker that is already running keeps serving, whichever engine started it, until `swarm daemon restart`.

## 0.4.16

### Patch Changes

- 2a7085f: The native broker's human agent list, `list` and the bridge's 2 s reconcile no longer read every matching endpoint row from the database. They select only the ids and take the rows from the endpoint table the broker already keeps in memory, and the agent list resolves parents and subagent roots there too instead of one lookup each. The check for exited hook processes probes each process once per pass instead of once per endpoint. Both brokers add two indexes: one on `messages.expires_at`, so the retention pass no longer reads every message to find the expired ones, and one on `endpoints.harness_session`, which each claim looks up. The indexes are additive, so an older broker of either engine still opens the database.

## 0.4.15

### Patch Changes

- 09c2669: A detached job told to set `SCP_UNDER=<agent>` now gets there when its name is already taken by a root of its own. An exact claim (`--as`) with `under` re-homes a root that only `--as` claims held, released, with no children on any machine and of the claim's harness or another variant of the same provider, to where a new endpoint of the claim would sit: under that agent, placed with its own rules kept or linked, audited `claim_rehome {target, parent}`. A link refused after the takeover refuses the whole claim. A row a session holds or held, one the claim's lineage places elsewhere and an agent the row may not link under keep the refusal. An exact claim refused because a live session holds the row now says so and names a way out: `me/<name> is held by a live session; a detached job can't act as it. Give the job its own name, e.g. SCP_UNDER=<name> swarm send --as <name>-wake ...`. The native broker's other exact refusals now read as the TypeScript broker's instead of `no available endpoint`. Both brokers behave alike.

## 0.4.14

### Patch Changes

- 3a4df19: The native broker can keep `relay.db` with the experimental Turso engine (`turso_core`, pure Rust) instead of SQLite: set `SCP_STORE=turso`, or `"store": {"engine": "turso"}` in `config.json`, on a binary built with the `turso` cargo feature. SQLite stays the default and release binaries leave Turso out. Both engines share the schema and the file, so a relay directory moves between them in either direction. A broker the CLI, MCP server or hook starts keeps `SCP_STORE`. The broker conformance suite gains a `rust-turso` target, run by an optional workflow that does not block CI.

## 0.4.13

### Patch Changes

- eead61a: The native broker stays responsive on a large relay database. It keeps the endpoint table in memory and re-reads only the rows a write touched, so a scope check no longer reads and re-derives every endpoint, and it lists, mirrors and reconciles only the endpoints that can show instead of building a view of each one first. Its timed passes no longer hold up accepting connections, which under load had left clients refused with "it is busy".

## 0.4.12

### Patch Changes

- 9ed1810: A send or ask refused as unreachable from a root you act as by name (`--as` or `$SCP_NAME`), as a job a detached script runs becomes, now says why and what to do: a root reaches its own tree and the roots only, and acting by name proves nothing about the agent that started the job, so the job needs a place under that agent, from a `spawn-env` grant minted in the agent's own shell or by linking with `SCP_UNDER`. The refusal itself is unchanged and still reads like an unknown address.
- 9ed1810: A worker spawned `--as` a subagent's endpoint keeps reporting to that subagent, and both sides now say so. Its result was always addressed to the subagent; once the subagent had stopped, the broker offered it to the subagent's root session framed for that subagent, so a coordinator saw its subagents' workers' results by design. The spawn's started line now names the endpoint the result goes to and keeps `--as` in its steer command, where it used to suggest a plain `swarm send` that a subagent's shell sends as its parent session. A subagent also hears, with its own address, that what reaches it once it stops waits in its inbox, offered to its parent session to continue it with while that session can be woken, and how to wait for a result instead.
- 9ed1810: The native broker's takeover of a spawned worker now places the taking endpoint as the TypeScript broker does: under the worker's parent with the grant's caps as well as its own, still a spawned child. It used to link it under that parent by hand instead, which dropped the grant's caps, added the child-default cap and let the endpoint leave, so the same rename, rehome or background hand-off gave different reach and leave rules on the two brokers. A takeover of a cross-machine child now also keeps that child's linked mark as it is.

## 0.4.11

### Patch Changes

- d7de0bd: A worker's result reaches the session that spawned it. A background session resumed under a new id could not name itself in its hooks, so they registered a default `claude-<dir>-<n>` endpoint before its shim took back its named one. That default row kept the session's harness process with its harness session id wiped: the session's shells bound it because it sat shallower than the named endpoint, workers were placed under it, and the next session to reach that default handle took the row with its children and read their mail. Hooks of a daemon-hosted session now claim `join_only`: they join what their session owns and make no endpoint of their own, so that row never exists, and a command run before the shim connects is refused. For rows an older broker left, the endpoint a session holds now comes first among those holding one harness process, a left row lets go of the process, and handle search no longer takes a row on an unproven claim while a harness process still runs its session, or, for a claim that reports a harness session the row never did, while the row keeps a child, a worker on another machine or unread mail. Both brokers behave alike.

## 0.4.10

### Patch Changes

- 0f59570: `hibernate` takes `id` with `endpoint`: the endpoint id the caller expects the address to name, refused `not_found` with nothing changed when the address names another endpoint since. `swarm claude prune` and the claude-bg task pass it, so a worker renamed while they ran, whose old handle another endpoint took, never has that endpoint hibernated or cleared in its place.
- 0f59570: The native broker writes timestamps with milliseconds, as the TypeScript broker does, so `swarm cloud status` shows the same `since`, and it refuses a cloud.json that lists more than 256 mirror selectors like the TypeScript broker.
- 0f59570: The native broker runs the claude-bg policy that stops and removes idle `swarm claude --bg` workers: every 120 s it starts `swarm claude-bg-task`, one run of the task the TypeScript broker runs in process, on the broker's socket as the human, with what the last run learnt kept in `claude-bg-task.json` in the relay directory. A run still going skips the next one, and its connection does not keep an idle broker running.
- 0f59570: A native `swarm daemon` started without `SCP_CLI_ARGV`, as `swarm daemon restart` from a shell is, keeps its built-in wakers and the claude-bg task: it reuses the launch the last broker of the relay directory was given (`cli-argv.json`) while its files exist, else runs the `@scp-dev/cli` its native package is installed beside or inside under `node`, else `swarm` from `PATH`.
- 0f59570: The native broker reads `historic_after_s` (alias `lifecycle.historic_after_s`) from `config.json` and takes durations such as `2h` in `SCP_HISTORIC_AFTER_S`, as the TypeScript daemon does.
- 0f59570: The native broker without a hub link warns once, like the CLI's broker, when `mesh/mesh.json` in its directory enables the experimental mesh it does not carry, and runs local-only.

## 0.4.9

### Patch Changes

- 1ef6cc9: The native broker serves the hook RPC: it renders every harness's hooks (Claude Code, Codex, Grok, agy, OpenCode, Muse) itself, so a native `swarm hook` or `scp-hook` no longer starts Node for each hook, and a bare `swarm hook` works against a native broker. The native broker also answers `agents`, the local agents' facts `swarm relink --check` and `swarm claude ls` read, for the human only. The `agents` result schema lists `unread_at`, which brokers already send.
- 448fc2a: `SCP_NATIVE=mcp` runs only the MCP server natively and keeps the TypeScript broker: `swarm setup`, `swarm claude --bg`, `swarm codex` and codex spawns and wakes mount the native `swarm mcp` directly, as under `SCP_NATIVE=1`, but the mounts carry `SCP_NATIVE=mcp`, so a native server that finds no broker starts the TypeScript one through the CLI, and every broker any session or hook starts stays TypeScript. Under `SCP_NATIVE=mcp` the native `swarm daemon` refuses to run, and mounts kept as saved have a saved `SCP_NATIVE=1` replaced with `mcp`. `SCP_NATIVE=1` still runs both natively. `swarm status` names each harness mount's MCP engine and mode next to the broker engine (`mcp` in `--json`), and warns when the broker is native while a mount asks for the TypeScript one.

## 0.4.8

### Patch Changes

- 93f45ee: A removed Claude Code background worker woken by a message keeps its endpoint. The waker sets the resumed session as `SCP_HARNESS_ORIGIN` in the session file it resumes with. A ticketed claim now lets go of the auto-named endpoint the session's hooks registered first, so no `claude-<dir>-<n>` endpoint is left beside the woken worker. When Claude Code brings the session back under a new id, the waker links the new short id to the worker's session file and records the new session id. The policy then stops the worker again, and its next wake resumes the new session.

## 0.4.7

### Patch Changes

- f2da524: A Claude Code background session resumed with `swarm claude --bg -- --resume <session id>` keeps its endpoint when Claude Code resumes it under a new session id. The launcher puts the resumed session in the scp mount as `SCP_HARNESS_ORIGIN`, so the shim's claim carries it as `harness_origin`. A connecting claim whose hooks already registered an auto-named endpoint now takes back the endpoint that its harness session or origin owns at the name it asks for, including one the claude-bg policy hibernated when it stopped the worker. Before, such a resume was refused with `grant used` on every retry. The session then lived only on its hooks' default `claude-<dir>-<n>` root, which the policy never hibernates, so nothing could wake it.

## 0.4.6

### Patch Changes

- eb2a72b: `SCP_NATIVE=1` mounts the native `swarm mcp` directly: `swarm setup`, `swarm claude --bg`, `swarm codex` and codex spawns and wakes run the native binary with no Node process resident per session, falling back to the Node mount with a note. `swarm mcp` prefers the native `swarm` (`SCP_MCP_BIN` still overrides), and the native `swarm mcp` starts the native broker itself.

## 0.4.5

### Patch Changes

- 4860318: Native MCP server: the Rust `scp-mcp` crate serves `swarm mcp` with the same tools, instructions, identity and channel push, opt-in under `SCP_NATIVE=1`.
- 704e6f2: `SCP_NATIVE=1` runs the native `swarm` broker for `swarm daemon` and on-demand starts, falling back to the TypeScript broker with a note, and `swarm status` names the broker engine.
- 2038a9c: An endpoint's name, mail and title never pass to an unrelated session. A claim takes over a released endpoint of another harness session only at a handle it was given (never a derived default it walked to), with the grant that endpoint spent, or from the harness process that holds it; the CLI marks its default handles with the new claim field `derived`. A session whose shim takes back its own name after its hooks claimed a default one is no longer moved back onto that default. `swarm relink --check` lists each endpoint at a background session's name, or moved off it, that another session now holds, and changes nothing.

## 0.4.4

### Patch Changes

- fd9003e: Native broker: hub bridge (auth, endpoint mirroring, cross-machine sends, wakes and reconnect) and cross-machine links.
- 14be1c9: Native broker: wake hooks, hibernation and revive tickets, spawn holds and durable spawns, peek, and the periodic retention sweep.
- 10c5e99: The native broker delivers messages: send and ask with receipts, inbox, injection and stop push, spawn results, hook RPCs, per-viewer watch streams and rate limits, on the shared scp-core protocol types.
- 56d8391: The native broker enforces scopes, groups, grants, policy and the judge gate, and filters list, log, peers and snapshots by visibility. It no longer needs an opt-in flag to start.

## 0.4.3

### Patch Changes

- 4989901: The spec now states what proves an identity for `--as`: the endpoint's own harness instance nearest on the caller's walk, the grant it spent, its resume token, or a restart in place from its parent's shells. Descent never does, so a worker's shell naming its parent, a sibling or any other live agent is refused `unauthorized`, and a background hand-off or rehome never moves an endpoint to a session below it, nor to a fork whose claim asks to sit under its origin. The native broker now refuses a `send` that names `from` or another relay-set field, as the TypeScript broker already did.

## 0.4.2

### Patch Changes

- 898fd9e: A Claude Code session sent to the background from its terminal keeps its name, children, grants, groups, title and unread mail. Its background process claims with the new `harness_handoff` flag, and the broker hands the origin's endpoint over even while the old terminal process still holds it, unless that process is still busy, then closes the old process's connections so it comes back under a fresh name. A fork started from another terminal stays a parallel fork with its own name. `swarm relink --dry-run` lists background sessions stranded by an older CLI next to their idle origin, and `swarm relink --live` applies them.
- 2000742: Native local broker crate with the socket server, SQLite store, identity and claims

## 0.4.1

### Patch Changes

- 87f659b: The relay crates share a new `scp-dev-core` crate for protocol constants, limits parsing, handle and address rules, and scope decisions.

## 0.4.0

### Minor Changes

- f65ee3e: Make the relay loop guards (hopMax, threadMax, ping-pong) configurable and off by default.

## 0.3.1

### Patch Changes

- 673d1be: A bridge's full mirror leaves out historic agents that are offline, not revivable and carry no wake, so a broker with thousands of old rows links under a hub's endpoint cap; it still sends the parents of the rows it keeps, and once more a left-out row it mirrored reachable on this link, so the hub marks it offline. A historic agent that comes back is mirrored at its next change, after any of its parents the link has not mirrored, so the hub places it. A hub's endpoint cap refusal names the cap and the count the claim or mirror would reach, and points at the `endpoints` key of `SCP_LIMITS`. The spec says how long retention keeps a child that sent a message (until the message expires) and a root (until handle reuse).

## 0.3.0

### Minor Changes

- 1538046: Make relay send and contact rates configurable and off by default.

## 0.2.0

### Minor Changes

- 35bc814: The Rust relay hides historic agents, enforces the tree-scoped default reach, and accepts the mcpWaitS limit.

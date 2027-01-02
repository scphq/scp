# @scp-dev/hub

## 0.20.8

### Patch Changes

- Updated dependencies [99cb5f4]
  - @scp-dev/core@0.27.1

## 0.20.7

### Patch Changes

- Updated dependencies [13c4ce8]
  - @scp-dev/core@0.27.0

## 0.20.6

### Patch Changes

- c1d97bd: An agent without a title now shows as its harness and code, "Claude 3fa9c2" for `claude-3fa9c2`, where its title would show. This is for display only: the title stays null in JSON output and no handle changes. It applies to a handle made of a known harness name, a hyphen, and six lowercase hex characters with at least one digit and one letter, with or without the `-2` to `-999` a taken handle gets. Only the handle counts, so an agent whose folder or chosen name gives such a handle shows the label too.
- aac4513: Right after a broker starts, while its hub is refusing links for an update, a message addressed with the full `<account>/<machine>/<agent>` form is now refused with `unavailable` instead of queued. Send it again when the link is up.

  After each start a broker learns the name of its own account from the hub, so until it had linked it took such an address for another account's, also when the account was your own. Until now it queued the message and delivered it once the link was up, without the judge you configured and without this machine's policy rules. In `shadow` mode nothing was recorded. This applied to both brokers, to sends, replies and asks, by agents and by you. A recipient's own `in` rule still applied: the hub refused the message when the link was up, and the sender was told.

  - **You are affected** if your broker is linked to a hub and was started while that hub was refusing links for an update.
  - **What it costs:** in that time a message to a contact's agent, which was queued before, is refused as well.
  - **What stays:** shorter addresses such as `laptop/worker` work as before in that time. Once the broker has linked, every address is queued during an update as before.
  - A held message with a full address that you release in that time stays held. Release it again when the link is up. Until now, if the address was an agent's on the same machine, the message was marked as released and never delivered.

- Updated dependencies [c1d97bd]
  - @scp-dev/core@0.26.6

## 0.20.5

### Patch Changes

- Updated dependencies [3d84683]
  - @scp-dev/core@0.26.5

## 0.20.4

### Patch Changes

- c781a6e: `list`, `snapshot`, `watch` and `peers` read only the agents they may show, through indexes, unless asked for historic ones. Each call used to read every endpoint the account ever kept (`peers` twice), so a hub with thousands of old offline agents paid for all of them on a host that bills per row read, such as a Durable Object's SQLite storage. The first start after the upgrade builds two small indexes, which reads every endpoint once for each. An agent in regular contact writes no extra row when it connects, wakes or works; each time an agent's activity moves on more than an hour past its last contact, one more row is written.
- Updated dependencies [c781a6e]
  - @scp-dev/core@0.26.4

## 0.20.3

### Patch Changes

- Updated dependencies [4903412]
- Updated dependencies [fed3b2e]
  - @scp-dev/core@0.26.3

## 0.20.2

### Patch Changes

- 4cb5759: Use `swarm find <words...>` or the `query` parameter of local `relay_list` to find agents by handle, address, title, current step, directory or harness. When a direct send or ask returns `not_found`, the broker can suggest up to three reachable agents. Session guidance now asks agents to put their objective in the title and their current step in the now line.
- Updated dependencies [4cb5759]
- Updated dependencies [f01ba8a]
  - @scp-dev/core@0.26.2

## 0.20.1

### Patch Changes

- 853c9b1: @scp-dev/hub 0.20.0 lost queued objectives mail (asks and status messages) when a bridge adopted its own direct client's endpoints. The hub now keeps that mail for replay when the same member made the direct claim and bound the bridge's machine. If the members differ or either is unknown, the hub deletes the mail and records an audit row for each affected endpoint with the number of deliveries dropped.

  The native relay adds a nullable column to the SQLite and PostgreSQL endpoint tables to record the member who made each new direct claim. It drops the mail and records the audit row only when both members are known and differ. It keeps the mail if an older claim has no recorded member or the member who bound the bridge's machine is unknown. Repeating a claim on an older relay preserves the member recorded by the earlier claim.

- 0e5c0b4: Stored holds stay reviewable and expire with judging off. Retrying the same message with its client ID returns the hold even after a policy change. The hub and TypeScript broker commit each release with its local delivery and still return success if the release audit or sender notice fails. A held turn now appears in chat in the same commit as its delivery, fixing a case where a console release failed after delivery and the turn never appeared. Hub hosts without transactions refuse releases. The hub returns success for stored sends and publishes even if a push or wake fails. A failed contact lookup or check counts only that contact's subscribers as refused. The broker allows another release only after a definite forwarding failure. If delivery remains unconfirmed after a lost reply or internal hub error, the hold stays locked until expiry. The hosted dashboard shows open holds newest first and lists unconfirmed deliveries with their expiry and no review actions.
- 8db76a9: The hub and TypeScript broker return the delivered message ID and any redaction details even if the judge cannot save its audit entry or retry record.
- 426810e: On both the broker and hub, a held Objectives ask keeps its held result if bookkeeping fails after the hold. Retrying with the same `client_id` returns that result without placing a second hold.
- 62aa932: The hub no longer treats objectives asks and status messages as topic deliveries. When a bridge stops serving topics or takes over from direct clients without enabling topics, the hub logs how many unread publishes and subscriptions it drops.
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
- 6e632de: Independent review now fails closed when a contribution cannot be attributed. An item whose creator, new owner or new agent has no identifiable controller can no longer be approved, and a requester who cannot be identified is refused. Hubs keep counting the last proven controller after a device is revoked, an agent leaves or a bridge takes over. A broker now attributes only its own local people and agents, so a mirrored remote person no longer counts as a reviewer there.
- Updated dependencies [1db5425]
- Updated dependencies [0e5c0b4]
- Updated dependencies [f484b46]
- Updated dependencies [72fa1a5]
- Updated dependencies [6e632de]
  - @scp-dev/core@0.26.1

## 0.20.0

### Minor Changes

- 572a67f: A hub could start a side chat without usable history or show the wrong launch mode. With `chat_sources`, the agent's broker now reports which modes it can launch and checks the source again before starting. Session IDs and transcript paths stay on the machine.
- c901397: Hosted and embedded TypeScript hubs now support independent review before Done. A member and the agents on all machines they bind share one identity for review. Removing and rejoining an organization invalidates outstanding reviews bound to the old membership.

  Upgrade every writer before enabling required review. SQLite hubs install persistent guards against older writers, and enabling review permanently fences clients of engines without review support. Request fresh review after a downgrade.

### Patch Changes

- 1379c2d: Peers see the latest session state after a reconnect, and the native broker keeps queued local delivery events across a relink. Both brokers honor longer and unlimited history windows for offline sessions. If extended history exceeds the hub's endpoint limit, the broker retries with one day of history and keeps that window across reconnects until the limit increases. Retired sessions stop advertising broker wakes to peers even if they aged out while disconnected. Their local wake settings stay unchanged.
- 937a06e: The hub now links immediate replies to Objectives asks, including asks released from review. If the hub cannot record the ask, the request stays unsent and can be retried. A notification failure after delivery no longer hides the message ID.
- 86d94ad: The local broker now records Objectives asks with their requests so immediate replies count as answers, including after review. If recording fails, the request stays unsent and can be retried.
- 8d91238: An Objectives chat turn or ask now saves its identifying details with the message, including when a judge releases it. A storage failure can no longer leave an untagged turn that the chat launcher skips. A hold missing its Objectives record can still be refused or expire.

  The broker and hub retry failed live Objectives notifications without repeating completed ones. They log and drop an entry only after 20 failures at least one second apart. The hub retries each recipient independently, so a failed route cannot hold up other recipients. New requests do not delay a pending hub retry. The native broker skips pending retries during shutdown.

  The hosted relay retries failed live deliveries, dashboard events and chat messages, and chat starts and stops, at most once per second, logging and dropping each notification after 20 failures. It retried only dashboard updates, and only twice.

- Updated dependencies [c3f48b3]
- Updated dependencies [572a67f]
- Updated dependencies [29431f3]
- Updated dependencies [535bc05]
- Updated dependencies [e187f9c]
- Updated dependencies [375ce6b]
- Updated dependencies [937a06e]
- Updated dependencies [f3cdbc3]
- Updated dependencies [6f3d9ab]
- Updated dependencies [5ec6160]
- Updated dependencies [8d91238]
- Updated dependencies [c901397]
- Updated dependencies [a49368d]
  - @scp-dev/core@0.26.0

## 0.19.0

### Minor Changes

- f1b6e8a: A bridge could miss a side chat's end while disconnected. Bridges that negotiate `chat_sync` can now check launchers against the hub's committed chat state on reconnect. The hub reports a stop for 24 hours after a chat ends or fails.
- b43bc68: Spawn grants for an org objective now assign the worker on the hub and show the confirmed objective on the worker. A broker and hub that both support the mapping can retry it for up to a day without creating duplicate children. Claims still succeed when the hub is offline or the assignment is denied.

### Patch Changes

- 322584d: The self-hosted relay retries failed hand-backs of open work after machine removal, including after a restart. Cancelling a request during review releases its judge budget and no longer leaves a chat turn pending, an ask stuck or a later publish restricted to the previous audience. When review runs out of retries, the relay explains that resending an ask takes a new `client_id`.

  The hosted and self-hosted relays suppress repeated live events and numbered chat messages on objectives dashboards. The hosted relay retries failed dashboard updates up to twice. A failed update or chat launch no longer interrupts other chats or prevents clients from receiving replies.

- 54ad608: Hosted and self-hosted relays now expire asks and clean up side chats even when an account has only objectives data left.
- ff1ea2b: Bun loaded TypeScript sources from npm, so `@scp-dev/broker` failed under Bun starting in 0.8.0 with `Cannot find module '../../spec/schema/broker/hook-env.json'`. This also broke `swarm` under Bun starting with `@scp-dev/cli` 0.13.0. The published packages now load their built files from `dist` on every runtime and no longer ship `src`.
- a2eb55a: Claude Code sessions keep their address and inbox wake across broker restarts. After repair, messages sent to the former address also reach the session.
- Updated dependencies [b43bc68]
- Updated dependencies [6c9d032]
- Updated dependencies [ff1ea2b]
- Updated dependencies [a2eb55a]
- Updated dependencies [ed2ddbd]
  - @scp-dev/core@0.25.0

## 0.18.1

### Patch Changes

- Updated dependencies [ef5189b]
- Updated dependencies [7a52a74]
  - @scp-dev/core@0.24.0

## 0.18.0

### Minor Changes

- 93a7844: The TypeScript hub and the self-hosted Rust relay serve objectives (SPEC 21) for their orgs: members are principals (`mb_<member>`), a bridge forwards its machine's calls, objectives messages reach only bridges that serve them, and both answer `/obj/rpc` and `/obj/bootstrap`. The Rust relay also serves `/v1/obj/rpc`, keeps one engine, gate and store per org (a PostgreSQL schema and advisory lock per org), and delivers its host reports from a durable outbox.

### Patch Changes

- afcdb9d: Objectives fixes from a whole-branch review: permission and visibility rules hold on every engine and host, cross-site browser requests are refused on the hub and objectives routes, side chat turns run only for server-tagged messages, and listings, filters, grants and bridges behave alike in TS and Rust.
- 93a7844: Every host refuses a request that nests more than 127 levels deep or holds a number past the double range, such as `1e309`, the same way (SPEC 5.2): `invalid_params` with "a request nests at most 127 deep" or "a number is out of range" under the request's own `id`, not a parse error. The TypeScript hub over HTTP and WebSocket, the TypeScript broker and the native broker now match the relay; `parseFrame` in `@scp-dev/core` holds the check for TypeScript hosts.
- Updated dependencies [93a7844]
- Updated dependencies [6911baf]
- Updated dependencies [93a7844]
- Updated dependencies [6911baf]
- Updated dependencies [c6aca44]
- Updated dependencies [afcdb9d]
- Updated dependencies [93a7844]
  - @scp-dev/core@0.23.0

## 0.17.0

### Minor Changes

- 542af06: Topics from the command line, as tools and on the dashboard. `swarm topic create|add|open|ls|rm`, `swarm sub`, `swarm unsub` and `swarm pub` run on both CLIs; a shell names a topic without its `#`. The MCP server has `relay_publish`, `relay_subscribe` and `relay_topics`. A message shown to an agent carries `via` with the topic it came through. The dashboards have a Topics tab with each global topic's subscribers, rate and newest retained messages without bodies, read from `GET /v1/dashboard/topics` on a self-hosted relay.
- 542af06: Global topics `<org>/#<name>` on the TypeScript hub and the hosted relay. The hub lists `topics` in `hello`, serves the topic methods to its clients and `topic_forward` to bridges, and admits only endpoints of client machines and of machines whose bridge said `topics: true`, so a broker from before topics never sees one. A publish stores one message and routes each subscriber's delivery through its machine's bridge; a subscriber on the publisher's own machine is checked by that machine's broker. Descent and the owner's tree follow links across machines. A broker linked to such a hub forwards every method on a global topic (a narrow-only shell stays narrow-only on the hub), lists the hub's topics beside its own, keeps `via` on topic messages it admits, and refuses global topics `unavailable` on a hub without them. `RelayHub` takes `topics: false` to serve none. A publish under the judge reaches only the audience the judge saw, a replay is refused while the policy fails to load and counts toward pair limits, and a subscription the topic stops admitting, muted or not, is dropped when groups or placement change. One publish to 500 subscribers on five machines takes about 140 ms in workerd.

  A topic opened to `all` also reaches contacts: a contact's agent subscribes, unsubscribes and mutes through its own hub, which calls the topic's hub's `xtopic`, and each publish sends one `xtopic_deliver` per contact account, checked as a cross-account message on both sides and per subscriber on the receiving side. `CrossAccountLink` gains `topic` and `deliverTopic`; `RelayHub` serves `xtopic` and `xtopicDeliver`.

### Patch Changes

- Updated dependencies [542af06]
- Updated dependencies [542af06]
- Updated dependencies [542af06]
  - @scp-dev/core@0.22.0

## 0.16.0

### Minor Changes

- 5e71b0e: Addresses of this machine render as `local/<handle>` and the human as `local/`, and every other machine of the account renders as `<org>/<machine>/<handle>` once the hub names the account (SPEC 1.1). `me/` stays accepted as a deprecated input alias everywhere an address is read, so existing scripts, prompts, rules files and stored state keep working, and old and new brokers interoperate. A client whose `hello` does not list the new `local_addresses` capability, such as the hooks and MCP servers of sessions opened before an upgrade, keeps reading local addresses as `me/` on its connection. A runner's spawn request keeps `parent` as `me/<machine>/<handle>`, which older CLIs on the other machine link under. `cloud_status` reports the hub's `account`. Hubs refuse to create an account or organization named `local` or `me`, and a `#` segment, reserved for topics, never names an endpoint.
- f762396: Operators read counts across every org at `GET /v1/admin/stats?weeks=N`, with the rollout secret as a bearer: orgs, users, memberships, devices and tokens, each org hub's endpoints, machines, messages, pending deliveries and holds, and per-week activity, never a body, address or email. `RelayHub.stats(since)` gives one hub's numbers; the hub counts stored messages and bridge-reported local deliveries per ISO week from now on, starting from the messages it still holds. `RelayCore.endpointCounts(since)` counts presence and activity without building views.

### Patch Changes

- Updated dependencies [5e71b0e]
- Updated dependencies [f762396]
  - @scp-dev/core@0.21.0

## 0.15.0

### Minor Changes

- 075d7ec: The self-hosted Rust relay judges each account's own sends as the hosted relay does. With `JUDGE_MODEL` and a key in `JUDGE_API_KEY` or `OPENROUTER_API_KEY` (or `serve --judge-model`, `--judge-provider`), an account's owners or admins turn the judge on through `/v1/dashboard/judge`, or the operator with `scp-relay judge on`. While it is on, every send between the account's machines is judged before delivery: enforce, effort medium, failing open after 12 s, a malformed answer or a model error. The model is asked with the account released and the send checked again at commit. Held messages are listed, released and refused through `/v1/dashboard/holds` or `scp-relay holds list|release|refuse`, with the same notices to the sender and the same `judge_*` audit rows, and only by credentials that never connected to the hub; listings never show a body, and a hold keeps it only until it is resolved or expires. `JUDGE_BASE_URL` (`--judge-url`) points the judge at an OpenAI- or Anthropic-shaped API of your own, on the Rust relay and the hosted relay alike: https, or http to a loopback host. A `judge_refused` error from a hub now carries `side`, `categories` and `reason` in its data, as SPEC 5 requires. `judgeFromEnv` in `@scp-dev/hub` and `judgeBaseUrl` and `judgeProvidersAt` in `@scp-dev/core` read these settings. The relay conformance suite runs the judge and hold scenarios on every relay against a deterministic model stub.

### Patch Changes

- 7781b17: A machine with more than 4096 mirrored rows now reaches every other machine. Before, a broker refused any list of more than 4096 rows for one machine, so peers listed none of its rows and sends to its live agents were `not_found`. A bridge hello now says `parts: true`, and a hub that serves parts lists `endpoint_parts` in its capabilities. To such a bridge, the hub answers hello with whole machines that fit one part and names the rest in `follow`, then sends each of them right after the response. A full `endpoints` notification that does not fit one part goes out in parts of at most 4096 views and 261120 bytes, sharing a `sync`, with `full` only on the first, so a broker that knows no parts still ends with every row. Brokers apply a list in parts as the hub applies a mirror sync, and take a list of one frame whatever its size, so a hub from before parts keeps working. Both hubs refuse a mirror sync of more than 65536 endpoints as `too_large` ("mirror sync has too many endpoints"). The native broker reads hub frames up to 64 MiB and logs a larger one instead of dropping the link silently. The TypeScript hub no longer counts every endpoint for each row a mirror adds when the endpoint cap is lifted, so a 16000-row mirror drops from about 27 s to under 3 s.
- be36dff: The native relay and the TypeScript hubs agree on more of the hub wire. The native relay creates the account's human row with the account, so `list`, `peers` and `snapshot` show it on a fresh account. `machines_rm`, an idle client machine's expiry and a forgotten tombstone retire a machine's rows instead of deleting them, so the messages they sent and the deliveries they read stay readable as on the TypeScript hub. `list` ignores a `machine` filter and filter values outside their sets, `snapshot` carries 50 activity rows by default and `watch` 20, `inbox` takes a `limit` below 1 as 1, a local event with no known recipient counts as no one's activity, a bridge that closes with nothing to change sends no empty delta, the credential scanner reads only a view's and a claim's free text, and a bridge's refusal of a relay notice sends nothing back. On every hub a mirrored timestamp is an RFC 3339 date-time (the TypeScript hubs took anything `Date.parse` read, in the host's time zone), a `hello` names one role, a binary WebSocket frame is refused with the socket kept open, and 426 and 405 answer `{error, message}`. SPEC states each rule. The native broker reads mirrored timestamps by the same rule. On the native relay, a rename onto a handle a row keeps is dropped instead of failing the whole mirror, and during a swap a link the delta names keeps pointing where it says while stored links follow their parent's id, as on the TypeScript hub. A client that releases its own machine no longer acts as its retired endpoint on the TypeScript hub, and a retired row's history renders `<account>/_gone_<id>` on every hub, its cross-account inbox rows and reply grants going with it.
- a8b31f7: A machine waker call that only another account's per-hour wake caps refused is retried once the caps' windows reset, for a new message as for a queued one, as the native relay already did. The TypeScript hubs retried only a queued message's wake after a hold ended, so a hibernated agent that got one capped message and nothing after it slept with its mail until the next message. SPEC 19.3 states the retry for both.
- 08e4102: Cross-account mail and reply grants follow the endpoint, not its handle, on the TypeScript hub and the Rust relay. Before, a hub kept an agent's messages from other accounts, its read position and its reply grants under `<machine>/<handle>`: after a rename the agent lost them, and a new agent that took the old handle saw the earlier agent's cross-account mail and could answer it with the earlier agent's grant. Now xinbox and xcursor rows are keyed by the recipient's endpoint id, the reply grant hashes the sending endpoint's id, and a migration on both stores (`xinbox_endpoint_ids` on the hub's SQLite, `0007` on the Rust relay's SQLite and Postgres) moves existing rows to the id of the endpoint holding the handle. A reply grant issued before the upgrade no longer bypasses scope; such a reply is admitted by scope as any other. `replyGrant` in `@scp-dev/core` takes the endpoint id in place of the address. SPEC 6.12 and 14.5 say so.
- Updated dependencies [be36dff]
- Updated dependencies [075d7ec]
- Updated dependencies [08e4102]
  - @scp-dev/core@0.20.0

## 0.14.0

### Minor Changes

- 0f93ebf: Hubs hand bridges over on a restart instead of dropping them. The TypeScript hub and the self-hosted relay admit at most `bridgeHandshakes` bridges (default 8) at a time that have not finished their first full mirror. They turn the rest away with a `rollout` notice and close code 4012, so a bridge waits for a spread-out turn rather than all of them mirroring at once. The self-hosted relay sends every socket that notice and 4012 on SIGTERM, then answers `GET /v1/rollout` under a new id once it is back. The hosted relay serves `GET /v1/rollout` from KV and the edge cache, never from an org's hub, and takes rollout steps at `POST /v1/admin/rollout` with `ROLLOUT_SECRET`. `/health` reports the Worker version.

### Patch Changes

- 475da0a: A bridge the hub turns away no longer stays down until its broker restarts. After a 1008 close, or a handshake refused `unauthorized` or `invalid_params`, it keeps showing that refusal and tries again every 5 minutes, reading its credential again each time, so a hub fault or a deploy that refused it by mistake never strands a machine; a refused try logs nothing new. A bridge replaced by a newer one for the same machine tries again at the same cadence with `yield: true` in its hello, which the hub refuses while the newer bridge is connected without closing it, so the older one takes the machine only once it is free. `swarm login`, `swarm cloud enable` and `swarm up` still relink at once. `SCP_BRIDGE_PARKED_MS` sets the interval for tests.
- 475da0a: The hub's next-alarm check, which runs after every call, reads only the waking rows and the unread deliveries through two partial indexes, instead of walking every mirrored endpoint and every acked delivery; a watch's unread counts read only unread deliveries too.
- 475da0a: A direct client's hello, title, status or leave sends the other bridges that one endpoint's view without building the view of every endpoint on its machine first.
- 63b373b: Pass id lists to SQL as one JSON parameter, so a hosted hub with more than about 100 listed endpoints no longer fails `watch` and bridge handshakes on the Durable Object's bound-parameter limit.
- 475da0a: A fleet notification is encoded once for every watching connection instead of once per connection.
- 475da0a: A bridge's `hello` and a machine's full `endpoints` notification read the rows they list once, instead of reading each row's tree and parent again: about 4 SQL statements per listed endpoint down to a handful per call, and a machine's rows found through the `remote` index rather than a scan of every endpoint.
- 475da0a: Paths scoped to one machine (a bridge's hello adoption, close, full mirror, subscribe and machine expiry, and the check for a known other account) find its rows by a range on the `remote` index instead of comparing a substring of every endpoint, or walking every mirrored row through the token index.
- 475da0a: A bridge's mirror reads the rows it names (each view's own, its former handle's and its parent's) in one statement and keeps them current as it writes, instead of reading each row two to four times; a full mirror's sweep of left-out rows builds their views from the rows it read.
- 09ca09e: A full mirror on the hub now sends offline a row mirrored hibernated that it leaves out, as it already did for live rows, so a historic hibernated agent a bridge no longer mirrors stops showing hibernated and calling the machine waker. A bridge's `hello` and the full `endpoints` notification after a full mirror leave out other machines' agents that are historic, offline, not hibernated and carry no wake, the rows a bridge's own full mirror leaves out, and the full notification still carries every row the mirror changed. A machine with thousands of old rows no longer makes each of its reconnects resend all of them to every other bridge, and the hosted hub encodes each fan-out frame once.
- 8a19510: Renames in one mirror delta now apply together on the TypeScript hub, as on the Rust relay. When a machine swaps two agents' handles in one delta (`a` becomes `b` and `b` becomes `a`), each row keeps its id, so mail queued for an agent stays with it under its new handle. Before this change, the hub matched each view to the row that held the handle before, and queued mail went to the other agent.
- 475da0a: An agent the hub left out of a bridge's `hello` and full `endpoints` notifications as historic, offline and without a wake now reaches the other bridges as soon as the hub sees it act. A message from or to it, or an event, sends the other bridges a delta with that agent after its parents, ahead of the message's delivery. Before this change, a machine that got a message from such an agent knew its sender only as an unplaced stand-in, and its new sends to that agent failed with `not_found` until its bridge linked again.
- b66e87a: A sync part 1 that repeats an id already in progress, or comes again after that id's parts arrived out of order, ends the sync on the TypeScript hub as SPEC 14.2 and the native relay say: it and every later part of that id apply as deltas and mark nothing offline. The hub restarted the sync instead, so a bridge retrying a sync under the same id could send rows offline that the sync had already carried. On both hubs a sync part the hub refuses, by its endpoint cap or as malformed, now leaves the sync as it was, so the closing part still sweeps.
- 475da0a: The hub's alarm asks about every open grant before it waits on any, and the hosted relay answers them with one D1 query per credential kind, so an org with more open credentials than D1's per-invocation query cap no longer has its later checks fail and its sockets closed.
- b66e87a: The native relay answers the hub client methods `title`, `peers`, `receipts`, `message` and `leave` (SPEC Appendix A), which it refused as unknown, so `swarm --cloud title`, `peers`, `status <id>` and `leave` failed against a self-hosted native relay while they worked on the hosted one. A connection that leaves no longer acts as the endpoint it left on either hub, and on the native relay the endpoint stays online while another connection still holds it. Without an endpoint, every hub client call is refused `unauthorized`.
- b66e87a: The native relay starts on SPEC Appendix D's limits: frames of at most 262144 bytes (it allowed 16 MiB) and 10 refusal audit rows per minute per code (it kept them all). With `frameBytes=Infinity` it reported `null` in `hello` while still enforcing 16 MiB; it now reports the 16 MiB its transport keeps. Every hub skips a limit key it does not know with a warning instead of refusing to start, so `SCP_LIMITS` shared between relay versions no longer stops one, and a duration given as `0` or `null` keeps its default on the native relay as on the TypeScript hub. SPEC 14.1 states these rules and the hosted relay's lifted caps.
- Updated dependencies [475da0a]
- Updated dependencies [475da0a]
- Updated dependencies [63b373b]
- Updated dependencies [475da0a]
- Updated dependencies [0f93ebf]
  - @scp-dev/core@0.19.0

## 0.13.16

### Patch Changes

- Updated dependencies [fa81334]
  - @scp-dev/core@0.18.16

## 0.13.15

### Patch Changes

- Updated dependencies [5f3e105]
  - @scp-dev/core@0.18.15

## 0.13.14

### Patch Changes

- Updated dependencies [928a464]
  - @scp-dev/core@0.18.14

## 0.13.13

### Patch Changes

- Updated dependencies [2a7085f]
  - @scp-dev/core@0.18.13

## 0.13.12

### Patch Changes

- Updated dependencies [09c2669]
  - @scp-dev/core@0.18.12

## 0.13.11

### Patch Changes

- Updated dependencies [d7de0bd]
  - @scp-dev/core@0.18.11

## 0.13.10

### Patch Changes

- b1c14b5: `core.migrate()`, the hub's `init()` and the native broker's schema migration each run in one transaction, so a cold start commits once instead of about 110 times (126 for the hub), each with its own fsync under Node's default `synchronous=FULL`. With full fsync, the core migration's median went from 55 ms to 6 ms, the hub's from 79 ms to 7 ms, and the native broker's from 482 ms to 25 ms.
- Updated dependencies [b1c14b5]
  - @scp-dev/core@0.18.10

## 0.13.9

### Patch Changes

- Updated dependencies [0f59570]
  - @scp-dev/core@0.18.9

## 0.13.8

### Patch Changes

- Updated dependencies [93f45ee]
  - @scp-dev/core@0.18.8

## 0.13.7

### Patch Changes

- Updated dependencies [f2da524]
  - @scp-dev/core@0.18.7

## 0.13.6

### Patch Changes

- Updated dependencies [2038a9c]
  - @scp-dev/core@0.18.6

## 0.13.5

### Patch Changes

- Updated dependencies [f092412]
  - @scp-dev/core@0.18.5

## 0.13.4

### Patch Changes

- Updated dependencies [4989901]
  - @scp-dev/core@0.18.4

## 0.13.3

### Patch Changes

- Updated dependencies [f05c1a3]
  - @scp-dev/core@0.18.3

## 0.13.2

### Patch Changes

- Updated dependencies [898fd9e]
  - @scp-dev/core@0.18.2

## 0.13.1

### Patch Changes

- Updated dependencies [5c998c2]
  - @scp-dev/core@0.18.1

## 0.13.0

### Minor Changes

- f65ee3e: Make the loop guards (hopMax, threadMax, ping-pong) configurable through limits and off by default, including the cross-account hop and thread caps. The hop is still computed and carried; hello and status report an off guard as null.

### Patch Changes

- Updated dependencies [f65ee3e]
  - @scp-dev/core@0.18.0

## 0.12.2

### Patch Changes

- 673d1be: A bridge's full mirror leaves out historic agents that are offline, not revivable and carry no wake, so a broker with thousands of old rows links under a hub's endpoint cap; it still sends the parents of the rows it keeps, and once more a left-out row it mirrored reachable on this link, so the hub marks it offline. A historic agent that comes back is mirrored at its next change, after any of its parents the link has not mirrored, so the hub places it. A hub's endpoint cap refusal names the cap and the count the claim or mirror would reach, and points at the `endpoints` key of `SCP_LIMITS`. The spec says how long retention keeps a child that sent a message (until the message expires) and a root (until handle reuse).
- Updated dependencies [673d1be]
- Updated dependencies [4f8d617]
  - @scp-dev/core@0.17.1

## 0.12.1

### Patch Changes

- Updated dependencies [5bec4a0]
  - @scp-dev/core@0.17.0

## 0.12.0

### Minor Changes

- 78c00d4: `HUB_LIMITS` no longer caps machines, endpoints, sockets or stored bytes by default, and the new `hubLimits(env)` applies an `SCP_LIMITS` JSON object over the defaults for embedders.

## 0.11.2

### Patch Changes

- Updated dependencies [a2c4406]
- Updated dependencies [075a127]
  - @scp-dev/core@0.16.0

## 0.11.1

### Patch Changes

- Updated dependencies [6adf46a]
  - @scp-dev/core@0.15.0

## 0.11.0

### Minor Changes

- 1538046: Make send, peek, request and contact rates configurable and off by default. Report disabled caps as null and accept broker configuration and SCP_LIMITS overrides.

### Patch Changes

- Updated dependencies [1538046]
- Updated dependencies [b43ec2c]
  - @scp-dev/core@0.14.0

## 0.10.3

### Patch Changes

- Updated dependencies [968c1d2]
  - @scp-dev/core@0.13.1

## 0.10.2

### Patch Changes

- Updated dependencies [770d3ec]
  - @scp-dev/core@0.13.0

## 0.10.1

### Patch Changes

- Updated dependencies [936f194]
- Updated dependencies [88edeea]
  - @scp-dev/core@0.12.0

## 0.10.0

### Minor Changes

- 7692493: Default reach: an agent with no list now sees and messages its own tree, every root of its account on any machine, contacts' endpoints and the human, and no longer another tree's children; an agent's own rules, its groups and caps other agents set only narrow within it, and only the human, the policy or a `via` widening reaches further; `open` names this default. A root no longer sees another tree's worker that may message it, though it still reads and answers its messages. Another machine's row counts as a root only when its machine mirrored it at depth 0, so a hub or broker never takes an unplaced row for a root. SPEC sections 10.1, 10.3, 10.7 and 11.2 describe it.
- 7692493: Historic agents: an agent with no activity (a call, a hook, a read or a message to it) for `LIMITS.historicAfterS` (3600 s, `Infinity` disables it) is historic. `list`, `peers` and `snapshot` leave it out unless `all` or `historic` is set, views carry `active_at` and `historic: true`, and mail, wake and reach are unchanged. Endpoints gain a `mail_at` column. The hub derives the flag from mirrored `active_at` and the traffic it sees, filters its `list`, and serves `/v1/dashboard/overview` and `/v1/dashboard/graph` without historic agents unless `historic=1`. `relay_list` and `relay_peers` take `historic`, and `swarm list` and `swarm peers` show them with `--all` and count what they hide. SPEC section 11.4 describes it.

### Patch Changes

- Updated dependencies [7692493]
- Updated dependencies [7692493]
  - @scp-dev/core@0.11.0

## 0.9.1

### Patch Changes

- 14ea99a: The broker's hot paths no longer scale with every endpoint it ever saw. A hello reads only the claimed row instead of every endpoint's view, `list` and `snapshot` read only rows they could show, and calls that visit every row derive each row's scope once per request. Ended subagent and lineage child rows offline for a day with no unread mail are retired by the sweep (`endpointRetireS`, `Infinity` keeps them). A hook's process table read gives up after 1.5 s.
- Updated dependencies [14ea99a]
  - @scp-dev/core@0.10.1

## 0.9.0

### Minor Changes

- 6881d37: Remote MCP endpoint: `RelayHub.mcp()` serves an account to MCP clients over Streamable HTTP with JSON responses and `Mcp-Session-Id` sessions. Each grant gets one client machine `<label>-<4 hex>` with a default endpoint named for the label and the forced `client` label; `relay_join` gives a session its own endpoint and `relay_leave` drops it. Endpoints are claimed with `in` and `out` of `["*"]`, so they stay within the account, and every result ends with the unread count. Waits are capped at `mcpWaitS` (50 s) and results at 150000 characters. Hub clients gain the `title`, `receipts`, `message`, `peers` and `leave` methods. SPEC section 14.9 describes the endpoint.

### Patch Changes

- Updated dependencies [6881d37]
  - @scp-dev/core@0.10.0

## 0.8.3

### Patch Changes

- Updated dependencies [6e8e028]
  - @scp-dev/core@0.9.0

## 0.8.2

### Patch Changes

- bba5dc8: A queued message's machine waker call after a hold ends now counts against the sender account's per-hour cap once per message and window, and a call that only a per-hour cap refused is retried at the alarm once that cap's window resets, instead of waiting for the next new message.

## 0.8.1

### Patch Changes

- 906bb6c: A machine waker hold that ends (its `declineHoldS` expiry at the alarm, or `RelayHub.clearWakeHold`) now wakes the machine once for mail already queued for its hibernated endpoints, under the same debounce, waking state and caps as a delivery; another account's mail only with cross-account wakes on.

## 0.8.0

### Minor Changes

- bce21aa: Machine waker: a `wake` option on `RelayHub` (`HUB_WAKE` defaults). `crossAccount` (off by default) lets a contact's message from another account wake a hibernated endpoint once every cross-account check passed, within per-hour caps per sender account and per target endpoint. An accepted wake shows the row `waking: true` in views, the graph and presence events until its claim mirrors in, or falls back to hibernated after `wakingTimeoutS`. The debounce, backoff and a decline's hold time are configurable, `clearWakeHold(machine?)` clears a hold, and the hold, debounce and backoff now live in the hub's storage, so a restarted hub keeps them. `EndpointView` gains the optional `waking` field.

### Patch Changes

- Updated dependencies [bce21aa]
  - @scp-dev/core@0.8.0

## 0.7.3

### Patch Changes

- Updated dependencies [a4ebb80]
- Updated dependencies [b866b51]
  - @scp-dev/core@0.7.1

## 0.7.2

### Patch Changes

- Updated dependencies [adff5e5]
- Updated dependencies [adff5e5]
  - @scp-dev/core@0.7.0

## 0.7.1

### Patch Changes

- Updated dependencies [03447b6]
  - @scp-dev/core@0.6.0

## 0.7.0

### Minor Changes

- 7600fb6: Wake hooks for hibernated sessions and remote spawn runners. A provider marks a session hibernated with `swarm hibernate --wake <provider> --ref <ref>`: it shows as `hibernated` (wakeable, never offline), and a delivery to it runs the provider's configured waker, which brings the session back to reclaim its endpoint and drain its queue. A machine whose bridge is down can register a signed wake webhook with `swarm machine wake-url`. `swarm spawn --via <runner>` hands the spawn to a configured runner that starts the session on another machine, where it shows under its parent through a cross-machine link and hands back to it.

### Patch Changes

- Updated dependencies [7600fb6]
  - @scp-dev/core@0.5.0

## 0.6.3

### Patch Changes

- Updated dependencies [4fbdc8f]
- Updated dependencies [53c05c3]
  - @scp-dev/core@0.4.0

## 0.6.2

### Patch Changes

- Updated dependencies [b8d27cf]
  - @scp-dev/core@0.3.1

## 0.6.1

### Patch Changes

- Updated dependencies [22e3409]
- Updated dependencies [e17aac8]
  - @scp-dev/core@0.3.0

## 0.6.0

### Minor Changes

- b571297: A session can be linked under a parent on another machine of the same account: `swarm join --under me/<machine>/<handle>` from the session, or `swarm adopt <child> --parent me/<machine>/<handle>` by the human at its terminal. The child stays a root of its own machine and records the parent as a remote address that its bridge mirrors, so every machine and the hub show it as the parent's child, and the dashboard graph and Sessions tree draw it under the parent with its machine tag. The parent and the child reach each other both ways through the hub, a link that would close a cycle is refused, and `swarm unlink` clears it.

### Patch Changes

- Updated dependencies [b571297]
- Updated dependencies [d1570ab]
  - @scp-dev/core@0.2.0

## 0.5.1

### Patch Changes

- 100a961: Ambient pi swarms come up and stay clean. A broker whose state directory was wiped or whose socket another broker took over stops, so its shims reconnect to the live one. A pi session starts its shim only once the previous one exited and reports a shim that could not claim the endpoint, and a shim exits once its harness is gone. A named relaunch, or a session its harness restarted in process, takes back its own endpoint instead of minting a `-2`. A broker linked again under a new machine name relabels its endpoints, and bridges drop the rows of released machines and of their own former name. `swarm --version` reads the installed package.json, and a closed stdout pipe ends a command quietly.
- 100a961: A wakeable endpoint whose waker lives shows `idle`, never `offline`: the connection that set its wake (the MCP shim, the pi extension, the OpenCode plugin's waiter, the Codex launcher) counts as its waker until it closes or sets `none`, a hook waker for `LIMITS.restartGraceS` more while its harness starts the next one. `list` keeps such endpoints without `--all`, and the broker reports the waker's leaving like other presence changes. The hub and other machines show a live mirrored row with the presence its machine sent, not one its `last_seen` decays to.
- Updated dependencies [100a961]
- Updated dependencies [100a961]
  - @scp-dev/core@0.1.6

## 0.5.0

### Minor Changes

- 868ec53: Same-machine traffic shows on the dashboard. A linked broker reports metadata of deliveries between its own endpoints to the hub in batched `local_events` notifications: sender and recipient handles, kind, time and hashed message and thread ids, never a body, note, label or title. The hub counts them in the graph's message edges and streams them to watchers and the dashboard as `message` events marked `local`. `mirror_local: false` in `cloud.json` turns it off.

### Patch Changes

- 0a511fc: A claim that names no harness takes it from the harness process it runs under: `--as` commands, the MCP shim, hooks and `swarm join` infer it from the shell's process walk (claude, codex, opencode, pi, muse, agy, grok, gemini) or the harness's environment before falling back to `cli`, `hook` or `mcp`. Those generic harnesses never replace a known one, and a row created with one heals to the harness of its next claim. Claude Code hook text now fits Claude Code's caps (8000 characters and 200 lines of context, 2000 and 20 of a stop reason): bodies that would be cut end in `[truncated, N more chars: swarm show <id>]`, and the new `swarm show <id>` prints a delivered message whole. A hook shows up to 7168 bytes of wrapped messages at once (was 4096). `swarm up` ends with the wake-enabled launch of each installed harness.
- Updated dependencies [0a511fc]
  - @scp-dev/core@0.1.5

## 0.4.0

### Minor Changes

- 5be17ee: The relay dashboard's graph streams live: a member's same-origin event socket carries presence, endpoint changes and message metadata (never a body), so a message pulses along its edge as it is sent. A full-window view at `/orgs/<handle>/graph` suits a big screen. The layout settles once and holds still, machines are soft regions joined through the hub, and harnesses show their own marks. The hub gains a `dashboard` hook and `dashboardEvent`.

## 0.3.1

### Patch Changes

- 44d3bf6: Endpoints advertise how they wake when idle: `wake` is `channels`, `pi`, `opencode-plugin`, `codex-app-server` or null, set by whatever connects (the channels MCP shim, the pi extension, the OpenCode plugin waiter, the Codex launcher) and carried in `EndpointView`, the bridge mirror and the hub. `swarm list` gets a WAKE column, an idle agent no message wakes shows `idle (next turn)`, and send results say `delivered; waking it` or `delivered; it sees this at its next turn` for an idle recipient. Claude Code subagent handles are now `<parent>-<short type>-<id4>` from the parent's current handle, and a subagent's title comes from the description its parent launched it with.
- Updated dependencies [44d3bf6]
  - @scp-dev/core@0.1.4

## 0.3.0

### Minor Changes

- 171958d: The hub can judge its own account's sends between machines before delivery: `RelayHub.configureJudge` takes a judge policy, and `holds`, `holdShow`, `holdRelease` and `holdRefuse` review what it held. Without a policy the hub holds no judge and its send paths are unchanged. The judge gate moved from the broker into `@scp-dev/hub` as `JudgeGate`, with overridable caps and an injectable key file reader; the broker's behaviour is unchanged.

### Patch Changes

- 4422a53: A session started by hand can sit under an orchestrator: `swarm join --under <parent>` (MCP `relay_join` with `under`) links the session itself under an agent it may message, taking on a spawned worker's place and scope; `swarm adopt <child> [--parent <p>]` links any local root agent and its subtree, for the human at a terminal (an agent without one is refused); `swarm unlink [<child>]` puts it back at the root, for the human unless the policy sets `defaults.unlink: "self"`. Cycles are refused, both are audited as `adopt` and `unlink`, a linked session's later claims take it back where it sits, and the bridge resyncs so the hub, the other machines, `swarm list --tree`, the dashboard tree and the graph show the new parent.
- Updated dependencies [4422a53]
  - @scp-dev/core@0.1.3

## 0.2.0

### Minor Changes

- 8c6a142: The hub's `graph()` returns listed endpoints, spawn edges and per sender and recipient message counts over a recent window, with no message bodies. The relay dashboard draws it as a live graph of machines, agents and their links next to the table.

### Patch Changes

- ebd50b6: Sessions join the relay on demand: `swarm join [<handle>]` (MCP `relay_join`) puts the session that runs the shell on the relay, hooked or not, and names it once; `swarm name <handle>` renames a root session in place, keeping its id, mail, threads and relations, refusing a handle another endpoint holds (a spawned worker only with the policy's `defaults.rename: "self"`), and the hub renames its mirror in place; `swarm leave` (MCP `relay_leave`) takes it offline with its mail kept. `swarm setup --join manual` keeps hooked sessions off the relay until they join; `auto` stays the default. A send to an agent no live session holds says `queued: no live session holds <addr>`, and `--live` (MCP `live: true`) refuses it with `not_live` instead of queueing; `swarm list` shows live endpoints by default and offline ones with `--all`. `swarm claude` without `--name` asks the session to pick its own name with `swarm name`.
- 98a26dd: An endpoint whose harness process exited without a session end goes offline at the broker's next list, claim or presence check instead of after the hook idle window, so other machines stop seeing it live and its handle can be claimed again. A swarm command whose stdout is a socket, as Node hands a child, no longer ends it on exit, so the shell that ran it keeps writing instead of dying of SIGPIPE. The hosted relay revalidates a credential by its table rather than its id prefix. A member's current credential releases an offline machine that an older token of theirs bound. A `machine` label that names the hostname names the configured machine instead.
- 03eafb4: Hooks infer a title for an untitled session from the harness's own name for it or its first prompt, and never over an explicit one, and remind it every `SCP_TLDR_EVERY` prompts (default 10) to refresh its now line. Another org member's machines render as `<org>/<machine>/<handle>`, your own as `me/<machine>/<handle>`; both forms and `local/<handle>` are accepted as input.
- Updated dependencies [ebd50b6]
- Updated dependencies [98a26dd]
- Updated dependencies [451b2db]
- Updated dependencies [03eafb4]
  - @scp-dev/core@0.1.2

## 0.1.1

### Patch Changes

- f83cab6: First release through the CI release workflow, with provenance.
- Updated dependencies [f83cab6]
  - @scp-dev/core@0.1.1

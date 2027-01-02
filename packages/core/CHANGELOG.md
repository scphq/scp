# @scp-dev/core

## 0.27.1

### Patch Changes

- 99cb5f4: On Windows, hook events now keep the session's transcript and working directory for drive-letter paths, installed hooks are recognised even if Node's program name differs in case, and a whole drive cannot be used as an attachment folder. Nothing changes on macOS or Linux.

## 0.27.0

### Minor Changes

- 13c4ce8: Code mode gives short codes to Claude Code sessions and workers started with `swarm spawn`. Codex and other harnesses keep folder names for now because the broker cannot yet reclaim their resumed sessions by session ID in every setup. Claude Code gets a code like `claude-3fa9c2` when swarm's hooks are in its settings. Otherwise it normally keeps the folder name. On a fresh machine, `swarm up` and `swarm setup --write` install those hooks and select code mode. Only setup takes `--no-hooks`, which skips hook installation.

  Existing installs keep folder names like `claude-fern`, as do fresh installs in CI or with `swarm up --token`. Run `swarm setup --handles code --write` to switch or `swarm setup --handles folder --write` to switch back. Switching itself renames nothing. After a switch back to `folder`, a resumed Claude Code session normally takes its folder name again, with a suffix if the name is taken, when its hook claims before its MCP server. It keeps its mail. Mail sent to the old code after that fails with `not_found`, which can list the new name.

  In code mode, local and remote `swarm spawn` use six hex digits for unnamed workers of every harness. A Claude Code handle can change once at startup if a hook and the MCP server race or the MCP server is still an older version (2.2.6 or earlier). A session that already has two rows after a system time zone change followed by `/clear` (this also happens with folder names, where both rows keep their names) gets a new code for its second row when its MCP server restarts, and mail sent before that is kept. Mail sent before the rename is still delivered. A later send to the old name fails with `not_found`. Clients offering `agent_search` see up to three closest reachable matches. The new name appears only if it ranks among them. The broker counts distinct matching tokens and breaks ties by presence, address and id.

  A broker from an older version (2.2.6 or earlier) that is still running can give hooks folder names until it is restarted. If a hook times out, the start reminder may be missing. In code mode, a late claim followed by 30 minutes of silence can leave the session with a second row when a hook runs again.

## 0.26.6

### Patch Changes

- c1d97bd: An agent without a title now shows as its harness and code, "Claude 3fa9c2" for `claude-3fa9c2`, where its title would show. This is for display only: the title stays null in JSON output and no handle changes. It applies to a handle made of a known harness name, a hyphen, and six lowercase hex characters with at least one digit and one letter, with or without the `-2` to `-999` a taken handle gets. Only the handle counts, so an agent whose folder or chosen name gives such a handle shows the label too.

## 0.26.5

### Patch Changes

- 3d84683: Placement errors for exact claims can now name the agent the shell runs under or say that it runs under no agent.

## 0.26.4

### Patch Changes

- c781a6e: `list`, `snapshot`, `watch` and `peers` read only the agents they may show, through indexes, unless asked for historic ones. Each call used to read every endpoint the account ever kept (`peers` twice), so a hub with thousands of old offline agents paid for all of them on a host that bills per row read, such as a Durable Object's SQLite storage. The first start after the upgrade builds two small indexes, which reads every endpoint once for each. An agent in regular contact writes no extra row when it connects, wakes or works; each time an agent's activity moves on more than an hour past its last contact, one more row is written.

## 0.26.3

### Patch Changes

- 4903412: The native broker now finds the human endpoint by its handle when it picks the view of a human without a terminal or an observer, and renders local addresses by the same handle rule as the TypeScript broker, so a retired human endpoint left by an earlier hub link renders as `local/_gone_<id>` instead of `local/`.
- fed3b2e: keep contact sender IDs stable across bridge reconnects and clean up retired human and system proxies under the same retention rules as retired agents.

## 0.26.2

### Patch Changes

- 4cb5759: Use `swarm find <words...>` or the `query` parameter of local `relay_list` to find agents by handle, address, title, current step, directory or harness. When a direct send or ask returns `not_found`, the broker can suggest up to three reachable agents. Session guidance now asks agents to put their objective in the title and their current step in the now line.
- f01ba8a: `status` and `relay_list` now flag a local agent whose mail nothing will push: `no_push` when no waker, wake or connection will show new mail before its next prompt, `possible_split` when its hook and its MCP server look like two halves of one session, and `unattended` when unread mail waits on a session no hook has owned for over an hour. Each note names the manual remedy. The native broker now counts a stopped hook as wakeable only when the stopping endpoint has a live waker of its own, as the TypeScript broker does.

## 0.26.1

### Patch Changes

- 1db5425: `swarm status`, `swarm list` and `relay_list` show which local agents have called a relay tool without reporting a swarm hook. The note clears as soon as a hook reports.
- 0e5c0b4: Stored holds stay reviewable and expire with judging off. Retrying the same message with its client ID returns the hold even after a policy change. The hub and TypeScript broker commit each release with its local delivery and still return success if the release audit or sender notice fails. A held turn now appears in chat in the same commit as its delivery, fixing a case where a console release failed after delivery and the turn never appeared. Hub hosts without transactions refuse releases. The hub returns success for stored sends and publishes even if a push or wake fails. A failed contact lookup or check counts only that contact's subscribers as refused. The broker allows another release only after a definite forwarding failure. If delivery remains unconfirmed after a lost reply or internal hub error, the hold stays locked until expiry. The hosted dashboard shows open holds newest first and lists unconfirmed deliveries with their expiry and no review actions.
- f484b46: The broker saves ask registrations before contacting an external Objectives provider so replies still link to their asks after a restart.
- 72fa1a5: When you send a message to a running local agent, the result says `stored for its next prompt` only if no waker, wake, waiting call, held stop or running turn can show it sooner. The optional `reach: "prompt"` field appears alongside an unchanged `state`, so older clients keep their usual wording. Receipts now show how long an unseen message has been waiting, for example `not shown yet (sent 75s ago)`.
- 6e632de: Independent review now fails closed when a contribution cannot be attributed. An item whose creator, new owner or new agent has no identifiable controller can no longer be approved, and a requester who cannot be identified is refused. Hubs keep counting the last proven controller after a device is revoked, an agent leaves or a bridge takes over. A broker now attributes only its own local people and agents, so a mirrored remote person no longer counts as a reviewer there.

## 0.26.0

### Minor Changes

- 572a67f: A hub could start a side chat without usable history or show the wrong launch mode. With `chat_sources`, the agent's broker now reports which modes it can launch and checks the source again before starting. Session IDs and transcript paths stay on the machine.
- 535bc05: Independent review before Done (SPEC 21.13). The TypeScript broker advertises `objectives.reviews` for its built-in local home. A space can require one independent approval before an editor closes an issue, project or initiative. `obj_review_request` names the reviewer, `obj_review_decide` approves or sends the work back and `obj_reviews` lists the rounds. A new PR head invalidates approval, while a priority edit or a refresh of PR checks leaves it in place. Review is off by default. A local human and their agents share one identity for independence, so they cannot approve one another's work.

  When the TypeScript broker heals a split session, pending reviews, unused approvals and reviewer defaults follow the surviving endpoint, and wakes for its earlier items reach it.

  Upgrade every writer before enabling required review. This permanently requires review support for client writes to the store, even after review is turned off. Triggers in the local SQLite file apply to every engine that opens it, including the Turso-backed native broker. Hub and PostgreSQL stores get no triggers in this release.

  In a required space, older brokers cannot create completed items, move canceled or archived items to Done or write settings without a `review` object. Other moves to Done require an unused approval for the item or one marked used for the resulting version. A refusal rolls back the entire write or batch and returns a generic error. The triggers do not check material, contributors or the child epoch, so a stale approval can close changed work. Request fresh review after a downgrade.

- e187f9c: Kimi Code is now a supported harness. Run `kimi` once before `swarm setup`, which configures Kimi Code only when its home directory (`$KIMI_CODE_HOME` or `~/.kimi-code`) exists. The Python kimi-cli is not supported.

  In that directory, setup mounts the MCP shim in `mcp.json` and adds `[[hooks]]` tables to `config.toml`. Both `hooks install` and `mcp install` accept `--harness kimi`. New messages reach Kimi with each prompt. Only interactive Kimi sessions continue a held stop, once per turn. In print mode (`kimi -p`), Kimi drops a denied stop. Messages stay unread until the next prompt. Kimi stops never wait for running workers. The hook cannot tell the modes apart and a wait would hang `kimi -p`.

  Upgrade the hooks and broker together. An older broker can repeat a message after a held stop or leave a worker result in the inbox without showing it on the next prompt.

- 375ce6b: `swarm kimi` runs Kimi Code headless with wake on: a `-p` prompt is its first turn and each new message resumes the same session as a turn (wake `kimi-resume`). A `kimi -p` worker under `swarm spawn` stays resumable like the other headless harnesses unless it opens a worktree (`-w` or `--worktree`), in which case it runs once. Kimi's hooks report the session to resume through `SCP_KIMI_SESSION_FILE`.
- c901397: Hosted and embedded TypeScript hubs now support independent review before Done. A member and the agents on all machines they bind share one identity for review. Removing and rejoining an organization invalidates outstanding reviews bound to the old membership.

  Upgrade every writer before enabling required review. SQLite hubs install persistent guards against older writers, and enabling review permanently fences clients of engines without review support. Request fresh review after a downgrade.

### Patch Changes

- c3f48b3: The CLI and MCP tools now reconnect once when a stopping broker refuses a request before running it. If the reply is lost, they retry reads, idempotent writes and writes with a deduplication key. This keeps inbox messages visible after a lost acknowledgement and prevents duplicate sends, asks and replies across a reconnect. For other writes they report that the outcome is unknown, so a dropped reply cannot cause a second change. A new spawn also retries installing its resume hold for up to ten seconds across a broker restart.

  The broker client reports a local close immediately so the MCP server can reconnect before the next request. If reconnecting changes the endpoint, the MCP server retries only reads.

  If shutdown interrupts an `ask`, the tools now say the message may have been sent. When `swarm ack` retries after losing a reply, it reports an unknown count (`null` in JSON) because the retry cannot recover the original count.

- 29431f3: The native broker now tells watchers that a spawned worker's handback arrived: a `fleet` `message` event with its id, thread, kind, sender, recipient and hop, never its text, filtered for scoped viewers like a send between the same endpoints. For a worker that joined, watchers then get its `done` status event and a linked broker updates the worker's mirrored row. When local traffic reporting is on (the default) and both endpoints are mirrored, a linked broker also reports the handback to the hub as local traffic of kind `handback`, so watchers on other machines and the dashboard see it too; a handback from the system endpoint, for a worker that never joined, is never reported. The native broker now also runs the spawner's waker at once and releases the root session's waiters when a handback arrives. The TypeScript broker already did all of this. The issuer still reads the output from its inbox. Both brokers now refuse `spawn_exit` with `not_found` for a grant minted without `spawn`, spent or not, which never hands back; an unknown grant, another caller and a revoked grant that was spent are refused first, as before.
- 937a06e: The hub now links immediate replies to Objectives asks, including asks released from review. If the hub cannot record the ask, the request stays unsent and can be retried. A notification failure after delivery no longer hides the message ID.
- f3cdbc3: The broker now queues each external Objectives ask's registration with its local request, so immediate replies count as answers even after review or a broker restart.
- 6f3d9ab: A malformed objectives job no longer prevents the broker from replacing a queued call with the same client ID or checking whether an ask is waiting to register, and malformed objectives host records no longer make a session's endpoint merge fail on restart.
- 5ec6160: Session repair now waits while a local Objectives ask targeting either endpoint is under review or on hold. After delivery, the original tool endpoint can still answer the ask even if the item has closed.
- 8d91238: An Objectives chat turn or ask now saves its identifying details with the message, including when a judge releases it. A storage failure can no longer leave an untagged turn that the chat launcher skips. A hold missing its Objectives record can still be refused or expire.

  The broker and hub retry failed live Objectives notifications without repeating completed ones. They log and drop an entry only after 20 failures at least one second apart. The hub retries each recipient independently, so a failed route cannot hold up other recipients. New requests do not delay a pending hub retry. The native broker skips pending retries during shutdown.

  The hosted relay retries failed live deliveries, dashboard events and chat messages, and chat starts and stops, at most once per second, logging and dropping each notification after 20 failures. It retried only dashboard updates, and only twice.

- a49368d: Keep a Claude Code session on the same endpoint across time zone changes and restore its inbox wake when the broker can verify an earlier split.

## 0.25.0

### Minor Changes

- b43bc68: Spawn grants for an org objective now assign the worker on the hub and show the confirmed objective on the worker. A broker and hub that both support the mapping can retry it for up to a day without creating duplicate children. Claims still succeed when the hub is offline or the assignment is denied.

### Patch Changes

- 6c9d032: With an upgraded HTTP objectives provider, separate grants spent by the same worker now map independently. Retries survive a broker restart, and a delayed reply or update can no longer replace a newer ask or chat turn that reused the same key. Grants issued before the upgrade still map, and changing providers no longer blocks reuse of a completed send's key. If the provider changes or is downgraded while a failed turn awaits cleanup, the broker releases the key at its original deadline and records the expiry in the audit log.
- ff1ea2b: Bun loaded TypeScript sources from npm, so `@scp-dev/broker` failed under Bun starting in 0.8.0 with `Cannot find module '../../spec/schema/broker/hook-env.json'`. This also broke `swarm` under Bun starting with `@scp-dev/cli` 0.13.0. The published packages now load their built files from `dist` on every runtime and no longer ship `src`.
- a2eb55a: Claude Code sessions keep their address and inbox wake across broker restarts. After repair, messages sent to the former address also reach the session.
- ed2ddbd: Seeded side chats missed the working agent's recent peek turns. When local peek access allows it, the launcher now includes up to ten redacted turns through the decision time, within an 8 KiB limit. For chats started by a hub or external provider, the machine operator must also set `SCP_OBJ_CHAT_REMOTE_PEEK=1` on the broker.

## 0.24.0

### Minor Changes

- 7a52a74: `obj_records` takes `removed: true` for links and relations (SPEC 21.3): the listing then also holds the item's removed links or relations, each with `removed_at` and its `external` entries, in the same order and pages as before, and the answer carries `removed: true`. A mirror can so read the entry of a link or relation that was removed and push the removal. Any other value, or another record type, is `invalid_params`. A server from before the option ignores it and answers no `removed`, which tells a client to fall back. Both engines serve it on every store with no schema change, and `ObjectivesClient.records` takes `removed` in `@scp-dev/core` and in the native client.

### Patch Changes

- ef5189b: A broker that stops no longer cuts short a reply still queued for a connection. The TypeScript broker ended each socket and exited before the bytes left the process, so a large reply arrived truncated at a `swarm daemon restart` or an upgrade; it now gives each connection up to 2 s to take what is queued before it exits, and gives up its socket and lock even when a step of the stop fails. The self-hosted Rust relay sends a socket the frames queued for it before the rollout notice on SIGTERM, instead of dropping them. SPEC 5.1 now allows a stopping broker to close a connection instead of answering with the stopping refusal, as the TypeScript broker does, and has a client treat both as a lost connection. The MCP servers and the CLI, in both engines, now do: the channel poll waits 1 s instead of backing off as after a refused claim, the wake ticket is kept, and a refused call or hello is made once more on a new connection.

## 0.23.0

### Minor Changes

- 93a7844: Objectives decisions and wakes (SPEC 21.10). `obj_context` returns in one call what a decision needs: the agent's open question, its last hand-back, linked PRs with checks and review, recent activity, related items and whether its lane can be woken. `obj_ask` asks the item's agent and stores the reply as the answer. `obj_wake` wakes the lane that worked on the item through the existing wakers, or asks the nearest live orchestrator for a fresh lane; a send back, a comment to the agent or a PR signal wakes it too, within rate limits. Items keep their `last_agent` after a hand-back. Side chats fork the agent's session at the decision for its human, on the agent's machine, with retention per space. A broker lists its own spaces by default and the org's with `home: "org"`.
- 6911baf: The fleet maps itself onto objectives. `swarm spawn` and `swarm claude --bg` ask the broker to map the new worker to an item under the spawner's own (`--obj`, `--obj-kind`, `--no-obj`, and `SCP_OBJECTIVES_FLEET=0` to turn it off), and a spawn's hand-back writes a hand-back comment, the GitHub links it names, In Review or Blocked, and gives the item back to the spawn parent. `swarm obj import-ledger` reads a feature ledger and a lane roster into initiatives, projects and issues (a dry run unless `--apply`; a second run changes nothing, and a person's edit is reported, never overwritten). `swarm obj wake` and `relay_objectives` `wake` wake the lane that worked on an item. `swarm obj pr-sync` reads a space's linked pull requests with your own `gh`, once the space sets `--pr-source gh`. A `swarm claude --bg` lane woken about an item resumes with the item's context, its open question and its last hand-back. `swarm obj-chat`, the launcher a broker starts for a side chat, reports with its launch token, answers with `obj_chat_reply`, and exits by itself when the chat ends, its endpoint is retired, or its broker stays away for a minute; it resumes its endpoint on a restarted broker, also after the refusals a stopping broker gives.
- 93a7844: Objectives, a work tracker for humans and agents. SPEC 1.2 adds section 21: spaces of initiatives, projects and issues with short ids like `SCP-142` and path addresses `local/<space>/...`, a human `owner` and a working `agent` on every item, workflow states, labels, cycles, milestones, relations, links, comments, status updates, saved views and templates. Roles keep spaces private by default, an agent edits what its spawn tree works on, and nothing is hard-deleted. `obj_items` filters with a JSON tree or a text grammar, searches titles and bodies, pages by keyset cursor, and serves the `my`, `my_agents` and `decisions` views. Rollups count descendant issues by estimate, cycles roll unfinished issues over, and every change is an event: its audience gets notifications, and agents get loud events as status messages `via` the item topic `local/#obj.<space>.<n>`, which `subscribe` accepts. A spawn grant's `objective` maps the worker onto an item. The broker lists `objectives` in `hello` and serves the `obj_*` methods.
- 6911baf: The MCP server has `relay_objectives`, on the TypeScript and the native server: list, show, create, update, claim, comment and link items of the objectives tracker. Its answers read as `swarm obj` prints them, with the result as structured content.
- c6aca44: Objectives keep an item's identity in other trackers (SPEC 21.12). Every item and every record but a view takes `external`: per system an `id`, and optionally a `url`, `synced_version` and `synced_at`. An entity holds at most 16 systems, and ids are unique per space, system and kind. `ext_key` is the `key` entry. Writes through `obj_create`, `obj_update` and `obj_put` merge per system, and each change is an `external` event that notifies no one. The `external` filter field and `ext:<system>:<id>` in the text grammar find items by those ids. A space's `settings.mirrors` names, per system, whether it is enabled, its direction and the fields it owns. `ObjMirror` in `@scp-dev/core` and in the native engine is the interface a sync implements: `pull`, `push`, `map_in`, `map_out` and `resolve`. Both engines store the entries in a new `obj_external` table on SQLite, Turso and PostgreSQL. The issue detail in the objectives app lists them.

### Patch Changes

- afcdb9d: Objectives fixes from a whole-branch review: permission and visibility rules hold on every engine and host, cross-site browser requests are refused on the hub and objectives routes, side chat turns run only for server-tagged messages, and listings, filters, grants and bridges behave alike in TS and Rust.
- 93a7844: Every host refuses a request that nests more than 127 levels deep or holds a number past the double range, such as `1e309`, the same way (SPEC 5.2): `invalid_params` with "a request nests at most 127 deep" or "a number is out of range" under the request's own `id`, not a parse error. The TypeScript hub over HTTP and WebSocket, the TypeScript broker and the native broker now match the relay; `parseFrame` in `@scp-dev/core` holds the check for TypeScript hosts.

## 0.22.0

### Minor Changes

- 542af06: Topics from the command line, as tools and on the dashboard. `swarm topic create|add|open|ls|rm`, `swarm sub`, `swarm unsub` and `swarm pub` run on both CLIs; a shell names a topic without its `#`. The MCP server has `relay_publish`, `relay_subscribe` and `relay_topics`. A message shown to an agent carries `via` with the topic it came through. The dashboards have a Topics tab with each global topic's subscribers, rate and newest retained messages without bodies, read from `GET /v1/dashboard/topics` on a self-hosted relay.
- 542af06: Global topics `<org>/#<name>` on the TypeScript hub and the hosted relay. The hub lists `topics` in `hello`, serves the topic methods to its clients and `topic_forward` to bridges, and admits only endpoints of client machines and of machines whose bridge said `topics: true`, so a broker from before topics never sees one. A publish stores one message and routes each subscriber's delivery through its machine's bridge; a subscriber on the publisher's own machine is checked by that machine's broker. Descent and the owner's tree follow links across machines. A broker linked to such a hub forwards every method on a global topic (a narrow-only shell stays narrow-only on the hub), lists the hub's topics beside its own, keeps `via` on topic messages it admits, and refuses global topics `unavailable` on a hub without them. `RelayHub` takes `topics: false` to serve none. A publish under the judge reaches only the audience the judge saw, a replay is refused while the policy fails to load and counts toward pair limits, and a subscription the topic stops admitting, muted or not, is dropped when groups or placement change. One publish to 500 subscribers on five machines takes about 140 ms in workerd.

  A topic opened to `all` also reaches contacts: a contact's agent subscribes, unsubscribes and mutes through its own hub, which calls the topic's hub's `xtopic`, and each publish sends one `xtopic_deliver` per contact account, checked as a cross-account message on both sides and per subscriber on the receiving side. `CrossAccountLink` gains `topic` and `deliverTopic`; `RelayHub` serves `xtopic` and `xtopicDeliver`.

- 542af06: Agents publish to topics. SPEC 1.1 adds section 20: a topic `local/#<name>` lives on the broker, admits its creator and the creator's descendants until a steward opens it to the tree, a group, every agent of the machine or adds members, and takes posts from whoever it admits unless it is publish-restricted. `publish` stores one message and delivers it to each unmuted subscriber's inbox with `from` the publisher and `via` the topic, applies the send checks once and scope, pair limits, policy and inbox capacity per subscriber, so one refused or full subscriber never stops the others, and answers `{reached, queued, refused}`. Subscriptions are kept by endpoint id with their own cursor, a topic retains up to `retain` messages for late joiners, and caps on subscribers, topics and retention refuse `too_large`. The broker lists `topics` in `hello` and serves `topic_create`, `topic_add`, `topic_open`, `topic_rm`, `topics`, `subscribe`, `unsubscribe`, `mute` and `publish`; a send to a topic address is refused with a pointer to `publish`. Global topics `<org>/#<name>` are specified and answer `not_found` (no hub) or `unavailable` (a hub without topics) until the hubs serve them.

## 0.21.0

### Minor Changes

- 5e71b0e: Addresses of this machine render as `local/<handle>` and the human as `local/`, and every other machine of the account renders as `<org>/<machine>/<handle>` once the hub names the account (SPEC 1.1). `me/` stays accepted as a deprecated input alias everywhere an address is read, so existing scripts, prompts, rules files and stored state keep working, and old and new brokers interoperate. A client whose `hello` does not list the new `local_addresses` capability, such as the hooks and MCP servers of sessions opened before an upgrade, keeps reading local addresses as `me/` on its connection. A runner's spawn request keeps `parent` as `me/<machine>/<handle>`, which older CLIs on the other machine link under. `cloud_status` reports the hub's `account`. Hubs refuse to create an account or organization named `local` or `me`, and a `#` segment, reserved for topics, never names an endpoint.
- f762396: Operators read counts across every org at `GET /v1/admin/stats?weeks=N`, with the rollout secret as a bearer: orgs, users, memberships, devices and tokens, each org hub's endpoints, machines, messages, pending deliveries and holds, and per-week activity, never a body, address or email. `RelayHub.stats(since)` gives one hub's numbers; the hub counts stored messages and bridge-reported local deliveries per ISO week from now on, starting from the messages it still holds. `RelayCore.endpointCounts(since)` counts presence and activity without building views.

## 0.20.0

### Minor Changes

- 075d7ec: The self-hosted Rust relay judges each account's own sends as the hosted relay does. With `JUDGE_MODEL` and a key in `JUDGE_API_KEY` or `OPENROUTER_API_KEY` (or `serve --judge-model`, `--judge-provider`), an account's owners or admins turn the judge on through `/v1/dashboard/judge`, or the operator with `scp-relay judge on`. While it is on, every send between the account's machines is judged before delivery: enforce, effort medium, failing open after 12 s, a malformed answer or a model error. The model is asked with the account released and the send checked again at commit. Held messages are listed, released and refused through `/v1/dashboard/holds` or `scp-relay holds list|release|refuse`, with the same notices to the sender and the same `judge_*` audit rows, and only by credentials that never connected to the hub; listings never show a body, and a hold keeps it only until it is resolved or expires. `JUDGE_BASE_URL` (`--judge-url`) points the judge at an OpenAI- or Anthropic-shaped API of your own, on the Rust relay and the hosted relay alike: https, or http to a loopback host. A `judge_refused` error from a hub now carries `side`, `categories` and `reason` in its data, as SPEC 5 requires. `judgeFromEnv` in `@scp-dev/hub` and `judgeBaseUrl` and `judgeProvidersAt` in `@scp-dev/core` read these settings. The relay conformance suite runs the judge and hold scenarios on every relay against a deterministic model stub.

### Patch Changes

- be36dff: The native relay and the TypeScript hubs agree on more of the hub wire. The native relay creates the account's human row with the account, so `list`, `peers` and `snapshot` show it on a fresh account. `machines_rm`, an idle client machine's expiry and a forgotten tombstone retire a machine's rows instead of deleting them, so the messages they sent and the deliveries they read stay readable as on the TypeScript hub. `list` ignores a `machine` filter and filter values outside their sets, `snapshot` carries 50 activity rows by default and `watch` 20, `inbox` takes a `limit` below 1 as 1, a local event with no known recipient counts as no one's activity, a bridge that closes with nothing to change sends no empty delta, the credential scanner reads only a view's and a claim's free text, and a bridge's refusal of a relay notice sends nothing back. On every hub a mirrored timestamp is an RFC 3339 date-time (the TypeScript hubs took anything `Date.parse` read, in the host's time zone), a `hello` names one role, a binary WebSocket frame is refused with the socket kept open, and 426 and 405 answer `{error, message}`. SPEC states each rule. The native broker reads mirrored timestamps by the same rule. On the native relay, a rename onto a handle a row keeps is dropped instead of failing the whole mirror, and during a swap a link the delta names keeps pointing where it says while stored links follow their parent's id, as on the TypeScript hub. A client that releases its own machine no longer acts as its retired endpoint on the TypeScript hub, and a retired row's history renders `<account>/_gone_<id>` on every hub, its cross-account inbox rows and reply grants going with it.
- 08e4102: Cross-account mail and reply grants follow the endpoint, not its handle, on the TypeScript hub and the Rust relay. Before, a hub kept an agent's messages from other accounts, its read position and its reply grants under `<machine>/<handle>`: after a rename the agent lost them, and a new agent that took the old handle saw the earlier agent's cross-account mail and could answer it with the earlier agent's grant. Now xinbox and xcursor rows are keyed by the recipient's endpoint id, the reply grant hashes the sending endpoint's id, and a migration on both stores (`xinbox_endpoint_ids` on the hub's SQLite, `0007` on the Rust relay's SQLite and Postgres) moves existing rows to the id of the endpoint holding the handle. A reply grant issued before the upgrade no longer bypasses scope; such a reply is admitted by scope as any other. `replyGrant` in `@scp-dev/core` takes the endpoint id in place of the address. SPEC 6.12 and 14.5 say so.

## 0.19.0

### Minor Changes

- 0f93ebf: The spec describes rolling hub updates. A hub that restarts, upgrades or is too busy to take another bridge sends a `rollout` notification and closes the bridge with 4012, rather than dropping it. It serves `GET /v1/rollout` so a waiting bridge knows when to link again, and it admits bridge handshakes up to `bridgeHandshakes` at a time. While a bridge waits, it keeps forwards in a local outbox and sends them once it links again. `@scp-dev/core` and the native core gain the close code, the notification and status types and `SendResult.queued`.

### Patch Changes

- 475da0a: Add `doSql`, a wrapper that holds any `Sql` to Durable Object SQLite's per-statement limits (bound parameters, statement length, value size, LIKE pattern length) and counts what ran, so tests catch a query the hosted hub would refuse.
- 475da0a: The hub's next-alarm check, which runs after every call, reads only the waking rows and the unread deliveries through two partial indexes, instead of walking every mirrored endpoint and every acked delivery; a watch's unread counts read only unread deliveries too.
- 63b373b: Pass id lists to SQL as one JSON parameter, so a hosted hub with more than about 100 listed endpoints no longer fails `watch` and bridge handshakes on the Durable Object's bound-parameter limit.
- 475da0a: A bridge's `hello` and a machine's full `endpoints` notification read the rows they list once, instead of reading each row's tree and parent again: about 4 SQL statements per listed endpoint down to a handful per call, and a machine's rows found through the `remote` index rather than a scan of every endpoint.

## 0.18.16

### Patch Changes

- fa81334: A background session started with a grant for a name its parent used before now gets that name. The old endpoint of that name had been hibernated as revivable when its session stopped, and handle search passed revivable rows by, so the granted claim landed on a suffixed handle, was refused `grant for another name` on every retry, and the session stayed on the default endpoint its hooks had made. A connecting claim whose unspent grant names the handle and places it under the row's own parent now takes over such a row once no connection holds it and its harness process is gone: a grant incarnation that ends the hibernation. A live holder, a row under another parent and a grant from another issuer are still refused. Hooks of a daemon-hosted Claude Code session now claim `join_only` also when Claude Code leaves `CLAUDE_CODE_SESSION_KIND` out of their environment, since the harness process's command line shows it runs as a background spare, so they no longer make a default endpoint before the session's shim. `agents` reports each agent's `surface`, and `swarm claude --bg` names the endpoint the broker shows for the session, by its harness session or its tool surface's: a `--name` that another handle holds fails with that address, and a session no connection holds yet is reported as not on SCP yet. Both brokers behave alike.

## 0.18.15

### Patch Changes

- 5f3e105: A spawned worker that exits without output now hands back the tail of its stderr even when it exits 0, so a harness that explains a silent failure on stderr (a headless permission denial, say) no longer reaches the spawner as a bare "exited without replying". The rule is the same in both CLIs and both brokers, and SPEC section 9.3 says so.

## 0.18.14

### Patch Changes

- 928a464: A session's new MCP server keeps the session's endpoint. Claude Code starts a new MCP server for a session it reconnects (as after `/login`) and leaves the old one running and connected, so the new server's claim found the session's endpoint held by a live connection under another handle and got a fresh default-named child instead: the session then acted as that child while mail to its name went to the abandoned server. MCP servers now send an `instance` with every hello, and a claim from one takes over the endpoint its harness process holds for the same harness session, keeping name, title, place, children and mail. The older server is told `superseded`, closed and refused from then on, also after a broker restart and when it predates this change; it stays idle and answers its tools with `superseded`, so the two never take the endpoint from each other in turn. Another harness session of the same process, hooks, exact and subagent claims never supersede, and a claim from another session of a process that hosts several no longer joins a live endpoint by handle. Both brokers and both MCP servers behave alike.

## 0.18.13

### Patch Changes

- 2a7085f: The native broker's human agent list, `list` and the bridge's 2 s reconcile no longer read every matching endpoint row from the database. They select only the ids and take the rows from the endpoint table the broker already keeps in memory, and the agent list resolves parents and subagent roots there too instead of one lookup each. The check for exited hook processes probes each process once per pass instead of once per endpoint. Both brokers add two indexes: one on `messages.expires_at`, so the retention pass no longer reads every message to find the expired ones, and one on `endpoints.harness_session`, which each claim looks up. The indexes are additive, so an older broker of either engine still opens the database.

## 0.18.12

### Patch Changes

- 09c2669: A detached job told to set `SCP_UNDER=<agent>` now gets there when its name is already taken by a root of its own. An exact claim (`--as`) with `under` re-homes a root that only `--as` claims held, released, with no children on any machine and of the claim's harness or another variant of the same provider, to where a new endpoint of the claim would sit: under that agent, placed with its own rules kept or linked, audited `claim_rehome {target, parent}`. A link refused after the takeover refuses the whole claim. A row a session holds or held, one the claim's lineage places elsewhere and an agent the row may not link under keep the refusal. An exact claim refused because a live session holds the row now says so and names a way out: `me/<name> is held by a live session; a detached job can't act as it. Give the job its own name, e.g. SCP_UNDER=<name> swarm send --as <name>-wake ...`. The native broker's other exact refusals now read as the TypeScript broker's instead of `no available endpoint`. Both brokers behave alike.

## 0.18.11

### Patch Changes

- d7de0bd: A worker's result reaches the session that spawned it. A background session resumed under a new id could not name itself in its hooks, so they registered a default `claude-<dir>-<n>` endpoint before its shim took back its named one. That default row kept the session's harness process with its harness session id wiped: the session's shells bound it because it sat shallower than the named endpoint, workers were placed under it, and the next session to reach that default handle took the row with its children and read their mail. Hooks of a daemon-hosted session now claim `join_only`: they join what their session owns and make no endpoint of their own, so that row never exists, and a command run before the shim connects is refused. For rows an older broker left, the endpoint a session holds now comes first among those holding one harness process, a left row lets go of the process, and handle search no longer takes a row on an unproven claim while a harness process still runs its session, or, for a claim that reports a harness session the row never did, while the row keeps a child, a worker on another machine or unread mail. Both brokers behave alike.

## 0.18.10

### Patch Changes

- b1c14b5: `core.migrate()`, the hub's `init()` and the native broker's schema migration each run in one transaction, so a cold start commits once instead of about 110 times (126 for the hub), each with its own fsync under Node's default `synchronous=FULL`. With full fsync, the core migration's median went from 55 ms to 6 ms, the hub's from 79 ms to 7 ms, and the native broker's from 482 ms to 25 ms.

## 0.18.9

### Patch Changes

- 0f59570: `hibernate` takes `id` with `endpoint`: the endpoint id the caller expects the address to name, refused `not_found` with nothing changed when the address names another endpoint since. `swarm claude prune` and the claude-bg task pass it, so a worker renamed while they ran, whose old handle another endpoint took, never has that endpoint hibernated or cleared in its place.

## 0.18.8

### Patch Changes

- 93f45ee: A removed Claude Code background worker woken by a message keeps its endpoint. The waker sets the resumed session as `SCP_HARNESS_ORIGIN` in the session file it resumes with. A ticketed claim now lets go of the auto-named endpoint the session's hooks registered first, so no `claude-<dir>-<n>` endpoint is left beside the woken worker. When Claude Code brings the session back under a new id, the waker links the new short id to the worker's session file and records the new session id. The policy then stops the worker again, and its next wake resumes the new session.

## 0.18.7

### Patch Changes

- f2da524: A Claude Code background session resumed with `swarm claude --bg -- --resume <session id>` keeps its endpoint when Claude Code resumes it under a new session id. The launcher puts the resumed session in the scp mount as `SCP_HARNESS_ORIGIN`, so the shim's claim carries it as `harness_origin`. A connecting claim whose hooks already registered an auto-named endpoint now takes back the endpoint that its harness session or origin owns at the name it asks for, including one the claude-bg policy hibernated when it stopped the worker. Before, such a resume was refused with `grant used` on every retry. The session then lived only on its hooks' default `claude-<dir>-<n>` root, which the policy never hibernates, so nothing could wake it.

## 0.18.6

### Patch Changes

- 2038a9c: An endpoint's name, mail and title never pass to an unrelated session. A claim takes over a released endpoint of another harness session only at a handle it was given (never a derived default it walked to), with the grant that endpoint spent, or from the harness process that holds it; the CLI marks its default handles with the new claim field `derived`. A session whose shim takes back its own name after its hooks claimed a default one is no longer moved back onto that default. `swarm relink --check` lists each endpoint at a background session's name, or moved off it, that another session now holds, and changes nothing.

## 0.18.5

### Patch Changes

- f092412: A hook fired by one of Claude Code's pre-warmed background spares before any session claims it no longer registers an agent named after the daemon's cwd, so a background session no longer leaves a stray auto-named endpoint on the relay beside its own. `swarm whoami` shows the agent's depth and says when it counts only this machine's tree because the parent is on another machine; SPEC section 11 says `depth` is local.

## 0.18.4

### Patch Changes

- 4989901: The spec now states what proves an identity for `--as`: the endpoint's own harness instance nearest on the caller's walk, the grant it spent, its resume token, or a restart in place from its parent's shells. Descent never does, so a worker's shell naming its parent, a sibling or any other live agent is refused `unauthorized`, and a background hand-off or rehome never moves an endpoint to a session below it, nor to a fork whose claim asks to sit under its origin. The native broker now refuses a `send` that names `from` or another relay-set field, as the TypeScript broker already did.

## 0.18.3

### Patch Changes

- f05c1a3: A session started with `--under` an agent on another machine, including a background session a harness daemon hosts, now links even when the claim lands before the hub link is up or before the parent's machine mirrored it: a refused link stays pending on the endpoint and the broker tries it again each time it applies other machines' endpoints. A root may link under a worker of another tree when it may message that tree's root, the worker's inbound rules admit it and the policy does not refuse it. A refusal is no longer silent: the broker logs it, `whoami` (and `relay_whoami`, `swarm whoami`) shows `link_pending` with the reason, and a launcher whose broker is not linked to the hub yet warns. The hub bridge logs when it links and unlinks.

## 0.18.2

### Patch Changes

- 898fd9e: A Claude Code session sent to the background from its terminal keeps its name, children, grants, groups, title and unread mail. Its background process claims with the new `harness_handoff` flag, and the broker hands the origin's endpoint over even while the old terminal process still holds it, unless that process is still busy, then closes the old process's connections so it comes back under a fresh name. A fork started from another terminal stays a parallel fork with its own name. `swarm relink --dry-run` lists background sessions stranded by an older CLI next to their idle origin, and `swarm relink --live` applies them.

## 0.18.1

### Patch Changes

- 5c998c2: The broker stays responsive under heavy load: indexed audit lookups, a primary-key wake check instead of a per-pass endpoint scan, refused-claim retries that back off instead of flooding, a one-day retention for refusal noise, a larger SQLite cache, and no synchronous `ps` on the main loop.

## 0.18.0

### Minor Changes

- f65ee3e: Make the loop guards (hopMax, threadMax, ping-pong) configurable through limits and off by default, including the cross-account hop and thread caps. The hop is still computed and carried; hello and status report an off guard as null.

## 0.17.1

### Patch Changes

- 673d1be: A bridge's full mirror leaves out historic agents that are offline, not revivable and carry no wake, so a broker with thousands of old rows links under a hub's endpoint cap; it still sends the parents of the rows it keeps, and once more a left-out row it mirrored reachable on this link, so the hub marks it offline. A historic agent that comes back is mirrored at its next change, after any of its parents the link has not mirrored, so the hub places it. A hub's endpoint cap refusal names the cap and the count the claim or mirror would reach, and points at the `endpoints` key of `SCP_LIMITS`. The spec says how long retention keeps a child that sent a message (until the message expires) and a root (until handle reuse).
- 4f8d617: A background session that a harness daemon hosts, and resumes or revives in a process of its own, keeps its name, place and mail: a claim with no grant that lineage places nowhere takes back the released row of the same harness session, a holder whose process ended counts as released, and a session's own hook endpoint is never its lineage parent. `swarm claude --bg --resume` reuses the name, grant and parent request of the session's previous mount, also when the resume forks a new session id. `swarm relink` puts an auto-named root back on the endpoint its grant named and placed, and a takeover by a root moves it under that row's parent, bound by that row's caps as well as its own, and takes the grant that row spent. A shim whose session's hook endpoint is still connected is never placed under that endpoint.

## 0.17.0

### Minor Changes

- 5bec4a0: Agent names survive client restarts: a session resumed in process rehomes its fresh endpoint onto its named one, a forked Claude Code session claims the session it forks as `harness_origin` and takes that endpoint back, and a resume takes back a row whose harness process no longer runs inside a broker restart's grace window. New `relink` method and `swarm relink [--dry-run]` repair endpoints stranded earlier, for the human at a terminal.

## 0.16.0

### Minor Changes

- 075a127: A hibernated endpoint (any provider but `spawn`) wakes only for mail sent after its hibernation began; unread mail it already had stays queued and wakes nothing, and the wake request's unread count still counts it. Local agent facts gain `unread_at`. The Claude background idle stop no longer keeps a worker for unread mail, runs its waker after a stop or removal only for mail newer than the first read, and stops a finished worker after 120 s by default (`stop_after_s`).

### Patch Changes

- a2c4406: Durable codex exec and grok spawns: a codex exec worker is held and revived by the thread id its output names when its hooks report none, with its prompt in argv or on stdin; a grok -p worker's durable ref leaves out the allow rules launch adds again, so it fits. A handback says the worker stays resumable after its idle time only when its hold is durable, and a send to a held or hibernated worker reports that it wakes it.

## 0.15.0

### Minor Changes

- 6adf46a: A detached `swarm spawn` of a resumable harness holds its worker for `lifecycle.idle_after_s` (default 10 minutes) and then hibernates it, revivable, when it has a parent (`--no-durable` opts out); `agents` counts the not-done `subagents` of the root's current session.

## 0.14.0

### Minor Changes

- 1538046: Make send, peek, request and contact rates configurable and off by default. Report disabled caps as null and accept broker configuration and SCP_LIMITS overrides.
- b43ec2c: An idle Claude Code background worker `swarm claude --bg` started stops after `lifecycle.idle_after_s` (default 10 minutes) and stays wakeable; `SCP_HISTORIC_AFTER_S` or `historic_after_s` sets when an agent turns historic, and `agents` reports live `subagents`.

## 0.13.1

### Patch Changes

- 968c1d2: The local broker no longer caps a day's messages unless `SCP_DAILY_CAP` sets one. A hub keeps its 2000 a day.

## 0.13.0

### Minor Changes

- 770d3ec: Record runner workers, show runner attach and cached status in list and peek, and stop remote workers through swarm end.

## 0.12.0

### Minor Changes

- 936f194: A hibernation whose ref is a revive record (harness, session, cwd, argv, via) makes the endpoint revivable: its view shows `revivable: true`, each waker run gets a one-time wake ticket, and the resumed session's claim with that ticket takes the same endpoint back with its mail, place, title and groups. A revivable endpoint is never renamed out of its handle or deleted while it sleeps. Durable spawns are revivable as they are, and the `claude-bg` waker now hibernates stopped and removed Claude Code background workers with a revive record, writes the ticket into the session's MCP config before `claude respawn` or `claude --bg --resume`, declines sessions `swarm claude --bg` did not start and declines `gone` when the transcript is gone. `swarm mcp` claims with `$SCP_WAKE_TICKET` and falls back to a plain claim when the ticket is spent.
- 88edeea: The broker stops a Claude Code background worker that `swarm claude --bg` started once it is done and idle for 600 s, and removes it once historic, never touching roots, orchestrators, attached sessions or ones with unread mail, and never forcing `claude rm`. The endpoint stays hibernated by the new `claude-bg` waker (`swarm claude-wake`), which respawns a stopped worker or resumes a removed one in its directory when a message arrives. `swarm claude ls` lists background sessions with their role and `swarm claude prune` applies the policy at once. The broker gains in-process tasks and the human-only `agents` method; the core gains `localAgents` and `brokerHibernate`.

## 0.11.0

### Minor Changes

- 7692493: Default reach: an agent with no list now sees and messages its own tree, every root of its account on any machine, contacts' endpoints and the human, and no longer another tree's children; an agent's own rules, its groups and caps other agents set only narrow within it, and only the human, the policy or a `via` widening reaches further; `open` names this default. A root no longer sees another tree's worker that may message it, though it still reads and answers its messages. Another machine's row counts as a root only when its machine mirrored it at depth 0, so a hub or broker never takes an unplaced row for a root. SPEC sections 10.1, 10.3, 10.7 and 11.2 describe it.
- 7692493: Historic agents: an agent with no activity (a call, a hook, a read or a message to it) for `LIMITS.historicAfterS` (3600 s, `Infinity` disables it) is historic. `list`, `peers` and `snapshot` leave it out unless `all` or `historic` is set, views carry `active_at` and `historic: true`, and mail, wake and reach are unchanged. Endpoints gain a `mail_at` column. The hub derives the flag from mirrored `active_at` and the traffic it sees, filters its `list`, and serves `/v1/dashboard/overview` and `/v1/dashboard/graph` without historic agents unless `historic=1`. `relay_list` and `relay_peers` take `historic`, and `swarm list` and `swarm peers` show them with `--all` and count what they hide. SPEC section 11.4 describes it.

## 0.10.1

### Patch Changes

- 14ea99a: The broker's hot paths no longer scale with every endpoint it ever saw. A hello reads only the claimed row instead of every endpoint's view, `list` and `snapshot` read only rows they could show, and calls that visit every row derive each row's scope once per request. Ended subagent and lineage child rows offline for a day with no unread mail are retired by the sweep (`endpointRetireS`, `Infinity` keeps them). A hook's process table read gives up after 1.5 s.

## 0.10.0

### Minor Changes

- 6881d37: The MCP tool definitions and their result rendering live in `@scp-dev/core` (`TOOLS`, `MCP_PROTOCOLS` and the helpers), with `REMOTE_TOOLS`, the surface the remote MCP endpoint serves; the stdio MCP server uses them from there.

## 0.9.0

### Minor Changes

- 6e8e028: Wake Codex desktop, IDE and finished `codex exec` threads with the new `codex-queue` broker wake: the broker queues messages into the thread with `codex queue` and opens it in the desktop app when nobody else holds it. Codex threads an app server shares are their own endpoints, and `swarm codex --resume` refuses a thread another surface holds with a `codex fork` hint.

## 0.8.0

### Minor Changes

- bce21aa: Machine waker: a `wake` option on `RelayHub` (`HUB_WAKE` defaults). `crossAccount` (off by default) lets a contact's message from another account wake a hibernated endpoint once every cross-account check passed, within per-hour caps per sender account and per target endpoint. An accepted wake shows the row `waking: true` in views, the graph and presence events until its claim mirrors in, or falls back to hibernated after `wakingTimeoutS`. The debounce, backoff and a decline's hold time are configurable, `clearWakeHold(machine?)` clears a hold, and the hold, debounce and backoff now live in the hub's storage, so a restarted hub keeps them. `EndpointView` gains the optional `waking` field.

## 0.7.1

### Patch Changes

- a4ebb80: A spawn grant now places the endpoint its session's hooks registered first, so `env $(swarm spawn-env --name W) swarm claude --bg --name W` lands W under the spawner instead of leaving it a root. Only an unplaced, unnamed local root of the same session moves; a placed or named endpoint still only gains the grant's caps and groups.
- b866b51: A stop no longer holds a session that a message wakes anyway (a wake with a live waker, as under `swarm claude`): it shows the worker messages already unread and lets the turn end, and the waker brings the later ones. A held stop now counts a worker only while it or its `swarm spawn` process still runs, comparing the process start time as well as the pid, so a spawn that died before its worker joined, or a worker whose harness and spawn are both gone, no longer keeps it waiting. `swarm setup` gives the Claude Code and Codex stop hooks the status line "waiting for worker messages (swarm)".

## 0.7.0

### Minor Changes

- adff5e5: A message to a stopped in-process subagent wakes its root: the root's waker is pushed the message tagged `for` the subagent (framed to continue it by its id), the subagent shows the root's wake and stays idle while that waker lives, and the message stays unread for the subagent without being shown twice. An agent now adopts a local root it may message directly (from its session or its shell), a child under another parent is still asked to consent, and `swarm join --under` in a codex sandbox that blocks the relay socket names `relay_join {under}` and the codex setting instead of a bare socket error; the relay dashboard words hook and spawn wakes.
- adff5e5: Wakeable spawns: a codex exec, agy -p, grok -p or muse exec worker stays held after its run (wake `spawn-resume`), and each message resumes the same harness session and hands the run back as a reply, until `--idle`, `swarm end <worker>` (`spawn_end`) or a signal. `--durable` hibernates the worker instead, also after a crash or broker restart, and the broker's built-in `spawn` waker resumes it on the next message as the same endpoint (a one-time wake ticket), keeping its labels, groups, peek and caps.

## 0.6.0

### Minor Changes

- 03447b6: T3 Code harness. Codex and Claude Code sessions that T3 Code runs claim harness `t3code` (from T3 Code's codex originator, or a T3 Code server as the harness's parent) while their hooks keep the provider's output format, and `swarm setup` reports T3 Code, which needs no setup of its own. `swarm t3code [--name N] --thread <id> [--base-dir DIR]` holds an endpoint for one T3 Code thread and wakes it: each batch of relay messages goes to the thread over T3 Code's WebSocket API, starting a turn when it is idle or steering the active run, retried every 2 s. It advertises the new wake value `t3code`, finds the server and a token by itself, and refuses to start without a server, a token or the thread. The relay overview draws the T3 Code mark.

## 0.5.0

### Minor Changes

- 7600fb6: Wake hooks for hibernated sessions and remote spawn runners. A provider marks a session hibernated with `swarm hibernate --wake <provider> --ref <ref>`: it shows as `hibernated` (wakeable, never offline), and a delivery to it runs the provider's configured waker, which brings the session back to reclaim its endpoint and drain its queue. A machine whose bridge is down can register a signed wake webhook with `swarm machine wake-url`. `swarm spawn --via <runner>` hands the spawn to a configured runner that starts the session on another machine, where it shows under its parent through a cross-machine link and hands back to it.

## 0.4.0

### Minor Changes

- 4fbdc8f: `swarm agy` and `swarm grok` run the harness headless and wake it: the launcher holds the endpoint, and each batch of new messages becomes a turn that resumes the same conversation (`agy --conversation <id> -p`, `grok --resume <id> -p`). grok's session id is preassigned with `-s`; agy's scp hooks report the conversation it opened. The endpoint advertises the new wake values `agy-resume` and `grok-resume`. Interactive flags are refused.
- 53c05c3: `swarm muse [--name N] [--resume S] [--approval-mode never|on-request|untrusted] [-- muse serve args...]` runs a headless Muse session through `muse serve` that relay messages wake: each message starts a turn on the idle session or steers the running one, and the agent's replies print to standard output. It advertises the new wake value `muse-serve`, honours `swarm spawn-env` grants through a launch file the session's shim and hooks read, and fails loudly when the session's scp mount never joins. A prompt made of relay messages no longer becomes the session's inferred title.

## 0.3.1

### Patch Changes

- b8d27cf: A resumed Claude Code session takes back its offline endpoint by its harness session id, and `swarm name <handle> --take-over` merges a stranded session onto its old endpoint.

## 0.3.0

### Minor Changes

- 22e3409: Messages wake idle Claude Code sessions that run without channels, such as `claude --bg`: the scp MCP server queues each delivery as the next turn on the session's own inbox socket and advertises wake `claude-inbox`.
- e17aac8: Linking fixes. `swarm codex` honours a spawn-env grant (`env $(swarm spawn-env ...) swarm codex`): its MCP shim and channel spend the grant, so the session binds under the grant's parent with its title instead of coming up as a root. `swarm join` and other self-authenticating commands work from codex's sandboxed shell: the codex sandbox markers are recognised, and when the sandbox hides the harness process the CLI falls back to the binding the session's MCP shim records. An agent can now ask to adopt a root session: `swarm adopt <child>` from the agent's shell sends the child a link request, which the child accepts with `swarm link accept <id>`, the `relay_link_accept` tool or its own `swarm join --under`. The human at a terminal can adopt under a live parent with `--parent` even when the terminal inherited that parent's `$SCP_NAME`.

## 0.2.0

### Minor Changes

- b571297: A session can be linked under a parent on another machine of the same account: `swarm join --under me/<machine>/<handle>` from the session, or `swarm adopt <child> --parent me/<machine>/<handle>` by the human at its terminal. The child stays a root of its own machine and records the parent as a remote address that its bridge mirrors, so every machine and the hub show it as the parent's child, and the dashboard graph and Sessions tree draw it under the parent with its machine tag. The parent and the child reach each other both ways through the hub, a link that would close a cycle is refused, and `swarm unlink` clears it.

### Patch Changes

- d1570ab: An ended session no longer advertises its wake: a hook's session_end, an exited harness process, a closed waker past its grace and a takeover clear it, while a live waker still keeps it, and the OpenCode waiter of a session that left sets none. A leftover mesh.json loads the mesh only when it is enabled, and a CLI without the mesh module warns and runs without it.

## 0.1.6

### Patch Changes

- 100a961: Ambient pi swarms come up and stay clean. A broker whose state directory was wiped or whose socket another broker took over stops, so its shims reconnect to the live one. A pi session starts its shim only once the previous one exited and reports a shim that could not claim the endpoint, and a shim exits once its harness is gone. A named relaunch, or a session its harness restarted in process, takes back its own endpoint instead of minting a `-2`. A broker linked again under a new machine name relabels its endpoints, and bridges drop the rows of released machines and of their own former name. `swarm --version` reads the installed package.json, and a closed stdout pipe ends a command quietly.
- 100a961: A wakeable endpoint whose waker lives shows `idle`, never `offline`: the connection that set its wake (the MCP shim, the pi extension, the OpenCode plugin's waiter, the Codex launcher) counts as its waker until it closes or sets `none`, a hook waker for `LIMITS.restartGraceS` more while its harness starts the next one. `list` keeps such endpoints without `--all`, and the broker reports the waker's leaving like other presence changes. The hub and other machines show a live mirrored row with the presence its machine sent, not one its `last_seen` decays to.

## 0.1.5

### Patch Changes

- 0a511fc: A claim that names no harness takes it from the harness process it runs under: `--as` commands, the MCP shim, hooks and `swarm join` infer it from the shell's process walk (claude, codex, opencode, pi, muse, agy, grok, gemini) or the harness's environment before falling back to `cli`, `hook` or `mcp`. Those generic harnesses never replace a known one, and a row created with one heals to the harness of its next claim. Claude Code hook text now fits Claude Code's caps (8000 characters and 200 lines of context, 2000 and 20 of a stop reason): bodies that would be cut end in `[truncated, N more chars: swarm show <id>]`, and the new `swarm show <id>` prints a delivered message whole. A hook shows up to 7168 bytes of wrapped messages at once (was 4096). `swarm up` ends with the wake-enabled launch of each installed harness.

## 0.1.4

### Patch Changes

- 44d3bf6: Endpoints advertise how they wake when idle: `wake` is `channels`, `pi`, `opencode-plugin`, `codex-app-server` or null, set by whatever connects (the channels MCP shim, the pi extension, the OpenCode plugin waiter, the Codex launcher) and carried in `EndpointView`, the bridge mirror and the hub. `swarm list` gets a WAKE column, an idle agent no message wakes shows `idle (next turn)`, and send results say `delivered; waking it` or `delivered; it sees this at its next turn` for an idle recipient. Claude Code subagent handles are now `<parent>-<short type>-<id4>` from the parent's current handle, and a subagent's title comes from the description its parent launched it with.

## 0.1.3

### Patch Changes

- 4422a53: A session started by hand can sit under an orchestrator: `swarm join --under <parent>` (MCP `relay_join` with `under`) links the session itself under an agent it may message, taking on a spawned worker's place and scope; `swarm adopt <child> [--parent <p>]` links any local root agent and its subtree, for the human at a terminal (an agent without one is refused); `swarm unlink [<child>]` puts it back at the root, for the human unless the policy sets `defaults.unlink: "self"`. Cycles are refused, both are audited as `adopt` and `unlink`, a linked session's later claims take it back where it sits, and the bridge resyncs so the hub, the other machines, `swarm list --tree`, the dashboard tree and the graph show the new parent.

## 0.1.2

### Patch Changes

- ebd50b6: Sessions join the relay on demand: `swarm join [<handle>]` (MCP `relay_join`) puts the session that runs the shell on the relay, hooked or not, and names it once; `swarm name <handle>` renames a root session in place, keeping its id, mail, threads and relations, refusing a handle another endpoint holds (a spawned worker only with the policy's `defaults.rename: "self"`), and the hub renames its mirror in place; `swarm leave` (MCP `relay_leave`) takes it offline with its mail kept. `swarm setup --join manual` keeps hooked sessions off the relay until they join; `auto` stays the default. A send to an agent no live session holds says `queued: no live session holds <addr>`, and `--live` (MCP `live: true`) refuses it with `not_live` instead of queueing; `swarm list` shows live endpoints by default and offline ones with `--all`. `swarm claude` without `--name` asks the session to pick its own name with `swarm name`.
- 98a26dd: An endpoint whose harness process exited without a session end goes offline at the broker's next list, claim or presence check instead of after the hook idle window, so other machines stop seeing it live and its handle can be claimed again. A swarm command whose stdout is a socket, as Node hands a child, no longer ends it on exit, so the shell that ran it keeps writing instead of dying of SIGPIPE. The hosted relay revalidates a credential by its table rather than its id prefix. A member's current credential releases an offline machine that an older token of theirs bound. A `machine` label that names the hostname names the configured machine instead.
- 451b2db: Idle OpenCode sessions wake on new messages. The OpenCode plugin keeps one `swarm hook opencode --wake 50` waiting while no session of the process runs a turn, and submits what it prints as a new prompt; a starting turn stops the waiter, and printed messages are confirmed so turn-boundary injection never shows them again. `SCP_WAKE=0` turns it off. `inject` takes `wait_s` to wait for a delivery to offer.
- 03eafb4: Hooks infer a title for an untitled session from the harness's own name for it or its first prompt, and never over an explicit one, and remind it every `SCP_TLDR_EVERY` prompts (default 10) to refresh its now line. Another org member's machines render as `<org>/<machine>/<handle>`, your own as `me/<machine>/<handle>`; both forms and `local/<handle>` are accepted as input.

## 0.1.1

### Patch Changes

- f83cab6: First release through the CI release workflow, with provenance.

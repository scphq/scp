# @scp-dev/broker

## 0.19.8

### Patch Changes

- 99cb5f4: On Windows, hook events now keep the session's transcript and working directory for drive-letter paths, installed hooks are recognised even if Node's program name differs in case, and a whole drive cannot be used as an attachment folder. Nothing changes on macOS or Linux.
- Updated dependencies [99cb5f4]
  - @scp-dev/core@0.27.1
  - @scp-dev/hub@0.20.8

## 0.19.7

### Patch Changes

- Updated dependencies [13c4ce8]
  - @scp-dev/core@0.27.0
  - @scp-dev/hub@0.20.7

## 0.19.6

### Patch Changes

- aac4513: Right after a broker starts, while its hub is refusing links for an update, a message addressed with the full `<account>/<machine>/<agent>` form is now refused with `unavailable` instead of queued. Send it again when the link is up.

  After each start a broker learns the name of its own account from the hub, so until it had linked it took such an address for another account's, also when the account was your own. Until now it queued the message and delivered it once the link was up, without the judge you configured and without this machine's policy rules. In `shadow` mode nothing was recorded. This applied to both brokers, to sends, replies and asks, by agents and by you. A recipient's own `in` rule still applied: the hub refused the message when the link was up, and the sender was told.

  - **You are affected** if your broker is linked to a hub and was started while that hub was refusing links for an update.
  - **What it costs:** in that time a message to a contact's agent, which was queued before, is refused as well.
  - **What stays:** shorter addresses such as `laptop/worker` work as before in that time. Once the broker has linked, every address is queued during an update as before.
  - A held message with a full address that you release in that time stays held. Release it again when the link is up. Until now, if the address was an agent's on the same machine, the message was marked as released and never delivered.

- Updated dependencies [c1d97bd]
- Updated dependencies [aac4513]
  - @scp-dev/core@0.26.6
  - @scp-dev/hub@0.20.6

## 0.19.5

### Patch Changes

- 3d84683: Placement errors for exact claims can now name the agent the shell runs under or say that it runs under no agent.
- Updated dependencies [3d84683]
  - @scp-dev/core@0.26.5
  - @scp-dev/hub@0.20.5

## 0.19.4

### Patch Changes

- Updated dependencies [c781a6e]
  - @scp-dev/core@0.26.4
  - @scp-dev/hub@0.20.4

## 0.19.3

### Patch Changes

- 4903412: The native broker now finds the human endpoint by its handle when it picks the view of a human without a terminal or an observer, and renders local addresses by the same handle rule as the TypeScript broker, so a retired human endpoint left by an earlier hub link renders as `local/_gone_<id>` instead of `local/`.
- fed3b2e: keep contact sender IDs stable across bridge reconnects and clean up retired human and system proxies under the same retention rules as retired agents.
- Updated dependencies [4903412]
- Updated dependencies [fed3b2e]
  - @scp-dev/core@0.26.3
  - @scp-dev/hub@0.20.3

## 0.19.2

### Patch Changes

- 4cb5759: Use `swarm find <words...>` or the `query` parameter of local `relay_list` to find agents by handle, address, title, current step, directory or harness. When a direct send or ask returns `not_found`, the broker can suggest up to three reachable agents. Session guidance now asks agents to put their objective in the title and their current step in the now line.
- cbceb3d: `swarm status` shows how many hooks were answered late or abandoned since broker start. Bridge logs include UTC timestamps, and the native broker reports who held the core for two seconds or more and for how long.
- f01ba8a: `status` and `relay_list` now flag a local agent whose mail nothing will push: `no_push` when no waker, wake or connection will show new mail before its next prompt, `possible_split` when its hook and its MCP server look like two halves of one session, and `unattended` when unread mail waits on a session no hook has owned for over an hour. Each note names the manual remedy. The native broker now counts a stopped hook as wakeable only when the stopping endpoint has a live waker of its own, as the TypeScript broker does.
- Updated dependencies [4cb5759]
- Updated dependencies [f01ba8a]
  - @scp-dev/core@0.26.2
  - @scp-dev/hub@0.20.2

## 0.19.1

### Patch Changes

- 1db5425: `swarm status`, `swarm list` and `relay_list` show which local agents have called a relay tool without reporting a swarm hook. The note clears as soon as a hook reports.
- 0e5c0b4: Stored holds stay reviewable and expire with judging off. Retrying the same message with its client ID returns the hold even after a policy change. The hub and TypeScript broker commit each release with its local delivery and still return success if the release audit or sender notice fails. A held turn now appears in chat in the same commit as its delivery, fixing a case where a console release failed after delivery and the turn never appeared. Hub hosts without transactions refuse releases. The hub returns success for stored sends and publishes even if a push or wake fails. A failed contact lookup or check counts only that contact's subscribers as refused. The broker allows another release only after a definite forwarding failure. If delivery remains unconfirmed after a lost reply or internal hub error, the hold stays locked until expiry. The hosted dashboard shows open holds newest first and lists unconfirmed deliveries with their expiry and no review actions.
- 2deab2b: When a hub asks a bridge to try again later (1013), the broker waits at least 30 seconds before reconnecting and honors longer retry hints from that connection. Cloud status shows when it will try again. An explicit relink still connects immediately.
- 8db76a9: The hub and TypeScript broker return the delivered message ID and any redaction details even if the judge cannot save its audit entry or retry record.
- f484b46: The broker saves ask registrations before contacting an external Objectives provider so replies still link to their asks after a restart.
- c310822: The broker refuses and withdraws a local side chat turn when its launcher is on another machine.
- 845bf58: The broker stops retrying a held report when it registers the released ask with an external Objectives provider.
- 426810e: On both the broker and hub, a held Objectives ask keeps its held result if bookkeeping fails after the hold. Retrying with the same `client_id` returns that result without placing a second hold.
- 72fa1a5: When you send a message to a running local agent, the result says `stored for its next prompt` only if no waker, wake, waiting call, held stop or running turn can show it sooner. The optional `reach: "prompt"` field appears alongside an unchanged `state`, so older clients keep their usual wording. Receipts now show how long an unseen message has been waiting, for example `not shown yet (sent 75s ago)`.
- Updated dependencies [1db5425]
- Updated dependencies [853c9b1]
- Updated dependencies [0e5c0b4]
- Updated dependencies [8db76a9]
- Updated dependencies [f484b46]
- Updated dependencies [426810e]
- Updated dependencies [62aa932]
- Updated dependencies [52f8ffe]
- Updated dependencies [72fa1a5]
- Updated dependencies [6e632de]
  - @scp-dev/core@0.26.1
  - @scp-dev/hub@0.20.1

## 0.19.0

### Minor Changes

- 572a67f: A hub could start a side chat without usable history or show the wrong launch mode. With `chat_sources`, the agent's broker now reports which modes it can launch and checks the source again before starting. Session IDs and transcript paths stay on the machine.
- 535bc05: Independent review before Done (SPEC 21.13). The TypeScript broker advertises `objectives.reviews` for its built-in local home. A space can require one independent approval before an editor closes an issue, project or initiative. `obj_review_request` names the reviewer, `obj_review_decide` approves or sends the work back and `obj_reviews` lists the rounds. A new PR head invalidates approval, while a priority edit or a refresh of PR checks leaves it in place. Review is off by default. A local human and their agents share one identity for independence, so they cannot approve one another's work.

  When the TypeScript broker heals a split session, pending reviews, unused approvals and reviewer defaults follow the surviving endpoint, and wakes for its earlier items reach it.

  Upgrade every writer before enabling required review. This permanently requires review support for client writes to the store, even after review is turned off. Triggers in the local SQLite file apply to every engine that opens it, including the Turso-backed native broker. Hub and PostgreSQL stores get no triggers in this release.

  In a required space, older brokers cannot create completed items, move canceled or archived items to Done or write settings without a `review` object. Other moves to Done require an unused approval for the item or one marked used for the resulting version. A refusal rolls back the entire write or batch and returns a generic error. The triggers do not check material, contributors or the child epoch, so a stale approval can close changed work. Request fresh review after a downgrade.

- e187f9c: Kimi Code is now a supported harness. Run `kimi` once before `swarm setup`, which configures Kimi Code only when its home directory (`$KIMI_CODE_HOME` or `~/.kimi-code`) exists. The Python kimi-cli is not supported.

  In that directory, setup mounts the MCP shim in `mcp.json` and adds `[[hooks]]` tables to `config.toml`. Both `hooks install` and `mcp install` accept `--harness kimi`. New messages reach Kimi with each prompt. Only interactive Kimi sessions continue a held stop, once per turn. In print mode (`kimi -p`), Kimi drops a denied stop. Messages stay unread until the next prompt. Kimi stops never wait for running workers. The hook cannot tell the modes apart and a wait would hang `kimi -p`.

  Upgrade the hooks and broker together. An older broker can repeat a message after a held stop or leave a worker result in the inbox without showing it on the next prompt.

- 19255ac: A TypeScript broker can now use its org hub's independent review once the link has synced. If a bare short id could name an item in either home, qualify the item or pass `home` to `obj_review_request`, `obj_review_decide` or `obj_reviews`.

  If a call returns `unavailable`, check the round's history before repeating the call with the same `client_id`.

### Patch Changes

- 1379c2d: Peers see the latest session state after a reconnect, and the native broker keeps queued local delivery events across a relink. Both brokers honor longer and unlimited history windows for offline sessions. If extended history exceeds the hub's endpoint limit, the broker retries with one day of history and keeps that window across reconnects until the limit increases. Retired sessions stop advertising broker wakes to peers even if they aged out while disconnected. Their local wake settings stay unchanged.
- c3f48b3: The CLI and MCP tools now reconnect once when a stopping broker refuses a request before running it. If the reply is lost, they retry reads, idempotent writes and writes with a deduplication key. This keeps inbox messages visible after a lost acknowledgement and prevents duplicate sends, asks and replies across a reconnect. For other writes they report that the outcome is unknown, so a dropped reply cannot cause a second change. A new spawn also retries installing its resume hold for up to ten seconds across a broker restart.

  The broker client reports a local close immediately so the MCP server can reconnect before the next request. If reconnecting changes the endpoint, the MCP server retries only reads.

  If shutdown interrupts an `ask`, the tools now say the message may have been sent. When `swarm ack` retries after losing a reply, it reports an unknown count (`null` in JSON) because the retry cannot recover the original count.

- 2c10dea: Tests can now shorten the `chat_sync` launch grace period on both brokers. The default remains 60 seconds.
- f3cdbc3: The broker now queues each external Objectives ask's registration with its local request, so immediate replies count as answers even after review or a broker restart.
- 86d94ad: The local broker now records Objectives asks with their requests so immediate replies count as answers, including after review. If recording fails, the request stays unsent and can be retried.
- 3c09b3c: A delayed assignment or closure event from an external provider could make an agent's current objective disappear. Both brokers now check the assignment and open state with the provider. They clear the objective if the provider refuses the read or reports no assignee. During a temporary outage or rate limit, the objective stays visible and repeated events share one pending retry.
- 5ec6160: Session repair now waits while a local Objectives ask targeting either endpoint is under review or on hold. After delivery, the original tool endpoint can still answer the ask even if the item has closed.
- 8d91238: An Objectives chat turn or ask now saves its identifying details with the message, including when a judge releases it. A storage failure can no longer leave an untagged turn that the chat launcher skips. A hold missing its Objectives record can still be refused or expire.

  The broker and hub retry failed live Objectives notifications without repeating completed ones. They log and drop an entry only after 20 failures at least one second apart. The hub retries each recipient independently, so a failed route cannot hold up other recipients. New requests do not delay a pending hub retry. The native broker skips pending retries during shutdown.

  The hosted relay retries failed live deliveries, dashboard events and chat messages, and chat starts and stops, at most once per second, logging and dropping each notification after 20 failures. It retried only dashboard updates, and only twice.

- a49368d: Keep a Claude Code session on the same endpoint across time zone changes and restore its inbox wake when the broker can verify an earlier split.
- Updated dependencies [1379c2d]
- Updated dependencies [c3f48b3]
- Updated dependencies [572a67f]
- Updated dependencies [29431f3]
- Updated dependencies [535bc05]
- Updated dependencies [e187f9c]
- Updated dependencies [375ce6b]
- Updated dependencies [937a06e]
- Updated dependencies [f3cdbc3]
- Updated dependencies [86d94ad]
- Updated dependencies [6f3d9ab]
- Updated dependencies [5ec6160]
- Updated dependencies [8d91238]
- Updated dependencies [c901397]
- Updated dependencies [a49368d]
  - @scp-dev/hub@0.20.0
  - @scp-dev/core@0.26.0

## 0.18.0

### Minor Changes

- 6e223bd: A side chat could keep working when its machine missed an end notification. With a hub that supports `chat_sync`, the broker now checks for missed stops when it reconnects. The launcher waits for confirmation before each turn and reply, and stops a running turn after a minute without confirmation.
- b43bc68: Spawn grants for an org objective now assign the worker on the hub and show the confirmed objective on the worker. A broker and hub that both support the mapping can retry it for up to a day without creating duplicate children. Claims still succeed when the hub is offline or the assignment is denied.

### Patch Changes

- 755ed47: Clients could lose the end of a large reply when they finished sending requests, a newer session took over, or a request exceeded the line limit. When a client closes its sending side, the TypeScript broker allows up to two seconds to finish complete requests it already read, including a `stop_wait` with `wait_s: 0`, then up to two more seconds to send queued replies and final notices.

  Long polls now stop when the client finishes sending or the broker starts closing the connection. An interrupted `stop_wait` counts waiting messages without showing or holding them. Once the broker starts closing a connection, it skips requests still waiting to run so they cannot hold messages the next reader needs.

  On filesystems that support hard links, closing the old listener leaves a replacement broker's socket in place. The broker binds directly on filesystems without hard links. Startup cleanup now removes only sockets matching the broker's temporary `.scp-` naming pattern. Shutdown cleanup continues even if the logger fails or stalls.

- 6c9d032: With an upgraded HTTP objectives provider, separate grants spent by the same worker now map independently. Retries survive a broker restart, and a delayed reply or update can no longer replace a newer ask or chat turn that reused the same key. Grants issued before the upgrade still map, and changing providers no longer blocks reuse of a completed send's key. If the provider changes or is downgraded while a failed turn awaits cleanup, the broker releases the key at its original deadline and records the expiry in the audit log.
- ff1ea2b: Bun loaded TypeScript sources from npm, so `@scp-dev/broker` failed under Bun starting in 0.8.0 with `Cannot find module '../../spec/schema/broker/hook-env.json'`. This also broke `swarm` under Bun starting with `@scp-dev/cli` 0.13.0. The published packages now load their built files from `dist` on every runtime and no longer ship `src`.
- a2eb55a: Claude Code sessions keep their address and inbox wake across broker restarts. After repair, messages sent to the former address also reach the session.
- ed2ddbd: Seeded side chats missed the working agent's recent peek turns. When local peek access allows it, the launcher now includes up to ten redacted turns through the decision time, within an 8 KiB limit. For chats started by a hub or external provider, the machine operator must also set `SCP_OBJ_CHAT_REMOTE_PEEK=1` on the broker.
- Updated dependencies [f1b6e8a]
- Updated dependencies [322584d]
- Updated dependencies [54ad608]
- Updated dependencies [b43bc68]
- Updated dependencies [6c9d032]
- Updated dependencies [ff1ea2b]
- Updated dependencies [a2eb55a]
- Updated dependencies [ed2ddbd]
  - @scp-dev/hub@0.19.0
  - @scp-dev/core@0.25.0

## 0.17.1

### Patch Changes

- ef5189b: A broker that stops no longer cuts short a reply still queued for a connection. The TypeScript broker ended each socket and exited before the bytes left the process, so a large reply arrived truncated at a `swarm daemon restart` or an upgrade; it now gives each connection up to 2 s to take what is queued before it exits, and gives up its socket and lock even when a step of the stop fails. The self-hosted Rust relay sends a socket the frames queued for it before the rollout notice on SIGTERM, instead of dropping them. SPEC 5.1 now allows a stopping broker to close a connection instead of answering with the stopping refusal, as the TypeScript broker does, and has a client treat both as a lost connection. The MCP servers and the CLI, in both engines, now do: the channel poll waits 1 s instead of backing off as after a refused claim, the wake ticket is kept, and a refused call or hello is made once more on a new connection.
- bd77723: A stopping self-hosted Rust relay sends a socket nothing but the rollout notice and the close frame once a send to it timed out. A send that began just before the shutdown could time out inside the flush window, and the relay then sent a later frame after ones it had dropped: a bridge that read again acknowledged past deliveries it never got, and they were not replayed. The TypeScript MCP server's stop now closes a connection a stopping broker had refused a call over at once, instead of leaving it to its 5 s timer, so a process that hosts the server does not wait for it. The TypeScript broker's stop treats a link whose stop throws like one whose stop rejects: it is logged, and pending requests and queued output still get their time.
- Updated dependencies [ef5189b]
- Updated dependencies [7a52a74]
  - @scp-dev/core@0.24.0
  - @scp-dev/hub@0.18.1

## 0.17.0

### Minor Changes

- 93a7844: Objectives decisions and wakes (SPEC 21.10). `obj_context` returns in one call what a decision needs: the agent's open question, its last hand-back, linked PRs with checks and review, recent activity, related items and whether its lane can be woken. `obj_ask` asks the item's agent and stores the reply as the answer. `obj_wake` wakes the lane that worked on the item through the existing wakers, or asks the nearest live orchestrator for a fresh lane; a send back, a comment to the agent or a PR signal wakes it too, within rate limits. Items keep their `last_agent` after a hand-back. Side chats fork the agent's session at the decision for its human, on the agent's machine, with retention per space. A broker lists its own spaces by default and the org's with `home: "org"`.
- 93a7844: Objectives, a work tracker for humans and agents. SPEC 1.2 adds section 21: spaces of initiatives, projects and issues with short ids like `SCP-142` and path addresses `local/<space>/...`, a human `owner` and a working `agent` on every item, workflow states, labels, cycles, milestones, relations, links, comments, status updates, saved views and templates. Roles keep spaces private by default, an agent edits what its spawn tree works on, and nothing is hard-deleted. `obj_items` filters with a JSON tree or a text grammar, searches titles and bodies, pages by keyset cursor, and serves the `my`, `my_agents` and `decisions` views. Rollups count descendant issues by estimate, cycles roll unfinished issues over, and every change is an event: its audience gets notifications, and agents get loud events as status messages `via` the item topic `local/#obj.<space>.<n>`, which `subscribe` accepts. A spawn grant's `objective` maps the worker onto an item. The broker lists `objectives` in `hello` and serves the `obj_*` methods.

### Patch Changes

- 6ffd9c7: A bridge's full mirror and deltas leave out a historic agent that a message can still wake (hibernated, revivable or with a wake) once a day has passed since its last activity, as they already left out historic offline agents with no wake. A broker that keeps thousands of stopped sessions revivable no longer pushes every one of them to the hub on each relink, or at each change to an old one. An agent that comes back is mirrored at its next change, as before. Both brokers behave alike.
- 6911baf: The fleet maps itself onto objectives. `swarm spawn` and `swarm claude --bg` ask the broker to map the new worker to an item under the spawner's own (`--obj`, `--obj-kind`, `--no-obj`, and `SCP_OBJECTIVES_FLEET=0` to turn it off), and a spawn's hand-back writes a hand-back comment, the GitHub links it names, In Review or Blocked, and gives the item back to the spawn parent. `swarm obj import-ledger` reads a feature ledger and a lane roster into initiatives, projects and issues (a dry run unless `--apply`; a second run changes nothing, and a person's edit is reported, never overwritten). `swarm obj wake` and `relay_objectives` `wake` wake the lane that worked on an item. `swarm obj pr-sync` reads a space's linked pull requests with your own `gh`, once the space sets `--pr-source gh`. A `swarm claude --bg` lane woken about an item resumes with the item's context, its open question and its last hand-back. `swarm obj-chat`, the launcher a broker starts for a side chat, reports with its launch token, answers with `obj_chat_reply`, and exits by itself when the chat ends, its endpoint is retired, or its broker stays away for a minute; it resumes its endpoint on a restarted broker, also after the refusals a stopping broker gives.
- afcdb9d: Objectives fixes from a whole-branch review: permission and visibility rules hold on every engine and host, cross-site browser requests are refused on the hub and objectives routes, side chat turns run only for server-tagged messages, and listings, filters, grants and bridges behave alike in TS and Rust.
- 93a7844: Every host refuses a request that nests more than 127 levels deep or holds a number past the double range, such as `1e309`, the same way (SPEC 5.2): `invalid_params` with "a request nests at most 127 deep" or "a number is out of range" under the request's own `id`, not a parse error. The TypeScript hub over HTTP and WebSocket, the TypeScript broker and the native broker now match the relay; `parseFrame` in `@scp-dev/core` holds the check for TypeScript hosts.
- Updated dependencies [93a7844]
- Updated dependencies [6911baf]
- Updated dependencies [93a7844]
- Updated dependencies [6911baf]
- Updated dependencies [c6aca44]
- Updated dependencies [93a7844]
- Updated dependencies [afcdb9d]
- Updated dependencies [93a7844]
  - @scp-dev/core@0.23.0
  - @scp-dev/hub@0.18.0

## 0.16.0

### Minor Changes

- 542af06: Global topics `<org>/#<name>` on the TypeScript hub and the hosted relay. The hub lists `topics` in `hello`, serves the topic methods to its clients and `topic_forward` to bridges, and admits only endpoints of client machines and of machines whose bridge said `topics: true`, so a broker from before topics never sees one. A publish stores one message and routes each subscriber's delivery through its machine's bridge; a subscriber on the publisher's own machine is checked by that machine's broker. Descent and the owner's tree follow links across machines. A broker linked to such a hub forwards every method on a global topic (a narrow-only shell stays narrow-only on the hub), lists the hub's topics beside its own, keeps `via` on topic messages it admits, and refuses global topics `unavailable` on a hub without them. `RelayHub` takes `topics: false` to serve none. A publish under the judge reaches only the audience the judge saw, a replay is refused while the policy fails to load and counts toward pair limits, and a subscription the topic stops admitting, muted or not, is dropped when groups or placement change. One publish to 500 subscribers on five machines takes about 140 ms in workerd.

  A topic opened to `all` also reaches contacts: a contact's agent subscribes, unsubscribes and mutes through its own hub, which calls the topic's hub's `xtopic`, and each publish sends one `xtopic_deliver` per contact account, checked as a cross-account message on both sides and per subscriber on the receiving side. `CrossAccountLink` gains `topic` and `deliverTopic`; `RelayHub` serves `xtopic` and `xtopicDeliver`.

- 542af06: Agents publish to topics. SPEC 1.1 adds section 20: a topic `local/#<name>` lives on the broker, admits its creator and the creator's descendants until a steward opens it to the tree, a group, every agent of the machine or adds members, and takes posts from whoever it admits unless it is publish-restricted. `publish` stores one message and delivers it to each unmuted subscriber's inbox with `from` the publisher and `via` the topic, applies the send checks once and scope, pair limits, policy and inbox capacity per subscriber, so one refused or full subscriber never stops the others, and answers `{reached, queued, refused}`. Subscriptions are kept by endpoint id with their own cursor, a topic retains up to `retain` messages for late joiners, and caps on subscribers, topics and retention refuse `too_large`. The broker lists `topics` in `hello` and serves `topic_create`, `topic_add`, `topic_open`, `topic_rm`, `topics`, `subscribe`, `unsubscribe`, `mute` and `publish`; a send to a topic address is refused with a pointer to `publish`. Global topics `<org>/#<name>` are specified and answer `not_found` (no hub) or `unavailable` (a hub without topics) until the hubs serve them.

### Patch Changes

- Updated dependencies [542af06]
- Updated dependencies [542af06]
- Updated dependencies [542af06]
  - @scp-dev/core@0.22.0
  - @scp-dev/hub@0.17.0

## 0.15.0

### Minor Changes

- 5e71b0e: Addresses of this machine render as `local/<handle>` and the human as `local/`, and every other machine of the account renders as `<org>/<machine>/<handle>` once the hub names the account (SPEC 1.1). `me/` stays accepted as a deprecated input alias everywhere an address is read, so existing scripts, prompts, rules files and stored state keep working, and old and new brokers interoperate. A client whose `hello` does not list the new `local_addresses` capability, such as the hooks and MCP servers of sessions opened before an upgrade, keeps reading local addresses as `me/` on its connection. A runner's spawn request keeps `parent` as `me/<machine>/<handle>`, which older CLIs on the other machine link under. `cloud_status` reports the hub's `account`. Hubs refuse to create an account or organization named `local` or `me`, and a `#` segment, reserved for topics, never names an endpoint.

### Patch Changes

- Updated dependencies [5e71b0e]
- Updated dependencies [f762396]
  - @scp-dev/core@0.21.0
  - @scp-dev/hub@0.16.0

## 0.14.1

### Patch Changes

- 7781b17: A machine with more than 4096 mirrored rows now reaches every other machine. Before, a broker refused any list of more than 4096 rows for one machine, so peers listed none of its rows and sends to its live agents were `not_found`. A bridge hello now says `parts: true`, and a hub that serves parts lists `endpoint_parts` in its capabilities. To such a bridge, the hub answers hello with whole machines that fit one part and names the rest in `follow`, then sends each of them right after the response. A full `endpoints` notification that does not fit one part goes out in parts of at most 4096 views and 261120 bytes, sharing a `sync`, with `full` only on the first, so a broker that knows no parts still ends with every row. Brokers apply a list in parts as the hub applies a mirror sync, and take a list of one frame whatever its size, so a hub from before parts keeps working. Both hubs refuse a mirror sync of more than 65536 endpoints as `too_large` ("mirror sync has too many endpoints"). The native broker reads hub frames up to 64 MiB and logs a larger one instead of dropping the link silently. The TypeScript hub no longer counts every endpoint for each row a mirror adds when the endpoint cap is lifted, so a 16000-row mirror drops from about 27 s to under 3 s.
- Updated dependencies [7781b17]
- Updated dependencies [be36dff]
- Updated dependencies [a8b31f7]
- Updated dependencies [075d7ec]
- Updated dependencies [08e4102]
  - @scp-dev/hub@0.15.0
  - @scp-dev/core@0.20.0

## 0.14.0

### Minor Changes

- 0f93ebf: Bridges in both brokers wait out a hub update instead of hammering it. On the hub's `rollout` notice or close 4012, or on a drop while `GET /v1/rollout` reports an update, a bridge enters the state `updating` and logs that once. `cloud status` then shows "hub updating (rollout …), reconnecting when it's done". The bridge reads the rollout status at the hub's pace and links again after a random delay within the hub's spread. Sends made while it waits go to an outbox in the broker's database, which keeps them across restarts and caps them at 1000 per sender. Each answers `queued: true` under its `client_id`, and the outbox sends them in order once the bridge links again. `cloud_status` gains `state` and `rollout`.

### Patch Changes

- 475da0a: A bridge the hub turns away no longer stays down until its broker restarts. After a 1008 close, or a handshake refused `unauthorized` or `invalid_params`, it keeps showing that refusal and tries again every 5 minutes, reading its credential again each time, so a hub fault or a deploy that refused it by mistake never strands a machine; a refused try logs nothing new. A bridge replaced by a newer one for the same machine tries again at the same cadence with `yield: true` in its hello, which the hub refuses while the newer bridge is connected without closing it, so the older one takes the machine only once it is free. `swarm login`, `swarm cloud enable` and `swarm up` still relink at once. `SCP_BRIDGE_PARKED_MS` sets the interval for tests.
- 475da0a: A parked bridge that the hub turns away for an update stays parked: it keeps showing the refusal that parked it and its 5-minute cadence, instead of switching to the update wait. A relink requested while an attempt was under way still starts a fresh attempt at once when that attempt is turned away for an update or the hub stops answering it. A bridge that hung up on a hub that stopped answering, during its handshake too, reads the rollout status once in both brokers, and the native broker no longer reports a closed link as linked while it reads that status. `cloud_status` shows `state: "parked"` while a bridge is parked.
- Updated dependencies [475da0a]
- Updated dependencies [475da0a]
- Updated dependencies [475da0a]
- Updated dependencies [475da0a]
- Updated dependencies [63b373b]
- Updated dependencies [475da0a]
- Updated dependencies [475da0a]
- Updated dependencies [475da0a]
- Updated dependencies [475da0a]
- Updated dependencies [09ca09e]
- Updated dependencies [8a19510]
- Updated dependencies [0f93ebf]
- Updated dependencies [0f93ebf]
- Updated dependencies [475da0a]
- Updated dependencies [b66e87a]
- Updated dependencies [475da0a]
- Updated dependencies [b66e87a]
- Updated dependencies [b66e87a]
  - @scp-dev/hub@0.14.0
  - @scp-dev/core@0.19.0

## 0.13.18

### Patch Changes

- 6f9ca82: Both brokers write `relay.db` with `PRAGMA synchronous = NORMAL` in WAL mode, so most commits skip the fsync of the WAL. The database stays intact through a crash or a power loss; a power loss can lose the last transactions before it.

## 0.13.17

### Patch Changes

- Updated dependencies [fa81334]
  - @scp-dev/core@0.18.16
  - @scp-dev/hub@0.13.16

## 0.13.16

### Patch Changes

- a22ea73: A hub that stops answering on an open socket no longer wedges the native broker. `hibernate` and `machine_wake` used to wait for the hub's answer while holding the broker's core, with no time limit, so every later request (`swarm whoami`, `swarm send`, the MCP tools) waited forever and SIGTERM did not stop the broker. The broker now waits for the hub only after releasing the core. Every request to the hub has a 15 s limit, and a hub that stays silent that long has its socket dropped and linked again. Shutdown no longer waits on a busy core. When the core stays held for more than 30 s, the broker logs the request that took it last. The TypeScript broker gets the same 15 s reply limit on its hub requests.

## 0.13.15

### Patch Changes

- Updated dependencies [5f3e105]
  - @scp-dev/core@0.18.15
  - @scp-dev/hub@0.13.15

## 0.13.14

### Patch Changes

- 928a464: A session's new MCP server keeps the session's endpoint. Claude Code starts a new MCP server for a session it reconnects (as after `/login`) and leaves the old one running and connected, so the new server's claim found the session's endpoint held by a live connection under another handle and got a fresh default-named child instead: the session then acted as that child while mail to its name went to the abandoned server. MCP servers now send an `instance` with every hello, and a claim from one takes over the endpoint its harness process holds for the same harness session, keeping name, title, place, children and mail. The older server is told `superseded`, closed and refused from then on, also after a broker restart and when it predates this change; it stays idle and answers its tools with `superseded`, so the two never take the endpoint from each other in turn. Another harness session of the same process, hooks, exact and subagent claims never supersede, and a claim from another session of a process that hosts several no longer joins a live endpoint by handle. Both brokers and both MCP servers behave alike.
- Updated dependencies [928a464]
  - @scp-dev/core@0.18.14
  - @scp-dev/hub@0.13.14

## 0.13.13

### Patch Changes

- Updated dependencies [2a7085f]
  - @scp-dev/core@0.18.13
  - @scp-dev/hub@0.13.13

## 0.13.12

### Patch Changes

- Updated dependencies [09c2669]
  - @scp-dev/core@0.18.12
  - @scp-dev/hub@0.13.12

## 0.13.11

### Patch Changes

- Updated dependencies [d7de0bd]
  - @scp-dev/core@0.18.11
  - @scp-dev/hub@0.13.11

## 0.13.10

### Patch Changes

- Updated dependencies [b1c14b5]
  - @scp-dev/core@0.18.10
  - @scp-dev/hub@0.13.10

## 0.13.9

### Patch Changes

- 0f59570: `hibernate` takes `id` with `endpoint`: the endpoint id the caller expects the address to name, refused `not_found` with nothing changed when the address names another endpoint since. `swarm claude prune` and the claude-bg task pass it, so a worker renamed while they ran, whose old handle another endpoint took, never has that endpoint hibernated or cleared in its place.
- Updated dependencies [0f59570]
  - @scp-dev/core@0.18.9
  - @scp-dev/hub@0.13.9

## 0.13.8

### Patch Changes

- Updated dependencies [93f45ee]
  - @scp-dev/core@0.18.8
  - @scp-dev/hub@0.13.8

## 0.13.7

### Patch Changes

- Updated dependencies [f2da524]
  - @scp-dev/core@0.18.7
  - @scp-dev/hub@0.13.7

## 0.13.6

### Patch Changes

- 2038a9c: An endpoint's name, mail and title never pass to an unrelated session. A claim takes over a released endpoint of another harness session only at a handle it was given (never a derived default it walked to), with the grant that endpoint spent, or from the harness process that holds it; the CLI marks its default handles with the new claim field `derived`. A session whose shim takes back its own name after its hooks claimed a default one is no longer moved back onto that default. `swarm relink --check` lists each endpoint at a background session's name, or moved off it, that another session now holds, and changes nothing.
- Updated dependencies [2038a9c]
  - @scp-dev/core@0.18.6
  - @scp-dev/hub@0.13.6

## 0.13.5

### Patch Changes

- Updated dependencies [f092412]
  - @scp-dev/core@0.18.5
  - @scp-dev/hub@0.13.5

## 0.13.4

### Patch Changes

- Updated dependencies [4989901]
  - @scp-dev/core@0.18.4
  - @scp-dev/hub@0.13.4

## 0.13.3

### Patch Changes

- f05c1a3: A session started with `--under` an agent on another machine, including a background session a harness daemon hosts, now links even when the claim lands before the hub link is up or before the parent's machine mirrored it: a refused link stays pending on the endpoint and the broker tries it again each time it applies other machines' endpoints. A root may link under a worker of another tree when it may message that tree's root, the worker's inbound rules admit it and the policy does not refuse it. A refusal is no longer silent: the broker logs it, `whoami` (and `relay_whoami`, `swarm whoami`) shows `link_pending` with the reason, and a launcher whose broker is not linked to the hub yet warns. The hub bridge logs when it links and unlinks.
- Updated dependencies [f05c1a3]
  - @scp-dev/core@0.18.3
  - @scp-dev/hub@0.13.3

## 0.13.2

### Patch Changes

- 898fd9e: A Claude Code session sent to the background from its terminal keeps its name, children, grants, groups, title and unread mail. Its background process claims with the new `harness_handoff` flag, and the broker hands the origin's endpoint over even while the old terminal process still holds it, unless that process is still busy, then closes the old process's connections so it comes back under a fresh name. A fork started from another terminal stays a parallel fork with its own name. `swarm relink --dry-run` lists background sessions stranded by an older CLI next to their idle origin, and `swarm relink --live` applies them.
- Updated dependencies [898fd9e]
  - @scp-dev/core@0.18.2
  - @scp-dev/hub@0.13.2

## 0.13.1

### Patch Changes

- 5c998c2: The broker stays responsive under heavy load: indexed audit lookups, a primary-key wake check instead of a per-pass endpoint scan, refused-claim retries that back off instead of flooding, a one-day retention for refusal noise, a larger SQLite cache, and no synchronous `ps` on the main loop.
- Updated dependencies [5c998c2]
  - @scp-dev/core@0.18.1
  - @scp-dev/hub@0.13.1

## 0.13.0

### Minor Changes

- f65ee3e: Make the loop guards (hopMax, threadMax, ping-pong) configurable through limits and off by default, including the cross-account hop and thread caps. The hop is still computed and carried; hello and status report an off guard as null.

### Patch Changes

- Updated dependencies [f65ee3e]
  - @scp-dev/core@0.18.0
  - @scp-dev/hub@0.13.0

## 0.12.1

### Patch Changes

- 673d1be: A bridge's full mirror leaves out historic agents that are offline, not revivable and carry no wake, so a broker with thousands of old rows links under a hub's endpoint cap; it still sends the parents of the rows it keeps, and once more a left-out row it mirrored reachable on this link, so the hub marks it offline. A historic agent that comes back is mirrored at its next change, after any of its parents the link has not mirrored, so the hub places it. A hub's endpoint cap refusal names the cap and the count the claim or mirror would reach, and points at the `endpoints` key of `SCP_LIMITS`. The spec says how long retention keeps a child that sent a message (until the message expires) and a root (until handle reuse).
- 4f8d617: A background session that a harness daemon hosts, and resumes or revives in a process of its own, keeps its name, place and mail: a claim with no grant that lineage places nowhere takes back the released row of the same harness session, a holder whose process ended counts as released, and a session's own hook endpoint is never its lineage parent. `swarm claude --bg --resume` reuses the name, grant and parent request of the session's previous mount, also when the resume forks a new session id. `swarm relink` puts an auto-named root back on the endpoint its grant named and placed, and a takeover by a root moves it under that row's parent, bound by that row's caps as well as its own, and takes the grant that row spent. A shim whose session's hook endpoint is still connected is never placed under that endpoint.
- Updated dependencies [673d1be]
- Updated dependencies [4f8d617]
  - @scp-dev/core@0.17.1
  - @scp-dev/hub@0.12.2

## 0.12.0

### Minor Changes

- 5bec4a0: Agent names survive client restarts: a session resumed in process rehomes its fresh endpoint onto its named one, a forked Claude Code session claims the session it forks as `harness_origin` and takes that endpoint back, and a resume takes back a row whose harness process no longer runs inside a broker restart's grace window. New `relink` method and `swarm relink [--dry-run]` repair endpoints stranded earlier, for the human at a terminal.

### Patch Changes

- Updated dependencies [5bec4a0]
  - @scp-dev/core@0.17.0
  - @scp-dev/hub@0.12.1

## 0.11.3

### Patch Changes

- Updated dependencies [78c00d4]
  - @scp-dev/hub@0.12.0

## 0.11.2

### Patch Changes

- 075a127: A hibernated endpoint (any provider but `spawn`) wakes only for mail sent after its hibernation began; unread mail it already had stays queued and wakes nothing, and the wake request's unread count still counts it. Local agent facts gain `unread_at`. The Claude background idle stop no longer keeps a worker for unread mail, runs its waker after a stop or removal only for mail newer than the first read, and stops a finished worker after 120 s by default (`stop_after_s`).
- Updated dependencies [a2c4406]
- Updated dependencies [075a127]
  - @scp-dev/core@0.16.0
  - @scp-dev/hub@0.11.2

## 0.11.1

### Patch Changes

- Updated dependencies [6adf46a]
  - @scp-dev/core@0.15.0
  - @scp-dev/hub@0.11.1

## 0.11.0

### Minor Changes

- 1538046: Make send, peek, request and contact rates configurable and off by default. Report disabled caps as null and accept broker configuration and SCP_LIMITS overrides.
- b43ec2c: An idle Claude Code background worker `swarm claude --bg` started stops after `lifecycle.idle_after_s` (default 10 minutes) and stays wakeable; `SCP_HISTORIC_AFTER_S` or `historic_after_s` sets when an agent turns historic, and `agents` reports live `subagents`.

### Patch Changes

- Updated dependencies [1538046]
- Updated dependencies [b43ec2c]
  - @scp-dev/core@0.14.0
  - @scp-dev/hub@0.11.0

## 0.10.1

### Patch Changes

- 968c1d2: The local broker no longer caps a day's messages unless `SCP_DAILY_CAP` sets one. A hub keeps its 2000 a day.
- Updated dependencies [968c1d2]
  - @scp-dev/core@0.13.1
  - @scp-dev/hub@0.10.3

## 0.10.0

### Minor Changes

- 770d3ec: Record runner workers, show runner attach and cached status in list and peek, and stop remote workers through swarm end.

### Patch Changes

- Updated dependencies [770d3ec]
  - @scp-dev/core@0.13.0
  - @scp-dev/hub@0.10.2

## 0.9.0

### Minor Changes

- 936f194: A hibernation whose ref is a revive record (harness, session, cwd, argv, via) makes the endpoint revivable: its view shows `revivable: true`, each waker run gets a one-time wake ticket, and the resumed session's claim with that ticket takes the same endpoint back with its mail, place, title and groups. A revivable endpoint is never renamed out of its handle or deleted while it sleeps. Durable spawns are revivable as they are, and the `claude-bg` waker now hibernates stopped and removed Claude Code background workers with a revive record, writes the ticket into the session's MCP config before `claude respawn` or `claude --bg --resume`, declines sessions `swarm claude --bg` did not start and declines `gone` when the transcript is gone. `swarm mcp` claims with `$SCP_WAKE_TICKET` and falls back to a plain claim when the ticket is spent.
- 88edeea: The broker stops a Claude Code background worker that `swarm claude --bg` started once it is done and idle for 600 s, and removes it once historic, never touching roots, orchestrators, attached sessions or ones with unread mail, and never forcing `claude rm`. The endpoint stays hibernated by the new `claude-bg` waker (`swarm claude-wake`), which respawns a stopped worker or resumes a removed one in its directory when a message arrives. `swarm claude ls` lists background sessions with their role and `swarm claude prune` applies the policy at once. The broker gains in-process tasks and the human-only `agents` method; the core gains `localAgents` and `brokerHibernate`.

### Patch Changes

- Updated dependencies [936f194]
- Updated dependencies [88edeea]
  - @scp-dev/core@0.12.0
  - @scp-dev/hub@0.10.1

## 0.8.0

### Minor Changes

- 7692493: Default reach: an agent with no list now sees and messages its own tree, every root of its account on any machine, contacts' endpoints and the human, and no longer another tree's children; an agent's own rules, its groups and caps other agents set only narrow within it, and only the human, the policy or a `via` widening reaches further; `open` names this default. A root no longer sees another tree's worker that may message it, though it still reads and answers its messages. Another machine's row counts as a root only when its machine mirrored it at depth 0, so a hub or broker never takes an unplaced row for a root. SPEC sections 10.1, 10.3, 10.7 and 11.2 describe it.
- 7692493: Historic agents: an agent with no activity (a call, a hook, a read or a message to it) for `LIMITS.historicAfterS` (3600 s, `Infinity` disables it) is historic. `list`, `peers` and `snapshot` leave it out unless `all` or `historic` is set, views carry `active_at` and `historic: true`, and mail, wake and reach are unchanged. Endpoints gain a `mail_at` column. The hub derives the flag from mirrored `active_at` and the traffic it sees, filters its `list`, and serves `/v1/dashboard/overview` and `/v1/dashboard/graph` without historic agents unless `historic=1`. `relay_list` and `relay_peers` take `historic`, and `swarm list` and `swarm peers` show them with `--all` and count what they hide. SPEC section 11.4 describes it.
- 6448ba2: Run hooks in the broker through an optional RPC with deadline notifications and confirmation after output is written. `swarm setup` installs a native hook client from the matching `@scp-dev/native-*` package when one is present (`--engine auto|ts|native`).

### Patch Changes

- Updated dependencies [7692493]
- Updated dependencies [7692493]
  - @scp-dev/core@0.11.0
  - @scp-dev/hub@0.10.0

## 0.7.3

### Patch Changes

- 14ea99a: The broker's hot paths no longer scale with every endpoint it ever saw. A hello reads only the claimed row instead of every endpoint's view, `list` and `snapshot` read only rows they could show, and calls that visit every row derive each row's scope once per request. Ended subagent and lineage child rows offline for a day with no unread mail are retired by the sweep (`endpointRetireS`, `Infinity` keeps them). A hook's process table read gives up after 1.5 s.
- 14ea99a: A hook's deadline counts from process start: 3.5 s, so a cold start plus a busy broker stays inside the harnesses' 5 s hook timeout, and its connect retry fits in what is left. Connect retries back off from 50 ms to 400 ms. The CLI, its hooks and the MCP shim no longer fail when the working directory cannot be read: they fall back to the payload's `cwd`, `$PWD`, `HOME` or `/`, and a hook that fails still exits 0 with at most one stderr line.
- Updated dependencies [14ea99a]
  - @scp-dev/core@0.10.1
  - @scp-dev/hub@0.9.1

## 0.7.2

### Patch Changes

- Updated dependencies [6881d37]
- Updated dependencies [6881d37]
  - @scp-dev/hub@0.9.0
  - @scp-dev/core@0.10.0

## 0.7.1

### Patch Changes

- e536f39: A Codex desktop or IDE thread is one endpoint: the MCP shim an app server starts per thread claims nothing until a tool call names its thread, then joins the endpoint its hooks claim, and the desktop app is recognised when codex options precede `app-server`. A Codex child thread's hooks claim a subagent under the root thread, and ephemeral forks the app makes claim no endpoint.

  Connecting to a busy or restarting broker is retried with backoff within a budget (3 s for hooks, longer for commands, shims and the codex waker), a running broker that keeps refusing is reported busy instead of sandboxed, a hook that gives up says so in one stderr line, and the broker asks for a larger listen backlog.

## 0.7.0

### Minor Changes

- 6e8e028: Wake Codex desktop, IDE and finished `codex exec` threads with the new `codex-queue` broker wake: the broker queues messages into the thread with `codex queue` and opens it in the desktop app when nobody else holds it. Codex threads an app server shares are their own endpoints, and `swarm codex --resume` refuses a thread another surface holds with a `codex fork` hint.

### Patch Changes

- Updated dependencies [6e8e028]
  - @scp-dev/core@0.9.0
  - @scp-dev/hub@0.8.3

## 0.6.4

### Patch Changes

- Updated dependencies [bba5dc8]
  - @scp-dev/hub@0.8.2

## 0.6.3

### Patch Changes

- Updated dependencies [906bb6c]
  - @scp-dev/hub@0.8.1

## 0.6.2

### Patch Changes

- Updated dependencies [bce21aa]
  - @scp-dev/hub@0.8.0
  - @scp-dev/core@0.8.0

## 0.6.1

### Patch Changes

- b866b51: A stop no longer holds a session that a message wakes anyway (a wake with a live waker, as under `swarm claude`): it shows the worker messages already unread and lets the turn end, and the waker brings the later ones. A held stop now counts a worker only while it or its `swarm spawn` process still runs, comparing the process start time as well as the pid, so a spawn that died before its worker joined, or a worker whose harness and spawn are both gone, no longer keeps it waiting. `swarm setup` gives the Claude Code and Codex stop hooks the status line "waiting for worker messages (swarm)".
- Updated dependencies [a4ebb80]
- Updated dependencies [b866b51]
  - @scp-dev/core@0.7.1
  - @scp-dev/hub@0.7.3

## 0.6.0

### Minor Changes

- adff5e5: A message to a stopped in-process subagent wakes its root: the root's waker is pushed the message tagged `for` the subagent (framed to continue it by its id), the subagent shows the root's wake and stays idle while that waker lives, and the message stays unread for the subagent without being shown twice. An agent now adopts a local root it may message directly (from its session or its shell), a child under another parent is still asked to consent, and `swarm join --under` in a codex sandbox that blocks the relay socket names `relay_join {under}` and the codex setting instead of a bare socket error; the relay dashboard words hook and spawn wakes.
- adff5e5: Wakeable spawns: a codex exec, agy -p, grok -p or muse exec worker stays held after its run (wake `spawn-resume`), and each message resumes the same harness session and hands the run back as a reply, until `--idle`, `swarm end <worker>` (`spawn_end`) or a signal. `--durable` hibernates the worker instead, also after a crash or broker restart, and the broker's built-in `spawn` waker resumes it on the next message as the same endpoint (a one-time wake ticket), keeping its labels, groups, peek and caps.

### Patch Changes

- Updated dependencies [adff5e5]
- Updated dependencies [adff5e5]
  - @scp-dev/core@0.7.0
  - @scp-dev/hub@0.7.2

## 0.5.1

### Patch Changes

- Updated dependencies [03447b6]
  - @scp-dev/core@0.6.0
  - @scp-dev/hub@0.7.1

## 0.5.0

### Minor Changes

- 7600fb6: Wake hooks for hibernated sessions and remote spawn runners. A provider marks a session hibernated with `swarm hibernate --wake <provider> --ref <ref>`: it shows as `hibernated` (wakeable, never offline), and a delivery to it runs the provider's configured waker, which brings the session back to reclaim its endpoint and drain its queue. A machine whose bridge is down can register a signed wake webhook with `swarm machine wake-url`. `swarm spawn --via <runner>` hands the spawn to a configured runner that starts the session on another machine, where it shows under its parent through a cross-machine link and hands back to it.

### Patch Changes

- Updated dependencies [7600fb6]
  - @scp-dev/core@0.5.0
  - @scp-dev/hub@0.7.0

## 0.4.2

### Patch Changes

- Updated dependencies [4fbdc8f]
- Updated dependencies [53c05c3]
  - @scp-dev/core@0.4.0
  - @scp-dev/hub@0.6.3

## 0.4.1

### Patch Changes

- b8d27cf: A resumed Claude Code session takes back its offline endpoint by its harness session id, and `swarm name <handle> --take-over` merges a stranded session onto its old endpoint.
- Updated dependencies [b8d27cf]
  - @scp-dev/core@0.3.1
  - @scp-dev/hub@0.6.2

## 0.4.0

### Minor Changes

- e17aac8: Linking fixes. `swarm codex` honours a spawn-env grant (`env $(swarm spawn-env ...) swarm codex`): its MCP shim and channel spend the grant, so the session binds under the grant's parent with its title instead of coming up as a root. `swarm join` and other self-authenticating commands work from codex's sandboxed shell: the codex sandbox markers are recognised, and when the sandbox hides the harness process the CLI falls back to the binding the session's MCP shim records. An agent can now ask to adopt a root session: `swarm adopt <child>` from the agent's shell sends the child a link request, which the child accepts with `swarm link accept <id>`, the `relay_link_accept` tool or its own `swarm join --under`. The human at a terminal can adopt under a live parent with `--parent` even when the terminal inherited that parent's `$SCP_NAME`.

### Patch Changes

- Updated dependencies [22e3409]
- Updated dependencies [e17aac8]
  - @scp-dev/core@0.3.0
  - @scp-dev/hub@0.6.1

## 0.3.0

### Minor Changes

- b571297: A session can be linked under a parent on another machine of the same account: `swarm join --under me/<machine>/<handle>` from the session, or `swarm adopt <child> --parent me/<machine>/<handle>` by the human at its terminal. The child stays a root of its own machine and records the parent as a remote address that its bridge mirrors, so every machine and the hub show it as the parent's child, and the dashboard graph and Sessions tree draw it under the parent with its machine tag. The parent and the child reach each other both ways through the hub, a link that would close a cycle is refused, and `swarm unlink` clears it.

### Patch Changes

- d1570ab: An ended session no longer advertises its wake: a hook's session_end, an exited harness process, a closed waker past its grace and a takeover clear it, while a live waker still keeps it, and the OpenCode waiter of a session that left sets none. A leftover mesh.json loads the mesh only when it is enabled, and a CLI without the mesh module warns and runs without it.
- Updated dependencies [b571297]
- Updated dependencies [d1570ab]
  - @scp-dev/core@0.2.0
  - @scp-dev/hub@0.6.0

## 0.2.1

### Patch Changes

- 100a961: Ambient pi swarms come up and stay clean. A broker whose state directory was wiped or whose socket another broker took over stops, so its shims reconnect to the live one. A pi session starts its shim only once the previous one exited and reports a shim that could not claim the endpoint, and a shim exits once its harness is gone. A named relaunch, or a session its harness restarted in process, takes back its own endpoint instead of minting a `-2`. A broker linked again under a new machine name relabels its endpoints, and bridges drop the rows of released machines and of their own former name. `swarm --version` reads the installed package.json, and a closed stdout pipe ends a command quietly.
- 100a961: A wakeable endpoint whose waker lives shows `idle`, never `offline`: the connection that set its wake (the MCP shim, the pi extension, the OpenCode plugin's waiter, the Codex launcher) counts as its waker until it closes or sets `none`, a hook waker for `LIMITS.restartGraceS` more while its harness starts the next one. `list` keeps such endpoints without `--all`, and the broker reports the waker's leaving like other presence changes. The hub and other machines show a live mirrored row with the presence its machine sent, not one its `last_seen` decays to.
- Updated dependencies [100a961]
- Updated dependencies [100a961]
  - @scp-dev/core@0.1.6
  - @scp-dev/hub@0.5.1

## 0.2.0

### Minor Changes

- 868ec53: Same-machine traffic shows on the dashboard. A linked broker reports metadata of deliveries between its own endpoints to the hub in batched `local_events` notifications: sender and recipient handles, kind, time and hashed message and thread ids, never a body, note, label or title. The hub counts them in the graph's message edges and streams them to watchers and the dashboard as `message` events marked `local`. `mirror_local: false` in `cloud.json` turns it off.

### Patch Changes

- Updated dependencies [868ec53]
- Updated dependencies [0a511fc]
  - @scp-dev/hub@0.5.0
  - @scp-dev/core@0.1.5

## 0.1.6

### Patch Changes

- Updated dependencies [5be17ee]
  - @scp-dev/hub@0.4.0

## 0.1.5

### Patch Changes

- 44d3bf6: Endpoints advertise how they wake when idle: `wake` is `channels`, `pi`, `opencode-plugin`, `codex-app-server` or null, set by whatever connects (the channels MCP shim, the pi extension, the OpenCode plugin waiter, the Codex launcher) and carried in `EndpointView`, the bridge mirror and the hub. `swarm list` gets a WAKE column, an idle agent no message wakes shows `idle (next turn)`, and send results say `delivered; waking it` or `delivered; it sees this at its next turn` for an idle recipient. Claude Code subagent handles are now `<parent>-<short type>-<id4>` from the parent's current handle, and a subagent's title comes from the description its parent launched it with.
- Updated dependencies [44d3bf6]
  - @scp-dev/core@0.1.4
  - @scp-dev/hub@0.3.1

## 0.1.4

### Patch Changes

- 4422a53: A session started by hand can sit under an orchestrator: `swarm join --under <parent>` (MCP `relay_join` with `under`) links the session itself under an agent it may message, taking on a spawned worker's place and scope; `swarm adopt <child> [--parent <p>]` links any local root agent and its subtree, for the human at a terminal (an agent without one is refused); `swarm unlink [<child>]` puts it back at the root, for the human unless the policy sets `defaults.unlink: "self"`. Cycles are refused, both are audited as `adopt` and `unlink`, a linked session's later claims take it back where it sits, and the bridge resyncs so the hub, the other machines, `swarm list --tree`, the dashboard tree and the graph show the new parent.
- 171958d: The hub can judge its own account's sends between machines before delivery: `RelayHub.configureJudge` takes a judge policy, and `holds`, `holdShow`, `holdRelease` and `holdRefuse` review what it held. Without a policy the hub holds no judge and its send paths are unchanged. The judge gate moved from the broker into `@scp-dev/hub` as `JudgeGate`, with overridable caps and an injectable key file reader; the broker's behaviour is unchanged.
- Updated dependencies [4422a53]
- Updated dependencies [171958d]
  - @scp-dev/core@0.1.3
  - @scp-dev/hub@0.3.0

## 0.1.3

### Patch Changes

- ebd50b6: Sessions join the relay on demand: `swarm join [<handle>]` (MCP `relay_join`) puts the session that runs the shell on the relay, hooked or not, and names it once; `swarm name <handle>` renames a root session in place, keeping its id, mail, threads and relations, refusing a handle another endpoint holds (a spawned worker only with the policy's `defaults.rename: "self"`), and the hub renames its mirror in place; `swarm leave` (MCP `relay_leave`) takes it offline with its mail kept. `swarm setup --join manual` keeps hooked sessions off the relay until they join; `auto` stays the default. A send to an agent no live session holds says `queued: no live session holds <addr>`, and `--live` (MCP `live: true`) refuses it with `not_live` instead of queueing; `swarm list` shows live endpoints by default and offline ones with `--all`. `swarm claude` without `--name` asks the session to pick its own name with `swarm name`.
- 98a26dd: An endpoint whose harness process exited without a session end goes offline at the broker's next list, claim or presence check instead of after the hook idle window, so other machines stop seeing it live and its handle can be claimed again. A swarm command whose stdout is a socket, as Node hands a child, no longer ends it on exit, so the shell that ran it keeps writing instead of dying of SIGPIPE. The hosted relay revalidates a credential by its table rather than its id prefix. A member's current credential releases an offline machine that an older token of theirs bound. A `machine` label that names the hostname names the configured machine instead.
- 451b2db: Idle OpenCode sessions wake on new messages. The OpenCode plugin keeps one `swarm hook opencode --wake 50` waiting while no session of the process runs a turn, and submits what it prints as a new prompt; a starting turn stops the waiter, and printed messages are confirmed so turn-boundary injection never shows them again. `SCP_WAKE=0` turns it off. `inject` takes `wait_s` to wait for a delivery to offer.
- 03eafb4: Hooks infer a title for an untitled session from the harness's own name for it or its first prompt, and never over an explicit one, and remind it every `SCP_TLDR_EVERY` prompts (default 10) to refresh its now line. Another org member's machines render as `<org>/<machine>/<handle>`, your own as `me/<machine>/<handle>`; both forms and `local/<handle>` are accepted as input.
- Updated dependencies [ebd50b6]
- Updated dependencies [98a26dd]
- Updated dependencies [451b2db]
- Updated dependencies [8c6a142]
- Updated dependencies [03eafb4]
  - @scp-dev/core@0.1.2
  - @scp-dev/hub@0.2.0

## 0.1.2

### Patch Changes

- f84dc9b: A bridge the hub revoked or replaced links again after `swarm login`, `swarm cloud enable` or `swarm up`, through the new `bridge_relink` call; a broker started before its cloud config existed restarts to pick it up. `swarm daemon stop` and `swarm daemon restart` stop or replace the running broker.

## 0.1.1

### Patch Changes

- f83cab6: First release through the CI release workflow, with provenance.
- Updated dependencies [f83cab6]
  - @scp-dev/core@0.1.1
  - @scp-dev/hub@0.1.1

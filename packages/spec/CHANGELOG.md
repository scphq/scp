# @scp-dev/spec

## 0.14.0

### Minor Changes

- 13c4ce8: Code mode gives short codes to Claude Code sessions and workers started with `swarm spawn`. Codex and other harnesses keep folder names for now because the broker cannot yet reclaim their resumed sessions by session ID in every setup. Claude Code gets a code like `claude-3fa9c2` when swarm's hooks are in its settings. Otherwise it normally keeps the folder name. On a fresh machine, `swarm up` and `swarm setup --write` install those hooks and select code mode. Only setup takes `--no-hooks`, which skips hook installation.

  Existing installs keep folder names like `claude-fern`, as do fresh installs in CI or with `swarm up --token`. Run `swarm setup --handles code --write` to switch or `swarm setup --handles folder --write` to switch back. Switching itself renames nothing. After a switch back to `folder`, a resumed Claude Code session normally takes its folder name again, with a suffix if the name is taken, when its hook claims before its MCP server. It keeps its mail. Mail sent to the old code after that fails with `not_found`, which can list the new name.

  In code mode, local and remote `swarm spawn` use six hex digits for unnamed workers of every harness. A Claude Code handle can change once at startup if a hook and the MCP server race or the MCP server is still an older version (2.2.6 or earlier). A session that already has two rows after a system time zone change followed by `/clear` (this also happens with folder names, where both rows keep their names) gets a new code for its second row when its MCP server restarts, and mail sent before that is kept. Mail sent before the rename is still delivered. A later send to the old name fails with `not_found`. Clients offering `agent_search` see up to three closest reachable matches. The new name appears only if it ranks among them. The broker counts distinct matching tokens and breaks ties by presence, address and id.

  A broker from an older version (2.2.6 or earlier) that is still running can give hooks folder names until it is restarted. If a hook times out, the start reminder may be missing. In code mode, a late claim followed by 30 minutes of silence can leave the session with a second row when a hook runs again.

## 0.13.4

### Patch Changes

- c1d97bd: An agent without a title now shows as its harness and code, "Claude 3fa9c2" for `claude-3fa9c2`, where its title would show. This is for display only: the title stays null in JSON output and no handle changes. It applies to a handle made of a known harness name, a hyphen, and six lowercase hex characters with at least one digit and one letter, with or without the `-2` to `-999` a taken handle gets. Only the handle counts, so an agent whose folder or chosen name gives such a handle shows the label too.
- aac4513: Right after a broker starts, while its hub is refusing links for an update, a message addressed with the full `<account>/<machine>/<agent>` form is now refused with `unavailable` instead of queued. Send it again when the link is up.

  After each start a broker learns the name of its own account from the hub, so until it had linked it took such an address for another account's, also when the account was your own. Until now it queued the message and delivered it once the link was up, without the judge you configured and without this machine's policy rules. In `shadow` mode nothing was recorded. This applied to both brokers, to sends, replies and asks, by agents and by you. A recipient's own `in` rule still applied: the hub refused the message when the link was up, and the sender was told.

  - **You are affected** if your broker is linked to a hub and was started while that hub was refusing links for an update.
  - **What it costs:** in that time a message to a contact's agent, which was queued before, is refused as well.
  - **What stays:** shorter addresses such as `laptop/worker` work as before in that time. Once the broker has linked, every address is queued during an update as before.
  - A held message with a full address that you release in that time stays held. Release it again when the link is up. Until now, if the address was an agent's on the same machine, the message was marked as released and never delivered.

## 0.13.3

### Patch Changes

- fed3b2e: keep contact sender IDs stable across bridge reconnects and clean up retired human and system proxies under the same retention rules as retired agents.

## 0.13.2

### Patch Changes

- 4cb5759: Use `swarm find <words...>` or the `query` parameter of local `relay_list` to find agents by handle, address, title, current step, directory or harness. When a direct send or ask returns `not_found`, the broker can suggest up to three reachable agents. Session guidance now asks agents to put their objective in the title and their current step in the now line.
- 98b9576: The subagent intro now says that the relay MCP tools act as the parent and that a subagent reads its own mail with `swarm --as <handle> inbox`.

## 0.13.1

### Patch Changes

- 853c9b1: @scp-dev/hub 0.20.0 lost queued objectives mail (asks and status messages) when a bridge adopted its own direct client's endpoints. The hub now keeps that mail for replay when the same member made the direct claim and bound the bridge's machine. If the members differ or either is unknown, the hub deletes the mail and records an audit row for each affected endpoint with the number of deliveries dropped.

  The native relay adds a nullable column to the SQLite and PostgreSQL endpoint tables to record the member who made each new direct claim. It drops the mail and records the audit row only when both members are known and differ. It keeps the mail if an older claim has no recorded member or the member who bound the bridge's machine is unknown. Repeating a claim on an older relay preserves the member recorded by the earlier claim.

- 62aa932: The hub no longer treats objectives asks and status messages as topic deliveries. When a bridge stops serving topics or takes over from direct clients without enabling topics, the hub logs how many unread publishes and subscriptions it drops.
- 942af80: With an upgraded HTTP objectives provider, the native broker now tracks each grant spent by the same worker separately. Retries survive restarts, and a delayed update for an earlier ask or chat turn can no longer overwrite or forget a newer use of the same key. If the provider changes or is downgraded while a failed turn awaits cleanup, the native broker releases the key at its original deadline and records the expiry in the audit log.

  A malformed queue entry or saved send no longer blocks unrelated grants or cleanup of expired turns.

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

## 0.13.0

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

- a49368d: Keep a Claude Code session on the same endpoint across time zone changes and restore its inbox wake when the broker can verify an earlier split.

### Patch Changes

- a76d398: `swarm setup` now pre-approves 14 relay tools for agy, including read receipts.

  - Setup still allows `relay_send`, `relay_ask`, `relay_ask_wait`, `relay_reply`, `relay_inbox`, `relay_list`, `relay_peers`, `relay_publish`, `relay_subscribe`, `relay_whoami`, `relay_set_status`, `relay_set_now`, `relay_set_title` and `relay_status`.
  - Setup no longer pre-approves `relay_join`, `relay_link_accept`, `relay_leave`, `relay_rules`, `relay_group`, `relay_topics`, `relay_objectives`, `relay_peek`, `relay_set_peek` and `relay_spawn`.

  On upgrade, `swarm setup` marks pending removals with `!`. Pending removals never cause `swarm up` to fail. It keeps all agy rules and lists pending removals on stderr on every run. Only `swarm setup --write` removes and names the obsolete rules setup added. Setup keeps your rules.

  Without a matching rule, interactive agy prompts before running a tool and headless `agy -p` refuses it. To allow a tool after upgrading, add `mcp(scp/<tool>)` to `permissions.allow` in `~/.gemini/antigravity-cli/settings.json`. Setup notes extra relay tool rules in the plan. Setup, `swarm agy` and `swarm spawn -- agy -p` warn about a rule you add only if it allows `relay_spawn`, which lets agy run any command without a prompt.

  If the settings file repeats the `permissions` or `allow` key, setup names the file and leaves it untouched. `swarm setup --undo` restores a blank settings file byte for byte.

- 1379c2d: Peers see the latest session state after a reconnect, and the native broker keeps queued local delivery events across a relink. Both brokers honor longer and unlimited history windows for offline sessions. If extended history exceeds the hub's endpoint limit, the broker retries with one day of history and keeps that window across reconnects until the limit increases. Retired sessions stop advertising broker wakes to peers even if they aged out while disconnected. Their local wake settings stay unchanged.
- 29431f3: The native broker now tells watchers that a spawned worker's handback arrived: a `fleet` `message` event with its id, thread, kind, sender, recipient and hop, never its text, filtered for scoped viewers like a send between the same endpoints. For a worker that joined, watchers then get its `done` status event and a linked broker updates the worker's mirrored row. When local traffic reporting is on (the default) and both endpoints are mirrored, a linked broker also reports the handback to the hub as local traffic of kind `handback`, so watchers on other machines and the dashboard see it too; a handback from the system endpoint, for a worker that never joined, is never reported. The native broker now also runs the spawner's waker at once and releases the root session's waiters when a handback arrives. The TypeScript broker already did all of this. The issuer still reads the output from its inbox. Both brokers now refuse `spawn_exit` with `not_found` for a grant minted without `spawn`, spent or not, which never hands back; an unknown grant, another caller and a revoked grant that was spent are refused first, as before.
- 19255ac: A TypeScript broker can now use its org hub's independent review once the link has synced. If a bare short id could name an item in either home, qualify the item or pass `home` to `obj_review_request`, `obj_review_decide` or `obj_reviews`.

  If a call returns `unavailable`, check the round's history before repeating the call with the same `client_id`.

## 0.12.0

### Minor Changes

- 6e223bd: A side chat could keep working when its machine missed an end notification. With a hub that supports `chat_sync`, the broker now checks for missed stops when it reconnects. The launcher waits for confirmation before each turn and reply, and stops a running turn after a minute without confirmation.
- f1b6e8a: A bridge could miss a side chat's end while disconnected. Bridges that negotiate `chat_sync` can now check launchers against the hub's committed chat state on reconnect. The hub reports a stop for 24 hours after a chat ends or fails.
- b43bc68: Spawn grants for an org objective now assign the worker on the hub and show the confirmed objective on the worker. A broker and hub that both support the mapping can retry it for up to a day without creating duplicate children. Claims still succeed when the hub is offline or the assignment is denied.

### Patch Changes

- a2eb55a: Claude Code sessions keep their address and inbox wake across broker restarts. After repair, messages sent to the former address also reach the session.
- ed2ddbd: Seeded side chats missed the working agent's recent peek turns. When local peek access allows it, the launcher now includes up to ten redacted turns through the decision time, within an 8 KiB limit. For chats started by a hub or external provider, the machine operator must also set `SCP_OBJ_CHAT_REMOTE_PEEK=1` on the broker.
- 9db055e: Long side chats could lose earlier exchanges when each question rebuilt the prompt. Codex, Grok and Muse now resume the chat's own session when available. If a resume fails, the next question uses the original seed and recent turns. Reconnecting to send a reply never runs the question twice.

## 0.11.0

### Minor Changes

- 7a52a74: `obj_records` takes `removed: true` for links and relations (SPEC 21.3): the listing then also holds the item's removed links or relations, each with `removed_at` and its `external` entries, in the same order and pages as before, and the answer carries `removed: true`. A mirror can so read the entry of a link or relation that was removed and push the removal. Any other value, or another record type, is `invalid_params`. A server from before the option ignores it and answers no `removed`, which tells a client to fall back. Both engines serve it on every store with no schema change, and `ObjectivesClient.records` takes `removed` in `@scp-dev/core` and in the native client.

### Patch Changes

- ef5189b: A broker that stops no longer cuts short a reply still queued for a connection. The TypeScript broker ended each socket and exited before the bytes left the process, so a large reply arrived truncated at a `swarm daemon restart` or an upgrade; it now gives each connection up to 2 s to take what is queued before it exits, and gives up its socket and lock even when a step of the stop fails. The self-hosted Rust relay sends a socket the frames queued for it before the rollout notice on SIGTERM, instead of dropping them. SPEC 5.1 now allows a stopping broker to close a connection instead of answering with the stopping refusal, as the TypeScript broker does, and has a client treat both as a lost connection. The MCP servers and the CLI, in both engines, now do: the channel poll waits 1 s instead of backing off as after a refused claim, the wake ticket is kept, and a refused call or hello is made once more on a new connection.

## 0.10.0

### Minor Changes

- 93a7844: Objectives decisions and wakes (SPEC 21.10). `obj_context` returns in one call what a decision needs: the agent's open question, its last hand-back, linked PRs with checks and review, recent activity, related items and whether its lane can be woken. `obj_ask` asks the item's agent and stores the reply as the answer. `obj_wake` wakes the lane that worked on the item through the existing wakers, or asks the nearest live orchestrator for a fresh lane; a send back, a comment to the agent or a PR signal wakes it too, within rate limits. Items keep their `last_agent` after a hand-back. Side chats fork the agent's session at the decision for its human, on the agent's machine, with retention per space. A broker lists its own spaces by default and the org's with `home: "org"`.
- 93a7844: Objectives, a work tracker for humans and agents. SPEC 1.2 adds section 21: spaces of initiatives, projects and issues with short ids like `SCP-142` and path addresses `local/<space>/...`, a human `owner` and a working `agent` on every item, workflow states, labels, cycles, milestones, relations, links, comments, status updates, saved views and templates. Roles keep spaces private by default, an agent edits what its spawn tree works on, and nothing is hard-deleted. `obj_items` filters with a JSON tree or a text grammar, searches titles and bodies, pages by keyset cursor, and serves the `my`, `my_agents` and `decisions` views. Rollups count descendant issues by estimate, cycles roll unfinished issues over, and every change is an event: its audience gets notifications, and agents get loud events as status messages `via` the item topic `local/#obj.<space>.<n>`, which `subscribe` accepts. A spawn grant's `objective` maps the worker onto an item. The broker lists `objectives` in `hello` and serves the `obj_*` methods.
- c6aca44: Objectives keep an item's identity in other trackers (SPEC 21.12). Every item and every record but a view takes `external`: per system an `id`, and optionally a `url`, `synced_version` and `synced_at`. An entity holds at most 16 systems, and ids are unique per space, system and kind. `ext_key` is the `key` entry. Writes through `obj_create`, `obj_update` and `obj_put` merge per system, and each change is an `external` event that notifies no one. The `external` filter field and `ext:<system>:<id>` in the text grammar find items by those ids. A space's `settings.mirrors` names, per system, whether it is enabled, its direction and the fields it owns. `ObjMirror` in `@scp-dev/core` and in the native engine is the interface a sync implements: `pull`, `push`, `map_in`, `map_out` and `resolve`. Both engines store the entries in a new `obj_external` table on SQLite, Turso and PostgreSQL. The issue detail in the objectives app lists them.

### Patch Changes

- 6ffd9c7: A bridge's full mirror and deltas leave out a historic agent that a message can still wake (hibernated, revivable or with a wake) once a day has passed since its last activity, as they already left out historic offline agents with no wake. A broker that keeps thousands of stopped sessions revivable no longer pushes every one of them to the hub on each relink, or at each change to an old one. An agent that comes back is mirrored at its next change, as before. Both brokers behave alike.
- 6911baf: The fleet maps itself onto objectives. `swarm spawn` and `swarm claude --bg` ask the broker to map the new worker to an item under the spawner's own (`--obj`, `--obj-kind`, `--no-obj`, and `SCP_OBJECTIVES_FLEET=0` to turn it off), and a spawn's hand-back writes a hand-back comment, the GitHub links it names, In Review or Blocked, and gives the item back to the spawn parent. `swarm obj import-ledger` reads a feature ledger and a lane roster into initiatives, projects and issues (a dry run unless `--apply`; a second run changes nothing, and a person's edit is reported, never overwritten). `swarm obj wake` and `relay_objectives` `wake` wake the lane that worked on an item. `swarm obj pr-sync` reads a space's linked pull requests with your own `gh`, once the space sets `--pr-source gh`. A `swarm claude --bg` lane woken about an item resumes with the item's context, its open question and its last hand-back. `swarm obj-chat`, the launcher a broker starts for a side chat, reports with its launch token, answers with `obj_chat_reply`, and exits by itself when the chat ends, its endpoint is retired, or its broker stays away for a minute; it resumes its endpoint on a restarted broker, also after the refusals a stopping broker gives.
- 93a7844: Every host refuses a request that nests more than 127 levels deep or holds a number past the double range, such as `1e309`, the same way (SPEC 5.2): `invalid_params` with "a request nests at most 127 deep" or "a number is out of range" under the request's own `id`, not a parse error. The TypeScript hub over HTTP and WebSocket, the TypeScript broker and the native broker now match the relay; `parseFrame` in `@scp-dev/core` holds the check for TypeScript hosts.

## 0.9.0

### Minor Changes

- 542af06: Topics from the command line, as tools and on the dashboard. `swarm topic create|add|open|ls|rm`, `swarm sub`, `swarm unsub` and `swarm pub` run on both CLIs; a shell names a topic without its `#`. The MCP server has `relay_publish`, `relay_subscribe` and `relay_topics`. A message shown to an agent carries `via` with the topic it came through. The dashboards have a Topics tab with each global topic's subscribers, rate and newest retained messages without bodies, read from `GET /v1/dashboard/topics` on a self-hosted relay.
- 542af06: Global topics `<org>/#<name>` on the TypeScript hub and the hosted relay. The hub lists `topics` in `hello`, serves the topic methods to its clients and `topic_forward` to bridges, and admits only endpoints of client machines and of machines whose bridge said `topics: true`, so a broker from before topics never sees one. A publish stores one message and routes each subscriber's delivery through its machine's bridge; a subscriber on the publisher's own machine is checked by that machine's broker. Descent and the owner's tree follow links across machines. A broker linked to such a hub forwards every method on a global topic (a narrow-only shell stays narrow-only on the hub), lists the hub's topics beside its own, keeps `via` on topic messages it admits, and refuses global topics `unavailable` on a hub without them. `RelayHub` takes `topics: false` to serve none. A publish under the judge reaches only the audience the judge saw, a replay is refused while the policy fails to load and counts toward pair limits, and a subscription the topic stops admitting, muted or not, is dropped when groups or placement change. One publish to 500 subscribers on five machines takes about 140 ms in workerd.

  A topic opened to `all` also reaches contacts: a contact's agent subscribes, unsubscribes and mutes through its own hub, which calls the topic's hub's `xtopic`, and each publish sends one `xtopic_deliver` per contact account, checked as a cross-account message on both sides and per subscriber on the receiving side. `CrossAccountLink` gains `topic` and `deliverTopic`; `RelayHub` serves `xtopic` and `xtopicDeliver`.

- 542af06: Agents publish to topics. SPEC 1.1 adds section 20: a topic `local/#<name>` lives on the broker, admits its creator and the creator's descendants until a steward opens it to the tree, a group, every agent of the machine or adds members, and takes posts from whoever it admits unless it is publish-restricted. `publish` stores one message and delivers it to each unmuted subscriber's inbox with `from` the publisher and `via` the topic, applies the send checks once and scope, pair limits, policy and inbox capacity per subscriber, so one refused or full subscriber never stops the others, and answers `{reached, queued, refused}`. Subscriptions are kept by endpoint id with their own cursor, a topic retains up to `retain` messages for late joiners, and caps on subscribers, topics and retention refuse `too_large`. The broker lists `topics` in `hello` and serves `topic_create`, `topic_add`, `topic_open`, `topic_rm`, `topics`, `subscribe`, `unsubscribe`, `mute` and `publish`; a send to a topic address is refused with a pointer to `publish`. Global topics `<org>/#<name>` are specified and answer `not_found` (no hub) or `unavailable` (a hub without topics) until the hubs serve them.

## 0.8.0

### Minor Changes

- 5e71b0e: Addresses of this machine render as `local/<handle>` and the human as `local/`, and every other machine of the account renders as `<org>/<machine>/<handle>` once the hub names the account (SPEC 1.1). `me/` stays accepted as a deprecated input alias everywhere an address is read, so existing scripts, prompts, rules files and stored state keep working, and old and new brokers interoperate. A client whose `hello` does not list the new `local_addresses` capability, such as the hooks and MCP servers of sessions opened before an upgrade, keeps reading local addresses as `me/` on its connection. A runner's spawn request keeps `parent` as `me/<machine>/<handle>`, which older CLIs on the other machine link under. `cloud_status` reports the hub's `account`. Hubs refuse to create an account or organization named `local` or `me`, and a `#` segment, reserved for topics, never names an endpoint.

## 0.7.1

### Patch Changes

- 7781b17: A machine with more than 4096 mirrored rows now reaches every other machine. Before, a broker refused any list of more than 4096 rows for one machine, so peers listed none of its rows and sends to its live agents were `not_found`. A bridge hello now says `parts: true`, and a hub that serves parts lists `endpoint_parts` in its capabilities. To such a bridge, the hub answers hello with whole machines that fit one part and names the rest in `follow`, then sends each of them right after the response. A full `endpoints` notification that does not fit one part goes out in parts of at most 4096 views and 261120 bytes, sharing a `sync`, with `full` only on the first, so a broker that knows no parts still ends with every row. Brokers apply a list in parts as the hub applies a mirror sync, and take a list of one frame whatever its size, so a hub from before parts keeps working. Both hubs refuse a mirror sync of more than 65536 endpoints as `too_large` ("mirror sync has too many endpoints"). The native broker reads hub frames up to 64 MiB and logs a larger one instead of dropping the link silently. The TypeScript hub no longer counts every endpoint for each row a mirror adds when the endpoint cap is lifted, so a 16000-row mirror drops from about 27 s to under 3 s.
- be36dff: The native relay and the TypeScript hubs agree on more of the hub wire. The native relay creates the account's human row with the account, so `list`, `peers` and `snapshot` show it on a fresh account. `machines_rm`, an idle client machine's expiry and a forgotten tombstone retire a machine's rows instead of deleting them, so the messages they sent and the deliveries they read stay readable as on the TypeScript hub. `list` ignores a `machine` filter and filter values outside their sets, `snapshot` carries 50 activity rows by default and `watch` 20, `inbox` takes a `limit` below 1 as 1, a local event with no known recipient counts as no one's activity, a bridge that closes with nothing to change sends no empty delta, the credential scanner reads only a view's and a claim's free text, and a bridge's refusal of a relay notice sends nothing back. On every hub a mirrored timestamp is an RFC 3339 date-time (the TypeScript hubs took anything `Date.parse` read, in the host's time zone), a `hello` names one role, a binary WebSocket frame is refused with the socket kept open, and 426 and 405 answer `{error, message}`. SPEC states each rule. The native broker reads mirrored timestamps by the same rule. On the native relay, a rename onto a handle a row keeps is dropped instead of failing the whole mirror, and during a swap a link the delta names keeps pointing where it says while stored links follow their parent's id, as on the TypeScript hub. A client that releases its own machine no longer acts as its retired endpoint on the TypeScript hub, and a retired row's history renders `<account>/_gone_<id>` on every hub, its cross-account inbox rows and reply grants going with it.
- a8b31f7: A machine waker call that only another account's per-hour wake caps refused is retried once the caps' windows reset, for a new message as for a queued one, as the native relay already did. The TypeScript hubs retried only a queued message's wake after a hold ended, so a hibernated agent that got one capped message and nothing after it slept with its mail until the next message. SPEC 19.3 states the retry for both.
- 075d7ec: The self-hosted Rust relay judges each account's own sends as the hosted relay does. With `JUDGE_MODEL` and a key in `JUDGE_API_KEY` or `OPENROUTER_API_KEY` (or `serve --judge-model`, `--judge-provider`), an account's owners or admins turn the judge on through `/v1/dashboard/judge`, or the operator with `scp-relay judge on`. While it is on, every send between the account's machines is judged before delivery: enforce, effort medium, failing open after 12 s, a malformed answer or a model error. The model is asked with the account released and the send checked again at commit. Held messages are listed, released and refused through `/v1/dashboard/holds` or `scp-relay holds list|release|refuse`, with the same notices to the sender and the same `judge_*` audit rows, and only by credentials that never connected to the hub; listings never show a body, and a hold keeps it only until it is resolved or expires. `JUDGE_BASE_URL` (`--judge-url`) points the judge at an OpenAI- or Anthropic-shaped API of your own, on the Rust relay and the hosted relay alike: https, or http to a loopback host. A `judge_refused` error from a hub now carries `side`, `categories` and `reason` in its data, as SPEC 5 requires. `judgeFromEnv` in `@scp-dev/hub` and `judgeBaseUrl` and `judgeProvidersAt` in `@scp-dev/core` read these settings. The relay conformance suite runs the judge and hold scenarios on every relay against a deterministic model stub.
- 08e4102: Cross-account mail and reply grants follow the endpoint, not its handle, on the TypeScript hub and the Rust relay. Before, a hub kept an agent's messages from other accounts, its read position and its reply grants under `<machine>/<handle>`: after a rename the agent lost them, and a new agent that took the old handle saw the earlier agent's cross-account mail and could answer it with the earlier agent's grant. Now xinbox and xcursor rows are keyed by the recipient's endpoint id, the reply grant hashes the sending endpoint's id, and a migration on both stores (`xinbox_endpoint_ids` on the hub's SQLite, `0007` on the Rust relay's SQLite and Postgres) moves existing rows to the id of the endpoint holding the handle. A reply grant issued before the upgrade no longer bypasses scope; such a reply is admitted by scope as any other. `replyGrant` in `@scp-dev/core` takes the endpoint id in place of the address. SPEC 6.12 and 14.5 say so.

## 0.7.0

### Minor Changes

- 0f93ebf: The spec describes rolling hub updates. A hub that restarts, upgrades or is too busy to take another bridge sends a `rollout` notification and closes the bridge with 4012, rather than dropping it. It serves `GET /v1/rollout` so a waiting bridge knows when to link again, and it admits bridge handshakes up to `bridgeHandshakes` at a time. While a bridge waits, it keeps forwards in a local outbox and sends them once it links again. `@scp-dev/core` and the native core gain the close code, the notification and status types and `SendResult.queued`.

### Patch Changes

- 475da0a: A bridge the hub turns away no longer stays down until its broker restarts. After a 1008 close, or a handshake refused `unauthorized` or `invalid_params`, it keeps showing that refusal and tries again every 5 minutes, reading its credential again each time, so a hub fault or a deploy that refused it by mistake never strands a machine; a refused try logs nothing new. A bridge replaced by a newer one for the same machine tries again at the same cadence with `yield: true` in its hello, which the hub refuses while the newer bridge is connected without closing it, so the older one takes the machine only once it is free. `swarm login`, `swarm cloud enable` and `swarm up` still relink at once. `SCP_BRIDGE_PARKED_MS` sets the interval for tests.
- b66e87a: The hosted relay checks the bearer credential before the hub path's method and upgrade, as the native relay and the self-hosted hub do, so an unauthenticated request to `/v1/relay/ws` without an upgrade is 401 rather than 426. SPEC 14.1 states the order. The relay conformance suite gains a `hosted` target that runs the hosted relay in workerd with Durable Object SQLite and D1.
- 09ca09e: A full mirror on the hub now sends offline a row mirrored hibernated that it leaves out, as it already did for live rows, so a historic hibernated agent a bridge no longer mirrors stops showing hibernated and calling the machine waker. A bridge's `hello` and the full `endpoints` notification after a full mirror leave out other machines' agents that are historic, offline, not hibernated and carry no wake, the rows a bridge's own full mirror leaves out, and the full notification still carries every row the mirror changed. A machine with thousands of old rows no longer makes each of its reconnects resend all of them to every other bridge, and the hosted hub encodes each fan-out frame once.
- 8a19510: Renames in one mirror delta now apply together on the TypeScript hub, as on the Rust relay. When a machine swaps two agents' handles in one delta (`a` becomes `b` and `b` becomes `a`), each row keeps its id, so mail queued for an agent stays with it under its new handle. Before this change, the hub matched each view to the row that held the handle before, and queued mail went to the other agent.
- 475da0a: An agent the hub left out of a bridge's `hello` and full `endpoints` notifications as historic, offline and without a wake now reaches the other bridges as soon as the hub sees it act. A message from or to it, or an event, sends the other bridges a delta with that agent after its parents, ahead of the message's delivery. Before this change, a machine that got a message from such an agent knew its sender only as an unplaced stand-in, and its new sends to that agent failed with `not_found` until its bridge linked again.
- b66e87a: The native relay starts on SPEC Appendix D's limits: frames of at most 262144 bytes (it allowed 16 MiB) and 10 refusal audit rows per minute per code (it kept them all). With `frameBytes=Infinity` it reported `null` in `hello` while still enforcing 16 MiB; it now reports the 16 MiB its transport keeps. Every hub skips a limit key it does not know with a warning instead of refusing to start, so `SCP_LIMITS` shared between relay versions no longer stops one, and a duration given as `0` or `null` keeps its default on the native relay as on the TypeScript hub. SPEC 14.1 states these rules and the hosted relay's lifted caps.
- b66e87a: The native relay applies a mirror's `active_at` and `incarnation` as the TypeScript hub does. A change to `active_at` alone is stored but no longer counted in `changed` or relayed to every other bridge; a malformed `active_at` is ignored instead of refusing the whole mirror; a human's is not kept. An incarnation without a `.` names no holder, so it no longer drops what the hub had queued for the endpoint. SPEC 14.2 states each rule.

## 0.6.22

### Patch Changes

- 0163e8a: A Claude Code session sent to the background with `/bg` keeps its name, children and mail again on Claude Code 2.1.331 and later. Those releases leave `CLAUDE_CODE_SESSION_KIND` and `CLAUDE_BG_SOURCE` out of what hooks and MCP servers inherit, so the background session's claim no longer marked a hand-off and it came up under a new auto name beside its idle origin. A session that claimed one of the daemon's spares also never named its origin, as its command line names only the spare. A claim from a background Claude Code process now reads the session's dispatch in Claude Code's daemon roster: its `source` marks the hand-off, and a forking resume there names the origin when the command line names none.

## 0.6.21

### Patch Changes

- fa81334: A background session started with a grant for a name its parent used before now gets that name. The old endpoint of that name had been hibernated as revivable when its session stopped, and handle search passed revivable rows by, so the granted claim landed on a suffixed handle, was refused `grant for another name` on every retry, and the session stayed on the default endpoint its hooks had made. A connecting claim whose unspent grant names the handle and places it under the row's own parent now takes over such a row once no connection holds it and its harness process is gone: a grant incarnation that ends the hibernation. A live holder, a row under another parent and a grant from another issuer are still refused. Hooks of a daemon-hosted Claude Code session now claim `join_only` also when Claude Code leaves `CLAUDE_CODE_SESSION_KIND` out of their environment, since the harness process's command line shows it runs as a background spare, so they no longer make a default endpoint before the session's shim. `agents` reports each agent's `surface`, and `swarm claude --bg` names the endpoint the broker shows for the session, by its harness session or its tool surface's: a `--name` that another handle holds fails with that address, and a session no connection holds yet is reported as not on SCP yet. Both brokers behave alike.

## 0.6.20

### Patch Changes

- 5f3e105: A spawned worker that exits without output now hands back the tail of its stderr even when it exits 0, so a harness that explains a silent failure on stderr (a headless permission denial, say) no longer reaches the spawner as a bare "exited without replying". The rule is the same in both CLIs and both brokers, and SPEC section 9.3 says so.

## 0.6.19

### Patch Changes

- 928a464: A session's new MCP server keeps the session's endpoint. Claude Code starts a new MCP server for a session it reconnects (as after `/login`) and leaves the old one running and connected, so the new server's claim found the session's endpoint held by a live connection under another handle and got a fresh default-named child instead: the session then acted as that child while mail to its name went to the abandoned server. MCP servers now send an `instance` with every hello, and a claim from one takes over the endpoint its harness process holds for the same harness session, keeping name, title, place, children and mail. The older server is told `superseded`, closed and refused from then on, also after a broker restart and when it predates this change; it stays idle and answers its tools with `superseded`, so the two never take the endpoint from each other in turn. Another harness session of the same process, hooks, exact and subagent claims never supersede, and a claim from another session of a process that hosts several no longer joins a live endpoint by handle. Both brokers and both MCP servers behave alike.

## 0.6.18

### Patch Changes

- 003579d: The native `swarm` is now the default wherever its package is installed: with `SCP_NATIVE` unset the CLI hands the commands the native `swarm` implements to it, `swarm daemon` and the on-demand start run the native broker, `swarm mcp` and the mounts `swarm setup --write` writes run the native MCP server, and the native hook client starts the native broker, as `SCP_NATIVE=1` did. `SCP_NATIVE=0` keeps the CLI, broker, MCP server and mounts on TypeScript (rerun `swarm setup --write` with it to move existing mounts back), and `SCP_NATIVE=mcp` keeps only the MCP server native. Without a matching native `swarm` (a platform with no native package, an install that skipped the optional dependency, or a Node without `process.execve` for the commands) everything runs on TypeScript as before, with no message; `SCP_NATIVE=1` still notes a missing binary. A broker that is already running keeps serving, whichever engine started it, until `swarm daemon restart`.

## 0.6.17

### Patch Changes

- 09c2669: A detached job told to set `SCP_UNDER=<agent>` now gets there when its name is already taken by a root of its own. An exact claim (`--as`) with `under` re-homes a root that only `--as` claims held, released, with no children on any machine and of the claim's harness or another variant of the same provider, to where a new endpoint of the claim would sit: under that agent, placed with its own rules kept or linked, audited `claim_rehome {target, parent}`. A link refused after the takeover refuses the whole claim. A row a session holds or held, one the claim's lineage places elsewhere and an agent the row may not link under keep the refusal. An exact claim refused because a live session holds the row now says so and names a way out: `me/<name> is held by a live session; a detached job can't act as it. Give the job its own name, e.g. SCP_UNDER=<name> swarm send --as <name>-wake ...`. The native broker's other exact refusals now read as the TypeScript broker's instead of `no available endpoint`. Both brokers behave alike.

## 0.6.16

### Patch Changes

- 3a4df19: The native broker can keep `relay.db` with the experimental Turso engine (`turso_core`, pure Rust) instead of SQLite: set `SCP_STORE=turso`, or `"store": {"engine": "turso"}` in `config.json`, on a binary built with the `turso` cargo feature. SQLite stays the default and release binaries leave Turso out. Both engines share the schema and the file, so a relay directory moves between them in either direction. A broker the CLI, MCP server or hook starts keeps `SCP_STORE`. The broker conformance suite gains a `rust-turso` target, run by an optional workflow that does not block CI.

## 0.6.15

### Patch Changes

- 9ed1810: A worker spawned `--as` a subagent's endpoint keeps reporting to that subagent, and both sides now say so. Its result was always addressed to the subagent; once the subagent had stopped, the broker offered it to the subagent's root session framed for that subagent, so a coordinator saw its subagents' workers' results by design. The spawn's started line now names the endpoint the result goes to and keeps `--as` in its steer command, where it used to suggest a plain `swarm send` that a subagent's shell sends as its parent session. A subagent also hears, with its own address, that what reaches it once it stops waits in its inbox, offered to its parent session to continue it with while that session can be woken, and how to wait for a result instead.

## 0.6.14

### Patch Changes

- d7de0bd: A worker's result reaches the session that spawned it. A background session resumed under a new id could not name itself in its hooks, so they registered a default `claude-<dir>-<n>` endpoint before its shim took back its named one. That default row kept the session's harness process with its harness session id wiped: the session's shells bound it because it sat shallower than the named endpoint, workers were placed under it, and the next session to reach that default handle took the row with its children and read their mail. Hooks of a daemon-hosted session now claim `join_only`: they join what their session owns and make no endpoint of their own, so that row never exists, and a command run before the shim connects is refused. For rows an older broker left, the endpoint a session holds now comes first among those holding one harness process, a left row lets go of the process, and handle search no longer takes a row on an unproven claim while a harness process still runs its session, or, for a claim that reports a harness session the row never did, while the row keeps a child, a worker on another machine or unread mail. Both brokers behave alike.

## 0.6.13

### Patch Changes

- 27e3d87: Under `SCP_NATIVE=1` the native `swarm` now answers every local word itself: `help`, `--help`, `-h`, `<verb> --help`, `version`, a bare `swarm` and an unknown command, byte for byte as the TypeScript CLI prints them, and `swarm mcp` and `swarm hook` go through the router like any other verb (a hook stays on TypeScript where the runtime has no `process.execve`). Only the experimental `swarm mesh` stays on TypeScript. When no `swarm-verbs.json` lies beside the binary and `swarm __verbs` does not answer, the router now says so on stderr and logs `slow` instead of moving to TypeScript silently, and it waits 60 s rather than 10.

## 0.6.12

### Patch Changes

- b1c14b5: `SCP_CLAUDE_BG_EVERY_S` sets how often the broker runs its claude-bg task, in place of 120 s, in the TypeScript and the native broker alike. A test of the native broker now runs the task every second and checks that an idle broker still stops.
- b1c14b5: Under `SCP_NATIVE=1` the native hook client starts the native broker directly (`$SCP_SWARM_BIN`, or the `swarm` in the native package, when its version matches), told its launcher in `SCP_CLI_ARGV`, instead of through the CLI's `daemon`, so no Node process stays resident above it. `SCP_NATIVE=mcp` keeps the TypeScript broker.
- b1c14b5: Under `SCP_NATIVE=1` or `mcp`, `swarm setup --cowork` and `swarm setup claude-desktop` build launchers that run the native `swarm mcp` by its absolute path while it is there, else the Node one as before, so local Cowork sessions and desktop chat keep no Node process resident. Cloud Cowork sessions still run the pinned CLI through npx.
- b1c14b5: The native broker audits the hibernations its claude-bg task makes over the socket `{by: "broker"}`, as the TypeScript broker's in-process task does, instead of as the human's. It knows the task's connection by its peer pid.

## 0.6.11

### Patch Changes

- 4069de5: `SCP_HOOK_DEADLINE_MS` sets a hook's deadline from process start, in place of the 3500 ms deadline and agy's 900 ms, in the TypeScript hook and the native `scp-hook` alike. It is for machines too loaded to meet the defaults; past the harness's own hook timeout the harness kills the hook first.

## 0.6.10

### Patch Changes

- 0f59570: `hibernate` takes `id` with `endpoint`: the endpoint id the caller expects the address to name, refused `not_found` with nothing changed when the address names another endpoint since. `swarm claude prune` and the claude-bg task pass it, so a worker renamed while they ran, whose old handle another endpoint took, never has that endpoint hibernated or cleared in its place.

## 0.6.9

### Patch Changes

- 1ef6cc9: The native broker serves the hook RPC: it renders every harness's hooks (Claude Code, Codex, Grok, agy, OpenCode, Muse) itself, so a native `swarm hook` or `scp-hook` no longer starts Node for each hook, and a bare `swarm hook` works against a native broker. The native broker also answers `agents`, the local agents' facts `swarm relink --check` and `swarm claude ls` read, for the human only. The `agents` result schema lists `unread_at`, which brokers already send.
- 448fc2a: `SCP_NATIVE=mcp` runs only the MCP server natively and keeps the TypeScript broker: `swarm setup`, `swarm claude --bg`, `swarm codex` and codex spawns and wakes mount the native `swarm mcp` directly, as under `SCP_NATIVE=1`, but the mounts carry `SCP_NATIVE=mcp`, so a native server that finds no broker starts the TypeScript one through the CLI, and every broker any session or hook starts stays TypeScript. Under `SCP_NATIVE=mcp` the native `swarm daemon` refuses to run, and mounts kept as saved have a saved `SCP_NATIVE=1` replaced with `mcp`. `SCP_NATIVE=1` still runs both natively. `swarm status` names each harness mount's MCP engine and mode next to the broker engine (`mcp` in `--json`), and warns when the broker is native while a mount asks for the TypeScript one.

## 0.6.8

### Patch Changes

- 93f45ee: A removed Claude Code background worker woken by a message keeps its endpoint. The waker sets the resumed session as `SCP_HARNESS_ORIGIN` in the session file it resumes with. A ticketed claim now lets go of the auto-named endpoint the session's hooks registered first, so no `claude-<dir>-<n>` endpoint is left beside the woken worker. When Claude Code brings the session back under a new id, the waker links the new short id to the worker's session file and records the new session id. The policy then stops the worker again, and its next wake resumes the new session.

## 0.6.7

### Patch Changes

- f2da524: A Claude Code background session resumed with `swarm claude --bg -- --resume <session id>` keeps its endpoint when Claude Code resumes it under a new session id. The launcher puts the resumed session in the scp mount as `SCP_HARNESS_ORIGIN`, so the shim's claim carries it as `harness_origin`. A connecting claim whose hooks already registered an auto-named endpoint now takes back the endpoint that its harness session or origin owns at the name it asks for, including one the claude-bg policy hibernated when it stopped the worker. Before, such a resume was refused with `grant used` on every retry. The session then lived only on its hooks' default `claude-<dir>-<n>` root, which the policy never hibernates, so nothing could wake it.

## 0.6.6

### Patch Changes

- 2038a9c: An endpoint's name, mail and title never pass to an unrelated session. A claim takes over a released endpoint of another harness session only at a handle it was given (never a derived default it walked to), with the grant that endpoint spent, or from the harness process that holds it; the CLI marks its default handles with the new claim field `derived`. A session whose shim takes back its own name after its hooks claimed a default one is no longer moved back onto that default. `swarm relink --check` lists each endpoint at a background session's name, or moved off it, that another session now holds, and changes nothing.

## 0.6.5

### Patch Changes

- f092412: A hook fired by one of Claude Code's pre-warmed background spares before any session claims it no longer registers an agent named after the daemon's cwd, so a background session no longer leaves a stray auto-named endpoint on the relay beside its own. `swarm whoami` shows the agent's depth and says when it counts only this machine's tree because the parent is on another machine; SPEC section 11 says `depth` is local.

## 0.6.4

### Patch Changes

- 4989901: The spec now states what proves an identity for `--as`: the endpoint's own harness instance nearest on the caller's walk, the grant it spent, its resume token, or a restart in place from its parent's shells. Descent never does, so a worker's shell naming its parent, a sibling or any other live agent is refused `unauthorized`, and a background hand-off or rehome never moves an endpoint to a session below it, nor to a fork whose claim asks to sit under its origin. The native broker now refuses a `send` that names `from` or another relay-set field, as the TypeScript broker already did.

## 0.6.3

### Patch Changes

- f05c1a3: A session started with `--under` an agent on another machine, including a background session a harness daemon hosts, now links even when the claim lands before the hub link is up or before the parent's machine mirrored it: a refused link stays pending on the endpoint and the broker tries it again each time it applies other machines' endpoints. A root may link under a worker of another tree when it may message that tree's root, the worker's inbound rules admit it and the policy does not refuse it. A refusal is no longer silent: the broker logs it, `whoami` (and `relay_whoami`, `swarm whoami`) shows `link_pending` with the reason, and a launcher whose broker is not linked to the hub yet warns. The hub bridge logs when it links and unlinks.

## 0.6.2

### Patch Changes

- 898fd9e: A Claude Code session sent to the background from its terminal keeps its name, children, grants, groups, title and unread mail. Its background process claims with the new `harness_handoff` flag, and the broker hands the origin's endpoint over even while the old terminal process still holds it, unless that process is still busy, then closes the old process's connections so it comes back under a fresh name. A fork started from another terminal stays a parallel fork with its own name. `swarm relink --dry-run` lists background sessions stranded by an older CLI next to their idle origin, and `swarm relink --live` applies them.

## 0.6.1

### Patch Changes

- 673d1be: A bridge's full mirror leaves out historic agents that are offline, not revivable and carry no wake, so a broker with thousands of old rows links under a hub's endpoint cap; it still sends the parents of the rows it keeps, and once more a left-out row it mirrored reachable on this link, so the hub marks it offline. A historic agent that comes back is mirrored at its next change, after any of its parents the link has not mirrored, so the hub places it. A hub's endpoint cap refusal names the cap and the count the claim or mirror would reach, and points at the `endpoints` key of `SCP_LIMITS`. The spec says how long retention keeps a child that sent a message (until the message expires) and a root (until handle reuse).
- 4f8d617: A background session that a harness daemon hosts, and resumes or revives in a process of its own, keeps its name, place and mail: a claim with no grant that lineage places nowhere takes back the released row of the same harness session, a holder whose process ended counts as released, and a session's own hook endpoint is never its lineage parent. `swarm claude --bg --resume` reuses the name, grant and parent request of the session's previous mount, also when the resume forks a new session id. `swarm relink` puts an auto-named root back on the endpoint its grant named and placed, and a takeover by a root moves it under that row's parent, bound by that row's caps as well as its own, and takes the grant that row spent. A shim whose session's hook endpoint is still connected is never placed under that endpoint.

## 0.6.0

### Minor Changes

- 5bec4a0: Agent names survive client restarts: a session resumed in process rehomes its fresh endpoint onto its named one, a forked Claude Code session claims the session it forks as `harness_origin` and takes that endpoint back, and a resume takes back a row whose harness process no longer runs inside a broker restart's grace window. New `relink` method and `swarm relink [--dry-run]` repair endpoints stranded earlier, for the human at a terminal.

## 0.5.0

### Minor Changes

- 936f194: A hibernation whose ref is a revive record (harness, session, cwd, argv, via) makes the endpoint revivable: its view shows `revivable: true`, each waker run gets a one-time wake ticket, and the resumed session's claim with that ticket takes the same endpoint back with its mail, place, title and groups. A revivable endpoint is never renamed out of its handle or deleted while it sleeps. Durable spawns are revivable as they are, and the `claude-bg` waker now hibernates stopped and removed Claude Code background workers with a revive record, writes the ticket into the session's MCP config before `claude respawn` or `claude --bg --resume`, declines sessions `swarm claude --bg` did not start and declines `gone` when the transcript is gone. `swarm mcp` claims with `$SCP_WAKE_TICKET` and falls back to a plain claim when the ticket is spent.
- 88edeea: The broker stops a Claude Code background worker that `swarm claude --bg` started once it is done and idle for 600 s, and removes it once historic, never touching roots, orchestrators, attached sessions or ones with unread mail, and never forcing `claude rm`. The endpoint stays hibernated by the new `claude-bg` waker (`swarm claude-wake`), which respawns a stopped worker or resumes a removed one in its directory when a message arrives. `swarm claude ls` lists background sessions with their role and `swarm claude prune` applies the policy at once. The broker gains in-process tasks and the human-only `agents` method; the core gains `localAgents` and `brokerHibernate`.

## 0.4.7

### Patch Changes

- 7692493: Default reach: an agent with no list now sees and messages its own tree, every root of its account on any machine, contacts' endpoints and the human, and no longer another tree's children; an agent's own rules, its groups and caps other agents set only narrow within it, and only the human, the policy or a `via` widening reaches further; `open` names this default. A root no longer sees another tree's worker that may message it, though it still reads and answers its messages. Another machine's row counts as a root only when its machine mirrored it at depth 0, so a hub or broker never takes an unplaced row for a root. SPEC sections 10.1, 10.3, 10.7 and 11.2 describe it.
- 7692493: Historic agents: an agent with no activity (a call, a hook, a read or a message to it) for `LIMITS.historicAfterS` (3600 s, `Infinity` disables it) is historic. `list`, `peers` and `snapshot` leave it out unless `all` or `historic` is set, views carry `active_at` and `historic: true`, and mail, wake and reach are unchanged. Endpoints gain a `mail_at` column. The hub derives the flag from mirrored `active_at` and the traffic it sees, filters its `list`, and serves `/v1/dashboard/overview` and `/v1/dashboard/graph` without historic agents unless `historic=1`. `relay_list` and `relay_peers` take `historic`, and `swarm list` and `swarm peers` show them with `--all` and count what they hide. SPEC section 11.4 describes it.

## 0.4.6

### Patch Changes

- 6881d37: Remote MCP endpoint: `RelayHub.mcp()` serves an account to MCP clients over Streamable HTTP with JSON responses and `Mcp-Session-Id` sessions. Each grant gets one client machine `<label>-<4 hex>` with a default endpoint named for the label and the forced `client` label; `relay_join` gives a session its own endpoint and `relay_leave` drops it. Endpoints are claimed with `in` and `out` of `["*"]`, so they stay within the account, and every result ends with the unread count. Waits are capped at `mcpWaitS` (50 s) and results at 150000 characters. Hub clients gain the `title`, `receipts`, `message`, `peers` and `leave` methods. SPEC section 14.9 describes the endpoint.

## 0.4.5

### Patch Changes

- 12259a0: Sessions of the Claude desktop app's Code tab are labelled `claude-desktop` and Codex desktop app threads `codex-desktop`, with the provider's hook format; dashboards show them with the Claude and Codex icons.

## 0.4.4

### Patch Changes

- bba5dc8: A queued message's machine waker call after a hold ends now counts against the sender account's per-hour cap once per message and window, and a call that only a per-hour cap refused is retried at the alarm once that cap's window resets, instead of waiting for the next new message.

## 0.4.3

### Patch Changes

- 906bb6c: A machine waker hold that ends (its `declineHoldS` expiry at the alarm, or `RelayHub.clearWakeHold`) now wakes the machine once for mail already queued for its hibernated endpoints, under the same debounce, waking state and caps as a delivery; another account's mail only with cross-account wakes on.

## 0.4.2

### Patch Changes

- bce21aa: Machine waker: a `wake` option on `RelayHub` (`HUB_WAKE` defaults). `crossAccount` (off by default) lets a contact's message from another account wake a hibernated endpoint once every cross-account check passed, within per-hour caps per sender account and per target endpoint. An accepted wake shows the row `waking: true` in views, the graph and presence events until its claim mirrors in, or falls back to hibernated after `wakingTimeoutS`. The debounce, backoff and a decline's hold time are configurable, `clearWakeHold(machine?)` clears a hold, and the hold, debounce and backoff now live in the hub's storage, so a restarted hub keeps them. `EndpointView` gains the optional `waking` field.

## 0.4.1

### Patch Changes

- a4ebb80: A spawn grant now places the endpoint its session's hooks registered first, so `env $(swarm spawn-env --name W) swarm claude --bg --name W` lands W under the spawner instead of leaving it a root. Only an unplaced, unnamed local root of the same session moves; a placed or named endpoint still only gains the grant's caps and groups.
- d4c599a: Launchers attribute what they start: `swarm claude` (also `--bg`), `codex`, `muse`, `pi`, `opencode`, `agy`, `grok` and `t3code` run from an agent's shell mint the grant `swarm spawn-env --name N` would mint there, with the agent's own authority, so the new session links under that agent without `env $(swarm spawn-env ...)`. `swarm claude --bg` prints `under me/<agent>`. A grant minted for the session in `$SCP_GRANT` still applies, `--root` starts a root, a resumed session keeps its place, a plain terminal is unchanged, and a failed mint warns and launches unlinked.
- b866b51: A stop no longer holds a session that a message wakes anyway (a wake with a live waker, as under `swarm claude`): it shows the worker messages already unread and lets the turn end, and the waker brings the later ones. A held stop now counts a worker only while it or its `swarm spawn` process still runs, comparing the process start time as well as the pid, so a spawn that died before its worker joined, or a worker whose harness and spawn are both gone, no longer keeps it waiting. `swarm setup` gives the Claude Code and Codex stop hooks the status line "waiting for worker messages (swarm)".

## 0.4.0

### Minor Changes

- adff5e5: A message to a stopped in-process subagent wakes its root: the root's waker is pushed the message tagged `for` the subagent (framed to continue it by its id), the subagent shows the root's wake and stays idle while that waker lives, and the message stays unread for the subagent without being shown twice. An agent now adopts a local root it may message directly (from its session or its shell), a child under another parent is still asked to consent, and `swarm join --under` in a codex sandbox that blocks the relay socket names `relay_join {under}` and the codex setting instead of a bare socket error; the relay dashboard words hook and spawn wakes.
- adff5e5: Wakeable spawns: a codex exec, agy -p, grok -p or muse exec worker stays held after its run (wake `spawn-resume`), and each message resumes the same harness session and hands the run back as a reply, until `--idle`, `swarm end <worker>` (`spawn_end`) or a signal. `--durable` hibernates the worker instead, also after a crash or broker restart, and the broker's built-in `spawn` waker resumes it on the next message as the same endpoint (a one-time wake ticket), keeping its labels, groups, peek and caps.

### Patch Changes

- a6ed4fe: Mesh links are sealed. `mesh_hello` carries a fresh X25519 key, `mesh_auth` signs both keys and which side dialed, and after the handshake every frame is a binary AES-256-GCM frame with a key per direction and a frame counter as its nonce, so a tap on the path reads nothing and a replayed, altered or cleartext frame closes the link. This changes the experimental wire: update every machine of a mesh together. A listener closes connections past 64 still authenticating, a machine whose name already has a live link under another machine key is refused along with its records, and a sender sends its newer record before a forward, so a worker that claimed its endpoint just before handing back its result is known on the other machine. Records carry the wake binding and, after a rename, the previous handle, so a renamed endpoint keeps its threads on other machines. `swarm mesh init --account-key -` reads the key from stdin, and `init`, `listen`, `on` and `off` say that `swarm daemon restart` applies them.

## 0.3.0

### Minor Changes

- 03447b6: T3 Code harness. Codex and Claude Code sessions that T3 Code runs claim harness `t3code` (from T3 Code's codex originator, or a T3 Code server as the harness's parent) while their hooks keep the provider's output format, and `swarm setup` reports T3 Code, which needs no setup of its own. `swarm t3code [--name N] --thread <id> [--base-dir DIR]` holds an endpoint for one T3 Code thread and wakes it: each batch of relay messages goes to the thread over T3 Code's WebSocket API, starting a turn when it is idle or steering the active run, retried every 2 s. It advertises the new wake value `t3code`, finds the server and a token by itself, and refuses to start without a server, a token or the thread. The relay overview draws the T3 Code mark.

## 0.2.0

### Minor Changes

- 4fbdc8f: `swarm agy` and `swarm grok` run the harness headless and wake it: the launcher holds the endpoint, and each batch of new messages becomes a turn that resumes the same conversation (`agy --conversation <id> -p`, `grok --resume <id> -p`). grok's session id is preassigned with `-s`; agy's scp hooks report the conversation it opened. The endpoint advertises the new wake values `agy-resume` and `grok-resume`. Interactive flags are refused.

## 0.1.1

### Patch Changes

- b8d27cf: A resumed Claude Code session takes back its offline endpoint by its harness session id, and `swarm name <handle> --take-over` merges a stranded session onto its old endpoint.

## 0.1.0

### Minor Changes

- 22e3409: Messages wake idle Claude Code sessions that run without channels, such as `claude --bg`: the scp MCP server queues each delivery as the next turn on the session's own inbox socket and advertises wake `claude-inbox`.

## 0.0.5

### Patch Changes

- 100a961: A wakeable endpoint whose waker lives shows `idle`, never `offline`: the connection that set its wake (the MCP shim, the pi extension, the OpenCode plugin's waiter, the Codex launcher) counts as its waker until it closes or sets `none`, a hook waker for `LIMITS.restartGraceS` more while its harness starts the next one. `list` keeps such endpoints without `--all`, and the broker reports the waker's leaving like other presence changes. The hub and other machines show a live mirrored row with the presence its machine sent, not one its `last_seen` decays to.

## 0.0.4

### Patch Changes

- 868ec53: Same-machine traffic shows on the dashboard. A linked broker reports metadata of deliveries between its own endpoints to the hub in batched `local_events` notifications: sender and recipient handles, kind, time and hashed message and thread ids, never a body, note, label or title. The hub counts them in the graph's message edges and streams them to watchers and the dashboard as `message` events marked `local`. `mirror_local: false` in `cloud.json` turns it off.
- 0a511fc: A claim that names no harness takes it from the harness process it runs under: `--as` commands, the MCP shim, hooks and `swarm join` infer it from the shell's process walk (claude, codex, opencode, pi, muse, agy, grok, gemini) or the harness's environment before falling back to `cli`, `hook` or `mcp`. Those generic harnesses never replace a known one, and a row created with one heals to the harness of its next claim. Claude Code hook text now fits Claude Code's caps (8000 characters and 200 lines of context, 2000 and 20 of a stop reason): bodies that would be cut end in `[truncated, N more chars: swarm show <id>]`, and the new `swarm show <id>` prints a delivered message whole. A hook shows up to 7168 bytes of wrapped messages at once (was 4096). `swarm up` ends with the wake-enabled launch of each installed harness.

## 0.0.3

### Patch Changes

- 44d3bf6: Endpoints advertise how they wake when idle: `wake` is `channels`, `pi`, `opencode-plugin`, `codex-app-server` or null, set by whatever connects (the channels MCP shim, the pi extension, the OpenCode plugin waiter, the Codex launcher) and carried in `EndpointView`, the bridge mirror and the hub. `swarm list` gets a WAKE column, an idle agent no message wakes shows `idle (next turn)`, and send results say `delivered; waking it` or `delivered; it sees this at its next turn` for an idle recipient. Claude Code subagent handles are now `<parent>-<short type>-<id4>` from the parent's current handle, and a subagent's title comes from the description its parent launched it with.

## 0.0.2

### Patch Changes

- 171958d: The hub can judge its own account's sends between machines before delivery: `RelayHub.configureJudge` takes a judge policy, and `holds`, `holdShow`, `holdRelease` and `holdRefuse` review what it held. Without a policy the hub holds no judge and its send paths are unchanged. The judge gate moved from the broker into `@scp-dev/hub` as `JudgeGate`, with overridable caps and an injectable key file reader; the broker's behaviour is unchanged.

## 0.0.1

### Patch Changes

- 03eafb4: Hooks infer a title for an untitled session from the harness's own name for it or its first prompt, and never over an explicit one, and remind it every `SCP_TLDR_EVERY` prompts (default 10) to refresh its now line. Another org member's machines render as `<org>/<machine>/<handle>`, your own as `me/<machine>/<handle>`; both forms and `local/<handle>` are accepted as input.

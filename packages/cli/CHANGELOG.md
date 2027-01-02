# @scp-dev/cli

## 2.3.1

### Patch Changes

- 99cb5f4: On Windows, hook events now keep the session's transcript and working directory for drive-letter paths, installed hooks are recognised even if Node's program name differs in case, and a whole drive cannot be used as an attachment folder. Nothing changes on macOS or Linux.
- 4a0d3b1: The new scp-pipe crate holds an owner-only named pipe transport for Windows: the state folder, the run lock, the discovery records, the listener and the client. Nothing uses it yet, so CLI behavior is unchanged.
- Updated dependencies [99cb5f4]
  - @scp-dev/core@0.27.1
  - @scp-dev/broker@0.19.8
  - @scp-dev/hub@0.20.8
  - @scp-dev/mcp@0.8.1

## 2.3.0

### Minor Changes

- 13c4ce8: Code mode gives short codes to Claude Code sessions and workers started with `swarm spawn`. Codex and other harnesses keep folder names for now because the broker cannot yet reclaim their resumed sessions by session ID in every setup. Claude Code gets a code like `claude-3fa9c2` when swarm's hooks are in its settings. Otherwise it normally keeps the folder name. On a fresh machine, `swarm up` and `swarm setup --write` install those hooks and select code mode. Only setup takes `--no-hooks`, which skips hook installation.

  Existing installs keep folder names like `claude-fern`, as do fresh installs in CI or with `swarm up --token`. Run `swarm setup --handles code --write` to switch or `swarm setup --handles folder --write` to switch back. Switching itself renames nothing. After a switch back to `folder`, a resumed Claude Code session normally takes its folder name again, with a suffix if the name is taken, when its hook claims before its MCP server. It keeps its mail. Mail sent to the old code after that fails with `not_found`, which can list the new name.

  In code mode, local and remote `swarm spawn` use six hex digits for unnamed workers of every harness. A Claude Code handle can change once at startup if a hook and the MCP server race or the MCP server is still an older version (2.2.6 or earlier). A session that already has two rows after a system time zone change followed by `/clear` (this also happens with folder names, where both rows keep their names) gets a new code for its second row when its MCP server restarts, and mail sent before that is kept. Mail sent before the rename is still delivered. A later send to the old name fails with `not_found`. Clients offering `agent_search` see up to three closest reachable matches. The new name appears only if it ranks among them. The broker counts distinct matching tokens and breaks ties by presence, address and id.

  A broker from an older version (2.2.6 or earlier) that is still running can give hooks folder names until it is restarted. If a hook times out, the start reminder may be missing. In code mode, a late claim followed by 30 minutes of silence can leave the session with a second row when a hook runs again.

### Patch Changes

- 5f2e608: Side chats about an objective now pass the question to the agent's harness as labelled text, so a question that begins with a dash can no longer be read as a command-line option of the harness.
- Updated dependencies [13c4ce8]
  - @scp-dev/core@0.27.0
  - @scp-dev/mcp@0.8.0
  - @scp-dev/broker@0.19.7
  - @scp-dev/hub@0.20.7

## 2.2.6

### Patch Changes

- c1d97bd: An agent without a title now shows as its harness and code, "Claude 3fa9c2" for `claude-3fa9c2`, where its title would show. This is for display only: the title stays null in JSON output and no handle changes. It applies to a handle made of a known harness name, a hyphen, and six lowercase hex characters with at least one digit and one letter, with or without the `-2` to `-999` a taken handle gets. Only the handle counts, so an agent whose folder or chosen name gives such a handle shows the label too.
- aac4513: Right after a broker starts, while its hub is refusing links for an update, a message addressed with the full `<account>/<machine>/<agent>` form is now refused with `unavailable` instead of queued. Send it again when the link is up.

  After each start a broker learns the name of its own account from the hub, so until it had linked it took such an address for another account's, also when the account was your own. Until now it queued the message and delivered it once the link was up, without the judge you configured and without this machine's policy rules. In `shadow` mode nothing was recorded. This applied to both brokers, to sends, replies and asks, by agents and by you. A recipient's own `in` rule still applied: the hub refused the message when the link was up, and the sender was told.

  - **You are affected** if your broker is linked to a hub and was started while that hub was refusing links for an update.
  - **What it costs:** in that time a message to a contact's agent, which was queued before, is refused as well.
  - **What stays:** shorter addresses such as `laptop/worker` work as before in that time. Once the broker has linked, every address is queued during an update as before.
  - A held message with a full address that you release in that time stays held. Release it again when the link is up. Until now, if the address was an agent's on the same machine, the message was marked as released and never delivered.

- 5f063d6: The TypeScript broker matches `machine:<name>` selectors in policy rules and judge boundaries against the agents of your other machines, as the native broker does and the spec says. Judge boundaries across trees take those agents in too. That broker runs when `SCP_NATIVE` is `0` or `mcp`, or when no native build matches your computer. Until now a rule's `match`, `send_to` or `accept_from`, or a judge boundary, that named another machine matched none of its agents there, so upgrading changes what these rules do. A `send_to` or `accept_from` list that names another machine starts to admit its agents and human: messages that only this stopped go through, and with `send_to` the agents and human that the rule's agent may now message appear in its list, subject to the usual visibility filters. A rule that matches another machine (`match: machine:<name>`) starts to apply its `send_to` and `accept_from` to that machine's agents: messages those lists do not admit no longer go through, and with `accept_from` that machine's agents and human disappear from the lists of agents that may no longer message them. A judge boundary with another machine as `to` starts to judge messages to its agents and human. A judge boundary with `across: "tree"` starts to judge your agents' messages to agents and humans on your other machines. In a mesh, which runs only from a source checkout, messages from another machine's agents are judged too: under a boundary with that machine as `from`, and, when addressed to a local agent, under one with `across: "tree"`. Each message a boundary takes in can mean a call to the judge model, and in `enforce` mode it may be held or refused. Rule `scope` lists and agents' own `in` and `out` rules already matched other machines. Only installs with a hand-written selector for another machine or an `across: "tree"` boundary change: `swarm setup`, `swarm spawn` and the defaults write none.
- Updated dependencies [c1d97bd]
- Updated dependencies [aac4513]
  - @scp-dev/core@0.26.6
  - @scp-dev/mcp@0.7.9
  - @scp-dev/hub@0.20.6
  - @scp-dev/broker@0.19.6

## 2.2.5

### Patch Changes

- cde4c3f: The native broker now applies the policy's judge boundaries to a message to any agent or human of your own account, however the sender writes the address, once the broker has linked to the hub since it started. Until now, on a broker linked to a hub, a message skipped the judge when its address began with your account or with a machine's name, such as `acme/laptop/worker`, `laptop/worker` or `acme/worker`. The broker took it for a message to another account, which is the hub's to judge. This left out messages to your other machines. It also left out messages between two agents on the same machine, so an agent could avoid the judge by the way it wrote an address. The TypeScript broker applied its boundaries to all of these.

  You are affected if you use the native broker (the default since 1.8.0, opt-in since 0.19.0), your policy configures a judge, and the broker is linked to a hub. After the upgrade these messages are judged like the others: they use your judge model, if you configured one, and count towards the judge budget, and in `enforce` mode they can be held, redacted or refused.

  In `enforce` mode each message that skipped the judge left a `judge_skipped` row in the audit log, which keeps rows for 30 days. `swarm log --judge --limit 1000` shows the newest 1,000 judge rows. A `judge_skipped` row with the reason `other_account_judged_by_hub` has the sender, a hash of the body and the addresses as written. An address with three parts that starts with another account was skipped rightly. A message to any other address there should have been checked against your boundaries, unless the send was refused, for example because the address does not exist: that left such a row too. In `shadow` mode no judge row was recorded for these messages.

- 16aa72f: The native broker applies `machine:<name>` selectors to this machine's own agents, as the TypeScript broker does and the spec says. Until now such a selector matched none of them, so upgrading changes what these rules do on the native broker, the default one. A rule that blocks this machine's agents starts to block. A rule that allows sending to this machine, or only this machine's agents to send, starts to allow, so agents that could not be reached become reachable. A judge boundary that names this machine starts to judge its agents' messages. This covers the policy file (rules, scopes, groups and judge boundaries) and agents' own `in` and `out` rules, also those of agents on your other machines. Which name counts matters for rules that allow and for rules that block. When a hub link is configured it is the machine's name in that configuration, whether or not the broker is connected or signed in. Otherwise it is the short hostname, lowercased. Only installs with a hand-written `machine:` selector change: `swarm setup`, `swarm spawn` and the defaults write none.
- 3d84683: Placement errors for exact claims can now name the agent the shell runs under or say that it runs under no agent.
- d1272ce: No change for users of 2.2.4: a change to the `machine` label of a linked native broker's agents, which no release contained, was taken back out before release. It will return with a notice for the policy rules it affects.
- Updated dependencies [3d84683]
  - @scp-dev/core@0.26.5
  - @scp-dev/broker@0.19.5
  - @scp-dev/hub@0.20.5
  - @scp-dev/mcp@0.7.8

## 2.2.4

### Patch Changes

- Updated dependencies [c781a6e]
  - @scp-dev/core@0.26.4
  - @scp-dev/hub@0.20.4
  - @scp-dev/broker@0.19.4
  - @scp-dev/mcp@0.7.7

## 2.2.3

### Patch Changes

- 4903412: The native broker now finds the human endpoint by its handle when it picks the view of a human without a terminal or an observer, and renders local addresses by the same handle rule as the TypeScript broker, so a retired human endpoint left by an earlier hub link renders as `local/_gone_<id>` instead of `local/`.
- dc92468: fix a client timeout on the native broker's first start with a large store that has never been swept.
- fed3b2e: keep contact sender IDs stable across bridge reconnects and clean up retired human and system proxies under the same retention rules as retired agents.
- f823174: show where the Codex hook trust check timed out and whether setup wrote the expected entry when a harness listing times out.
- 9878c19: On Windows, swarm now finds harnesses in PATH and PATHEXT order and runs npm-installed commands directly through Node or their native executable. Setup also records the paths needed to run an npm-installed swarm from desktop apps.
- Updated dependencies [4903412]
- Updated dependencies [fed3b2e]
  - @scp-dev/core@0.26.3
  - @scp-dev/broker@0.19.3
  - @scp-dev/hub@0.20.3
  - @scp-dev/mcp@0.7.6

## 2.2.2

### Patch Changes

- 4cb5759: Use `swarm find <words...>` or the `query` parameter of local `relay_list` to find agents by handle, address, title, current step, directory or harness. When a direct send or ask returns `not_found`, the broker can suggest up to three reachable agents. Session guidance now asks agents to put their objective in the title and their current step in the now line.
- cbceb3d: `swarm status` shows how many hooks were answered late or abandoned since broker start. Bridge logs include UTC timestamps, and the native broker reports who held the core for two seconds or more and for how long.
- b48d83a: The native broker uses a new index to find mirrored endpoints. On large stores, this reduces how much data the bridge reads from disk during each reconciliation tick when the store's pages are uncached.
- f01ba8a: `status` and `relay_list` now flag a local agent whose mail nothing will push: `no_push` when no waker, wake or connection will show new mail before its next prompt, `possible_split` when its hook and its MCP server look like two halves of one session, and `unattended` when unread mail waits on a session no hook has owned for over an hour. Each note names the manual remedy. The native broker now counts a stopped hook as wakeable only when the stopping endpoint has a live waker of its own, as the TypeScript broker does.
- c36725e: The native broker returns `unavailable` without delivering an Objectives ask when the provider omits the target or sends an empty target. Releasing a held ask uses the saved target if the inline record lacks one. Releasing a held ask that an earlier version saved without a target now succeeds instead of failing.
- 96aa4df: The native broker waits up to 250 ms for an Objectives provider to register a new ask or a released hold. Registration continues in the background, and the broker keeps replies queued until registration finishes.
- 98b9576: The subagent intro now says that the relay MCP tools act as the parent and that a subagent reads its own mail with `swarm --as <handle> inbox`.
- a9e89d3: The experimental Turso store no longer reuses cached `PRAGMA` results after a schema change. Release builds do not include Turso.
- 473094f: Fix executable discovery on Windows by respecting the native PATH delimiter and finding `.exe` executables without an explicit extension.
- Updated dependencies [4cb5759]
- Updated dependencies [cbceb3d]
- Updated dependencies [f01ba8a]
  - @scp-dev/core@0.26.2
  - @scp-dev/broker@0.19.2
  - @scp-dev/hub@0.20.2
  - @scp-dev/mcp@0.7.5

## 2.2.1

### Patch Changes

- 48995d6: Preserve Codex hook positions during setup, installation and undo, and warn when new or changed hooks need approval.
  An edit rewrites the file as standard JSON with two-space indentation and numbers in JavaScript form, while a no-op leaves it untouched.
- dc321b0: Warn during setup and status when Codex skips swarm hooks that still need approval.
- 19b8b94: Read Codex hook trust when the Codex home is a symbolic link instead of reporting an ambiguous hooks.json path.
- 1db5425: `swarm status`, `swarm list` and `relay_list` show which local agents have called a relay tool without reporting a swarm hook. The note clears as soon as a hook reports.
- a0cb7e5: Native hook connection retries now stop exactly one second before the hook deadline even when the clock ticks during the calculation.
- 2deab2b: When a hub asks a bridge to try again later (1013), the broker waits at least 30 seconds before reconnecting and honors longer retry hints from that connection. Cloud status shows when it will try again. An explicit relink still connects immediately.
- 49ba20c: `swarm setup --undo --write` now removes Kimi's `mcp.json` and `config.toml` when setup created them and undo leaves them empty.
- 766566c: Prevent MCP signal and handshake pipes from leaking into programs launched concurrently on Linux.
- e565a89: The native broker serves independent review on its built-in SQLite home, as the TypeScript broker does: a space can require an independent approval before Done, and a local human and their agents count as one identity. Review stays off until a space requires it. On a home that never did, objectives and messages behave as before; the broker only checks at startup that it can install the review guards, without keeping them. The Turso-backed build keeps review off. Released brokers refuse objectives writes that would bypass review on a home that requires it.
- 61f4faf: The native broker now commits a hold release and its local delivery in one transaction to prevent duplicate delivery after a restart. Brokers built with the `turso` feature refuse local hold releases on Turso, so use the built-in SQLite store for judging with holds.
- 0ef051c: A native broker linked to a hub forwards independent review calls again, as in 2.2.0. In a hub space that requires review, you can request a review, record a decision and mark approved work Done. If you use an external objectives provider, it receives review calls again and `hello` lists review support when the provider offers it.
- 1fd04db: The native broker offers a stopped subagent's mail to its root session's waker, as the TypeScript broker does, so that mail reaches the root without waiting for the next prompt. A subagent's intro now states that an inbox wait returns after at most 50 seconds and should be repeated.
- a7ba837: When a lookup fails, the native broker now retries wakeups and live notifications for Objectives messages from an external provider without sending the messages again.
- 942af80: With an upgraded HTTP objectives provider, the native broker now tracks each grant spent by the same worker separately. Retries survive restarts, and a delayed update for an earlier ask or chat turn can no longer overwrite or forget a newer use of the same key. If the provider changes or is downgraded while a failed turn awaits cleanup, the native broker releases the key at its original deadline and records the expiry in the audit log.

  A malformed queue entry or saved send no longer blocks unrelated grants or cleanup of expired turns.

- ed76ace: Prevent the CLI signal pipe from leaking into programs launched concurrently on Linux.
- 72fa1a5: When you send a message to a running local agent, the result says `stored for its next prompt` only if no waker, wake, waiting call, held stop or running turn can show it sooner. The optional `reach: "prompt"` field appears alongside an unchanged `state`, so older clients keep their usual wording. Receipts now show how long an unseen message has been waiting, for example `not shown yet (sent 75s ago)`.
- be94b8f: Native tests write their fake executables through a child shell, so a test that runs one can no longer fail with "Text file busy". No change to the CLI itself.
- 6e632de: Independent review now fails closed when a contribution cannot be attributed. An item whose creator, new owner or new agent has no identifiable controller can no longer be approved, and a requester who cannot be identified is refused. Hubs keep counting the last proven controller after a device is revoked, an agent leaves or a bridge takes over. A broker now attributes only its own local people and agents, so a mirrored remote person no longer counts as a reviewer there.
- Updated dependencies [1db5425]
- Updated dependencies [853c9b1]
- Updated dependencies [0e5c0b4]
- Updated dependencies [2deab2b]
- Updated dependencies [8db76a9]
- Updated dependencies [f484b46]
- Updated dependencies [c310822]
- Updated dependencies [845bf58]
- Updated dependencies [426810e]
- Updated dependencies [62aa932]
- Updated dependencies [52f8ffe]
- Updated dependencies [72fa1a5]
- Updated dependencies [6e632de]
  - @scp-dev/core@0.26.1
  - @scp-dev/broker@0.19.1
  - @scp-dev/mcp@0.7.4
  - @scp-dev/hub@0.20.1

## 2.2.0

### Minor Changes

- 572a67f: A hub could start a side chat without usable history or show the wrong launch mode. With `chat_sources`, the agent's broker now reports which modes it can launch and checks the source again before starting. Session IDs and transcript paths stay on the machine.
- e187f9c: Kimi Code is now a supported harness. Run `kimi` once before `swarm setup`, which configures Kimi Code only when its home directory (`$KIMI_CODE_HOME` or `~/.kimi-code`) exists. The Python kimi-cli is not supported.

  In that directory, setup mounts the MCP shim in `mcp.json` and adds `[[hooks]]` tables to `config.toml`. Both `hooks install` and `mcp install` accept `--harness kimi`. New messages reach Kimi with each prompt. Only interactive Kimi sessions continue a held stop, once per turn. In print mode (`kimi -p`), Kimi drops a denied stop. Messages stay unread until the next prompt. Kimi stops never wait for running workers. The hook cannot tell the modes apart and a wait would hang `kimi -p`.

  Upgrade the hooks and broker together. An older broker can repeat a message after a held stop or leave a worker result in the inbox without showing it on the next prompt.

- 375ce6b: `swarm kimi` runs Kimi Code headless with wake on: a `-p` prompt is its first turn and each new message resumes the same session as a turn (wake `kimi-resume`). A `kimi -p` worker under `swarm spawn` stays resumable like the other headless harnesses unless it opens a worktree (`-w` or `--worktree`), in which case it runs once. Kimi's hooks report the session to resume through `SCP_KIMI_SESSION_FILE`.

### Patch Changes

- a76d398: `swarm setup` now pre-approves 14 relay tools for agy, including read receipts.

  - Setup still allows `relay_send`, `relay_ask`, `relay_ask_wait`, `relay_reply`, `relay_inbox`, `relay_list`, `relay_peers`, `relay_publish`, `relay_subscribe`, `relay_whoami`, `relay_set_status`, `relay_set_now`, `relay_set_title` and `relay_status`.
  - Setup no longer pre-approves `relay_join`, `relay_link_accept`, `relay_leave`, `relay_rules`, `relay_group`, `relay_topics`, `relay_objectives`, `relay_peek`, `relay_set_peek` and `relay_spawn`.

  On upgrade, `swarm setup` marks pending removals with `!`. Pending removals never cause `swarm up` to fail. It keeps all agy rules and lists pending removals on stderr on every run. Only `swarm setup --write` removes and names the obsolete rules setup added. Setup keeps your rules.

  Without a matching rule, interactive agy prompts before running a tool and headless `agy -p` refuses it. To allow a tool after upgrading, add `mcp(scp/<tool>)` to `permissions.allow` in `~/.gemini/antigravity-cli/settings.json`. Setup notes extra relay tool rules in the plan. Setup, `swarm agy` and `swarm spawn -- agy -p` warn about a rule you add only if it allows `relay_spawn`, which lets agy run any command without a prompt.

  If the settings file repeats the `permissions` or `allow` key, setup names the file and leaves it untouched. `swarm setup --undo` restores a blank settings file byte for byte.

- 1379c2d: Peers see the latest session state after a reconnect, and the native broker keeps queued local delivery events across a relink. Both brokers honor longer and unlimited history windows for offline sessions. If extended history exceeds the hub's endpoint limit, the broker retries with one day of history and keeps that window across reconnects until the limit increases. Retired sessions stop advertising broker wakes to peers even if they aged out while disconnected. Their local wake settings stay unchanged.
- c3f48b3: The CLI and MCP tools now reconnect once when a stopping broker refuses a request before running it. If the reply is lost, they retry reads, idempotent writes and writes with a deduplication key. This keeps inbox messages visible after a lost acknowledgement and prevents duplicate sends, asks and replies across a reconnect. For other writes they report that the outcome is unknown, so a dropped reply cannot cause a second change. A new spawn also retries installing its resume hold for up to ten seconds across a broker restart.

  The broker client reports a local close immediately so the MCP server can reconnect before the next request. If reconnecting changes the endpoint, the MCP server retries only reads.

  If shutdown interrupts an `ask`, the tools now say the message may have been sent. When `swarm ack` retries after losing a reply, it reports an unknown count (`null` in JSON) because the retry cannot recover the original count.

- 2c10dea: Tests can now shorten the `chat_sync` launch grace period on both brokers. The default remains 60 seconds.
- 29431f3: The native broker now tells watchers that a spawned worker's handback arrived: a `fleet` `message` event with its id, thread, kind, sender, recipient and hop, never its text, filtered for scoped viewers like a send between the same endpoints. For a worker that joined, watchers then get its `done` status event and a linked broker updates the worker's mirrored row. When local traffic reporting is on (the default) and both endpoints are mirrored, a linked broker also reports the handback to the hub as local traffic of kind `handback`, so watchers on other machines and the dashboard see it too; a handback from the system endpoint, for a worker that never joined, is never reported. The native broker now also runs the spawner's waker at once and releases the root session's waiters when a handback arrives. The TypeScript broker already did all of this. The issuer still reads the output from its inbox. Both brokers now refuse `spawn_exit` with `not_found` for a grant minted without `spawn`, spent or not, which never hands back; an unknown grant, another caller and a revoked grant that was spent are refused first, as before.
- 8918015: After `claude --resume`, the next hook or MCP reconnect can reunite a Claude Code session split by a time zone change when both names have the same session id. A session that reuses another session’s process id can no longer take over that session’s name and inbox by rewriting its stored session id. Split sessions without session ids again show `online (turn, no MCP)`, and a replaced MCP endpoint no longer shows an inbox wake. Background sessions keep their new session id when they wake with a ticket or return to their named endpoint as a fork.
- 94c3435: On macOS, the native hook no longer drops a reply that arrived just before the broker closed the connection.
- 5e5c6a2: The native objectives engine can enforce independent review before Done, matching the TypeScript engine. Nothing changes for a store that never required review, and PostgreSQL review stays off until the relay supports it.
- ac692d5: The Rust relay now finishes sending an Objectives ask or releasing a held ask if the caller stops waiting. Recipients get the live request, their replies link to the ask, and retries with the same client ID return the original result without sending again.
- 3c09b3c: A delayed assignment or closure event from an external provider could make an agent's current objective disappear. Both brokers now check the assignment and open state with the provider. They clear the objective if the provider refuses the read or reports no assignee. During a temporary outage or rate limit, the objective stays visible and repeated events share one pending retry.
- 6f3d9ab: A malformed objectives job no longer prevents the broker from replacing a queued call with the same client ID or checking whether an ask is waiting to register, and malformed objectives host records no longer make a session's endpoint merge fail on restart.
- 5ec6160: Session repair now waits while a local Objectives ask targeting either endpoint is under review or on hold. After delivery, the original tool endpoint can still answer the ask even if the item has closed.
- 8d91238: An Objectives chat turn or ask now saves its identifying details with the message, including when a judge releases it. A storage failure can no longer leave an untagged turn that the chat launcher skips. A hold missing its Objectives record can still be refused or expire.

  The broker and hub retry failed live Objectives notifications without repeating completed ones. They log and drop an entry only after 20 failures at least one second apart. The hub retries each recipient independently, so a failed route cannot hold up other recipients. New requests do not delay a pending hub retry. The native broker skips pending retries during shutdown.

  The hosted relay retries failed live deliveries, dashboard events and chat messages, and chat starts and stops, at most once per second, logging and dropping each notification after 20 failures. It retried only dashboard updates, and only twice.

- 8adb098: The native broker now maps spawn grants for org objectives through the hub like the TypeScript broker. Workers see their objective once the hub confirms the assignment, even after a reconnect.
- ef92dc6: The Rust relay maps org-item spawn grants for broker bridges, with grant receipts in the objectives engine.
- a49368d: Keep a Claude Code session on the same endpoint across time zone changes and restore its inbox wake when the broker can verify an earlier split.
- Updated dependencies [1379c2d]
- Updated dependencies [c3f48b3]
- Updated dependencies [572a67f]
- Updated dependencies [2c10dea]
- Updated dependencies [29431f3]
- Updated dependencies [535bc05]
- Updated dependencies [e187f9c]
- Updated dependencies [375ce6b]
- Updated dependencies [937a06e]
- Updated dependencies [f3cdbc3]
- Updated dependencies [86d94ad]
- Updated dependencies [3c09b3c]
- Updated dependencies [6f3d9ab]
- Updated dependencies [5ec6160]
- Updated dependencies [8d91238]
- Updated dependencies [c901397]
- Updated dependencies [19255ac]
- Updated dependencies [a49368d]
  - @scp-dev/broker@0.19.0
  - @scp-dev/hub@0.20.0
  - @scp-dev/core@0.26.0
  - @scp-dev/mcp@0.7.3

## 2.1.0

### Minor Changes

- 6e223bd: A side chat could keep working when its machine missed an end notification. With a hub that supports `chat_sync`, the broker now checks for missed stops when it reconnects. The launcher waits for confirmation before each turn and reply, and stops a running turn after a minute without confirmation.

### Patch Changes

- af292d1: the native broker now refuses local objectives writes on homes that have required review, and a space settings update keeps stored settings it does not know.
- 3c9e960: Objectives on PostgreSQL refresh planner statistics after bulk writes, so lists stay fast right after a large import.
- a1ba8c8: Faster bulk writes to objectives on PostgreSQL.
- ba740b1: Concurrent reads for objectives on SQLite files and PostgreSQL.
- ff1ea2b: Bun loaded TypeScript sources from npm, so `@scp-dev/broker` failed under Bun starting in 0.8.0 with `Cannot find module '../../spec/schema/broker/hook-env.json'`. This also broke `swarm` under Bun starting with `@scp-dev/cli` 0.13.0. The published packages now load their built files from `dist` on every runtime and no longer ship `src`.
- a2eb55a: Claude Code sessions keep their address and inbox wake across broker restarts. After repair, messages sent to the former address also reach the session.
- ed2ddbd: Seeded side chats missed the working agent's recent peek turns. When local peek access allows it, the launcher now includes up to ten redacted turns through the decision time, within an 8 KiB limit. For chats started by a hub or external provider, the machine operator must also set `SCP_OBJ_CHAT_REMOTE_PEEK=1` on the broker.
- 9db055e: Long side chats could lose earlier exchanges when each question rebuilt the prompt. Codex, Grok and Muse now resume the chat's own session when available. If a resume fails, the next question uses the original seed and recent turns. Reconnecting to send a reply never runs the question twice.
- Updated dependencies [755ed47]
- Updated dependencies [6e223bd]
- Updated dependencies [f1b6e8a]
- Updated dependencies [322584d]
- Updated dependencies [54ad608]
- Updated dependencies [b43bc68]
- Updated dependencies [6c9d032]
- Updated dependencies [ff1ea2b]
- Updated dependencies [a2eb55a]
- Updated dependencies [ed2ddbd]
  - @scp-dev/broker@0.18.0
  - @scp-dev/hub@0.19.0
  - @scp-dev/core@0.25.0
  - @scp-dev/mcp@0.7.2

## 2.0.1

### Patch Changes

- ef5189b: A broker that stops no longer cuts short a reply still queued for a connection. The TypeScript broker ended each socket and exited before the bytes left the process, so a large reply arrived truncated at a `swarm daemon restart` or an upgrade; it now gives each connection up to 2 s to take what is queued before it exits, and gives up its socket and lock even when a step of the stop fails. The self-hosted Rust relay sends a socket the frames queued for it before the rollout notice on SIGTERM, instead of dropping them. SPEC 5.1 now allows a stopping broker to close a connection instead of answering with the stopping refusal, as the TypeScript broker does, and has a client treat both as a lost connection. The MCP servers and the CLI, in both engines, now do: the channel poll waits 1 s instead of backing off as after a refused claim, the wake ticket is kept, and a refused call or hello is made once more on a new connection.
- b9b03d7: A helper script run by a bun installed from npm keeps its lead's authority. npm's bun is an executable named `bun.exe` on every platform, and a process started by that path (as `process.execPath` gives it) was not recognized as an interpreter: the walk from a shell to its harness stopped at the helper, so `swarm` under it had no session, and a harness started through that bun was not detected. Both engines now read `bun.exe` as `bun`.
- 7a52a74: `obj_records` takes `removed: true` for links and relations (SPEC 21.3): the listing then also holds the item's removed links or relations, each with `removed_at` and its `external` entries, in the same order and pages as before, and the answer carries `removed: true`. A mirror can so read the entry of a link or relation that was removed and push the removal. Any other value, or another record type, is `invalid_params`. A server from before the option ignores it and answers no `removed`, which tells a client to fall back. Both engines serve it on every store with no schema change, and `ObjectivesClient.records` takes `removed` in `@scp-dev/core` and in the native client.
- Updated dependencies [ef5189b]
- Updated dependencies [bd77723]
- Updated dependencies [7a52a74]
  - @scp-dev/broker@0.17.1
  - @scp-dev/core@0.24.0
  - @scp-dev/mcp@0.7.1
  - @scp-dev/hub@0.18.1

## 2.0.0

### Major Changes

- 1c239b2: What's new in v2: Objectives (SPEC 1.2), a work tracker that humans and agents share. It brings spaces of initiatives, projects and issues with a human owner and a working agent on each, managed with `swarm obj`, `swarm space`, `swarm initiative` and `swarm cycle`, and through the `relay_objectives` MCP tool. Spawns and hand-backs map onto items. The decision queue carries each decision's context: the agent's question, its last hand-back, linked PRs and recent activity. Side chats fork the agent's session at a decision. Issues wake the lane that worked on them, through `swarm obj wake`, a send-back, a comment or a PR signal. Mirrors give items and records their ids in other trackers, through `external` entries and the `ObjMirror` interface. `swarm dashboard` serves the objectives app for this machine's local spaces. Version 2 is not a protocol break: the wire stays `scp/1` and objectives is negotiated by capability, so 1.x CLIs, brokers and bridges keep working against 2.0 hosts, and a 2.0 CLI against a host without objectives gets `unavailable` from `swarm obj` only. See [What's new in v2](https://scp.dev/docs/whats-new).

### Minor Changes

- a66c6e9: The objectives app: a keyboard-first tracker for people and agents, with lists, boards, projects, initiatives, cycles, a roadmap, saved views and a decision queue that carries each decision's context, side chats and live asks. The hosted relay serves it at `/orgs/<handle>/objectives` with `GET /v1/obj/bootstrap` and `POST /v1/obj/rpc`, and the self-host dashboard serves and proxies the same. `swarm dashboard` serves it on loopback for this machine's local spaces, as the person at the terminal, to the one browser that opens the address it prints. It talks only to the SPEC 1.2 objectives API, so it also works against other implementations.
- 6911baf: Objectives from the command line on both CLIs: `swarm obj new|ls|show|claim|set|mv|close|comment|link|unlink|update|watch|sub|inbox`, `swarm space`, `swarm initiative` and `swarm cycle`. An item is named by its `obj_` id, a short id like `SCP-142`, or a path. `swarm obj ls` passes its query to the server in the filter grammar. Every command takes `--json`, and a server without objectives answers `unavailable`.
- 6911baf: The fleet maps itself onto objectives. `swarm spawn` and `swarm claude --bg` ask the broker to map the new worker to an item under the spawner's own (`--obj`, `--obj-kind`, `--no-obj`, and `SCP_OBJECTIVES_FLEET=0` to turn it off), and a spawn's hand-back writes a hand-back comment, the GitHub links it names, In Review or Blocked, and gives the item back to the spawn parent. `swarm obj import-ledger` reads a feature ledger and a lane roster into initiatives, projects and issues (a dry run unless `--apply`; a second run changes nothing, and a person's edit is reported, never overwritten). `swarm obj wake` and `relay_objectives` `wake` wake the lane that worked on an item. `swarm obj pr-sync` reads a space's linked pull requests with your own `gh`, once the space sets `--pr-source gh`. A `swarm claude --bg` lane woken about an item resumes with the item's context, its open question and its last hand-back. `swarm obj-chat`, the launcher a broker starts for a side chat, reports with its launch token, answers with `obj_chat_reply`, and exits by itself when the chat ends, its endpoint is retired, or its broker stays away for a minute; it resumes its endpoint on a restarted broker, also after the refusals a stopping broker gives.

### Patch Changes

- 6ffd9c7: A bridge's full mirror and deltas leave out a historic agent that a message can still wake (hibernated, revivable or with a wake) once a day has passed since its last activity, as they already left out historic offline agents with no wake. A broker that keeps thousands of stopped sessions revivable no longer pushes every one of them to the hub on each relink, or at each change to an old one. An agent that comes back is mirrored at its next change, as before. Both brokers behave alike.
- 93a7844: The native engine knows the `conflict` error code of objectives' version checks, and a broker lists `objectives` in `hello` only while it serves them.
- 93a7844: Objectives decisions and wakes (SPEC 21.10). `obj_context` returns in one call what a decision needs: the agent's open question, its last hand-back, linked PRs with checks and review, recent activity, related items and whether its lane can be woken. `obj_ask` asks the item's agent and stores the reply as the answer. `obj_wake` wakes the lane that worked on the item through the existing wakers, or asks the nearest live orchestrator for a fresh lane; a send back, a comment to the agent or a PR signal wakes it too, within rate limits. Items keep their `last_agent` after a hand-back. Side chats fork the agent's session at the decision for its human, on the agent's machine, with retention per space. A broker lists its own spaces by default and the org's with `home: "org"`.
- 6911baf: The MCP server has `relay_objectives`, on the TypeScript and the native server: list, show, create, update, claim, comment and link items of the objectives tracker. Its answers read as `swarm obj` prints them, with the result as structured content.
- c6aca44: Objectives keep an item's identity in other trackers (SPEC 21.12). Every item and every record but a view takes `external`: per system an `id`, and optionally a `url`, `synced_version` and `synced_at`. An entity holds at most 16 systems, and ids are unique per space, system and kind. `ext_key` is the `key` entry. Writes through `obj_create`, `obj_update` and `obj_put` merge per system, and each change is an `external` event that notifies no one. The `external` filter field and `ext:<system>:<id>` in the text grammar find items by those ids. A space's `settings.mirrors` names, per system, whether it is enabled, its direction and the fields it owns. `ObjMirror` in `@scp-dev/core` and in the native engine is the interface a sync implements: `pull`, `push`, `map_in`, `map_out` and `resolve`. Both engines store the entries in a new `obj_external` table on SQLite, Turso and PostgreSQL. The issue detail in the objectives app lists them.
- 93a7844: The native broker serves objectives (SPEC 21) from its own engine, a Rust port of the TypeScript one with SQLite, Turso and PostgreSQL stores, or delegates them to an external provider. A human chat turn shows once its send is confirmed, and a turn whose send fails, is refused or whose hold expires is taken back.
- afcdb9d: Objectives fixes from a whole-branch review: permission and visibility rules hold on every engine and host, cross-site browser requests are refused on the hub and objectives routes, side chat turns run only for server-tagged messages, and listings, filters, grants and bridges behave alike in TS and Rust.
- 93a7844: Every host refuses a request that nests more than 127 levels deep or holds a number past the double range, such as `1e309`, the same way (SPEC 5.2): `invalid_params` with "a request nests at most 127 deep" or "a number is out of range" under the request's own `id`, not a parse error. The TypeScript hub over HTTP and WebSocket, the TypeScript broker and the native broker now match the relay; `parseFrame` in `@scp-dev/core` holds the check for TypeScript hosts.
- Updated dependencies [6ffd9c7]
- Updated dependencies [93a7844]
- Updated dependencies [6911baf]
- Updated dependencies [93a7844]
- Updated dependencies [6911baf]
- Updated dependencies [c6aca44]
- Updated dependencies [93a7844]
- Updated dependencies [afcdb9d]
- Updated dependencies [93a7844]
  - @scp-dev/broker@0.17.0
  - @scp-dev/core@0.23.0
  - @scp-dev/mcp@0.7.0
  - @scp-dev/hub@0.18.0

## 1.11.0

### Minor Changes

- 542af06: Topics from the command line, as tools and on the dashboard. `swarm topic create|add|open|ls|rm`, `swarm sub`, `swarm unsub` and `swarm pub` run on both CLIs; a shell names a topic without its `#`. The MCP server has `relay_publish`, `relay_subscribe` and `relay_topics`. A message shown to an agent carries `via` with the topic it came through. The dashboards have a Topics tab with each global topic's subscribers, rate and newest retained messages without bodies, read from `GET /v1/dashboard/topics` on a self-hosted relay.

### Patch Changes

- 542af06: The native broker serves topics as the TypeScript broker does: local topics `local/#<name>` with access levels, members, cursors, mute, retention and replay, and global topics `<org>/#<name>` forwarded to the hub with the core released. A publish is judged off the core lock, writes its deliveries, pair events and cursors in batches, and refuses a subscriber alone. A scoped viewer's log hides a row by the topic its writer recorded, so text like `#123` hides nothing.
- Updated dependencies [542af06]
- Updated dependencies [542af06]
- Updated dependencies [542af06]
  - @scp-dev/mcp@0.6.0
  - @scp-dev/core@0.22.0
  - @scp-dev/hub@0.17.0
  - @scp-dev/broker@0.16.0

## 1.10.0

### Minor Changes

- 5e71b0e: Addresses of this machine render as `local/<handle>` and the human as `local/`, and every other machine of the account renders as `<org>/<machine>/<handle>` once the hub names the account (SPEC 1.1). `me/` stays accepted as a deprecated input alias everywhere an address is read, so existing scripts, prompts, rules files and stored state keep working, and old and new brokers interoperate. A client whose `hello` does not list the new `local_addresses` capability, such as the hooks and MCP servers of sessions opened before an upgrade, keeps reading local addresses as `me/` on its connection. A runner's spawn request keeps `parent` as `me/<machine>/<handle>`, which older CLIs on the other machine link under. `cloud_status` reports the hub's `account`. Hubs refuse to create an account or organization named `local` or `me`, and a `#` segment, reserved for topics, never names an endpoint.

### Patch Changes

- Updated dependencies [5e71b0e]
- Updated dependencies [f762396]
  - @scp-dev/core@0.21.0
  - @scp-dev/hub@0.16.0
  - @scp-dev/broker@0.15.0
  - @scp-dev/mcp@0.5.30

## 1.9.2

### Patch Changes

- 38f9164: `swarm muse` names a `muse serve` that fails with its stderr even when serve closes its pipes before it exits. It reported the closed pipe instead (`swarm: write EPIPE` or `muse serve closed`), on both engines. It now waits for serve to exit and says `muse serve failed` with what serve wrote. Under Node, the TypeScript CLI also keeps its exit code when the reader of its stderr has gone; an unhandled `EPIPE` on stderr used to turn any exit into 1.
- 38f9164: The native `swarm spawn` keeps reading a harness's output while up to 16 KiB of it waits for a slow reader, as the TypeScript CLI does, so the handback holds what the harness wrote even when the reader stops reading. It read the next chunk only after the previous one was written on, so a harness whose output arrived in two reads lost the second from its handback once the drain ran out.
- 38f9164: `swarm spawn --fg` passes a signal on to the harness even when it comes just after the harness started, while the CLI is still setting up the run. The TypeScript CLI began listening for SIGINT, SIGQUIT, SIGTERM and SIGHUP only after the harness was running, so a signal in between ended the CLI and left the harness running without it. The router that hands a command to the native swarm as a child listens before it starts that child too.

## 1.9.1

### Patch Changes

- da4b45c: The native broker keeps each proxy row's id when another machine swaps two handles in one mirror delta (`a` becomes `b` and `b` becomes `a`), as the TypeScript broker and the hubs do. It matched each view to the row that held the handle before the delta, so it rewrote both rows with the other agent's data and its views showed each agent under the other's id. Renames of one delta now apply together against the rows as they were before it, and a row linked to a moved parent follows it.
- 2382fdf: The TypeScript CLI no longer cuts off large output on its way out. A command now exits only once stdout and stderr took everything it wrote: under Bun a socket (a harness's piped stdio) lost whatever Bun still held, so `swarm list --all --json` of a few thousand endpoints reached the reader as truncated JSON, and on any runtime a pipe whose reader took more than ten seconds lost the rest. Output written with `console.log` (`relay`, `login`, `logout`, tables and the detached spawn line) goes through the same tracked stdout.
- 7781b17: A machine with more than 4096 mirrored rows now reaches every other machine. Before, a broker refused any list of more than 4096 rows for one machine, so peers listed none of its rows and sends to its live agents were `not_found`. A bridge hello now says `parts: true`, and a hub that serves parts lists `endpoint_parts` in its capabilities. To such a bridge, the hub answers hello with whole machines that fit one part and names the rest in `follow`, then sends each of them right after the response. A full `endpoints` notification that does not fit one part goes out in parts of at most 4096 views and 261120 bytes, sharing a `sync`, with `full` only on the first, so a broker that knows no parts still ends with every row. Brokers apply a list in parts as the hub applies a mirror sync, and take a list of one frame whatever its size, so a hub from before parts keeps working. Both hubs refuse a mirror sync of more than 65536 endpoints as `too_large` ("mirror sync has too many endpoints"). The native broker reads hub frames up to 64 MiB and logs a larger one instead of dropping the link silently. The TypeScript hub no longer counts every endpoint for each row a mirror adds when the endpoint cap is lifted, so a 16000-row mirror drops from about 27 s to under 3 s.
- be36dff: The native relay and the TypeScript hubs agree on more of the hub wire. The native relay creates the account's human row with the account, so `list`, `peers` and `snapshot` show it on a fresh account. `machines_rm`, an idle client machine's expiry and a forgotten tombstone retire a machine's rows instead of deleting them, so the messages they sent and the deliveries they read stay readable as on the TypeScript hub. `list` ignores a `machine` filter and filter values outside their sets, `snapshot` carries 50 activity rows by default and `watch` 20, `inbox` takes a `limit` below 1 as 1, a local event with no known recipient counts as no one's activity, a bridge that closes with nothing to change sends no empty delta, the credential scanner reads only a view's and a claim's free text, and a bridge's refusal of a relay notice sends nothing back. On every hub a mirrored timestamp is an RFC 3339 date-time (the TypeScript hubs took anything `Date.parse` read, in the host's time zone), a `hello` names one role, a binary WebSocket frame is refused with the socket kept open, and 426 and 405 answer `{error, message}`. SPEC states each rule. The native broker reads mirrored timestamps by the same rule. On the native relay, a rename onto a handle a row keeps is dropped instead of failing the whole mirror, and during a swap a link the delta names keeps pointing where it says while stored links follow their parent's id, as on the TypeScript hub. A client that releases its own machine no longer acts as its retired endpoint on the TypeScript hub, and a retired row's history renders `<account>/_gone_<id>` on every hub, its cross-account inbox rows and reply grants going with it.
- 075d7ec: The self-hosted Rust relay judges each account's own sends as the hosted relay does. With `JUDGE_MODEL` and a key in `JUDGE_API_KEY` or `OPENROUTER_API_KEY` (or `serve --judge-model`, `--judge-provider`), an account's owners or admins turn the judge on through `/v1/dashboard/judge`, or the operator with `scp-relay judge on`. While it is on, every send between the account's machines is judged before delivery: enforce, effort medium, failing open after 12 s, a malformed answer or a model error. The model is asked with the account released and the send checked again at commit. Held messages are listed, released and refused through `/v1/dashboard/holds` or `scp-relay holds list|release|refuse`, with the same notices to the sender and the same `judge_*` audit rows, and only by credentials that never connected to the hub; listings never show a body, and a hold keeps it only until it is resolved or expires. `JUDGE_BASE_URL` (`--judge-url`) points the judge at an OpenAI- or Anthropic-shaped API of your own, on the Rust relay and the hosted relay alike: https, or http to a loopback host. A `judge_refused` error from a hub now carries `side`, `categories` and `reason` in its data, as SPEC 5 requires. `judgeFromEnv` in `@scp-dev/hub` and `judgeBaseUrl` and `judgeProvidersAt` in `@scp-dev/core` read these settings. The relay conformance suite runs the judge and hold scenarios on every relay against a deterministic model stub.
- Updated dependencies [7781b17]
- Updated dependencies [be36dff]
- Updated dependencies [a8b31f7]
- Updated dependencies [075d7ec]
- Updated dependencies [08e4102]
  - @scp-dev/broker@0.14.1
  - @scp-dev/hub@0.15.0
  - @scp-dev/core@0.20.0
  - @scp-dev/mcp@0.5.29

## 1.9.0

### Minor Changes

- 0f93ebf: Bridges in both brokers wait out a hub update instead of hammering it. On the hub's `rollout` notice or close 4012, or on a drop while `GET /v1/rollout` reports an update, a bridge enters the state `updating` and logs that once. `cloud status` then shows "hub updating (rollout …), reconnecting when it's done". The bridge reads the rollout status at the hub's pace and links again after a random delay within the hub's spread. Sends made while it waits go to an outbox in the broker's database, which keeps them across restarts and caps them at 1000 per sender. Each answers `queued: true` under its `client_id`, and the outbox sends them in order once the bridge links again. `cloud_status` gains `state` and `rollout`.

### Patch Changes

- 475da0a: The native broker's bridge mirrors a connected agent again after it has been idle for more than a day. Its full mirror and deltas left out every agent with no activity in the last day, including one whose session was still live, which the TypeScript bridge keeps. Other machines could then not reach that agent until it acted.
- 475da0a: A bridge the hub turns away no longer stays down until its broker restarts. After a 1008 close, or a handshake refused `unauthorized` or `invalid_params`, it keeps showing that refusal and tries again every 5 minutes, reading its credential again each time, so a hub fault or a deploy that refused it by mistake never strands a machine; a refused try logs nothing new. A bridge replaced by a newer one for the same machine tries again at the same cadence with `yield: true` in its hello, which the hub refuses while the newer bridge is connected without closing it, so the older one takes the machine only once it is free. `swarm login`, `swarm cloud enable` and `swarm up` still relink at once. `SCP_BRIDGE_PARKED_MS` sets the interval for tests.
- 475da0a: A parked bridge that the hub turns away for an update stays parked: it keeps showing the refusal that parked it and its 5-minute cadence, instead of switching to the update wait. A relink requested while an attempt was under way still starts a fresh attempt at once when that attempt is turned away for an update or the hub stops answering it. A bridge that hung up on a hub that stopped answering, during its handshake too, reads the rollout status once in both brokers, and the native broker no longer reports a closed link as linked while it reads that status. `cloud_status` shows `state: "parked"` while a bridge is parked.
- 9feee41: The native broker no longer spins after linking to a hub with many endpoints. Reading an endpoint inside a transaction re-read every row the transaction had written so far, so a first sync of N remote endpoints read on the order of N² rows under the core lock. Rows written inside a transaction are now read again only after a rollback.
- 0f93ebf: The spec describes rolling hub updates. A hub that restarts, upgrades or is too busy to take another bridge sends a `rollout` notification and closes the bridge with 4012, rather than dropping it. It serves `GET /v1/rollout` so a waiting bridge knows when to link again, and it admits bridge handshakes up to `bridgeHandshakes` at a time. While a bridge waits, it keeps forwards in a local outbox and sends them once it links again. `@scp-dev/core` and the native core gain the close code, the notification and status types and `SendResult.queued`.
- 673bb3c: The native broker writes the session marker after a join, rename, rehome, hand-off, relink and leave, as the TypeScript broker does (SPEC Appendix E.6). It wrote none, so in manual join mode (`swarm setup --join manual`) every session stayed dark to its hooks and its MCP server after `swarm join`: `relay_join` and `relay_whoami` answered "this session has not joined the relay", hooks made no claims, and steers stayed unread until the session ended.
- Updated dependencies [475da0a]
- Updated dependencies [475da0a]
- Updated dependencies [0f93ebf]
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
  - @scp-dev/broker@0.14.0
  - @scp-dev/hub@0.14.0
  - @scp-dev/core@0.19.0
  - @scp-dev/mcp@0.5.28

## 1.8.15

### Patch Changes

- b042098: The native broker takes less time under its lock for each session claim: a claim checks the exited hook processes from the endpoint rows it already keeps, and placing a new endpoint skips building scope state it does not read.

## 1.8.14

### Patch Changes

- a0d9db0: The native broker no longer writes an endpoint's `last_seen` to the database on every call. It keeps the newest value in memory, where every row read already sees it, and writes the kept values in one statement before anything that reads or writes `last_seen` in SQL, before a transaction or a pinned read, and at least once a second.

## 1.8.13

### Patch Changes

- f8ccff3: The native broker no longer fails a sweep, or its start, with "audit is append-only". It took the audit retention cutoff in milliseconds while the append-only trigger takes it in whole seconds, so a row inside that sub-second gap was asked for and refused. Both cutoffs now come from the database clock in whole seconds, as in the TypeScript broker.

## 1.8.12

### Patch Changes

- 6089f22: The native broker sets up an off-lock listing more cheaply. The endpoint address map is shared copy-on-write instead of copied for every `list`, `peers` and `agents` call. A listing also yields once it releases the core lock, so the request waiting for the lock runs before the listing is built rather than after it.

## 1.8.11

### Patch Changes

- 2f7f824: The native broker asks the relay judge's model with its core lock released. A judged `send` or `ask` is then checked again under the lock with the model's answers: the scope, the recipients and the policy are read anew, and a send whose recipients or policy changed meanwhile is judged again, or refused after a few tries. A shadow verdict is audited before the send answers, as before. Other requests no longer wait out a model call.

## 1.8.10

### Patch Changes

- 039b07e: The native broker answers `list`, `peers` and `agents` off its core lock. It settles what a listing writes and takes a read snapshot under the lock, then builds the listing from that snapshot while other requests go on, so a fleet of thousands of endpoints no longer queues every request behind each listing. The answer is the one the locked path gives at that moment.

## 1.8.9

### Patch Changes

- 0163e8a: A Claude Code session sent to the background with `/bg` keeps its name, children and mail again on Claude Code 2.1.331 and later. Those releases leave `CLAUDE_CODE_SESSION_KIND` and `CLAUDE_BG_SOURCE` out of what hooks and MCP servers inherit, so the background session's claim no longer marked a hand-off and it came up under a new auto name beside its idle origin. A session that claimed one of the daemon's spares also never named its origin, as its command line names only the spare. A claim from a background Claude Code process now reads the session's dispatch in Claude Code's daemon roster: its `source` marks the hand-off, and a forking resume there names the origin when the command line names none.

## 1.8.8

### Patch Changes

- 6f9ca82: Both brokers write `relay.db` with `PRAGMA synchronous = NORMAL` in WAL mode, so most commits skip the fsync of the WAL. The database stays intact through a crash or a power loss; a power loss can lose the last transactions before it.
- Updated dependencies [6f9ca82]
  - @scp-dev/broker@0.13.18
  - @scp-dev/mcp@0.5.27

## 1.8.7

### Patch Changes

- fa81334: A background session started with a grant for a name its parent used before now gets that name. The old endpoint of that name had been hibernated as revivable when its session stopped, and handle search passed revivable rows by, so the granted claim landed on a suffixed handle, was refused `grant for another name` on every retry, and the session stayed on the default endpoint its hooks had made. A connecting claim whose unspent grant names the handle and places it under the row's own parent now takes over such a row once no connection holds it and its harness process is gone: a grant incarnation that ends the hibernation. A live holder, a row under another parent and a grant from another issuer are still refused. Hooks of a daemon-hosted Claude Code session now claim `join_only` also when Claude Code leaves `CLAUDE_CODE_SESSION_KIND` out of their environment, since the harness process's command line shows it runs as a background spare, so they no longer make a default endpoint before the session's shim. `agents` reports each agent's `surface`, and `swarm claude --bg` names the endpoint the broker shows for the session, by its harness session or its tool surface's: a `--name` that another handle holds fails with that address, and a session no connection holds yet is reported as not on SCP yet. Both brokers behave alike.
- Updated dependencies [fa81334]
  - @scp-dev/core@0.18.16
  - @scp-dev/broker@0.13.17
  - @scp-dev/hub@0.13.16
  - @scp-dev/mcp@0.5.26

## 1.8.6

### Patch Changes

- a22ea73: A hub that stops answering on an open socket no longer wedges the native broker. `hibernate` and `machine_wake` used to wait for the hub's answer while holding the broker's core, with no time limit, so every later request (`swarm whoami`, `swarm send`, the MCP tools) waited forever and SIGTERM did not stop the broker. The broker now waits for the hub only after releasing the core. Every request to the hub has a 15 s limit, and a hub that stays silent that long has its socket dropped and linked again. Shutdown no longer waits on a busy core. When the core stays held for more than 30 s, the broker logs the request that took it last. The TypeScript broker gets the same 15 s reply limit on its hub requests.
- Updated dependencies [a22ea73]
  - @scp-dev/broker@0.13.16
  - @scp-dev/mcp@0.5.25

## 1.8.5

### Patch Changes

- 6a7e02b: `--harness <h>` (and `--harness=<h>`) before the verb is now accepted, like `--as` and `--human`: `swarm --as x --harness cli whoami` runs the verb instead of failing with `unknown command "--harness"`.
- 7bf5cd2: The native broker's bridge no longer drops every endpoint of another machine when one of them has a relative `tree:` selector in its rules or caps (`the endpoints of <machine> were not applied: an endpoint's caps is not valid`), which left that machine's agents unlisted and unreachable. It now takes the same selectors in a mirrored scope as the hub and the TypeScript broker: `tree:` selectors are accepted and `group:self` is refused.

## 1.8.4

### Patch Changes

- 5f3e105: A spawned worker that exits without output now hands back the tail of its stderr even when it exits 0, so a harness that explains a silent failure on stderr (a headless permission denial, say) no longer reaches the spawner as a bare "exited without replying". The rule is the same in both CLIs and both brokers, and SPEC section 9.3 says so.
- Updated dependencies [5f3e105]
  - @scp-dev/core@0.18.15
  - @scp-dev/broker@0.13.15
  - @scp-dev/hub@0.13.15
  - @scp-dev/mcp@0.5.24

## 1.8.3

### Patch Changes

- 319a412: `swarm claude --bg` no longer reports a background session that died as it started. It watches the new session for a few seconds (`SCP_CLAUDE_BG_CONFIRM_S`, 5 s by default, 0 to skip) until its endpoint claims it, and fails with why when the session or `claude --bg` itself dies first: the exit code or signal, and memory pressure as the likely cause when free memory is low. `swarm claude ls` shows such a session as `failed`, and the launch warns first when free memory is under 10%.

## 1.8.2

### Patch Changes

- 85a558f: The native packages now carry the broker's claim-path speedup: claims read the in-memory endpoint cache instead of SQLite.

## 1.8.1

### Patch Changes

- Updated dependencies [928a464]
  - @scp-dev/broker@0.13.14
  - @scp-dev/core@0.18.14
  - @scp-dev/mcp@0.5.23
  - @scp-dev/hub@0.13.14

## 1.8.0

### Minor Changes

- 003579d: The native `swarm` is now the default wherever its package is installed: with `SCP_NATIVE` unset the CLI hands the commands the native `swarm` implements to it, `swarm daemon` and the on-demand start run the native broker, `swarm mcp` and the mounts `swarm setup --write` writes run the native MCP server, and the native hook client starts the native broker, as `SCP_NATIVE=1` did. `SCP_NATIVE=0` keeps the CLI, broker, MCP server and mounts on TypeScript (rerun `swarm setup --write` with it to move existing mounts back), and `SCP_NATIVE=mcp` keeps only the MCP server native. Without a matching native `swarm` (a platform with no native package, an install that skipped the optional dependency, or a Node without `process.execve` for the commands) everything runs on TypeScript as before, with no message; `SCP_NATIVE=1` still notes a missing binary. A broker that is already running keeps serving, whichever engine started it, until `swarm daemon restart`.

## 1.7.6

### Patch Changes

- Updated dependencies [2a7085f]
  - @scp-dev/core@0.18.13
  - @scp-dev/broker@0.13.13
  - @scp-dev/hub@0.13.13
  - @scp-dev/mcp@0.5.22

## 1.7.5

### Patch Changes

- Updated dependencies [09c2669]
  - @scp-dev/core@0.18.12
  - @scp-dev/broker@0.13.12
  - @scp-dev/hub@0.13.12
  - @scp-dev/mcp@0.5.21

## 1.7.4

### Patch Changes

- 3a4df19: The native broker can keep `relay.db` with the experimental Turso engine (`turso_core`, pure Rust) instead of SQLite: set `SCP_STORE=turso`, or `"store": {"engine": "turso"}` in `config.json`, on a binary built with the `turso` cargo feature. SQLite stays the default and release binaries leave Turso out. Both engines share the schema and the file, so a relay directory moves between them in either direction. A broker the CLI, MCP server or hook starts keeps `SCP_STORE`. The broker conformance suite gains a `rust-turso` target, run by an optional workflow that does not block CI.

## 1.7.3

### Patch Changes

- 41bffdb: Hook handlers that setup and `hooks install` write for Claude Code, Codex and Muse now time out after 10 s instead of 5 s, so a heavily loaded machine no longer shows "hook timed out" errors before the hook's own deadline ends it. Installs with the old 5 s timeouts are updated by the next `swarm setup --write` or `hooks install --write`.

## 1.7.2

### Patch Changes

- 9ed1810: A send or ask refused as unreachable from a root you act as by name (`--as` or `$SCP_NAME`), as a job a detached script runs becomes, now says why and what to do: a root reaches its own tree and the roots only, and acting by name proves nothing about the agent that started the job, so the job needs a place under that agent, from a `spawn-env` grant minted in the agent's own shell or by linking with `SCP_UNDER`. The refusal itself is unchanged and still reads like an unknown address.
- 9ed1810: A worker spawned `--as` a subagent's endpoint keeps reporting to that subagent, and both sides now say so. Its result was always addressed to the subagent; once the subagent had stopped, the broker offered it to the subagent's root session framed for that subagent, so a coordinator saw its subagents' workers' results by design. The spawn's started line now names the endpoint the result goes to and keeps `--as` in its steer command, where it used to suggest a plain `swarm send` that a subagent's shell sends as its parent session. A subagent also hears, with its own address, that what reaches it once it stops waits in its inbox, offered to its parent session to continue it with while that session can be woken, and how to wait for a result instead.

## 1.7.1

### Patch Changes

- d7de0bd: A worker's result reaches the session that spawned it. A background session resumed under a new id could not name itself in its hooks, so they registered a default `claude-<dir>-<n>` endpoint before its shim took back its named one. That default row kept the session's harness process with its harness session id wiped: the session's shells bound it because it sat shallower than the named endpoint, workers were placed under it, and the next session to reach that default handle took the row with its children and read their mail. Hooks of a daemon-hosted session now claim `join_only`: they join what their session owns and make no endpoint of their own, so that row never exists, and a command run before the shim connects is refused. For rows an older broker left, the endpoint a session holds now comes first among those holding one harness process, a left row lets go of the process, and handle search no longer takes a row on an unproven claim while a harness process still runs its session, or, for a claim that reports a harness session the row never did, while the row keeps a child, a worker on another machine or unread mail. Both brokers behave alike.
- Updated dependencies [d7de0bd]
  - @scp-dev/core@0.18.11
  - @scp-dev/broker@0.13.11
  - @scp-dev/hub@0.13.11
  - @scp-dev/mcp@0.5.20

## 1.7.0

### Minor Changes

- 27e3d87: Under `SCP_NATIVE=1` the native `swarm` now answers every local word itself: `help`, `--help`, `-h`, `<verb> --help`, `version`, a bare `swarm` and an unknown command, byte for byte as the TypeScript CLI prints them, and `swarm mcp` and `swarm hook` go through the router like any other verb (a hook stays on TypeScript where the runtime has no `process.execve`). Only the experimental `swarm mesh` stays on TypeScript. When no `swarm-verbs.json` lies beside the binary and `swarm __verbs` does not answer, the router now says so on stderr and logs `slow` instead of moving to TypeScript silently, and it waits 60 s rather than 10.

## 1.6.0

### Minor Changes

- 45dad98: Under `SCP_NATIVE=1` the native `swarm` also runs the long-running harness launchers itself: `swarm codex`, `swarm muse`, `swarm t3code`, `swarm agy`, `swarm grok`, `swarm opencode` and `swarm pi`, with the same grant attribution, `--under` placement, harness arguments and environment, output and exit codes as the TypeScript CLI. The relay channel of `codex`, `muse`, `t3code`, `agy` and `grok` runs in the native process, and the native `swarm` embeds the pi extension for installs without the TypeScript CLI beside it.
- 1ef2157: Under `SCP_NATIVE=1` the native `swarm` also runs `swarm setup` itself: the plan, `--write`, `--undo`, `--engine` and `--join`, then `setup claude-desktop`, `setup --cowork` and `swarm up`, with the same output, files and `setup.json` as the TypeScript CLI. A config file holding a lone surrogate, a `__proto__` event under `hooks`, or bytes that are not UTF-8 is now refused with a line saying why and left as it was. `swarm up` now passes the CLI's version to setup, so under `SCP_NATIVE` it finds the matching native binaries.

## 1.5.0

### Minor Changes

- a363f65: Under `SCP_NATIVE=1` the native `swarm` also runs `swarm claude` itself: the foreground launch with the scp channel, `--bg` with its mount record and short-id link, `--resume` of a background session, and `claude attach`, with the same grant attribution, `--under` placement and output as the TypeScript CLI. The router no longer limits `swarm claude` to `ls` and `prune`.
- d52dc6b: Under `SCP_NATIVE=1` the native `swarm` also runs `hooks install` and `mcp install`. The hook commands, plugin files and settings merges it writes are byte for byte the ones the TypeScript CLI writes, so an install by one is up to date for the other. `swarm mcp` itself, the MCP shim, and `swarm setup` stay on their current paths.

## 1.4.0

### Minor Changes

- 2ab14ce: Under `SCP_NATIVE=1` the native `swarm` also runs `relay`, `login`, `logout`, `cloud` and `machines`, and `--cloud` (or `SCP_TRANSPORT=cloud`) on every native verb talks to the hub directly instead of falling back to the TypeScript CLI. Credentials and cloud.json keep their format and private modes.
- 6010c92: Under `SCP_NATIVE=1` the native `swarm` also runs `spawn-wake` and `codex-wake`, the broker's built-in `spawn` and `codex-queue` wakers, so waking a hibernated spawn worker or a Codex thread starts no Node process. `spawn --via` and `spawn --under` an agent on another machine run natively too, so every `spawn` now stays on the native `swarm`.

## 1.3.0

### Minor Changes

- 13b456d: Under `SCP_NATIVE=1` the native `swarm` also runs join, name, leave, adopt, link, unlink, hibernate, end, machine and relink, with the TypeScript CLI's output and checks, and `swarm daemon stop|restart` run directly now knows a broker the CLI's script runs.
- 3299c8b: Under `SCP_NATIVE=1` the CLI also hands `rules`, `group`, `admin`, `spawn-env`, `holds`, `peek` and `set-peek` to the native `swarm`, with the same output, errors and exit codes.

## 1.2.0

### Minor Changes

- ec71857: Under `SCP_NATIVE=1` the native `swarm` also runs `claude ls`, `claude prune`, `claude-bg-task` and `claude-wake`, so the native broker no longer starts a Node process for its claude-bg task or wakes, and it runs that task with no CLI installed at all. Both engines now write `claude-bg` state through a temporary file of their own and take a per-session lock, so a task and a `claude prune` that overlap no longer undo each other.
- 2df08f3: Under `SCP_NATIVE=1` the CLI also hands `spawn` to the native `swarm`, in the foreground and with `--bg`: a detached worker's runner, its holds and an MCP `relay_spawn` no longer keep a Node process per worker. `--via` and `--under` an agent on another machine stay on the TypeScript CLI.

## 1.1.0

### Minor Changes

- f3cbd39: Under `SCP_NATIVE=1` the native `swarm` also runs list, status, peers, watch, log, policy and why, with the TypeScript CLI's output: `--json` keeps the key order the broker wrote, and the tables count widths as JavaScript does.
- a15d2d1: Under `SCP_NATIVE=1` the CLI also hands send, ask, ask-wait, reply, inbox, ack and show to the native `swarm`.
- 5685a48: Under `SCP_NATIVE=1` the CLI hands whoami, set-now, set-status, set-title, event and daemon to the native `swarm`, in place of the Node process where the runtime has `process.execve`. `SCP_NATIVE_TS=<verbs|*>` keeps verbs on the TypeScript CLI.

## 1.0.1

### Patch Changes

- b1c14b5: `SCP_CLAUDE_BG_EVERY_S` sets how often the broker runs its claude-bg task, in place of 120 s, in the TypeScript and the native broker alike. A test of the native broker now runs the task every second and checks that an idle broker still stops.
- b1c14b5: `core.migrate()`, the hub's `init()` and the native broker's schema migration each run in one transaction, so a cold start commits once instead of about 110 times (126 for the hub), each with its own fsync under Node's default `synchronous=FULL`. With full fsync, the core migration's median went from 55 ms to 6 ms, the hub's from 79 ms to 7 ms, and the native broker's from 482 ms to 25 ms.
- b1c14b5: Under `SCP_NATIVE=1` the native hook client starts the native broker directly (`$SCP_SWARM_BIN`, or the `swarm` in the native package, when its version matches), told its launcher in `SCP_CLI_ARGV`, instead of through the CLI's `daemon`, so no Node process stays resident above it. `SCP_NATIVE=mcp` keeps the TypeScript broker.
- b1c14b5: Under `SCP_NATIVE=1` or `mcp`, `swarm setup --cowork` and `swarm setup claude-desktop` build launchers that run the native `swarm mcp` by its absolute path while it is there, else the Node one as before, so local Cowork sessions and desktop chat keep no Node process resident. Cloud Cowork sessions still run the pinned CLI through npx.
- b1c14b5: The native broker's join (`hello {transient, claim, join}`) marks the row seen now, also right after a leave, and audits `join {handle}`, as SPEC section 6.12 and the TypeScript broker do. A session without a session key that left and joined again showed offline, so the next claim of its handle by any sessionless client took the row and its mail.
- b1c14b5: The native broker audits the hibernations its claude-bg task makes over the socket `{by: "broker"}`, as the TypeScript broker's in-process task does, instead of as the human's. It knows the task's connection by its peer pid.
- Updated dependencies [b1c14b5]
  - @scp-dev/core@0.18.10
  - @scp-dev/hub@0.13.10
  - @scp-dev/broker@0.13.10
  - @scp-dev/mcp@0.5.19

## 1.0.0

### Major Changes

- c9b8da3: 1.0.0: the swarm CLI and its native binaries are stable. The command surface and the config files keep backwards compatibility from here on. The libraries (core, broker, hub, mcp, spec) keep their own versions.

## 0.21.2

### Patch Changes

- 4069de5: `SCP_HOOK_DEADLINE_MS` sets a hook's deadline from process start, in place of the 3500 ms deadline and agy's 900 ms, in the TypeScript hook and the native `scp-hook` alike. It is for machines too loaded to meet the defaults; past the harness's own hook timeout the harness kills the hook first.

## 0.21.1

### Patch Changes

- 0f59570: `hibernate` takes `id` with `endpoint`: the endpoint id the caller expects the address to name, refused `not_found` with nothing changed when the address names another endpoint since. `swarm claude prune` and the claude-bg task pass it, so a worker renamed while they ran, whose old handle another endpoint took, never has that endpoint hibernated or cleared in its place.
- 0f59570: The native broker runs the claude-bg policy that stops and removes idle `swarm claude --bg` workers: every 120 s it starts `swarm claude-bg-task`, one run of the task the TypeScript broker runs in process, on the broker's socket as the human, with what the last run learnt kept in `claude-bg-task.json` in the relay directory. A run still going skips the next one, and its connection does not keep an idle broker running.
- Updated dependencies [0f59570]
  - @scp-dev/core@0.18.9
  - @scp-dev/broker@0.13.9
  - @scp-dev/hub@0.13.9
  - @scp-dev/mcp@0.5.18

## 0.21.0

### Minor Changes

- 448fc2a: `SCP_NATIVE=mcp` runs only the MCP server natively and keeps the TypeScript broker: `swarm setup`, `swarm claude --bg`, `swarm codex` and codex spawns and wakes mount the native `swarm mcp` directly, as under `SCP_NATIVE=1`, but the mounts carry `SCP_NATIVE=mcp`, so a native server that finds no broker starts the TypeScript one through the CLI, and every broker any session or hook starts stays TypeScript. Under `SCP_NATIVE=mcp` the native `swarm daemon` refuses to run, and mounts kept as saved have a saved `SCP_NATIVE=1` replaced with `mcp`. `SCP_NATIVE=1` still runs both natively. `swarm status` names each harness mount's MCP engine and mode next to the broker engine (`mcp` in `--json`), and warns when the broker is native while a mount asks for the TypeScript one.

## 0.20.2

### Patch Changes

- 93f45ee: A removed Claude Code background worker woken by a message keeps its endpoint. The waker sets the resumed session as `SCP_HARNESS_ORIGIN` in the session file it resumes with. A ticketed claim now lets go of the auto-named endpoint the session's hooks registered first, so no `claude-<dir>-<n>` endpoint is left beside the woken worker. When Claude Code brings the session back under a new id, the waker links the new short id to the worker's session file and records the new session id. The policy then stops the worker again, and its next wake resumes the new session.
- 0128553: Hooks keep working when the native hook client is missing, for example after an install that skipped the optional `@scp-dev/native-<platform>` package: `swarm setup` writes each hook so that it runs `scp-hook` only while that file is executable and otherwise runs the CLI through Node. Claude Code, Codex, Grok and agy get a shell guard, the Muse manifest goes through `/bin/sh`, and the OpenCode plugin checks the file before each spawn. `swarm status` and `swarm setup` warn when a hooks file runs a native client that is gone. Rerun `swarm setup --write` to rewrite existing hooks.
- Updated dependencies [93f45ee]
  - @scp-dev/core@0.18.8
  - @scp-dev/broker@0.13.8
  - @scp-dev/hub@0.13.8
  - @scp-dev/mcp@0.5.17

## 0.20.1

### Patch Changes

- f2da524: A Claude Code background session resumed with `swarm claude --bg -- --resume <session id>` keeps its endpoint when Claude Code resumes it under a new session id. The launcher puts the resumed session in the scp mount as `SCP_HARNESS_ORIGIN`, so the shim's claim carries it as `harness_origin`. A connecting claim whose hooks already registered an auto-named endpoint now takes back the endpoint that its harness session or origin owns at the name it asks for, including one the claude-bg policy hibernated when it stopped the worker. Before, such a resume was refused with `grant used` on every retry. The session then lived only on its hooks' default `claude-<dir>-<n>` root, which the policy never hibernates, so nothing could wake it.
- Updated dependencies [f2da524]
  - @scp-dev/core@0.18.7
  - @scp-dev/broker@0.13.7
  - @scp-dev/hub@0.13.7
  - @scp-dev/mcp@0.5.16

## 0.20.0

### Minor Changes

- eb2a72b: `SCP_NATIVE=1` mounts the native `swarm mcp` directly: `swarm setup`, `swarm claude --bg`, `swarm codex` and codex spawns and wakes run the native binary with no Node process resident per session, falling back to the Node mount with a note. `swarm mcp` prefers the native `swarm` (`SCP_MCP_BIN` still overrides), and the native `swarm mcp` starts the native broker itself.
- 4e3f8e5: Claude Code background workers leave `claude agents` as they hibernate: the broker runs `claude rm` right after it stops a worker `swarm claude --bg` started, and a message resumes it with `claude --bg --resume` on the same endpoint, name and directory. `claude_bg.remove` (`$SCP_CLAUDE_BG_REMOVE`) is now `on_stop` (default; `true` and `1` mean it too), `historic` (the previous behaviour: only once the endpoint is historic) or `false`. A worker in a worktree Claude made for it keeps the `historic` timing, since `claude rm` deletes that worktree. A worker whose own workers have all finished is removed too, where it used to be kept for having any worker at all, and a stopped worker whose endpoint is gone, so nothing could wake it, is removed unless it started as a root; its transcript stays for `claude --resume`.

## 0.19.0

### Minor Changes

- 704e6f2: `SCP_NATIVE=1` runs the native `swarm` broker for `swarm daemon` and on-demand starts, falling back to the TypeScript broker with a note, and `swarm status` names the broker engine.

### Patch Changes

- 4860318: Native MCP server: the Rust `scp-mcp` crate serves `swarm mcp` with the same tools, instructions, identity and channel push, opt-in under `SCP_NATIVE=1`.
- 2038a9c: An endpoint's name, mail and title never pass to an unrelated session. A claim takes over a released endpoint of another harness session only at a handle it was given (never a derived default it walked to), with the grant that endpoint spent, or from the harness process that holds it; the CLI marks its default handles with the new claim field `derived`. A session whose shim takes back its own name after its hooks claimed a default one is no longer moved back onto that default. `swarm relink --check` lists each endpoint at a background session's name, or moved off it, that another session now holds, and changes nothing.
- Updated dependencies [2038a9c]
  - @scp-dev/broker@0.13.6
  - @scp-dev/core@0.18.6
  - @scp-dev/mcp@0.5.15
  - @scp-dev/hub@0.13.6

## 0.18.8

### Patch Changes

- f092412: A hook fired by one of Claude Code's pre-warmed background spares before any session claims it no longer registers an agent named after the daemon's cwd, so a background session no longer leaves a stray auto-named endpoint on the relay beside its own. `swarm whoami` shows the agent's depth and says when it counts only this machine's tree because the parent is on another machine; SPEC section 11 says `depth` is local.
- Updated dependencies [f092412]
  - @scp-dev/core@0.18.5
  - @scp-dev/broker@0.13.5
  - @scp-dev/hub@0.13.5
  - @scp-dev/mcp@0.5.14

## 0.18.7

### Patch Changes

- Updated dependencies [4989901]
  - @scp-dev/core@0.18.4
  - @scp-dev/broker@0.13.4
  - @scp-dev/hub@0.13.4
  - @scp-dev/mcp@0.5.13

## 0.18.6

### Patch Changes

- f05c1a3: A session started with `--under` an agent on another machine, including a background session a harness daemon hosts, now links even when the claim lands before the hub link is up or before the parent's machine mirrored it: a refused link stays pending on the endpoint and the broker tries it again each time it applies other machines' endpoints. A root may link under a worker of another tree when it may message that tree's root, the worker's inbound rules admit it and the policy does not refuse it. A refusal is no longer silent: the broker logs it, `whoami` (and `relay_whoami`, `swarm whoami`) shows `link_pending` with the reason, and a launcher whose broker is not linked to the hub yet warns. The hub bridge logs when it links and unlinks.
- Updated dependencies [f05c1a3]
  - @scp-dev/broker@0.13.3
  - @scp-dev/core@0.18.3
  - @scp-dev/mcp@0.5.12
  - @scp-dev/hub@0.13.3

## 0.18.5

### Patch Changes

- 898fd9e: A Claude Code session sent to the background from its terminal keeps its name, children, grants, groups, title and unread mail. Its background process claims with the new `harness_handoff` flag, and the broker hands the origin's endpoint over even while the old terminal process still holds it, unless that process is still busy, then closes the old process's connections so it comes back under a fresh name. A fork started from another terminal stays a parallel fork with its own name. `swarm relink --dry-run` lists background sessions stranded by an older CLI next to their idle origin, and `swarm relink --live` applies them.
- Updated dependencies [898fd9e]
  - @scp-dev/broker@0.13.2
  - @scp-dev/core@0.18.2
  - @scp-dev/mcp@0.5.11
  - @scp-dev/hub@0.13.2

## 0.18.4

### Patch Changes

- d255c6e: Separate the claude bg idle stop from the spawn hold: `claude_bg.idle_after_s` and `$SCP_CLAUDE_BG_IDLE_AFTER_S` now set only the Claude Code background idle stop, and the new `spawn.idle_after_s` and `$SCP_SPAWN_IDLE_AFTER_S` set only how long a detached spawn holds a resumable worker. `lifecycle.idle_after_s` and `$SCP_IDLE_AFTER_S` stay the shared default of both.

## 0.18.3

### Patch Changes

- 5c998c2: The broker stays responsive under heavy load: indexed audit lookups, a primary-key wake check instead of a per-pass endpoint scan, refused-claim retries that back off instead of flooding, a one-day retention for refusal noise, a larger SQLite cache, and no synchronous `ps` on the main loop.
- Updated dependencies [5c998c2]
  - @scp-dev/core@0.18.1
  - @scp-dev/broker@0.13.1
  - @scp-dev/mcp@0.5.10
  - @scp-dev/hub@0.13.1

## 0.18.2

### Patch Changes

- fa0fd3c: The idle stop and `swarm claude prune` no longer keep a Claude Code background session whose only running Bash tool command is an inbox poll loop (`swarm inbox --wait` in a loop with nothing but shell keywords, `echo`, `sleep` and piped filters without file operands): it counts as idle, even while Claude Code shows it busy, unless its endpoint has unread mail; any other command, such as a CI watch loop, still keeps it. Bash tool shells started without a shell snapshot also count as running commands. `swarm inbox --help` says messages arrive by themselves, so never poll in a loop.
- Updated dependencies [f65ee3e]
- Updated dependencies [fa0fd3c]
  - @scp-dev/core@0.18.0
  - @scp-dev/broker@0.13.0
  - @scp-dev/hub@0.13.0
  - @scp-dev/mcp@0.5.9

## 0.18.1

### Patch Changes

- 4f8d617: A background session that a harness daemon hosts, and resumes or revives in a process of its own, keeps its name, place and mail: a claim with no grant that lineage places nowhere takes back the released row of the same harness session, a holder whose process ended counts as released, and a session's own hook endpoint is never its lineage parent. `swarm claude --bg --resume` reuses the name, grant and parent request of the session's previous mount, also when the resume forks a new session id. `swarm relink` puts an auto-named root back on the endpoint its grant named and placed, and a takeover by a root moves it under that row's parent, bound by that row's caps as well as its own, and takes the grant that row spent. A shim whose session's hook endpoint is still connected is never placed under that endpoint.
- Updated dependencies [673d1be]
- Updated dependencies [4f8d617]
  - @scp-dev/broker@0.12.1
  - @scp-dev/core@0.17.1
  - @scp-dev/hub@0.12.2
  - @scp-dev/mcp@0.5.8

## 0.18.0

### Minor Changes

- 5bec4a0: Agent names survive client restarts: a session resumed in process rehomes its fresh endpoint onto its named one, a forked Claude Code session claims the session it forks as `harness_origin` and takes that endpoint back, and a resume takes back a row whose harness process no longer runs inside a broker restart's grace window. New `relink` method and `swarm relink [--dry-run]` repair endpoints stranded earlier, for the human at a terminal.

### Patch Changes

- Updated dependencies [5bec4a0]
  - @scp-dev/core@0.17.0
  - @scp-dev/broker@0.12.0
  - @scp-dev/hub@0.12.1
  - @scp-dev/mcp@0.5.7

## 0.17.2

### Patch Changes

- Updated dependencies [78c00d4]
  - @scp-dev/hub@0.12.0
  - @scp-dev/broker@0.11.3
  - @scp-dev/mcp@0.5.6

## 0.17.1

### Patch Changes

- a2c4406: Durable codex exec and grok spawns: a codex exec worker is held and revived by the thread id its output names when its hooks report none, with its prompt in argv or on stdin; a grok -p worker's durable ref leaves out the allow rules launch adds again, so it fits. A handback says the worker stays resumable after its idle time only when its hold is durable, and a send to a held or hibernated worker reports that it wakes it.
- 226c2e8: The idle stop and `swarm claude prune` keep a Claude Code background session while a Bash tool command still runs under it, such as a `run_in_background` command left running when its turn ended, and `swarm claude ls` shows it as `kept: running a background command`. An unreadable process table keeps every live session.
- 075a127: A hibernated endpoint (any provider but `spawn`) wakes only for mail sent after its hibernation began; unread mail it already had stays queued and wakes nothing, and the wake request's unread count still counts it. Local agent facts gain `unread_at`. The Claude background idle stop no longer keeps a worker for unread mail, runs its waker after a stop or removal only for mail newer than the first read, and stops a finished worker after 120 s by default (`stop_after_s`).
- Updated dependencies [a2c4406]
- Updated dependencies [075a127]
  - @scp-dev/core@0.16.0
  - @scp-dev/broker@0.11.2
  - @scp-dev/hub@0.11.2
  - @scp-dev/mcp@0.5.5

## 0.17.0

### Minor Changes

- 6adf46a: A detached `swarm spawn` of a resumable harness holds its worker for `lifecycle.idle_after_s` (default 10 minutes) and then hibernates it, revivable, when it has a parent (`--no-durable` opts out); `agents` counts the not-done `subagents` of the root's current session.
- 6adf46a: `swarm claude prune --unhibernate-unrecorded` clears a `claude-bg` hibernation left on a background session `swarm claude --bg` did not start, and stops nothing.

### Patch Changes

- Updated dependencies [6adf46a]
  - @scp-dev/core@0.15.0
  - @scp-dev/broker@0.11.1
  - @scp-dev/hub@0.11.1
  - @scp-dev/mcp@0.5.4

## 0.16.0

### Minor Changes

- b43ec2c: An idle Claude Code background worker `swarm claude --bg` started stops after `lifecycle.idle_after_s` (default 10 minutes) and stays wakeable; `SCP_HISTORIC_AFTER_S` or `historic_after_s` sets when an agent turns historic, and `agents` reports live `subagents`.

### Patch Changes

- ddec3dd: The idle stop leaves alone background sessions `swarm claude --bg` did not start, whose revival could not take their endpoint back, and creates its state directory before writing to it.
- 309edd6: A shell keeps its identity when the process table is large or slow: the ps read takes output past 1 MiB, shell commands wait up to 5 s for it (hooks keep 1.5 s), a failed read no longer crashes the walk with a second read, and the shell is told the table could not be read instead of that no harness runs it.
- Updated dependencies [1538046]
- Updated dependencies [b43ec2c]
  - @scp-dev/core@0.14.0
  - @scp-dev/broker@0.11.0
  - @scp-dev/hub@0.11.0
  - @scp-dev/mcp@0.5.3

## 0.15.1

### Patch Changes

- 968c1d2: The local broker no longer caps a day's messages unless `SCP_DAILY_CAP` sets one. A hub keeps its 2000 a day.
- Updated dependencies [968c1d2]
  - @scp-dev/core@0.13.1
  - @scp-dev/broker@0.10.1
  - @scp-dev/hub@0.10.3
  - @scp-dev/mcp@0.5.2

## 0.15.0

### Minor Changes

- 770d3ec: Add --under ADDR to harness launchers, including background claude sessions, to link through the session claim to a local or cross-machine parent without minting a grant.
- 770d3ec: Record runner workers, show runner attach and cached status in list and peek, and stop remote workers through swarm end.

### Patch Changes

- Updated dependencies [770d3ec]
  - @scp-dev/core@0.13.0
  - @scp-dev/broker@0.10.0
  - @scp-dev/hub@0.10.2
  - @scp-dev/mcp@0.5.1

## 0.14.0

### Minor Changes

- 936f194: A hibernation whose ref is a revive record (harness, session, cwd, argv, via) makes the endpoint revivable: its view shows `revivable: true`, each waker run gets a one-time wake ticket, and the resumed session's claim with that ticket takes the same endpoint back with its mail, place, title and groups. A revivable endpoint is never renamed out of its handle or deleted while it sleeps. Durable spawns are revivable as they are, and the `claude-bg` waker now hibernates stopped and removed Claude Code background workers with a revive record, writes the ticket into the session's MCP config before `claude respawn` or `claude --bg --resume`, declines sessions `swarm claude --bg` did not start and declines `gone` when the transcript is gone. `swarm mcp` claims with `$SCP_WAKE_TICKET` and falls back to a plain claim when the ticket is spent.
- 88edeea: The broker stops a Claude Code background worker that `swarm claude --bg` started once it is done and idle for 600 s, and removes it once historic, never touching roots, orchestrators, attached sessions or ones with unread mail, and never forcing `claude rm`. The endpoint stays hibernated by the new `claude-bg` waker (`swarm claude-wake`), which respawns a stopped worker or resumes a removed one in its directory when a message arrives. `swarm claude ls` lists background sessions with their role and `swarm claude prune` applies the policy at once. The broker gains in-process tasks and the human-only `agents` method; the core gains `localAgents` and `brokerHibernate`.

### Patch Changes

- Updated dependencies [936f194]
- Updated dependencies [88edeea]
  - @scp-dev/broker@0.9.0
  - @scp-dev/core@0.12.0
  - @scp-dev/mcp@0.5.0
  - @scp-dev/hub@0.10.1

## 0.13.0

### Minor Changes

- 7692493: Historic agents: an agent with no activity (a call, a hook, a read or a message to it) for `LIMITS.historicAfterS` (3600 s, `Infinity` disables it) is historic. `list`, `peers` and `snapshot` leave it out unless `all` or `historic` is set, views carry `active_at` and `historic: true`, and mail, wake and reach are unchanged. Endpoints gain a `mail_at` column. The hub derives the flag from mirrored `active_at` and the traffic it sees, filters its `list`, and serves `/v1/dashboard/overview` and `/v1/dashboard/graph` without historic agents unless `historic=1`. `relay_list` and `relay_peers` take `historic`, and `swarm list` and `swarm peers` show them with `--all` and count what they hide. SPEC section 11.4 describes it.
- 6448ba2: Run hooks in the broker through an optional RPC with deadline notifications and confirmation after output is written. `swarm setup` installs a native hook client from the matching `@scp-dev/native-*` package when one is present (`--engine auto|ts|native`).
- 7692493: A spawn without scope flags no longer caps the worker to its parent: the grant carries no caps, so the worker has the default reach and messages its siblings, its whole tree and the roots.

### Patch Changes

- Updated dependencies [7692493]
- Updated dependencies [7692493]
- Updated dependencies [6448ba2]
  - @scp-dev/core@0.11.0
  - @scp-dev/hub@0.10.0
  - @scp-dev/broker@0.8.0
  - @scp-dev/mcp@0.4.0

## 0.12.3

### Patch Changes

- 14ea99a: The broker's hot paths no longer scale with every endpoint it ever saw. A hello reads only the claimed row instead of every endpoint's view, `list` and `snapshot` read only rows they could show, and calls that visit every row derive each row's scope once per request. Ended subagent and lineage child rows offline for a day with no unread mail are retired by the sweep (`endpointRetireS`, `Infinity` keeps them). A hook's process table read gives up after 1.5 s.
- 14ea99a: A hook's deadline counts from process start: 3.5 s, so a cold start plus a busy broker stays inside the harnesses' 5 s hook timeout, and its connect retry fits in what is left. Connect retries back off from 50 ms to 400 ms. The CLI, its hooks and the MCP shim no longer fail when the working directory cannot be read: they fall back to the payload's `cwd`, `$PWD`, `HOME` or `/`, and a hook that fails still exits 0 with at most one stderr line.
- Updated dependencies [14ea99a]
- Updated dependencies [14ea99a]
  - @scp-dev/core@0.10.1
  - @scp-dev/hub@0.9.1
  - @scp-dev/broker@0.7.3
  - @scp-dev/mcp@0.3.8

## 0.12.2

### Patch Changes

- 6881d37: The Cowork plugin works in cloud sessions: the `--cowork-only` guard also accepts `CLAUDE_CODE_ENTRYPOINT=remote_cowork`, the plugin falls back to `npx -y @scp-dev/cli@<version>` pinned to the building CLI when the host paths are missing, and a cloud session without a relay directory starts no broker.
- Updated dependencies [6881d37]
- Updated dependencies [6881d37]
  - @scp-dev/hub@0.9.0
  - @scp-dev/core@0.10.0
  - @scp-dev/mcp@0.3.7
  - @scp-dev/broker@0.7.2

## 0.12.1

### Patch Changes

- e536f39: A Codex desktop or IDE thread is one endpoint: the MCP shim an app server starts per thread claims nothing until a tool call names its thread, then joins the endpoint its hooks claim, and the desktop app is recognised when codex options precede `app-server`. A Codex child thread's hooks claim a subagent under the root thread, and ephemeral forks the app makes claim no endpoint.

  Connecting to a busy or restarting broker is retried with backoff within a budget (3 s for hooks, longer for commands, shims and the codex waker), a running broker that keeps refusing is reported busy instead of sandboxed, a hook that gives up says so in one stderr line, and the broker asks for a larger listen backlog.

- Updated dependencies [e536f39]
  - @scp-dev/mcp@0.3.6
  - @scp-dev/broker@0.7.1

## 0.12.0

### Minor Changes

- 6e8e028: Wake Codex desktop, IDE and finished `codex exec` threads with the new `codex-queue` broker wake: the broker queues messages into the thread with `codex queue` and opens it in the desktop app when nobody else holds it. Codex threads an app server shares are their own endpoints, and `swarm codex --resume` refuses a thread another surface holds with a `codex fork` hint.
- 12259a0: Build a local Claude Cowork plugin with guarded hooks and MCP, a dedicated harness label and attached-folder handles.
- 12259a0: Sessions of the Claude desktop app's Code tab are labelled `claude-desktop` and Codex desktop app threads `codex-desktop`, with the provider's hook format; dashboards show them with the Claude and Codex icons.
- 12259a0: `swarm setup` writes every mount and the Claude Code and codex hooks by absolute paths (a node script as absolute node plus its real path), so desktop apps that start them without the shell's PATH find `swarm`; entries an earlier setup wrote with a bare `swarm` are rewritten in place. `swarm setup claude-desktop` builds `scp.mcpb`, a Claude desktop chat extension.

### Patch Changes

- Updated dependencies [6e8e028]
- Updated dependencies [12259a0]
  - @scp-dev/core@0.9.0
  - @scp-dev/broker@0.7.0
  - @scp-dev/mcp@0.3.5
  - @scp-dev/hub@0.8.3

## 0.11.3

### Patch Changes

- Updated dependencies [bba5dc8]
  - @scp-dev/hub@0.8.2
  - @scp-dev/broker@0.6.4
  - @scp-dev/mcp@0.3.4

## 0.11.2

### Patch Changes

- Updated dependencies [906bb6c]
  - @scp-dev/hub@0.8.1
  - @scp-dev/broker@0.6.3
  - @scp-dev/mcp@0.3.3

## 0.11.1

### Patch Changes

- Updated dependencies [bce21aa]
  - @scp-dev/hub@0.8.0
  - @scp-dev/core@0.8.0
  - @scp-dev/broker@0.6.2
  - @scp-dev/mcp@0.3.2

## 0.11.0

### Minor Changes

- d4c599a: Launchers attribute what they start: `swarm claude` (also `--bg`), `codex`, `muse`, `pi`, `opencode`, `agy`, `grok` and `t3code` run from an agent's shell mint the grant `swarm spawn-env --name N` would mint there, with the agent's own authority, so the new session links under that agent without `env $(swarm spawn-env ...)`. `swarm claude --bg` prints `under me/<agent>`. A grant minted for the session in `$SCP_GRANT` still applies, `--root` starts a root, a resumed session keeps its place, a plain terminal is unchanged, and a failed mint warns and launches unlinked.

### Patch Changes

- b866b51: A stop no longer holds a session that a message wakes anyway (a wake with a live waker, as under `swarm claude`): it shows the worker messages already unread and lets the turn end, and the waker brings the later ones. A held stop now counts a worker only while it or its `swarm spawn` process still runs, comparing the process start time as well as the pid, so a spawn that died before its worker joined, or a worker whose harness and spawn are both gone, no longer keeps it waiting. `swarm setup` gives the Claude Code and Codex stop hooks the status line "waiting for worker messages (swarm)".
- Updated dependencies [a4ebb80]
- Updated dependencies [b866b51]
  - @scp-dev/core@0.7.1
  - @scp-dev/broker@0.6.1
  - @scp-dev/hub@0.7.3
  - @scp-dev/mcp@0.3.1

## 0.10.0

### Minor Changes

- adff5e5: A message to a stopped in-process subagent wakes its root: the root's waker is pushed the message tagged `for` the subagent (framed to continue it by its id), the subagent shows the root's wake and stays idle while that waker lives, and the message stays unread for the subagent without being shown twice. An agent now adopts a local root it may message directly (from its session or its shell), a child under another parent is still asked to consent, and `swarm join --under` in a codex sandbox that blocks the relay socket names `relay_join {under}` and the codex setting instead of a bare socket error; the relay dashboard words hook and spawn wakes.
- adff5e5: Wakeable spawns: a codex exec, agy -p, grok -p or muse exec worker stays held after its run (wake `spawn-resume`), and each message resumes the same harness session and hands the run back as a reply, until `--idle`, `swarm end <worker>` (`spawn_end`) or a signal. `--durable` hibernates the worker instead, also after a crash or broker restart, and the broker's built-in `spawn` waker resumes it on the next message as the same endpoint (a one-time wake ticket), keeping its labels, groups, peek and caps.

### Patch Changes

- Updated dependencies [adff5e5]
- Updated dependencies [adff5e5]
  - @scp-dev/core@0.7.0
  - @scp-dev/broker@0.6.0
  - @scp-dev/mcp@0.3.0
  - @scp-dev/hub@0.7.2

## 0.9.0

### Minor Changes

- 03447b6: T3 Code harness. Codex and Claude Code sessions that T3 Code runs claim harness `t3code` (from T3 Code's codex originator, or a T3 Code server as the harness's parent) while their hooks keep the provider's output format, and `swarm setup` reports T3 Code, which needs no setup of its own. `swarm t3code [--name N] --thread <id> [--base-dir DIR]` holds an endpoint for one T3 Code thread and wakes it: each batch of relay messages goes to the thread over T3 Code's WebSocket API, starting a turn when it is idle or steering the active run, retried every 2 s. It advertises the new wake value `t3code`, finds the server and a token by itself, and refuses to start without a server, a token or the thread. The relay overview draws the T3 Code mark.

### Patch Changes

- Updated dependencies [03447b6]
  - @scp-dev/core@0.6.0
  - @scp-dev/broker@0.5.1
  - @scp-dev/hub@0.7.1
  - @scp-dev/mcp@0.2.4

## 0.8.0

### Minor Changes

- 7600fb6: Wake hooks for hibernated sessions and remote spawn runners. A provider marks a session hibernated with `swarm hibernate --wake <provider> --ref <ref>`: it shows as `hibernated` (wakeable, never offline), and a delivery to it runs the provider's configured waker, which brings the session back to reclaim its endpoint and drain its queue. A machine whose bridge is down can register a signed wake webhook with `swarm machine wake-url`. `swarm spawn --via <runner>` hands the spawn to a configured runner that starts the session on another machine, where it shows under its parent through a cross-machine link and hands back to it.

### Patch Changes

- Updated dependencies [7600fb6]
  - @scp-dev/core@0.5.0
  - @scp-dev/broker@0.5.0
  - @scp-dev/hub@0.7.0
  - @scp-dev/mcp@0.2.3

## 0.7.0

### Minor Changes

- 4fbdc8f: `swarm agy` and `swarm grok` run the harness headless and wake it: the launcher holds the endpoint, and each batch of new messages becomes a turn that resumes the same conversation (`agy --conversation <id> -p`, `grok --resume <id> -p`). grok's session id is preassigned with `-s`; agy's scp hooks report the conversation it opened. The endpoint advertises the new wake values `agy-resume` and `grok-resume`. Interactive flags are refused.
- 53c05c3: `swarm muse [--name N] [--resume S] [--approval-mode never|on-request|untrusted] [-- muse serve args...]` runs a headless Muse session through `muse serve` that relay messages wake: each message starts a turn on the idle session or steers the running one, and the agent's replies print to standard output. It advertises the new wake value `muse-serve`, honours `swarm spawn-env` grants through a launch file the session's shim and hooks read, and fails loudly when the session's scp mount never joins. A prompt made of relay messages no longer becomes the session's inferred title.

### Patch Changes

- Updated dependencies [4fbdc8f]
- Updated dependencies [53c05c3]
  - @scp-dev/core@0.4.0
  - @scp-dev/broker@0.4.2
  - @scp-dev/hub@0.6.3
  - @scp-dev/mcp@0.2.2

## 0.6.0

### Minor Changes

- a064e0f: `swarm claude --bg [--name N]` starts a Claude Code background session that claims its name and the caller's grant through a passed `--mcp-config`, so `env $(swarm spawn-env --name N)` links it under the caller and messages wake it through its inbox; it prints the short id and the address. `swarm claude attach <id|name> [--name N]` attaches, renaming the endpoint first, and `swarm claude --resume <id>` of a live background session attaches to it.

### Patch Changes

- b8d27cf: A resumed Claude Code session takes back its offline endpoint by its harness session id, and `swarm name <handle> --take-over` merges a stranded session onto its old endpoint.
- Updated dependencies [b8d27cf]
  - @scp-dev/core@0.3.1
  - @scp-dev/broker@0.4.1
  - @scp-dev/hub@0.6.2
  - @scp-dev/mcp@0.2.1

## 0.5.0

### Minor Changes

- 22e3409: Messages wake idle Claude Code sessions that run without channels, such as `claude --bg`: the scp MCP server queues each delivery as the next turn on the session's own inbox socket and advertises wake `claude-inbox`.
- e17aac8: Linking fixes. `swarm codex` honours a spawn-env grant (`env $(swarm spawn-env ...) swarm codex`): its MCP shim and channel spend the grant, so the session binds under the grant's parent with its title instead of coming up as a root. `swarm join` and other self-authenticating commands work from codex's sandboxed shell: the codex sandbox markers are recognised, and when the sandbox hides the harness process the CLI falls back to the binding the session's MCP shim records. An agent can now ask to adopt a root session: `swarm adopt <child>` from the agent's shell sends the child a link request, which the child accepts with `swarm link accept <id>`, the `relay_link_accept` tool or its own `swarm join --under`. The human at a terminal can adopt under a live parent with `--parent` even when the terminal inherited that parent's `$SCP_NAME`.

### Patch Changes

- Updated dependencies [22e3409]
- Updated dependencies [e17aac8]
  - @scp-dev/core@0.3.0
  - @scp-dev/mcp@0.2.0
  - @scp-dev/broker@0.4.0
  - @scp-dev/hub@0.6.1

## 0.4.0

### Minor Changes

- b571297: A session can be linked under a parent on another machine of the same account: `swarm join --under me/<machine>/<handle>` from the session, or `swarm adopt <child> --parent me/<machine>/<handle>` by the human at its terminal. The child stays a root of its own machine and records the parent as a remote address that its bridge mirrors, so every machine and the hub show it as the parent's child, and the dashboard graph and Sessions tree draw it under the parent with its machine tag. The parent and the child reach each other both ways through the hub, a link that would close a cycle is refused, and `swarm unlink` clears it.

### Patch Changes

- d1570ab: An ended session no longer advertises its wake: a hook's session_end, an exited harness process, a closed waker past its grace and a takeover clear it, while a live waker still keeps it, and the OpenCode waiter of a session that left sets none. A leftover mesh.json loads the mesh only when it is enabled, and a CLI without the mesh module warns and runs without it.
- Updated dependencies [b571297]
- Updated dependencies [d1570ab]
  - @scp-dev/core@0.2.0
  - @scp-dev/broker@0.3.0
  - @scp-dev/hub@0.6.0
  - @scp-dev/mcp@0.1.9

## 0.3.1

### Patch Changes

- 100a961: Ambient pi swarms come up and stay clean. A broker whose state directory was wiped or whose socket another broker took over stops, so its shims reconnect to the live one. A pi session starts its shim only once the previous one exited and reports a shim that could not claim the endpoint, and a shim exits once its harness is gone. A named relaunch, or a session its harness restarted in process, takes back its own endpoint instead of minting a `-2`. A broker linked again under a new machine name relabels its endpoints, and bridges drop the rows of released machines and of their own former name. `swarm --version` reads the installed package.json, and a closed stdout pipe ends a command quietly.
- Updated dependencies [100a961]
- Updated dependencies [100a961]
  - @scp-dev/core@0.1.6
  - @scp-dev/broker@0.2.1
  - @scp-dev/hub@0.5.1
  - @scp-dev/mcp@0.1.8

## 0.3.0

### Minor Changes

- 868ec53: Same-machine traffic shows on the dashboard. A linked broker reports metadata of deliveries between its own endpoints to the hub in batched `local_events` notifications: sender and recipient handles, kind, time and hashed message and thread ids, never a body, note, label or title. The hub counts them in the graph's message edges and streams them to watchers and the dashboard as `message` events marked `local`. `mirror_local: false` in `cloud.json` turns it off.
- 241807f: `swarm opencode [--name N]` runs OpenCode with the user's own config and arguments, wake on, and refuses to start without the current plugin. The OpenCode plugin's waiter now runs from load, so a freshly started OpenCode advertises `opencode-plugin` and a message opens a session when none is open yet.

### Patch Changes

- 8c02d45: `swarm codex`, `swarm claude` and `swarm pi` pass every argument through untouched and honour your own config: the codex app-server now gets your `--profile`, model, sandbox and approval settings, `swarm codex --resume THREAD` reopens a thread in the TUI too, and a `--` after harness arguments reaches the harness. `swarm claude` adds the scp channel after your arguments so a prompt is never taken as a channel, accepts `--as`, and refuses to start without a wake-capable scp mount, naming `swarm setup --write`. `swarm pi` keeps pi's own `--name`.
- 0a511fc: A claim that names no harness takes it from the harness process it runs under: `--as` commands, the MCP shim, hooks and `swarm join` infer it from the shell's process walk (claude, codex, opencode, pi, muse, agy, grok, gemini) or the harness's environment before falling back to `cli`, `hook` or `mcp`. Those generic harnesses never replace a known one, and a row created with one heals to the harness of its next claim. Claude Code hook text now fits Claude Code's caps (8000 characters and 200 lines of context, 2000 and 20 of a stop reason): bodies that would be cut end in `[truncated, N more chars: swarm show <id>]`, and the new `swarm show <id>` prints a delivered message whole. A hook shows up to 7168 bytes of wrapped messages at once (was 4096). `swarm up` ends with the wake-enabled launch of each installed harness.
- Updated dependencies [868ec53]
- Updated dependencies [0a511fc]
  - @scp-dev/hub@0.5.0
  - @scp-dev/broker@0.2.0
  - @scp-dev/core@0.1.5
  - @scp-dev/mcp@0.1.7

## 0.2.4

### Patch Changes

- Updated dependencies [5be17ee]
  - @scp-dev/hub@0.4.0
  - @scp-dev/broker@0.1.6
  - @scp-dev/mcp@0.1.6

## 0.2.3

### Patch Changes

- 2c90f37: `swarm setup` approves the Muse plugin's hooks after installing it, so a headless `muse exec` worker joins the relay, and matches Muse's canonical plugin path on symlinked homes.
- fe06b48: The pi extension targets @earendil-works/pi-coding-agent, the renamed pi package
- cc8413e: `swarm pi` works from the published CLI: the pi extension now ships inside the package as `dist/pi-extension.js`.
- 44d3bf6: Endpoints advertise how they wake when idle: `wake` is `channels`, `pi`, `opencode-plugin`, `codex-app-server` or null, set by whatever connects (the channels MCP shim, the pi extension, the OpenCode plugin waiter, the Codex launcher) and carried in `EndpointView`, the bridge mirror and the hub. `swarm list` gets a WAKE column, an idle agent no message wakes shows `idle (next turn)`, and send results say `delivered; waking it` or `delivered; it sees this at its next turn` for an idle recipient. Claude Code subagent handles are now `<parent>-<short type>-<id4>` from the parent's current handle, and a subagent's title comes from the description its parent launched it with.
- Updated dependencies [44d3bf6]
  - @scp-dev/core@0.1.4
  - @scp-dev/broker@0.1.5
  - @scp-dev/hub@0.3.1
  - @scp-dev/mcp@0.1.5

## 0.2.2

### Patch Changes

- 4422a53: A session started by hand can sit under an orchestrator: `swarm join --under <parent>` (MCP `relay_join` with `under`) links the session itself under an agent it may message, taking on a spawned worker's place and scope; `swarm adopt <child> [--parent <p>]` links any local root agent and its subtree, for the human at a terminal (an agent without one is refused); `swarm unlink [<child>]` puts it back at the root, for the human unless the policy sets `defaults.unlink: "self"`. Cycles are refused, both are audited as `adopt` and `unlink`, a linked session's later claims take it back where it sits, and the bridge resyncs so the hub, the other machines, `swarm list --tree`, the dashboard tree and the graph show the new parent.
- Updated dependencies [4422a53]
- Updated dependencies [171958d]
  - @scp-dev/core@0.1.3
  - @scp-dev/broker@0.1.4
  - @scp-dev/hub@0.3.0
  - @scp-dev/mcp@0.1.4

## 0.2.1

### Patch Changes

- ebd50b6: Sessions join the relay on demand: `swarm join [<handle>]` (MCP `relay_join`) puts the session that runs the shell on the relay, hooked or not, and names it once; `swarm name <handle>` renames a root session in place, keeping its id, mail, threads and relations, refusing a handle another endpoint holds (a spawned worker only with the policy's `defaults.rename: "self"`), and the hub renames its mirror in place; `swarm leave` (MCP `relay_leave`) takes it offline with its mail kept. `swarm setup --join manual` keeps hooked sessions off the relay until they join; `auto` stays the default. A send to an agent no live session holds says `queued: no live session holds <addr>`, and `--live` (MCP `live: true`) refuses it with `not_live` instead of queueing; `swarm list` shows live endpoints by default and offline ones with `--all`. `swarm claude` without `--name` asks the session to pick its own name with `swarm name`.
- 558955e: Add swarm codex to wake idle sessions and run ambient workers on relay messages.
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
  - @scp-dev/broker@0.1.3
  - @scp-dev/mcp@0.1.3

## 0.2.0

### Minor Changes

- 90e8f69: `swarm pi [--name N]` runs pi with the new `@scp-dev/pi` extension: the relay tools become pi tools, and each new message steers a running turn or wakes an idle session to run one. A session started again with the same name receives what arrived while it was closed.

## 0.1.3

### Patch Changes

- f84dc9b: A bridge the hub revoked or replaced links again after `swarm login`, `swarm cloud enable` or `swarm up`, through the new `bridge_relink` call; a broker started before its cloud config existed restarts to pick it up. `swarm daemon stop` and `swarm daemon restart` stop or replace the running broker.
- 7c91739: Idle Claude Code sessions wake on peer messages. `swarm claude [--name N] [claude args...]` starts Claude Code with the scp channel loaded, and `swarm setup`, `swarm up` and `swarm mcp install --harness claude` mount its MCP server with `--channels`. The server pushes only to a client that declares `claude/channel` or that `swarm claude` started, so other sessions keep the hook path. An inbox wait that runs into the 50 s cap says so.
- Updated dependencies [f84dc9b]
- Updated dependencies [7c91739]
  - @scp-dev/broker@0.1.2
  - @scp-dev/mcp@0.1.2

## 0.1.2

### Patch Changes

- Updated dependencies [f83cab6]
  - @scp-dev/core@0.1.1
  - @scp-dev/hub@0.1.1
  - @scp-dev/broker@0.1.1
  - @scp-dev/mcp@0.1.1

## 0.1.1

### Patch Changes

- 3ab9bde: Package README with the npm badge and install line.

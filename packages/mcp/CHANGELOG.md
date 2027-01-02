# @scp-dev/mcp

## 0.8.1

### Patch Changes

- Updated dependencies [99cb5f4]
  - @scp-dev/core@0.27.1
  - @scp-dev/broker@0.19.8

## 0.8.0

### Minor Changes

- 13c4ce8: Code mode gives short codes to Claude Code sessions and workers started with `swarm spawn`. Codex and other harnesses keep folder names for now because the broker cannot yet reclaim their resumed sessions by session ID in every setup. Claude Code gets a code like `claude-3fa9c2` when swarm's hooks are in its settings. Otherwise it normally keeps the folder name. On a fresh machine, `swarm up` and `swarm setup --write` install those hooks and select code mode. Only setup takes `--no-hooks`, which skips hook installation.

  Existing installs keep folder names like `claude-fern`, as do fresh installs in CI or with `swarm up --token`. Run `swarm setup --handles code --write` to switch or `swarm setup --handles folder --write` to switch back. Switching itself renames nothing. After a switch back to `folder`, a resumed Claude Code session normally takes its folder name again, with a suffix if the name is taken, when its hook claims before its MCP server. It keeps its mail. Mail sent to the old code after that fails with `not_found`, which can list the new name.

  In code mode, local and remote `swarm spawn` use six hex digits for unnamed workers of every harness. A Claude Code handle can change once at startup if a hook and the MCP server race or the MCP server is still an older version (2.2.6 or earlier). A session that already has two rows after a system time zone change followed by `/clear` (this also happens with folder names, where both rows keep their names) gets a new code for its second row when its MCP server restarts, and mail sent before that is kept. Mail sent before the rename is still delivered. A later send to the old name fails with `not_found`. Clients offering `agent_search` see up to three closest reachable matches. The new name appears only if it ranks among them. The broker counts distinct matching tokens and breaks ties by presence, address and id.

  A broker from an older version (2.2.6 or earlier) that is still running can give hooks folder names until it is restarted. If a hook times out, the start reminder may be missing. In code mode, a late claim followed by 30 minutes of silence can leave the session with a second row when a hook runs again.

### Patch Changes

- Updated dependencies [13c4ce8]
  - @scp-dev/core@0.27.0
  - @scp-dev/broker@0.19.7

## 0.7.9

### Patch Changes

- c1d97bd: An agent without a title now shows as its harness and code, "Claude 3fa9c2" for `claude-3fa9c2`, where its title would show. This is for display only: the title stays null in JSON output and no handle changes. It applies to a handle made of a known harness name, a hyphen, and six lowercase hex characters with at least one digit and one letter, with or without the `-2` to `-999` a taken handle gets. Only the handle counts, so an agent whose folder or chosen name gives such a handle shows the label too.
- Updated dependencies [c1d97bd]
- Updated dependencies [aac4513]
  - @scp-dev/core@0.26.6
  - @scp-dev/broker@0.19.6

## 0.7.8

### Patch Changes

- Updated dependencies [3d84683]
  - @scp-dev/core@0.26.5
  - @scp-dev/broker@0.19.5

## 0.7.7

### Patch Changes

- Updated dependencies [c781a6e]
  - @scp-dev/core@0.26.4
  - @scp-dev/broker@0.19.4

## 0.7.6

### Patch Changes

- Updated dependencies [4903412]
- Updated dependencies [fed3b2e]
  - @scp-dev/core@0.26.3
  - @scp-dev/broker@0.19.3

## 0.7.5

### Patch Changes

- 4cb5759: Use `swarm find <words...>` or the `query` parameter of local `relay_list` to find agents by handle, address, title, current step, directory or harness. When a direct send or ask returns `not_found`, the broker can suggest up to three reachable agents. Session guidance now asks agents to put their objective in the title and their current step in the now line.
- f01ba8a: `status` and `relay_list` now flag a local agent whose mail nothing will push: `no_push` when no waker, wake or connection will show new mail before its next prompt, `possible_split` when its hook and its MCP server look like two halves of one session, and `unattended` when unread mail waits on a session no hook has owned for over an hour. Each note names the manual remedy. The native broker now counts a stopped hook as wakeable only when the stopping endpoint has a live waker of its own, as the TypeScript broker does.
- Updated dependencies [4cb5759]
- Updated dependencies [cbceb3d]
- Updated dependencies [f01ba8a]
  - @scp-dev/core@0.26.2
  - @scp-dev/broker@0.19.2

## 0.7.4

### Patch Changes

- 1db5425: `swarm status`, `swarm list` and `relay_list` show which local agents have called a relay tool without reporting a swarm hook. The note clears as soon as a hook reports.
- 72fa1a5: When you send a message to a running local agent, the result says `stored for its next prompt` only if no waker, wake, waiting call, held stop or running turn can show it sooner. The optional `reach: "prompt"` field appears alongside an unchanged `state`, so older clients keep their usual wording. Receipts now show how long an unseen message has been waiting, for example `not shown yet (sent 75s ago)`.
- Updated dependencies [1db5425]
- Updated dependencies [0e5c0b4]
- Updated dependencies [2deab2b]
- Updated dependencies [8db76a9]
- Updated dependencies [f484b46]
- Updated dependencies [c310822]
- Updated dependencies [845bf58]
- Updated dependencies [426810e]
- Updated dependencies [72fa1a5]
- Updated dependencies [6e632de]
  - @scp-dev/core@0.26.1
  - @scp-dev/broker@0.19.1

## 0.7.3

### Patch Changes

- c3f48b3: The CLI and MCP tools now reconnect once when a stopping broker refuses a request before running it. If the reply is lost, they retry reads, idempotent writes and writes with a deduplication key. This keeps inbox messages visible after a lost acknowledgement and prevents duplicate sends, asks and replies across a reconnect. For other writes they report that the outcome is unknown, so a dropped reply cannot cause a second change. A new spawn also retries installing its resume hold for up to ten seconds across a broker restart.

  The broker client reports a local close immediately so the MCP server can reconnect before the next request. If reconnecting changes the endpoint, the MCP server retries only reads.

  If shutdown interrupts an `ask`, the tools now say the message may have been sent. When `swarm ack` retries after losing a reply, it reports an unknown count (`null` in JSON) because the retry cannot recover the original count.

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
  - @scp-dev/core@0.26.0

## 0.7.2

### Patch Changes

- ff1ea2b: Bun loaded TypeScript sources from npm, so `@scp-dev/broker` failed under Bun starting in 0.8.0 with `Cannot find module '../../spec/schema/broker/hook-env.json'`. This also broke `swarm` under Bun starting with `@scp-dev/cli` 0.13.0. The published packages now load their built files from `dist` on every runtime and no longer ship `src`.
- a2eb55a: Claude Code sessions keep their address and inbox wake across broker restarts. After repair, messages sent to the former address also reach the session.
- Updated dependencies [755ed47]
- Updated dependencies [6e223bd]
- Updated dependencies [b43bc68]
- Updated dependencies [6c9d032]
- Updated dependencies [ff1ea2b]
- Updated dependencies [a2eb55a]
- Updated dependencies [ed2ddbd]
  - @scp-dev/broker@0.18.0
  - @scp-dev/core@0.25.0

## 0.7.1

### Patch Changes

- ef5189b: A broker that stops no longer cuts short a reply still queued for a connection. The TypeScript broker ended each socket and exited before the bytes left the process, so a large reply arrived truncated at a `swarm daemon restart` or an upgrade; it now gives each connection up to 2 s to take what is queued before it exits, and gives up its socket and lock even when a step of the stop fails. The self-hosted Rust relay sends a socket the frames queued for it before the rollout notice on SIGTERM, instead of dropping them. SPEC 5.1 now allows a stopping broker to close a connection instead of answering with the stopping refusal, as the TypeScript broker does, and has a client treat both as a lost connection. The MCP servers and the CLI, in both engines, now do: the channel poll waits 1 s instead of backing off as after a refused claim, the wake ticket is kept, and a refused call or hello is made once more on a new connection.
- bd77723: A stopping self-hosted Rust relay sends a socket nothing but the rollout notice and the close frame once a send to it timed out. A send that began just before the shutdown could time out inside the flush window, and the relay then sent a later frame after ones it had dropped: a bridge that read again acknowledged past deliveries it never got, and they were not replayed. The TypeScript MCP server's stop now closes a connection a stopping broker had refused a call over at once, instead of leaving it to its 5 s timer, so a process that hosts the server does not wait for it. The TypeScript broker's stop treats a link whose stop throws like one whose stop rejects: it is logged, and pending requests and queued output still get their time.
- Updated dependencies [ef5189b]
- Updated dependencies [bd77723]
- Updated dependencies [7a52a74]
  - @scp-dev/broker@0.17.1
  - @scp-dev/core@0.24.0

## 0.7.0

### Minor Changes

- 6911baf: The fleet maps itself onto objectives. `swarm spawn` and `swarm claude --bg` ask the broker to map the new worker to an item under the spawner's own (`--obj`, `--obj-kind`, `--no-obj`, and `SCP_OBJECTIVES_FLEET=0` to turn it off), and a spawn's hand-back writes a hand-back comment, the GitHub links it names, In Review or Blocked, and gives the item back to the spawn parent. `swarm obj import-ledger` reads a feature ledger and a lane roster into initiatives, projects and issues (a dry run unless `--apply`; a second run changes nothing, and a person's edit is reported, never overwritten). `swarm obj wake` and `relay_objectives` `wake` wake the lane that worked on an item. `swarm obj pr-sync` reads a space's linked pull requests with your own `gh`, once the space sets `--pr-source gh`. A `swarm claude --bg` lane woken about an item resumes with the item's context, its open question and its last hand-back. `swarm obj-chat`, the launcher a broker starts for a side chat, reports with its launch token, answers with `obj_chat_reply`, and exits by itself when the chat ends, its endpoint is retired, or its broker stays away for a minute; it resumes its endpoint on a restarted broker, also after the refusals a stopping broker gives.
- 6911baf: The MCP server has `relay_objectives`, on the TypeScript and the native server: list, show, create, update, claim, comment and link items of the objectives tracker. Its answers read as `swarm obj` prints them, with the result as structured content.

### Patch Changes

- Updated dependencies [6ffd9c7]
- Updated dependencies [93a7844]
- Updated dependencies [6911baf]
- Updated dependencies [93a7844]
- Updated dependencies [6911baf]
- Updated dependencies [c6aca44]
- Updated dependencies [afcdb9d]
- Updated dependencies [93a7844]
  - @scp-dev/broker@0.17.0
  - @scp-dev/core@0.23.0

## 0.6.0

### Minor Changes

- 542af06: Topics from the command line, as tools and on the dashboard. `swarm topic create|add|open|ls|rm`, `swarm sub`, `swarm unsub` and `swarm pub` run on both CLIs; a shell names a topic without its `#`. The MCP server has `relay_publish`, `relay_subscribe` and `relay_topics`. A message shown to an agent carries `via` with the topic it came through. The dashboards have a Topics tab with each global topic's subscribers, rate and newest retained messages without bodies, read from `GET /v1/dashboard/topics` on a self-hosted relay.

### Patch Changes

- Updated dependencies [542af06]
- Updated dependencies [542af06]
- Updated dependencies [542af06]
  - @scp-dev/core@0.22.0
  - @scp-dev/broker@0.16.0

## 0.5.30

### Patch Changes

- Updated dependencies [5e71b0e]
- Updated dependencies [f762396]
  - @scp-dev/core@0.21.0
  - @scp-dev/broker@0.15.0

## 0.5.29

### Patch Changes

- Updated dependencies [7781b17]
- Updated dependencies [be36dff]
- Updated dependencies [075d7ec]
- Updated dependencies [08e4102]
  - @scp-dev/broker@0.14.1
  - @scp-dev/core@0.20.0

## 0.5.28

### Patch Changes

- Updated dependencies [475da0a]
- Updated dependencies [475da0a]
- Updated dependencies [0f93ebf]
- Updated dependencies [475da0a]
- Updated dependencies [475da0a]
- Updated dependencies [63b373b]
- Updated dependencies [475da0a]
- Updated dependencies [0f93ebf]
  - @scp-dev/broker@0.14.0
  - @scp-dev/core@0.19.0

## 0.5.27

### Patch Changes

- Updated dependencies [6f9ca82]
  - @scp-dev/broker@0.13.18

## 0.5.26

### Patch Changes

- Updated dependencies [fa81334]
  - @scp-dev/core@0.18.16
  - @scp-dev/broker@0.13.17

## 0.5.25

### Patch Changes

- Updated dependencies [a22ea73]
  - @scp-dev/broker@0.13.16

## 0.5.24

### Patch Changes

- Updated dependencies [5f3e105]
  - @scp-dev/core@0.18.15
  - @scp-dev/broker@0.13.15

## 0.5.23

### Patch Changes

- 928a464: A session's new MCP server keeps the session's endpoint. Claude Code starts a new MCP server for a session it reconnects (as after `/login`) and leaves the old one running and connected, so the new server's claim found the session's endpoint held by a live connection under another handle and got a fresh default-named child instead: the session then acted as that child while mail to its name went to the abandoned server. MCP servers now send an `instance` with every hello, and a claim from one takes over the endpoint its harness process holds for the same harness session, keeping name, title, place, children and mail. The older server is told `superseded`, closed and refused from then on, also after a broker restart and when it predates this change; it stays idle and answers its tools with `superseded`, so the two never take the endpoint from each other in turn. Another harness session of the same process, hooks, exact and subagent claims never supersede, and a claim from another session of a process that hosts several no longer joins a live endpoint by handle. Both brokers and both MCP servers behave alike.
- Updated dependencies [928a464]
  - @scp-dev/broker@0.13.14
  - @scp-dev/core@0.18.14

## 0.5.22

### Patch Changes

- Updated dependencies [2a7085f]
  - @scp-dev/core@0.18.13
  - @scp-dev/broker@0.13.13

## 0.5.21

### Patch Changes

- Updated dependencies [09c2669]
  - @scp-dev/core@0.18.12
  - @scp-dev/broker@0.13.12

## 0.5.20

### Patch Changes

- Updated dependencies [d7de0bd]
  - @scp-dev/core@0.18.11
  - @scp-dev/broker@0.13.11

## 0.5.19

### Patch Changes

- Updated dependencies [b1c14b5]
  - @scp-dev/core@0.18.10
  - @scp-dev/broker@0.13.10

## 0.5.18

### Patch Changes

- Updated dependencies [0f59570]
  - @scp-dev/core@0.18.9
  - @scp-dev/broker@0.13.9

## 0.5.17

### Patch Changes

- Updated dependencies [93f45ee]
  - @scp-dev/core@0.18.8
  - @scp-dev/broker@0.13.8

## 0.5.16

### Patch Changes

- Updated dependencies [f2da524]
  - @scp-dev/core@0.18.7
  - @scp-dev/broker@0.13.7

## 0.5.15

### Patch Changes

- Updated dependencies [2038a9c]
  - @scp-dev/broker@0.13.6
  - @scp-dev/core@0.18.6

## 0.5.14

### Patch Changes

- Updated dependencies [f092412]
  - @scp-dev/core@0.18.5
  - @scp-dev/broker@0.13.5

## 0.5.13

### Patch Changes

- Updated dependencies [4989901]
  - @scp-dev/core@0.18.4
  - @scp-dev/broker@0.13.4

## 0.5.12

### Patch Changes

- f05c1a3: A session started with `--under` an agent on another machine, including a background session a harness daemon hosts, now links even when the claim lands before the hub link is up or before the parent's machine mirrored it: a refused link stays pending on the endpoint and the broker tries it again each time it applies other machines' endpoints. A root may link under a worker of another tree when it may message that tree's root, the worker's inbound rules admit it and the policy does not refuse it. A refusal is no longer silent: the broker logs it, `whoami` (and `relay_whoami`, `swarm whoami`) shows `link_pending` with the reason, and a launcher whose broker is not linked to the hub yet warns. The hub bridge logs when it links and unlinks.
- Updated dependencies [f05c1a3]
  - @scp-dev/broker@0.13.3
  - @scp-dev/core@0.18.3

## 0.5.11

### Patch Changes

- Updated dependencies [898fd9e]
  - @scp-dev/broker@0.13.2
  - @scp-dev/core@0.18.2

## 0.5.10

### Patch Changes

- 5c998c2: The broker stays responsive under heavy load: indexed audit lookups, a primary-key wake check instead of a per-pass endpoint scan, refused-claim retries that back off instead of flooding, a one-day retention for refusal noise, a larger SQLite cache, and no synchronous `ps` on the main loop.
- Updated dependencies [5c998c2]
  - @scp-dev/core@0.18.1
  - @scp-dev/broker@0.13.1

## 0.5.9

### Patch Changes

- fa0fd3c: The server instructions say messages reach an agent by themselves, at its next turn or by a wake, so it should never poll `relay_inbox` or `swarm inbox` in a loop but end its turn; `wait_s` is for one short wait.
- Updated dependencies [f65ee3e]
  - @scp-dev/core@0.18.0
  - @scp-dev/broker@0.13.0

## 0.5.8

### Patch Changes

- Updated dependencies [673d1be]
- Updated dependencies [4f8d617]
  - @scp-dev/broker@0.12.1
  - @scp-dev/core@0.17.1

## 0.5.7

### Patch Changes

- Updated dependencies [5bec4a0]
  - @scp-dev/core@0.17.0
  - @scp-dev/broker@0.12.0

## 0.5.6

### Patch Changes

- @scp-dev/broker@0.11.3

## 0.5.5

### Patch Changes

- Updated dependencies [a2c4406]
- Updated dependencies [075a127]
  - @scp-dev/core@0.16.0
  - @scp-dev/broker@0.11.2

## 0.5.4

### Patch Changes

- Updated dependencies [6adf46a]
  - @scp-dev/core@0.15.0
  - @scp-dev/broker@0.11.1

## 0.5.3

### Patch Changes

- Updated dependencies [1538046]
- Updated dependencies [b43ec2c]
  - @scp-dev/core@0.14.0
  - @scp-dev/broker@0.11.0

## 0.5.2

### Patch Changes

- Updated dependencies [968c1d2]
  - @scp-dev/core@0.13.1
  - @scp-dev/broker@0.10.1

## 0.5.1

### Patch Changes

- Updated dependencies [770d3ec]
  - @scp-dev/core@0.13.0
  - @scp-dev/broker@0.10.0

## 0.5.0

### Minor Changes

- 936f194: A hibernation whose ref is a revive record (harness, session, cwd, argv, via) makes the endpoint revivable: its view shows `revivable: true`, each waker run gets a one-time wake ticket, and the resumed session's claim with that ticket takes the same endpoint back with its mail, place, title and groups. A revivable endpoint is never renamed out of its handle or deleted while it sleeps. Durable spawns are revivable as they are, and the `claude-bg` waker now hibernates stopped and removed Claude Code background workers with a revive record, writes the ticket into the session's MCP config before `claude respawn` or `claude --bg --resume`, declines sessions `swarm claude --bg` did not start and declines `gone` when the transcript is gone. `swarm mcp` claims with `$SCP_WAKE_TICKET` and falls back to a plain claim when the ticket is spent.

### Patch Changes

- Updated dependencies [936f194]
- Updated dependencies [88edeea]
  - @scp-dev/broker@0.9.0
  - @scp-dev/core@0.12.0

## 0.4.0

### Minor Changes

- 7692493: Historic agents: an agent with no activity (a call, a hook, a read or a message to it) for `LIMITS.historicAfterS` (3600 s, `Infinity` disables it) is historic. `list`, `peers` and `snapshot` leave it out unless `all` or `historic` is set, views carry `active_at` and `historic: true`, and mail, wake and reach are unchanged. Endpoints gain a `mail_at` column. The hub derives the flag from mirrored `active_at` and the traffic it sees, filters its `list`, and serves `/v1/dashboard/overview` and `/v1/dashboard/graph` without historic agents unless `historic=1`. `relay_list` and `relay_peers` take `historic`, and `swarm list` and `swarm peers` show them with `--all` and count what they hide. SPEC section 11.4 describes it.

### Patch Changes

- Updated dependencies [7692493]
- Updated dependencies [7692493]
- Updated dependencies [6448ba2]
  - @scp-dev/core@0.11.0
  - @scp-dev/broker@0.8.0

## 0.3.8

### Patch Changes

- Updated dependencies [14ea99a]
- Updated dependencies [14ea99a]
  - @scp-dev/core@0.10.1
  - @scp-dev/broker@0.7.3

## 0.3.7

### Patch Changes

- 6881d37: The MCP tool definitions and their result rendering live in `@scp-dev/core` (`TOOLS`, `MCP_PROTOCOLS` and the helpers), with `REMOTE_TOOLS`, the surface the remote MCP endpoint serves; the stdio MCP server uses them from there.
- Updated dependencies [6881d37]
  - @scp-dev/core@0.10.0
  - @scp-dev/broker@0.7.2

## 0.3.6

### Patch Changes

- e536f39: A Codex desktop or IDE thread is one endpoint: the MCP shim an app server starts per thread claims nothing until a tool call names its thread, then joins the endpoint its hooks claim, and the desktop app is recognised when codex options precede `app-server`. A Codex child thread's hooks claim a subagent under the root thread, and ephemeral forks the app makes claim no endpoint.

  Connecting to a busy or restarting broker is retried with backoff within a budget (3 s for hooks, longer for commands, shims and the codex waker), a running broker that keeps refusing is reported busy instead of sandboxed, a hook that gives up says so in one stderr line, and the broker asks for a larger listen backlog.

- Updated dependencies [e536f39]
  - @scp-dev/broker@0.7.1

## 0.3.5

### Patch Changes

- 12259a0: Build a local Claude Cowork plugin with guarded hooks and MCP, a dedicated harness label and attached-folder handles.
- Updated dependencies [6e8e028]
  - @scp-dev/core@0.9.0
  - @scp-dev/broker@0.7.0

## 0.3.4

### Patch Changes

- @scp-dev/broker@0.6.4

## 0.3.3

### Patch Changes

- @scp-dev/broker@0.6.3

## 0.3.2

### Patch Changes

- Updated dependencies [bce21aa]
  - @scp-dev/core@0.8.0
  - @scp-dev/broker@0.6.2

## 0.3.1

### Patch Changes

- Updated dependencies [a4ebb80]
- Updated dependencies [b866b51]
  - @scp-dev/core@0.7.1
  - @scp-dev/broker@0.6.1

## 0.3.0

### Minor Changes

- adff5e5: A message to a stopped in-process subagent wakes its root: the root's waker is pushed the message tagged `for` the subagent (framed to continue it by its id), the subagent shows the root's wake and stays idle while that waker lives, and the message stays unread for the subagent without being shown twice. An agent now adopts a local root it may message directly (from its session or its shell), a child under another parent is still asked to consent, and `swarm join --under` in a codex sandbox that blocks the relay socket names `relay_join {under}` and the codex setting instead of a bare socket error; the relay dashboard words hook and spawn wakes.

### Patch Changes

- Updated dependencies [adff5e5]
- Updated dependencies [adff5e5]
  - @scp-dev/core@0.7.0
  - @scp-dev/broker@0.6.0

## 0.2.4

### Patch Changes

- Updated dependencies [03447b6]
  - @scp-dev/core@0.6.0
  - @scp-dev/broker@0.5.1

## 0.2.3

### Patch Changes

- Updated dependencies [7600fb6]
  - @scp-dev/core@0.5.0
  - @scp-dev/broker@0.5.0

## 0.2.2

### Patch Changes

- Updated dependencies [4fbdc8f]
- Updated dependencies [53c05c3]
  - @scp-dev/core@0.4.0
  - @scp-dev/broker@0.4.2

## 0.2.1

### Patch Changes

- Updated dependencies [b8d27cf]
  - @scp-dev/core@0.3.1
  - @scp-dev/broker@0.4.1

## 0.2.0

### Minor Changes

- 22e3409: Messages wake idle Claude Code sessions that run without channels, such as `claude --bg`: the scp MCP server queues each delivery as the next turn on the session's own inbox socket and advertises wake `claude-inbox`.
- e17aac8: Linking fixes. `swarm codex` honours a spawn-env grant (`env $(swarm spawn-env ...) swarm codex`): its MCP shim and channel spend the grant, so the session binds under the grant's parent with its title instead of coming up as a root. `swarm join` and other self-authenticating commands work from codex's sandboxed shell: the codex sandbox markers are recognised, and when the sandbox hides the harness process the CLI falls back to the binding the session's MCP shim records. An agent can now ask to adopt a root session: `swarm adopt <child>` from the agent's shell sends the child a link request, which the child accepts with `swarm link accept <id>`, the `relay_link_accept` tool or its own `swarm join --under`. The human at a terminal can adopt under a live parent with `--parent` even when the terminal inherited that parent's `$SCP_NAME`.

### Patch Changes

- Updated dependencies [22e3409]
- Updated dependencies [e17aac8]
  - @scp-dev/core@0.3.0
  - @scp-dev/broker@0.4.0

## 0.1.9

### Patch Changes

- Updated dependencies [b571297]
- Updated dependencies [d1570ab]
  - @scp-dev/core@0.2.0
  - @scp-dev/broker@0.3.0

## 0.1.8

### Patch Changes

- Updated dependencies [100a961]
- Updated dependencies [100a961]
  - @scp-dev/core@0.1.6
  - @scp-dev/broker@0.2.1

## 0.1.7

### Patch Changes

- Updated dependencies [868ec53]
- Updated dependencies [0a511fc]
  - @scp-dev/broker@0.2.0
  - @scp-dev/core@0.1.5

## 0.1.6

### Patch Changes

- @scp-dev/broker@0.1.6

## 0.1.5

### Patch Changes

- 44d3bf6: Endpoints advertise how they wake when idle: `wake` is `channels`, `pi`, `opencode-plugin`, `codex-app-server` or null, set by whatever connects (the channels MCP shim, the pi extension, the OpenCode plugin waiter, the Codex launcher) and carried in `EndpointView`, the bridge mirror and the hub. `swarm list` gets a WAKE column, an idle agent no message wakes shows `idle (next turn)`, and send results say `delivered; waking it` or `delivered; it sees this at its next turn` for an idle recipient. Claude Code subagent handles are now `<parent>-<short type>-<id4>` from the parent's current handle, and a subagent's title comes from the description its parent launched it with.
- Updated dependencies [44d3bf6]
  - @scp-dev/core@0.1.4
  - @scp-dev/broker@0.1.5

## 0.1.4

### Patch Changes

- 4422a53: A session started by hand can sit under an orchestrator: `swarm join --under <parent>` (MCP `relay_join` with `under`) links the session itself under an agent it may message, taking on a spawned worker's place and scope; `swarm adopt <child> [--parent <p>]` links any local root agent and its subtree, for the human at a terminal (an agent without one is refused); `swarm unlink [<child>]` puts it back at the root, for the human unless the policy sets `defaults.unlink: "self"`. Cycles are refused, both are audited as `adopt` and `unlink`, a linked session's later claims take it back where it sits, and the bridge resyncs so the hub, the other machines, `swarm list --tree`, the dashboard tree and the graph show the new parent.
- Updated dependencies [4422a53]
- Updated dependencies [171958d]
  - @scp-dev/core@0.1.3
  - @scp-dev/broker@0.1.4

## 0.1.3

### Patch Changes

- ebd50b6: Sessions join the relay on demand: `swarm join [<handle>]` (MCP `relay_join`) puts the session that runs the shell on the relay, hooked or not, and names it once; `swarm name <handle>` renames a root session in place, keeping its id, mail, threads and relations, refusing a handle another endpoint holds (a spawned worker only with the policy's `defaults.rename: "self"`), and the hub renames its mirror in place; `swarm leave` (MCP `relay_leave`) takes it offline with its mail kept. `swarm setup --join manual` keeps hooked sessions off the relay until they join; `auto` stays the default. A send to an agent no live session holds says `queued: no live session holds <addr>`, and `--live` (MCP `live: true`) refuses it with `not_live` instead of queueing; `swarm list` shows live endpoints by default and offline ones with `--all`. `swarm claude` without `--name` asks the session to pick its own name with `swarm name`.
- Updated dependencies [ebd50b6]
- Updated dependencies [98a26dd]
- Updated dependencies [451b2db]
- Updated dependencies [03eafb4]
  - @scp-dev/core@0.1.2
  - @scp-dev/broker@0.1.3

## 0.1.2

### Patch Changes

- 7c91739: Idle Claude Code sessions wake on peer messages. `swarm claude [--name N] [claude args...]` starts Claude Code with the scp channel loaded, and `swarm setup`, `swarm up` and `swarm mcp install --harness claude` mount its MCP server with `--channels`. The server pushes only to a client that declares `claude/channel` or that `swarm claude` started, so other sessions keep the hook path. An inbox wait that runs into the 50 s cap says so.
- Updated dependencies [f84dc9b]
  - @scp-dev/broker@0.1.2

## 0.1.1

### Patch Changes

- f83cab6: First release through the CI release workflow, with provenance.
- Updated dependencies [f83cab6]
  - @scp-dev/core@0.1.1
  - @scp-dev/broker@0.1.1

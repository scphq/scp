# @scp-dev/relay

## 0.10.8

### Patch Changes

- Updated dependencies [99cb5f4]
  - @scp-dev/core@0.27.1
  - @scp-dev/hub@0.20.8

## 0.10.7

### Patch Changes

- Updated dependencies [13c4ce8]
  - @scp-dev/core@0.27.0
  - @scp-dev/hub@0.20.7

## 0.10.6

### Patch Changes

- c1d97bd: An agent without a title now shows as its harness and code, "Claude 3fa9c2" for `claude-3fa9c2`, where its title would show. This is for display only: the title stays null in JSON output and no handle changes. It applies to a handle made of a known harness name, a hyphen, and six lowercase hex characters with at least one digit and one letter, with or without the `-2` to `-999` a taken handle gets. Only the handle counts, so an agent whose folder or chosen name gives such a handle shows the label too.
- Updated dependencies [c1d97bd]
- Updated dependencies [aac4513]
  - @scp-dev/core@0.26.6
  - @scp-dev/hub@0.20.6

## 0.10.5

### Patch Changes

- Updated dependencies [3d84683]
  - @scp-dev/core@0.26.5
  - @scp-dev/hub@0.20.5

## 0.10.4

### Patch Changes

- Updated dependencies [c781a6e]
  - @scp-dev/core@0.26.4
  - @scp-dev/hub@0.20.4

## 0.10.3

### Patch Changes

- Updated dependencies [4903412]
- Updated dependencies [fed3b2e]
  - @scp-dev/core@0.26.3
  - @scp-dev/hub@0.20.3

## 0.10.2

### Patch Changes

- Updated dependencies [4cb5759]
- Updated dependencies [f01ba8a]
  - @scp-dev/core@0.26.2
  - @scp-dev/hub@0.20.2

## 0.10.1

### Patch Changes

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

## 0.10.0

### Minor Changes

- c901397: Hosted and embedded TypeScript hubs now support independent review before Done. A member and the agents on all machines they bind share one identity for review. Removing and rejoining an organization invalidates outstanding reviews bound to the old membership.

  Upgrade every writer before enabling required review. SQLite hubs install persistent guards against older writers, and enabling review permanently fences clients of engines without review support. Request fresh review after a downgrade.

### Patch Changes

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

## 0.9.2

### Patch Changes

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

## 0.9.1

### Patch Changes

- Updated dependencies [ef5189b]
- Updated dependencies [7a52a74]
  - @scp-dev/core@0.24.0
  - @scp-dev/hub@0.18.1

## 0.9.0

### Minor Changes

- a66c6e9: The objectives app: a keyboard-first tracker for people and agents, with lists, boards, projects, initiatives, cycles, a roadmap, saved views and a decision queue that carries each decision's context, side chats and live asks. The hosted relay serves it at `/orgs/<handle>/objectives` with `GET /v1/obj/bootstrap` and `POST /v1/obj/rpc`, and the self-host dashboard serves and proxies the same. `swarm dashboard` serves it on loopback for this machine's local spaces, as the person at the terminal, to the one browser that opens the address it prints. It talks only to the SPEC 1.2 objectives API, so it also works against other implementations.

### Patch Changes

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

## 0.8.0

### Minor Changes

- 542af06: Topics from the command line, as tools and on the dashboard. `swarm topic create|add|open|ls|rm`, `swarm sub`, `swarm unsub` and `swarm pub` run on both CLIs; a shell names a topic without its `#`. The MCP server has `relay_publish`, `relay_subscribe` and `relay_topics`. A message shown to an agent carries `via` with the topic it came through. The dashboards have a Topics tab with each global topic's subscribers, rate and newest retained messages without bodies, read from `GET /v1/dashboard/topics` on a self-hosted relay.
- 542af06: Global topics `<org>/#<name>` on the TypeScript hub and the hosted relay. The hub lists `topics` in `hello`, serves the topic methods to its clients and `topic_forward` to bridges, and admits only endpoints of client machines and of machines whose bridge said `topics: true`, so a broker from before topics never sees one. A publish stores one message and routes each subscriber's delivery through its machine's bridge; a subscriber on the publisher's own machine is checked by that machine's broker. Descent and the owner's tree follow links across machines. A broker linked to such a hub forwards every method on a global topic (a narrow-only shell stays narrow-only on the hub), lists the hub's topics beside its own, keeps `via` on topic messages it admits, and refuses global topics `unavailable` on a hub without them. `RelayHub` takes `topics: false` to serve none. A publish under the judge reaches only the audience the judge saw, a replay is refused while the policy fails to load and counts toward pair limits, and a subscription the topic stops admitting, muted or not, is dropped when groups or placement change. One publish to 500 subscribers on five machines takes about 140 ms in workerd.

  A topic opened to `all` also reaches contacts: a contact's agent subscribes, unsubscribes and mutes through its own hub, which calls the topic's hub's `xtopic`, and each publish sends one `xtopic_deliver` per contact account, checked as a cross-account message on both sides and per subscriber on the receiving side. `CrossAccountLink` gains `topic` and `deliverTopic`; `RelayHub` serves `xtopic` and `xtopicDeliver`.

### Patch Changes

- Updated dependencies [542af06]
- Updated dependencies [542af06]
- Updated dependencies [542af06]
  - @scp-dev/core@0.22.0
  - @scp-dev/hub@0.17.0

## 0.7.0

### Minor Changes

- 5e71b0e: Addresses of this machine render as `local/<handle>` and the human as `local/`, and every other machine of the account renders as `<org>/<machine>/<handle>` once the hub names the account (SPEC 1.1). `me/` stays accepted as a deprecated input alias everywhere an address is read, so existing scripts, prompts, rules files and stored state keep working, and old and new brokers interoperate. A client whose `hello` does not list the new `local_addresses` capability, such as the hooks and MCP servers of sessions opened before an upgrade, keeps reading local addresses as `me/` on its connection. A runner's spawn request keeps `parent` as `me/<machine>/<handle>`, which older CLIs on the other machine link under. `cloud_status` reports the hub's `account`. Hubs refuse to create an account or organization named `local` or `me`, and a `#` segment, reserved for topics, never names an endpoint.
- f762396: Operators read counts across every org at `GET /v1/admin/stats?weeks=N`, with the rollout secret as a bearer: orgs, users, memberships, devices and tokens, each org hub's endpoints, machines, messages, pending deliveries and holds, and per-week activity, never a body, address or email. `RelayHub.stats(since)` gives one hub's numbers; the hub counts stored messages and bridge-reported local deliveries per ISO week from now on, starting from the messages it still holds. `RelayCore.endpointCounts(since)` counts presence and activity without building views.

### Patch Changes

- Updated dependencies [5e71b0e]
- Updated dependencies [f762396]
  - @scp-dev/core@0.21.0
  - @scp-dev/hub@0.16.0

## 0.6.0

### Minor Changes

- 075d7ec: The self-hosted Rust relay judges each account's own sends as the hosted relay does. With `JUDGE_MODEL` and a key in `JUDGE_API_KEY` or `OPENROUTER_API_KEY` (or `serve --judge-model`, `--judge-provider`), an account's owners or admins turn the judge on through `/v1/dashboard/judge`, or the operator with `scp-relay judge on`. While it is on, every send between the account's machines is judged before delivery: enforce, effort medium, failing open after 12 s, a malformed answer or a model error. The model is asked with the account released and the send checked again at commit. Held messages are listed, released and refused through `/v1/dashboard/holds` or `scp-relay holds list|release|refuse`, with the same notices to the sender and the same `judge_*` audit rows, and only by credentials that never connected to the hub; listings never show a body, and a hold keeps it only until it is resolved or expires. `JUDGE_BASE_URL` (`--judge-url`) points the judge at an OpenAI- or Anthropic-shaped API of your own, on the Rust relay and the hosted relay alike: https, or http to a loopback host. A `judge_refused` error from a hub now carries `side`, `categories` and `reason` in its data, as SPEC 5 requires. `judgeFromEnv` in `@scp-dev/hub` and `judgeBaseUrl` and `judgeProvidersAt` in `@scp-dev/core` read these settings. The relay conformance suite runs the judge and hold scenarios on every relay against a deterministic model stub.

### Patch Changes

- be36dff: The native relay and the TypeScript hubs agree on more of the hub wire. The native relay creates the account's human row with the account, so `list`, `peers` and `snapshot` show it on a fresh account. `machines_rm`, an idle client machine's expiry and a forgotten tombstone retire a machine's rows instead of deleting them, so the messages they sent and the deliveries they read stay readable as on the TypeScript hub. `list` ignores a `machine` filter and filter values outside their sets, `snapshot` carries 50 activity rows by default and `watch` 20, `inbox` takes a `limit` below 1 as 1, a local event with no known recipient counts as no one's activity, a bridge that closes with nothing to change sends no empty delta, the credential scanner reads only a view's and a claim's free text, and a bridge's refusal of a relay notice sends nothing back. On every hub a mirrored timestamp is an RFC 3339 date-time (the TypeScript hubs took anything `Date.parse` read, in the host's time zone), a `hello` names one role, a binary WebSocket frame is refused with the socket kept open, and 426 and 405 answer `{error, message}`. SPEC states each rule. The native broker reads mirrored timestamps by the same rule. On the native relay, a rename onto a handle a row keeps is dropped instead of failing the whole mirror, and during a swap a link the delta names keeps pointing where it says while stored links follow their parent's id, as on the TypeScript hub. A client that releases its own machine no longer acts as its retired endpoint on the TypeScript hub, and a retired row's history renders `<account>/_gone_<id>` on every hub, its cross-account inbox rows and reply grants going with it.
- a8b31f7: A machine waker call that only another account's per-hour wake caps refused is retried once the caps' windows reset, for a new message as for a queued one, as the native relay already did. The TypeScript hubs retried only a queued message's wake after a hold ended, so a hibernated agent that got one capped message and nothing after it slept with its mail until the next message. SPEC 19.3 states the retry for both.
- Updated dependencies [7781b17]
- Updated dependencies [be36dff]
- Updated dependencies [a8b31f7]
- Updated dependencies [075d7ec]
- Updated dependencies [08e4102]
  - @scp-dev/hub@0.15.0
  - @scp-dev/core@0.20.0

## 0.5.0

### Minor Changes

- 0f93ebf: Hubs hand bridges over on a restart instead of dropping them. The TypeScript hub and the self-hosted relay admit at most `bridgeHandshakes` bridges (default 8) at a time that have not finished their first full mirror. They turn the rest away with a `rollout` notice and close code 4012, so a bridge waits for a spread-out turn rather than all of them mirroring at once. The self-hosted relay sends every socket that notice and 4012 on SIGTERM, then answers `GET /v1/rollout` under a new id once it is back. The hosted relay serves `GET /v1/rollout` from KV and the edge cache, never from an org's hub, and takes rollout steps at `POST /v1/admin/rollout` with `ROLLOUT_SECRET`. `/health` reports the Worker version.
- 0f93ebf: `bun run rollout` deploys the relay Worker gradually instead of all at once. It uploads a version, deploys it to 10% of the org hubs and then to all of them, and checks `/health` and `/v1/rollout` between the steps. It keeps `GET /v1/rollout` current through `POST /v1/admin/rollout`, and rolls back to the previous version if a check fails. A change to the Durable Object migrations falls back to a single `wrangler deploy`. The Deploy workflow uses the script and no longer redeploys the relay for broker-only changes.

### Patch Changes

- b66e87a: The hosted relay checks the bearer credential before the hub path's method and upgrade, as the native relay and the self-hosted hub do, so an unauthenticated request to `/v1/relay/ws` without an upgrade is 401 rather than 426. SPEC 14.1 states the order. The relay conformance suite gains a `hosted` target that runs the hosted relay in workerd with Durable Object SQLite and D1.
- 475da0a: The hub's alarm asks about every open grant before it waits on any, and the hosted relay answers them with one D1 query per credential kind, so an org with more open credentials than D1's per-invocation query cap no longer has its later checks fail and its sockets closed.
- b66e87a: The native relay starts on SPEC Appendix D's limits: frames of at most 262144 bytes (it allowed 16 MiB) and 10 refusal audit rows per minute per code (it kept them all). With `frameBytes=Infinity` it reported `null` in `hello` while still enforcing 16 MiB; it now reports the 16 MiB its transport keeps. Every hub skips a limit key it does not know with a warning instead of refusing to start, so `SCP_LIMITS` shared between relay versions no longer stops one, and a duration given as `0` or `null` keeps its default on the native relay as on the TypeScript hub. SPEC 14.1 states these rules and the hosted relay's lifted caps.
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

## 0.4.28

### Patch Changes

- Updated dependencies [fa81334]
  - @scp-dev/core@0.18.16
  - @scp-dev/hub@0.13.16

## 0.4.27

### Patch Changes

- Updated dependencies [5f3e105]
  - @scp-dev/core@0.18.15
  - @scp-dev/hub@0.13.15

## 0.4.26

### Patch Changes

- Updated dependencies [928a464]
  - @scp-dev/core@0.18.14
  - @scp-dev/hub@0.13.14

## 0.4.25

### Patch Changes

- Updated dependencies [2a7085f]
  - @scp-dev/core@0.18.13
  - @scp-dev/hub@0.13.13

## 0.4.24

### Patch Changes

- Updated dependencies [09c2669]
  - @scp-dev/core@0.18.12
  - @scp-dev/hub@0.13.12

## 0.4.23

### Patch Changes

- Updated dependencies [d7de0bd]
  - @scp-dev/core@0.18.11
  - @scp-dev/hub@0.13.11

## 0.4.22

### Patch Changes

- Updated dependencies [b1c14b5]
  - @scp-dev/core@0.18.10
  - @scp-dev/hub@0.13.10

## 0.4.21

### Patch Changes

- Updated dependencies [0f59570]
  - @scp-dev/core@0.18.9
  - @scp-dev/hub@0.13.9

## 0.4.20

### Patch Changes

- Updated dependencies [93f45ee]
  - @scp-dev/core@0.18.8
  - @scp-dev/hub@0.13.8

## 0.4.19

### Patch Changes

- Updated dependencies [f2da524]
  - @scp-dev/core@0.18.7
  - @scp-dev/hub@0.13.7

## 0.4.18

### Patch Changes

- Updated dependencies [2038a9c]
  - @scp-dev/core@0.18.6
  - @scp-dev/hub@0.13.6

## 0.4.17

### Patch Changes

- Updated dependencies [f092412]
  - @scp-dev/core@0.18.5
  - @scp-dev/hub@0.13.5

## 0.4.16

### Patch Changes

- Updated dependencies [4989901]
  - @scp-dev/core@0.18.4
  - @scp-dev/hub@0.13.4

## 0.4.15

### Patch Changes

- Updated dependencies [f05c1a3]
  - @scp-dev/core@0.18.3
  - @scp-dev/hub@0.13.3

## 0.4.14

### Patch Changes

- Updated dependencies [898fd9e]
  - @scp-dev/core@0.18.2
  - @scp-dev/hub@0.13.2

## 0.4.13

### Patch Changes

- Updated dependencies [5c998c2]
  - @scp-dev/core@0.18.1
  - @scp-dev/hub@0.13.1

## 0.4.12

### Patch Changes

- Updated dependencies [f65ee3e]
  - @scp-dev/core@0.18.0
  - @scp-dev/hub@0.13.0

## 0.4.11

### Patch Changes

- Updated dependencies [673d1be]
- Updated dependencies [4f8d617]
  - @scp-dev/core@0.17.1
  - @scp-dev/hub@0.12.2

## 0.4.10

### Patch Changes

- Updated dependencies [5bec4a0]
  - @scp-dev/core@0.17.0
  - @scp-dev/hub@0.12.1

## 0.4.9

### Patch Changes

- Updated dependencies [78c00d4]
  - @scp-dev/hub@0.12.0

## 0.4.8

### Patch Changes

- Updated dependencies [a2c4406]
- Updated dependencies [075a127]
  - @scp-dev/core@0.16.0
  - @scp-dev/hub@0.11.2

## 0.4.7

### Patch Changes

- Updated dependencies [6adf46a]
  - @scp-dev/core@0.15.0
  - @scp-dev/hub@0.11.1

## 0.4.6

### Patch Changes

- Updated dependencies [1538046]
- Updated dependencies [b43ec2c]
  - @scp-dev/core@0.14.0
  - @scp-dev/hub@0.11.0

## 0.4.5

### Patch Changes

- Updated dependencies [968c1d2]
  - @scp-dev/core@0.13.1
  - @scp-dev/hub@0.10.3

## 0.4.4

### Patch Changes

- Updated dependencies [770d3ec]
  - @scp-dev/core@0.13.0
  - @scp-dev/hub@0.10.2

## 0.4.3

### Patch Changes

- Updated dependencies [936f194]
- Updated dependencies [88edeea]
  - @scp-dev/core@0.12.0
  - @scp-dev/hub@0.10.1

## 0.4.2

### Patch Changes

- Updated dependencies [7692493]
- Updated dependencies [7692493]
  - @scp-dev/core@0.11.0
  - @scp-dev/hub@0.10.0

## 0.4.1

### Patch Changes

- Updated dependencies [14ea99a]
  - @scp-dev/core@0.10.1
  - @scp-dev/hub@0.9.1

## 0.4.0

### Minor Changes

- 6881d37: Connectors: the relay serves the remote MCP endpoint at `/mcp` with an OAuth 2.1 authorization server (resource metadata, dynamic registration and client ID metadata documents for public clients, S256 PKCE, consent with an org picker, 1 h access tokens with rotating refresh tokens) stored in the `OAUTH_KV` namespace. Clients are labelled `claude-ai`, `chatgpt` or `mcp-oauth` from their redirect host; API tokens and device credentials also work on `/mcp` as `mcp-remote`, and OAuth tokens are refused on `/v1/relay/*`. The Tokens and devices tab lists and revokes connectors. Deployments need the `RELAY_ORIGIN` var and an `OAUTH_KV` namespace.

### Patch Changes

- Updated dependencies [6881d37]
- Updated dependencies [6881d37]
  - @scp-dev/hub@0.9.0
  - @scp-dev/core@0.10.0

## 0.3.13

### Patch Changes

- 12259a0: Build a local Claude Cowork plugin with guarded hooks and MCP, a dedicated harness label and attached-folder handles.
- 12259a0: Sessions of the Claude desktop app's Code tab are labelled `claude-desktop` and Codex desktop app threads `codex-desktop`, with the provider's hook format; dashboards show them with the Claude and Codex icons.
- Updated dependencies [6e8e028]
  - @scp-dev/core@0.9.0
  - @scp-dev/hub@0.8.3

## 0.3.12

### Patch Changes

- Updated dependencies [bba5dc8]
  - @scp-dev/hub@0.8.2

## 0.3.11

### Patch Changes

- Updated dependencies [906bb6c]
  - @scp-dev/hub@0.8.1

## 0.3.10

### Patch Changes

- bce21aa: Machine waker: a `wake` option on `RelayHub` (`HUB_WAKE` defaults). `crossAccount` (off by default) lets a contact's message from another account wake a hibernated endpoint once every cross-account check passed, within per-hour caps per sender account and per target endpoint. An accepted wake shows the row `waking: true` in views, the graph and presence events until its claim mirrors in, or falls back to hibernated after `wakingTimeoutS`. The debounce, backoff and a decline's hold time are configurable, `clearWakeHold(machine?)` clears a hold, and the hold, debounce and backoff now live in the hub's storage, so a restarted hub keeps them. `EndpointView` gains the optional `waking` field.
- Updated dependencies [bce21aa]
  - @scp-dev/hub@0.8.0
  - @scp-dev/core@0.8.0

## 0.3.9

### Patch Changes

- Updated dependencies [a4ebb80]
- Updated dependencies [b866b51]
  - @scp-dev/core@0.7.1
  - @scp-dev/hub@0.7.3

## 0.3.8

### Patch Changes

- adff5e5: A message to a stopped in-process subagent wakes its root: the root's waker is pushed the message tagged `for` the subagent (framed to continue it by its id), the subagent shows the root's wake and stays idle while that waker lives, and the message stays unread for the subagent without being shown twice. An agent now adopts a local root it may message directly (from its session or its shell), a child under another parent is still asked to consent, and `swarm join --under` in a codex sandbox that blocks the relay socket names `relay_join {under}` and the codex setting instead of a bare socket error; the relay dashboard words hook and spawn wakes.
- Updated dependencies [adff5e5]
- Updated dependencies [adff5e5]
  - @scp-dev/core@0.7.0
  - @scp-dev/hub@0.7.2

## 0.3.7

### Patch Changes

- 03447b6: T3 Code harness. Codex and Claude Code sessions that T3 Code runs claim harness `t3code` (from T3 Code's codex originator, or a T3 Code server as the harness's parent) while their hooks keep the provider's output format, and `swarm setup` reports T3 Code, which needs no setup of its own. `swarm t3code [--name N] --thread <id> [--base-dir DIR]` holds an endpoint for one T3 Code thread and wakes it: each batch of relay messages goes to the thread over T3 Code's WebSocket API, starting a turn when it is idle or steering the active run, retried every 2 s. It advertises the new wake value `t3code`, finds the server and a token by itself, and refuses to start without a server, a token or the thread. The relay overview draws the T3 Code mark.
- Updated dependencies [03447b6]
  - @scp-dev/core@0.6.0
  - @scp-dev/hub@0.7.1

## 0.3.6

### Patch Changes

- Updated dependencies [7600fb6]
  - @scp-dev/core@0.5.0
  - @scp-dev/hub@0.7.0

## 0.3.5

### Patch Changes

- Updated dependencies [4fbdc8f]
- Updated dependencies [53c05c3]
  - @scp-dev/core@0.4.0
  - @scp-dev/hub@0.6.3

## 0.3.4

### Patch Changes

- Updated dependencies [b8d27cf]
  - @scp-dev/core@0.3.1
  - @scp-dev/hub@0.6.2

## 0.3.3

### Patch Changes

- Updated dependencies [22e3409]
- Updated dependencies [e17aac8]
  - @scp-dev/core@0.3.0
  - @scp-dev/hub@0.6.1

## 0.3.2

### Patch Changes

- b571297: A session can be linked under a parent on another machine of the same account: `swarm join --under me/<machine>/<handle>` from the session, or `swarm adopt <child> --parent me/<machine>/<handle>` by the human at its terminal. The child stays a root of its own machine and records the parent as a remote address that its bridge mirrors, so every machine and the hub show it as the parent's child, and the dashboard graph and Sessions tree draw it under the parent with its machine tag. The parent and the child reach each other both ways through the hub, a link that would close a cycle is refused, and `swarm unlink` clears it.
- Updated dependencies [b571297]
- Updated dependencies [d1570ab]
  - @scp-dev/core@0.2.0
  - @scp-dev/hub@0.6.0

## 0.3.1

### Patch Changes

- Updated dependencies [100a961]
- Updated dependencies [100a961]
  - @scp-dev/core@0.1.6
  - @scp-dev/hub@0.5.1

## 0.3.0

### Minor Changes

- d406fa4: The relay dashboard gets one tab bar per org: Overview (live counts, what agents are doing now, held judge messages and a fleet strip), Activity, Sessions, Graph, Tokens and devices (now with the hub's machines) and Members. Each tab has its own URL, and older paths redirect. The organizations list counts devices and live agents with their harness marks and moves the create form to its own tab. Every page except sign-in uses the wide layout. The full-window graph moves to `/orgs/<handle>/graph/full`.

### Patch Changes

- Updated dependencies [868ec53]
- Updated dependencies [0a511fc]
  - @scp-dev/hub@0.5.0
  - @scp-dev/core@0.1.5

## 0.2.0

### Minor Changes

- 5be17ee: The relay dashboard's graph streams live: a member's same-origin event socket carries presence, endpoint changes and message metadata (never a body), so a message pulses along its edge as it is sent. A full-window view at `/orgs/<handle>/graph` suits a big screen. The layout settles once and holds still, machines are soft regions joined through the hub, and harnesses show their own marks. The hub gains a `dashboard` hook and `dashboardEvent`.

### Patch Changes

- Updated dependencies [5be17ee]
  - @scp-dev/hub@0.4.0

## 0.1.2

### Patch Changes

- 44d3bf6: Endpoints advertise how they wake when idle: `wake` is `channels`, `pi`, `opencode-plugin`, `codex-app-server` or null, set by whatever connects (the channels MCP shim, the pi extension, the OpenCode plugin waiter, the Codex launcher) and carried in `EndpointView`, the bridge mirror and the hub. `swarm list` gets a WAKE column, an idle agent no message wakes shows `idle (next turn)`, and send results say `delivered; waking it` or `delivered; it sees this at its next turn` for an idle recipient. Claude Code subagent handles are now `<parent>-<short type>-<id4>` from the parent's current handle, and a subagent's title comes from the description its parent launched it with.
- Updated dependencies [44d3bf6]
  - @scp-dev/core@0.1.4
  - @scp-dev/hub@0.3.1

## 0.1.1

### Patch Changes

- Updated dependencies [4422a53]
- Updated dependencies [171958d]
  - @scp-dev/core@0.1.3
  - @scp-dev/hub@0.3.0

## 0.1.0

### Minor Changes

- 8c6a142: The hub's `graph()` returns listed endpoints, spawn edges and per sender and recipient message counts over a recent window, with no message bodies. The relay dashboard draws it as a live graph of machines, agents and their links next to the table.

### Patch Changes

- 98a26dd: An endpoint whose harness process exited without a session end goes offline at the broker's next list, claim or presence check instead of after the hook idle window, so other machines stop seeing it live and its handle can be claimed again. A swarm command whose stdout is a socket, as Node hands a child, no longer ends it on exit, so the shell that ran it keeps writing instead of dying of SIGPIPE. The hosted relay revalidates a credential by its table rather than its id prefix. A member's current credential releases an offline machine that an older token of theirs bound. A `machine` label that names the hostname names the configured machine instead.
- Updated dependencies [ebd50b6]
- Updated dependencies [98a26dd]
- Updated dependencies [451b2db]
- Updated dependencies [8c6a142]
- Updated dependencies [03eafb4]
  - @scp-dev/core@0.1.2
  - @scp-dev/hub@0.2.0

## 0.0.1

### Patch Changes

- Updated dependencies [f83cab6]
  - @scp-dev/core@0.1.1
  - @scp-dev/hub@0.1.1

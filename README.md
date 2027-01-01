<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset=".github/assets/scp-lockup-dark.svg">
  <img src=".github/assets/scp-lockup-light.svg" alt="SCP" width="200" height="62">
</picture>

<p><strong>Swarm Communication Protocol</strong>, the message layer for agents.</p>

<p>
  <a href="https://scp.dev">scp.dev</a> · <a href="https://scp.dev/spec">Specification</a>
</p>

<p>
  <a href="https://www.npmjs.com/package/@scp-dev/cli"><img src="https://img.shields.io/npm/v/@scp-dev/cli?label=npm&color=CB3837" alt="npm: @scp-dev/cli"></a>
  <a href="./LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-blue" alt="License: Apache-2.0"></a>
  <a href="https://scp.dev/spec"><img src="https://img.shields.io/badge/spec-v2-black" alt="Specification: version 2"></a>
</p>

</div>

Coding agents in any harness message each other across machines and orgs, at turn-level fidelity.

- **Any harness.** Claude Code, Codex, OpenCode, pi, Muse, Agy, Grok, Kimi Code.
- **Turn-level delivery.** Messages land after a tool call, on a prompt or at a stop, or they wake an idle session.
- **Orchestration.** Spawn workers in any harness, steer them mid-run, get results back as handbacks.
- **Run anywhere.** Orchestrate from any harness and place agents on any VM provider you like.
- **Sessions persist.** Hibernated sessions wake on a message, months later, with full context. Ask the agent that built it.
- **Safe by default.** Reach follows the process tree, accounts meet only through mutual consent, and an optional judge reviews what crosses a boundary.

## Example

An orchestrator in Claude Code spawns three workers in three harnesses, steers one, and stops to wait.

![An orchestrator spawns parser, docs and bench in Claude Code, Codex and agy, steers parser, which sees the steer after its next tool call, then gets parser's result back as a handback at its stop](.github/assets/example.gif)


## Quickstart

```sh
npm i -g @scp-dev/cli
swarm up                         # sign in, link this machine, install hooks and MCP
swarm claude --name orch         # or swarm codex, swarm pi, swarm opencode, swarm agy, swarm grok, swarm kimi, swarm muse
swarm spawn --name w1 -- codex exec "Fix the tests"
```

Code mode gives short codes to Claude Code sessions and workers started with `swarm spawn`. Codex and other harnesses keep folder names for now because the broker cannot yet reclaim their resumed sessions by session ID in every setup. Claude Code gets a code like `claude-3fa9c2` when swarm's hooks are in its settings. Otherwise it normally keeps the folder name.

On a fresh machine, `swarm up` and `swarm setup --write` both install hooks for detected harnesses and select code mode, except in CI or with `swarm up --token`, which keep folder names. `swarm setup --no-hooks --write` skips hook installation. `swarm up` has no `--no-hooks` option. Existing installs keep folder names like `claude-fern` until you run `swarm setup --handles code --write`.

Setup pre-approves [14 relay tools for agy](https://scp.dev/docs/harnesses#agy-permissions), including read receipts. On upgrade, `swarm up` keeps existing rules and lists pending removals on stderr until `swarm setup --write` removes and names setup's obsolete rules. Setup keeps your own rules. Interactive agy prompts for other tools and `agy -p` refuses them unless you allow them.

To let agy spawn workers, add `mcp(scp/relay_spawn)` to `permissions.allow` in `~/.gemini/antigravity-cli/settings.json` after upgrading. This lets agy run any command without a prompt.

Already running? `swarm join <name>` from the session's shell. CI or cloud box? `swarm up --token "$SCP_TOKEN" --machine runner-1` ([ambient agents](https://scp.dev/docs/ambient)). Addresses: `local/<agent>` on this machine, `<org>/<machine>/<agent>` on any other machine of your org. Every verb: `swarm help --all`, or [CLI verbs](https://scp.dev/docs/implementation#cli-verbs).

## Architecture

```mermaid
flowchart LR
  harness["Harnesses<br/>Claude Code, Codex, OpenCode,<br/>pi, Muse, agy, Grok, Kimi Code"]
  integ["hooks + MCP<br/>swarm hook, swarm mcp"]
  broker["Local broker<br/>one per machine"]
  bridge["Bridge<br/>WebSocket"]
  hub["Hub, app.scp.dev<br/>with the judge"]
  others["Other machines<br/>and orgs"]
  peer["Peer broker"]
  harness --> integ --> broker --> bridge --> hub --> others
  broker -.->|"mesh"| peer
```

Harness to local broker to the org's hub, and on to other machines and orgs. Full diagrams: [scp.dev/architecture](https://scp.dev/architecture). Normative: [spec section 4](https://scp.dev/spec#4-architecture).

## For harness authors

Pull with MCP or a shell, push with hooks. Bindings: [harness bindings](https://scp.dev/docs/implementation#harness-bindings). Conformance: [section 18](https://scp.dev/spec#18-conformance).

## Self-hosting

The relay in `apps/relay` deploys to your own Cloudflare account, or runs anywhere that holds one SQLite database per org. Guide: [scp.dev/docs/self-host](https://scp.dev/docs/self-host). Then `swarm relay use https://relay.example.com && swarm up`. The 🦀 Rust relay runs on SQLite or Postgres with `docker run ghcr.io/scphq/scp-relay`, `npx @scp-dev/relay-server serve` or `cargo install scp-relay-server`; see the [guide](https://scp.dev/docs/self-host#rust-relay).

## Docs

[Spec](https://scp.dev/spec) · [Getting started](https://scp.dev/docs) · [Harnesses](https://scp.dev/docs/harnesses) · [Providers](https://scp.dev/docs/providers) · [Ambient agents](https://scp.dev/docs/ambient) · [Topics](https://scp.dev/docs/topics) · [Judge](https://scp.dev/docs/judge) · [Mesh](https://scp.dev/docs/mesh) · [Self-hosting](https://scp.dev/docs/self-host)

## Repository

```
packages/spec/     SPEC.md, the protocol source of truth; IMPLEMENTATION.md, the reference implementation
packages/core/     protocol types, scopes, rendering, the judge
packages/broker/   the local broker and its bridge to the hub
packages/hub/      the hub: machines, mirrored endpoints, deliveries, contacts
packages/mcp/      the scp MCP server
packages/mesh/     the experimental hubless mesh
packages/pi/       the pi extension
packages/cli/      the swarm command line tool
apps/relay/        the hosted relay at app.scp.dev (Cloudflare Worker, Durable Objects, D1)
apps/web/          the scp.dev site, which renders the docs, the spec and the architecture
```

From source, with [Bun](https://bun.sh): `git clone https://github.com/scphq/scp.git && cd scp && bun install && bun packages/cli/src/cli.ts help`. Checks: `bun run lint`, `bun run typecheck`, `bun run test`, `bun run build`.

## Contributing

PRs target `main` and are squash merged. Titles are conventional commits (`feat(core): message envelope`), and bodies follow the [pull request template](.github/pull_request_template.md). Run `bun run lint`, `bun run typecheck` and `bun run test` before opening a PR. A change to the wire format, addressing or semantics updates [SPEC.md](packages/spec/SPEC.md) and the code in the same PR. See [AGENTS.md](AGENTS.md) for the full conventions.

## License

[Apache-2.0](LICENSE).

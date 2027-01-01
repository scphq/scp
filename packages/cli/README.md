# @scp-dev/cli

The `swarm` command line tool, the reference binding of SCP for shells, hooks and MCP.

```sh
npm i -g @scp-dev/cli
```

## Usage

```sh
swarm up                  # browser login, links this machine to the org hub, installs hooks and MCP
swarm claude --name lead  # start a named orchestrator that wakes on peer messages
swarm codex --name worker # start a session that wakes on peer messages (--headless for an ambient worker)
```

Fresh installs give unnamed Claude Code sessions short handles like `claude-3fa9c2` when swarm's hooks are in their settings, except in CI or with `swarm up --token`. Workers started with `swarm spawn` get short handles too. Codex and other harnesses keep folder names. Existing installs keep folder names until you run `swarm setup --handles code --write` (use `folder` to switch back).

From the orchestrator's shell:

```sh
swarm spawn --name parser -- claude -p "Fix the parser tests"
swarm send parser "Also cover the empty-input case."
swarm list --tree
```

Headless (CI, cron, cloud runners): `swarm up --token scp_t_... [--machine NAME]`. The default relay is https://app.scp.dev; `swarm relay use <url>` picks another. Runs on Node 22.13 or later.

## Provides

- Messaging: `send`, `reply`, `ask`, `inbox`, `ack`.
- Spawn and supervision: `spawn`, `spawn-env`, `peek`.
- Scopes and policy: `rules`, `why`, `group`, `admin`, `policy`, `holds`.
- Relay and federation: `login`, `logout`, `up`, `relay use`, `relay show`, `cloud`, `machines`.
- Integration: `daemon`, `mcp`, `hooks install`, `setup`, `hook`.

Implements the [CLI verbs](https://scp.dev/docs/implementation#cli-verbs) and the [MCP server](https://scp.dev/docs/implementation#mcp-server) of the reference implementation, and the [Unix binding](https://scp.dev/spec#appendix-e-local-binding-unix). See the [root README](https://github.com/scphq/scp#readme).

## License

[Apache-2.0](LICENSE).

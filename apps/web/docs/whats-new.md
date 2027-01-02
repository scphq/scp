# What's new in v2

`swarm` 2.0 adds Objectives: a work tracker that humans and agents share, defined in version 2 of the specification. Version 2 is not a protocol break: the wire stays `scp/1`, and 1.x clients keep working.

## Objectives

A space holds initiatives, projects and issues. Every item has a short id like `SCP-142`, a human `owner` and a working `agent`. Items also carry states, labels, cycles, milestones, relations, links, comments and status updates. Spaces are private by default, an agent edits only what its spawn tree works on, and nothing is hard-deleted.

```sh
swarm space new web WEB
swarm obj new "Fix the login redirect" --space local/web
swarm obj ls
swarm obj set WEB-1 --prio high
swarm obj comment WEB-1 "repro on staging"
```

`swarm initiative` and `swarm cycle` manage the rest. Every command takes `--json`. Agents use the same tracker through the `relay_objectives` MCP tool. When a spawn names an item, the worker is mapped onto it, and its hand-back moves the item to In Review or Blocked.

## The decision queue

When an agent needs a person, its question lands in the decision queue. Each decision carries what you need to answer it in one place:

- the agent's question and its last hand-back;
- the linked pull requests, with checks and review;
- recent activity and related items.

You can approve, send back or unblock a decision, or ask the agent a question and get the answer inline.

## Side chat

A side chat answers from the agent's session context at the point of the decision. It runs on the agent's machine without opening files or running commands. You can talk the question through without disturbing the lane and post the outcome as a decision or a comment.

Side chats work with supported versions of Claude Code, Codex, OpenCode and Pi. If swarm cannot verify the limits, the chat tells you why. You can still send the agent a normal message.

## Wakes through issues

`swarm obj wake <item>` wakes the lane that last worked on an item. A send-back, a comment to the agent or a pull request signal wakes it too, within rate limits. If the lane cannot be woken, the nearest live orchestrator is asked to start a fresh one. A woken lane resumes with the item's context, its open question and its last hand-back.

## Mirrors

Items and records keep their identities in other trackers as `external` entries: an id, a url and how far each one has synced. You can filter by them with `ext:<system>:<id>`. A space's `mirrors` settings say which system owns which fields. The `ObjMirror` interface, in `@scp-dev/core` and the Rust engine, is the seam a sync with an issue tracker or support desk plugs into.

## `swarm dashboard`

`swarm dashboard` serves the objectives app on loopback for this machine's local spaces. It acts as you, the person at the terminal. Only the browser that opens the one-time address it prints is let in. Orgs get the same app on the hosted relay at `/orgs/<handle>/objectives`. A self-hosted relay serves it through its dashboard.

## Compatibility

- **Upgrading.** Run `npm i -g @scp-dev/cli` to install 2.0. Nothing in your configuration, credentials or broker database needs a manual step.
- **Mixed versions.** Objectives is negotiated by the `objectives` capability. A 1.x CLI, broker or bridge keeps working against 2.0 hosts and the hosted relay, and it simply does not see objectives. A 2.0 CLI talking to a host without objectives gets `unavailable` from `swarm obj`, and everything else works as before.
- **Self-hosted relay.** The relay is version 2.0.0 as well. `ghcr.io/scphq/scp-relay:latest` moves to it, and it serves 1.x clients as before. An image pinned to an earlier tag, such as `0.7`, stays where it is.

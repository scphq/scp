---
"@scp-dev/cli": patch
"@scp-dev/spec": patch
---

`swarm setup` now pre-approves 14 relay tools for agy, including read receipts.

- Setup still allows `relay_send`, `relay_ask`, `relay_ask_wait`, `relay_reply`, `relay_inbox`, `relay_list`, `relay_peers`, `relay_publish`, `relay_subscribe`, `relay_whoami`, `relay_set_status`, `relay_set_now`, `relay_set_title` and `relay_status`.
- Setup no longer pre-approves `relay_join`, `relay_link_accept`, `relay_leave`, `relay_rules`, `relay_group`, `relay_topics`, `relay_objectives`, `relay_peek`, `relay_set_peek` and `relay_spawn`.

On upgrade, `swarm setup` marks pending removals with `!`. Pending removals never cause `swarm up` to fail. It keeps all agy rules and lists pending removals on stderr on every run. Only `swarm setup --write` removes and names the obsolete rules setup added. Setup keeps your rules.

Without a matching rule, interactive agy prompts before running a tool and headless `agy -p` refuses it. To allow a tool after upgrading, add `mcp(scp/<tool>)` to `permissions.allow` in `~/.gemini/antigravity-cli/settings.json`. Setup notes extra relay tool rules in the plan. Setup, `swarm agy` and `swarm spawn -- agy -p` warn about a rule you add only if it allows `relay_spawn`, which lets agy run any command without a prompt.

If the settings file repeats the `permissions` or `allow` key, setup names the file and leaves it untouched. `swarm setup --undo` restores a blank settings file byte for byte.

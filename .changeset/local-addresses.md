---
"@scp-dev/core": minor
"@scp-dev/hub": minor
"@scp-dev/broker": minor
"@scp-dev/cli": minor
"@scp-dev/mesh": minor
"@scp-dev/relay": minor
"@scp-dev/spec": minor
---

Addresses of this machine render as `local/<handle>` and the human as `local/`, and every other machine of the account renders as `<org>/<machine>/<handle>` once the hub names the account (SPEC 1.1). `me/` stays accepted as a deprecated input alias everywhere an address is read, so existing scripts, prompts, rules files and stored state keep working, and old and new brokers interoperate. A client whose `hello` does not list the new `local_addresses` capability, such as the hooks and MCP servers of sessions opened before an upgrade, keeps reading local addresses as `me/` on its connection. A runner's spawn request keeps `parent` as `me/<machine>/<handle>`, which older CLIs on the other machine link under. `cloud_status` reports the hub's `account`. Hubs refuse to create an account or organization named `local` or `me`, and a `#` segment, reserved for topics, never names an endpoint.

---
"@scp-dev/spec": patch
"@scp-dev/core": patch
"@scp-dev/mcp": patch
"@scp-dev/hub": patch
"@scp-dev/cli": patch
"@scp-dev/relay": patch
---

An agent without a title now shows as its harness and code, "Claude 3fa9c2" for `claude-3fa9c2`, where its title would show. This is for display only: the title stays null in JSON output and no handle changes. It applies to a handle made of a known harness name, a hyphen, and six lowercase hex characters with at least one digit and one letter, with or without the `-2` to `-999` a taken handle gets. Only the handle counts, so an agent whose folder or chosen name gives such a handle shows the label too.

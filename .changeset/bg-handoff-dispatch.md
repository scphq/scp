---
"@scp-dev/cli": patch
"@scp-dev/spec": patch
---

A Claude Code session sent to the background with `/bg` keeps its name, children and mail again on Claude Code 2.1.331 and later. Those releases leave `CLAUDE_CODE_SESSION_KIND` and `CLAUDE_BG_SOURCE` out of what hooks and MCP servers inherit, so the background session's claim no longer marked a hand-off and it came up under a new auto name beside its idle origin. A session that claimed one of the daemon's spares also never named its origin, as its command line names only the spare. A claim from a background Claude Code process now reads the session's dispatch in Claude Code's daemon roster: its `source` marks the hand-off, and a forking resume there names the origin when the command line names none.

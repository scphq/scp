---
"@scp-dev/spec": patch
"@scp-dev/core": patch
"@scp-dev/broker": patch
"@scp-dev/mcp": patch
"@scp-dev/hub": patch
"@scp-dev/cli": patch
"@scp-dev/relay": patch
---

An agent without a title whose handle is a harness name and a six-digit hex code, like `claude-3fa9c2`, now shows as "Claude 3fa9c2" wherever its title would show. Its title stays null in JSON output, and no handle changes. An agent in a folder named like such a code, for example `claude-3fa9c2` in `3fa9c2`, gets the label too.

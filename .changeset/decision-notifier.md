---
"@scp-dev/spec": patch
"@scp-dev/core": patch
"@scp-dev/cli": minor
---

The native broker can tell you on an outside channel about a decision you have not answered. Notifiers in `~/.config/scp/notifiers.json` run once per open decision after a wait (5 minutes by default), with the decision on stdin; a failed run is retried with backoff for as long as the decision stays open. Only public decisions of the plain `choice` type are handed to a notifier. The first notifier is `swarm notify-telegram`, which posts who asks, the question and its options to a Telegram chat with the Bot API (never the decision's context; `"details": false` in `telegram.json` sends no agent text at all); you still answer at the computer.

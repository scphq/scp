---
"@scp-dev/spec": patch
"@scp-dev/core": patch
"@scp-dev/cli": minor
---

The native broker can tell you on an outside channel about a decision you have not answered. Notifiers in `~/.config/scp/notifiers.json` run once per open decision after a wait (5 minutes by default), with the decision on stdin; failures are retried with backoff, and a restarted broker does not notify again. Only public decisions of the plain `choice` type are sent. The first notifier is `swarm notify-telegram`, which posts the decision to a Telegram chat with the Bot API; you still answer at the computer.

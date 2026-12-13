---
"@scp-dev/spec": patch
"@scp-dev/core": patch
"@scp-dev/cli": minor
---

The native broker can tell you on an outside channel about a decision you have not answered. Notifiers in `~/.config/scp/notifiers.json` run once per open decision after a wait (5 minutes by default), with the decision on stdin; a failed run is retried with backoff for as long as the decision stays open. Only public decisions of the plain `choice` type are handed to a notifier. Telegram is built in: `{"telegram": {}}` with a private `telegram.json` holding the bot token and chat id posts who asks, the question and its options to that chat (never the decision's context; `"details": false` sends no agent text at all); you still answer at the computer.

---
"scp-relay": patch
---

The native relay derives a mirrored agent's activity from its mirrored `active_at`, as SPEC 11.4 and the TypeScript hub do. It also counted the hub's own `last_seen`, which a bridge closing or a full mirror refreshes, so every idle agent of a reconnecting machine stopped being historic for `historicAfterS` and came back into `list`, the dashboard and other bridges' `hello`. A mirror that leaves out `active_at` now falls back to its `last_seen` instead of keeping the previous value, and a future `active_at` is clamped once when it is mirrored, so it no longer keeps the agent active until that time passes.

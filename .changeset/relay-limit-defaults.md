---
"scp-relay": patch
"@scp-dev/hub": patch
"@scp-dev/relay": patch
"@scp-dev/spec": patch
---

The native relay starts on SPEC Appendix D's limits: frames of at most 262144 bytes (it allowed 16 MiB) and 10 refusal audit rows per minute per code (it kept them all). With `frameBytes=Infinity` it reported `null` in `hello` while still enforcing 16 MiB; it now reports the 16 MiB its transport keeps. Every hub skips a limit key it does not know with a warning instead of refusing to start, so `SCP_LIMITS` shared between relay versions no longer stops one, and a duration given as `0` or `null` keeps its default on the native relay as on the TypeScript hub. SPEC 14.1 states these rules and the hosted relay's lifted caps.

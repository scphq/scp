---
"scp-relay": patch
"@scp-dev/core": patch
"@scp-dev/hub": patch
"@scp-dev/relay": patch
"@scp-dev/spec": patch
---

The native relay and the TypeScript hubs agree on more of the hub wire. The native relay creates the account's human row with the account, so `list`, `peers` and `snapshot` show it on a fresh account. `machines_rm`, an idle client machine's expiry and a forgotten tombstone retire a machine's rows instead of deleting them, so the messages they sent and the deliveries they read stay readable as on the TypeScript hub. `list` ignores a `machine` filter and filter values outside their sets, `snapshot` carries 50 activity rows by default and `watch` 20, `inbox` takes a `limit` below 1 as 1, a local event with no known recipient counts as no one's activity, a bridge that closes with nothing to change sends no empty delta, the credential scanner reads only a view's and a claim's free text, and a bridge's refusal of a relay notice sends nothing back. On every hub a mirrored timestamp is an RFC 3339 date-time (the TypeScript hubs took anything `Date.parse` read, in the host's time zone), a `hello` names one role, a binary WebSocket frame is refused with the socket kept open, and 426 and 405 answer `{error, message}`. SPEC states each rule.

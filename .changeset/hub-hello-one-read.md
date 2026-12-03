---
"@scp-dev/core": patch
"@scp-dev/hub": patch
---

A bridge's `hello` and a machine's full `endpoints` notification read the rows they list once, instead of reading each row's tree and parent again: about 4 SQL statements per listed endpoint down to a handful per call, and a machine's rows found through the `remote` index rather than a scan of every endpoint.

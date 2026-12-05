---
"scp-relay": patch
---

Native relays that share one store no longer bring back a machine another relay process released: closing a bridge or client, a mirror and a `machine_wake` registration or wake state now write only while the machine is still bound (to the same credential where it applies), checked under the account's write lock, and a mirror writes only the rows it changed. Maintenance no longer re-reads every row of every loaded account each second: each second it runs only the machine wakes of accounts that have wake state, and every ten minutes, starting at once, it sweeps every account that holds hub data, so expiry, retention and idle purge also run for an account no one touched since a restart.

---
"scp-relay": patch
---

The native relay writes the audit rows the TypeScript hubs write, with the same fields: `machine_bind {machine, kind}` when a machine binds, `bridge {machine}` for each bridge link, `claim {handle, harness, joined?}` (the human's `{handle: "", harness: "human", tty}`) and `resume {}` for each client hello, `ack` (`{machine, count}` from a bridge, `{count}` from a client) when deliveries are acknowledged, `reject {code, machine}`, `machine_release {machine, endpoints}`, `machine_forget {machine, endpoints}`, and `revoke {sockets}` and `machine_unbind {machine}` when a credential is revoked. `log` showed none of these on a self-hosted native relay.

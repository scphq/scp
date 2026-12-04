---
"scp-relay": patch
---

A credential revoked with `scp-relay token revoke`, from any process sharing the store, now closes its open sockets on the running relay within a second (1008, after a `revoked` notice) and releases the machines it bound, as the hosted relay does. Until now they stayed open until their next revalidation, up to five minutes, and a machine whose credential had no open socket stayed bound to it, so the member could not take it back with a new credential. Every second the relay also releases any machine still bound to a revoked credential, which covers revocations made while it was stopped. A store migration indexes revoked credentials and machine bindings by credential.

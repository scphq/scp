---
"scp-relay": patch
"@scp-dev/hub": patch
"@scp-dev/spec": patch
---

- scp-relay 2.0.0 through 2.1.1 skipped space access checks on replay and queued delivery. After credential revocation, an owner or admin using a full login to re-claim an endpoint or bind a replacement bridge could receive the previous holder's objectives mail, including mail sent while the machine was unbound.
- The Rust relay and the TypeScript hub both lacked the access recheck before returning item thread replies through `ask_wait` and `ask`. Both now recheck access before returning a reply or marking it read.
- The relay now withholds objectives mail, except chat turns, while the recipient lacks access or its controller is missing from the account. Both hubs now drop pending objectives sends if the recipient changes before delivery.
- The relay now deletes read and unread deliveries tagged with `obj` when it unbinds a machine after credential revocation and again when it rebinds the machine. On a direct re-claim or bridge adoption, both hubs keep the remaining objectives mail for the same member and delete it for a different member.
- Both hubs log one `objectives_mail_dropped` row per endpoint with deletions on a holder change. The hosted and TypeScript hubs also log deletions when an agent's controller leaves the account.
- For held objectives asks and chat turns without a recipient snapshot, both hubs allow release to the same endpoint unless they recorded a holder change after storage. A recorded change stops delivery and triggers notices to the reviewer and sender, while a failed store read leaves the hold available for retry. For ordinary holds with one non-topic recipient and either `kind=request` on an `obj:` thread or no `kind` on a `chat:` thread, both hubs resolve bare handles on the sender's machine and deliver once on release unless they recorded a holder change for that endpoint after storage.
- An objectives send stored on scp-relay 2.1.1 or on the TypeScript hub (including the hosted hub) before this release can still reach a new holder if the only holder change went unrecorded between storage and the upgrade. Affected judge holds expire seven days after storage on both hubs.
- Earlier relay versions never recorded claim members. On the first upgrade from 2.1.1, the relay keeps queued objectives mail and delivers it when agents reconnect on unchanged machine bindings.
- Startup cleanup removes mail only after a downgrade to 2.1.1 and a subsequent upgrade. For bindings it cannot verify, the relay clears recorded claim members, deletes their objectives deliveries and logs the deletions.
- On PostgreSQL, cleanup runs after migrations commit and rechecks each affected account under the same lock as hub writes.
- For `scp-relay-store` embedders, the new trait methods fail closed by default, with `supports_objective_mail` returning `false` and `objective_recipient` returning an error on objectives releases. Until the store atomically deletes and audits stale deliveries on every holder change and declares that contract through `RelayStore::supports_objective_mail`, the relay logs one startup error and withholds queued objectives mail without deleting it.

---
"scp-relay": patch
"@scp-dev/hub": patch
"@scp-dev/spec": patch
---

- scp-relay 2.0.0 through 2.1.1 skipped space access checks on replay and queued delivery and could pass objectives mail to an owner or admin re-claiming an endpoint or binding a replacement bridge after revocation, including mail sent while unbound. The relay now rechecks access and clears stale mail on holder changes, and both hubs add the missing reply check for `ask_wait` and `ask`.
- The relay now withholds that mail, except chat turns, while the recipient lacks access or its controller is missing from the account. Both hubs now drop pending objectives sends if the recipient changes before delivery.
- The relay now deletes read and unread deliveries tagged with `obj` when it unbinds a machine after credential revocation and again when it rebinds the machine. On a direct re-claim or bridge adoption, both hubs keep the remaining objectives mail for the same member and delete it for a different member.
- Both hubs log one `objectives_mail_dropped` row per endpoint with deletions on a holder change. The hosted and TypeScript hubs also log deletions when an agent's controller leaves the account.
- An objectives send stored on scp-relay 2.1.1 or on the TypeScript hub (including the hosted hub) before this release can still reach a new holder if the only holder change went unrecorded between storage and the upgrade. Affected judge holds expire seven days after storage on both hubs.
- For `scp-relay-store` embedders, the new trait methods fail closed by default, with `supports_objective_mail` returning `false` and `objective_recipient` returning an error on objectives releases. Until the store atomically deletes and audits stale deliveries on every holder change and declares that contract through `RelayStore::supports_objective_mail`, the relay logs one startup error and withholds queued objectives mail without deleting it.
- After a relay upgrade, an unrecorded claim member stays unknown until the next claim records it, so queued objectives mail survives that first re-claim if the machine binding (credential, member and user) is unchanged and is deleted if the binding changed or is missing. After a downgrade and upgrade, the relay clears recorded claim members and deletes their queued objectives mail if it cannot verify that the machine binding stayed the same.

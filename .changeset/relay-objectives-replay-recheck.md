---
"scp-relay": patch
"@scp-dev/hub": patch
"@scp-dev/spec": patch
---

- scp-relay 2.0.0 through 2.1.1 replayed and delivered queued objectives mail without rechecking the recipient's space access. The relay now withholds that mail, except chat turns, while the recipient lacks access or its controller is missing from the account.
- Both hubs now check access before returning an objectives reply through `ask` or `ask_wait`.
- In scp-relay through 2.1.1, an owner or admin using a full login after credential revocation could receive the previous member's queued objectives mail by re-claiming an endpoint or binding a replacement bridge.
- Through 2.1.1, objectives mail sent between revocation and the next machine binding could also reach the new holder.
- The relay now deletes read and unread deliveries tagged with `obj` when it unbinds a machine after credential revocation and again when it rebinds the machine. On a direct re-claim or bridge adoption, both hubs keep the remaining objectives mail for the same member and delete it for a different member.
- After a relay upgrade, an unrecorded claim member stays unknown until the next claim records it, so queued objectives mail survives that first re-claim if the machine binding (credential, member and user) is unchanged and is deleted if the binding changed or is missing.
- After a downgrade and upgrade, the relay clears recorded claim members and deletes their queued objectives mail if it cannot verify that the machine binding stayed the same.
- The upgraded relay carries a stored objectives send if the only holder change went unrecorded between storage on scp-relay 2.1.1 and the upgrade, but affected judge holds expire seven days after storage.
- Both hubs log one `objectives_mail_dropped` row per endpoint with deletions on a holder change. The hosted and TypeScript hubs also log deletions when an agent's controller leaves the account.
- Custom `scp-relay-store` backends must route every holder change through one atomic cleanup and audit step equivalent to `Transaction::change_holders` and declare that contract by returning `true` from `RelayStore::supports_objective_mail`.
- Until then, the relay logs one error at startup and keeps queued objectives mail in the store without delivering it, leaving ordinary mail, objectives state and all calls unchanged.

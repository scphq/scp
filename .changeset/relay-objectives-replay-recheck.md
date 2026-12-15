---
"scp-relay": patch
"@scp-dev/hub": patch
"@scp-dev/spec": patch
---

- scp-relay 2.0.0 through 2.1.1 replayed and delivered queued objectives mail without rechecking the recipient's space access. The relay now withholds that mail, except chat turns, while the recipient lacks access or its controller is missing from the account.
- Both hubs now check access before returning an objectives reply through `ask` or `ask_wait`.
- In scp-relay through 2.1.1, an owner or admin using a full login after credential revocation could receive the previous member's queued objectives mail by re-claiming an endpoint or binding a replacement bridge.
- Through 2.1.1, objectives mail sent between revocation and the next machine binding could also reach the new holder.
- The relay now deletes read and unread objectives deliveries tagged with `obj` whenever an endpoint's holder changes. This includes revocation and the next binding.
- Both hubs log one `objectives_mail_dropped` row per endpoint with deletions on a holder change. The hosted and TypeScript hubs also log deletions when an agent's controller leaves the account.

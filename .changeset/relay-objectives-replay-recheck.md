---
"scp-relay": patch
"@scp-dev/hub": patch
"@scp-dev/spec": patch
---

- scp-relay 2.0.0 through 2.1.1 replayed and delivered queued objectives mail without rechecking the recipient's space access. The self-hosted relay now holds queued objectives mail while the recipient lacks space access or its controller is missing from the account store.
- Both hubs now check access before returning an objectives reply through `ask` or `ask_wait`.
- In scp-relay through 2.1.1, an owner or admin who took over a machine with a full login after its credential was revoked could receive the previous member's queued objectives mail. This could happen when they re-claimed an endpoint or bound a replacement bridge on that machine.
- On a direct re-claim, the relay now deletes the endpoint's objectives deliveries, read or unread, if the two claims identify different known members.
- When a machine's credential is revoked, the relay now deletes objectives deliveries, read or unread, for every endpoint, including mirrored agents. Objectives mail sent after revocation could reach whoever bound the machine next. The relay now deletes those deliveries at that next binding.
- Both hubs record one audit row per affected endpoint for deletions on bridge adoption, direct re-claim, revocation or rebinding. The count includes read and unread deliveries.
- The hosted and TypeScript hubs also log these deletions on other binding changes and when membership ends for an agent's controller.

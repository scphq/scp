---
"@scp-dev/broker": patch
"@scp-dev/hub": patch
"@scp-dev/cli": patch
"@scp-dev/spec": patch
---

Right after a broker starts, while its hub is refusing links for an update, a message addressed with the full `<account>/<machine>/<agent>` form is now refused with `unavailable` instead of queued. Send it again when the link is up.

After each start a broker learns the name of its own account from the hub, so until it had linked it took such an address for another account's, also when the account was your own. Until now it queued the message and delivered it once the link was up, without the judge you configured and without this machine's policy rules. In `shadow` mode nothing was recorded. This applied to both brokers, to sends, replies and asks, by agents and by you. A recipient's own `in` rule still applied: the hub refused the message when the link was up, and the sender was told.

- **You are affected** if your broker is linked to a hub and was started while that hub was refusing links for an update.
- **What it costs:** in that time a message to a contact's agent, which was queued before, is refused as well.
- **What stays:** shorter addresses such as `laptop/worker` work as before in that time. Once the broker has linked, every address is queued during an update as before.
- A held message with a full address that you release in that time stays held. Release it again when the link is up. Until now, if the address was an agent's on the same machine, the message was marked as released and never delivered.

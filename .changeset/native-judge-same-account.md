---
"@scp-dev/cli": patch
---

The native broker now applies the policy's judge boundaries to a message to any agent or human of your own account, however the sender writes the address, once the broker has linked to the hub since it started. Until now, on a broker linked to a hub, a message skipped the judge when its address began with your account or with a machine's name, such as `acme/laptop/worker`, `laptop/worker` or `acme/worker`. The broker took it for a message to another account, which is the hub's to judge. This left out messages to your other machines. It also left out messages between two agents on the same machine, so an agent could avoid the judge by the way it wrote an address. The TypeScript broker applied its boundaries to all of these.

You are affected if you use the native broker (the default since 1.8.0, opt-in since 0.19.0), your policy configures a judge, and the broker is linked to a hub. After the upgrade these messages are judged like the others: they use your judge model, if you configured one, and count towards the judge budget, and in `enforce` mode they can be held, redacted or refused.

In `enforce` mode each message that skipped the judge left a `judge_skipped` row in the audit log, which keeps rows for 30 days. `swarm log --judge --limit 1000` shows the newest 1,000 judge rows. A `judge_skipped` row with the reason `other_account_judged_by_hub` has the sender, a hash of the body and the addresses as written. An address with three parts that starts with another account was skipped rightly. A message to any other address there should have been checked against your boundaries, unless the send was refused, for example because the address does not exist: that left such a row too. In `shadow` mode no judge row was recorded for these messages.

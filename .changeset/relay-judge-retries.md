---
"scp-relay": patch
---

The relay no longer holds a delivered message or released topic publish again on a keyed retry, and reviewers see a missing hold if another decision or expiry wins the race.

The relay rejects a different message under the same key before calling the judge. Once delivery commits, a failure to record the judge's decision, look up contact subscribers or save their delivery counts no longer causes a send error.

If your custom `scp-relay-store` backend keeps the new defaults, the relay returns `unavailable` for hold releases, keyed sends the judge would check and, while any hold in the account is open, every keyed send without a hold under the sender's exact key (including cross-account forwards, judge on or off). Otherwise eligible sends resume once all holds in the account are resolved or the relay's sweep expires them, including those in `releasing`. To opt in, implement `waiting_hold_keys` with `lists_waiting_hold_keys`, `atomic_judge_fingerprint` and `atomic_hold_release`, follow the updated contracts in the trait docs for `due_holds`, `hold_accounts`, `waiting_hold` and `HubWrite::idempotency_results`, and use `..HubWrite::default()` in literals.

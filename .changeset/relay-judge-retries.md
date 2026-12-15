---
"scp-relay": patch
---

The relay no longer holds a delivered message or released topic publish again on a keyed retry, and reviewers see a missing hold if another decision or expiry wins the race.

The relay rejects a different message under the same key before calling the judge. Once delivery commits, a failure to record the judge's decision, look up contact subscribers or save their delivery counts no longer causes a send error.

A custom `scp-relay-store` backend that keeps the defaults for `waiting_hold_keys`, `atomic_judge_fingerprint` and `atomic_hold_release` gets `unavailable` for keyed sends the judge would check, for hold releases and, while any hold in the account is open, for every keyed send without a hold under that sender's exact key (including cross-account forwards, even with the judge off or unconfigured).

The relay keeps holds in `releasing` across restarts, and the store `testsuite` now requires `due_holds` and `hold_accounts` to count these holds only once they expire, `waiting_hold` to break `created_at` ties by highest ID and `idempotency_results` to reject a missing `id` with `Conflict` and update both idempotency and `judge_sent` only for matching message IDs.

The new `HubWrite` fields `judge_fingerprint` and `release` break exhaustive struct literals and patterns, so use `..HubWrite::default()` in literals and `..` in patterns.

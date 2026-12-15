---
"scp-relay": patch
---

The relay no longer holds a delivered message or released topic publish again on a keyed retry, and reviewers see a missing hold if another decision or expiry wins the race.

The relay rejects a different message under the same key before calling the judge. Once delivery commits, a failure to record the judge's decision, look up contact subscribers or save their delivery counts no longer causes a send error.

Custom `scp-relay-store` backends must implement `RelayStore::waiting_hold_keys` and save `HubWrite::judge_fingerprint` with the delivery's retry result.

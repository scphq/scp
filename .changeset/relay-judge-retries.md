---
"scp-relay": patch
---

The relay no longer holds a delivered message or released topic publish again on a keyed retry, and reviewers see a missing hold if another decision or expiry wins the race.

The relay rejects a different message under the same key before calling the judge. Once delivery commits, a failure to record the judge's decision, look up contact subscribers or save their delivery counts no longer causes a send error.

With the new `scp-relay-store` defaults for `waiting_hold_keys`, `atomic_judge_fingerprint` and `atomic_hold_release`, new keyed sends that need judging, hold releases and keyed sends that miss an exact match while the account has open holds are refused with `unavailable`.

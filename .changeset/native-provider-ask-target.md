---
"@scp-dev/cli": patch
---

The native broker returns `unavailable` without delivering an Objectives ask when the provider omits the target or sends an empty target. Releasing a held ask uses the saved target if the inline record lacks one. Releasing a held ask that an earlier version saved without a target now succeeds instead of failing.

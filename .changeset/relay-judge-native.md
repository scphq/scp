---
"scp-relay": minor
"@scp-dev/cli": patch
"@scp-dev/core": minor
"@scp-dev/hub": minor
"@scp-dev/relay": minor
"@scp-dev/spec": patch
---

The self-hosted Rust relay judges each account's own sends as the hosted relay does. With `JUDGE_MODEL` and a key in `JUDGE_API_KEY` or `OPENROUTER_API_KEY` (or `serve --judge-model`, `--judge-provider`), an account's owners or admins turn the judge on through `/v1/dashboard/judge`, or the operator with `scp-relay judge on`. While it is on, every send between the account's machines is judged before delivery: enforce, effort medium, failing open after 12 s, a malformed answer or a model error. The model is asked with the account released and the send checked again at commit. Held messages are listed, released and refused through `/v1/dashboard/holds` or `scp-relay holds list|release|refuse`, with the same notices to the sender and the same `judge_*` audit rows, and only by credentials that never connected to the hub; listings never show a body, and a hold keeps it only until it is resolved or expires. `JUDGE_BASE_URL` (`--judge-url`) points the judge at an OpenAI- or Anthropic-shaped API of your own, on the Rust relay and the hosted relay alike: https, or http to a loopback host. A `judge_refused` error from a hub now carries `side`, `categories` and `reason` in its data, as SPEC 5 requires. `judgeFromEnv` in `@scp-dev/hub` and `judgeBaseUrl` and `judgeProvidersAt` in `@scp-dev/core` read these settings. The relay conformance suite runs the judge and hold scenarios on every relay against a deterministic model stub.

# Example feature ledger (tracking board)

Every feature a maintainer mentions gets an entry here, so nothing gets lost between sessions.

Status key: 💡 idea · 🛠 in-progress (lane/PR) · ✅ shipped · ⏸ parked/blocked · 👤 waiting on a maintainer

- ✅ **SDKs shipped** (2026-10-27): the TypeScript and Python SDKs are out, docs in https://github.com/example/platform/pull/801. Follow-ups: replay signal.
- 💡 **Remote containers, tunneled back** (2026-10-27, a maintainer: "what if people could run their containers on our machines?"). Not started.
  Open questions: volumes, port forwarding.
- 🧭 **Cloud-only fleet switch** (10-27): audit what still runs locally. Lane switch-cloud-v1 (read-only first).

## Autoscaler / fleet scale-out
- 🛠 **Doubled disk overnight** (2026-10-27): mirror split one host at a time.
- ✅ **Phase-out of the old box** — drained, done (platform #1042 merged).
- 💡→🛠 **Cross-region spreading** (2026-10-28): score by closeness and free capacity. Lane platform-orch-v3 (plan first).
- 🐛 **Burst boxes destroyed while busy** (10-29): they live 8h and take 12h sandboxes.
- ⏸ **Second provider** (2026-10-30): sold out, parked.
- 👤 **Re-home the shared image** (2026-10-31): waiting on a maintainer's go.
- (done) 🛒 **Fourth node** ordered and onboarded.
- ℹ️ the small boxes are memory-starved: about four sandboxes each.
- ✅ 10-28 ~19:40Z: a test box cancelled through the API.
- 🐞 **Release marker missing after an old update** (10-28): the old script runs and leaves no marker.

## Dashboard / product
- ✅ **Keys page** — #726 merged 2026-10-26, see https://github.com/example/platform/commit/abcdef0123456789 and https://github.com/example/platform/releases/tag/v1.2.0.
- 💡 **Tailwind for the site** — add it beside the existing CSS. NOT a big-bang rewrite.
- 💡 **Tailwind for the site** — a second mention, kept apart.

## 2026-10-29 20:30Z CI wedge + merges
- DECISION (20:20Z): merge without waiting for CI; a clean review at the exact head stays the bar.
- 🛠 **Hub alarm watchdog** (a worker cron pokes an overdue hub). Lane platform-impl-v3.
- PENDING: the hub table is never pruned.

### 1) Revenue tracking
- 💡 **Revenue page** (2026-10-26): revenue, cost and margin per month.
- 2026-11-07 ~03:30Z A/A finding: the guard only catches large regressions.

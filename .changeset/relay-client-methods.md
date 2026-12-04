---
"scp-relay": patch
"@scp-dev/hub": patch
---

The native relay answers the hub client methods `title`, `peers`, `receipts`, `message` and `leave` (SPEC Appendix A), which it refused as unknown, so `swarm --cloud title`, `peers`, `status <id>` and `leave` failed against a self-hosted native relay while they worked on the hosted one. A connection that leaves no longer acts as the endpoint it left on either hub, and on the native relay the endpoint stays online while another connection still holds it. Without an endpoint, every hub client call is refused `unauthorized`.

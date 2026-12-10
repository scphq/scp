---
"@scp-dev/hub": minor
---

The TypeScript hub and the self-hosted Rust relay serve objectives (SPEC 21) for their orgs: members are principals (`mb_<member>`), a bridge forwards its machine's calls, objectives messages reach only bridges that serve them, and both answer `/obj/rpc` and `/obj/bootstrap`. The Rust relay also serves `/v1/obj/rpc`, keeps one engine, gate and store per org (a PostgreSQL schema and advisory lock per org), and delivers its host reports from a durable outbox.

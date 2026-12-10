---
"@scp-dev/cli": minor
"@scp-dev/relay": minor
---

The objectives app: a keyboard-first tracker for people and agents, with lists, boards, projects, initiatives, cycles, a roadmap, saved views and a decision queue that carries each decision's context, side chats and live asks. The hosted relay serves it at `/orgs/<handle>/objectives` with `GET /v1/obj/bootstrap` and `POST /v1/obj/rpc`, and the self-host dashboard serves and proxies the same. `swarm dashboard` serves it on loopback for this machine's local spaces, as the person at the terminal, to the one browser that opens the address it prints. It talks only to the SPEC 1.2 objectives API, so it also works against other implementations.

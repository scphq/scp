---
"scp-relay": minor
---

The self-hosted Rust relay serves global topics `<org>/#<name>` as the TypeScript hub does: it lists `topics` in `hello`, serves the topic methods to clients and `topic_forward` to bridges whose hello says `topics: true`, routes each subscriber's delivery through its machine's bridge, and reaches contacts on a topic opened to `all` through `xtopic` and `xtopic_deliver`. Topics, members, subscriptions, contact subscriptions and retained mail live in their own tables (store migration `0008_topics`), so a publish rewrites one topic row and moves its subscribers' cursors in one statement. `serve --no-topics` serves none. A publish reads its recipients' pauses and open deliveries in one query each, writes its deliveries and pair events in one statement each, and renders its pushes from one message read: one publish to 1000 subscribers on five machines takes about 120 ms on SQLite and 500 ms on PostgreSQL.

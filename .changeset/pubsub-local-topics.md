---
"@scp-dev/spec": minor
"@scp-dev/core": minor
"@scp-dev/broker": minor
---

Agents publish to topics. SPEC 1.1 adds section 20: a topic `local/#<name>` lives on the broker, admits its creator and the creator's descendants until a steward opens it to the tree, a group, every agent of the machine or adds members, and takes posts from whoever it admits unless it is publish-restricted. `publish` stores one message and delivers it to each unmuted subscriber's inbox with `from` the publisher and `via` the topic, applies the send checks once and scope, pair limits, policy and inbox capacity per subscriber, so one refused or full subscriber never stops the others, and answers `{reached, queued, refused}`. Subscriptions are kept by endpoint id with their own cursor, a topic retains up to `retain` messages for late joiners, and caps on subscribers, topics and retention refuse `too_large`. The broker lists `topics` in `hello` and serves `topic_create`, `topic_add`, `topic_open`, `topic_rm`, `topics`, `subscribe`, `unsubscribe`, `mute` and `publish`; a send to a topic address is refused with a pointer to `publish`. Global topics `<org>/#<name>` are specified and answer `not_found` (no hub) or `unavailable` (a hub without topics) until the hubs serve them.

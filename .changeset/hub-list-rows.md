---
"@scp-dev/core": patch
"@scp-dev/hub": patch
---

`list`, `snapshot`, `watch` and `peers` read only the agents they may show, through indexes, unless asked for historic ones. Each call used to read every endpoint the account ever kept (`peers` twice), so a hub with thousands of old offline agents paid for all of them on a host that bills per row read, such as a Durable Object's SQLite storage. The first start after the upgrade builds two small indexes, which reads every endpoint once for each. An agent in regular contact writes no extra row when it connects, wakes or works; each time an agent's activity moves on more than an hour past its last contact, one more row is written.

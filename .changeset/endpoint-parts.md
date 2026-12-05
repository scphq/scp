---
"@scp-dev/cli": patch
"@scp-dev/broker": patch
"@scp-dev/hub": patch
"@scp-dev/spec": patch
"scp-relay": patch
---

A machine with more than 4096 mirrored rows now reaches every other machine. Before, a broker refused any list of more than 4096 rows for one machine, so peers listed none of its rows and sends to its live agents were `not_found`. A bridge hello now says `parts: true`, and a hub that serves parts lists `endpoint_parts` in its capabilities. To such a bridge, the hub answers hello with whole machines that fit one part and names the rest in `follow`, then sends each of them right after the response. A full `endpoints` notification that does not fit one part goes out in parts of at most 4096 views and 261120 bytes, sharing a `sync`, with `full` only on the first, so a broker that knows no parts still ends with every row. Brokers apply a list in parts as the hub applies a mirror sync, and take a list of one frame whatever its size, so a hub from before parts keeps working. Both hubs refuse a mirror sync of more than 65536 endpoints as `too_large` ("mirror sync has too many endpoints"). The native broker reads hub frames up to 64 MiB and logs a larger one instead of dropping the link silently. The TypeScript hub no longer counts every endpoint for each row a mirror adds when the endpoint cap is lifted, so a 16000-row mirror drops from about 27 s to under 3 s.

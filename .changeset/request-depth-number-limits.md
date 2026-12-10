---
"@scp-dev/spec": patch
"@scp-dev/core": patch
"@scp-dev/hub": patch
"@scp-dev/broker": patch
"@scp-dev/relay": patch
"@scp-dev/cli": patch
---

Every host refuses a request that nests more than 127 levels deep or holds a number past the double range, such as `1e309`, the same way (SPEC 5.2): `invalid_params` with "a request nests at most 127 deep" or "a number is out of range" under the request's own `id`, not a parse error. The TypeScript hub over HTTP and WebSocket, the TypeScript broker and the native broker now match the relay; `parseFrame` in `@scp-dev/core` holds the check for TypeScript hosts.

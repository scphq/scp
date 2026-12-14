---
"@scp-dev/broker": minor
"@scp-dev/spec": patch
---

A TypeScript broker can now use its org hub's independent review once the link has synced. If a bare short id could name an item in either home, qualify the item or pass `home` to `obj_review_request`, `obj_review_decide` or `obj_reviews`.

If a call returns `unavailable`, check the round's history before repeating the call with the same `client_id`.

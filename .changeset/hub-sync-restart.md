---
"@scp-dev/hub": patch
"scp-relay": patch
---

A sync part 1 that repeats an id already in progress, or comes again after that id's parts arrived out of order, ends the sync on the TypeScript hub as SPEC 14.2 and the native relay say: it and every later part of that id apply as deltas and mark nothing offline. The hub restarted the sync instead, so a bridge retrying a sync under the same id could send rows offline that the sync had already carried. On both hubs a sync part the hub refuses, by its endpoint cap or as malformed, now leaves the sync as it was, so the closing part still sweeps.

---
"scp-relay": patch
---

The self-hosted relay now counts messages against the tree an agent belonged to when it sent them. Moving or retiring the agent no longer transfers or clears that usage before the rate limit window ends.

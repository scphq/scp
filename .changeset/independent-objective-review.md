---
"@scp-dev/spec": minor
"@scp-dev/core": minor
"@scp-dev/broker": minor
---

Independent review before Done (SPEC 21.13). The TypeScript broker advertises `objectives.reviews` for its built-in local home. A space can require one independent approval before an editor closes an issue, project or initiative. `obj_review_request` names the reviewer, `obj_review_decide` approves or sends the work back and `obj_reviews` lists the rounds. A new PR head invalidates approval, while a priority edit or a refresh of PR checks leaves it in place. Review is off by default. A local human and their agents share one identity for independence, so they cannot approve one another's work.

Upgrade every writer before enabling required review. This permanently requires review support for client writes to the store, even after review is turned off. In a space that still requires review, local SQLite triggers stop older brokers from dropping the policy, creating completed work or closing work without approval. Those writes return a generic error. Older brokers can miss contributors and child changes and use a stale approval. Request fresh review after a downgrade.

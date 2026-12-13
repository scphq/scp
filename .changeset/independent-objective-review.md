---
"@scp-dev/spec": minor
"@scp-dev/core": minor
"@scp-dev/broker": minor
---

Independent review before Done (SPEC 21.13). The TypeScript broker advertises `objectives.reviews` for its built-in local home. A space can require one independent approval before an editor closes an issue, project or initiative. `obj_review_request` names the reviewer, `obj_review_decide` approves or sends the work back and `obj_reviews` lists the rounds. A new PR head invalidates approval, while a priority edit or a refresh of PR checks leaves it in place. Review is off by default. A local human and their agents share one identity for independence, so they cannot approve one another's work.

When the TypeScript broker heals a split session, pending reviews, unused approvals and reviewer defaults follow the surviving endpoint, and wakes for its earlier items reach it.

Upgrade every writer before enabling required review. This permanently requires review support for client writes to the store, even after review is turned off. Triggers in the local SQLite file apply to every engine that opens it, including the Turso-backed native broker. Hub and PostgreSQL stores get no triggers in this release.

In a required space, older brokers cannot create completed items, move canceled or archived items to Done or write settings without a `review` object. Other moves to Done require an unused approval for the item or one marked used for the resulting version. A refusal rolls back the entire write or batch and returns a generic error. The triggers do not check material, contributors or the child epoch, so a stale approval can close changed work. Request fresh review after a downgrade.

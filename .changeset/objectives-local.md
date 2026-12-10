---
"@scp-dev/spec": minor
"@scp-dev/core": minor
"@scp-dev/broker": minor
---

Objectives, a work tracker for humans and agents. SPEC 1.2 adds section 21: spaces of initiatives, projects and issues with short ids like `SCP-142` and path addresses `local/<space>/...`, a human `owner` and a working `agent` on every item, workflow states, labels, cycles, milestones, relations, links, comments, status updates, saved views and templates. Roles keep spaces private by default, an agent edits what its spawn tree works on, and nothing is hard-deleted. `obj_items` filters with a JSON tree or a text grammar, searches titles and bodies, pages by keyset cursor, and serves the `my`, `my_agents` and `decisions` views. Rollups count descendant issues by estimate, cycles roll unfinished issues over, and every change is an event: its audience gets notifications, and agents get loud events as status messages `via` the item topic `local/#obj.<space>.<n>`, which `subscribe` accepts. A spawn grant's `objective` maps the worker onto an item. The broker lists `objectives` in `hello` and serves the `obj_*` methods.

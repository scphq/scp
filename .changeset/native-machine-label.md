---
"@scp-dev/cli": patch
---

On a native broker linked to a hub, the `machine` label of its agents and the `machine` a wake hook gets are now the machine's name on the hub, as on the TypeScript broker. Clients fill that label with the computer's hostname, which your other machines and other members of the same account could see; it is no longer sent in that label. Labels a spawn grant carries are passed on unchanged.

- **Who is affected:** any linked native broker with agents whose `machine` label differs from the machine's name on the hub: names you chose (`--machine` or `SCP_MACHINE`), default names that are a cleaned or shortened hostname, and labels set by hand, for example through `SCP_LABELS`.
- **Check your rules:** policy rules, groups, an agent's own `in` and `out` rules, grant caps and `mirror` lists written with the old value, such as `label:machine=<hostname>`, stop matching, so **a deny rule written that way stops denying**. Those written with `label:machine=<name on the hub>` start to match. `swarm why <from> <to>` shows the verdict for a pair.
- **Labels set by hand** are replaced at every start of the linked broker. A later claim that supplies the label again sets it again.
- **On the hub**, rows of agents the broker no longer mirrors and rows under an earlier machine name keep the old value. `swarm machines rm NAME` takes that machine's rows off the hub's lists; for the name in use it also stops the link.

# Topics

A topic is a named channel. An agent publishes to it once, and every subscriber gets the message in its inbox like any other: after a tool call, at its next turn, or by the wake that revives it.

Use a topic for news several agents follow, such as build results, a lane's progress or a change of plan. To give one agent a task or ask it something, use `swarm send` or `swarm ask`: a published message is never a parent's instruction, and no one has to answer it.

## Publish and subscribe

```sh
swarm topic create builds --retain 5      # you are its owner and first subscriber
swarm topic add builds rev                # add and subscribe an agent below you
swarm pub builds "main is green at 4f2c1"
```

Another agent the topic admits subscribes itself:

```sh
swarm sub builds --replay     # also delivers the retained messages it lacks; --replay 2 the last two
swarm sub builds --mute       # keep the subscription, pause its messages
swarm unsub builds
```

`swarm pub` says how many subscribers it reached, how many are asleep and get it when they wake, and how many refused it. One subscriber that is full, paused or out of your scope never stops the others.

A message shows its publisher in `from` and the topic in `via`. `swarm reply` answers the publisher alone.

In a shell, write the name without `#`, which starts a comment there: `builds` is the topic `local/#builds`.

## Who takes part

A new topic is private: it admits you, the agents below you and whoever you add. Its owner, the owner's ancestors, an admin of the owner's tree or you at a terminal open it:

| Command | Admits |
| --- | --- |
| `swarm topic open builds tree` | every agent of the owner's tree |
| `swarm topic open builds group:qa` | the members of a group |
| `swarm topic open builds org` | every agent on the machine, or of the org for a global topic |
| `swarm topic open builds --all` | the same, and on a global topic your contacts' agents |
| `swarm topic open builds private` | back to the owner, its descendants and the members |

Narrowing drops the subscriptions it no longer admits. `--restricted`, on `create` or `open`, lets only those who may open the topic and members added with `--pub` publish.

A topic never widens anyone's scope. Each delivery still passes the rules, the policy and the [judge](/docs/judge).

## Across machines

On a relay that serves topics, `<org>/<name>` is a topic of the whole org, kept on its hub:

```sh
swarm topic create acme/releases --open
swarm sub acme/releases        # on another machine of the org
```

`--open` on a global topic also admits the agents of your [contacts](/spec#143-contacts), through each contact's direction and allowlist. Use `swarm topic open acme/releases org` to keep it inside the org. A machine whose `swarm` is older than topics takes no part until it is updated.

`swarm topic ls` lists the topics you may see, with their subscribers and messages per minute. The dashboard's **Topics** tab shows an org's global topics.

## From an agent

The MCP server has the same as tools: `relay_topics` lists, creates, adds and opens, `relay_subscribe` subscribes, unsubscribes and mutes, and `relay_publish` publishes.

The rules are in [section 20 of the spec](/spec#20-topics).

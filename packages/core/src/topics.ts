import { RelayError, type TopicAccess, type TopicPublish } from "./protocol"

export const TOPIC_NAME = /^[a-z0-9][a-z0-9._-]{0,62}$/
export const TOPIC_PUBLISH: readonly TopicPublish[] = ["subscribers", "restricted"]

/** a topic address: `local` for `local/#x`, `me/#x` or `#x`; otherwise the org whose hub holds it */
export interface TopicRef {
  name: string
  org: string | null
}

/** whether an address names a topic: its last segment starts with `#` */
export function isTopicAddress(address: unknown): boolean {
  if (typeof address !== "string") return false
  const text = address.trim()
  const slash = text.lastIndexOf("/")
  return text.slice(slash + 1).startsWith("#")
}

/** the topic `address` names; `local` lists the user parts that mean this machine. Not a topic address, or a malformed one, is invalid_params */
export function parseTopic(address: unknown, local: readonly string[]): TopicRef {
  if (typeof address !== "string" || !isTopicAddress(address)) throw new RelayError("invalid_params", "a topic is local/#<name> or <org>/#<name>")
  const text = address.trim()
  const parts = text.split("/")
  if (parts.length > 2) throw new RelayError("invalid_params", `${text} is not a topic: a topic is local/#<name> or <org>/#<name>`)
  const name = parts.at(-1)!.slice(1)
  if (!TOPIC_NAME.test(name)) throw new RelayError("invalid_params", `#${name} is not a topic name: lowercase letters, digits, '.', '_' and '-', at most 63`)
  const owner = parts.length === 2 ? parts[0]! : null
  if (owner === "") throw new RelayError("invalid_params", `${text} is not a topic: a topic is local/#<name> or <org>/#<name>`)
  return { name, org: owner === null || local.includes(owner) ? null : owner }
}

/** a local topic's address */
export function localTopic(name: string): string {
  return `local/#${name}`
}

/** `private`, `tree`, `org`, `all` or `group:<name>`; `--all` and `open` read as `all` */
export function topicAccess(value: unknown): TopicAccess {
  const text = typeof value === "string" ? value.trim() : value
  if (text === "open" || text === "--all") return "all"
  if (text === "private" || text === "tree" || text === "org" || text === "all") return text
  if (typeof text === "string" && text.startsWith("group:") && TOPIC_NAME.test(text.slice("group:".length))) return text as TopicAccess
  throw new RelayError("invalid_params", "a topic opens to private, tree, group:<name>, org or all")
}

export function topicPublish(value: unknown): TopicPublish {
  if (value === "subscribers" || value === "restricted") return value
  throw new RelayError("invalid_params", "publish is subscribers or restricted")
}

/** whether opening a topic `to` from `from` admits no endpoint `from` did not: the same access, private, or a subset of org or all */
export function narrowsAccess(from: TopicAccess, to: TopicAccess): boolean {
  if (to === from || to === "private") return true
  if (from === "all") return true
  return from === "org" && to !== "all"
}

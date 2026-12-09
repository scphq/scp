import { CLI_NAME, type PublishResult, publishText, topicText } from "@scp-dev/core"
import { RelayUsage, type Values } from "./common"

export type TopicCall = { method: string; params: Record<string, unknown> }

const USAGE: Record<string, string> = {
  topic: `${CLI_NAME} topic takes create <name> [--open] [--restricted] [--retain N] [--no-sub], add <topic> <agent> [--pub] [--no-sub] [--rm], open <topic> [tree|group:<name>|org|private|--all] [--restricted|--unrestricted] [--retain N], ls [topic] or rm <topic>`,
  sub: `${CLI_NAME} sub takes <topic> [--replay [N]], or <topic> --mute|--unmute`,
  unsub: `${CLI_NAME} unsub takes <topic>`,
}
/** the flags each topic command takes, besides the identity ones */
const FLAGS: Record<string, string[]> = {
  create: ["open", "restricted", "retain", "no-sub"],
  add: ["pub", "no-sub", "rm"],
  open: ["all", "restricted", "unrestricted", "retain"],
  ls: [],
  rm: [],
}
const TOPIC_FLAGS = ["open", "restricted", "unrestricted", "retain", "no-sub", "pub", "rm", "all"] as const

/** a topic as a shell names it: `#` starts a comment there, so `news` is `#news` and `acme/news` is `acme/#news` */
export function topicArg(word: string): string {
  const at = word.lastIndexOf("/") + 1
  return word.startsWith("#", at) ? word : `${word.slice(0, at)}#${word.slice(at)}`
}

function count(value: unknown, flag: string): number {
  if (typeof value !== "string" || !/^\d{1,9}$/.test(value)) throw new RelayUsage(`${flag} takes a message count`)
  return Number(value)
}

/** the request a `topic`, `sub` or `unsub` command sends, checked before any connection */
export function topicCall(verb: string, values: Values, words: string[]): TopicCall {
  const usage = () => new RelayUsage(USAGE[verb]!)
  if (verb === "topic") return topicCommand(values, words, usage)
  const [name, replayed] = words
  if (!name) throw usage()
  const topic = topicArg(name)
  if (verb === "unsub") {
    if (words.length > 1) throw usage()
    return { method: "unsubscribe", params: { topic } }
  }
  const muting = values.mute === true || values.unmute === true
  if (words.length > 2 || (replayed !== undefined && values.replay !== true) || (muting && (values.replay === true || values.mute === values.unmute)))
    throw usage()
  if (muting) return { method: "mute", params: { topic, muted: values.mute === true } }
  const replay = values.replay === true ? { replay: replayed === undefined ? true : count(replayed, "--replay") } : {}
  return { method: "subscribe", params: { topic, ...replay } }
}

function topicCommand(values: Values, words: string[], usage: () => RelayUsage): TopicCall {
  const [action = "ls", name, third] = words
  const flags = Object.hasOwn(FLAGS, action) ? FLAGS[action] : undefined
  if (!flags || words.length > (action === "add" || action === "open" ? 3 : 2) || (!name && action !== "ls")) throw usage()
  for (const key of TOPIC_FLAGS)
    if (values[key] !== undefined && !flags.includes(key)) throw new RelayUsage(`${CLI_NAME} topic ${action} does not take --${key}`)
  const topic = name ? { topic: topicArg(name) } : {}
  const retain = values.retain === undefined ? {} : { retain: count(values.retain, "--retain") }
  const subscribe = values["no-sub"] ? { subscribe: false } : {}
  switch (action) {
    case "create":
      return {
        method: "topic_create",
        params: { ...topic, ...(values.open ? { open: true } : {}), ...(values.restricted ? { publish: "restricted" } : {}), ...retain, ...subscribe },
      }
    case "add":
      if (!third || (values.rm && (values.pub || values["no-sub"]))) throw usage()
      return {
        method: "topic_add",
        params: { ...topic, endpoint: third, ...(values.pub ? { publish: true } : {}), ...subscribe, ...(values.rm ? { remove: true } : {}) },
      }
    case "open": {
      const to = values.all ? "all" : third
      if ((values.all && third) || (values.restricted && values.unrestricted)) throw usage()
      const publish = values.restricted ? { publish: "restricted" } : values.unrestricted ? { publish: "subscribers" } : {}
      const params = { ...topic, ...(to ? { to } : {}), ...publish, ...retain }
      if (Object.keys(params).length === 1) throw usage()
      return { method: "topic_open", params }
    }
    case "rm":
      return { method: "topic_rm", params: topic }
  }
  return { method: "topics", params: topic }
}

/** a topic command's or a publish's answer as lines */
export function topicLines(method: string, result: unknown): string[] {
  return method === "publish" ? publishText(result as PublishResult) : topicText(method, result)
}
